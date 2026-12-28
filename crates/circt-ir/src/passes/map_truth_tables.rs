use num_bigint::BigUint;

use crate::cell::{Cell, Declarations, Setting};
use crate::operation::Operation;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::known_cell::{KnownCell, TABLE, WIDTH};
use crate::view::{Constant, Design, OpKind};

/// Makes a `$lut` cell of Yosys for every truth table. Bit `i` of its parameter `LUT`
/// is the output for the input word `A` with the value `i`.
#[derive(Clone)]
pub(super) struct MapTruthTables;

impl Pass for MapTruthTables {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-truth-tables";
    const SUMMARY: &'static str = "Turn truth tables into $lut cells";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            let operations: Vec<_> = module.operation().body().collect();
            rewrite_module(module, |rewriter| {
                let mut count = 0;
                for operation in operations {
                    if let Some(OpKind::TruthTable(table)) = OpKind::read(operation) {
                        let name = format!("lut_{count}");
                        map(rewriter, &mut declarations, operation, &table, &name);
                        count += 1;
                    }
                }
            });
        }
        Ok(())
    }
}

/// The first operand of a truth table is the most significant bit of its index.
fn map<'m>(
    rewriter: &mut Rewriter<'m>,
    declarations: &mut Declarations<'m>,
    operation: Operation<'m>,
    table: &[bool],
    name: &str,
) {
    rewriter.insert_before(operation, operation);
    let operands = operation.operands();
    let inputs = match operands.as_slice() {
        [input] => *input,
        inputs => rewriter.concat(inputs),
    };
    let mut bits = BigUint::ZERO;
    for (index, value) in (0..).zip(table) {
        bits.set_bit(index, *value);
    }
    let integer = |width, value| Setting::Integer(Constant::new(width, &value));
    let lut = KnownCell::Lut;
    let cell = Cell {
        module: lut.name().to_owned(),
        inputs: vec![(lut.input().to_owned(), inputs)],
        outputs: vec![(lut.output().to_owned(), 1)],
        parameters: vec![
            (WIDTH.to_owned(), integer(32, operands.len().into())),
            (TABLE.to_owned(), integer(table.len() as u32, bits)),
        ],
    };
    let output = rewriter.instance(declarations, name, &cell)[0];
    unsafe { rewriter.replace(operation, output) };
}
