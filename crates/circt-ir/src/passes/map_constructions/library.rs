use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use num_bigint::BigUint;

use super::nets::Nets;
use super::operator::{Key, Site};
use super::stand_in::{stand_in, MAX_NETS};
use crate::cell::{Cell, Declarations};
use crate::context::{Context, Module};
use crate::logic::Network;
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::passes::body::Body;
use crate::passes::cover_luts::mapped;
use crate::passes::nets::Nets as Words;
use crate::passes::techmap::elaboration::{elaborate, module_name, name_inside, Elaborated};
use crate::passes::techmap::Templates;
use crate::passes::CLEAN_LOGIC;
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{Picoseconds, TargetCosts};
use crate::technology::constructions::{Constructions, Fact};
use crate::technology::elaboration::Sources;
use crate::technology::template::Template;
use crate::technology::Technology;
use crate::view::{Design, HwModule};

/// A map file can instantiate operators, but not without end.
const MAX_DEPTH: usize = 100;

/// An elaborated map file, built down to cells and logic.
struct Construction<'c> {
    design: Rc<Module<'c>>,
    module: String,
}

/// What a construction takes.
#[derive(Clone, Copy)]
struct Cost {
    area: f64,
    delay: Picoseconds,
}

/// Which of the map files that take an operator builds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Form {
    Smallest,
    Fastest,
}

struct Forms<'c> {
    smallest: Construction<'c>,
    fastest: Construction<'c>,
    /// How much later the smallest one settles.
    saving: Picoseconds,
}

impl<'c> Forms<'c> {
    /// Modules of `design` that no other one competes with have no costs.
    fn of(design: &Rc<Module<'c>>, modules: &[String], costs: &HashMap<String, Cost>) -> Self {
        let construction = |module: &String| Construction {
            design: Rc::clone(design),
            module: module.clone(),
        };
        if let [only] = modules {
            return Self {
                smallest: construction(only),
                fastest: construction(only),
                saving: Picoseconds(0),
            };
        }
        let by_area = |one: &Cost, other: &Cost| one.area.total_cmp(&other.area);
        let by_delay = |one: &Cost, other: &Cost| one.delay.cmp(&other.delay);
        let candidates = || modules.iter().map(|module| (module, &costs[module]));
        let smallest =
            candidates().min_by(|(_, a), (_, b)| by_area(a, b).then_with(|| by_delay(a, b)));
        let fastest =
            candidates().min_by(|(_, a), (_, b)| by_delay(a, b).then_with(|| by_area(a, b)));
        let [smallest, fastest] =
            [smallest, fastest].map(|form| form.expect("a map file takes the key"));
        Self {
            smallest: construction(smallest.0),
            fastest: construction(fastest.0),
            saving: smallest.1.delay.saturating_sub(fastest.1.delay),
        }
    }
}

/// The best map files for each key.
pub(super) struct Library<'c> {
    context: &'c Context<'c>,
    costs: &'c dyn TargetCosts,
    technology: &'c Technology,
    sources: Sources,
    cells: Templates<'c>,
    best: HashMap<Key, Forms<'c>>,
    depth: usize,
}

impl<'c> Library<'c> {
    pub(super) fn new(
        context: &'c Context<'c>,
        costs: &'c dyn TargetCosts,
        technology: &'c Technology,
    ) -> Result<Self, PassFailure> {
        let cells = &technology.maps["cells"];
        let chained: Vec<_> = technology.cells.links().map(|(cell, _)| cell).collect();
        let device = costs.device();
        let is_foreign =
            |cell: &&str| device.chain_length(cell).is_none() && device.missing(cell).is_none();
        if let Some(cell) = chained.iter().copied().find(is_foreign) {
            return Err(PassFailure::ForeignTechnology {
                cell: cell.to_owned(),
            });
        }
        let texts = technology.constructions.texts(cells, &chained);
        Ok(Self {
            context,
            costs,
            technology,
            sources: Sources::new(&technology.black_boxes, texts)?,
            cells: Templates::new(technology, "cells")?,
            best: HashMap::new(),
            depth: 0,
        })
    }

