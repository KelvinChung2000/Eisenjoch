use std::ffi::OsStr;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::iter;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::ffi::{
    Api, Handle, MlirAttribute, MlirBlock, MlirLocation, MlirOperation, MlirStringRef, MlirType,
    MlirValue,
};

/// A result or an input port of a [`Module`](crate::Module).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Value<'m>(pub(crate) MlirValue, PhantomData<&'m ()>);

impl<'m> Value<'m> {
    pub(crate) fn new(raw: MlirValue) -> Self {
        Self(raw, PhantomData)
    }

    pub(crate) fn defining_operation(self, api: &'static Api) -> Option<Operation<'m>> {
        unsafe { (api.mlirValueIsAOpResult)(self.0) }.then(|| Operation {
            api,
            raw: unsafe { (api.mlirOpResultGetOwner)(self.0) },
            module: PhantomData,
        })
    }

    pub(crate) fn users(self, api: &'static Api) -> impl Iterator<Item = Operation<'m>> {
        let first = unsafe { (api.mlirValueGetFirstUse)(self.0) }.non_null();
        iter::successors(first, move |operand| {
            unsafe { (api.mlirOpOperandGetNextUse)(*operand) }.non_null()
        })
        .map(move |operand| Operation {
            api,
            raw: unsafe { (api.mlirOpOperandGetOwner)(operand) },
            module: PhantomData,
        })
    }

    pub(crate) fn has_one_use(self, api: &'static Api) -> bool {
        self.users(api).count() == 1
    }

    /// The width of an integer value.
    pub(crate) fn width(self, api: &Api) -> u32 {
        assert!(unsafe { (api.mlirTypeIsAInteger)(self.raw_type(api)) });
        unsafe { (api.mlirIntegerTypeGetWidth)(self.raw_type(api)) }
    }

    pub(crate) fn raw_type(self, api: &Api) -> MlirType {
        unsafe { (api.mlirValueGetType)(self.0) }
    }
}

/// A position in a source file, with the path as the importer printed it,
/// relative to the working directory of the import.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub file: PathBuf,
    pub line: u32,
    pub column: u32,
}

impl fmt::Display for Location {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}",
            self.file.display(),
            self.line,
            self.column
        )
    }
}

impl Location {
    pub(crate) fn resolve(api: &Api, raw: MlirLocation) -> Option<Self> {
        unsafe {
            if (api.mlirLocationIsAFileLineColRange)(raw) {
                let file = (api.mlirLocationFileLineColRangeGetFilename)(raw);
                let line = (api.mlirLocationFileLineColRangeGetStartLine)(raw);
                let column = (api.mlirLocationFileLineColRangeGetStartColumn)(raw);
                return Some(Self {
                    file: OsStr::from_bytes((api.mlirIdentifierStr)(file).bytes()).into(),
                    line: line.try_into().expect("lines are not negative"),
                    column: column.try_into().expect("columns are not negative"),
                });
            }
            if (api.mlirLocationIsAName)(raw) {
                return Self::resolve(api, (api.mlirLocationNameGetChildLoc)(raw));
            }
            if (api.mlirLocationIsACallSite)(raw) {
                return Self::resolve(api, (api.mlirLocationCallSiteGetCallee)(raw));
            }
            if (api.mlirLocationIsAFused)(raw) {
                let mut parts = vec![raw; (api.mlirLocationFusedGetNumLocations)(raw) as usize];
                (api.mlirLocationFusedGetLocations)(raw, parts.as_mut_ptr());
                return parts.into_iter().find_map(|part| Self::resolve(api, part));
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Operation<'m> {
    pub(crate) api: &'static Api,
    pub(crate) raw: MlirOperation,
    pub(crate) module: PhantomData<&'m ()>,
}

impl PartialEq for Operation<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for Operation<'_> {}

impl Hash for Operation<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl<'m> Operation<'m> {
    /// # Safety
    /// The op must stay alive for `'m`.
    pub(crate) unsafe fn from_raw(api: &'static Api, raw: MlirOperation) -> Self {
        Self {
            api,
            raw,
            module: PhantomData,
        }
    }

    pub(crate) fn name(self) -> &'m str {
        unsafe { (self.api.mlirIdentifierStr)((self.api.mlirOperationGetName)(self.raw)).str() }
    }

    pub(crate) fn location(self) -> Option<Location> {
        Location::resolve(self.api, self.raw_location())
    }

    pub(crate) fn raw_location(self) -> MlirLocation {
        unsafe { (self.api.mlirOperationGetLocation)(self.raw) }
    }

    pub(crate) fn operands(self) -> Vec<Value<'m>> {
        (0..unsafe { (self.api.mlirOperationGetNumOperands)(self.raw) })
            .map(|index| unsafe { (self.api.mlirOperationGetOperand)(self.raw, index) })
            .map(Value::new)
            .collect()
    }

    pub(crate) fn results(self) -> Vec<Value<'m>> {
        (0..unsafe { (self.api.mlirOperationGetNumResults)(self.raw) })
            .map(|index| unsafe { (self.api.mlirOperationGetResult)(self.raw, index) })
            .map(Value::new)
            .collect()
    }

