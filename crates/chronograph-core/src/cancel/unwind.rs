//! How a thread looks at its tokens where the stack can be unwound.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::{CancelToken, Question};
use crate::error::{Error, Result};

#[cfg(test)]
#[path = "watch.rs"]
mod timing;

/// The first look comes after this many polls, the following ones after more and more of them.
const FIRST: u32 = 16;
/// The most polls between two looks. More would hardly be cheaper, and the steps of a computation
/// can become a thousand times longer from one to the next.
const MOST: u32 = 1024;
/// A thread without tokens looks for some after this many polls.
const IDLE: u32 = 1 << 16;
/// Looks that are closer in time than this are followed by fewer of them.
const CLOSE: Duration = Duration::from_micros(100);
/// Looks that are farther apart than this are followed by more of them.
const FAR: Duration = Duration::from_millis(4);

/// How many scopes are open, on all threads. As long as there is none, polls end here: what
/// belongs to a thread is far more expensive to reach on some platforms (20 times on Windows with
/// GNU tools, which has no thread-local variables of its own).
static OPEN: AtomicUsize = AtomicUsize::new(0);

#[inline(always)]
fn in_use() -> bool {
    OPEN.load(Ordering::Relaxed) != 0
}

/// When a thread looks at its tokens again.
#[derive(Clone)]
struct Pace {
    /// How many polls from now.
    left: Cell<u32>,
    /// How many polls after that.
    stride: Cell<u32>,
}

impl Pace {
    fn restart(&self, polls: u32) {
        #[cfg(test)]
        let polls = fuse::pace(polls);
        self.left.set(polls);
        self.stride.set(polls);
    }
}

thread_local! {
    // (Apart from the scopes, which need a destructor: that makes the access cost more.)
    static PACE: Pace = const {
        Pace {
            left: Cell::new(0),
            stride: Cell::new(0),
        }
    };
    static SCOPES: RefCell<Scopes> = const {
        RefCell::new(Scopes {
            open: Vec::new(),
            looked: None,
        })
    };
}

#[derive(Default)]
struct Scopes {
    /// The calls of `run` that this thread is in, the outermost first.
    open: Vec<Scope>,
    /// When the thread looked at them last.
    looked: Option<Instant>,
}

/// A token that holds for a call of `run`.
struct Scope {
    token: CancelToken,
    /// If the answer to this is no, the token (which nobody else has) is cancelled: also for the
    /// threads that help this one, which do not ask.
    question: Option<Question>,
    /// When to ask it (again).
    due: Option<Instant>,
}

impl Scope {
    fn new(token: CancelToken, question: Option<Question>) -> Scope {
        Scope {
            token,
            question,
            due: None,
        }
    }
}

/// What unwinds the stack up to the scope that has to stop.
struct Stop {
    /// Its place among those of the thread.
    depth: usize,
    timed_out: bool,
}

pub(super) fn run<T>(
    tokens: &[CancelToken],
    question: Option<Question>,
    f: impl FnOnce() -> T,
) -> Result<T> {
    /// Leaves the scopes from this one on, also with a panic.
    struct Entered(usize);
    impl Drop for Entered {
        fn drop(&mut self) {
            // (What belongs to a question is dropped after the borrow: it may do anything.)
            let left = SCOPES.with_borrow_mut(|scopes| scopes.open.split_off(self.0));
            PACE.with(|pace| pace.restart(FIRST));
            OPEN.fetch_sub(1, Ordering::Relaxed);
            drop(left);
        }
    }
    OPEN.fetch_add(1, Ordering::Relaxed);
    let depth = SCOPES.with_borrow_mut(|scopes| {
        let depth = scopes.open.len();
        let asked = question.map(|question| Scope::new(CancelToken::new(), Some(question)));
        let given = tokens.iter().map(|token| Scope::new(token.clone(), None));
        scopes.open.extend(asked.into_iter().chain(given));
        scopes.looked = None;
        depth
    });
    PACE.with(|pace| pace.restart(FIRST));
    let entered = Entered(depth);
    let out = catch_unwind(AssertUnwindSafe(f));
    drop(entered);
    out.map_err(|payload| match payload.downcast::<Stop>() {
        Ok(stop) if stop.depth >= depth => Error::Cancelled {
            timed_out: stop.timed_out,
        },
        Ok(outer) => resume_unwind(outer),
        Err(panic) => resume_unwind(panic),
    })
}

#[inline(always)]
pub(super) fn poll() {
    poll_by(1);
}

/// As many polls as `steps`, for a step that takes as long as so many small ones.
#[inline(always)]
pub(crate) fn poll_by(steps: usize) {
    if in_use() {
        count(steps);
    }
}

#[inline(never)]
fn count(steps: usize) {
    PACE.with(|pace| match (pace.left.get() as usize).checked_sub(steps) {
        Some(n) => pace.left.set(n as u32),
        None => pace.left.set(look()),
    });
}

