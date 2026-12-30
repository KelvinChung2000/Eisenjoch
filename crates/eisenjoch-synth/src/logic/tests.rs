use std::collections::HashSet;
use std::sync::Arc;

use rstest::rstest;

use super::cover::Draft;
use super::{Cover, Driver, End, Gate, Literal, Network, Node, NodeId, Path, Signal};
use crate::target::{LutCost, LutLibrary, Picoseconds};

const LUT_DELAY: u64 = 10;

/// LUTs of equal area and delay.
fn library(max_inputs: usize) -> LutLibrary {
    priced(&vec![(1, LUT_DELAY); max_inputs])
}

fn priced(costs: &[(u32, u64)]) -> LutLibrary {
    let cost = |(inputs, (area, delay)): (usize, &(u32, u64))| LutCost {
        area: *area,
        delays: vec![Picoseconds(*delay); inputs],
    };
    LutLibrary::try_from((1..).zip(costs).map(cost).collect::<Vec<_>>()).unwrap()
}

fn leaves(network: &mut Network, count: usize) -> Vec<Literal> {
    let leaf = |_| network.leaf(Picoseconds(0), []);
    (0..count).map(leaf).collect()
}

fn network(inputs: usize, build: impl Fn(&mut Network, &[Literal]) -> Vec<Literal>) -> Network {
    let mut network = Network::new(Picoseconds(LUT_DELAY / 2));
    let leaves = leaves(&mut network, inputs);
    for root in build(&mut network, &leaves) {
        network.add_root(root, End::default());
    }
    network
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (self.0 >> 33) as usize % limit
    }
}

/// Gates between random earlier signals. The last eight signals are the roots.
fn random_network(seed: u64, inputs: usize, gates: usize) -> Network {
    network(inputs, |network, leaves| {
        let mut random = Random(seed);
        let mut signals = leaves.to_vec();
        for _ in 0..gates {
            let mut signal = || {
                let near = random.below(signals.len().min(24));
                signals[signals.len() - 1 - near].inverted_if(random.below(2) == 1)
            };
            let [one, two, three] = [signal(), signal(), signal()];
            signals.push(match random.below(4) {
                0 | 1 => network.and(one, two),
                2 => network.xor(one, two),
                _ => network.mux(one, two, three),
            });
        }
        signals.split_off(signals.len() - 8)
    })
}

fn network_outputs(network: &Network, inputs: usize) -> Vec<bool> {
    let mut values: Vec<bool> = Vec::new();
    for id in network.ids() {
        let of = |literal: Literal| values[literal.node().index()] != literal.is_inverted();
        values.push(match network.node(id) {
            Node::Constant => false,
            Node::Leaf(leaf) => inputs >> leaf.index() & 1 == 1,
            Node::Gate(Gate::And([left, right])) => of(*left) && of(*right),
            Node::Front { source, .. } => of(*source),
            Node::Gate(Gate::Xor([left, right])) => of(left.literal()) != of(right.literal()),
        });
    }
    let roots = network.roots().iter().map(|root| root.literal);
    roots
        .map(|root| values[root.node().index()] != root.is_inverted())
        .collect()
}

fn cover_outputs(cover: &Cover, inputs: usize) -> Vec<bool> {
    let mut luts: Vec<bool> = Vec::new();
    let value = |luts: &[bool], signal: &Signal| match signal {
        Signal::Leaf(leaf) => inputs >> leaf.index() & 1 == 1,
        Signal::Lut(id) => luts[id.index()],
    };
    for lut in &cover.luts {
        let bits = lut.inputs.iter().enumerate();
        let index = bits.map(|(bit, input)| usize::from(value(&luts, input)) << bit);
        let index = index.sum();
        luts.push(lut.table.output(index));
    }
    let roots = cover.roots.iter().map(|driver| match driver {
        Driver::Constant(value) => *value,
        Driver::Signal(signal) => value(&luts, signal),
    });
    roots.collect()
}

fn assert_equivalent(network: &Network, cover: &Cover, inputs: usize) {
    assert_equal_outputs(network, cover, 0..1 << inputs);
}

