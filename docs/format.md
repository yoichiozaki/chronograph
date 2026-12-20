# Snapshot format, version 1

`Snapshot.to_bytes()` (Rust: `Snapshot::to_bytes`) encodes the **content** of one version: its
directedness, commit message, node IDs, edges and weights. It does not encode version IDs,
parents, history, indexes or the lineage. `Snapshot.from_bytes(data)` decodes such bytes into the
root snapshot of a **new** lineage that carries the stored commit message; `chronograph.save` /
`chronograph.load` do the same through files, and pickling a snapshot uses the same encoding.

The encoding is **canonical**: it depends only on the logical content, never on insertion order,
history or the process, so equal content always produces identical bytes (byte-for-byte equality
is content equality, and the bytes are suitable for hashing or deduplication).

## Layout

All fixed-width integers are little-endian. A *varint* is an unsigned LEB128 integer of at most
64 bits: 7 bits per byte, least significant group first, high bit set on every byte but the last.

| Field | Encoding | Constraints |
|---|---|---|
| magic | 8 bytes | ASCII `CHRGRAPH` |
| version | `u16` | `1` |
| flags | `u16` | bit 0 = directed; all other bits 0 |
| message | varint length `L`, then `L` bytes | valid UTF-8 (may be empty) |
| node count | varint `N` | `N < 2^32 − 1` |
| nodes | `N` × (varint length, bytes) | valid UTF-8, nonempty, strictly increasing in UTF-8 byte order (so no duplicates) |
| edge count | varint `M` | |
| edges | `M` × (varint `u`, varint `v`, varint `w`) | `u, v < N` are indexes into the node list; `(u, v)` strictly increasing; undirected edges have `u <= v`; `w` is the weight (`0..=2^64−1`) |
| checksum | `u32` | CRC-32 (IEEE 802.3: reflected, polynomial `0xEDB88320`, initial value and final XOR `0xFFFFFFFF`) of every preceding byte |

Self-loops are edges with `u == v`. Isolated nodes appear in the node list only. Varints must be
**minimal** (no redundant trailing zero groups), and the tenth byte of a varint may only be `0` or
`1`, so every value has exactly one encoding.

Size: 16 bytes of fixed framing (magic, version, flags, checksum), the message with its length,
two count varints, per node its UTF-8 bytes plus a 1–5 byte length prefix, and per edge 3–30 bytes
(typically 4–8: small indexes and weights take one or two bytes each).

### Example

An undirected graph with message `m`, nodes `a`, `b` and the edge `a–b` of weight 300:

```text
43 48 52 47 52 41 50 48   magic "CHRGRAPH"
01 00                     version 1
00 00                     flags: undirected
01 6d                     message: length 1, "m"
02                        2 nodes
01 61                     "a"
01 62                     "b"
01                        1 edge
00 01 ac 02               u = 0 ("a"), v = 1 ("b"), w = 300 (0xac 0x02)
e8 a9 ea 30               CRC-32 of the 24 bytes above (equals Python's zlib.crc32)
```

## Decoding rules

A decoder must reject (Rust `Error::InvalidFormat`, Python `SnapshotFormatError`):

- input shorter than 16 bytes, a different magic, an unknown version or unknown flag bits;
- a checksum mismatch (checked over the whole body before any other parsing);
- truncated or non-minimal varints, varints above 64 bits, lengths or counts that exceed the
  remaining input (each node needs at least two bytes and each edge at least three, so a declared
  count is checked against the remaining input **before** anything is allocated);
- invalid UTF-8, empty or unordered node IDs, out-of-range edge indexes, unordered or duplicate
  edges, undirected edges with `u > v`;
- trailing bytes after the edge list.

More than `2^32 − 2` nodes is reported as a capacity error (`CapacityExceeded` /
`LimitExceededError`). Decoding allocates memory proportional to the input size only, never to
declared counts, and never panics on malformed input; this is tested with every truncation and
every single-bit flip of sample encodings, crafted adversarial headers and 20,000 random inputs
(`crates/chronograph-core/tests/serialization.rs`).

The checksum detects accidental corruption, not tampering: it is not a cryptographic signature.
Authenticate data from untrusted sources separately (for example with an HMAC over the bytes).

## Content digest

`Snapshot.content_digest()` (Rust: `Snapshot::content_digest` / `content_digest_hex`) is the
SHA-256 of a second canonical encoding that covers the **graph content only**: unlike the
snapshot format it leaves out the commit message, so a version and a copy with a different
message have the same digest. All integers are little-endian `u64`; a *string* is its UTF-8 byte
length as `u64` followed by the bytes.

| Field | Encoding |
|---|---|
| domain tag | the 22 bytes `chronograph-content-v1` followed by one zero byte |
| kind | 1 byte: `1` directed, `0` undirected |
| nodes | `u64` count, then every node ID as a string, in UTF-8 byte order |
| edges | `u64` count, then per edge: `u` as a string, `v` as a string, the weight as `u64`; sorted by `(u, v)`, undirected edges with `u <= v` |

The result is shown as 64 lowercase hex digits. `tests/python/test_change_sets.py` recomputes it
with Python's `hashlib` from `nodes()` and `edges()`, and the Rust implementation is checked
against the FIPS 180-4 test vectors. Equal content always gives equal digests in every lineage,
process and release; a different encoding would get a new domain tag. Like the checksum, the
digest identifies content but authenticates nothing.

## Compatibility

- This version of Chronograph writes and reads format version 1
  (`chronograph.SNAPSHOT_FORMAT_VERSION`, Rust `SNAPSHOT_FORMAT_VERSION`).
- Future releases keep **reading** version 1. A future format change gets a new version number;
  readers reject versions they do not know instead of guessing.
- The encoding of a given content never changes within a format version, so stored bytes,
  hashes and deduplication keys stay valid across releases.
