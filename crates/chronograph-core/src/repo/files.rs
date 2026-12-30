use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use super::check_ref_name;
use super::copies::Turns;
use crate::cancel::{self, Aside};
use crate::error::{Error, Result};

pub(super) fn io_error(path: &Path, e: io::Error) -> Error {
    Error::Io {
        path: path.display().to_string(),
        message: e.to_string(),
        raw_os_error: e.raw_os_error(),
    }
}

/// The error of a directory that is not there.
pub(super) fn no_directory(path: &Path) -> Error {
    let found = fs::metadata(path).err();
    io_error(
        path,
        found.unwrap_or_else(|| io::ErrorKind::NotFound.into()),
    )
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary path next to `path` (never a valid ref or object name): the process ID, a random
/// number drawn once per process (processes on other machines or in other PID namespaces can
/// share the directory) and a counter.
fn temp_path(path: &Path) -> PathBuf {
    static NONCE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let nonce = *NONCE.get_or_init(|| {
        use std::hash::BuildHasher;
        std::hash::RandomState::new().hash_one(std::process::id())
    });
    let base = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let unique = format!(
        ".{base}.{}.{nonce:016x}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    path.with_file_name(unique)
}

/// A temporary file that this process has created. It is deleted unless it gets another name.
pub(super) struct Unfinished(Option<PathBuf>);

impl Unfinished {
    pub(super) fn create(path: &Path) -> io::Result<(Unfinished, fs::File)> {
        let (tmp, file) = create_temp(path)?;
        Ok((Unfinished(Some(tmp)), file))
    }

    pub(super) fn path(&self) -> &Path {
        self.0.as_deref().expect("it has not been renamed")
    }

    /// Calls `rename` with its path, as often as [`retrying`] does. `None` if a garbage collection has deleted
    /// it meanwhile: then its writer begins again.
    pub(super) fn rename<T>(
        &self,
        turns: &mut Turns,
        mut rename: impl FnMut(&Path) -> io::Result<T>,
    ) -> Option<io::Result<T>> {
        let tmp = self.path();
        match retrying(tmp, || rename(tmp)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !tmp.exists() && turns.again() => None,
            renamed => Some(renamed),
        }
    }

    /// It has its other name.
    pub(super) fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        #[cfg(test)]
        if super::tests::KILLED.get() {
            return;
        }
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Creates a new temporary file next to `path`, trying other names while one is taken (by
/// another writer, or a stale file); returns its path and the open file. A name that is taken is
/// never touched.
fn create_temp(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let mut turns = Turns::new();
    loop {
        #[cfg(test)]
        let tmp = super::tests::forced_temp_name().unwrap_or_else(|| temp_path(path));
        #[cfg(not(test))]
        let tmp = temp_path(path);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && turns.again() => {}
            Err(e) => return Err(e),
        }
    }
}

/// Whether an I/O error means "try again shortly". Windows reports files being deleted or held by
/// another process as permission errors or sharing violations. macOS reports an invalid argument for
/// what is created in a directory that is being removed; a moment later, that is not there.
pub(super) fn transient(e: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const EINVAL: i32 = 22;
    if cfg!(windows) {
        e.kind() == io::ErrorKind::PermissionDenied
            || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
    } else {
        cfg!(target_vendor = "apple") && e.raw_os_error() == Some(EINVAL)
    }
}

/// Whether the error of the system says that the disk cannot give back what was written.
pub(super) fn is_lost(raw_os_error: Option<i32>) -> bool {
    let codes: &[i32] = if cfg!(windows) {
        &[23, 1117, 1392] // ERROR_CRC, ERROR_IO_DEVICE, ERROR_FILE_CORRUPT
    } else {
        &[5] // EIO
    };
    raw_os_error.is_some_and(|code| codes.contains(&code))
}

/// Whether the error says something about what is in a file, and not about the access to it.
pub(super) fn is_damage(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::UnexpectedEof || is_lost(e.raw_os_error())
}

/// How long the deletion of a file can take.
///
/// Windows deletes in two steps, and nobody can open what is being deleted between them. A writer that
/// loses the processor there keeps everybody out until it goes on, which takes seconds on a busy
/// machine.
const DELETION: Duration = Duration::from_secs(10);

/// How long to wait for others, and how long to pause between two attempts.
pub(super) struct Patience {
    begun: Instant,
    limit: Duration,
    pause: Duration,
    longest: Duration,
    /// How many attempts in a row have found nothing that somebody could be at work on.
    for_nothing: u32,
    /// When the first of these was.
    nothing_since: Option<Instant>,
}

impl Patience {
    /// Waits for `limit` from now on, with pauses of `pause` first and then longer ones, up to `longest`.
    pub(super) fn new(limit: Duration, pause: Duration, longest: Duration) -> Patience {
        Patience {
            begun: Instant::now(),
            limit,
            pause,
            longest,
            for_nothing: 0,
            nothing_since: None,
        }
    }

    /// Whether to give up after another failed attempt. If the access to `path` was denied, somebody may
    /// be deleting it. But where nothing is for 200 attempts in a row, or two seconds on a busy machine, the
    /// access is denied for good, however long the limit is.
    pub(super) fn is_over(&mut self, path: Option<&Path>) -> bool {
        // Something in a directory that is being deleted is not "not found" but denied, too.
        let nothing = path.is_some_and(|path| {
            fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        if nothing {
            self.for_nothing += 1;
            let since = self.nothing_since.get_or_insert_with(Instant::now);
            let long = self.for_nothing > 20 && since.elapsed() > Duration::from_secs(2);
            return long || self.for_nothing > 200;
        }
        (self.for_nothing, self.nothing_since) = (0, None);
        self.left().is_zero()
    }

    pub(super) fn left(&self) -> Duration {
        self.limit.saturating_sub(self.begun.elapsed())
    }

    /// Pauses before the next attempt, for a random part of the time if `at_random`.
    pub(super) fn pause(&mut self, at_random: bool) {
        use std::hash::BuildHasher;
        cancel::check();
        let mut pause = self.pause;
        if self.for_nothing > 0 {
            pause = pause.min(Duration::from_millis(5));
        }
        if at_random {
            let random = std::hash::RandomState::new().hash_one(self.begun);
            pause = pause.mul_f64(random as f64 / u64::MAX as f64);
        }
        std::thread::sleep(pause);
        self.pause = (self.pause * 2).min(self.longest);
    }
}

/// Repeats `f`, which works on the file or directory at `path`, while the platform reports a
/// [`transient`] error: for as long as a deletion can take, or briefly if there is nothing at `path`.
pub(super) fn retrying<T>(path: &Path, mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const PAUSE: Duration = Duration::from_millis(5);
    let mut patience = None;
    loop {
        cancel::check();
        match f() {
            Err(e) if transient(&e) => {
                let patience =
                    patience.get_or_insert_with(|| Patience::new(DELETION, PAUSE, PAUSE));
                if patience.is_over(Some(path)) {
                    return Err(e);
                }
                patience.pause(false);
            }
            other => return other,
        }
    }
}

/// Repeats `f` as [`retrying`] does, unless Windows denies the access for good, as `stays` says of `path`.
fn retrying_unless<T>(
    path: &Path,
    stays: impl Fn(&Path) -> bool,
    mut f: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let denied = |e: &io::Error| cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied;
    let done = retrying(path, || match f() {
        Err(e) if denied(&e) && stays(path) => Ok(Err(e)),
        done => done.map(Ok),
    });
    done.and_then(|done| done)
}

/// Deletes the file at `path` with `delete`, as often as [`retrying`] does. The standard library also deletes
/// what is read-only, but some file systems of Windows deny that for good.
pub(super) fn deleting<T>(path: &Path, delete: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retrying_unless(path, is_read_only, delete)
}

/// Reads the file at `path` with `read`, as often as [`retrying`] does. Windows also denies that if a directory
/// is there, which nobody is about to delete.
pub(super) fn reading<T>(path: &Path, read: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retrying_unless(path, Path::is_dir, read)
}

pub(super) fn read_retrying(path: &Path) -> io::Result<Vec<u8>> {
    reading(path, || fs::read(path))
}

/// Moves the file at `from` to `to`, its name in the trash; `false` if it is gone. `patiently` waits for others
/// that have it open, as [`retrying`] does, but not if a directory at `to` is in the way.
pub(super) fn move_to_trash(from: &Path, to: &Path, patiently: bool) -> Result<bool> {
    let rename = || fs::rename(from, to);
    let moved = match patiently {
        true => retrying_unless(from, |_| to.is_dir(), rename),
        false => rename(),
    };
    match moved {
        Ok(()) => {
            #[cfg(test)]
            super::tests::observe(super::tests::Event::Renamed(to.to_path_buf()));
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if to.is_dir() => Err(io_error(to, e)),
        Err(e) => Err(io_error(from, e)),
    }
}

/// Writes `data` to `path` atomically: temporary file, sync, rename (retried briefly when the
/// platform reports a transient sharing violation), then [`sync_dir`] of the directory, so that
/// the new entry is durable when this returns. With `keep_existing`, a file already at `path`
/// (content-addressed, so equal) is kept; its directory is synced all the same, because the
/// writer that put it there may not have synced it yet.
///
/// `ready` checks what the new file relies on. It runs once the temporary file exists, which
/// tells a garbage collection to wait for this writer (see [`gc`]). A collection that has waited
/// long enough removes the temporary file; then the rename fails and everything starts again.
///
/// `last` can still prevent it when everything but the rename is done. It runs directly before every
/// attempt to rename.
///
/// Returns `false`, and leaves everything as it is, if there is a directory at `path`.
pub(super) fn write_atomic(
    path: &Path,
    data: &[u8],
    keep_existing: bool,
    ready: impl Fn() -> Result<()>,
    last: impl FnMut() -> Result<()>,
) -> Result<bool> {
    try_write_atomic(path, data, keep_existing, None, ready, last).map_err(|e| e.error)
}

/// Why a file was not written.
pub(super) struct Unwritten {
    pub(super) error: Error,
    /// What the file system said, if it was that.
    pub(super) kind: Option<io::ErrorKind>,
}

impl Unwritten {
    pub(super) fn new(path: &Path, e: io::Error) -> Unwritten {
        Unwritten {
            kind: Some(e.kind()),
            error: io_error(path, e),
        }
    }

    /// Whether this user may not write there.
    pub(super) fn is_denied(&self) -> bool {
        use io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
        matches!(self.kind, Some(PermissionDenied | ReadOnlyFilesystem))
    }
}

impl From<Error> for Unwritten {
    fn from(error: Error) -> Unwritten {
        Unwritten { error, kind: None }
    }
}

/// [`write_atomic`] for callers that act on the kind of the error, or give the file a `time`.
pub(super) fn try_write_atomic(
    path: &Path,
    data: &[u8],
    keep_existing: bool,
    time: Option<SystemTime>,
    ready: impl Fn() -> Result<()>,
    mut last: impl FnMut() -> Result<()>,
) -> std::result::Result<bool, Unwritten> {
    let _finish = Aside::new();
    let dir = parent_dir(path);
    let mut turns = Turns::new();
    loop {
        let (tmp, mut file) = Unfinished::create(path).map_err(|e| Unwritten::new(dir, e))?;
        #[cfg(test)]
        super::tests::step("write: begun");
        ready()?;
        #[cfg(test)]
        super::tests::step("write: ready");
        let written = file.write_all(data).and_then(|()| {
            if let Some(time) = time {
                file.set_modified(time)?;
            } else if cfg!(not(unix)) && !keep_existing {
                // Readers tell it from the file it replaces by this time (see [`RefFile`]). The
                // file system takes it from a clock that stands still for milliseconds.
                let _ = file.set_modified(SystemTime::now());
            }
            flush(&file)
        });
        written.map_err(|e| Unwritten::new(tmp.path(), e))?;
        drop(file);
        let renamed = tmp.rename(&mut turns, |tmp| {
            if keep_existing && path.is_file() {
                return Ok(Ok(false));
            }
            if let Err(e) = last() {
                return Ok(Err(Unwritten::from(e)));
            }
            match fs::rename(tmp, path) {
                // Windows only says that the access is denied, as it does for other reasons.
                Err(_) if path.is_dir() => Err(io::ErrorKind::IsADirectory.into()),
                // It denies for good to replace a file that is read-only.
                Err(e) if cfg!(windows) && is_read_only(path) => Ok(Err(Unwritten::new(path, e))),
                renamed => renamed.map(|()| Ok(true)),
            }
        });
        match renamed {
            None => {}
            Some(Ok(Ok(true))) => {
                tmp.done();
                #[cfg(test)]
                super::tests::observe(super::tests::Event::Renamed(path.to_path_buf()));
                break;
            }
            Some(Ok(Ok(false))) => break,
            Some(Ok(Err(e))) => return Err(e),
            Some(Err(e)) if e.kind() == io::ErrorKind::IsADirectory => return Ok(false),
            Some(Err(e)) => return Err(Unwritten::new(path, e)),
        }
    }
    #[cfg(test)]
    super::tests::step("write: done");
    try_sync_dir(dir).map_err(|e| Unwritten::new(dir, e))?;
    Ok(true)
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly())
}

/// The directory holding `path` (`.` for a bare file name).
pub(super) fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// `path` made absolute against the current directory (without resolving links).
pub(super) fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|e| io_error(path, e))
}

/// Makes the entries of directory `dir` (files and directories created, renamed or removed in
/// it) durable. On POSIX the directory is synced and a failure is an error, so that no write is
/// reported as done before it would survive a crash. Elsewhere (Windows) the standard library
/// cannot sync a directory, and the file system's metadata journal is relied upon.
pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    try_sync_dir(dir).map_err(|e| io_error(dir, e))
}

/// Waits until a file is on the disk. No test can see that. The unit tests, which commit thousands of
/// times, go without it; those in `tests/` run the library as it is.
pub(super) fn flush(file: &fs::File) -> io::Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    file.sync_all()
}

/// [`sync_dir`] for callers that act on the kind of the error.
fn try_sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    super::tests::observe_sync(dir)?;
    if cfg!(unix) {
        flush(&fs::File::open(dir)?)?;
    }
    Ok(())
}

