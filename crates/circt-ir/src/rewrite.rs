use std::cell::RefCell;
use std::ffi::{c_int, c_uint, c_void};
use std::marker::PhantomData;
use std::ptr;

use num_bigint::BigUint;

use crate::cell::{Cell, Declarations, Setting};
use crate::ffi::{
    Api, Handle, MlirAttribute, MlirContext, MlirLocation, MlirLogicalResult, MlirNamedAttribute,
    MlirOperation, MlirPatternRewriter, MlirRewritePattern, MlirRewritePatternCallbacks,
    MlirRewriterBase, MlirStringRef, MlirType,
};
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::target::TargetCosts;
use crate::timing::Slack;
use crate::view::{HwModule, Predicate, Register, ResetKind, Type};
use crate::wiring::Bit;

/// A chain of registers takes several iterations, one after the other.
const MAX_ITERATIONS: i64 = 1000;
const TWO_STATE: &str = "twoState";
const NAME_HINT: &str = "sv.namehint";

const VERILOG_ATTRIBUTES: &str = "sv.attributes";
const INIT: &str = "init";

impl<'m> Operation<'m> {
    pub(crate) fn name_hint(self) -> Option<&'m str> {
        self.string(NAME_HINT)
    }

    /// The value before the first clock edge that [`Rewriter::initialised`] gives a net.
    pub(crate) fn initial_value(self) -> Option<bool> {
        let api = self.api;
        self.attribute(VERILOG_ATTRIBUTES)?;
        let mut attributes = self.elements(VERILOG_ATTRIBUTES);
        let init = attributes.find(
            |attribute| unsafe { (api.svSVAttributeAttrGetName)(*attribute).str() } == INIT,
        )?;
        Some(unsafe { (api.svSVAttributeAttrGetExpression)(init).str() } == "1'b1")
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Root {
    Add,
    Mul,
    Sub,
    Mux,
    Register,
    ArrayGet,
}

impl Root {
    fn name(self) -> &'static str {
        match self {
            Self::Add => "comb.add",
            Self::Mul => "comb.mul",
            Self::Sub => "comb.sub",
            Self::Mux => "comb.mux",
            Self::Register => "seq.firreg",
            Self::ArrayGet => "hw.array_get",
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

/// A pattern that can lengthen a path. It asks whether the path has the slack for
/// that.
pub(crate) trait TimedPattern {
    fn roots(&self) -> &'static [Root];

    /// Returns `None` where the pattern does not match, before it makes any op.
    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        slack: &Slack<'_, 'm>,
    ) -> Option<Vec<Replacement<'m>>>;
}

impl<P: RewritePattern> TimedPattern for P {
    fn roots(&self) -> &'static [Root] {
        RewritePattern::roots(self)
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        _: &Slack<'_, 'm>,
    ) -> Option<Vec<Replacement<'m>>> {
        RewritePattern::rewrite(self, root, rewriter)
    }
}

/// Applies the patterns and CIRCT's folds until none of them matches.
pub(crate) fn rewrite_greedily(
    module: HwModule<'_>,
    patterns: &[&dyn RewritePattern],
) -> Result<(), PassFailure> {
    let bound = patterns.iter().map(|pattern| BoundPattern {
        api: module.operation().api,
        roots: pattern.roots(),
        apply: Box::new(|root, rewriter| {
            let replacements = pattern.rewrite(root, rewriter)?;
            rewriter.replace_all(&replacements);
            Some(())
        }),
    });
    let bound: Vec<_> = bound.collect();
    drive_greedily(module, &bound)
}

/// As [`rewrite_greedily`], with a slack that follows each rewrite.
pub(crate) fn rewrite_within_slack(
    module: HwModule<'_>,
    costs: &dyn TargetCosts,
    patterns: &[&dyn TimedPattern],
) -> Result<(), PassFailure> {
    let slack = RefCell::new(Slack::of(costs, module));
    let bound = patterns.iter().map(|pattern| BoundPattern {
        api: module.operation().api,
        roots: pattern.roots(),
        apply: Box::new(|root, rewriter| {
            let mut slack = slack.borrow_mut();
            let replacements = pattern.rewrite(root, rewriter, &slack)?;
            rewriter.replace_all(&replacements);
            let values: Vec<_> = replacements.iter().map(|new| new.value).collect();
            slack.follow(&rewriter.made.borrow(), &values);
            Some(())
        }),
    });
    let bound: Vec<_> = bound.collect();
    drive_greedily(module, &bound)
}

