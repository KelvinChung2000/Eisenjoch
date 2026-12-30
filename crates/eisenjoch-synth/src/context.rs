use std::ffi::c_void;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::estimate;
use crate::ffi::{
    collect_text, Api, Handle, MlirContext, MlirDiagnostic, MlirLogicalResult, MlirModule,
    MlirPassManager, MlirStringRef,
};
use crate::lower::lower;
use crate::operation::{Location, Operation};
use crate::pass::{split_pipeline, PipelineElement, Target, Unit};
use crate::residue::Residues;
use crate::rewrite::rewrite_module;
use crate::target::{Resources, TargetCosts};
use crate::technology::Technology;
use crate::view::{
    Contents, Design, HwModule, Memory, MemoryRead, MemoryReadWrite, MemoryWrite, OpKind,
    RecursiveInstance, Register, ResetKind,
};
use crate::{json, sv_elab, Circt, Error};

const EXPORT_PIPELINE: &str = "lower-comb,lower-seq-firmem,\
    lower-seq-to-sv{disable-reg-randomization},\
    hw-memory-sim{read-enable-mode=undefined disable-mem-randomization disable-reg-randomization}";

/// The macro under which CIRCT loads the contents of memories.
const CONTENTS_MACRO: &str = "ENABLE_INITIAL_MEM_";

pub struct VerilogSources {
    pub files: Vec<PathBuf>,
    pub top: String,
}

struct Diagnostics {
    api: &'static Api,
    text: Mutex<String>,
}

impl Diagnostics {
    fn clear(&self) {
        self.take();
    }

    fn take(&self) -> String {
        std::mem::take(&mut self.text.lock().expect("no diagnostic handler panicked"))
    }

    fn record(&self, diagnostic: MlirDiagnostic) {
        let api = self.api;
        let message = collect_text(|append, sink| unsafe {
            (api.mlirDiagnosticPrint)(diagnostic, append, sink);
        });
        let location =
            Location::resolve(api, unsafe { (api.mlirDiagnosticGetLocation)(diagnostic) });
        let line = match location {
            Some(location) => format!("{location}: {message}\n"),
            None => format!("{message}\n"),
        };
        self.text
            .lock()
            .expect("no diagnostic handler panicked")
            .push_str(&line);
        for note in 0..unsafe { (api.mlirDiagnosticGetNumNotes)(diagnostic) } {
            self.record(unsafe { (api.mlirDiagnosticGetNote)(diagnostic, note) });
        }
    }
}

extern "C" fn record_diagnostic(
    diagnostic: MlirDiagnostic,
    diagnostics: *mut c_void,
) -> MlirLogicalResult {
    unsafe { &*diagnostics.cast::<Diagnostics>() }.record(diagnostic);
    MlirLogicalResult::SUCCESS
}

pub struct Context<'c> {
    circt: &'c Circt,
    raw: MlirContext,
    handler: u64,
    is_owned: bool,
    diagnostics: Arc<Diagnostics>,
    target: Target,
}

impl<'c> Context<'c> {
    /// A context whose passes optimise for the device that `costs` describes.
    pub fn new(circt: &'c Circt, costs: Arc<dyn TargetCosts>) -> Self {
        let api = circt.api;
        let raw = unsafe { (api.mlirContextCreate)() };
        for dialect in api.dialects() {
            unsafe { (api.mlirDialectHandleLoadDialect)(dialect, raw) };
        }
        Self::over(circt, raw, costs, true)
    }

    /// The context of `design`, for passes over other modules in it.
    pub(crate) fn of(circt: &'c Circt, design: Operation<'c>, costs: Arc<dyn TargetCosts>) -> Self {
        let raw = unsafe { (circt.api.mlirOperationGetContext)(design.raw) };
        Self::over(circt, raw, costs, false)
    }

