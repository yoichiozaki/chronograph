//! Computations that are stopped at every single one of their polls.

use std::collections::BTreeMap;
use std::convert::identity;
use std::fmt::Debug;
use std::sync::mpsc::{Sender, channel};
use std::thread::ThreadId;

use super::{CancelToken, Large, collect, poll, run, run_until};
use crate::lp::{LinearProgram, Relation};
use crate::ontology::{Profile, Reasoner};
use crate::rdf::{self, Format, ParseOptions, RdfView};
use crate::shacl::{Shapes, Validator};
use crate::{
    Attrs, Components, ConnectivityOptions, CoreNumbers, Datalog, Dominators, Graph, GraphDiff,
    MaxFlow, Nodes, PageRankIndex, ShortestPaths, Snapshot, SpanningForest, SsspOptions,
    StandingQuery, StrongComponents, Triangles, UpdatePolicy, Value, algorithms, diff, execute,
    merge, merge_with, query, rebase, sparql,
};

/// Calls `attempt` with the numbers of the polls, from 0 on, as long as it says that this one has
/// stopped something. Returns how many did. (After the first ones, not every number is tried.)
fn at_every_poll(mut attempt: impl FnMut(usize) -> bool) -> usize {
    let (mut n, mut stopped) = (0, 0);
    while attempt(n) {
        stopped += 1;
        n += 1 + n / 40;
    }
    stopped
}

/// What a version holds and what it changed, without anything that differs between two lineages.
fn content(s: &Snapshot) -> (Vec<u8>, GraphDiff) {
    (s.to_bytes(), diff(&s.parent().unwrap(), s).unwrap())
}

#[test]
fn what_a_stopped_computation_has_collected_is_released_elsewhere() {
    /// Says on which thread it is dropped.
    struct Item(Sender<ThreadId>);
    impl Drop for Item {
        fn drop(&mut self) {
            self.0.send(std::thread::current().id()).unwrap();
        }
    }
    let here = std::thread::current().id();
    let (dropped, threads) = channel();
    let items = || {
        let item = |_| {
            poll();
            Item(dropped.clone())
        };
        (0..10).map(item)
    };
    // Stopped at the sixth item, and at the end while something else holds the items.
    assert!(run_until(5, || collect(items())).is_none());
    assert!((0..5).all(|_| threads.recv().unwrap() != here));
    let hold = || {
        let mut held = Large::new(BTreeMap::new());
        held.insert(1, items().collect::<Vec<_>>());
        poll();
    };
    assert!(run_until(10, hold).is_none());
    assert!((0..10).all(|_| threads.recv().unwrap() != here));
    // One that ends releases everything itself.
    assert_eq!(run_until(100, || collect(items()).len()), Some(10));
    drop(Large::new(items().collect::<Vec<_>>()));
    assert!(threads.try_iter().take(20).all(|thread| thread == here));
    assert!(threads.try_recv().is_err());
}

struct Edit {
    name: &'static str,
    /// Whether a cancellation can stop it once it has begun.
    stops: bool,
    run: Box<dyn Fn(&mut Graph)>,
}

/// An edit that finishes once it has begun.
fn finishes(name: &'static str, run: impl Fn(&mut Graph) + 'static) -> Edit {
    let run = Box::new(run);
    Edit {
        name,
        stops: false,
        run,
    }
}

/// An edit that can be stopped, and is undone then.
fn stops(name: &'static str, run: impl Fn(&mut Graph) + 'static) -> Edit {
    let run = Box::new(run);
    Edit {
        name,
        stops: true,
        run,
    }
}

