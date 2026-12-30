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
//! format     u16       1 for roots and changes, 2 for merges
//! kind       u8        0 root, 1 change, 2 merge
//! parent     32 bytes  the parent's commit ID (changes and merges)
//! merged     32 bytes  the commit ID of the version that was merged (merges only)
//! message    varint byte length, UTF-8
//! timestamp  u8 0 (none) or 1 followed by a zigzag varint
//! payload    root: varint length + the snapshot encoding of the root version (`to_bytes`);
//!            otherwise: the commit's change set relative to its parent (`GraphDiff`, lists in
//!            diff order, names as varint-length UTF-8, weights as varints, attribute values as
//!            in the snapshot format preceded by a presence byte)
//! ```
//!
//! An object names the commits that its commit builds on by their IDs, so a commit ID identifies
//! the whole history: equal histories (root content, messages, timestamps, changes and merges)
//! have equal IDs in every process, and any difference anywhere changes them.
//!
//! The **history** of a commit, wherever a repository speaks of one, is everything that these
//! links lead to: the commit, the history of its parent and, for a merge ([`crate::merge`]), the
//! history of the version it merged. In memory, [`Snapshot::history`] and all that moves along a
//! line of versions follow the parents alone.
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
//! is synced as well, and so is the parent of every directory created), and an object is written
//! after those it links to, which are durable by then, so the presence of an object implies that
//! its whole history is present. A ref changes only through a compare-and-swap under its lock file,
//! so concurrent writers in different processes never lose an update: [`Repository::publish`]
//! replays its commits on the new tip ([`crate::rebase`]) when another writer got there first.
//! Reading needs no lock. Only [`Repository::gc`] deletes objects, those that no ref reaches; readers
//! and writers can go on meanwhile.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::hash::Hash;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use crate::attrs::Value;
use crate::cancel::{self, Aside, poll};
use crate::codec::{Reader, invalid, put_bytes, put_value, put_varint, unzigzag, zigzag};
use crate::diff::{GraphDiff, commit_diff};
use crate::error::{Error, Result};
use crate::graph::{Graph, Merging, Snapshot};
use crate::merge::{Nodes, RULES, make_merge};
use crate::resolve::MergeOptions;
use crate::rewrite::{copy_commit, replay};
use crate::sha256::{Sha256, hex};
use crate::travel::Rewound;
use crate::version::{
    VersionMeta, contained, contained_until, have_one_root, lowest_common_ancestor,
};

mod gc;

pub use gc::{GcOptions, GcReport};

const OBJECT_MAGIC: &[u8; 8] = b"CHRCOMIT";
/// The format of the objects of roots and changes.
const OBJECT_FORMAT: u16 = 1;
/// The format of the objects of merges. Builds that know the first format alone refuse them.
pub(crate) const MERGE_FORMAT: u16 = 2;
const KIND_ROOT: u8 = 0;
const KIND_CHANGE: u8 = 1;
const KIND_MERGE: u8 = 2;
/// Where an object says of which kind it is.
const KIND_AT: usize = 8 + 2;
const ID_BYTES: usize = 32;
/// What a change has before its message: magic, format, kind and one ID. A merge has a second ID.
const HEADER_BYTES: usize = KIND_AT + 1 + ID_BYTES;
const MARKER: &str = "CHRONOGRAPH-REPOSITORY";
const MARKER_TEXT: &str = "chronograph repository, format 1\n";
/// How often [`Repository::publish`] retries after losing a race before giving up.
const PUBLISH_ATTEMPTS: usize = 1000;
/// How often other work starts again because a garbage collection got in between.
const COLLECTED_ATTEMPTS: usize = 100;
/// How often [`Repository::look_up`] looks at a ref that moves whenever it looks. Moving a ref takes
/// much longer than a look, so this many are never needed; but a look has to end.
const REF_LOOKS: usize = 100;
/// How many refs [`Repository::refs`] looks at together. On POSIX, their files are open meanwhile.
const REFS_AT_ONCE: usize = if cfg!(unix) { 16 } else { 256 };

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

/// The commits that a commit builds on: its parent (none for a root) and, for a merge, the version
/// it merged.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Links {
    pub parent: Option<CommitId>,
    pub merged: Option<CommitId>,
}

impl Links {
    /// The parent, then the version merged.
    pub(crate) fn iter(self) -> impl DoubleEndedIterator<Item = CommitId> {
        [self.parent, self.merged].into_iter().flatten()
    }
}

impl Snapshot {
    /// The content-addressed ID of this version and its history (see the [`crate::Repository`]
    /// documentation): equal in every process for equal histories. That of a merge covers the
    /// history of the version it merged, too. Computed once per commit and cached; the first call
    /// on a lineage rebuilds its root version once, `O(changes)`.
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
        let tip = &self.inner.meta;
        // A version comes before those it links to, which have to be identified first.
        let pending = contained_until(tip, |meta| meta.commit_id.get().is_some());
        for meta in pending.into_iter().rev() {
            let id = sha256(&encode_object(self, meta));
            let _ = meta.commit_id.set(Box::new(id));
        }
        known_id(tip)
    }
}

fn known_id(meta: &VersionMeta) -> CommitId {
    let id = meta.commit_id.get();
    CommitId(**id.expect("a commit is identified after those it links to"))
}

/// The links of commit `meta`, which must lead to identified commits.
fn known_links(meta: &VersionMeta) -> Links {
    Links {
        parent: meta.parent.as_deref().map(known_id),
        merged: meta.merged.as_deref().map(known_id),
    }
}

/// The newest one of `a` and its ancestors whose commit the history of `b` holds, versions that
/// were merged included; both histories must be identified. Commits are compared by their IDs,
/// because one commit can have several versions: in several lineages, and in one lineage if the
/// same change was committed twice. Visits what `b`'s history holds beyond the result, each
/// version once, and the ancestors of `a` down to where the merged branches among it began.
fn newest_held<'a>(a: &'a VersionMeta, b: &VersionMeta) -> Option<&'a VersionMeta> {
    // `a` and its ancestors, as far as they were looked at.
    let mut line = vec![a];
    let mut newest: Option<&VersionMeta> = None;
    let mut visited = HashSet::new();
    let mut branches = vec![b];
    while let Some(tip) = branches.pop() {
        let mut next = Some(tip);
        while let Some(version) = next
            && visited.insert(version.seq)
        {
            poll();
            // Equal commits have equally many ancestors.
            if let Some(back) = a.depth.checked_sub(version.depth) {
                let back = back as usize;
                while line.len() <= back {
                    let parent = line[line.len() - 1].parent.as_deref();
                    line.push(parent.expect("a version has as many ancestors as its depth"));
                }
                if known_id(line[back]) == known_id(version) {
                    if back == 0 {
                        return Some(a);
                    }
                    // What comes before it on the line is in its history, and nothing in its
                    // history comes after it.
                    if newest.is_none_or(|other| other.depth < version.depth) {
                        newest = Some(line[back]);
                    }
                    break;
                }
            }
            branches.extend(version.merged.as_deref());
            next = version.parent.as_deref();
        }
    }
    newest
}

/// The canonical object of commit `meta` of `snapshot`'s lineage; the commits it links to must be
/// identified.
fn encode_object(snapshot: &Snapshot, meta: &Arc<VersionMeta>) -> Vec<u8> {
    let links = known_links(meta);
    let (format, kind) = match links {
        Links { parent: None, .. } => (OBJECT_FORMAT, KIND_ROOT),
        Links { merged: None, .. } => (OBJECT_FORMAT, KIND_CHANGE),
        _ => (MERGE_FORMAT, KIND_MERGE),
    };
    let mut out = Vec::new();
    out.extend_from_slice(OBJECT_MAGIC);
    out.extend_from_slice(&format.to_le_bytes());
    out.push(kind);
    for link in links.iter() {
        out.extend_from_slice(link.as_bytes());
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
            poll();
            put_bytes(out, n.as_bytes());
        }
    }
    for edges in [&d.added_edges, &d.removed_edges] {
        put_varint(out, edges.len() as u64);
        for (u, v, w) in edges {
            poll();
            put_bytes(out, u.as_bytes());
            put_bytes(out, v.as_bytes());
            put_varint(out, *w);
        }
    }
    put_varint(out, d.weight_changes.len() as u64);
    for (u, v, a, b) in &d.weight_changes {
        poll();
        put_bytes(out, u.as_bytes());
        put_bytes(out, v.as_bytes());
        put_varint(out, *a);
        put_varint(out, *b);
    }
    put_varint(out, d.node_attr_changes.len() as u64);
    for (n, k, a, b) in &d.node_attr_changes {
        poll();
        put_bytes(out, n.as_bytes());
        put_bytes(out, k.as_bytes());
        put_option(out, a);
        put_option(out, b);
    }
    put_varint(out, d.edge_attr_changes.len() as u64);
    for (u, v, k, a, b) in &d.edge_attr_changes {
        poll();
        put_bytes(out, u.as_bytes());
        put_bytes(out, v.as_bytes());
        put_bytes(out, k.as_bytes());
        put_option(out, a);
        put_option(out, b);
    }
}

fn name(r: &mut Reader<'_>, what: &str) -> Result<Arc<str>> {
    poll();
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
    links: Links,
    message: String,
    timestamp: Option<i64>,
    payload: Payload,
}

/// Reads an object up to its links. Each kind has one format, so that no commit has two objects.
fn decode_links(r: &mut Reader<'_>) -> Result<Links> {
    if r.raw(8, "object magic")? != OBJECT_MAGIC {
        return Err(invalid("not a chronograph commit object (bad magic)"));
    }
    let format = r.raw(2, "object format")?;
    let format = u16::from_le_bytes([format[0], format[1]]);
    if format != OBJECT_FORMAT && format != MERGE_FORMAT {
        return Err(invalid(format!(
            "unsupported commit object format {format} (this build reads formats {OBJECT_FORMAT} \
             and {MERGE_FORMAT})"
        )));
    }
    let kind = r.byte("object kind")?;
    let mut link = |what: &str| -> Result<Option<CommitId>> {
        let mut id = [0u8; 32];
        id.copy_from_slice(r.raw(32, what)?);
        Ok(Some(CommitId(id)))
    };
    match (format, kind) {
        (OBJECT_FORMAT, KIND_ROOT) => Ok(Links::default()),
        (OBJECT_FORMAT, KIND_CHANGE) => Ok(Links {
            parent: link("parent ID")?,
            merged: None,
        }),
        (MERGE_FORMAT, KIND_MERGE) => Ok(Links {
            parent: link("parent ID")?,
            merged: link("ID of the merged version")?,
        }),
        _ => Err(invalid(format!(
            "unknown commit object kind {kind} for format {format}"
        ))),
    }
}

fn decode_object(data: &[u8]) -> Result<Object> {
    let mut r = Reader::new(data);
    let links = decode_links(&mut r)?;
    let message = r.text("commit message")?.to_owned();
    let timestamp = match r.byte("timestamp presence")? {
        0 => None,
        1 => Some(unzigzag(r.varint("timestamp")?)),
        other => return Err(invalid(format!("invalid timestamp presence byte {other}"))),
    };
    let payload = match links.parent {
        None => Payload::Root(r.bytes("root content")?.to_vec()),
        Some(_) => Payload::Changes(decode_changes(&mut r)?),
    };
    if r.remaining() != 0 {
        return Err(invalid("trailing bytes after the commit object"));
    }
    Ok(Object {
        links,
        message,
        timestamp,
        payload,
    })
}

/// Makes the commit of object `id` again: on `parent`, with `merged` as the version it merged. For
/// `after` see [`Graph::commit_again`](crate::Graph::commit_again).
fn remake(
    id: CommitId,
    object: Object,
    parent: Option<Snapshot>,
    merged: Option<Snapshot>,
    after: Option<u64>,
) -> Result<Snapshot> {
    let commit = |w: &mut Graph| w.commit_again(&object.message, object.timestamp, after);
    // Only for a merge that comes out the same is it known how its content came about, which makes
    // later merges cheaper (`VersionMeta::explained`). The object need not have been made like that,
    // and it does not say whether nodes followed from their edges then.
    if let (Some(parent), Some(merged)) = (&parent, &merged) {
        for nodes in RULES {
            if let Ok(version) = make_merge(parent, None, merged, &mut nodes.into(), commit)
                && version.commit_id() == id
            {
                return Ok(version);
            }
        }
    }
    let version = match (object.payload, parent) {
        (Payload::Root(content), _) => {
            let root = Snapshot::from_bytes(&content)?;
            if root.message() != object.message || root.timestamp() != object.timestamp {
                return Err(invalid(format!(
                    "root commit {id} does not reproduce its ID"
                )));
            }
            root
        }
        (Payload::Changes(changes), Some(parent)) => {
            let mut w = parent.branch().draft();
            w.apply_diff(&changes)
                .map_err(|e| invalid(format!("commit {id} does not apply to its parent: {e}")))?;
            w.merging = merged.as_ref().map(Merging::unexplained);
            commit(&mut w).map_err(|e| {
                // A stored history that cannot be replayed is corrupted, not a bad argument.
                let why = match e {
                    Error::InvalidArgument(m) => m,
                    other => other.to_string(),
                };
                invalid(format!("commit {id} cannot follow its parent: {why}"))
            })?
        }
        (Payload::Changes(_), None) => unreachable!("an object without a parent is a root"),
    };
    if version.commit_id() != id {
        return Err(invalid(format!("commit {id} does not reproduce its ID")));
    }
    Ok(version)
}

/// The versions that commits are still to be made on, by a key. Each is let go of when the last
/// commit that links to it has taken it, so that making a long history again does not keep the
/// graphs of all its versions in memory.
struct Bases<K> {
    links: HashMap<K, usize>,
    versions: HashMap<K, Snapshot>,
}

impl<K: Copy + Eq + Hash> Bases<K> {
    /// `links` names the version that each link of the commits to be made leads to.
    fn new(links: impl IntoIterator<Item = K>) -> Self {
        let mut count = HashMap::new();
        for link in links {
            *count.entry(link).or_insert(0) += 1;
        }
        Bases {
            links: count,
            versions: HashMap::new(),
        }
    }

    fn has(&self, key: K) -> bool {
        self.versions.contains_key(&key)
    }

    /// Keeps `version` if a link leads to it.
    fn add(&mut self, key: K, version: &Snapshot) {
        if self.links.contains_key(&key) {
            self.versions.insert(key, version.clone());
        }
    }

    /// The version that a link leads to, once per link.
    fn take(&mut self, key: K) -> Snapshot {
        let links = self.links.get_mut(&key).expect("the link was counted");
        *links -= 1;
        let version = if *links == 0 {
            self.versions.remove(&key)
        } else {
            self.versions.get(&key).cloned()
        };
        version.expect("a version is made before those that link to it")
    }
}

/// One commit as stored in a repository (see [`Repository::log`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommitInfo {
    /// The commit's ID.
    pub id: CommitId,
    /// Its parent's ID (`None` for a root).
    pub parent: Option<CommitId>,
    /// For a merge, the ID of the version it merged (see [`crate::merge`]); `None` for other
    /// commits, and for merges stored by builds that did not keep it.
    pub merged: Option<CommitId>,
    /// The commit message.
    pub message: String,
    /// The commit timestamp, if any.
    pub timestamp: Option<i64>,
}

fn io_error(path: &Path, e: io::Error) -> Error {
    Error::Io {
        path: path.display().to_string(),
        message: e.to_string(),
        raw_os_error: e.raw_os_error(),
    }
}