    fn over(
        circt: &'c Circt,
        raw: MlirContext,
        costs: Arc<dyn TargetCosts>,
        is_owned: bool,
    ) -> Self {
        let api = circt.api;
        let diagnostics = Arc::new(Diagnostics {
            api,
            text: Mutex::default(),
        });
        let handler = unsafe {
            (api.mlirContextAttachDiagnosticHandler)(
                raw,
                record_diagnostic,
                Arc::as_ptr(&diagnostics).cast_mut().cast(),
                None,
            )
        };
        Self {
            circt,
            raw,
            handler,
            is_owned,
            diagnostics,
            target: Target {
                costs,
                technology: None,
            },
        }
    }

    /// Gives the passes that map a design the cells of `technology`.
    #[must_use]
    pub fn with_technology(mut self, technology: Arc<Technology>) -> Self {
        self.target.technology = Some(technology);
        self
    }

    /// Elaborates `sources` with sv-elab and lowers the netlist to hw, comb and
    /// seq ops. It flattens every module that has no `keep_hierarchy` attribute.
    pub fn import_verilog(&self, sources: &VerilogSources) -> Result<Module<'_>, Error> {
        let netlist = sv_elab::elaborate(sources)?;
        self.parse(&lower(netlist).map_err(Error::Residue)?)
    }

    /// Parses textual MLIR. Every op must have an [`OpKind`].
    pub fn parse(&self, text: &str) -> Result<Module<'_>, Error> {
        let api = self.circt.api;
        let terminated = format!("{text}\0");
        let source = MlirStringRef::new(&terminated[..text.len()]);
        self.diagnostics.clear();
        let raw = unsafe { (api.mlirModuleCreateParse)(self.raw, source) }
            .non_null()
            .ok_or_else(|| Error::Parse(self.diagnostics.take()))?;
        let module = Module {
            context: self,
            raw: OwnedModule { api, raw },
        };
        module.raw.check()?;
        Ok(module)
    }
}

impl Drop for Context<'_> {
    fn drop(&mut self) {
        let api = self.circt.api;
        unsafe {
            (api.mlirContextDetachDiagnosticHandler)(self.raw, self.handler);
            if self.is_owned {
                (api.mlirContextDestroy)(self.raw);
            }
        }
    }
}

pub(crate) struct OwnedModule {
    api: &'static Api,
    raw: MlirModule,
}

impl OwnedModule {
    pub(crate) fn copy_of(module: Operation<'_>) -> Self {
        let api = module.api;
        let copy = unsafe { (api.mlirOperationClone)(module.raw) };
        Self {
            api,
            raw: unsafe { (api.mlirModuleFromOperation)(copy) },
        }
    }

    pub(crate) fn parse(neighbour: Operation<'_>, text: &str) -> Self {
        let api = neighbour.api;
        let terminated = format!("{text}\0");
        let source = MlirStringRef::new(&terminated[..text.len()]);
        let raw = unsafe {
            (api.mlirModuleCreateParse)((api.mlirOperationGetContext)(neighbour.raw), source)
        };
        let raw = raw.non_null().expect("the lowering prints valid MLIR");
        Self { api, raw }
    }

    pub(crate) fn operation(&self) -> Operation<'_> {
        Operation {
            api: self.api,
            raw: unsafe { (self.api.mlirModuleGetOperation)(self.raw) },
            module: PhantomData,
        }
    }

    fn check(&self) -> Result<(), Error> {
        Residues::find(self.operation()).map_or(Ok(()), |residues| Err(Error::Residue(residues)))
    }
}

impl Drop for OwnedModule {
    fn drop(&mut self) {
        unsafe { (self.api.mlirModuleDestroy)(self.raw) };
    }
}

/// A design whose every op has an [`OpKind`]. MLIR owns the IR
/// and the views borrow from it.
pub struct Module<'ctx> {
    context: &'ctx Context<'ctx>,
    raw: OwnedModule,
}