/// Stops every edit at each of its polls, on a workspace of `base` with the changes of `pending`:
/// the workspace is as before then, and so is the lineage, which has forgotten the new IDs.
fn each_happens_or_not(base: &Snapshot, pending: fn(&mut Graph), edits: &[Edit]) {
    let commit = |g: &mut Graph| content(&g.commit("changed"));
    let alone = |edit: &dyn Fn(&mut Graph)| {
        let mut g = Snapshot::from_bytes(&base.to_bytes()).unwrap().branch();
        pending(&mut g);
        edit(&mut g);
        commit(&mut g)
    };
    let before = alone(&|_| {});
    for Edit { name, stops, run } in edits {
        let after = alone(run);
        assert!(before != after, "{name} changes nothing");
        let stopped = at_every_poll(|n| {
            let mut g = base.branch();
            pending(&mut g);
            let ids = g.lineage.symbols.len();
            let (copies, dirty) = (g.storage_stats(), g.has_uncommitted_edits());
            let stopped = run_until(n, || run(&mut g)).is_none();
            if stopped {
                assert_eq!(g.lineage.symbols.len(), ids, "{name} at poll {n}");
                assert_eq!(
                    (g.storage_stats(), g.has_uncommitted_edits()),
                    (copies, dirty)
                );
                assert!(g.claims.is_none() && !g.unlocked);
            }
            let expected = if stopped { &before } else { &after };
            assert!(commit(&mut g) == *expected, "{name} at poll {n}");
            stopped
        });
        // (One that finishes may still be stopped before it begins.)
        assert!(!stops || stopped > 9, "{name} was stopped {stopped} times");
    }
}

/// A graph of 40 nodes, whose handles are not in the order of their IDs, with attributes.
fn items(directed: bool) -> Snapshot {
    let mut g = Graph::new(directed);
    let id = |i: usize| format!("n{:02}", i * 17 % 40);
    g.add_nodes((0..40).map(id).collect::<Vec<_>>()).unwrap();
    let pairs = (0..40).flat_map(|i| [(i, (i * 7 + 3) % 40), (i, (i * 3 + 11) % 40)]);
    let mut edges = BTreeMap::new();
    for (k, (u, v)) in pairs.enumerate() {
        let (u, v) = if directed {
            (u, v)
        } else {
            (u.min(v), u.max(v))
        };
        edges.insert((u, v), 1 + k as u64 % 5);
    }
    g.add_edges(edges.into_iter().map(|((u, v), w)| (id(u), id(v), w)))
        .unwrap();
    for (key, factor) in [("rank", 1), ("number", 6)] {
        let value = |i: usize| Value::Int(i as i64 % (7 * factor));
        g.set_node_attrs((0..40).map(|i| (id(i), key, value(i))))
            .unwrap();
    }
    g.commit("items")
}

/// Uncommitted changes that overlap with those of the edits.
fn some_changes(g: &mut Graph) {
    g.add_node("pending").unwrap();
    g.set_node_attr("n03", "rank", 9i64).unwrap();
    g.remove_node("n21").unwrap();
    if g.lineage.multi {
        g.add_parallel_edge("n05", "pending", Some("k"), 2, Attrs::new())
            .unwrap();
    } else {
        g.add_edge("n05", "pending", 4).unwrap();
        g.set_edge_attr("n05", "pending", "since", 1i64).unwrap();
    }
}

#[test]
fn an_edit_or_a_statement_happens_as_a_whole_or_not_at_all() {
    fn new(prefix: &str) -> Vec<String> {
        (0..90)
            .map(|i| format!("{prefix}{:02}", i * 7 % 90))
            .collect()
    }
    /// The nodes from before that are still there.
    fn old(count: usize) -> impl Iterator<Item = String> {
        (0..count).filter(|i| *i != 21).map(|i| format!("n{i:02}"))
    }
    let statement = |name: &'static str, text: &'static str| {
        stops(name, move |g| {
            drop(execute(g, text, &BTreeMap::new()).unwrap())
        })
    };
    let base = items(true);
    let mut other = base.branch();
    other.remove_nodes(old(20).skip(10)).unwrap();
    // It names no node: some come with their first edge, and others go with the last one.
    let edges = GraphDiff {
        added_edges: new("z")
            .iter()
            .map(|n| (n.as_str().into(), "n01".into(), 2))
            .collect(),
        removed_nodes: Vec::new(),
        ..diff(&base, &other.commit("without some")).unwrap()
    };
    let edits = [
        finishes("add_nodes", |g| g.add_nodes(new("x")).unwrap()),
        finishes("add_edges", |g| {
            let tails = old(40).filter(|n| n != "n05");
            g.add_edges(tails.map(|n| (n, "pending".into(), 3)))
                .unwrap();
        }),
        finishes("remove_nodes", |g| g.remove_nodes(old(30)).unwrap()),
        finishes("set_node_attrs", |g| {
            g.set_node_attrs(old(40).map(|n| (n, "seen", Value::Bool(true))))
                .unwrap();
        }),
        finishes("remove_node_attrs", |g| {
            g.remove_node_attrs(old(40).map(|n| (n, "rank"))).unwrap();
        }),
        stops("apply_diff", |g| {
            let name = |n: &String| n.as_str().into();
            g.apply_diff(&GraphDiff {
                added_nodes: new("y").iter().map(name).collect(),
                added_edges: new("y")
                    .iter()
                    .map(|n| (name(n), "n01".into(), 2))
                    .collect(),
                node_attr_changes: vec![("n02".into(), "new".into(), None, Some(Value::Int(1)))],
                ..GraphDiff::default()
            })
            .unwrap();
        }),
        stops("apply_diff_with", move |g| {
            g.apply_diff_with(&edges, Nodes::Implied).unwrap();
        }),
        statement(
            "create",
            "MATCH (a)-->(b) WHERE a.rank < b.rank
             CREATE (:Pair {name: id(a) + id(b), sum: a.rank + b.rank})-[:OF {n: 1}]->(a)",
        ),
        statement(
            "set, remove and delete",
            "MATCH (a)-[r]->(b) SET a.near = a.number, r.seen = true REMOVE b.rank
             WITH a WHERE a.near < 9 DETACH DELETE a",
        ),
        statement(
            "merge",
            "UNWIND range(0, 60) AS i MERGE (n:M {name: 'm' + toString(i % 50)}) SET n.i = i % 50",
        ),
    ];
    each_happens_or_not(&base, some_changes, &edits);
}