fn assert_equal_outputs(
    network: &Network,
    cover: &Cover,
    patterns: impl IntoIterator<Item = usize>,
) {
    for values in patterns {
        let expected = network_outputs(network, values);
        assert_eq!(cover_outputs(cover, values), expected, "inputs {values:b}");
    }
}

/// The LUTs on the longest path of the best cover, from all cuts.
fn least_depth(network: &Network, max_inputs: usize) -> u64 {
    let mut cuts: Vec<HashSet<Vec<NodeId>>> = Vec::new();
    let mut depths: Vec<u64> = Vec::new();
    for id in network.ids() {
        let mut own = HashSet::new();
        let mut depth = 0;
        if let Some(gate) = network.gate(id) {
            let [left, right] = gate.inputs().map(|input| &cuts[input.index()]);
            for (one, other) in left
                .iter()
                .flat_map(|one| right.iter().map(move |r| (one, r)))
            {
                let mut cut = [one.as_slice(), other].concat();
                cut.sort_unstable();
                cut.dedup();
                if cut.len() <= max_inputs {
                    own.insert(cut);
                }
            }
            let depth_of = |cut: &Vec<NodeId>| cut.iter().map(|leaf| depths[leaf.index()]).max();
            depth = 1 + own.iter().filter_map(depth_of).min().unwrap();
        }
        own.insert(vec![id]);
        cuts.push(own);
        depths.push(depth);
    }
    let roots = network.roots().iter();
    let roots = roots.map(|root| depths[root.literal.node().index()]);
    roots.max().unwrap()
}

#[rstest]
fn a_cover_has_the_functions_of_its_network(
    #[values(2, 4, 6, 8)] max_inputs: usize,
    #[values(1, 2, 3, 4, 5)] seed: u64,
    #[values(20, 200)] gates: usize,
) {
    let network = random_network(seed, 9, gates);
    let library = library(max_inputs);
    let covers = [
        Draft::of(Arc::new(network.clone()), &library).finished(),
        network.mapped(&library),
    ];
    for cover in covers {
        assert!(cover.luts.iter().all(|lut| lut.inputs.len() <= max_inputs));
        assert_equivalent(&network, &cover, 9);
    }
}

#[rstest]
fn a_cover_has_the_least_depth(
    #[values(4, 6)] max_inputs: usize,
    #[values(1, 2, 3, 4, 5)] seed: u64,
) {
    let network = random_network(seed, 8, 24);
    let cover = Draft::of(Arc::new(network.clone()), &library(max_inputs)).finished();
    let depth = least_depth(&network, max_inputs);
    assert_eq!(cover.cost.delay, Picoseconds(depth * LUT_DELAY));
}

#[rstest]
#[case::conjunction(4, 16, Network::all, 5, 2)]
#[case::conjunction_in_large_luts(8, 64, Network::all, 9, 2)]
#[case::parity(4, 16, Network::parity, 5, 2)]
#[case::parity_in_large_luts(8, 64, Network::parity, 9, 2)]
fn a_balanced_tree_fills_its_luts(
    #[case] max_inputs: usize,
    #[case] inputs: usize,
    #[case] tree: fn(&mut Network, Vec<Literal>) -> Literal,
    #[case] luts: usize,
    #[case] depth: u64,
) {
    let network = network(inputs, |network, leaves| {
        vec![tree(network, leaves.to_vec())]
    });
    let cover = network.mapped(&library(max_inputs));
    assert_eq!(cover.luts.len(), luts);
    assert_eq!(cover.cost.delay, Picoseconds(depth * LUT_DELAY));
}

