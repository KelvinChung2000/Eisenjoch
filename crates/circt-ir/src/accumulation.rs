use crate::known_bits::extent;
use crate::operation::{Operation, Value};
use crate::target::{Dsps, Sites, TargetCosts};
use crate::view::OpKind;

/// The sum that a product feeds and nothing else. A DSP takes in the adder.
pub(crate) struct Accumulation<'m> {
    /// The result of the last adder of the sum.
    pub(crate) sum: Value<'m>,
    /// The width of the adder that the DSP takes in.
    pub(crate) adder_width: u32,
    /// The product goes through a register first.
    pub(crate) registered: bool,
}

impl<'m> Accumulation<'m> {
    pub(crate) fn of(multiplication: Operation<'m>) -> Option<Self> {
        let api = multiplication.api;
        let mut value = multiplication.results()[0];
        let mut registered = false;
        let mut adder_width = None;
        while value.has_one_use(api) {
            let user = value.users(api).next().expect("the value has one use");
            match OpKind::read(user) {
                Some(OpKind::Concat | OpKind::Extract { .. }) => {}
                Some(OpKind::Register(_)) if adder_width.is_none() => registered = true,
                Some(OpKind::Add | OpKind::Sub) => {
                    adder_width.get_or_insert(extent(api, user.results()[0]).width);
                }
                _ => break,
            }
            value = user.results()[0];
        }
        adder_width.map(|adder_width| Self {
            sum: value,
            adder_width,
            registered,
        })
    }

    /// The LUT sites of the adder. A cascade of several DSPs already uses its adders.
    pub(crate) fn absorbed(&self, costs: &dyn TargetCosts, dsps: Dsps) -> Sites {
        if dsps == Dsps(1) {
            costs.adder(self.adder_width).sites
        } else {
            Sites(0)
        }
    }
}
