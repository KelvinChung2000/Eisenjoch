//! The site inputs that BEL pins compete for, read from the [`SiteModel`] of each tile type.

use std::collections::BTreeSet;

use rustc_hash::FxHashMap;

use super::site_model::{SiteModel, SiteWire};
use super::site_router::{net_constant, SiteRouter};
use super::Context;
use crate::chipdb::BelId;
use crate::common::IdString;
use crate::netlist::{CellId, CellPin, NetId};

/// An input pin of the BELs of one bucket.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BucketPin {
    pub bucket: IdString,
    pub pin: IdString,
}

impl BucketPin {
    pub(crate) fn of(ctx: &Context, pin: CellPin) -> Self {
        Self {
            bucket: ctx.resolve_bucket(ctx.design.cell(pin.cell).cell_type),
            pin: pin.port,
        }
    }
}

/// Site inputs that `kinds` compete for. They are all that feed the pin `of`, and they are the
/// only inputs of the other kinds. AX to DX of an xc7 slice feed `SLICE_FFX.D`, and they are the
/// only inputs of the `CARRY4` DI pins and the wide mux selects.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InputPool {
    pub of: BucketPin,
    pub kinds: BTreeSet<BucketPin>,
}

/// A net that a pin of `kind` can only get through an input of the site `site` of `tile`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct InputNeed {
    pub tile: i32,
    pub site: u16,
    pub kind: BucketPin,
    pub net: NetId,
}

struct FedPin {
    kind: BucketPin,
    wire: SiteWire,
    inputs: Vec<SiteWire>,
}

/// The input pins of one BEL that site inputs feed.
struct FedBel {
    index: i32,
    site: u16,
    variant: u8,
    pins: Vec<FedPin>,
}

fn fed_bels(ctx: &Context, tile_type: i32, model: &SiteModel) -> Vec<FedBel> {
    let bels = ctx.chipdb().tile_type_by_index(tile_type).bels.get();
    let bucket = |index: i32| {
        let name = ctx.chipdb().constid_str(bels[index as usize].bel_type());
        ctx.id(name.expect("a BEL type has a constid string"))
    };
    model
        .logic_bels()
        .map(|(index, bel)| {
            let inputs = bel.pins.iter().filter(|pin| pin.is_input);
            let pins = inputs.map(|pin| FedPin {
                kind: BucketPin {
                    bucket: bucket(index),
                    pin: pin.name,
                },
                wire: pin.wire,
                inputs: model.wiring.inputs_reaching(pin.wire, bel.key.variant),
            });
            FedBel {
                index,
                site: bel.key.site,
                variant: bel.key.variant,
                pins: pins.filter(|pin| !pin.inputs.is_empty()).collect(),
            }
        })
        .collect()
}

/// The BELs of one site that can hold cells at the same time.
type SiteBels<'a> = Vec<&'a FedBel>;

fn site_configurations(bels: &[FedBel]) -> Vec<SiteBels<'_>> {
    let keys: BTreeSet<(u16, u8)> = bels.iter().map(|bel| (bel.site, bel.variant)).collect();
    keys.into_iter()
        .map(|(site, variant)| {
            let of_site = bels.iter().filter(|bel| bel.site == site);
            let together = of_site.filter(|bel| bel.variant == 0 || bel.variant == variant);
            together.collect()
        })
        .collect()
}

fn pins_of<'a>(bels: &SiteBels<'a>, kinds: &BTreeSet<BucketPin>) -> Vec<&'a FedPin> {
    let pins = bels.iter().flat_map(|bel| &bel.pins);
    pins.filter(|pin| kinds.contains(&pin.kind)).collect()
}

fn inputs_of(pins: &[&FedPin]) -> BTreeSet<SiteWire> {
    let inputs = pins.iter().flat_map(|pin| &pin.inputs);
    inputs.copied().collect()
}

/// The input pins of the BELs in the sites of a device.
pub struct SiteInputs<'a> {
    router: &'a SiteRouter,
    /// The BELs of each tile type, in index order.
    tile_types: Vec<Vec<FedBel>>,
}

impl<'a> SiteInputs<'a> {
    pub(super) fn new(ctx: &Context, router: &'a SiteRouter) -> Self {
        let fed = (0..ctx.chipdb().num_tile_types() as i32).map(|index| {
            let model = router.model_of_type(index);
            model.map_or_default(|model| fed_bels(ctx, index, model))
        });
        Self {
            router,
            tile_types: fed.collect(),
        }
    }

