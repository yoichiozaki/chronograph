//! A value that is computed once, by whoever needs it first.
//!
//! [`std::sync::OnceLock`] would do, but for two things that a cancellation ([`crate::cancel`])
//! needs. Whoever waits for another thread's computation can be cancelled meanwhile. And if the
//! computation is interrupted by a question to the program around it
//! ([`crate::cancel::run_while`]), whose answer needs the same value on the same thread, then the
//! answer computes it, instead of waiting for itself.

use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use crate::cancel;
use crate::lookup::lock;

#[derive(Debug)]
pub(crate) struct Once<T> {
    value: OnceLock<T>,
    /// The thread that computes the value.
    worker: Mutex<Option<ThreadId>>,
    done: Condvar,
}

impl<T> Default for Once<T> {
    fn default() -> Once<T> {
        Once::from(OnceLock::new())
    }
}

impl<T> From<OnceLock<T>> for Once<T> {
    fn from(value: OnceLock<T>) -> Once<T> {
        Once {
            value,
            worker: Mutex::new(None),
            done: Condvar::new(),
        }
    }
}

/// With the value, if there is one by now.
impl<T: Clone> Clone for Once<T> {
    fn clone(&self) -> Once<T> {
        Once::from(self.value.clone())
    }
}

/// Ends the work of a thread, also if that is cancelled or panics: then the next one begins.
struct Work<'a, T>(&'a Once<T>);

impl<T> Drop for Work<'_, T> {
    fn drop(&mut self) {
        *lock(&self.0.worker) = None;
        self.0.done.notify_all();
    }
}

impl<T> Once<T> {
    #[inline]
    pub(crate) fn get(&self) -> Option<&T> {
        self.value.get()
    }

    /// The value, computed by `f` if there is none. If several threads need it at the same time, one
    /// computes it and the others wait.
    #[inline]
    pub(crate) fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        match self.value.get() {
            Some(value) => value,
            None => self.init(f),
        }
    }

    #[cold]
    fn init(&self, f: impl FnOnce() -> T) -> &T {
        let me = std::thread::current().id();
        let mut worker = lock(&self.worker);
        let work = loop {
            if let Some(value) = self.value.get() {
                return value;
            }
            match *worker {
                None => {
                    *worker = Some(me);
                    break Some(Work(self));
                }
                Some(other) if other == me => break None,
                Some(_) => {
                    let pause = Duration::from_millis(5);
                    let waited = self.done.wait_timeout(worker, pause);
                    drop(waited);
                    cancel::check();
                    worker = lock(&self.worker);
                }
            }
        };
        drop(worker);
        let value = f();
        // (The thread may have computed it in between, see the module documentation.)
        let value = self.value.get_or_init(|| value);
        drop(work);
        value
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;
    use crate::cancel::CancelToken;

    #[test]
    fn one_thread_computes_and_the_others_wait() {
        let (once, calls) = (Once::default(), AtomicUsize::new(0));
        let compute = || {
            std::thread::sleep(Duration::from_millis(20));
            calls.fetch_add(1, Ordering::Relaxed)
        };
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| *once.get_or_init(compute)))
                .collect();
            for thread in threads {
                assert_eq!(thread.join().unwrap(), 0);
            }
        });
        assert_eq!(calls.into_inner(), 1);
        assert_eq!(once.clone().get(), Some(&0));
    }

    #[test]
    fn whoever_waits_can_be_cancelled() {
        let once = Once::default();
        let begun = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                once.get_or_init(|| {
                    begun.store(1, Ordering::Release);
                    while begun.load(Ordering::Acquire) == 1 {
                        std::thread::yield_now();
                    }
                    "slow"
                });
            });
            while begun.load(Ordering::Acquire) == 0 {
                std::thread::yield_now();
            }
            let begin = Instant::now();
            let token = CancelToken::with_timeout(Duration::from_millis(20));
            let out = cancel::run(&token, || *once.get_or_init(|| unreachable!()));
            assert!(out.is_err() && begin.elapsed() < Duration::from_secs(5));
            begun.store(2, Ordering::Release);
        });
        assert_eq!(once.get(), Some(&"slow"));
    }

    #[test]
    fn a_question_during_the_computation_may_need_the_value() {
        let once = std::rc::Rc::new(Once::default());
        let (own, asked) = (once.clone(), std::rc::Rc::new(Cell::new(0)));
        let count = asked.clone();
        let answer = move || {
            count.set(*own.get_or_init(|| 7));
            true
        };
        let pause = Duration::from_millis(1);
        let out = cancel::run_while(&CancelToken::new(), pause, answer, || {
            *once.get_or_init(|| {
                while asked.get() == 0 {
                    cancel::poll();
                }
                7
            })
        });
        assert_eq!((out, asked.get()), (Ok(7), 7));
    }
}
