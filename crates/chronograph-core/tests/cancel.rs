//! Cancelling computations: `chronograph_core::cancel`.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::rc::Rc;
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chronograph_core::algorithms::{self as alg, generators as make};
use chronograph_core::cancel::{self, CancelToken};
use chronograph_core::query::execute_after;
use chronograph_core::rdf::{self, Format, ParseOptions};
use chronograph_core::sparql;
use chronograph_core::{
    Error, ErrorKind, Graph, GraphDiff, Repository, Snapshot, Times, UpdateMode, Value, execute,
    query,
};

const CANCELLED: Error = Error::Cancelled { timed_out: false };
const TIMED_OUT: Error = Error::Cancelled { timed_out: true };

/// Far less than the computations below would take, and far more than they need to stop.
const SOON: Duration = Duration::from_secs(10);

fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A graph on which quadratic algorithms take minutes in a debug build.
fn long_path() -> Snapshot {
    make::path_graph(40_000, false).unwrap()
}

/// Cancels `token` from another thread after `delay` while `f` runs.
fn cancelled_after<T>(
    delay: Duration,
    token: &CancelToken,
    f: impl FnOnce() -> T,
) -> Result<T, Error> {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(delay);
            token.cancel();
        });
        cancel::run(token, f)
    })
}

#[test]
fn a_token_stops_a_computation_from_another_thread_or_in_time() {
    let s = long_path();
    let begin = Instant::now();
    let token = CancelToken::new();
    let scores = cancelled_after(millis(30), &token, || {
        alg::betweenness_centrality(&s, false, true, false)
    });
    assert_eq!(scores, Err(CANCELLED));
    assert!(token.is_cancelled() && !token.is_timed_out());

    let token = CancelToken::with_timeout(millis(30));
    assert!(!token.is_cancelled());
    let scores = cancel::run(&token, || alg::closeness_centrality(&s, true, true));
    assert_eq!(scores, Err(TIMED_OUT));
    assert!(token.is_cancelled() && token.is_timed_out());
    // Whatever happens first counts.
    token.cancel();
    assert!(token.is_timed_out());
    assert!(begin.elapsed() < SOON, "{:?}", begin.elapsed());

    assert_eq!(CANCELLED.kind(), ErrorKind::Cancelled);
    assert_eq!(CANCELLED.to_string(), "the computation was cancelled");
    assert_eq!(
        TIMED_OUT.to_string(),
        "the computation was stopped: its time is up"
    );
}

#[test]
fn a_cancelled_token_stops_what_starts_later_and_a_finished_result_is_kept() {
    let token = CancelToken::new();
    let s = make::path_graph(100, false).unwrap();
    // The result was complete before anybody looked at the token.
    let nodes = cancel::run(&token, || {
        let nodes = s.nodes();
        token.cancel();
        nodes
    });
    assert_eq!(nodes.unwrap().len(), 100);
    let mut called = false;
    assert_eq!(cancel::run(&token, || called = true), Err(CANCELLED));
    assert!(!called);
    let token = CancelToken::with_deadline(Instant::now());
    assert_eq!(cancel::run(&token, || called = true), Err(TIMED_OUT));
    assert!(!called);
    token.clear_deadline();
    assert!(token.is_timed_out(), "its time was up before");
    // A time that never comes, and one that does not count any more.
    let token = CancelToken::with_timeout(Duration::MAX);
    assert_eq!(cancel::run(&token, || 1), Ok(1));
    let token = CancelToken::with_timeout(millis(1_000));
    let out = cancel::run(&token, || {
        token.clear_deadline();
        std::thread::sleep(millis(1_100));
        alg::number_connected_components(&s)
    });
    assert_eq!(out, Ok(Ok(1)));
    token.cancel();
    assert!(token.is_cancelled() && !token.is_timed_out());
}

