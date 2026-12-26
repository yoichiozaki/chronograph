//! Stopping native work from Python: Ctrl+C, timeouts and tokens (`chronograph_core::cancel`).
//!
//! Computations run through [`Compute::compute`] instead of `detach`. In the main thread, which
//! alone handles signals, they attach to the interpreter now and then to do that; what a handler
//! raises (`KeyboardInterrupt`) stops them. In every thread, the tokens of the `cancellation`
//! blocks around the call stop them. Edits and commits, which finish once they have begun, only
//! detach.
//!
//! The blocks are in a context variable, so they hold for the code of an asyncio task and for
//! `asyncio.to_thread`, and not for other tasks and threads.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::Duration;

use chronograph_core as core;
use core::cancel::{self, CancelToken};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList};

use crate::{arg, exc, to_py_err};

/// How long a computation in the main thread goes on before it looks for signals (again).
const PAUSE: Duration = Duration::from_millis(50);
/// Objects converted before the next look for signals and tokens: well below a millisecond.
const OBJECTS: usize = 1024;

/// The context variable that holds the token of the innermost block. Made for the first block.
static BLOCK: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

thread_local! {
    /// The exception that a signal handler has raised during the computation of this thread.
    static RAISED: RefCell<Option<PyErr>> = const { RefCell::new(None) };
    /// Whether this is the main thread of the process with this ID (a fork makes another thread
    /// the main one).
    static MAIN: Cell<Option<(u32, bool)>> = const { Cell::new(None) };
}

fn handles_signals(py: Python<'_>) -> PyResult<bool> {
    let process = std::process::id();
    if let Some((known, main)) = MAIN.get()
        && known == process
    {
        return Ok(main);
    }
    let threading = py.import("threading")?;
    let main = threading.call_method0("main_thread")?.getattr("ident")?;
    let main = main.eq(threading.call_method0("get_ident")?)?;
    MAIN.set(Some((process, main)));
    Ok(main)
}

/// The token of the innermost block around the running code.
fn block(py: Python<'_>) -> PyResult<Option<Py<PyCancellationToken>>> {
    match BLOCK.get(py) {
        None => Ok(None),
        Some(block) => {
            let token = block.bind(py).call_method0("get")?;
            Ok(token.extract::<Option<Py<PyCancellationToken>>>()?)
        }
    }
}

/// Handles signals, and stops if a token of the blocks around the running code is cancelled.
pub(crate) fn check(py: Python<'_>) -> PyResult<()> {
    py.check_signals()?;
    match block(py)? {
        Some(token) => token.get().check(),
        None => Ok(()),
    }
}

/// Calls `f` under the tokens, the first one outermost, and with a question if `main`.
fn under<T>(tokens: &[CancelToken], main: bool, f: impl FnOnce() -> T) -> core::Result<T> {
    fn go(tokens: &[CancelToken], f: &mut dyn FnMut()) -> core::Result<()> {
        match tokens {
            [] => f(),
            [token, inner @ ..] => return cancel::run(token, || go(inner, f))?,
        }
        Ok(())
    }
    let (mut f, mut out) = (Some(f), None);
    let mut call = || out = f.take().map(|f| f());
    if main {
        cancel::run_while(&CancelToken::new(), PAUSE, ask, || go(tokens, &mut call))??;
    } else {
        go(tokens, &mut call)?;
    }
    Ok(out.expect("the closure was called"))
}

/// Lets the interpreter handle signals; whether the computation may go on.
fn ask() -> bool {
    Python::attach(|py| match py.check_signals() {
        Ok(()) => true,
        Err(e) => {
            RAISED.set(Some(e));
            false
        }
    })
}

pub(crate) trait Compute {
    /// Runs the computation `f` with the interpreter detached, until it is done or has to stop: then
    /// the exception says why.
    fn compute<T: Send>(self, f: impl FnOnce() -> T + Send) -> PyResult<T>;

    /// [`Compute::compute`] for a computation that needs the interpreter because it calls Python
    /// code. Such calls belong into [`cancel::shield`]: the library looks at the tokens itself when
    /// Python code calls it, and what stops it there is an exception.
    fn compute_attached<T>(self, f: impl FnOnce() -> T) -> PyResult<T>;
}

