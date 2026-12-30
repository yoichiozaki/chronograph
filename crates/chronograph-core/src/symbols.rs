//! Lineage-wide interning of external node identifiers.
//!
//! Every lineage (all versions descending from one root) owns one symbol table. A handle, once
//! assigned to an identifier, means that identifier in every version of the lineage, including
//! siblings, so comparing handles within a lineage is comparing external IDs. Identifiers
//! introduced by dropped branches stay interned until the whole lineage is dropped; memory is
//! bounded by the number of distinct IDs that edits of the lineage ever introduced.
//!
//! Only an all-or-nothing edit that fails takes identifiers back. While a transaction runs, the
//! ones it interned are *tentative*: it holds [`Claims`] on them. If it succeeds they stay, and
//! they also stay once anybody else interned them outside a transaction. If it fails, an
//! identifier that no other transaction claims leaves the table, and its handle goes to the next
//! new one. No version can contain such a handle: versions take handles from `intern_many` only,
//! and what the failed transaction built is gone. The versions of a replay in a repository claim their
//! identifiers together until it is published (see `version::Tentative`). A caller that owns a whole lineage can also take
//! back everything that was interned since a [`Mark`] (see `savepoint`).
//!
//! Many identifiers are looked up and interned in batches, each under a lock of its own. In between,
//! a cancellation ([`crate::cancel`]) can end the work, and never while a lock is held.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};

pub(crate) type Handle = u32;
/// Reserved sentinel: never assigned to an identifier.
pub(crate) const NO_HANDLE: Handle = u32::MAX;
/// Usable handles are `0..MAX_HANDLES`.
pub(crate) const MAX_HANDLES: usize = u32::MAX as usize;

/// The key of the undirected edge between two handles: the smaller handle comes first. The public
/// order is another one, by ID (see [`crate::order::end_ids`]).
#[inline]
pub(crate) fn pair(a: Handle, b: Handle) -> (Handle, Handle) {
    if a <= b { (a, b) } else { (b, a) }
}

const CHUNK_BITS: u32 = 12;
const CHUNK: usize = 1 << CHUNK_BITS;

/// The most identifiers that are looked up or interned under one lock.
const BATCH: usize = 1 << 14;

type Chunk = Arc<[OnceLock<Arc<str>>]>;

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

/// Locks are taken in the order of the fields.
#[derive(Default)]
pub(crate) struct SymbolTable {
    index: RwLock<Index>,
    /// Locked for writing while a handle loses its identifier or gets another one, so that whoever
    /// holds the lock sees the same names in the table and in the directory.
    ranks: RwLock<RankCache>,
    /// Copy-on-write directory of fixed-size chunks; readers clone the `Arc` in `O(1)`.
    dir: RwLock<Arc<Vec<Chunk>>>,
}

#[derive(Default)]
struct Index {
    handles: HashMap<Arc<str>, Handle>,
    /// Every handle in use is below this one.
    next: usize,
    /// The handles below `next` that are not in use.
    vacant: BTreeSet<Handle>,
    /// Handles of tentative identifiers with the number of claims on them.
    tentative: HashMap<Handle, usize>,
}

/// Cached positions of handles in external-ID order (see [`SymbolTable::ranks`]).
#[derive(Default)]
struct RankCache {
    table: Option<Arc<[u32]>>,
    /// The table is right for the handles below this one.
    valid: usize,
    /// Those of them that have an identifier, by rank, once somebody asked for them.
    order: Option<Arc<[Handle]>>,
    /// How often handles lost their identifier or got another one.
    changes: u64,
}

impl RankCache {
    /// Notes that `h` changes its identifier.
    fn change(&mut self, h: Handle) {
        if (h as usize) < self.valid {
            self.valid = h as usize;
            self.order = None;
        }
        self.changes += 1;
    }
}

/// The rank of a handle without an identifier.
const UNRANKED: u32 = u32::MAX;

/// What a running transaction interned: one entry per claim (see the module documentation).
#[derive(Default)]
pub(crate) struct Claims(Vec<Handle>);