#[test]
fn calls_nest_and_each_returns_the_error_for_its_own_token() {
    let s = long_path();
    let long = || alg::betweenness_centrality(&s, false, true, false).len();
    let (outer, inner) = (CancelToken::new(), CancelToken::new());
    // The inner token stops the inner call only.
    let out = cancel::run(&outer, || {
        let stopped = cancelled_after(millis(20), &inner, long);
        (stopped, s.nodes().len())
    });
    assert_eq!(out, Ok((Err(CANCELLED), s.node_count())));
    // The outer one stops both, and the inner call does not return.
    let mut returned = false;
    let out = cancelled_after(millis(20), &outer, || {
        let out = cancel::run(&CancelToken::with_timeout(SOON), long);
        returned = true;
        out
    });
    assert_eq!(out, Err(CANCELLED));
    assert!(!returned);
    // The thread is as it was.
    assert_eq!(alg::number_connected_components(&s), Ok(1));
}

#[test]
fn the_program_around_a_computation_is_asked_on_its_own_thread() {
    let s = long_path();
    let small = make::path_graph(2_000, false).unwrap();
    let asked = Rc::new(Cell::new(0));
    let thread = std::thread::current().id();
    let count = asked.clone();
    let go_on = move || {
        assert_eq!(std::thread::current().id(), thread);
        count.set(count.get() + 1);
        // Whoever answers may compute something, also with a token of its own.
        let components = || alg::number_connected_components(&small);
        assert_eq!(cancel::run(&CancelToken::new(), components), Ok(Ok(1)));
        count.get() < 5
    };
    let begin = Instant::now();
    let tokens = [CancelToken::new(), CancelToken::new()];
    let out = cancel::run_while(&tokens, millis(10), go_on, || {
        alg::betweenness_centrality(&s, false, true, false)
    });
    assert_eq!(out, Err(CANCELLED));
    assert!(!tokens.iter().any(CancelToken::is_cancelled));
    assert_eq!(asked.get(), 5);
    assert!(begin.elapsed() >= millis(50));
    assert!(begin.elapsed() < SOON, "{:?}", begin.elapsed());
    // Not asked during a short computation.
    let out = cancel::run_while(&tokens, SOON, || unreachable!(), || s.nodes().len());
    assert_eq!(out, Ok(s.node_count()));
    // Each of the tokens stops it, and of several the first one gives the error.
    let late = [CancelToken::new(), CancelToken::with_timeout(millis(10))];
    let scores = || alg::betweenness_centrality(&s, false, true, false);
    let out = cancel::run_while(&late, SOON, || true, scores);
    assert_eq!(out, Err(TIMED_OUT));
    late[0].cancel();
    let out = cancel::run_while(&late, SOON, || true, || unreachable!());
    assert_eq!(out, Err::<(), _>(CANCELLED));
}

#[test]
fn panics_pass_and_cancellations_do_not_reach_the_panic_hook() {
    static HOOKS: AtomicUsize = AtomicUsize::new(0);
    thread_local!(static MINE: Cell<bool> = const { Cell::new(false) });
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if MINE.get() {
            HOOKS.fetch_add(1, Ordering::Relaxed);
        } else {
            before(info);
        }
    }));
    MINE.set(true);
    let s = long_path();
    let token = CancelToken::with_timeout(millis(10));
    let out = cancel::run(&token, || {
        alg::betweenness_centrality(&s, true, true, false)
    });
    assert_eq!(out, Err(TIMED_OUT));
    assert_eq!(HOOKS.load(Ordering::Relaxed), 0);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        cancel::run(&CancelToken::new(), || {
            cancel::run(&CancelToken::new(), || panic_any(41u8))
        })
    }));
    assert_eq!(panic.unwrap_err().downcast_ref(), Some(&41u8));
    assert_eq!(HOOKS.load(Ordering::Relaxed), 1);
    // A computation inside of a destructor that runs during the unwinding finishes.
    struct Computes<'a>(&'a Snapshot, &'a Cell<usize>);
    impl Drop for Computes<'_> {
        fn drop(&mut self) {
            self.1.set(alg::descendants(self.0, "0").unwrap().len());
        }
    }
    let found = Cell::new(0);
    let token = CancelToken::with_timeout(millis(10));
    let out = cancel::run(&token, || {
        let _computes = Computes(&s, &found);
        alg::harmonic_centrality(&s, false)
    });
    assert_eq!((out, found.get()), (Err(TIMED_OUT), s.node_count() - 1));
}

