//! Histories cut with `Snapshot::without_history`: the new root holds the same content, knows
//! nothing of the past, and every kind of index follows a stream of commits across the cuts.
//! Contents and distances are checked against the plain-map model and Bellman-Ford.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::datalog::{Datalog, DatalogOptions};
use chronograph_core::ontology::{Profile, Reasoner};
use chronograph_core::rdf::{self, Format, ParseOptions};
use chronograph_core::shacl::{Shapes, Validator};
use chronograph_core::{
    CommitInfo, Components, ConnectivityOptions, CoreNumbers, DeltaPath, Direction, Dominators,
    Error, Graph, IncrementalAlgorithm, Index, LocalIndex, MaxFlow, PageRankIndex, Repository,
    Result, ShortestPaths, Snapshot, SpanningForest, SsspOptions, StandingOptions, StandingQuery,
    StrongComponents, Triangles, UpdateMode, UpdatePolicy, Updated, Value, common_ancestor, diff,
    diff_by_content, diff_since_common_ancestor, merge, rebase, revert,
};
use common::{Model, Rng};

const N: u64 = 12;

fn node(i: u64) -> String {
    format!("n{i:02}")
}

/// A random valid edge or weight change, applied to the workspace and the model alike.
fn change(g: &mut Graph, m: &mut Model, rng: &mut Rng) {
    let (u, v) = (node(rng.below(N)), node(rng.below(N)));
    let key = m.key(&u, &v);
    let w = 1 + rng.below(30);
    match (m.edges.contains_key(&key), rng.below(3)) {
        (false, _) => {
            g.add_edge(&u, &v, w).unwrap();
            m.edges.insert(key, w);
        }
        (true, 0) => {
            g.remove_edge(&u, &v).unwrap();
            m.edges.remove(&key);
        }
        (true, _) => {
            g.set_weight(&u, &v, w).unwrap();
            m.edges.insert(key, w);
        }
    }
}

fn start(directed: bool, seed: u64) -> (Graph, Model, Rng) {
    let mut rng = Rng::new(seed);
    let mut m = Model::new(directed);
    m.nodes.extend((0..N).map(node));
    let mut g = m.build();
    for _ in 0..30 {
        change(&mut g, &mut m, &mut rng);
    }
    (g, m, rng)
}

fn content(s: &Snapshot) -> BTreeMap<(String, String), u64> {
    s.edges()
        .into_iter()
        .map(|(u, v, w)| ((u.to_string(), v.to_string()), w))
        .collect()
}

#[test]
fn the_new_root_has_the_content_and_none_of_the_past() {
    for multi in [false, true] {
        let mut g = if multi {
            Graph::new_multi(true)
        } else {
            Graph::directed()
        };
        g.add_node_with_attrs("a", [("kind", Value::from("start"))])
            .unwrap();
        g.add_node("b").unwrap();
        let first = g.commit_at("first", 10).unwrap();
        if multi {
            g.add_parallel_edge("a", "b", Some("k"), 3, [("x", Value::Int(1))])
                .unwrap();
        } else {
            g.add_edge_with_attrs("a", "b", 3, [("x", Value::Int(1))])
                .unwrap();
        }
        let second = g.commit("second");
        let cut = second.without_history();
        assert_eq!(cut.to_bytes(), {
            // The same bytes, apart from the timestamp that the root states itself.
            let mut same = second.branch();
            same.commit_at("second", 10).unwrap().to_bytes()
        });
        assert_eq!(cut.content_digest(), second.content_digest());
        assert_ne!(cut.version_id(), second.version_id());
        assert!(cut.same_lineage(&second) && !cut.same_version(&second));
        assert_eq!((cut.parent_id(), cut.depth()), (None, 0));
        assert_eq!((cut.message(), cut.timestamp()), ("second", Some(10)));
        assert_eq!(cut.history(), [(cut.version_id(), "second")]);
        assert_eq!(cut.node_history("b"), [(cut.version_id(), false, true)]);
        assert_eq!(
            cut.edge_history("a", "b"),
            [(cut.version_id(), None, Some(3))]
        );
        assert!(cut.parent().is_none() && cut.as_of(9).is_none());
        assert!(cut.as_of(10).unwrap().same_version(&cut));
        assert!(matches!(
            cut.ancestor(first.version_id()),
            Err(Error::NotDescendant { .. })
        ));
        assert!(matches!(
            revert(&cut, second.version_id(), "undo"),
            Err(Error::NotInHistory { .. })
        ));
        // The old line is untouched, and commits follow on the new one.
        assert_eq!(second.history().len(), 2);
        assert!(second.as_of(9).is_none() && second.as_of(10).is_some());
        let mut next = cut.branch();
        next.remove_node("b").unwrap();
        assert!(matches!(
            next.commit_at("too early", 9),
            Err(Error::InvalidArgument(_))
        ));
        let third = next.commit_at("third", 11).unwrap();
        assert_eq!((third.depth(), third.edge_count()), (1, 0));
        assert_eq!(
            third.ancestor(cut.version_id()).unwrap().content_digest(),
            second.content_digest()
        );
    }
    // Without any timestamp there is none to take over.
    let plain = Graph::directed().commit("empty").without_history();
    assert_eq!((plain.timestamp(), plain.node_count()), (None, 0));
}