impl Module<'_> {
    /// Runs a pipeline such as `canonicalize,arith-combine`. A name comes from
    /// [`PASSES`](crate::PASSES), or from MLIR and CIRCT. Returns the warnings of the
    /// passes, and one for each cell that needs a BEL which the device lacks. The module
    /// stays unchanged if a pass fails or leaves an op without an
    /// [`OpKind`].
    pub fn run_passes(&mut self, pipeline: &str) -> Result<String, Error> {
        let result = OwnedModule::copy_of(self.raw.operation());
        self.context.diagnostics.clear();
        let warnings = self.context.target.costs.device().warnings();
        warnings.for_each(|warning| Design::new(result.operation()).warn(&warning));
        self.run_pipeline(&result, pipeline)?;
        let warnings = self.context.diagnostics.take();
        result.check()?;
        self.raw = result;
        Ok(warnings)
    }

    /// Lowers the module to SystemVerilog, which consumes it.
    pub fn export_verilog(self) -> Result<String, Error> {
        link_memory_ports_in_block_order(self.raw.operation());
        separate_registers_from_their_resets(self.raw.operation());
        flatten_constant_aggregates(self.raw.operation());
        let escaped = replace_escaped_names(self.raw.operation());
        let contents = replace_contents(self.raw.operation());
        self.context.diagnostics.clear();
        self.run_pipeline(&self.raw, EXPORT_PIPELINE)?;
        let api = self.raw.api;
        let definitions = self.raw.operation().body();
        let definitions = definitions.filter_map(|module| module.string(HwModule::DEFINITION));
        let definitions = definitions.fold(String::new(), |mut definitions, text| {
            definitions.push('\n');
            definitions.push_str(text);
            definitions
        });
        let mut exported = false;
        let verilog = collect_text(|append, sink| {
            exported = unsafe { (api.mlirExportVerilog)(self.raw.raw, append, sink) }.is_success();
        });
        if !exported {
            return Err(Error::Export(self.context.diagnostics.take()));
        }
        let verilog = (escaped.into_iter()).fold(verilog, |verilog, (marker, name)| {
            verilog.replace(&marker, &format!("\\{name} "))
        });
        let definition = match contents.is_empty() {
            true => String::new(),
            false => format!("`define {CONTENTS_MACRO}\n"),
        };
        let verilog =
            (contents.into_iter()).fold(definition + &verilog, |verilog, (load, words)| {
                assert!(verilog.contains(&load), "CIRCT prints the contents");
                verilog.replace(&load, &words)
            });
        Ok(verilog + &definitions)
    }

    /// Writes the JSON netlist of Yosys, which `parse_json` of eisenjoch-db reads. The
    /// design may hold only instances and wiring.
    pub fn export_json(&self) -> Result<String, Error> {
        json::netlist(&self.design())
    }

    /// Writes the netlist as text of the `pnr` dialect. The design may hold only instances and
    /// wiring.
    pub fn export_mlir(&self) -> Result<String, Error> {
        let netlist = serde_json::from_str(&self.export_json()?);
        let netlist = netlist.expect("the exporter writes JSON");
        Ok(eisenjoch_db::dialect::to_mlir(&netlist)?)
    }

    /// The modules that the design defines, without the black boxes that it declares.
    pub fn hw_modules(&self) -> impl Iterator<Item = HwModule<'_>> {
        HwModule::defined_in(self.raw.operation())
    }

    pub(crate) fn owned(&self) -> &OwnedModule {
        &self.raw
    }

    pub(crate) fn copy(&self) -> Self {
        Self {
            context: self.context,
            raw: OwnedModule::copy_of(self.raw.operation()),
        }
    }

    pub(crate) fn remove_modules(&mut self, is_obsolete: impl Fn(&str) -> bool) {
        let modules = self.hw_modules();
        let obsolete = modules.filter(|module| is_obsolete(module.name()));
        let obsolete: Vec<_> = obsolete.map(|module| module.operation()).collect();
        for Operation { api, raw, .. } in obsolete {
            unsafe {
                (api.mlirOperationRemoveFromParent)(raw);
                (api.mlirOperationDestroy)(raw);
            }
        }
    }

    pub(crate) fn design(&self) -> Design<'_> {
        Design::new(self.raw.operation())
    }

    /// Estimates what the design takes on the device of the context, where each
    /// multiplication that can use DSPs does so.
    pub fn resources(&self) -> Result<Resources, Error> {
        estimate::resources(&*self.context.target.costs, &self.design())
            .map_err(|RecursiveInstance| Error::RecursiveInstance)
    }

    pub fn to_text(&self) -> String {
        let operation = self.raw.operation();
        collect_text(|append, sink| unsafe {
            (operation.api.mlirOperationPrint)(operation.raw, append, sink);
        })
    }

    fn run_pipeline(&self, module: &OwnedModule, pipeline: &str) -> Result<(), Error> {
        let api = module.api;
        let failure = |diagnostics| Error::Passes {
            pipeline: pipeline.to_owned(),
            diagnostics,
        };
        let manager = PassManager {
            api,
            raw: unsafe { (api.mlirPassManagerCreate)(self.context.raw) },
        };
        let passes = unsafe { (api.mlirPassManagerGetAsOpPassManager)(manager.raw) };
        for element in split_pipeline(pipeline) {
            let text = match element {
                PipelineElement::Registered { info, options } => {
                    info.append_to(api, passes, &self.context.target, options)
                        .map_err(|error| failure(format!("{}: {error}", info.name)))?;
                    continue;
                }
                PipelineElement::Mlir(text) => MlirStringRef::new(text),
            };
            let mut parsed = false;
            let complaint = collect_text(|append, sink| {
                parsed = unsafe { (api.mlirOpPassManagerAddPipeline)(passes, text, append, sink) }
                    .is_success();
            });
            if !parsed {
                return Err(failure(complaint));
            }
        }
        let status = unsafe { (api.mlirPassManagerRunOnOp)(manager.raw, module.operation().raw) };
        if !status.is_success() {
            return Err(failure(self.context.diagnostics.take()));
        }
        Ok(())
    }
}