#[rstest]
#[case::constant(|_: &mut Network, _: &[Literal]| vec![Literal::TRUE], 0)]
#[case::buffer(|_: &mut Network, i: &[Literal]| vec![i[0]], 0)]
#[case::inverter(|_: &mut Network, i: &[Literal]| vec![!i[0], !i[0]], 1)]
#[case::inverted_inputs(|n: &mut Network, i: &[Literal]| vec![n.and(!i[0], !i[1])], 1)]
#[case::inverted_output_inside(|n: &mut Network, i: &[Literal]| {
    let inner = n.all(i[..4].to_vec());
    vec![!inner, n.and(!inner, i[4])]
}, 2)]
#[case::both_phases_at_roots(|n: &mut Network, i: &[Literal]| {
    let gate = n.and(i[0], i[1]);
    vec![gate, !gate]
}, 2)]
#[case::repeated(|n: &mut Network, i: &[Literal]| {
    let one = n.and(i[0], i[1]);
    let other = n.and(i[1], i[0]);
    vec![one, other]
}, 1)]
#[case::equal_functions(|n: &mut Network, i: &[Literal]| {
    let either = n.or(i[1], i[2]);
    let one = n.and(i[0], either);
    let [left, right] = [i[1], i[2]].map(|input| n.and(i[0], input));
    vec![one, n.or(left, right)]
}, 1)]
#[case::hidden_constant(|n: &mut Network, i: &[Literal]| {
    let either = n.or(i[0], i[1]);
    let both = n.and(i[0], i[1]);
    vec![n.and(both, !either)]
}, 0)]
fn logic_that_needs_no_lut_costs_none(
    #[case] build: fn(&mut Network, &[Literal]) -> Vec<Literal>,
    #[case] luts: usize,
) {
    let network = network(5, build);
    let cover = network.mapped(&library(4));
    assert_eq!(cover.luts.len(), luts);
    assert_equivalent(&network, &cover, 5);
}

#[rstest]
#[case::early(0, 2 * LUT_DELAY)]
#[case::late(5 * LUT_DELAY, 6 * LUT_DELAY)]
fn a_late_signal_passes_one_lut(#[case] start: u64, #[case] delay: u64) {
    let mut network = Network::new(Picoseconds(LUT_DELAY / 2));
    let late = network.leaf(Picoseconds(start), []);
    let others = leaves(&mut network, 9);
    let root = others
        .iter()
        .fold(late, |chain, input| network.and(chain, *input));
    network.add_root(root, End::default());
    let cover = network.mapped(&library(4));
    assert_eq!(cover.cost.delay, Picoseconds(delay));
}

#[rstest]
#[case::early(0, 3 * LUT_DELAY)]
#[case::late(9 * LUT_DELAY, 11 * LUT_DELAY)]
fn the_last_choice_of_a_long_chain_passes_few_luts(#[case] start: u64, #[case] delay: u64) {
    /// The leaves that select a choice.
    const SELECTS: usize = 0xaaaa_aaaa;
    let mut network = Network::new(Picoseconds(LUT_DELAY / 2));
    let last = network.leaf(Picoseconds(start), []);
    let others = leaves(&mut network, 32);
    let root = others.chunks(2).fold(last, |otherwise, choice| {
        let chosen = network.and(choice[0], choice[1]);
        let otherwise = network.and(!choice[0], otherwise);
        network.or(chosen, otherwise)
    });
    network.add_root(root, End::default());
    let cover = network.mapped(&library(6));
    assert_eq!(cover.cost.delay, Picoseconds(delay));
    let mut random = Random(1);
    let patterns = (0..=16).flat_map(|choices| {
        let without_later = !(SELECTS & usize::MAX << (2 * choices + 1));
        [without_later; 1000]
    });
    let patterns = patterns.map(|mask| {
        let [low, high] = [(); 2].map(|()| random.below(1 << 31));
        (low | high << 31) & mask
    });
    assert_equal_outputs(&network, &cover, patterns);
}

#[test]
fn a_decoder_whose_parts_have_readers_becomes_a_tree() {
    let network = network(4, |network, inputs| {
        let [a, b, c, d] = inputs[..] else {
            unreachable!("the network has four inputs")
        };
        let neither = network.and(!a, !d);
        let none_of_three = network.and(neither, !c);
        let only_b = network.and(b, !d);
        let first_code = network.and(!neither, only_b);
        let second_code = network.and(none_of_three, !only_b);
        let is_known = network.or(first_code, second_code);
        vec![neither, none_of_three, only_b, is_known]
    });
    let cover = network.mapped(&library(2));
    assert_eq!(cover.cost.delay, Picoseconds(3 * LUT_DELAY));
    assert_equivalent(&network, &cover, 4);
}