#[test]
fn versions_on_both_sides_of_a_cut_have_no_common_ancestor() {
    let (mut g, mut m, mut rng) = start(false, 5);
    let base = g.commit("base");
    change(&mut g, &mut m, &mut rng);
    let old = g.commit("old line");
    let cut = base.without_history();
    let mut new = cut.branch();
    let mut mn = Model::new(false);
    mn.nodes = m.nodes.clone();
    mn.edges = content(&cut);
    for _ in 0..5 {
        change(&mut new, &mut mn, &mut rng);
    }
    let new = new.commit("new line");
    for (a, b) in [(&old, &new), (&new, &old), (&base, &cut), (&old, &cut)] {
        assert!(!a.is_ancestor_of(b));
        assert!(matches!(
            common_ancestor(a, b),
            Err(Error::UnrelatedLineage)
        ));
        assert!(matches!(merge(a, b, "m"), Err(Error::UnrelatedLineage)));
        assert!(matches!(rebase(a, b), Err(Error::UnrelatedLineage)));
        assert!(matches!(
            diff_since_common_ancestor(a, b),
            Err(Error::UnrelatedLineage)
        ));
        // A diff compares the contents.
        let d = diff(a, b).unwrap();
        assert_eq!(d, diff_by_content(a, b).unwrap());
        let mut there = a.branch();
        there.apply_diff(&d).unwrap();
        assert_eq!(there.commit("").content_digest(), b.content_digest());
    }
    assert!(diff(&base, &cut).unwrap().is_empty());
    assert!(!diff(&old, &new).unwrap().is_empty());
    // Its cost is that of the changes when one side is the version the other line started from.
    assert_eq!(
        diff(&new, &base).unwrap(),
        diff(&base, &new).unwrap().inverse()
    );
    // Two branches of the new root have it as their common ancestor, as usual.
    let (x, y) = (cut.branch().commit("x"), cut.branch().commit("y"));
    assert_eq!(common_ancestor(&x, &y).unwrap(), cut.version_id());
    assert!(merge(&x, &y, "m").is_ok());
}

/// Follows a random stream with an index built once: the history is cut every few commits, and
/// the index moves to the new root itself or straight past it. Its answers must equal those of
/// an index built on the version.
macro_rules! follows {
    ($directed:expr, $build:expr, $read:expr) => {
        for seed in 0..6u64 {
            let (mut g, mut m, mut rng) = start($directed, 100 + seed);
            let first = g.commit("start");
            let mut index = $build(&first);
            for step in 1..=60 {
                for _ in 0..rng.below(3) {
                    change(&mut g, &mut m, &mut rng);
                }
                let mut now = g.commit("");
                index = index.at(&now).unwrap();
                if step % 7 == 0 {
                    now = now.without_history();
                    g = now.branch();
                    if rng.below(2) == 0 {
                        index = index.at(&now).unwrap();
                        assert_ne!(index.mode(), UpdateMode::Rebuild);
                        assert_eq!($read(&index), $read(&$build(&now)));
                    }
                    change(&mut g, &mut m, &mut rng);
                    now = g.commit("after the cut");
                    index = index.at(&now).unwrap();
                }
                assert_eq!(content(&now), m.edges);
                assert!(now.depth() < 9);
                assert_eq!(
                    $read(&index),
                    $read(&$build(&now)),
                    "seed {seed} step {step}"
                );
            }
        }
    };
}

