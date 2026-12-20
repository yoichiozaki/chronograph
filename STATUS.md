# Chronograph delivery ledger
Evidence-backed status. Superseded results are marked *stale*. Raw logs live under ignored `build/evidence/`.

| Gate | State | Evidence | Next |
|---|---|---|---|
| G0 | PASS | See "G0 evidence" below | — |
| G1 | PENDING | — | Persistent vertical slice |
| G2 | PENDING | — | Traversal, Dijkstra and diffs |
| G3 | PENDING | — | Incremental shortest paths |
| G4 | PENDING | — | Connectivity and extension API |
| G5 | PENDING | — | Python wheel |
| G6 | PENDING | — | Differential testing and regression |
| G7 | PENDING | — | Resource-aware benchmarks |
| G8 | PENDING | — | Packaging, CI and documentation |

Next command: `python scripts/verify.py --profile quick`
Outstanding blockers: MSVC C++ build tools absent locally (admin needed) — mitigated with the user-level
windows-gnu toolchain; MSVC coverage must come from CI.

## Environment (captured 2026-12-20, `build/evidence/g0/environment.json`)
- Windows 11 Home 10.0.26300, i7-12700K (20 logical CPUs), 31.7 GB RAM, ~213 GB free disk.
- rustup 1.29.4; pinned rustc/cargo 1.100.1 (`rust-toolchain.toml`); local host toolchain
  `1.100.1-x86_64-pc-windows-gnu` (MSVC VC++ workload missing). MinGW-w64 GCC 11.1.0 binutils from
  `~/.choosenim/toolchains/mingw64/bin` provide `dlltool`/`as` for PyO3 raw-dylib.
- uv 0.14.0; CPython 3.11.18, 3.12.16 (uv-managed), 3.13.17.
- PyO3 0.30.1 (abi3-py311), maturin 1.16.0 (isolated build env via `uv build`).

## G0 evidence (2026-12-20)
- `python acceptance/test_public.py --oracle-only` → Ran 2 tests, OK.
- Isolated venv (`uv venv`, CPython 3.13.17, outside repo):
  `python -I <abs>/acceptance/test_public.py` → `ModuleNotFoundError: No module named 'chronograph'`
  (exit 1); `importlib.util.find_spec('chronograph')` → None in both the isolated venv and the global
  interpreter (no foreign `chronograph` installed).
- `cargo test --locked` (gnu toolchain) → 1 passed.
- `uv build --wheel` → `chronograph_vg-0.1.0-cp311-abi3-win_amd64.whl`; installed into fresh venvs for
  3.11.18 / 3.12.16 / 3.13.17 under a temp path containing spaces; `chronograph._native.__file__` lies
  inside each venv's `sys.prefix` (provenance check). Acceptance against the skeleton wheel: 8 tests,
  6 errors (API not implemented yet) — expected at G0.
- `python scripts/verify.py --profile quick` → PASS (fmt, clippy -D warnings, cargo test 1 passed,
  oracle 2 tests). Evidence: `build/evidence/quick-20261220T113246Z/summary.json`.
- Name collision check: PyPI `chronograph` and crates.io `chronograph` exist (unrelated) → see
  `docs/decisions.md`.