#[rstest]
#[case::one_is_late(&[0, 0, 0, 30], 40)]
#[case::all_are_early(&[0, 0, 0, 0], 25)]
#[case::two_are_late(&[0, 0, 30, 30], 45)]
fn a_late_signal_takes_the_fast_input(#[case] starts: &[u64], #[case] delay: u64) {
    let costs = (1..=4).map(|inputs| LutCost {
        area: 1,
        delays: [25, 20, 15, 10][4 - inputs..]
            .iter()
            .copied()
            .map(Picoseconds)
            .collect(),
    });
    let library = LutLibrary::try_from(costs.collect::<Vec<_>>()).unwrap();
    let mut network = Network::new(Picoseconds(LUT_DELAY / 2));
    let leaves = starts
        .iter()
        .map(|start| network.leaf(Picoseconds(*start), []));
    let leaves = leaves.collect();
    let root = network.all(leaves);
    network.add_root(root, End::default());
    assert_eq!(network.mapped(&library).cost.delay, Picoseconds(delay));
}

#[rstest]
#[case::least_first(&[3, 0, 2, 1])]
#[case::least_last(&[0, 1, 2, 3])]
fn the_inputs_of_a_lut_follow_their_arrival(#[case] starts: &[u64]) {
    let mut network = Network::new(Picoseconds(LUT_DELAY / 2));
    let starts: Vec<_> = starts.iter().map(|start| Picoseconds(*start)).collect();
    let leaves = starts.iter().map(|start| network.leaf(*start, []));
    let leaves: Vec<_> = leaves.collect();
    let first = network.and(leaves[0], !leaves[1]);
    let second = network.xor(leaves[2], leaves[3]);
    let root = network.or(first, second);
    network.add_root(root, End::default());
    let cover = network.mapped(&library(4));
    let arrivals = cover.luts[0].inputs.iter().map(|input| match input {
        Signal::Leaf(leaf) => starts[leaf.index()],
        Signal::Lut(_) => unreachable!("one LUT holds the logic"),
    });
    assert!(arrivals.is_sorted());
    assert_equivalent(&network, &cover, 4);
}

#[rstest]
#[case::into_the_root(0, 0, 100, 100 + LUT_DELAY)]
#[case::absorbed(0, 30, 100, 70 + LUT_DELAY)]
#[case::before_the_clock(20, 0, 100, 120 + LUT_DELAY)]
fn a_path_outside_the_logic_adds_its_delay(
    #[case] setup: u64,
    #[case] absorbed: u64,
    #[case] delay: u64,
    #[case] expected: u64,
) {
    let mut network = Network::new(Picoseconds(LUT_DELAY));
    let start = network.leaf(Picoseconds(0), []);
    let path = Path {
        source: start.node(),
        delay: Picoseconds(delay),
    };
    let end = network.leaf(Picoseconds(0), [path]);
    let other = network.leaf(Picoseconds(0), []);
    let root = network.and(end, other);
    let end = End {
        setup: Picoseconds(setup),
        absorbed: Picoseconds(absorbed),
    };
    network.add_root(root, end);
    let cover = network.mapped(&library(4));
    assert_eq!(cover.cost.delay, Picoseconds(expected));
}

#[rstest]
#[case::cheaper_apart(&[(1, 10), (1, 10), (1, 10), (1, 10), (4, 20)], 2)]
#[case::cheaper_together(&[(1, 10), (1, 10), (1, 10), (1, 10), (1, 15)], 1)]
#[case::faster_together(&[(1, 10), (1, 10), (1, 10), (1, 10), (4, 15)], 1)]
fn the_costs_decide_the_size_of_a_lut(#[case] costs: &[(u32, u64)], #[case] luts: usize) {
    let network = network(5, |network, leaves| vec![network.all(leaves.to_vec())]);
    let cover = network.mapped(&priced(costs));
    assert_eq!(cover.luts.len(), luts);
}

