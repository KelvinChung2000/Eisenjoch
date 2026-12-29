pub(super) mod elaboration;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use elaboration::{elaborate, literal, module_name, name_inside, stand_in, Elaborated};

use super::body::Body;

use crate::cell::{Cell, Declarations, Setting};
use crate::context::OwnedModule;
use crate::operation::Operation;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::rewrite_module;
use crate::technology::elaboration::Sources;
use crate::technology::template::{Special, Template};
use crate::technology::{Technology, TechnologyMap};
use crate::view::{Design, HwModule, OpKind};
use crate::wiring::Bit;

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
            let known: Vec<_> = maps.map(|(name, _)| name.clone()).collect();
            return Err(SetupError::UnknownMap {
                name: map,
                known: known.join(", "),
            });
        }
        Ok(Self { technology, map })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        Templates::new(&self.technology, &self.map)?.replace_cells(&design)
    }
}

/// The templates of a map, with those that the cells of designs in one context took.
pub(super) struct Templates<'t> {
    map: &'t TechnologyMap,
    sources: Sources,
    replacements: Replacements,
}

impl<'t> Templates<'t> {
    pub(super) fn new(technology: &'t Technology, map: &str) -> Result<Self, PassFailure> {
        let map = &technology.maps[map];
        Ok(Self {
            map,
            sources: Sources::new(&technology.black_boxes, map.texts())?,
            replacements: HashMap::new(),
        })
    }

    pub(super) fn replace_cells(&mut self, design: &Design<'_>) -> Result<(), PassFailure> {
        let Self {
            map,
            sources,
            replacements,
        } = self;
        let mut declarations = Declarations::of(design);
        for _ in 0..MAX_ROUNDS {
            let cells = mappable_cells(design, &declarations, map);
            elaborate_new(design, map, sources, &cells, replacements)?;
            if !inline(&mut declarations, cells, replacements) {
                declarations.remove_unused(|module| {
                    let mut templates = map.templates.iter();
                    templates.any(|template| template.maps(module))
                });
                return Ok(());
            }
        }
        let cells = mappable_cells(design, &declarations, map);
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
        binary(&bits.into_iter().flatten().collect::<Vec<_>>())
    };
    match special {
        Special::CellType => literal(&Setting::Text(cell.module.clone())),
        Special::ConstantMask(port) => bits(port, &|bit| match bit {
            Some(_) => '1',
            None => '0',
        }),
        Special::ConstantValue(port) => bits(port, &digit),
    }
}

fn digit(bit: Option<bool>) -> char {
    match bit {
        Some(true) => '1',
        Some(false) => '0',
        None => 'x',
    }
}

/// The literal of `bits`, which has the least significant one first.
fn binary(bits: &[char]) -> String {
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
            .enumerate()
            .map(|(index, (key, template, _))| {
                let text = stand_in(&module_name(index), key, template);
                (text, *template)
            })
            .collect();
        let Elaborated { text, is_taken } = elaborate(sources, &requests)?;
        let elaborated = Rc::new(design.parse(&text));
        for (index, (key, _, candidates)) in attempts.into_iter().enumerate() {
            match is_taken[index] {
                true => {
                    let replacement = Replacement {
                        design: Rc::clone(&elaborated),
                        module: module_name(index),
                    };
                    replacements.insert(key, Some(replacement));
                }
                false => waiting.push((key, candidates)),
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
                let body = bodies.entry(ptr::from_ref(replacement)).or_insert_with(|| {
                    Body::of(&replacement.design, &replacement.module, declarations)
                });
                rewriter.insert_before(cell.operation, cell.operation);
                let rename = |name: &str| name_inside(cell.name, name);
                let values = body.place(rewriter, cell.operation.operands(), rename);
                unsafe { rewriter.replace_results(cell.operation, &values) };
                has_changed = true;
            }
        });
    }
    has_changed
}