#[test]
fn a_cancelled_statement_leaves_the_workspace_as_it_was() {
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..300).map(|i| format!("n{i:03}")).collect();
    g.add_nodes(&ids).unwrap();
    g.commit("nodes");
    g.add_node("pending").unwrap();
    let before = (g.node_count(), g.edge_count(), g.parent_id());
    let params = Default::default();
    // It creates nodes with new IDs before it joins all triples of nodes.
    let text = "UNWIND range(1, 1000) AS i CREATE (:New {number: i}) \
                WITH count(*) AS made MATCH (a), (b), (c) WHERE a <> b RETURN count(*), made";
    let token = CancelToken::with_timeout(millis(200));
    let out = cancel::run(&token, || execute(&mut g, text, &params));
    assert_eq!(out.unwrap_err(), TIMED_OUT);
    assert_eq!((g.node_count(), g.edge_count(), g.parent_id()), before);
    assert!(g.has_node("pending"));
    // The workspace goes on from there.
    execute(&mut g, "MATCH (n) SET n.seen = true", &params).unwrap();
    let s = g.commit("after");
    assert_eq!(s.node_count(), 301);
    let count = query(&s, "MATCH (n) WHERE n.seen RETURN count(n)", &params).unwrap();
    assert_eq!(count.rows, [[301i64.into()]]);
    let d = chronograph_core::diff(&s.parent().unwrap(), &s).unwrap();
    assert_eq!(d.added_nodes, ["pending".into()]);
}

#[test]
fn what_a_version_keeps_is_computed_again_after_a_cancelled_attempt() {
    // The first call on a version makes its dense adjacency, which many threads may wait for.
    let s = make::gnm_random_graph(60_000, 200_000, 1, false).unwrap();
    let expected = {
        let copy = Snapshot::from_bytes(&s.to_bytes()).unwrap();
        (alg::core_number(&copy), copy.content_digest())
    };
    let mut stopped = 0;
    for micros in [200, 1_000, 3_000, 10_000] {
        let token = CancelToken::with_timeout(Duration::from_micros(micros));
        stopped += usize::from(cancel::run(&token, || alg::core_number(&s)).is_err());
        let token = CancelToken::with_timeout(Duration::from_micros(micros));
        stopped += usize::from(cancel::run(&token, || s.content_digest()).is_err());
    }
    assert!(stopped > 0);
    assert_eq!((alg::core_number(&s), s.content_digest()), expected);
}

#[test]
fn a_cancelled_call_leaves_the_view_of_a_version_to_the_other_threads() {
    // Both threads want the view of a new version at once, so that one waits for the other. Then
    // it is made by the one that is stopped, or by the one that is not.
    let bytes = make::gnm_random_graph(20_000, 60_000, 1, false)
        .unwrap()
        .to_bytes();
    let fresh = || Snapshot::from_bytes(&bytes).unwrap();
    let expected = alg::core_number(&fresh());
    let mut stopped = 0;
    for round in 0..16 {
        let s = fresh();
        let start = Barrier::new(2);
        let token = CancelToken::with_timeout(Duration::from_micros(50 << (round % 8)));
        std::thread::scope(|scope| {
            let cancelled = scope.spawn(|| {
                start.wait();
                cancel::run(&token, || {
                    (0..1_000).for_each(|_| drop(alg::core_number(&s)));
                })
            });
            start.wait();
            assert_eq!(alg::core_number(&s), expected, "round {round}");
            stopped += usize::from(cancelled.join().unwrap() == Err(TIMED_OUT));
        });
        assert_eq!(alg::core_number(&s), expected, "round {round}");
    }
    assert_eq!(stopped, 16);
}