/// Creates directory `dir` and its missing ancestors, syncing the parent of every directory it
/// creates (see [`sync_dir`]), so that each new directory is durable before anything is written
/// into it.
pub(super) fn create_dirs(dir: &Path) -> Result<()> {
    try_create_dirs(dir, Path::new("")).map_err(|(at, e)| io_error(at, e))
}

/// [`create_dirs`] for callers that act on the kind of the error. If `top`, one of the ancestors, is
/// missing, that is an error, too.
pub(super) fn try_create_dirs<'a>(
    dir: &'a Path,
    top: &Path,
) -> std::result::Result<(), (&'a Path, io::Error)> {
    let is_there = |dir: &Path| dir.as_os_str().is_empty() || dir.is_dir();
    let is_missing = |d: &&Path| *d != top && !is_there(d);
    let missing: Vec<&Path> = dir.ancestors().take_while(is_missing).collect();
    let mut from_above = missing.into_iter().rev();
    from_above.try_for_each(|d| create_dir(d).map_err(|e| (d, e)))
}

/// Creates directory `dir` and syncs the one it is in; `NotFound` if either is not there (any more).
fn create_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    super::tests::look("dirs");
    match retrying(dir, || fs::create_dir(dir)) {
        Ok(()) => {}
        // Created by another writer at the same moment: sync its entry all the same.
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && retrying(dir, || fs::metadata(dir))?.is_dir() => {}
        Err(e) => return Err(e),
    }
    #[cfg(test)]
    super::tests::observe(super::tests::Event::Created(dir.to_path_buf()));
    #[cfg(test)]
    super::tests::look("dirs");
    try_sync_dir(parent_dir(dir))
}

