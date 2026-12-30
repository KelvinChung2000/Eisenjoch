use std::collections::HashMap;
use std::path::Path;

use num_bigint::BigUint;

use super::construction::Elaborated;
use super::source::Files;
use super::Complaint;
use crate::cell::Setting;
use crate::fold::Roots;
use crate::netlist::{Driver, Instance, Net, NetlistModule, Parameter, ParameterValue, Signal};
use crate::target::{LutCost, LutLibrary, Picoseconds};
use crate::technology::{BlackBoxes, KnownCell, LutSites, NetKind, Pin};
use crate::view::Constant;

/// The `$lut` of one size, as the map file builds it.
struct Lut {
    area: f64,
    /// The delay from each bit of `A`, with the nets on the path.
    delays: Vec<Picoseconds>,
}

/// The longest delay from each bit of `A`, or `None` without a path.
type Arrivals = Vec<Option<Picoseconds>>;

/// The costs of the LUTs, and the BELs that hold the largest one.
pub(super) fn read(
    files: &Files,
    elaborated: &Elaborated,
    cells: BlackBoxes<'_>,
    nets: NetKind,
) -> Result<(LutLibrary, LutSites), Complaint> {
    let mut luts: Vec<Lut> = Vec::new();
    for module in &elaborated.shapes {
        let lut = Lut::of(&files.map, module, &luts, cells, nets)?;
        luts.push(lut);
    }
    let costs = (1..).zip(luts).map(|(inputs, lut)| {
        let area = lut.area as u32;
        #[expect(
            clippy::float_cmp,
            reason = "the area is a whole number only if the cast loses nothing"
        )]
        match f64::from(area) == lut.area {
            true => Ok(LutCost {
                area,
                delays: lut.delays,
            }),
            false => Err(Complaint::LutArea {
                inputs,
                area: lut.area,
            }),
        }
    });
    let costs = costs.collect::<Result<Vec<_>, _>>()?;
    let library = LutLibrary::try_from(costs)?;
    let sites = sites(files, elaborated, &library, cells)?;
    Ok((library, sites))
}

/// The BELs of the largest cell that is a `$lut` without another cell.
fn sites(
    files: &Files,
    elaborated: &Elaborated,
    library: &LutLibrary,
    cells: BlackBoxes<'_>,
) -> Result<LutSites, Complaint> {
    let sized = (1..).zip(&elaborated.shapes);
    let alone = sized.filter_map(|(inputs, module)| match module.instances.as_slice() {
        [(instance, _)] => Some((inputs, &instance.module, cells.facts.get(&instance.module)?)),
        _ => None,
    });
    let (inputs, cell, facts) = alone.last().ok_or_else(|| Complaint::NoLutCell {
        map: files.map.clone(),
    })?;
    match (&facts.place, facts.net_delays) {
        (Some(place), Some(_)) => Ok(LutSites {
            bel: place.bel.clone(),
            bels: place.count,
            area: library.cost(inputs).area.into(),
        }),
        _ => Err(Complaint::NoNetDelay { cell: cell.clone() }),
    }
}

impl Lut {
    fn of(
        map: &Path,
        module: &NetlistModule,
        smaller: &[Self],
        cells: BlackBoxes<'_>,
        nets: NetKind,
    ) -> Result<Self, Complaint> {
        let inputs = smaller.len() + 1;
        let structure = || Complaint::LutStructure {
            map: map.to_owned(),
            inputs,
        };
        let roots = Roots::of(module).map_err(|Signal(_)| structure())?;
        let mut paths = Paths {
            map,
            module,
            roots,
            smaller,
            cells,
            nets,
            known: HashMap::new(),
        };
        let mut area = 0.0;
        for (instance, _) in &module.instances {
            area += if let Some(lut) = paths.nested(instance) {
                lut.area
            } else {
                let facts = cells.facts.get(&instance.module);
                facts.ok_or_else(structure)?.area
            };
        }
        let arrivals = paths.to(module.outputs[0].bits[0])?;
        let delays = arrivals
            .into_iter()
            .enumerate()
            .map(|(input, delay)| delay.ok_or(Complaint::LutWithoutPath { inputs, input }));
        Ok(Self {
            area,
            delays: delays.collect::<Result<_, _>>()?,
        })
    }
}

