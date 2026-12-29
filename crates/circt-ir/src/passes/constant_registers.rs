use super::narrow_state::{states, Narrowing};
use crate::cell::Declarations;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::reachable_bits::ReachableBits;
use crate::rewrite::rewrite_module;
use crate::view::Design;

/// Looks at all registers and latches of a module together, so it also finds a bit that
/// only a loop through several of them keeps constant.
#[derive(Clone)]
pub(super) struct ConstantRegisters;

impl Pass for ConstantRegisters {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "constant-registers";
    const SUMMARY: &'static str = "Replace register and latch bits that never change";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            let reachable = ReachableBits::of(module);
            let narrowings = states(module).filter_map(|state| {
                let bits = reachable.value(state.results()[0]);
                Narrowing::new(state, &bits.variable(), bits.one())
            });
            let narrowings: Vec<_> = narrowings.collect();
            rewrite_module(module, |rewriter| {
                for narrowing in narrowings {
                    narrowing.apply(rewriter, &mut declarations);
                }
            });
        }
        Ok(())
    }
}
