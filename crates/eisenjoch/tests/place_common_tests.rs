//! Tests for the `place_common` port. `IncreasingDiameterSearch` is checked against a
//! golden trace of the C++ class in `fixtures/nextpnr_ids_golden.gen.cc`, including the
//! clamped duplicates it emits once one side of the range is exhausted.

mod common;

use eisenjoch::netlist::Property;
use eisenjoch::placer::place_common::{legalise_relative_constraints, IncreasingDiameterSearch};
use rstest::rstest;
use std::collections::{BTreeSet, HashMap};

fn load_golden() -> HashMap<String, Vec<i32>> {
    let raw = include_str!("fixtures/nextpnr_ids_golden.txt");
    let mut sections: HashMap<String, Vec<i32>> = HashMap::new();
    let mut current: Option<String> = None;

    for line in raw.lines() {
        if let Some(header) = line.strip_prefix("# ") {
            current = Some(header.trim().to_owned());
            sections.insert(header.trim().to_owned(), Vec::new());
        } else if !line.trim().is_empty() {
            let key = current.as_ref().expect("value before first header");
            sections
                .get_mut(key)
                .expect("section registered")
                .push(line.trim().parse().expect("golden value is an i32"));
        }
    }
    sections
}

/// A traversal repeats values, but it stays in the range and misses none of it.
#[rstest]
#[case::centre(5, 0, 10)]
#[case::low_edge(0, 0, 10)]
#[case::high_edge(10, 0, 10)]
#[case::near_low_edge(2, 0, 10)]
#[case::near_high_edge(8, 0, 10)]
#[case::one_value(3, 3, 3)]
#[case::two_values(0, 0, 1)]
#[case::offset_range(4, 2, 9)]
fn ranged_search_matches_nextpnr(#[case] start: i32, #[case] min: i32, #[case] max: i32) {
    let got: Vec<i32> = IncreasingDiameterSearch::new(start, min, max)
        .take(200)
        .collect();
    assert_eq!(got, load_golden()[&format!("range {start} {min} {max}")]);
    let visited: BTreeSet<i32> = got.into_iter().collect();
    assert!(visited.into_iter().eq(min..=max));
}

#[test]
fn a_copy_restarts_the_traversal() {
    let search = IncreasingDiameterSearch::new(5, 0, 10);
    let out: Vec<i32> = search.clone().take(4).chain(search).collect();
    assert_eq!(out, load_golden()["reset 5 0 10"]);
}

#[test]
fn legaliser_rejects_a_misspelt_timing_driven_setting() {
    let mut ctx = common::make_context();
    let key = ctx.id("timing_driven");
    ctx.settings_mut().insert(key, Property::string("ture"));
    let error = legalise_relative_constraints(&mut ctx).expect_err("'ture' is not a boolean");
    let message = error.to_string();
    assert!(message.contains("timing_driven"), "{message}");
    assert!(message.contains("ture"), "{message}");
}
