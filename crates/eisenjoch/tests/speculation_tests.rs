use std::convert::Infallible;

use eisenjoch::speculation::{interleaved_rounds, speculate_round};

/// Cells that each want the free site nearest to theirs, a few cells a site.
struct Sites {
    owner: Vec<Option<usize>>,
}

impl Sites {
    fn nearest_free(&self, wanted: usize) -> usize {
        (0..self.owner.len())
            .filter(|&site| self.owner[site].is_none())
            .min_by_key(|&site| (site.abs_diff(wanted), site))
            .expect("there are as many sites as cells")
    }
}

const CELLS: usize = 240;

fn wanted(cell: usize) -> usize {
    cell * 7 % (CELLS / 4)
}

fn place(threads: usize, rounds: usize) -> (Vec<Option<usize>>, usize) {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
    pool.unwrap().install(|| {
        let mut sites = Sites {
            owner: vec![None; CELLS],
        };
        let mut redone = 0;
        for round in interleaved_rounds((0..CELLS).collect(), rounds) {
            let Ok(()) = speculate_round(
                &mut sites,
                round,
                |sites, cell| (cell, sites.nearest_free(wanted(cell))),
                |sites, (cell, drafted)| {
                    let site = match sites.owner[drafted] {
                        None => drafted,
                        Some(_) => {
                            redone += 1;
                            sites.nearest_free(wanted(cell))
                        }
                    };
                    sites.owner[site] = Some(cell);
                    Ok::<(), Infallible>(())
                },
            );
        }
        (sites.owner, redone)
    })
}

#[test]
fn conflicting_tasks_end_as_in_a_serial_run_for_any_thread_count() {
    for rounds in [1, 7, CELLS] {
        let mut serial = Sites {
            owner: vec![None; CELLS],
        };
        for cell in interleaved_rounds((0..CELLS).collect(), rounds).concat() {
            let site = serial.nearest_free(wanted(cell));
            serial.owner[site] = Some(cell);
        }
        for threads in [1, 2, 8] {
            let (owner, redone) = place(threads, rounds);
            assert_eq!(owner, serial.owner, "{threads} threads, {rounds} rounds");
            assert_eq!(redone > 0, rounds < CELLS, "{rounds} rounds");
        }
    }
}

#[test]
fn a_round_stops_at_the_first_failed_commit() {
    let mut committed = Vec::new();
    let outcome = speculate_round(
        &mut committed,
        (0..10).collect(),
        |committed: &Vec<i32>, task| (task, committed.len()),
        |committed, (task, seen)| {
            assert_eq!(seen, 0, "a draft sees no commit of its round");
            if task == 4 {
                return Err(task);
            }
            committed.push(task);
            Ok(())
        },
    );
    assert_eq!(outcome, Err(4));
    assert_eq!(committed, [0, 1, 2, 3]);
}

#[test]
fn rounds_separate_neighbouring_tasks() {
    let cases: [(usize, usize, &[&[usize]]); 4] = [
        (7, 3, &[&[0, 3, 6], &[1, 4], &[2, 5]]),
        (2, 5, &[&[0], &[1]]),
        (3, 1, &[&[0, 1, 2]]),
        (0, 4, &[]),
    ];
    for (tasks, rounds, expected) in cases {
        let dealt = interleaved_rounds((0..tasks).collect(), rounds);
        assert_eq!(dealt, expected, "{tasks} tasks in {rounds} rounds");
    }
}