#[test]
fn an_index_is_as_good_after_a_cancelled_update() {
    let s = make::grid_2d_graph(120, 120).unwrap();
    let paths = chronograph_core::ShortestPaths::build(&s, "0,0").unwrap();
    let mut g = s.branch();
    let raised: Vec<_> = s.edges().into_iter().map(|(u, v, _)| (u, v, 3)).collect();
    g.set_weights(raised).unwrap();
    let next = g.commit("dearer");
    let token = CancelToken::with_timeout(Duration::from_micros(300));
    assert_eq!(
        cancel::run(&token, || paths.at(&next).map(|p| p.mode())),
        Err(TIMED_OUT)
    );
    let moved = paths.at(&next).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert_eq!(moved.distance_to("119,119"), Ok(Some(3 * 238)));
    assert_eq!(paths.distance_to("119,119"), Ok(Some(238)));
}

#[test]
fn a_loop_of_edits_stops_between_two_of_them() {
    let (mut g, token) = (Graph::undirected(), CancelToken::new());
    g.add_node("0").unwrap();
    let mut versions = vec![g.commit("first")];
    let out = cancel::run(&token, || {
        for i in 1..1_000_000 {
            let (last, next) = ((i - 1).to_string(), i.to_string());
            g.add_node(&next).unwrap();
            g.add_edge(&last, &next, 1).unwrap();
            versions.push(g.commit("longer"));
            if i == 500 {
                token.cancel();
            }
        }
    });
    assert_eq!(out, Err(CANCELLED));
    // Those before happened, and none after.
    let last = versions.pop().unwrap();
    assert_eq!((versions.len(), last.node_count()), (500, 501));
    assert!(!g.has_uncommitted_edits() && g.parent_id() == Some(last.version_id()));
}

#[test]
fn no_edit_begins_after_a_cancellation() {
    type Edit = fn(&mut Graph) -> chronograph_core::Result<()>;
    let one = || [("k", Value::Int(1))];
    let edits: [(&str, Edit); 21] = [
        ("add_node", |g| g.add_node("new")),
        ("add_node_with_attrs", |g| {
            g.add_node_with_attrs("new", [("k", Value::Int(1))])
        }),
        ("add_nodes", |g| g.add_nodes(["new"])),
        ("remove_node", |g| g.remove_node("a")),
        ("remove_nodes", |g| g.remove_nodes(["a"])),
        ("set_node_attr", |g| g.set_node_attr("a", "k", 2)),
        ("set_node_attrs", |g| {
            g.set_node_attrs([("a", "k", Value::Int(2))])
        }),
        ("remove_node_attr", |g| g.remove_node_attr("a", "k")),
        ("commit", |g| {
            g.commit("new");
            Ok(())
        }),
        ("commit_at", |g| g.commit_at("new", 1).map(drop)),
        ("apply_diff", |g| {
            let added_nodes = vec!["new".into()];
            g.apply_diff(&GraphDiff {
                added_nodes,
                ..GraphDiff::default()
            })
        }),
        ("add_edge", |g| g.add_edge("b", "a", 1)),
        ("add_edge_with_attrs", |g| {
            g.add_edge_with_attrs("b", "a", 1, [("k", Value::Int(1))])
        }),
        ("add_edges", |g| g.add_edges([("b", "a", 1)])),
        ("remove_edge", |g| g.remove_edge("a", "b")),
        ("remove_edges", |g| g.remove_edges([("a", "b")])),
        ("set_weight", |g| g.set_weight("a", "b", 2)),
        ("set_weights", |g| g.set_weights([("a", "b", 2)])),
        ("set_edge_attr", |g| g.set_edge_attr("a", "b", "k", 2)),
        ("remove_edge_attr", |g| g.remove_edge_attr("a", "b", "k")),
        ("execute", |g| {
            execute(g, "CREATE (:New)", &Default::default()).map(drop)
        }),
    ];
    let parallel: [(&str, Edit); 4] = [
        ("add_parallel_edge", |g| {
            let none: [(&str, Value); 0] = [];
            g.add_parallel_edge("a", "b", None, 1, none).map(drop)
        }),
        ("add_parallel_edges", |g| {
            let none: [(&str, Value); 0] = [];
            g.add_parallel_edges([("a", "b", None::<&str>, 1, none)])
                .map(drop)
        }),
        ("set_parallel_edge", |g| {
            g.set_parallel_edge("a", "b", "key", 2, [("k", Value::Int(1))])
        }),
        ("remove_parallel_edge", |g| {
            g.remove_parallel_edge("a", "b", "key")
        }),
    ];
    let mut simple = Graph::directed();
    simple.add_node_with_attrs("a", one()).unwrap();
    simple.add_node("b").unwrap();
    simple.add_edge_with_attrs("a", "b", 1, one()).unwrap();
    let mut multi = Graph::new_multi(true);
    multi.add_nodes(["a", "b"]).unwrap();
    multi
        .add_parallel_edge("a", "b", Some("key"), 1, one())
        .unwrap();
    let starts = [simple.commit("start"), multi.commit("start")];
    let cases = edits.map(|edit| (&starts[0], edit)).into_iter();
    for (start, (name, edit)) in cases.chain(parallel.map(|edit| (&starts[1], edit))) {
        // By hand, and because its time is up: after another edit, say, which it did not stop.
        for by_hand in [true, false] {
            let mut g = start.branch();
            g.add_node("staged").unwrap();
            let token = match by_hand {
                true => CancelToken::new(),
                false => CancelToken::with_timeout(millis(5)),
            };
            let out = cancel::run(&token, || {
                match by_hand {
                    true => token.cancel(),
                    false => std::thread::sleep(millis(6)),
                }
                edit(&mut g).unwrap();
            });
            let error = if by_hand { CANCELLED } else { TIMED_OUT };
            assert_eq!(out, Err(error), "{name}");
            assert_eq!(g.parent_id(), Some(start.version_id()), "{name}");
            let kept = chronograph_core::diff(start, &g.commit("kept")).unwrap();
            assert_eq!(kept.added_nodes, ["staged".into()], "{name}");
            let nothing_else = GraphDiff {
                added_nodes: Vec::new(),
                ..kept
            };
            assert!(nothing_else.is_empty(), "{name}: {nothing_else:?}");
            // Without a cancellation it does something.
            let mut g = start.branch();
            edit(&mut g).unwrap();
            assert!(g.has_uncommitted_edits() || g.parent_id() != Some(start.version_id()));
        }
    }
}

