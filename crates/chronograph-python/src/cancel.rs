//! Stopping native work from Python: Ctrl+C, timeouts and tokens (`chronograph_core::cancel`).
//!
//! Computations run through [`Compute::compute`] instead of `detach`. In the main thread, which
//! alone handles signals, they attach to the interpreter now and then to do that; what a handler
//! raises (`KeyboardInterrupt`) stops them. In every thread, the tokens of the `cancellation`
//! blocks around the call stop them. Edits and commits, which finish once they have begun, only
//! detach.
//!
//! The innermost block is in a context variable, so blocks hold for the code of an asyncio task and
//! for `asyncio.to_thread`, and not for other tasks and threads. A context is copied, for example
//! when a task starts, and can be left in another order than it was entered (generators): a block
//! that has been left stays in such a context, but it does not count any more.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chronograph_core as core;
use core::cancel::{self, CancelToken};
use pyo3::exceptions::{PyAttributeError, PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyByteArray, PyBytes, PyDict, PyIterator, PyList, PyString, PyTuple, PyType};

use crate::ending;
use crate::repo::seconds;
use crate::{arg, cannot_pickle, check_arity, to_py_err};

/// How long a computation in the main thread goes on before it looks for signals (again).
pub(crate) const PAUSE: Duration = Duration::from_millis(50);
/// The most objects converted before the next look for signals and tokens: less than a millisecond,
/// unless Python code makes them.
const OBJECTS: u32 = 1024;

/// The context variable that holds the token of the innermost block. Made for the first block.
static BLOCK: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

thread_local! {
    /// The exception that a signal handler, or other code of Python, has raised during the computation of
    /// this thread.
    static RAISED: RefCell<Option<PyErr>> = const { RefCell::new(None) };
    /// Whether this is the main thread of the process with this ID (after a fork, it is the one
    /// that forked).
    static MAIN: Cell<Option<(u32, bool)>> = const { Cell::new(None) };
}