#[test]
fn parallel_edges_and_triples_change_as_a_whole_or_not_at_all() {
    let mut g = Graph::new_multi(true);
    g.add_nodes((0..30).map(|i| format!("n{i:02}")).collect::<Vec<_>>())
        .unwrap();
    let edges = |key: &'static str, factor: usize| {
        let ends = move |i: usize| (format!("n{i:02}"), format!("n{:02}", (i * factor + 2) % 30));
        (0..30)
            .filter(move |i| *i != 21 && (i * factor + 2) % 30 != 21)
            .map(move |i| {
                let (u, v) = ends(i);
                (u, v, Some(key), 1, [("a", Value::Int(i as i64))])
            })
    };
    g.add_parallel_edges(edges("k", 7)).unwrap();
    let base = g.commit("parallel");
    let edits = [finishes("add_parallel_edges", move |g| {
        g.add_parallel_edges(edges("l", 7).chain(edges("m", 11)))
            .unwrap();
    })];
    each_happens_or_not(&base, some_changes, &edits);

    fn text(version: usize) -> String {
        let statements = |i: usize| {
            let (o, b) = (i * version % 17, i % 5);
            format!(
                "<urn:s{i}> <urn:p> <urn:o{o}> ; <urn:q> _:b{b} , \"{i}\" {{| <urn:by> {version} |}} .
                 _:b{b} <urn:r> <urn:o{i}> .\n"
            )
        };
        (0..40).map(statements).collect()
    }
    let load = |version: usize| {
        let text = text(version);
        move |g: &mut Graph| {
            rdf::load_into(g, &text, Format::Turtle, &ParseOptions::default()).unwrap()
        }
    };
    let mut g = Graph::new_multi(true);
    load(3)(&mut g);
    let base = g.commit("triples");
    let base_of_three = base.to_bytes();
    let more = text(5);
    let edits = [
        stops("load_into", load(4)),
        stops("append_into", move |g| {
            rdf::append_into(g, &more, Format::Turtle, &ParseOptions::default()).unwrap()
        }),
        stops("update", |g| {
            let text = "INSERT { ?o <urn:back> ?s . ?s <urn:n> ?n }
                        WHERE { ?s <urn:p> ?o BIND(STR(?s) AS ?n) } ;
                        DELETE { ?s <urn:q> ?b } WHERE { ?s <urn:q> ?b ; <urn:p> <urn:o3> }";
            sparql::update(g, text, &sparql::UpdateOptions::default()).unwrap();
        }),
    ];
    let pending = |g: &mut Graph| {
        let key = Some("urn:pending");
        g.add_parallel_edge("urn:s1", "urn:o1", key, 1, Attrs::new())
            .unwrap();
    };
    each_happens_or_not(&base, pending, &edits);
    // An empty workspace takes a document at once. (Its lineage must not know the IDs from before.)
    let empty = Graph::new_multi(true).commit("empty");
    each_happens_or_not(&empty, |_| {}, &[stops("load_into", load(3))]);
    let load = load(3);
    let stopped = at_every_poll(|n| {
        let mut g = Graph::new_multi(true);
        let stopped = run_until(n, || load(&mut g)).is_none();
        if stopped {
            // Nobody else has seen these IDs, so the next ones have the first handles.
            assert_eq!((g.node_count(), g.lineage.symbols.len()), (0, 0));
            g.add_node("next").unwrap();
            assert_eq!(g.lineage.symbols.lookup("next"), Some(0));
            g.remove_node("next").unwrap();
            load(&mut g);
        }
        let loaded = g.commit("triples").to_bytes();
        assert!(loaded == base_of_three, "at poll {n}");
        stopped
    });
    assert!(stopped > 9);
}

