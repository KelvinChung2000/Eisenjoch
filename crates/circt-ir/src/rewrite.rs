use std::ffi::{c_uint, c_void};
use std::marker::PhantomData;
use std::ptr;

use num_bigint::BigUint;

use crate::ffi::{
    Api, Handle, MlirAttribute, MlirContext, MlirLocation, MlirLogicalResult, MlirNamedAttribute,
    MlirOperation, MlirPatternRewriter, MlirRewritePattern, MlirRewritePatternCallbacks,
    MlirRewriterBase, MlirStringRef, MlirType,
};
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::view::{
    code, HwModule, Memory, MemoryRead, MemoryWrite, Predicate, ReadUnderWrite, WriteUnderWrite,
};

const TWO_STATE: &str = "twoState";
const NAME_HINT: &str = "sv.namehint";

#[derive(Clone, Copy)]
pub(crate) enum Root {
    Add,
    Mul,
    Sub,
    Mux,
}

impl Root {
    fn name(self) -> &'static str {
        match self {
            Self::Add => "comb.add",
            Self::Mul => "comb.mul",
            Self::Sub => "comb.sub",
            Self::Mux => "comb.mux",
        }
    }
}

/// An op with one result, and the value that takes over all uses of that result.
pub(crate) struct Replacement<'m> {
    pub(crate) operation: Operation<'m>,
    pub(crate) value: Value<'m>,
}

/// A rewrite that MLIR's greedy driver tries on each op of the kinds in `roots`.
pub(crate) trait RewritePattern: Sync {
    fn roots(&self) -> &'static [Root];

    /// Returns `None` where the pattern does not match, before it makes any op.
    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>>;
}

/// Applies the patterns and CIRCT's folds until none of them matches.
pub(crate) fn rewrite_greedily(
    module: HwModule<'_>,
    patterns: &[&dyn RewritePattern],
) -> Result<(), PassFailure> {
    let Operation { api, raw, .. } = module.operation();
    let callbacks = || MlirRewritePatternCallbacks {
        construct: None,
        destruct: None,
        match_and_rewrite,
    };
    let bound: Vec<_> = patterns
        .iter()
        .map(|pattern| BoundPattern {
            api,
            pattern: *pattern,
        })
        .collect();
    let status = unsafe {
        let context = (api.mlirOperationGetContext)(raw);
        let set = (api.mlirRewritePatternSetCreate)(context);
        for pattern in &bound {
            for root in pattern.pattern.roots() {
                let pattern = (api.mlirOpRewritePatternCreate)(
                    MlirStringRef::new(root.name()),
                    1,
                    context,
                    callbacks(),
                    ptr::from_ref(pattern).cast_mut().cast(),
                    0,
                    ptr::null(),
                );
                (api.mlirRewritePatternSetAdd)(set, pattern);
            }
        }
        let set = (api.mlirFreezeRewritePattern)(set);
        let config = (api.mlirGreedyRewriteDriverConfigCreate)();
        let status = (api.mlirApplyPatternsAndFoldGreedilyWithOp)(raw, set, config);
        (api.mlirGreedyRewriteDriverConfigDestroy)(config);
        (api.mlirFrozenRewritePatternSetDestroy)(set);
        status
    };
    status
        .is_success()
        .then_some(())
        .ok_or(PassFailure::NoFixedPoint)
}

struct BoundPattern<'p> {
    api: &'static Api,
    pattern: &'p dyn RewritePattern,
}

extern "C" fn match_and_rewrite(
    _: MlirRewritePattern,
    root: MlirOperation,
    rewriter: MlirPatternRewriter,
    pattern: *mut c_void,
) -> MlirLogicalResult {
    let BoundPattern { api, pattern } = unsafe { &*pattern.cast::<BoundPattern<'_>>() };
    let root = unsafe { Operation::from_raw(api, root) };
    let raw = unsafe { (api.mlirPatternRewriterAsBase)(rewriter) };
    let mut rewriter = Rewriter::new(root, raw);
    let Some(replacements) = pattern.rewrite(root, &mut rewriter) else {
        return MlirLogicalResult::FAILURE;
    };
    for Replacement { operation, value } in replacements {
        unsafe { rewriter.replace(operation, value) };
    }
    MlirLogicalResult::SUCCESS
}

/// The one way to create, replace and erase ops. New ops go before the anchor.
/// They carry the locations of the ops that they come from, and `bin` if all of
/// those carry it.
pub(crate) struct Rewriter<'m> {
    api: &'static Api,
    raw: MlirRewriterBase,
    context: MlirContext,
    location: MlirLocation,
    two_state: bool,
    module: PhantomData<&'m ()>,
}