/// The names in directory `dir`, and whether each one is a directory or a link to one (what is
/// stored there belongs to the repository, too). What disappears meanwhile is left out.
pub(super) fn read_entries(dir: &Path) -> io::Result<Vec<(OsString, bool)>> {
    retrying(dir, || {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            match entry.file_type() {
                Ok(kind) => {
                    let is_dir = kind.is_dir() || kind.is_symlink() && entry.path().is_dir();
                    entries.push((entry.file_name(), is_dir));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(entries)
    })
}

/// [`read_entries`], but none if there is no such directory.
pub(super) fn entries_in(dir: &Path) -> io::Result<Vec<(OsString, bool)>> {
    match read_entries(dir) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        other => other,
    }
}

/// What keeps a directory of refs from being removed, the most telling first.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Held {
    Ref,
    /// The lock file of a writer that is at work, or has left it behind.
    Lock(PathBuf),
    /// Something else: the temporary file of a writer that was interrupted, say.
    Other(PathBuf),
}

/// Removes directory `dir`, where the refs below `name` are, with all directories in it if none of
/// them holds a file. Otherwise keeps those that hold one, and returns what it is.
pub(super) fn clear_dirs(dir: &Path, name: &str) -> io::Result<Option<Held>> {
    let (pause, longest) = (Duration::from_millis(1), Duration::from_millis(20));
    let mut patience = Patience::new(DELETION, pause, longest);
    loop {
        let mut held = None;
        for (entry, is_dir) in entries_in(dir)? {
            let path = dir.join(&entry);
            let name = format!("{name}/{}", entry.to_string_lossy());
            let found = if is_dir {
                clear_dirs(&path, &name)?
            } else if is_lock(&path) {
                Some(Held::Lock(path))
            } else if check_ref_name(&name).is_ok() {
                Some(Held::Ref)
            } else {
                Some(Held::Other(path))
            };
            if found == Some(Held::Ref) {
                return Ok(found);
            }
            held = held.into_iter().chain(found).min();
        }
        if held.is_some() {
            return Ok(held);
        }
        match retrying(dir, || remove_empty_dir(dir)) {
            // Another writer has put something in it.
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty && !patience.is_over(None) => {
                patience.pause(true);
            }
            // Another writer has removed it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            // A link stays. Otherwise this is a file now.
            Err(e) if e.kind() == io::ErrorKind::NotADirectory => {
                return Ok(dir.is_dir().then(|| Held::Other(dir.to_path_buf())));
            }
            removed => return removed.map(|()| None),
        }
    }
}

/// Removes directory `dir` if it is empty. A link to a directory stays: Windows would remove the
/// link even if the directory holds something, which nobody would find any more.
pub(super) fn remove_empty_dir(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir)?.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "a link to a directory",
        ));
    }
    fs::remove_dir(dir)
}