/// [`super::poll`] for steps that take longer than about 10 microseconds: it looks at the tokens
/// every time.
pub(crate) fn check() {
    poll_by(usize::MAX);
}

/// [`check`], and the program around a computation is asked for certain, not only if its question is
/// due: for the moment before something that cannot be taken back.
pub(crate) fn last_look() {
    if in_use() && !std::thread::panicking() {
        Aside::new().ask(|_| true);
        check();
    }
}

/// The next poll looks at the tokens, unless a [`Ticker`] counts it.
pub(super) fn look_next() {
    if in_use() {
        PACE.with(|pace| pace.left.set(0));
    }
}

/// Whether a token may stop this thread, so that it must not wait for long.
pub(crate) fn watched() -> bool {
    in_use() && SCOPES.with_borrow(|scopes| !scopes.open.is_empty())
}

/// The polls of a tight loop, which counts them in a variable of its own instead of one of the
/// thread. Loops one after the other share the count, however short they are.
#[derive(Debug)]
pub(crate) struct Ticker(Cell<u32>);

impl Ticker {
    #[inline]
    pub(crate) fn new() -> Ticker {
        Ticker(Cell::new(if in_use() { Ticker::take() } else { IDLE }))
    }

    #[inline(never)]
    fn take() -> u32 {
        PACE.with(|pace| pace.left.replace(pace.stride.get()))
    }

    #[inline(never)]
    fn give_back(&self) {
        PACE.with(|pace| pace.left.set(pace.left.get().min(self.0.get())));
    }

    /// The same as [`super::poll`].
    #[inline(always)]
    pub(crate) fn tick(&self) {
        match self.0.get() {
            0 => self.0.set(look()),
            n => self.0.set(n - 1),
        }
    }

    /// The same as [`poll_by`].
    #[inline(always)]
    pub(crate) fn tick_by(&self, steps: usize) {
        match (self.0.get() as usize).checked_sub(steps) {
            Some(n) => self.0.set(n as u32),
            None => self.0.set(look()),
        }
    }
}

impl Default for Ticker {
    fn default() -> Ticker {
        Ticker::new()
    }
}

impl Drop for Ticker {
    #[inline]
    fn drop(&mut self) {
        if in_use() {
            self.give_back();
        }
    }
}

/// The scopes of this thread, if there are any, put aside until this is dropped: no token stops it
/// meanwhile, and nothing counts its polls.
pub(crate) struct Aside(Option<(Scopes, Pace)>);

impl Aside {
    #[inline]
    pub(crate) fn new() -> Aside {
        Aside(if in_use() { Aside::put() } else { None })
    }

    fn put() -> Option<(Scopes, Pace)> {
        let scopes = SCOPES.take();
        if scopes.open.is_empty() {
            return None;
        }
        let before = PACE.with(|pace| {
            let before = pace.clone();
            pace.restart(IDLE);
            before
        });
        Some((scopes, before))
    }

    fn scopes(&mut self) -> impl Iterator<Item = &mut Scope> {
        self.0.iter_mut().flat_map(|(scopes, _)| &mut scopes.open)
    }

    /// Asks the questions for which `is_due` holds. Whoever answers may use the library, so the scopes
    /// are not those of the thread meanwhile.
    fn ask(&mut self, is_due: impl Fn(Option<Instant>) -> bool) {
        for scope in self.scopes() {
            let Some((pause, go_on)) = &scope.question else {
                continue;
            };
            if !is_due(scope.due) {
                continue;
            }
            let begin = Instant::now();
            if !go_on() {
                scope.token.cancel();
            }
            let end = Instant::now();
            // The answers may take a twentieth of the time, unless that makes them too rare.
            let rest = (20 * (end - begin)).min(pause.saturating_mul(4));
            scope.due = end.checked_add(rest.max(*pause));
        }
    }

    /// [`last_look`] where the stack must not be unwound, because something has to be cleaned up: an
    /// error if a scope has to stop, which it does at the next [`check`] after this is dropped.
    pub(crate) fn last_look(&mut self) -> Result<()> {
        self.ask(|_| true);
        let now = Instant::now();
        let stopped = self.scopes().find_map(|scope| scope.token.stopped(|| now));
        stopped.map_or(Ok(()), |timed_out| Err(Error::Cancelled { timed_out }))
    }
}

impl Drop for Aside {
    #[inline]
    fn drop(&mut self) {
        if let Some((scopes, before)) = self.0.take() {
            SCOPES.set(scopes);
            PACE.with(|pace| {
                pace.left.set(before.left.get());
                pace.stride.set(before.stride.get());
            });
        }
    }
}

