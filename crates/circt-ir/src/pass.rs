use std::ffi::{c_void, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use crate::ffi::{
    Api, MlirContext, MlirExternalPass, MlirExternalPassCallbacks, MlirLogicalResult,
    MlirOpPassManager, MlirOperation, MlirStringRef,
};
use crate::operation::Operation;
use crate::passes::PASSES;
use crate::target::TargetCosts;
use crate::technology::Technology;
use crate::view::{Design, NoSingleTop};
use crate::Error;

/// The part of the IR that a pass sees in one run.
pub(crate) trait Unit<'m> {
    /// The op that holds the unit.
    const OP: &'static str;

    fn new(operation: Operation<'m>) -> Self;
}

/// A transformation of one unit. MLIR clones the pass and runs the clones on
/// several units in parallel.
pub(crate) trait Pass: Clone + Send + Sync {
    /// An [`HwModule`](crate::HwModule), or a [`Design`](crate::view::Design) for
    /// a decision about all modules together.
    type Unit<'m>: Unit<'m>;

    const NAME: &'static str;
    const SUMMARY: &'static str;
    /// The option that the pass needs, as in `techmap{map=cells}`.
    const OPTION: Option<&'static str> = None;

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError>;

    fn run(&self, unit: Self::Unit<'_>) -> Result<(), PassFailure>;
}

/// What a context and a pipeline give to a pass.
pub(crate) struct PassSetup<'s> {
    pub(crate) target: &'s Target,
    /// The value of [`Pass::OPTION`].
    option: Option<&'s str>,
}

impl PassSetup<'_> {
    pub(crate) fn costs(&self) -> Arc<dyn TargetCosts> {
        Arc::clone(&self.target.costs)
    }

    pub(crate) fn technology(&self) -> Result<Arc<Technology>, SetupError> {
        self.target
            .technology
            .clone()
            .ok_or(SetupError::NoTechnology)
    }

    pub(crate) fn option(&self) -> &str {
        self.option
            .expect("a pass reads only the option that it declares")
    }
}