    fn constructions(&self) -> &'c Constructions {
        &self.technology.constructions
    }

    /// Finds the best map file for each key that the library lacks.
    pub(super) fn resolve<'k>(
        &mut self,
        keys: impl IntoIterator<Item = &'k Key>,
    ) -> Result<(), PassFailure> {
        let new = keys.into_iter().filter(|key| !self.best.contains_key(key));
        let new: HashSet<_> = new.collect();
        let mut new: Vec<_> = new.into_iter().collect();
        new.sort_by_cached_key(|key| format!("{key:?}"));
        let Some(first) = new.first() else {
            return Ok(());
        };
        if self.depth == MAX_DEPTH {
            return Err(PassFailure::EndlessConstruction {
                operator: first.to_string(),
                files: self.files(first),
            });
        }
        self.depth += 1;
        let templates = &self.constructions().maps().templates;
        let mut candidates = Vec::new();
        for (index, key) in new.iter().enumerate() {
            let templates = templates.iter();
            let templates = templates.filter(|template| key.fits(&template.header));
            candidates.extend(templates.map(|template| (index, template)));
        }
        let requests = candidates.iter().enumerate();
        let requests = requests.map(|(at, (key, template))| {
            let text = self.stand_in(&module_name(at), new[*key], template)?;
            Ok((text, *template))
        });
        let requests = requests.collect::<Result<Vec<_>, PassFailure>>()?;
        let Elaborated { text, is_taken } = elaborate(&self.sources, &requests)?;
        let mut takers: Vec<Vec<String>> = new.iter().map(|_| Vec::new()).collect();
        for (at, (key, _)) in candidates
            .iter()
            .enumerate()
            .filter(|(at, _)| is_taken[*at])
        {
            takers[*key].push(module_name(at));
        }
        if let Some(refused) = takers.iter().position(Vec::is_empty) {
            return Err(self.no_map_file(new[refused]));
        }
        let mut design = self.context.parse(&text)?;
        self.build(&mut design)?;
        let compared = takers.iter().filter(|takers| takers.len() > 1);
        let costs = self.measure(&design, &compared.flatten().collect())?;
        let design = Rc::new(design);
        for (key, takers) in new.into_iter().zip(takers) {
            let forms = Forms::of(&design, &takers, &costs);
            self.best.insert(key.clone(), forms);
        }
        self.depth -= 1;
        Ok(())
    }

    /// How much later the smallest form of a key settles than the fastest one.
    pub(super) fn saving(&self, key: &Key) -> Picoseconds {
        self.best[key].saving
    }

    fn stand_in(&self, name: &str, key: &Key, template: &Template) -> Result<String, PassFailure> {
        if key.nets() > MAX_NETS {
            return Err(PassFailure::TooManyNets {
                operator: key.to_string(),
                nets: key.nets(),
                max: MAX_NETS,
            });
        }
        let operator = self.constructions().operator(&key.operator.name);
        let operator = operator.expect("each template has the name of an operator");
        let number = |fact: &Fact| match fact {
            Fact::Chain(cell) => self.costs.device().chain_length(cell).unwrap_or(0),
            _ => self.technology.luts().cheap_inputs(),
        };
        Ok(stand_in(name, key, operator, template, number))
    }

    fn no_map_file(&self, key: &Key) -> PassFailure {
        let device = self.costs.device();
        let cells = self.technology.cells.links();
        let missing = cells.filter_map(|(cell, _)| {
            let bels = device.missing(cell)?.bels();
            Some(format!("The device has no {bels} BEL for `{cell}`. "))
        });
        PassFailure::NoMapFile {
            operator: key.to_string(),
            files: self.files(key),
            missing: missing.collect(),
        }
    }

    fn files(&self, key: &Key) -> String {
        let maps = self.constructions().maps();
        let templates = maps.templates.iter();
        let templates = templates.filter(|template| template.header.name == key.operator.name);
        let files = templates.map(|template| maps.files[template.file].path.display());
        let files = files.map(|path| format!("`{path}`"));
        files.collect::<Vec<_>>().join(", ")
    }

    /// Replaces the operators that the map files instantiate, from the inputs to the outputs.
    fn build(&mut self, candidates: &mut Module<'c>) -> Result<(), PassFailure> {
        loop {
            let design = candidates.design();
            let mut sites = Vec::new();
            for module in design.modules() {
                sites.extend(self.first_operators(&design, module)?);
            }
            if sites.is_empty() {
                return Ok(());
            }
            self.resolve(sites.iter().map(|(_, _, site)| &site.key))?;
            let mut placer = Placer::new(self, &design);
            for (module, operation, site) in sites {
                rewrite_module(module, |rewriter| {
                    rewriter.insert_before(operation, operation);
                    let name = operation
                        .string("instanceName")
                        .expect("an instance has a name");
                    let outputs = placer.place(rewriter, name, &site, Form::Smallest);
                    let mut outputs = site.key.outputs.iter().map(|(name, _)| name).zip(outputs);
                    let cell = placer
                        .declarations
                        .cell(operation)
                        .expect("the design has the cell");
                    let mut next = outputs.next();
                    let values = cell.outputs.iter().map(|(name, width)| match next {
                        Some((output, value)) if output == name => {
                            next = outputs.next();
                            value
                        }
                        _ => rewriter.constant(*width, &BigUint::ZERO),
                    });
                    let values: Vec<_> = values.collect();
                    unsafe { rewriter.replace_results(operation, &values) };
                });
            }
        }
    }

    /// The operators in a module that have no other one in front of them.
    fn first_operators<'m>(
        &self,
        design: &Design<'m>,
        module: HwModule<'m>,
    ) -> Result<Vec<(HwModule<'m>, Operation<'m>, Site<'m>)>, PassFailure> {
        let constructions = self.constructions();
        let declarations = Declarations::of(design);
        let operations = module.operation().body();
        let operators = operations.filter_map(|operation| {
            let cell = declarations.cell(operation)?;
            constructions.operator(&cell.module)?;
            Some((operation, cell))
        });
        let operators: Vec<(Operation<'m>, Cell<'m>)> = operators.collect();
        let mut reads = operators
            .iter()
            .flat_map(|(operation, _)| operation.results());
        let mut behind: HashMap<Value<'m>, bool> =
            reads.by_ref().map(|value| (value, true)).collect();
        let api = design.operation().api;
        let first = operators.iter().filter(|(operation, _)| {
            let mut operands = operation.operands().into_iter();
            !operands.any(|operand| is_behind(api, &mut behind, operand))
        });
        let first: Vec<_> = first.collect();
        if first.is_empty() && !operators.is_empty() {
            return Err(PassFailure::CombinationalLoop);
        }
        let mut nets = Nets::new(api);
        let sites = first.into_iter().map(|(operation, cell)| {
            let site = Site::of_cell(&mut nets, constructions, *operation, cell);
            (module, *operation, site)
        });
        Ok(sites.collect())
    }

    /// The costs of the modules in `compared`.
    fn measure(
        &mut self,
        design: &Module<'c>,
        compared: &HashSet<&String>,
    ) -> Result<HashMap<String, Cost>, PassFailure> {
        if compared.is_empty() {
            return Ok(HashMap::new());
        }
        let mut copy = design.copy();
        copy.remove_modules(|module| !compared.iter().any(|compared| *compared == module));
        let mut areas = HashMap::new();
        {
            let declarations = Declarations::of(&copy.design());
            for module in copy.hw_modules() {
                let cells = module.operation().body();
                let cells = cells.filter_map(|operation| declarations.cell(operation));
                let cells = cells.filter_map(|cell| self.technology.cells.footprint(&cell));
                let area: f64 = cells.map(|cell| cell.area).sum();
                areas.insert(module.name().to_owned(), area);
            }
        }
        self.cells.replace_cells(&copy.design())?;
        copy.run_passes(CLEAN_LOGIC)?;
        let design = copy.design();
        let declarations = Declarations::of(&design);
        let modules: Vec<_> = copy.hw_modules().collect();
        let cover = Network::sketched;
        let paths = mapped(self.costs, self.technology, &declarations, &modules, cover)?;
        let costs = paths.into_iter().zip(&modules).map(|(paths, module)| {
            let name = module.name().to_owned();
            let area = areas[&name] + f64::from(paths.lut_area);
            let delay = paths.to_outputs;
            (name, Cost { area, delay })
        });
        Ok(costs.collect())
    }
}

