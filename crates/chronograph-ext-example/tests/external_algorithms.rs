//! The external algorithms on two branches and a deletion, compared with fresh builds.

use std::collections::BTreeMap;

use chronograph_core::{
    DeltaPath, Error, Graph, IncrementalAlgorithm, Index, Result, Snapshot, UpdateMode, Updated,
};
use chronograph_ext_example::{LongestPause, OutDegreeHistogram, SelfLoopCount};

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
            assert_eq!(*di.state().histogram(), reference_histogram(target));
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

/// An out-degree histogram computed independently, from the snapshot's edge list.
fn reference_histogram(s: &Snapshot) -> BTreeMap<usize, usize> {
    let mut degree: BTreeMap<String, usize> =
        s.nodes().iter().map(|n| (n.to_string(), 0)).collect();
    for (u, v, _) in s.edges() {
        *degree.get_mut(&*u).unwrap() += 1;
        if !s.is_directed() && u != v {
            *degree.get_mut(&*v).unwrap() += 1;
        }
    }
    let mut histogram = BTreeMap::new();
    for d in degree.into_values() {
        *histogram.entry(d).or_insert(0) += 1;
    }
    histogram
}

#[test]
fn degree_siblings_share_their_untouched_state() {
    for directed in [true, false] {
        // A large base: 20,000 named nodes, a path through the first 100.
        let names: Vec<String> = (0..20_000).map(|i| format!("n{i:05}")).collect();
        let mut g = Graph::new(directed);
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges((1..100).map(|i| (names[i - 1].as_str(), names[i].as_str(), 1)))
            .unwrap();
        let base = g.commit("base");
        let index = Index::build(OutDegreeHistogram, &base).unwrap();
        assert_eq!(*index.state().histogram(), reference_histogram(&base));
        // Retained siblings: no change, a reweight only, one new edge, one removed node.
        let empty = base.branch().commit("empty");
        let mut w = base.branch();
        w.set_weight(&names[0], &names[1], 5).unwrap();
        let reweighted = w.commit("reweight");
        let mut w = base.branch();
        w.add_edge(&names[500], &names[501], 1).unwrap();
        let one_edge = w.commit("one edge");
        let mut w = base.branch();
        w.remove_node(&names[50]).unwrap();
        let removed = w.commit("remove a path node");
        let versions = [&empty, &reweighted, &one_edge, &removed];
        let siblings: Vec<_> = versions.iter().map(|v| index.at(v).unwrap()).collect();
        for (version, sibling) in versions.iter().zip(&siblings) {
            assert_eq!(sibling.mode(), UpdateMode::Incremental);
            assert_eq!(*sibling.state().histogram(), reference_histogram(version));
        }
        // No per-node state exists, and changes that leave every degree as it was share the
        // parent's histogram itself instead of copying anything.
        assert!(siblings[0].state().shares_histogram_with(index.state()));
        assert!(siblings[1].state().shares_histogram_with(index.state()));
        assert!(!siblings[2].state().shares_histogram_with(index.state()));
        assert!(index.state().histogram().len() <= 3);
        // The parent is unchanged by its children.
        assert_eq!(*index.state().histogram(), reference_histogram(&base));
    }
}

/// The longest pause at every version of a tree of commits, some without a timestamp, against a new
/// index and against all pairs of the timestamps that the history reports.
#[test]
fn the_longest_pause_reads_the_timestamps_of_the_steps() {
    let mut random = 7u64;
    let mut below = |n: u64| {
        random = random
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (random >> 33) % n
    };
    let root = base(true);
    let mut line = vec![(
        root.clone(),
        Index::build(LongestPause, &root).unwrap(),
        0i64,
    )];
    let mut longest = 0;
    for step in 0..200 {
        let (parent, _, time) = line[below(line.len() as u64) as usize].clone();
        let w = &mut parent.branch();
        let (version, time) = match below(3) {
            0 => (w.commit("no timestamp"), time),
            _ => {
                let t = time + below(50) as i64;
                (w.commit_at("timestamp", t).unwrap(), t)
            }
        };
        let expected = reference_pause(&version);
        assert_eq!(
            Index::build(LongestPause, &version)
                .unwrap()
                .state()
                .longest(),
            expected
        );
        // From every ancestor, so over one step and over many.
        for (old, index, _) in &line {
            if let Ok(next) = index.at(&version) {
                assert_eq!(
                    next.state().longest(),
                    expected,
                    "step {step} from {}",
                    old.version_id()
                );
                assert_eq!(next.mode(), UpdateMode::Incremental);
            }
        }
        longest = longest.max(expected.unwrap_or(0));
        let index = Index::build(LongestPause, &version).unwrap();
        line.push((version, index, time));
    }
    assert!(longest > 40);
    // The whole range of the timestamps.
    let mut g = Graph::directed();
    let first = g.commit_at("first", i64::MIN).unwrap();
    let last = g.commit_at("last", i64::MAX).unwrap();
    let index = Index::build(LongestPause, &first).unwrap();
    assert_eq!(index.state().longest(), None);
    assert_eq!(index.at(&last).unwrap().state().longest(), Some(u64::MAX));
}

/// The longest pause computed from the parents, one version at a time.
fn reference_pause(version: &Snapshot) -> Option<u64> {
    let mut times = Vec::new();
    let mut next = Some(version.clone());
    while let Some(v) = next {
        times.extend(v.timestamp());
        next = v.parent();
    }
    times.windows(2).map(|w| w[0].abs_diff(w[1])).max()
}

/// The example of docs/extension.md: every node has another degree, so the histogram is as large as
/// it can be for the edges, and a commit that moves one node copies it.
#[test]
fn one_edge_copies_a_histogram_of_many_degrees() -> Result<()> {
    let ids: Vec<String> = (0..512).map(|i| i.to_string()).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids)?;
    for (i, u) in ids.iter().enumerate() {
        g.add_edges(ids[..i].iter().map(|v| (u, v, 1)))?;
    }
    let full = g.commit("one node per degree");
    let base = Index::build(OutDegreeHistogram, &full)?;
    let bins = base.state().histogram();
    assert_eq!(bins.len(), 512);
    assert!(bins.len() <= 2 * full.edge_count().isqrt() + 1);

    g.set_weight("511", "0", 9)?;
    let reweighted = base.at(&g.commit("no degree changes"))?;
    assert!(reweighted.state().shares_histogram_with(base.state()));

    g.add_edge("0", "1", 1)?;
    let version = g.commit("one edge");
    let next = reweighted.at(&version)?;
    assert_eq!(next.mode(), UpdateMode::Incremental);
    let moved = next.state().histogram();
    assert_eq!(*moved, reference_histogram(&version));
    assert_eq!((moved.len(), moved.get(&0), moved[&1]), (511, None, 2));
    assert!(!next.state().shares_histogram_with(base.state()));
    let copied = (2..512).filter(|d| !std::ptr::eq(&bins[d], &moved[d]));
    assert_eq!(copied.count(), 510);
    Ok(())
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
