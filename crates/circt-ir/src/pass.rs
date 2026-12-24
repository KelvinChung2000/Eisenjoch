use std::ffi::c_void;
use std::ptr;

use crate::ffi::{
    Api, MlirContext, MlirExternalPass, MlirExternalPassCallbacks, MlirLogicalResult,
    MlirOpPassManager, MlirOperation, MlirStringRef,
};
use crate::operation::Operation;
use crate::passes::PASSES;
use crate::view::HwModule;

/// A transformation of one hw module. MLIR clones the pass and runs the clones
/// on several modules in parallel.
pub(crate) trait Pass: Clone + Default + Send + Sync {
    const NAME: &'static str;
    const SUMMARY: &'static str;

    fn run(&self, module: HwModule<'_>);
}

/// A pass that [`Module::run_passes`](crate::Module::run_passes) accepts by its
/// name, next to the passes of MLIR and CIRCT.
pub struct PassInfo {
    pub name: &'static str,
    pub summary: &'static str,
    append: fn(&'static PassInfo, &'static Api, MlirOpPassManager),
}

impl PassInfo {
    pub(crate) const fn of<P: Pass>() -> Self {
        Self {
            name: P::NAME,
            summary: P::SUMMARY,
            append: append::<P>,
        }
    }

    pub(crate) fn append_to(&'static self, api: &'static Api, manager: MlirOpPassManager) {
        (self.append)(self, api, manager);
    }
}

fn append<P: Pass>(info: &'static PassInfo, api: &'static Api, manager: MlirOpPassManager) {
    let instance = Box::new(Instance {
        api,
        pass: P::default(),
    });
    let anchor = MlirStringRef::new(HwModule::OP);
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
        let modules = (api.mlirOpPassManagerGetNestedUnder)(manager, anchor);
        (api.mlirOpPassManagerAddOwnedPass)(modules, pass);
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

    extern "C" fn run(operation: MlirOperation, _: MlirExternalPass, instance: *mut c_void) {
        let instance = unsafe { &*instance.cast::<Self>() };
        let module = unsafe { Operation::from_raw(instance.api, operation) };
        instance.pass.run(HwModule::new(module));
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
