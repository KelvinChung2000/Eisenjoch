use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Add;

use super::source::{ChainPorts, Files};
use super::{Chain, Complaint};
use crate::fold::Roots;
use crate::lower::holds_memory;
use crate::netlist::{Bits, Cell, Driver, Instance, Net, NetlistModule, Port, WordOperator};
use crate::target::{Blocks, Footprint, Missing};
use crate::technology::elaboration::{module_with, place_of, Instantiation, Sources};
use crate::technology::{BlackBox, KnownCell, Link, MapFile, NamedBels, TechnologyMap};
use crate::{Error, TechnologyError};

const TOP: &str = "eisenjoch_constructions";

/// What the elaboration of a cell and its map file shows.
#[derive(Debug)]
pub(super) struct Construction {
    pub(super) holds_memory: bool,
    pub(super) multiplies: bool,
    /// The real cells of each shape.
    pub(super) shapes: Vec<Occupancy>,
    pub(super) chain: Option<Chain>,
}

/// The sum over the real cells that a map file instantiates for a shape.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Occupancy {
    area: f64,
    /// The part of the area that needs LUT BELs with one of the pins.
    memory_area: f64,
    pub(super) lut_pins: BTreeSet<String>,
    /// The number of BELs of each type.
    pub(super) bels: BTreeMap<String, u64>,
}

impl Construction {
    pub(super) fn of(
        files: &Files,
        elaborated: &Elaborated,
        black_boxes: &BTreeMap<String, BlackBox>,
    ) -> Result<Self, Complaint> {
        let ports = files.chain_ports()?;
        let function = &elaborated.function;
        let mut occupancies = Vec::new();
        let mut chain: Option<Chain> = None;
        for (shape, module) in files.entry.shapes.iter().zip(&elaborated.shapes) {
            let instances = module.instances.iter().enumerate();
            let real = instances.filter_map(|(place, (instance, _))| {
                Some(RealCell {
                    place,
                    instance,
                    facts: black_boxes.get(&instance.module)?,
                })
            });
            let real: Vec<_> = real.collect();
            if real.is_empty() {
                return Err(Complaint::NoRealCell {
                    map: files.map.clone(),
                    shape: shape.to_string(),
                });
            }
            occupancies.push(Occupancy::of(&real));
            let Some(ports) = ports else { continue };
            let link = link(module, &real, ports).ok_or_else(|| Complaint::LooseChain {
                input: ports.input.to_owned(),
                output: ports.output.to_owned(),
                map: files.map.clone(),
            })?;
            match &chain {
                Some(chain) if chain.link != link => {
                    return Err(Complaint::UnevenChains {
                        map: files.map.clone(),
                    })
                }
                Some(_) => {}
                None => {
                    chain = Some(Chain {
                        output: ports.output.to_owned(),
                        input: ports.input.to_owned(),
                        link,
                    });
                }
            }
        }
        let roots = Roots::of(function).ok();
        Ok(Self {
            holds_memory: roots
                .as_ref()
                .is_some_and(|roots| holds_memory(function, roots)),
            multiplies: roots.is_some_and(|roots| multiplies(function, &roots)),
            shapes: occupancies,
            chain,
        })
    }

    /// Whether the BELs of the cell are blocks that a device has few of.
    pub(super) fn takes_blocks(&self) -> bool {
        self.multiplies || self.holds_memory
    }

    /// What a device lacks for the cell, if it `lacks` a BEL.
    pub(super) fn missing(&self, lacks: impl Fn(&str) -> bool) -> Option<Missing> {
        let mut bels = BTreeSet::new();
        let mut shapes = BTreeSet::new();
        for (at, shape) in self.shapes.iter().enumerate() {
            for bel in shape.bels.keys().filter(|bel| lacks(bel)) {
                bels.insert(bel.clone());
                shapes.insert(at);
            }
        }
        (!shapes.is_empty()).then_some(Missing {
            bels,
            is_whole_cell: shapes.len() == self.shapes.len(),
            shapes,
        })
    }
}

/// Whether a module has the product of two variables.
fn multiplies(module: &NetlistModule, roots: &Roots) -> bool {
    let varies = |bits: &Bits| {
        let mut bits = bits.iter();
        bits.any(|bit| matches!(roots.root(*bit), Net::Signal(_)))
    };
    module.nodes.iter().any(|node| match &node.cell {
        Cell::Word {
            operator: WordOperator::Multiply,
            a,
            b,
        } => varies(a) && varies(b),
        _ => false,
    })
}

/// The modules of a cell.
pub(super) struct Elaborated {
    /// The module of the function file, in the first shape.
    function: NetlistModule,
    /// The module of the map file, in each shape.
    pub(super) shapes: Vec<NetlistModule>,
}

impl Elaborated {
    /// Elaborates the function file of each cell, and its map file for each shape, in one
    /// design. The options of the cells have their default values.
    pub(super) fn all(
        cells: &[Files],
        map: &TechnologyMap,
        black_boxes: &MapFile,
    ) -> Result<Vec<Self>, TechnologyError> {
        let modules = elaborated(cells, map, black_boxes)
            .map_err(|error| TechnologyError::Elaboration(Box::new(error)))?;
        let mut modules = modules.into_iter();
        let mut next = || modules.next().expect("each cell has its modules");
        let cells = cells.iter().map(|files| Self {
            function: next(),
            shapes: files.entry.shapes.iter().map(|_| next()).collect(),
        });
        Ok(cells.collect())
    }

