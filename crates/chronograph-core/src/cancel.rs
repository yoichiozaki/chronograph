//! Stopping a computation before it is done: from another thread, when its time is up, or when
//! the program around it says so.
//!
//! [`run`] calls a closure. Everything that the library computes inside of it stops soon after
//! the [`CancelToken`] is cancelled or its time is up, and `run` returns [`Error::Cancelled`]
//! instead of a result. Code that never calls `run` is not affected.
//!
//! ```
//! use std::time::Duration;
//!
//! use chronograph_core::Error;
//! use chronograph_core::algorithms::{betweenness_centrality, generators};
//! use chronograph_core::cancel::{self, CancelToken};
//!
//! let s = generators::path_graph(50_000, false)?;
//! // Exact betweenness takes much longer than this on such a graph.
//! let token = CancelToken::with_timeout(Duration::from_millis(20));
//! let scores = cancel::run(&token, || betweenness_centrality(&s, false, true, false));
//! assert_eq!(scores, Err(Error::Cancelled { timed_out: true }));
//!
//! // A function that can fail for reasons of its own gives a result in a result.
//! let token = CancelToken::new();
//! let switch = token.clone(); // for another thread, which calls `switch.cancel()`
//! let nodes = cancel::run(&token, || chronograph_core::bfs(&s, "0"))??;
//! assert_eq!(nodes.len(), 50_000);
//! # drop(switch);
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! **What is certain.** A result is complete, or there is none. What the computation read is as it
//! was: versions, indexes and change sets never change, and a [`crate::Graph`] that a statement of
//! a query language was changing has the state from before the statement. What a version computes
//! once and keeps is computed by the next one who needs it. An edit or a commit finishes once it has
//! begun, and none begins after the token was cancelled. The operations of a [`crate::Repository`]
//! stop between two files or in a wait, never in the middle of a file or of moving a ref.
//!
//! **How soon.** The loops of the library look at the token now and then, usually several times
//! per millisecond. A step that cannot be divided, such as the allocation of much memory, comes on
//! top. What a stopped computation has collected can take as long to release as it took to make, so
//! a thread of its own does that.
//!
//! **Threads.** A token holds for the thread that calls `run` and for the threads that the library
//! starts to help it, all of which have ended when `run` returns. (One that is connecting to a server
//! ends with that attempt, and one that releases memory when it is done.) A thread that the closure
//! itself starts needs a `run` of its own, with a clone of the token.
//!
//! **How it works.** Loops call [`poll`], which costs next to nothing. When the computation has to
//! stop, `poll` unwinds the stack up to `run` like a panic, but without a message and without the
//! panic hook; destructors run. A `catch_unwind` in between only delays that until the next
//! `poll`. In a program compiled with `panic = "abort"`, as every WebAssembly module is, nothing
//! can stop a computation that way: there, `run` only looks at the token before it calls the
//! closure.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering as Memory};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

#[cfg(panic = "unwind")]
#[path = "cancel/unwind.rs"]
mod watch;
#[cfg(not(panic = "unwind"))]
#[path = "cancel/abort.rs"]
mod watch;

#[cfg(test)]
pub(crate) use watch::fuse::run_until;
pub(crate) use watch::{Aside, Ticker, check, inherit, last_look, poll_by, watched};

/// `thread::sleep` for a thread that a token may stop.
pub(crate) fn sleep(time: Duration) {
    /// A computation that waits looks at its tokens this often.
    const PAUSE: Duration = Duration::from_millis(20);
    if !watched() {
        return std::thread::sleep(time);
    }
    let begin = Instant::now();
    while let Some(left) = time.checked_sub(begin.elapsed()) {
        std::thread::sleep(left.min(PAUSE));
        check();
    }
}

/// Something that a computation fills and that can grow very large. If the computation is stopped,
/// another thread releases it: this can take nearly as long as filling it, and somebody waits for
/// the end of the call.
#[derive(Debug)]
pub(crate) struct Large<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> Large<T> {
    const TAKEN: &'static str = "only `into_inner` takes it";

    pub(crate) fn new(value: T) -> Large<T> {
        Large(Some(value))
    }