pub(crate) fn handles_signals(py: Python<'_>) -> PyResult<bool> {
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

/// What a token stands for, and with it a block.
struct Link {
    own: CancelToken,
    /// What the token stands for that the block was given.
    given: Option<Given>,
    /// The block around it.
    outer: Option<Arc<Link>>,
    /// Once the block has been left, what the token stands for: what had stopped the block, or else
    /// `own`, whose time does not count any more.
    left: OnceLock<CancelToken>,
}

enum Given {
    /// A block, or a token of its own.
    Link(Arc<Link>),
    /// A block that had been left by then: nothing around it counts any more, and it is not kept.
    Token(CancelToken),
}

impl Given {
    fn new(link: &Arc<Link>) -> Given {
        match link.left.get() {
            Some(token) => Given::Token(token.clone()),
            None => Given::Link(link.clone()),
        }
    }
}

impl Link {
    fn new(own: CancelToken, given: Option<Given>, outer: Option<Arc<Link>>) -> Arc<Link> {
        Arc::new(Link {
            own,
            given,
            outer,
            left: OnceLock::new(),
        })
    }

    /// The tokens that stop a call under this one, the outermost first. Every block counts once: the
    /// one that a block was given a token of can be around it, too, and so on.
    fn tokens(&self) -> Vec<CancelToken> {
        enum Next<'a> {
            /// What this stands for, as the token of a block.
            Given(&'a Link),
            /// A block around another one, which does not count once it has been left.
            Around(&'a Link),
            Token(&'a CancelToken),
        }
        let (mut tokens, mut seen) = (Vec::new(), HashSet::new());
        let mut next = vec![Next::Given(self)];
        while let Some(link) = next.pop() {
            let (link, left) = match link {
                Next::Token(token) => {
                    tokens.push(token.clone());
                    continue;
                }
                Next::Given(link) => (link, link.left.get()),
                Next::Around(link) => (link, None),
            };
            if let Some(token) = left {
                tokens.push(token.clone());
                continue;
            }
            if !seen.insert(std::ptr::from_ref(link)) {
                continue;
            }
            // (What comes first is pushed last.)
            if link.left.get().is_none() {
                next.push(Next::Token(&link.own));
                next.extend(link.given.as_ref().map(|given| match given {
                    Given::Link(link) => Next::Given(link),
                    Given::Token(token) => Next::Token(token),
                }));
            }
            next.extend(link.outer.as_deref().map(Next::Around));
        }
        tokens
    }

    /// The first one of the tokens that is cancelled.
    fn stopped(&self) -> Option<CancelToken> {
        self.tokens().into_iter().find(CancelToken::is_cancelled)
    }

    /// Ends the block.
    fn leave(&self) {
        let token = self.stopped().unwrap_or_else(|| {
            self.own.clear_deadline();
            self.own.clone()
        });
        let _ = self.left.set(token);
    }
}

impl Link {
    /// Takes away what keeps other blocks.
    fn others(&mut self) -> impl Iterator<Item = Arc<Link>> + use<> {
        let given = self.given.take().and_then(|given| match given {
            Given::Link(link) => Some(link),
            Given::Token(_) => None,
        });
        self.outer.take().into_iter().chain(given)
    }
}

impl Drop for Link {
    /// Lets go of the blocks behind it one at a time, however many there are.
    fn drop(&mut self) {
        let mut next: Vec<_> = self.others().collect();
        while let Some(link) = next.pop() {
            if let Some(mut link) = Arc::into_inner(link) {
                next.extend(link.others());
            }
        }
    }
}

/// The innermost block around the running code that has not been left.
fn block(py: Python<'_>) -> PyResult<Option<Arc<Link>>> {
    let mut next = innermost(py)?;
    while let Some(link) = &next
        && link.left.get().is_some()
    {
        next = link.outer.clone();
    }
    Ok(next)
}

/// The block in the context variable.
fn innermost(py: Python<'_>) -> PyResult<Option<Arc<Link>>> {
    let Some(variable) = BLOCK.get(py) else {
        return Ok(None);
    };
    let token = variable.bind(py).call_method0("get")?;
    if token.is_none() {
        return Ok(None);
    }
    Ok(Some(
        token.cast::<PyCancellationToken>()?.get().link.clone(),
    ))
}

/// Handles signals, and stops if a token of the blocks around the running code is cancelled.
pub(crate) fn check(py: Python<'_>) -> PyResult<()> {
    py.check_signals()?;
    match block(py)?.and_then(|block| block.stopped()) {
        None => Ok(()),
        Some(token) => Err(stopped_by(&token)),
    }
}

/// The exception for a cancelled token.
fn stopped_by(token: &CancelToken) -> PyErr {
    to_py_err(core::Error::Cancelled {
        timed_out: token.is_timed_out(),
    })
}

/// Lets the interpreter handle signals; whether the computation may go on.
fn ask() -> bool {
    if RAISED.with_borrow(Option::is_some) {
        return false;
    }
    Python::attach(|py| match py.check_signals() {
        Ok(()) => true,
        Err(e) => {
            RAISED.set(Some(e));
            false
        }
    })
}

/// Raises, in place of the result of the computation that this thread is in the middle of, what code of the
/// standard library has raised there: in the main thread the exception of a signal handler, in others one that
/// another thread has sent. Whether the computation ends by itself; otherwise it needs an error to end with.
pub(crate) fn raise_in_the_end(py: Python<'_>, e: PyErr) -> bool {
    RAISED.with_borrow_mut(|raised| {
        raised.get_or_insert(e);
    });
    handles_signals(py).unwrap_or(false)
}

/// Takes what [`raise_in_the_end`] has kept on a thread that no computation waits on.
pub(crate) fn raised() -> Option<PyErr> {
    RAISED.take()
}

/// What stopped a computation: an exception of a signal handler, or else a token.
fn reason(e: core::Error) -> PyErr {
    RAISED.take().unwrap_or_else(|| to_py_err(e))
}

/// Why a computation that calls code of the program failed.
pub(crate) enum Failure {
    Core(core::Error),
    /// The exception of that code.
    Python(PyErr),
}

impl From<core::Error> for Failure {
    fn from(e: core::Error) -> Self {
        Failure::Core(e)
    }
}

impl From<Failure> for PyErr {
    fn from(failure: Failure) -> PyErr {
        match failure {
            Failure::Core(e) => to_py_err(e),
            Failure::Python(e) => e,
        }
    }
}

/// Runs code of the program in the middle of a computation. That code must not be unwound, and
/// neither must the conversion or the release of what it returns, which can run more of it: a call
/// into the library there ends with an exception.
pub(crate) fn program<T>(f: impl FnOnce(Python<'_>) -> PyResult<T>) -> Result<T, Failure> {
    cancel::shield(|| Python::attach(f)).map_err(Failure::Python)
}

pub(crate) trait Compute {
    /// Runs the computation `f` with the interpreter detached, until it is done or has to stop: then
    /// the exception says why.
    fn compute<T: Send>(self, f: impl FnOnce() -> T + Send) -> PyResult<T>;

    /// [`Compute::compute`] for a lookup that finds `count` items. Few of them are read in less time than
    /// it takes to ask whether to stop, so they are just read.
    fn look_up<T: Send>(self, count: usize, f: impl FnOnce() -> T + Send) -> PyResult<T>;

    /// [`Compute::compute`] for a computation that needs the interpreter because it often calls Python
    /// code (see [`program`]).
    fn compute_attached<T>(self, f: impl FnOnce() -> T) -> PyResult<T>;
}

impl Compute for Python<'_> {
    fn compute<T: Send>(self, f: impl FnOnce() -> T + Send) -> PyResult<T> {
        let tokens = block(self)?.map_or_else(Vec::new, |block| block.tokens());
        let main = handles_signals(self)?;
        let done = self.detach(|| {
            let done = if tokens.is_empty() && !main {
                Ok(f())
            } else {
                cancel::run_while(&tokens, PAUSE, move || !main || ask(), f)
            };
            ending::stay();
            done
        });
        // Also just before the end, or in a thread that nothing stops (see [`raise_in_the_end`]).
        match RAISED.take() {
            Some(e) => Err(e),
            None => done.map_err(reason),
        }
    }

    fn look_up<T: Send>(self, count: usize, f: impl FnOnce() -> T + Send) -> PyResult<T> {
        if count > 10_000 {
            self.compute(f)
        } else {
            Ok(f())
        }
    }

    fn compute_attached<T>(self, f: impl FnOnce() -> T) -> PyResult<T> {
        let tokens = block(self)?.map_or_else(Vec::new, |block| block.tokens());
        let main = handles_signals(self)?;
        cancel::run_while(&tokens, PAUSE, move || !main || ask(), f).map_err(reason)
    }
}

/// A list of `items`, with a [`check`] now and then.
pub(crate) fn list<'py, T: IntoPyObject<'py>>(
    py: Python<'py>,
    items: impl IntoIterator<Item = T, IntoIter: ExactSizeIterator>,
) -> PyResult<Bound<'py, PyList>> {
    let objects = Objects::default();
    PyList::new(py, items.into_iter().map(|item| Checked(item, &objects)))
}

/// A dict of `items`, with a [`check`] now and then.
pub(crate) fn dict<'py, K: IntoPyObject<'py>, V: IntoPyObject<'py>>(
    py: Python<'py>,
    items: impl IntoIterator<Item = (K, V)>,
) -> PyResult<Bound<'py, PyDict>> {
    let (dict, objects) = (PyDict::new(py), Objects::default());
    for (key, value) in items {
        objects.next(py)?;
        dict.set_item(key, value)?;
    }
    Ok(dict)
}

