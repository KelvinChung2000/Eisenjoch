use std::marker::PhantomData;
use std::ptr;

use crate::ffi::{Handle, MlirAttribute, MlirNamedAttribute, MlirStringRef, MlirType};
use crate::operation::{Operation, Value};
use crate::view::{Memory, MemoryRead, MemoryWrite, ReadUnderWrite, WriteUnderWrite};

#[derive(Clone, Copy)]
pub(crate) struct Builder<'m> {
    pub(crate) anchor: Operation<'m>,
    pub(crate) origin: Operation<'m>,
}

impl<'m> Builder<'m> {
    pub(crate) fn not(self, value: Value<'m>) -> Value<'m> {
        let ones = self.integer(1, 1);
        let ones = self.value("hw.constant", &[], self.integer_type(1), &[("value", ones)]);
        self.value("comb.xor", &[value, ones], self.integer_type(1), &[])
    }

    pub(crate) fn and(self, values: &[Value<'m>]) -> Value<'m> {
        self.value("comb.and", values, self.integer_type(1), &[])
    }

    pub(crate) fn memory(self, memory: &Memory<'_>) -> Value<'m> {
        let api = self.anchor.api;
        let mask_width = memory
            .mask_width
            .as_ref()
            .map_or(ptr::null(), ptr::from_ref);
        let context = unsafe { (api.mlirOperationGetContext)(self.anchor.raw) };
        let ty = unsafe { (api.seqFirMemTypeGet)(context, memory.depth, memory.width, mask_width) };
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

    pub(crate) fn memory_read(self, read: MemoryRead<'m>, ty: MlirType) -> Value<'m> {
        let mut operands = vec![read.memory, read.address, read.clock];
        operands.extend(read.enable);
        self.value("seq.firmem.read_port", &operands, ty, &[])
    }

    pub(crate) fn memory_write(self, write: MemoryWrite<'m>) {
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
        self,
        name: &str,
        operands: &[Value<'m>],
        ty: MlirType,
        attributes: &[(&str, MlirAttribute)],
    ) -> Value<'m> {
        self.create(name, operands, &[ty], attributes).results()[0]
    }

    fn create(
        self,
        name: &str,
        operands: &[Value<'m>],
        results: &[MlirType],
        attributes: &[(&str, MlirAttribute)],
    ) -> Operation<'m> {
        let api = self.anchor.api;
        let operands: Vec<_> = operands.iter().map(|operand| operand.0).collect();
        let raw = unsafe {
            let context = (api.mlirOperationGetContext)(self.anchor.raw);
            let attributes: Vec<_> = attributes
                .iter()
                .map(|(name, attribute)| MlirNamedAttribute {
                    name: (api.mlirIdentifierGet)(context, MlirStringRef::new(name)),
                    attribute: *attribute,
                })
                .collect();
            let location = (api.mlirOperationGetLocation)(self.origin.raw);
            let mut state = (api.mlirOperationStateGet)(MlirStringRef::new(name), location);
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
            let block = (api.mlirOperationGetBlock)(self.anchor.raw);
            (api.mlirBlockInsertOwnedOperationBefore)(block, self.anchor.raw, raw);
            raw
        };
        Operation {
            api,
            raw,
            module: PhantomData,
        }
    }

    fn integer_type(self, width: u32) -> MlirType {
        let api = self.anchor.api;
        unsafe { (api.mlirIntegerTypeGet)((api.mlirOperationGetContext)(self.anchor.raw), width) }
    }

    fn integer(self, width: u32, value: i64) -> MlirAttribute {
        unsafe { (self.anchor.api.mlirIntegerAttrGet)(self.integer_type(width), value) }
    }

    fn text(self, text: &str) -> MlirAttribute {
        let api = self.anchor.api;
        unsafe {
            let context = (api.mlirOperationGetContext)(self.anchor.raw);
            (api.mlirStringAttrGet)(context, MlirStringRef::new(text))
        }
    }

    fn segment_sizes<const N: usize>(self, sizes: [i32; N]) -> MlirAttribute {
        let api = self.anchor.api;
        unsafe {
            let context = (api.mlirOperationGetContext)(self.anchor.raw);
            (api.mlirDenseI32ArrayGet)(context, N as isize, sizes.as_ptr())
        }
    }
}

fn code<T: PartialEq>(by_code: &[T], value: T) -> i64 {
    by_code
        .iter()
        .position(|candidate| *candidate == value)
        .expect("every variant has a CIRCT code") as i64
}
