//! The external algorithms on two branches and a deletion, compared with fresh builds.

use chronograph_core::{
    DeltaPath, Error, Graph, IncrementalAlgorithm, Index, Result, Snapshot, UpdateMode, Updated,
};
use chronograph_ext_example::{OutDegreeHistogram, SelfLoopCount};

fn base(directed: bool) -> Snapshot {
    let mut g = Graph::new(directed);
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "c", 3), ("a", "d", 4)])
        .unwrap();
    g.commit("base")
}

#[test]
fn self_loops_and_degrees_on_two_branches_and_a_deletion() {
    for directed in [true, false] {
        let v0 = base(directed);
        let loops = Index::build(SelfLoopCount, &v0).unwrap();
        let degrees = Index::build(OutDegreeHistogram, &v0).unwrap();
        assert_eq!(*loops.state(), 1);

        // Branch 1: insertions (new node, new self-loops, reweight).
        let mut left = v0.branch();
        left.add_node("e").unwrap();
        left.add_edges([("e", "e", 0), ("a", "a", 1), ("e", "b", 5)])
            .unwrap();
        left.set_weight("a", "b", 9).unwrap();
        let l = left.commit("left");

        // Branch 2: deletions (edge, self-loop and a node with incident edges).
        let mut right = v0.branch();
        right.remove_edge("c", "c").unwrap();
        right.remove_node("a").unwrap();
        let r = right.commit("right");

        for (target, expected_loops) in [(&l, 3), (&r, 0)] {
            let li = loops.at(target).unwrap();
            let di = degrees.at(target).unwrap();
            assert_eq!(
                li.mode(),
                UpdateMode::Incremental,
                "deletions are handled incrementally"
            );
            assert_eq!(di.mode(), UpdateMode::Incremental);
            assert_eq!(*li.state(), expected_loops);
            assert_eq!(
                *li.state(),
                *Index::build(SelfLoopCount, target).unwrap().state()
            );
            assert_eq!(
                di.state(),
                Index::build(OutDegreeHistogram, target).unwrap().state()
            );
            assert_eq!(li.version_steps(), 1);
        }
        // Chain further from the right branch and from the left branch.
        let mut more = r.branch();
        more.add_node("a").unwrap();
        more.add_edge("a", "a", 7).unwrap();
        let r2 = more.commit("re-add");
        let d2 = degrees.at(&r).unwrap().at(&r2).unwrap();
        assert_eq!(
            d2.state(),
            Index::build(OutDegreeHistogram, &r2).unwrap().state()
        );
        assert_eq!(*loops.at(&r2).unwrap().state(), 1);
        // The parent indexes are unchanged.
        assert_eq!(*loops.state(), 1);
        assert_eq!(
            degrees.state(),
            Index::build(OutDegreeHistogram, &v0).unwrap().state()
        );
    }
}

/// An algorithm that rejects weight 13 and asks for a rebuild on node removals.
struct Picky;

impl IncrementalAlgorithm for Picky {
    type State = usize;

    fn build(&self, view: &Snapshot) -> Result<usize> {
        Ok(view.edge_count())
    }

    fn advance(
        &self,
        prev: &usize,
        delta: &DeltaPath<'_>,
        target: &Snapshot,
    ) -> Result<Updated<usize>> {
        if delta.net_edges().iter().any(|e| e.after == Some(13)) {
            return Err(Error::algorithm("weight 13 is not supported"));
        }
        if delta.net_nodes().iter().any(|n| n.before && !n.after) {
            return Ok(Updated::rebuild("node removed"));
        }
        let mut n = *prev as i64;
        for e in delta.net_edges() {
            n += e.after.is_some() as i64 - e.before.is_some() as i64;
        }
        assert_eq!(n as usize, target.edge_count());
        Ok(Updated::incremental(n as usize))
    }
}

#[test]
fn user_algorithm_errors_do_not_invalidate_anything() {
    let v0 = base(true);
    let idx = Index::build(Picky, &v0).unwrap();
    let mut g = v0.branch();
    g.add_edge("d", "a", 13).unwrap();
    let bad = g.commit("bad weight");
    let err = idx.at(&bad).unwrap_err();
    assert_eq!(err, Error::Algorithm("weight 13 is not supported".into()));
    // Graph, snapshots and the previous index are intact and usable.
    assert_eq!(*idx.state(), 4);
    assert_eq!(bad.weight("d", "a").unwrap(), 13);
    g.set_weight("d", "a", 2).unwrap();
    let ok = g.commit("fixed");
    let good = idx.at(&ok).unwrap();
    assert_eq!((*good.state(), good.mode()), (5, UpdateMode::Incremental));
    // Explicit rebuild requests are honored and recorded.
    let mut h = ok.branch();
    h.remove_node("c").unwrap();
    let removed = h.commit("remove c");
    let rebuilt = good.at(&removed).unwrap();
    assert_eq!(rebuilt.mode(), UpdateMode::Rebuild);
    assert_eq!(rebuilt.reason(), Some("node removed"));
    assert_eq!(*rebuilt.state(), removed.edge_count());
    // Lineage validation is done by the library.
    assert!(matches!(
        rebuilt.at(&v0).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert_eq!(
        rebuilt.at(&base(true)).unwrap_err(),
        Error::UnrelatedLineage
    );
}
