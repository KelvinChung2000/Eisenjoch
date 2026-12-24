//! Rules for clustering a net's driver and user, from chipdb `extra_data` or
//! derived from wire topology.

use crate::chipdb::ChipDb;
use crate::common::IdString;
use crate::context::Context;

/// `IdString::EMPTY` for an invalid constid.
fn intern_constid(chipdb: &ChipDb, ctx: &Context, constid: i32) -> IdString {
    chipdb
        .constid_str(constid)
        .map_or(IdString::EMPTY, |s| ctx.id(s))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellTypePort {
    pub cell_type: IdString,
    pub port: IdString,
}

#[derive(Debug, Clone)]
pub struct PackingRule {
    pub driver: CellTypePort,
    pub user: CellTypePort,
    pub rel_x: i32,
    pub rel_y: i32,
    pub rel_z: i32,
    pub base_z: i32,
    pub is_base_rule: bool,
    pub is_absolute: bool,
}

impl PackingRule {
    pub fn is_local(&self) -> bool {
        self.rel_x == 0 && self.rel_y == 0
    }

    pub fn is_chain(&self) -> bool {
        !self.is_local()
    }

    /// The rule for bit `i` of a bus rule, on ports `driver[i]` and `user[i]`.
    fn bit(&self, ctx: &Context, i: i32) -> Self {
        let indexed = |port: IdString| ctx.id(&format!("{}[{i}]", ctx.name_of(port)));
        Self {
            driver: CellTypePort {
                port: indexed(self.driver.port),
                ..self.driver
            },
            user: CellTypePort {
                port: indexed(self.user.port),
                ..self.user
            },
            ..self.clone()
        }
    }

    pub fn from_pod(pod: &crate::chipdb::PackingRulePod, ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let intern = |id: i32| intern_constid(chipdb, ctx, id);
        let flag = pod.flag();

        Self {
            driver: CellTypePort {
                cell_type: intern(pod.driver.cell_type()),
                port: intern(pod.driver.port()),
            },
            user: CellTypePort {
                cell_type: intern(pod.user.cell_type()),
                port: intern(pod.user.port()),
            },
            rel_x: pod.rel_x(),
            rel_y: pod.rel_y(),
            rel_z: pod.rel_z(),
            base_z: pod.base_z(),
            is_base_rule: (flag & crate::chipdb::PackingRulePod::FLAG_BASE_RULE) != 0,
            is_absolute: (flag & crate::chipdb::PackingRulePod::FLAG_ABS_RULE) != 0,
        }
    }
}

/// The chipdb's packing rules, a `width`-bit rule expanded into one rule per
/// bit on ports `P[0]..P[width-1]`.
pub fn load_rules_from_extra_data(ctx: &Context) -> Vec<PackingRule> {
    let Some(extra) = ctx.chipdb().chip_extra_data() else {
        return Vec::new();
    };

    extra
        .packing_rules
        .get()
        .iter()
        .flat_map(|pod| {
            let rule = PackingRule::from_pod(pod, ctx);
            match pod.width {
                1 => vec![rule],
                width => (0..width).map(|i| rule.bit(ctx, i)).collect(),
            }
        })
        .collect()
}

fn bel_pin_direction(bel: &crate::chipdb::BelDataPod, pin_name: i32) -> Option<i32> {
    bel.pins
        .get()
        .iter()
        .find(|p| p.name() == pin_name)
        .map(|p| p.dir())
}

/// The chipdb's pin direction encoding.
const PIN_DIR_INPUT: i32 = 0;
const PIN_DIR_OUTPUT: i32 = 1;

/// Pair output and input BEL pins that share a wire within a tile type.
pub fn derive_rules_from_topology(ctx: &Context) -> Vec<PackingRule> {
    let chipdb = ctx.chipdb();
    let mut rules = Vec::new();
    let intern = |id: i32| intern_constid(chipdb, ctx, id);

    for tt_idx in 0..chipdb.num_tile_types() {
        let tt = chipdb.tile_type_by_index(tt_idx as i32);
        let shared = chipdb.shared_wires_in_tile_type(tt_idx as i32);
        let bels = tt.bels.get();

        for (_wire_idx, bel_pins) in &shared {
            if bel_pins.len() < 2 {
                continue;
            }

            for &(drv_bel, drv_pin) in bel_pins {
                let drv_bel_data = &bels[drv_bel as usize];
                if bel_pin_direction(drv_bel_data, drv_pin) != Some(PIN_DIR_OUTPUT) {
                    continue;
                }

                for &(usr_bel, usr_pin) in bel_pins {
                    if usr_bel == drv_bel {
                        continue;
                    }
                    let usr_bel_data = &bels[usr_bel as usize];
                    if bel_pin_direction(usr_bel_data, usr_pin) != Some(PIN_DIR_INPUT) {
                        continue;
                    }

                    let drv_type_id = drv_bel_data.bel_type();
                    let usr_type_id = usr_bel_data.bel_type();
                    let drv_z = drv_bel_data.z();
                    let usr_z = usr_bel_data.z();

                    rules.push(PackingRule {
                        driver: CellTypePort {
                            cell_type: intern(drv_type_id),
                            port: intern(drv_pin),
                        },
                        user: CellTypePort {
                            cell_type: intern(usr_type_id),
                            port: intern(usr_pin),
                        },
                        rel_x: 0,
                        rel_y: 0,
                        rel_z: i32::from(usr_z) - i32::from(drv_z),
                        base_z: i32::from(drv_z),
                        is_base_rule: true,
                        is_absolute: false,
                    });
                }
            }
        }
    }

    rules.sort_by_key(|r| {
        (
            r.driver.cell_type.index(),
            r.driver.port.index(),
            r.user.cell_type.index(),
            r.user.port.index(),
        )
    });
    rules.dedup_by(|a, b| a.driver == b.driver && a.user == b.user);

    rules
}

/// Pair BEL pins joined by one intra-tile PIP (e.g. `LUT.F → DFF.D`), so the
/// placer cannot split them across letter slots and force the route out of the slice.
pub fn derive_rules_from_pips(ctx: &Context) -> Vec<PackingRule> {
    use crate::read_packed;
    let chipdb = ctx.chipdb();
    let mut rules = Vec::new();
    let intern = |id: i32| intern_constid(chipdb, ctx, id);

    for tt_idx in 0..chipdb.num_tile_types() {
        let tt = chipdb.tile_type_by_index(tt_idx as i32);
        let bels = tt.bels.get();
        let n_wires = tt.wires.get().len();

        let mut wire_outputs: Vec<Option<(i32, i32)>> = vec![None; n_wires];
        let mut wire_inputs: Vec<Vec<(i32, i32)>> = vec![Vec::new(); n_wires];
        for (bel_idx, bel) in bels.iter().enumerate() {
            for pin in bel.pins.get() {
                let wire_idx = pin.wire() as usize;
                if wire_idx >= n_wires {
                    continue;
                }
                match pin.dir() {
                    PIN_DIR_OUTPUT => {
                        if wire_outputs[wire_idx].is_none() {
                            wire_outputs[wire_idx] = Some((bel_idx as i32, pin.name()));
                        }
                    }
                    PIN_DIR_INPUT => {
                        wire_inputs[wire_idx].push((bel_idx as i32, pin.name()));
                    }
                    _ => {}
                }
            }
        }

        for pip in tt.pips.get() {
            let src: i32 = unsafe { read_packed!(*pip, src_wire) };
            let dst: i32 = unsafe { read_packed!(*pip, dst_wire) };
            if src < 0 || dst < 0 {
                continue;
            }
            let (sw, dw) = (src as usize, dst as usize);
            if sw >= n_wires || dw >= n_wires {
                continue;
            }
            let Some((drv_bel, drv_pin)) = wire_outputs[sw] else {
                continue;
            };
            for &(usr_bel, usr_pin) in &wire_inputs[dw] {
                if usr_bel == drv_bel {
                    continue;
                }
                let drv = &bels[drv_bel as usize];
                let usr = &bels[usr_bel as usize];
                rules.push(PackingRule {
                    driver: CellTypePort {
                        cell_type: intern(drv.bel_type()),
                        port: intern(drv_pin),
                    },
                    user: CellTypePort {
                        cell_type: intern(usr.bel_type()),
                        port: intern(usr_pin),
                    },
                    rel_x: 0,
                    rel_y: 0,
                    rel_z: i32::from(usr.z()) - i32::from(drv.z()),
                    base_z: i32::from(drv.z()),
                    is_base_rule: true,
                    is_absolute: false,
                });
            }
        }
    }

    rules.sort_by_key(|r| {
        (
            r.driver.cell_type.index(),
            r.driver.port.index(),
            r.user.cell_type.index(),
            r.user.port.index(),
            r.rel_z,
        )
    });
    rules.dedup_by(|a, b| a.driver == b.driver && a.user == b.user && a.rel_z == b.rel_z);
    rules
}

/// Rules from chipdb `extra_data`, else derived from shared wires and intra-tile PIPs.
pub fn get_packing_rules(ctx: &Context) -> Vec<PackingRule> {
    let rules = load_rules_from_extra_data(ctx);
    if !rules.is_empty() {
        return rules;
    }
    let mut rules = derive_rules_from_topology(ctx);
    rules.extend(derive_rules_from_pips(ctx));
    rules.sort_by_key(|r| {
        (
            r.driver.cell_type.index(),
            r.driver.port.index(),
            r.user.cell_type.index(),
            r.user.port.index(),
            r.rel_z,
        )
    });
    rules.dedup_by(|a, b| a.driver == b.driver && a.user == b.user && a.rel_z == b.rel_z);
    rules
}
