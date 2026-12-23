//! Deterministic speculative parallelism for loops whose steps read and change
//! shared state, such as rerouting nets or moving cells: draft a round of steps
//! in parallel, then commit them one by one.

use rayon::prelude::*;

/// Draft every task in parallel against `state` as it stands, then `commit` the
/// drafts in task order. The result is the same for any thread count.
///
/// A commit may invalidate later drafts of the round. `commit` must tell, and
/// decide such a task anew. It stops at the first error.
pub fn speculate_round<S, T, D, E>(
    state: &mut S,
    tasks: Vec<T>,
    draft: impl Fn(&S, T) -> D + Sync,
    mut commit: impl FnMut(&mut S, D) -> Result<(), E>,
) -> Result<(), E>
where
    S: Sync,
    T: Send,
    D: Send,
{
    let frozen: &S = state;
    let drafts: Vec<D> = tasks
        .into_par_iter()
        .with_max_len(1)
        .map(|task| draft(frozen, task))
        .collect();
    drafts
        .into_iter()
        .try_for_each(|draft| commit(state, draft))
}

/// Deal `tasks` out to at most `rounds` rounds, so that tasks next to each
/// other, which tend to conflict, draft in different rounds.
pub fn interleaved_rounds<T>(tasks: Vec<T>, rounds: usize) -> Vec<Vec<T>> {
    let mut dealt: Vec<Vec<T>> = Vec::new();
    dealt.resize_with(rounds.min(tasks.len()), Vec::new);
    for (index, task) in tasks.into_iter().enumerate() {
        dealt[index % rounds].push(task);
    }
    dealt
}