impl Compute for Python<'_> {
    fn compute<T: Send>(self, f: impl FnOnce() -> T + Send) -> PyResult<T> {
        let (block, main) = (block(self)?, handles_signals(self)?);
        let tokens = block.as_ref().map_or(&[][..], |token| &token.get().tokens);
        if tokens.is_empty() && !main {
            return Ok(self.detach(f));
        }
        self.detach(|| under(tokens, main, f)).map_err(stopped)
    }

    fn compute_attached<T>(self, f: impl FnOnce() -> T) -> PyResult<T> {
        let (block, main) = (block(self)?, handles_signals(self)?);
        let tokens = block.as_ref().map_or(&[][..], |token| &token.get().tokens);
        under(tokens, main, f).map_err(stopped)
    }
}

/// What stopped a computation: an exception of a signal handler, or else a token.
fn stopped(e: core::Error) -> PyErr {
    RAISED.take().unwrap_or_else(|| to_py_err(e))
}

/// A list of `items`, with a [`check`] now and then.
pub(crate) fn list<'py, T: IntoPyObject<'py>>(
    py: Python<'py>,
    items: impl IntoIterator<Item = T, IntoIter: ExactSizeIterator>,
) -> PyResult<Bound<'py, PyList>> {
    let item = |(i, item)| Checked(item, i % OBJECTS == OBJECTS - 1);
    PyList::new(py, items.into_iter().enumerate().map(item))
}

/// A dict of `items`, with a [`check`] now and then.
pub(crate) fn dict<'py, K: IntoPyObject<'py>, V: IntoPyObject<'py>>(
    py: Python<'py>,
    items: impl IntoIterator<Item = (K, V)>,
) -> PyResult<Bound<'py, PyDict>> {
    let (dict, mut objects) = (PyDict::new(py), Objects::default());
    for (key, value) in items {
        objects.next(py)?;
        dict.set_item(key, value)?;
    }
    Ok(dict)
}

/// An item, and whether to look for signals and tokens before it is converted.
struct Checked<T>(T, bool);

impl<'py, T: IntoPyObject<'py>> IntoPyObject<'py> for Checked<T> {
    type Target = T::Target;
    type Output = T::Output;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<T::Output> {
        if self.1 {
            check(py)?;
        }
        self.0.into_pyobject(py).map_err(Into::into)
    }
}

/// Counts the objects of a loop that converts them, for a [`check`] now and then.
#[derive(Default)]
pub(crate) struct Objects(usize);

impl Objects {
    #[inline]
    pub(crate) fn next(&mut self, py: Python<'_>) -> PyResult<()> {
        self.0 += 1;
        if self.0.is_multiple_of(OBJECTS) {
            check(py)?;
        }
        Ok(())
    }
}

/// A token that lasts `timeout` seconds, if that is given.
fn token(timeout: Option<f64>) -> PyResult<CancelToken> {
    let Some(seconds) = timeout else {
        return Ok(CancelToken::new());
    };
    if seconds.is_nan() || seconds < 0.0 {
        return Err(exc::InvalidValueError::new_err((format!(
            "timeout must be a number of seconds >= 0, not {seconds}"
        ),)));
    }
    // (What no duration can hold never comes to an end.)
    Ok(Duration::try_from_secs_f64(seconds)
        .map_or_else(|_| CancelToken::new(), CancelToken::with_timeout))
}

/// Stops native work, by hand or when its time is up. ``with cancellation(token):`` makes it hold
/// for the calls in the block, and ``cancel()`` stops them, from any thread; the same token can be
/// used in any number of threads and blocks. With ``timeout`` (seconds, from now on) it is
/// cancelled by itself. It cannot be reset: calls that start under a cancelled token fail at once.
#[pyclass(name = "CancellationToken", module = "chronograph", frozen, weakref)]
pub(crate) struct PyCancellationToken {
    /// Those whose cancellation is one of this token, and at the end its own.
    tokens: Vec<CancelToken>,
}

impl PyCancellationToken {
    fn own(&self) -> &CancelToken {
        self.tokens.last().expect("a token has one of its own")
    }

    /// The token that says what this one is: its own, unless another one was cancelled before.
    fn fired(&self) -> Option<&CancelToken> {
        self.tokens.iter().rev().find(|token| token.is_cancelled())
    }

    fn check(&self) -> PyResult<()> {
        match self.fired() {
            None => Ok(()),
            Some(token) => Err(to_py_err(core::Error::Cancelled {
                timed_out: token.is_timed_out(),
            })),
        }
    }
}

