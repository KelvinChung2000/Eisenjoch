use std::marker::PhantomData;
use std::ptr;

use crate::ffi::{
    Api, Handle, MlirAttribute, MlirContext, MlirLocation, MlirNamedAttribute, MlirRewriterBase,
    MlirStringRef, MlirType,
};
use crate::operation::{Operation, Value};
use crate::view::{HwModule, Memory, MemoryRead, MemoryWrite, ReadUnderWrite, WriteUnderWrite};

/// The one way to create, replace and erase ops. New ops go before the anchor
/// and carry the location of the op that they come from.
pub(crate) struct Rewriter<'m> {
    api: &'static Api,
    raw: MlirRewriterBase,
    context: MlirContext,
    location: MlirLocation,
    module: PhantomData<&'m ()>,
}

pub(crate) fn rewrite_module<'m>(module: HwModule<'m>, rewrite: impl FnOnce(&mut Rewriter<'m>)) {
    let operation = module.operation();
    let api = operation.api;
    let raw = unsafe { (api.mlirIRRewriterCreateFromOp)(operation.raw) };
    rewrite(&mut Rewriter {
        api,
        raw,
        context: unsafe { (api.mlirOperationGetContext)(operation.raw) },
        location: operation.raw_location(),
        module: PhantomData,
    });
    unsafe { (api.mlirIRRewriterDestroy)(raw) };
}

impl<'m> Rewriter<'m> {
    pub(crate) fn insert_before(&mut self, anchor: Operation<'m>, origin: Operation<'m>) {
        unsafe { (self.api.mlirRewriterBaseSetInsertionPointBefore)(self.raw, anchor.raw) };
        self.location = origin.raw_location();
    }

    /// # Safety
    /// No copy of `operation` or of its result may be used again.
    pub(crate) unsafe fn replace(&mut self, operation: Operation<'m>, value: Value<'m>) {
        unsafe {
            (self.api.mlirRewriterBaseReplaceOpWithValues)(self.raw, operation.raw, 1, &value.0)
        };
    }

    /// # Safety
    /// The results must have no uses, and no copy of the op or of a result may be used again.
    pub(crate) unsafe fn erase(&mut self, operation: Operation<'m>) {
        unsafe { (self.api.mlirRewriterBaseEraseOp)(self.raw, operation.raw) };
    }

    pub(crate) fn not(&self, value: Value<'m>) -> Value<'m> {
        let ones = self.integer(1, 1);
        let ones = self.value("hw.constant", &[], self.integer_type(1), &[("value", ones)]);
        self.value("comb.xor", &[value, ones], self.integer_type(1), &[])
    }

    pub(crate) fn and(&self, values: &[Value<'m>]) -> Value<'m> {
        self.value("comb.and", values, values[0].raw_type(self.api), &[])
    }

    pub(crate) fn memory(&self, memory: &Memory<'_>) -> Value<'m> {
        let mask_width = memory
            .mask_width
            .as_ref()
            .map_or(ptr::null(), ptr::from_ref);
        let ty = unsafe {
            (self.api.seqFirMemTypeGet)(self.context, memory.depth, memory.width, mask_width)
        };
        let read_under_write = code(&ReadUnderWrite::BY_CODE, memory.read_under_write);
        let write_under_write = code(&WriteUnderWrite::BY_CODE, memory.write_under_write);
        let mut attributes = vec![
            ("readLatency", self.integer(32, memory.read_latency.into())),
            (
                "writeLatency",
                self.integer(32, memory.write_latency.into()),
            ),
            ("ruw", self.integer(32, read_under_write)),
            ("wuw", self.integer(32, write_under_write)),
        ];
        attributes.extend(memory.name.map(|name| ("name", self.text(name))));
        self.value("seq.firmem", &[], ty, &attributes)
    }

    pub(crate) fn memory_read(&self, read: MemoryRead<'m>, ty: MlirType) -> Value<'m> {
        let mut operands = vec![read.memory, read.address, read.clock];
        operands.extend(read.enable);
        self.value("seq.firmem.read_port", &operands, ty, &[])
    }

    pub(crate) fn memory_write(&self, write: MemoryWrite<'m>) {
        let segments = [
            Some(write.memory),
            Some(write.address),
            Some(write.clock),
            write.enable,
            Some(write.data),
            write.mask,
        ];
        let operands: Vec<_> = segments.into_iter().flatten().collect();
        let sizes = self.segment_sizes(segments.map(|segment| segment.is_some().into()));
        let attributes = [("operandSegmentSizes", sizes)];
        self.create("seq.firmem.write_port", &operands, &[], &attributes);
    }

    fn value(
        &self,
        name: &str,
        operands: &[Value<'m>],
        ty: MlirType,
        attributes: &[(&str, MlirAttribute)],
    ) -> Value<'m> {
        self.create(name, operands, &[ty], attributes).results()[0]
    }

    fn create(
        &self,
        name: &str,
        operands: &[Value<'m>],
        results: &[MlirType],
        attributes: &[(&str, MlirAttribute)],
    ) -> Operation<'m> {
        let api = self.api;
        let operands: Vec<_> = operands.iter().map(|operand| operand.0).collect();
        let raw = unsafe {
            let attributes: Vec<_> = attributes
                .iter()
                .map(|(name, attribute)| MlirNamedAttribute {
                    name: (api.mlirIdentifierGet)(self.context, MlirStringRef::new(name)),
                    attribute: *attribute,
                })
                .collect();
            let mut state = (api.mlirOperationStateGet)(MlirStringRef::new(name), self.location);
            (api.mlirOperationStateAddResults)(
                &mut state,
                results.len() as isize,
                results.as_ptr(),
            );
            (api.mlirOperationStateAddOperands)(
                &mut state,
                operands.len() as isize,
                operands.as_ptr(),
            );
            (api.mlirOperationStateAddAttributes)(
                &mut state,
                attributes.len() as isize,
                attributes.as_ptr(),
            );
            let raw = (api.mlirOperationCreate)(&mut state);
            assert!(!raw.is_null(), "MLIR creates `{name}`");
            (api.mlirRewriterBaseInsert)(self.raw, raw)
        };
        Operation {
            api,
            raw,
            module: PhantomData,
        }
    }

    fn integer_type(&self, width: u32) -> MlirType {
        unsafe { (self.api.mlirIntegerTypeGet)(self.context, width) }
    }

    fn integer(&self, width: u32, value: i64) -> MlirAttribute {
        unsafe { (self.api.mlirIntegerAttrGet)(self.integer_type(width), value) }
    }

    fn text(&self, text: &str) -> MlirAttribute {
        unsafe { (self.api.mlirStringAttrGet)(self.context, MlirStringRef::new(text)) }
    }

    fn segment_sizes<const N: usize>(&self, sizes: [i32; N]) -> MlirAttribute {
        unsafe { (self.api.mlirDenseI32ArrayGet)(self.context, N as isize, sizes.as_ptr()) }
    }
}

fn code<T: PartialEq>(by_code: &[T], value: T) -> i64 {
    by_code
        .iter()
        .position(|candidate| *candidate == value)
        .expect("every variant has a CIRCT code") as i64
}
