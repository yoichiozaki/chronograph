//! Canonical binary serialization of one snapshot's content (format version 1).
//!
//! The encoding depends only on the logical content (directedness, commit message, node IDs,
//! edges and weights), never on insertion order or history, so equal content always produces
//! identical bytes. Layout (all integers little-endian or unsigned LEB128 "varints"):
//!
//! ```text
//! magic      8 bytes   "CHRGRAPH"
//! version    u16       1
//! flags      u16       bit 0: directed; every other bit must be 0
//! message    varint byte length, UTF-8 bytes
//! nodes      varint N, then N × (varint byte length, UTF-8 bytes), non-empty IDs in strictly
//!            increasing UTF-8 byte order
//! edges      varint M, then M × (varint u, varint v, varint weight) with node indices u, v < N,
//!            strictly increasing (u, v); undirected edges have u <= v
//! checksum   u32       CRC-32 (IEEE 802.3) of every preceding byte
//! ```
//!
//! Varints must be minimal (no redundant trailing groups) so that every content has exactly one
//! encoding. Decoding validates everything before allocating proportionally to declared
//! counts (each declared element must fit in the remaining input), rejects trailing bytes and
//! reports [`Error::InvalidFormat`]; it never panics on malformed input.

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};

const MAGIC: &[u8; 8] = b"CHRGRAPH";
/// Format version written by this build (and the only one it reads).
pub const FORMAT_VERSION: u16 = 1;
const FLAG_DIRECTED: u16 = 1;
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
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn put_varint(out: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::InvalidFormat(msg.into())
}

/// Encodes `snapshot`'s content. `O(n log n + m)`.
pub(crate) fn encode(snapshot: &Snapshot) -> Vec<u8> {
    let nodes = snapshot.nodes();
    let edges = snapshot.edges();
    let mut out = Vec::with_capacity(HEADER + CHECKSUM + nodes.len() * 8 + edges.len() * 6);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    let flags = if snapshot.is_directed() {
        FLAG_DIRECTED
    } else {
        0
    };
    out.extend_from_slice(&flags.to_le_bytes());
    put_bytes(&mut out, snapshot.message().as_bytes());
    put_varint(&mut out, nodes.len() as u64);
    for n in &nodes {
        put_bytes(&mut out, n.as_bytes());
    }
    let index = |id: &Arc<str>| -> u64 {
        nodes
            .binary_search(id)
            .expect("edge endpoints are nodes of the snapshot") as u64
    };
    put_varint(&mut out, edges.len() as u64);
    for (u, v, w) in &edges {
        put_varint(&mut out, index(u));
        put_varint(&mut out, index(v));
        put_varint(&mut out, *w);
    }
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn varint(&mut self, what: &str) -> Result<u64> {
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

    fn count(&mut self, what: &str, min_size: usize) -> Result<usize> {
        let n = self.varint(what)?;
        if n > (self.remaining() / min_size) as u64 {
            return Err(invalid(format!(
                "{what} {n} exceeds what the remaining input can hold"
            )));
        }
        Ok(n as usize)
    }

    fn bytes(&mut self, what: &str) -> Result<&'a [u8]> {
        let len = self.varint(what)?;
        if len > self.remaining() as u64 {
            return Err(invalid(format!("{what} longer than the remaining input")));
        }
        let start = self.pos;
        self.pos += len as usize;
        Ok(&self.data[start..self.pos])
    }

    fn text(&mut self, what: &str) -> Result<&'a str> {
        let bytes = self.bytes(what)?;
        std::str::from_utf8(bytes).map_err(|_| invalid(format!("{what} is not valid UTF-8")))
    }
}

/// Decodes and validates `data`, producing a new graph workspace and the stored message.
pub(crate) fn decode(data: &[u8]) -> Result<(Graph, String)> {
    if data.len() < HEADER + CHECKSUM {
        return Err(invalid("input shorter than the fixed header"));
    }
    if &data[..8] != MAGIC {
        return Err(invalid("not a chronograph snapshot (bad magic)"));
    }
    let version = u16::from_le_bytes([data[8], data[9]]);
    if version != FORMAT_VERSION {
        return Err(invalid(format!(
            "unsupported format version {version} (this build reads version {FORMAT_VERSION})"
        )));
    }
    let flags = u16::from_le_bytes([data[10], data[11]]);
    if flags & !FLAG_DIRECTED != 0 {
        return Err(invalid(format!("unknown flags {flags:#06x}")));
    }
    let (body, tail) = data.split_at(data.len() - CHECKSUM);
    let stored = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    if crc32(body) != stored {
        return Err(invalid("checksum mismatch (corrupted or truncated input)"));
    }
    let mut r = Reader {
        data: body,
        pos: HEADER,
    };
    let message = r.text("commit message")?.to_owned();
    // A node needs at least two bytes (length and one byte of ID), an edge at least three.
    let n = r.count("node count", 2)?;
    if n >= u32::MAX as usize {
        return Err(Error::CapacityExceeded);
    }
    let mut nodes: Vec<&str> = Vec::with_capacity(n);
    for _ in 0..n {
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
        nodes.push(id);
    }
    let directed = flags & FLAG_DIRECTED != 0;
    let m = r.count("edge count", 3)?;
    let mut edges: Vec<(&str, &str, u64)> = Vec::with_capacity(m);
    let mut previous: Option<(u64, u64)> = None;
    for _ in 0..m {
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
        edges.push((nodes[u as usize], nodes[v as usize], w));
    }
    if r.remaining() != 0 {
        return Err(invalid(format!(
            "{} unexpected bytes after the edge list",
            r.remaining()
        )));
    }
    let mut g = Graph::new(directed);
    g.add_nodes(nodes)?;
    g.add_edges(edges)?;
    Ok((g, message))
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
        let (mut g, message) = decode(data)?;
        Ok(g.commit(&message))
    }
}
