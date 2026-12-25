mod elaboration;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use elaboration::{literal, module_name, name_inside, Sources, Verdict};

use crate::cell::{Cell, Declarations, Setting};
use crate::context::OwnedModule;
use crate::lower::lower;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::template::{Special, Template};
use crate::technology::{Technology, TechnologyMap};
use crate::view::{Design, Direction, HwModule, OpKind, Register};
use crate::wiring::Bit;
use crate::Error;

/// A template can leave cells that another template maps, but not without end.
const MAX_ROUNDS: usize = 100;

/// Replaces each cell that a template of the technology matches by the elaborated
/// template, as `techmap` of Yosys does, until no cell has a template. A cell that
/// every template refuses stays.
#[derive(Clone)]
pub(super) struct Techmap {
    technology: Arc<Technology>,
    map: String,
}

impl Pass for Techmap {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "techmap";
    const SUMMARY: &'static str = "Replace cells by the templates of a map of the technology";
    const OPTION: Option<&'static str> = Some("map");

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        let technology = setup.technology()?;
        let map = setup.option().to_owned();
        if !technology.maps.contains_key(&map) {
            let maps = technology.maps.iter();
            let written = maps.filter(|(_, map)| !map.files.is_empty());
            let known: Vec<_> = written.map(|(name, _)| name.clone()).collect();
            return Err(SetupError::UnknownMap {
                name: map,
                known: known.join(", "),
            });
        }
        Ok(Self { technology, map })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let map = &self.technology.maps[&self.map];
        let sources = Sources::new(&self.technology, map).map_err(|source| {
            PassFailure::from(Error::Temporary {
                path: std::env::temp_dir(),
                source,
            })
        })?;
        let mut declarations = Declarations::of(&design);
        let mut replacements = HashMap::new();
        for _ in 0..MAX_ROUNDS {
            let cells = mappable_cells(&design, &declarations, map);
            elaborate_new(&design, map, &sources, &cells, &mut replacements)?;
            if !inline(&mut declarations, cells, &replacements) {
                declarations.remove_unused(|module| {
                    let mut templates = map.templates.iter();
                    templates.any(|template| template.maps(module))
                });
                return Ok(());
            }
        }
        let cells = mappable_cells(&design, &declarations, map);
        let endless = cells.iter().find(|cell| replacements[&cell.key].is_some());
        Err(PassFailure::EndlessTemplates {
            cell: endless.map_or_else(String::new, |cell| cell.key.cell_type.clone()),
        })
    }
}

/// Everything that the elaboration of a template can depend on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CellKey {
    cell_type: String,
    inputs: Vec<(String, u32)>,
    outputs: Vec<(String, u32)>,
    parameters: Vec<(String, Setting)>,
    /// The `_TECHMAP_*` parameters of all templates for the cell, as Verilog literals.
    surroundings: BTreeMap<String, String>,
}

struct MappableCell<'m> {
    module: HwModule<'m>,
    operation: Operation<'m>,
    name: &'m str,
    key: CellKey,
}

fn mappable_cells<'m>(
    design: &Design<'m>,
    declarations: &Declarations<'m>,
    map: &TechnologyMap,
) -> Vec<MappableCell<'m>> {
    let cells = design.modules().flat_map(|module| {
        let operations = module.operation().body();
        operations.map(move |operation| (module, operation))
    });
    let cells = cells.filter_map(|(module, operation)| {
        let cell = declarations.cell(operation)?;
        let Some(OpKind::Instance { name, .. }) = OpKind::read(operation) else {
            return None;
        };
        Some(MappableCell {
            module,
            operation,
            name,
            key: CellKey::of(operation, &cell, map)?,
        })
    });
    cells.collect()
}

impl CellKey {
    /// `None` if no template has the type, the ports and the parameters of the cell.
    fn of<'m>(operation: Operation<'m>, cell: &Cell<'m>, map: &TechnologyMap) -> Option<Self> {
        let inputs = cell.inputs.iter();
        let mut key = Self {
            cell_type: cell.module.clone(),
            inputs: inputs
                .map(|(name, value)| (name.clone(), value.width(operation.api)))
                .collect(),
            outputs: cell.outputs.clone(),
            parameters: cell.parameters.clone(),
            surroundings: BTreeMap::new(),
        };
        let mut templates = key.templates(map).peekable();
        templates.peek()?;
        let specials = templates.flat_map(|template| &template.specials);
        let surroundings = specials
            .map(|(name, special)| (name.clone(), literal_of(operation, cell, special)))
            .collect();
        key.surroundings = surroundings;
        Some(key)
    }

    /// The templates for the cell, the one to try first at the start.
    fn templates<'t>(
        &'t self,
        map: &'t TechnologyMap,
    ) -> impl DoubleEndedIterator<Item = &'t Template> {
        let templates = map.templates.iter();
        templates.filter(|template| {
            let header = &template.header;
            let mut ports = self.inputs.iter().chain(&self.outputs);
            let mut parameters = self.parameters.iter();
            template.maps(&self.cell_type)
                && ports.all(|(name, _)| header.port(name).is_some())
                && parameters.all(|(name, _)| header.parameters.contains(name))
        })
    }
}