/// An item that counts when it is converted.
struct Checked<'a, T>(T, &'a Objects);

impl<'py, T: IntoPyObject<'py>> IntoPyObject<'py> for Checked<'_, T> {
    type Target = T::Target;
    type Output = T::Output;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<T::Output> {
        self.1.next(py)?;
        self.0.into_pyobject(py).map_err(Into::into)
    }
}

/// The items of an iterable that an importer written in Python reads, as long as nothing stops it.
#[pyfunction]
pub(crate) fn _watched(py: Python<'_>, items: &Bound<'_, PyAny>) -> PyResult<Watched> {
    check(py)?;
    Ok(Watched {
        items: items.try_iter()?.unbind(),
        objects: Mutex::default(),
    })
}

/// See [`_watched`].
#[pyclass(module = "chronograph._native", frozen)]
pub(crate) struct Watched {
    items: Py<PyIterator>,
    objects: Mutex<Objects>,
}

#[pymethods]
impl Watched {
    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let objects = self.objects.lock().unwrap_or_else(|e| e.into_inner());
        objects.ahead(py)?;
        drop(objects);
        self.items.bind(py).clone().next().transpose()
    }
}

/// Exclude objects whose iteration would silently give characters, bytes, keys or unordered values.
/// The caller still checks the operation it needs (iteration or indexing).
#[pyfunction]
pub(crate) fn _sequence_allowed(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    static EXCLUDED: PyOnceLock<Py<PyTuple>> = PyOnceLock::new();
    let py = obj.py();
    let excluded = EXCLUDED.get_or_try_init(py, || {
        let abc = py.import("collections.abc")?;
        let types = [
            py.get_type::<PyString>().into_any(),
            py.get_type::<PyBytes>().into_any(),
            py.get_type::<PyByteArray>().into_any(),
            abc.getattr("Mapping")?,
            abc.getattr("Set")?,
        ];
        Ok::<_, PyErr>(PyTuple::new(py, types)?.unbind())
    })?;
    Ok(!obj.is_instance(excluded.bind(py))?)
}

