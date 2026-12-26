//! Lineage-wide interning of external node identifiers.
//!
//! Every lineage (all versions descending from one root) owns one append-only symbol table.
//! A handle, once assigned to an identifier, means that identifier in every version of the
//! lineage, including siblings, so comparing handles within a lineage is comparing external
//! IDs. Handles are never recycled while anything can refer to them. Identifiers introduced by
//! dropped branches stay interned until the whole lineage is dropped; memory is bounded by the
//! number of distinct IDs ever introduced in the lineage. The exception is a failed attempt that
//! its caller takes back completely (see `savepoint`).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::error::{Error, Result};

pub(crate) type Handle = u32;
/// Reserved sentinel: never assigned to an identifier.
pub(crate) const NO_HANDLE: Handle = u32::MAX;
/// Usable handles are `0..MAX_HANDLES`.
pub(crate) const MAX_HANDLES: usize = u32::MAX as usize;

const CHUNK_BITS: u32 = 12;
const CHUNK: usize = 1 << CHUNK_BITS;

type Chunk = Arc<[OnceLock<Arc<str>>]>;

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub(crate) struct SymbolTable {
    /// Copy-on-write directory of fixed-size chunks; readers clone the `Arc` in `O(1)`.
    dir: RwLock<Arc<Vec<Chunk>>>,
    index: RwLock<HashMap<Arc<str>, Handle>>,
    /// Cached positions of handles in external-ID order (see [`SymbolTable::ranks`]).
    ranks: RwLock<Option<Arc<[u32]>>>,
}

/// A symbol table at one moment (see [`SymbolTable::restore`]).
pub(crate) struct Mark {
    len: usize,
    capacity: usize,
    dir: Arc<Vec<Chunk>>,
    ranks: Option<Arc<[u32]>>,
}

/// Immutable, lock-free view of all handles interned when the view was taken.
#[derive(Clone)]
pub(crate) struct NamesView {
    dir: Arc<Vec<Chunk>>,
}

impl SymbolTable {
    pub(crate) fn lookup(&self, name: &str) -> Option<Handle> {
        read(&self.index).get(name).copied()
    }

    /// [`SymbolTable::lookup`] for many names under one read lock. The names are resolved
    /// `&str`s, so no caller code runs while the lock is held.
    pub(crate) fn lookup_many(&self, names: &[&str]) -> Vec<Option<Handle>> {
        let index = read(&self.index);
        names.iter().map(|&n| index.get(n).copied()).collect()
    }

    pub(crate) fn len(&self) -> usize {
        read(&self.index).len()
    }

    pub(crate) fn view(&self) -> NamesView {
        NamesView {
            dir: read(&self.dir).clone(),
        }
    }

    /// Position of every handle in the UTF-8 byte order of its identifier, covering at least
    /// handles `0..needed`. Interning appends handles but never changes the relative order of
    /// existing identifiers, so one table serves every version whose handles it covers,
    /// including versions of sibling branches. The table is cached per lineage; when it is
    /// missing or too short it is recomputed in `O(n log n)` if `compute` is set, and `None`
    /// is returned otherwise.
    pub(crate) fn ranks(&self, needed: usize, compute: bool) -> Option<Arc<[u32]>> {
        if let Some(r) = read(&self.ranks).as_ref().filter(|r| r.len() >= needed) {
            return Some(r.clone());
        }
        if !compute {
            return None;
        }
        // `intern_many` publishes every handle below the index length before releasing the
        // index lock, so the view taken afterwards resolves all of them.
        let len = self.len();
        let view = self.view();
        let mut order: Vec<Handle> = (0..len as Handle).collect();
        order.sort_unstable_by(|&a, &b| view.get(a).cmp(view.get(b)));
        let mut ranks = vec![0u32; len];
        for (pos, &h) in order.iter().enumerate() {
            ranks[h as usize] = pos as u32;
        }
        let ranks: Arc<[u32]> = ranks.into();
        let mut cached = write(&self.ranks);
        if cached.as_ref().is_none_or(|cur| cur.len() < ranks.len()) {
            *cached = Some(ranks.clone());
        }
        Some(ranks)
    }

    /// The table as it is now, for [`SymbolTable::restore`]. `O(1)`.
    pub(crate) fn mark(&self) -> Mark {
        let index = read(&self.index);
        Mark {
            len: index.len(),
            capacity: index.capacity(),
            dir: read(&self.dir).clone(),
            ranks: read(&self.ranks).clone(),
        }
    }

    /// Forgets every name interned since `mark`, whose handles go to the next new names. Only for
    /// a caller that knows that no version, workspace or index holds one of these handles any
    /// more; views from before stay valid. `O(forgotten names + chunks of the table)`.
    pub(crate) fn restore(&self, mark: Mark) {
        let mut index = write(&self.index);
        if index.len() > mark.len {
            let names = self.view();
            for h in mark.len..index.len() {
                index.remove(names.get(h as Handle));
            }
            index.shrink_to(mark.capacity);
            let mut dir = Vec::clone(&mark.dir);
            // Slots are written once, so a chunk that keeps some of its names is replaced.
            if let Some(chunk) = dir.get_mut(mark.len >> CHUNK_BITS) {
                let kept = mark.len & (CHUNK - 1);
                *chunk = (0..CHUNK)
                    .map(|i| match chunk[i].get() {
                        Some(name) if i < kept => OnceLock::from(name.clone()),
                        _ => OnceLock::new(),
                    })
                    .collect();
            }
            *write(&self.dir) = Arc::new(dir);
        }
        *write(&self.ranks) = mark.ranks;
    }

