//! Durable repositories: version histories stored on disk under content-addressed commit IDs,
//! named refs updated with compare-and-swap (safe for concurrent processes), replication
//! between repositories, and garbage collection.
//!
//! # Commit IDs
//!
//! [`Snapshot::commit_id`] is the SHA-256 of the commit's canonical *object*:
//!
//! ```text
//! magic      8 bytes   "CHRCOMIT"
//! format     u16       1
//! kind       u8        0 root, 1 change
//! parent     32 bytes  the parent's commit ID (changes only)
//! message    varint byte length, UTF-8
//! timestamp  u8 0 (none) or 1 followed by a zigzag varint
//! payload    root: varint length + the snapshot encoding of the root version (`to_bytes`);
//!            change: the commit's change set (`GraphDiff`, lists in diff order, names as
//!            varint-length UTF-8, weights as varints, attribute values as in the snapshot
//!            format preceded by a presence byte)
//! ```
//!
//! The object of a change depends on its parent's ID, so a commit ID identifies the whole
//! history: equal histories (root content, messages, timestamps and changes) have equal IDs in
//! every process, and any difference anywhere changes them.
//!
//! # Layout
//!
//! ```text
//! <repository>/CHRONOGRAPH-REPOSITORY   marker with the repository format
//! <repository>/objects/ab/cdef…         commit objects, named by their ID, immutable
//! <repository>/refs/<name>              the commit ID a ref points to, in hex
//! <repository>/refs/<name>.lock         held while the ref is updated
//! <repository>/objects/ab/cdef….trash   an object that a garbage collection may delete
//! <repository>/gc.lock                  held by a garbage collection
//! ```
//!
//! Files are written to a temporary file, synced and renamed into place (on POSIX their directory
//! is synced as well, and so is the parent of every directory created), and objects are written
//! ancestors first, each durable before the next, so the presence of an object implies that its
//! whole history is present. A ref changes only through a compare-and-swap under its lock file,
//! so concurrent writers in different processes never lose an update: [`Repository::publish`]
//! replays its commits on the new tip ([`crate::rebase`]) when another writer got there first.
//! Reading needs no lock. Only [`Repository::gc`] deletes objects, those that no ref reaches; readers
//! and writers can go on meanwhile.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::attrs::Value;
use crate::codec::{Reader, invalid, put_bytes, put_value, put_varint, unzigzag, zigzag};
use crate::diff::{GraphDiff, commit_diff};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rewrite::replay;
use crate::sha256::{Sha256, hex};
use crate::version::{VersionId, VersionMeta};

mod gc;

pub use gc::{GcOptions, GcReport};

const OBJECT_MAGIC: &[u8; 8] = b"CHRCOMIT";
const OBJECT_FORMAT: u16 = 1;
const KIND_ROOT: u8 = 0;
const KIND_CHANGE: u8 = 1;
const MARKER: &str = "CHRONOGRAPH-REPOSITORY";
const MARKER_TEXT: &str = "chronograph repository, format 1\n";
/// How often [`Repository::publish`] retries after losing a race before giving up.
const PUBLISH_ATTEMPTS: usize = 1000;
/// How often other work starts again because a garbage collection got in between.
const COLLECTED_ATTEMPTS: usize = 100;

/// Content-addressed ID of a commit together with its whole history: the SHA-256 of its
/// canonical object (see the module documentation). Displayed as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId([u8; 32]);

impl CommitId {
    /// The 32 bytes of the SHA-256 digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) fn from_digest(bytes: [u8; 32]) -> CommitId {
        CommitId(bytes)
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl fmt::Debug for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CommitId({self})")
    }
}

/// Parses 64 lowercase hex digits; `InvalidArgument` otherwise.
impl FromStr for CommitId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        let bytes = s.as_bytes();
        let mut out = [0u8; 32];
        if bytes.len() != 64 {
            return Err(Error::InvalidArgument(format!("{s:?} is not a commit ID")));
        }
        for (i, pair) in bytes.chunks(2).enumerate() {
            match (digit(pair[0]), digit(pair[1])) {
                (Some(h), Some(l)) => out[i] = (h << 4) | l,
                _ => return Err(Error::InvalidArgument(format!("{s:?} is not a commit ID"))),
            }
        }
        Ok(CommitId(out))
    }
}

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

impl Snapshot {
    /// The content-addressed ID of this version and its history (see the [`crate::Repository`]
    /// documentation): equal in every process for equal histories. Computed once per commit and
    /// cached; the first call on a lineage rebuilds its root version once, `O(changes)`.
    ///
    /// ```
    /// use chronograph_core::Graph;
    ///
    /// let build = || {
    ///     let mut g = Graph::directed();
    ///     g.add_nodes(["a", "b"]).unwrap();
    ///     g.commit("nodes");
    ///     g.add_edge("a", "b", 1).unwrap();
    ///     g.commit("edge")
    /// };
    /// assert_eq!(build().commit_id(), build().commit_id());
    /// ```
    pub fn commit_id(&self) -> CommitId {
        let mut pending: Vec<&Arc<VersionMeta>> = Vec::new();
        let mut cur = Some(&self.inner.meta);
        while let Some(meta) = cur {
            if meta.commit_id.get().is_some() {
                break;
            }
            pending.push(meta);
            cur = meta.parent.as_ref();
        }
        for meta in pending.into_iter().rev() {
            let id = sha256(&encode_object(self, meta));
            let _ = meta.commit_id.set(Box::new(id));
        }
        CommitId(**self.inner.meta.commit_id.get().expect("identified above"))
    }
}

fn known_id(meta: &VersionMeta) -> CommitId {
    CommitId(
        **meta
            .commit_id
            .get()
            .expect("ancestors are identified first"),
    )
}

/// The newest commit of `a`'s history that `b`'s history holds too, as `a`'s version of it; both
/// histories must be identified. Commits are compared by their IDs, because one commit can have
/// several versions: in several lineages, and in one lineage if the same change was committed
/// twice. `O(depth(a) + depth(b) - 2 * depth(result))`.
fn newest_shared<'a>(a: &'a VersionMeta, b: &VersionMeta) -> Option<&'a VersionMeta> {
    let (mut x, mut y) = (a, b);
    while x.depth > y.depth {
        x = x.parent.as_deref()?;
    }
    while y.depth > x.depth {
        y = y.parent.as_deref()?;
    }
    while known_id(x) != known_id(y) {
        x = x.parent.as_deref()?;
        y = y.parent.as_deref()?;
    }
    Some(x)
}

/// The canonical object of commit `meta` of `snapshot`'s lineage; its parent must be identified.
fn encode_object(snapshot: &Snapshot, meta: &Arc<VersionMeta>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(OBJECT_MAGIC);
    out.extend_from_slice(&OBJECT_FORMAT.to_le_bytes());
    match &meta.parent {
        None => out.push(KIND_ROOT),
        Some(parent) => {
            out.push(KIND_CHANGE);
            out.extend_from_slice(known_id(parent).as_bytes());
        }
    }
    put_bytes(&mut out, meta.message.as_bytes());
    match meta.timestamp() {
        None => out.push(0),
        Some(t) => {
            out.push(1);
            put_varint(&mut out, zigzag(t));
        }
    }
    match &meta.parent {
        None => put_bytes(&mut out, &snapshot.rewind(meta).to_bytes()),
        Some(_) => encode_changes(&mut out, &commit_diff(snapshot, meta)),
    }
    out
}

fn put_option(out: &mut Vec<u8>, value: &Option<Value>) {
    match value {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            put_value(out, v);
        }
    }
}

fn encode_changes(out: &mut Vec<u8>, d: &GraphDiff) {
    for nodes in [&d.added_nodes, &d.removed_nodes] {
        put_varint(out, nodes.len() as u64);
        for n in nodes {
            put_bytes(out, n.as_bytes());
        }
    }
    for edges in [&d.added_edges, &d.removed_edges] {
        put_varint(out, edges.len() as u64);
        for (u, v, w) in edges {
            put_bytes(out, u.as_bytes());
            put_bytes(out, v.as_bytes());
            put_varint(out, *w);
        }
    }
    put_varint(out, d.weight_changes.len() as u64);
    for (u, v, a, b) in &d.weight_changes {
        put_bytes(out, u.as_bytes());
        put_bytes(out, v.as_bytes());
        put_varint(out, *a);
        put_varint(out, *b);
    }
    put_varint(out, d.node_attr_changes.len() as u64);
    for (n, k, a, b) in &d.node_attr_changes {
        put_bytes(out, n.as_bytes());
        put_bytes(out, k.as_bytes());
        put_option(out, a);
        put_option(out, b);
    }
    put_varint(out, d.edge_attr_changes.len() as u64);
    for (u, v, k, a, b) in &d.edge_attr_changes {
        put_bytes(out, u.as_bytes());
        put_bytes(out, v.as_bytes());
        put_bytes(out, k.as_bytes());
        put_option(out, a);
        put_option(out, b);
    }
}

fn name(r: &mut Reader<'_>, what: &str) -> Result<Arc<str>> {
    Ok(Arc::from(r.text(what)?))
}

fn option(r: &mut Reader<'_>) -> Result<Option<Value>> {
    match r.byte("attribute presence")? {
        0 => Ok(None),
        1 => Ok(Some(r.value(0)?)),
        other => Err(invalid(format!("invalid attribute presence byte {other}"))),
    }
}

