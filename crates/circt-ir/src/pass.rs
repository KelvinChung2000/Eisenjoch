use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::Arc;

use crate::ffi::{
    Api, MlirContext, MlirExternalPass, MlirExternalPassCallbacks, MlirLogicalResult,
    MlirOpPassManager, MlirOperation, MlirStringRef,
};
use crate::operation::Operation;
use crate::passes::PASSES;
use crate::target::TargetCosts;
use crate::view::Design;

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

    fn new(costs: Arc<dyn TargetCosts>) -> Self;

    fn run(&self, unit: Self::Unit<'_>) -> Result<(), PassFailure>;
}

pub(crate) enum PassFailure {
    /// The patterns of a pass still change the module after the last iteration.
    NoFixedPoint,
    /// A hw module contains an instance of itself.
    RecursiveInstance,
}

impl PassFailure {
    fn message(&self) -> &'static CStr {
        match self {
            Self::NoFixedPoint => {
                c"The rewrite patterns do not reach a fixed point. Report the design as a bug in circt-ir."
            }
            Self::RecursiveInstance => {
                c"A module instantiates itself. Remove the recursive instance."
            }
        }
    }
}

/// A pass that [`Module::run_passes`](crate::Module::run_passes) accepts by its
/// name, next to the passes of MLIR and CIRCT.
pub struct PassInfo {
    pub name: &'static str,
    pub summary: &'static str,
    append: fn(&'static PassInfo, &'static Api, MlirOpPassManager, Arc<dyn TargetCosts>),
}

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
        costs: Arc<dyn TargetCosts>,
    ) {
        (self.append)(self, api, manager, costs);
    }
}

fn append<P: Pass>(
    info: &'static PassInfo,
    api: &'static Api,
    manager: MlirOpPassManager,
    costs: Arc<dyn TargetCosts>,
) {
    let instance = Box::new(Instance {
        api,
        pass: P::new(costs),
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
            unsafe {
                (api.mlirEmitError)(unit.raw_location(), failure.message().as_ptr());
                (api.mlirExternalPassSignalFailure)(pass);
            }
        }
    }
}

pub(crate) enum PipelineElement<'p> {
    Registered(&'static PassInfo),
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
            PASSES
                .iter()
                .find(|info| info.name == element)
                .map_or(PipelineElement::Mlir(element), PipelineElement::Registered)
        })
}
