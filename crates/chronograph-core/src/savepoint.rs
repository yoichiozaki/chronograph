//! Taking back what a failed attempt used up.
//!
//! Dropping a workspace or a version frees its storage, but not everything it took from its
//! lineage: the node IDs it was the first to use stay interned, and its commits have used up
//! version numbers. Later versions show it, because their arrays and work budgets follow the
//! largest node handle of the lineage. That is as it should be for branches that somebody
//! dropped, whose handles another thread may be using. A caller that owns every object of a
//! lineage can do better: a [`Savepoint`] makes the lineage forget a failed attempt.

use std::fmt;
use std::sync::Arc;

use crate::graph::Snapshot;
use crate::symbols::Mark;
use crate::version::{self, Lineage};

/// The state of lineages before an attempt that may fail, to return to if it does: the
/// WebAssembly session wraps every request in one, so that a rejected request leaves no trace.
///
/// Not an API for general use: [`Savepoint::rollback`] needs a caller that owns every workspace,
/// version and index of the lineages it covers, on one thread, and has dropped all that the
/// attempt made.
#[doc(hidden)]
pub struct Savepoint {
    covered: Vec<Covered>,
    /// Whether this savepoint records the lineages that its thread starts.
    records: bool,
}

struct Covered {
    /// The references to the lineage, without the one held here.
    holders: usize,
    lineage: Arc<Lineage>,
    symbols: Mark,
    next_seq: u64,
}

impl Savepoint {
    /// A savepoint that covers no lineage yet, only those started from now on.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Savepoint {
        Savepoint {
            covered: Vec::new(),
            records: version::record_started(),
        }
    }

    /// Covers the lineage of `s` as it is now, unless the savepoint covers it already. `O(1)`.
    pub fn cover(&mut self, s: &Snapshot) {
        let lineage = &s.inner.lineage;
        if self
            .covered
            .iter()
            .all(|c| !Arc::ptr_eq(&c.lineage, lineage))
        {
            self.covered.push(Covered {
                holders: Arc::strong_count(lineage),
                lineage: lineage.clone(),
                symbols: lineage.symbols.mark(),
                next_seq: lineage.sequence(),
            });
        }
    }

    /// Makes every covered lineage forget the node IDs it interned and the version numbers it
    /// gave out since it was covered, and gives the numbers of the lineages started since then
    /// to the next ones: later versions are what they would have been without the attempt. A
    /// lineage that something new still refers to stays as it is.
    pub fn rollback(mut self) {
        for c in std::mem::take(&mut self.covered) {
            if Arc::strong_count(&c.lineage) == c.holders + 1 {
                c.lineage.symbols.restore(c.symbols);
                c.lineage.set_sequence(c.next_seq);
            }
        }
        if self.records {
            self.records = false;
            version::take_back(&version::stop_recording());
        }
    }
}

impl Drop for Savepoint {
    fn drop(&mut self) {
        if self.records {
            version::stop_recording();
        }
    }
}