fn decode_changes(r: &mut Reader<'_>) -> Result<GraphDiff> {
    let mut d = GraphDiff::default();
    for nodes in [&mut d.added_nodes, &mut d.removed_nodes] {
        for _ in 0..r.count("node count", 1)? {
            nodes.push(name(r, "node ID")?);
        }
    }
    for edges in [&mut d.added_edges, &mut d.removed_edges] {
        for _ in 0..r.count("edge count", 3)? {
            edges.push((
                name(r, "edge tail")?,
                name(r, "edge head")?,
                r.varint("edge weight")?,
            ));
        }
    }
    for _ in 0..r.count("weight change count", 4)? {
        d.weight_changes.push((
            name(r, "edge tail")?,
            name(r, "edge head")?,
            r.varint("old weight")?,
            r.varint("new weight")?,
        ));
    }
    for _ in 0..r.count("node attribute change count", 4)? {
        d.node_attr_changes.push((
            name(r, "node ID")?,
            name(r, "attribute key")?,
            option(r)?,
            option(r)?,
        ));
    }
    for _ in 0..r.count("edge attribute change count", 5)? {
        d.edge_attr_changes.push((
            name(r, "edge tail")?,
            name(r, "edge head")?,
            name(r, "attribute key")?,
            option(r)?,
            option(r)?,
        ));
    }
    Ok(d)
}

enum Payload {
    Root(Vec<u8>),
    Changes(GraphDiff),
}

struct Object {
    parent: Option<CommitId>,
    message: String,
    timestamp: Option<i64>,
    payload: Payload,
}

fn decode_object(data: &[u8]) -> Result<Object> {
    let mut r = Reader::new(data);
    if r.raw(8, "object magic")? != OBJECT_MAGIC {
        return Err(invalid("not a chronograph commit object (bad magic)"));
    }
    let format = r.raw(2, "object format")?;
    if u16::from_le_bytes([format[0], format[1]]) != OBJECT_FORMAT {
        return Err(invalid("unsupported commit object format"));
    }
    let kind = r.byte("object kind")?;
    let parent = match kind {
        KIND_ROOT => None,
        KIND_CHANGE => {
            let mut id = [0u8; 32];
            id.copy_from_slice(r.raw(32, "parent ID")?);
            Some(CommitId(id))
        }
        other => return Err(invalid(format!("unknown commit object kind {other}"))),
    };
    let message = r.text("commit message")?.to_owned();
    let timestamp = match r.byte("timestamp presence")? {
        0 => None,
        1 => Some(unzigzag(r.varint("timestamp")?)),
        other => return Err(invalid(format!("invalid timestamp presence byte {other}"))),
    };
    let payload = match parent {
        None => Payload::Root(r.bytes("root content")?.to_vec()),
        Some(_) => Payload::Changes(decode_changes(&mut r)?),
    };
    if r.remaining() != 0 {
        return Err(invalid("trailing bytes after the commit object"));
    }
    Ok(Object {
        parent,
        message,
        timestamp,
        payload,
    })
}

/// One commit as stored in a repository (see [`Repository::log`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    /// The commit's ID.
    pub id: CommitId,
    /// Its parent's ID (`None` for a root).
    pub parent: Option<CommitId>,
    /// The commit message.
    pub message: String,
    /// The commit timestamp, if any.
    pub timestamp: Option<i64>,
}

fn io_error(path: &Path, e: io::Error) -> Error {
    Error::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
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

/// Creates a new temporary file next to `path`, trying other names while one is taken (by
/// another writer, or a stale file); returns its path and the open file. A name that is taken is
/// never touched.
fn create_temp(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let mut attempts = 0;
    loop {
        #[cfg(test)]
        let tmp = tests::forced_temp_name().unwrap_or_else(|| temp_path(path));
        #[cfg(not(test))]
        let tmp = temp_path(path);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 100 => {
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Whether an I/O error means "try again shortly" (Windows reports files being deleted or held
/// by another process as permission errors or sharing violations).
fn transient(e: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    cfg!(windows)
        && (e.kind() == io::ErrorKind::PermissionDenied
            || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Repeats `f` briefly while the platform reports a transient sharing violation.
fn retrying<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempts = 0;
    loop {
        match f() {
            Err(e) if transient(&e) && attempts < 200 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

fn read_retrying(path: &Path) -> io::Result<Vec<u8>> {
    retrying(|| fs::read(path))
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
fn write_atomic(
    path: &Path,
    data: &[u8],
    keep_existing: bool,
    ready: impl Fn() -> Result<()>,
) -> Result<()> {
    let dir = parent_dir(path);
    let mut restarts = 0;
    loop {
        // Only a temporary file this call created is ever removed.
        let (tmp, mut file) = create_temp(path).map_err(|e| io_error(dir, e))?;
        #[cfg(test)]
        tests::step("write: begun");
        let written = ready().and_then(|()| {
            #[cfg(test)]
            tests::step("write: ready");
            let written = file.write_all(data).and_then(|()| file.sync_all());
            written.map_err(|e| io_error(&tmp, e))
        });
        drop(file);
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let renamed = retrying(|| {
            if keep_existing && path.exists() {
                return Ok(false);
            }
            fs::rename(&tmp, path).map(|()| true)
        });
        match renamed {
            Ok(true) => {
                #[cfg(test)]
                tests::observe(tests::Event::Renamed(path.to_path_buf()));
                break;
            }
            Ok(false) => {
                let _ = fs::remove_file(&tmp);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && !tmp.exists() && restarts < 100 => {
                restarts += 1;
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(io_error(path, e));
            }
        }
    }
    #[cfg(test)]
    tests::step("write: done");
    sync_dir(dir)
}

/// The first bytes of an object: enough for [`parse_header`].
fn read_header(path: &Path) -> io::Result<Vec<u8>> {
    retrying(|| {
        let mut header = Vec::with_capacity(43);
        fs::File::open(path)?.take(43).read_to_end(&mut header)?;
        Ok(header)
    })
}

/// The parent that an object's header names (`None` for a root); `None` if it is no header.
fn parse_header(header: &[u8]) -> Option<Option<CommitId>> {
    if header.len() < 11
        || &header[..8] != OBJECT_MAGIC
        || u16::from_le_bytes([header[8], header[9]]) != OBJECT_FORMAT
    {
        return None;
    }
    match header[10] {
        KIND_ROOT => Some(None),
        KIND_CHANGE => Some(Some(CommitId(header.get(11..43)?.try_into().ok()?))),
        _ => None,
    }
}

/// The parent of commit `id`, whose object begins with `header`.
fn parent_in(id: CommitId, header: &[u8]) -> Result<Option<CommitId>> {
    parse_header(header)
        .ok_or_else(|| invalid(format!("commit object {id} is corrupted (bad header)")))
}

/// The directory holding `path` (`.` for a bare file name).
fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// `path` made absolute against the current directory (without resolving links).
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|e| io_error(path, e))
}

/// Makes the entries of directory `dir` (files and directories created, renamed or removed in
/// it) durable. On POSIX the directory is synced and a failure is an error, so that no write is
/// reported as done before it would survive a crash. Elsewhere (Windows) the standard library
/// cannot sync a directory, and the file system's metadata journal is relied upon.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(test)]
    tests::observe_sync(dir)?;
    if cfg!(unix) {
        fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| io_error(dir, e))?;
    }
    Ok(())
}

/// Creates directory `dir` and its missing ancestors, syncing the parent of every directory it
/// creates (see [`sync_dir`]), so that each new directory is durable before anything is written
/// into it.
fn create_dirs(dir: &Path) -> Result<()> {
    let mut missing = Vec::new();
    let mut cur = dir;
    while !cur.as_os_str().is_empty() && !cur.is_dir() {
        missing.push(cur);
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    for d in missing.into_iter().rev() {
        match fs::create_dir(d) {
            Ok(()) => {}
            // Created by another writer at the same moment: sync its entry all the same.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && d.is_dir() => {}
            Err(e) => return Err(io_error(d, e)),
        }
        #[cfg(test)]
        tests::observe(tests::Event::Created(d.to_path_buf()));
        sync_dir(parent_dir(d))?;
    }
    Ok(())
}

/// The names in directory `dir`, and whether each one is a directory or a link to one (what is
/// stored there belongs to the repository, too). What disappears meanwhile is left out.
fn read_entries(dir: &Path) -> io::Result<Vec<(OsString, bool)>> {
    retrying(|| {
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
fn entries_in(dir: &Path) -> io::Result<Vec<(OsString, bool)>> {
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

/// Removes directory `dir` and its subdirectories if none of them holds a file; otherwise fails,
/// keeping every directory that holds one.
fn remove_empty_dirs(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_empty_dirs(&entry.path())?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                "the directory holds a ref or a lock",
            ));
        }
    }
    remove_empty_dir(dir)
}

/// Removes directory `dir` if it is empty. A link to a directory stays: Windows would remove the
/// link even if the directory holds something, which nobody would find any more.
fn remove_empty_dir(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir)?.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "a link to a directory",
        ));
    }
    fs::remove_dir(dir)
}

/// An exclusive lock file, removed on drop.
struct LockFile(PathBuf);

impl LockFile {
    fn acquire(path: PathBuf, timeout: Duration) -> Result<LockFile> {
        let start = Instant::now();
        let mut pause = Duration::from_millis(1);
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", std::process::id());
                    return Ok(LockFile(path));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists || transient(&e) => {
                    if start.elapsed() >= timeout {
                        return Err(Error::Locked(path.display().to_string()));
                    }
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(20));
                }
                Err(e) => return Err(io_error(&path, e)),
            }
        }
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Device names Windows reserves in every directory.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub(crate) fn check_ref_name(name: &str) -> Result<()> {
    let segment_ok = |s: &str| {
        let stem = s.split('.').next().unwrap_or(s).to_ascii_lowercase();
        !s.is_empty()
            && !s.starts_with('.')
            && !s.ends_with('.')
            && !s.ends_with(".lock")
            && !RESERVED.contains(&stem.as_str())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    };
    if name.len() <= 200 && name.split('/').all(segment_ok) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "{name:?} is not a valid ref name: use '/'-separated parts of letters, digits, '-', \
             '_' and '.', not starting or ending with '.', not ending with \".lock\" and not a \
             reserved device name"
        )))
    }
}