/// Stops `read` at each of its polls and then lets it finish, on something that `make` makes anew
/// each time: the result is that of a call that nothing disturbs.
fn read_again<T, R: PartialEq + Debug>(name: &str, make: impl Fn() -> T, read: impl Fn(&T) -> R) {
    let expected = read(&make());
    let stopped = at_every_poll(|n| {
        let subject = make();
        let stopped = run_until(n, || read(&subject)).is_none();
        assert!(read(&subject) == expected, "{name} after poll {n}");
        stopped
    });
    assert!(stopped > 0, "{name} never polls");
}

#[test]
fn what_is_kept_for_later_is_right_after_a_computation_was_stopped() {
    let base = items(true);
    let copy = || Snapshot::from_bytes(&base.to_bytes()).unwrap();
    let params = BTreeMap::new();
    read_again("content digest", copy, |s| s.content_digest());
    read_again("commit ID", copy, |s| s.commit_id());
    read_again("dense adjacency", copy, algorithms::in_degree_centrality);
    // Lookups by attribute keep their indexes with the version and with the lineage.
    let text = "MATCH (n {rank: 3}) RETURN n ORDER BY id(n)";
    let next = || {
        let s = copy();
        query(&s, text, &params).unwrap();
        let mut g = s.branch();
        g.set_node_attrs((0..20).map(|i| (format!("n{i:02}"), "rank", Value::Int(3))))
            .unwrap();
        (s, g.commit("next"))
    };
    read_again("lookup", next, |(_, s)| query(s, text, &params).unwrap());
    // The set of a list is made when a row first needs it, here not before the second version of a
    // standing query, which keeps it.
    let watched = || {
        let s = copy();
        let text = "MATCH (n:New) WHERE n.rank IN range(1, 90) RETURN n, n.rank";
        let standing = StandingQuery::build(&s, text, &params).unwrap();
        let mut g = s.branch();
        g.set_node_attrs((0..20).map(|i| (format!("n{i:02}"), "label", "New".into())))
            .unwrap();
        (standing, g.commit("next"))
    };
    read_again("set of a list", watched, |(standing, s)| {
        standing.at(s).unwrap().result()
    });
    let triples = || {
        let line = |i: usize| format!("<urn:s{i}> <urn:p> <urn:s{}> .\n", i * 7 % 30);
        let text: String = (0..30).map(line).collect();
        rdf::parse(&text, Format::NTriples, &ParseOptions::default(), "").unwrap()
    };
    read_again("SPARQL index", triples, |s| {
        let text = "SELECT ?a ?c { ?a <urn:p>+ ?c } ORDER BY ?a ?c";
        let result = sparql::query(s, text, &sparql::QueryOptions::default());
        format!("{:?}", result.unwrap())
    });
    let view = || RdfView::new(&triples()).unwrap();
    read_again("predicate index", view, |v| {
        v.quads_with_predicate("urn:p").to_vec()
    });
    // New versions of a lineage.
    let two = || {
        let s = copy();
        let (mut ours, mut theirs) = (s.branch(), s.branch());
        ours.add_nodes(["o1", "o2"]).unwrap();
        ours.set_node_attr("n01", "rank", 100i64).unwrap();
        theirs.add_nodes(["t1", "t2"]).unwrap();
        theirs.add_edge("t1", "n01", 7).unwrap();
        theirs.commit("one");
        theirs.set_node_attr("n02", "rank", 100i64).unwrap();
        (ours.commit("ours"), theirs.commit("two"))
    };
    read_again("merge", two, |(a, b)| content(&merge(a, b, "").unwrap()));
    let implied = |(a, b): &(Snapshot, Snapshot)| {
        content(&merge_with(a, b, "", None, Nodes::Implied).unwrap())
    };
    read_again("merge with implied nodes", two, implied);
    read_again("rebase", two, |(a, b)| content(&rebase(b, a).unwrap()));
}

