# Release checklist

A release is a pull request that says so, a [candidate](#release-candidate) of its last commit, and the
[upload](#publishing) of what that has checked. Before the upload:

1. **Decided** (on 2026-12-21 under the owner's delegation): the license is MIT OR
   Apache-2.0 ([decision 36](decisions.md)) and the registry names are `chronograph-vg` on PyPI and
   `chronograph-core` on crates.io ([decision 37](decisions.md)). No other crate can be published
   (`publish` in its manifest). The directory of the crate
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
7. Version bumped consistently in `Cargo.toml` (workspace) and `pyproject.toml`; its section in
   `CHANGELOG.md` has a date, and an introduction that is also the text of the release on GitHub.
   The quick profile compares every manifest, the changelog and the places where the
   documentation names the current version. `scripts/release_ready.py` names the pages that do not say yet
   that there is a release.
8. **Release candidate** has passed for the last commit of the pull request. Review the
   [wheel matrix](stability.md#supported-platforms) in its `provenance.json`.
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

## Publishing

**A version cannot be taken back.** A registry never takes the same version twice; it can only hide one (*yank*). So whether
and when there is a release is for the owner to decide, and
`.github/workflows/publish.yml` asks for an approval before each upload ([decision 139](decisions.md)).

```sh
gh workflow run release-candidate.yml --ref BRANCH     # the branch of the pull request; its ID is RUN below
gh pr merge --merge                                    # a merge commit, so that the commit of the candidate is in main (keep the branch)
gh workflow run publish.yml -f candidate=RUN           # checks everything and uploads nothing
gh workflow run publish.yml -f candidate=RUN -f to="PyPI and crates.io"
```

The first job can only read. It goes on if the run is a candidate that has passed, its commit is in `main`, every file has the
checksum with which it was checked, the pages speak of a release, and both environments ask the owner. Then *Review
deployments* on the page of the run approves the uploads. After them the workflow makes the release on GitHub, with the
tag, the checksums and the provenance. If an upload was interrupted, start it again: it asks both registries which files they have.
GitHub lets a workflow set a tag on a commit that has changed workflows only while a branch points at it, so delete the branch of the pull
request after the release and not before. If that job is refused all the same, its files are in the artifact `rest` of the run:

```sh
gh run download PUBLISH_RUN -n rest -D rest
gh release create v0.5.0 --target COMMIT --title "Chronograph 0.5.0" --notes-file rest/notes.md rest/SHA256SUMS rest/provenance.json
```

**What the owner has to set up once:**

1. **PyPI** ([trusted publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/), no token): log in, open
   <https://pypi.org/manage/account/publishing/> and add a pending publisher for GitHub with the project name `chronograph-vg`, the
   owner `yoichiozaki`, the repository `chronograph`, the workflow `publish.yml` and the environment `pypi`. That
   reserves nothing: the name belongs to whoever uploads first.
2. **crates.io**, whose first version needs a token: log in with GitHub, confirm the email address in the settings, and
   make a token at <https://crates.io/settings/tokens/new> with the scope `publish-new`, the crate `chronograph-core` and an expiry of a few
   days. `gh secret set CARGO_REGISTRY_TOKEN --env crates-io` asks for it.
3. After the first version, add `publish.yml` with the environment `crates-io` under *Trusted Publishing* in the settings of the
   crate, delete the token there and the secret here. The workflow needs neither then.

Both environments exist, with the owner as the reviewer and `main` as the only branch.

**While it runs:** every stage waits for a free runner. GitHub limits the jobs of an account, not those of a repository, so another
repository can keep the upload waiting for hours.

**After it:**

1. Install the version from both registries into empty environments (`pip install chronograph-vg==VERSION`, `cargo add chronograph-core@VERSION`),
   run `acceptance/test_public.py` with it, and look at its pages there and on docs.rs.
2. Write the runs and the results into `STATUS.md`, and delete the branch of the pull request.
3. The next change of the library raises the version in `Cargo.toml` and `pyproject.toml` and begins a section for it in the changelog,
   without a date yet. Otherwise a build of `main` would call itself the version that is published.
