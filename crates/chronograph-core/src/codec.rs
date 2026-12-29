//! Canonical binary serialization of one snapshot's content (format versions 1 and 2).
//!
//! The encoding depends only on the logical content (directedness, commit message, timestamp,
//! node IDs, edges, weights and attributes), never on insertion order or history, so equal
//! content always produces identical bytes. Layout (all integers little-endian or unsigned
//! LEB128 "varints"):
//!
//! ```text
//! magic      8 bytes   "CHRGRAPH"
//! version    u16       1 for a simple graph without attributes and timestamp, 2 otherwise
//! flags      u16       bit 0: directed; version 2 only: bit 1: timestamp, bit 2: attributes,
//!                      bit 3: multigraph (at least one of them set); every other bit must be 0
//! message    varint byte length, UTF-8 bytes
//! timestamp  (flag bit 1) zigzag varint
//! nodes      varint N, then N × (varint byte length, UTF-8 bytes), non-empty IDs in strictly
//!            increasing UTF-8 byte order
//! edges      varint M, then M × (varint u, varint v, varint weight) with node indices u, v < N,
//!            strictly increasing (u, v); undirected edges have u <= v
//! node attrs (flag bit 2) varint K ≥ 0, then K × (varint node index, attrs) with strictly
//!            increasing indices
//! edge attrs (flag bit 2) varint L ≥ 0, then L × (varint edge index, attrs) with strictly
//!            increasing indices into the edge list; K + L ≥ 1
//! checksum   u32       CRC-32 (IEEE 802.3) of every preceding byte
//!
//! attrs      varint A ≥ 1, then A × (key, value) with keys (varint byte length, UTF-8 bytes) in
//!            strictly increasing UTF-8 byte order
//! value      tag byte, then: 0 null | 1 false | 2 true | 3 int: zigzag varint | 4 float: 8 bytes
//!            IEEE 754 bits | 5 str: varint length, UTF-8 | 6 list: varint n, n values |
//!            7 map: varint n ≥ 0, n × (key, value), keys strictly increasing; nesting at most
//!            `MAX_VALUE_DEPTH` levels
//! ```
//!
//! Varints must be minimal (no redundant trailing groups) so that every content has exactly one
//! encoding. Decoding validates everything before allocating proportionally to declared
//! counts (each declared element must fit in the remaining input), rejects trailing bytes and
//! reports [`Error::InvalidFormat`]; it never panics on malformed input.

use std::hash::{DefaultHasher, Hasher};
use std::sync::Arc;

use crate::attrs::{Attrs, MAX_VALUE_DEPTH, Value};
use crate::bulk::{Content, Edge};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::version::Lineage;

const MAGIC: &[u8; 8] = b"CHRGRAPH";
/// Newest format version written by this build; it reads versions 1 and 2. Simple graphs without
/// attributes and timestamp are written as version 1, so older builds can still read them.
pub const FORMAT_VERSION: u16 = 2;
/// Format version of simple graphs without attributes and timestamp.
const FORMAT_PLAIN: u16 = 1;
const FLAG_DIRECTED: u16 = 1;
/// Version 2: a timestamp follows the message.
const FLAG_TIMESTAMP: u16 = 2;
/// Version 2: attribute sections follow the edges.
const FLAG_ATTRIBUTES: u16 = 4;
/// Version 2: the graph is a multigraph (its edges' attributes are parallel-edge records).
const FLAG_MULTIGRAPH: u16 = 8;
const HEADER: usize = 12;
const CHECKSUM: usize = 4;

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32 (IEEE 802.3, reflected, polynomial `0xEDB88320`).
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut c = u32::MAX;
    for part in data.chunks(1 << 16) {
        cancel::poll_by(part.len());
        for &b in part {
            c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    !c
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Zigzag encoding of a signed integer (0, -1, 1, -2, ... as 0, 1, 2, 3, ...).
pub(crate) fn zigzag(i: i64) -> u64 {
    ((i << 1) ^ (i >> 63)) as u64
}

pub(crate) fn unzigzag(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}

/// Canonical encoding of one value (see the module documentation).
pub(crate) fn put_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0),
        Value::Bool(false) => out.push(1),
        Value::Bool(true) => out.push(2),
        Value::Int(i) => {
            out.push(3);
            put_varint(out, zigzag(*i));
        }
        Value::Float(x) => {
            out.push(4);
            out.extend_from_slice(&x.to_bits().to_le_bytes());
        }
        Value::Str(s) => {
            out.push(5);
            put_bytes(out, s.as_bytes());
        }
        Value::List(items) => {
            out.push(6);
            put_varint(out, items.len() as u64);
            for item in items.iter() {
                put_value(out, item);
            }
        }
        Value::Map(map) => {
            out.push(7);
            put_attrs(out, map);
        }
    }
}

