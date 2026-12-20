# Decision log

Short record of reversible decisions and their tradeoffs. Newest last.

1. **Names.** Python import name is `chronograph` (mandated). PyPI `chronograph` (1.0.1, 2021) and
   crates.io `chronograph` (0.1.2, 2025) belong to unrelated projects (checked 2026-12-20), so the
   local Python distribution is `chronograph-vg` and the crates are `chronograph-core`,
   `chronograph-python`, `chronograph-bench` and `chronograph-ext-example` (all unpublished,
   `publish = false`). A public name is still an open owner decision.
2. **Toolchain.** Rust pinned to 1.100.1 via `rust-toolchain.toml`; MSRV declared as 1.85 (edition
   2024 floor). PyO3 0.30.1 with `abi3-py311` produces one wheel per platform for CPython 3.11-3.13.
   maturin 1.16.x sets `PYO3_BUILD_EXTENSION_MODULE`, so native `cargo test` builds link normally and
   no `extension-module` feature is needed.
3. **Windows without MSVC.** This workstation has Visual Studio Build Tools 2026 without the VC++
   workload or Windows SDK, and installing them needs administrator rights. Local builds therefore use
   the user-level `1.100.1-x86_64-pc-windows-gnu` host toolchain (selected per process with
   `RUSTUP_TOOLCHAIN`) plus MinGW-w64 binutils (`dlltool`, `as`) from an existing user-level install.
   `scripts/verify.py` applies this automatically. MSVC builds are exercised by CI on GitHub-hosted
   runners.
4. **Remote repository.** The original mandate forbids remote actions; the owner explicitly authorized
   a public GitHub repository (`yoichiozaki/chronograph`), pushes, issues and GitHub Pages in the
   session request. No package is published to PyPI or crates.io.
5. **License.** No license file existed. The licensing decision is left to the owner; no license is
   asserted in package metadata.