/// Stops the step of an index from one version to the next at each of its polls.
fn moves_on<I, R: PartialEq + Debug>(
    name: &str,
    directed: bool,
    build: impl Fn(&Snapshot, UpdatePolicy) -> crate::Result<I>,
    at: impl Fn(&I, &Snapshot) -> crate::Result<I>,
    result: impl Fn(&I) -> R,
) {
    let s = items(directed);
    let edges = s.edges();
    let some = |step: usize| {
        edges
            .iter()
            .step_by(step)
            .map(|(u, v, _)| (u.clone(), v.clone()))
    };
    let mut g = s.branch();
    g.set_weights(some(5).map(|(u, v)| (u, v, 9))).unwrap();
    g.remove_edges(some(9)).unwrap();
    g.add_node("new").unwrap();
    g.add_edges([("n04", "new", 1), ("new", "n30", 2)]).unwrap();
    g.set_node_attr("n07", "rank", 3i64).unwrap();
    let next = g.commit("next");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let index = build(&s, policy).unwrap();
        let fresh = build(&next, policy).unwrap();
        read_again(name, || (), |()| result(&at(&index, &next).unwrap()));
        assert!(
            result(&at(&index, &next).unwrap()) == result(&fresh),
            "{name}"
        );
        read_again(name, || (), |()| result(&build(&next, policy).unwrap()));
    }
}

#[test]
fn a_standing_sparql_query_moves_on_after_a_cancelled_step() {
    let doc = "<urn:a> <urn:p> <urn:b> . <urn:c> <urn:p> <urn:d> .";
    let v = rdf::parse(doc, Format::Turtle, &ParseOptions::default(), "").unwrap();
    let text = "SELECT ?s { ?s <urn:p> ?o FILTER NOT EXISTS { ?o <urn:q> ?s } } ORDER BY ?s";
    let q = sparql::standing_query(&v, text, &Default::default()).unwrap();
    let mut g = v.branch();
    sparql::update(
        &mut g,
        "INSERT DATA { <urn:b> <urn:q> <urn:a> }",
        &Default::default(),
    )
    .unwrap();
    let next = g.commit("block a");
    read_again(
        "standing SPARQL",
        || q.clone(),
        |q| {
            let later = q.at(&next).unwrap();
            (later.result(), q.changes(&later).unwrap())
        },
    );
    for s in [&v, &next] {
        assert_eq!(
            q.at(s).unwrap().result(),
            sparql::query(s, text, &Default::default()).unwrap()
        );
    }
}

#[test]
fn an_index_moves_on_after_its_step_was_stopped() {
    let sssp = |s: &Snapshot, policy| {
        ShortestPaths::build_with(s, "n00", SsspOptions::new().with_policy(policy))
    };
    let shortest = |i: &ShortestPaths| (i.distances(), i.tree());
    moves_on("shortest paths", true, sssp, ShortestPaths::at, shortest);
    let connected = |s: &Snapshot, policy| {
        Components::build_with(s, ConnectivityOptions::new().with_policy(policy))
    };
    moves_on(
        "components",
        false,
        connected,
        Components::at,
        Components::components,
    );
    let strong = StrongComponents::components;
    moves_on(
        "strong components",
        true,
        StrongComponents::build_with,
        StrongComponents::at,
        strong,
    );
    let cores = CoreNumbers::core_numbers;
    moves_on(
        "core numbers",
        false,
        CoreNumbers::build_with,
        CoreNumbers::at,
        cores,
    );
    let dominators = |s: &Snapshot, policy| Dominators::build_with(s, "n00", policy);
    moves_on(
        "dominators",
        true,
        dominators,
        Dominators::at,
        Dominators::tree,
    );
    let forest = |i: &SpanningForest| i.edges();
    moves_on(
        "forest",
        false,
        SpanningForest::build_with,
        SpanningForest::at,
        forest,
    );
    let counts = |i: &Triangles| i.triangles("n05").unwrap();
    moves_on(
        "triangles",
        false,
        Triangles::build_with,
        Triangles::at,
        counts,
    );
    let flow = |s: &Snapshot, policy| MaxFlow::build_with(s, "n00", "n30", policy);
    moves_on("flow", true, flow, MaxFlow::at, MaxFlow::value);
    let ranks = |s: &Snapshot, _| PageRankIndex::build(s, 0.85, 1e-6);
    let nodes = |i: &PageRankIndex| i.scores().len();
    moves_on("PageRank", true, ranks, PageRankIndex::at, nodes);
    let rules = "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z).";
    let datalog = |s: &Snapshot, _| Datalog::build(s, rules);
    let reach = |i: &Datalog| i.relation("reach").unwrap();
    moves_on("Datalog", true, datalog, Datalog::at, reach);
    let text = "MATCH (a)-->(b) RETURN a.rank AS rank, count(b) ORDER BY rank";
    let standing = |s: &Snapshot, _| StandingQuery::build(s, text, &BTreeMap::new());
    moves_on(
        "standing query",
        true,
        standing,
        StandingQuery::at,
        StandingQuery::result,
    );
}