fn drive_greedily<'m>(
    module: HwModule<'m>,
    patterns: &[BoundPattern<'_, 'm>],
) -> Result<(), PassFailure> {
    let Operation { api, raw, .. } = module.operation();
    let callbacks = || MlirRewritePatternCallbacks {
        construct: None,
        destruct: None,
        match_and_rewrite,
    };
    let status = unsafe {
        let context = (api.mlirOperationGetContext)(raw);
        let set = (api.mlirRewritePatternSetCreate)(context);
        for pattern in patterns {
            for root in pattern.roots {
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
        (api.mlirGreedyRewriteDriverConfigSetMaxIterations)(config, MAX_ITERATIONS);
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

type Apply<'p, 'm> = dyn Fn(Operation<'m>, &mut Rewriter<'m>) -> Option<()> + 'p;

struct BoundPattern<'p, 'm> {
    api: &'static Api,
    roots: &'static [Root],
    apply: Box<Apply<'p, 'm>>,
}

extern "C" fn match_and_rewrite(
    _: MlirRewritePattern,
    root: MlirOperation,
    rewriter: MlirPatternRewriter,
    pattern: *mut c_void,
) -> MlirLogicalResult {
    let BoundPattern { api, apply, .. } = unsafe { &*pattern.cast::<BoundPattern<'_, '_>>() };
    let root = unsafe { Operation::from_raw(api, root) };
    let raw = unsafe { (api.mlirPatternRewriterAsBase)(rewriter) };
    match apply(root, &mut Rewriter::new(root, raw)) {
        Some(()) => MlirLogicalResult::SUCCESS,
        None => MlirLogicalResult::FAILURE,
    }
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
    made: RefCell<Vec<Operation<'m>>>,
}

pub(crate) fn rewrite_module<'m, T>(
    module: HwModule<'m>,
    rewrite: impl FnOnce(&mut Rewriter<'m>) -> T,
) -> T {
    let operation = module.operation();
    let api = operation.api;
    let raw = unsafe { (api.mlirIRRewriterCreateFromOp)(operation.raw) };
    let result = rewrite(&mut Rewriter::new(operation, raw));
    unsafe { (api.mlirIRRewriterDestroy)(raw) };
    result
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
            made: RefCell::default(),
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

    fn replace_all(&mut self, replacements: &[Replacement<'m>]) {
        for Replacement { operation, value } in replacements {
            unsafe { self.replace(*operation, *value) };
        }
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

    /// Replaces an op by one value for each of its results.
    ///
    /// # Safety
    /// No copy of `operation` or of its results may be used again.
    pub(crate) unsafe fn replace_results(
        &mut self,
        operation: Operation<'m>,
        values: &[Value<'m>],
    ) {
        let values: Vec<_> = values.iter().map(|value| value.0).collect();
        unsafe {
            (self.api.mlirRewriterBaseReplaceOpWithValues)(
                self.raw,
                operation.raw,
                values.len() as isize,
                values.as_ptr(),
            )
        };
    }

    /// A copy of an op of another module, which keeps its operands and takes the
    /// location of the origin.
    pub(crate) fn copy(&self, foreign: Operation<'_>) -> Operation<'m> {
        let api = self.api;
        unsafe {
            let copy = (api.mlirOperationClone)(foreign.raw);
            (api.mlirOperationSetLocation)(copy, self.location);
            Operation::from_raw(api, (api.mlirRewriterBaseInsert)(self.raw, copy))
        }
    }

    /// Makes an instance of a declared module refer to another declaration.
    pub(crate) fn retarget(&self, instance: Operation<'m>, name: &str, symbol: &str) {
        instance.set_attribute("instanceName", self.string(name));
        instance.set_attribute("moduleName", self.symbol(symbol));
    }

    pub(crate) fn rename_register(&self, register: Operation<'m>, name: &str) {
        register.set_attribute("name", self.string(name));
    }

    /// Instantiates `cell` and declares its module if the design does not. A
    /// declaration changes the design, so only a pass over a
    /// [`Design`](crate::view::Design) can add cells.
    pub(crate) fn instance(
        &self,
        declarations: &mut Declarations<'m>,
        name: &str,
        cell: &Cell<'m>,
    ) -> Vec<Value<'m>> {
        let symbol = declarations.declare(&cell.interface(|value| value.width(self.api)));
        let operands: Vec<_> = cell.inputs.iter().map(|(_, value)| *value).collect();
        let outputs = cell.outputs.iter();
        let results: Vec<_> = outputs
            .map(|(_, width)| self.integer_type(*width))
            .collect();
        let names = |names: &mut dyn Iterator<Item = &String>| {
            let names: Vec<_> = names.map(|name| self.string(name)).collect();
            self.array(&names)
        };
        let parameters = cell.parameters.iter().map(|(name, setting)| {
            let (ty, value) = match setting {
                Setting::Integer(constant) => (
                    self.integer_type(constant.width),
                    self.wide_integer(constant.width, &constant.value()),
                ),
                Setting::Text(text) => (
                    unsafe { (self.api.mlirNoneTypeGet)(self.context) },
                    self.string(text),
                ),
            };
            unsafe { (self.api.hwParamDeclAttrGet)(MlirStringRef::new(name), ty, value) }
        });
        let parameters: Vec<_> = parameters.collect();
        let attributes = [
            ("instanceName", self.string(name)),
            ("moduleName", self.symbol(&symbol)),
            (
                "argNames",
                names(&mut cell.inputs.iter().map(|(name, _)| name)),
            ),
            (
                "resultNames",
                names(&mut cell.outputs.iter().map(|(name, _)| name)),
            ),
            ("parameters", self.array(&parameters)),
        ];
        self.create("hw.instance", &operands, &results, &attributes)
            .results()
    }

    fn symbol(&self, symbol: &str) -> MlirAttribute {
        unsafe { (self.api.mlirFlatSymbolRefAttrGet)(self.context, MlirStringRef::new(symbol)) }
    }

    /// A net that has `value` before the first clock edge, as the `init` attribute of
    /// Verilog says.
    pub(crate) fn initialised(&self, net: Value<'m>, value: bool) -> Value<'m> {
        let text = if value { "1'b1" } else { "1'b0" };
        let init = unsafe {
            let (name, text) = (MlirStringRef::new(INIT), MlirStringRef::new(text));
            (self.api.svSVAttributeAttrGet)(self.context, name, text, false)
        };
        let attributes = [(VERILOG_ATTRIBUTES, self.array(&[init]))];
        self.value("hw.wire", &[net], net.raw_type(self.api), &attributes)
    }

    /// # Safety
    /// Nothing may read a result of `operation`, and no copy of it may be used again.
    pub(crate) unsafe fn erase(&mut self, operation: Operation<'m>) {
        unsafe { (self.api.mlirRewriterBaseEraseOp)(self.raw, operation.raw) };
    }

    pub(crate) fn wire(&self, value: Value<'m>) -> Value<'m> {
        self.value("hw.wire", &[value], value.raw_type(self.api), &[])
    }

    /// Bit `index` of an integer or a clock, as an integer.
    pub(crate) fn bit(&self, value: Value<'m>, index: u32) -> Value<'m> {
        match Type::of(self.api, value) {
            Some(Type::Clock) => self.value("seq.from_clock", &[value], self.integer_type(1), &[]),
            _ if value.width(self.api) == 1 => value,
            _ => self.extract(value, index, 1),
        }
    }

    /// A word of the type of `word` that has `replace` applied to each bit, the least
    /// significant one first. `replace` gets the index, what the wiring ends at and the
    /// net, and keeps the bit with `None`.
    pub(crate) fn replace_bits(
        &self,
        word: Value<'m>,
        mut replace: impl FnMut(u32, Bit<'m>, Value<'m>) -> Option<Value<'m>>,
    ) -> Value<'m> {
        let mut changed = false;
        let bits = (0..).zip(Bit::all(self.api, word));
        let mut nets: Vec<_> = bits
            .map(|(index, bit)| {
                let net = self.bit(word, index);
                let new = replace(index, bit, net);
                changed |= new.is_some();
                new.unwrap_or(net)
            })
            .collect();
        if !changed {
            return word;
        }
        nets.reverse();
        let net = match nets.as_slice() {
            [net] => *net,
            nets => self.concat(nets),
        };
        match Type::of(self.api, word) {
            Some(Type::Clock) => self.value("seq.to_clock", &[net], word.raw_type(self.api), &[]),
            _ => net,
        }
    }

    /// Names the value for the export, unless it has a name.
    pub(crate) fn suggest_name(&self, value: Value<'m>, name: &str) {
        if let Some(source) = value.defining_operation(self.api) {
            if source.attribute(NAME_HINT).is_none() {
                source.set_attribute(NAME_HINT, self.string(name));
            }
        }
    }

    /// The constant `value` modulo 2 to the power of `width`.
    pub(crate) fn constant(&self, width: u32, value: &BigUint) -> Value<'m> {
        let value = self.wide_integer(width, value);
        self.value(
            "hw.constant",
            &[],
            self.integer_type(width),
            &[("value", value)],
        )
    }

    /// A register with the name, the clock and the reset signal of `origin`.
    pub(crate) fn register_like(
        &self,
        origin: Operation<'m>,
        next: Value<'m>,
        reset_value: Option<Value<'m>>,
        preset: Option<&BigUint>,
    ) -> Operation<'m> {
        let mut operands = origin.operands();
        operands[0] = next;
        if let Some(value) = reset_value {
            operands[3] = value;
        }
        let ty = next.raw_type(self.api);
        let preset = preset.map(|value| self.wide_integer(next.width(self.api), value));
        let attributes: Vec<_> = ["name", "isAsync"]
            .into_iter()
            .filter_map(|name| Some((name, origin.attribute(name)?)))
            .chain(preset.map(|preset| ("preset", preset)))
            .collect();
        self.create("seq.firreg", &operands, &[ty], &attributes)
    }

    /// A `seq.firreg` with the pins of `register`. The reset outranks the enable.
    pub(crate) fn register(&self, name: &str, register: &Register<'m>) -> Value<'m> {
        let Register { next, clock, .. } = *register;
        let ty = next.raw_type(self.api);
        let mut operands = vec![next, clock];
        let mut attributes = vec![("name", self.string(name))];
        if let Some(reset) = &register.reset {
            operands.extend([reset.signal, reset.value]);
            if reset.kind == ResetKind::Asynchronous {
                let unit = unsafe { (self.api.mlirUnitAttrGet)(self.context) };
                attributes.push(("isAsync", unit));
            }
        }
        if let Some(preset) = &register.preset {
            attributes.push(("preset", self.wide_integer(preset.width, &preset.value())));
        }
        let operation = self.create("seq.firreg", &operands, &[ty], &attributes);
        let held = operation.results()[0];
        if let Some(enable) = register.enable {
            operation.set_operand(0, self.mux(enable, next, held));
        }
        held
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

    /// The complement of every bit.
    pub(crate) fn not(&self, value: Value<'m>) -> Value<'m> {
        let width = value.width(self.api);
        let ones = (BigUint::from(1_u8) << width) - 1_u8;
        self.xor(&[value, self.constant(width, &ones)])
    }

    /// The output of a LUT. The first input is the most significant bit of the index
    /// into `table`.
    pub(crate) fn truth_table(&self, inputs: &[Value<'m>], table: &[bool]) -> Value<'m> {
        let table: Vec<_> = table.iter().map(|output| c_int::from(*output)).collect();
        let table = unsafe {
            (self.api.mlirDenseBoolArrayGet)(self.context, table.len() as isize, table.as_ptr())
        };
        let attributes = [("lookupTable", table)];
        self.value(
            "comb.truth_table",
            inputs,
            self.integer_type(1),
            &attributes,
        )
    }

    pub(crate) fn extract(&self, value: Value<'m>, low_bit: u32, width: u32) -> Value<'m> {
        let low_bit = self.integer(32, low_bit.into());
        let ty = self.integer_type(width);
        self.value("comb.extract", &[value], ty, &[("lowBit", low_bit)])
    }

    pub(crate) fn replicate(&self, bit: Value<'m>, width: u32) -> Value<'m> {
        self.value("comb.replicate", &[bit], self.integer_type(width), &[])
    }

    /// The bits of `value` as the type of `like`.
    pub(crate) fn bitcast(&self, value: Value<'m>, like: Value<'m>) -> Value<'m> {
        self.value("hw.bitcast", &[value], like.raw_type(self.api), &[])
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
        let sign = || self.extract(value, value.width(self.api) - 1, 1);
        match width - value.width(self.api) {
            0 => value,
            1 => self.concat(&[sign(), value]),
            padding => self.concat(&[self.replicate(sign(), padding), value]),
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
        let operation = Operation {
            api,
            raw,
            module: PhantomData,
        };
        self.made.borrow_mut().push(operation);
        operation
    }

    fn string(&self, text: &str) -> MlirAttribute {
        unsafe { (self.api.mlirStringAttrGet)(self.context, MlirStringRef::new(text)) }
    }

    fn array(&self, elements: &[MlirAttribute]) -> MlirAttribute {
        let count = elements.len() as isize;
        unsafe { (self.api.mlirArrayAttrGet)(self.context, count, elements.as_ptr()) }
    }

    fn integer_type(&self, width: u32) -> MlirType {
        unsafe { (self.api.mlirIntegerTypeGet)(self.context, width) }
    }

    /// The attribute for `value` modulo 2 to the power of `width`.
    fn wide_integer(&self, width: u32, value: &BigUint) -> MlirAttribute {
        let mut words = (value % (BigUint::from(1_u8) << width)).to_u64_digits();
        words.resize(width.div_ceil(64).max(1) as usize, 0);
        let ty = self.integer_type(width);
        unsafe { (self.api.mlirIntegerAttrGetFromWords)(ty, words.len() as c_uint, words.as_ptr()) }
    }

    fn integer(&self, width: u32, value: i64) -> MlirAttribute {
        unsafe { (self.api.mlirIntegerAttrGet)(self.integer_type(width), value) }
    }
}