pub(crate) fn sequence<'py>(
    obj: &Bound<'py, PyAny>,
    what: &str,
) -> PyResult<impl Iterator<Item = PyResult<Bound<'py, PyAny>>> + use<'py>> {
    if obj.is_none() || !_sequence_allowed(obj)? {
        return Err(PyTypeError::new_err(format!(
            "{what}, not {}",
            crate::type_name(obj)
        )));
    }
    items(obj)
}

/// The items of an iterable, as long as nothing stops the call (see [`Objects::read`]).
pub(crate) fn items<'py>(
    obj: &Bound<'py, PyAny>,
) -> PyResult<impl Iterator<Item = PyResult<Bound<'py, PyAny>>> + use<'py>> {
    let (py, objects) = (obj.py(), Objects::default());
    let mut items = obj.try_iter()?;
    Ok(std::iter::from_fn(move || {
        match objects.read(py, &mut items) {
            Ok(item) => item,
            Err(stopped) => Some(Err(stopped)),
        }
    }))
}

/// The entries of a mapping as `(key, value)`, one at a time. Convert each before asking for the next
/// one: a mapping can make its values when they are asked for, all of them in one object. They are what
/// its method ``items`` gives, whose exceptions come through. Only a `dict` counts as it is stored now,
/// whatever the conversions change, unless its class overrides the method. None for an object without it.
pub(crate) fn entries<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Option<Entries<'py>>> {
    let items = match obj.cast::<PyDict>() {
        Ok(dict) if !overrides_items(dict)? => dict.items().into_any(),
        _ => match obj.getattr("items") {
            Ok(items) => items.call0()?,
            // Its class can also have a property of this name, which fails.
            Err(e)
                if e.is_instance_of::<PyAttributeError>(obj.py())
                    && !obj.get_type().hasattr("items")? =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        },
    };
    Ok(Some(Entries(items.try_iter()?)))
}

/// Whether the class of a `dict` has a method ``items`` of its own. An attribute of the object with this name,
/// which can be one of its keys, is none.
fn overrides_items(dict: &Bound<'_, PyDict>) -> PyResult<bool> {
    if dict.is_exact_instance_of::<PyDict>() {
        return Ok(false);
    }
    let method = |class: Bound<'_, PyType>| Ok::<_, PyErr>(class.getattr("items")?.unbind());
    Ok(!method(dict.get_type())?.is(&method(dict.py().get_type::<PyDict>())?))
}

/// See [`entries`].
pub(crate) struct Entries<'py>(Bound<'py, PyIterator>);