#[test]
fn shortest_paths_follow_across_cuts() {
    for directed in [true, false] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            for direction in [Direction::Forward, Direction::Reverse] {
                let options = SsspOptions::new()
                    .with_policy(policy)
                    .with_direction(direction);
                follows!(
                    directed,
                    |s: &Snapshot| ShortestPaths::build_with(s, "n00", options).unwrap(),
                    |p: &ShortestPaths| (p.version_id(), p.distances())
                );
            }
        }
    }
}

#[test]
fn a_long_stream_with_cuts_stays_exact() {
    // The oracle never sees the library: a map of the edges and Bellman-Ford.
    let (mut g, mut m, mut rng) = start(false, 77);
    let options = SsspOptions::new().with_policy(UpdatePolicy::Dynamic);
    let mut paths = ShortestPaths::build_with(&g.commit("start"), "n03", options).unwrap();
    let mut across = 0;
    for step in 1..=1500 {
        change(&mut g, &mut m, &mut rng);
        let mut now = g.commit_at("", step).unwrap();
        paths = paths.at(&now).unwrap();
        if step % 50 == 0 {
            now = now.without_history();
            paths = paths.at(&now).unwrap();
            assert_eq!(paths.mode(), UpdateMode::Incremental);
            assert_eq!(paths.stats().changed_labels, 0);
            assert_eq!((paths.version_id(), now.depth()), (now.version_id(), 0));
            g = now.branch();
            across += 1;
        }
        if step % 10 == 0 {
            for (id, d) in m.distances("n03") {
                assert_eq!(paths.distance_to(&id).unwrap(), d, "step {step}, {id}");
            }
        }
    }
    assert_eq!(across, 30);
}

#[test]
fn directed_indexes_follow_across_cuts() {
    let dynamic = UpdatePolicy::Dynamic;
    follows!(
        true,
        |s: &Snapshot| StrongComponents::build_with(s, dynamic).unwrap(),
        |c: &StrongComponents| c.components()
    );
    follows!(
        true,
        |s: &Snapshot| Components::build_with(
            s,
            ConnectivityOptions::new()
                .with_weak(true)
                .with_policy(dynamic)
        )
        .unwrap(),
        |c: &Components| c.components()
    );
    follows!(
        true,
        |s: &Snapshot| MaxFlow::build_with(s, "n00", "n11", dynamic).unwrap(),
        |f: &MaxFlow| (f.value(), f.cut_edges())
    );
    follows!(
        true,
        |s: &Snapshot| Dominators::build_with(s, "n00", dynamic).unwrap(),
        |d: &Dominators| (0..N)
            .map(|i| d.idom(&node(i)).unwrap())
            .collect::<Vec<_>>()
    );
    follows!(
        true,
        |s: &Snapshot| Datalog::build_with(
            s,
            "reach(X, Y) :- edge(X, Y, _). reach(X, Z) :- reach(X, Y), edge(Y, Z, _).",
            DatalogOptions::new().with_policy(dynamic)
        )
        .unwrap(),
        |d: &Datalog| d.relation("reach").unwrap()
    );
    follows!(
        true,
        |s: &Snapshot| StandingQuery::build_with(
            s,
            "MATCH (a)-[r]->(b) WHERE weight(r) < 15 RETURN id(a), id(b), weight(r)",
            &Default::default(),
            StandingOptions::new().with_policy(dynamic)
        )
        .unwrap(),
        |q: &StandingQuery| q.result().rows
    );
    follows!(
        true,
        |s: &Snapshot| Index::build(EdgeWeights, s).unwrap(),
        |i: &Index<EdgeWeights>| *i.state()
    );
    // Versions are compared by content here, so these two never depended on the path.
    follows!(
        true,
        |s: &Snapshot| LocalIndex::build::<Error>(s, 1, |s, id| Ok(Value::Int(
            s.out_degree(id)? as i64
        )))
        .map(|i| Moving(i, |i, s| i
            .at::<Error>(s, |s, id| Ok(Value::Int(s.out_degree(id)? as i64)))))
        .unwrap(),
        |i: &Moving<LocalIndex>| i.0.values()
    );
}

