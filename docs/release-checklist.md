# Release checklist

Chronograph is unreleased. Before any public package release:

1. **Owner decisions** (made on 2026-12-21 under the owner's delegation): the license is MIT OR
   Apache-2.0 ([decision 36](decisions.md)) and the registry names are `chronograph-vg` on PyPI and
   `chronograph-core` on crates.io ([decision 37](decisions.md)). Right before the first upload,
   check that both names are still free (registries reserve nothing before an upload) and set
   `publish = true` for `chronograph-core` only. Nothing else is missing in the crate: its directory
   has its readme, copies of both license files (the quick profile compares them) and the test data,
   and the dist profile runs its tests from the packed archive. The page on PyPI is
   `python/README.md`; read it and the summary in `pyproject.toml` again before the upload, because a
   published version keeps them.
2. `python scripts/verify.py --profile quick`, `--profile full` and `--profile dist` pass for the release
   commit. CI runs them (the jobs `native checks`, `full profile`, `mutation controls` and those for
   each interpreter); at home they need a machine that has nothing else to do, and on a Windows host
   without the MSVC tools `full` reports coverage as UNAVAILABLE.
3. CI is green on every matrix entry for the release commit; record the run ID in `STATUS.md`.
4. Benchmarks rerun with `python scripts/verify.py --profile bench` on documented hardware; tables in
   `docs/performance.md` regenerated with `scripts/bench_report.py --update-docs`; adverse cases kept;
   the algorithm library compared with NetworkX again (`scripts/bench_library.py`).
5. `cargo audit` shows no unreviewed advisories for the three lockfiles (root,
   `crates/chronograph-bench`, `crates/chronograph-gpu`; the wheel has no Python runtime
   dependencies); dependency licenses of all three workspaces reviewed (`build/evidence/*/licenses*`);
   `THIRD-PARTY-NOTICES.txt` current (`python scripts/third_party_notices.py --check`, part of the
   quick profile).
6. Line coverage of `chronograph-core` ≥ 90% (cargo-llvm-cov over the Rust tests and the Python
   suite on an instrumented extension, full profile) and uncovered branches reviewed.
7. Version bumped consistently in `Cargo.toml` (workspace) and `pyproject.toml`; `CHANGELOG.md`
   dated. The quick profile compares every manifest, the changelog and the places where the
   documentation names the current version. README.md, `SECURITY.md`, `docs/stability.md` and
   `docs/faq.md` also say that nothing is released yet.
8. Wheels for every supported platform built by CI from the tagged commit — `cp311-abi3`,
   `cp314-cp314t` and `cp315-abi3.abi3t` per OS/architecture (see
   [stability](stability.md#supported-platforms)); the wheel matrix has a leg per family on each
   OS/architecture (`tests/scripts/test_ci_matrix.py`), so check in the run that every such leg
   built and installed its wheel; checksums published with the artifacts; an
   sdist built and installed from scratch. Document that the 3.15+ wheel needs pip 26.1+ or a
   current uv. **Open:** the Linux wheels of CI have the platform tags `linux_x86_64` and
   `linux_aarch64`, which PyPI refuses, and need the glibc of the runner. The ones to upload have to
   be built for a `manylinux` tag, in a container of that policy.
9. `mypy.stubtest` and `mypy --strict` green in the dist profile; every documentation example runs
   (`tests/python/test_docs.py`); the property campaign green in the full profile, and every part of
   the mutation controls.
10. Snapshot format: if `codec.rs` changed, either the bytes are unchanged for every content (the
    serialization tests compare encodings) or `SNAPSHOT_FORMAT_VERSION` was raised and older
    versions remain readable; `docs/format.md` updated.
11. Docs site rebuilt from the tagged commit; `docs/stability.md` support table matches CI.