    /// Whether a known cell has the interface that the passes write.
    fn has_interface(module: &NetlistModule, known: KnownCell, width: usize) -> bool {
        let has_one = |ports: &[Port], name: &str, width: usize| matches!(ports, [port] if port.name == name && port.bits.len() == width);
        has_one(&module.inputs, known.input(), width) && has_one(&module.outputs, known.output(), 1)
    }

    pub(super) fn function_fits(&self, known: KnownCell) -> bool {
        Self::has_interface(&self.function, known, 1)
    }

    /// The same for the map file. The input of a LUT gets wider from shape to shape.
    pub(super) fn map_fits(&self, known: KnownCell) -> bool {
        (1..)
            .zip(&self.shapes)
            .all(|(width, module)| Self::has_interface(module, known, width))
    }
}

/// The module of each function file, which the modules of the shapes in the map file follow.
fn elaborated(
    cells: &[Files],
    map: &TechnologyMap,
    black_boxes: &MapFile,
) -> Result<Vec<NetlistModule>, Error> {
    let symbols = (0..cells.len()).map(|place| format!("eisenjoch_function_{place}"));
    let symbols: Vec<_> = symbols.collect();
    let mut functions: BTreeMap<_, (&MapFile, Vec<_>)> = BTreeMap::new();
    for (
        Files {
            function, header, ..
        },
        symbol,
    ) in cells.iter().zip(&symbols)
    {
        let known = functions.entry(&function.path);
        let (_, names) = known.or_insert_with(|| (function, Vec::new()));
        names.push((header, symbol.as_str()));
    }
    let functions = functions.into_values();
    let functions = functions.map(|(file, names)| file.text_with_names(names.into_iter()));
    let sources = Sources::new(black_boxes, map.texts().chain(functions));
    let sources = sources.map_err(|source| Error::Temporary {
        path: std::env::temp_dir(),
        source,
    })?;

    let instances = cells.iter().zip(&symbols).flat_map(|(files, symbol)| {
        let shapes = &files.entry.shapes;
        let template = map.template(&files.name, &files.map);
        let function = (symbol, &files.header, files.settings(&shapes[0]));
        let shapes = shapes.iter().map(|shape| files.settings(shape));
        let shapes = shapes.map(|settings| (&template.symbol, &template.header, settings));
        std::iter::once(function).chain(shapes)
    });
    let instances = instances.map(|(module, header, parameters)| Instantiation {
        module,
        ports: &header.ports,
        parameters,
    });
    let instances: Vec<_> = instances.collect();
    let netlist = sources.elaborate(TOP, &module_with(TOP, &instances))?;
    let modules = netlist.modules.into_iter();
    let modules = modules.filter_map(|module| Some((place_of(&module.name)?, module)));
    let mut modules: HashMap<_, _> = modules.collect();
    let modules = (0..instances.len()).map(|place| {
        let module = modules.remove(&place);
        module.expect("sv-elab keeps the modules of the instances")
    });
    Ok(modules.collect())
}

/// An instance of a cell of the cell file.
struct RealCell<'m> {
    place: usize,
    instance: &'m Instance,
    facts: &'m BlackBox,
}

