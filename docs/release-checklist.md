# Release checklist

Chronograph is unreleased. Before any public package release:

1. **Owner decisions**: choose a license (none is granted today) and a public package name (PyPI
   `chronograph` and crates.io `chronograph` belong to unrelated projects; see
   [decisions](decisions.md)).
2. `python scripts/verify.py --profile quick`, `--profile full` and `--profile dist` pass locally
   (on a Windows host without the MSVC tools, `full` reports coverage as UNAVAILABLE; the CI job
   `full profile` must then be green for the release commit).
3. CI is green on every matrix entry for the release commit; record the run ID in `STATUS.md`.
4. Benchmarks rerun with `python scripts/verify.py --profile bench` on documented hardware; tables in
   `docs/performance.md` regenerated with `scripts/bench_report.py --update-docs`; adverse cases kept.
5. `cargo audit` shows no unreviewed advisories for both lockfiles (the wheel has no Python runtime
   dependencies); dependency licenses reviewed (`build/evidence/*/licenses*`).
6. Line coverage of `chronograph-core` ≥ 90% (cargo-llvm-cov) and uncovered branches reviewed.
7. Version bumped consistently in `Cargo.toml` (workspace) and `pyproject.toml`; `CHANGELOG.md`
   dated.
8. Wheels for every supported platform built by CI from the tagged commit; checksums published
   with the artifacts; an sdist built and installed from scratch.
9. Docs site rebuilt from the tagged commit.