/// Releases something large. If that is because the computation that made it has been stopped,
/// another thread does it, because it can take nearly as long as the computation did, and whoever
/// has stopped that is waiting.
pub(super) fn release<T: Send + 'static>(large: T) {
    if std::thread::panicking() {
        let thread = std::thread::Builder::new().name("chronograph-release".into());
        // (Without another thread it is released here.)
        drop(thread.spawn(move || drop(large)));
    }
}

/// The tokens of a thread, for the threads that help it.
pub(crate) struct Inherited(Vec<CancelToken>);

/// The tokens of this thread.
pub(crate) fn inherit() -> Inherited {
    SCOPES.with_borrow(|scopes| {
        let tokens = scopes.open.iter().map(|scope| scope.token.clone());
        Inherited(tokens.collect())
    })
}

impl Inherited {
    /// Calls `f` on a thread that has no tokens yet. `None` if one stopped it: the thread that has
    /// them stops too when it looks.
    pub(crate) fn run<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        if self.0.is_empty() {
            return Some(f());
        }
        let scopes = self.0.iter().map(|token| Scope::new(token.clone(), None));
        SCOPES.with_borrow_mut(|own| own.open.extend(scopes));
        PACE.with(|pace| pace.restart(FIRST));
        let out = catch_unwind(AssertUnwindSafe(f));
        SCOPES.take();
        match out {
            Ok(value) => Some(value),
            Err(payload) if payload.is::<Stop>() => None,
            Err(panic) => resume_unwind(panic),
        }
    }
}

/// Unwinds the stack if a scope of this thread has to stop. Otherwise, how many polls may pass
/// before the next look.
#[cold]
#[inline(never)]
fn look() -> u32 {
    // A destructor may compute something while the stack is unwound; it must not unwind itself.
    if std::thread::panicking() {
        return MOST;
    }
    // (When a thread ends, it loses its scopes before the last destructors run.)
    let idle = SCOPES.try_with(|scopes| scopes.borrow().open.is_empty());
    if idle.unwrap_or(true) {
        PACE.with(|pace| pace.stride.set(IDLE));
        return IDLE;
    }
    #[cfg(test)]
    if fuse::burn() {
        return 0;
    }
    let mut now = Instant::now();
    if stop_or_ask(now) {
        Aside::new().ask(|due| due.is_some_and(|at| at <= now));
        now = Instant::now();
        stop_or_ask(now);
    }
    let looked = SCOPES.with_borrow_mut(|scopes| scopes.looked.replace(now));
    PACE.with(|pace| {
        let stride = pace.stride.get().clamp(1, MOST);
        let stride = match looked.map(|last| now - last) {
            Some(t) if t > FAR => (stride / 8).max(1),
            Some(t) if t < CLOSE => (stride * 4).min(MOST),
            _ => stride,
        };
        pace.stride.set(stride);
        stride
    })
}

/// Unwinds the stack if a scope has to stop, up to the outermost of those. Otherwise, whether a
/// question is due.
fn stop_or_ask(now: Instant) -> bool {
    let stop = SCOPES.with_borrow_mut(|scopes| {
        let mut due = false;
        for (depth, scope) in scopes.open.iter_mut().enumerate() {
            if let Some(timed_out) = scope.token.stopped(|| now) {
                return Err(Stop { depth, timed_out });
            }
            if let Some((pause, _)) = &scope.question {
                match scope.due {
                    None => scope.due = now.checked_add(*pause),
                    Some(at) => due |= at <= now,
                }
            }
        }
        Ok(due)
    });
    stop.unwrap_or_else(|stop| resume_unwind(Box::new(stop)))
}

/// A way to stop a computation at a certain poll, for tests.
#[cfg(test)]
pub(super) mod fuse {
    use std::cell::Cell;

    use super::{CancelToken, IDLE, PACE, SCOPES};

    thread_local! {
        /// How many polls are left. While there is a fuse, every poll is a look.
        static LEFT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// The result of `f`, unless its poll with the number `n` (from 0) comes first and stops it.
    pub(crate) fn run_until<T>(n: usize, f: impl FnOnce() -> T) -> Option<T> {
        LEFT.set(Some(n));
        let out = super::run(&[CancelToken::new()], None, f);
        LEFT.set(None);
        out.ok()
    }

    pub(super) fn pace(polls: u32) -> u32 {
        if polls != IDLE && LEFT.get().is_some() {
            0
        } else {
            polls
        }
    }

    /// Counts a look: `false` without a fuse, and once it has cancelled the outermost scope.
    pub(super) fn burn() -> bool {
        match LEFT.get() {
            None => return false,
            Some(0) => {
                LEFT.set(None);
                SCOPES.with_borrow(|scopes| scopes.open[0].token.cancel());
                return false;
            }
            Some(n) => LEFT.set(Some(n - 1)),
        }
        PACE.with(|pace| pace.stride.set(0));
        true
    }
}
