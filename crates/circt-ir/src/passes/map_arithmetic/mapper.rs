use std::collections::{HashMap, HashSet, VecDeque};

use super::addends::Addends;
use super::adder::{Adder, Site, Sum};
use super::chain::{Above, Chain, ShortSum};
use super::net::{known_sum, word, Net};
use super::Comparison;
use crate::cell::Declarations;
use crate::ffi::Api;
use crate::operation::Value;
use crate::passes::arith_combine::sum::Term;
use crate::passes::nets::Nets;
use crate::rewrite::Rewriter;
use crate::technology::Technology;
use crate::view::Predicate;

/// The bits of a sum, and the carry out of the highest one if something needs it.
#[derive(Clone)]
struct Added<'m> {
    bits: Vec<Net<'m>>,
    carry: Option<Net<'m>>,
}

/// Makes the chains of one module, each once.
pub(super) struct Mapper<'a, 't, 'm> {
    technology: &'a Technology,
    adder: &'a mut Adder<'t>,
    declarations: &'a mut Declarations<'m>,
    nets: Nets<'m>,
    /// The chains whose carry out a comparison reads.
    compared: HashSet<Chain<'m>>,
    sums: HashMap<Chain<'m>, Added<'m>>,
    carries: HashMap<Chain<'m>, Net<'m>>,
    cells: usize,
}

impl<'a, 't, 'm> Mapper<'a, 't, 'm> {
    pub(super) fn new(
        technology: &'a Technology,
        adder: &'a mut Adder<'t>,
        declarations: &'a mut Declarations<'m>,
        api: &'static Api,
        comparisons: &[Comparison<'m>],
    ) -> Self {
        let unsigned = comparisons
            .iter()
            .filter(|comparison| !comparison.is_signed);
        Self {
            technology,
            adder,
            declarations,
            nets: Nets::default(),
            compared: unsigned.map(|comparison| comparison.chain(api)).collect(),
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
        self.adder.area_of_place == 0.0
    }

    pub(super) fn comparison(
        &mut self,
        rewriter: &Rewriter<'m>,
        comparison: &Comparison<'m>,
    ) -> Net<'m> {
        let unsigned = comparison.chain(rewriter.api());
        let difference = self.sums.get(&unsigned);
        let carry = match comparison.is_signed {
            false => match difference.and_then(|difference| difference.carry) {
                Some(carry) => carry,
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
        let is_above = matches!(above, Above::CarryThen(_) | Above::InvertedCarry);
        let Added { bits: high, carry } = match is_narrow {
            true => add_in_logic(rewriter, &chain),
            false => self.chain(rewriter, &chain, is_above || self.compared.contains(&full)),
        };
        bits.extend(high);
        let shown = || carry.expect("a chain shows a carry that is needed");
        let (carry, copied) = match above {
            Above::Nothing => (carry, None),
            Above::HighestBit => (carry, bits.last().copied()),
            Above::InvertedCarry => (carry, Some(!shown())),
            Above::CarryThen(net) => {
                bits.push(shown());
                (Some(net), Some(net))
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
        let place = self.adder.area_of_place;
        if PropagateGenerate::LUTS + place > group as f64 * place.max(1.0) {
            return self.carry_of(rewriter, chain);
        }
        let groups = groups(&chain.pairs, inputs);
        let groups = groups.map(|pairs| PropagateGenerate::of(rewriter, pairs));
        self.carry_of_groups(rewriter, &groups.collect::<Vec<_>>(), chain.carry)
    }

    /// Adds in cells of the technology.
    fn chain(
        &mut self,
        rewriter: &Rewriter<'m>,
        chain: &Chain<'m>,
        needs_carry: bool,
    ) -> Added<'m> {
        let name = format!("adder_{}", self.cells);
        self.cells += 1;
        let mut site = Site {
            rewriter,
            declarations: self.declarations,
            nets: &mut self.nets,
        };
        let Sum { bits, carry } = self.adder.add(&mut site, &name, chain, needs_carry);
        let api = rewriter.api();
        Added {
            bits: bits.into_iter().map(|bit| Net::behind(api, bit)).collect(),
            carry: carry.map(|bit| Net::behind(api, bit)),
        }
    }

    fn carry_of(&mut self, rewriter: &Rewriter<'m>, chain: &Chain<'m>) -> Net<'m> {
        let added = self.chain(rewriter, chain, true);
        added.carry.expect("a chain shows a carry that is needed")
    }

    /// The carry out of the highest group. One or two groups fit into a LUT.
    fn carry_of_groups(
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
        let generate = port(|group| group.generate);
        let either = rewriter.or(&[generate, port(|group| group.propagate)]);
        let places = 0..groups.len();
        let pairs = places.map(|at| [generate, either].map(|word| Net::output(word, at)));
        self.carry_of(rewriter, &Chain::new(pairs, carry))
    }
}

/// Whether neighbouring places of a chain pass a carry on, and whether they make one.
struct PropagateGenerate<'m> {
    propagate: Net<'m>,
    generate: Net<'m>,
}

impl<'m> PropagateGenerate<'m> {
    const LUTS: f64 = 2.0;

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
    Added {
        bits,
        carry: Some(carry),
    }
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