struct PassManager {
    api: &'static Api,
    raw: MlirPassManager,
}

impl Drop for PassManager {
    fn drop(&mut self) {
        unsafe { (self.api.mlirPassManagerDestroy)(self.raw) };
    }
}

/// CIRCT's lowering of an asynchronous reset keeps the values that it reads after
/// it replaced the register that makes them. A wire outlives the register.
fn separate_registers_from_their_resets(design: Operation<'_>) {
    for module in HwModule::defined_in(design) {
        let operations: Vec<_> = module.operation().body().collect();
        rewrite_module(module, |rewriter| {
            for operation in operations {
                let Some(OpKind::Register(Register {
                    reset: Some(reset), ..
                })) = OpKind::read(operation)
                else {
                    continue;
                };
                if reset.kind != ResetKind::Asynchronous {
                    continue;
                }
                for (index, value) in operation.operands().into_iter().enumerate().skip(2) {
                    let source = value.defining_operation(operation.api);
                    if let Some(OpKind::Register(_)) = source.and_then(OpKind::read) {
                        rewriter.insert_before(operation, operation);
                        operation.set_operand(index, rewriter.wire(value));
                    }
                }
            }
        });
    }
}

/// CIRCT refuses the name of a declared module that Verilog has to escape, such as
/// `$_DFF_P_`. Returns the names that stand in for such names, with the names.
fn replace_escaped_names(design: Operation<'_>) -> Vec<(String, String)> {
    let api = design.api;
    let declarations = design
        .body()
        .filter(|operation| operation.name() == HwModule::DECLARATION);
    let mut escaped: Vec<(String, String)> = Vec::new();
    for declaration in declarations {
        let name = declaration.module_name();
        let is_simple = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
        if name.chars().all(is_simple) {
            continue;
        }
        let known = escaped.iter().find(|(_, known)| known == name);
        let marker = known.map_or_else(
            || format!("eisenjoch_escaped_{}_", escaped.len()),
            |(marker, _)| marker.clone(),
        );
        let text = MlirStringRef::new(&marker);
        let attribute = unsafe {
            (api.mlirStringAttrGet)((api.mlirOperationGetContext)(declaration.raw), text)
        };
        declaration.set_attribute(HwModule::VERILOG_NAME, attribute);
        if known.is_none() {
            escaped.push((marker, name.to_owned()));
        }
    }
    escaped
}