#[test]
fn diff_inverse_and_composition_stop_and_retry() {
    let add = GraphDiff {
        added_nodes: (0..128).map(|i| format!("{i:03}").into()).collect(),
        ..Default::default()
    };
    let remove = add.inverse();
    for n in [10, 64, 120] {
        assert!(run_until(n, || add.inverse()).is_none());
        assert_eq!(add.inverse(), remove);
    }
    for n in [10, 160, 320] {
        assert!(run_until(n, || add.then(&remove, true)).is_none());
        assert!(add.then(&remove, true).unwrap().is_empty());
    }
}

/// Unlike `at_every_poll`, skip no polls. Start cold each time, but retry on the very same
/// inputs. Keep the checks and result extraction outside the fuse.
fn consecutive<T, R, A: PartialEq + Debug>(
    name: &str,
    make: impl Fn() -> T,
    call: impl Fn(&mut T) -> R,
    unchanged: impl Fn(&T),
    answer: impl Fn(T, R) -> A,
) {
    let mut clean = make();
    let result = call(&mut clean);
    let expected = answer(clean, result);
    for n in 0.. {
        let mut input = make();
        // The fuse cancels the outermost token. Catch its error before it becomes an Option.
        let result = run(&CancelToken::new(), || run_until(n, || call(&mut input)));
        match result {
            Err(crate::Error::Cancelled { timed_out: false }) => {
                unchanged(&input);
                let retry = call(&mut input);
                assert_eq!(answer(input, retry), expected, "{name} after poll {n}");
            }
            Ok(Some(done)) => {
                assert!(n > 0, "{name} never polls");
                assert_eq!(answer(input, done), expected, "{name} at completion");
                break;
            }
            _ => panic!("{name} did not report cancellation at poll {n}"),
        }
    }
}

fn small(directed: bool) -> Snapshot {
    let mut g = Graph::new(directed);
    g.add_nodes(["c", "a", "b"]).unwrap();
    g.add_edges([("b", "c", 1), ("a", "c", 4), ("a", "b", 2)])
        .unwrap();
    g.set_node_attr("b", "rank", 3i64).unwrap();
    g.set_edge_attr("a", "b", "seen", true).unwrap();
    g.commit("triangle")
}

fn on_version<R, A: PartialEq + Debug>(
    name: &str,
    version: &Snapshot,
    call: impl Fn(&Snapshot) -> R,
    answer: impl Fn(R) -> A,
) {
    let bytes = version.to_bytes();
    consecutive(
        name,
        || Snapshot::from_bytes(&bytes).unwrap(),
        |s| call(s),
        |s| assert_eq!(s.to_bytes(), bytes, "{name} changed the version"),
        |_, result| answer(result),
    );
}

