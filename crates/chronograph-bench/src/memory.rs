//! Counting global allocator for live/peak heap bytes in the benchmark process.
//!
//! This is the only `unsafe` code in the workspace. It is confined to the benchmark binary
//! (never part of the library or the Python wheel), forwards every call unchanged to the
//! system allocator and only updates atomic counters. Audit notes: the `GlobalAlloc` contract
//! is upheld because all pointer/layout arguments are passed through verbatim to `System`,
//! which implements the same contract; the counters never touch the allocated memory.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// High-water mark of the whole process; never reset.
static PROCESS_PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(bytes: usize) {
    let now = LIVE.fetch_add(bytes, Relaxed) + bytes;
    PEAK.fetch_max(now, Relaxed);
    PROCESS_PEAK.fetch_max(now, Relaxed);
}

// SAFETY: every method delegates to `System` with the caller's arguments unchanged; see the
// module documentation.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded verbatim; the caller upholds `GlobalAlloc::alloc`'s contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as above.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by this allocator (i.e. by `System`) with `layout`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded verbatim; the caller upholds `GlobalAlloc::realloc`'s contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            LIVE.fetch_sub(layout.size(), Relaxed);
            grow(new_size);
        }
        p
    }
}

/// Currently allocated heap bytes (requested sizes, excluding allocator overhead).
pub fn live() -> usize {
    LIVE.load(Relaxed)
}

/// Peak of [`live`] since the last [`reset_peak`].
pub fn peak() -> usize {
    PEAK.load(Relaxed)
}

/// Peak of [`live`] over the whole process (setup and every cohort); [`reset_peak`] does not
/// affect it.
pub fn process_peak() -> usize {
    PROCESS_PEAK.load(Relaxed)
}

pub fn reset_peak() {
    PEAK.store(LIVE.load(Relaxed), Relaxed);
}

/// Heap bytes of a copy of `items`: the measured size of bookkeeping that stays live (an
/// approximation of the original, whose buffers may have grown larger than a copy's).
pub fn size_of_copy<T: Clone>(items: &[T]) -> usize {
    let before = live();
    let copy = items.to_vec();
    let size = live().saturating_sub(before);
    drop(copy);
    size
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_allocations_and_frees() {
        // Only meaningful when the counting allocator is the global allocator (bench binary).
        // Other tests are excluded by the lock; the slack absorbs the test harness's own small
        // allocations on its reporting thread.
        let _serial = crate::serial();
        const MIB: usize = 1 << 20;
        const SLACK: usize = 64 << 10;
        let before = super::live();
        let v: Vec<u8> = Vec::with_capacity(MIB);
        let during = super::live();
        assert!(during + SLACK >= before + MIB, "{before} -> {during}");
        assert!(super::peak() >= during);
        drop(v);
        let after = super::live();
        assert!(after <= before + SLACK, "{before} -> {after}");
    }

    #[test]
    fn process_peak_survives_cohort_resets() {
        let _serial = crate::serial();
        const MIB: usize = 1 << 20;
        // Readings are taken while the buffers are alive: the test runner may free memory
        // concurrently (e.g. thread-local state of the previous test's exiting thread), so
        // `live` before the allocation is not a stable baseline. The slack absorbs allocations
        // of other threads between an allocation and the reading.
        const SLACK: usize = 64 << 10;
        let large = std::hint::black_box(vec![1u8; 8 * MIB]); // an earlier, larger phase
        let during = super::live();
        drop(large);
        super::reset_peak();
        let small = std::hint::black_box(vec![1u8; MIB]);
        let cohort_peak = super::peak();
        drop(small);
        assert!(cohort_peak + 4 * MIB < during, "{cohort_peak} vs {during}");
        assert!(
            super::process_peak() + SLACK >= during,
            "{} < {during}",
            super::process_peak()
        );
        assert!(super::process_peak() >= cohort_peak);
    }
}
