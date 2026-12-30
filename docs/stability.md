# Stability, compatibility and support

## Release status and licensing

Chronograph 0.5 is **unreleased**: nothing is published to PyPI or crates.io yet, and builds come
from this repository. It is licensed under **MIT OR Apache-2.0** at your option
([LICENSE-MIT](../LICENSE-MIT), [LICENSE-APACHE](../LICENSE-APACHE)), commercial use included; the
wheels also carry the notices of the Rust code and of the Unicode data compiled into them
([THIRD-PARTY-NOTICES.txt](../THIRD-PARTY-NOTICES.txt)). When published, the registry names will
be `chronograph-vg` on PyPI (import name `chronograph`) and `chronograph-core` on crates.io; the
registries' `chronograph` packages are unrelated projects ([decisions 36 and 37](decisions.md)).
What is left to do before a release is on the [release checklist](release-checklist.md).
Everything below describes the engineering policy that applies once releases are published.

## Versioning

Chronograph follows [Semantic Versioning](https://semver.org/). While the major version is 0,
a **minor** release (0.4 → 0.5) may contain breaking changes, which the [changelog](../CHANGELOG.md)
lists under "Breaking"; a **patch** release (0.3.0 → 0.3.1) never does. From 1.0 on, breaking
changes require a new major version. The Rust crate and the Python package always share one
version number.

Deprecations warn first (`DeprecationWarning` in Python, `#[deprecated]` in Rust) and are removed
no earlier than the next minor release (0.x) or major release (≥ 1.0).

## What is covered

The following are **public API** and follow the policy above:

- Python: every name in `chronograph.__all__` and in that of its public modules
  (`chronograph.typing` included), the documented members of the classes, the exception classes and
  their bases, `Conflict`, the keys of `stats` dicts (new keys may be added in a minor release;
  existing keys keep their meaning), keyword-argument names and literal values (`"conservative"`,
  `"dynamic"`, `"forward"`, `"reverse"`, the modes).
- Rust: every item exported from the `chronograph_core` crate root. Public enums and structs
  marked `#[non_exhaustive]` may gain variants or fields in a minor release; the attribute in the
  [API docs](https://yoichiozaki.github.io/chronograph/rustdoc/chronograph_core/index.html) is
  the reference. At 0.5 these are, at the crate root, `Error`, `ErrorKind`, `AttrTarget`,
  `Conflict`, `SsspStats`, `ConnectivityStats`, `StrongStats`, `TriangleStats`, `CoreStats`,
  `FlowStats`, `SpanningForestStats`, `DominatorStats`, `PageRankStats`, `LocalStats`,
  `StorageFootprint`, `SsspOptions`, `ConnectivityOptions`, `PageRankOptions`, `DatalogOptions`,
  `DatalogStats`, `DatalogChanges`, `StandingOptions`, `StandingStats`, `QueryChanges`,
  `QueryHistory`, `RowSpan`, `HistoryStats`, `Resolution`, `ServerOptions`, `Push`, `GcOptions`, `GcReport`, `PackOptions`, `PackReport`, `VerifyReport`, `RepairReport` and
  `CommitInfo`, and in the modules `rdf::Format`, `datalog::{Step, StepKind}`, `shacl::{ShaclStats, ValidationChanges}` and the option, result and
  report types of `ontology`.
- Results: values, the determinism rules (ID order, tie breaking, lexicographically smallest
  topological order, unique spanning forest) and therefore every reported order, witness path and
  component list for a given version and index history.
- The [snapshot format](format.md): versions 1 and 2 stay readable by every future release, and
  the bytes produced for a given content never change within a format version.

**Not covered** (may change in any release): `repr()` strings and `Display` texts of errors
(match on exception classes and attributes, not on messages), the plans of `explain`: their text, which changes only
with a reason, so that doctests can use it, and which steps, lookups and numbers a query has (the names and types
of the fields are covered), the format of `version_id` strings
(opaque; compare them only for equality within one process), the exact values of work counters in
`stats` (their meaning is stable, but better algorithms do less work), performance
characteristics, private modules (those whose names begin with an underscore, such as
`chronograph._native` — import from `chronograph`, and types from `chronograph.typing`), and anything
marked internal.

## Supported platforms

| Component | Supported | Verified by |
|---|---|---|
| CPython (GIL) | 3.11, 3.12, 3.13, 3.14, 3.15 | CI (`wheel` jobs) on Linux x86_64 and Windows x86_64, 3.11 and 3.15 also on Linux arm64; 3.11 and 3.15 on macOS arm64 in the `macOS` workflow |
| CPython (free-threaded) | 3.14t, 3.15t | the same workflows (Linux x86_64, Windows; 3.14t and 3.15t on macOS arm64; 3.14t on Linux arm64) |
| Wheels | `cp311-abi3` (GIL 3.11–3.14), `cp314-cp314t`, `cp315-abi3.abi3t` (GIL and free-threaded 3.15+) | built and installed in fresh environments per interpreter by `scripts/verify.py --profile dist` |
| Rust (`chronograph-core`) | MSRV 1.88; development toolchain 1.100.1 | the job `gpu_msrv` of CI and every native job |
| Operating systems | Linux (glibc, x86_64 and aarch64), Windows (x86_64), macOS (arm64) | CI |

The [release candidate](release-checklist.md#release-candidate) builds all three wheel families
above for each target below. These are the planned release files, not a claim that the full CI
suite runs on every target.

| System | Architectures | Minimum for the wheel |
|---|---|---|
| Linux, glibc | x86_64, aarch64 | glibc 2.28 (`manylinux_2_28`) |
| Linux, musl | x86_64, aarch64 | musl 1.2 (`musllinux_1_2`) |
| macOS | arm64, x86_64 | macOS 11.0 |
| Windows | x86_64, arm64 | native 64-bit CPython of the same architecture |

Subinterpreters (including `concurrent.interpreters`), PyPy, CPython ≤ 3.10 and 32-bit platforms
are not supported. A version or platform counts as
supported only after CI ran the full installed test suite on it; [STATUS.md](../STATUS.md)
records the runs.

Installers need to understand the `abi3t` wheel tag to pick the 3.15+ wheel (pip 26.1 or newer, or
a current uv); older installers fall back to building from the source distribution, which needs a
Rust toolchain.

## Python and Rust minimum versions

Raising the minimum CPython version or the Rust MSRV is a minor-release change, announced in the
changelog. CPython versions are supported at least until their upstream end of life.

## Security fixes

Security fixes are made on `main` and, once releases exist, in the latest minor release. Report
vulnerabilities privately as described in [SECURITY.md](../SECURITY.md).