impl Occupancy {
    fn of(cells: &[RealCell<'_>]) -> Self {
        let mut sum = Self::default();
        for RealCell { facts, .. } in cells {
            sum.area += facts.area;
            if let Some(pin) = &facts.lut_pin {
                sum.memory_area += facts.area;
                sum.lut_pins.insert(pin.clone());
            }
            if let Some(place) = &facts.place {
                *sum.bels.entry(place.bel.clone()).or_default() += place.count;
            }
        }
        sum
    }

    /// The footprint, with the BELs as blocks if the cell has the ones that `blocks` counts.
    pub(super) fn footprint(&self, blocks: Option<&NamedBels>) -> Footprint {
        let blocks = blocks.into_iter().flat_map(|blocks| {
            let bels = self.bels.iter();
            bels.map(|(bel, count)| blocks.blocks(bel, *count))
        });
        Footprint {
            area: self.area,
            memory_area: self.memory_area,
            blocks: blocks.fold(Blocks::NONE, Blocks::add),
        }
    }
}

/// The pins of the BEL that the ports of a chain become. One real cell takes both ports.
fn link(module: &NetlistModule, cells: &[RealCell<'_>], ports: ChainPorts<'_>) -> Option<Link> {
    let roots = Roots::of(module).ok()?;
    let driver = |net: &Net| match roots.root(*net) {
        Net::Signal(signal) => Some(module.driver(signal)),
        Net::Constant(_) => None,
    };
    let mut inputs = module.inputs.iter();
    let input = inputs.position(|port| port.name == ports.input)?;
    let mut outputs = module.outputs.iter();
    let output = outputs.find(|port| port.name == ports.output)?;
    cells.iter().find_map(|cell| {
        let place = cell.facts.place.as_ref()?;
        let mut inputs = cell.instance.inputs.iter();
        let input = inputs.find_map(|(name, nets)| {
            let pin = place.chain_inputs.get(name)?;
            let mut drivers = nets.iter().filter_map(driver);
            drivers
                .any(|driver| matches!(driver, Driver::Input { port, .. } if port == input))
                .then_some(pin)
        })?;
        let mut drivers = output.bits.iter().filter_map(driver);
        let output = drivers.find_map(|driver| match driver {
            Driver::Instance { instance, port, .. } if instance == cell.place => {
                let (name, _) = &cell.instance.outputs[port];
                place.chain_outputs.get(name)
            }
            _ => None,
        })?;
        Some(Link {
            bel: place.bel.clone(),
            output: output.clone(),
            input: input.clone(),
        })
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;

    use super::*;
    use crate::Technology;

    const MANIFEST: &str = concat!(
        "black_boxes = \"cells.v\"\n",
        "timing = \"",
        env!("CARGO_MANIFEST_DIR"),
        "/tests/technologies/ice40/timing.sdf\"\n",
        "[cells.cell]\n",
        "function = \"cell.v\"\n",
        "map = \"map.v\"\n",
        "shapes = [{ KIND = 1 }]\n",
        "[cells.lut]\n",
        "function = \"",
        env!("CARGO_MANIFEST_DIR"),
        "/technologies/common/lut.v\"\n",
        "map = \"",
        env!("CARGO_MANIFEST_DIR"),
        "/tests/technologies/one-of-each/lut_map.v\"\n",
        "shapes = [{ WIDTH = 1 }, { WIDTH = 2 }]\n",
    );

    const BLACK_BOXES: &str = "
        (* blackbox, area = 1, bel = \"LUT4\", net_delay = 0 *)
        module LUT4 #(parameter INIT = 0) (input I0, I1, I2, I3, output O); endmodule
        (* blackbox *) module FREE (input A, output Y); endmodule
        (* blackbox, area = 1.5 *) module LOGIC (input A, output Y); endmodule
        (* blackbox, area = 2, lut_pin = \"WE\" *) module RAM (input A, output Y); endmodule
        (* blackbox, bel = \"BLOCK\" *) module HALF (input A, output Y); endmodule
        (* blackbox, bel = \"BLOCK\", bels = 2 *) module WHOLE (input A, output Y); endmodule
        (* blackbox, area = 1, bel = \"CARRY\" *) module CARRY (input A, output Y); endmodule
    ";

    #[rstest]
    #[case::no_attribute("FREE a (A, Y);", 0.0, 0.0, None, &[])]
    #[case::sum("wire b; LOGIC a (A, b); LOGIC c (b, Y);", 3.0, 0.0, None, &[])]
    #[case::part_with_pin("wire b; RAM a (A, b); LOGIC c (b, Y);", 3.5, 2.0, Some("WE"), &[])]
    #[case::bels("wire b; WHOLE a (A, b); HALF c (b, Y);", 0.0, 0.0, None, &[("BLOCK", 3)])]
    #[case::two_types(
        "wire b; CARRY a (A, b); HALF c (b, Y);",
        1.0,
        0.0,
        None,
        &[("BLOCK", 1), ("CARRY", 1)]
    )]
    #[case::generic_cell("wire b; \\$_NOT_ a (A, b); LOGIC c (b, Y);", 1.5, 0.0, None, &[])]
    #[case::shape("if (KIND) LOGIC a (A, Y); else RAM a (A, Y);", 1.5, 0.0, None, &[])]
    #[case::default_option("if (USED) LOGIC a (A, Y); else FREE a (A, Y);", 0.0, 0.0, None, &[])]
    #[ignore = "requires EISENJOCH_SV_ELAB"]
    fn a_shape_takes_what_its_real_cells_take(
        #[case] map: &str,
        #[case] area: f64,
        #[case] memory_area: f64,
        #[case] lut_pin: Option<&str>,
        #[case] bels: &[(&str, u64)],
    ) {
        let map = format!(
            "module \\$cell #(parameter KIND = 0, USED = 0) (input A, output Y); {map} endmodule"
        );
        let function = "module \\$cell #(parameter KIND = 0) (input USED, input A, output Y);
            assign Y = A; endmodule";
        let directory = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("technology.toml", MANIFEST),
            ("cells.v", BLACK_BOXES),
            ("cell.v", function),
            ("map.v", &map),
        ] {
            fs::write(directory.path().join(name), text).unwrap();
        }
        let technology = Technology::load(directory.path()).unwrap();
        let bels = bels.iter().map(|(bel, count)| (bel.to_string(), *count));
        let expected = Occupancy {
            area,
            memory_area,
            lut_pins: lut_pin.into_iter().map(str::to_owned).collect(),
            bels: bels.collect(),
        };
        let [source] = technology.cells.sources.as_slice() else {
            panic!("the technology has one cell")
        };
        assert_eq!(source.construction.shapes, [expected]);
    }
}
