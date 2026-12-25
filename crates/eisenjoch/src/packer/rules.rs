//! Rules for clustering a net's driver and user, from chipdb `extra_data` or
//! derived from wire topology.

use crate::chipdb::{BelDataPod, PackingRulePod};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellPin;

/// The chipdb's pin direction encoding.
const PIN_DIR_INPUT: i32 = 0;
const PIN_DIR_OUTPUT: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellTypePort {
    pub cell_type: IdString,
    pub port: IdString,
}

impl CellTypePort {
    pub fn new(cell_type: IdString, port: IdString) -> Self {
        Self { cell_type, port }
    }

    /// `IdString::EMPTY` stands for an invalid constid.
    fn from_constids(ctx: &Context, cell_type: i32, port: i32) -> Self {
        let intern = |constid| {
            ctx.chipdb()
                .constid_str(constid)
                .map_or(IdString::EMPTY, |name| ctx.id(name))
        };
        Self::new(intern(cell_type), intern(port))
    }

    pub(super) fn matches(self, ctx: &Context, pin: CellPin) -> bool {
        self == Self::new(ctx.design.cell(pin.cell).cell_type, pin.port)
    }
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
    /// The rule for bit `i` of a bus rule, on ports `driver[i]` and `user[i]`.
    fn bit(&self, ctx: &Context, i: i32) -> Self {
        let indexed = |pin: CellTypePort| CellTypePort {
            port: ctx.id(&format!("{}[{i}]", ctx.name_of(pin.port))),
            ..pin
        };
        Self {
            driver: indexed(self.driver),
            user: indexed(self.user),
            ..self.clone()
        }
    }

    fn from_pod(ctx: &Context, pod: &PackingRulePod) -> Self {
        let flag = pod.flag();
        Self {
            driver: CellTypePort::from_constids(ctx, pod.driver.cell_type(), pod.driver.port()),
            user: CellTypePort::from_constids(ctx, pod.user.cell_type(), pod.user.port()),
            rel_x: pod.rel_x(),
            rel_y: pod.rel_y(),
            rel_z: pod.rel_z(),
            base_z: pod.base_z(),
            is_base_rule: (flag & PackingRulePod::FLAG_BASE_RULE) != 0,
            is_absolute: (flag & PackingRulePod::FLAG_ABS_RULE) != 0,
        }
    }

    /// The rule that keeps two BELs of one tile type at their distance in z.
    fn within_tile(ctx: &Context, driver: TilePin<'_>, user: TilePin<'_>) -> Self {
        let (driver_z, user_z) = (i32::from(driver.bel.z()), i32::from(user.bel.z()));
        Self {
            driver: CellTypePort::from_constids(ctx, driver.bel.bel_type(), driver.name),
            user: CellTypePort::from_constids(ctx, user.bel.bel_type(), user.name),
            rel_x: 0,
            rel_y: 0,
            rel_z: user_z - driver_z,
            base_z: driver_z,
            is_base_rule: true,
            is_absolute: false,
        }
    }

    fn pin_key(&self) -> [i32; 4] {
        [
            self.driver.cell_type,
            self.driver.port,
            self.user.cell_type,
            self.user.port,
        ]
        .map(|id| id.index())
    }
}

/// A BEL pin of one tile type, `name` a constid.
#[derive(Clone, Copy)]
struct TilePin<'a> {
    slot: usize,
    bel: &'a BelDataPod,
    name: i32,
}

/// The chipdb's packing rules, a `width`-bit rule expanded into one rule per
/// bit on ports `P[0]..P[width-1]`.
pub(super) fn load_rules_from_extra_data(ctx: &Context) -> Vec<PackingRule> {
    let Some(extra) = ctx.chipdb().chip_extra_data() else {
        return Vec::new();
    };
    extra
        .packing_rules
        .get()
        .iter()
        .flat_map(|pod| {
            let rule = PackingRule::from_pod(ctx, pod);
            match pod.width {
                1 => vec![rule],
                width => (0..width).map(|i| rule.bit(ctx, i)).collect(),
            }
        })
        .collect()
}

/// Pair output and input BEL pins that share a wire within a tile type, one rule per port pair.
fn derive_rules_from_topology(ctx: &Context) -> Vec<PackingRule> {
    let chipdb = ctx.chipdb();
    let mut rules = Vec::new();
    for tile_type in 0..chipdb.num_tile_types() as i32 {
        let bels = chipdb.tile_type_by_index(tile_type).bels.get();
        for (_wire, bel_pins) in chipdb.shared_wires_in_tile_type(tile_type) {
            let pins_with = |direction: i32| {
                let pins = bel_pins.iter().map(|&(slot, name)| TilePin {
                    slot: slot as usize,
                    bel: &bels[slot as usize],
                    name,
                });
                pins.filter(move |pin| pin_direction(*pin) == Some(direction))
            };
            for driver in pins_with(PIN_DIR_OUTPUT) {
                let users = pins_with(PIN_DIR_INPUT).filter(|user| user.slot != driver.slot);
                rules.extend(users.map(|user| PackingRule::within_tile(ctx, driver, user)));
            }
        }
    }
    rules.sort_by_key(PackingRule::pin_key);
    rules.dedup_by_key(|rule| rule.pin_key());
    rules
}

fn pin_direction(pin: TilePin<'_>) -> Option<i32> {
    let mut pins = pin.bel.pins.get().iter();
    pins.find(|p| p.name() == pin.name).map(|p| p.dir())
}

/// Pair BEL pins joined by one intra-tile PIP (e.g. `LUT.F → DFF.D`), so the
/// placer cannot split them across letter slots and force the route out of the slice.
fn derive_rules_from_pips(ctx: &Context) -> Vec<PackingRule> {
    let chipdb = ctx.chipdb();
    let mut rules = Vec::new();
    for tile_type in 0..chipdb.num_tile_types() as i32 {
        let tile_type = chipdb.tile_type_by_index(tile_type);
        let num_wires = tile_type.wires.get().len();
        let mut drivers: Vec<Option<TilePin<'_>>> = vec![None; num_wires];
        let mut users: Vec<Vec<TilePin<'_>>> = vec![Vec::new(); num_wires];
        for (slot, bel) in tile_type.bels.get().iter().enumerate() {
            for pin in bel.pins.get() {
                let wire = pin.wire() as usize;
                let (direction, name) = (pin.dir(), pin.name());
                let pin = TilePin { slot, bel, name };
                if direction == PIN_DIR_OUTPUT {
                    if let Some(driver) = drivers.get_mut(wire) {
                        driver.get_or_insert(pin);
                    }
                } else if direction == PIN_DIR_INPUT {
                    if let Some(users) = users.get_mut(wire) {
                        users.push(pin);
                    }
                }
            }
        }
        for pip in tile_type.pips.get() {
            let (src, dst) = (pip.src_wire, pip.dst_wire);
            let Some(&Some(driver)) = drivers.get(src as usize) else {
                continue;
            };
            let users = users.get(dst as usize).into_iter().flatten();
            rules.extend(
                users
                    .filter(|user| user.slot != driver.slot)
                    .map(|&user| PackingRule::within_tile(ctx, driver, user)),
            );
        }
    }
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
    rules.sort_by_key(|rule| (rule.pin_key(), rule.rel_z));
    rules.dedup_by_key(|rule| (rule.pin_key(), rule.rel_z));
    rules
}