/// Canonical encoding of an attribute map: count, then keys in byte order with their values.
pub(crate) fn put_attrs(out: &mut Vec<u8>, attrs: &Attrs) {
    put_varint(out, attrs.len() as u64);
    for (key, value) in attrs {
        put_bytes(out, key.as_bytes());
        put_value(out, value);
    }
}

/// The two attribute sections of format version 2 (also hashed by the content digest): nodes
/// and edges with attributes, by their index in the sorted node and edge lists.
pub(crate) fn encode_attribute_sections(snapshot: &Snapshot, out: &mut Vec<u8>) {
    let ticker = Ticker::new();
    let nodes = snapshot.nodes_with_attrs();
    let with = nodes.iter().filter(|(_, a)| !a.is_empty()).count();
    put_varint(out, with as u64);
    for (i, (_, attrs)) in nodes.iter().enumerate() {
        ticker.tick();
        if !attrs.is_empty() {
            put_varint(out, i as u64);
            put_attrs(out, attrs);
        }
    }
    let edges = snapshot.edges_with_attrs();
    let with = edges.iter().filter(|e| !e.3.is_empty()).count();
    put_varint(out, with as u64);
    for (i, (.., attrs)) in edges.iter().enumerate() {
        ticker.tick();
        if !attrs.is_empty() {
            put_varint(out, i as u64);
            put_attrs(out, attrs);
        }
    }
}

pub(crate) fn invalid(msg: impl Into<String>) -> Error {
    Error::InvalidFormat(msg.into())
}

/// Encodes `snapshot`'s content. `O(n log n + m log n + bytes)`: each edge needs two
/// binary searches for endpoint indexes, even when there are no attributes.
pub(crate) fn encode(snapshot: &Snapshot) -> Vec<u8> {
    let ticker = Ticker::new();
    let nodes = snapshot.nodes();
    let edges = snapshot.edges();
    let attributed = snapshot.has_attributes();
    let timestamp = snapshot.timestamp();
    let mut out = Vec::with_capacity(HEADER + CHECKSUM + nodes.len() * 8 + edges.len() * 6);
    out.extend_from_slice(MAGIC);
    let multi = snapshot.is_multigraph();
    let version = if attributed || timestamp.is_some() || multi {
        FORMAT_VERSION
    } else {
        FORMAT_PLAIN
    };
    out.extend_from_slice(&version.to_le_bytes());
    let mut flags = if snapshot.is_directed() {
        FLAG_DIRECTED
    } else {
        0
    };
    if timestamp.is_some() {
        flags |= FLAG_TIMESTAMP;
    }
    if attributed {
        flags |= FLAG_ATTRIBUTES;
    }
    if multi {
        flags |= FLAG_MULTIGRAPH;
    }
    out.extend_from_slice(&flags.to_le_bytes());
    put_bytes(&mut out, snapshot.message().as_bytes());
    if let Some(t) = timestamp {
        put_varint(&mut out, zigzag(t));
    }
    put_varint(&mut out, nodes.len() as u64);
    for n in &nodes {
        ticker.tick();
        put_bytes(&mut out, n.as_bytes());
    }
    let index = |id: &Arc<str>| -> u64 {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::ENDPOINT_SEARCHES, 1);
        nodes
            .binary_search(id)
            .expect("edge endpoints are nodes of the snapshot") as u64
    };
    put_varint(&mut out, edges.len() as u64);
    for (u, v, w) in &edges {
        ticker.tick();
        put_varint(&mut out, index(u));
        put_varint(&mut out, index(v));
        put_varint(&mut out, *w);
    }
    if attributed {
        encode_attribute_sections(snapshot, &mut out);
    }
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    /// Attribute maps read lately, the last one of each hash (see [`Reader::shared_attrs`]).
    /// Empty for a reader that does not look for equal ones.
    recent: Vec<Option<RecentMap<'a>>>,
}

/// An attribute map with its level and encoding.
type RecentMap<'a> = (usize, &'a [u8], Arc<Attrs>);