/// A repository of version histories on disk (see the module documentation). `Send + Sync`;
/// several handles, threads and processes may use one repository at the same time.
///
/// A handle remembers the versions it stored or loaded and keeps one lineage per history: every
/// version it loads that shares a stored commit with them belongs to the lineage remembered
/// first, so the versions it loads can be diffed, merged and rebased with each other and with
/// the snapshots of that lineage. A snapshot of an independently built lineage with equal
/// commits is stored as given, but its commits load on the remembered lineage. What reaches a ref
/// is compared by commit ID ([`Repository::publish`], [`Repository::update`]), so there such a
/// snapshot is as good as a loaded one.
///
/// ```
/// use chronograph_core::{Graph, Repository};
///
/// let dir = std::env::temp_dir().join(format!("chronograph-doc-{}", std::process::id()));
/// let repo = Repository::init(&dir)?;
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b"])?;
/// let v1 = g.commit("nodes");
/// let id = repo.publish("main", &v1, None)?.commit_id();
/// let other = Repository::open(&dir)?;            // for example in another process
/// let loaded = other.checkout("main")?;
/// assert_eq!((loaded.commit_id(), loaded.message()), (id, "nodes"));
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub struct Repository {
    root: PathBuf,
    lock_timeout: Duration,
    /// Remembered versions: a snapshot whose history contains the version, and the version.
    loaded: Mutex<HashMap<CommitId, (Snapshot, VersionId)>>,
}

impl fmt::Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("path", &self.root)
            .finish()
    }
}

impl Repository {
    /// Creates a repository at `path` (and missing parent directories), or opens the one there.
    /// A relative `path` is resolved against the current directory now (see
    /// [`Repository::path`]).
    pub fn init(path: impl AsRef<Path>) -> Result<Repository> {
        let root = absolute(path.as_ref())?;
        for dir in [root.join("objects"), root.join("refs")] {
            create_dirs(&dir)?;
        }
        let marker = root.join(MARKER);
        if !marker.exists() {
            write_atomic(&marker, MARKER_TEXT.as_bytes(), true, || Ok(()))?;
        }
        Repository::open(root)
    }

