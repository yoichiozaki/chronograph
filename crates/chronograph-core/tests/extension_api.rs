//! The public extension API through the crate's public surface only: per-commit change
//! records versus net changes, the three `Updated` outcomes and `Index` bookkeeping.

use std::sync::Mutex;

use chronograph_core::cancel::{self, CancelToken};
use chronograph_core::{
    AttrChange, DeltaPath, Error, Graph, IncrementalAlgorithm, Index, Result, ShortestPaths,
    Snapshot, UpdateMode, UpdatePolicy, Updated, Value, connectivity, core_numbers, dominators,
    max_flow, spanning_forest, strong_components, triangles,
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

/// Logs the attribute changes of every step, and the net ones (sorted, their order being
/// unspecified).
#[derive(Default)]
struct AttrLog {
    steps: Mutex<Vec<Vec<String>>>,
    net: Mutex<Vec<String>>,
}

fn show(c: &AttrChange<'_>) -> String {
    let element = match c.v {
        Some(v) => format!("{}-{v}", c.u),
        None => c.u.to_string(),
    };
    format!("{element}.{} {:?}->{:?}", c.key, c.before, c.after)
}

impl IncrementalAlgorithm for AttrLog {
    type State = ();

    fn build(&self, _view: &Snapshot) -> Result<()> {
        Ok(())
    }

    fn advance(&self, _: &(), delta: &DeltaPath<'_>, _: &Snapshot) -> Result<Updated<()>> {
        for step in delta.steps() {
            let changes = step.attrs().map(|c| show(&c)).collect();
            self.steps.lock().unwrap().push(changes);
        }
        // Unordered pairs of undirected edges are written with the smaller ID first.
        let directed = delta.is_directed();
        let mut net: Vec<String> = delta
            .net_attrs()
            .into_iter()
            .map(|mut c| {
                if let Some(v) = c.v
                    && !directed
                    && v < c.u
                {
                    (c.u, c.v) = (v, Some(c.u));
                }
                show(&c)
            })
            .collect();
        net.sort();
        *self.net.lock().unwrap() = net;
        Ok(Updated::incremental(()))
    }
}

/// The same edits on a lineage whose nodes were interned in `order`.
fn attr_log(directed: bool, order: [&str; 3]) -> (Vec<Vec<String>>, Vec<String>) {
    let mut g = Graph::new(directed);
    g.add_nodes(order).unwrap();
    g.add_edges([("z", "a", 1), ("m", "z", 2)]).unwrap();
    let base = g.commit("base");
    let idx = Index::build(AttrLog::default(), &base).unwrap();
    let int = Value::Int;
    g.set_node_attrs([
        ("z", "k1", int(3)),
        ("a", "k2", int(1)),
        ("m", "k1", int(4)),
        ("a", "k1", int(2)),
    ])
    .unwrap();
    g.set_edge_attrs([
        ("z", "a", "w", int(1)),
        ("m", "z", "w", int(2)),
        ("z", "a", "v", int(3)),
    ])
    .unwrap();
    g.commit("set");
    // Changes that cancel out over the two commits disappear from the net changes only.
    g.remove_node_attr("a", "k2").unwrap();
    g.remove_edge_attr("z", "a", "v").unwrap();
    g.set_node_attr("z", "k1", 5).unwrap();
    let tip = g.commit("partly undone");
    let moved = idx.at(&tip).unwrap();
    let algorithm = moved.algorithm();
    let steps = algorithm.steps.lock().unwrap().clone();
    let net = algorithm.net.lock().unwrap().clone();
    (steps, net)
}

#[test]
fn per_commit_attribute_changes_are_sorted_by_id_whatever_the_interning_order() {
    for directed in [true, false] {
        let (steps, net) = attr_log(directed, ["z", "m", "a"]);
        assert_eq!(
            attr_log(directed, ["a", "m", "z"]),
            (steps.clone(), net.clone())
        );
        let (za, mz) = if directed {
            ("z-a", "m-z")
        } else {
            ("a-z", "m-z")
        };
        let set =
            |e: &str, k: &str, before: &str, after: &str| format!("{e}.{k} {before}->{after}");
        let mut first = vec![
            set("a", "k1", "None", "Some(2)"),
            set("a", "k2", "None", "Some(1)"),
            set("m", "k1", "None", "Some(4)"),
            set("z", "k1", "None", "Some(3)"),
            set(za, "v", "None", "Some(3)"),
            set(za, "w", "None", "Some(1)"),
            set(mz, "w", "None", "Some(2)"),
        ];
        // Edges sort by their (u, v) IDs: "a-z" < "m-z" < "z-a".
        first[4..].sort();
        let second = vec![
            set("a", "k2", "Some(1)", "None"),
            set("z", "k1", "Some(3)", "Some(5)"),
            set(za, "v", "Some(3)", "None"),
        ];
        assert_eq!(steps, [first, second]);
        let mut expected = vec![
            set("a", "k1", "None", "Some(2)"),
            set("m", "k1", "None", "Some(4)"),
            set("z", "k1", "None", "Some(5)"),
            set(za, "w", "None", "Some(1)"),
            set(mz, "w", "None", "Some(2)"),
        ];
        expected.sort();
        assert_eq!(net, expected);
    }
}

/// Rebuilds after every change, with the first removed node in the reason.
struct Count;

impl IncrementalAlgorithm for Count {
    type State = usize;

    fn build(&self, view: &Snapshot) -> Result<usize> {
        Ok(view.node_count())
    }

    fn advance(&self, _: &usize, delta: &DeltaPath<'_>, _: &Snapshot) -> Result<Updated<usize>> {
        let nodes = delta.net_nodes();
        Ok(Updated::rebuild(format!("{} changed", nodes[0].id)))
    }
}

#[test]
fn copies_of_an_index_share_its_reason() {
    // The reason holds the whole ID of the removed node.
    let long = "x".repeat(1_024);
    for directed in [true, false] {
        let mut g = if directed {
            Graph::directed()
        } else {
            Graph::undirected()
        };
        g.add_nodes(["s", "t", &long]).unwrap();
        let before = g.commit("before");
        g.remove_node(&long).unwrap();
        let after = g.commit("after");

        let custom = Index::build(Count, &before).unwrap().at(&after).unwrap();
        let reason = custom.reason().unwrap();
        assert!(reason.len() > 1_024);
        assert!(std::ptr::eq(reason, custom.clone().reason().unwrap()));

        macro_rules! shares_stats {
            ($index:expr) => {{
                let index = $index.unwrap().at(&after).unwrap();
                let other = index.with_policy(UpdatePolicy::Dynamic);
                assert_eq!(other.policy(), UpdatePolicy::Dynamic);
                assert!(index.stats().reason.as_deref().unwrap().contains(&long));
                assert!(std::ptr::eq(index.stats(), other.stats()));
            }};
        }
        shares_stats!(ShortestPaths::build(&before, "s"));
        shares_stats!(max_flow(&before, "s", "t"));
        shares_stats!(dominators(&before, "s"));
        if directed {
            shares_stats!(strong_components(&before));
        } else {
            shares_stats!(connectivity(&before));
            shares_stats!(triangles(&before));
            shares_stats!(core_numbers(&before));
            shares_stats!(spanning_forest(&before));
        }
    }
}

/// Logs the timestamp and the time of every step.
#[derive(Default)]
struct Times(Mutex<Vec<(Option<i64>, Option<i64>)>>);

impl IncrementalAlgorithm for Times {
    type State = ();

    fn build(&self, _view: &Snapshot) -> Result<()> {
        Ok(())
    }

    fn advance(&self, _: &(), delta: &DeltaPath<'_>, _: &Snapshot) -> Result<Updated<()>> {
        let times = delta.steps().map(|s| (s.timestamp(), s.time()));
        self.0.lock().unwrap().extend(times);
        Ok(Updated::incremental(()))
    }
}

#[test]
fn steps_tell_a_timestamp_from_an_inherited_time() {
    let mut g = Graph::directed();
    let root = g.commit("root");
    g.commit("no time yet");
    let stamped = g.commit_at("stamped", -5).unwrap();
    g.commit("inherits");
    g.commit_at("the same time again", -5).unwrap();
    g.commit_at("later", 7).unwrap();
    let last = g.commit("inherits again");
    let expected = [
        (None, None),
        (Some(-5), Some(-5)),
        (None, Some(-5)),
        (Some(-5), Some(-5)),
        (Some(7), Some(7)),
        (None, Some(7)),
    ];
    let index = Index::build(Times::default(), &root).unwrap();
    let index = index.at(&last).unwrap();
    assert_eq!(*index.algorithm().0.lock().unwrap(), expected);
    // The ancestor with the timestamp is the version of the index or lies before it.
    let index = Index::build(Times::default(), &stamped).unwrap();
    let index = index.at(&last).unwrap();
    assert_eq!(*index.algorithm().0.lock().unwrap(), expected[2..]);
    // A version without history is no step, and what follows inherits its time.
    let cut = last.without_history();
    let next = cut.branch().commit("after the cut");
    let index = Index::build(Times::default(), &last).unwrap();
    let index = index.at(&next).unwrap();
    assert_eq!(*index.algorithm().0.lock().unwrap(), [(None, Some(7))]);
}

/// Asks for the net lists several times, and once while the computation is cancelled.
struct Nets;

type EdgeNet = (String, String, Option<u64>, Option<u64>);

impl IncrementalAlgorithm for Nets {
    type State = ();

    fn build(&self, _view: &Snapshot) -> Result<()> {
        Ok(())
    }

    fn advance(&self, _: &(), delta: &DeltaPath<'_>, target: &Snapshot) -> Result<Updated<()>> {
        let nodes = || {
            let mut out: Vec<_> = delta
                .net_nodes()
                .iter()
                .map(|c| (c.id.to_string(), c.before, c.after))
                .collect();
            out.sort();
            out
        };
        let edges = || {
            let mut out: Vec<EdgeNet> = delta
                .net_edges()
                .iter()
                .map(|c| (c.u.to_string(), c.v.to_string(), c.before, c.after))
                .collect();
            out.sort();
            out
        };
        let attrs = || {
            let mut out: Vec<String> = delta.net_attrs().iter().map(show).collect();
            out.sort();
            out
        };
        let stopped = CancelToken::new();
        stopped.cancel();
        let cancelled = Error::Cancelled { timed_out: false };
        assert_eq!(cancel::run(&stopped, edges), Err(cancelled.clone()));
        assert_eq!(cancel::run(&stopped, attrs), Err(cancelled));

        let fresh = target.node_count() - 1;
        let expected: Vec<_> = target.edges().iter().map(|e| e.0.to_string()).collect();
        for _ in 0..2 {
            assert_eq!(attrs().len(), fresh);
            assert_eq!(nodes().len(), fresh);
            let edges = edges();
            assert!(edges.iter().all(|e| (e.2, e.3) == (None, Some(3))));
            let from: Vec<_> = edges.into_iter().map(|e| e.0).collect();
            assert_eq!(from, expected);
        }
        Ok(Updated::incremental(()))
    }
}

#[test]
fn net_lists_can_be_asked_for_again_also_after_a_cancellation() {
    let mut g = Graph::directed();
    g.add_node("hub").unwrap();
    let before = g.commit("before");
    let ids: Vec<String> = (0..5_000).map(|i| format!("n{i:04}")).collect();
    g.add_nodes(&ids).unwrap();
    g.add_edges(ids.iter().map(|id| (id.as_str(), "hub", 2)))
        .unwrap();
    g.commit("light");
    g.set_weights(ids.iter().map(|id| (id.as_str(), "hub", 3)))
        .unwrap();
    g.set_node_attrs(ids.iter().map(|id| (id, "k", Value::Int(1))))
        .unwrap();
    let after = g.commit("after");
    Index::build(Nets, &before).unwrap().at(&after).unwrap();
}