/// The paths through the cells of a `$lut`.
struct Paths<'t> {
    map: &'t Path,
    module: &'t NetlistModule,
    roots: Roots,
    /// The LUTs with fewer inputs, from 1 input on.
    smaller: &'t [Lut],
    cells: BlackBoxes<'t>,
    nets: NetKind,
    /// The nets that the search has visited, without arrivals before it leaves them.
    known: HashMap<Signal, Option<Arrivals>>,
}

impl<'t> Paths<'t> {
    fn structure(&self) -> Complaint {
        Complaint::LutStructure {
            map: self.map.to_owned(),
            inputs: self.smaller.len() + 1,
        }
    }

    fn nested(&self, instance: &Instance) -> Option<&'t Lut> {
        if instance.module != KnownCell::Lut.name() {
            return None;
        }
        let (_, address) = instance.inputs.first()?;
        self.smaller.get(address.len().checked_sub(1)?)
    }

    fn to(&mut self, net: Net) -> Result<Arrivals, Complaint> {
        let none = vec![None; self.smaller.len() + 1];
        let Net::Signal(signal) = self.roots.root(net) else {
            return Ok(none);
        };
        if let Some(known) = self.known.get(&signal) {
            return known.clone().ok_or_else(|| self.structure());
        }
        self.known.insert(signal, None);
        let mut arrivals = none;
        match self.module.driver(signal) {
            Driver::Undriven => {}
            Driver::Input { bit, .. } => arrivals[bit] = Some(Picoseconds(0)),
            Driver::Instance {
                instance,
                port,
                bit,
            } => {
                let (instance, _) = &self.module.instances[instance];
                for (input, delay) in self.through(instance, port, bit)? {
                    for (longest, before) in arrivals.iter_mut().zip(self.to(input)?) {
                        *longest = (*longest).max(before.map(|before| before + delay));
                    }
                }
            }
            Driver::Net(_) | Driver::Node { .. } => return Err(self.structure()),
        }
        self.known.insert(signal, Some(arrivals.clone()));
        Ok(arrivals)
    }

    /// The nets at the inputs of an instance with a path to one bit of an output, and the
    /// delays of these paths.
    fn through(
        &self,
        instance: &'t Instance,
        port: usize,
        bit: usize,
    ) -> Result<Vec<(Net, Picoseconds)>, Complaint> {
        if let Some(lut) = self.nested(instance) {
            let (_, address) = &instance.inputs[0];
            let address = address.iter().copied();
            return Ok(address.zip(lut.delays.iter().copied()).collect());
        }
        let cell = || instance.module.clone();
        let timing = self.cells.timing.get(&instance.module);
        let timing = timing.ok_or_else(|| Complaint::LutWithoutDelays { cell: cell() })?;
        let parameters = instance.parameters.iter().map(setting);
        let parameters: Vec<_> = parameters.collect();
        let delays = timing.with(&parameters, self.nets);
        let delays = delays.map_err(|parameter| Complaint::LutWithoutParameter {
            cell: cell(),
            parameter: parameter.to_owned(),
        })?;
        let bits_of = |pin: &Pin, width: usize| {
            pin.bits(width as u32)
                .ok_or_else(|| Complaint::LutWithoutBit {
                    cell: cell(),
                    port: pin.port.clone(),
                })
        };
        let (output, outputs) = &instance.outputs[port];
        let mut nets = Vec::new();
        for (from, to, delay) in delays.paths_to(output) {
            if !bits_of(to, outputs.len())?.contains(&(bit as u32)) {
                continue;
            }
            let mut inputs = instance.inputs.iter();
            let input = inputs.find(|(name, _)| *name == from.port);
            let Some((_, input)) = input else { continue };
            let bits = bits_of(from, input.len())?;
            nets.extend(bits.map(|bit| (input[bit as usize], delay)));
        }
        Ok(nets)
    }
}

fn setting(parameter: &Parameter) -> (String, Setting) {
    let setting = match &parameter.value {
        ParameterValue::Integer(bits) => {
            let mut value = BigUint::ZERO;
            for (bit, is_set) in (0..).zip(bits) {
                value.set_bit(bit, *is_set);
            }
            Setting::Integer(Constant::new(bits.len() as u32, &value))
        }
        ParameterValue::Text(text) => Setting::Text(text.clone()),
    };
    (parameter.name.clone(), setting)
}
