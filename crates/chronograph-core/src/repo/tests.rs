use std::cell::{Cell, RefCell};
use std::io;

use super::*;
use crate::graph::{Graph, Snapshot};

/// File-system steps of repository operations on this thread, recorded while traced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Created(PathBuf),
    Renamed(PathBuf),
    Removed(PathBuf),
    Synced(PathBuf),
}

thread_local! {
    static EVENTS: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
    static FAIL_SYNC: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static UNDELETABLE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    pub(super) static FORCED_TEMP: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    static ON_STEP: RefCell<Option<Hook>> = const { RefCell::new(None) };
    /// How often the packs were listed.
    pub(super) static LISTS: Cell<usize> = const { Cell::new(0) };
    /// From how many commits on a pack is written, in the place of [`PACKED_AT_ONCE`].
    ///
    /// [`PACKED_AT_ONCE`]: super::objects::PACKED_AT_ONCE
    pub(super) static PACKED_FROM: Cell<Option<usize>> = const { Cell::new(None) };
    /// Whether a panic stands for the end of the process, which leaves everything as it is.
    pub(super) static KILLED: Cell<bool> = const { Cell::new(false) };
    pub(super) static LOOKS: Cell<bool> = const { Cell::new(false) };
}

type Hook = Box<dyn FnMut(&str)>;

/// Runs what a test interleaves with the operation of this thread at step `at`.
pub(super) fn step(at: &str) {
    // Taken out meanwhile: the operations it performs are not interleaved themselves.
    if let Some(mut hook) = ON_STEP.with(|h| h.borrow_mut().take()) {
        hook(at);
        ON_STEP.with(|h| *h.borrow_mut() = Some(hook));
    }
}

/// A step of a look at refs ([`Repository::look_up`]). Every operation takes many of them, so
/// only the test of these looks gets to see them.
pub(super) fn look(at: &str) {
    if LOOKS.get() {
        step(at);
    }
}

/// Runs `f` and calls `hook` at every step of the operations it performs on this thread.
pub(super) fn interleaved<T>(hook: impl FnMut(&str) + 'static, f: impl FnOnce() -> T) -> T {
    ON_STEP.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    let out = f();
    ON_STEP.with(|h| *h.borrow_mut() = None);
    out
}

/// The name the next temporary file must try first, if a test chose one.
pub(super) fn forced_temp_name() -> Option<PathBuf> {
    FORCED_TEMP.with(|names| names.borrow_mut().pop())
}

pub(super) fn observe(event: Event) {
    EVENTS.with(|events| {
        if let Some(log) = events.borrow_mut().as_mut() {
            log.push(event);
        }
    });
}

/// Records a directory sync, or fails it if the test asked for that.
pub(super) fn observe_sync(dir: &Path) -> io::Result<()> {
    if FAIL_SYNC.with(|f| f.borrow().as_deref() == Some(dir)) {
        return Err(io::Error::other("injected sync failure"));
    }
    observe(Event::Synced(dir.to_path_buf()));
    Ok(())
}

/// Fails if the test wants the pack at `path` to stay.
pub(super) fn may_delete(path: &Path) -> io::Result<()> {
    match UNDELETABLE.with(|kept| kept.borrow().as_deref() == Some(path)) {
        true => Err(io::Error::other("somebody has it open")),
        false => Ok(()),
    }
}

/// Runs `f` while the pack at `path` cannot be deleted, as if somebody had it open on Windows.
pub(super) fn undeletable<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    UNDELETABLE.with(|kept| *kept.borrow_mut() = Some(path.to_path_buf()));
    let out = f();
    UNDELETABLE.with(|kept| *kept.borrow_mut() = None);
    out
}

/// Runs `f` and returns its result with the steps it took.
pub(super) fn traced<T>(f: impl FnOnce() -> T) -> (T, Vec<Event>) {
    EVENTS.with(|events| *events.borrow_mut() = Some(Vec::new()));
    let out = f();
    let events = EVENTS.with(|events| events.borrow_mut().take());
    (out, events.unwrap_or_default())
}

/// Runs `f` with every sync of `dir` failing.
pub(super) fn failing_sync<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    FAIL_SYNC.with(|fail| *fail.borrow_mut() = Some(dir.to_path_buf()));
    let out = f();
    FAIL_SYNC.with(|fail| *fail.borrow_mut() = None);
    out
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "chronograph-repo-unit-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A root and a child commit whose objects land in different fan-out directories.
pub(super) fn two_commits() -> (Snapshot, Snapshot) {
    for k in 0.. {
        let mut g = Graph::directed();
        g.add_node("a").unwrap();
        let root = g.commit(&format!("root {k}"));
        g.add_node("b").unwrap();
        let child = g.commit("child");
        if root.commit_id().to_string()[..2] != child.commit_id().to_string()[..2] {
            return (root, child);
        }
    }
    unreachable!()
}

/// A made-up commit ID.
pub(super) fn commit(k: u64) -> CommitId {
    CommitId(sha256(&k.to_le_bytes()))
}

pub(super) fn links(parent: Option<CommitId>, merged: Option<CommitId>) -> Links {
    Links { parent, merged }
}
