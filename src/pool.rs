use std::any::Any;
use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

/// How many git calls run at once, in the fetch and in planning.
pub const SIZE: usize = 8;

/// Runs `work` on every item, `SIZE` at once: one result per item, in item order. A panic in
/// `work` panics the caller once the other workers have stopped.
pub fn each<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    let (results, panicked) = on_workers(items, SIZE, work);
    if let Some(payload) = panicked {
        panic::resume_unwind(payload);
    }
    results
        .into_iter()
        .map(|result| result.expect("a worker ended without a result or a panic"))
        .collect()
}

/// Runs the first item alone, then the rest `SIZE` at once: one result per item, in item order,
/// and `None` for an item whose worker panicked.
pub fn first_alone_then_pooled<T: Send, R: Send>(
    mut items: Vec<T>,
    work: impl Fn(T) -> R + Sync,
) -> Vec<Option<R>> {
    let rest = items.split_off(items.len().min(1));
    let (mut results, _) = on_workers(items, 1, &work);
    results.extend(on_workers(rest, SIZE, &work).0);
    results
}

type Panic = Box<dyn Any + Send>;

/// An item whose worker panicked has no result; the first panic comes back beside the results.
fn on_workers<T: Send, R: Send>(
    items: Vec<T>,
    workers: usize,
    work: impl Fn(T) -> R + Sync,
) -> (Vec<Option<R>>, Option<Panic>) {
    let count = items.len();
    let items: Vec<Mutex<Option<T>>> = items.into_iter().map(Some).map(Mutex::new).collect();
    let results: Vec<Mutex<Option<R>>> = (0..count).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let worker = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let item = item.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(item) = item {
                let result = work(item);
                *results[index]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(result);
            }
        }
    };
    let panicked = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers.min(count))
            .filter_map(|_| thread::Builder::new().spawn_scoped(scope, worker).ok())
            .collect();
        let panics: Vec<Panic> = handles
            .into_iter()
            .filter_map(|handle| handle.join().err())
            .collect();
        panics.into_iter().next()
    });
    let results = results
        .into_iter()
        .map(|result| result.into_inner().unwrap_or_else(PoisonError::into_inner))
        .collect();
    (results, panicked)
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
            while self.peak.load(Ordering::SeqCst) < SIZE && Instant::now() < deadline {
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

        let results = first_alone_then_pooled(items.clone(), |item| recorder.work(item));

        let expected: Vec<Option<usize>> = items.iter().map(|item| Some(item * 10)).collect();
        assert_eq!(results, expected);
        let events = recorder.events.into_inner().unwrap();
        assert_eq!(events[..2], [("start", 0), ("end", 0)]);
        assert_eq!(recorder.peak.into_inner(), SIZE);
    }

    #[test]
    fn runs_the_pool_size_at_once_from_the_first_item() {
        let recorder = Recorder::default();
        let items: Vec<usize> = (0..20).collect();

        let results = each(items.clone(), |item| recorder.work(item));

        let expected: Vec<usize> = items.iter().map(|item| item * 10).collect();
        assert_eq!(results, expected);
        let events = recorder.events.into_inner().unwrap();
        let first_end = events.iter().position(|(event, _)| *event == "end");
        assert_eq!(first_end, Some(SIZE));
        assert_eq!(recorder.peak.into_inner(), SIZE);
    }

    #[test]
    fn starts_no_more_workers_than_items() {
        let recorder = Recorder::default();

        let results = first_alone_then_pooled(vec![1, 2, 3], |item| recorder.work(item));

        assert_eq!(results, [Some(10), Some(20), Some(30)]);
        assert_eq!(recorder.peak.into_inner(), 2);
    }

    #[test]
    fn an_item_whose_worker_panics_has_no_result_and_the_others_still_run() {
        let items: Vec<usize> = (0..12).collect();

        let results = first_alone_then_pooled(items.clone(), |item| {
            assert!(![0, 5].contains(&item), "worker failed on {item}");
            item
        });

        let expected: Vec<Option<usize>> = items
            .iter()
            .map(|item| (![0, 5].contains(item)).then_some(*item))
            .collect();
        assert_eq!(results, expected);
    }

    #[test]
    fn two_items_whose_workers_panic_at_once_have_no_result_and_the_others_still_run() {
        let failing = [3, 5];
        let items: Vec<usize> = (0..12).collect();

        let results = first_alone_then_pooled(items.clone(), |item| {
            assert!(!failing.contains(&item), "worker failed on {item}");
            item
        });

        let expected: Vec<Option<usize>> = items
            .iter()
            .map(|item| (!failing.contains(item)).then_some(*item))
            .collect();
        assert_eq!(results, expected);
    }

    #[test]
    #[should_panic = "worker failed on 5"]
    fn a_panic_in_any_item_panics_the_caller() {
        each((0..12).collect(), |item: usize| {
            assert_ne!(item, 5, "worker failed on {item}");
            item
        });
    }

    #[test]
    fn runs_nothing_without_items() {
        assert!(first_alone_then_pooled(Vec::new(), |item: usize| item).is_empty());
        assert!(each(Vec::new(), |item: usize| item).is_empty());
    }
}
