# Contributing

Thank you for helping. Code, comments, documentation and test names are in English. Participation
follows the [code of conduct](CODE_OF_CONDUCT.md); report vulnerabilities as described in
[SECURITY.md](SECURITY.md), never in a public issue.

Chronograph is licensed under MIT OR Apache-2.0. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in the work by you, as defined in the
Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
A new Rust dependency of the extension module must be available under MIT OR Apache-2.0 (or be
reviewed and added to `scripts/third_party_notices.py`); regenerate `THIRD-PARTY-NOTICES.txt` with
that script after changing `Cargo.lock`.

## Setup

- Rust via `rustup` (the toolchain is pinned in `rust-toolchain.toml`; MSRV of `chronograph-core`
  is 1.88). On Windows without the MSVC build tools see [the FAQ](docs/faq.md#windows-without-visual-studio-c-build-tools).
- CPython 3.11–3.15 (and optionally the free-threaded 3.14t / 3.15t builds) and
  [uv](https://docs.astral.sh/uv/) (`uv python install 3.11 3.15 3.15t` fetches interpreters).
  Development tools are pinned in `requirements-dev.txt` and installed automatically into
  `build/tools/venv` by `scripts/verify.py`; the packages that the Python tests compare with
  (NetworkX, rdflib, owlrl and pyshacl, and for CPython 3.13 NumPy, SciPy, PyArrow, Polars,
  pandas and DuckDB) are pinned in `requirements-test.txt`
  ([which version needs what](docs/verification.md#test-requirements-by-interpreter)).

## Workflow

1. Write a failing test first (Rust tests in `crates/*/tests`, Python tests in `tests/python`).
2. Make the smallest change that passes; keep semantics explicit and documented in
   `docs/semantics.md` (and the [Python guide](docs/python-api.md) for API changes).
3. Run the tests of what you have changed, one file at a time, for example
   `cargo test -p chronograph-core --test merge` (with `CARGO_BUILD_JOBS=2` if the machine has other
   things to do), and for Python `python scripts/dev_python.py -m unittest ...` as below. For all tests of a
   crate, `python scripts/parallel_cargo_test.py -p chronograph-core` takes the arguments of `cargo test` and runs
   four of its test programs at a time.
4. Open a draft pull request. CI runs the rest in about a quarter of an hour: `python scripts/verify.py --profile quick`
   (fmt, clippy `-D warnings`, tests, Python lint), `--profile full`, and `--profile dist` for every interpreter. Run
   these at home only if the machine has nothing else to do: they keep all processors and many gigabytes
   of memory busy for minutes (`quick`) to an hour (`full`). `--parts lint,scripts,documents` chooses
   [parts of a profile](docs/verification.md#profiles), and `--pythons 3.13` narrows `dist` to one
   interpreter. What CI has built can be fetched, too: `gh run download RUN --name site` gets the site from a
   run of Pages, `--name evidence-wheels-abi3-windows-latest` the wheel and the logs from a run of CI.
5. Python API changes: update `python/chronograph/_native.pyi` (the dist profile runs
   `mypy.stubtest` and `mypy --strict` over the tests and examples). The API reference on the
   documentation site is made from the stubs and the doc comments of the bindings
   (`scripts/api_reference.py`), so every public function needs both. A bare name in code font leads to
   the entry of that name; names of other packages have their module in front (`rdflib.Graph`).
6. Update `CHANGELOG.md` and, if behaviour or evidence changes, `STATUS.md`.

A quick local loop for the Python package. `scripts/dev_python.py` makes a debug build, which takes about a
minute and less than 2 GB of memory after a change of the core, and runs Python with it:

```bash
uv venv build/devvenv && uv pip install --python build/devvenv -r requirements-test.txt
build/devvenv/bin/python scripts/dev_python.py -m unittest discover -s tests/python -t tests/python -p test_rdf.py
```

All tests in four processes, which can take six gigabytes, with the output of unittest (`-j` for another number, `-p
test_rdf.py` for one file):

```bash
build/devvenv/bin/python scripts/dev_python.py scripts/parallel_unittest.py -s tests/python
```

What users get is the wheel, a release build, which takes much more (`--reinstall --no-cache`: uv would otherwise
install its cached copy of an earlier wheel with the same file name, i.e. the same version):

```bash
uv build --wheel --out-dir build/devwheel
uv pip install --python build/devvenv --reinstall --no-cache build/devwheel/*.whl
build/devvenv/bin/python -m unittest discover -s tests/python -t tests/python
```

## Rules

- Never edit `acceptance/test_public.py`; it is the independent contract.
- Do not weaken semantics, replace persistent structures with full copies, or silently recompute
  something reported as incremental.
- No `unsafe` in the library or bindings (`#![forbid(unsafe_code)]` in the core).
- Tests compare against independent oracles, never only against the production code.
- Every `python` block in the README, `docs/*.md` and the page on PyPI (`python/README.md`, with
  absolute links only) must run (`tests/python/test_docs.py`); use a
  `text` block for output or pseudo-code.
- Benchmarks: never edit raw results; regenerate tables with `scripts/bench_report.py`; report
  adverse cases.
- The icon is [`site/assets/icon.svg`](site/assets/icon.svg). After changing it run
  `node scripts/icons.mjs` (needs a Chromium-family browser), which makes the pictures for home
  screens, for cards of shared links and for browsers without SVG icons.
- Keep pull requests focused; CI must be green on all matrix entries.
- What is left to do before the first release is on the [release checklist](docs/release-checklist.md).
