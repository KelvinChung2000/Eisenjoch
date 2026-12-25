use std::collections::{HashMap, VecDeque};

use num_bigint::BigUint;

use super::addends::Addends;
use super::chain::{Above, Chain, ShortSum};
use super::net::{known_sum, word, Net};
use super::Comparison;
use crate::cell::{Cell, Declarations, Setting};
use crate::operation::Value;
use crate::passes::arith_combine::sum::Term;
use crate::rewrite::Rewriter;
use crate::technology::Technology;
use crate::view::{Constant, Predicate};
use crate::wiring::Bit;

const ALU: &str = "$alu";
const LCU: &str = "$lcu";

/// The bits of a sum and the carry out of the highest one.
#[derive(Clone)]
struct Added<'m> {
    bits: Vec<Net<'m>>,
    carry: Net<'m>,
}

/// Makes the chains of one module, each once.
pub(super) struct Mapper<'t, 'd, 'm> {
    technology: &'t Technology,
    declarations: &'d mut Declarations<'m>,
    sums: HashMap<Chain<'m>, Added<'m>>,
    carries: HashMap<Chain<'m>, Net<'m>>,
    cells: usize,
}

impl<'t, 'd, 'm> Mapper<'t, 'd, 'm> {
    pub(super) fn new(technology: &'t Technology, declarations: &'d mut Declarations<'m>) -> Self {
        Self {
            technology,
            declarations,
            sums: HashMap::new(),
            carries: HashMap::new(),
            cells: 0,
        }
    }

    /// The low `width` bits of the sum of `terms`.
    pub(super) fn sum(
        &mut self,
        rewriter: &Rewriter<'m>,
        terms: &[Term<'m>],
        width: usize,
    ) -> Vec<Net<'m>> {
        let Addends { rows, mut singles } = Addends::of(rewriter.api(), terms, width);
        let mut single = || singles.pop().unwrap_or(Net::Constant(false));
        let mut rows = VecDeque::from(rows);
        loop {
            let first = rows.pop_front().expect("a sum has a row");
            let Some(second) = rows.pop_front() else {
                return first;
            };
            let third = match self.takes_three_rows() {
                true => rows.pop_front(),
                false => None,
            };
            let (first, second) = match third {
                Some(third) => compress(rewriter, [&first, &second, &third], single()),
                None => (first, second),
            };
            let pairs = first.into_iter().zip(second);
            let chain = Chain::new(pairs.map(|(one, other)| [one, other]), single());
            rows.push_back(self.add(rewriter, chain).bits);
        }
    }

    /// Whether a compressor in front of an adder costs no more than a second adder. It
    /// takes a LUT for the carries, and one for the sums unless the adder takes that in.
    fn takes_three_rows(&self) -> bool {
        self.technology.carry_chain.luts_per_bit == 0
    }

