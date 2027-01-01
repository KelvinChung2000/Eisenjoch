//! Delay from a driver's BEL pin to the wires that leave its site, read from the chipdb.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::PipId;
use crate::common::{DelayT, IdString};
use crate::context::{Context, LutPorts, PipClass, SitePlace};
use crate::netlist::{CellPin, NetId, PortType};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ExitDelayError {
    #[error("Chipdb '{chip}' declares no sites, so it has no exit delays. Load one whose device section has sites, or unset EISENJOCH_LU_EXIT.")]
    NoSites { chip: String },
    #[error(
        "Chipdb '{chip}' has no speed grade {index}. Select one it has with set_speed_grade()."
    )]
    NoSpeedGrade { chip: String, index: usize },
    #[error("Chipdb '{chip}' gives both outputs of each LUT slot equal delay to the output muxes. Rebuild it with a generator that sets the delays inside the sites, or unset EISENJOCH_LU_EXIT.")]
    EqualMuxInputs { chip: String },
}

struct SitePip {
    dst: i32,
    variant: u8,
    delay: DelayT,
}

struct TileSitePips {
    downhill: FxHashMap<i32, Vec<SitePip>>,
    /// The site wires that leave the site.
    exits: FxHashSet<i32>,
}

impl TileSitePips {
    fn read(ctx: &Context, tile: i32) -> Result<Self, ExitDelayError> {
        let chipdb = ctx.chipdb();
        let speed_grade = ctx
            .speed_grade()
            .ok_or_else(|| ExitDelayError::NoSpeedGrade {
                chip: chipdb.name().to_owned(),
                index: ctx.speed_grade_idx(),
            })?;
        let device_tile = ctx.device().tile(chipdb, tile);
        let mut downhill: FxHashMap<i32, Vec<SitePip>> = FxHashMap::default();
        let mut exits: FxHashSet<i32> = FxHashSet::default();
        for (index, info) in (0..).zip(chipdb.pips_of_type(chipdb.tile_type_index(tile))) {
            match device_tile.pip_class(index) {
                PipClass::SiteExit => {
                    exits.insert(info.src_wire);
                }
                PipClass::SiteInternal(SitePlace { variant, .. }) => {
                    downhill.entry(info.src_wire).or_default().push(SitePip {
                        dst: info.dst_wire,
                        variant,
                        delay: chipdb.compute_pip_delay(speed_grade, PipId::new(tile, index)),
                    });
                }
                _ => {}
            }
        }
        Ok(Self { downhill, exits })
    }

    /// Shortest delay over site-internal pips to every wire that `source` reaches in its site.
    fn delays_from(&self, source: i32, variant: u8) -> FxHashMap<i32, DelayT> {
        let mut settled: FxHashMap<i32, DelayT> = FxHashMap::default();
        let mut frontier = BinaryHeap::from([Reverse((0, source))]);
        while let Some(Reverse((delay, wire))) = frontier.pop() {
            if settled.contains_key(&wire) {
                continue;
            }
            settled.insert(wire, delay);
            frontier.extend(
                self.downhill
                    .get(&wire)
                    .into_iter()
                    .flatten()
                    .filter(|pip| pip.variant == 0 || pip.variant == variant)
                    .map(|pip| Reverse((delay + pip.delay, pip.dst))),
            );
        }
        settled
    }

    /// Whether some output mux takes the wires `wide` and `narrow` at different delays.
    fn mux_tells_apart(&self, [wide, narrow]: [i32; 2]) -> bool {
        let inputs = |wire: i32| self.downhill.get(&wire).into_iter().flatten();
        inputs(narrow)
            .filter(|pip| self.exits.contains(&pip.dst))
            .any(|a| inputs(wide).any(|b| a.dst == b.dst && a.delay != b.delay))
    }
}

struct PinExit {
    /// `None` when no site-internal path leads out of the site.
    delay: Option<DelayT>,
    /// BEL index and pin of every sink reached without leaving the site.
    inside: FxHashSet<(i32, IdString)>,
}

