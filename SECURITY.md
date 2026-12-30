# Security policy

## Supported versions

Chronograph is unreleased: nothing is published to PyPI or crates.io yet, and only the
`main` branch receives fixes. Once releases exist, the latest minor release receives security
fixes ([docs/stability.md](docs/stability.md) names the current version and the policy).

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting ("Report a vulnerability" under the
repository's **Security** tab) instead of a public issue. Include a minimal reproducer and the
affected version or commit. You will get an acknowledgement as soon as possible.

## Scope and design notes

- Graphs, snapshots, indexes, diffs, queries and the algorithm library work in memory: they
  access no file, network or other process, and the library has no telemetry.
- File access is explicit and opt-in. `chronograph.save` / `chronograph.load` (Python helpers)
  read and write the path they are given; `save` writes a temporary file next to it and renames
  it atomically. A `Repository` ([semantics](docs/semantics.md#repositories),
  [layout](docs/format.md#repositories)) reads and writes only below the directory it is opened
  or created at: its marker, commit objects, refs, lock files and temporary files. Anyone who
  can write to a repository directory can move its refs; commit objects are checked against
  their content-addressed IDs whenever they are read in full. Only `Repository.gc` deletes commit
  objects, and only those that no ref reaches; removing data for good
  [takes more](docs/semantics.md#garbage-collection).
- Network access is explicit and opt-in ([replication](docs/semantics.md#replication-over-http),
  [protocol](docs/format.md#replication-protocol)). A `RemoteRepository` connects to the `http://`
  or `https://` URL it is given when it is used. With `https://`, the certificate and the name of the host
  are checked before anything is sent, the token included; no option of the commands turns that off, and a
  `context` of your own decides for itself. `Repository.serve` (Rust: `RepositoryServer::start`) and
  `python -m chronograph serve` listen on the given address (default `127.0.0.1`, local connections
  only) and serve connections on threads; nothing starts other processes. The server speaks plain
  HTTP without TLS: require a token, and across untrusted networks keep the default host and put
  [a proxy that terminates TLS](docs/semantics.md#a-proxy-with-tls-in-front-of-a-server) in front of it, or
  use an SSH tunnel.
- **What is pushed.** Who has a token that allows writing can push any graph to any ref. The `check` of
  `Repository.serve`, or `--shapes` of the command, [refuses](docs/semantics.md#a-server-that-checks-what-is-pushed)
  what does not follow your rules. With `tokens`, a token for each user, it also knows who pushes. It holds for
  clients only: whoever can write to the directory is not checked.
- **Tokens.** A token travels in `Authorization: Bearer`, is compared in constant time and never
  appears in `repr` or logs. Give those who only read the `read_token`, which cannot change
  anything. Without any token, whoever can connect can read and write.
  `python -m chronograph serve` therefore refuses to start when a token it was told to use is
  missing or empty, and without a token on addresses that other machines can reach (unless
  `--allow-no-token` is given); `Repository.serve` leaves that decision to its caller. **Pickling a
  `RemoteRepository` writes its token into the pickle in plain text**, because a worker process
  needs it: keep such pickles (files, caches, task queues) as secret as the token, or create the
  object where it is used. `GET /healthz` answers without a token, but only whether the server is
  ready.
- **Hostile clients and servers.** The server checks the token, the path and the declared size
  before it reads a body, bounds connections, header size and time, list lengths and upload sizes,
  gives up on clients that stall, and checks every received object against its ID and its parent's
  presence before it stores it; refs move only by fast-forward. A client does not trust the server
  either: it checks every object against its ID and against the history listed, bounds the size of
  every answer and the time it waits for it, and rejects histories that lead round in circles or
  never end. What it cannot check is which commit a ref names: whoever can answer for the server
  decides that.
- **Untrusted serialized data.** `Snapshot.from_bytes` / `load` validate every field (magic,
  version, flags, CRC-32, minimal varints, ordering, ranges, UTF-8) before building anything,
  bound every declared count by the remaining input before allocating, and never panic on
  malformed input (tested with every truncation and single-bit flip, crafted inputs and 20,000
  random inputs). Memory use is proportional to the input size, so cap the size of untrusted
  input. The CRC-32 detects corruption, not tampering: authenticate untrusted data separately
  (for example with an HMAC). Unpickling is a separate concern: never unpickle untrusted data,
  whatever it contains.
- **Untrusted texts.** RDF documents (N-Triples, N-Quads, Turtle, TriG) and SHACL shapes, Cypher and
  SPARQL statements, Datalog programs and regular expressions are read by parsers of
  `chronograph-core`. Nothing that a text names is fetched: SPARQL's `LOAD` and `SERVICE` are errors
  unless the caller hands over functions that answer them (next item), `FROM` names graphs of the
  snapshot, and `owl:imports` is not followed. A malformed text is an error
  that says where or why, and a statement that fails changes nothing. Statements, rules and patterns that
  nest more than 128 levels deep are errors too (64 in RDF documents), and nothing else recurses on a
  text, so none can overflow the stack. A well-formed text can still ask for more work than you want to
  give. These limits exist: `max_solutions` ([SPARQL](docs/sparql.md)),
  `max_facts` and `max_work` ([Datalog](docs/datalog.md), [reasoners](docs/ontology.md)) and
  `work_limit` ([RDF canonicalization](docs/rdf.md#canonicalization)); and a regular expression takes
  time linear in the text that it is matched against. Cypher, SHACL validation (also of the SPARQL
  queries in a shapes graph, which run without `max_solutions`), the algorithm library and the exact
  solvers have none: evaluate what strangers write in a process of its own, with limits on memory and
  time.
- **Functions that answer `SERVICE` and `LOAD`.** With `service=` and `load=`
  ([SPARQL](docs/sparql.md#other-endpoints-service)) the caller's function makes the request, and Chronograph
  gives it the IRI as the text has it, unchecked. That IRI comes from the query or, for `SERVICE ?s`, from the
  data. A server that runs queries of others must therefore not call every address, or a query reaches what only
  the server can reach: `http://localhost/`, addresses of the internal network, the metadata service of a cloud,
  `file:` (which `urllib` opens too). Compare the IRI with a list of known endpoints before a request goes out,
  do not follow redirects to others, send no credentials to a service that they are not for, and set a time limit
  and a limit for the size of an answer. A request also tells the service something: the text of the pattern and
  the values of the data that are joined with it. What comes back is read like any other untrusted text.
- **WebAssembly.** The module has no imports: it reaches no file, network or clock, only the requests
  that JavaScript passes in. A malformed request is an error that changes nothing. A trap (for example
  when memory runs out) leaves the instance unusable, so make a new one, and a long computation blocks
  its thread: run the module in a Web Worker, which the page can stop ([limits](docs/wasm.md#limits)).
- `chronograph-core` forbids `unsafe` code, the Python bindings use PyO3's safe API only, and the
  WebAssembly and GPU crates have no `unsafe` block. The only ones in the repository are those of the
  counting allocator of the benchmark binary (`crates/chronograph-bench/src/memory.rs`), which is never
  shipped.
- Node IDs supplied by users are hashed with the standard library's randomized SipHash to limit
  hash-flooding.
- Inputs are validated before any state changes; failing calls leave state untouched.
- Dependencies are pinned in `Cargo.lock` and `requirements-dev.txt`; CI uses actions pinned by
  commit SHA with a read-only token.