    pub(super) fn comparison(
        &mut self,
        rewriter: &Rewriter<'m>,
        comparison: &Comparison<'m>,
    ) -> Net<'m> {
        let api = rewriter.api();
        let bits = |value| -> Vec<_> {
            let bits = Bit::all(api, value).map(|bit| Net::behind(api, bit));
            bits.collect()
        };
        let (large, small) = (bits(comparison.large), bits(comparison.small));
        let unsigned = Chain::at_least(&large, &small);
        let carry = match comparison.is_signed {
            false => match self.sums.get(&unsigned) {
                Some(difference) => difference.carry,
                None => self.carry_out(rewriter, unsigned),
            },
            true => self.signed_carry(rewriter, unsigned),
        };
        carry.inverted_if(comparison.is_inverted)
    }

    /// The carry out of a chain with the complement of its highest pair, which is the
    /// pair of the sign bits.
    fn signed_carry(&mut self, rewriter: &Rewriter<'m>, unsigned: Chain<'m>) -> Net<'m> {
        let mut signed = unsigned.clone();
        let Some([one, other]) = signed.pairs.pop() else {
            unreachable!("a comparison has a sign bit")
        };
        if let Some(difference) = self.sums.get(&unsigned) {
            let sign = *difference.bits.last().expect("a difference has a sign bit");
            let (partial, _) = full_adder(rewriter, [one, other, sign]);
            return full_adder(rewriter, [!one, !other, partial]).1;
        }
        let pairs = signed.pairs.into_iter().chain([[!one, !other]]);
        self.carry_out(rewriter, Chain::new(pairs, unsigned.carry))
    }

    fn add(&mut self, rewriter: &Rewriter<'m>, full: Chain<'m>) -> Added<'m> {
        if let Some(added) = self.sums.get(&full) {
            return added.clone();
        }
        let ShortSum {
            low: mut bits,
            chain,
            above,
        } = full.clone().sum();
        let limit = self.technology.narrow_arithmetic.sum;
        let is_narrow = limit.admits(chain.pairs.len() as u32, chain.has_constants_only());
        let Added { bits: high, carry } = match is_narrow {
            true => add_in_logic(rewriter, &chain),
            false => self.alu(rewriter, &chain),
        };
        bits.extend(high);
        let (carry, copied) = match above {
            Above::Nothing => (carry, None),
            Above::HighestBit => (carry, bits.last().copied()),
            Above::InvertedCarry => (carry, Some(!carry)),
            Above::CarryThen(net) => {
                bits.push(carry);
                (net, Some(net))
            }
        };
        if let Some(copied) = copied {
            bits.resize(full.pairs.len(), copied);
        }
        let added = Added { bits, carry };
        self.sums.insert(full, added.clone());
        added
    }

    fn carry_out(&mut self, rewriter: &Rewriter<'m>, chain: Chain<'m>) -> Net<'m> {
        let chain = chain.carry_only();
        if let Some(carry) = self.carries.get(&chain) {
            return *carry;
        }
        let carry = self.build_carry(rewriter, &chain);
        self.carries.insert(chain, carry);
        carry
    }

    fn build_carry(&mut self, rewriter: &Rewriter<'m>, chain: &Chain<'m>) -> Net<'m> {
        if chain.pairs.is_empty() {
            return chain.carry;
        }
        let has_constants_only = chain.has_constants_only();
        let carry_place = usize::from(chain.carry.constant().is_none());
        let width = (chain.pairs.len() + carry_place) as u32;
        let limit = self.technology.narrow_arithmetic.comparison;
        if limit.admits(width, has_constants_only) {
            return compare_in_logic(rewriter, chain);
        }
        let inputs = self.technology.luts().cheap_inputs();
        let group = match has_constants_only {
            true => inputs,
            false => inputs / 2,
        };
        let luts_per_bit = self.technology.carry_chain.luts_per_bit as usize;
        if PropagateGenerate::LUTS + luts_per_bit > group * luts_per_bit.max(1) {
            return self.alu(rewriter, chain).carry;
        }
        let groups = groups(&chain.pairs, inputs);
        let groups = groups.map(|pairs| PropagateGenerate::of(rewriter, pairs));
        self.lcu(rewriter, &groups.collect::<Vec<_>>(), chain.carry)
    }

    fn cell_name(&mut self, kind: &str) -> String {
        self.cells += 1;
        format!("{kind}_{}", self.cells - 1)
    }

    fn alu(&mut self, rewriter: &Rewriter<'m>, chain: &Chain<'m>) -> Added<'m> {
        let width = chain.pairs.len();
        let operand = |index: usize| {
            let nets = chain.pairs.iter().map(|pair| pair[index]);
            word(rewriter, &nets.collect::<Vec<_>>())
        };
        let parameters = [
            ("A_SIGNED", 0),
            ("B_SIGNED", 0),
            ("A_WIDTH", width),
            ("B_WIDTH", width),
            ("Y_WIDTH", width),
        ];
        let cell = Cell {
            module: ALU.to_owned(),
            inputs: vec![
                ("A".to_owned(), operand(0)),
                ("B".to_owned(), operand(1)),
                ("CI".to_owned(), word(rewriter, &[chain.carry])),
                ("BI".to_owned(), word(rewriter, &[Net::Constant(false)])),
            ],
            outputs: ["X", "Y", "CO"]
                .map(|port| (port.to_owned(), width as u32))
                .into(),
            parameters: parameters.map(parameter).into(),
        };
        let name = self.cell_name("alu");
        let &[_, sum, carry] = rewriter
            .instance(self.declarations, &name, &cell)
            .as_slice()
        else {
            unreachable!("$alu has three outputs")
        };
        Added {
            bits: (0..width).map(|index| Net::output(sum, index)).collect(),
            carry: Net::output(carry, width - 1),
        }
    }

    /// The carry out of the highest group. One or two groups fit into a LUT.
    fn lcu(
        &mut self,
        rewriter: &Rewriter<'m>,
        groups: &[PropagateGenerate<'m>],
        carry: Net<'m>,
    ) -> Net<'m> {
        if groups.len() <= 2 {
            return groups.iter().fold(carry, |carry, group| {
                let [propagate, generate, carry] =
                    [group.propagate, group.generate, carry].map(|net| word(rewriter, &[net]));
                let passed = rewriter.and(&[propagate, carry]);
                Net::output(rewriter.or(&[generate, passed]), 0)
            });
        }
        let port = |net: fn(&PropagateGenerate<'m>) -> Net<'m>| {
            let nets = groups.iter().map(net);
            word(rewriter, &nets.collect::<Vec<_>>())
        };
        let cell = Cell {
            module: LCU.to_owned(),
            inputs: vec![
                ("P".to_owned(), port(|group| group.propagate)),
                ("G".to_owned(), port(|group| group.generate)),
                ("CI".to_owned(), word(rewriter, &[carry])),
            ],
            outputs: vec![("CO".to_owned(), groups.len() as u32)],
            parameters: vec![parameter(("WIDTH", groups.len()))],
        };
        let name = self.cell_name("lcu");
        let carries = rewriter.instance(self.declarations, &name, &cell)[0];
        Net::output(carries, groups.len() - 1)
    }
}