/// The error of a directory that is not there.
fn no_directory(path: &Path) -> Error {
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

/// Whether an I/O error means "try again shortly". Windows reports files being deleted or held by
/// another process as permission errors or sharing violations. macOS reports an invalid argument for
/// what is created in a directory that is being removed; a moment later, that is not there.
fn transient(e: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const EINVAL: i32 = 22;
    if cfg!(windows) {
        e.kind() == io::ErrorKind::PermissionDenied
            || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
    } else {
        cfg!(target_vendor = "apple") && e.raw_os_error() == Some(EINVAL)
    }
}

/// How long the deletion of a file can take.
///
/// Windows deletes in two steps, and nobody can open what is being deleted between them. A writer that
/// loses the processor there keeps everybody out until it goes on, which takes seconds on a busy
/// machine.
const DELETION: Duration = Duration::from_secs(10);

/// How long to wait for others, and how long to pause between two attempts.
struct Patience {
    begun: Instant,
    limit: Duration,
    pause: Duration,
    longest: Duration,
    /// How many attempts in a row have found nothing that somebody could be at work on.
    for_nothing: u32,
}

impl Patience {
    /// Waits for `limit` from now on, with pauses of `pause` first and then longer ones, up to `longest`.
    fn new(limit: Duration, pause: Duration, longest: Duration) -> Patience {
        Patience {
            begun: Instant::now(),
            limit,
            pause,
            longest,
            for_nothing: 0,
        }
    }

    /// Whether to give up after another failed attempt. If the access to `path` was denied, somebody may
    /// be deleting it. But where nothing is for 200 attempts in a row, the access is denied for good,
    /// however long the limit is.
    fn is_over(&mut self, path: Option<&Path>) -> bool {
        // Something in a directory that is being deleted is not "not found" but denied, too.
        let nothing = path.is_some_and(|path| {
            fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        if nothing {
            self.for_nothing += 1;
            return self.for_nothing > 200;
        }
        self.for_nothing = 0;
        self.left().is_zero()
    }

    fn left(&self) -> Duration {
        self.limit.saturating_sub(self.begun.elapsed())
    }

    /// Pauses before the next attempt, for a random part of the time if `at_random`.
    fn pause(&mut self, at_random: bool) {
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
fn retrying<T>(path: &Path, mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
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

/// Deletes the file at `path` with `delete`, as often as [`retrying`] does. The standard library also deletes
/// what is read-only, but some file systems of Windows deny that for good.
fn deleting<T>(path: &Path, mut delete: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let denied = |e: &io::Error| cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied;
    let deleted = retrying(path, || match delete() {
        Err(e) if denied(&e) && is_read_only(path) => Ok(Err(e)),
        deleted => deleted.map(Ok),
    });
    deleted.and_then(|deleted| deleted)
}

fn read_retrying(path: &Path) -> io::Result<Vec<u8>> {
    retrying(path, || fs::read(path))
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
fn write_atomic(
    path: &Path,
    data: &[u8],
    keep_existing: bool,
    ready: impl Fn() -> Result<()>,
    last: impl FnMut() -> Result<()>,
) -> Result<bool> {
    try_write_atomic(path, data, keep_existing, ready, last).map_err(|e| e.error)
}

/// Why a file was not written.
struct Unwritten {
    error: Error,
    /// What the file system said, if it was that.
    kind: Option<io::ErrorKind>,
}

impl Unwritten {
    fn new(path: &Path, e: io::Error) -> Unwritten {
        Unwritten {
            kind: Some(e.kind()),
            error: io_error(path, e),
        }
    }
}

impl From<Error> for Unwritten {
    fn from(error: Error) -> Unwritten {
        Unwritten { error, kind: None }
    }
}

/// [`write_atomic`] for callers that act on the kind of the error.
fn try_write_atomic(
    path: &Path,
    data: &[u8],
    keep_existing: bool,
    ready: impl Fn() -> Result<()>,
    mut last: impl FnMut() -> Result<()>,
) -> std::result::Result<bool, Unwritten> {
    let _finish = Aside::new();
    let dir = parent_dir(path);
    let mut restarts = 0;
    loop {
        // Only a temporary file this call created is ever removed.
        let (tmp, mut file) = create_temp(path).map_err(|e| Unwritten::new(dir, e))?;
        #[cfg(test)]
        tests::step("write: begun");
        let written = ready().map_err(Unwritten::from).and_then(|()| {
            #[cfg(test)]
            tests::step("write: ready");
            let written = file.write_all(data).and_then(|()| {
                if cfg!(not(unix)) && !keep_existing {
                    // Readers tell it from the file it replaces by this time (see [`RefFile`]). The
                    // file system takes it from a clock that stands still for milliseconds.
                    let _ = file.set_modified(SystemTime::now());
                }
                flush(&file)
            });
            written.map_err(|e| Unwritten::new(&tmp, e))
        });
        drop(file);
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let renamed = retrying(&tmp, || {
            if keep_existing && path.exists() {
                return Ok(Ok(false));
            }
            if let Err(e) = last() {
                return Ok(Err(Unwritten::from(e)));
            }
            match fs::rename(&tmp, path) {
                // Windows only says that the access is denied, as it does for other reasons.
                Err(_) if path.is_dir() => Err(io::ErrorKind::IsADirectory.into()),
                // It denies for good to replace a file that is read-only.
                Err(e) if cfg!(windows) && is_read_only(path) => Ok(Err(Unwritten::new(path, e))),
                renamed => renamed.map(|()| Ok(true)),
            }
        });
        match renamed {
            Ok(Ok(true)) => {
                #[cfg(test)]
                tests::observe(tests::Event::Renamed(path.to_path_buf()));
                break;
            }
            Ok(Ok(false)) => {
                let _ = fs::remove_file(&tmp);
                break;
            }
            Ok(Err(e)) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && !tmp.exists() && restarts < 100 => {
                restarts += 1;
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return match e.kind() {
                    io::ErrorKind::IsADirectory => Ok(false),
                    _ => Err(Unwritten::new(path, e)),
                };
            }
        }
    }
    #[cfg(test)]
    tests::step("write: done");
    try_sync_dir(dir).map_err(|e| Unwritten::new(dir, e))?;
    Ok(true)
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly())
}

/// A ref file as it was read. Writers replace or delete such a file, but never change it.
struct RefFile {
    content: Vec<u8>,
    /// Device and inode number, which no other file gets while this one is open.
    #[cfg(unix)]
    id: (u64, u64),
    #[cfg(unix)]
    _open: fs::File,
    /// The time it was written. Elsewhere the standard library tells no numbers of files, but
    /// writers give every ref file a time of its own ([`write_atomic`]).
    #[cfg(not(unix))]
    id: SystemTime,
}

impl RefFile {
    /// Reads the file of a ref; `None` if there is none.
    fn read(path: &Path) -> Result<Option<RefFile>> {
        let read = || -> io::Result<_> {
            let mut file = fs::File::open(path)?;
            let mut content = Vec::new();
            file.read_to_end(&mut content)?;
            let metadata = file.metadata()?;
            Ok(Some(RefFile {
                content,
                #[cfg(unix)]
                id: {
                    use std::os::unix::fs::MetadataExt;
                    (metadata.dev(), metadata.ino())
                },
                #[cfg(unix)]
                _open: file,
                #[cfg(not(unix))]
                id: metadata.modified()?,
            }))
        };
        let read = retrying(path, || match read() {
            // Absent, below a ref (a file where a directory would be), or a directory: it holds the
            // refs nested below the name, which is not a ref itself.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::IsADirectory
                ) =>
            {
                Ok(None)
            }
            // Windows does not say that it is a directory.
            Err(_) if path.is_dir() => Ok(None),
            other => other,
        });
        read.map_err(|e| io_error(path, e))
    }

    /// Whether `other` is this file.
    fn is(&self, other: &RefFile) -> bool {
        self.id == other.id && self.content == other.content
    }

    /// The commit that this file of ref `name` holds.
    fn commit(&self, name: &str) -> Result<CommitId> {
        let text = std::str::from_utf8(&self.content).ok();
        text.and_then(|text| text.trim_end().parse().ok())
            .ok_or_else(|| {
                // A server tells this to its clients, which need not know where the repository is.
                invalid(format!(
                    "ref {name:?} is corrupted: the file refs/{name} of the repository holds no \
                     commit ID (if another program has put it there, delete it)"
                ))
            })
    }
}

/// Whether other programs leave files of this name in the directories that they show.
fn is_foreign(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    ["desktop.ini", "thumbs.db", "ehthumbs.db"]
        .iter()
        .any(|foreign| file.eq_ignore_ascii_case(foreign))
}

/// `name` with the case of every letter swapped.
fn swap_case(name: &str) -> String {
    let swap = |c: char| {
        if c.is_ascii_uppercase() {
            c.to_ascii_lowercase()
        } else {
            c.to_ascii_uppercase()
        }
    };
    name.chars().map(swap).collect()
}

/// The first bytes of an object: enough for [`links_in`].
fn read_header(path: &Path) -> io::Result<Vec<u8>> {
    retrying(path, || {
        let mut header = Vec::with_capacity(HEADER_BYTES + ID_BYTES);
        let mut file = fs::File::open(path)?.take(HEADER_BYTES as u64);
        file.read_to_end(&mut header)?;
        if header.get(KIND_AT) == Some(&KIND_MERGE) {
            file.set_limit(ID_BYTES as u64);
            file.read_to_end(&mut header)?;
        }
        Ok(header)
    })
}

/// The links of commit `id`, whose object begins with `header`.
fn links_in(id: CommitId, header: &[u8]) -> Result<Links> {
    decode_links(&mut Reader::new(header)).map_err(|e| match e {
        Error::InvalidFormat(why) => invalid(format!("commit object {id} cannot be read: {why}")),
        other => other,
    })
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
    try_sync_dir(dir).map_err(|e| io_error(dir, e))
}

/// Waits until a file is on the disk. No test can see that. The unit tests, which commit thousands of
/// times, go without it; those in `tests/` run the library as it is.
fn flush(file: &fs::File) -> io::Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    file.sync_all()
}

/// [`sync_dir`] for callers that act on the kind of the error.
fn try_sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::observe_sync(dir)?;
    if cfg!(unix) {
        flush(&fs::File::open(dir)?)?;
    }
    Ok(())
}

/// Creates directory `dir` and its missing ancestors, syncing the parent of every directory it
/// creates (see [`sync_dir`]), so that each new directory is durable before anything is written
/// into it.
fn create_dirs(dir: &Path) -> Result<()> {
    try_create_dirs(dir, Path::new("")).map_err(|(at, e)| io_error(at, e))
}

/// [`create_dirs`] for callers that act on the kind of the error. If `top`, one of the ancestors, is
/// missing, that is an error, too.
fn try_create_dirs<'a>(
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
    tests::look("dirs");
    match retrying(dir, || fs::create_dir(dir)) {
        Ok(()) => {}
        // Created by another writer at the same moment: sync its entry all the same.
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && retrying(dir, || fs::metadata(dir))?.is_dir() => {}
        Err(e) => return Err(e),
    }
    #[cfg(test)]
    tests::observe(tests::Event::Created(dir.to_path_buf()));
    #[cfg(test)]
    tests::look("dirs");
    try_sync_dir(parent_dir(dir))
}

/// The names in directory `dir`, and whether each one is a directory or a link to one (what is
/// stored there belongs to the repository, too). What disappears meanwhile is left out.
fn read_entries(dir: &Path) -> io::Result<Vec<(OsString, bool)>> {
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

/// What keeps a directory of refs from being removed, the most telling first.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Ref,
    /// The lock file of a writer that is at work, or has left it behind.
    Lock(PathBuf),
    /// Something else: the temporary file of a writer that was interrupted, say.
    Other(PathBuf),
}

/// Removes directory `dir`, where the refs below `name` are, with all directories in it if none of
/// them holds a file. Otherwise keeps those that hold one, and returns what it is.
fn clear_dirs(dir: &Path, name: &str) -> io::Result<Option<Held>> {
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
fn remove_empty_dir(dir: &Path) -> io::Result<()> {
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
struct LockFile(PathBuf, fs::File);

impl LockFile {
    /// Creates the lock file `path`, waiting for others that hold it (`Locked` after `timeout`), unless
    /// they are known to run no more. `None` if there is no directory to create it in.
    fn acquire(path: PathBuf, timeout: Duration) -> Result<Option<LockFile>> {
        let (pause, longest) = (Duration::from_millis(1), Duration::from_millis(20));
        let mut patience = Patience::new(timeout, pause, longest);
        loop {
            match LockFile::create(&path) {
                Ok(lock) => {
                    // Called off while it was waiting: then nothing begins.
                    cancel::check();
                    return Ok(Some(lock));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists || transient(&e) => {
                    if LockFile::remove_dead(&path) {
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

    /// Creates the lock file `path` if there is none, and writes into it who holds it.
    fn create(path: &Path) -> io::Result<LockFile> {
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
        let id = std::process::id();
        let holder = match (start_of(id), place()) {
            (Ok(Some(start)), Some(place)) => format!("{id}\n{start} {place}\n"),
            _ => format!("{id}\n"),
        };
        let _ = file.write_all(holder.as_bytes());
        Ok(LockFile(path.to_path_buf(), file))
    }

    /// An error unless this still keeps others out. A lock can get lost while its holder is at work:
    /// somebody deletes the file by hand, or a file server closes it when the connection breaks, which
    /// deletes it (see [`LockFile::create`]). So its holder asks directly before it changes what the lock
    /// protects.
    fn check(&self) -> Result<()> {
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

    /// Removes the lock file `path` if the process that created it is known to run no more, and returns
    /// whether it did.
    fn remove_dead(path: &Path) -> bool {
        let is_dead = || fs::read_to_string(path).is_ok_and(|holder| is_gone(&holder));
        if !is_dead() {
            return false;
        }
        #[cfg(test)]
        tests::step("lock: dead");
        // Of several writers that see this, a slow one must not remove the lock that a fast one has
        // created since. So whoever removes a lock holds another one, and looks again.
        let mut guard = path.as_os_str().to_owned();
        guard.push(".lock");
        let guard = Path::new(&guard);
        match LockFile::create(guard) {
            Ok(held) => is_dead() && held.check().is_ok() && fs::remove_file(path).is_ok(),
            Err(_) => {
                LockFile::remove_dead(guard);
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
    /// Where the `refs` directory really is, if known (see [`Repository::is_told`]).
    real_refs: PathBuf,
    lock_timeout: Duration,
    /// Remembered versions, one per commit (see [`Repository::remember`]). With a commit, its
    /// whole history is remembered.
    loaded: Mutex<HashMap<CommitId, Remembered>>,
}

/// A snapshot that contains the version (as itself, an ancestor, or merged into it), and the
/// version.
type Remembered = (Snapshot, Arc<VersionMeta>);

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
        // What a stopped copy leaves behind is a repository.
        let _finish = Aside::new();
        let root = absolute(path.as_ref())?;
        for dir in [root.join("objects"), root.join("refs")] {
            create_dirs(&dir)?;
        }
        let marker = root.join(MARKER);
        if !marker.exists() {
            write_atomic(&marker, MARKER_TEXT.as_bytes(), true, || Ok(()), || Ok(()))?;
        }
        Repository::open(root)
    }

    /// Opens an existing repository; `Io` if `path` is not one. A relative `path` is resolved
    /// against the current directory now (see [`Repository::path`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Repository> {
        let root = absolute(path.as_ref())?;
        let repo = Repository {
            real_refs: fs::canonicalize(root.join("refs")).unwrap_or_default(),
            root,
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
                raw_os_error: None,
            }),
            Err(e) => Err(Error::Io {
                path: self.root.display().to_string(),
                message: format!("not a chronograph repository ({e})"),
                raw_os_error: e.raw_os_error(),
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

    /// Whether the commit (and therefore its whole history) is stored. This looks at the disk, not
    /// at what the handle remembers, so it is `false` once a collection has deleted the commit,
    /// also when [`Repository::load`] still returns it from memory. It forgets nothing.
    pub fn contains(&self, id: CommitId) -> bool {
        self.trashed(id).is_some()
    }

    /// The commits of `id`'s history that are only in the trash, oldest first; none if `id` is not
    /// in the trash. The histories of commits outside of it are safe (see [`gc`]) and not looked
    /// at. `None` if a commit is nowhere.
    fn trashed(&self, id: CommitId) -> Option<Vec<CommitId>> {
        let outside = |c| self.object_path(c).is_file();
        let links = |c| {
            if outside(c) {
                return Ok(None);
            }
            match read_header(&self.trash_path(c)) {
                Ok(header) => links_in(c, &header).map(Some),
                // Stored again between the two looks.
                Err(_) if outside(c) => Ok(None),
                Err(_) => Err(Error::CommitNotFound(c.to_string())),
            }
        };
        oldest_first(&[id], links, cyclic).ok()
    }

    /// Makes sure that a garbage collection will not delete commit `id` once the caller has built
    /// on it: stores what is in the trash again (see [`gc`]). `false` if the commit is not stored
    /// (any more).
    fn secure(&self, id: CommitId) -> Result<bool> {
        for _ in 0..COLLECTED_ATTEMPTS {
            let Some(trashed) = self.trashed(id) else {
                break;
            };
            let again = trashed.into_iter().try_for_each(|c| {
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
        self.write_object(id, links_in(id, &bytes)?, &bytes)
    }

    /// [`Repository::secure`], with `CommitNotFound` instead of `false`.
    fn require(&self, id: CommitId) -> Result<()> {
        if self.secure(id)? {
            Ok(())
        } else {
            Err(self.not_stored(id))
        }
    }

    /// `CommitNotFound` for `id`, or `Io` if the whole repository has gone.
    fn not_stored(&self, id: CommitId) -> Error {
        let gone = self.check().err();
        gone.unwrap_or_else(|| Error::CommitNotFound(id.to_string()))
    }

    /// Makes commit `id` count as used just now, which is what the minimum age of a garbage
    /// collection is measured from; `false` if it is not stored. Without the right to do that, it is
    /// stored all the same (`true`).
    fn touch(&self, id: CommitId) -> Result<bool> {
        let path = self.object_path(id);
        while self.secure(id)? {
            #[cfg(test)]
            tests::step("touch: found");
            let mut options = OpenOptions::new();
            options.write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
                // Windows grants this for a file that is read-only, too.
                options.access_mode(FILE_WRITE_ATTRIBUTES);
            }
            let file = options.open(&path);
            #[cfg(test)]
            tests::step("touch: opened");
            match file.and_then(|f| f.set_modified(SystemTime::now())) {
                // Otherwise a collection has moved it, perhaps after a look at its age.
                Ok(()) if path.is_file() => return Ok(true),
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    // On POSIX only its owner may set the time of a file, but everybody who can
                    // write to the directory can put an equal file in its place.
                    let bytes = self.read_checked(id)?;
                    let links = links_in(id, &bytes)?;
                    use io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
                    return match self.try_write_new(&path, links, &bytes, false) {
                        Err(Unwritten {
                            kind: Some(PermissionDenied | ReadOnlyFilesystem),
                            ..
                        }) => Ok(true),
                        written => written.map(|()| true).map_err(|e| e.error),
                    };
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
        Err(self.not_stored(id))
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

    /// The links of stored commit `id`, read from the object's header alone (objects are
    /// checked when they are stored, and again whenever they are read in full).
    fn links_of(&self, id: CommitId) -> Result<Links> {
        links_in(id, &self.find_object(id, read_header)?)
    }

    /// Writes object `id` and returns once it is durable. `CommitNotFound` if a commit it links
    /// to is not stored.
    fn write_object(&self, id: CommitId, links: Links, bytes: &[u8]) -> Result<()> {
        let path = self.object_path(id);
        let dir = path.parent().expect("objects live in a directory");
        if path.is_file() {
            // Another writer got there first and may not have synced it yet.
            return sync_dir(dir);
        }
        if let Err((at, e)) = try_create_dirs(dir, &self.root.join("objects")) {
            self.check()?;
            return Err(io_error(at, e));
        }
        let written = self.try_write_new(&path, links, bytes, true);
        written.map_err(|e| e.error)
    }

    fn try_write_new(
        &self,
        path: &Path,
        links: Links,
        bytes: &[u8],
        keep_existing: bool,
    ) -> std::result::Result<(), Unwritten> {
        let ready = || links.iter().try_for_each(|link| self.require(link));
        let written = try_write_atomic(path, bytes, keep_existing, ready, || Ok(()))?;
        match written {
            true => Ok(()),
            false => Err(Unwritten::new(path, io::ErrorKind::IsADirectory.into())),
        }
    }

    fn loaded(&self) -> MutexGuard<'_, HashMap<CommitId, Remembered>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remembers what it can of `snapshot`'s history (all of it identified), and returns the
    /// remembered version of its tip.
    ///
    /// A handle keeps one version per commit, and so one lineage per history. The versions that it
    /// loads have to fit together: every commit that one contains loads as a version that it
    /// contains. So a version is remembered only if its parent is, as itself, and the commit that
    /// it merged is remembered as a version that it contains. If `snapshot` reaches a commit
    /// through another version than the one remembered (a history built independently, with equal
    /// commits), what follows on it is left out, `load` rebuilds it on the remembered one, and
    /// `None` is returned (unless the tip's commit is remembered).
    fn remember(&self, snapshot: &Snapshot) -> Option<Remembered> {
        let _finish = Aside::new();
        let tip = &snapshot.inner.meta;
        let mut loaded = self.loaded();
        let new = contained_until(tip, |v| loaded.contains_key(&known_id(v)));
        // `snapshot` can contain two versions of one commit: then its own line comes first.
        let mut line = HashMap::new();
        let mut next = Some(tip);
        while let Some(version) = next
            && !loaded.contains_key(&known_id(version))
        {
            line.insert(known_id(version), version.seq);
            next = version.parent.as_ref();
        }
        // Every version comes before those it links to.
        for version in new.into_iter().rev() {
            let id = known_id(version);
            let as_itself = |link: &Arc<VersionMeta>| {
                let known = loaded.get(&known_id(link));
                known.is_some_and(|(_, known)| Arc::ptr_eq(known, link))
            };
            let within = |link: &Arc<VersionMeta>| {
                let known = loaded.get(&known_id(link));
                known.is_some_and(|(_, known)| contained(version, known.id()).is_some())
            };
            let fits = version.parent.as_ref().is_none_or(as_itself)
                && (version.merged.as_ref()).is_none_or(|link| as_itself(link) || within(link))
                && line.get(&id).is_none_or(|&seq| seq == version.seq);
            if fits && let Entry::Vacant(free) = loaded.entry(id) {
                free.insert((snapshot.clone(), version.clone()));
            }
        }
        loaded.get(&known_id(tip)).cloned()
    }

    /// Forgets the remembered versions (see the type documentation), releasing their memory. What is
    /// loaded afterwards need not belong together with what was loaded before, or with what a load
    /// returns that was running meanwhile.
    pub fn forget(&self) {
        self.loaded().clear();
    }

    /// Stores every commit of `snapshot`'s history that is not stored yet, those of the versions
    /// merged into it included (each after the commits it builds on), and returns its commit ID.
    /// After the commit IDs are known, this takes time for the commits that the repository lacks and
    /// for those that this handle does not remember yet, but not for the rest of the history. No ref
    /// reaches the commit yet: [`Repository::gc`] keeps it for its minimum age, counted from now.
    pub fn store(&self, snapshot: &Snapshot) -> Result<CommitId> {
        let id = snapshot.commit_id();
        // A garbage collection may remove the stored commits that the new ones build on.
        let collected = |e: &Error| matches!(e, Error::CommitNotFound(_));
        again(collected, || {
            Ok::<_, Error>(match self.store_missing(snapshot, id)? {
                true => Ok(()),
                false => Err(self.not_stored(id)),
            })
        })?;
        self.remember(snapshot);
        Ok(id)
    }

    /// One attempt of [`Repository::store`]; `false` if a commit was removed meanwhile.
    fn store_missing(&self, snapshot: &Snapshot, id: CommitId) -> Result<bool> {
        // Every version comes before those it links to.
        let missing = contained_until(&snapshot.inner.meta, |meta| self.contains(known_id(meta)));
        if missing.is_empty() {
            return self.touch(id);
        }
        for meta in missing.into_iter().rev() {
            cancel::check();
            let object = encode_object(snapshot, meta);
            match self.write_object(known_id(meta), known_links(meta), &object) {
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
    /// Merges know again which version they merged, so [`crate::revert`] can undo a commit that
    /// a merge brought in: load it through the same handle to get its version ID.
    /// Only the objects of the commits not remembered are read: every object read is checked
    /// against its ID, and every rebuilt commit must reproduce it, but a remembered version is
    /// returned from memory without touching the disk. To check what is stored, load through a
    /// fresh handle or after [`Repository::forget`]. `CommitNotFound` if `id` is not stored,
    /// `InvalidFormat` for a corrupted repository.
    pub fn load(&self, id: CommitId) -> Result<Snapshot> {
        let (snapshot, version) = self.version(id)?;
        Ok(snapshot.rewind(&version))
    }

    /// The remembered version of commit `id`; if there is none, it is rebuilt first.
    fn version(&self, id: CommitId) -> Result<Remembered> {
        // Objects never change, so an attempt goes on with what those before it have read, however
        // often other threads change what is remembered.
        let mut objects = HashMap::new();
        loop {
            let known = self.loaded().get(&id).cloned();
            if let Some(version) = known {
                return Ok(version);
            }
            // A concurrent load may have remembered another lineage of this history meanwhile:
            // that lineage wins, and the history is rebuilt again on it.
            if let Some(tip) = self.rebuild(id, &mut objects)?
                && let Some(version) = self.remember(&tip)
            {
                return Ok(version);
            }
        }
    }

    /// Rebuilds the history of `id` from its objects, back to its root or to the remembered
    /// versions that it builds on, whose lineage it continues. It adds the objects that are missing
    /// in `objects` and takes out those it makes versions of. `None` if this handle has forgotten
    /// versions meanwhile, or remembers `id`: then the caller looks again.
    fn rebuild(
        &self,
        id: CommitId,
        objects: &mut HashMap<CommitId, Object>,
    ) -> Result<Option<Snapshot>> {
        let read = |c| {
            if self.loaded().contains_key(&c) {
                return Ok(None);
            }
            let object = match objects.entry(c) {
                Entry::Occupied(object) => object.into_mut(),
                Entry::Vacant(free) => {
                    #[cfg(test)]
                    tests::step("load: read");
                    free.insert(self.read_object(c)?.1)
                }
            };
            Ok(Some(object.links))
        };
        oldest_first(&[id], read, cyclic)?;
        // Other threads may have changed what is remembered since. Looked up together, versions of
        // one history belong together.
        let mut known: HashMap<CommitId, Remembered> = HashMap::new();
        let mut forgotten = false;
        let order = {
            let _aside = Aside::new(); // Nothing stops this while it holds the lock.
            let loaded = self.loaded();
            let links = |c| {
                if let Some(version) = loaded.get(&c) {
                    known.insert(c, version.clone());
                    return Ok(None);
                }
                let object = objects.get(&c);
                forgotten |= object.is_none();
                Ok(object.map(|o| o.links))
            };
            oldest_first(&[id], links, cyclic)?
        };
        if forgotten {
            return Ok(None);
        }

        // A merge joins versions that share an ancestor, so all lines of descent begin at one root.
        let read = || order.iter().map(|c| &objects[c]);
        let roots = read().filter(|o| o.links.parent.is_none());
        let one_root = match roots.count() {
            0 => have_one_root(known.values().map(|(_, version)| version)),
            roots => roots == 1 && known.is_empty(),
        };
        if !one_root {
            return Err(invalid(format!(
                "the history of commit {id} begins with more than one root"
            )));
        }

        // The versions that commits are made on: remembered ones, and those that are made here.
        let mut bases = Bases::new(read().flat_map(|o| o.links.iter()));
        let mut rewound = Rewound::default();
        let mut take = |bases: &mut Bases<CommitId>, id| {
            if let Some((snapshot, version)) = known.get(&id)
                && !bases.has(id)
            {
                bases.add(id, &rewound.version(snapshot, version));
            }
            bases.take(id)
        };
        // Next to versions that were loaded before, the others get places between them.
        let mut after = (!known.is_empty()).then_some(0);
        let mut tip = None;
        for c in order {
            let object = objects
                .remove(&c)
                .expect("every commit in the order was read");
            let parent = object.links.parent.map(|p| take(&mut bases, p));
            let merged = object.links.merged.map(|m| take(&mut bases, m));
            let version = remake(c, object, parent, merged, after)?;
            after = after.map(|_| version.meta().order);
            bases.add(c, &version);
            tip = Some(version);
        }
        Ok(tip)
    }

    fn read_commit_info(&self, id: CommitId) -> Result<(Links, CommitInfo)> {
        let (_, object) = self.read_object(id)?;
        let Links { parent, merged } = object.links;
        let info = CommitInfo {
            id,
            parent,
            merged,
            message: object.message,
            timestamp: object.timestamp,
        };
        Ok((object.links, info))
    }

    /// The commits of `id`'s history, oldest first: every commit once and after those it builds
    /// on. For a merge that is the history of its parent, then what the merge brought in, then the
    /// merge; [`CommitInfo::merged`] names the version it merged. Reads and checks every object.
    pub fn log(&self, id: CommitId) -> Result<Vec<CommitInfo>> {
        let mut found = HashMap::new();
        let read = |c| {
            let (links, info) = self.read_commit_info(c)?;
            found.insert(c, info);
            Ok(Some(links))
        };
        let order = oldest_first(&[id], read, cyclic)?;
        Ok(order.iter().filter_map(|c| found.remove(c)).collect())
    }

    /// Up to `limit` commits starting at `id`, newest first: nearest by number of links,
    /// visiting the parent before the version merged, each commit once. Unlike [`Self::log`],
    /// reads and checks only the commits listed (none for a limit of zero).
    pub fn log_limited(&self, id: CommitId, limit: usize) -> Result<Vec<CommitInfo>> {
        let mut commits = Vec::new();
        page_of(&[id], limit, |c| {
            let (links, info) = self.read_commit_info(c)?;
            commits.push(info);
            Ok(links)
        })?;
        Ok(commits)
    }

    /// Whether the history of commit `descendant` holds commit `ancestor` (both stored): whether
    /// they are the same, or the parents and the versions merged lead from one to the other. So
    /// a merge holds what it merged, although [`Snapshot::is_ancestor_of`] knows only the line of
    /// parents.
    ///
    /// Reads object headers, the nearest commits first and each once, until `ancestor` is found.
    /// Needs constant space down to the first merge. `InvalidFormat` if corrupted headers lead
    /// round in circles.
    pub fn is_ancestor(&self, ancestor: CommitId, descendant: CommitId) -> Result<bool> {
        if !self.contains(ancestor) {
            return Err(self.not_stored(ancestor));
        }
        let mut walk = Walk::default();
        let mut cur = descendant;
        let links = loop {
            if cur == ancestor {
                return Ok(true);
            }
            walk.visit(cur)?;
            match self.links_of(cur)? {
                Links {
                    parent: Some(parent),
                    merged: None,
                } => cur = parent,
                Links { parent: None, .. } => return Ok(false),
                links => break links,
            }
        };
        // `cur` is a merge.
        let mut found = HashMap::from([(cur, links)]);
        let mut next: VecDeque<CommitId> = links.iter().collect();
        while let Some(c) = next.pop_front() {
            if c == ancestor {
                return Ok(true);
            }
            if let Entry::Vacant(new) = found.entry(c) {
                next.extend(new.insert(self.links_of(c)?).iter());
            }
        }
        // That two ways lead to one commit is normal now, so circles need another look.
        oldest_first(&[cur], |c| Ok(found.get(&c).copied()), cyclic)?;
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
        Ok(self.look_up(&[name])?[0])
    }

    /// The commits that refs `names` point to, `None` for each one that does not exist.
    fn look_up(&self, names: &[&str]) -> Result<Vec<Option<CommitId>>> {
        let mut out = vec![None; names.len()];
        let mut files = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let path = self.ref_path(name)?;
            if let Some(file) = RefFile::read(&path)? {
                files.push((i, path, file));
            }
        }
        // Where the file system ignores case, a file opens under every spelling of its name. So ask
        // how it is spelled, and then read it again: if others have deleted or replaced it
        // meanwhile, the answer was about another file, or about none.
        let mut looks = 0;
        while let Some((_, path, _)) = files.first() {
            if looks == REF_LOOKS {
                return Err(Error::Io {
                    path: path.display().to_string(),
                    message: "the ref moves faster than it can be read".into(),
                    raw_os_error: None,
                });
            }
            looks += 1;
            #[cfg(test)]
            tests::look("read");
            let mut listed = HashMap::new();
            let mut moved = Vec::new();
            for (i, path, before) in files {
                let name = names[i];
                let exact =
                    names.len() == 1 && self.is_told(name) || self.is_listed(name, &mut listed)?;
                #[cfg(test)]
                tests::look("asked");
                match RefFile::read(&path)? {
                    Some(after) if after.is(&before) => {
                        if exact {
                            out[i] = Some(before.commit(name)?);
                        }
                    }
                    Some(after) => moved.push((i, path, after)),
                    None => {}
                }
            }
            files = moved;
        }
        if out.contains(&None) {
            // There is no such ref, or no repository any more: its volume is not mounted, say.
            self.check()?;
        }
        Ok(out)
    }

    /// Whether the file system tells that the file of ref `name` is spelled like this. That saves
    /// reading directories, but only some do, and none tells the name of a link.
    fn is_told(&self, name: &str) -> bool {
        // Windows and macOS tell the real name. Linux only repeats the question; therefore they are
        // asked with the other spelling.
        fs::canonicalize(self.root.join("refs").join(swap_case(name))).is_ok_and(|real| {
            real.strip_prefix(&self.real_refs)
                .is_ok_and(|real| real == Path::new(name))
        })
    }

    /// Whether the file of ref `name`, which exists under some spelling, has exactly this one in the
    /// directories. They are read unless they are in `listed`, and added to it.
    fn is_listed(
        &self,
        name: &str,
        listed: &mut HashMap<PathBuf, HashSet<OsString>>,
    ) -> Result<bool> {
        #[cfg(test)]
        tests::look("not told");
        let mut dir = self.root.join("refs");
        for part in name.split('/') {
            let other = swap_case(part);
            // Without letters there is one spelling. If the other one is not found although the file
            // is there, the file system tells the two apart. On Windows, files of earlier versions
            // may have equal times, so the file may have been gone for a moment: look for its name.
            let alone = other == part
                || cfg!(unix)
                    && fs::symlink_metadata(dir.join(other))
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
            if !alone {
                if !listed.contains_key(&dir) {
                    let entries = entries_in(&dir).map_err(|e| io_error(&dir, e))?;
                    let names = entries.into_iter().map(|(name, _)| name).collect();
                    listed.insert(dir.clone(), names);
                }
                if !listed[&dir].contains(OsStr::new(part)) {
                    return Ok(false);
                }
            }
            dir.push(part);
        }
        Ok(true)
    }

    /// Checks that ref `name` can be created: no ref, and no directory of refs, may have the same
    /// name in other letters' case, because many file systems take the two for one file. The rule
    /// is the same on every file system, so that a repository can be copied to any other
    /// (`InvalidArgument`). Nor can a ref be nested below another (`Io`). `Locked` if there is no
    /// such ref, but somebody holds the lock of one and may be about to create it.
    fn check_new_ref(&self, name: &str) -> Result<()> {
        loop {
            return match self.obstacle(name)? {
                None => Ok(()),
                Some(Obstacle::Name(why)) => Err(Error::InvalidArgument(why)),
                Some(Obstacle::Nested(path, message)) => Err(Error::Io {
                    path: path.display().to_string(),
                    message,
                    raw_os_error: None,
                }),
                Some(Obstacle::Lock(path)) if LockFile::remove_dead(&path) => continue,
                Some(Obstacle::Lock(path)) => Err(Error::Locked(path.display().to_string())),
            };
        }
    }

    /// What keeps ref `name` from being created, if anything does: a ref rather than a lock, and
    /// that rather than something else. Empty directories left behind are no obstacle and are
    /// removed.
    fn obstacle(&self, name: &str) -> Result<Option<Obstacle>> {
        for _ in 0..REF_LOOKS {
            if let Some(found) = self.look_around(name)? {
                return Ok(found);
            }
        }
        Err(Error::Io {
            path: self.root.join("refs").display().to_string(),
            message: format!("the refs around {name:?} move faster than they can be read"),
            raw_os_error: None,
        })
    }

    /// [`Repository::obstacle`], or `None` if what is in the way does not have the name under which it
    /// was found. Where the file system ignores case, a directory opens under every spelling, so one
    /// that others have put in the place of `a` since `a` was listed may be `A`.
    fn look_around(&self, name: &str) -> Result<Option<Option<Obstacle>>> {
        let is_there = |called: &str| self.is_listed(called, &mut HashMap::new());
        let refuse = |why: String| {
            let why = format!("ref {name:?} cannot be created: {why}");
            Ok(Some(Some(Obstacle::Name(why))))
        };
        if name
            .split('/')
            .any(|p| p.to_ascii_lowercase().ends_with(".lock"))
        {
            return refuse("names ending with \".lock\" are lock files".into());
        }
        let nested = |path: PathBuf, while_what: String| {
            let message = format!("{REFUSED}{name:?} cannot be created while {while_what}");
            Ok(Some(Some(Obstacle::Nested(path, message))))
        };
        let refs = self.root.join("refs");
        let left = |file: PathBuf| {
            let called = name_below(&refs, &file).unwrap_or_default();
            if !is_there(&called)? {
                return Ok(None);
            }
            let why = match called.ends_with(".tmp") {
                true => " (an interrupted writer left it behind; a garbage collection deletes it)",
                false => "",
            };
            nested(file, format!("{called:?} exists{why}"))
        };
        let mut held = None;
        let mut dir = refs.clone();
        let mut above = String::new();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            let is_last = parts.peek().is_none();
            // Everything that concerns this part of the name, under its real name: a file can open
            // under others.
            #[cfg(test)]
            tests::look("around");
            let mut entries = entries_in(&dir).map_err(|e| io_error(&dir, e))?;
            entries.retain(|(found, _)| {
                let found = found.to_string_lossy();
                let found = found.strip_suffix(".lock").unwrap_or(&found);
                found.eq_ignore_ascii_case(part)
            });
            entries.sort();
            let mut goes_on = false;
            for (found, is_dir) in entries {
                let path = dir.join(&found);
                let found = found.to_string_lossy();
                let is_same = found == part;
                let in_the_way = if let Some(locked) = found.strip_suffix(".lock") {
                    // The lock of the whole name is the one that its writer takes itself.
                    (locked != part || !is_last).then_some(Held::Lock(path))
                } else if is_same && is_dir != is_last {
                    // The directory that the ref goes into, or the ref itself.
                    goes_on = is_dir;
                    None
                } else if is_dir {
                    clear_dirs(&path, &format!("{above}{found}")).map_err(|e| io_error(&path, e))?
                } else if path.is_file() {
                    Some(Held::Ref)
                } else {
                    // Gone, or a link that leads nowhere.
                    let is_there = fs::symlink_metadata(&path).is_ok();
                    is_there.then_some(Held::Other(path))
                };
                if in_the_way != Some(Held::Ref) {
                    held = held.into_iter().chain(in_the_way).min();
                    continue;
                }
                let path = dir.join(&*found);
                let found = format!("{above}{found}");
                if !is_there(&found)? {
                    return Ok(None);
                }
                return if !is_same {
                    refuse(format!(
                        "{found:?} exists, and names that differ only in letter case are the same \
                         file on many systems"
                    ))
                } else if is_last {
                    nested(path, "refs nested below it exist".into())
                } else {
                    nested(path, format!("ref {found:?} exists"))
                };
            }
            if !goes_on {
                break;
            }
            dir.push(part);
            above.push_str(part);
            above.push('/');
        }
        match held {
            Some(Held::Lock(lock)) => Ok(Some(Some(Obstacle::Lock(lock)))),
            Some(Held::Other(file)) => left(file),
            _ => Ok(Some(None)),
        }
    }

    /// Every ref and the commit it points to, sorted by name.
    pub fn refs(&self) -> Result<Vec<(String, CommitId)>> {
        let mut names = Vec::new();
        // The directories still to be read, and what the names of the refs in them begin with.
        let mut dirs = vec![(self.root.join("refs"), String::new())];
        while let Some((dir, above)) = dirs.pop() {
            #[cfg(test)]
            tests::look("listing");
            let entries = match read_entries(&dir) {
                // Removed meanwhile with the last ref in it (see `prune_ref_dirs`), and perhaps a
                // ref has its name now.
                Err(e)
                    if !above.is_empty()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                {
                    continue;
                }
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
        names.retain(|name| check_ref_name(name).is_ok());
        for i in (0..names.len()).rev() {
            if is_foreign(&names[i])
                && let Some(file) = RefFile::read(&self.ref_path(&names[i])?)?
                && file.commit(&names[i]).is_err()
            {
                names.swap_remove(i);
            }
        }
        names.sort();
        let mut out = Vec::new();
        for names in names.chunks(REFS_AT_ONCE) {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            // A ref with another spelling may have taken the place of one that was listed.
            for (name, id) in names.iter().zip(self.look_up(&names)?) {
                out.extend(id.map(|id| (name.to_string(), id)));
            }
        }
        Ok(out)
    }

    /// Compare-and-swap: points ref `name` at `new` (`None` deletes it) if it currently points at
    /// `expected` (`None`: the ref must not exist); `RefConflict` otherwise. `new` can be any stored
    /// commit, also one of another history. Runs under the ref's
    /// lock file (`Locked` if another writer holds it longer than the lock timeout).
    /// `CommitNotFound` if `new` is not stored. A ref and a ref nested below it (`a` and `a/b`)
    /// cannot coexist (`Io`); the directories of nested refs are removed with their last ref.
    /// Deleting a ref that does not exist (`None`, `None`) changes nothing, also for the name of
    /// a directory of nested refs.
    ///
    /// After an error the ref is as it was, with one exception: if its directory cannot be synced
    /// (`Io`), it has moved already, and a crash may take that back. [`Repository::get_ref`] tells.
    ///
    /// Many file systems ignore the case of names, so on every one of them a ref cannot be
    /// created beside a ref or a directory of refs whose name differs from its own only in case
    /// (`InvalidArgument`). Creating a ref waits for whoever holds the lock of a ref that cannot
    /// exist beside it, for one reason or the other, as it does for the lock of `name`.
    pub fn update_ref(
        &self,
        name: &str,
        new: Option<CommitId>,
        expected: Option<CommitId>,
    ) -> Result<()> {
        let (pause, longest) = (Duration::from_millis(1), Duration::from_millis(20));
        let mut patience = Patience::new(self.lock_timeout, pause, longest);
        let mut disturbed = 0;
        loop {
            match self.try_update_ref(name, new, expected, patience.left()) {
                Ok(Attempt::Done) => return Ok(()),
                Ok(Attempt::Disturbed(_)) if disturbed < 3 => {
                    disturbed += 1;
                    continue;
                }
                Ok(Attempt::Disturbed(_)) if disturbed < 100 => disturbed += 1,
                Ok(Attempt::Disturbed(e)) => return Err(e),
                Err(Error::Locked(_)) if !patience.is_over(None) => {}
                Err(e @ Error::Cancelled { .. }) => {
                    // At the last moment, and everything is cleaned up by now.
                    cancel::check();
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
            // Two writers that create refs that exclude each other have given way to each other, or
            // one removes the empty directories of the other as fast as they are created. Pauses of
            // random length let one of them go first.
            #[cfg(test)]
            tests::step("ref: pause");
            patience.pause(true);
        }
    }

    /// [`Repository::update_ref`], waiting for the ref's own lock as long as `patience` lasts. If
    /// somebody holds the lock of a ref that cannot exist beside the one that this creates, it gives
    /// up its lock and fails at once (`Locked`), so that no two writers wait for each other.
    fn try_update_ref(
        &self,
        name: &str,
        new: Option<CommitId>,
        expected: Option<CommitId>,
        patience: Duration,
    ) -> Result<Attempt> {
        let path = self.ref_path(name)?;
        if let Some(id) = new
            && !self.contains(id)
        {
            return Err(self.not_stored(id));
        }
        let conflict = |actual: Option<CommitId>| Error::RefConflict {
            name: name.into(),
            expected: expected.map(|c| c.to_string()),
            actual: actual.map(|c| c.to_string()),
        };
        let dir = path.parent().expect("refs live in a directory");
        let creates = new.is_some() && expected.is_none();
        if creates {
            if self.get_ref(name)?.is_none() {
                // Before a directory is created, which would be in the way of a ref of that name;
                // the check that counts is under the lock.
                self.check_new_ref(name)?;
            }
            let refs = self.root.join("refs");
            if !refs.is_dir() {
                self.check()?;
                return Err(no_directory(&refs));
            }
            if let Err((at, e)) = try_create_dirs(dir, &refs) {
                return match e.kind() {
                    // Another writer has removed a directory with the last ref in it, or has
                    // created a ref in its place.
                    io::ErrorKind::NotFound
                    | io::ErrorKind::AlreadyExists
                    | io::ErrorKind::NotADirectory => Ok(Attempt::Disturbed(io_error(at, e))),
                    _ => Err(io_error(at, e)),
                };
            }
            #[cfg(test)]
            tests::look("dirs");
        }
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let Some(held) = LockFile::acquire(PathBuf::from(lock), patience)? else {
            self.check()?;
            return match expected {
                _ if creates => Ok(Attempt::Disturbed(no_directory(dir))),
                // Without its directory the ref does not exist: nothing to move or delete.
                None => Ok(Attempt::Done),
                Some(_) => Err(conflict(None)),
            };
        };
        #[cfg(test)]
        tests::step("ref: locked");
        let mut finish = Aside::new();
        // What can still keep the ref from moving: the call was cancelled, or its lock is gone.
        let mut last = || finish.last_look().and_then(|()| held.check());
        let actual = self.get_ref(name)?;
        let refused = if actual != expected {
            Some(conflict(actual))
        } else if creates {
            // Every other writer has left its lock before it looks, too, so one of the two sees the
            // other. A lock that is gone at the first look has given way to its ref at the second.
            let look = || self.check_new_ref(name);
            look().and_then(|()| look()).err()
        } else {
            None
        };
        if refused.is_some() || new.is_none() && actual.is_none() {
            if actual.is_none() {
                // `path` may be the directory of other refs, which stay.
                drop(held);
                self.prune_ref_dirs(dir);
            }
            return refused.map_or(Ok(Attempt::Done), Err);
        }
        if let Some(old) = actual
            && new != actual
            && !new.is_some_and(|id| self.links_of(id).is_ok_and(|l| l.iter().any(|c| c == old)))
        {
            // Perhaps no ref reaches it any more: its minimum age counts from now. Best effort,
            // because the ref can be moved without the right to touch the commit.
            let _ = self.touch(old);
        }
        match new {
            Some(id) => {
                let content = format!("{id}\n");
                let ready = || self.require(id);
                let written = write_atomic(&path, content.as_bytes(), false, ready, last);
                if creates && !matches!(written, Ok(true)) {
                    drop(held);
                    self.prune_ref_dirs(dir);
                }
                Ok(match written? {
                    true => Attempt::Done,
                    // Somebody is about to create a ref below this one, and will see the lock.
                    false => {
                        let is_dir = io::ErrorKind::IsADirectory;
                        Attempt::Disturbed(io_error(&path, is_dir.into()))
                    }
                })
            }
            None => {
                #[cfg(test)]
                tests::step("ref: delete");
                let removed = deleting(&path, || match last() {
                    Ok(()) => fs::remove_file(&path).map(Ok),
                    Err(e) => Ok(Err(e)),
                });
                match removed {
                    Ok(looked) => {
                        looked?;
                        #[cfg(test)]
                        tests::observe(tests::Event::Removed(path.clone()));
                        sync_dir(dir)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(&path, e)),
                }
                drop(held);
                self.prune_ref_dirs(dir);
                Ok(Attempt::Done)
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
    /// Its own commits are those after `base` on the line of parents that leads to `snapshot`, as
    /// far as the tip's history does not hold them; if `snapshot` does not descend from `base` (a
    /// merge into another branch, say), those after the newest one that the tip's history holds.
    /// A merge among them is made again and still records what it merged. If `snapshot` holds the tip
    /// already, because its writer has merged it, there is nothing to replay. Commits are compared by their
    /// IDs, so it does not matter which in-memory version of a commit `snapshot` was built from.
    /// Returns the published version (`snapshot` itself, or its replay on the version of the tip
    /// that this handle loads).
    ///
    /// [`Error::ReplayConflict`] if a commit does not apply on the new tip; `UnrelatedLineage` if
    /// the tip's history holds no commit of `snapshot`'s, also when nobody has moved the ref: what was
    /// published is replaced by another history only with [`Repository::update_ref`]. `RefConflict` with
    /// `expected: base` and `actual: None` if the ref no longer exists, because there is no tip to replay
    /// on and creating the ref again would undo its deletion (publish with `base` `None` to do that).
    /// After an error the ref is as it was, with the exception that [`Repository::update_ref`] names, and
    /// commits that were stored before stay until [`Repository::gc`].
    ///
    /// For versions that hold RDF, use [`Repository::publish_with`] and [`Nodes::Implied`].
    pub fn publish(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
    ) -> Result<Snapshot> {
        self.publish_with(name, snapshot, base, Nodes::Explicit)
    }

    /// [`Repository::publish`], and `nodes` tells whether nodes are implied by their edges when the
    /// commits are replayed ([`crate::rebase_with`]). Always say so for versions that hold RDF: then
    /// two writers conflict only if they have changed the same triple in different ways.
    ///
    /// The options can also settle conflicts ([`MergeOptions`]): `ours` is what the ref holds by then,
    /// `theirs` the commit of `snapshot` that is replayed. If yet another writer moves the ref during the
    /// replay, that starts again on the newest tip, and a function is asked again.
    pub fn publish_with<'r>(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: impl Into<MergeOptions<'r>>,
    ) -> Result<Snapshot> {
        self.publish_checked(name, snapshot, base, options, |_| Ok(()))
    }

    /// [`Repository::publish_with`], where `check` sees every version before the ref moves to it:
    /// `snapshot` itself, and whenever another writer was faster, what comes out of the replay. Its error
    /// ends the call, and the ref stays. So a rule about the whole graph holds for every version that the
    /// ref gets like this, also where two changes keep it one by one and break it together. The commits
    /// that a version brings along are not checked one by one.
    ///
    /// ```
    /// use chronograph_core::{Error, Graph, Nodes, Repository, Snapshot, topological_sort};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-chk-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// let start = repo.publish("main", &g.commit("start"), None)?;
    /// let base = Some(start.commit_id());
    /// let publish = |u, v| {
    ///     let mut w = start.branch();
    ///     w.add_edge(u, v, 1)?;
    ///     let acyclic = |version: &Snapshot| topological_sort(version).map(drop);
    ///     repo.publish_checked("main", &w.commit("a dependency"), base, Nodes::Explicit, acyclic)
    /// };
    /// publish("a", "b")?;
    /// assert!(matches!(publish("b", "a"), Err(Error::NotAcyclic { .. }))); // valid by itself
    /// assert_eq!(repo.checkout("main")?.edge_count(), 1);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn publish_checked<'r, E, F>(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: impl Into<MergeOptions<'r>>,
        mut check: F,
    ) -> std::result::Result<Snapshot, E>
    where
        E: From<Error>,
        F: FnMut(&Snapshot) -> std::result::Result<(), E>,
    {
        if let Some(base) = base {
            self.check_related(snapshot, base)?;
        }
        let mut options = options.into();
        let mut snap = snapshot.clone();
        let mut checked: Option<Snapshot> = None;
        let mut expected = base;
        again(is_faster, || {
            if !checked.as_ref().is_some_and(|c| c.same_version(&snap)) {
                check(&snap)?;
                checked = Some(snap.clone());
            }
            let id = self.store(&snap)?;
            snap.keep_names();
            #[cfg(test)]
            tests::step("publish: stored");
            match self.update_ref(name, Some(id), expected) {
                Err(e @ Error::RefConflict { .. }) => {
                    let tip = self.tip(name)?;
                    // Every attempt starts from `snapshot`: the last replay holds commits of a
                    // tip that its writer may have withdrawn since.
                    snap = match &tip {
                        Some((_, tip)) => match self.replay_on(tip, snapshot, base, &mut options) {
                            // Something that `snapshot` merged is gone: stored again above.
                            Err(e @ Error::CommitNotFound(_)) => return Ok(Err(e)),
                            replayed => replayed?,
                        },
                        None if base.is_none() => snapshot.clone(),
                        None => {
                            return Err(Error::RefConflict {
                                name: name.into(),
                                expected: base.map(|c| c.to_string()),
                                actual: None,
                            }
                            .into());
                        }
                    };
                    expected = tip.map(|(id, _)| id);
                    Ok(Err(e))
                }
                moved => Ok(moved.map(|()| snap.clone())),
            }
        })
    }

    /// `UnrelatedLineage` if `snapshot` has no commit in common with `base`, which it is to replace.
    fn check_related(&self, snapshot: &Snapshot, base: CommitId) -> Result<()> {
        snapshot.commit_id();
        let mine = &snapshot.inner.meta;
        // As a rule it was built from `base`, a few commits ago.
        let mut line = std::iter::successors(Some(mine), |version| version.parent.as_ref());
        if line.any(|version| known_id(version) == base) {
            return Ok(());
        }
        match self.version(base) {
            Ok((_, base)) => match newest_held(mine, &base) {
                Some(_) => Ok(()),
                None => Err(Error::UnrelatedLineage),
            },
            // No ref points at it. Then `snapshot` goes on the tip, or nowhere.
            Err(Error::CommitNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The commits that `snapshot` adds to `theirs`, the tip of a ref as this handle loads it, on
    /// top of it (see [`Repository::publish`]). Until [`Snapshot::keep_names`], their new IDs live only as
    /// long as they do.
    fn replay_on(
        &self,
        theirs: &Snapshot,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: &mut MergeOptions<'_>,
    ) -> Result<Snapshot> {
        let (mine, tip) = (&snapshot.inner.meta, theirs.meta());
        let shared = newest_held(mine, tip).ok_or(Error::UnrelatedLineage)?;
        let mut own = Vec::new();
        let mut cur = mine;
        while !std::ptr::eq(&**cur, shared) && base != Some(known_id(cur)) {
            own.push(cur);
            let parent = cur.parent.as_ref();
            cur = parent.expect("the shared commit is an ancestor");
        }
        // A `base` after the shared commit was withdrawn from the ref by others, and stays so.
        let withdrawn = !std::ptr::eq(&**cur, shared);
        if !withdrawn && newest_held(tip, mine).is_some_and(|held| std::ptr::eq(held, tip)) {
            return Ok(snapshot.clone());
        }
        own.reverse();
        // `snapshot` may belong to another lineage: merges are made with the versions of `theirs`.
        replay(snapshot, &own, &theirs.tentatively(), options, |version| {
            let id = known_id(version);
            let (snapshot, version) = self.version(id)?;
            match lowest_common_ancestor(tip, &version) {
                Some(_) => Ok((snapshot, version)),
                // This handle has forgotten its versions meanwhile. The caller starts again.
                None => Err(Error::CommitNotFound(id.to_string())),
            }
        })
    }

    /// Serializable read-modify-write of ref `name`. `edit` receives the ref's tip (`None` if
    /// the ref does not exist) and returns the version to publish, built from that tip (for
    /// example `tip.branch()`, edits and a commit); returning the tip itself writes nothing. The
    /// ref moves only if it still points at the tip `edit` saw; otherwise `edit` runs again on
    /// the new tip (up to 1000 times). Unlike [`Repository::publish`], which combines concurrent
    /// changes with the three-way rule, every update sees the result of all earlier ones, so
    /// read-modify-write (counters, checks across the whole graph) is safe. An error from
    /// `edit` aborts the update; `InvalidArgument` if the returned version neither descends from
    /// the tip nor has merged it, and `UnrelatedLineage` if the two have no commit in common.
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
        again(is_faster, || {
            let (tip_id, tip) = self.tip(name)?.unzip();
            let next = edit(tip.as_ref())?;
            if let Some(tip) = &tip {
                let (new, old) = (next.commit_id(), tip.commit_id());
                if new == old {
                    return Ok(Ok(next));
                }
                let held = newest_held(tip.meta(), next.meta()).ok_or(Error::UnrelatedLineage)?;
                if known_id(held) != old {
                    return Err(Error::InvalidArgument(format!(
                        "the updated version of ref {name:?} must descend from the tip it was \
                         given"
                    ))
                    .into());
                }
            }
            let id = self.store(&next)?;
            let moved = self.update_ref(name, Some(id), tip_id);
            Ok(moved.map(|()| next))
        })
    }

    /// Shortens the history of ref `name`: the versions before the last `keep_last` commits are
    /// dropped, and the version they led to becomes the root of a new history
    /// ([`Snapshot::without_history`]), on which the last commits are made again with their
    /// changes, messages and timestamps. Returns the new tip, or the tip itself if there is
    /// nothing before those commits. `RefNotFound` if there is no such ref.
    ///
    /// The last commits are counted from parent to parent. Branches that began after the new root
    /// and were merged since are made again, too, and [`crate::revert`] can still undo their
    /// commits. A branch that began earlier belongs to the old history: the commit that merged it
    /// keeps its changes and becomes an ordinary one.
    ///
    /// A commit ID stands for a whole history, so the new commits have **new IDs**, although
    /// their contents are those of the old ones. The old commits stay stored until
    /// [`Repository::gc`] removes them, unless another ref reaches them. For everybody who works
    /// on the old history this is another one: a publish based on it fails with
    /// `UnrelatedLineage`, and a copy of the repository cannot pull the ref (`NotFastForward`)
    /// before its own is deleted. (Only if the new root has the content, message and timestamp of the
    /// old one, both are the same commit. Then the histories belong together, and a publish is
    /// replayed as always.) Like [`Repository::update`], this starts again if another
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
        again(is_faster, || {
            let (tip_id, tip) = self
                .tip(name)?
                .ok_or_else(|| Error::RefNotFound(name.into()))?;
            let mut cut = &tip.inner.meta;
            let mut left = keep_last;
            while left > 0
                && let Some(parent) = &cut.parent
            {
                cut = parent;
                left -= 1;
            }
            if cut.parent.is_none() {
                return Ok(Ok(tip));
            }
            let next = shortened(&tip, cut)?;
            let id = self.store(&next)?;
            let moved = self.update_ref(name, Some(id), Some(tip_id));
            Ok(moved.map(|()| next))
        })
    }

    /// Stores a commit object received from elsewhere after checking it: its content must hash
    /// to `id`, decode as a commit object, and the commits it links to (whose presence implies
    /// that of their histories) must already be stored. An object that is there counts as stored now.
    pub(crate) fn receive_object(&self, id: CommitId, bytes: &[u8]) -> Result<()> {
        if self.touch(id)? {
            return Ok(());
        }
        let links = verify_object(id, bytes)?;
        self.write_object(id, links, bytes)
    }

    /// The stored bytes of commit object `id`, checked against the ID.
    pub(crate) fn object_bytes(&self, id: CommitId) -> Result<Vec<u8>> {
        Ok(self.read_object(id)?.0)
    }

    /// The commit ref `name` holds, after checking that moving the ref to `id` is a fast-forward:
    /// `NotFastForward` if the history of `id` does not hold that commit.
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

    /// Moves ref `name` of `repo` to `id` if that is a fast-forward (the ref is absent, or the
    /// history of `id` holds its commit). If another writer moves the ref meanwhile, the check is
    /// repeated against the new tip, so concurrent pushes see `NotFastForward`, never a conflict.
    pub(crate) fn fast_forward(repo: &Repository, name: &str, id: CommitId) -> Result<CommitId> {
        // Whoever sends a commit that has gone since has to send it again.
        let has_moved = |e: &Error| matches!(e, Error::RefConflict { .. });
        again(has_moved, || {
            let current = repo.check_fast_forward(name, id)?;
            if current == Some(id) {
                return Ok(Ok(id));
            }
            let moved = repo.update_ref(name, Some(id), current);
            Ok(moved.map(|()| id))
        })
    }

    /// Sends ref `name` to `remote` (another repository, or one served over HTTP: see
    /// [`crate::RemoteRepository`]): copies the missing commits, then fast-forwards the remote
    /// ref. `NotFastForward` if the remote moved to a commit that the history of the local one
    /// does not hold: fetch, then either merge the two or rebase the local work onto the remote
    /// tip, publish the result and push again. Of the two merges, `merge(&remote_tip, &local, ..)`
    /// is a child of the remote tip, so indexes of that version can follow; the other one is
    /// accepted, too. Returns the commit pushed.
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
            Ok(false) => Err(self.not_stored(id)),
            touched => touched.map(drop),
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
    /// one, not together: if another writer gets in between, or the copy is cancelled or its
    /// process ends, some refs may have moved. Every ref then still holds a whole history, and
    /// calling this again continues.
    pub fn copy_refs_from<R: Remote + ?Sized>(&self, remote: &R) -> Result<()> {
        let refs = remote.remote_refs()?;
        for &(_, id) in &refs {
            self.receive(remote, id)?;
        }
        let mut new = Vec::new();
        for (name, id) in &refs {
            let check = || self.check_fast_forward(name, *id);
            if copying(remote, self, *id, true, check)?.is_none() {
                match self.check_new_ref(name) {
                    // No ref is there yet; the move waits for whoever holds the lock.
                    Err(Error::Locked(_)) => {}
                    checked => checked?,
                }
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

/// Whether an update of a ref failed because another writer was faster: it has moved the ref, or a
/// garbage collection without a minimum age has removed what was just stored.
fn is_faster(e: &Error) -> bool {
    matches!(e, Error::RefConflict { .. } | Error::CommitNotFound(_))
}

/// Makes `attempt` up to 1000 times, again after every error inside of `Ok` that `starts_again` accepts.
/// All other errors end it.
fn again<T, E: From<Error>>(
    starts_again: impl Fn(&Error) -> bool,
    mut attempt: impl FnMut() -> std::result::Result<Result<T>, E>,
) -> std::result::Result<T, E> {
    let mut attempts = 1;
    loop {
        match attempt()? {
            Err(e) if attempts < PUBLISH_ATTEMPTS && starts_again(&e) => attempts += 1,
            made => return made.map_err(E::from),
        }
    }
}

/// How an attempt to update a ref ends if nothing speaks against it.
enum Attempt {
    Done,
    /// Another writer has created or removed something on the way, which has led to this error.
    Disturbed(Error),
}

/// What keeps a ref from being created (see [`Repository::obstacle`]), and how that is said.
enum Obstacle {
    /// Its name, which not every file system can tell from another.
    Name(String),
    /// Another ref at this path, refs in the directory there (`a` and `a/b` cannot both exist), or
    /// a file that is neither a ref nor a lock and keeps such a directory from being removed.
    Nested(PathBuf, String),
    /// The lock file of a writer that may be about to create a ref that excludes this one.
    Lock(PathBuf),
}

/// How the message of [`Obstacle::Nested`] begins.
const REFUSED: &str = "ref ";

/// Why a ref cannot be created beside what there is, if `error` says that. A server passes it on to
/// its clients, which may not know paths and errors of its file system.
pub(crate) fn refusal(error: &Error) -> Option<&str> {
    match error {
        Error::Io { message, .. } if message.starts_with(REFUSED) => Some(message),
        _ => None,
    }
}

/// `tip` as the last version of a history that begins at `cut`, one of its ancestors (see
/// [`Repository::compact_ref`]).
fn shortened(tip: &Snapshot, cut: &Arc<VersionMeta>) -> Result<Snapshot> {
    // The versions that descend from `cut`, each after those it links to.
    let mut within = HashSet::from([cut.seq]);
    let mut later = contained_until(&tip.inner.meta, |version| version.seq <= cut.seq);
    later.reverse();
    later.retain(|version| {
        let descends = version.parent.as_ref().map(|p| within.contains(&p.seq));
        descends == Some(true) && within.insert(version.seq)
    });
    let links = |version: &VersionMeta| {
        let of = |link: &Option<Arc<VersionMeta>>| {
            let seq = link.as_ref().map(|v| v.seq);
            seq.filter(|seq| within.contains(seq))
        };
        [of(&version.parent), of(&version.merged)]
    };
    let mut bases = Bases::new(later.iter().flat_map(|v| links(v)).flatten());
    let mut last = tip.rewind(cut).without_history();
    bases.add(cut.seq, &last);
    for version in later {
        let [parent, merged] = links(version).map(|link| link.map(|seq| bases.take(seq)));
        let on = parent.expect("a version that descends from `cut` has a parent that does");
        // The content stays, although a merge can have another base in the new history. Then it is a
        // commit with these changes that records the merge (see `VersionMeta::explained`).
        last = copy_commit(tip, version, &on, merged.as_ref())?;
        bases.add(version.seq, &last);
    }
    Ok(last)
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

/// The histories of `starts` in an order in which they can be made or stored: every commit once and
/// after those it links to, first the history of its parent and then that of the version it
/// merged. `links` tells what a commit links to, or `None` for one that is left out, with what
/// only it leads to. If commits lead round in circles, `circle` makes the error out of one of them.
fn oldest_first(
    starts: &[CommitId],
    mut links: impl FnMut(CommitId) -> Result<Option<Links>>,
    circle: impl Fn(CommitId) -> Error,
) -> Result<Vec<CommitId>> {
    let mut order = Vec::new();
    // The commits visited, and whether they are in the order already.
    let mut visited: HashMap<CommitId, bool> = HashMap::new();
    let mut stack: Vec<CommitId> = starts.iter().rev().copied().collect();
    while let Some(&c) = stack.last() {
        poll();
        if let Some(done) = visited.get_mut(&c) {
            stack.pop();
            if !std::mem::replace(done, true) {
                order.push(c);
            }
            continue;
        }
        let Some(links) = links(c)? else {
            stack.pop();
            continue;
        };
        visited.insert(c, false);
        for link in links.iter().rev() {
            match visited.get(&link) {
                None => stack.push(link),
                Some(true) => {}
                // Not done: `link` is what this walk along its history came from.
                Some(false) => return Err(circle(link)),
            }
        }
    }
    Ok(order)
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

/// Checks that `bytes` is a well-formed commit object whose ID is `id`; returns its links.
pub(crate) fn verify_object(id: CommitId, bytes: &[u8]) -> Result<Links> {
    if sha256(bytes) != id.0 {
        return Err(invalid(format!(
            "commit object {id} is corrupted (its content does not match its ID)"
        )));
    }
    Ok(decode_object(bytes)?.links)
}

/// Commit IDs per request of the replication protocol (pages of histories, presence checks, reads).
pub(crate) const MAX_BATCH: usize = 4096;
/// Object bytes per batch: a batch read stops once its objects reach it (the last one may pass
/// it), and an upload stays within it, framing included, unless a single object is larger.
pub(crate) const BATCH_BYTES: usize = 64 << 20;
/// Size of the first page of a history [`transfer`] asks for; later pages double up to
/// [`MAX_BATCH`].
const FIRST_PAGE: usize = 16;
/// Commits that one [`transfer`] copies at most. It has to list them all before it can copy the
/// oldest, so without a limit a remote that never ends its listing would fill the memory.
const MAX_TRANSFER: usize = 1 << 24;
/// The pages of one [`transfer`] list at most this many times as many commits. After a merge, a
/// page can show again what was on an earlier one, but a remote may not go on with that for ever.
const MAX_REPETITION: usize = 4;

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

/// What [`transfer`] knows about a commit.
#[derive(PartialEq)]
enum Found {
    /// A commit that is missing links to it.
    Linked,
    /// `to` lacks it, and it has these links.
    Missing(Links),
    /// `to` stores it, and so its history.
    Stored,
}

/// Copies the commits of `id`'s history that `to` lacks from `from`, each after those it links to,
/// so that `to` never holds a commit without its history. Finds them by listing `from`'s history
/// in pages of growing size and asking `to` which it stores (not going past those it has: their
/// histories are there too), then copies them in batches. Every object is checked against its ID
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
    let bad = |why: String| invalid(format!("the history of {id} was listed incorrectly: {why}"));
    let mut found = HashMap::from([(id, Found::Linked)]);
    let mut missing = 0;
    // The commits that are linked to and were on no page yet, among others.
    let mut open = VecDeque::from([id]);
    let mut page = FIRST_PAGE;
    let mut listed = 0;
    loop {
        let mut starts = Vec::new();
        while starts.len() < page
            && let Some(c) = open.pop_front()
        {
            if found.get(&c) == Some(&Found::Linked) {
                starts.push(c);
            }
        }
        if starts.is_empty() {
            break;
        }
        let commits = match starts[..] {
            [start] => from.remote_chain(start, page)?,
            _ => from.remote_chains(&starts, page)?,
        };
        let links = check_page(&starts, page, &commits).map_err(bad)?;
        listed += commits.len();
        let unknown = |c: &CommitId| matches!(found.get(c), None | Some(Found::Linked));
        let new: Vec<CommitId> = commits.iter().map(|&(c, _)| c).filter(unknown).collect();
        let present = to.remote_has(&new)?;
        if present.len() != new.len() {
            return Err(invalid(
                "the presence check answered for the wrong number of commits",
            ));
        }
        let present = new.into_iter().zip(present);
        let stored: HashSet<CommitId> = present.filter(|p| p.1).map(|p| p.0).collect();
        let mut next = VecDeque::from(starts);
        while let Some(c) = next.pop_front() {
            poll();
            match links.get(&c) {
                _ if !matches!(found.get(&c), None | Some(Found::Linked)) => {}
                _ if stored.contains(&c) => {
                    found.insert(c, Found::Stored);
                }
                Some(&links) => {
                    found.insert(c, Found::Missing(links));
                    missing += 1;
                    next.extend(links.iter());
                }
                // On another page.
                None => {
                    if found.insert(c, Found::Linked).is_none() {
                        open.push_back(c);
                    }
                }
            }
        }
        if missing > limit {
            return Err(Error::LimitExceeded(format!(
                "more than {limit} commits of the history of {id} are missing, the most that one \
                 transfer copies"
            )));
        }
        if listed / MAX_REPETITION > limit {
            return Err(Error::LimitExceeded(format!(
                "the pages that list the history of {id} repeat its commits too often"
            )));
        }
        page = (page * 2).min(MAX_BATCH);
    }
    let links = |c| match found.get(&c) {
        Some(&Found::Missing(links)) => Ok(Some(links)),
        _ => Ok(None),
    };
    // A commit's ID covers those it links to, so nobody can make one that leads back to itself.
    let circle = |c| bad(format!("commit {c} comes twice on one line of descent"));
    let missing = oldest_first(&[id], links, circle)?;
    let mut done = 0;
    while done < missing.len() {
        let wanted = &missing[done..missing.len().min(done + MAX_BATCH)];
        let objects = from.remote_read(wanted)?;
        if objects.is_empty() || objects.len() > wanted.len() {
            return Err(invalid("a batch read returned the wrong number of objects"));
        }
        let mut batch = Vec::with_capacity(objects.len());
        for (bytes, &c) in objects.into_iter().zip(wanted) {
            poll();
            let links = verify_object(c, &bytes)?;
            if found.get(&c) != Some(&Found::Missing(links)) {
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

/// After a lost push reply, follow both kinds of links from the tip reported by the retry.
pub(crate) fn history_holds(remote: &impl Remote, tip: CommitId, wanted: CommitId) -> Result<bool> {
    let mut open = vec![tip];
    let mut seen = HashSet::new();
    let mut limit = FIRST_PAGE;
    let mut listed = 0;
    while let Some(start) = open.pop() {
        if seen.contains(&start) {
            continue;
        }
        let commits = remote.remote_chain(start, limit)?;
        let page = check_page(&[start], limit, &commits).map_err(invalid)?;
        listed += commits.len();
        if listed > MAX_TRANSFER {
            return Err(Error::LimitExceeded(format!(
                "too many commits in the history of {tip}"
            )));
        }
        for (id, links) in commits {
            if id == wanted || links.iter().any(|c| c == wanted) {
                return Ok(true);
            }
            if seen.insert(id) {
                open.extend(links.iter().filter(|c| !page.contains_key(c)));
            }
        }
        limit = (limit * 2).min(MAX_BATCH);
    }
    Ok(false)
}

/// A page of the histories of `ids` (see [`Remote::remote_chains`]). `links` reads the links of a
/// commit.
fn page_of(
    ids: &[CommitId],
    limit: usize,
    mut links: impl FnMut(CommitId) -> Result<Links>,
) -> Result<Vec<(CommitId, Links)>> {
    let mut page = Vec::new();
    let mut linked = HashSet::new();
    let mut next: VecDeque<CommitId> = ids.iter().copied().collect();
    next.retain(|&c| linked.insert(c));
    let mut twice = false;
    while page.len() < limit
        && let Some(c) = next.pop_front()
    {
        let links = links(c)?;
        for link in links.iter() {
            if linked.insert(link) {
                next.push_back(link);
            } else {
                twice = true;
            }
        }
        page.push((c, links));
    }
    if twice {
        // After a merge, two ways may lead to one commit; round in circles they may not.
        let links: HashMap<CommitId, Links> = page.iter().copied().collect();
        oldest_first(ids, |c| Ok(links.get(&c).copied()), cyclic)?;
    }
    Ok(page)
}

/// The links of the commits on a page that begins with `starts` (see [`Remote::remote_chains`]), or
/// what is wrong with it.
fn check_page(
    starts: &[CommitId],
    limit: usize,
    commits: &[(CommitId, Links)],
) -> std::result::Result<HashMap<CommitId, Links>, String> {
    let first = commits.iter().take(starts.len()).map(|(c, _)| c);
    if !first.eq(starts) || commits.len() > limit {
        return Err("another page than the one asked for".into());
    }
    let mut page = HashMap::with_capacity(commits.len());
    let mut linked: HashSet<CommitId> = starts.iter().copied().collect();
    for &(c, links) in commits {
        if !linked.contains(&c) {
            return Err(format!("nothing leads to commit {c}"));
        }
        if page.insert(c, links).is_some() {
            return Err(format!("commit {c} comes twice"));
        }
        linked.extend(links.iter());
    }
    // Only the page on which a history ends is not full. That is where its root is, and nothing on
    // it leads elsewhere.
    let ends = linked.len() == page.len() && commits.iter().any(|(_, l)| l.parent.is_none());
    if commits.len() < limit && !ends {
        return Err("a page that ends early".into());
    }
    Ok(page)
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
    /// A page of the history of `id`: up to `limit` commits, the nearest ones first, each once and
    /// with its links.
    #[doc(hidden)]
    fn remote_chain(&self, id: CommitId, limit: usize) -> Result<Vec<(CommitId, Links)>> {
        self.remote_chains(&[id], limit)
    }
    /// A page of the histories of `ids` together, which come first.
    #[doc(hidden)]
    fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Vec<(CommitId, Links)>>;
    /// For each of `ids`, whether it is stored.
    #[doc(hidden)]
    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>>;
    /// The objects of `ids`, in order: all of them, or a nonempty prefix when they exceed the
    /// batch size.
    #[doc(hidden)]
    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>>;
    /// Stores `objects` in order; what each one links to is stored or earlier in the list.
    #[doc(hidden)]
    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()>;
    #[doc(hidden)]
    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>>;
    #[doc(hidden)]
    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>>;
    #[doc(hidden)]
    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId>;
}

impl Repository {
    /// `id` and up to `limit - 1` of its ancestors, from parent to parent, and the parent of the
    /// last one listed (`None` once the root is listed), for clients that do not know merges.
    pub(crate) fn ancestors(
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
            cur = self.links_of(c)?.parent;
            chain.push(c);
        }
        Ok((chain, cur))
    }
}

impl Remote for Repository {
    fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Vec<(CommitId, Links)>> {
        page_of(ids, limit, |c| self.links_of(c))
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
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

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
        static LOOKS: Cell<bool> = const { Cell::new(false) };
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

    /// A file below `refs` at one moment: its name and its content.
    type State = Option<(&'static str, &'static str)>;

    /// Runs `f`, which looks at refs, in state `begin`; at the steps given it changes to those of
    /// `plan`. Returns the result and the states there were. With `coarse`, all files have the same
    /// time.
    fn while_changing<T>(
        repo: &Repository,
        begin: State,
        plan: &[(usize, State)],
        coarse: bool,
        f: impl FnOnce() -> T,
    ) -> (T, Vec<State>) {
        let refs = repo.path().join("refs");
        let change = move |from: State, to: State| {
            if let Some((name, _)) = from {
                fs::remove_file(refs.join(name)).unwrap();
                let dirs = Path::new(name).ancestors().skip(1);
                for dir in dirs.filter(|dir| *dir != Path::new("")) {
                    fs::remove_dir(refs.join(dir)).unwrap();
                }
            }
            if let Some((name, content)) = to {
                let path = refs.join(name);
                create_dirs(parent_dir(&path)).unwrap();
                write_atomic(&path, content.as_bytes(), false, || Ok(()), || Ok(())).unwrap();
                if coarse {
                    let file = OpenOptions::new().write(true).open(&path).unwrap();
                    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
                }
            }
        };
        change(None, begin);
        let states = Rc::new(RefCell::new(vec![begin]));
        let (seen, plan, others) = (states.clone(), plan.to_vec(), change.clone());
        let mut steps = 0;
        let hook = move |_: &str| {
            for (_, state) in plan.iter().filter(|(at, _)| *at == steps) {
                let last = *seen.borrow().last().unwrap();
                others(last, *state);
                seen.borrow_mut().push(*state);
            }
            steps += 1;
        };
        LOOKS.set(true);
        let out = interleaved(hook, f);
        LOOKS.set(false);
        let states = states.take();
        change(*states.last().unwrap(), None);
        (out, states)
    }

    /// The refs around a new one are looked at directory by directory, and others can replace one of
    /// these by one with another spelling meanwhile. (If nothing is found, the writer takes its lock and
    /// looks again, and then nobody can.)
    #[test]
    fn a_new_ref_is_refused_for_what_was_there_at_some_moment() {
        const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
        let tmp = TempDir::new("around");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let there = ["a", "A", "a/b", "A/b", "a/B", "A/B", "a/b/c"].map(|name| Some((name, ID)));
        let states: Vec<State> = there.into_iter().chain([None]).collect();
        for name in ["a", "a/b", "a/b/c", "a/b/c/d"] {
            let look = |begin: State, plan: &[(usize, State)]| {
                let look = || match repo.obstacle(name).unwrap()? {
                    Obstacle::Name(why) | Obstacle::Nested(_, why) => Some(why),
                    Obstacle::Lock(path) => panic!("no lock is there: {path:?}"),
                };
                while_changing(&repo, begin, plan, false, look).0
            };
            let alone: Vec<_> = states.iter().map(|&state| look(state, &[])).collect();
            for (i, &begin) in states.iter().enumerate() {
                for (j, &end) in states.iter().enumerate() {
                    for step in 0..3 {
                        let found = look(begin, &[(step, end)]);
                        let right = found.is_none() || found == alone[i] || found == alone[j];
                        assert!(
                            right,
                            "{name} from {begin:?} to {end:?} at {step}: {found:?}"
                        );
                    }
                }
            }
        }
    }

    /// Others create, move and delete refs while somebody looks at them, and where the file system
    /// ignores case, a file opens under every spelling.
    #[test]
    fn a_look_at_a_ref_finds_what_it_held_at_some_moment() {
        const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
        const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
        let tmp = TempDir::new("look");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        // `refs` looks at several refs together.
        fs::write(repo.path().join("refs").join("zoo"), A).unwrap();
        let id = |content: &str| content.trim_end().parse::<CommitId>().unwrap();
        let held = |state: &State, name: &str| -> Option<CommitId> {
            let (_, content) = state.filter(|(spelled, _)| *spelled == name)?;
            Some(id(content))
        };
        let check = |names: &[&str], begin: State, plan: &[(usize, State)], coarse: bool| {
            for name in names {
                let look = || repo.get_ref(name);
                let (found, states) = while_changing(&repo, begin, plan, coarse, look);
                let held: Vec<_> = states.iter().map(|state| held(state, name)).collect();
                let right = found.as_ref().is_ok_and(|found| held.contains(found));
                assert!(right, "{name} from {begin:?} by {plan:?}: {found:?}");
            }
            let (found, states) = while_changing(&repo, begin, plan, coarse, || repo.refs());
            let mut found = found.unwrap();
            assert_eq!(found.pop(), Some(("zoo".into(), id(A))));
            for (name, id) in found {
                let right = states.iter().any(|state| held(state, &name) == Some(id));
                assert!(right, "refs from {begin:?} by {plan:?}: {name} {id}");
            }
        };
        // One change: of a ref, of a nested one or its directory, or of a lock file.
        let refs = |one, other| [None, Some((one, A)), Some((other, A)), Some((other, B))];
        for (states, names) in [
            (refs("main", "MAIN"), &["main", "MAIN"][..]),
            (refs("team/x", "Team/x"), &["team/x", "Team/x", "team/X"]),
            (refs("team/x", "team/X"), &["team/x", "team/X"]),
            (refs("team/x", "team"), &["team/x", "team"]),
            (
                [None, Some(("x.lock", "")), Some(("x.lock", "1\n")), None],
                &["x.LOCK"],
            ),
        ] {
            for begin in states.into_iter().skip(1) {
                for (at, end) in (0..6).flat_map(|at| states.map(|end| (at, end))) {
                    check(names, begin, &[(at, end)], false);
                }
            }
        }
        // Two changes, at one step or at two.
        let states = [None, Some(("main", A)), Some(("MAIN", B))];
        let steps = (0..4).flat_map(|i| (i..4).map(move |j| (i, j)));
        for (i, j) in steps {
            for (begin, one, two) in [(1, 0, 1), (1, 0, 2), (1, 2, 0), (1, 2, 1)] {
                let plan = [(i, states[one]), (j, states[two])];
                check(&["main", "MAIN"], states[begin], &plan, false);
                if one == 0 {
                    // Earlier versions leave the time to the clock of the file system, which stands
                    // still for milliseconds.
                    check(&["MAIN"], states[begin], &plan, true);
                }
            }
        }
        // Another file at every step: the look ends without an answer.
        let moves = |k| (k, Some(("main", [A, B][k % 2])));
        let plan: Vec<_> = (0..1000).map(moves).collect();
        let look = || repo.get_ref("main");
        match while_changing(&repo, states[1], &plan, false, look).0 {
            Err(Error::Io { message, .. }) => assert!(message.contains("faster"), "{message}"),
            other => panic!("{other:?}"),
        }
    }

    /// While one writer creates a ref, another one waits that would create one that excludes it: the
    /// same with another spelling, or one above or below it. The two have different lock files.
    #[test]
    fn a_ref_is_not_created_beside_one_that_is_being_created() {
        let tmp = TempDir::new("spellings");
        let id = Graph::directed().commit("root");
        for (i, (one, other)) in [
            ("main", "MAIN"),
            ("MAIN", "main"),
            ("team/x", "team/X"),
            ("Team/x", "team/x"),
            ("Team/x", "team/y"),
            ("a", "A/b"),
            ("A/b", "a"),
            ("a", "a/b"),
            ("a/b", "a"),
            ("a", "a/b/c"),
            ("a/b/c", "a"),
        ]
        .into_iter()
        .enumerate()
        {
            let path = tmp.0.join(i.to_string());
            let repo = Repository::init(&path).unwrap();
            let id = repo.store(&id).unwrap();
            let late = Repository::open(&path).unwrap();
            let late = late.with_lock_timeout(Duration::from_millis(30));
            let found = Rc::new(RefCell::new(Vec::new()));
            let results = found.clone();
            let hook = move |at: &str| {
                if at == "ref: locked" && results.borrow().is_empty() {
                    let result = late.update_ref(other, Some(id), None);
                    results.borrow_mut().push(result);
                }
            };
            interleaved(hook, || repo.update_ref(one, Some(id), None)).unwrap();
            let late = found.take().pop().unwrap();
            assert!(matches!(late, Err(Error::Locked(_))), "{other}: {late:?}");
            assert_eq!(repo.refs().unwrap(), [(one.to_string(), id)]);
            let late = repo.update_ref(other, Some(id), None);
            assert!(late.is_err(), "{one}, {other}");
        }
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
        LockFile::create(&path).unwrap().check().unwrap();
        fs::write(&path, "").unwrap();
        let lock = LockFile(path.clone(), fs::File::open(&path).unwrap());
        lock.check().unwrap_err();
    }

    /// Another writer that deletes the last ref in a directory removes it, although somebody is
    /// about to create a ref there.
    #[test]
    fn a_ref_is_created_whoever_removes_its_directories() {
        let tmp = TempDir::new("dirs");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let steps = Rc::new(Cell::new(0));
        let mut at = 0;
        while at <= steps.get() {
            // Yet another one may create them again.
            for again in [false, true] {
                let (dir, count) = (repo.path().join("refs").join("p"), steps.clone());
                count.set(0);
                let hook = move |step: &str| {
                    if step == "dirs" {
                        if count.get() == at && clear_dirs(&dir, "p").is_ok() && again {
                            fs::create_dir_all(dir.join("q")).unwrap();
                        }
                        count.set(count.get() + 1);
                    }
                };
                LOOKS.set(true);
                let made = interleaved(hook, || repo.update_ref("p/q/c", Some(id), None));
                LOOKS.set(false);
                assert!(made.is_ok(), "{at} {again}: {made:?}");
                assert_eq!(repo.refs().unwrap(), [("p/q/c".to_string(), id)]);
                repo.update_ref("p/q/c", None, Some(id)).unwrap();
            }
            at += 1;
        }
        // Before and after each of the two directories is created, and before the lock file is.
        assert_eq!(steps.get(), 5);
    }

    /// Whoever creates `P` removes the empty directory `p`, and begins again when it is back, as fast as
    /// somebody else can create it for `p/q`. One of them has to wait until the other is done.
    #[test]
    fn two_writers_do_not_keep_each_other_busy_with_directories() {
        let tmp = TempDir::new("rivals");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let (dir, mut busy) = (repo.path().join("refs").join("p"), true);
        let hook = move |step: &str| match step {
            "ref: pause" => busy = false,
            "dirs" if busy => {
                clear_dirs(&dir, "p").unwrap();
            }
            _ => {}
        };
        LOOKS.set(true);
        let made = interleaved(hook, || repo.update_ref("p/q", Some(id), None));
        LOOKS.set(false);
        made.unwrap();
        assert_eq!(repo.refs().unwrap(), [("p/q".to_string(), id)]);
    }

    /// Somebody who does not look for locks, as earlier versions do not, puts a directory in the
    /// place of a ref that is being created, or a ref in it, or a ref in the place of its directory.
    #[test]
    fn a_ref_is_created_or_refused_whatever_comes_into_its_way() {
        let tmp = TempDir::new("way");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let refs = repo.path().join("refs");
        for (name, other, is_ref) in [("a", "a/q", false), ("a", "a/q", true), ("a/b", "a", true)] {
            let (steps, mut at, mut refused) = (Rc::new(Cell::new(0)), 0, 0);
            while at <= steps.get() {
                let (count, path) = (steps.clone(), refs.join(other));
                count.set(0);
                let hook = move |_: &str| {
                    if count.get() == at {
                        // Not possible any more once the ref or its directory is there.
                        let dir = if is_ref { parent_dir(&path) } else { &path };
                        let _ = fs::create_dir_all(dir);
                        if is_ref {
                            let _ = fs::write(&path, format!("{id}\n"));
                        }
                    }
                    count.set(count.get() + 1);
                };
                LOOKS.set(true);
                let made = interleaved(hook, || repo.update_ref(name, Some(id), None));
                LOOKS.set(false);
                let there: Vec<String> = repo.refs().unwrap().into_iter().map(|r| r.0).collect();
                if let Err(e) = &made {
                    assert!(
                        is_ref && refusal(e).is_some(),
                        "{name}, {other}, {at}: {e:?}"
                    );
                    refused += 1;
                }
                let wanted = if made.is_ok() { name } else { other };
                assert_eq!(there, [wanted], "{name}, {other}, {at}");
                repo.update_ref(wanted, None, Some(id)).unwrap();
                at += 1;
            }
            assert!(
                at > 5 && (refused > 0) == is_ref,
                "{name}, {other}: {refused} of {at}"
            );
        }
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
            let lock = LockFile::acquire(tmp.0.join("main.lock"), Duration::from_secs(60));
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

    /// With this variable, the test below is the process that dies with the lock that it names.
    const LOCK_OF_THE_DEAD: &str = "CHRONOGRAPH_TEST_LOCK_OF_THE_DEAD";

    /// A process that is killed cannot remove its lock file. The next writer does, where the system tells
    /// that its holder has gone.
    #[test]
    fn the_lock_of_a_process_that_was_killed_is_taken_over() {
        if let Some(path) = std::env::var_os(LOCK_OF_THE_DEAD) {
            let lock = LockFile::acquire(path.into(), Duration::ZERO).unwrap();
            assert!(lock.is_some());
            std::process::abort();
        }
        let tmp = TempDir::new("killed");
        let (path, guard) = (tmp.0.join("main.lock"), tmp.0.join("main.lock.lock"));
        let die_with = |lock: &Path| {
            let name = "repo::tests::the_lock_of_a_process_that_was_killed_is_taken_over";
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(LOCK_OF_THE_DEAD, lock)
                .output()
                .unwrap();
            assert!(!child.status.success());
            assert_eq!(lock.exists(), !cfg!(windows), "{child:?}");
        };
        let known = cfg!(windows) || place().is_some();
        // The second time, the one before has died while it removed the lock of another one.
        for locks in [vec![&path], vec![&path, &guard]] {
            locks.iter().for_each(|lock| die_with(lock));
            let lock = LockFile::acquire(path.clone(), Duration::from_secs(60 * u64::from(known)));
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
            let second = LockFile::acquire(path.clone(), Duration::from_millis(50));
            matches!(second, Err(Error::Locked(_)))
        };
        let lock = LockFile::acquire(path.clone(), Duration::ZERO)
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
            let (path, faster) = (path.clone(), faster.clone());
            move |at: &str| {
                if at == "lock: dead" {
                    let lock = LockFile::acquire(path.clone(), Duration::ZERO).unwrap();
                    *faster.borrow_mut() = lock;
                }
            }
        };
        assert!(!interleaved(hook, || LockFile::remove_dead(&path)));
        faster.take().unwrap().check().unwrap();
        assert!(fs::read_dir(&tmp.0).unwrap().next().is_none());
    }

    /// What cannot be renewed is read, and only a missing right is no error then.
    #[cfg(unix)]
    #[test]
    fn a_commit_that_may_not_be_touched_is_checked() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("untouchable");
        let repo = Repository::init(&tmp.0).unwrap();
        let (root, _) = two_commits();
        repo.store(&root).unwrap();
        let path = repo.object_path(root.commit_id());
        let dir = path.parent().unwrap();
        let object = fs::read(&path).unwrap();
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(&path, 0o444);
        if OpenOptions::new().write(true).open(&path).is_ok() {
            return; // A superuser may do everything.
        }
        mode(dir, 0o555);
        let without_the_right = repo.store(&root);
        mode(&path, 0o644);
        fs::write(&path, &object[1..]).unwrap();
        mode(&path, 0o444);
        let damaged = repo.store(&root);
        mode(dir, 0o755);
        assert_eq!(without_the_right.unwrap(), root.commit_id());
        assert!(
            matches!(damaged, Err(Error::InvalidFormat(_))),
            "{damaged:?}"
        );
    }

    /// Object files never change, so some mark them read-only.
    #[test]
    fn a_commit_whose_file_is_read_only_costs_no_time() {
        let tmp = TempDir::new("read-only");
        let repo = Repository::init(&tmp.0).unwrap();
        let (root, child) = two_commits();
        repo.publish("main", &root, None).unwrap();
        let path = repo.object_path(root.commit_id());
        let old = SystemTime::now() - Duration::from_secs(7200);
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        let writable = fs::metadata(&path).unwrap().permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let begun = Instant::now();
        repo.store(&root).unwrap();
        repo.publish("main", &child, Some(root.commit_id()))
            .unwrap();
        let elapsed = begun.elapsed();
        fs::set_permissions(&path, writable).unwrap();
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        assert!(fs::metadata(&path).unwrap().modified().unwrap() > old);
    }

    /// The time of a ref file tells it from others where numbers do not.
    #[cfg(windows)]
    #[test]
    fn a_ref_file_has_the_precise_time_of_its_writing() {
        let tmp = TempDir::new("precise");
        let path = tmp.0.join("ref");
        for _ in 0..40 {
            let begun = SystemTime::now();
            write_atomic(&path, b"x", false, || Ok(()), || Ok(())).unwrap();
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            assert!(begun <= time && time <= SystemTime::now());
        }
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

    /// A replay that nobody gets takes back the names that it was the first to use, in the lineage that
    /// the handle loads. Whoever holds on to a refused version can still use it.
    #[test]
    fn a_failed_publish_takes_back_the_ids_of_its_first_commits() {
        let tmp = TempDir::new("refused");
        let service = Repository::init(tmp.0.join("r")).unwrap();
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edge("a", "b", 1).unwrap();
        let start = service.publish("main", &g.commit("start"), None).unwrap();
        g = start.branch();
        g.set_weight("a", "b", 2).unwrap();
        let base = Some(start.commit_id());
        service.publish("main", &g.commit("slower"), base).unwrap();
        // Through another handle, so in a lineage of its own.
        let made = |weight: Option<u64>| {
            let other = Repository::open(service.path()).unwrap();
            let mut g = other.load(start.commit_id()).unwrap().branch();
            g.add_node("new").unwrap();
            g.commit("new");
            match weight {
                Some(weight) => g.set_weight("a", "b", weight).unwrap(),
                None => g.add_node("last").unwrap(),
            }
            g.commit("last")
        };
        let tip = || service.checkout("main").unwrap();
        let known = |name: &str| tip().inner.lineage.symbols.lookup(name).is_some();

        let failed = service.publish("main", &made(Some(3)), base);
        assert!(
            matches!(failed, Err(Error::ReplayConflict { .. })),
            "{failed:?}"
        );
        assert!(!known("new"));

        let mut held = Vec::new();
        let refused = service.publish_checked("main", &made(None), base, Nodes::Explicit, |v| {
            held.push(v.clone());
            match v.parent_id() {
                Some(_) if v.weight("a", "b")? == 2 => Err(Error::InvalidArgument("no".into())),
                _ => Ok(()),
            }
        });
        assert!(
            matches!(refused, Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
        let refused = held.pop().unwrap();
        assert!(refused.inner.lineage.symbols.lookup("new").is_some());
        let names = ["a", "b", "last", "new"];
        let alone = refused.without_history();
        let before = refused.parent().unwrap();
        let mut g = refused.branch();
        drop((refused, held));
        assert!(names.iter().all(|n| alone.has_node(n)) && before.has_node("new"));
        drop((alone, before));
        g.add_node("later").unwrap();
        let later = g.commit("later");
        drop(g);
        assert!(names.iter().all(|n| later.has_node(n)));
        drop(later);
        assert!(!known("new") && !known("last") && !known("later"));

        // The same without a refusal stays.
        let published = service.publish("main", &made(None), base).unwrap();
        drop(published);
        assert!(known("new") && known("last"));
        assert_eq!(tip().node_count(), 4);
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

    type Page = Vec<(CommitId, Links)>;

    /// A source that lists histories and has no objects.
    struct Listing<F> {
        page: F,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl<F: Fn(&[CommitId], usize) -> Result<Page>> Listing<F> {
        fn new(page: F) -> Self {
            let asked = Default::default();
            Listing { page, asked }
        }

        /// What comes of copying the history of `id` to an empty repository, and how many pages
        /// were asked for.
        fn copy(&self, limit: usize, id: CommitId) -> (Error, usize) {
            let tmp = TempDir::new("listing");
            let repo = Repository::init(tmp.0.join("r")).unwrap();
            let error = transfer_at_most(limit, self, &repo, id).unwrap_err();
            (error, self.asked.swap(0, Ordering::Relaxed))
        }
    }

    impl<F> sealed::Sealed for Listing<F> {}

    impl<F: Fn(&[CommitId], usize) -> Result<Page>> Remote for Listing<F> {
        fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Page> {
            self.asked.fetch_add(1, Ordering::Relaxed);
            (self.page)(ids, limit)
        }

        fn remote_has(&self, _: &[CommitId]) -> Result<Vec<bool>> {
            unreachable!()
        }

        fn remote_read(&self, _: &[CommitId]) -> Result<Vec<Vec<u8>>> {
            Err(invalid("listed"))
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

    /// A made-up commit ID.
    fn commit(k: u64) -> CommitId {
        CommitId(sha256(&k.to_le_bytes()))
    }

    fn links(parent: Option<CommitId>, merged: Option<CommitId>) -> Links {
        Links { parent, merged }
    }

    /// With merges, too, a transfer takes about as many pages as there are commits for: a page
    /// follows both links, and the next one goes on wherever it ended.
    #[test]
    fn a_history_with_merges_is_listed_in_few_pages() {
        // Every third commit is a merge with the one before it, of a branch of two commits that
        // began at one of the last ten merges. In the second history the branch is the parent.
        let n = 30_000;
        let history = |c: u64, swapped: bool| match c % 3 {
            _ if c == 0 => links(None, None),
            0 if swapped => links(Some(commit(c - 1)), Some(commit(c - 3))),
            0 => links(Some(commit(c - 3)), Some(commit(c - 1))),
            1 => links(Some(commit(3 * (c / 3).saturating_sub(c * 7 % 10))), None),
            _ => links(Some(commit(c - 1)), None),
        };
        let numbers: HashMap<CommitId, u64> = (0..=n).map(|k| (commit(k), k)).collect();
        for swapped in [false, true] {
            let read = |c: CommitId| Ok(history(numbers[&c], swapped));
            let source = Listing::new(|ids: &[CommitId], limit| page_of(ids, limit, read));
            let (error, pages) = source.copy(MAX_TRANSFER, commit(n));
            assert_eq!(error, invalid("listed"));
            // A line of as many commits takes 9 pages for the first 8,176 and 6 for the rest.
            assert!((15..=17).contains(&pages), "{pages}");
        }
    }

    #[test]
    fn a_listing_that_goes_on_repeating_itself_is_given_up() {
        // Commits with even numbers are on a line, and every other one links to the first of them.
        // A page begins with what was asked for, and is filled with that line from its beginning.
        let next = |k: u64| links(Some(commit(k + 2)), (k % 2 == 1).then(|| commit(0)));
        let numbers: HashMap<CommitId, u64> = (0..12_000).map(|k| (commit(k), k)).collect();
        let source = Listing::new(|ids: &[CommitId], limit| {
            let asked = ids.iter().map(|c| numbers[c]);
            let line = (0..).step_by(2).filter(|&k| !ids.contains(&commit(k)));
            let page = asked.chain(line).take(limit);
            Ok(page.map(|k| (commit(k), next(k))).collect())
        });
        let (error, pages) = source.copy(10_000, commit(1));
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.contains("too often")),
            "{error:?}"
        );
        // Nine pages of up to 4096 commits, and then as many of 4096 as make 40,000 in all.
        assert_eq!(pages, 9 + 8);
    }

    /// Merges of merges of merges: the order is found without recursion.
    #[test]
    fn long_histories_are_ordered_on_a_small_stack() {
        let n = 200_000u64;
        let order = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || {
                let numbers: HashMap<CommitId, u64> = (0..=n).map(|k| (commit(k), k)).collect();
                let read = |c: CommitId| {
                    Ok(Some(match numbers[&c] {
                        0 => links(None, None),
                        k => links(Some(commit(0)), Some(commit(k - 1))),
                    }))
                };
                oldest_first(&[commit(n)], read, cyclic).unwrap()
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(order.into_iter().eq((0..=n).map(commit)));
    }

    /// The object of a commit without changes, and its ID.
    fn object(format: u16, kind: u8, links: &[CommitId], message: &str) -> (CommitId, Vec<u8>) {
        let mut bytes = OBJECT_MAGIC.to_vec();
        bytes.extend(format.to_le_bytes());
        bytes.push(kind);
        for link in links {
            bytes.extend(link.as_bytes());
        }
        put_bytes(&mut bytes, message.as_bytes());
        bytes.push(0);
        bytes.extend([0; 7]);
        (CommitId(sha256(&bytes)), bytes)
    }

    #[test]
    fn malformed_merges_are_rejected() {
        let tmp = TempDir::new("malformed");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let open = || Repository::open(repo.path()).unwrap();
        let root = Graph::directed().commit("root");
        let [a, b] = ["a", "b"].map(|m| repo.store(&root.branch().commit(m)).unwrap());
        // Without a mistake it is the merge that `merge` makes.
        let (id, bytes) = object(MERGE_FORMAT, KIND_MERGE, &[a, b], "merge");
        repo.receive_object(id, &bytes).unwrap();
        let versions = [a, b].map(|c| repo.load(c).unwrap());
        let merged = crate::merge(&versions[0], &versions[1], "merge").unwrap();
        assert_eq!(merged.commit_id(), id);
        assert_eq!(open().load(id).unwrap().commit_id(), id);
        let truncated = bytes[..60].to_vec();
        let cases = [
            (object(2, 0, &[], "x"), "kind 0 for format 2"),
            (object(2, 1, &[a], "x"), "kind 1 for format 2"),
            (object(1, 2, &[a, b], "x"), "kind 2 for format 1"),
            (object(1, 9, &[a, b], "x"), "kind 9 for format 1"),
            (
                object(3, 2, &[a, b], "x"),
                "unsupported commit object format 3",
            ),
            (
                (CommitId(sha256(&truncated)), truncated),
                "truncated ID of the merged version",
            ),
        ];
        for ((id, bytes), why) in cases {
            let refused = |r: Result<()>| match r {
                Err(Error::InvalidFormat(m)) => assert!(m.contains(why), "{m}"),
                other => panic!("{why}: {other:?}"),
            };
            refused(repo.receive_object(id, &bytes));
            assert!(!repo.contains(id));
            // Whoever finds it all the same, in full or by its header, says the same.
            let file = repo.object_path(id);
            create_dirs(parent_dir(&file)).unwrap();
            fs::write(&file, &bytes).unwrap();
            refused(open().load(id).map(drop));
            refused(repo.is_ancestor(a, id).map(drop));
            refused(repo.gc(&GcOptions::new().with_keep([id])).map(drop));
            fs::remove_file(&file).unwrap();
        }
        // Both links have to lead to stored commits.
        let missing = commit(0);
        for links in [[a, missing], [missing, b]] {
            let (id, bytes) = object(MERGE_FORMAT, KIND_MERGE, &links, "x");
            match repo.receive_object(id, &bytes) {
                Err(Error::CommitNotFound(c)) => assert_eq!(c, missing.to_string()),
                other => panic!("{other:?}"),
            }
            assert!(!repo.contains(id));
        }
    }

    /// No merge joins histories without a common ancestor, but an object can claim it.
    #[test]
    fn a_merge_of_unrelated_histories_does_not_load() {
        let tmp = TempDir::new("two-roots");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let root = Graph::directed().commit("root");
        let here = root.branch().commit("here");
        // Another lineage, and another history in the same one.
        let mut others = vec![Graph::directed().commit("other"), here.without_history()];
        for other in others.clone() {
            others.push(other.branch().commit("next"));
        }
        let here = repo.store(&here).unwrap();
        for other in &others {
            let other = repo.store(other).unwrap();
            for links in [[here, other], [other, here]] {
                let (id, bytes) = object(MERGE_FORMAT, KIND_MERGE, &links, "x");
                repo.receive_object(id, &bytes).unwrap();
                assert!(repo.is_ancestor(here, id).unwrap());
                assert!(repo.is_ancestor(other, id).unwrap());
                // Whatever the handle remembers.
                let handles = [&[][..], &[here], &[other], &[here, other]].map(|known| {
                    let handle = Repository::open(repo.path()).unwrap();
                    for &c in known {
                        handle.load(c).unwrap();
                    }
                    handle
                });
                for handle in handles.iter().chain([&repo]) {
                    match handle.load(id) {
                        Err(Error::InvalidFormat(m)) => {
                            assert!(m.contains(&id.to_string()) && m.contains("one root"), "{m}");
                        }
                        other => panic!("{other:?}"),
                    }
                }
            }
        }
    }

    /// Whenever this load reads an object, the handle forgets everything or remembers a part of the
    /// history again, as other threads can make it do. No object is read twice, so the load ends.
    #[test]
    fn a_load_ends_whatever_its_handle_remembers_meanwhile() {
        let tmp = TempDir::new("restless");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let mut main = Graph::directed().commit("root");
        let mut sides = Vec::new();
        for _ in 0..4 {
            sides.push(main.branch().commit("side"));
            let ours = main.branch().commit("main");
            main = crate::merge(&ours, sides.last().unwrap(), "merge").unwrap();
        }
        let id = repo.store(&main).unwrap();
        for side in sides {
            let handle = Arc::new(Repository::open(repo.path()).unwrap());
            let restless = handle.clone();
            let mut read = 0;
            let hook = move |at: &str| {
                assert_eq!(at, "load: read");
                read += 1;
                assert!(read <= 1 + 4 * 3, "an object is read twice");
                match read % 2 {
                    0 => restless.forget(),
                    _ => assert!(restless.remember(&side).is_some()),
                }
            };
            let loaded = interleaved(hook, || handle.load(id)).unwrap();
            assert_eq!(loaded.commit_id(), id);
        }
    }

    /// Every version of one line merges a version of another one that is as long, and older: it was
    /// loaded before.
    #[test]
    fn the_work_for_merges_follows_their_number() {
        use crate::graph::work::{LINKS_FOLLOWED, take};
        use crate::version::VERSIONS_SEARCHED;

        for n in [50, 200] {
            let mut line = vec![Graph::directed().commit("root")];
            for i in 0..n {
                line.push(line[i].branch().commit("next"));
            }
            let merge =
                |ours: Snapshot, theirs: &Snapshot| crate::merge(&ours, theirs, "").unwrap();
            let tip = line[1..].iter().fold(line[0].clone(), merge);

            let tmp = TempDir::new("merge-work");
            let repo = Repository::init(tmp.0.join("r")).unwrap();
            take(&VERSIONS_SEARCHED);
            let id = repo.store(&tip).unwrap();
            let searched = take(&VERSIONS_SEARCHED);
            assert!(searched <= 5 * n, "{searched} versions searched");

            let handle = Repository::open(repo.path()).unwrap();
            handle.load(line[n].commit_id()).unwrap();
            let work = || take(&LINKS_FOLLOWED) + take(&VERSIONS_SEARCHED);
            work();
            let loaded = handle.load(id).unwrap();
            let work = work();
            assert!(work <= 13 * n, "{work} steps for {n} merges");
            assert_eq!(loaded.commit_id(), id);
        }
    }

    #[test]
    fn a_listing_without_an_end_is_given_up() {
        let tmp = TempDir::new("endless");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        // Every page lists commits that were not listed before.
        let source = Listing::new(|ids: &[CommitId], limit| {
            let line = std::iter::successors(Some(ids[0]), |c| Some(CommitId(sha256(&c.0))));
            let line: Vec<CommitId> = line.take(limit + 1).collect();
            let page = line.windows(2).map(|w| (w[0], links(Some(w[1]), None)));
            Ok(page.collect())
        });
        let (error, pages) = source.copy(10_000, CommitId([7; 32]));
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.contains("10000 commits")),
            "{error:?}"
        );
        // Pages of 16, 32, ... 4096 commits: ten of them hold 12,272.
        assert_eq!(pages, 10);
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