    /// Interns all names (existing names keep their handle). Callers validate capacity first,
    /// so the error path only guards against pathological growth. Each name is hashed once
    /// when it is new; the chunk directory is grown at most once per chunk. The names are
    /// resolved `&str`s, so no caller code runs while the index is locked.
    pub(crate) fn intern_many(&self, names: &[&str]) -> Result<Vec<Handle>> {
        let mut index = write(&self.index);
        let mut out = Vec::with_capacity(names.len());
        let mut dir: Option<Arc<Vec<Chunk>>> = None;
        for &name in names {
            if let Some(&h) = index.get(name) {
                out.push(h);
                continue;
            }
            let n = index.len();
            if n >= MAX_HANDLES {
                return Err(Error::CapacityExceeded);
            }
            let chunk = n >> CHUNK_BITS;
            if dir.as_ref().is_none_or(|d| d.len() <= chunk) {
                dir = Some(self.directory_covering(chunk));
            }
            let arc: Arc<str> = Arc::from(name);
            let slots = &dir.as_ref().expect("directory covers the chunk")[chunk];
            let fresh = slots[n & (CHUNK - 1)].set(arc.clone()).is_ok();
            debug_assert!(fresh, "handle published twice");
            index.insert(arc, n as Handle);
            out.push(n as Handle);
        }
        Ok(out)
    }

    /// The current chunk directory, grown (copy-on-write) to cover `chunk` if necessary.
    fn directory_covering(&self, chunk: usize) -> Arc<Vec<Chunk>> {
        {
            let dir = read(&self.dir);
            if dir.len() > chunk {
                return dir.clone();
            }
        }
        let mut dir = write(&self.dir);
        if dir.len() <= chunk {
            let mut grown = Vec::with_capacity(chunk + 1);
            grown.extend(dir.iter().cloned());
            while grown.len() <= chunk {
                grown.push((0..CHUNK).map(|_| OnceLock::new()).collect());
            }
            *dir = Arc::new(grown);
        }
        dir.clone()
    }
}

impl NamesView {
    /// External identifier of `h`. Every handle stored in a version was interned before the
    /// version existed, so views taken from that version always contain it.
    #[inline]
    pub(crate) fn get(&self, h: Handle) -> &str {
        match self.dir[(h >> CHUNK_BITS) as usize][h as usize & (CHUNK - 1)].get() {
            Some(s) => s,
            None => unreachable!("handle {h} used before it was interned"),
        }
    }

    #[inline]
    pub(crate) fn arc(&self, h: Handle) -> Arc<str> {
        match self.dir[(h >> CHUNK_BITS) as usize][h as usize & (CHUNK - 1)].get() {
            Some(s) => s.clone(),
            None => unreachable!("handle {h} used before it was interned"),
        }
    }

    /// [`NamesView::arc`] without the clone.
    #[inline]
    pub(crate) fn arc_ref(&self, h: Handle) -> &Arc<str> {
        match self.dir[(h >> CHUNK_BITS) as usize][h as usize & (CHUNK - 1)].get() {
            Some(s) => s,
            None => unreachable!("handle {h} used before it was interned"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_stable_and_views_are_snapshots() {
        let t = SymbolTable::default();
        let hs = t.intern_many(&["b", "a", "b"]).unwrap();
        assert_eq!(hs, vec![0, 1, 0]);
        let view = t.view();
        assert_eq!(view.get(0), "b");
        let many: Vec<String> = (0..10_000).map(|i| format!("n{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let handles = t.intern_many(&many).unwrap();
        assert_eq!(handles[9_999], 10_001);
        let view2 = t.view();
        assert_eq!(view2.get(10_001), "n9999");
        assert_eq!(t.lookup("n5"), Some(7));
        assert_eq!(t.lookup("zzz"), None);
        assert_eq!(t.len(), 10_002);
        // Old views keep working for the handles they cover.
        assert_eq!(view.get(1), "a");
    }

    #[test]
    fn ranks_follow_byte_order_and_are_cached_until_they_are_too_short() {
        let t = SymbolTable::default();
        assert!(t.ranks(0, false).is_none());
        // Interning order differs from byte order; "Z" < "a" < "aa" < "b" < "é" in UTF-8 bytes.
        t.intern_many(&["b", "é", "a", "Z", "aa"]).unwrap();
        assert!(t.ranks(5, false).is_none());
        let r = t.ranks(5, true).unwrap();
        assert_eq!(&r[..], &[3, 4, 1, 0, 2]);
        let again = t.ranks(3, false).unwrap();
        assert!(Arc::ptr_eq(&r, &again), "a covering table is reused");
        t.intern_many(&["ab"]).unwrap();
        // The cached table still covers versions that use only the first five handles.
        assert!(Arc::ptr_eq(&t.ranks(5, false).unwrap(), &r));
        assert!(t.ranks(6, false).is_none());
        let grown = t.ranks(6, true).unwrap();
        assert_eq!(&grown[..], &[4, 5, 1, 0, 2, 3]);
        assert!(Arc::ptr_eq(&t.ranks(6, false).unwrap(), &grown));
    }
}