    pub(crate) fn into_inner(mut self) -> T {
        self.0.take().expect(Self::TAKEN)
    }
}

impl<T: Send + 'static> Deref for Large<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect(Self::TAKEN)
    }
}

impl<T: Send + 'static> DerefMut for Large<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect(Self::TAKEN)
    }
}

impl<T: Send + 'static> Drop for Large<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            watch::release(value);
        }
    }
}

/// `items.collect()` as something [`Large`].
pub(crate) fn collect<T: Send + 'static>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut all = Large::new(Vec::new());
    all.extend(items);
    all.into_inner()
}

/// `items.sort_unstable()` with polls.
pub(crate) fn sort<T: Ord>(items: &mut [T]) {
    if items.len() < LONG {
        items.sort_unstable();
    } else {
        sort_by(items, Ord::cmp);
    }
}

/// `items.sort_unstable_by(compare)` with polls.
pub(crate) fn sort_by<T>(items: &mut [T], mut compare: impl FnMut(&T, &T) -> Ordering) {
    if items.len() < LONG {
        items.sort_unstable_by(compare);
        return;
    }
    let ticker = Ticker::new();
    items.sort_unstable_by(|a, b| {
        ticker.tick();
        compare(a, b)
    });
}

/// `items.sort_by(compare)`, which keeps equal items in order, with polls.
pub(crate) fn stable_sort_by<T>(items: &mut [T], mut compare: impl FnMut(&T, &T) -> Ordering) {
    let ticker = Ticker::new();
    items.sort_by(|a, b| {
        ticker.tick();
        compare(a, b)
    });
}

/// Fewer items than this are sorted at once, which takes milliseconds.
const LONG: usize = 1 << 17;

/// A switch that stops the computations that [`run`] starts with it, by hand or at a point in
/// time. Clones are the same switch, and any thread can use it. It cannot be reset.
#[derive(Clone)]
pub struct CancelToken(Arc<Switch>);

struct Switch {
    state: AtomicU8,
    deadline: Option<Instant>,
}

const OPEN: u8 = 0;
/// Open, and the deadline does not count any more.
const UNTIMED: u8 = 1;
const CANCELLED: u8 = 2;
const TIMED_OUT: u8 = 3;

impl CancelToken {
    /// A token that only [`CancelToken::cancel`] cancels.
    pub fn new() -> CancelToken {
        CancelToken::until(None)
    }

    /// A token that is also cancelled once `timeout` has passed from now on.
    pub fn with_timeout(timeout: Duration) -> CancelToken {
        // This platform has no clock, and nothing that could look at it.
        if cfg!(all(target_family = "wasm", target_os = "unknown")) {
            return CancelToken::new();
        }
        // A point in time that the clock cannot represent never comes.
        CancelToken::until(Instant::now().checked_add(timeout))
    }

    /// A token that is also cancelled from `deadline` on.
    pub fn with_deadline(deadline: Instant) -> CancelToken {
        CancelToken::until(Some(deadline))
    }

    fn until(deadline: Option<Instant>) -> CancelToken {
        CancelToken(Arc::new(Switch {
            state: AtomicU8::new(OPEN),
            deadline,
        }))
    }

    /// Stops the computations that were started with this token and those that will be. Returns at
    /// once; their calls of [`run`] return when they have stopped.
    pub fn cancel(&self) {
        if self.stopped(Instant::now).is_none() {
            self.switch(CANCELLED);
        }
    }

    /// From now on, only [`CancelToken::cancel`] cancels the token. If it is cancelled already, it
    /// stays so.
    pub fn clear_deadline(&self) {
        if self.stopped(Instant::now).is_none() {
            self.switch(UNTIMED);
        }
    }

    /// Whether the token is cancelled, by hand or because its time is up.
    pub fn is_cancelled(&self) -> bool {
        self.stopped(Instant::now).is_some()
    }

    /// Whether the token is cancelled because its time is up.
    pub fn is_timed_out(&self) -> bool {
        self.stopped(Instant::now) == Some(true)
    }