impl fmt::Debug for Savepoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Savepoint")
            .field("lineages", &self.covered.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Components, ConnectivityOptions, Graph, GraphDiff, UpdatePolicy, amend};

    /// A ring of `n` nodes, committed.
    fn ring(n: usize) -> Snapshot {
        let ids: Vec<String> = (0..n).map(|i| format!("r{i}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(&ids).unwrap();
        g.add_edges((0..n).map(|i| (&*ids[i], &*ids[(i + 1) % n], 1)))
            .unwrap();
        g.commit("ring")
    }

    /// Runs `attempt` on a branch of `base` and takes it back.
    fn fail(base: &Snapshot, attempt: impl FnOnce(&mut Graph)) {
        let mut savepoint = Savepoint::new();
        savepoint.cover(base);
        savepoint.cover(&base.clone());
        let mut g = base.branch();
        attempt(&mut g);
        drop(g);
        savepoint.rollback();
    }

    fn symbols(s: &Snapshot) -> usize {
        s.inner.lineage.symbols.len()
    }

    #[test]
    fn a_failed_attempt_leaves_no_trace_in_later_versions() {
        // The IDs of the attempt end inside the first chunk of names, at its end, in the next
        // one and several chunks further on.
        for n in [3, 4_096, 5_000] {
            for extra in [1, 1_093, 9_000] {
                let (with, without) = (ring(n), ring(n));
                let ids: Vec<String> = (0..extra).map(|i| format!("x{i}")).collect();
                let names = with.inner.lineage.symbols.view();
                fail(&with, |g| {
                    g.add_nodes(&ids).unwrap();
                    g.commit("one");
                    g.add_edge("x0", "r0", 1).unwrap();
                    g.commit("two");
                });
                assert_eq!(symbols(&with), n);
                assert!(with.inner.lineage.symbols.lookup("x0").is_none());
                assert_eq!(names.get(0), "r0", "views from before stay valid");
                let next = |s: &Snapshot| {
                    let index = Components::build_with(
                        s,
                        ConnectivityOptions::new().with_policy(UpdatePolicy::Dynamic),
                    )
                    .unwrap();
                    let mut g = s.branch();
                    g.add_nodes(["b", "a"]).unwrap();
                    g.add_edge("a", "b", 2).unwrap();
                    g.remove_edge("r0", "r1").unwrap();
                    let v = g.commit("next");
                    let at = index.at(&v).unwrap();
                    let id = v.version_id().to_string();
                    let number = id.split_once(':').unwrap().1.to_owned();
                    let handles = ["b", "a"].map(|id| v.find(id));
                    (
                        (v.state().bound, handles, number),
                        (v.nodes(), v.edges(), v.content_digest()),
                        (at.mode(), format!("{:?}", at.stats())),
                    )
                };
                assert_eq!(next(&with), next(&without), "{n} nodes, {extra} more");
            }
        }
    }

    #[test]
    fn the_ranks_of_forgotten_names_are_forgotten_too() {
        let base = ring(10);
        fail(&base, |g| {
            // More than a quarter of the handles at once: this caches the rank of every name.
            g.add_nodes(["a", "z"]).unwrap();
            g.add_edges((0..10).map(|i| (format!("r{i}"), "z".to_string(), 1)))
                .unwrap();
        });
        let mut g = base.branch();
        // In byte order "b" < "r…" < "s", unlike the names that had these handles before.
        g.add_nodes(["s", "b"]).unwrap();
        g.add_edges((0..20).map(|i| (format!("r{}", i / 2), ["s", "b"][i % 2].to_string(), 1)))
            .unwrap();
        let s = g.commit("");
        let neighbors: Vec<String> = s
            .neighbors("r5")
            .unwrap()
            .iter()
            .map(|(n, _)| n.to_string())
            .collect();
        assert_eq!(neighbors, ["b", "r4", "r6", "s"]);
        let fresh = Snapshot::from_bytes(&s.to_bytes()).unwrap();
        assert_eq!(s.edges(), fresh.edges());
    }

    #[test]
    fn only_what_nobody_refers_to_is_taken_back() {
        let base = ring(3);
        let mut savepoint = Savepoint::new();
        savepoint.cover(&base);
        let mut g = base.branch();
        g.add_node("kept").unwrap();
        let kept = g.commit("kept");
        drop(g);
        savepoint.rollback();
        assert!(kept.has_node("kept"));
        assert_eq!(symbols(&base), 4);
        let next = base.branch().commit("next");
        assert_ne!(next.version_id(), kept.version_id());
        // Dropped without a rollback, a savepoint changes nothing.
        let mut savepoint = Savepoint::new();
        savepoint.cover(&base);
        let mut g = base.branch();
        g.add_node("later").unwrap();
        drop(g);
        drop(savepoint);
        assert_eq!(symbols(&base), 5);
    }

    #[test]
    fn a_rejected_correction_is_forgotten() {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edge("a", "b", 1).unwrap();
        let root = g.commit("root");
        g.set_weight("a", "b", 2).unwrap();
        let tip = g.commit("later");
        drop(g);
        let correction = GraphDiff {
            added_nodes: vec!["x".into()],
            weight_changes: vec![("a".into(), "b".into(), 1, 3)],
            ..GraphDiff::default()
        };
        let mut savepoint = Savepoint::new();
        savepoint.cover(&tip);
        amend(&tip, root.version_id(), &correction, "").unwrap_err();
        savepoint.rollback();
        assert_eq!(symbols(&tip), 2);
    }

    #[test]
    fn lineages_started_in_vain_give_their_numbers_back() {
        // Other tests start lineages at the same time, so a single try may see one of theirs.
        let number = || Graph::directed().commit("").version_id().lineage();
        let returned = (0..1_000).any(|_| {
            let savepoint = Savepoint::new();
            let first = number();
            number();
            savepoint.rollback();
            number() == first
        });
        assert!(returned);
        // Without a rollback the numbers go on, and so they do after a lineage that is alive.
        let savepoint = Savepoint::new();
        let first = number();
        drop(savepoint);
        let savepoint = Savepoint::new();
        let alive = Graph::directed().commit("");
        savepoint.rollback();
        assert!(alive.version_id().lineage() > first);
        assert!(number() > alive.version_id().lineage());
    }
}
