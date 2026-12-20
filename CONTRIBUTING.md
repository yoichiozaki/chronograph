# Contributing

Thank you for helping. Code, comments, documentation and test names are in English.

## Setup

- Rust via `rustup` (the toolchain is pinned in `rust-toolchain.toml`; MSRV of `chronograph-core`
  is 1.88). On Windows without the MSVC build tools see [the FAQ](docs/faq.md#windows-without-visual-studio-c-build-tools).
- CPython 3.11–3.13 and [uv](https://docs.astral.sh/uv/). Development tools are pinned in
  `requirements-dev.txt` and installed automatically into `build/tools/venv` by `scripts/verify.py`.

## Workflow

1. Write a failing test first (Rust tests in `crates/*/tests`, Python tests in `tests/python`).
2. Make the smallest change that passes; keep semantics explicit and documented in
   `docs/semantics.md`.
3. Run `python scripts/verify.py --profile quick` (fmt, clippy `-D warnings`, tests, Python lint).
4. For changes to storage, algorithms or bindings also run `--profile full` and `--profile dist`.
5. Update `CHANGELOG.md` and, if behaviour or evidence changes, `STATUS.md`.

## Rules

- Never edit `acceptance/test_public.py`; it is the independent contract.
- Do not weaken semantics, replace persistent structures with full copies, or silently recompute
  something reported as incremental.
- No `unsafe` in the library or bindings (`#![forbid(unsafe_code)]` in the core).
- Tests compare against independent oracles, never only against the production code.
- Benchmarks: never edit raw results; regenerate tables with `scripts/bench_report.py`; report
  adverse cases.
- Keep pull requests focused; CI must be green on all matrix entries.