/// The device that the passes of a context optimise for and map to.
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) costs: Arc<dyn TargetCosts>,
    pub(crate) technology: Option<Arc<Technology>>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SetupError {
    #[error("The pass needs a technology. Give the context one with `with_technology`.")]
    NoTechnology,
    #[error("The pass needs the option `{0}`. Write it as `{{{0}=<value>}}` after the name.")]
    MissingOption(&'static str),
    #[error("The pass has no option `{0}`. Remove it.")]
    UnknownOption(String),
    #[error("The technology has no map `{name}`. Use one of these: {known}.")]
    UnknownMap { name: String, known: String },
}

impl From<Error> for PassFailure {
    fn from(error: Error) -> Self {
        Self::Elaboration(Box::new(error))
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PassFailure {
    /// The patterns of a pass still change the module after the last iteration.
    #[error(
        "The rewrite patterns do not reach a fixed point. Report the design as a bug in circt-ir."
    )]
    NoFixedPoint,
    /// A hw module contains an instance of itself.
    #[error("A module instantiates itself. Remove the recursive instance.")]
    RecursiveInstance,
    #[error("A path through logic closes on itself. Put a register into the loop.")]
    CombinationalLoop,
    #[error(transparent)]
    NoSingleTop(#[from] NoSingleTop),
    #[error("Register `{register}` loads a value that is not constant while its asynchronous reset is active. Reset it to a constant.")]
    AsynchronousLoad { register: String },
    #[error(transparent)]
    Elaboration(Box<Error>),
    #[error("`{register}` needs {demand}, and the technology describes no cell for it. Add one to `[cells]` in its manifest, or change the register.")]
    NoRegisterCell { register: String, demand: String },
    #[error("Module `{module}` has the memory `{memory}`, and the technology has no memory cells. Add one to `[cells]` in its manifest, whose module holds one array of words without `initial` contents, or run `map-memories-to-registers` alone.")]
    NoMemories { module: String, memory: String },
    #[error("Module `{module}` has a product, and the technology describes no cell that multiplies. Add one to `[cells]` in its manifest, or build the product from sums in the source.")]
    NoMultiplier { module: String },
    #[error("The costs are those of a technology with the cell `{cell}`, which the technology of the context does not describe. Give the context the costs of its technology.")]
    ForeignCosts { cell: String },
    #[error("The device of the costs has no chain of `{cell}`, a cell of the technology of the context. Give the context the costs of its technology.")]
    ForeignTechnology { cell: String },
    #[error("Module `{module}` needs the operator `{operator}`, and the technology does not build it. Add `[constructions.{}]` to its manifest, with a function file and map files.", operator.trim_start_matches('$'))]
    NoConstruction { module: String, operator: String },
    #[error("No map file takes the operator {operator}. {missing}Change one of {files} so that it does.")]
    NoMapFile {
        operator: String,
        files: String,
        missing: String,
    },
    #[error("The map files build {operator} from operators without end. Give the recursion in {files} an end.")]
    EndlessConstruction { operator: String, files: String },
    #[error("The operator {operator} has {nets} nets, and the map files can tell {max} apart. Split it in the source.")]
    TooManyNets {
        operator: String,
        nets: usize,
        max: usize,
    },
    #[error("Memory `{memory}` has a read latency above 1 or a write latency other than 1. Put the other cycles in registers.")]
    MemoryLatency { memory: String },
    #[error("No memory cell of the technology fits `{memory}` on the device, and registers cannot take writes from several clocks. Write it from one clock.")]
    NoMemoryCell { memory: String },
    #[error("The design does not fit the device. Each instance of memory `{memory}` finds {free} free, and fits neither them nor registers. Choose a larger device or make the design smaller.")]
    NoMemoryResources { memory: String, free: String },
    #[error("Registers cannot hold `{memory}`, which has writes from several clocks. Write it from one clock, or map it to memory cells.")]
    SeveralWriteClocks { memory: String },
    #[error("The timing of cell `{cell}` has a delay for a bit that port `{port}` does not have. Correct the pins of the cell in {file:?}.")]
    TimingWithoutBit {
        cell: String,
        port: String,
        file: PathBuf,
    },
    #[error("The timing of cell `{cell}` depends on its parameter `{parameter}`, which an instance does not set. Set it.")]
    TimingWithoutParameter { cell: String, parameter: String },
    #[error("Wire `{wire}` of template `{template}` depends on an input of the cell. Compute it from the parameters.")]
    VariableVerdict { template: String, wire: String },
    #[error("The templates for `{cell}` lead to new cells without end. Give the recursion in the map file an end.")]
    EndlessTemplates { cell: String },
}

/// A pass that [`Module::run_passes`](crate::Module::run_passes) accepts by its
/// name, next to the passes of MLIR and CIRCT.
pub struct PassInfo {
    pub name: &'static str,
    pub summary: &'static str,
    append: Append,
}

type Append =
    fn(&'static PassInfo, &'static Api, MlirOpPassManager, &Target, &str) -> Result<(), SetupError>;

impl PassInfo {
    pub(crate) const fn of<P: Pass>() -> Self {
        Self {
            name: P::NAME,
            summary: P::SUMMARY,
            append: append::<P>,
        }
    }

    pub(crate) fn append_to(
        &'static self,
        api: &'static Api,
        manager: MlirOpPassManager,
        target: &Target,
        options: &str,
    ) -> Result<(), SetupError> {
        (self.append)(self, api, manager, target, options)
    }
}

fn append<P: Pass>(
    info: &'static PassInfo,
    api: &'static Api,
    manager: MlirOpPassManager,
    target: &Target,
    options: &str,
) -> Result<(), SetupError> {
    let option = option_value(P::OPTION, options)?;
    let instance = Box::new(Instance {
        api,
        pass: P::new(&PassSetup { target, option })?,
    });
    let anchor = MlirStringRef::new(<P::Unit<'_> as Unit<'_>>::OP);
    unsafe {
        let pass = (api.mlirCreateExternalPass)(
            (api.mlirTypeIDCreate)(ptr::from_ref(info).cast()),
            MlirStringRef::new(info.name),
            MlirStringRef::new(info.name),
            MlirStringRef::new(info.summary),
            anchor,
            0,
            ptr::null(),
            Instance::<P>::CALLBACKS,
            Box::into_raw(instance).cast(),
        );
        let units = if anchor.str() == <Design<'_> as Unit<'_>>::OP {
            manager
        } else {
            (api.mlirOpPassManagerGetNestedUnder)(manager, anchor)
        };
        (api.mlirOpPassManagerAddOwnedPass)(units, pass);
    }
    Ok(())
}

/// Reads options such as `map=cells`, where `declared` is the only one allowed.
fn option_value<'p>(
    declared: Option<&'static str>,
    options: &'p str,
) -> Result<Option<&'p str>, SetupError> {
    let mut value = None;
    for option in options.split_whitespace() {
        value = declared
            .and_then(|name| option.strip_prefix(name)?.strip_prefix('='))
            .map(Some)
            .ok_or_else(|| SetupError::UnknownOption(option.to_owned()))?;
    }
    match declared {
        Some(name) if value.is_none() => Err(SetupError::MissingOption(name)),
        _ => Ok(value),
    }
}

