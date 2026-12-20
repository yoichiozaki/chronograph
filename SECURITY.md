# Security policy

## Supported versions

Chronograph 0.1 is unreleased; only the `main` branch receives fixes.

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting ("Report a vulnerability" under the
repository's **Security** tab) instead of a public issue. Include a minimal reproducer and the
affected version or commit. You will get an acknowledgement as soon as possible.

## Scope and design notes

- The library performs no network, file or process access and has no telemetry.
- `chronograph-core` forbids `unsafe` code; the Python bindings use PyO3's safe API only. The only
  `unsafe` code in the repository is the counting allocator of the benchmark binary
  (`crates/chronograph-bench/src/memory.rs`), which is never shipped.
- Node IDs supplied by users are hashed with the standard library's randomized SipHash to limit
  hash-flooding.
- Inputs are validated before any state changes; failing calls leave state untouched.
- Dependencies are pinned in `Cargo.lock` and `requirements-dev.txt`; CI uses actions pinned by
  commit SHA with a read-only token.
