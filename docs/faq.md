# FAQ and troubleshooting

## Concepts

**Is a path computed across snapshots a time-respecting path?** No. Every query runs inside one
version. Commit order is discrete version history, not event time; Chronograph has no notion of
timestamps or temporal paths.

**Why did `at()` rebuild?** Some commit between the index version and the target removed a node
or an edge or raised a weight. `stats["reason"]` names the first such change. Eligibility is
checked per commit, so raising a weight and lowering it back in the next commit still rebuilds;
net-zero edits within a single commit do not.

**Is the incremental result always identical to a fresh build?** Distances are always identical.
When several shortest paths have the same cost, an incremental update may keep a different (valid)
witness than a fresh build. The same sequence of versions always produces the same witnesses.

**Can I move an index to a sibling or an ancestor?** No (`ValueError`). Keep the index of the common
ancestor and call `at()` from there, or build a new index.

**Why is `version_id` a string like `"3:17"`?** It is opaque: a process-local lineage counter and a
per-lineage commit sequence. It is unique within the lineage, never reused while the lineage lives,
not derived from time and not stable across processes. Do not parse or persist it.

**Can I store snapshots on disk?** Not in 0.1. There is no serialization or durable storage.

**How much memory does a retained branch cost?** Roughly the copied trie paths and rebuilt
buckets of the nodes it edited plus the label paths an index changed — see
[performance](performance.md) for measured bytes per retained sibling. A snapshot also keeps the
delta chain back to the root and the lineage's symbol table alive.

**What happens to IDs created in a branch that I drop?** Their interned names stay in the lineage's
symbol table until every object of that lineage is dropped.

## Python usage

**`TypeError` when passing a number as an ID or a float as a weight.** IDs must be `str` and weights
must be `int` (not `bool`). Negative weights raise `ValueError`, weights above `2**64 - 1` raise
`OverflowError`.

**`KeyError` vs `ValueError`.** Missing nodes or edges raise `KeyError` (the key is the ID or the
`(u, v)` tuple). Invalid values, duplicates and invalid version relationships raise `ValueError`.

**`RuntimeError: Already borrowed` with threads.** A `Graph` workspace is mutable and cannot be
mutated from two threads at once. Snapshots, indexes and diffs are immutable and safe to share;
give each thread its own `branch()`.

**Large imports are slow or use a lot of memory.** Use `add_nodes` / `add_edges` with an iterable
instead of one call per edge (one native call per batch). Each batch is materialized in memory
before it is applied atomically, so pass bounded chunks (for example 1,000,000 edges per call) for
very large imports.

**Which module did I import?** `python -c "import chronograph._native as n; print(n.__file__)"` shows
the extension that was loaded. The distribution name is `chronograph-vg`; an unrelated package
named `chronograph` exists on PyPI.

## Building

### Windows without Visual Studio C++ build tools

The default Rust host toolchain on Windows (`x86_64-pc-windows-msvc`) needs the "Desktop development
with C++" workload (MSVC linker and Windows SDK); installing it requires administrator rights. A
user-level alternative that this repository uses when MSVC is missing:

```powershell
rustup toolchain install 1.100.1-x86_64-pc-windows-gnu --profile minimal --component rustfmt,clippy
$env:RUSTUP_TOOLCHAIN = "1.100.1-x86_64-pc-windows-gnu"
# MinGW-w64 binutils (dlltool + as) are needed for raw-dylib import libraries (PyO3, getrandom):
$env:PATH = "C:\path\to\mingw64\bin;$env:PATH"
python scripts\verify.py --profile quick   # does all of the above automatically
```

`scripts/verify.py` detects the missing MSVC tools, selects the gnu toolchain and looks for MinGW
binutils in `CHRONOGRAPH_MINGW_BIN` or `~/.choosenim/toolchains/mingw64/bin`. Symptoms without
binutils: `error calling dlltool 'dlltool.exe': program not found` or `dlltool ... CreateProcess`
(no assembler). A harmless warning `corrupt .drectve at end of def file` may appear with older
binutils. The gnu standard library ships no profiler runtime (`error[E0463]: can't find crate for
profiler_builtins`), so line coverage cannot be measured with this toolchain; `verify.py --profile
full` reports that step as UNAVAILABLE and CI measures coverage on Linux.

### The benchmark harness is not part of `cargo test`

`crates/chronograph-bench` is a separate Cargo workspace with its own `Cargo.lock`, so that its
output-only dependency (`serde_json`) never enters the lockfile shipped in the source distribution.
Build or test it with `--manifest-path crates/chronograph-bench/Cargo.toml --target-dir target`;
`scripts/bench.py` and `scripts/verify.py` do this for you.

### `cargo test` fails to link Python symbols

PyO3 0.30 only disables linking to libpython when maturin sets `PYO3_BUILD_EXTENSION_MODULE`, so
plain `cargo test` links normally. The extension crate is excluded from the default workspace
members; build it with `uv build --wheel` or `maturin build`.

### Python version support

One abi3 wheel per platform supports CPython 3.11, 3.12 and 3.13 (regular builds, not the
free-threaded build). PyPy and Python ≤ 3.10 are not supported.