    /// `None`, or whether the time was up.
    fn stopped(&self, now: impl FnOnce() -> Instant) -> Option<bool> {
        let state = match self.0.state.load(Memory::Acquire) {
            OPEN if self.0.deadline.is_some_and(|deadline| now() >= deadline) => {
                self.switch(TIMED_OUT)
            }
            state => state,
        };
        (state > UNTIMED).then_some(state == TIMED_OUT)
    }

    /// Puts an open token into state `to`, but no untimed one into [`TIMED_OUT`]; the state it is in
    /// then.
    fn switch(&self, to: u8) -> u8 {
        let (success, failure) = (Memory::AcqRel, Memory::Acquire);
        let mut state = self.0.state.load(failure);
        while state == OPEN || state == UNTIMED && to != TIMED_OUT {
            match self.0.state.compare_exchange(state, to, success, failure) {
                Ok(_) => return to,
                Err(now) => state = now,
            }
        }
        state
    }
}

impl Default for CancelToken {
    fn default() -> CancelToken {
        CancelToken::new()
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .field("timed_out", &self.is_timed_out())
            .finish_non_exhaustive()
    }
}

/// Calls `f` and returns its result, or [`Error::Cancelled`] if `token` stopped it: then `f` was
/// not called, or what it was computing has been given up. A result that is complete when the
/// token is cancelled is returned.
///
/// Calls nest: inside of `f`, a call with another token stops for either of the two, and each
/// call returns the error for its own.
///
/// `f` may hold mutable references. What the library does with them is all or nothing (see the
/// [module documentation](self)); what `f` itself does is up to it.
pub fn run<T>(token: &CancelToken, f: impl FnOnce() -> T) -> Result<T> {
    let tokens = std::slice::from_ref(token);
    before(tokens)?;
    watch::run(tokens, None, f)
}

/// [`run`] for a program that has to be asked whether the computation may go on, for example an
/// interpreter that looks for signals or a user interface that handles events: while `f`
/// computes, `go_on` is called on the same thread, about every `pause` (less often if it takes
/// long itself). Once it returns `false`, the computation stops as if it had been cancelled by a
/// token. It also stops for each of `tokens`, which may be none; if several are cancelled, the
/// error is that of the first one.
///
/// `go_on` may use the library: the tokens of the computation do not hold for it.
pub fn run_while<T>(
    tokens: &[CancelToken],
    pause: Duration,
    go_on: impl Fn() -> bool + 'static,
    f: impl FnOnce() -> T,
) -> Result<T> {
    before(tokens)?;
    watch::run(tokens, Some((pause, Box::new(go_on))), f)
}

/// Whether to go on, and how long to wait until the next question (see [`run_while`]).
type Question = (Duration, Box<dyn Fn() -> bool>);

fn before(tokens: &[CancelToken]) -> Result<()> {
    match tokens.iter().find_map(|token| token.stopped(Instant::now)) {
        None => Ok(()),
        Some(timed_out) => Err(Error::Cancelled { timed_out }),
    }
}

/// Calls `f`, which no token around it stops: it finishes, and only what follows can stop again.
/// For changes that have to be made as a whole, and for calls into code that must not be unwound,
/// such as that of an interpreter. A call of [`run`] in `f` is as good as any other.
pub fn shield<T>(f: impl FnOnce() -> T) -> T {
    let aside = Aside::new();
    let out = f();
    drop(aside);
    watch::look_next(); // It can have taken any time.
    out
}

/// Stops here if the computation that this code belongs to is cancelled (see [`run`]): then the
/// call does not return but unwinds the stack. Otherwise it only counts.
///
/// The library polls in its own loops. Call it in those of an [`crate::IncrementalAlgorithm`], or of
/// other code that runs inside of `run`, once per step that takes less than about 10 microseconds
/// and where unwinding does no harm: not while a lock is held or something shared is half-written.
/// While no call of `run` is under way in the whole process, a poll reads one variable. Otherwise it
/// takes a few nanoseconds, more on platforms where thread-local variables are slow.
#[inline]
pub fn poll() {
    watch::poll();
}

#[cfg(test)]
mod tests;