/// The number of maps that a reader keeps in [`Reader::recent`].
const RECENT_MAPS: usize = 4096;

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Reader {
            data,
            pos: 0,
            recent: Vec::new(),
        }
    }

    /// The next `n` bytes as they are.
    pub(crate) fn raw(&mut self, n: usize, what: &str) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(invalid(format!("truncated {what}")));
        }
        let start = self.pos;
        self.pos += n;
        Ok(&self.data[start..self.pos])
    }
    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn varint(&mut self, what: &str) -> Result<u64> {
        let mut x = 0u64;
        for i in 0..10 {
            let Some(&b) = self.data.get(self.pos) else {
                return Err(invalid(format!("truncated {what}")));
            };
            self.pos += 1;
            let bits = u64::from(b & 0x7F);
            if i == 9 && b > 1 {
                return Err(invalid(format!("{what} does not fit in 64 bits")));
            }
            x |= bits << (7 * i);
            if b & 0x80 == 0 {
                if b == 0 && i > 0 {
                    return Err(invalid(format!("{what} is not minimally encoded")));
                }
                return Ok(x);
            }
        }
        Err(invalid(format!("{what} is longer than 10 bytes")))
    }

    pub(crate) fn count(&mut self, what: &str, min_size: usize) -> Result<usize> {
        let n = self.varint(what)?;
        if n > (self.remaining() / min_size) as u64 {
            return Err(invalid(format!(
                "{what} {n} exceeds what the remaining input can hold"
            )));
        }
        Ok(n as usize)
    }

    pub(crate) fn bytes(&mut self, what: &str) -> Result<&'a [u8]> {
        let len = self.varint(what)?;
        if len > self.remaining() as u64 {
            return Err(invalid(format!("{what} longer than the remaining input")));
        }
        let start = self.pos;
        self.pos += len as usize;
        Ok(&self.data[start..self.pos])
    }

    pub(crate) fn text(&mut self, what: &str) -> Result<&'a str> {
        let bytes = self.bytes(what)?;
        std::str::from_utf8(bytes).map_err(|_| invalid(format!("{what} is not valid UTF-8")))
    }

    pub(crate) fn byte(&mut self, what: &str) -> Result<u8> {
        let Some(&b) = self.data.get(self.pos) else {
            return Err(invalid(format!("truncated {what}")));
        };
        self.pos += 1;
        Ok(b)
    }

    /// [`Reader::attrs`] for an element (`depth` 0) or a value of its map (1). Equal maps become one
    /// where they do not lie too far apart: most edges of an RDF graph have the map of a single
    /// predicate, and every parallel edge without attributes the same record. Equal maps have equal
    /// encodings, so none has to be built to find that out.
    fn shared_attrs(&mut self, depth: usize) -> Result<Arc<Attrs>> {
        let start = self.pos;
        let mut ahead = Reader::new(self.data);
        ahead.pos = start;
        // What cannot be skipped cannot be read, which reports the reason.
        if self.recent.is_empty() || ahead.skip_attrs(depth).is_err() {
            return Ok(Arc::new(self.attrs(depth, depth == 0)?));
        }
        let encoding = &self.data[start..ahead.pos];
        let mut hasher = DefaultHasher::new();
        hasher.write(encoding);
        let slot = hasher.finish() as usize % self.recent.len();
        if let Some((level, bytes, map)) = &self.recent[slot]
            && (*level, *bytes) == (depth, encoding)
        {
            self.pos = ahead.pos;
            return Ok(map.clone());
        }
        let map = Arc::new(self.attrs(depth, depth == 0)?);
        self.recent[slot] = Some((depth, encoding, map.clone()));
        Ok(map)
    }

    /// Moves past an attribute map that nests in `depth` others.
    fn skip_attrs(&mut self, depth: usize) -> Result<()> {
        for _ in 0..self.count("attribute count", 2)? {
            self.bytes("attribute key")?;
            self.skip_value(depth)?;
        }
        Ok(())
    }

    fn skip_value(&mut self, depth: usize) -> Result<()> {
        match self.byte("attribute value")? {
            0..=2 => {}
            3 => drop(self.varint("integer attribute")?),
            4 => drop(self.raw(8, "float attribute")?),
            5 => drop(self.bytes("string attribute")?),
            6 if depth < MAX_VALUE_DEPTH => {
                for _ in 0..self.count("list length", 1)? {
                    self.skip_value(depth + 1)?;
                }
            }
            7 if depth < MAX_VALUE_DEPTH => self.skip_attrs(depth + 1)?,
            _ => return Err(invalid("an attribute value that cannot be read")),
        }
        Ok(())
    }

    /// An attribute map; `nonempty` for the maps of nodes and edges (empty maps are not stored).
    fn attrs(&mut self, depth: usize, nonempty: bool) -> Result<Attrs> {
        // An entry needs at least two bytes: a key length and a value tag.
        let n = self.count("attribute count", 2)?;
        if nonempty && n == 0 {
            return Err(invalid("a node or edge lists an empty attribute map"));
        }
        let mut map = Attrs::new();
        let mut previous: Option<&str> = None;
        for _ in 0..n {
            let key = self.text("attribute key")?;
            if previous.is_some_and(|p| p.as_bytes() >= key.as_bytes()) {
                return Err(invalid(
                    "attribute keys are not in strictly increasing order",
                ));
            }
            previous = Some(key);
            let value = self.value(depth)?;
            if nonempty && value.is_null() {
                return Err(invalid("a node or edge attribute is null"));
            }
            map.insert(Arc::from(key), value);
        }
        Ok(map)
    }

    pub(crate) fn value(&mut self, depth: usize) -> Result<Value> {
        Ok(match self.byte("attribute value")? {
            0 => Value::Null,
            1 => Value::Bool(false),
            2 => Value::Bool(true),
            3 => Value::Int(unzigzag(self.varint("integer attribute")?)),
            4 => {
                if self.remaining() < 8 {
                    return Err(invalid("truncated float attribute"));
                }
                let mut bits = [0u8; 8];
                bits.copy_from_slice(&self.data[self.pos..self.pos + 8]);
                self.pos += 8;
                Value::Float(f64::from_bits(u64::from_le_bytes(bits)))
            }
            5 => Value::Str(Arc::from(self.text("string attribute")?)),
            6 | 7 if depth >= MAX_VALUE_DEPTH => {
                return Err(invalid(format!(
                    "attribute values nest deeper than {MAX_VALUE_DEPTH} levels"
                )));
            }
            6 => {
                let n = self.count("list length", 1)?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.value(depth + 1)?);
                }
                Value::List(items.into())
            }
            7 if depth == 0 => Value::Map(self.shared_attrs(1)?),
            7 => Value::Map(Arc::new(self.attrs(depth + 1, false)?)),
            tag => return Err(invalid(format!("unknown attribute value tag {tag}"))),
        })
    }

    /// One attribute section: `(index, attributes)` with strictly increasing indices `< limit`.
    fn section(&mut self, what: &str, limit: usize) -> Result<Vec<(usize, Arc<Attrs>)>> {
        let ticker = Ticker::new();
        // An entry needs at least four bytes: index, count, key length and value tag.
        let k = self.count(what, 4)?;
        self.recent = vec![None; k.min(RECENT_MAPS)];
        let mut out: Vec<(usize, Arc<Attrs>)> = Vec::with_capacity(k);
        for _ in 0..k {
            ticker.tick();
            let i = self.varint(what)?;
            if i >= limit as u64 {
                return Err(invalid(format!("{what} refers to an index out of range")));
            }
            let i = i as usize;
            if out.last().is_some_and(|(p, _)| *p >= i) {
                return Err(invalid(format!(
                    "{what} indices are not strictly increasing"
                )));
            }
            out.push((i, self.shared_attrs(0)?));
        }
        Ok(out)
    }
}