type BelExits = Box<[(IdString, PinExit)]>;

/// Exit delay of every BEL output pin, indexed `[tile type][BEL index]`.
pub struct ExitDelays {
    bels: Vec<Box<[BelExits]>>,
}

impl ExitDelays {
    pub fn build(ctx: &Context) -> Result<Self, ExitDelayError> {
        let chipdb = ctx.chipdb();
        if !ctx.device().has_sites() {
            return Err(ExitDelayError::NoSites {
                chip: chipdb.name().to_owned(),
            });
        }
        let mut tile_of_type = vec![None; chipdb.num_tile_types()];
        for tile in 0..chipdb.num_tiles() {
            tile_of_type[chipdb.tile_type_index(tile) as usize].get_or_insert(tile);
        }
        let mut told_apart = false;
        let bels = tile_of_type
            .into_iter()
            .map(|tile| {
                let Some(tile) = tile else {
                    return Ok(Box::default());
                };
                let pips = TileSitePips::read(ctx, tile)?;
                told_apart |= lut_outputs(ctx, tile).any(|outputs| pips.mux_tells_apart(outputs));
                Ok(tile_exits(ctx, tile, &pips))
            })
            .collect::<Result<_, ExitDelayError>>()?;
        match told_apart {
            true => Ok(Self { bels }),
            false => Err(ExitDelayError::EqualMuxInputs {
                chip: chipdb.name().to_owned(),
            }),
        }
    }

    /// Delay from the driver of `net` to the edge of its site; 0 when it reaches `user`
    /// inside the site or either end is unplaced.
    pub fn arc_delay(&self, ctx: &Context, net: NetId, user: CellPin) -> DelayT {
        let Some(driver) = ctx.design.net(net).driver() else {
            return 0;
        };
        let ends = (
            ctx.design.cell(driver.cell).bel,
            ctx.design.cell(user.cell).bel,
        );
        let (Some(source), Some(sink)) = ends else {
            return 0;
        };
        let tile_type = ctx.chipdb().tile_type_index(source.tile());
        let pins = &self.bels[tile_type as usize][source.index() as usize];
        let Some((_, exit)) = pins.iter().find(|(pin, _)| *pin == driver.port) else {
            panic!(
                "{} drives net {} from pin {}, which is not a site output of its BEL. Place it on a BEL that has the pin.",
                ctx.name_of(ctx.design.cell(driver.cell).name),
                ctx.name_of(ctx.design.net(net).name),
                ctx.name_of(driver.port)
            )
        };
        if source.tile() == sink.tile() && exit.inside.contains(&(sink.index(), user.port)) {
            return 0;
        }
        exit.delay.unwrap_or_else(|| {
            panic!(
                "{} on {} has no way out of its site to a sink of net {}. Place the sink in the same site.",
                ctx.name_of(ctx.design.cell(driver.cell).name),
                ctx.chipdb().bel_name(source),
                ctx.name_of(ctx.design.net(net).name)
            )
        })
    }
}