#[rstest]
fn refinement_makes_no_cover_worse(
    #[values(4, 6, 8)] max_inputs: usize,
    #[values(1, 2, 3, 4, 5)] seed: u64,
    #[values(20, 200)] gates: usize,
) {
    let network = random_network(seed, 9, gates);
    let library = library(max_inputs);
    let mut draft = Draft::of(Arc::new(network.clone()), &library);
    let present = draft.finished();
    let refined = draft.refined();
    assert!(refined.cost.rank() <= present.cost.rank());
    assert!(refined.cost.delay <= present.cost.delay);
    assert_equivalent(&network, &refined, 9);
}

/// `other` differs from `parity` only where D is false, and there the last root does not
/// depend on it.
#[test]
fn a_lut_reads_a_signal_from_outside_its_cone() {
    let network = network(6, |network, inputs| {
        let [a, b, c, d, e, f] = inputs[..] else {
            unreachable!("the network has six inputs")
        };
        let parity = network.parity(vec![a, b, c]);
        let changed = network.or(c, !d);
        let other = network.parity(vec![a, b, changed]);
        vec![parity, network.all(vec![d, other, e, f])]
    });
    let library = library(4);
    let mut draft = Draft::of(Arc::new(network.clone()), &library);
    assert_eq!(draft.finished().luts.len(), 3);
    let refined = draft.refined();
    assert_eq!(refined.luts.len(), 2);
    assert_equivalent(&network, &refined, 6);
}

#[test]
fn a_signal_without_readers_may_settle_after_logic() {
    let mut network = Network::new(Picoseconds(LUT_DELAY));
    let inputs = leaves(&mut network, 5);
    let gate = network.all(inputs);
    network.add_root(gate, End::default());
    let path = Path {
        source: gate.node(),
        delay: Picoseconds(LUT_DELAY),
    };
    network.leaf(Picoseconds(0), [path]);
    let cover = network.mapped(&library(4));
    assert_eq!(cover.cost.delay, Picoseconds(2 * LUT_DELAY));
    assert_equivalent(&network, &cover, 5);
}

/// Random patterns see few of the values that these signals can have together.
#[rstest]
fn a_cover_of_rare_events_has_the_functions_of_its_network(
    #[values(4, 6, 8)] max_inputs: usize,
    #[values(1, 2, 3, 4, 5, 6, 7, 8)] seed: u64,
) {
    const INPUTS: usize = 16;
    let network = network(INPUTS, |network, inputs| {
        let mut random = Random(seed);
        let mut signals = inputs.to_vec();
        for _ in 0..24 {
            let mut some = |count: usize| -> Vec<Literal> {
                let signal = |_| signals[random.below(signals.len())];
                (0..count).map(signal).collect()
            };
            let [wide, pair] = [some(7), some(2)];
            let event = network.all(wide);
            let other = network.xor(pair[0], pair[1]);
            signals.push(network.or(event, other));
            signals.push(event);
        }
        signals.split_off(signals.len() - 12)
    });
    assert_equivalent(&network, &network.mapped(&library(max_inputs)), INPUTS);
}

#[rstest]
#[case::small(|n: &mut Network, i: &[Literal]| n.all(i[..4].to_vec()), 0, 1)]
#[case::large(|n: &mut Network, i: &[Literal]| n.all(i[..6].to_vec()), 1, 2)]
#[case::wire(|_: &mut Network, i: &[Literal]| i[0], 0, 1)]
fn a_pin_has_a_small_lut_of_its_own(
    #[case] build: fn(&mut Network, &[Literal]) -> Literal,
    #[case] shared: u32,
    #[case] depth: u64,
    #[values(1, 2)] pins: u32,
) {
    let network = network(6, |network, leaves| {
        let source = build(network, leaves);
        (0..pins).map(|_| network.front(source, 4)).collect()
    });
    let cover = network.mapped(&library(6));
    assert_eq!(cover.cost.delay, Picoseconds(depth * LUT_DELAY));
    assert_eq!(cover.cost.area, shared + pins);
    assert_equivalent(&network, &cover, 6);
}
