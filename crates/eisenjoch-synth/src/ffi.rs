use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};

use crate::Error;

pub(crate) trait Handle: Copy {
    const NULL: Self;

    fn is_null(self) -> bool;

    fn non_null(self) -> Option<Self> {
        (!self.is_null()).then_some(self)
    }
}

macro_rules! handles {
    ($($name:ident)*) => {
        $(
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
            #[repr(C)]
            pub(crate) struct $name(*const c_void);

            impl Handle for $name {
                const NULL: Self = Self(ptr::null());

                fn is_null(self) -> bool {
                    self.0.is_null()
                }
            }
        )*
    };
}

handles! {
    MlirAttribute MlirBlock MlirContext MlirDiagnostic MlirDialect MlirDialectHandle
    MlirExternalPass MlirFrozenRewritePatternSet MlirGreedyRewriteDriverConfig MlirIdentifier
    MlirLocation MlirModule MlirOpOperand MlirOpPassManager MlirOperation MlirPass
    MlirPassManager MlirPatternRewriter MlirRegion MlirRewritePattern MlirRewritePatternSet
    MlirRewriterBase MlirType MlirTypeID MlirValue
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct MlirStringRef {
    data: *const c_char,
    length: usize,
}

impl MlirStringRef {
    pub(crate) fn new(text: &str) -> Self {
        Self {
            data: text.as_ptr().cast(),
            length: text.len(),
        }
    }

    /// # Safety
    /// The bytes behind the reference must stay alive and unchanged for `'a`.
    pub(crate) unsafe fn bytes<'a>(self) -> &'a [u8] {
        if self.length == 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.data.cast(), self.length) }
    }

    /// # Safety
    /// The bytes behind the reference must stay alive and unchanged for `'a`.
    pub(crate) unsafe fn str<'a>(self) -> &'a str {
        std::str::from_utf8(unsafe { self.bytes() }).expect("CIRCT names are UTF-8")
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct MlirLogicalResult(i8);

impl MlirLogicalResult {
    pub(crate) const SUCCESS: Self = Self(1);
    pub(crate) const FAILURE: Self = Self(0);

    pub(crate) fn is_success(self) -> bool {
        self.0 != 0
    }
}

#[repr(C)]
pub(crate) struct MlirNamedAttribute {
    pub(crate) name: MlirIdentifier,
    pub(crate) attribute: MlirAttribute,
}

#[repr(C)]
pub(crate) struct MlirOperationState {
    name: MlirStringRef,
    location: MlirLocation,
    result_count: isize,
    results: *mut MlirType,
    operand_count: isize,
    operands: *mut MlirValue,
    region_count: isize,
    regions: *mut MlirRegion,
    successor_count: isize,
    successors: *mut MlirBlock,
    attribute_count: isize,
    attributes: *mut MlirNamedAttribute,
    enable_result_type_inference: bool,
}

#[repr(C)]
pub(crate) struct MlirExternalPassCallbacks {
    pub(crate) construct: extern "C" fn(*mut c_void),
    pub(crate) destruct: extern "C" fn(*mut c_void),
    pub(crate) initialize: Option<extern "C" fn(MlirContext, *mut c_void) -> MlirLogicalResult>,
    pub(crate) clone: extern "C" fn(*mut c_void) -> *mut c_void,
    pub(crate) run: extern "C" fn(MlirOperation, MlirExternalPass, *mut c_void),
}

#[repr(C)]
pub(crate) struct MlirRewritePatternCallbacks {
    pub(crate) construct: Option<extern "C" fn(*mut c_void)>,
    pub(crate) destruct: Option<extern "C" fn(*mut c_void)>,
    pub(crate) match_and_rewrite: extern "C" fn(
        MlirRewritePattern,
        MlirOperation,
        MlirPatternRewriter,
        *mut c_void,
    ) -> MlirLogicalResult,
}

#[repr(C)]
pub(crate) struct HWModulePort {
    pub(crate) name: MlirAttribute,
    pub(crate) ty: MlirType,
    pub(crate) direction: c_uint,
}

impl HWModulePort {
    pub(crate) const INPUT: c_uint = 0;
    pub(crate) const OUTPUT: c_uint = 1;

    pub(crate) const EMPTY: Self = Self {
        name: MlirAttribute::NULL,
        ty: MlirType::NULL,
        direction: Self::INPUT,
    };
}

#[repr(C)]
pub(crate) struct HWStructFieldInfo {
    pub(crate) name: MlirIdentifier,
    pub(crate) ty: MlirType,
}

#[repr(C)]
pub(crate) struct HWUnionFieldInfo {
    pub(crate) name: MlirIdentifier,
    pub(crate) ty: MlirType,
    pub(crate) offset: usize,
}

pub(crate) type StringCallback = extern "C" fn(MlirStringRef, *mut c_void);
pub(crate) type DiagnosticHandler = extern "C" fn(MlirDiagnostic, *mut c_void) -> MlirLogicalResult;
type DeleteUserData = extern "C" fn(*mut c_void);

macro_rules! c_api {
    ($($library:ident { $(fn $name:ident($($argument:ty),*) $(-> $result:ty)?;)* })*) => {
        #[expect(non_snake_case, reason = "a field has the name of its C function")]
        pub(crate) struct Api {
            $($(pub(crate) $name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*)*
            _libraries: Vec<Library>,
        }

        impl Api {
            #[expect(non_snake_case, reason = "a variable has the name of its C function")]
            unsafe fn open(directory: &Path) -> Result<Self, Error> {
                let mut libraries = Vec::new();
                $(
                    let library = unsafe { open_library(directory, stringify!($library)) }?;
                    $(let $name = unsafe { entry_point(&library, stringify!($name)) }?;)*
                    libraries.push(library);
                )*
                Ok(Self { $($($name,)*)* _libraries: libraries })
            }
        }
    };
}

c_api! {
    MLIRCAPIIR {
        fn mlirArrayAttrGet(MlirContext, isize, *const MlirAttribute) -> MlirAttribute;
        fn mlirArrayAttrGetElement(MlirAttribute, isize) -> MlirAttribute;
        fn mlirArrayAttrGetNumElements(MlirAttribute) -> isize;
        fn mlirAttributeIsAArray(MlirAttribute) -> bool;
        fn mlirAttributeIsAInteger(MlirAttribute) -> bool;
        fn mlirAttributeIsAString(MlirAttribute) -> bool;
        fn mlirAttributeParseGet(MlirContext, MlirStringRef) -> MlirAttribute;
        fn mlirAttributePrint(MlirAttribute, StringCallback, *mut c_void);
        fn mlirBlockAppendOwnedOperation(MlirBlock, MlirOperation);
        fn mlirBlockGetArgument(MlirBlock, isize) -> MlirValue;
        fn mlirBlockGetFirstOperation(MlirBlock) -> MlirOperation;
        fn mlirBlockGetTerminator(MlirBlock) -> MlirOperation;
        fn mlirContextAttachDiagnosticHandler(
            MlirContext,
            DiagnosticHandler,
            *mut c_void,
            Option<DeleteUserData>
        ) -> u64;
        fn mlirContextCreate() -> MlirContext;
        fn mlirContextDetachDiagnosticHandler(MlirContext, u64);
        fn mlirContextDestroy(MlirContext);
        fn mlirCreateExternalPass(
            MlirTypeID,
            MlirStringRef,
            MlirStringRef,
            MlirStringRef,
            MlirStringRef,
            isize,
            *const MlirDialectHandle,
            MlirExternalPassCallbacks,
            *mut c_void
        ) -> MlirPass;
        fn mlirDenseArrayGetNumElements(MlirAttribute) -> isize;
        fn mlirDenseBoolArrayGet(MlirContext, isize, *const c_int) -> MlirAttribute;
        fn mlirDenseBoolArrayGetElement(MlirAttribute, isize) -> bool;
        fn mlirDenseI32ArrayGetElement(MlirAttribute, isize) -> i32;
        fn mlirDiagnosticGetLocation(MlirDiagnostic) -> MlirLocation;
        fn mlirDiagnosticGetNote(MlirDiagnostic, isize) -> MlirDiagnostic;
        fn mlirDiagnosticGetNumNotes(MlirDiagnostic) -> isize;
        fn mlirDiagnosticPrint(MlirDiagnostic, StringCallback, *mut c_void);
        fn mlirDialectHandleLoadDialect(MlirDialectHandle, MlirContext) -> MlirDialect;
        fn mlirEmitError(MlirLocation, *const c_char);
        fn mlirEmitWarning(MlirLocation, *const c_char);
        fn mlirExternalPassSignalFailure(MlirExternalPass);
        fn mlirFlatSymbolRefAttrGet(MlirContext, MlirStringRef) -> MlirAttribute;
        fn mlirIdentifierGet(MlirContext, MlirStringRef) -> MlirIdentifier;
        fn mlirIdentifierStr(MlirIdentifier) -> MlirStringRef;
        fn mlirIntegerAttrGet(MlirType, i64) -> MlirAttribute;
        fn mlirIntegerAttrGetFromWords(MlirType, c_uint, *const u64) -> MlirAttribute;
        fn mlirIntegerAttrGetValueBitWidth(MlirAttribute) -> c_uint;
        fn mlirIntegerAttrGetValueNumWords(MlirAttribute) -> c_uint;
        fn mlirIntegerAttrGetValueWords(MlirAttribute, *mut u64);
        fn mlirIntegerTypeGet(MlirContext, c_uint) -> MlirType;
        fn mlirIntegerTypeGetWidth(MlirType) -> c_uint;
        fn mlirLocationCallSiteGetCallee(MlirLocation) -> MlirLocation;
        fn mlirLocationFileLineColRangeGetFilename(MlirLocation) -> MlirIdentifier;
        fn mlirLocationFileLineColRangeGetStartColumn(MlirLocation) -> c_int;
        fn mlirLocationFileLineColRangeGetStartLine(MlirLocation) -> c_int;
        fn mlirLocationFusedGet(
            MlirContext,
            isize,
            *const MlirLocation,
            MlirAttribute
        ) -> MlirLocation;
        fn mlirLocationFusedGetLocations(MlirLocation, *mut MlirLocation);
        fn mlirLocationFusedGetNumLocations(MlirLocation) -> c_uint;
        fn mlirLocationIsACallSite(MlirLocation) -> bool;
        fn mlirLocationIsAFileLineColRange(MlirLocation) -> bool;
        fn mlirLocationIsAFused(MlirLocation) -> bool;
        fn mlirLocationIsAName(MlirLocation) -> bool;
        fn mlirLocationNameGetChildLoc(MlirLocation) -> MlirLocation;
        fn mlirModuleCreateParse(MlirContext, MlirStringRef) -> MlirModule;
        fn mlirModuleDestroy(MlirModule);
        fn mlirModuleFromOperation(MlirOperation) -> MlirModule;
        fn mlirModuleGetOperation(MlirModule) -> MlirOperation;
        fn mlirNoneTypeGet(MlirContext) -> MlirType;
        fn mlirOpOperandGetNextUse(MlirOpOperand) -> MlirOpOperand;
        fn mlirOpOperandGetOwner(MlirOpOperand) -> MlirOperation;
        fn mlirOpPassManagerAddOwnedPass(MlirOpPassManager, MlirPass);
        fn mlirOpPassManagerAddPipeline(
            MlirOpPassManager,
            MlirStringRef,
            StringCallback,
            *mut c_void
        ) -> MlirLogicalResult;
        fn mlirOpPassManagerGetNestedUnder(MlirOpPassManager, MlirStringRef) -> MlirOpPassManager;
        fn mlirOpResultGetOwner(MlirValue) -> MlirOperation;
        fn mlirOperationClone(MlirOperation) -> MlirOperation;
        fn mlirOperationCreate(*mut MlirOperationState) -> MlirOperation;
        fn mlirOperationCreateParse(MlirContext, MlirStringRef, MlirStringRef) -> MlirOperation;
        fn mlirOperationDestroy(MlirOperation);
        fn mlirOperationGetAttributeByName(MlirOperation, MlirStringRef) -> MlirAttribute;
        fn mlirOperationGetContext(MlirOperation) -> MlirContext;
        fn mlirOperationGetLocation(MlirOperation) -> MlirLocation;
        fn mlirOperationGetName(MlirOperation) -> MlirIdentifier;
        fn mlirOperationGetNextInBlock(MlirOperation) -> MlirOperation;
        fn mlirOperationGetNumOperands(MlirOperation) -> isize;
        fn mlirOperationGetNumResults(MlirOperation) -> isize;
        fn mlirOperationGetOperand(MlirOperation, isize) -> MlirValue;
        fn mlirOperationGetRegion(MlirOperation, isize) -> MlirRegion;
        fn mlirOperationGetResult(MlirOperation, isize) -> MlirValue;
        fn mlirOperationPrint(MlirOperation, StringCallback, *mut c_void);
        fn mlirOperationRemoveFromParent(MlirOperation);
        fn mlirOperationSetAttributeByName(MlirOperation, MlirStringRef, MlirAttribute);
        fn mlirOperationSetLocation(MlirOperation, MlirLocation);
        fn mlirOperationSetOperand(MlirOperation, isize, MlirValue);
        fn mlirOperationStateAddAttributes(*mut MlirOperationState, isize, *const MlirNamedAttribute);
        fn mlirOperationStateAddOperands(*mut MlirOperationState, isize, *const MlirValue);
        fn mlirOperationStateAddResults(*mut MlirOperationState, isize, *const MlirType);
        fn mlirOperationStateGet(MlirStringRef, MlirLocation) -> MlirOperationState;
        fn mlirPassManagerCreate(MlirContext) -> MlirPassManager;
        fn mlirPassManagerDestroy(MlirPassManager);
        fn mlirPassManagerGetAsOpPassManager(MlirPassManager) -> MlirOpPassManager;
        fn mlirPassManagerRunOnOp(MlirPassManager, MlirOperation) -> MlirLogicalResult;
        fn mlirRegionGetFirstBlock(MlirRegion) -> MlirBlock;
        fn mlirStringAttrGet(MlirContext, MlirStringRef) -> MlirAttribute;
        fn mlirStringAttrGetValue(MlirAttribute) -> MlirStringRef;
        fn mlirSymbolRefAttrGetRootReference(MlirAttribute) -> MlirStringRef;
        fn mlirTypeAttrGetValue(MlirAttribute) -> MlirType;
        fn mlirTypeIDCreate(*const c_void) -> MlirTypeID;
        fn mlirTypeIsAInteger(MlirType) -> bool;
        fn mlirUnitAttrGet(MlirContext) -> MlirAttribute;
        fn mlirValueGetFirstUse(MlirValue) -> MlirOpOperand;
        fn mlirValueGetLocation(MlirValue) -> MlirLocation;
        fn mlirValueGetType(MlirValue) -> MlirType;
        fn mlirValueIsAOpResult(MlirValue) -> bool;
    }
    MLIRCAPITransforms {
        fn mlirApplyPatternsAndFoldGreedilyWithOp(
            MlirOperation,
            MlirFrozenRewritePatternSet,
            MlirGreedyRewriteDriverConfig
        ) -> MlirLogicalResult;
        fn mlirFreezeRewritePattern(MlirRewritePatternSet) -> MlirFrozenRewritePatternSet;
        fn mlirFrozenRewritePatternSetDestroy(MlirFrozenRewritePatternSet);
        fn mlirGreedyRewriteDriverConfigCreate() -> MlirGreedyRewriteDriverConfig;
        fn mlirGreedyRewriteDriverConfigDestroy(MlirGreedyRewriteDriverConfig);
        fn mlirGreedyRewriteDriverConfigSetMaxIterations(
            MlirGreedyRewriteDriverConfig,
            i64
        );
        fn mlirIRRewriterCreateFromOp(MlirOperation) -> MlirRewriterBase;
        fn mlirIRRewriterDestroy(MlirRewriterBase);
        fn mlirOpRewritePatternCreate(
            MlirStringRef,
            c_uint,
            MlirContext,
            MlirRewritePatternCallbacks,
            *mut c_void,
            usize,
            *const MlirStringRef
        ) -> MlirRewritePattern;
        fn mlirPatternRewriterAsBase(MlirPatternRewriter) -> MlirRewriterBase;
        fn mlirRegisterTransformsPasses();
        fn mlirRewritePatternSetAdd(MlirRewritePatternSet, MlirRewritePattern);
        fn mlirRewritePatternSetCreate(MlirContext) -> MlirRewritePatternSet;
        fn mlirRewriterBaseEraseOp(MlirRewriterBase, MlirOperation);
        fn mlirRewriterBaseInsert(MlirRewriterBase, MlirOperation) -> MlirOperation;
        fn mlirRewriterBaseReplaceOpWithValues(MlirRewriterBase, MlirOperation, isize, *const MlirValue);
        fn mlirRewriterBaseSetInsertionPointBefore(MlirRewriterBase, MlirOperation);
    }
    CIRCTCAPIHW {
        fn hwArrayTypeGetElementType(MlirType) -> MlirType;
        fn hwArrayTypeGetSize(MlirType) -> isize;
        fn hwModuleTypeGetNumInputs(MlirType) -> isize;
        fn hwModuleTypeGetNumOutputs(MlirType) -> isize;
        fn hwModuleTypeGetPort(MlirType, isize, *mut HWModulePort);
        fn hwParamDeclAttrGet(MlirStringRef, MlirType, MlirAttribute) -> MlirAttribute;
        fn hwParamDeclAttrGetName(MlirAttribute) -> MlirStringRef;
        fn hwParamDeclAttrGetType(MlirAttribute) -> MlirType;
        fn hwParamDeclAttrGetValue(MlirAttribute) -> MlirAttribute;
        fn hwStructTypeGetFieldNum(MlirType, c_uint) -> HWStructFieldInfo;
        fn hwStructTypeGetNumFields(MlirType) -> isize;
        fn hwTypeIsAArrayType(MlirType) -> bool;
        fn hwTypeIsAStructType(MlirType) -> bool;
        fn hwTypeIsAUnionType(MlirType) -> bool;
        fn hwUnionTypeGetFieldNum(MlirType, c_uint) -> HWUnionFieldInfo;
        fn hwUnionTypeGetNumFields(MlirType) -> isize;
        fn mlirGetDialectHandle__hw__() -> MlirDialectHandle;
        fn registerHWPasses();
    }
    CIRCTCAPIComb {
        fn mlirGetDialectHandle__comb__() -> MlirDialectHandle;
        fn registerCombPasses();
    }
    CIRCTCAPISeq {
        fn mlirGetDialectHandle__seq__() -> MlirDialectHandle;
        fn registerSeqPasses();
        fn seqFirMemTypeGetDepth(MlirType) -> u64;
        fn seqFirMemTypeGetMaskWidth(MlirType) -> u32;
        fn seqFirMemTypeGetWidth(MlirType) -> u32;
        fn seqFirMemTypeHasMask(MlirType) -> bool;
        fn seqTypeIsAClock(MlirType) -> bool;
        fn seqTypeIsAFirMem(MlirType) -> bool;
    }
    CIRCTCAPISV {
        fn mlirGetDialectHandle__sv__() -> MlirDialectHandle;
    }
    CIRCTCAPISynth {
        fn mlirGetDialectHandle__synth__() -> MlirDialectHandle;
        fn registerSynthPasses();
    }
    CIRCTCAPIConversion {
        fn mlirRegisterCIRCTConversionConvertCombToSynth();
        fn mlirRegisterCIRCTConversionLowerFirMem();
        fn mlirRegisterCIRCTConversionLowerSeqToSV();
    }
    CIRCTCAPIExportVerilog {
        fn mlirExportVerilog(MlirModule, StringCallback, *mut c_void) -> MlirLogicalResult;
    }
}

struct Loaded {
    prefix: PathBuf,
    api: &'static Api,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

impl Api {
    /// Loads the libraries once per process and never unloads them, because
    /// CIRCT keeps its pass registry in process-wide state.
    ///
    /// # Safety
    /// `prefix` must hold a trusted CIRCT release with the C API of firtool-1.166.1.
    pub(crate) unsafe fn load(prefix: &Path) -> Result<&'static Self, Error> {
        let mut loaded = LOADED.lock().expect("no load panicked");
        if let Some(loaded) = &*loaded {
            if loaded.prefix != prefix {
                return Err(Error::SecondPrefix {
                    loaded: loaded.prefix.clone(),
                    requested: prefix.to_owned(),
                });
            }
            return Ok(loaded.api);
        }
        let api: &'static Self = Box::leak(Box::new(unsafe { Self::open(&prefix.join("lib")) }?));
        unsafe {
            (api.mlirRegisterTransformsPasses)();
            (api.registerHWPasses)();
            (api.registerCombPasses)();
            (api.registerSeqPasses)();
            (api.registerSynthPasses)();
            (api.mlirRegisterCIRCTConversionConvertCombToSynth)();
            (api.mlirRegisterCIRCTConversionLowerFirMem)();
            (api.mlirRegisterCIRCTConversionLowerSeqToSV)();
        }
        *loaded = Some(Loaded {
            prefix: prefix.to_owned(),
            api,
        });
        Ok(api)
    }

    pub(crate) fn dialects(&self) -> [MlirDialectHandle; 5] {
        unsafe {
            [
                (self.mlirGetDialectHandle__hw__)(),
                (self.mlirGetDialectHandle__comb__)(),
                (self.mlirGetDialectHandle__seq__)(),
                (self.mlirGetDialectHandle__sv__)(),
                (self.mlirGetDialectHandle__synth__)(),
            ]
        }
    }
}

unsafe fn open_library(directory: &Path, name: &str) -> Result<Library, Error> {
    let path = directory.join(format!("lib{name}.so"));
    unsafe { Library::open(Some(&path), RTLD_NOW | RTLD_GLOBAL) }
        .map_err(|source| Error::Library { path, source })
}

unsafe fn entry_point<F: Copy>(library: &Library, symbol: &'static str) -> Result<F, Error> {
    let name = CString::new(symbol).expect("identifiers hold no NUL");
    unsafe { library.get::<F>(name.as_bytes_with_nul()) }
        .map(|entry| *entry)
        .map_err(|source| Error::EntryPoint { symbol, source })
}

pub(crate) fn collect_text(print: impl FnOnce(StringCallback, *mut c_void)) -> String {
    extern "C" fn append(chunk: MlirStringRef, sink: *mut c_void) {
        let sink = unsafe { &mut *sink.cast::<Vec<u8>>() };
        sink.extend_from_slice(unsafe { chunk.bytes() });
    }
    let mut sink = Vec::<u8>::new();
    print(append, (&raw mut sink).cast());
    String::from_utf8(sink).expect("CIRCT prints UTF-8")
}
