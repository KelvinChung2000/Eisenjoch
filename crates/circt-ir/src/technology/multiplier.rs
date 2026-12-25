use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

/// The block of a technology that multiplies, and what it can take in around the
/// product.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Entry")]
pub(crate) struct MultiplierBlock {
    /// The generic cell that a map file of the technology turns into the block.
    pub(crate) cell: String,
    pub(crate) a: Operand,
    pub(crate) b: Operand,
    pub(crate) signs: Signs,
    pub(crate) minimum: Minimum,
    pub(crate) registers: Registers,
    pub(crate) pre_adder: Option<PreAdder>,
    pub(crate) post_adder: Option<PostAdder>,
    pub(crate) cascade: Option<Cascade>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operand {
    pub(crate) width: u32,
    /// The width of the parts of an operand that needs several blocks, but for the top
    /// one.
    pub(crate) part: u32,
}

/// How a block reads its operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Signs {
    /// Both are signed.
    Signed,
    /// Both are signed, or both are unsigned.
    Alike,
    /// Each of them is signed or unsigned.
    Separate,
}

/// The smallest widths of a product that is worth a block. LUTs take a smaller one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Minimum {
    pub(crate) operand: u32,
    pub(crate) product: u32,
}

/// A place in a block that can hold registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    A,
    B,
    /// The addend of the post-adder.
    C,
    /// The second operand of the pre-adder, which adds it to `A`.
    D,
    PreSum,
    Product,
    Output,
}

/// The pins that control one register. Registers that name the same pin share it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Controls {
    pub(crate) enable: Option<String>,
    /// A synchronous reset, which outranks the enable.
    pub(crate) reset: Option<String>,
}

/// The registers of a block, which load at the rising edge of one clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registers {
    /// The level of every bit before the first clock edge, if the block defines it.
    #[serde(default, deserialize_with = "level")]
    pub(crate) start: Option<bool>,
    /// The level of every bit after a reset.
    #[serde(default, deserialize_with = "level")]
    pub(crate) reset: Option<bool>,
    /// The registers at each stage. The first one is the nearest to the multiplier.
    #[serde(default)]
    pub(crate) stages: BTreeMap<Stage, Vec<Controls>>,
}

/// An adder in front of `a`, as wide as `a`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreAdder {
    /// Whether it can subtract `a` from `d`.
    #[serde(default)]
    pub(crate) subtracts: bool,
}

/// An adder behind the multiplier, whose width is that of the output.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PostAdder {
    pub(crate) width: u32,
    /// What it can subtract from the other summand.
    #[serde(default)]
    pub(crate) subtracts: Vec<Summand>,
    /// Whether it can add the register at the output.
    #[serde(default)]
    pub(crate) accumulates: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Summand {
    Product,
    Addend,
}

/// Direct wires from the output of a block to the post-adder of the next one.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cascade {
    /// The low bits that the next block can leave out.
    pub(crate) shifts: Vec<u32>,
    /// The number of blocks in the longest chain.
    pub(crate) length: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    cell: String,
    a: Operand,
    b: Operand,
    signs: Signs,
    minimum: Minimum,
    #[serde(default)]
    registers: Registers,
    pre_adder: Option<PreAdder>,
    post_adder: Option<PostAdder>,
    cascade: Option<Cascade>,
}

#[derive(Debug, thiserror::Error)]
enum BlockError {
    #[error("Operand `a` is narrower than `b`. Call the wider operand `a`.")]
    Order,
    #[error(
        "Operand `{0}` is split into parts of {1} bits. Give it between 2 bits and its own width."
    )]
    Part(char, u32),
    #[error("The smallest operand or product has no bits. Give both at least 1.")]
    Minimum,
    #[error("The stage `{stage}` needs a `{part}`. Add one, or remove the registers.")]
    Stage {
        stage: &'static str,
        part: &'static str,
    },
    #[error("A register has a reset pin, and no level after a reset. Add `reset` to `multiplier.registers`.")]
    ResetLevel,
    #[error(
        "The post-adder has {width} bits, and a product has {product}. Give it at least as many."
    )]
    PostAdder { width: u32, product: u32 },
    #[error("The post-adder accumulates without a register at the output. Add one to `multiplier.registers.stages`.")]
    Accumulator,
    #[error("A cascade needs a `post_adder`, a shift below its width and a length of at least 2.")]
    Cascade,
}

/// Reads "0" or "1", as in the table of the legal flip-flops.
fn level<'de, D: Deserializer<'de>>(source: D) -> Result<Option<bool>, D::Error> {
    match String::deserialize(source)?.as_str() {
        "0" => Ok(Some(false)),
        "1" => Ok(Some(true)),
        other => Err(serde::de::Error::custom(format!(
            "`{other}` is not a level. Use \"0\" or \"1\"."
        ))),
    }
}

impl TryFrom<Entry> for MultiplierBlock {
    type Error = BlockError;

    fn try_from(entry: Entry) -> Result<Self, BlockError> {
        let Entry { a, b, .. } = entry;
        if a.width < b.width {
            return Err(BlockError::Order);
        }
        for (name, operand) in [('a', a), ('b', b)] {
            if !(2..=operand.width).contains(&operand.part) {
                return Err(BlockError::Part(name, operand.part));
            }
        }
        if entry.minimum.operand == 0 || entry.minimum.product == 0 {
            return Err(BlockError::Minimum);
        }
        let stages = &entry.registers.stages;
        let parts = [
            (Stage::C, "c", "post_adder", entry.post_adder.is_some()),
            (Stage::D, "d", "pre_adder", entry.pre_adder.is_some()),
            (
                Stage::PreSum,
                "pre_sum",
                "pre_adder",
                entry.pre_adder.is_some(),
            ),
        ];
        for (stage, name, part, exists) in parts {
            if stages.contains_key(&stage) && !exists {
                return Err(BlockError::Stage { stage: name, part });
            }
        }
        let mut controls = stages.values().flatten();
        if entry.registers.reset.is_none() && controls.any(|pins| pins.reset.is_some()) {
            return Err(BlockError::ResetLevel);
        }
        if let Some(PostAdder {
            width, accumulates, ..
        }) = entry.post_adder
        {
            let product = a.width + b.width;
            if width < product {
                return Err(BlockError::PostAdder { width, product });
            }
            if accumulates && stages.get(&Stage::Output).is_none_or(Vec::is_empty) {
                return Err(BlockError::Accumulator);
            }
        }
        if let Some(cascade) = &entry.cascade {
            let width = entry.post_adder.as_ref().map_or(0, |adder| adder.width);
            if cascade.length < 2 || cascade.shifts.iter().any(|shift| *shift >= width) {
                return Err(BlockError::Cascade);
            }
        }
        Ok(Self {
            cell: entry.cell,
            a,
            b,
            signs: entry.signs,
            minimum: entry.minimum,
            registers: entry.registers,
            pre_adder: entry.pre_adder,
            post_adder: entry.post_adder,
            cascade: entry.cascade,
        })
    }
}

impl MultiplierBlock {
    /// The width of the output.
    pub(crate) fn output_width(&self) -> u32 {
        let adder = self.post_adder.as_ref();
        adder.map_or(self.a.width + self.b.width, |adder| adder.width)
    }

    /// The registers at `stage`, the nearest one to the multiplier first.
    pub(crate) fn registers_at(&self, stage: Stage) -> &[Controls] {
        self.registers.stages.get(&stage).map_or(&[], Vec::as_slice)
    }
}