fn parameter((name, value): (&str, usize)) -> (String, Setting) {
    let value = Constant::new(32, &BigUint::from(value));
    (name.to_owned(), Setting::Integer(value))
}

/// Whether neighbouring places of a chain pass a carry on, and whether they make one.
struct PropagateGenerate<'m> {
    propagate: Net<'m>,
    generate: Net<'m>,
}

impl<'m> PropagateGenerate<'m> {
    const LUTS: usize = 2;

    fn of(rewriter: &Rewriter<'m>, pairs: &[[Net<'m>; 2]]) -> Self {
        let [large, small] = compared(rewriter, pairs);
        let compare = |predicate| Net::output(rewriter.compare(predicate, large, small), 0);
        Self {
            propagate: compare(Predicate::Eq),
            generate: compare(Predicate::Ugt),
        }
    }
}

/// The two numbers whose comparison gives the carry out of `pairs`. A constant is on
/// the right.
fn compared<'m>(rewriter: &Rewriter<'m>, pairs: &[[Net<'m>; 2]]) -> [Value<'m>; 2] {
    let sides = pairs.iter().map(|[one, other]| match one.constant() {
        Some(_) => (*other, !*one),
        None => (*one, !*other),
    });
    let (large, small): (Vec<_>, Vec<_>) = sides.unzip();
    [large, small].map(|nets| word(rewriter, &nets))
}

/// Splits the places where the nets fill the inputs of a LUT.
fn groups<'p, 'm>(
    pairs: &'p [[Net<'m>; 2]],
    inputs: usize,
) -> impl Iterator<Item = &'p [[Net<'m>; 2]]> {
    let nets = |pair: &[Net<'m>; 2]| {
        let nets = pair.iter().filter(|net| net.constant().is_none());
        nets.count()
    };
    let mut rest = pairs;
    std::iter::from_fn(move || {
        let mut used = 0;
        let fits = rest.iter().take_while(|pair| {
            used += nets(pair);
            used <= inputs
        });
        let (group, others) = rest.split_at(fits.count());
        rest = others;
        (!group.is_empty()).then_some(group)
    })
}