impl Claims {
    /// Takes over the claims of a nested transaction that succeeded.
    pub(crate) fn absorb(&mut self, nested: Claims) {
        self.0.extend(nested.0);
    }
}

/// A symbol table at one moment (see [`SymbolTable::restore`]).
pub(crate) struct Mark {
    next: usize,
    vacant: BTreeSet<Handle>,
    ranks: (Option<Arc<[u32]>>, usize),
}

/// An identifier to intern: borrowed text, or text that is shared already, which the table then
/// shares too.
pub(crate) trait Name: AsRef<str> {
    fn share(&self) -> Arc<str>;
}

impl Name for &str {
    fn share(&self) -> Arc<str> {
        Arc::from(*self)
    }
}

impl Name for Arc<str> {
    fn share(&self) -> Arc<str> {
        self.clone()
    }
}

/// Immutable, lock-free view of all handles interned when the view was taken.
#[derive(Clone)]
pub(crate) struct NamesView {
    dir: Arc<Vec<Chunk>>,
}

impl SymbolTable {
    pub(crate) fn lookup(&self, name: &str) -> Option<Handle> {
        read(&self.index).handles.get(name).copied()
    }

    /// [`SymbolTable::lookup`] for many names. They are resolved `&str`s, so no caller code runs
    /// while the lock is held.
    pub(crate) fn lookup_many(&self, names: &[&str]) -> Vec<Option<Handle>> {
        let mut out = Vec::with_capacity(names.len());
        for batch in names.chunks(BATCH) {
            cancel::poll_by(batch.len());
            let handles = &read(&self.index).handles;
            out.extend(batch.iter().map(|&n| handles.get(n).copied()));
        }
        out
    }

    /// Number of interned identifiers.
    pub(crate) fn len(&self) -> usize {
        read(&self.index).handles.len()
    }

    pub(crate) fn view(&self) -> NamesView {
        NamesView {
            dir: read(&self.dir).clone(),
        }
    }

