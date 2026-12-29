//! 64-bit FNV-1a: a fixed hash function for bytes, the same in every process and on every platform.
//! Its values decide how stored trees look, and so what the counters of copied nodes say.

/// The state before the first byte, which is the hash of nothing.
pub(crate) const EMPTY: u64 = 0xcbf2_9ce4_8422_2325;

/// The state after `bytes`, which follow what `state` has seen.
#[inline]
pub(crate) fn extend(mut state: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        state = (state ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    state
}