    /// Opens an existing repository; `Io` if `path` is not one. A relative `path` is resolved
    /// against the current directory now (see [`Repository::path`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Repository> {
        let repo = Repository {
            root: absolute(path.as_ref())?,
            lock_timeout: Duration::from_secs(10),
            loaded: Mutex::new(HashMap::new()),
        };
        repo.check()?;
        Ok(repo)
    }

    /// Checks that the directory is there and holds a repository of a format this version reads.
    pub(crate) fn check(&self) -> Result<()> {
        let marker = self.root.join(MARKER);
        match fs::read_to_string(&marker) {
            Ok(text) if text == MARKER_TEXT => Ok(()),
            Ok(_) => Err(Error::Io {
                path: marker.display().to_string(),
                message: "unsupported repository format".into(),
            }),
            Err(e) => Err(Error::Io {
                path: self.root.display().to_string(),
                message: format!("not a chronograph repository ({e})"),
            }),
        }
    }

    /// How long ref updates wait for another writer's lock before failing with `Locked`
    /// (default 10 seconds).
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// The repository directory, always absolute: a relative path given to [`Repository::init`]
    /// or [`Repository::open`] is resolved against the current directory when the handle is
    /// created, so a later change of the working directory does not move the handle.
    pub fn path(&self) -> &Path {
        &self.root
    }

    fn object_path(&self, id: CommitId) -> PathBuf {
        let hex = id.to_string();
        self.root.join("objects").join(&hex[..2]).join(&hex[2..])
    }

    /// Where object `id` is while a garbage collection decides whether to delete it (see [`gc`]):
    /// "in the trash", in the same directory under another name.
    fn trash_path(&self, id: CommitId) -> PathBuf {
        self.object_path(id).with_extension("trash")
    }

    /// Whether the commit (and therefore its whole history) is stored.
    pub fn contains(&self, id: CommitId) -> bool {
        self.trashed(id).is_some()
    }

    /// The commits of `id`'s history that are only in the trash, newest first, down to the first
    /// one that is not, whose history is safe (see [`gc`]); none if `id` is not in the trash.
    /// `None` if one is nowhere.
    fn trashed(&self, id: CommitId) -> Option<Vec<CommitId>> {
        let mut chain = Vec::new();
        let mut walk = Walk::default();
        let mut cur = Some(id);
        while let Some(c) = cur {
            if self.object_path(c).is_file() {
                break;
            }
            match read_header(&self.trash_path(c)) {
                Ok(header) => {
                    walk.visit(c).ok()?;
                    chain.push(c);
                    cur = parse_header(&header)?;
                }
                // Stored again between the two looks.
                Err(_) if self.object_path(c).is_file() => break,
                Err(_) => return None,
            }
        }
        Some(chain)
    }

    /// Makes sure that a garbage collection will not delete commit `id` once the caller has built
    /// on it: stores what is in the trash again (see [`gc`]). `false` if the commit is not stored
    /// (any more).
    fn secure(&self, id: CommitId) -> Result<bool> {
        for _ in 0..COLLECTED_ATTEMPTS {
            let Some(chain) = self.trashed(id) else {
                break;
            };
            let again = chain.iter().rev().try_for_each(|&c| {
                #[cfg(test)]
                tests::step("secure");
                self.store_again(c)
            });
            match again {
                Err(Error::CommitNotFound(_)) => {} // Deleted since: look again.
                other => return other.map(|()| true),
            }
        }
        Ok(false)
    }

    /// Stores object `id` from the trash, durably. The copy there stays: only a collection empties
    /// the trash.
    fn store_again(&self, id: CommitId) -> Result<()> {
        let bytes = self.read_checked(id)?;
        self.write_object(id, parent_in(id, &bytes)?, &bytes)
    }

    /// [`Repository::secure`], with `CommitNotFound` instead of `false`.
    fn require(&self, id: CommitId) -> Result<()> {
        if self.secure(id)? {
            Ok(())
        } else {
            Err(Error::CommitNotFound(id.to_string()))
        }
    }

    /// Makes commit `id` count as used just now, which is what the minimum age of a garbage
    /// collection is measured from; `false` if it is not stored.
    fn touch(&self, id: CommitId) -> Result<bool> {
        let path = self.object_path(id);
        while self.secure(id)? {
            #[cfg(test)]
            tests::step("touch: found");
            let file = OpenOptions::new().write(true).open(&path);
            #[cfg(test)]
            tests::step("touch: opened");
            match file.and_then(|f| f.set_modified(SystemTime::now())) {
                // Otherwise a collection has moved it, perhaps after a look at its age.
                Ok(()) if path.is_file() => return Ok(true),
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    // On POSIX only its owner may set the time of a file, but everybody who can
                    // write to the directory can put an equal file in its place.
                    let bytes = self.read_checked(id)?;
                    let parent = parent_in(id, &bytes)?;
                    self.write_new(&path, parent, &bytes, false)?;
                    return Ok(true);
                }
                _ => {}
            }
        }
        Ok(false)
    }

    /// Reads object `id` with `read`, from the trash if it is there. It can be stored again and
    /// deleted from the trash in between, so its own name is tried again.
    fn find_object<T>(&self, id: CommitId, read: impl Fn(&Path) -> io::Result<T>) -> Result<T> {
        let object = self.object_path(id);
        for path in [&object, &self.trash_path(id), &object] {
            match read(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => return other.map_err(|e| io_error(path, e)),
            }
        }
        Err(Error::CommitNotFound(id.to_string()))
    }

    /// The bytes of object `id`, checked against the ID.
    fn read_checked(&self, id: CommitId) -> Result<Vec<u8>> {
        let bytes = self.find_object(id, read_retrying)?;
        if sha256(&bytes) != id.0 {
            return Err(invalid(format!(
                "commit object {id} is corrupted (its content does not match its ID)"
            )));
        }
        Ok(bytes)
    }

    fn read_object(&self, id: CommitId) -> Result<(Vec<u8>, Object)> {
        let bytes = self.read_checked(id)?;
        let object = decode_object(&bytes)?;
        Ok((bytes, object))
    }

    /// The parent of stored commit `id`, read from the object's header alone (objects are
    /// checked when they are stored, and again whenever they are read in full).
    fn parent_of(&self, id: CommitId) -> Result<Option<CommitId>> {
        parent_in(id, &self.find_object(id, read_header)?)
    }

    /// Writes object `id` and returns once it is durable. `CommitNotFound` if its parent is not
    /// stored.
    fn write_object(&self, id: CommitId, parent: Option<CommitId>, bytes: &[u8]) -> Result<()> {
        let path = self.object_path(id);
        let dir = path.parent().expect("objects live in a directory");
        if path.is_file() {
            // Another writer got there first and may not have synced it yet.
            return sync_dir(dir);
        }
        create_dirs(dir)?;
        self.write_new(&path, parent, bytes, true)
    }

    fn write_new(
        &self,
        path: &Path,
        parent: Option<CommitId>,
        bytes: &[u8],
        keep_existing: bool,
    ) -> Result<()> {
        write_atomic(path, bytes, keep_existing, || {
            parent.map_or(Ok(()), |parent| self.require(parent))
        })
    }

    fn lookup(&self, id: CommitId) -> Option<(Snapshot, VersionId)> {
        self.loaded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    /// Remembers the identified versions of `snapshot`'s history that are not remembered yet, and
    /// returns the remembered version of its tip. A handle keeps one lineage per history: if
    /// `snapshot` reaches a remembered commit through another in-memory version (a history built
    /// independently, with equal commits), its newer commits are not remembered, so that `load`
    /// rebuilds them on the remembered lineage, and `None` is returned (unless its tip itself
    /// is remembered).
    fn remember(&self, snapshot: &Snapshot) -> Option<(Snapshot, VersionId)> {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        let mut new = Vec::new();
        let mut cur = Some(&snapshot.inner.meta);
        while let Some(meta) = cur {
            let Some(id) = meta.commit_id.get().map(|id| CommitId(**id)) else {
                break;
            };
            if let Some(entry) = loaded.get(&id) {
                if entry.1 != meta.id() {
                    return new.is_empty().then(|| entry.clone());
                }
                break;
            }
            new.push((id, meta.id()));
            cur = meta.parent.as_ref();
        }
        for (id, version) in new {
            loaded.insert(id, (snapshot.clone(), version));
        }
        let tip = CommitId(**snapshot.inner.meta.commit_id.get()?);
        loaded.get(&tip).cloned()
    }

    /// Forgets the remembered versions (see the type documentation), releasing their memory.
    pub fn forget(&self) {
        self.loaded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Stores every commit of `snapshot`'s history that is not stored yet (ancestors first) and
    /// returns its commit ID. `O(new commits)` after the commit IDs are known. No ref reaches the
    /// commit yet: [`Repository::gc`] keeps it for its minimum age, counted from now.
    pub fn store(&self, snapshot: &Snapshot) -> Result<CommitId> {
        let id = snapshot.commit_id();
        // A garbage collection may remove the stored commits that the new ones build on.
        for _ in 0..PUBLISH_ATTEMPTS {
            if self.store_missing(snapshot, id)? {
                self.remember(snapshot);
                return Ok(id);
            }
        }
        Err(Error::CommitNotFound(id.to_string()))
    }

    /// One attempt of [`Repository::store`]; `false` if a commit was removed meanwhile.
    fn store_missing(&self, snapshot: &Snapshot, id: CommitId) -> Result<bool> {
        let mut missing = Vec::new();
        let mut cur = Some(&snapshot.inner.meta);
        while let Some(meta) = cur {
            if self.contains(known_id(meta)) {
                break;
            }
            missing.push(meta);
            cur = meta.parent.as_ref();
        }
        if missing.is_empty() {
            // Without the right to touch it, the commit is stored all the same.
            return Ok(self.touch(id).unwrap_or(true));
        }
        for meta in missing.into_iter().rev() {
            let parent = meta.parent.as_deref().map(known_id);
            match self.write_object(known_id(meta), parent, &encode_object(snapshot, meta)) {
                Err(Error::CommitNotFound(_)) => return Ok(false),
                other => other?,
            }
        }
        Ok(true)
    }

    /// The version `id` as a snapshot. A handle keeps one lineage per history: a version
    /// remembered by this handle (stored or loaded through it), or one sharing a stored commit
    /// with a remembered version, belongs to the remembered lineage (its newer commits are
    /// rebuilt on it); otherwise the history is rebuilt from its root object as a new lineage.
    /// Only the objects of the commits not remembered are read: every object read is checked
    /// against its ID, and every rebuilt commit must reproduce it, but a remembered version is
    /// returned from memory without touching the disk. To check what is stored, load through a
    /// fresh handle or after [`Repository::forget`]. `CommitNotFound` if `id` is not stored,
    /// `InvalidFormat` for a corrupted repository.
    pub fn load(&self, id: CommitId) -> Result<Snapshot> {
        loop {
            if let Some((s, v)) = self.lookup(id) {
                return s.ancestor(v);
            }
            let tip = self.rebuild(id)?;
            // A concurrent load may have remembered another lineage of this history meanwhile:
            // that lineage wins, and the history is rebuilt again on it.
            if let Some((s, v)) = self.remember(&tip) {
                return s.ancestor(v);
            }
        }
    }

    /// Rebuilds the history of `id` from its objects, back to its root or to the newest
    /// remembered version on it (whose lineage it continues).
    fn rebuild(&self, id: CommitId) -> Result<Snapshot> {
        let mut chain: Vec<(CommitId, Object)> = Vec::new();
        let mut base = None;
        let mut cur = id;
        loop {
            if let Some((s, v)) = self.lookup(cur) {
                base = Some(s.ancestor(v)?);
                break;
            }
            let (_, object) = self.read_object(cur)?;
            let parent = object.parent;
            chain.push((cur, object));
            match parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        let mut tip = match base {
            Some(b) => b,
            None => {
                let (root_id, root) = chain.pop().expect("the walk ends at a root object");
                let Payload::Root(content) = root.payload else {
                    unreachable!("an object without parent is a root")
                };
                let snap = Snapshot::from_bytes(&content)?;
                if snap.message() != root.message
                    || snap.timestamp() != root.timestamp
                    || snap.commit_id() != root_id
                {
                    return Err(invalid(format!(
                        "root commit {root_id} does not reproduce its ID"
                    )));
                }
                snap
            }
        };
        for (cid, object) in chain.into_iter().rev() {
            let Payload::Changes(changes) = object.payload else {
                return Err(invalid(format!("commit {cid} is a root inside a history")));
            };
            let mut w = tip.branch();
            w.apply_diff(&changes)
                .map_err(|e| invalid(format!("commit {cid} does not apply to its parent: {e}")))?;
            let next = match object.timestamp {
                Some(t) => w.commit_at(&object.message, t).map_err(|e| {
                    // A stored history that cannot be replayed is corrupted, not a bad argument.
                    let why = match e {
                        Error::InvalidArgument(m) => m,
                        other => other.to_string(),
                    };
                    invalid(format!("commit {cid} cannot follow its parent: {why}"))
                })?,
                None => w.commit(&object.message),
            };
            if next.commit_id() != cid {
                return Err(invalid(format!("commit {cid} does not reproduce its ID")));
            }
            tip = next;
        }
        Ok(tip)
    }

    /// The commits of `id`'s history, oldest first.
    pub fn log(&self, id: CommitId) -> Result<Vec<CommitInfo>> {
        let mut out = Vec::new();
        let mut cur = Some(id);
        while let Some(c) = cur {
            let (_, object) = self.read_object(c)?;
            cur = object.parent;
            out.push(CommitInfo {
                id: c,
                parent: object.parent,
                message: object.message,
                timestamp: object.timestamp,
            });
        }
        out.reverse();
        Ok(out)
    }

    /// Whether commit `ancestor` is `descendant` or one of its ancestors (both stored).
    /// `O(depth)` reads of object headers in constant space; `InvalidFormat` if corrupted headers
    /// lead round in circles.
    pub fn is_ancestor(&self, ancestor: CommitId, descendant: CommitId) -> Result<bool> {
        if !self.contains(ancestor) {
            return Err(Error::CommitNotFound(ancestor.to_string()));
        }
        let mut walk = Walk::default();
        let mut cur = Some(descendant);
        while let Some(c) = cur {
            if c == ancestor {
                return Ok(true);
            }
            walk.visit(c)?;
            cur = self.parent_of(c)?;
        }
        Ok(false)
    }

    fn ref_path(&self, name: &str) -> Result<PathBuf> {
        check_ref_name(name)?;
        let mut path = self.root.join("refs");
        for part in name.split('/') {
            path.push(part);
        }
        Ok(path)
    }

    /// The commit a ref points to, `None` if there is no such ref. Names are compared exactly, also
    /// where the file system ignores case: `MAIN` is not `main`.
    pub fn get_ref(&self, name: &str) -> Result<Option<CommitId>> {
        self.read_ref(name, true)
    }

    /// The commit in the file of ref `name`. Where the file system ignores case, the file opens
    /// under other spellings of its name, too; with `exact` those are no refs.
    fn read_ref(&self, name: &str, exact: bool) -> Result<Option<CommitId>> {
        let path = self.ref_path(name)?;
        // A directory holds the refs nested below `name`, which is not a ref itself.
        if path.is_dir() {
            return Ok(None);
        }
        match read_retrying(&path) {
            Ok(_) if exact && !self.is_spelled(name)? => Ok(None),
            Ok(bytes) => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| text.trim_end().parse().ok())
                .map(Some)
                .ok_or_else(|| invalid(format!("ref {name:?} is corrupted"))),
            // Absent, or below a ref (a file where a directory would be).
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(_) if path.is_dir() => Ok(None),
            Err(e) => Err(io_error(&path, e)),
        }
    }

    /// Whether ref `name`, whose file exists under some spelling, has exactly this one.
    fn is_spelled(&self, name: &str) -> Result<bool> {
        let refs = self.root.join("refs");
        // Windows knows the real name of an open file; asking for it saves reading directories.
        if cfg!(windows)
            && let Ok(real) = fs::canonicalize(refs.join(name))
            && real.ends_with(name)
        {
            return Ok(true);
        }
        let swap = |c: char| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c.to_ascii_uppercase()
            }
        };
        let other: String = name.chars().map(swap).collect();
        if other == name || !refs.join(other).exists() {
            return Ok(true); // No letters, or a file system that tells the two apart.
        }
        let mut dir = refs;
        for part in name.split('/') {
            let entries = entries_in(&dir).map_err(|e| io_error(&dir, e))?;
            if !entries.iter().any(|(name, _)| *name == part) {
                return Ok(false);
            }
            dir.push(part);
        }
        Ok(true)
    }

    /// Checks that ref `name` can be created: no ref, and no directory of refs, may have the same
    /// name in other letters' case, because many file systems take the two for one file. The rule
    /// is the same on every file system, so that a repository can be copied to any other
    /// (`InvalidArgument`). Nor can a ref be nested below another (`Io`). An empty directory left
    /// behind is no obstacle and is removed.
    fn check_new_ref(&self, name: &str) -> Result<()> {
        let refuse = |why: String| {
            Err(Error::InvalidArgument(format!(
                "ref {name:?} cannot be created: {why}"
            )))
        };
        if name
            .split('/')
            .any(|p| p.to_ascii_lowercase().ends_with(".lock"))
        {
            return refuse("names ending with \".lock\" are lock files".into());
        }
        let nested = |path: &Path, while_what: String| {
            Err(Error::Io {
                path: path.display().to_string(),
                message: format!("ref {name:?} cannot be created while {while_what}"),
            })
        };
        let mut path = self.root.join("refs");
        let mut above = String::new();
        for part in name.split('/') {
            for (found, _) in entries_in(&path).map_err(|e| io_error(&path, e))? {
                if found != part
                    && found.eq_ignore_ascii_case(part)
                    && remove_empty_dirs(&path.join(&found)).is_err()
                    && path.join(&found).exists()
                {
                    return refuse(format!(
                        "\"{above}{}\" exists, and names that differ only in letter case are the \
                         same file on many systems",
                        found.to_string_lossy()
                    ));
                }
            }
            path.push(part);
            above.push_str(part);
            if above != name {
                if path.is_file() {
                    return nested(&path, format!("ref {above:?} exists"));
                }
                above.push('/');
            }
        }
        if path.is_dir() && remove_empty_dirs(&path).is_err() && path.is_dir() {
            return nested(&path, "refs nested below it exist".into());
        }
        Ok(())
    }

    /// Every ref and the commit it points to, sorted by name.
    pub fn refs(&self) -> Result<Vec<(String, CommitId)>> {
        let mut names = Vec::new();
        // The directories still to be read, and what the names of the refs in them begin with.
        let mut dirs = vec![(self.root.join("refs"), String::new())];
        while let Some((dir, above)) = dirs.pop() {
            let entries = match read_entries(&dir) {
                // Removed meanwhile with the last ref in it (see `prune_ref_dirs`).
                Err(e) if e.kind() == io::ErrorKind::NotFound && !above.is_empty() => continue,
                other => other.map_err(|e| io_error(&dir, e))?,
            };
            for (entry, is_dir) in entries {
                let name = entry.to_string_lossy();
                if name.starts_with('.') || name.ends_with(".lock") {
                    continue;
                }
                if is_dir {
                    dirs.push((dir.join(&entry), format!("{above}{name}/")));
                } else {
                    names.push(format!("{above}{name}"));
                }
            }
        }
        #[cfg(test)]
        tests::step("refs: listed");
        names.sort();
        let mut out = Vec::new();
        for name in names {
            if check_ref_name(&name).is_err() {
                continue;
            }
            // The directories say how the names are spelled.
            if let Some(id) = self.read_ref(&name, false)? {
                out.push((name, id));
            }
        }
        Ok(out)
    }

    /// Compare-and-swap: points ref `name` at `new` (`None` deletes it) if it currently points at
    /// `expected` (`None`: the ref must not exist); `RefConflict` otherwise. Runs under the ref's
    /// lock file (`Locked` if another writer holds it longer than the lock timeout).
    /// `CommitNotFound` if `new` is not stored. A ref and a ref nested below it (`a` and `a/b`)
    /// cannot coexist (`Io`); the directories of nested refs are removed with their last ref.
    /// Deleting a ref that does not exist (`None`, `None`) changes nothing, also for the name of
    /// a directory of nested refs.
    ///
    /// Many file systems ignore the case of names, so on every one of them a ref cannot be
    /// created beside a ref or a directory of refs whose name differs from its own only in case
    /// (`InvalidArgument`).
    pub fn update_ref(
        &self,
        name: &str,
        new: Option<CommitId>,
        expected: Option<CommitId>,
    ) -> Result<()> {
        let path = self.ref_path(name)?;
        if let Some(id) = new
            && !self.contains(id)
        {
            return Err(Error::CommitNotFound(id.to_string()));
        }
        if new.is_some() && expected.is_none() && self.get_ref(name)?.is_none() {
            // Before a directory is created for it; the check that counts is under the lock.
            self.check_new_ref(name)?;
        }
        let dir = path.parent().expect("refs live in a directory");
        if (new.is_none() || expected.is_some()) && !dir.is_dir() {
            // Without its directory the ref does not exist: nothing to lock, move or delete.
            return match expected {
                None => Ok(()),
                Some(e) => Err(Error::RefConflict {
                    name: name.into(),
                    expected: Some(e.to_string()),
                    actual: None,
                }),
            };
        }
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let mut attempts = 0;
        let held = loop {
            create_dirs(dir)?;
            match LockFile::acquire(lock.clone(), self.lock_timeout) {
                // A writer removed the (empty) directory meanwhile: create it again.
                Err(Error::Io { .. }) if !dir.is_dir() && attempts < 100 => attempts += 1,
                other => break other?,
            }
        };
        #[cfg(test)]
        tests::step("ref: locked");
        let actual = self.get_ref(name)?;
        if actual != expected {
            return Err(Error::RefConflict {
                name: name.into(),
                expected: expected.map(|c| c.to_string()),
                actual: actual.map(|c| c.to_string()),
            });
        }
        if actual.is_none() {
            // Nothing to delete (`path` may be the directory of other refs, which stay), or a
            // name that cannot be created.
            let refused = match new {
                Some(_) => self.check_new_ref(name).err(),
                None => None,
            };
            if new.is_none() || refused.is_some() {
                drop(held);
                self.prune_ref_dirs(dir);
                return refused.map_or(Ok(()), Err);
            }
        }
        if let Some(old) = actual
            && new != actual
            && !new.is_some_and(|id| matches!(self.parent_of(id), Ok(Some(p)) if p == old))
        {
            // Perhaps no ref reaches it any more: its minimum age counts from now. Best effort,
            // because the ref can be moved without the right to touch the commit.
            let _ = self.touch(old);
        }
        match new {
            Some(id) => {
                let content = format!("{id}\n");
                let written = write_atomic(&path, content.as_bytes(), false, || self.require(id));
                if written.is_err() && actual.is_none() {
                    drop(held);
                    self.prune_ref_dirs(dir);
                }
                written
            }
            None => {
                match fs::remove_file(&path) {
                    Ok(()) => {
                        #[cfg(test)]
                        tests::observe(tests::Event::Removed(path.clone()));
                        sync_dir(dir)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(&path, e)),
                }
                drop(held);
                self.prune_ref_dirs(dir);
                Ok(())
            }
        }
    }

    /// Removes the empty directories from `dir` up to the `refs` directory, left behind once
    /// the last ref nested in them is gone. Best effort: a directory holding a ref or a lock
    /// stays, and a writer whose directory disappears creates it again.
    fn prune_ref_dirs(&self, dir: &Path) {
        let refs = self.root.join("refs");
        let mut cur = dir;
        while cur != refs && cur.starts_with(&refs) && remove_empty_dir(cur).is_ok() {
            match cur.parent() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
    }

    /// The version ref `name` points to (`RefNotFound` if there is none).
    pub fn checkout(&self, name: &str) -> Result<Snapshot> {
        match self.tip(name)? {
            Some((_, tip)) => Ok(tip),
            None => Err(Error::RefNotFound(name.into())),
        }
    }

    /// The commit ref `name` points to and its version, `None` if there is no such ref.
    fn tip(&self, name: &str) -> Result<Option<(CommitId, Snapshot)>> {
        let mut attempts = 0;
        loop {
            let Some(id) = self.get_ref(name)? else {
                return Ok(None);
            };
            #[cfg(test)]
            tests::step("tip: read");
            match self.load(id) {
                // The ref has moved on, and a garbage collection removed what it held before.
                Err(Error::CommitNotFound(_))
                    if attempts < PUBLISH_ATTEMPTS && self.get_ref(name)? != Some(id) =>
                {
                    attempts += 1;
                }
                loaded => return Ok(Some((id, loaded?))),
            }
        }
    }

    /// Stores `snapshot` and points ref `name` at it, provided the ref still points at `base`
    /// (the commit the snapshot was built from; `None` for a new ref). If another writer moved
    /// the ref in the meantime, the writer's own commits are replayed on the new tip with the
    /// three-way rule of [`crate::rebase`] and the update is retried, so no update is ever lost.
    /// Its own commits are those of `snapshot`'s history after `base` that the tip's history does
    /// not hold; if `snapshot` does not descend from `base` (a merge into another branch, say),
    /// those after the newest commit that both histories hold. Commits are compared by their IDs,
    /// so it does not matter which in-memory version of a commit `snapshot` was built from.
    /// Returns the published version (`snapshot` itself, or its replay on the version of the tip
    /// that this handle loads).
    ///
    /// [`Error::ReplayConflict`] if a commit does not apply on the new tip; `UnrelatedLineage` if
    /// the tip's history holds no commit of `snapshot`'s; `RefConflict` with `expected: base` and
    /// `actual: None` if the ref no longer exists, because there is no tip to replay on and
    /// creating the ref again would undo its deletion (publish with `base` `None` to do that).
    pub fn publish(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
    ) -> Result<Snapshot> {
        let mut snap = snapshot.clone();
        let mut expected = base;
        let mut last = None;
        for _ in 0..PUBLISH_ATTEMPTS {
            let id = self.store(&snap)?;
            #[cfg(test)]
            tests::step("publish: stored");
            match self.update_ref(name, Some(id), expected) {
                Ok(()) => return Ok(snap),
                Err(e @ Error::RefConflict { .. }) => {
                    last = Some(e);
                    let tip = self.tip(name)?;
                    // Every attempt starts from `snapshot`: the last replay holds commits of a
                    // tip that its writer may have withdrawn since.
                    snap = match &tip {
                        Some((id, theirs)) => replay_on(*id, theirs, snapshot, base)?,
                        None if base.is_none() => snapshot.clone(),
                        None => {
                            return Err(Error::RefConflict {
                                name: name.into(),
                                expected: base.map(|c| c.to_string()),
                                actual: None,
                            });
                        }
                    };
                    expected = tip.map(|(id, _)| id);
                }
                // A garbage collection without a minimum age removed what was just stored.
                Err(e @ Error::CommitNotFound(_)) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.expect("at least one attempt failed"))
    }

    /// Serializable read-modify-write of ref `name`. `edit` receives the ref's tip (`None` if
    /// the ref does not exist) and returns the version to publish, built from that tip (for
    /// example `tip.branch()`, edits and a commit); returning the tip itself writes nothing. The
    /// ref moves only if it still points at the tip `edit` saw; otherwise `edit` runs again on
    /// the new tip (up to 1000 times). Unlike [`Repository::publish`], which combines concurrent
    /// changes with the three-way rule, every update sees the result of all earlier ones, so
    /// read-modify-write (counters, checks across the whole graph) is safe. An error from
    /// `edit` aborts the update; `InvalidArgument` if the returned version does not descend
    /// from the tip.
    ///
    /// ```
    /// use chronograph_core::{Error, Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-upd-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// for _ in 0..3 {
    ///     repo.update("counter", |tip| {
    ///         let mut g = tip.map_or_else(Graph::directed, |t| t.branch());
    ///         let n = g.node_count();
    ///         g.add_node(&format!("n{n}"))?;
    ///         Ok::<_, Error>(g.commit("increment"))
    ///     })?;
    /// }
    /// assert_eq!(repo.checkout("counter")?.node_count(), 3);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn update<E, F>(&self, name: &str, mut edit: F) -> std::result::Result<Snapshot, E>
    where
        E: From<Error>,
        F: FnMut(Option<&Snapshot>) -> std::result::Result<Snapshot, E>,
    {
        let mut last = None;
        for _ in 0..PUBLISH_ATTEMPTS {
            let (tip_id, tip) = self.tip(name)?.unzip();
            let next = edit(tip.as_ref())?;
            if let Some(tip) = &tip {
                let (new, old) = (next.commit_id(), tip.commit_id());
                if new == old {
                    return Ok(next);
                }
                let shared =
                    newest_shared(next.meta(), tip.meta()).ok_or(Error::UnrelatedLineage)?;
                if known_id(shared) != old {
                    return Err(Error::InvalidArgument(format!(
                        "the updated version of ref {name:?} must descend from the tip it was \
                         given"
                    ))
                    .into());
                }
            }
            let id = self.store(&next)?;
            match self.update_ref(name, Some(id), tip_id) {
                Ok(()) => return Ok(next),
                Err(e @ (Error::RefConflict { .. } | Error::CommitNotFound(_))) => last = Some(e),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last.expect("at least one attempt failed").into())
    }

    /// Shortens the history of ref `name`: the versions before the last `keep_last` commits are
    /// dropped, and the version they led to becomes the root of a new history
    /// ([`Snapshot::without_history`]), on which the last commits are made again with their
    /// changes, messages and timestamps. Returns the new tip, or the tip itself if there is
    /// nothing before those commits. `RefNotFound` if there is no such ref.
    ///
    /// A commit ID stands for a whole history, so the new commits have **new IDs**, although
    /// their contents are those of the old ones. The old commits stay stored until
    /// [`Repository::gc`] removes them, unless another ref reaches them. For everybody who works
    /// on the old history this is another one: a publish based on it fails with
    /// `UnrelatedLineage`, and a copy of the repository cannot pull the ref (`NotFastForward`)
    /// before its own is deleted. Like [`Repository::update`], this starts again if another
    /// writer moves the ref meanwhile.
    ///
    /// ```
    /// use chronograph_core::{Error, GcOptions, Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-cmp-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// for day in 0..30 {
    ///     repo.update("main", |tip| {
    ///         let mut g = tip.map_or_else(Graph::directed, |t| t.branch());
    ///         g.add_node(&format!("day {day}"))?;
    ///         Ok::<_, Error>(g.commit(&format!("day {day}")))
    ///     })?;
    /// }
    /// let tip = repo.compact_ref("main", 6)?;                       // a root and six commits
    /// assert_eq!((tip.node_count(), repo.log(tip.commit_id())?.len()), (30, 7));
    /// let report = repo.gc(&GcOptions::new().with_min_age(std::time::Duration::ZERO))?;
    /// assert_eq!((report.reachable, report.removed.len()), (7, 30));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn compact_ref(&self, name: &str, keep_last: usize) -> Result<Snapshot> {
        let mut last = None;
        for _ in 0..PUBLISH_ATTEMPTS {
            let (tip_id, tip) = self
                .tip(name)?
                .ok_or_else(|| Error::RefNotFound(name.into()))?;
            let mut kept = Vec::new();
            let mut cut = &tip.inner.meta;
            while kept.len() < keep_last
                && let Some(parent) = &cut.parent
            {
                kept.push(&**cut);
                cut = parent;
            }
            if cut.parent.is_none() {
                return Ok(tip);
            }
            kept.reverse();
            let next = replay(&tip, &kept, &tip.rewind(cut).without_history())?;
            let id = self.store(&next)?;
            match self.update_ref(name, Some(id), Some(tip_id)) {
                Ok(()) => return Ok(next),
                Err(e @ (Error::RefConflict { .. } | Error::CommitNotFound(_))) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.expect("at least one attempt failed"))
    }

    /// Stores a commit object received from elsewhere after checking it: its content must hash
    /// to `id`, decode as a commit object, and its parent (whose presence implies the whole
    /// history's) must already be stored. Storing a present object again is a no-op.
    pub(crate) fn receive_object(&self, id: CommitId, bytes: &[u8]) -> Result<()> {
        if self.contains(id) {
            return Ok(());
        }
        let parent = verify_object(id, bytes)?;
        self.write_object(id, parent, bytes)
    }

    /// The stored bytes of commit object `id`, checked against the ID.
    pub(crate) fn object_bytes(&self, id: CommitId) -> Result<Vec<u8>> {
        Ok(self.read_object(id)?.0)
    }

    /// The commit ref `name` holds, after checking that moving the ref to `id` is a fast-forward:
    /// `NotFastForward` if it holds a commit from which `id` does not descend.
    fn check_fast_forward(&self, name: &str, id: CommitId) -> Result<Option<CommitId>> {
        let current = self.get_ref(name)?;
        if let Some(c) = current
            && c != id
            && !self.is_ancestor(c, id)?
        {
            return Err(Error::NotFastForward {
                name: name.into(),
                current: c.to_string(),
                new: id.to_string(),
            });
        }
        Ok(current)
    }

    /// Moves ref `name` of `repo` to `id` if that is a fast-forward (the ref is absent or `id`
    /// descends from it). If another writer moves the ref meanwhile, the check is repeated
    /// against the new tip, so concurrent pushes see `NotFastForward`, never a conflict.
    pub(crate) fn fast_forward(repo: &Repository, name: &str, id: CommitId) -> Result<CommitId> {
        let mut last = None;
        for _ in 0..PUBLISH_ATTEMPTS {
            let current = repo.check_fast_forward(name, id)?;
            if current == Some(id) {
                return Ok(id);
            }
            match repo.update_ref(name, Some(id), current) {
                Ok(()) => return Ok(id),
                Err(e @ Error::RefConflict { .. }) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.expect("at least one attempt failed"))
    }

    /// Sends ref `name` to `remote` (another repository, or one served over HTTP: see
    /// [`crate::RemoteRepository`]): copies the missing commits, then fast-forwards the remote
    /// ref. `NotFastForward` if the remote moved to a commit the local one does not descend
    /// from: fetch, then either merge the local work into the remote tip
    /// (`merge(&remote_tip, &local, ..)`, whose only parent is the remote tip) or rebase it onto
    /// the remote tip, publish the result and push again. Returns the commit pushed.
    pub fn push<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = self
            .get_ref(name)?
            .ok_or_else(|| Error::RefNotFound(name.into()))?;
        copying(self, remote, id, false, || {
            remote.remote_fast_forward(name, id)
        })
    }

    /// Copies the commits of `remote`'s ref `name` that this repository lacks, without moving
    /// any local ref; returns the remote commit.
    pub fn fetch<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = remote
            .remote_ref(name)?
            .ok_or_else(|| Error::RefNotFound(name.into()))?;
        self.receive(remote, id)?;
        Ok(id)
    }

    /// Copies commit `id` with its history from `remote`. If it is here already, perhaps for long
    /// and without a ref that reaches it, it counts as stored now.
    fn receive<R: Remote + ?Sized>(&self, remote: &R, id: CommitId) -> Result<()> {
        copying(remote, self, id, false, || match self.touch(id) {
            Ok(false) => Err(Error::CommitNotFound(id.to_string())),
            _ => Ok(()), // Without the right to touch it, it is here all the same.
        })
    }

    /// [`Repository::fetch`], then fast-forwards the local ref to the remote commit
    /// (`NotFastForward` if the histories diverged: load the fetched commit, merge the local
    /// work into it or rebase onto it, and publish).
    pub fn pull<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = self.fetch(remote, name)?;
        copying(remote, self, id, true, || {
            Repository::fast_forward(self, name, id)
        })
    }

    /// Creates (or opens) the repository at `path` and copies every ref with its history into
    /// it, fast-forward only (see [`Repository::copy_refs_from`] for what a failure leaves in a
    /// repository that exists). The new handle has this handle's lock timeout, which already
    /// applies to the ref updates of the copy.
    pub fn clone_to(&self, path: impl AsRef<Path>) -> Result<Repository> {
        let dest = Repository::init(path)?.with_lock_timeout(self.lock_timeout);
        dest.copy_refs_from(self)?;
        Ok(dest)
    }

    /// Creates (or opens) the repository at `path` and copies every ref of `remote` with its
    /// history into it, fast-forward only (see [`Repository::copy_refs_from`] for what a failure
    /// leaves in a repository that exists) — for example from a [`crate::RemoteRepository`].
    /// The ref updates use the default lock timeout; to choose another, open the destination
    /// with [`Repository::with_lock_timeout`] and call [`Repository::copy_refs_from`].
    pub fn clone_from<R: Remote + ?Sized>(
        remote: &R,
        path: impl AsRef<Path>,
    ) -> Result<Repository> {
        let dest = Repository::init(path)?;
        dest.copy_refs_from(remote)?;
        Ok(dest)
    }

    /// Copies every ref of `remote` with its history into this repository, fast-forward only,
    /// with this handle's lock timeout for the ref updates. [`Repository::clone_from`] is
    /// [`Repository::init`] followed by this.
    ///
    /// All commits are copied first and every move is checked before the first one is made, so
    /// a ref that diverged here (`NotFastForward`), or one that cannot be created beside the
    /// refs that exist, leaves every ref where it was. The moves themselves are atomic one by
    /// one, not together: if another writer gets in between, or the process stops, some refs may
    /// have moved. Every ref then still holds a whole history, and calling this again continues.
    pub fn copy_refs_from<R: Remote + ?Sized>(&self, remote: &R) -> Result<()> {
        let refs = remote.remote_refs()?;
        for &(_, id) in &refs {
            self.receive(remote, id)?;
        }
        let mut new = Vec::new();
        for (name, id) in &refs {
            let check = || self.check_fast_forward(name, *id);
            if copying(remote, self, *id, true, check)?.is_none() {
                self.check_new_ref(name)?;
                new.push(name.as_str());
            }
        }
        check_new_refs(&new)?;
        for (name, id) in &refs {
            copying(remote, self, *id, true, || {
                Repository::fast_forward(self, name, *id)
            })?;
        }
        Ok(())
    }
}

