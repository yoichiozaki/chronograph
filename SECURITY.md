# Security policy

## Supported versions

Chronograph 0.2 is unreleased; only the `main` branch receives fixes. Once releases exist, the
latest minor release receives security fixes (see [docs/stability.md](docs/stability.md)).

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting ("Report a vulnerability" under the
repository's **Security** tab) instead of a public issue. Include a minimal reproducer and the
affected version or commit. You will get an acknowledgement as soon as possible.

## Scope and design notes

- The library performs no network or process access and has no telemetry. The only file access
  is explicit: `chronograph.save` / `chronograph.load` (Python helpers) read and write the path
  they are given; `save` writes a temporary file next to it and renames it atomically.
- **Untrusted serialized data.** `Snapshot.from_bytes` / `load` validate every field (magic,
  version, flags, CRC-32, minimal varints, ordering, ranges, UTF-8) before building anything,
  bound every declared count by the remaining input before allocating, and never panic on
  malformed input (tested with every truncation and single-bit flip, crafted inputs and 20,000
  random inputs). Memory use is proportional to the input size, so cap the size of untrusted
  input. The CRC-32 detects corruption, not tampering: authenticate untrusted data separately
  (for example with an HMAC). Unpickling is a separate concern: never unpickle untrusted data,
  whatever it contains.
- `chronograph-core` forbids `unsafe` code; the Python bindings use PyO3's safe API only. The only
  `unsafe` code in the repository is the counting allocator of the benchmark binary
  (`crates/chronograph-bench/src/memory.rs`), which is never shipped.
- Node IDs supplied by users are hashed with the standard library's randomized SipHash to limit
  hash-flooding.
- Inputs are validated before any state changes; failing calls leave state untouched.
- Dependencies are pinned in `Cargo.lock` and `requirements-dev.txt`; CI uses actions pinned by
  commit SHA with a read-only token.