/// What the file or directory at `path` is called below `dir`, with `/` on every platform.
pub(crate) fn name_below(dir: &Path, path: &Path) -> Option<String> {
    let parts = path.strip_prefix(dir).ok()?.iter();
    let parts: Vec<_> = parts.map(|part| part.to_string_lossy()).collect();
    Some(parts.join("/"))
}

/// Whether this is the name of a lock file.
fn is_lock(path: &Path) -> bool {
    path.extension().is_some_and(|end| end == "lock")
}

/// An exclusive lock file, removed on drop. It stays open, so that its holder can tell whether it is still
/// there ([`LockFile::check`]).
pub(super) struct LockFile(pub(super) PathBuf, pub(super) fs::File);

impl LockFile {
    /// Creates the lock file `path` of the repository at `root`, waiting for others that hold it (`Locked`
    /// after `timeout`), unless they are known to run no more. `None` if there is no directory to create it
    /// in.
    pub(super) fn acquire(
        root: &Path,
        path: PathBuf,
        timeout: Duration,
    ) -> Result<Option<LockFile>> {
        let (pause, longest) = (Duration::from_millis(1), Duration::from_millis(20));
        let mut patience = Patience::new(timeout, pause, longest);
        loop {
            match LockFile::create(root, &path) {
                Ok(lock) => {
                    // Called off while it was waiting: then nothing begins. (On Linux the link has looked already.)
                    cancel::check();
                    return Ok(Some(lock));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists || transient(&e) => {
                    if LockFile::remove_dead(root, &path) {
                        continue;
                    }
                    if patience.is_over(transient(&e).then_some(&path)) {
                        return Err(match patience.for_nothing {
                            0 => Error::Locked(path.display().to_string()),
                            _ => io_error(&path, e), // Nobody holds it.
                        });
                    }
                    patience.pause(false);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(io_error(&path, e)),
            }
        }
    }

    /// Creates the lock file `path` of the repository at `root` if there is none, and writes into it who
    /// holds it.
    fn create(
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] root: &Path,
        path: &Path,
    ) -> io::Result<LockFile> {
        #[cfg(target_os = "linux")]
        if fs::symlink_metadata(path).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let id = std::process::id();
        let holder = match (start_of(id), place()) {
            (Ok(Some(start)), Some(place)) => format!("{id}\n{start} {place}\n"),
            _ => format!("{id}\n"),
        };
        #[cfg(target_os = "linux")]
        {
            // A kill between creation and writing would leave a lock nobody can take over. So the file gets
            // the name of the lock when it is complete. Until then it is at the root of the repository, where
            // a garbage collection knows it: beside a ref it would look like what an interrupted writer has
            // left behind.
            let mut turns = Turns::new();
            loop {
                let (tmp, mut file) = match Unfinished::create(&root.join(super::MARKER)) {
                    // Perhaps new files are allowed where the lock is.
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => break,
                    created => created?,
                };
                #[cfg(test)]
                if tests::STOP_BEFORE_LOCK_WRITE.replace(false) {
                    super::tests::step("lock: writing");
                }
                file.write_all(holder.as_bytes())?;
                match tmp.rename(&mut turns, |from| fs::hard_link(from, path)) {
                    None => continue,
                    Some(Ok(())) => return Ok(LockFile(path.to_path_buf(), file)),
                    Some(Err(e)) => match e.kind() {
                        // This file system has no hard links, or `refs` is on another one.
                        io::ErrorKind::Unsupported
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::CrossesDevices => break,
                        _ => return Err(e),
                    },
                }
            }
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const DELETE: u32 = 0x0001_0000;
            const FILE_SHARE_READ_WRITE: u32 = 0x0000_0003;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            // Windows deletes the file when this process ends, whatever ends it, and until then lets
            // nobody else delete it.
            options
                .access_mode(GENERIC_WRITE | DELETE)
                .share_mode(FILE_SHARE_READ_WRITE)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        }
        let mut file = options.open(path)?;
        let _ = file.write_all(holder.as_bytes());
        Ok(LockFile(path.to_path_buf(), file))
    }

    /// An error unless this still keeps others out. A lock can get lost while its holder is at work:
    /// somebody deletes the file by hand, or a file server closes it when the connection breaks, which
    /// deletes it (see [`LockFile::create`]). So its holder asks directly before it changes what the lock
    /// protects.
    pub(super) fn check(&self) -> Result<()> {
        #[cfg(unix)]
        let state = {
            use std::os::unix::fs::MetadataExt;
            let id = |file: fs::Metadata| (file.dev(), file.ino());
            // No other file gets this number while it is open.
            let mine = self.1.metadata().map(id);
            mine.and_then(|mine| Ok(fs::symlink_metadata(&self.0).map(id)? == mine))
        };
        #[cfg(not(unix))]
        let state = {
            use std::io::{Seek, SeekFrom};
            // What Windows knows of the file can be older than the loss of the connection. A write that
            // has arrived is not.
            let mut file = &self.1;
            let id = std::process::id().to_string();
            (file.seek(SeekFrom::Start(0)))
                .and_then(|_| file.write_all(id.as_bytes()))
                .and_then(|()| flush(file))
                .map(|()| true)
        };
        let (why, raw_os_error) = match state {
            Ok(true) => return Ok(()),
            Ok(false) => ("another one is in its place".to_owned(), None),
            Err(e) => (e.to_string(), e.raw_os_error()),
        };
        Err(Error::Io {
            path: self.0.display().to_string(),
            message: format!("the lock was lost: {why}"),
            raw_os_error,
        })
    }

    /// Removes the lock file `path` of the repository at `root` if the process that created it is known to
    /// run no more, and returns whether it did.
    pub(super) fn remove_dead(root: &Path, path: &Path) -> bool {
        let is_dead = || fs::read_to_string(path).is_ok_and(|holder| is_gone(&holder));
        if !is_dead() {
            return false;
        }
        #[cfg(test)]
        super::tests::step("lock: dead");
        // Of several writers that see this, a slow one must not remove the lock that a fast one has
        // created since. So whoever removes a lock holds another one, and looks again.
        let mut guard = path.as_os_str().to_owned();
        guard.push(".lock");
        let guard = Path::new(&guard);
        match LockFile::create(root, guard) {
            Ok(held) => is_dead() && held.check().is_ok() && fs::remove_file(path).is_ok(),
            Err(_) => {
                LockFile::remove_dead(root, guard);
                false
            }
        }
    }
}

/// Whether the process that wrote `holder` into its lock file runs no more. `false` if that is not
/// certain: the lock is from another machine, from before a restart of this one, or from a version that
/// wrote less, or this system does not tell.
fn is_gone(holder: &str) -> bool {
    let parts = || {
        let (id, rest) = holder.strip_suffix('\n')?.split_once('\n')?;
        let (start, place) = rest.split_once(' ')?;
        Some((id.parse().ok()?, start, place))
    };
    let Some((id, start, its_place)) = parts() else {
        return false;
    };
    // Mounted with `hidepid`, `/proc` does not show the processes of others.
    let shows_all = || {
        let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
        let mut mounts = mounts.lines().map(|line| line.split(' '));
        let mut mount = mounts.rfind(|mount| mount.clone().nth(1) == Some("/proc"))?;
        Some(!mount.nth(3)?.contains("hidepid="))
    };
    place().as_deref() == Some(its_place)
        && shows_all() == Some(true)
        // Another process may have its number now.
        && start_of(id).is_ok_and(|now| now.as_deref() != Some(start))
}

/// Where the number and the start of a process tell it from all others: the name of the machine, its
/// boot, and the namespaces of this process. `None` where the system does not tell.
fn place() -> Option<String> {
    let text = |path: &str| Some(fs::read_to_string(path).ok()?.trim_end().to_owned());
    let link = |path: &str| Some(fs::read_link(path).ok()?.to_string_lossy().into_owned());
    // Otherwise `/proc` belongs to another namespace.
    if link("/proc/self")? != std::process::id().to_string() {
        return None;
    }
    Some(format!(
        "{} {} {} {}",
        text("/proc/sys/kernel/hostname")?,
        text("/proc/sys/kernel/random/boot_id")?,
        link("/proc/self/ns/pid")?,
        link("/proc/self/ns/time").unwrap_or_default(),
    ))
}

/// When process `id` started, in ticks since the boot; `None` if there is no such process.
fn start_of(id: u32) -> io::Result<Option<String>> {
    let stat = match fs::read(format!("/proc/{id}/stat")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        stat => stat?,
    };
    // The name of the program, in parentheses, can hold everything.
    let stat = String::from_utf8_lossy(&stat);
    let (_, fields) = stat.rsplit_once(')').unwrap_or_default();
    match fields.split_ascii_whitespace().nth(19) {
        Some(start) => Ok(Some(start.to_owned())),
        None => Err(io::ErrorKind::InvalidData.into()),
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        // Left behind, it would keep out every writer until somebody deletes it by hand. So nothing
        // stops this either.
        let _finish = Aside::new();
        // Windows deletes it when it is closed. Elsewhere it could be the lock of somebody else by now.
        if cfg!(not(windows)) && self.check().is_ok() {
            let _ = retrying(&self.0, || fs::remove_file(&self.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{GcOptions, MARKER, Repository, tests::*};
    use super::*;
    use crate::graph::Graph;
    use std::cell::RefCell;
    use std::io::BufRead;

    #[test]
    fn new_entries_are_synced_into_their_directories_in_order() {
        use Event::{Created, Removed, Renamed, Synced};
        let tmp = TempDir::new("durable");
        let root = tmp.0.join("r");
        let (repo, events) = traced(|| Repository::init(&root).unwrap());
        assert_eq!(
            events,
            [
                Created(root.clone()),
                Synced(tmp.0.clone()),
                Created(root.join("objects")),
                Synced(root.clone()),
                Created(root.join("refs")),
                Synced(root.clone()),
                Renamed(root.join(MARKER)),
                Synced(root.clone()),
            ]
        );
        // The parent's object, including the entry of its new fan-out directory, is durable
        // before anything of the child is written.
        let (parent, child) = two_commits();
        let (stored, events) = traced(|| repo.store(&child).unwrap());
        assert_eq!(stored, child.commit_id());
        let objects = root.join("objects");
        let mut expected = Vec::new();
        for id in [parent.commit_id(), child.commit_id()] {
            let file = repo.object_path(id);
            let fan_out = file.parent().unwrap().to_path_buf();
            expected.extend([
                Created(fan_out.clone()),
                Synced(objects.clone()),
                Renamed(file),
                Synced(fan_out),
            ]);
        }
        assert_eq!(events, expected);
        // A nested ref creates its directory durably; writing and deleting it sync it.
        let refs = root.join("refs");
        let team = refs.join("team");
        let (result, events) = traced(|| repo.update_ref("team/main", Some(stored), None));
        result.unwrap();
        assert_eq!(
            events,
            [
                Created(team.clone()),
                Synced(refs.clone()),
                Renamed(team.join("main")),
                Synced(team.clone()),
            ]
        );
        let (result, events) = traced(|| repo.update_ref("team/main", None, Some(stored)));
        result.unwrap();
        assert_eq!(events, [Removed(team.join("main")), Synced(team.clone())]);
        // Deleting a ref that does not exist changes nothing and syncs nothing.
        let (result, events) = traced(|| repo.update_ref("team/main", None, None));
        result.unwrap();
        assert_eq!(events, []);
        // A garbage collection deletes nothing before all its moves are durable.
        let mut ids = [parent.commit_id(), child.commit_id()];
        ids.sort();
        let [a, b] = ids.map(|id| repo.trash_path(id));
        let [in_a, in_b] = [&a, &b].map(|path| Synced(parent_dir(path).into()));
        let moves = [Renamed(a.clone()), Renamed(b.clone()), in_a, in_b];
        let crash = |at: &str| {
            if at == "gc: delete" {
                std::panic::resume_unwind(Box::new(()));
            }
        };
        let gc = || repo.gc(&GcOptions::new().with_min_age(Duration::ZERO));
        let (stopped, events) = traced(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| interleaved(crash, gc)))
        });
        assert!(stopped.is_err());
        assert_eq!(events, moves);
        // What is needed after all comes back ancestors first, each one durably.
        let (result, events) = traced(|| repo.update_ref("again", Some(stored), None));
        result.unwrap();
        let mut expected = Vec::new();
        for file in [&parent, &child].map(|c| repo.object_path(c.commit_id())) {
            expected.extend([Renamed(file.clone()), Synced(parent_dir(&file).into())]);
        }
        expected.extend([Renamed(refs.join("again")), Synced(refs)]);
        assert_eq!(events, expected);
    }

    #[test]
    fn a_taken_temporary_name_is_left_alone() {
        let tmp = TempDir::new("temp-collision");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let snap = Graph::directed().commit("x");
        let id = snap.commit_id();
        // Another writer's temporary file, still open, has the name this writer tries first:
        // once for the object and once for the ref.
        let object = repo.object_path(id);
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        let taken = [
            object.with_file_name(".taken-object.tmp"),
            tmp.0.join("r").join("refs").join(".taken-ref.tmp"),
        ];
        let mut others = Vec::new();
        for path in &taken {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap();
            file.write_all(b"in progress").unwrap();
            others.push(file);
        }
        FORCED_TEMP.with(|names| names.borrow_mut().extend(taken.iter().rev().cloned()));
        repo.publish("main", &snap, None).unwrap();
        assert!(FORCED_TEMP.with(|names| names.borrow().is_empty()));
        for path in &taken {
            assert_eq!(fs::read(path).unwrap(), b"in progress", "{path:?}");
        }
        assert_eq!(repo.get_ref("main").unwrap(), Some(id));
        assert_eq!(
            Repository::open(tmp.0.join("r"))
                .unwrap()
                .load(id)
                .unwrap()
                .message(),
            "x"
        );
        drop(others);
    }

    /// A lock that was deleted by hand, or by a file server that lost the connection, is held by somebody
    /// else by now. Then the ref stays as it is, and so does that lock.
    #[test]
    fn a_writer_that_has_lost_its_lock_moves_nothing() {
        let tmp = TempDir::new("lost");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let (parent, child) = two_commits();
        let [parent, child] = [parent, child].map(|c| repo.store(&c).unwrap());
        repo.update_ref("main", Some(parent), None).unwrap();
        let changes = [
            ("main", Some(child), Some(parent), "write: ready"),
            ("main", None, Some(parent), "ref: delete"),
            ("p/new", Some(child), None, "write: ready"),
        ];
        for (name, new, expected, moment) in changes {
            for by_another in [false, true] {
                let lock = repo.path().join("refs").join(format!("{name}.lock"));
                let path = lock.clone();
                let hook = move |at: &str| {
                    if at == moment {
                        let deleted = fs::remove_file(&path);
                        // Windows lets nobody delete it.
                        assert_eq!(deleted.is_ok(), cfg!(not(windows)), "{deleted:?}");
                        if by_another && deleted.is_ok() {
                            fs::write(&path, "another").unwrap();
                        }
                    }
                };
                let made = interleaved(hook, || repo.update_ref(name, new, expected));
                if cfg!(windows) {
                    made.unwrap();
                    assert!(!lock.exists());
                    repo.update_ref(name, expected, new).unwrap();
                    continue;
                }
                // 2 is ENOENT.
                let code = (!by_another).then_some(2);
                assert!(
                    matches!(&made, Err(Error::Io { message, raw_os_error, .. })
                        if message.contains("lost") && *raw_os_error == code),
                    "{name}, {new:?}: {made:?}"
                );
                assert_eq!(repo.refs().unwrap(), [("main".to_string(), parent)]);
                assert_eq!(lock.exists(), by_another);
                if by_another {
                    fs::remove_file(&lock).unwrap();
                }
            }
        }
        let left = read_entries(&repo.path().join("refs")).unwrap();
        let unfinished = |name: &OsString| name.to_string_lossy().ends_with(".tmp");
        assert!(!left.iter().any(|(name, _)| unfinished(name)), "{left:?}");
    }

    /// A handle that a file server has closed takes no more writes. One that was opened for reading does
    /// not, either.
    #[cfg(windows)]
    #[test]
    fn a_lock_whose_handle_is_no_longer_good_is_lost() {
        let tmp = TempDir::new("handle");
        let path = tmp.0.join("a.lock");
        LockFile::create(&tmp.0, &path).unwrap().check().unwrap();
        fs::write(&path, "").unwrap();
        let lock = LockFile(path.clone(), fs::File::open(&path).unwrap());
        lock.check().unwrap_err();
    }

    /// On Windows, a program that reads a file can keep others from deleting it meanwhile.
    #[cfg(windows)]
    #[test]
    fn locks_and_refs_are_deleted_although_somebody_reads_them() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const FILE_SHARE_DELETE: u32 = 4;
        let read_for_a_while = |path: &Path, others_may: u32| -> io::Result<()> {
            let mut options = OpenOptions::new();
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | others_may);
            let file = options.read(true).open(path)?;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                drop(file);
            });
            Ok(())
        };
        let tmp = TempDir::new("read-meanwhile");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let refs = repo.path().join("refs");
        let lock = refs.join("main.lock");
        let held = lock.clone();
        let hook = move |at: &str| {
            if at == "ref: locked" {
                // Who would keep others from deleting the lock does not get it.
                read_for_a_while(&held, 0).unwrap_err();
                read_for_a_while(&held, FILE_SHARE_DELETE).unwrap();
            }
        };
        interleaved(hook, || repo.update_ref("main", Some(id), None)).unwrap();
        // This waits until nobody reads the last lock any more.
        read_for_a_while(&refs.join("main"), 0).unwrap();
        repo.update_ref("main", None, Some(id)).unwrap();
        assert!(!lock.exists());
        assert_eq!(repo.refs().unwrap(), []);
    }

    /// Windows deletes in two steps, and nobody can open what is being deleted between them. A
    /// writer can lose the processor there for seconds.
    #[cfg(windows)]
    #[test]
    fn deletions_that_take_seconds_are_waited_for() {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let tmp = TempDir::new("slow-deletions");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let refs = repo.path().join("refs");
        fs::create_dir(refs.join("a")).unwrap();
        repo.update_ref("b", Some(id), None).unwrap();
        // Deleted, but not gone before the last handle is closed.
        let being_deleted = ["a", "b"].map(|name| {
            let open = |access, flags| {
                let mut options = OpenOptions::new();
                options.access_mode(access);
                options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags);
                options.open(refs.join(name)).unwrap()
            };
            let last = open(0, 0);
            drop(open(DELETE, FILE_FLAG_DELETE_ON_CLOSE));
            last
        });
        assert!(transient(&fs::read_dir(refs.join("a")).unwrap_err()));
        assert!(transient(&fs::File::open(refs.join("b")).unwrap_err()));
        std::thread::scope(|s| {
            // The directory is in the way of a ref with another spelling.
            let made = s.spawn(|| repo.update_ref("A", Some(id), None));
            let found = s.spawn(|| repo.get_ref("b"));
            std::thread::sleep(Duration::from_secs(2));
            drop(being_deleted);
            made.join().unwrap().unwrap();
            assert_eq!(found.join().unwrap().unwrap(), None);
        });
        assert_eq!(repo.refs().unwrap(), [("A".to_string(), id)]);
    }

    /// Where nothing is being deleted, the access is denied for good, and the caller is told soon.
    #[cfg(windows)]
    #[test]
    fn nobody_waits_long_for_a_right_that_is_missing() {
        let tmp = TempDir::new("no-right");
        let mut attempts = 0;
        let denied = retrying(&tmp.0.join("nothing"), || {
            attempts += 1;
            Err::<(), _>(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(attempts <= 201, "{attempts}");
    }

    /// So is the access to a directory in the place of a file.
    #[cfg(windows)]
    #[test]
    fn nobody_waits_for_a_directory_to_become_a_file() {
        let tmp = TempDir::new("no-file");
        let place = tmp.0.join("object");
        fs::create_dir_all(&place).unwrap();
        let root = tmp.0.join("repo");
        Repository::init(&root).unwrap();
        fs::remove_file(root.join(MARKER)).unwrap();
        fs::create_dir(root.join(MARKER)).unwrap();
        let file = tmp.0.join("file");
        fs::write(&file, "").unwrap();
        let begun = Instant::now();
        assert!(Repository::open(&root).is_err());
        assert!(Repository::init(&root).is_err());
        assert!(move_to_trash(&file, &place, true).is_err());
        for read in [read_retrying, super::super::object::read_header] {
            assert_eq!(
                read(&place).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert!(begun.elapsed() < Duration::from_secs(1));
    }

    /// Nobody may add files to `dir`; `false` if this user may all the same.
    fn forbid_new_files(dir: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        #[cfg(windows)]
        {
            let user = std::env::var("USERNAME").unwrap_or_default();
            let mut icacls = std::process::Command::new("icacls");
            let icacls = icacls.arg(dir).arg("/deny").arg(format!("{user}:(WD,AD)"));
            let _ = icacls.stdout(std::process::Stdio::null()).status();
        }
        let probe = dir.join("probe");
        let forbidden = fs::write(&probe, "").is_err();
        let _ = fs::remove_file(probe);
        forbidden
    }

    fn allow_new_files(dir: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        {
            let user = std::env::var("USERNAME").unwrap_or_default();
            let mut icacls = std::process::Command::new("icacls");
            let icacls = icacls.arg(dir).arg("/remove:d").arg(user);
            let _ = icacls.stdout(std::process::Stdio::null()).status();
        }
    }

    /// Who may not create a lock file is not told to wait for somebody else, or to delete it.
    #[test]
    fn a_lock_that_may_not_be_created_is_not_held_by_others() {
        let tmp = TempDir::new("no-right-to-lock");
        let begun = Instant::now();
        if forbid_new_files(&tmp.0) {
            let path = tmp.0.join("main.lock");
            let lock = LockFile::acquire(&tmp.0, path, Duration::from_secs(60));
            allow_new_files(&tmp.0);
            assert!(matches!(lock, Err(Error::Io { .. })), "{:?}", lock.err());
            assert!(begun.elapsed() < Duration::from_secs(30));
        }
    }

    /// The rule for "nothing is there" does not depend on the limit, or on the platform.
    #[test]
    fn patience_ends_soon_only_where_nothing_is() {
        let tmp = TempDir::new("patience");
        let long = || Patience::new(Duration::from_secs(3600), Duration::ZERO, Duration::ZERO);
        let mut nothing = long();
        let missing = tmp.0.join("missing");
        let attempts = (1..).find(|_| nothing.is_over(Some(&missing)));
        assert_eq!(attempts, Some(201));
        let mut something = long();
        assert!((0..1000).all(|_| !something.is_over(Some(&tmp.0))));
        let mut unknown = long();
        assert!((0..1000).all(|_| !unknown.is_over(None)));
    }

    // Other interleavings begin after the lock is held.
    #[cfg(target_os = "linux")]
    thread_local! {
        pub(super) static STOP_BEFORE_LOCK_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_is_not_visible_before_its_holder_is_written() {
        let tmp = TempDir::new("lock-holder");
        let path = tmp.0.join("gc.lock");
        STOP_BEFORE_LOCK_WRITE.set(true);
        assert!(super::super::gc::tests::crash(0, || {
            LockFile::create(&tmp.0, &path).unwrap();
        }));
        assert!(!path.exists());
        let lock = LockFile::create(&tmp.0, &path).unwrap();
        lock.check().unwrap();
    }

    /// While a lock is written, nothing of it is seen among the refs: another writer may create a ref that
    /// excludes this one, and is not told that something has been left behind there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_that_is_being_written_is_in_nobodys_way() {
        let tmp = TempDir::new("lock-unseen");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("x")).unwrap();
        let other = Repository::open(tmp.0.join("r")).unwrap();
        let hook = move |at: &str| {
            if at == "lock: writing" {
                other.update_ref("a", Some(id), None).unwrap();
            }
        };
        STOP_BEFORE_LOCK_WRITE.set(true);
        let refused = interleaved(hook, || repo.update_ref("a/b", Some(id), None));
        let why = refused.unwrap_err().to_string();
        assert!(why.contains("while ref \"a\" exists"), "{why}");
        assert_eq!(repo.refs().unwrap(), [("a".to_string(), id)]);
    }

    /// With this variable, the test below is the process that is killed with the lock that it names.
    const LOCK_OF_THE_DEAD: &str = "CHRONOGRAPH_TEST_LOCK_OF_THE_DEAD";

    /// A process that is killed cannot remove its lock file. The next writer does, where the system tells
    /// that its holder has gone.
    #[test]
    fn the_lock_of_a_process_that_was_killed_is_taken_over() {
        if let Some(path) = std::env::var_os(LOCK_OF_THE_DEAD) {
            let path = PathBuf::from(path);
            let lock = LockFile::acquire(path.parent().unwrap(), path.clone(), Duration::ZERO);
            let lock = lock.unwrap();
            assert!(lock.is_some());
            // (Past the harness, which keeps what `println` writes.)
            std::io::stdout().write_all(b"\nlocked\n").unwrap();
            std::io::stdout().flush().unwrap();
            std::thread::sleep(Duration::from_secs(60));
            panic!("nobody has killed this process");
        }
        let tmp = TempDir::new("killed");
        let (path, guard) = (tmp.0.join("main.lock"), tmp.0.join("main.lock.lock"));
        let die_with = |lock: &Path| {
            let name = "repo::files::tests::the_lock_of_a_process_that_was_killed_is_taken_over";
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(LOCK_OF_THE_DEAD, lock)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = io::BufReader::new(child.stdout.take().unwrap()).lines();
            assert!(lines.any(|line| line.unwrap() == "locked"));
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            assert_eq!(lock.exists(), !cfg!(windows));
        };
        let known = cfg!(windows) || place().is_some();
        // The second time, the one before has died while it removed the lock of another one.
        for locks in [vec![&path], vec![&path, &guard]] {
            locks.iter().for_each(|lock| die_with(lock));
            let long = Duration::from_secs(60 * u64::from(known));
            let lock = LockFile::acquire(&tmp.0, path.clone(), long);
            assert_eq!(matches!(lock, Ok(Some(_))), known, "{:?}", lock.err());
            drop(lock);
            assert!(!known || fs::read_dir(&tmp.0).unwrap().next().is_none());
            locks.iter().for_each(|lock| drop(fs::remove_file(lock)));
        }
    }

    /// Of a lock that may belong to a living process, nothing is taken.
    #[test]
    fn the_lock_of_a_process_that_may_live_stays() {
        let tmp = TempDir::new("alive");
        let path = tmp.0.join("main.lock");
        let is_held = || {
            let second = LockFile::acquire(&tmp.0, path.clone(), Duration::from_millis(50));
            matches!(second, Err(Error::Locked(_)))
        };
        let lock = LockFile::acquire(&tmp.0, path.clone(), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(is_held());
        lock.check().unwrap();
        let mine = fs::read_to_string(&path).unwrap();
        drop(lock);
        assert!(!is_gone(&mine));
        let id = std::process::id();
        let mut cases = vec![
            String::new(),
            format!("{id}\n"),
            "4294967295\n".to_string(),
            "4294967295\n1 another machine\n".to_string(),
            "somebody else".to_string(),
        ];
        if let (Some(place), Ok(Some(start))) = (place(), start_of(id)) {
            assert_eq!(mine, format!("{id}\n{start} {place}\n"));
            // This process has the number of one that has gone.
            assert!(is_gone(&format!("{id}\n1 {place}\n")));
            assert!(is_gone(&format!("4294967295\n{start} {place}\n")));
            // Before a restart, or in another container; and not written to the end.
            cases.push(format!("{id}\n1 {place}x\n"));
            cases.push(format!("4294967295\n{start} {place}"));
        }
        for holder in cases {
            fs::write(&path, &holder).unwrap();
            assert!(is_held(), "{holder:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), holder);
        }
    }

    /// Of two writers that see a dead lock, the slower one leaves the lock of the faster one alone.
    #[test]
    fn a_dead_lock_is_taken_over_once() {
        let Some(place) = place() else { return };
        let tmp = TempDir::new("taken-once");
        let path = tmp.0.join("main.lock");
        fs::write(&path, format!("4294967295\n1 {place}\n")).unwrap();
        let faster = std::rc::Rc::new(RefCell::new(None));
        let hook = {
            let (root, path, faster) = (tmp.0.clone(), path.clone(), faster.clone());
            move |at: &str| {
                if at == "lock: dead" {
                    let lock = LockFile::acquire(&root, path.clone(), Duration::ZERO).unwrap();
                    *faster.borrow_mut() = lock;
                }
            }
        };
        assert!(!interleaved(hook, || LockFile::remove_dead(&tmp.0, &path)));
        faster.take().unwrap().check().unwrap();
        assert!(fs::read_dir(&tmp.0).unwrap().next().is_none());
    }

    #[test]
    fn a_failed_directory_sync_is_an_error() {
        let tmp = TempDir::new("sync-failure");
        let root = tmp.0.join("r");
        assert!(matches!(
            failing_sync(&tmp.0, || Repository::init(&root)),
            Err(Error::Io { .. })
        ));
        let repo = Repository::init(&root).unwrap();
        let (parent, child) = two_commits();
        let objects = root.join("objects");
        // The new fan-out directory is not durable: nothing is written into it.
        assert!(matches!(
            failing_sync(&objects, || repo.publish("main", &parent, None)),
            Err(Error::Io { .. })
        ));
        assert!(!repo.contains(parent.commit_id()));
        assert_eq!(repo.get_ref("main").unwrap(), None);
        // The object's own entry is not durable: the ref is not moved to it.
        let fan_out = repo.object_path(parent.commit_id());
        let fan_out = fan_out.parent().unwrap();
        assert!(matches!(
            failing_sync(fan_out, || repo.publish("main", &parent, None)),
            Err(Error::Io { .. })
        ));
        assert_eq!(repo.get_ref("main").unwrap(), None);
        repo.publish("main", &parent, None).unwrap();
        // Ref updates and deletions report a failed sync of the refs directory.
        let refs = root.join("refs");
        let id = parent.commit_id();
        assert!(matches!(
            failing_sync(&refs, || repo.publish("main", &child, Some(id))),
            Err(Error::Io { .. })
        ));
        // By then the ref has moved.
        let tip = repo.get_ref("main").unwrap();
        assert_eq!(tip, Some(child.commit_id()));
        assert!(matches!(
            failing_sync(&refs, || repo.update_ref("main", None, tip)),
            Err(Error::Io { .. })
        ));
        assert_eq!(repo.get_ref("main").unwrap(), None);
    }
}