/// The commits that `snapshot` adds, on top of `theirs`, the version of commit `tip` (see
/// [`Repository::publish`]).
fn replay_on(
    tip: CommitId,
    theirs: &Snapshot,
    snapshot: &Snapshot,
    base: Option<CommitId>,
) -> Result<Snapshot> {
    let shared = newest_shared(snapshot.meta(), theirs.meta()).ok_or(Error::UnrelatedLineage)?;
    let mut own = Vec::new();
    let mut cur = snapshot.meta();
    while !std::ptr::eq(cur, shared) && base != Some(known_id(cur)) {
        own.push(cur);
        cur = cur
            .parent
            .as_deref()
            .expect("the shared commit is an ancestor");
    }
    if known_id(cur) == tip {
        return Ok(snapshot.clone());
    }
    own.reverse();
    replay(snapshot, &own, theirs)
}

/// Checks that `names` can be created side by side (see [`Repository::check_new_ref`]).
fn check_new_refs(names: &[&str]) -> Result<()> {
    // Every name and every directory of one, by its lowercase form: its spelling, and whether it
    // is a ref.
    let mut seen: HashMap<String, (&str, bool)> = HashMap::new();
    for name in names {
        for end in name.match_indices('/').map(|(i, _)| i).chain([name.len()]) {
            let (part, is_ref) = (&name[..end], end == name.len());
            if let Some((other, other_is_ref)) =
                seen.insert(part.to_ascii_lowercase(), (part, is_ref))
                && (other != part || is_ref || other_is_ref)
            {
                return Err(Error::InvalidArgument(format!(
                    "the refs {other:?} and {part:?} of the source cannot be created together: \
                     names that differ only in letter case are the same file on many systems, and \
                     a ref cannot be nested below another (delete or rename one of them there)"
                )));
            }
        }
    }
    Ok(())
}