/// The Python binding makes objects of a result, and publishes a version, before the change counts.
#[test]
fn what_a_change_is_made_for_can_still_prevent_it() {
    let failure = || Error::InvalidArgument("not wanted".into());
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let start = g.commit("start");
    g.add_node("staged").unwrap();
    let statement = "CREATE (:New) RETURN 'made' AS what";
    let run = |g: &mut Graph, end: Result<(), Error>| {
        execute_after(g, statement, &Default::default(), |done| {
            assert_eq!(
                (done.rows, done.counters.nodes_created),
                (vec![vec!["made".into()]], 1)
            );
            end
        })
    };
    assert_eq!(run(&mut g, Err(failure())), Err(failure()));
    assert_eq!(
        (g.node_count(), g.parent_id()),
        (2, Some(start.version_id()))
    );
    run(&mut g, Ok(())).unwrap();
    assert_eq!(g.node_count(), 3);

    let mut refused = None;
    let out: Result<(), Error> = g.commit_if("next", Some(5), Times::Keep, |version| {
        refused = Some(version.commit_id());
        Err(failure())
    });
    assert_eq!(out, Err(failure()));
    assert!(g.has_uncommitted_edits() && g.parent_id() == Some(start.version_id()));
    let next = g.commit_if("next", Some(5), Times::Keep, |version| {
        Ok::<_, Error>(version.clone())
    });
    let next = next.unwrap();
    assert_eq!(Some(next.commit_id()), refused);
    assert!(!g.has_uncommitted_edits() && g.parent_id() == Some(next.version_id()));
    let added = chronograph_core::diff(&start, &next).unwrap().added_nodes;
    assert_eq!((added.len(), next.timestamp()), (2, Some(5)));
}

