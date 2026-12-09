use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use anyhow::Result;

use crate::git;

/// How many fetches run at once after the first, which runs alone.
const POOL_SIZE: usize = 8;

pub struct Fetch<'a> {
    pub repo: &'a Path,
    pub remote: &'a str,
    pub refspec: String,
}

/// Runs the first fetch alone, then the rest on the pool: one result per fetch, in order,
/// and `None` for a fetch whose worker ended without a result.
pub fn run_all(fetches: &[Fetch]) -> Vec<Option<Result<()>>> {
    first_alone_then_pooled(fetches, run)
}

fn run(fetch: &Fetch) -> Result<()> {
    git::output(git::at(fetch.repo).args([
        "fetch",
        "--no-auto-maintenance",
        "--no-recurse-submodules",
        fetch.remote,
        &fetch.refspec,
    ]))
    .map(drop)
}

fn first_alone_then_pooled<T: Sync, R: Send + Sync>(
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let (first, rest) = items.split_at(items.len().min(1));
    let mut results = on_workers(first, 1, &work);
    results.extend(on_workers(rest, POOL_SIZE, &work));
    results
}

fn on_workers<T: Sync, R: Send + Sync>(
    items: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let results: Vec<OnceLock<R>> = items.iter().map(|_| OnceLock::new()).collect();
    let worker = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let _ = results[index].set(work(item));
        }
    };
    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers.min(items.len()))
            .filter_map(|_| thread::Builder::new().spawn_scoped(scope, worker).ok())
            .collect();
        for handle in handles {
            // A worker that panicked leaves its item without a result, which callers treat as failed.
            let _ = handle.join();
        }
    });
    results.into_iter().map(OnceLock::into_inner).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;

    /// Records when each item starts and ends, and holds it until the pool is full or a second passes.
    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<(&'static str, usize)>>,
        running: AtomicUsize,
        peak: AtomicUsize,
    }

    impl Recorder {
        fn work(&self, item: usize) -> usize {
            self.events.lock().unwrap().push(("start", item));
            let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(running, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(1);
            while self.peak.load(Ordering::SeqCst) < POOL_SIZE && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            self.running.fetch_sub(1, Ordering::SeqCst);
            self.events.lock().unwrap().push(("end", item));
            item * 10
        }
    }

    #[test]
    fn runs_the_first_item_alone_then_the_pool_size_at_once() {
        let recorder = Recorder::default();
        let items: Vec<usize> = (0..20).collect();

        let results = first_alone_then_pooled(&items, |item| recorder.work(*item));

        let expected: Vec<Option<usize>> = items.iter().map(|item| Some(item * 10)).collect();
        assert_eq!(results, expected);
        let events = recorder.events.into_inner().unwrap();
        assert_eq!(events[..2], [("start", 0), ("end", 0)]);
        assert_eq!(recorder.peak.into_inner(), POOL_SIZE);
    }

    #[test]
    fn starts_no_more_workers_than_items() {
        let recorder = Recorder::default();

        let results = first_alone_then_pooled(&[1, 2, 3], |item| recorder.work(*item));

        assert_eq!(results, [Some(10), Some(20), Some(30)]);
        assert_eq!(recorder.peak.into_inner(), 2);
    }

    #[test]
    fn an_item_whose_worker_panics_has_no_result_and_the_others_still_run() {
        let items: Vec<usize> = (0..12).collect();

        let results = first_alone_then_pooled(&items, |item| {
            assert!(![0, 5].contains(item), "worker failed on {item}");
            *item
        });

        let expected: Vec<Option<usize>> = items
            .iter()
            .map(|item| (![0, 5].contains(item)).then_some(*item))
            .collect();
        assert_eq!(results, expected);
    }

    #[test]
    fn runs_nothing_without_items() {
        let results = first_alone_then_pooled(&[] as &[usize], |item| *item);

        assert!(results.is_empty());
    }
}