pub(crate) fn rewrite_module<'m>(module: HwModule<'m>, rewrite: impl FnOnce(&mut Rewriter<'m>)) {
    let operation = module.operation();
    let api = operation.api;
    let raw = unsafe { (api.mlirIRRewriterCreateFromOp)(operation.raw) };
    rewrite(&mut Rewriter::new(operation, raw));
    unsafe { (api.mlirIRRewriterDestroy)(raw) };
}

impl<'m> Rewriter<'m> {
    fn new(origin: Operation<'m>, raw: MlirRewriterBase) -> Self {
        let api = origin.api;
        Self {
            api,
            raw,
            context: unsafe { (api.mlirOperationGetContext)(origin.raw) },
            location: origin.raw_location(),
            two_state: origin.attribute(TWO_STATE).is_some(),
            module: PhantomData,
        }
    }

    pub(crate) fn api(&self) -> &'static Api {
        self.api
    }

    pub(crate) fn insert_before(&mut self, anchor: Operation<'m>, origin: Operation<'m>) {
        unsafe { (self.api.mlirRewriterBaseSetInsertionPointBefore)(self.raw, anchor.raw) };
        self.derive_from(&[origin]);
    }

    /// Gives the ops that follow the locations and the `bin` flag of `origins`.
    pub(crate) fn derive_from(&mut self, origins: &[Operation<'m>]) {
        let locations: Vec<_> = origins.iter().map(|origin| origin.raw_location()).collect();
        self.location = unsafe {
            (self.api.mlirLocationFusedGet)(
                self.context,
                locations.len() as isize,
                locations.as_ptr(),
                MlirAttribute::NULL,
            )
        };
        self.two_state = origins
            .iter()
            .all(|origin| origin.attribute(TWO_STATE).is_some());
    }

    /// Replaces the result of `operation`, which passes its name hint on.
    ///
    /// # Safety
    /// No copy of `operation` or of its result may be used again.
    pub(crate) unsafe fn replace(&mut self, operation: Operation<'m>, value: Value<'m>) {
        if let (Some(hint), Some(source)) = (
            operation.attribute(NAME_HINT),
            value.defining_operation(self.api),
        ) {
            if source.attribute(NAME_HINT).is_none() {
                source.set_attribute(NAME_HINT, hint);
            }
        }
        unsafe {
            (self.api.mlirRewriterBaseReplaceOpWithValues)(self.raw, operation.raw, 1, &value.0)
        };
    }

    /// # Safety
    /// The results must have no uses, and no copy of the op or of a result may be used again.
    pub(crate) unsafe fn erase(&mut self, operation: Operation<'m>) {
        unsafe { (self.api.mlirRewriterBaseEraseOp)(self.raw, operation.raw) };
    }

    /// The constant `value` modulo 2 to the power of `width`.
    pub(crate) fn constant(&self, width: u32, value: &BigUint) -> Value<'m> {
        let mut words = (value % (BigUint::from(1_u8) << width)).to_u64_digits();
        words.resize(width.div_ceil(64).max(1) as usize, 0);
        let ty = self.integer_type(width);
        let value = unsafe {
            (self.api.mlirIntegerAttrGetFromWords)(ty, words.len() as c_uint, words.as_ptr())
        };
        self.value("hw.constant", &[], ty, &[("value", value)])
    }

    pub(crate) fn add(&self, values: &[Value<'m>]) -> Value<'m> {
        self.variadic("comb.add", values)
    }

    pub(crate) fn mul(&self, values: &[Value<'m>]) -> Value<'m> {
        self.variadic("comb.mul", values)
    }

    pub(crate) fn and(&self, values: &[Value<'m>]) -> Value<'m> {
        self.variadic("comb.and", values)
    }

    pub(crate) fn or(&self, values: &[Value<'m>]) -> Value<'m> {
        self.variadic("comb.or", values)
    }

    pub(crate) fn xor(&self, values: &[Value<'m>]) -> Value<'m> {
        self.variadic("comb.xor", values)
    }

    pub(crate) fn sub(&self, left: Value<'m>, right: Value<'m>) -> Value<'m> {
        self.comb("comb.sub", &[left, right], left.raw_type(self.api))
    }

    pub(crate) fn shl(&self, value: Value<'m>, amount: Value<'m>) -> Value<'m> {
        self.comb("comb.shl", &[value, amount], value.raw_type(self.api))
    }

    pub(crate) fn mux(
        &self,
        select: Value<'m>,
        when_true: Value<'m>,
        when_false: Value<'m>,
    ) -> Value<'m> {
        let ty = when_true.raw_type(self.api);
        self.comb("comb.mux", &[select, when_true, when_false], ty)
    }

    pub(crate) fn compare(
        &self,
        predicate: Predicate,
        left: Value<'m>,
        right: Value<'m>,
    ) -> Value<'m> {
        let mut attributes = vec![("predicate", self.integer(64, predicate.code()))];
        attributes.extend(self.two_state());
        let ty = self.integer_type(1);
        self.value("comb.icmp", &[left, right], ty, &attributes)
    }

    /// The complement of a single bit.
    pub(crate) fn not(&self, bit: Value<'m>) -> Value<'m> {
        self.xor(&[bit, self.constant(1, &BigUint::from(1_u8))])
    }

    pub(crate) fn extract(&self, value: Value<'m>, low_bit: u32, width: u32) -> Value<'m> {
        let low_bit = self.integer(32, low_bit.into());
        let ty = self.integer_type(width);
        self.value("comb.extract", &[value], ty, &[("lowBit", low_bit)])
    }

    pub(crate) fn replicate(&self, bit: Value<'m>, width: u32) -> Value<'m> {
        self.value("comb.replicate", &[bit], self.integer_type(width), &[])
    }

    /// The values side by side, the most significant one first.
    pub(crate) fn concat(&self, values: &[Value<'m>]) -> Value<'m> {
        let width = values.iter().map(|value| value.width(self.api)).sum();
        self.value("comb.concat", values, self.integer_type(width), &[])
    }

    /// Pads `value` with leading zeros up to `width`.
    pub(crate) fn zero_extend(&self, value: Value<'m>, width: u32) -> Value<'m> {
        match width - value.width(self.api) {
            0 => value,
            padding => self.concat(&[self.constant(padding, &BigUint::ZERO), value]),
        }
    }

    /// Pads `value` with copies of its top bit up to `width`.
    fn sign_extend(&self, value: Value<'m>, width: u32) -> Value<'m> {
        let sign = self.extract(value, value.width(self.api) - 1, 1);
        match width - value.width(self.api) {
            0 => value,
            1 => self.concat(&[sign, value]),
            padding => self.concat(&[self.replicate(sign, padding), value]),
        }
    }

    /// The low `width` bits of `value`, extended where it has fewer.
    pub(crate) fn resize(&self, value: Value<'m>, width: u32, signed: bool) -> Value<'m> {
        if value.width(self.api) > width {
            self.extract(value, 0, width)
        } else if signed {
            self.sign_extend(value, width)
        } else {
            self.zero_extend(value, width)
        }
    }

    /// The low `width` bits of `value` times 2 to the power of `amount`.
    pub(crate) fn shift_left(
        &self,
        value: Value<'m>,
        amount: u32,
        width: u32,
        signed: bool,
    ) -> Value<'m> {
        let zeros = |width| self.constant(width, &BigUint::ZERO);
        match (amount, width.saturating_sub(amount)) {
            (0, _) => self.resize(value, width, signed),
            (_, 0) => zeros(width),
            (_, kept) => self.concat(&[self.resize(value, kept, signed), zeros(amount)]),
        }
    }

    fn variadic(&self, name: &str, values: &[Value<'m>]) -> Value<'m> {
        self.comb(name, values, values[0].raw_type(self.api))
    }

    fn comb(&self, name: &str, operands: &[Value<'m>], ty: MlirType) -> Value<'m> {
        let attributes: Vec<_> = self.two_state().into_iter().collect();
        self.value(name, operands, ty, &attributes)
    }

    fn two_state(&self) -> Option<(&'static str, MlirAttribute)> {
        self.two_state.then(|| {
            (TWO_STATE, unsafe {
                (self.api.mlirUnitAttrGet)(self.context)
            })
        })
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
