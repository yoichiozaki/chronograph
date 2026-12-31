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
   commit. CI runs their parts in jobs side by side ([verification](verification.md#continuous-integration)); at home they need a machine that has nothing else to do, and on a Windows host
   without the MSVC tools `full` reports coverage as UNAVAILABLE.
3. CI is green on every matrix entry for the release commit; record the run ID in `STATUS.md`.
4. Benchmarks rerun with `python scripts/verify.py --profile bench` on documented hardware; tables in
   `docs/performance.md` regenerated with `scripts/bench_report.py --update-docs`; adverse cases kept;
   the algorithm library compared with NetworkX again (`scripts/bench_library.py`). To run both on
   a hosted machine, use `gh workflow run bench.yml --ref <branch> -f profile=preflight`. Download
   `bench-preflight`, check the run commit, and use `--section` with `--update-docs` to keep older
   tables: the generator and the hardware may differ. Recheck the library results with
   `python scripts/bench_library.py --report <library-run>`.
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
8. Start **Release candidate** by hand on the release commit. Download `release-candidate`,
   check the commit in `provenance.json`, run `sha256sum -c SHA256SUMS` there and review the
   [wheel matrix](stability.md#supported-platforms). Keep the checksums with the release.
   Do not upload the ordinary CI wheels: PyPI rejects `linux_x86_64` and `linux_aarch64`.
9. `mypy.stubtest` and `mypy --strict` green in the dist profile; every documentation example runs
   (`tests/python/test_docs.py`); the property campaign and the mutation controls green in the full profile.
10. Snapshot format: if `codec.rs` changed, either the bytes are unchanged for every content (the
    serialization tests compare encodings) or `SNAPSHOT_FORMAT_VERSION` was raised and older
    versions remain readable; `docs/format.md` updated.
11. Docs site rebuilt from the tagged commit; `docs/stability.md` support table matches CI.

## Release candidate

`.github/workflows/release-candidate.yml` has read access to the contents and needs no secret.
It neither tags nor publishes anything. It packs `chronograph-core` and one sdist, then builds
every wheel from that sdist. Linux uses the official PyPA policy images and checks the policy
with `auditwheel show`. On musllinux, review the bundled GCC runtime and its separate
`auditwheel.cdx.json` bill of materials in the license review in item 5. Each build uses
the Rust version in `rust-toolchain.toml`.

On fresh runners, pip installs each wheel into an empty environment. Linux tries AlmaLinux 8
and Debian 11, or Alpine for musllinux. macOS and Windows x86_64 use older runner images;
Windows arm64 uses a second Windows 11 runner. Both builds of CPython 3.15 try the dual ABI
wheel. Every install runs `acceptance/test_public.py` and `examples/quickstart.py` in isolation.
The sdist gets the same checks in a slim Python container with Rust and a C compiler.

The final job checks the commit and file hashes, wheel tags, Python files and licenses against
the checkout, sizes and build paths in extensions. It runs `abi3audit --strict` on the Stable
ABI wheels and `twine check --strict` on the Python distributions. Only the combined artifact
has the checksums and the record of tools, images and sizes; job transfers expire after a day.

To try one platform locally, use a clean checkout with Python 3.11+, uv 0.14.0, rustup and
Docker on Linux. Start without `build/candidate` or `build/release-candidate`:

```sh
rustup toolchain install
python scripts/release_candidate.py source
python scripts/release_candidate.py check-source
python scripts/release_candidate.py build manylinux_2_28_x86_64
python scripts/release_candidate.py check manylinux_2_28_x86_64
```

For another native runner copy `build/candidate/source` from the same commit and use the
`platform` from the workflow for `build` and `check`. With all platform directories back
under `build/candidate`, `python scripts/release_candidate.py collect` makes the bundle.

**Owner only:** decide whether and when to release. Recheck both registry names (item 1),
configure PyPI trusted publishing for a separate publishing workflow, and review the tag and
release notes. After enabling publication of the core crate only, rerun the checks on the final
commit. `cargo publish --locked -p chronograph-core`, uploading the checked Python distributions
and creating a GitHub release are separate decisions, not steps of this workflow.