fn tile_exits(ctx: &Context, tile: i32, pips: &TileSitePips) -> Box<[BelExits]> {
    let chipdb = ctx.chipdb();
    let bels = chipdb.bels_of_type(chipdb.tile_type_index(tile));
    let pin_id = |constid: i32| {
        ctx.id(chipdb
            .constid_str(constid)
            .expect("chipdb BEL pin name has no constid string"))
    };
    let device = ctx.device();
    let mut sinks: FxHashMap<i32, Vec<(i32, IdString)>> = FxHashMap::default();
    for (index, bel) in (0..).zip(bels) {
        for pin in bel.pins.get() {
            if pin.dir() != PortType::Out as i32 {
                let sink = (index, pin_id(pin.name()));
                sinks.entry(pin.wire()).or_default().push(sink);
            }
        }
    }
    bels.iter()
        .zip(&device.tile(chipdb, tile).bels)
        .map(|(bel, facts)| {
            let place = facts.place;
            let narrow = facts.lut.as_ref().filter(|lut| lut.is_narrow());
            let narrow = narrow.map(|lut| device.ports_of(lut));
            bel.pins
                .get()
                .iter()
                .filter(|pin| pin.dir() != PortType::In as i32)
                .flat_map(|pin| {
                    let reached =
                        pips.delays_from(pin.wire(), place.map_or(0, |place| place.variant));
                    let delay = match place {
                        Some(_) => reached
                            .iter()
                            .filter(|(wire, _)| pips.exits.contains(wire))
                            .map(|(_, &delay)| delay)
                            .min(),
                        None => Some(0),
                    };
                    let inside: FxHashSet<(i32, IdString)> = reached
                        .keys()
                        .filter_map(|wire| sinks.get(wire))
                        .flatten()
                        .copied()
                        .collect();
                    let name = pin_id(pin.name());
                    let logical = narrow
                        .filter(|lut| lut.lower_output() == Some(name))
                        .map(LutPorts::output);
                    [Some(name), logical].into_iter().flatten().map(move |pin| {
                        (
                            pin,
                            PinExit {
                                delay,
                                inside: inside.clone(),
                            },
                        )
                    })
                })
                .collect()
        })
        .collect()
}

/// The output wires of each fractured LUT in `tile` as `[wide, narrow]`.
fn lut_outputs(ctx: &Context, tile: i32) -> impl Iterator<Item = [i32; 2]> + '_ {
    let chipdb = ctx.chipdb();
    let device = ctx.device();
    let facts = device.tile(chipdb, tile);
    let bels = chipdb.bels_of_type(chipdb.tile_type_index(tile));
    let output = |bel: i32, name: Option<IdString>| {
        let mut pins = bels[bel as usize].pins.get().iter();
        pins.find(|pin| Some(IdString(pin.name())) == name)
            .map(|pin| pin.wire())
    };
    facts.lut_pairs().filter_map(move |[wide, narrow]| {
        let ports = device.ports_of(facts.bels[narrow as usize].lut.as_ref()?);
        Some([
            output(wide, Some(ports.output()))?,
            output(narrow, ports.lower_output())?,
        ])
    })
}

/// The arc delay refinement charges in its move cost and gives to its timing session:
/// [`Context::predict_arc_delay`], plus the exit delay when it is on.
pub(super) struct ArcDelays {
    pub(super) exits: Option<ExitDelays>,
}

impl ArcDelays {
    pub(super) fn predict(&self, ctx: &Context, net: NetId, user: CellPin) -> DelayT {
        let exit = self
            .exits
            .as_ref()
            .map_or(0, |exits| exits.arc_delay(ctx, net, user));
        ctx.predict_arc_delay(net, user) + exit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const NARROW: i32 = 0;
    const WIDE: i32 = 1;
    const MUX: i32 = 2;

    #[rstest]
    #[case::equal(20, 20, true, false)]
    #[case::different(202, 209, true, true)]
    #[case::different_into_a_flip_flop(202, 209, false, false)]
    fn only_an_output_mux_tells_the_lut_outputs_apart(
        #[case] narrow_ps: DelayT,
        #[case] wide_ps: DelayT,
        #[case] leaves_site: bool,
        #[case] expected: bool,
    ) {
        let into_mux = |delay| {
            vec![SitePip {
                dst: MUX,
                variant: 0,
                delay,
            }]
        };
        let pips = TileSitePips {
            downhill: FxHashMap::from_iter([
                (NARROW, into_mux(narrow_ps)),
                (WIDE, into_mux(wide_ps)),
            ]),
            exits: leaves_site.then_some(MUX).into_iter().collect(),
        };
        assert_eq!(pips.mux_tells_apart([WIDE, NARROW]), expected);
    }

    #[test]
    fn a_chipdb_without_sites_is_refused() {
        let ctx = crate::context::example_context();
        let error = ExitDelays::build(&ctx).err().expect("example has no sites");
        assert!(matches!(error, ExitDelayError::NoSites { .. }), "{error}");
    }
}