impl<'py> Iterator for Entries<'py> {
    type Item = PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.0.next()?;
        Some(item.and_then(|item| {
            if let Ok(pair) = item.cast::<PyTuple>()
                && pair.len() == 2
            {
                return Ok((pair.get_item(0)?, pair.get_item(1)?));
            }
            check_arity(
                &item,
                2,
                "the items of a mapping must be (key, value) pairs",
            )?;
            Ok((item.get_item(0)?, item.get_item(1)?))
        }))
    }
}

/// Counts the objects of a loop that converts them, for a [`check`] now and then. The program can
/// make them one by one, which takes any time, so the number between two checks follows from that.
pub(crate) struct Objects {
    /// Until the next check.
    left: Cell<u32>,
    /// Between two checks.
    stride: Cell<u32>,
    checked: Cell<Option<Instant>>,
    /// Whether the tokens count, or signals alone.
    tokens: bool,
    /// The tokens around the loop, once it reads from the program.
    around: OnceCell<Vec<CancelToken>>,
}

impl Default for Objects {
    /// Most collections are small and need no check.
    fn default() -> Objects {
        Objects {
            left: Cell::new(16),
            stride: Cell::new(16),
            checked: Cell::new(None),
            tokens: true,
            around: OnceCell::new(),
        }
    }
}

impl Objects {
    /// For the arguments of an edit. A block whose time is up does not refuse edits, but Ctrl+C ends
    /// an iterator that has no end.
    pub(crate) fn of_edit() -> Objects {
        Objects {
            tokens: false,
            ..Objects::default()
        }
    }

    #[inline]
    pub(crate) fn next(&self, py: Python<'_>) -> PyResult<()> {
        match self.left.get() {
            0 => self.check(py),
            n => {
                self.left.set(n - 1);
                Ok(())
            }
        }
    }

    /// The next item of an iterator that the program can have made. It gives no item twice, and making
    /// one can take any time, so none is asked for once a token is cancelled.
    pub(crate) fn read<I: Iterator>(
        &self,
        py: Python<'_>,
        items: &mut I,
    ) -> PyResult<Option<I::Item>> {
        self.ahead(py)?;
        Ok(items.next())
    }

    /// [`Objects::next`] before an item is asked for (see [`Objects::read`]).
    fn ahead(&self, py: Python<'_>) -> PyResult<()> {
        self.next(py)?;
        if !self.tokens {
            return Ok(());
        }
        let tokens = match self.around.get() {
            Some(tokens) => tokens,
            None => {
                let tokens = block(py)?.map_or_else(Vec::new, |block| block.tokens());
                self.around.get_or_init(|| tokens)
            }
        };
        let cancelled = tokens.iter().find(|token| token.is_cancelled());
        cancelled.map_or(Ok(()), |token| Err(stopped_by(token)))
    }

    #[cold]
    #[inline(never)]
    fn check(&self, py: Python<'_>) -> PyResult<()> {
        let now = Instant::now();
        let stride = match self.checked.replace(Some(now)).map(|last| now - last) {
            Some(t) if t > PAUSE / 10 => (self.stride.get() / 8).max(1),
            Some(t) if t < PAUSE / 100 => (self.stride.get() * 4).min(OBJECTS),
            _ => self.stride.get(),
        };
        self.stride.set(stride);
        self.left.set(stride);
        if self.tokens {
            check(py)
        } else {
            py.check_signals()
        }
    }
}

/// A token that lasts `timeout` seconds, if that is given.
fn token(timeout: Option<f64>) -> PyResult<CancelToken> {
    let timeout = timeout.map(|t| seconds("timeout", t, false)).transpose()?;
    Ok(timeout.map_or_else(CancelToken::new, CancelToken::with_timeout))
}

/// A switch that stops native calls, by hand or when its time is up. ``with cancellation(token):``
/// makes it hold for the calls in the block, in any number of blocks and threads, and
/// ``cancel()`` stops them, from any thread. With ``timeout`` (seconds, from now on) it is
/// cancelled by itself. It cannot be reset: calls under a cancelled token fail at once.
#[pyclass(name = "CancellationToken", module = "chronograph", frozen, weakref)]
pub(crate) struct PyCancellationToken {
    link: Arc<Link>,
}