    fn bels_of(&self, ctx: &Context, tile: i32) -> &[FedBel] {
        &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize]
    }

    fn fed_bel(&self, ctx: &Context, bel: BelId) -> Option<&FedBel> {
        let bels = self.bels_of(ctx, bel.tile());
        let at = bels.binary_search_by_key(&bel.index(), |fed| fed.index);
        at.ok().map(|at| &bels[at])
    }

    /// The pools that cells using only pins of `kinds` can run out of: some site has more of
    /// those pins than inputs for them.
    pub fn pools(&self, kinds: &BTreeSet<BucketPin>) -> Vec<InputPool> {
        let tile_types = self.tile_types.iter();
        let sites: Vec<SiteBels> = tile_types
            .flat_map(|bels| site_configurations(bels))
            .collect();
        let mut pools: Vec<InputPool> = Vec::new();
        for &of in kinds {
            let fully_fed = |kind: &BucketPin| {
                sites.iter().all(|site| {
                    let inputs = inputs_of(&pins_of(site, &BTreeSet::from([*kind])));
                    inputs.is_subset(&inputs_of(&pins_of(site, &BTreeSet::from([of]))))
                })
            };
            let kinds: BTreeSet<BucketPin> = kinds.iter().copied().filter(fully_fed).collect();
            let contended = sites.iter().any(|site| {
                let pins = pins_of(site, &kinds);
                pins.len() > inputs_of(&pins).len()
            });
            if contended && pools.iter().all(|pool| pool.kinds != kinds) {
                pools.push(InputPool { of, kinds });
            }
        }
        pools
    }

    /// The nets that `cells` on these BELs can only get through a site input.
    pub fn needs(&self, ctx: &Context, cells: &[(CellId, BelId)]) -> BTreeSet<InputNeed> {
        let needs = self.needs_of_pins(ctx, cells).into_iter();
        needs.map(|(need, _)| need).collect()
    }

    /// The pins of `cell` on `bel` whose only site input another net of `cell` needs too.
    pub fn crowded_pins(&self, ctx: &Context, cell: CellId, bel: BelId) -> Vec<CellPin> {
        let needs = self.needs_of_pins(ctx, &[(cell, bel)]);
        let is_crowded = |(need, pin): &&(InputNeed, &FedPin)| {
            let mut others = needs.iter().filter(|(other, _)| other.net != need.net);
            pin.inputs.len() == 1 && others.any(|(_, other)| other.inputs == pin.inputs)
        };
        let crowded = needs.iter().filter(is_crowded);
        crowded
            .map(|(need, _)| CellPin::new(cell, need.kind.pin))
            .collect()
    }

    fn needs_of_pins(&self, ctx: &Context, cells: &[(CellId, BelId)]) -> Vec<(InputNeed, &FedPin)> {
        let drivers: FxHashMap<(i32, u16, NetId), SiteWire> = cells
            .iter()
            .flat_map(|&(cell, bel)| {
                let driven = self.router.driven_wires(ctx, cell, bel).into_iter();
                driven.map(move |(site, net, wire)| ((bel.tile(), site, net), wire))
            })
            .collect();
        let mut needs = Vec::new();
        for &(cell, bel) in cells {
            let Some(fed) = self.fed_bel(ctx, bel) else {
                continue;
            };
            let tile = bel.tile();
            let model = self.router.model(ctx, tile);
            let wiring = &model.expect("a fed BEL is in a site").wiring;
            for pin in &fed.pins {
                let net = ctx.design.cell(cell).port_net(pin.kind.pin);
                let Some(net) = net.filter(|&net| ctx.design.net(net).has_driver()) else {
                    continue;
                };
                let driver = drivers.get(&(tile, fed.site, net));
                let constant = net_constant(ctx, net);
                let reaching = wiring.wires_reaching(pin.wire, fed.variant);
                let inside = reaching.iter().any(|&wire| {
                    driver == Some(&wire)
                        || constant.is_some_and(|value| wiring.constant(wire) == Some(value))
                });
                if !inside {
                    let need = InputNeed {
                        tile,
                        site: fed.site,
                        kind: pin.kind,
                        net,
                    };
                    needs.push((need, pin));
                }
            }
        }
        needs
    }

    /// The inputs of `pool` that `tile` has left for the BELs still available in it.
    pub fn free(&self, ctx: &Context, tile: i32, pool: &InputPool) -> usize {
        let mut inputs: BTreeSet<SiteWire> = BTreeSet::new();
        let mut bound = Vec::new();
        for fed in self.bels_of(ctx, tile) {
            let bel = BelId::new(tile, fed.index);
            if let Some(cell) = ctx.conflicting_bel_cell(bel) {
                bound.push((cell, bel));
            } else if ctx.bel(bel).is_available() {
                let pins = fed.pins.iter().filter(|pin| pool.kinds.contains(&pin.kind));
                inputs.extend(pins.flat_map(|pin| &pin.inputs));
            }
        }
        let needs = self.needs_of_pins(ctx, &bound).into_iter();
        let taken: BTreeSet<(u16, NetId)> = needs
            .filter(|(_, pin)| pin.inputs.iter().any(|input| inputs.contains(input)))
            .map(|(need, _)| (need.site, need.net))
            .collect();
        inputs.len().saturating_sub(taken.len())
    }
}