/// Whether a value depends on one that `behind` marks. An op that waits for itself counts
/// as independent, because the search comes from another op of the loop.
fn is_behind<'m>(
    api: &'static crate::ffi::Api,
    behind: &mut HashMap<Value<'m>, bool>,
    value: Value<'m>,
) -> bool {
    if let Some(known) = behind.get(&value) {
        return *known;
    }
    behind.insert(value, false);
    let operands = value.defining_operation(api).map(Operation::operands);
    let mut operands = operands.unwrap_or_default().into_iter();
    let found = operands.any(|operand| is_behind(api, behind, operand));
    behind.insert(value, found);
    found
}

/// Puts constructions into a design.
pub(super) struct Placer<'l, 'c, 'm> {
    library: &'l Library<'c>,
    bodies: HashMap<(&'l Key, Form), Body<'l>>,
    words: Words<'m>,
    pub(super) declarations: Declarations<'m>,
}

impl<'l, 'c, 'm> Placer<'l, 'c, 'm> {
    pub(super) fn new(library: &'l Library<'c>, design: &Design<'m>) -> Self {
        Self {
            library,
            bodies: HashMap::new(),
            words: Words::default(),
            declarations: Declarations::of(design),
        }
    }

    /// Returns the values of the outputs of the key.
    pub(super) fn place(
        &mut self,
        rewriter: &Rewriter<'m>,
        name: &str,
        site: &Site<'m>,
        form: Form,
    ) -> Vec<Value<'m>> {
        let known = self.library.best.get_key_value(&site.key);
        let (key, forms) = known.expect("the library has the key");
        let Construction { design, module } = match form {
            Form::Smallest => &forms.smallest,
            Form::Fastest => &forms.fastest,
        };
        let body = self.bodies.entry((key, form));
        let body = body.or_insert_with(|| Body::of(design.owned(), module, &mut self.declarations));
        let nets = &site.bits;
        let input = (!nets.is_empty()).then(|| self.words.word(rewriter, nets));
        body.place(rewriter, input, |inner| name_inside(name, inner))
    }
}