#[pymethods]
impl PyCancellationToken {
    #[new]
    #[pyo3(signature = (timeout = None))]
    fn new(#[pyo3(from_py_with = arg::timeout)] timeout: Option<f64>) -> PyResult<Self> {
        Ok(PyCancellationToken {
            tokens: vec![token(timeout)?],
        })
    }

    /// Stops the native calls that run under this token, and all that will. Returns at once; the
    /// calls raise ComputationCancelledError when they have stopped.
    fn cancel(&self) {
        self.own().cancel();
    }

    /// Whether the token is cancelled, by hand or because its time is up.
    #[getter]
    fn cancelled(&self) -> bool {
        self.fired().is_some()
    }

    /// Whether the token is cancelled because its time is up.
    #[getter]
    fn timed_out(&self) -> bool {
        self.fired().is_some_and(CancelToken::is_timed_out)
    }

    fn __repr__(&self) -> String {
        let state = match (self.cancelled(), self.timed_out()) {
            (false, _) => "open",
            (_, true) => "timed out",
            (_, false) => "cancelled",
        };
        format!("CancellationToken({state})")
    }
}

/// A block whose native calls can be stopped: when ``timeout`` seconds have passed since the block
/// was entered, when ``token`` is cancelled, or when the token that ``with`` returns is, which is one
/// for this block alone::
///
///     with chronograph.cancellation(timeout=2.0):
///         scores = chronograph.algorithms.betweenness_centrality(snapshot)
///
/// The call that is stopped raises ComputationTimeoutError (also a TimeoutError) or
/// ComputationCancelledError, and gives no partial result; all graphs, snapshots and indexes are as
/// before it. Later calls in the block fail at once. Edits and commits are not stopped, and neither
/// is Python code.
///
/// The block holds for the code that runs in it, with the functions it calls, the asyncio task it
/// is in and ``asyncio.to_thread``. Other threads need a block of their own, with the same token.
/// Blocks nest: a call stops for each of those around it.
#[pyclass(name = "cancellation", module = "chronograph", frozen)]
pub(crate) struct PyCancellation {
    token: Option<Py<PyCancellationToken>>,
    timeout: Option<f64>,
    /// What gives the context variable the value from before the block, while the block runs.
    entered: Mutex<Option<Py<PyAny>>>,
}

impl PyCancellation {
    fn entered(&self) -> std::sync::MutexGuard<'_, Option<Py<PyAny>>> {
        self.entered.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[pymethods]
impl PyCancellation {
    #[new]
    #[pyo3(signature = (token = None, *, timeout = None))]
    fn new(
        token: Option<Py<PyCancellationToken>>,
        #[pyo3(from_py_with = arg::timeout)] timeout: Option<f64>,
    ) -> PyResult<Self> {
        self::token(timeout)?;
        Ok(PyCancellation {
            token,
            timeout,
            entered: Mutex::new(None),
        })
    }

    fn __enter__(&self, py: Python<'_>) -> PyResult<Py<PyCancellationToken>> {
        let variable = BLOCK.get_or_try_init(py, || {
            let none = PyDict::new(py);
            none.set_item("default", py.None())?;
            let class = py.import("contextvars")?.getattr("ContextVar")?;
            let variable = class.call(("chronograph.cancellation",), Some(&none))?;
            Ok::<_, PyErr>(variable.unbind())
        })?;
        let mut tokens = Vec::new();
        for token in [block(py)?.as_ref(), self.token.as_ref()]
            .into_iter()
            .flatten()
        {
            tokens.extend_from_slice(&token.get().tokens);
        }
        tokens.push(token(self.timeout)?);
        let token = Py::new(py, PyCancellationToken { tokens })?;
        if self.entered().is_some() {
            return Err(PyRuntimeError::new_err(
                "this cancellation block is entered already",
            ));
        }
        let before = variable.bind(py).call_method1("set", (&token,))?.unbind();
        *self.entered() = Some(before);
        Ok(token)
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let _ = (exc_type, exc_value, traceback);
        let before = self.entered().take();
        if let (Some(before), Some(variable)) = (before, BLOCK.get(py)) {
            variable.bind(py).call_method1("reset", (before,))?;
        }
        Ok(false)
    }
}
