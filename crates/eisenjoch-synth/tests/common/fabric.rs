use eisenjoch_db::chipdb::fabric::{Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType};
use eisenjoch_db::chipdb::{ChipDb, FormatVersion};
use eisenjoch_db::netlist::PortType;

/// Plain BELs share tiles, so that a large device needs few of them.
const BELS_IN_A_TILE: usize = 100;

/// Dedicated wires between BELs of one type.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Links {
    pub output: &'static str,
    pub input: &'static str,
    /// The number of BELs in the longest chain.
    pub length: usize,
}

/// The BELs of one type in a small device.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bels {
    pub bel: &'static str,
    pub count: usize,
    pub pin: Option<&'static str>,
    pub links: Option<Links>,
}

impl Bels {
    pub(crate) const fn new(bel: &'static str, count: usize) -> Self {
        Self {
            bel,
            count,
            pin: None,
            links: None,
        }
    }

    pub(crate) const fn with_pin(self, pin: &'static str) -> Self {
        Self {
            pin: Some(pin),
            ..self
        }
    }

    pub(crate) const fn linked(
        self,
        output: &'static str,
        input: &'static str,
        length: usize,
    ) -> Self {
        let links = Some(Links {
            output,
            input,
            length,
        });
        Self { links, ..self }
    }

    /// A tile with `count` of the BELs. Each has an input wire and an output wire.
    fn tile(&self, count: usize) -> FabricTileType {
        let pin = |name: &str, wire, direction| FabricBelPin {
            name: name.to_owned(),
            wire,
            direction,
        };
        let bels = (0..count).map(|at| {
            let (input, output) = (2 * at, 2 * at + 1);
            let own = self.pin.map(|name| pin(name, input, PortType::In));
            let links = self.links.iter().flat_map(|links| {
                [
                    pin(links.input, input, PortType::In),
                    pin(links.output, output, PortType::Out),
                ]
            });
            FabricBel {
                name: format!("{}_{at}", self.bel),
                bel_type: self.bel.to_owned(),
                pins: own.into_iter().chain(links).collect(),
                ..FabricBel::default()
            }
        });
        let pips = (1..count).map(|at| FabricPip {
            source: 2 * at - 1,
            destination: 2 * at,
        });
        FabricTileType {
            name: format!("{}_{count}", self.bel),
            wires: (0..2 * count).map(|wire| format!("W{wire}")).collect(),
            pips: self.links.iter().flat_map(|_| pips.clone()).collect(),
            bels: bels.collect(),
        }
    }
}

/// The chip database of a device with one row of tiles.
pub(crate) fn database(bels: &[Bels]) -> ChipDb {
    let mut fabric = Fabric::default();
    let mut row = Vec::new();
    for bels in bels {
        let in_a_tile = bels.links.map_or(BELS_IN_A_TILE, |links| links.length);
        for (count, tiles) in [
            (in_a_tile, bels.count / in_a_tile),
            (bels.count % in_a_tile, 1),
        ] {
            if count > 0 && tiles > 0 {
                row.resize(row.len() + tiles, fabric.tile_types.len());
                fabric.tile_types.push(bels.tile(count));
            }
        }
    }
    fabric.grid = vec![row];
    load(&fabric)
}

pub(crate) fn load(fabric: &Fabric) -> ChipDb {
    ChipDb::from_bytes(&fabric.to_bytes(FormatVersion::V9)).expect("the fabric is a chip database")
}
