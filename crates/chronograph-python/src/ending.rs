//! The end of the process, while threads of the library run code of the interpreter.
//!
//! Before CPython 3.14, a thread that takes the interpreter again after its end has begun is unwound by force
//! (`pthread_exit`). The frames of Rust below that code do not allow this, and the process aborts. PyO3 avoids it where
//! it takes the interpreter itself, but not where code of Python does, after a `time.sleep` for example. So such code
//! runs in [`visit`], and the end waits until nobody is in there.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use pyo3::prelude::*;
use pyo3::types::PyDict;

/// How many threads are in [`visit`].
static INSIDE: AtomicUsize = AtomicUsize::new(0);
/// Whether the end has begun.
static ENDS: AtomicBool = AtomicBool::new(false);
/// Whether [`visit`] has turned a thread away.
static REFUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// How many calls of [`visit`] this thread is in. The thread that ends the process stays in one.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct Visit;

impl Visit {
    fn begin() -> Option<Visit> {
        let depth = DEPTH.get();
        if depth == 0 {
            INSIDE.fetch_add(1, Ordering::SeqCst);
            if ENDS.load(Ordering::SeqCst) {
                INSIDE.fetch_sub(1, Ordering::SeqCst);
                REFUSED.store(true, Ordering::SeqCst);
                return None;
            }
        }
        DEPTH.set(depth + 1);
        Some(Visit)
    }
}

impl Drop for Visit {
    fn drop(&mut self) {
        let depth = DEPTH.get() - 1;
        DEPTH.set(depth);
        if depth == 0 {
            INSIDE.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Runs code of Python on a thread that may outlive the interpreter. `None` if the process is about to end, unless
/// this thread is in the middle of such code already.
pub(crate) fn visit<T>(f: impl FnOnce(Python<'_>) -> T) -> Option<T> {
    let _visit = Visit::begin()?;
    Python::try_attach(f)
}

/// Called without the interpreter after a computation: does not return if that has failed because the process ends. As
/// with CPython 3.14 the thread, a daemon, just stays: its exception would only disturb the end.
pub(crate) fn stay() {
    while REFUSED.load(Ordering::SeqCst) && DEPTH.get() == 0 {
        std::thread::park();
    }
}

/// Waits for the threads in [`visit`] and lets nobody else in, then ends the servers. Ctrl+C ends the wait.
#[pyfunction]
fn _end(py: Python<'_>) -> PyResult<()> {
    DEPTH.set(1);
    ENDS.store(true, Ordering::SeqCst);
    while INSIDE.load(Ordering::SeqCst) > 0 {
        py.check_signals()?;
        py.detach(|| std::thread::sleep(Duration::from_millis(5)));
    }
    crate::repo::end_servers(py)
}

/// Only the thread that forks lives on in the child.
#[pyfunction]
fn _forked() {
    INSIDE.store(usize::from(DEPTH.get() > 0), Ordering::SeqCst);
}

/// Functions that are registered after the import of the library run before [`_end`].
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    py.import("atexit")?
        .call_method1("register", (wrap_pyfunction!(_end, m)?,))?;
    if let Some(at_fork) = py.import("os")?.getattr_opt("register_at_fork")? {
        let in_child = PyDict::new(py);
        in_child.set_item("after_in_child", wrap_pyfunction!(_forked, m)?)?;
        at_fork.call((), Some(&in_child))?;
    }
    Ok(())
}
