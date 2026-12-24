use std::ffi::c_void;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::estimate;
use crate::ffi::{
    collect_text, Api, Handle, MlirContext, MlirDiagnostic, MlirLogicalResult, MlirModule,
    MlirPassManager, MlirStringRef,
};
use crate::operation::{Location, Operation};
use crate::pass::{split_pipeline, PipelineElement, Unit};
use crate::residue::Residues;
use crate::target::{Resources, TargetCosts};
use crate::view::{Design, HwModule, MemoryRead, MemoryReadWrite, MemoryWrite, OpKind};
use crate::{Circt, Error};

const EXPORT_PIPELINE: &str = "lower-comb,lower-seq-firmem,\
    lower-seq-to-sv{disable-reg-randomization},\
    hw-memory-sim{read-enable-mode=undefined disable-mem-randomization disable-reg-randomization}";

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
            (api.mlirDiagnosticPrint)(diagnostic, append, sink)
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
    diagnostics: Arc<Diagnostics>,
    costs: Arc<dyn TargetCosts>,
}

impl<'c> Context<'c> {
    /// A context whose passes optimise for the device that `costs` describes.
    pub fn new(circt: &'c Circt, costs: Arc<dyn TargetCosts>) -> Self {
        let api = circt.api;
        let diagnostics = Arc::new(Diagnostics {
            api,
            text: Mutex::default(),
        });
        let raw = unsafe { (api.mlirContextCreate)() };
        unsafe {
            (api.mlirContextAttachDiagnosticHandler)(
                raw,
                record_diagnostic,
                Arc::as_ptr(&diagnostics).cast_mut().cast(),
                None,
            );
        }
        for dialect in api.dialects() {
            unsafe { (api.mlirDialectHandleLoadDialect)(dialect, raw) };
        }
        Self {
            circt,
            raw,
            diagnostics,
            costs,
        }
    }

    pub fn import_verilog(&self, sources: &VerilogSources) -> Result<Module<'_>, Error> {
        let importer = self.circt.prefix.join("bin/circt-verilog");
        let output = Command::new(&importer)
            .args(["--ir-hw", "--timescale=1ns/1ps", "--mlir-print-debuginfo"])
            .arg("--detect-memories=false")
            .arg(format!("--top={}", sources.top))
            .args(&sources.files)
            .output()
            .map_err(|source| Error::Importer {
                path: importer,
                source,
            })?;
        if !output.status.success() {
            return Err(Error::Import(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        self.parse(std::str::from_utf8(&output.stdout).expect("CIRCT prints UTF-8"))
    }

    /// Parses textual MLIR. Every op must have an [`OpKind`](crate::OpKind).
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
        unsafe { (self.circt.api.mlirContextDestroy)(self.raw) };
    }
}

struct OwnedModule {
    api: &'static Api,
    raw: MlirModule,
}

impl OwnedModule {
    fn operation(&self) -> Operation<'_> {
        Operation {
            api: self.api,
            raw: unsafe { (self.api.mlirModuleGetOperation)(self.raw) },
            module: PhantomData,
        }
    }

    fn duplicate(&self) -> Self {
        let api = self.api;
        let copy = unsafe { (api.mlirOperationClone)(self.operation().raw) };
        Self {
            api,
            raw: unsafe { (api.mlirModuleFromOperation)(copy) },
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

/// A design whose every op has an [`OpKind`](crate::OpKind). MLIR owns the IR
/// and the views borrow from it.
pub struct Module<'ctx> {
    context: &'ctx Context<'ctx>,
    raw: OwnedModule,
}

impl Module<'_> {
    /// Runs a pipeline such as `canonicalize,recover-memories`. A name comes from
    /// [`PASSES`](crate::PASSES), or from MLIR and CIRCT. The module stays unchanged
    /// if a pass fails or leaves an op without an [`OpKind`](crate::OpKind).
    pub fn run_passes(&mut self, pipeline: &str) -> Result<(), Error> {
        let result = self.raw.duplicate();
        self.run_pipeline(&result, pipeline)?;
        result.check()?;
        self.raw = result;
        Ok(())
    }

    /// Lowers the module to SystemVerilog, which consumes it.
    pub fn export_verilog(self) -> Result<String, Error> {
        link_memory_ports_in_block_order(self.raw.operation());
        self.run_pipeline(&self.raw, EXPORT_PIPELINE)?;
        let api = self.raw.api;
        let mut exported = false;
        let verilog = collect_text(|append, sink| {
            exported = unsafe { (api.mlirExportVerilog)(self.raw.raw, append, sink) }.is_success();
        });
        if !exported {
            return Err(Error::Export(self.context.diagnostics.take()));
        }
        Ok(verilog)
    }

    pub fn hw_modules(&self) -> impl Iterator<Item = HwModule<'_>> {
        self.raw.operation().body().map(HwModule::new)
    }

    /// Estimates what the design takes on the device of the context, where each
    /// multiplication that can use DSPs does so.
    pub fn resources(&self) -> Result<Resources, Error> {
        let design = Design::new(self.raw.operation());
        let counts = design
            .instance_counts()
            .map_err(|_| Error::RecursiveInstance)?;
        Ok(counts
            .into_iter()
            .map(|(module, instances)| {
                estimate::resources(&*self.context.costs, module) * instances
            })
            .sum())
    }

    pub fn to_text(&self) -> String {
        let operation = self.raw.operation();
        collect_text(|append, sink| unsafe {
            (operation.api.mlirOperationPrint)(operation.raw, append, sink)
        })
    }

    fn run_pipeline(&self, module: &OwnedModule, pipeline: &str) -> Result<(), Error> {
        let api = module.api;
        let failure = |diagnostics| Error::Passes {
            pipeline: pipeline.to_owned(),
            diagnostics,
        };
        self.context.diagnostics.clear();
        let manager = PassManager {
            api,
            raw: unsafe { (api.mlirPassManagerCreate)(self.context.raw) },
        };
        let passes = unsafe { (api.mlirPassManagerGetAsOpPassManager)(manager.raw) };
        for element in split_pipeline(pipeline) {
            let text = match element {
                PipelineElement::Registered(info) => {
                    info.append_to(api, passes, Arc::clone(&self.context.costs));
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

fn link_memory_ports_in_block_order(design: Operation<'_>) {
    for module in design.body() {
        let operations: Vec<_> = module.body().collect();
        for operation in operations.into_iter().rev() {
            if let Some(
                OpKind::MemoryRead(MemoryRead { memory, .. })
                | OpKind::MemoryWrite(MemoryWrite { memory, .. })
                | OpKind::MemoryReadWrite(MemoryReadWrite { memory, .. }),
            ) = OpKind::read(operation)
            {
                operation.set_operand(0, memory);
            }
        }
    }
}