/// Decoded content: a workspace holding it, the stored message and the stored timestamp.
pub(crate) type Decoded = (Graph, String, Option<i64>);

/// Decodes and validates `data`, producing a new graph workspace, the stored message and the
/// stored timestamp.
pub(crate) fn decode(data: &[u8]) -> Result<Decoded> {
    let ticker = Ticker::new();
    if data.len() < HEADER + CHECKSUM {
        return Err(invalid("input shorter than the fixed header"));
    }
    if &data[..8] != MAGIC {
        return Err(invalid("not a chronograph snapshot (bad magic)"));
    }
    let version = u16::from_le_bytes([data[8], data[9]]);
    if version != FORMAT_PLAIN && version != FORMAT_VERSION {
        return Err(invalid(format!(
            "unsupported format version {version} (this build reads versions {FORMAT_PLAIN} \
             and {FORMAT_VERSION})"
        )));
    }
    let flags = u16::from_le_bytes([data[10], data[11]]);
    let known = if version == FORMAT_PLAIN {
        FLAG_DIRECTED
    } else {
        FLAG_DIRECTED | FLAG_TIMESTAMP | FLAG_ATTRIBUTES | FLAG_MULTIGRAPH
    };
    if flags & !known != 0 {
        return Err(invalid(format!(
            "unknown flags {flags:#06x} for format version {version}"
        )));
    }
    if version == FORMAT_VERSION
        && flags & (FLAG_TIMESTAMP | FLAG_ATTRIBUTES | FLAG_MULTIGRAPH) == 0
    {
        return Err(invalid(format!(
            "a simple graph without attributes or a timestamp must use format version {FORMAT_PLAIN}"
        )));
    }
    let (body, tail) = data.split_at(data.len() - CHECKSUM);
    let stored = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    if crc32(body) != stored {
        return Err(invalid("checksum mismatch (corrupted or truncated input)"));
    }
    let mut r = Reader::new(body);
    r.pos = HEADER;
    let message = r.text("commit message")?.to_owned();
    let timestamp = if flags & FLAG_TIMESTAMP != 0 {
        Some(unzigzag(r.varint("timestamp")?))
    } else {
        None
    };
    // A node needs at least two bytes (length and one byte of ID), an edge at least three.
    let n = r.count("node count", 2)?;
    if !crate::graph::live_nodes_fit(0, n) {
        return Err(Error::CapacityExceeded);
    }
    let mut nodes: Vec<Arc<str>> = Vec::with_capacity(n);
    for _ in 0..n {
        ticker.tick();
        let id = r.text("node ID")?;
        if id.is_empty() {
            return Err(invalid("node IDs must be non-empty"));
        }
        if nodes
            .last()
            .is_some_and(|prev| prev.as_bytes() >= id.as_bytes())
        {
            return Err(invalid("node IDs are not in strictly increasing order"));
        }
        nodes.push(id.into());
    }
    let directed = flags & FLAG_DIRECTED != 0;
    let m = r.count("edge count", 3)?;
    let mut edges: Vec<Edge> = Vec::with_capacity(m);
    let mut previous: Option<(u64, u64)> = None;
    for _ in 0..m {
        ticker.tick();
        let u = r.varint("edge tail")?;
        let v = r.varint("edge head")?;
        let w = r.varint("edge weight")?;
        if u >= n as u64 || v >= n as u64 {
            return Err(invalid("edge refers to a node index out of range"));
        }
        if !directed && u > v {
            return Err(invalid("undirected edges must list the smaller node first"));
        }
        if previous.is_some_and(|p| p >= (u, v)) {
            return Err(invalid("edges are not in strictly increasing order"));
        }
        previous = Some((u, v));
        edges.push(Edge {
            u: u as u32,
            v: v as u32,
            weight: w,
            attrs: None,
        });
    }
    let (node_attrs, edge_attrs) = if flags & FLAG_ATTRIBUTES != 0 {
        let node_attrs = r.section("node attribute section", n)?;
        let edge_attrs = r.section("edge attribute section", m)?;
        if node_attrs.is_empty() && edge_attrs.is_empty() {
            return Err(invalid(
                "the attribute flag is set but no node or edge has attributes",
            ));
        }
        (node_attrs, edge_attrs)
    } else {
        (Vec::new(), Vec::new())
    };
    if r.remaining() != 0 {
        return Err(invalid(format!(
            "{} unexpected bytes after the last section",
            r.remaining()
        )));
    }
    for (i, attrs) in edge_attrs {
        edges[i].attrs = Some(attrs);
    }
    let content = Content {
        nodes,
        node_attrs: node_attrs.into_iter().map(|(i, a)| (i as u32, a)).collect(),
        edges,
        positions: None,
    };
    let multi = flags & FLAG_MULTIGRAPH != 0;
    if multi {
        crate::multi::check_projection(&content)?;
    }
    let mut g = Graph::with_lineage(Lineage::with_kind(directed, multi));
    g.fill(content)?;
    Ok((g, message, timestamp))
}