fn compare_in_logic<'m>(rewriter: &Rewriter<'m>, chain: &Chain<'m>) -> Net<'m> {
    let (predicate, pairs) = match chain.carry {
        Net::Constant(true) => (Predicate::Uge, chain.pairs.clone()),
        Net::Constant(false) => (Predicate::Ugt, chain.pairs.clone()),
        carry => {
            let carry = [[Net::Constant(false), carry]];
            let pairs = carry.iter().chain(&chain.pairs).copied();
            (Predicate::Uge, pairs.collect())
        }
    };
    let [large, small] = compared(rewriter, &pairs);
    Net::output(rewriter.compare(predicate, large, small), 0)
}

fn add_in_logic<'m>(rewriter: &Rewriter<'m>, chain: &Chain<'m>) -> Added<'m> {
    let mut carry = chain.carry;
    let mut bits = Vec::with_capacity(chain.pairs.len());
    for [one, other] in &chain.pairs {
        let (sum, next) = full_adder(rewriter, [*one, *other, carry]);
        bits.push(sum);
        carry = next;
    }
    Added { bits, carry }
}

/// The sum and the carry of three bits.
fn full_adder<'m>(rewriter: &Rewriter<'m>, bits: [Net<'m>; 3]) -> (Net<'m>, Net<'m>) {
    if let Some([sum, carry]) = known_sum(bits) {
        return (sum, carry);
    }
    let [one, other, carry] = bits.map(|net| word(rewriter, &[net]));
    let differs = rewriter.xor(&[one, other]);
    let sum = rewriter.xor(&[differs, carry]);
    let carry = rewriter.mux(differs, carry, one);
    (Net::output(sum, 0), Net::output(carry, 0))
}

/// Two rows with the same sum as three rows and a single bit. Equal places share a
/// full adder.
fn compress<'m>(
    rewriter: &Rewriter<'m>,
    [first, second, third]: [&[Net<'m>]; 3],
    single: Net<'m>,
) -> (Vec<Net<'m>>, Vec<Net<'m>>) {
    enum Place<'m> {
        Known([Net<'m>; 2]),
        Adder(usize),
    }
    let mut adders = Vec::new();
    let mut known = HashMap::new();
    let places = first.iter().zip(second).zip(third);
    let places = places.map(|((first, second), third)| {
        let bits = [*first, *second, *third];
        match known_sum(bits) {
            Some(nets) => Place::Known(nets),
            None => Place::Adder(*known.entry(bits).or_insert_with(|| {
                adders.push(bits);
                adders.len() - 1
            })),
        }
    });
    let places: Vec<_> = places.collect();
    let outputs = (!adders.is_empty()).then(|| {
        let operand = |index: usize| {
            let nets = adders.iter().map(|bits| bits[index]);
            word(rewriter, &nets.collect::<Vec<_>>())
        };
        let [first, second, third] = [0, 1, 2].map(operand);
        let both = rewriter.and(&[first, second]);
        let either = rewriter.or(&[first, second]);
        let carries = rewriter.or(&[both, rewriter.and(&[third, either])]);
        [rewriter.xor(&[first, second, third]), carries]
    });
    let nets = places.into_iter().map(|place| match place {
        Place::Known(nets) => nets,
        Place::Adder(index) => outputs
            .expect("a place without a known sum has an adder")
            .map(|word| Net::output(word, index)),
    });
    let (sums, mut carries): (Vec<_>, Vec<_>) = nets.map(|[sum, carry]| (sum, carry)).unzip();
    carries.pop();
    carries.insert(0, single);
    (sums, carries)
}
