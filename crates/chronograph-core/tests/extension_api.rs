//! The public extension API through the crate's public surface only: per-commit change
//! records versus net changes, the three `Updated` outcomes and `Index` bookkeeping.

use std::sync::Mutex;

use chronograph_core::{
    DeltaPath, Error, Graph, IncrementalAlgorithm, Index, Result, Snapshot, UpdateMode, Updated,
};

/// Total edge weight. It must not be advanced across any weight increase, even one that a
/// later commit undoes, so it inspects every commit and recomputes itself in that case.
/// Everything it was shown is logged for the assertions.
#[derive(Default)]
struct WeightSum {
    log: Mutex<Vec<String>>,
}

impl IncrementalAlgorithm for WeightSum {
    type State = u128;

    fn build(&self, view: &Snapshot) -> Result<u128> {
        Ok(view.edges().iter().map(|e| e.2 as u128).sum())
    }

    fn advance(
        &self,
        previous: &u128,
        delta: &DeltaPath<'_>,
        target: &Snapshot,
    ) -> Result<Updated<u128>> {
        let mut log = vec![format!("{delta:?}")];
        let mut raised = false;
        for step in delta.steps() {
            log.push(format!("{step:?} {:?}", step.message()));
            let mut lines: Vec<String> = step
                .nodes()
                .map(|n| format!("  node {} {}->{}", n.id, n.before, n.after))
                .collect();
            for e in step.edges() {
                lines.push(format!(
                    "  edge {}-{} {:?}->{:?}",
                    e.u, e.v, e.before, e.after
                ));
                raised |= matches!((e.before, e.after), (Some(b), Some(a)) if a > b);
            }
            lines.sort();
            log.extend(lines);
        }
        let (net_nodes, net_edges) = (delta.net_nodes(), delta.net_edges());
        log.push(format!("net {} {}", net_nodes.len(), net_edges.len()));
        self.log.lock().unwrap().extend(log);
        if raised {
            return Ok(Updated::rebuilt(
                self.build(target)?,
                "a weight increased on the way",
            ));
        }
        let mut sum = *previous as i128;
        for e in net_edges {
            sum += e.after.unwrap_or(0) as i128 - e.before.unwrap_or(0) as i128;
        }
        Ok(Updated::incremental(sum as u128))
    }
}

#[test]
fn steps_keep_intermediate_changes_that_net_changes_cancel() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 5).unwrap();
    let v1 = g.commit("v1");
    let idx = Index::build(WeightSum::default(), &v1).unwrap();
    assert_eq!(*idx.state(), 5);
    assert_eq!(
        (idx.mode(), idx.reason(), idx.version_steps()),
        (UpdateMode::Build, None, 0)
    );

    g.add_node("c").unwrap();
    g.add_edge("b", "c", 2).unwrap();
    let v2 = g.commit("add c");
    g.set_weight("a", "b", 9).unwrap();
    let v3 = g.commit("raise a-b");
    g.set_weight("a", "b", 5).unwrap();
    g.remove_node("c").unwrap();
    let v4 = g.commit("undo");

    let next = idx.at(&v4).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert_eq!(next.reason(), Some("a weight increased on the way"));
    assert_eq!((*next.state(), next.version_steps()), (5, 3));
    assert!(next.snapshot().same_version(&v4));
    assert_eq!(next.version_id(), v4.version_id());

    let step = |v: &Snapshot, nodes: usize, edges: usize, msg: &str| {
        format!(
            "CommitChanges {{ version_id: {:?}, nodes: {nodes}, edges: {edges} }} {msg:?}",
            v.version_id()
        )
    };
    let expected = vec![
        "DeltaPath { version_steps: 3, directed: true }".to_string(),
        step(&v2, 1, 1, "add c"),
        "  edge b-c None->Some(2)".into(),
        "  node c false->true".into(),
        step(&v3, 0, 1, "raise a-b"),
        "  edge a-b Some(5)->Some(9)".into(),
        step(&v4, 1, 2, "undo"),
        "  edge a-b Some(9)->Some(5)".into(),
        "  edge b-c Some(2)->None".into(),
        "  node c true->false".into(),
        "net 0 0".into(),
    ];
    assert_eq!(*next.algorithm().log.lock().unwrap(), expected);
}

#[test]
fn index_bookkeeping_and_update_outcomes() {
    let mut g = Graph::undirected();
    g.add_nodes(["x", "y", "z"]).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let v1 = g.commit("v1");
    let idx = Index::build(WeightSum::default(), &v1).unwrap();

    let same = idx.at(&v1).unwrap();
    assert!(same.snapshot().same_version(&v1));
    assert_eq!((*same.state(), same.mode()), (1, UpdateMode::Build));
    assert!(
        same.algorithm().log.lock().unwrap().is_empty(),
        "no advance for the same version"
    );

    g.add_edge("z", "y", 4).unwrap();
    let v2 = g.commit("v2");
    let inc = idx.at(&v2).unwrap();
    assert_eq!(*inc.state(), 5);
    assert_eq!(
        (inc.mode(), inc.reason(), inc.version_steps()),
        (UpdateMode::Incremental, None, 1)
    );
    let shown = format!("{inc:?}");
    assert!(
        shown.contains("Incremental") && shown.contains(&v2.version_id().to_string()),
        "{shown}"
    );
    assert!(inc.clone().snapshot().same_version(&v2));

    let other = Graph::undirected().commit("another lineage");
    assert!(matches!(inc.at(&other), Err(Error::UnrelatedLineage)));
    assert!(matches!(inc.at(&v1), Err(Error::NotDescendant { .. })));
    assert_eq!((*inc.state(), inc.mode()), (5, UpdateMode::Incremental));

    let requested = Updated::<u8>::rebuild("unsupported change");
    assert_eq!(
        (requested.mode(), requested.reason()),
        (UpdateMode::Rebuild, Some("unsupported change"))
    );
    let recomputed = Updated::rebuilt(7u8, "recomputed");
    assert_eq!(
        (recomputed.mode(), recomputed.reason()),
        (UpdateMode::Rebuild, Some("recomputed"))
    );
    let advanced = Updated::incremental(7u8);
    assert_eq!(
        (advanced.mode(), advanced.reason()),
        (UpdateMode::Incremental, None)
    );
}