/// CIRCT loads contents only from a file, and only under a macro that nothing declares.
/// Returns the text that loads each memory, with the text that sets its words.
fn replace_contents(design: Operation<'_>) -> Vec<(String, String)> {
    let api = design.api;
    let context = unsafe { (api.mlirOperationGetContext)(design.raw) };
    let operations = HwModule::defined_in(design).flat_map(|module| module.operation().body());
    let memories = operations.filter_map(|operation| match OpKind::read(operation) {
        Some(OpKind::Memory(memory)) => Some((operation, memory.contents?)),
        _ => None,
    });
    let mut replaced = Vec::new();
    for (operation, contents) in memories {
        let file = format!("{}_{}_", Contents::FILE, replaced.len());
        let attribute = Contents::file_attribute(&file) + "\0";
        let source = MlirStringRef::new(&attribute[..attribute.len() - 1]);
        let attribute = unsafe { (api.mlirAttributeParseGet)(context, source) };
        operation.set_attribute(Memory::FILE, attribute);
        let words = contents.words().enumerate();
        let words = words.map(|(at, word)| format!("Memory[{at}] = {}'b{word};\n", word.len()));
        replaced.push((
            format!("$readmemb(\"{file}\", Memory);"),
            format!("begin\n{}end", words.collect::<String>()),
        ));
    }
    if !replaced.is_empty() {
        let text = format!("sv.macro.decl @{CONTENTS_MACRO}\0");
        unsafe {
            let source = MlirStringRef::new(&text[..text.len() - 1]);
            let name = MlirStringRef::new(CONTENTS_MACRO);
            let operation = (api.mlirOperationCreateParse)(context, source, name);
            assert!(!operation.is_null(), "MLIR parses the declaration");
            (api.mlirBlockAppendOwnedOperation)(design.body_block(), operation);
        }
    }
    replaced
}

/// CIRCT prints a constant array as an assignment pattern, which Yosys rejects
/// for a packed array.
fn flatten_constant_aggregates(design: Operation<'_>) {
    for module in HwModule::defined_in(design) {
        let operations: Vec<_> = module.operation().body().collect();
        rewrite_module(module, |rewriter| {
            for operation in operations {
                if let Some(OpKind::AggregateConstant(aggregate)) = OpKind::read(operation) {
                    rewriter.insert_before(operation, operation);
                    let (width, bits) = aggregate.flatten();
                    let bits = rewriter.constant(width, &bits);
                    let value = rewriter.bitcast(bits, operation.results()[0]);
                    unsafe { rewriter.replace(operation, value) };
                }
            }
        });
    }
}

fn link_memory_ports_in_block_order(design: Operation<'_>) {
    for module in HwModule::defined_in(design) {
        let operations: Vec<_> = module.operation().body().collect();
        for operation in operations.iter().rev() {
            if let Some(
                OpKind::MemoryRead(MemoryRead { memory, .. })
                | OpKind::MemoryWrite(MemoryWrite { memory, .. })
                | OpKind::MemoryReadWrite(MemoryReadWrite { memory, .. }),
            ) = OpKind::read(*operation)
            {
                operation.set_operand(0, memory);
            }
        }
    }
}