fn cyclic(id: CommitId) -> Error {
    invalid(format!(
        "the history of commit {id} leads back to it: an object header is corrupted"
    ))
}

/// Notices when a walk from parent to parent goes round in circles. Commit IDs rule that out,
/// because each one is a hash over the parent's, but the walk reads headers without checking them.
/// Brent's algorithm: compares every commit with a mark that moves forward at doubling distances,
/// so it needs constant space and at most three times the steps to the end of the first round.
#[derive(Default)]
struct Walk {
    mark: Option<CommitId>,
    steps: u64,
    limit: u64,
}

impl Walk {
    fn visit(&mut self, id: CommitId) -> Result<()> {
        if self.mark == Some(id) {
            return Err(cyclic(id));
        }
        if self.steps == self.limit {
            self.mark = Some(id);
            self.steps = 0;
            self.limit = (2 * self.limit).max(1);
        }
        self.steps += 1;
        Ok(())
    }
}

/// Checks that `bytes` is a well-formed commit object whose ID is `id`; returns its parent.
pub(crate) fn verify_object(id: CommitId, bytes: &[u8]) -> Result<Option<CommitId>> {
    if sha256(bytes) != id.0 {
        return Err(invalid(format!(
            "commit object {id} is corrupted (its content does not match its ID)"
        )));
    }
    Ok(decode_object(bytes)?.parent)
}

