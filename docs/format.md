# Snapshot format, versions 1 and 2

`Snapshot.to_bytes()` (Rust: `Snapshot::to_bytes`) encodes the **content** of one version: its
directedness, commit message and timestamp, node IDs, edges, weights and attributes. It does not
encode version IDs, parents, history, indexes or the lineage. `Snapshot.from_bytes(data)` decodes
such bytes into the root snapshot of a **new** lineage that carries the stored commit message and
timestamp; `chronograph.save` / `chronograph.load` do the same through files, and pickling a
snapshot uses the same encoding.

The encoding is **canonical**: it depends only on what it encodes — directedness, graph kind,
commit message, timestamp, nodes, edges, weights and attributes — never on insertion order,
history or the process, so equal content always produces identical bytes, and byte-for-byte
equality is equality of all of these. Two versions with the same graph but different messages or
timestamps therefore encode differently; to compare or deduplicate graphs by their nodes, edges,
weights and attributes alone, use the [content digest](#content-digest).

A **simple** graph without attributes and without a commit timestamp is written as **version 1**,
exactly as Chronograph 0.1–0.3 wrote it. Everything else is written as **version 2**, which adds
the timestamp, two attribute sections and the multigraph flag: content with at least one node or
edge attribute, a version with a commit timestamp, and every multigraph, even one without edges or
attributes. Every release from 0.4 reads both versions.

## Layout

All fixed-width integers are little-endian. A *varint* is an unsigned LEB128 integer of at most
64 bits: 7 bits per byte, least significant group first, high bit set on every byte but the last.

| Field | Encoding | Constraints |
|---|---|---|
| magic | 8 bytes | ASCII `CHRGRAPH` |
| version | `u16` | `1` for a simple graph without attributes and timestamp, `2` otherwise (attributes, a timestamp or a multigraph) |
| flags | `u16` | bit 0 = directed; version 2 only: bit 1 = timestamp present, bit 2 = attributes present, bit 3 = multigraph (at least one of bits 1–3); all other bits 0 |
| message | varint length `L`, then `L` bytes | valid UTF-8 (may be empty) |
| timestamp (flag bit 1) | zigzag-encoded varint | the commit timestamp, any `i64` |
| node count | varint `N` | `N < 2^32 − 1` |
| nodes | `N` × (varint length, bytes) | valid UTF-8, nonempty, strictly increasing in UTF-8 byte order (so no duplicates) |
| edge count | varint `M` | |
| edges | `M` × (varint `u`, varint `v`, varint `w`) | `u, v < N` are indexes into the node list; `(u, v)` strictly increasing; undirected edges have `u <= v`; `w` is the weight (`0..=2^64−1`) |
| node attributes (flag bit 2) | varint `K`, then `K` × (varint node index, *attributes*) | node indexes `< N`, strictly increasing |
| edge attributes (flag bit 2) | varint `E`, then `E` × (varint edge index, *attributes*) | indexes into the edge list (`< M`), strictly increasing; `K + E ≥ 1` |
| checksum | `u32` | CRC-32 (IEEE 802.3: reflected, polynomial `0xEDB88320`, initial value and final XOR `0xFFFFFFFF`) of every preceding byte |

Self-loops are edges with `u == v`. Isolated nodes appear in the node list only. Varints must be
**minimal** (no redundant trailing zero groups), and the tenth byte of a varint may only be `0` or
`1`, so every value has exactly one encoding.

*Attributes* is a varint count `A ≥ 1` followed by `A` × (*key*, *value*): a key is a varint
length and UTF-8 bytes, keys strictly increasing in UTF-8 byte order. Nodes and edges without
attributes are simply not listed. A *value* is one tag byte followed by its payload:

| Tag | Value | Payload |
|---|---|---|
| `0` | null | none (only inside lists and maps) |
| `1` / `2` | false / true | none |
| `3` | integer (`i64`) | zigzag-encoded varint: `n ≥ 0` as `2n`, `n < 0` as `−2n − 1` |
| `4` | float (`f64`) | 8 bytes: the IEEE 754 bit pattern, little-endian (NaN payloads and `−0.0` are kept) |
| `5` | string | varint length, UTF-8 bytes |
| `6` | list | varint count, then that many values |
| `7` | map | varint count (may be 0), then (key, value) pairs with strictly increasing keys |

Values nest at most 32 levels (a scalar has depth 0, a list of scalars depth 1).

Size: 16 bytes of fixed framing (magic, version, flags, checksum), the message with its length,
the timestamp (1–10 bytes) if any, two count varints (four with attributes), per node its UTF-8
bytes plus their length as a varint (1 byte below 128 bytes; lengths are not limited to 32 bits),
per edge 3–20 bytes (the two node indexes take 1–5 bytes each, since `N < 2^32 − 1`, and the
weight 1–10; typically 4–8: small indexes and weights take one or two bytes each), and the
attributes of each attributed node or edge.

### Example

An undirected graph with message `m`, nodes `a`, `b` and the edge `a–b` of weight 300 (version 1):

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

A directed graph with message `m`, the edge `a → b` of weight 3, node `a` with the attribute
`n = -2` and the edge with `f = 1.5` (version 2):

```text
43 48 52 47 52 41 50 48   magic "CHRGRAPH"
02 00                     version 2
05 00                     flags: directed (bit 0), attributes (bit 2)
01 6d                     message: length 1, "m"
02 01 61 01 62            2 nodes: "a", "b"
01 00 01 03               1 edge: u = 0, v = 1, w = 3
01                        1 node with attributes
00 01 01 6e 03 03         node 0 ("a"): 1 attribute, key "n", int tag 3, zigzag 3 = -2
01                        1 edge with attributes
00 01 01 66 04            edge 0: 1 attribute, key "f", float tag 4
00 00 00 00 00 00 f8 3f   1.5 as IEEE 754 bits, little-endian
31 ff 91 7a               CRC-32 of the 44 bytes above
```

The first example committed with `timestamp=1_700_000_000_000` (version 2, no attributes):

```text
43 48 52 47 52 41 50 48   magic "CHRGRAPH"
02 00                     version 2
02 00                     flags: undirected, timestamp (bit 1)
01 6d                     message: length 1, "m"
80 a0 ab fe f9 62         timestamp: zigzag 3,400,000,000,000 = 1,700,000,000,000
02 01 61 01 62            2 nodes: "a", "b"
01 00 01 ac 02            1 edge: u = 0, v = 1, w = 300
ad f8 ed 44               CRC-32 of the 30 bytes above
```

## Decoding rules

A decoder must reject (Rust `Error::InvalidFormat`, Python `SnapshotFormatError`), checking the
fixed header first, then the checksum, then the body in order:

- input shorter than 16 bytes, a different magic, an unknown version or unknown flag bits (bits 1
  to 3 are unknown in version 1), and a version-2 encoding with no timestamp, no attributes and no
  multigraph flag (that content must be written as version 1);
- a checksum mismatch (checked over the whole body before any of it is parsed);
- truncated or non-minimal varints, varints above 64 bits, lengths or counts that exceed the
  remaining input (each node needs at least two bytes and each edge at least three, so a declared
  count is checked against the remaining input **before** anything is allocated);
- invalid UTF-8, empty or unordered node IDs, out-of-range edge indexes, unordered or duplicate
  edges, undirected edges with `u > v`;
- with the attribute flag: out-of-range or non-increasing node and edge indexes, empty attribute
  lists, unordered or duplicate keys, unknown value tags, a null attribute value outside a list or
  map, values nested more than 32 levels, and no attributed node or edge at all;
- with the multigraph flag: an edge without attributes, an edge attribute that is not a parallel
  edge record (a map with exactly the keys `attrs`, a map of attributes none of which is null, and
  `weight`, an integer from 0 to `2^63 − 1` or the decimal string of a larger `u64`), or an edge
  whose weight is not the smallest weight of its records;
- trailing bytes after the last section.

More than `2^32 − 2` nodes is reported as a capacity error (`CapacityExceeded` /
`LimitExceededError`). Edits fail with the same error before a version exceeds that count, so
every snapshot can be read back by the build that wrote it. Decoding allocates memory
proportional to the input size only, never to
declared counts, and never panics on malformed input; this is tested with every truncation and
every single-bit flip of sample encodings of both versions, crafted adversarial headers and
20,000 random inputs (`crates/chronograph-core/tests/serialization.rs`,
`crates/chronograph-core/tests/attributes.rs` and `crates/chronograph-core/tests/time_travel.rs`).

The checksum detects accidental corruption, not tampering: it is not a cryptographic signature.
Authenticate data from untrusted sources separately (for example with an HMAC over the bytes).

## Repositories

A `Repository` (see [semantics](semantics.md#repositories)) is a directory:

```text
CHRONOGRAPH-REPOSITORY      the text "chronograph repository, format 1" and a newline, or
                            "chronograph repository, format 2" once there have been packs
objects/ab/cdef…            one commit object per file, named by its commit ID in hex
                            (the first two digits name the subdirectory)
objects/ab/cdef….trash      the same object while a garbage collection decides whether to
                            delete it
packs/<32 hex digits>.pack  many commit objects in one file (see "Packs"); there is no such
                            directory before the first pack
packs/….pack.trash          the same pack while a garbage collection decides whether to delete it
refs/<name>                 a ref: its commit ID in hex and a newline (nested names are
                            subdirectories, for example refs/feature/x; a directory is
                            removed with the last ref nested in it, so a writer may have to
                            create it again, and an empty one left behind is not a ref;
                            writers create no file or directory whose name differs from an
                            existing one only in case, and readers compare names exactly)
refs/<name>.lock            exists only while a writer updates the ref
gc.lock                     exists only while a garbage collection, a repair or somebody who
                            packs commits or joins packs is at work
<lock file>.lock            exists only while somebody removes the lock file of a dead process
```

`refs` and `objects` are made when the repository is created. A writer that does not find them, or the
marker, does not make them again: the repository has gone.

Every file is written to a temporary file in the same directory (a name starting with `.` and
ending with `.tmp`, never a valid object or ref name, made of the process ID, a random number and
a counter; a writer that finds a name taken tries another and never touches a file it did not
create), synced and renamed into place; on POSIX the directory is then synced, as is the parent
of every directory created and the directory of a deleted ref. Object files and packs never change
once written; a writer that finds an object already present keeps it.

A **lock file** is created exclusively, and the lock is held as long as the file exists, whatever is in it.
On Linux, where hard links work, the writer creates that name by linking a temporary file in which it
has already written who holds the lock. A process killed before that leaves only a temporary file for `gc`.
Its content only tells the next one whether the holder can still be alive: the process ID in decimal
and a newline and, where the system tells enough (Linux), a second line with the start of the process in
clock ticks since the boot, the host name, the boot ID, the PID namespace and the time namespace, separated
by spaces. Somebody who finds the same machine, boot and namespaces there, and no process with this ID
and start, may remove the file. For that it holds the lock file `<lock file>.lock` and reads the
content again, so that it cannot remove the lock of somebody who was faster. If anything is missing or
different, the lock stays. Earlier versions wrote the process ID alone, and only look whether the file
is there, so they can use a repository together with this one. On Windows the holder keeps the file open
so that the system deletes it when the process ends. Directly before a holder changes what the lock
protects, it makes sure that the file is still its own.

Where the file system ignores case, the file of a ref opens under every spelling of its name. A
reader therefore reads the file, asks how its name is spelled, and reads it again. The answer counts
only if this is still the same file; otherwise the reader starts again, because others may have
deleted the ref in between and created one with another spelling. On POSIX, device and inode number
tell files apart, and the reader keeps the first file open, so that no other one gets its number.
Elsewhere the content and the time of the last change do, and for that a writer sets the time of a
new ref file from the precise clock of the system.

Two refs **exclude** each other if one is a directory of the other (`a` and `a/b`), or if their names
differ only in case, in full or up to a directory (`a` and `A`, `a` and `A/b`, `a/b` and `A/c`). They
have different lock files, except that names which differ only in case share one where the file system
ignores case. So that no two such refs are created at the same moment, a writer that creates one
keeps to these rules:

- Before it creates a directory, which could be in the place of a ref that somebody else is creating,
  and twice more while it holds its lock, it looks for refs that exclude its own and for their lock
  files. If there is a ref, the name is refused. If there is only a lock file, somebody may be about
  to create such a ref: the writer gives up its own lock and starts again after a short pause of
  random length, until its lock timeout has passed.
- If a directory is in the place of its ref after all, or a ref in the place of its directory, or if
  its directory is gone, others were faster, and the writer starts again.
- A directory in its way that holds no file is removed. One that holds neither a ref nor a lock file,
  but the temporary file of an interrupted writer, stays in its way until a garbage collection has
  deleted that file.

Moving and deleting a ref needs its own lock only.

A **garbage collection** (`Repository.gc`) deletes objects while others read and write, and needs
no lock from them. Holding `gc.lock`, it renames the objects that no ref reaches from `cdef…` to
`cdef….trash`, syncs their directories, and waits until the temporary files that exist by then are
gone; those that do not change for the lock timeout it deletes. Then it reads the refs and the
objects again, stores what they need after all again, under its own name or in a new pack, and deletes the
`.trash` files. Everybody else follows these rules:

- An object is stored while a file exists under either name, or a pack that holds it. A reader looks
  for `cdef…`, then in the packs, then for `cdef….trash` and in the packs that are `.trash`, and then
  once more for `cdef…` and in the packs. An older list of the packs will do for a first look, but not to say that
  the object is nowhere, and not to rely on a copy in the trash without comparing its bytes with the ID.
- A writer first creates its temporary file, then makes sure that the commits its object, pack or ref
  links to exist outside of the trash (one that is only in a `.trash` file it stores again, after
  those that it links to itself), and then renames the temporary file. If that is gone, the writer
  starts again.
- Only who holds `gc.lock` creates or deletes `.trash` files, and deletes packs.

So at every moment, and after a crash at any point, the whole history of every object that is outside
of the trash is there, and a collection that was interrupted is finished by the next one. The time a
file was last modified tells the age of an object: storing or uploading an object again, or moving a
ref away from it, sets that time to now. For an object in a pack it is the time that the pack records.
To set that to now, a writer stores the object once more in a file of its own. The latest time of all
copies counts, but whoever writes a pack writes now for a time that is still to come: a commit that was stored
while a clock was ahead would stay young until then.

### Packs

A **pack** holds many objects in one file, so that a long history needs neither a file nor a sync for
each commit. The objects keep their bytes and their IDs. A repository that never had a pack is what it
was before there were packs. Before the first one gets its name, the marker is replaced durably by the
text of format 2, which versions that do not know packs refuse. It does not go back. A reader takes both
texts; a repository with the marker of format 1 can hold packs all the same if something has put the old
marker back.

Integers are little-endian and have a fixed width.

| Part | Encoding |
|---|---|
| magic | 8 bytes, ASCII `CHRPACK` and a zero byte |
| version | `u16`: `1` |
| records | for each object the commit ID (32 bytes), the time it was stored (`u64`, nanoseconds since 1970-01-01 UTC), its length (`u64`), and then its bytes as they would be in a file of its own |
| index | for each object, sorted by commit ID: the commit ID (32 bytes), where its bytes begin in the file (`u64`), their length (`u64`) and the time it was stored (`u64`) |
| end | where the index begins (`u64`), the number of objects (`u64`), the SHA-256 (32 bytes) of the magic, the version, the index and these two numbers, and 8 bytes, ASCII `CHRPKEND` |

- Every object is after those of the same pack that it links to, so one pass through the file reads a
  history in the order in which it is made. What an object links to in no pack or in another one is
  stored, too.
- A pack holds an object once. Several packs, or a pack and a file, can hold the same object.
- The name of a pack is new and random. It says nothing about the content, and no other pack gets it
  later, so a reader can keep what it knows of a pack for as long as the file has its name.
- The checksum does not cover the records: the ID of each object does. What is in front of an object
  repeats the index, so that the objects can be found without it. If the end or the index is missing or
  damaged, a reader goes through the records instead: one counts if the magic of a commit object follows
  it and its length leads to the next record, to the index or to the end of the file, or if the object
  has its ID. After a damaged place it looks for the next record that has its ID. A pack with an intact
  checksum and another version is not read at all.
- A pack is never changed in place, not even to mend it. A new one is written, and then the old one is
  deleted.

An example with two commits, stored at 1,700,000,000 seconds after 1970: the root with message `one` and node `a`,
and `two`, which adds node `b`. All numbers are those of the table.

```text
43 48 52 50 41 43 4b 00   magic "CHRPACK" and a zero byte
01 00                     version 1
                          first record, from byte 10:
55 16 5b 9a 12 f2 4b a9 34 f3 e3 ad 17 1a 58 64    the ID of the root
80 66 3a 73 53 d3 d3 ee cc 82 bf 69 56 ae e4 27
00 00 2a 36 fe 9c 97 17   stored at 1,700,000,000,000,000,000 nanoseconds
29 00 00 00 00 00 00 00   41 bytes, from byte 58:
43 48 52 43 4f 4d 49 54 01 00 00 03 6f 6e 65 00    a commit object ("CHRCOMIT", see below)
18 43 48 52 47 52 41 50 48 01 00 01 00 03 6f 6e
65 01 01 61 00 6c c0 dd e0
                          second record, from byte 99:
e9 2b a2 12 bf c8 5e 1f bc 01 e0 e1 4d f4 93 7b    the ID of the second commit
81 09 35 df b3 73 51 04 77 55 9d ff d4 44 be 56
00 00 2a 36 fe 9c 97 17   the same time
39 00 00 00 00 00 00 00   57 bytes, from byte 147:
43 48 52 43 4f 4d 49 54 01 00 01 55 16 5b 9a 12    a commit object with the ID of its parent
f2 4b a9 34 f3 e3 ad 17 1a 58 64 80 66 3a 73 53
d3 d3 ee cc 82 bf 69 56 ae e4 27 03 74 77 6f 00
01 01 62 00 00 00 00 00 00
                          index, from byte 204, sorted by ID:
55 16 5b 9a 12 f2 4b a9 34 f3 e3 ad 17 1a 58 64    the ID of the root
80 66 3a 73 53 d3 d3 ee cc 82 bf 69 56 ae e4 27
3a 00 00 00 00 00 00 00   its bytes begin at 58
29 00 00 00 00 00 00 00   41 bytes
00 00 2a 36 fe 9c 97 17   the time
e9 2b a2 12 bf c8 5e 1f bc 01 e0 e1 4d f4 93 7b    the ID of the second commit
81 09 35 df b3 73 51 04 77 55 9d ff d4 44 be 56
93 00 00 00 00 00 00 00   its bytes begin at 147
39 00 00 00 00 00 00 00   57 bytes
00 00 2a 36 fe 9c 97 17   the time
                          end, from byte 316:
cc 00 00 00 00 00 00 00   the index begins at 204
02 00 00 00 00 00 00 00   2 objects
69 fc d9 b9 ef ef 47 94 fa 7b 77 95 f2 ae 25 ec    SHA-256 of bytes 0 to 9 and 204 to 331
f6 ea a8 71 95 82 54 10 0a 80 aa ce d7 c8 09 e9
43 48 52 50 4b 45 4e 44   "CHRPKEND"
```

**Packing** (`Repository.pack`) holds `gc.lock`. It writes the objects that have files of their own and
are old enough into a new pack, together with those of the packs that it joins, syncs it and its
directory, and only then deletes the files: it renames each to `cdef….trash`, looks whether its time is
still the one in the pack (if not, it stores the object in a file again), and deletes it. Then it deletes
the packs that it has joined. A file or a pack that cannot be deleted stays, and the next run tries it again. It
joins the largest pack that holds at most as many objects as all smaller ones and
the files together, and those smaller ones, so every pack that stays holds more than all smaller ones
together, and their number is logarithmic in the number of commits. A pack without an intact index is left
alone until it is mended.

A writer that stores many objects at once writes a pack instead of files, without a lock. What the
objects link to must be earlier in the pack, or stored.

A garbage collection writes a pack anew, without the garbage, if a quarter of its bytes or more is
garbage, or if there is any and the minimum age is zero. The new pack is durable before the old one becomes
`….pack.trash`, and it keeps the times of the objects. In other packs the garbage stays, with its history.

### Commit objects

A **commit object** encodes one commit. Varints and zigzag encoding are as in the snapshot format;
a *string* is a varint byte length followed by UTF-8 bytes. A change commit links to its parent, a
merge commit (made by `merge`) to its parent and to the version that it merged. The **history** of a
commit is everything that these links lead to: the commit itself, the history of its parent and, for
a merge, the history of the merged version.

| Field | Encoding |
|---|---|
| magic | 8 bytes, ASCII `CHRCOMIT` |
| format | `u16` little-endian: `1` for root and change commits, `2` for merge commits |
| kind | 1 byte: `0` root commit, `1` change commit, `2` merge commit |
| parent (change and merge commits) | the parent's 32-byte commit ID |
| merged (merge commits) | the 32-byte commit ID of the version that was merged |
| message | string |
| timestamp | 1 byte `0` (none), or `1` followed by the zigzag-encoded timestamp |
| root payload (root commits) | varint length, then the [snapshot encoding](#layout) of the root version (`to_bytes`) |
| change payload (change and merge commits) | the commit's net changes relative to its parent in seven sections, each a varint count followed by its entries in diff order (sorted as by `diff`): added nodes (string), removed nodes (string), added edges and removed edges (`u`, `v` as strings, then the weight as a varint), weight changes (`u`, `v`, old weight, new weight), node-attribute changes (node, key, old, new) and edge-attribute changes (`u`, `v`, key, old, new); an old or new attribute value is `0` (not set) or `1` followed by the value as in the snapshot format |

The **commit ID** is the SHA-256 of the object. Because an object contains the IDs of the commits it
links to, the ID covers the whole history, and because the changes are net and sorted, it does
not depend on the order of the edits inside a commit. `Repository.load` rejects
(`SnapshotFormatError`) an object it reads whose SHA-256 is not its file name, any violation of
the encoding above (unknown magic, format, kind or presence byte, a kind that does not belong to
the format, truncation, trailing bytes, invalid UTF-8 or values), a root whose content does not
reproduce its message, timestamp and ID, a change or merge that does not apply to its parent, has a
timestamp earlier than its parent's time or does not reproduce its ID, and a history that has more
than one root. It reads only the
objects of commits its handle does not remember already (see
[semantics](semantics.md#repositories)); a fresh handle reads the whole history. A ref file that
does not hold a commit ID is reported the same way.

### Replication protocol

`Repository.serve` (Rust: `RepositoryServer`) speaks HTTP/1.1 to `RemoteRepository` clients, with one
request after the other on a [connection that stays open](#connections-that-stay-open). Requests and the server's
answers carry a `Content-Length`; transfer encodings of requests are refused (`501`). A server can have several tokens, one for each
user. Requests look the same then: the token is all that a client sends, and the server knows whose it is. Commit
IDs are 64 lowercase hex digits; *ID lists* are IDs one per line.

| Request | Body | Response |
|---|---|---|
| `GET /refs` | | `200`: one `name id` line per ref, sorted by name |
| `GET /refs/<name>` | | `200`: the commit ID and a newline; `404` `RefNotFound` |
| `POST /refs/<name>` | a commit ID | fast-forwards the ref to the stored commit, whose history must hold the ref's, under its lock: `200` with the ID; `404` `CommitNotFound`; `409` `NotFastForward` or `NestedRef`; `422` `PushRejected` |
| `GET /chain/<id>/<limit>` | | `200`: up to `limit` commits (`1 ≤ limit ≤ 4096`) of the history of `id`, each on a line with the commits that it links to: `id`, `id parent` or `id parent merged`. `id` comes first, then those that it links to, then those that these link to, and so on, every commit once. There are fewer than `limit` only where the history ends |
| `POST /chain/<limit>` | an ID list (at most `limit`) | `200`: the same for the histories of several commits together, which come first |
| `POST /objects/has` | an ID list (at most 4096) | `200`: `1` (stored) or `0` for each ID, in order, then a newline |
| `POST /objects/batch` | an ID list (at most 4096) | `200`: the objects in order, each an 8-byte little-endian length and the object; once the objects sent total 64 MiB or more the rest is left out (at least one object is sent, and the last one sent can take the total past 64 MiB) |
| `POST /objects` | objects, each a 32-byte binary commit ID, an 8-byte little-endian length and the object | `201` once every object is stored, in order |
| `HEAD /objects/<id>` | | `200` if stored, else `404` |
| `GET /objects/<id>` | | `200`: the object |
| `PUT /objects/<id>` | an object | `201` once stored |
| `GET /healthz`, `HEAD /healthz` | | needs no token. `200` and `ok` if the server takes the request and can read its repository; `503` if it cannot, has no free connection or is shutting down |

Every request of a client says which format of commit objects is the newest that it reads:
`Chronograph-Object-Format: 2`. A client that does not say so (one of version 0.4) does not know
merges. It gets the answer to `GET /chain` that it expects: `id` and up to `limit - 1` of its
ancestors from parent to parent, one per line, then `next <id>` (the parent of the last one) unless
the root was listed. In a history without merges that is everything, and the object of a merge it
refuses as an unknown format. A server of version 0.4 always answers so, and clients that know
merges understand it.

A received object must hash to its ID, decode as a commit object, and have the commits that it links
to stored already (or earlier in the same batch): `400` `InvalidFormat` or `404` `CommitNotFound`
otherwise, and the object is not stored. Error replies are `text/plain`: the error kind on the
first line and its fields on the following ones, which clients turn back into the same errors:

| Status | First line | Cause |
|---|---|---|
| `400` | `BadRequest` | malformed HTTP: request line, header line or `Content-Length`, request line or headers over the limits below, a body shorter than declared, a `/chain` path without a limit or with a limit outside `1..=4096` |
| `400` | `InvalidArgument` | an invalid ref name or commit ID in the path, a ref update body that is not a commit ID, an entry of an ID list that is not one, more IDs for a page of a history than it can list |
| `400` | `InvalidFormat` | an object that does not hash to its ID or does not decode, a malformed object batch, a non-UTF-8 ref update body, a corrupted ref on the server, object headers on the server that lead round in circles |
| `401` | `Unauthorized` | missing or wrong `Authorization: Bearer <token>` (with `WWW-Authenticate: Bearer`) |
| `403` | `Forbidden` | `POST /refs/<name>`, `POST /objects` or `PUT /objects/<id>` with the token that allows reading only |
| `404` | `CommitNotFound`, `RefNotFound` | the commit ID, or the ref name, on the next line |
| `404` | `NotFound` | an unknown path |
| `405` | `MethodNotAllowed` | a method the path does not take (with `Allow`) |
| `409` | `NotFastForward` | name, current and new commit on the next lines |
| `409` | `RefConflict` | name, expected and actual commit on the next lines (`-` for none) |
| `409` | `NestedRef` | on the next line which refs keep the ref from being created: one that it would be nested below, or some that are nested below it (`a` and `a/b`); or which file of an interrupted writer does |
| `413` | `TooLarge` | a declared body larger than the path accepts |
| `422` | `PushRejected` | the check of the server refused the move: the reason on the next lines (at most 32 KiB), the name of the ref on the last one |
| `500` | `Io` | a failure of the server's file system, or of its check (details stay in the server) |
| `501` | `NotImplemented` | a transfer encoding |
| `503` | `Busy` | too many connections, or a server that is shutting down |
| `503` | `Locked` | on the next line the lock file that another writer held past the server's lock timeout, by its name in the repository (`refs/a.lock`): that of the ref, or for a new ref also that of one that excludes it |
| `503` | `Unavailable` | `/healthz` only: the repository cannot be read (the cause stays in the server) |

A client that does not know a kind reports it as an ordinary error with its text, without another attempt.
So `PushRejected` is a `RepositoryError` with the reason for clients older than it.

Every request is idempotent (objects are content-addressed, and a fast-forward to the commit a
ref already holds changes nothing), so clients send a request again after `503` `Busy` or a
connection that breaks before the response is complete, up to five attempts with pauses of 50,
100, 200 and 400 ms. A connection that had been idle and ends before the first byte of an answer is no
attempt: the server may have closed it just then. The request goes at once over a new one.

A transfer (`push`, `fetch`, `pull`, `clone_from`) lists the source's history with `/chain` pages of
16, 32, 64, ... commits, doubling up to 4096, and checks each page with `/objects/has`. It does not
go past a commit that the destination stores, because the history of that one is there, too, and
ends when every line of descent has reached such a commit or the root. Each page begins where the
ones before it ended. That is one commit (`GET /chain`) as long as there are no merges, and can be
several afterwards (`POST /chain`). A client rejects a page that begins otherwise than asked for,
names a commit twice or one that nothing on the page links to, or is not full although commits
follow. It rejects a history that leads round in circles, one of more than 2²⁴ missing commits, and
pages that go on repeating what others have shown. The missing commits are then copied, each after
those that it links to, in batches of at most 4096: each batch is read from the source by the rule
of `/objects/batch` (the objects stop once they total 64 MiB or more) and written to the
destination. A client writes with `POST /objects` requests of at most 4096 objects, adding an object
while the body so far plus the object's bytes stays within 64 MiB (each object also takes 40 bytes
of framing: its ID and its length); an object larger than that is sent alone, up to the 4 GiB body
limit. One side of a transfer is local, so a fetch sends one `/chain` request per page and one
`/objects/batch` request per batch, and a push one `/objects/has` request per page and at least one
`POST /objects` request per batch. The number of requests therefore grows with the history copied:
finding `n` missing commits takes 9 pages for the first 8,176 commits listed and one more page per
further 4,096, and copying them takes at least `⌈n / 4096⌉` batches, more when a batch reaches 64
MiB first (a million missing commits take 252 pages and at least 245 batches). After merges the
pages can overlap, so there may be more of them.

Within 30 seconds of connecting, or of the first byte of a further request, the server reads the request line and
the header lines. Each of
them may hold at most 8 KiB (8,192 bytes, counting a carriage return but not the line feed that
ends the line); the header lines together, each counted with 2 bytes for its line break and
including the empty line that ends them, at most 16 KiB (16,384 bytes); the request line is not
part of that total. Longer lines or headers get `400` `BadRequest`. The server then checks the
token, the path and the declared body size (1 KiB for ref updates, 4096 IDs for lists, 4 GiB
for uploads), and answers `100 Continue` to `Expect: 100-continue` before it reads a body.
Clients send `Expect: 100-continue` with uploads of 1 MiB or more and send the body after
`100 Continue`, or after one second without an answer.

**What a client sends.** `User-Agent: chronograph/VERSION`, because some services in front of a site refuse
requests without one, and `Accept-Encoding: identity`.

**What a client accepts.** Response lines of up to 8 KiB and response headers of up to 16 KiB, counted like
those of a request; at
most four interim (`1xx`) responses before the final one, and no `101`. The body ends as RFC 9112
says: by one `Content-Length` (several that differ are an error), by the `chunked` transfer coding,
which a proxy may use, or with the connection; both of the first two together, any other transfer
coding and one in an HTTP/1.0 response are errors. Replies that hold commit IDs or presence flags
may have at most 1 MiB, the list of refs 256 MiB and object batches 4 GiB; of an error at most
64 KiB are read. A longer reply is an error, never cut off. An answer with a `Content-Encoding` other than
`identity` is an error that names it. So is a redirection (`301`, `302`, `303`, `307` or `308`), with its `Location`: a
client does not follow it, because it would send the token somewhere else.

**Peers that stall.** A server grants a client 60 seconds of waiting time for a body, and as much
again to take the reply; a client grants its timeout to a server for each direction. The time
covers all reads or writes together, and every KiB moved earns one second of it back, so whoever
moves `n` KiB is given up after the waiting time and `n` seconds at the latest, also if it sends a
byte now and then.

#### Connections that stay open

The server answers further requests on a connection if the client speaks HTTP/1.1 and has not said `Connection:
close`, and if it has read the request completely. Every answer says `Connection: keep-alive`, or `close` if it is
the last one. A connection that waits for its next request is idle. It is closed after 15 seconds, and at once when
the server stops. If all 64 places are taken, the one that has been idle for longest is closed for a new client.
If none is idle, it is the one that has sent nothing for longest since it came, if that is more than a second.

A client keeps a connection after an answer that it has read to its end, and uses it for the next request
within 10 seconds. It keeps up to four, for requests at the same time, and uses the newest one first. It does not
keep one if the answer says `close`, comes from HTTP/1.0 or has no length, if something is left unread or unsent, or
if the request was stopped. Servers and clients of version 0.4 say `Connection: close`, and so each request has a
connection of its own with them.

## Content digest

`Snapshot.content_digest()` (Rust: `Snapshot::content_digest` / `content_digest_hex`) is the
SHA-256 of a second canonical encoding that covers the **graph content only**: unlike the
snapshot format it leaves out the commit message and timestamp, so a version and a copy with a
different message or time have the same digest. All integers are little-endian `u64`; a *string*
is its UTF-8 byte length as `u64` followed by the bytes.

| Field | Encoding |
|---|---|
| domain tag | the 22 bytes `chronograph-content-v1` followed by one zero byte |
| kind | 1 byte: `1` directed, `0` undirected |
| nodes | `u64` count, then every node ID as a string, in UTF-8 byte order |
| edges | `u64` count, then per edge: `u` as a string, `v` as a string, the weight as `u64`; sorted by `(u, v)`, undirected edges with `u <= v` |
| attributes (only if any) | the 10 bytes `attributes` followed by one zero byte, then the node-attribute and edge-attribute sections exactly as in format version 2 |
| multigraph (only for one) | the 10 bytes `multigraph` followed by one zero byte |

The result is shown as 64 lowercase hex digits. A simple graph without attributes has the digest
it had in every earlier release. `tests/python/test_change_sets.py` recomputes it with Python's
`hashlib` from `nodes()` and `edges()`, and the Rust implementation is checked against the
FIPS 180-4 test vectors. Equal content always gives equal digests in every lineage, process and
release; a different encoding would get a new domain tag. Like the checksum, the digest
identifies content but authenticates nothing.

## Compatibility

- This version of Chronograph writes format version 1 for simple graphs without attributes and
  timestamp and version 2 otherwise, and reads both (`chronograph.SNAPSHOT_FORMAT_VERSION`, Rust
  `SNAPSHOT_FORMAT_VERSION`, is the newest version, 2).
- Releases before 0.4 read only version 1, so they can read snapshots of simple graphs without
  attributes and timestamp written by 0.4 and reject the others (attributes, a timestamp or a
  multigraph) as an unknown version.
- Future releases keep **reading** versions 1 and 2. A future format change gets a new version
  number; readers reject versions they do not know instead of guessing.
- The encoding of a given content never changes within a format version, so stored bytes,
  hashes and deduplication keys stay valid across releases.
- **Repositories.** The marker, and the objects and IDs of root and change commits, are those of
  version 0.4. Merge commits have objects of format 2 since 0.5. Version 0.4 stored a merge as a
  change commit, which does not tell what was merged. Such commits stay readable and keep their IDs;
  the same merge made now has another ID.
- Version 0.4 can share a repository as long as it holds no object of format 2. It refuses such an
  object, and with it every version that builds on it, as an unsupported format
  (`SnapshotFormatError`), over HTTP as well. So update every program that works on a repository or
  on a copy of it before one of them stores a merge.
- Versions before 0.5 do not know [packs](#packs). They can share a repository until it gets the first one, by
  `Repository.pack` or by storing or copying at least 64 commits at once. From then on they refuse to open
  it, as an unsupported repository format, instead of reporting missing commits. A program of such a version
  that has it open does not look again: it reports the commits in packs as missing (`CommitNotFoundError`), and
  stores them again when it publishes. So end or update such programs first. Over HTTP they can go on: the
  protocol does not show how a server stores its commits.