/// Directly before a change the program around is asked for certain, however short the call was.
#[test]
fn the_last_look_is_directly_before_a_change() {
    type Change<'a> = Box<dyn Fn(&mut Graph) -> Result<(), Error> + 'a>;
    let options = ParseOptions::default();
    let base = rdf::parse("<x:a> <x:p> <x:b> .", Format::Turtle, &options, "").unwrap();
    let mut next = base.branch();
    next.add_node("new").unwrap();
    let changes = chronograph_core::diff(&base, &next.commit("next")).unwrap();
    let simple = make::path_graph(3, false).unwrap();
    let more = "<x:c> <x:p> <x:d> .";
    let insert = "INSERT { ?s <x:q> ?o } WHERE { ?s <x:p> ?o }";
    let edits: [(&str, &Snapshot, Change<'_>); 5] = [
        (
            "load_into",
            &base,
            Box::new(|g| rdf::load_into(g, more, Format::Turtle, &options)),
        ),
        (
            "append_into",
            &base,
            Box::new(|g| rdf::append_into(g, more, Format::Turtle, &options)),
        ),
        (
            "update",
            &base,
            Box::new(|g| sparql::update(g, insert, &Default::default()).map(drop)),
        ),
        (
            "apply_diff",
            &base,
            Box::new(|g| g.apply_diff(&changes).map(drop)),
        ),
        (
            "execute",
            &simple,
            Box::new(|g| execute(g, "MATCH (n) SET n.x = 1", &Default::default()).map(drop)),
        ),
    ];
    for (name, start, edit) in &edits {
        for go_on in [false, true] {
            let mut g = start.branch();
            let asked = Rc::new(Cell::new(0));
            let count = Rc::clone(&asked);
            let answer = move || {
                count.set(count.get() + 1);
                go_on
            };
            let out = cancel::run_while(&[], SOON, answer, || edit(&mut g));
            assert_eq!(asked.get(), 1, "{name}");
            assert_eq!(out.is_ok(), go_on, "{name}: {out:?}");
            assert_eq!(g.has_uncommitted_edits(), go_on, "{name}");
        }
    }

    let dir = std::env::temp_dir().join(format!("chronograph-last-look-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = Repository::init(&dir).unwrap();
    let first = simple.commit_id();
    repo.publish("main", &simple, None).unwrap();
    let mut g = simple.branch();
    g.add_node("new").unwrap();
    let next = g.commit("next");
    let out = cancel::run_while(
        &[],
        SOON,
        || false,
        || repo.publish("main", &next, Some(first)),
    );
    assert_eq!(out.unwrap_err(), CANCELLED);
    assert_eq!(repo.get_ref("main").unwrap(), Some(first));
    let out = cancel::run_while(
        &[],
        SOON,
        || false,
        || repo.update_ref("main", None, Some(first)),
    );
    assert_eq!(out.unwrap_err(), CANCELLED);
    assert_eq!(repo.get_ref("main").unwrap(), Some(first));
    // The lock is free, and nothing else is left.
    repo.publish("main", &next, Some(first)).unwrap();
    assert_eq!(repo.get_ref("main").unwrap(), Some(next.commit_id()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_is_shielded_finishes_and_the_next_poll_stops() {
    let s = long_path();
    let token = CancelToken::new();
    let mut calls = 0;
    let out = cancel::run(&token, || {
        for _ in 0..100 {
            calls += 1;
            cancel::shield(|| {
                if calls == 3 {
                    token.cancel();
                }
                assert_eq!(alg::number_connected_components(&s), Ok(1));
            });
            cancel::poll();
        }
    });
    assert_eq!((out, calls), (Err(CANCELLED), 3));
    // So does an algorithm after each call of a function that it was given.
    let token = CancelToken::new();
    let mut calls = 0;
    let out = cancel::run(&token, || {
        alg::astar_path(&s, "0", "39999", false, &mut |_| {
            calls += 1;
            if calls == 5 {
                token.cancel();
            }
            Ok(0)
        })
    });
    assert_eq!((out, calls), (Err(CANCELLED), 5));
}