#[pymethods]
impl PyCancellationToken {
    #[new]
    #[pyo3(signature = (timeout = None))]
    fn new(#[pyo3(from_py_with = arg::timeout)] timeout: Option<f64>) -> PyResult<Self> {
        let link = Link::new(token(timeout)?, None, None);
        Ok(PyCancellationToken { link })
    }

    /// Stops the native calls that run under this token, and all that will. Returns at once; the
    /// calls raise ComputationCancelledError when they have stopped.
    fn cancel(&self) {
        self.link.own.cancel();
    }

    /// Whether the token is cancelled, by hand or because its time is up. The token of a block also
    /// is while one of those around the block is. The time of a block ends with it: afterwards, only
    /// ``cancel()`` cancels its token.
    #[getter]
    fn cancelled(&self) -> bool {
        self.link.stopped().is_some()
    }

    /// Whether the token is cancelled because its time is up.
    #[getter]
    fn timed_out(&self) -> bool {
        self.link
            .stopped()
            .is_some_and(|token| token.is_timed_out())
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __repr__(&self) -> &'static str {
        match self.link.stopped().map(|token| token.is_timed_out()) {
            None => "<CancellationToken: open>",
            Some(true) => "<CancellationToken: timed out>",
            Some(false) => "<CancellationToken: cancelled>",
        }
    }
}

/// A block whose native calls can be stopped: when ``timeout`` seconds have passed since it was
/// entered, when ``token`` is cancelled, or when the token that ``with`` returns is, which is one
/// for this block alone::
///
///     with chronograph.cancellation(timeout=2.0):
///         scores = chronograph.algorithms.betweenness_centrality(snapshot)
///
/// The call that is stopped raises ComputationTimeoutError (also a TimeoutError) or
/// ComputationCancelledError. It gives no partial result, and all graphs, snapshots and indexes are
/// as before it. Later calls in the block fail at once, unless they take no time anyway. Edits and
/// commits are not stopped, and neither is Python code.
///
/// The block holds for the code that runs in it: for the functions it calls, in the asyncio task it
/// is in (and tasks started there, until the block has been left), and with
/// ``asyncio.to_thread``. Other threads need a block of their own, with the same token. Blocks
/// nest: a call stops for each of those around it.
#[pyclass(name = "cancellation", module = "chronograph", frozen)]
pub(crate) struct PyCancellation {
    token: Option<Py<PyCancellationToken>>,
    timeout: Option<f64>,
    /// While the block runs.
    link: Mutex<Option<Arc<Link>>>,
}

impl PyCancellation {
    fn link(&self) -> MutexGuard<'_, Option<Arc<Link>>> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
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
            link: Mutex::new(None),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __enter__(&self, py: Python<'_>) -> PyResult<Py<PyCancellationToken>> {
        let variable = BLOCK.get_or_try_init(py, || {
            let class = py.import("contextvars")?.getattr("ContextVar")?;
            let default = dict(py, [("default", py.None())])?;
            let variable = class.call(("chronograph.cancellation",), Some(&default))?;
            Ok::<_, PyErr>(variable.unbind())
        })?;
        let given = self.token.as_ref();
        let given = given.map(|token| Given::new(&token.get().link));
        let link = Link::new(token(self.timeout)?, given, block(py)?);
        {
            let mut entered = self.link();
            if entered.is_some() {
                return Err(PyRuntimeError::new_err(
                    "this cancellation block is entered already",
                ));
            }
            *entered = Some(link.clone());
        }
        let token = Py::new(py, PyCancellationToken { link })?;
        variable.bind(py).call_method1("set", (&token,))?;
        Ok(token)
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let _ = (exc_type, exc_value, traceback);
        let link = self.link().take();
        let Some(link) = link else { return Ok(()) };
        link.leave();
        if let Some(variable) = BLOCK.get(py)
            && innermost(py)?.is_some_and(|innermost| Arc::ptr_eq(&innermost, &link))
        {
            let outer = link.outer.clone();
            let outer = outer.map(|link| Py::new(py, PyCancellationToken { link }));
            variable
                .bind(py)
                .call_method1("set", (outer.transpose()?,))?;
        }
        Ok(())
    }
}