/// The Verilog literal of a parameter that a template takes from the surroundings of
/// the cell. A port that the cell does not connect is undefined.
fn literal_of<'m>(operation: Operation<'m>, cell: &Cell<'m>, special: &Special) -> String {
    let api = operation.api;
    let bits = |port: &str, digit: &dyn Fn(Option<bool>) -> char| {
        let input = cell.inputs.iter().find(|(name, _)| name == port);
        let bits = input.map(|(_, value)| Bit::all(api, *value).map(|bit| digit(bit.constant())));
        binary(bits.into_iter().flatten().collect())
    };
    match special {
        Special::CellType => literal(&Setting::Text(cell.module.clone())),
        Special::ConstantMask(port) => bits(port, &|bit| match bit {
            Some(_) => '1',
            None => '0',
        }),
        Special::ConstantValue(port) => bits(port, &digit),
        Special::WireInit(port) => {
            let mut nets = cell.outputs.iter().zip(operation.results());
            let net = nets.find(|((name, _), _)| name == port);
            let users = net.into_iter().flat_map(|(_, net)| net.users(api));
            let init = users.filter_map(Operation::initial_value).next();
            let width = net_width(cell, port);
            binary(vec![digit(init); width])
        }
    }
}

fn net_width(cell: &Cell<'_>, output: &str) -> usize {
    let port = cell.outputs.iter().find(|(name, _)| name == output);
    port.map_or(1, |(_, width)| *width as usize)
}

fn digit(bit: Option<bool>) -> char {
    match bit {
        Some(true) => '1',
        Some(false) => '0',
        None => 'x',
    }
}

/// The literal of `bits`, which has the least significant one first.
fn binary(bits: Vec<char>) -> String {
    if bits.is_empty() {
        return "1'bx".to_owned();
    }
    let digits: String = bits.iter().rev().collect();
    format!("{}'b{digits}", bits.len())
}

/// The elaborated template of a cell.
struct Replacement {
    design: Rc<OwnedModule>,
    module: String,
    remove_init: Vec<String>,
}

/// `None` for a cell that every template refuses.
type Replacements = HashMap<CellKey, Option<Replacement>>;

/// Elaborates the cells that `replacements` lacks. A cell whose template fails goes to
/// the next template with the next run.
fn elaborate_new(
    design: &Design<'_>,
    map: &TechnologyMap,
    sources: &Sources,
    cells: &[MappableCell<'_>],
    replacements: &mut Replacements,
) -> Result<(), PassFailure> {
    let new = cells.iter().map(|cell| &cell.key);
    let new = new.filter(|key| !replacements.contains_key(key));
    let new: HashSet<_> = new.collect();
    let mut waiting: Vec<_> = new
        .into_iter()
        .map(|key| (key.clone(), key.templates(map).rev().collect::<Vec<_>>()))
        .collect();
    waiting.sort_by_cached_key(|(key, _)| format!("{key:?}"));
    while !waiting.is_empty() {
        let mut attempts = Vec::new();
        for (key, mut candidates) in std::mem::take(&mut waiting) {
            match candidates.pop() {
                Some(template) => attempts.push((key, template, candidates)),
                None => {
                    replacements.insert(key, None);
                }
            }
        }
        if attempts.is_empty() {
            break;
        }
        let requests: Vec<_> = attempts
            .iter()
            .map(|(key, template, _)| (key, *template))
            .collect();
        let mut netlist = sources.elaborate(&requests)?;
        let mut verdicts = HashMap::new();
        for module in &netlist.modules {
            verdicts.insert(module.name.clone(), Verdict::of(module));
        }
        netlist
            .modules
            .retain(|module| verdicts[&module.name] != Verdict::Fails);
        let text =
            lower(netlist).map_err(|residues| PassFailure::from(Error::Residue(residues)))?;
        let elaborated = Rc::new(design.parse(&text));
        for (index, (key, template, candidates)) in attempts.into_iter().enumerate() {
            let module = module_name(index);
            match verdicts.remove(&module) {
                Some(Verdict::Fails) => waiting.push((key, candidates)),
                Some(Verdict::Maps { remove_init }) => {
                    let replacement = Replacement {
                        design: Rc::clone(&elaborated),
                        module,
                        remove_init,
                    };
                    replacements.insert(key, Some(replacement));
                }
                Some(Verdict::Variable(wire)) => {
                    return Err(PassFailure::VariableVerdict {
                        template: template.header.name.clone(),
                        wire,
                    })
                }
                None => unreachable!("sv-elab keeps `{module}`, which has `keep_hierarchy`"),
            }
        }
    }
    Ok(())
}

/// Puts the replacements in place of their cells. Returns whether there was one.
fn inline<'m>(
    declarations: &mut Declarations<'m>,
    cells: Vec<MappableCell<'m>>,
    replacements: &Replacements,
) -> bool {
    let mut bodies = HashMap::new();
    let mut has_changed = false;
    let mut cells = cells.into_iter().peekable();
    while let Some(first) = cells.peek() {
        let module = first.module;
        rewrite_module(module, |rewriter| {
            while let Some(cell) =
                cells.next_if(|cell| cell.module.operation() == module.operation())
            {
                let Some(replacement) = &replacements[&cell.key] else {
                    continue;
                };
                let body = bodies
                    .entry(ptr::from_ref(replacement))
                    .or_insert_with(|| Body::of(replacement, declarations));
                body.replace(rewriter, &cell);
                has_changed = true;
            }
        });
    }
    has_changed
}