impl Snapshot {
    /// Canonical binary encoding of this version's content (format version
    /// [`crate::SNAPSHOT_FORMAT_VERSION`], specified in the repository's `docs/format.md`): equal
    /// content always yields identical bytes, regardless of history or insertion order. The
    /// commit message is stored; version IDs, lineage and history are not.
    ///
    /// ```
    /// use chronograph_core::{Graph, Snapshot};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// g.add_edge("a", "b", 7)?;
    /// let snap = g.commit("v1");
    /// let copy = Snapshot::from_bytes(&snap.to_bytes())?;
    /// assert_eq!((copy.weight("a", "b")?, copy.message()), (7, "v1"));
    /// assert!(!copy.same_lineage(&snap), "a loaded snapshot starts a new lineage");
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        encode(self)
    }

    /// Decodes bytes written by [`Snapshot::to_bytes`] into the root snapshot of a **new**
    /// lineage with the stored commit message. Malformed, corrupted, truncated or unsupported
    /// input fails with [`Error::InvalidFormat`].
    pub fn from_bytes(data: &[u8]) -> Result<Snapshot> {
        let (mut g, message, timestamp) = decode(data)?;
        Ok(match timestamp {
            // A root has no parent whose time it could precede.
            Some(t) => g.commit_at(&message, t)?,
            None => g.commit(&message),
        })
    }
}