    pub(crate) fn set_operand(self, index: usize, value: Value<'m>) {
        unsafe { (self.api.mlirOperationSetOperand)(self.raw, index as isize, value.0) };
    }

    pub(crate) fn operand_segments<const N: usize>(self) -> [Vec<Value<'m>>; N] {
        let sizes = self.required("operandSegmentSizes");
        let mut operands = self.operands().into_iter();
        std::array::from_fn(|segment| {
            let size = unsafe { (self.api.mlirDenseI32ArrayGetElement)(sizes, segment as isize) };
            operands.by_ref().take(size as usize).collect()
        })
    }

    pub(crate) fn attribute(self, name: &str) -> Option<MlirAttribute> {
        unsafe { (self.api.mlirOperationGetAttributeByName)(self.raw, MlirStringRef::new(name)) }
            .non_null()
    }

    pub(crate) fn set_attribute(self, name: &str, value: MlirAttribute) {
        unsafe {
            (self.api.mlirOperationSetAttributeByName)(self.raw, MlirStringRef::new(name), value);
        };
    }

    pub(crate) fn required(self, name: &str) -> MlirAttribute {
        self.attribute(name)
            .unwrap_or_else(|| panic!("verified `{}` has `{name}`", self.name()))
    }

    pub(crate) fn string(self, name: &str) -> Option<&'m str> {
        self.attribute(name)
            .map(|value| unsafe { (self.api.mlirStringAttrGetValue)(value).str() })
    }

    /// The elements of an array attribute of strings.
    pub(crate) fn strings(self, name: &str) -> impl Iterator<Item = &'m str> + use<'m> {
        let Self { api, .. } = self;
        let elements = self.elements(name);
        elements.map(move |element| unsafe { (api.mlirStringAttrGetValue)(element).str() })
    }

    /// The elements of an array attribute.
    pub(crate) fn elements(self, name: &str) -> impl Iterator<Item = MlirAttribute> + use<'m> {
        let Self { api, .. } = self;
        let array = self.required(name);
        (0..unsafe { (api.mlirArrayAttrGetNumElements)(array) })
            .map(move |index| unsafe { (api.mlirArrayAttrGetElement)(array, index) })
    }

    pub(crate) fn body_block(self) -> MlirBlock {
        unsafe {
            (self.api.mlirRegionGetFirstBlock)((self.api.mlirOperationGetRegion)(self.raw, 0))
        }
    }

    pub(crate) fn body(self) -> impl Iterator<Item = Operation<'m>> {
        self.in_block(self.body_block())
    }

    pub(crate) fn in_block(self, block: MlirBlock) -> impl Iterator<Item = Operation<'m>> {
        let first = unsafe { (self.api.mlirBlockGetFirstOperation)(block) }.non_null();
        iter::successors(first, move |raw| {
            unsafe { (self.api.mlirOperationGetNextInBlock)(*raw) }.non_null()
        })
        .map(move |raw| Operation { raw, ..self })
    }

    pub(crate) fn block_terminator(self) -> Self {
        Self {
            raw: unsafe { (self.api.mlirBlockGetTerminator)(self.body_block()) },
            ..self
        }
    }
}