#[test]
fn consecutive_polls_of_snapshots_and_diffs() {
    let s = small(true);
    let bytes = s.to_bytes();
    consecutive(
        "load",
        || (),
        |()| Snapshot::from_bytes(&bytes).unwrap(),
        |()| assert_eq!(s.to_bytes(), bytes),
        |(), loaded| {
            assert_eq!(loaded.to_bytes(), bytes);
        },
    );
    on_version("save", &s, Snapshot::to_bytes, identity);
    on_version("nodes", &s, Snapshot::nodes, identity);
    on_version("edges", &s, Snapshot::edges, identity);
    on_version("node attributes", &s, Snapshot::nodes_with_attrs, identity);
    on_version("edge attributes", &s, Snapshot::edges_with_attrs, identity);
    let mut g = s.branch();
    g.set_weight("a", "b", 5).unwrap();
    g.add_node("d").unwrap();
    g.add_edge("b", "d", 2).unwrap();
    let mid = g.commit("more");
    g.remove_node("c").unwrap();
    g.set_weight("a", "b", 2).unwrap();
    let end = g.commit("less");
    let first = diff(&s, &mid).unwrap();
    let second = diff(&mid, &end).unwrap();
    let before = [&s, &mid, &end].map(Snapshot::to_bytes);
    consecutive(
        "inverse",
        || (),
        |()| first.inverse(),
        |()| assert_eq!(diff(&s, &mid).unwrap(), first),
        |(), inverse| assert_eq!(inverse, diff(&mid, &s).unwrap()),
    );
    consecutive(
        "composition",
        || (),
        |()| first.then(&second, true).unwrap(),
        |()| {
            assert_eq!([&s, &mid, &end].map(Snapshot::to_bytes), before);
            assert_eq!(diff(&s, &mid).unwrap(), first);
            assert_eq!(diff(&mid, &end).unwrap(), second);
        },
        |(), composed| assert_eq!(composed, diff(&s, &end).unwrap()),
    );
}

#[test]
fn consecutive_polls_of_index_builds() {
    let s = small(true);
    on_version(
        "shortest paths",
        &s,
        |s| ShortestPaths::build(s, "a").unwrap(),
        |i| (i.distances(), i.tree()),
    );
    on_version(
        "strong components",
        &s,
        |s| StrongComponents::build(s).unwrap(),
        |i| i.components(),
    );
    on_version(
        "dominators",
        &s,
        |s| Dominators::build(s, "a").unwrap(),
        |i| i.tree(),
    );
    on_version(
        "flow",
        &s,
        |s| MaxFlow::build(s, "a", "c").unwrap(),
        |i| (i.value(), i.cut_edges()),
    );
    on_version(
        "PageRank",
        &s,
        |s| PageRankIndex::build(s, 0.85, 1e-4).unwrap(),
        |i| i.scores(),
    );
    on_version(
        "local",
        &s,
        |s| {
            crate::LocalIndex::build::<crate::Error>(s, 1, |s, n| {
                Ok(Value::Int(s.out_degree(n)? as i64))
            })
            .unwrap()
        },
        |i| i.values(),
    );
    on_version(
        "Datalog",
        &s,
        |s| Datalog::build(s, "link(X, Y) :- edge(X, Y).").unwrap(),
        |i| i.relation("link").unwrap(),
    );
    let text = "MATCH (n {rank: 3}) RETURN id(n)";
    on_version(
        "standing query",
        &s,
        |s| StandingQuery::build(s, text, &BTreeMap::new()).unwrap(),
        |i| i.result(),
    );
    let u = small(false);
    on_version(
        "components",
        &u,
        |s| Components::build(s).unwrap(),
        |i| i.components(),
    );
    on_version(
        "cores",
        &u,
        |s| CoreNumbers::build(s).unwrap(),
        |i| i.core_numbers(),
    );
    on_version(
        "forest",
        &u,
        |s| SpanningForest::build(s).unwrap(),
        |i| i.edges(),
    );
    on_version(
        "triangles",
        &u,
        |s| Triangles::build(s).unwrap(),
        |i| i.node_triangles(),
    );
}