#[test]
fn undirected_indexes_follow_across_cuts() {
    let dynamic = UpdatePolicy::Dynamic;
    follows!(
        false,
        |s: &Snapshot| Components::build_with(s, ConnectivityOptions::new().with_policy(dynamic))
            .unwrap(),
        |c: &Components| c.components()
    );
    follows!(
        false,
        |s: &Snapshot| Triangles::build_with(s, dynamic).unwrap(),
        |t: &Triangles| (0..N)
            .map(|i| t.triangles(&node(i)).unwrap())
            .collect::<Vec<_>>()
    );
    follows!(
        false,
        |s: &Snapshot| CoreNumbers::build_with(s, dynamic).unwrap(),
        |c: &CoreNumbers| c.core_numbers()
    );
    follows!(
        false,
        |s: &Snapshot| SpanningForest::build_with(s, dynamic).unwrap(),
        |f: &SpanningForest| f.total_weight()
    );
}

#[test]
fn pagerank_validation_and_reasoning_follow_across_cuts() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        .unwrap();
    let old = PageRankIndex::build(&g.commit("ring"), 0.85, 1e-9).unwrap();
    g.add_edge("a", "c", 1).unwrap();
    let v = g.commit("chord");
    let cut = v.without_history();
    let moved = old.at(&v).unwrap().at(&cut).unwrap();
    let fresh = PageRankIndex::build(&cut, 0.85, 1e-9).unwrap();
    for ((x, p), (y, q)) in moved.scores().iter().zip(fresh.scores()) {
        assert!(*x == y && (p - q).abs() < 1e-8);
    }

    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix e: <http://e/> .\n\
                  e:S a sh:NodeShape ; sh:targetSubjectsOf e:p ; \
                  sh:property [ sh:path e:p ; sh:maxCount 1 ] .";
    let shapes = Shapes::parse(shapes, Format::Turtle, None).unwrap();
    let load = |g: &mut Graph, text: &str| {
        rdf::load_into(g, text, Format::NTriples, &ParseOptions::default()).unwrap();
    };
    let one = "<http://e/x> <http://e/p> <http://e/y> .\n";
    let mut g = Graph::new_multi(true);
    load(&mut g, one);
    let v = g.commit("one");
    let validator = Validator::build_with(&v, &shapes, UpdatePolicy::Dynamic, None).unwrap();
    let cut = v.without_history();
    let validator = validator.at(&cut).unwrap();
    assert!(validator.results().is_empty());
    let mut g = cut.branch();
    load(
        &mut g,
        &format!("{one}<http://e/x> <http://e/p> <http://e/z> .\n"),
    );
    let two = g.commit("two");
    let validator = validator.at(&two).unwrap();
    assert_eq!(validator.results().len(), 1);
    assert_eq!(
        *validator.results(),
        *Validator::build(&two, &shapes).unwrap().results()
    );

    let sub = "<http://www.w3.org/2000/01/rdf-schema#subClassOf>";
    let mut g = Graph::new_multi(true);
    load(&mut g, &format!("<http://e/A> {sub} <http://e/B> .\n"));
    let v = g.commit("one");
    let reasoner = Reasoner::build_with(
        &v,
        Profile::Rdfs,
        DatalogOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap();
    let cut = v.without_history();
    let mut g = cut.branch();
    load(
        &mut g,
        &format!("<http://e/A> {sub} <http://e/B> .\n<http://e/B> {sub} <http://e/C> .\n"),
    );
    let two = g.commit("two");
    // At most one superclass for e:A: its second one is entailed only.
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix e: <http://e/> .\n\
                  @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                  e:S sh:targetNode e:A ; sh:property [ sh:path rdfs:subClassOf ; sh:maxCount 1 ] .";
    let shapes = Shapes::parse(shapes, Format::Turtle, None).unwrap();
    let validator = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic).unwrap();
    let across = validator.at(&cut).unwrap();
    assert_eq!((across.result_count(), across.snapshot().depth()), (0, 0));
    assert_eq!(across.at(&two).unwrap().result_count(), 1);
    let reasoner = reasoner.at(&cut).unwrap().at(&two).unwrap();
    assert_eq!(validator.at_reasoner(&reasoner).unwrap().result_count(), 1);
    let inferred = (
        "http://e/A",
        "http://www.w3.org/2000/01/rdf-schema#subClassOf",
        "http://e/C",
    );
    assert!(
        reasoner
            .triples()
            .iter()
            .any(|(s, p, o)| (&**s, &**p, &**o) == inferred)
    );
    assert_eq!(
        reasoner.triples(),
        Reasoner::build(&two, Profile::Rdfs).unwrap().triples()
    );
}
#[test]
fn only_an_index_of_the_cut_version_moves_on() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    let v1 = g.commit("v1");
    g.add_edge("a", "b", 4).unwrap();
    let v2 = g.commit("v2");
    let (early, late) = (
        ShortestPaths::build(&v1, "a").unwrap(),
        ShortestPaths::build(&v2, "a").unwrap(),
    );
    let cut = v2.without_history();
    let again = cut.without_history();
    let gone = |r: Result<ShortestPaths>| matches!(r, Err(Error::NotDescendant { .. }));
    // What happened between v1 and v2 is not part of the new history.
    assert!(gone(early.at(&cut)));
    assert_eq!(late.at(&cut).unwrap().distance_to("b").unwrap(), Some(4));
    // Each cut is a step of its own.
    assert!(gone(late.at(&again)));
    assert!(late.at(&cut).unwrap().at(&again).is_ok());
    // There is no way back, and none between two histories started from one version.
    let other = v2.without_history();
    let on_cut = late.at(&cut).unwrap();
    assert!(gone(on_cut.at(&v2)) && gone(on_cut.at(&other)) && gone(on_cut.at(&v1)));
    // A sibling of the cut version with a larger version number is no descendant either.
    let sibling = v1.branch().commit("sibling");
    assert!(gone(late.at(&sibling)) && gone(on_cut.at(&sibling)));
}

