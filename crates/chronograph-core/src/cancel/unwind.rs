//! How a thread looks at its tokens where the stack can be unwound.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, Instant};

use super::{CancelToken, Question};
use crate::error::{Error, Result};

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

/// When a thread looks at its tokens again.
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

/// A call of `run`.
struct Scope {
    token: CancelToken,
    question: Option<Question>,
    /// When to ask it (again).
    due: Option<Instant>,
    /// If there is a question, cancelled once the answer was no: also for the threads that help
    /// this one, which do not ask.
    halt: Option<CancelToken>,
}

/// What unwinds the stack up to the scope that has to stop.
struct Stop {
    /// Its place among those of the thread.
    depth: usize,
    timed_out: bool,
}

pub(super) fn run<T>(
    token: &CancelToken,
    question: Option<Question>,
    f: impl FnOnce() -> T,
) -> Result<T> {
    /// Leaves the scope, also with a panic.
    struct Entered;
    impl Drop for Entered {
        fn drop(&mut self) {
            SCOPES.with_borrow_mut(|scopes| scopes.open.pop());
            PACE.with(|pace| pace.restart(FIRST));
        }
    }
    let depth = SCOPES.with_borrow_mut(|scopes| {
        let halt = question.as_ref().map(|_| CancelToken::new());
        scopes.open.push(Scope {
            token: token.clone(),
            question,
            due: None,
            halt,
        });
        scopes.looked = None;
        scopes.open.len() - 1
    });
    PACE.with(|pace| pace.restart(FIRST));
    let entered = Entered;
    let out = catch_unwind(AssertUnwindSafe(f));
    drop(entered);
    out.map_err(|payload| match payload.downcast::<Stop>() {
        Ok(stop) if stop.depth == depth => Error::Cancelled {
            timed_out: stop.timed_out,
        },
        Ok(outer) => resume_unwind(outer),
        Err(panic) => resume_unwind(panic),
    })
}

#[inline]
pub(super) fn poll() {
    PACE.with(|pace| match pace.left.get() {
        0 => pace.left.set(look()),
        n => pace.left.set(n - 1),
    });
}

/// As many polls as `steps`, for a step that takes as long as so many small ones.
#[inline]
pub(crate) fn poll_by(steps: usize) {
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

/// The polls of a tight loop, which counts them in a variable of its own instead of one of the
/// thread. Loops one after the other share the count, however short they are.
#[derive(Debug)]
pub(crate) struct Ticker(Cell<u32>);

impl Ticker {
    #[inline]
    pub(crate) fn new() -> Ticker {
        PACE.with(|pace| Ticker(Cell::new(pace.left.replace(pace.stride.get()))))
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

impl Drop for Ticker {
    #[inline]
    fn drop(&mut self) {
        PACE.with(|pace| pace.left.set(pace.left.get().min(self.0.get())));
    }
}

/// The scopes of this thread, put aside until this is dropped: no token stops it meanwhile.
pub(crate) struct Aside(Scopes);

impl Aside {
    pub(crate) fn new() -> Aside {
        PACE.with(|pace| pace.restart(IDLE));
        Aside(SCOPES.take())
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        SCOPES.set(std::mem::take(&mut self.0));
        PACE.with(|pace| pace.restart(FIRST));
    }
}

/// The tokens of a thread, for the threads that help it: those of its scopes, with what `halt` is
/// there.
pub(crate) struct Inherited(Vec<(CancelToken, Option<CancelToken>)>);

/// The tokens of this thread.
pub(crate) fn inherit() -> Inherited {
    SCOPES.with_borrow(|scopes| {
        let tokens = |scope: &Scope| (scope.token.clone(), scope.halt.clone());
        Inherited(scopes.open.iter().map(tokens).collect())
    })
}

impl Inherited {
    /// Calls `f` on a thread that has no tokens yet. `None` if one stopped it: the thread that has
    /// them stops too when it looks.
    pub(crate) fn run<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        if self.0.is_empty() {
            return Some(f());
        }
        let scope = |(token, halt): &(CancelToken, Option<CancelToken>)| Scope {
            token: token.clone(),
            question: None,
            due: None,
            halt: halt.clone(),
        };
        SCOPES.with_borrow_mut(|scopes| scopes.open.extend(self.0.iter().map(scope)));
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
        ask(now);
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
            let halted = || scope.halt.as_ref()?.stopped(|| now);
            if let Some(timed_out) = scope.token.stopped(|| now).or_else(halted) {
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

/// Asks the questions that are due, without the scopes of this thread, because whoever answers
/// may use the library.
fn ask(now: Instant) {
    let mut aside = Aside::new();
    for scope in &mut aside.0.open {
        let Some((pause, go_on)) = &scope.question else {
            continue;
        };
        if scope.due.is_none_or(|at| at > now) {
            continue;
        }
        let begin = Instant::now();
        if !go_on()
            && let Some(halt) = &scope.halt
        {
            halt.cancel();
        }
        let end = Instant::now();
        // The answers may take a twentieth of the time, unless that makes them too rare.
        let rest = (20 * (end - begin)).min(pause.saturating_mul(4));
        scope.due = end.checked_add(rest.max(*pause));
    }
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
        let out = super::run(&CancelToken::new(), None, f);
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
