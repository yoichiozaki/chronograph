//! Deterministic data parallelism for algorithms made of independent per-source searches.
//!
//! Work items are split into at most [`CHUNKS`] contiguous chunks and each chunk's result is
//! computed sequentially, so combining chunk results in chunk order gives the same floating
//! point result on every machine, whatever the number of threads. Threads come from
//! [`std::thread::scope`]; if none can be spawned the calling thread does all the work. They stop
//! with it when it is cancelled ([`crate::cancel`]), and all have ended when a call returns or
//! unwinds.
//! The environment variable `CHRONOGRAPH_NUM_THREADS` (a positive integer, read once per
//! process) caps the number of threads; otherwise the available parallelism is the cap.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::Thread;
use std::time::Duration;

use crate::cancel;
use crate::pmap::part_start;

/// Number of chunks results are combined from (fixed, for determinism).
pub(crate) const CHUNKS: usize = 16;

/// Estimated work below which a single thread is used.
const PARALLEL_WORK: usize = 1 << 16;

#[cfg(test)]
thread_local! {
    static TEST_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static PARALLEL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Environment variable that caps the number of threads.
const THREADS_VAR: &str = "CHRONOGRAPH_NUM_THREADS";

/// How often a thread that has nothing left to do looks whether it is cancelled, while it waits for
/// the others.
const WAIT: Duration = Duration::from_millis(5);

/// Thread cap from a `CHRONOGRAPH_NUM_THREADS` value: a positive integer, else `None`.
fn parse_thread_limit(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().filter(|&n| n > 0)
}

/// Maximum number of threads, fixed on first use.
fn max_threads() -> usize {
    #[cfg(test)]
    if let Some(limit) = TEST_CAP.get() {
        return limit;
    }
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        parse_thread_limit(std::env::var(THREADS_VAR).ok().as_deref()).unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        })
    })
}

/// Tells the thread that waits, by being dropped, that a thread which helps it has ended.
struct Helper<'a> {
    working: &'a AtomicUsize,
    waiting: Thread,
}

impl Drop for Helper<'_> {
    fn drop(&mut self) {
        self.working.fetch_sub(1, Ordering::Release);
        self.waiting.unpark();
    }
}

/// Runs `work(state, range)` for every chunk of `0..items` and returns the chunk results in
/// chunk order. `init` creates one scratch state per thread; `cost` estimates the total work
/// (for example sources times graph size) to skip threading for small inputs.
pub(crate) fn chunked<S, R: Send>(
    items: usize,
    cost: usize,
    init: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, Range<usize>) -> R + Sync,
) -> Vec<R> {
    if items == 0 {
        return Vec::new();
    }
    let chunks = items.min(CHUNKS);
    let range = |c: usize| part_start(items, chunks, c)..part_start(items, chunks, c + 1);
    let threads = if cost < PARALLEL_WORK {
        1
    } else {
        max_threads().min(chunks)
    };
    #[cfg(test)]
    if threads > 1 {
        PARALLEL_CALLS.set(PARALLEL_CALLS.get() + 1);
    }
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<R>>> = (0..chunks).map(|_| Mutex::new(None)).collect();
    let run = || {
        let mut state = init();
        loop {
            let c = next.fetch_add(1, Ordering::Relaxed);
            if c >= chunks {
                break;
            }
            let r = work(&mut state, range(c));
            if let Ok(mut slot) = results[c].lock() {
                *slot = Some(r);
            }
        }
    };
    if threads <= 1 {
        run();
    } else {
        let (tokens, working) = (cancel::inherit(), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 1..threads {
                working.fetch_add(1, Ordering::Relaxed);
                let helper = Helper {
                    working: &working,
                    waiting: std::thread::current(),
                };
                let help = || {
                    let _helper = helper;
                    tokens.run(run)
                };
                if std::thread::Builder::new()
                    .spawn_scoped(scope, help)
                    .is_err()
                {
                    break;
                }
            }
            run();
            while working.load(Ordering::Acquire) > 0 {
                cancel::check();
                std::thread::park_timeout(WAIT);
            }
        });
    }
    let results = results.into_iter().map(|slot| slot.into_inner().ok()?);
    results.collect::<Option<Vec<R>>>().unwrap_or_else(|| {
        // A thread was stopped before the end of its chunk, and what stopped it stops this one.
        cancel::check();
        unreachable!("every chunk produces a result")
    })
}

/// Element-wise sum of equally long vectors, in order.
pub(crate) fn sum_parts(len: usize, parts: Vec<Vec<f64>>) -> Vec<f64> {
    let mut total = vec![0.0; len];
    for part in parts {
        for (t, x) in total.iter_mut().zip(part) {
            *t += x;
        }
    }
    total
}

/// Per-item results of a chunked map, concatenated in item order.
pub(crate) fn map_items<S, T: Send>(
    items: usize,
    cost: usize,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&mut S, usize) -> T + Sync,
) -> Vec<T> {
    chunked(items, cost, init, |state, range| {
        range.map(|i| f(state, i)).collect::<Vec<T>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_pricing_and_verification_obey_the_thread_cap() {
        use crate::algorithms::{Commodity, FlowObjective, multicommodity_flow};
        use crate::{Graph, Rational};

        let mut g = Graph::new(true);
        let ids: Vec<_> = (0..65).map(|i| i.to_string()).collect();
        g.add_nodes(ids.iter().map(String::as_str)).unwrap();
        g.add_nodes(["t"]).unwrap();
        for u in &ids {
            for v in &ids {
                if u != v {
                    g.add_edge(u, v, 1).unwrap();
                }
            }
        }
        let s = g.commit("isolated sink");
        let list: Vec<_> = ids
            .iter()
            .map(|u| Commodity::new(u.as_str(), "t", None))
            .collect();
        for k in [63, 64] {
            let solve = |cap| {
                TEST_CAP.set(Some(cap));
                PARALLEL_CALLS.set(0);
                let f = multicommodity_flow(&s, &list[..k], FlowObjective::MaxTotal).unwrap();
                assert_eq!(f.value(), Some(&Rational::zero()));
                let parallel = cap == 2 && k == 64;
                let calls = PARALLEL_CALLS.replace(0);
                if parallel {
                    assert!(calls >= 2);
                } else {
                    assert_eq!(calls, 0);
                }
                f.verify(&s, &list[..k]).unwrap();
                assert_eq!(PARALLEL_CALLS.get(), usize::from(parallel));
                TEST_CAP.set(None);
                f
            };
            let (one, two) = (solve(1), solve(2));
            assert_eq!(one.bound(), two.bound());
            assert_eq!(one.lengths(), two.lengths());
            assert_eq!(one.potentials(), two.potentials());
        }
    }

    #[test]
    fn thread_limit_accepts_only_positive_integers() {
        assert_eq!(parse_thread_limit(Some("4")), Some(4));
        assert_eq!(parse_thread_limit(Some(" 1 ")), Some(1));
        for bad in ["0", "-2", "", "two", "1.5"] {
            assert_eq!(parse_thread_limit(Some(bad)), None, "{bad:?}");
        }
        assert_eq!(parse_thread_limit(None), None);
    }

    #[test]
    fn chunk_results_come_back_in_order() {
        let parts = chunked(
            100,
            usize::MAX,
            || (),
            |_, range| range.clone().map(|i| i as f64).sum::<f64>(),
        );
        assert_eq!(parts.len(), CHUNKS);
        assert_eq!(parts.iter().sum::<f64>(), 4950.0);
        assert_eq!(
            map_items(40, usize::MAX, || (), |_, i| i),
            (0..40).collect::<Vec<_>>()
        );
    }
}
