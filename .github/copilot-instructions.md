Chronograph is a library for versioned graphs, written in Rust, with a Python API, a WebAssembly build and a website. These are the
rules for everybody who works on it with an assistant, here or in the cloud.

- `crates/chronograph-core` is the engine, `crates/chronograph-python` with `python/chronograph` the Python package,
  `crates/chronograph-wasm` the engine for browsers, `site/` the website with its demos, `scripts/` the tools of the repository.
- `docs/semantics.md` says what is right. `docs/decisions.md` says why. `CONTRIBUTING.md` says how to work here, and
  `docs/verification.md` what is tested by what. Read what concerns your task before you change something.

## What must stay as it is

- Versions are immutable and share their structure. Never copy a whole graph for a version. What is called incremental must not compute
  everything again without saying so.
- Never edit `acceptance/test_public.py`. Never weaken a test or a rule to make something pass.
- Never claim a benchmark or a CI result that you have not seen.
- Publish nothing: no packages, no releases, no comments in other repositories. No credentials in the code.

## How to work

- Code, comments, documentation, commit messages, issues and pull requests are in English, in plain words. Answer the owner in Japanese.
- For a mistake: reproduce it first, find the cause, correct that, and add one focused test to an existing test file that fails without
  the correction. Compare with something independent: a naive computation, NetworkX, rdflib, a standard.
- Change only what the task needs. Comment only what the code cannot say.
- Test what you have changed, one file at a time. CI runs everything else.

| What | Command |
|---|---|
| one Rust test file | `cargo test --locked -p chronograph-core --test merge` |
| unit tests by name | `cargo test --locked -p chronograph-core --lib -- repo::` |
| long random tests | the same with `--profile release-tests` |
| format and lints | `cargo fmt --all --check` and `cargo clippy --workspace --locked --all-targets -- -D warnings` |
| one Python test file | `build/devvenv/bin/python scripts/dev_python.py -m unittest discover -s tests/python -t tests/python -p test_rdf.py` |
| scripts, documents, lints of Python | `python scripts/verify.py --profile quick --parts lint,scripts,documents` |

`CONTRIBUTING.md` says how to make `build/devvenv`; in the cloud it is there. On Windows its Python is `build\devvenv\Scripts\python.exe`.

## What is easy to forget

- Every `python` block in `README.md`, `python/README.md` and `docs/*.md` is executed (`tests/python/test_docs.py`), page by page in one
  namespace. Use a `text` block for output.
- A change of the Python API needs `python/chronograph/_native.pyi`, a doc comment in the binding and the guide (`docs/python-api.md`).
- The tables with measurements are written by scripts (`scripts/bench_report.py` and the other `bench_*.py`). Never edit them by hand.
- `scripts/mutation_controls.py` replaces exact lines of the sources by wrong ones and expects a named test to fail. If you change such a line,
  change the control, and run `python -I -m unittest discover -s tests/scripts -t tests/scripts -p test_mutation_controls.py`.
- After a change of `Cargo.lock` run `python scripts/third_party_notices.py`.
- `scripts/dev_python.py` uses a debug build that is not installed. What asks for an installed wheel fails there and only there: `Provenance`
  in `tests/python/test_api.py`, and tests that start Python with `-I`, which does not see the build.
- After a change of the site or of the WebAssembly engine, `docs/verification.md` says how to check the pages in a browser.

## Pull requests of agents

Several of them are open at the same time, so they must not meet in the same lines.

- One issue for each pull request, with the template filled in and `Closes #…`. Write what you have run and what came out.
- CI runs for pull requests into `main` only. If yours goes into another branch, it is one of several that are merged there and then tested
  together. So run the tests of what you change, those of the Python package included, and look at every failure: is it yours?
- Do not touch `STATUS.md`, `CHANGELOG.md`, `docs/decisions.md` or the numbers of mutation controls. Write in the description what should stand in
  the change log and which decision is new. Whoever merges adds that. So the item about the change log in the template stays open.
- If the task turns out to be larger than its issue, or the documentation says that something is meant as it is, stop and write that in the
  pull request instead of guessing.