/// Commit IDs per request of the replication protocol (chain pages, presence checks, reads).
pub(crate) const MAX_BATCH: usize = 4096;
/// Object bytes per batch: a batch read stops once its objects reach it (the last one may pass
/// it), and an upload stays within it, framing included, unless a single object is larger.
pub(crate) const BATCH_BYTES: usize = 64 << 20;
/// Size of the first chain page [`transfer`] asks for; later pages double up to [`MAX_BATCH`].
const FIRST_PAGE: usize = 16;
/// Commits that one [`transfer`] copies at most. It has to list them all before it can copy the
/// oldest, so without a limit a remote that never ends its listing would fill the memory.
const MAX_TRANSFER: usize = 1 << 24;

/// Runs `work`, which needs commit `id` of `from` in `to`: copies it there first, unless it has been
/// (`copied`), and again whenever a garbage collection of `to` has deleted a part of its history.
fn copying<A: Remote + ?Sized, B: Remote + ?Sized, T>(
    from: &A,
    to: &B,
    id: CommitId,
    mut copied: bool,
    work: impl Fn() -> Result<T>,
) -> Result<T> {
    let mut last = Error::CommitNotFound(id.to_string());
    for _ in 0..COLLECTED_ATTEMPTS {
        if !copied && !transfer(from, to, id)? {
            continue;
        }
        match work() {
            Err(e @ Error::CommitNotFound(_)) => (last, copied) = (e, false),
            other => return other,
        }
    }
    Err(last)
}

/// Copies the commits of `id`'s history that `to` lacks from `from`, ancestors first, so that
/// `to` never holds a commit without its history. Finds them by listing `from`'s history in
/// pages of growing size and asking `to` which it stores (stopping at the first one it has: its
/// history is there too), then copies them in batches. Every object is checked against its ID
/// and against the history listed. `LimitExceeded` if more than [`MAX_TRANSFER`] are missing.
/// Returns `false` if a garbage collection of `to` has deleted meanwhile what they build on.
fn transfer<A: Remote + ?Sized, B: Remote + ?Sized>(
    from: &A,
    to: &B,
    id: CommitId,
) -> Result<bool> {
    transfer_at_most(MAX_TRANSFER, from, to, id)
}

fn transfer_at_most<A: Remote + ?Sized, B: Remote + ?Sized>(
    limit: usize,
    from: &A,
    to: &B,
    id: CommitId,
) -> Result<bool> {
    let mut missing = Vec::new();
    let mut listed = HashSet::new();
    // The newest commit of the history that `to` stores (`None`: none of it).
    let mut base = None;
    let mut next = Some(id);
    let mut page = FIRST_PAGE;
    'walk: while let Some(start) = next {
        let (chain, after) = from.remote_chain(start, page)?;
        let bad = |why: String| {
            invalid(format!(
                "the history of {start} was listed incorrectly: {why}"
            ))
        };
        if chain.first() != Some(&start) || chain.len() > page {
            return Err(bad("another page than the one asked for".into()));
        }
        if after.is_some() && chain.len() < page {
            return Err(bad("a page that ends early".into()));
        }
        // A commit's ID covers its parent's, so no commit comes twice in a history.
        for &c in &chain {
            if !listed.insert(c) {
                return Err(bad(format!("commit {c} comes twice")));
            }
        }
        if let Some(c) = after.filter(|c| listed.contains(c)) {
            return Err(bad(format!("commit {c} comes twice")));
        }
        let present = to.remote_has(&chain)?;
        if present.len() != chain.len() {
            return Err(invalid(
                "the presence check answered for the wrong number of commits",
            ));
        }
        for (c, there) in chain.into_iter().zip(present) {
            if there {
                base = Some(c);
                break 'walk;
            }
            missing.push(c);
        }
        if missing.len() > limit {
            return Err(Error::LimitExceeded(format!(
                "more than {limit} commits of the history of {id} are missing, the most that one \
                 transfer copies"
            )));
        }
        next = after;
        page = (page * 2).min(MAX_BATCH);
    }
    drop(listed);
    missing.reverse();
    let mut done = 0;
    while done < missing.len() {
        let wanted = &missing[done..missing.len().min(done + MAX_BATCH)];
        let objects = from.remote_read(wanted)?;
        if objects.is_empty() || objects.len() > wanted.len() {
            return Err(invalid("a batch read returned the wrong number of objects"));
        }
        let mut batch = Vec::with_capacity(objects.len());
        for (bytes, &c) in objects.into_iter().zip(wanted) {
            let parent = verify_object(c, &bytes)?;
            let expected = match done + batch.len() {
                0 => base,
                k => Some(missing[k - 1]),
            };
            if parent != expected {
                return Err(invalid(format!(
                    "commit {c} does not continue the history listed"
                )));
            }
            batch.push((c, bytes));
        }
        match to.remote_write(&batch) {
            Err(Error::CommitNotFound(_)) => return Ok(false),
            written => written?,
        }
        done += batch.len();
    }
    Ok(true)
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Repository {}
    impl Sealed for crate::remote::RemoteRepository {}
}