#[test]
fn consecutive_polls_of_rdf_import() {
    let doc = "<urn:a> <urn:p> <urn:b> . _:x <urn:q> <urn:c> .";
    let options = ParseOptions::default();
    let base = rdf::parse("<urn:a> <urn:p> <urn:c> .", Format::Turtle, &options, "").unwrap();
    let bytes = base.to_bytes();
    consecutive(
        "RDF parse",
        || (),
        |()| rdf::parse(doc, Format::Turtle, &options, "").unwrap(),
        |()| assert_eq!(base.to_bytes(), bytes),
        |(), loaded| loaded.to_bytes(),
    );
    for (name, import) in [
        (
            "load",
            rdf::load_into as fn(&mut Graph, &str, Format, &ParseOptions) -> crate::Result<()>,
        ),
        ("append", rdf::append_into),
    ] {
        consecutive(
            name,
            || {
                let parent = Snapshot::from_bytes(&bytes).unwrap();
                let mut g = parent.branch();
                g.set_node_attr("urn:a", "pending", true).unwrap();
                let before = (g.storage_stats(), g.lineage.symbols.len());
                (g, parent, before)
            },
            |(g, ..)| import(g, doc, Format::Turtle, &options).unwrap(),
            |(g, parent, before)| {
                assert_eq!(g.parent_id(), Some(parent.version_id()));
                assert_eq!(parent.to_bytes(), bytes);
                assert_eq!((g.storage_stats(), g.lineage.symbols.len()), *before);
                assert!(g.has_uncommitted_edits());
                assert_eq!((g.node_count(), g.edge_count()), (2, 1));
                assert_eq!(g.node_attrs("urn:a").unwrap()["pending"], Value::Bool(true));
                assert_eq!(
                    g.parallel_edges_between("urn:a", "urn:c").unwrap(),
                    base.parallel_edges().unwrap()
                );
            },
            |(mut g, ..), ()| content(&g.commit("import")),
        );
    }
}

#[test]
fn consecutive_polls_of_rdf_indexes_and_exports() {
    let doc = "<urn:a> <urn:p> <urn:b> .";
    let s = rdf::parse(doc, Format::Turtle, &ParseOptions::default(), "").unwrap();
    on_version(
        "parallel edges",
        &s,
        |s| s.parallel_edges().unwrap(),
        identity,
    );
    on_version(
        "RDF export",
        &s,
        |s| rdf::serialize(s, Format::NTriples, &Default::default()).unwrap(),
        identity,
    );
    let text = "SELECT ?s { ?s <urn:p> ?o }";
    let rows = sparql::query(&s, text, &Default::default()).unwrap();
    let bytes = s.to_bytes();
    use sparql::QueryResult;
    for (name, export) in [
        ("CSV", QueryResult::to_csv as fn(&QueryResult) -> _),
        ("TSV", QueryResult::to_tsv),
        ("JSON", QueryResult::to_json),
        ("XML", QueryResult::to_xml),
    ] {
        consecutive(
            name,
            || rows.clone(),
            |result| export(result).unwrap(),
            |result| {
                assert_eq!(s.to_bytes(), bytes);
                assert_eq!(result, &rows);
            },
            |_, output| output,
        );
    }
    on_version(
        "standing SPARQL",
        &s,
        |s| sparql::standing_query(s, text, &Default::default()).unwrap(),
        |i| i.result(),
    );
    let shapes = Shapes::parse(
        "PREFIX sh: <http://www.w3.org/ns/shacl#>
         <urn:check> a sh:NodeShape ; sh:targetNode <urn:a> ; sh:class <urn:C> .",
        Format::Turtle,
        None,
    )
    .unwrap();
    on_version(
        "SHACL",
        &s,
        |s| Validator::build(s, &shapes).unwrap(),
        |i| i.results(),
    );
    on_version(
        "RDFS",
        &s,
        |s| Reasoner::build(s, Profile::Rdfs).unwrap(),
        |i| i.triples(),
    );
}

#[test]
fn consecutive_polls_of_linear_programs() {
    let variables = || {
        let mut lp = LinearProgram::maximize();
        for cost in [3i64, 2] {
            lp.add_variable(cost.into(), Some(0i64.into()), None)
                .unwrap();
        }
        lp
    };
    let constrain = |lp: &mut LinearProgram| {
        lp.add_constraint(
            [(1, 1i64.into()), (0, 1i64.into())],
            Relation::LessEqual,
            4i64.into(),
        )
        .unwrap()
    };
    consecutive(
        "add constraint",
        variables,
        constrain,
        |lp| assert_eq!(lp.constraint_count(), 0),
        |lp, row| (row, lp.solve().unwrap().into_parts()),
    );
    let mut lp = variables();
    constrain(&mut lp);
    let solution = lp.solve().unwrap();
    assert_eq!(solution.values(), [4i64.into(), 0i64.into()]);
    let parts = solution.clone().into_parts();
    consecutive(
        "solve",
        || (),
        |()| lp.solve().unwrap(),
        |()| solution.verify(&lp).unwrap(),
        |(), result| result.into_parts(),
    );
    consecutive(
        "verify",
        || (),
        |()| solution.verify(&lp).unwrap(),
        |()| assert_eq!(solution.clone().into_parts(), parts),
        |(), ()| (),
    );
}