#[test]
fn a_repository_stores_a_cut_history_from_its_root() {
    let dir = std::env::temp_dir().join(format!("chronograph-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = Repository::init(&dir).unwrap();
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.commit("one");
    g.add_edge("a", "b", 1).unwrap();
    let cut = g.commit_at("two", 5).unwrap().without_history();
    let mut g = cut.branch();
    g.set_weight("a", "b", 2).unwrap();
    let tip = g.commit_at("three", 6).unwrap();
    let id = repo.publish("main", &tip, None).unwrap().commit_id();
    let loaded = Repository::open(&dir).unwrap().load(id).unwrap();
    assert_eq!(loaded.content_digest(), tip.content_digest());
    let log: Vec<CommitInfo> = repo.log(id).unwrap();
    let messages: Vec<&str> = log.iter().map(|c| &*c.message).collect();
    assert_eq!(messages, ["two", "three"]);
    assert_eq!(log[0].parent, None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An index from outside the library: the sum of all edge weights.
#[derive(Debug)]
struct EdgeWeights;

impl IncrementalAlgorithm for EdgeWeights {
    type State = i128;

    fn build(&self, snapshot: &Snapshot) -> Result<i128> {
        Ok(snapshot.edges().iter().map(|e| i128::from(e.2)).sum())
    }

    fn advance(&self, state: &i128, delta: &DeltaPath<'_>, _: &Snapshot) -> Result<Updated<i128>> {
        let mut sum = *state;
        for commit in delta.steps() {
            for e in commit.edges() {
                sum += i128::from(e.after.unwrap_or(0)) - i128::from(e.before.unwrap_or(0));
            }
        }
        Ok(Updated::incremental(sum))
    }
}

/// `at` with the one-argument form of the other indexes, for one that needs its function again.
struct Moving<I>(I, fn(&I, &Snapshot) -> Result<I>);

impl<I> Moving<I> {
    fn at(&self, s: &Snapshot) -> Result<Self> {
        Ok(Moving(self.1(&self.0, s)?, self.1))
    }
}

impl Moving<LocalIndex> {
    fn mode(&self) -> UpdateMode {
        self.0.mode()
    }
}

#[test]
fn cuts_work_from_other_threads() {
    let (mut g, _, _) = start(true, 3);
    let v = Arc::new(g.commit("v"));
    let cuts: Vec<Snapshot> = (0..4)
        .map(|_| {
            let v = v.clone();
            std::thread::spawn(move || v.without_history())
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    for (i, c) in cuts.iter().enumerate() {
        assert_eq!(c.content_digest(), v.content_digest());
        assert!(cuts[..i].iter().all(|d| d.version_id() != c.version_id()));
    }
}
