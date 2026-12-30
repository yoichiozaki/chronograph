use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use super::files::retrying;
use crate::attrs::Value;
use crate::cancel::poll;
use crate::codec::{Reader, invalid, put_bytes, put_value, put_varint, unzigzag, zigzag};
use crate::diff::{GraphDiff, commit_diff};
use crate::error::{Error, Result, too_early};
use crate::graph::{Graph, Merging, Snapshot};
use crate::merge::{RULES, make_merge};
use crate::sha256::{Sha256, hex};
use crate::version::{VersionMeta, contained_until};

pub(super) const OBJECT_MAGIC: &[u8; 8] = b"CHRCOMIT";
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

/// Content-addressed ID of a commit together with its whole history: the SHA-256 of its
/// canonical object (see the module documentation). Displayed as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId(pub(super) [u8; 32]);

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

pub(super) fn known_id(meta: &VersionMeta) -> CommitId {
    let id = meta.commit_id.get();
    CommitId(**id.expect("a commit is identified after those it links to"))
}

/// The links of commit `meta`, which must lead to identified commits.
pub(super) fn known_links(meta: &VersionMeta) -> Links {
    Links {
        parent: meta.parent.as_deref().map(known_id),
        merged: meta.merged.as_deref().map(known_id),
    }
}

/// The canonical object of commit `meta` of `snapshot`'s lineage; the commits it links to must be
/// identified.
pub(super) fn encode_object(snapshot: &Snapshot, meta: &Arc<VersionMeta>) -> Vec<u8> {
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

pub(super) struct Object {
    pub(super) links: Links,
    pub(super) message: String,
    pub(super) timestamp: Option<i64>,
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

pub(super) fn decode_object(data: &[u8]) -> Result<Object> {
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
pub(super) fn remake(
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
                    Error::TimeOrder {
                        timestamp, parent, ..
                    } => too_early(timestamp, parent),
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

/// The first bytes of an object: enough for [`links_in`].
pub(super) fn read_header(path: &Path) -> io::Result<Vec<u8>> {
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

/// How many bytes at the start of an object are enough for [`links_in`], whatever its kind.
pub(super) const LONGEST_HEADER: usize = HEADER_BYTES + ID_BYTES;

/// The links of commit `id`, whose object begins with `header`.
pub(super) fn links_in(id: CommitId, header: &[u8]) -> Result<Links> {
    decode_links(&mut Reader::new(header)).map_err(|e| match e {
        Error::InvalidFormat(why) => invalid(format!("commit object {id} cannot be read: {why}")),
        other => other,
    })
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

/// [`verify_object`], and for a root also its content, which has a format and checksums of its own.
pub(super) fn check_object(id: CommitId, bytes: &[u8]) -> Result<Links> {
    let links = verify_object(id, bytes)?;
    if links.parent.is_none() {
        remake(id, decode_object(bytes)?, None, None, None)?;
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::super::{
        GcOptions, Repository,
        files::{create_dirs, parent_dir},
        tests::{TempDir, commit},
    };
    use super::*;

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
            Err(Error::TimeOrder {
                version: None,
                timestamp: 1,
                parent: 3
            })
        ));
    }
}