/// The other side of [`Repository::push`], [`Repository::fetch`], [`Repository::pull`] and
/// [`Repository::clone_from`]: another [`Repository`] or a [`crate::RemoteRepository`] reached
/// over HTTP. Sealed: the methods are the replication protocol, not an extension point.
pub trait Remote: sealed::Sealed {
    /// `id` and up to `limit - 1` of its ancestors, newest first, and the parent of the last
    /// one listed (`None` once the root is listed).
    #[doc(hidden)]
    fn remote_chain(&self, id: CommitId, limit: usize)
    -> Result<(Vec<CommitId>, Option<CommitId>)>;
    /// For each of `ids`, whether it is stored.
    #[doc(hidden)]
    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>>;
    /// The objects of `ids`, in order: all of them, or a nonempty prefix when they exceed the
    /// batch size.
    #[doc(hidden)]
    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>>;
    /// Stores `objects` in order; each one's parent is stored or earlier in the list.
    #[doc(hidden)]
    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()>;
    #[doc(hidden)]
    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>>;
    #[doc(hidden)]
    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>>;
    #[doc(hidden)]
    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId>;
}

impl Remote for Repository {
    fn remote_chain(
        &self,
        id: CommitId,
        limit: usize,
    ) -> Result<(Vec<CommitId>, Option<CommitId>)> {
        let mut chain = Vec::new();
        let mut listed = HashSet::new();
        let mut cur = Some(id);
        while let Some(c) = cur {
            if !listed.insert(c) {
                return Err(cyclic(c));
            }
            if chain.len() == limit.max(1) {
                break;
            }
            cur = self.parent_of(c)?;
            chain.push(c);
        }
        Ok((chain, cur))
    }

    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>> {
        Ok(ids.iter().map(|&id| self.contains(id)).collect())
    }

    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut size = 0;
        for &id in ids {
            if !out.is_empty() && size >= BATCH_BYTES {
                break;
            }
            let bytes = self.object_bytes(id)?;
            size += bytes.len();
            out.push(bytes);
        }
        Ok(out)
    }

    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()> {
        for (id, bytes) in objects {
            self.receive_object(*id, bytes)?;
        }
        Ok(())
    }

    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>> {
        self.get_ref(name)
    }

    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
        self.refs()
    }

    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId> {
        Repository::fast_forward(self, name, id)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::graph::Graph;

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
        static FORCED_TEMP: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static ON_STEP: RefCell<Option<Hook>> = const { RefCell::new(None) };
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
    pub(super) fn observe_sync(dir: &Path) -> Result<()> {
        if FAIL_SYNC.with(|f| f.borrow().as_deref() == Some(dir)) {
            return Err(io_error(dir, io::Error::other("injected sync failure")));
        }
        observe(Event::Synced(dir.to_path_buf()));
        Ok(())
    }

    /// Runs `f` and returns its result with the steps it took.
    pub(super) fn traced<T>(f: impl FnOnce() -> T) -> (T, Vec<Event>) {
        EVENTS.with(|events| *events.borrow_mut() = Some(Vec::new()));
        let out = f();
        let events = EVENTS.with(|events| events.borrow_mut().take());
        (out, events.unwrap_or_default())
    }

    /// Runs `f` with every sync of `dir` failing.
    fn failing_sync<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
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
    fn two_commits() -> (Snapshot, Snapshot) {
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

    /// Points `main` at `to`, whatever it holds.
    fn point_main(repo: &Repository, to: Option<CommitId>) {
        let from = repo.get_ref("main").unwrap();
        repo.update_ref("main", to, from).unwrap();
    }

    /// Publishes `snapshot` to `main`, which another writer points at the next of `moves` right
    /// before every attempt.
    fn publish_while(
        repo: &Repository,
        snapshot: &Snapshot,
        base: Option<&Snapshot>,
        moves: &[Option<&Snapshot>],
    ) -> Result<Snapshot> {
        let other = Repository::open(repo.path()).unwrap();
        let mut moves = moves
            .iter()
            .map(|to| to.map(Snapshot::commit_id))
            .collect::<Vec<_>>()
            .into_iter();
        interleaved(
            move |at| {
                if at == "publish: stored"
                    && let Some(to) = moves.next()
                {
                    point_main(&other, to);
                }
            },
            || repo.publish("main", snapshot, base.map(Snapshot::commit_id)),
        )
    }

    #[test]
    fn a_publish_that_loses_races_adds_its_own_commits_only() {
        let tmp = TempDir::new("own-commits");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let add = |to: &Snapshot, node: &str| {
            let mut w = to.branch();
            w.add_node(node).unwrap();
            w.commit(node)
        };
        let root = Graph::directed().commit("root");
        let base = add(&root, "base");
        let mine = add(&base, "mine");
        let theirs = add(&base, "theirs");
        let later = add(&theirs, "later");
        repo.store(&later).unwrap();
        let published = |start: Option<&Snapshot>, moves: &[Option<&Snapshot>]| {
            point_main(&repo, start.map(Snapshot::commit_id));
            let out = publish_while(&repo, &mine, start, moves)?;
            assert_eq!(repo.get_ref("main").unwrap(), Some(out.commit_id()));
            let log = Repository::open(repo.path())?.log(out.commit_id())?;
            Ok::<_, Error>(log.into_iter().map(|c| c.message).collect::<Vec<_>>())
        };
        // Two races lost to commits that stay.
        assert_eq!(
            published(Some(&base), &[Some(&theirs), Some(&later)]).unwrap(),
            ["root", "base", "theirs", "later", "mine"]
        );
        // The commit that won the first race is withdrawn before the second: it stays withdrawn.
        assert_eq!(
            published(Some(&base), &[Some(&theirs), Some(&base)]).unwrap(),
            ["root", "base", "mine"]
        );
        // The base itself is withdrawn.
        assert_eq!(
            published(Some(&base), &[Some(&root)]).unwrap(),
            ["root", "mine"]
        );
        // A deleted ref stays deleted, whichever race the deletion wins.
        for moves in [&[None][..], &[Some(&theirs), None]] {
            match published(Some(&base), moves) {
                Err(Error::RefConflict {
                    name,
                    expected,
                    actual: None,
                }) => assert_eq!(
                    (name.as_str(), expected),
                    ("main", Some(base.commit_id().to_string()))
                ),
                other => panic!("{other:?}"),
            }
            assert_eq!(repo.get_ref("main").unwrap(), None);
        }
        // A publish that creates the ref does so after another writer's was deleted, without
        // the commits of the deleted one.
        assert_eq!(
            published(None, &[Some(&theirs), None]).unwrap(),
            ["root", "base", "mine"]
        );
    }

    /// A source whose history never ends: every page lists commits that were not listed before.
    struct Endless(std::sync::atomic::AtomicUsize);

    impl sealed::Sealed for Endless {}

    impl Remote for Endless {
        fn remote_chain(
            &self,
            id: CommitId,
            limit: usize,
        ) -> Result<(Vec<CommitId>, Option<CommitId>)> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let mut chain = vec![id];
            while chain.len() <= limit {
                chain.push(CommitId(sha256(&chain.last().unwrap().0)));
            }
            let next = chain.pop();
            Ok((chain, next))
        }

        fn remote_has(&self, _: &[CommitId]) -> Result<Vec<bool>> {
            unreachable!()
        }

        fn remote_read(&self, _: &[CommitId]) -> Result<Vec<Vec<u8>>> {
            unreachable!()
        }

        fn remote_write(&self, _: &[(CommitId, Vec<u8>)]) -> Result<()> {
            unreachable!()
        }

        fn remote_ref(&self, _: &str) -> Result<Option<CommitId>> {
            unreachable!()
        }

        fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
            unreachable!()
        }

        fn remote_fast_forward(&self, _: &str, _: CommitId) -> Result<CommitId> {
            unreachable!()
        }
    }

    #[test]
    fn a_listing_without_an_end_is_given_up() {
        let tmp = TempDir::new("endless");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let source = Endless(Default::default());
        let start = CommitId([7; 32]);
        match transfer_at_most(10_000, &source, &repo, start) {
            Err(Error::LimitExceeded(m)) => assert!(m.contains("10000 commits"), "{m}"),
            other => panic!("{other:?}"),
        }
        // Pages of 16, 32, ... 4096 commits: ten of them hold 12,272.
        assert_eq!(source.0.load(Ordering::Relaxed), 10);
        // A history of exactly the limit is copied.
        let mut tip = Graph::directed().commit("0");
        for k in 1..40 {
            tip = tip.branch().commit(&k.to_string());
        }
        let from = Repository::init(tmp.0.join("from")).unwrap();
        let id = from.store(&tip).unwrap();
        assert!(matches!(
            transfer_at_most(39, &from, &repo, id),
            Err(Error::LimitExceeded(_))
        ));
        assert!(!repo.contains(id));
        transfer_at_most(40, &from, &repo, id).unwrap();
        assert_eq!(repo.log(id).unwrap().len(), 40);
    }

    #[test]
    fn a_decreasing_timestamp_in_stored_history_is_a_format_error() {
        let tmp = TempDir::new("timestamps");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let root = Graph::directed().commit_at("root", 3).unwrap();
        let root_id = repo.store(&root).unwrap();
        // A well-formed, correctly named change object at time 1 on a parent at time 3.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(OBJECT_MAGIC);
        bytes.extend_from_slice(&OBJECT_FORMAT.to_le_bytes());
        bytes.push(KIND_CHANGE);
        bytes.extend_from_slice(root_id.as_bytes());
        put_bytes(&mut bytes, b"child");
        bytes.push(1);
        put_varint(&mut bytes, zigzag(1));
        for _ in 0..7 {
            put_varint(&mut bytes, 0);
        }
        let id = CommitId(sha256(&bytes));
        repo.receive_object(id, &bytes).unwrap();
        match Repository::open(tmp.0.join("r")).unwrap().load(id) {
            Err(Error::InvalidFormat(m)) => {
                assert!(m.contains(&id.to_string()) && m.contains("earlier"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        // Committing with an early timestamp yourself is still an argument error.
        assert!(matches!(
            root.branch().commit_at("child", 1),
            Err(Error::InvalidArgument(_))
        ));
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
        let tip = repo.get_ref("main").unwrap();
        assert!(matches!(
            failing_sync(&refs, || repo.update_ref("main", None, tip)),
            Err(Error::Io { .. })
        ));
    }
}