#[derive(Clone)]
struct Instance<P> {
    api: &'static Api,
    pass: P,
}

impl<P: Pass> Instance<P> {
    const CALLBACKS: MlirExternalPassCallbacks = MlirExternalPassCallbacks {
        construct: Self::construct,
        destruct: Self::destruct,
        initialize: None::<extern "C" fn(MlirContext, *mut c_void) -> MlirLogicalResult>,
        clone: Self::clone_raw,
        run: Self::run,
    };

    extern "C" fn construct(_: *mut c_void) {}

    extern "C" fn destruct(instance: *mut c_void) {
        drop(unsafe { Box::from_raw(instance.cast::<Self>()) });
    }

    extern "C" fn clone_raw(instance: *mut c_void) -> *mut c_void {
        let instance = unsafe { &*instance.cast::<Self>() };
        Box::into_raw(Box::new(instance.clone())).cast()
    }

    extern "C" fn run(operation: MlirOperation, pass: MlirExternalPass, instance: *mut c_void) {
        let Self { api, pass: rust } = unsafe { &*instance.cast::<Self>() };
        let unit = unsafe { Operation::from_raw(api, operation) };
        if let Err(failure) = rust.run(P::Unit::new(unit)) {
            let message = CString::new(failure.to_string()).expect("a message has no NUL byte");
            unsafe {
                (api.mlirEmitError)(unit.raw_location(), message.as_ptr());
                (api.mlirExternalPassSignalFailure)(pass);
            }
        }
    }
}

pub(crate) enum PipelineElement<'p> {
    Registered {
        info: &'static PassInfo,
        options: &'p str,
    },
    Mlir(&'p str),
}

pub(crate) fn split_pipeline(pipeline: &str) -> impl Iterator<Item = PipelineElement<'_>> {
    let mut depth = 0_usize;
    pipeline
        .split(move |character| {
            match character {
                '(' | '{' => depth += 1,
                ')' | '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            character == ',' && depth == 0
        })
        .map(|element| {
            let (name, options) = match element.split_once('{') {
                Some((name, options)) => (name, options.trim_end_matches('}')),
                None => (element, ""),
            };
            match PASSES.iter().find(|info| info.name == name) {
                Some(info) => PipelineElement::Registered { info, options },
                None => PipelineElement::Mlir(element),
            }
        })
}