/// The ops of a replacement, whose instances refer to declarations of the design.
struct Body<'r> {
    operations: Vec<(Operation<'r>, Option<String>)>,
    arguments: Vec<Value<'r>>,
    results: Vec<Value<'r>>,
    /// Which outputs of the cell lose the initial value of their net.
    removes_init: Vec<bool>,
}

impl<'r> Body<'r> {
    fn of(replacement: &'r Replacement, declarations: &mut Declarations<'_>) -> Self {
        let design = replacement.design.operation();
        let module = HwModule::defined_in(design)
            .find(|module| module.name() == replacement.module)
            .expect("the elaboration has a module for each cell");
        let declared: HashMap<_, _> = design
            .body()
            .filter_map(|operation| Some((operation.string(HwModule::SYMBOL)?, operation)))
            .collect();
        let ports = module.ports();
        let of = |direction| {
            let ports = ports.iter().filter(move |port| port.direction == direction);
            ports.map(|port| port.value).collect()
        };
        let outputs = ports
            .iter()
            .filter(|port| port.direction == Direction::Output);
        Self {
            arguments: of(Direction::Input),
            results: of(Direction::Output),
            removes_init: outputs
                .map(|port| replacement.remove_init.iter().any(|name| name == port.name))
                .collect(),
            operations: module
                .operation()
                .body()
                .filter(|operation| *operation != module.operation().block_terminator())
                .map(|operation| match OpKind::read(operation) {
                    Some(OpKind::Instance { module, .. }) => {
                        (operation, Some(declarations.adopt(declared[module])))
                    }
                    _ => (operation, None),
                })
                .collect(),
        }
    }

    fn replace<'m>(&self, rewriter: &mut Rewriter<'m>, cell: &MappableCell<'m>) {
        let api = rewriter.api();
        rewriter.insert_before(cell.operation, cell.operation);
        let arguments = self.arguments.iter().copied();
        let mut values: HashMap<Value<'r>, Value<'m>> =
            arguments.zip(cell.operation.operands()).collect();
        let mut copies = Vec::with_capacity(self.operations.len());
        for (operation, symbol) in &self.operations {
            let copy = rewriter.copy(*operation);
            values.extend(operation.results().into_iter().zip(copy.results()));
            let rename = |name: &str| name_inside(cell.name, name);
            match (OpKind::read(*operation), symbol) {
                (Some(OpKind::Instance { name, .. }), Some(symbol)) => {
                    rewriter.retarget(copy, &rename(name), symbol);
                }
                (
                    Some(OpKind::Register(Register {
                        name: Some(name), ..
                    })),
                    _,
                ) => {
                    rewriter.rename_register(copy, &rename(name));
                }
                _ => {}
            }
            copies.push((copy, operation.operands()));
        }
        for (copy, operands) in copies {
            for (index, operand) in operands.into_iter().enumerate() {
                copy.set_operand(index, values[&operand]);
            }
        }
        let results: Vec<_> = self.results.iter().map(|result| values[result]).collect();
        for (net, removes_init) in cell.operation.results().into_iter().zip(&self.removes_init) {
            if *removes_init {
                let users: Vec<_> = net.users(api).collect();
                for wire in users {
                    if wire.initial_value().is_some() {
                        unsafe { rewriter.replace(wire, net) };
                    }
                }
            }
        }
        unsafe { rewriter.replace_results(cell.operation, &results) };
    }
}
