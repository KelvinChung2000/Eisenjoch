use std::panic::resume_unwind;
use std::thread::{self, ScopedJoinHandle};

/// Waits for a thread, and passes on its panic.
pub(crate) fn join<T>(thread: ScopedJoinHandle<'_, T>) -> T {
    let result = thread.join();
    result.unwrap_or_else(|panic| resume_unwind(panic))
}

/// Applies `function` to all items at the same time. Each one gets a thread of its own, and
/// not one of rayon, because `function` can hold a lock while it waits for rayon.
pub(crate) fn map<I: Sync, T: Send>(items: &[I], function: impl Fn(&I) -> T + Sync) -> Vec<T> {
    let function = &function;
    thread::scope(|scope| {
        let threads = items.iter().map(|item| scope.spawn(move || function(item)));
        let threads: Vec<_> = threads.collect();
        threads.into_iter().map(join).collect()
    })
}