    /// Positions of handles in the UTF-8 byte order of their identifiers, for at least the
    /// handles `0..needed` (which the caller's version was built from). Interning never changes
    /// the relative order of existing identifiers, so one table serves every version whose handles
    /// it covers, including versions of sibling branches. The longest table is cached per lineage.
    /// If it is too short, the result is `None` unless `compute` is set: then it is extended to
    /// the handles below `needed`, in `O(needed + k log needed)` for the `k` it lacks. Handles
    /// from `needed` on, which other branches interned, cost nothing.
    pub(crate) fn ranks(&self, needed: usize, compute: bool) -> Option<Arc<[u32]>> {
        let (table, valid, changes, names) = {
            let cache = read(&self.ranks);
            if cache.valid >= needed && cache.table.is_some() {
                return cache.table.clone();
            }
            if !compute {
                return None;
            }
            let table = cache.table.clone().unwrap_or_default();
            (table, cache.valid, cache.changes, self.view())
        };
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::RANK_SLOTS, needed);
        let ranks = extended_ranks(&table[..valid], needed, &names);
        // Other branches may use some of the handles below `needed`. If one of them has changed its
        // identifier meanwhile, the table is right for the caller's version only.
        let mut cache = write(&self.ranks);
        if cache.changes == changes && cache.valid < needed {
            cache.table = Some(ranks.clone());
            cache.valid = needed;
            cache.order = None;
        }
        Some(ranks)
    }

    /// The handles below `needed` in the order of their identifiers, to be walked by whoever may
    /// stop early: those that the rank table has, and the later ones, each with its place among the
    /// former. (The former can have others too, from `needed` on.) The table is extended only if it
    /// lacks many, so a version with `k` new identifiers costs `O(k log needed)`.
    pub(crate) fn ordered(&self, needed: usize) -> (Arc<[Handle]>, Vec<(usize, Handle)>) {
        let valid = read(&self.ranks).valid;
        if needed.saturating_sub(valid) > valid / 16 + 64 {
            self.ranks(needed, true);
        }
        let (table, valid, changes, order, names) = {
            let cache = read(&self.ranks);
            let table = cache.table.clone().unwrap_or_default();
            let order = cache.order.clone();
            (table, cache.valid, cache.changes, order, self.view())
        };
        let order = order.unwrap_or_else(|| {
            cancel::poll_by(valid / 16);
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::HANDLES_ORDERED, valid);
            let order: Arc<[Handle]> = by_rank(&table[..valid]).into();
            let mut cache = write(&self.ranks);
            if cache.changes == changes && cache.valid == valid {
                cache.order = Some(order.clone());
            }
            order
        });
        let late = valid as Handle..needed.max(valid) as Handle;
        let mut late: Vec<Handle> = late.filter(|&h| names.is_named(h)).collect();
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::HANDLES_ORDERED, late.len());
        cancel::sort_by(&mut late, |&a, &b| names.get(a).cmp(names.get(b)));
        let place = |h: Handle| order.partition_point(|&k| names.get(k) < names.get(h));
        let late = late.into_iter().map(|h| (place(h), h)).collect();
        (order, late)
    }

    /// Interns `names`, all different and in order, as the handles `0..names.len()` of a table that
    /// has never had an identifier; `false` for any other table, which stays as it is. A caller that
    /// has a map from the names to their positions saves the hashing. The names need no sort for
    /// their ranks either.
    pub(crate) fn intern_first(
        &self,
        names: &[Arc<str>],
        positions: Option<HashMap<Arc<str>, Handle>>,
    ) -> bool {
        let ticker = Ticker::new();
        debug_assert!(names.is_sorted_by(|a, b| a < b) && names.len() <= MAX_HANDLES);
        if read(&self.index).next > 0 {
            return false;
        }
        let positions = positions.unwrap_or_else(|| {
            let entries = names.iter().cloned().zip(0..);
            entries.inspect(|_| ticker.tick()).collect()
        });
        let mut index = write(&self.index);
        if index.next > 0 {
            return false;
        }
        index.next = names.len();
        index.handles = positions;
        debug_assert_eq!(index.handles.len(), names.len());
        if index.handles.capacity() > 3 * names.len() {
            index.handles.shrink_to_fit();
        }
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::RANK_SLOTS, names.len());
        *write(&self.ranks) = RankCache {
            table: Some((0..names.len() as u32).collect()),
            valid: names.len(),
            order: None,
            changes: 0,
        };
        let slot =
            |name: Option<&Arc<str>>| name.cloned().map_or_else(OnceLock::new, OnceLock::from);
        let chunk = |names: &[Arc<str>]| (0..CHUNK).map(|i| slot(names.get(i))).collect();
        *write(&self.dir) = Arc::new(names.chunks(CHUNK).map(chunk).collect());
        true
    }

    /// The table as it is now, for [`SymbolTable::restore`]; not while a transaction runs.
    pub(crate) fn mark(&self) -> Mark {
        let index = read(&self.index);
        debug_assert!(index.tentative.is_empty(), "a transaction is running");
        let ranks = read(&self.ranks);
        Mark {
            next: index.next,
            vacant: index.vacant.clone(),
            ranks: (ranks.table.clone(), ranks.valid),
        }
    }

    /// Forgets every identifier interned since `mark`, whose handles go to the next new ones. Only
    /// for a caller that knows that no version, workspace or index holds one of these handles any
    /// more; views from before stay valid. The cost is that of [`SymbolTable::release`].
    pub(crate) fn restore(&self, mark: Mark) {
        let index = &mut *write(&self.index);
        let mut ranks = write(&self.ranks);
        let mut dir = write(&self.dir);
        let assigned = mark.vacant.iter().copied();
        let assigned = assigned.chain(mark.next as Handle..index.next as Handle);
        let assigned: Vec<Handle> = assigned.filter(|h| !index.vacant.contains(h)).collect();
        index.forget(&assigned, &mut ranks, &mut dir);
        debug_assert_eq!((index.next, &index.vacant), (mark.next, &mark.vacant));
        // The identifiers that the table ranked at the time of the mark are the same again.
        (ranks.table, ranks.valid) = mark.ranks;
        ranks.order = None;
    }

    /// Interns all names (existing names keep their handle); with `claims`, for a transaction that
    /// may yet fail. Callers validate capacity first, so the error path only guards against
    /// pathological growth. The chunk directory is grown at most once per chunk. The names are
    /// resolved strings, so no caller code runs while the index is locked.
    pub(crate) fn intern_many<N: Name>(
        &self,
        names: &[N],
        mut claims: Option<&mut Claims>,
    ) -> Result<Vec<Handle>> {
        {
            let mut index = write(&self.index);
            if index.handles.is_empty() {
                index.handles.reserve(names.len());
            }
        }
        let mut out = Vec::with_capacity(names.len());
        for batch in names.chunks(BATCH) {
            cancel::poll_by(batch.len());
            self.intern_batch(batch, claims.as_deref_mut(), &mut out)?;
        }
        Ok(out)
    }

    fn intern_batch<N: Name>(
        &self,
        names: &[N],
        mut claims: Option<&mut Claims>,
        out: &mut Vec<Handle>,
    ) -> Result<()> {
        let mut index = write(&self.index);
        let index = &mut *index;
        let mut ranks = None;
        let mut dir: Option<Arc<Vec<Chunk>>> = None;
        for name in names {
            if let Some(&h) = index.handles.get(name.as_ref()) {
                if !index.tentative.is_empty() {
                    index.intern_again(h, claims.as_deref_mut());
                }
                out.push(h);
                continue;
            }
            if index.handles.len() >= MAX_HANDLES {
                return Err(Error::CapacityExceeded);
            }
            let h = match index.vacant.pop_first() {
                Some(h) => {
                    let ranks = ranks.get_or_insert_with(|| write(&self.ranks));
                    ranks.change(h);
                    h
                }
                None => {
                    index.next += 1;
                    (index.next - 1) as Handle
                }
            };
            let chunk = (h >> CHUNK_BITS) as usize;
            if dir.as_ref().is_none_or(|d| d.len() <= chunk) {
                dir = Some(self.directory_covering(chunk));
            }
            let arc = name.share();
            let slots = &dir.as_ref().expect("directory covers the chunk")[chunk];
            let fresh = slots[h as usize & (CHUNK - 1)].set(arc.clone()).is_ok();
            debug_assert!(fresh, "handle published twice");
            index.handles.insert(arc, h);
            if let Some(claims) = &mut claims {
                index.tentative.insert(h, 1);
                claims.0.push(h);
            }
            out.push(h);
        }
        Ok(())
    }

    /// Ends a successful transaction: its identifiers are interned for good.
    pub(crate) fn keep(&self, claims: Claims) {
        if claims.0.is_empty() {
            return;
        }
        let index = &mut *write(&self.index);
        for h in claims.0 {
            index.tentative.remove(&h);
        }
        index.shrink();
    }

    /// Ends a failed transaction, of whose versions and working states none is left: takes back
    /// the identifiers that only it interned. `O(k log k)` for `k` claims, plus a copy of every
    /// chunk of the directory that holds one of them and that a view still uses.
    pub(crate) fn release(&self, claims: Claims) {
        if claims.0.is_empty() {
            return;
        }
        let index = &mut *write(&self.index);
        let mut ranks = write(&self.ranks);
        let mut dir = write(&self.dir);
        let mut unclaimed = Vec::new();
        for h in claims.0 {
            // Without an entry, someone else interned the identifier for good.
            if let Some(count) = index.tentative.get_mut(&h) {
                *count -= 1;
                if *count == 0 {
                    index.tentative.remove(&h);
                    unclaimed.push(h);
                }
            }
        }
        index.forget(&unclaimed, &mut ranks, &mut dir);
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

impl Index {
    /// Notes that the identifier of `h`, perhaps a tentative one, was interned once more.
    fn intern_again(&mut self, h: Handle, claims: Option<&mut Claims>) {
        let Some(claims) = claims else {
            // Outside a transaction: it stays, whatever becomes of those that claim it.
            self.tentative.remove(&h);
            return;
        };
        if let Some(count) = self.tentative.get_mut(&h) {
            *count += 1;
            claims.0.push(h);
        }
    }

    /// Takes the identifiers of the handles `gone`, all of them in use, out of the table. A chunk of
    /// the directory that a view still uses is copied first.
    fn forget(&mut self, gone: &[Handle], ranks: &mut RankCache, dir: &mut Arc<Vec<Chunk>>) {
        for &h in gone {
            let slots = Arc::make_mut(&mut Arc::make_mut(dir)[(h >> CHUNK_BITS) as usize]);
            let name = slots[h as usize & (CHUNK - 1)].take();
            self.handles
                .remove(&*name.expect("a handle in use has an identifier"));
            self.vacant.insert(h);
            ranks.change(h);
        }
        while self
            .vacant
            .last()
            .is_some_and(|&h| h as usize + 1 == self.next)
        {
            self.vacant.pop_last();
            self.next -= 1;
        }
        // Handles from the end on get their next identifiers without notice (see `intern_many`), and
        // the table may cover vacant ones: another transaction can have ranked them meanwhile.
        ranks.valid = ranks.valid.min(self.next);
        let chunks = self.next.div_ceil(CHUNK);
        if chunks < dir.len() {
            Arc::make_mut(dir).truncate(chunks);
        }
        self.shrink();
    }

    /// Frees the memory of large maps that a transaction filled and left (almost) empty.
    fn shrink(&mut self) {
        fn spare<K, V>(map: &HashMap<K, V>) -> bool {
            map.capacity() > 1024 && map.capacity() / 8 > map.len()
        }
        if spare(&self.tentative) {
            self.tentative.shrink_to_fit();
        }
        if spare(&self.handles) {
            self.handles.shrink_to_fit();
        }
    }
}

/// The handles `0..ranks.len()` that have an identifier, by rank. Ranks may have gaps, where a longer
/// table was cut.
fn by_rank(ranks: &[u32]) -> Vec<Handle> {
    let ranked = ranks.iter().filter(|&&rank| rank != UNRANKED);
    let mut known = vec![NO_HANDLE; ranked.max().map_or(0, |&rank| rank as usize + 1)];
    for (h, &rank) in ranks.iter().enumerate() {
        if rank != UNRANKED {
            known[rank as usize] = h as Handle;
        }
    }
    known.retain(|&h| h != NO_HANDLE);
    known
}

/// The rank table of the handles `0..needed`, given the ranks of the first of them.
fn extended_ranks(ranks: &[u32], needed: usize, names: &NamesView) -> Arc<[u32]> {
    let ticker = Ticker::new();
    let known = by_rank(ranks);
    let mut added: Vec<Handle> = (ranks.len() as Handle..needed as Handle)
        .filter(|&h| names.is_named(h))
        .collect();
    cancel::sort_by(&mut added, |&a, &b| names.get(a).cmp(names.get(b)));
    let mut out = vec![UNRANKED; needed];
    let mut rank = 0;
    let mut place = |h: Handle| {
        out[h as usize] = rank;
        rank += 1;
    };
    let mut rest = &known[..];
    for h in added {
        ticker.tick();
        let smaller = rest.partition_point(|&k| names.get(k) < names.get(h));
        rest[..smaller].iter().copied().for_each(&mut place);
        rest = &rest[smaller..];
        place(h);
    }
    rest.iter().copied().for_each(place);
    out.into()
}

impl NamesView {
    /// Whether `h` had an identifier when the view was taken (or has got one since).
    fn is_named(&self, h: Handle) -> bool {
        self.dir
            .get((h >> CHUNK_BITS) as usize)
            .is_some_and(|slots| slots[h as usize & (CHUNK - 1)].get().is_some())
    }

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
        let hs = t.intern_many(&["b", "a", "b"], None).unwrap();
        assert_eq!(hs, vec![0, 1, 0]);
        let view = t.view();
        assert_eq!(view.get(0), "b");
        let many: Vec<String> = (0..10_000).map(|i| format!("n{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let handles = t.intern_many(&many, None).unwrap();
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
    fn released_identifiers_are_freed_and_their_handles_reused() {
        let t = SymbolTable::default();
        t.intern_many(&["a", "b"], None).unwrap();
        // More than one chunk of identifiers, all of them tentative.
        let many: Vec<String> = (0..2 * CHUNK).map(|i| format!("n{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let mut claims = Claims::default();
        let handles = t.intern_many(&many, Some(&mut claims)).unwrap();
        let old = t.view();
        let name = Arc::downgrade(&old.arc(handles[CHUNK]));
        t.release(claims);
        assert_eq!((t.len(), t.lookup("n0"), t.lookup("b")), (2, None, Some(1)));
        assert_eq!(t.view().dir.len(), 1);
        // A view taken before keeps the names it covers; without it they are gone.
        assert_eq!(old.get(handles[CHUNK]), many[CHUNK]);
        drop(old);
        assert!(name.upgrade().is_none());
        // Holes are filled from the lowest handle on, then the table grows.
        let mut claims = Claims::default();
        t.intern_many(&["c", "d"], Some(&mut claims)).unwrap();
        t.intern_many(&["e"], None).unwrap();
        t.release(claims);
        assert_eq!(
            t.intern_many(&["x", "e", "y", "z"], None),
            Ok(vec![2, 4, 3, 5])
        );
        assert_eq!(
            ["x", "y", "e", "z"].map(|n| t.view().get(t.lookup(n).unwrap()).len()),
            [1; 4]
        );
    }

    #[test]
    fn an_identifier_stays_while_a_claim_is_left_and_for_good_once_kept() {
        let t = SymbolTable::default();
        let claim = |names: &[&str]| {
            let mut claims = Claims::default();
            t.intern_many(names, Some(&mut claims)).unwrap();
            claims
        };
        // Two transactions intern the same identifier; the last one to fail takes it back.
        let (x, y) = (claim(&["both", "both"]), claim(&["both"]));
        t.release(x);
        assert_eq!(t.lookup("both"), Some(0));
        t.release(y);
        assert_eq!(t.lookup("both"), None);
        // If one of them succeeds, or it is interned outside a transaction, it stays.
        let (x, y) = (claim(&["kept"]), claim(&["kept"]));
        t.keep(x);
        t.release(y);
        let z = claim(&["plain"]);
        t.intern_many(&["plain"], None).unwrap();
        t.release(z);
        t.release(claim(&["kept", "plain"]));
        assert_eq!(
            (t.lookup("kept"), t.lookup("plain"), t.len()),
            (Some(0), Some(1), 2)
        );
        assert!(read(&t.index).tentative.is_empty());
    }

    #[test]
    fn a_table_returns_to_its_mark_with_the_holes_it_had() {
        let t = SymbolTable::default();
        t.intern_many(&["a", "b"], None).unwrap();
        let mut claims = Claims::default();
        t.intern_many(&["c", "d"], Some(&mut claims)).unwrap();
        t.intern_many(&["e"], None).unwrap();
        t.release(claims);
        let (ranks, view) = (t.ranks(5, true).unwrap(), t.view());
        let mark = t.mark();
        // The attempt fills the two holes and more than a chunk behind them.
        t.intern_many(&["x"], None).unwrap();
        let many: Vec<String> = (0..CHUNK).map(|i| format!("n{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let mut claims = Claims::default();
        t.intern_many(&many, Some(&mut claims)).unwrap();
        t.keep(claims);
        t.ranks(CHUNK, true).unwrap();
        t.restore(mark);
        assert_eq!((t.len(), t.lookup("x"), t.lookup("e")), (3, None, Some(4)));
        assert!(Arc::ptr_eq(&t.ranks(5, false).unwrap(), &ranks));
        assert!(t.ranks(6, false).is_none());
        assert_eq!((view.get(4), t.view().dir.len()), ("e", 1));
        assert_eq!(t.intern_many(&["p", "q", "r"], None), Ok(vec![2, 3, 5]));
    }

    #[test]
    fn rank_tables_follow_handles_that_change_their_identifier() {
        let t = SymbolTable::default();
        t.intern_many(&["m", "a"], None).unwrap();
        let mut claims = Claims::default();
        t.intern_many(&["b", "z"], Some(&mut claims)).unwrap();
        t.intern_many(&["k"], None).unwrap();
        assert_eq!(&t.ranks(5, true).unwrap()[..], &[3, 0, 1, 4, 2]);
        t.release(claims);
        // The table still holds for the first two handles, and no longer for the others.
        assert!(t.ranks(2, false).is_some() && t.ranks(3, false).is_none());
        let r = t.ranks(5, true).unwrap();
        assert_eq!((r[0], r[1], r[4]), (2, 0, 1));
        // Handles 2 and 3 get other names than those the first table ranked.
        t.intern_many(&["zz", "0"], None).unwrap();
        assert!(t.ranks(3, false).is_none());
        assert_eq!(&t.ranks(5, true).unwrap()[..], &[3, 1, 4, 0, 2]);
    }

    #[test]
    fn a_rank_table_ends_with_the_handles_in_use() {
        let t = SymbolTable::default();
        let claim = |name: &str| {
            let mut claims = Claims::default();
            t.intern_many(&[name], Some(&mut claims)).unwrap();
            claims
        };
        t.intern_many(&["m"], None).unwrap();
        // Of two transactions, the first fails while the second goes on and orders its neighbors.
        let (first, second) = (claim("x"), claim("y"));
        t.release(first);
        assert_eq!(&t.ranks(3, true).unwrap()[..], &[0, UNRANKED, 1]);
        // Its failure leaves both handles behind the end, which grows over them again.
        t.release(second);
        assert_eq!(t.intern_many(&["b", "a"], None), Ok(vec![1, 2]));
        assert!(t.ranks(2, false).is_none());
        assert_eq!(&t.ranks(3, true).unwrap()[..], &[2, 1, 0]);
    }

    #[test]
    fn ranks_follow_byte_order_and_are_cached_until_they_are_too_short() {
        let t = SymbolTable::default();
        assert!(t.ranks(0, false).is_none());
        // Interning order differs from byte order; "Z" < "a" < "aa" < "b" < "é" in UTF-8 bytes.
        t.intern_many(&["b", "é", "a", "Z", "aa"], None).unwrap();
        assert!(t.ranks(5, false).is_none());
        let r = t.ranks(5, true).unwrap();
        assert_eq!(&r[..], &[3, 4, 1, 0, 2]);
        let again = t.ranks(3, false).unwrap();
        assert!(Arc::ptr_eq(&r, &again), "a covering table is reused");
        t.intern_many(&["ab"], None).unwrap();
        // The cached table still covers versions that use only the first five handles.
        assert!(Arc::ptr_eq(&t.ranks(5, false).unwrap(), &r));
        assert!(t.ranks(6, false).is_none());
        let grown = t.ranks(6, true).unwrap();
        assert_eq!(&grown[..], &[4, 5, 1, 0, 2, 3]);
        assert!(Arc::ptr_eq(&t.ranks(6, false).unwrap(), &grown));
    }

    #[test]
    fn a_rank_table_grown_in_steps_equals_a_sort_of_the_same_handles() {
        let names: Vec<String> = (0..500u32)
            .map(|i| format!("{:x}", i.wrapping_mul(2_654_435_761) >> (i % 9)))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        // Interned in an order unrelated to the IDs.
        let names: Vec<&str> = (0..names.len())
            .map(|i| names[i * 101 % names.len()].as_str())
            .collect();
        assert_ne!(names.len() % 101, 0);
        let t = SymbolTable::default();
        t.intern_many(&names, None).unwrap();
        for needed in [1, 2, 7, 60, 61, 200, names.len()] {
            let mut order: Vec<usize> = (0..needed).collect();
            order.sort_by_key(|&h| names[h]);
            let mut expected = vec![0u32; needed];
            for (rank, h) in order.into_iter().enumerate() {
                expected[h] = rank as u32;
            }
            assert_eq!(&t.ranks(needed, true).unwrap()[..], expected);
        }
    }
}
