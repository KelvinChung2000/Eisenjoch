//! Exact golden-trace tests for the `DeterministicRNG` port. The fixture is the output of
//! `fixtures/nextpnr_deterministic_rng_golden.gen.cc`, built with `g++ -O0 -std=c++17` against
//! upstream's `common/kernel/deterministic_rng.h` and a stub `nextpnr_namespaces.h` that defines
//! the two namespace macros as empty.

use std::fmt::Debug;
use std::str::FromStr;

use eisenjoch::context::DeterministicRng;
use rstest::rstest;

const GOLDEN: &str = include_str!("fixtures/nextpnr_deterministic_rng_golden.txt");

/// The values under the `# <section>` header of the golden file.
fn golden<T: FromStr<Err: Debug>>(section: &str) -> Vec<T> {
    let mut lines = GOLDEN.lines();
    lines
        .find(|line| line.strip_prefix("# ") == Some(section))
        .unwrap_or_else(|| panic!("golden fixture has no section `{section}`"));
    let values: Vec<T> = lines
        .take_while(|line| !line.starts_with("# "))
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim().parse().expect("golden value parses"))
        .collect();
    assert!(!values.is_empty(), "golden section `{section}` is empty");
    values
}

fn draws<T>(
    rng: &mut DeterministicRng,
    count: usize,
    draw: fn(&mut DeterministicRng) -> T,
) -> Vec<T> {
    (0..count).map(|_| draw(rng)).collect()
}

#[test]
fn default_state_matches_nextpnr() {
    let expected = golden::<u64>("default_rng64");
    assert_eq!(expected.len(), 1000);
    let mut rng = DeterministicRng::default();
    assert_eq!(draws(&mut rng, 1000, DeterministicRng::rng64), expected);
}

#[rstest]
fn seeded_streams_match_nextpnr(
    #[values(0, 1, 42, 12345, 0xDEAD_BEEF, 0x3141_5926_5358_9793)] seed: u64,
) {
    let expected = golden::<u64>(&format!("seeded_rng64 {seed}"));
    let mut rng = DeterministicRng::new(seed);
    assert_eq!(
        draws(&mut rng, expected.len(), DeterministicRng::rng64),
        expected
    );
}

#[test]
fn a_zero_seed_is_the_default_state_and_not_seed_one() {
    let first = |seed| DeterministicRng::new(seed).rng64();
    assert_ne!(first(0), first(1));
    assert_eq!(first(0), first(0x3141_5926_5358_9793));
}

#[test]
fn rng_30bit_matches_nextpnr() {
    let expected = golden::<i32>("rng_30bit");
    let mut rng = DeterministicRng::new(42);
    let got = draws(&mut rng, expected.len(), DeterministicRng::rng);
    assert_eq!(got, expected);
    assert!(got.iter().all(|draw| (0..=0x3fff_ffff).contains(draw)));
}

/// The bounds straddle powers of two, where the rejection loop fires and a modulo would diverge.
#[rstest]
fn rng_n_matches_nextpnr(
    #[values(1, 2, 3, 5, 7, 8, 9, 15, 16, 17, 31, 33, 100, 1000, 65537)] n: i32,
) {
    let expected = golden::<i32>(&format!("rng_n {n}"));
    let mut rng = DeterministicRng::new(42);
    let got: Vec<i32> = expected.iter().map(|_| rng.rng_n(n)).collect();
    assert_eq!(got, expected);
    assert!(got.iter().all(|draw| (0..n).contains(draw)));
}

#[rstest]
fn shuffle_matches_nextpnr(
    #[values(1, 42, 12345)] seed: u64,
    #[values(2, 5, 16, 32, 33)] len: i32,
) {
    let mut values: Vec<i32> = (0..len).collect();
    DeterministicRng::new(seed).shuffle(&mut values);
    assert_eq!(values, golden::<i32>(&format!("shuffle {seed} {len}")));
}

#[rstest]
#[case::empty(&[])]
#[case::single(&[42])]
fn shuffle_keeps_a_slice_with_nothing_to_swap(#[case] values: &[i32]) {
    let mut shuffled = values.to_vec();
    DeterministicRng::new(1).shuffle(&mut shuffled);
    assert_eq!(shuffled, values);
}

#[rstest]
#[should_panic(expected = "rng_n requires n > 0")]
fn rng_n_rejects_a_bound_below_one(#[values(0, -5)] n: i32) {
    DeterministicRng::new(1).rng_n(n);
}

#[test]
#[should_panic(expected = "next_range requires max > 0")]
fn next_range_rejects_zero() {
    DeterministicRng::new(1).next_range(0);
}

#[test]
fn aliases_draw_from_the_faithful_stream() {
    let rng = || DeterministicRng::new(42);
    assert_eq!(rng().next_u32(), rng().rng64() as u32);
    assert_eq!(rng().next_range(100), rng().rng_n(100) as u32);
}
