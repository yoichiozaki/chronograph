//! A standing SPARQL query against the ordinary evaluator, including solution order.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use chronograph_core::rdf::{self, Format, ParseOptions, Term};
use chronograph_core::sparql::{self, QueryOptions, QueryResult, Solutions, StandingQuery};
use chronograph_core::{Error, Graph, Snapshot, UpdateMode, UpdatePolicy, Value};
use common::{ONE_IN, Rng};

fn graph(text: &str) -> Snapshot {
    rdf::parse(text, Format::TriG, &ParseOptions::default(), "base").unwrap()
}

fn live(s: &Snapshot, text: &str) -> StandingQuery {
    StandingQuery::build_with(s, text, &QueryOptions::default(), UpdatePolicy::Dynamic).unwrap()
}

fn replace(base: &Snapshot, text: &str) -> Snapshot {
    let mut g = base.branch();
    rdf::load_into(&mut g, text, Format::TriG, &ParseOptions::default()).unwrap();
    g.commit("replace")
}

fn fresh(v: &Snapshot, q: &str) -> QueryResult {
    sparql::query(v, q, &Default::default()).unwrap_or_else(|e| panic!("{q}: {e}"))
}

type IdRow = Vec<Option<String>>;

fn ids(s: &Solutions) -> Vec<IdRow> {
    s.rows()
        .iter()
        .map(|r| r.iter().map(|t| t.as_ref().map(Term::to_node_id)).collect())
        .collect()
}

fn occurrences(result: &QueryResult) -> Vec<IdRow> {
    match result {
        QueryResult::Solutions(s) => ids(s),
        QueryResult::Boolean(true) => vec![vec![]],
        QueryResult::Boolean(false) => vec![],
        _ => unreachable!(),
    }
}

fn check_feed(a: &StandingQuery, b: &StandingQuery, before: &QueryResult, after: &QueryResult) {
    // Cancel occurrences one by one, irrespective of position.
    let mut left = occurrences(before);
    let mut right = Vec::new();
    for row in occurrences(after) {
        if let Some(i) = left.iter().position(|x| x == &row) {
            left.swap_remove(i);
        } else {
            right.push(row);
        }
    }
    left.sort();
    right.sort();
    let feed = a.changes(b).unwrap();
    assert_eq!(feed.version_id, b.version_id());
    assert_eq!(ids(&feed.added), right, "{}", a.text());
    assert_eq!(ids(&feed.removed), left, "{}", a.text());
    assert_eq!(feed.added.variables(), feed.removed.variables());
    if let Some(s) = after.solutions() {
        assert_eq!(feed.added.variables(), s.variables());
    }
    let reverse = b.changes(a).unwrap();
    assert_eq!(reverse.added, feed.removed);
    assert_eq!(reverse.removed, feed.added);
}

#[test]
fn a_batch_can_change_both_sides_of_a_join() {
    let base = graph("<urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:c> .");
    let text = "SELECT ?a ?c { ?a <urn:p> ?b . ?b <urn:p> ?c }";
    let first = live(&base, text);
    let mut g = base.branch();
    sparql::update(
        &mut g,
        "DELETE DATA { <urn:b> <urn:p> <urn:c> }; \
         INSERT DATA { <urn:b> <urn:p> <urn:d> . <urn:d> <urn:p> <urn:b> }",
        &Default::default(),
    )
    .unwrap();
    let target = g.commit("change two steps");
    let next = first.at(&target).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(
        next.result(),
        sparql::query(&target, text, &Default::default()).unwrap()
    );
    assert_eq!(first.row_count(), 1);
    let feed = first.changes(&next).unwrap();
    assert_eq!((feed.removed.len(), feed.added.len()), (1, 3));
    assert_eq!(feed.removed.get(0, "c").unwrap().to_node_id(), "urn:c");
}

#[test]
fn a_time_at_the_end_of_a_day_has_the_same_value_in_every_version() {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let data = |time: &str| format!("<urn:a> <urn:at> \"{time}\"^^<{xsd}dateTime> .");
    let q = format!(
        "SELECT (STR(?t) AS ?text) (<{xsd}string>(?t) AS ?string) (DAY(?t) AS ?day)
         {{ ?s <urn:at> ?t }}"
    );
    let mut standing = live(&graph(&data("2022-01-01T23:59:59Z")), &q);
    for (time, string, day) in [
        ("2022-01-01T24:00:00+00:00", "2022-01-02T00:00:00Z", "2"),
        ("2022-01-02T00:00:00.0Z", "2022-01-02T00:00:00Z", "2"),
        ("2022-01-31T24:00:00", "2022-02-01T00:00:00", "1"),
    ] {
        let next = standing
            .at(&replace(standing.snapshot(), &data(time)))
            .unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(next.result(), fresh(next.snapshot(), &q));
        let result = next.result();
        let row = &result.solutions().unwrap().rows()[0];
        let expected = [time, string, day].map(str::to_string);
        let found = row.iter().map(|t| match t {
            Some(Term::Literal(l)) => l.lexical().to_string(),
            other => panic!("{other:?}"),
        });
        assert_eq!(found.collect::<Vec<_>>(), expected);
        standing = next;
    }
}

#[test]
fn standing_sparql_optional_tracks_passing_matches_only() {
    let v = graph("<urn:a> <urn:n> 0, 1 .");
    let text =
        "SELECT ?v { VALUES ?s { <urn:a> <urn:a> } OPTIONAL { ?s <urn:n> ?v FILTER(?v > 1) } }";
    let mut q = live(&v, text);
    for data in ["0, 2, 3", "0, 3", "0", "4", "1"] {
        let v = replace(q.snapshot(), &format!("<urn:a> <urn:n> {data} ."));
        let next = q.at(&v).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(next.result(), fresh(&v, text));
        check_feed(&q, &next, &fresh(q.snapshot(), text), &fresh(&v, text));
        q = next;
    }
}

#[test]
fn standing_sparql_minus_needs_a_shared_binding() {
    let v = graph("");
    let text = "SELECT ?s { VALUES ?s { UNDEF <urn:a> <urn:b> } MINUS { ?s <urn:p> ?v } }";
    let q = live(&v, text);
    let child = replace(&v, "<urn:a> <urn:p> 1, 2 .");
    let moved = q.at(&child).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(moved.row_count(), 2);
    assert_eq!(moved.result(), fresh(&child, text));
    assert_eq!(
        moved
            .at(&replace(&child, "<urn:a> <urn:p> 2 ."))
            .unwrap()
            .row_count(),
        2
    );
}

#[test]
fn standing_sparql_exists_remembers_an_unsuccessful_scan() {
    let v = graph("<urn:a> <urn:p> <urn:b> . <urn:b> <urn:q> <urn:c> .");
    let text = "SELECT ?x { ?x <urn:p> ?y FILTER NOT EXISTS { ?y <urn:q> ?z . ?z <urn:r> ?x } }";
    let q = live(&v, text);
    let child = replace(
        &v,
        "<urn:a> <urn:p> <urn:b> . <urn:b> <urn:q> <urn:c> . <urn:c> <urn:r> <urn:a> .",
    );
    let blocked = q.at(&child).unwrap();
    assert_eq!((q.row_count(), blocked.row_count()), (1, 0));
    assert_eq!(blocked.mode(), UpdateMode::Incremental);
    assert_eq!(blocked.result(), fresh(&child, text));
    let v = replace(&child, "<urn:a> <urn:p> <urn:b> .");
    assert_eq!(blocked.at(&v).unwrap().result(), fresh(&v, text));
}

#[test]
fn standing_sparql_pages_move_even_when_the_added_row_is_not_on_the_page() {
    let v = graph("<urn:a> <urn:p> 2, 3, 4, 5 .");
    let text = "SELECT ?n { ?s <urn:p> ?n } ORDER BY ?n OFFSET 1 LIMIT 2";
    let child = replace(&v, "<urn:a> <urn:p> 1, 2, 3, 4, 5 .");
    let q = live(&v, text);
    let next = q.at(&child).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.result(), fresh(&child, text));
    assert_eq!(next.stats().added_rows, 1);
    assert_eq!(next.stats().removed_rows, 1);
    check_feed(&q, &next, &fresh(&v, text), &fresh(&child, text));
}

#[test]
fn standing_sparql_replans_ties_and_order_sensitive_aggregates() {
    let v = graph(
        "<urn:a> <urn:p> <urn:z> . <urn:b> <urn:p> <urn:y> . \
        <urn:z> <urn:q> 1 . <urn:y> <urn:q> 1 .",
    );
    let mut g = v.branch();
    sparql::update(
        &mut g,
        "INSERT DATA { <urn:c> <urn:p> <urn:x> }",
        &Default::default(),
    )
    .unwrap();
    let child = g.commit("p has more than q");
    for q in [
        "SELECT ?x { ?x <urn:p> ?y . ?y <urn:q> ?v } ORDER BY ?v LIMIT 1",
        "SELECT (SAMPLE(?x) AS ?s) (GROUP_CONCAT(STR(?x)) AS ?all) { ?x <urn:p> ?y . ?y <urn:q> ?v }",
    ] {
        assert_ne!(fresh(&v, q), fresh(&child, q));
        let next = live(&v, q).at(&child).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(next.stats().replanned, 1);
        assert_eq!(next.result(), fresh(&child, q));
    }
}

#[test]
fn a_plan_does_not_turn_over_with_one_triple() {
    let data = (0..300).fold(String::new(), |mut data, i| {
        let (name, city) = (i * 7 % 300, i * 11 % 20);
        writeln!(
            data,
            "<urn:p{i}> <urn:name> \"n{name}\" ; <urn:city> <urn:c{city}> ."
        )
        .unwrap();
        data
    });
    let base = graph(&data);
    let texts = [
        "SELECT ?p ?n ?c { ?p <urn:name> ?n . ?p <urn:city> ?c }",
        "SELECT ?c (STR(?n) AS ?s) { ?p <urn:city> ?c . ?p <urn:name> ?n . FILTER(?n != 'n3') } ORDER BY DESC(?c)",
        "SELECT ?p ?q { ?p <urn:city> ?c . ?q <urn:name> ?n . ?q <urn:city> ?c . FILTER(?n = 'n7') }",
    ];
    for text in texts {
        let mut v = base.clone();
        let mut q = live(&v, text);
        for i in 0..6 {
            // First more names than cities, then as many again, then more cities.
            let triple = match i % 4 {
                0 => format!("<urn:x{i}> <urn:name> 'new'"),
                1 => format!("<urn:x{}> <urn:city> <urn:c1>", i - 1),
                2 => format!("<urn:y{i}> <urn:city> <urn:c2>"),
                _ => format!("<urn:y{}> <urn:name> 'other'", i - 1),
            };
            let mut g = v.branch();
            let update = format!("INSERT DATA {{ {triple} }}");
            sparql::update(&mut g, &update, &Default::default()).unwrap();
            let child = g.commit("one triple");
            let next = q.at(&child).unwrap();
            assert_eq!(next.mode(), UpdateMode::Incremental);
            assert_eq!(next.stats().replanned, 0, "{text}");
            assert!(next.stats().work < 1_000, "{}: {text}", next.stats().work);
            assert_eq!(next.result(), fresh(&child, text), "{text}");
            check_feed(&q, &next, &fresh(&v, text), &fresh(&child, text));
            (v, q) = (child, next);
        }
    }
    // Up to twice the matches the order stays, beyond that it is given up.
    let q = live(&base, texts[0]);
    for (names, replanned) in [(200, 0), (400, 1)] {
        let mut g = base.branch();
        let more = (0..names).fold(String::new(), |all, i| {
            all + &format!("<urn:z{i}> <urn:name> 'z' . ")
        });
        sparql::update(
            &mut g,
            &format!("INSERT DATA {{ {more} }}"),
            &Default::default(),
        )
        .unwrap();
        let child = g.commit("many names");
        let next = q.at(&child).unwrap();
        assert_eq!(next.result(), fresh(&child, texts[0]));
        assert_eq!(next.stats().replanned, replanned, "{names}");
    }
}

#[test]
fn standing_sparql_union_of_from_graphs_counts_a_triple_once() {
    let v = graph("<urn:g> { <urn:a> <urn:p> 1 } <urn:h> { <urn:a> <urn:p> 1 }");
    let text = "SELECT * FROM <urn:g> FROM <urn:h> WHERE { ?s <urn:p> ?v }";
    let q = live(&v, text);
    let child = replace(&v, "<urn:h> { <urn:a> <urn:p> 1 }");
    let next = q.at(&child).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.row_count(), 1);
    assert_eq!(next.stats().changed_triples, 0);
    assert_eq!(next.stats().work, 0);
    assert_eq!(next.at(&replace(&child, "")).unwrap().row_count(), 0);
}

#[test]
fn standing_sparql_annotation_changes_do_not_lose_the_assertion() {
    let v = graph("<urn:a> <urn:p> <urn:b> {| <urn:since> 2020 |} .");
    let child = replace(&v, "<urn:a> <urn:p> <urn:b> {| <urn:since> 2022 |} .");
    for text in [
        "SELECT * { ?x <urn:p> ?y {| <urn:since> ?n |} }",
        "SELECT * { << ?x ?p ?y ~ ?r >> <urn:since> ?n }",
        "SELECT * { ?x ?p ?y }",
        "SELECT * { ?x <urn:p> ?y }",
    ] {
        let q = live(&v, text);
        assert_eq!(q.result(), fresh(&v, text));
        let moved = q.at(&child).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental, "{text}");
        assert_eq!(moved.result(), fresh(&child, text));
        check_feed(&q, &moved, &fresh(&v, text), &fresh(&child, text));
    }
}

#[test]
fn standing_sparql_work_follows_the_edit_and_the_rest_is_shared() {
    fn thread_safe<T: Send + Sync>() {}
    thread_safe::<StandingQuery>();
    for n in [400, 3_000] {
        let data = (0..n).fold(String::new(), |mut data, i| {
            writeln!(data, "<urn:{i}> <urn:p> <urn:{}> .", i + 1).unwrap();
            data
        });
        let v = graph(&data);
        let text = "SELECT ?s { ?s <urn:p> ?o }";
        let q = live(&v, text);
        let mut g = v.branch();
        sparql::update(
            &mut g,
            "INSERT DATA { <urn:new> <urn:p> <urn:1> }",
            &Default::default(),
        )
        .unwrap();
        let next = q.at(&g.commit("one")).unwrap();
        let counts = next.stats();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(counts.scanned_triples, 1);
        assert_eq!(counts.changed_triples, 1);
        assert_eq!(counts.delta_rows, 2);
        assert_eq!(counts.work, 5);
        assert_eq!(counts.added_rows, 1);
        let (total, shared) = q.shared_rows(&next);
        assert!(shared > total / 2 && shared < total);
        assert_eq!(q.row_count(), n);
        let mut other = v.branch();
        sparql::update(
            &mut other,
            "INSERT DATA { <urn:new> <urn:q> 1 . GRAPH <urn:h> { <urn:1> <urn:p> 3 } }",
            &Default::default(),
        )
        .unwrap();
        let ignored = q.at(&other.commit("unrelated")).unwrap();
        assert_eq!(
            (ignored.stats().work, ignored.stats().copied_blocks),
            (0, 0)
        );
        assert_eq!(q.shared_rows(&ignored), (total, total));
        assert!(matches!(
            next.at(ignored.snapshot()),
            Err(Error::NotDescendant { .. })
        ));
        assert!(matches!(next.at(&v), Err(Error::NotDescendant { .. })));
        assert!(matches!(next.at(&graph("")), Err(Error::UnrelatedLineage)));
        assert!(matches!(
            next.changes(&live(&v, "ASK {}")),
            Err(Error::IndexMismatch(_))
        ));
    }
}

#[test]
fn standing_sparql_fallbacks_and_errors_are_atomic() {
    let v = graph("<urn:a> <urn:p> <urn:b> .");
    let off = replace(&v, "");
    let on = replace(&off, "<urn:a> <urn:p> <urn:b> .");
    let q = live(&v, "ASK { ?x <urn:p> ?y }");
    let conservative = q.with_policy(UpdatePolicy::Conservative).at(&on).unwrap();
    assert_eq!(conservative.mode(), UpdateMode::Rebuild);
    assert!(
        conservative
            .stats()
            .reason
            .as_ref()
            .unwrap()
            .contains(&off.version_id().to_string())
    );
    assert_eq!(q.at(&on).unwrap().stats().work, 0);
    let line = q.timeline(&[off.clone(), off.clone(), on.clone()]).unwrap();
    assert_eq!(line[0].removed.rows(), [vec![]]);
    assert!(line[1].added.is_empty() && line[1].removed.is_empty());
    assert_eq!(line[2].added.rows(), [vec![]]);
    for (text, why) in [
        ("SELECT (RAND() AS ?r) {}", "RAND"),
        ("SELECT (STRUUID() AS ?id) {}", "UUID"),
        ("SELECT (BNODE() AS ?id) {}", "BNODE"),
        ("SELECT ?s { ?s <urn:p>+ ?x }", "path"),
    ] {
        let base = live(&v, text);
        assert!(!base.is_maintained());
        let next = base.at(&off).unwrap();
        assert_eq!(next.result(), fresh(&off, text));
        assert_eq!(next.mode(), UpdateMode::Rebuild);
        assert!(next.stats().reason.as_ref().unwrap().contains(why));
    }
    let mut bad = v.branch();
    bad.add_node("not a term").unwrap();
    bad.add_parallel_edge(
        "urn:a",
        "not a term",
        Some("urn:p"),
        1,
        [] as [(&str, Value); 0],
    )
    .unwrap();
    let bad = bad.commit("not RDF");
    let text = "SELECT * { ?x <urn:p> ?y }";
    let index = live(&v, text);
    assert_eq!(
        index.at(&bad).unwrap_err(),
        sparql::query(&bad, text, &Default::default()).unwrap_err()
    );
    assert_eq!(index.result(), fresh(&v, text));
    let options = QueryOptions {
        max_solutions: Some(1),
        ..Default::default()
    };
    let limited = StandingQuery::build(&v, text, &options).unwrap();
    assert!(limited.is_maintained());
    let two = replace(&v, "<urn:a> <urn:p> 1, 2 .");
    assert_eq!(
        limited.at(&two).unwrap_err(),
        sparql::query(&two, text, &options).unwrap_err()
    );
    assert_eq!(limited.row_count(), 1);
    let early = "SELECT * { ?x <urn:p> ?y } LIMIT 1";
    let page = StandingQuery::build(&v, early, &options)
        .unwrap()
        .with_policy(UpdatePolicy::Dynamic)
        .at(&two)
        .unwrap();
    assert_eq!(page.result(), sparql::query(&two, early, &options).unwrap());
    assert_eq!(page.mode(), UpdateMode::Rebuild);
    assert!(
        page.stats()
            .reason
            .as_ref()
            .unwrap()
            .contains("max_solutions")
    );
    let deep = format!("ASK {}{}", "{".repeat(150), "}".repeat(150));
    for text in [deep.as_str(), "SELECT {", "ASK { SERVICE <urn:remote> {} }"] {
        assert_eq!(
            StandingQuery::build(&v, text, &options).unwrap_err(),
            sparql::query(&v, text, &options).unwrap_err()
        );
    }
    // They would have to ask again for every version, so nobody is asked, also if somebody could be.
    let answered = QueryOptions {
        service: Some(sparql::Service::new(|_, _| panic!("a service was asked"))),
        ..QueryOptions::default()
    };
    for text in [
        "SELECT ?o { ?s ?p ?o SERVICE <urn:remote> { ?o ?q ?x } }",
        "ASK { ?s ?p ?o FILTER EXISTS { SERVICE ?o {} } }",
    ] {
        let refused = sparql::query(&v, text, &options).unwrap_err();
        assert!(refused.to_string().contains("SERVICE"), "{refused}");
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let built = StandingQuery::build_with(&v, text, &answered, policy);
            assert_eq!(built.unwrap_err(), refused);
        }
        let history = sparql::query_history(&two, text, &answered, None);
        assert_eq!(history.unwrap_err(), refused);
    }
    let silent = "SELECT ?s ?x { ?s ?p ?o SERVICE SILENT <urn:remote> { ?o ?q ?x } }";
    let standing = StandingQuery::build(&v, silent, &answered).unwrap();
    assert_eq!(
        standing.result(),
        sparql::query(&v, silent, &options).unwrap()
    );
    assert!(StandingQuery::build(&v, "CONSTRUCT {} WHERE {}", &options).is_err());
    assert!(StandingQuery::build(&Graph::directed().commit("simple"), "ASK {}", &options).is_err());
}

/// Parameters are a mapping: their order counts only where it is that of the columns.
#[test]
fn changes_compare_the_parameters_and_not_their_order() {
    let base = graph("<urn:a> <urn:p> 1, 2 . <urn:b> <urn:p> 2 .");
    let more = replace(&base, "<urn:a> <urn:p> 1, 2 . <urn:b> <urn:p> 1, 2 .");
    let [x, y, two] = [("x", "urn:a"), ("p", "urn:p"), ("x", "urn:b")]
        .map(|(name, iri)| (name.to_string(), Term::iri(iri).unwrap()));
    let build = |s: &Snapshot, text: &str, bindings: &[&(String, Term)]| {
        let options = QueryOptions {
            bindings: bindings.iter().map(|&b| b.clone()).collect(),
            ..QueryOptions::default()
        };
        StandingQuery::build_with(s, text, &options, UpdatePolicy::Dynamic).unwrap()
    };
    for text in ["SELECT ?o { ?x ?p ?o }", "ASK { ?x ?p 1 }"] {
        let a = build(&base, text, &[&x, &y]);
        let changes = a.changes(&build(&more, text, &[&y, &x])).unwrap();
        assert!(changes.added.is_empty() && changes.removed.is_empty());
        for other in [vec![&y, &two], vec![&x], vec![]] {
            let e = a.changes(&build(&more, text, &other)).unwrap_err();
            assert!(matches!(e, Error::IndexMismatch(_)), "{e:?}");
        }
    }
    let of_b = |s, order: [_; 2]| build(s, "SELECT ?o { ?x ?p ?o }", &order);
    let changes = of_b(&base, [&two, &y])
        .changes(&of_b(&more, [&y, &two]))
        .unwrap();
    assert_eq!((changes.added.len(), changes.removed.len()), (1, 0));

    // Parameters that the pattern does not mention are columns in their order.
    let all = |order: [_; 2]| build(&base, "SELECT * { ?s ?q ?o }", &order);
    let (a, b) = (all([&x, &y]), all([&y, &x]));
    assert!(a.changes(&all([&x, &y])).is_ok());
    assert_ne!(fresh_columns(&a), fresh_columns(&b));
    assert!(matches!(a.changes(&b), Err(Error::IndexMismatch(_))));
}

/// A limit ends a query with an error or does not change its answer.
#[test]
fn changes_compare_the_options_and_not_the_limits() {
    let base = graph("");
    let more = replace(&base, "<urn:a> <urn:p> 1 .");
    let options = |max_solutions| QueryOptions {
        max_solutions,
        ..QueryOptions::default()
    };
    for text in ["ASK {}", "SELECT ?s { ?s <urn:p> ?o }"] {
        let build = |s: &Snapshot, o: &QueryOptions| StandingQuery::build(s, text, o).unwrap();
        let limits = [None, Some(1), Some(2)].map(options);
        for (a, b) in limits
            .iter()
            .flat_map(|a| limits.iter().map(move |b| (a, b)))
        {
            for (from, to) in [(&base, &base), (&base, &more), (&more, &base)] {
                let (a, b) = (build(from, a), build(to, b));
                check_feed(&a, &b, &fresh(from, text), &fresh(to, text));
            }
        }
        let plain = build(&base, &options(None));
        for other in [
            QueryOptions {
                now: Some("2026-01-01T00:00:00Z".into()),
                ..options(None)
            },
            QueryOptions {
                seed: 1,
                ..options(None)
            },
            QueryOptions {
                base: Some("urn:base".into()),
                ..options(None)
            },
        ] {
            let other = build(&more, &other);
            for (a, b) in [(&plain, &other), (&other, &plain)] {
                assert!(matches!(a.changes(b), Err(Error::IndexMismatch(_))));
            }
        }
    }
}

fn fresh_columns(q: &StandingQuery) -> Vec<String> {
    q.result().solutions().unwrap().variables().to_vec()
}

#[test]
fn standing_sparql_large_changes_record_an_abandoned_update() {
    let base = graph("");
    let q = live(&base, "SELECT ?x { ?x <urn:p> ?y }");
    let mut data = String::new();
    for i in 0..1500 {
        writeln!(data, "<urn:{i}> <urn:p> 1 .").unwrap();
    }
    let child = replace(&base, &data);
    let next = q.at(&child).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert!(next.stats().reason.as_ref().unwrap().contains("4096"));
    assert_eq!(next.result(), fresh(&child, q.text()));
    assert!(next.stats().work > live(&child, q.text()).stats().work);
    assert!(next.is_maintained());
}

#[test]
fn the_budget_stops_a_single_large_exists_before_it_finishes() {
    let mut data = String::new();
    for i in 0..100 {
        writeln!(data, "<urn:{i}> <urn:p> 1 .").unwrap();
    }
    let base = graph(&data);
    let text = "SELECT ?s { ?s <urn:start> ?o FILTER EXISTS {
        ?a <urn:p> ?b . ?c <urn:p> ?d FILTER(false) } }";
    let q = live(&base, text);
    let child = replace(&base, &format!("{data}<urn:x> <urn:start> 1 ."));
    let moved = q.at(&child).unwrap();
    let (fresh, stats) = sparql::Query::parse(text, None)
        .unwrap()
        .run_with_stats(&child, &Default::default())
        .unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(moved.stats().reason.as_ref().unwrap().contains("budget"));
    assert_eq!(moved.result(), fresh);
    assert_eq!(stats.scanned_triples, 10_101);
    assert!(moved.stats().scanned_triples > stats.scanned_triples);
    assert!(moved.stats().scanned_triples <= stats.scanned_triples + 4097);
}

#[test]
fn an_intermediate_limit_precedes_a_miss_in_a_named_graph() {
    let v = graph("");
    let child = replace(&v, "<urn:g> { <urn:a> <urn:q> 1 }");
    let text = "SELECT * { GRAPH ?g { VALUES ?x { 1 2 } ?s <urn:p> ?o } }";
    let options = QueryOptions {
        max_solutions: Some(1),
        ..Default::default()
    };
    let q = StandingQuery::build(&v, text, &options).unwrap();
    let error = sparql::query(&child, text, &options).unwrap_err();
    assert!(matches!(error, Error::LimitExceeded(_)));
    assert_eq!(q.at(&child).unwrap_err(), error);
    assert_eq!(q.row_count(), 0);
}

#[test]
fn newly_present_graphs_reach_an_empty_nested_graph_and_expressions() {
    let base = graph("<urn:g> { <urn:a> <urn:p> <urn:b> }");
    let both = replace(
        &base,
        "<urn:g> { <urn:a> <urn:p> <urn:b> } <urn:h> { <urn:a> <urn:q> 1 }",
    );
    let restored = replace(&both, "<urn:g> { <urn:a> <urn:p> <urn:b> }");
    for q in [
        "SELECT ?s { GRAPH <urn:g> { ?s <urn:p> ?o GRAPH <urn:h> { ?s <urn:q> ?v } } }",
        "SELECT ?s { GRAPH <urn:g> { ?s <urn:p> ?o FILTER EXISTS { GRAPH <urn:h> { ?s ?p ?v } } } }",
        "SELECT ?g { GRAPH ?g {} }",
        "SELECT ?g ?h { GRAPH ?g { GRAPH ?h {} } } ORDER BY ?h",
        "SELECT ?s FROM NAMED <urn:h> WHERE { GRAPH ?g { ?s ?p ?v } }",
    ] {
        let mut index = live(&base, q);
        for v in [&both, &restored] {
            index = index.at(v).unwrap();
            assert_eq!(index.mode(), UpdateMode::Incremental, "{q}");
            assert_eq!(index.result(), fresh(v, q), "{q}");
        }
    }
}

#[test]
fn a_merge_relabels_only_when_blank_nodes_are_shared() {
    let base = graph("<urn:g> { _:a <urn:p> 1 } <urn:h> { _:b <urn:p> 2 }");
    let text = "SELECT * FROM <urn:g> FROM <urn:h> WHERE { ?s <urn:p> ?v }";
    let q = live(&base, text);
    assert!(q.is_maintained());
    assert_eq!(q.result(), fresh(&base, text));
    let child = replace(&base, "<urn:g> { _:a <urn:p> 1 } <urn:h> { _:a <urn:p> 2 }");
    let shared = q.at(&child).unwrap();
    assert_eq!(shared.mode(), UpdateMode::Rebuild);
    assert!(
        shared
            .stats()
            .reason
            .as_ref()
            .unwrap()
            .contains("shared blank")
    );
    assert_eq!(shared.result(), fresh(&child, text));
    let next = replace(&child, "<urn:g> { _:a <urn:p> 1 }");
    let split = shared.at(&next).unwrap();
    assert!(split.is_maintained());
    assert_eq!(split.result(), fresh(&next, text));
}

/// The blank nodes that graphs share get labels in a merge that nothing else has, also not a graph.
#[test]
fn a_graph_with_the_label_of_a_merged_blank_node_changes_that_label() {
    let base = graph("<urn:g> { _:b <urn:p> 1 } <urn:h> { _:b <urn:p> 2 }");
    let text = "SELECT * FROM <urn:g> FROM <urn:h> WHERE { ?s <urn:p> ?v }";
    let before = live(&base, text);
    let label = occurrences(&before.result())[0][0].clone().unwrap();
    let mut g = base.branch();
    g.add_nodes(["urn:a", "urn:c"]).unwrap();
    let key = format!("urn:other {label}");
    let none: [(&str, Value); 0] = [];
    g.add_parallel_edge("urn:a", "urn:c", Some(&key), 1, none)
        .unwrap();
    let named = before.at(&g.commit("named")).unwrap();
    assert_eq!(named.result(), fresh(named.snapshot(), text));
    assert_ne!(named.result(), before.result());
    g.remove_parallel_edge("urn:a", "urn:c", &key).unwrap();
    let gone = named.at(&g.commit("gone")).unwrap();
    assert_eq!(gone.result(), before.result());
}

#[test]
fn changes_of_a_member_reach_only_its_group() {
    let mut doc = String::new();
    for i in 0..120 {
        writeln!(doc, "<urn:{i}> <urn:p> 1, 2, 3 .").unwrap();
    }
    let v = graph(&doc);
    let child = replace(&v, &format!("{doc}<urn:30> <urn:p> 4 ."));
    for (aggregate, visits) in [
        ("COUNT(*)", 0),
        ("COUNT(?o)", 0),
        ("COUNT(DISTINCT ?o)", 4),
        ("SUM(?o)", 4),
        ("AVG(?o)", 4),
        ("MIN(?o)", 4),
        ("MAX(?o)", 4),
        ("GROUP_CONCAT(STR(?o))", 4),
        ("SAMPLE(?o)", 4),
    ] {
        let text = format!(
            "SELECT ?s ({aggregate} AS ?v) {{ ?s <urn:p> ?o }} GROUP BY ?s HAVING(COUNT(*) > 0)"
        );
        let q = live(&v, &text);
        let moved = q.at(&child).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_eq!(
            (moved.stats().affected_groups, moved.stats().group_rows),
            (1, visits)
        );
        assert_eq!(moved.result(), fresh(&child, &text));
        check_feed(&q, &moved, &fresh(&v, &text), &fresh(&child, &text));
    }
}

#[test]
fn a_variable_count_skips_unbound_members_without_reading_the_group() {
    let v = graph("<urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 .");
    let q = "SELECT (COUNT(*) AS ?all) (COUNT(?n) AS ?bound) { ?s <urn:p> ?x OPTIONAL { ?s <urn:q> ?n } }";
    let mut index = live(&v, q);
    for data in ["<urn:a> <urn:q> 1, 2 .", "<urn:b> <urn:q> 3 .", ""] {
        let text = format!("<urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 . {data}");
        let child = replace(index.snapshot(), &text);
        index = index.at(&child).unwrap();
        assert_eq!(index.mode(), UpdateMode::Incremental);
        assert_eq!(index.stats().group_rows, 0);
        assert_eq!(index.result(), fresh(&child, q));
    }
}

#[test]
fn graph_presence_and_annotation_properties_have_distinct_dependencies() {
    let v = graph("<urn:g> { <urn:a> <urn:p> 1 {| <urn:source> 1 |} }");
    let named = "SELECT ?g { GRAPH ?g {} }";
    let retained = StandingQuery::build(&v, named, &Default::default()).unwrap();
    let gone = retained.at(&replace(&v, "")).unwrap();
    assert_eq!(gone.mode(), UpdateMode::Rebuild);
    assert!(
        gone.stats()
            .reason
            .as_ref()
            .unwrap()
            .contains("named graph")
    );
    let q = "SELECT ?g ?v { GRAPH ?g { ?r <urn:source> ?v } }";
    let initial = StandingQuery::build(&v, q, &Default::default()).unwrap();
    let child = replace(
        &v,
        "<urn:g> { <urn:a> <urn:p> 1 {| <urn:source> 1 ; <urn:rank> 0 |} }
        <urn:h> { <urn:b> <urn:other> 1 }",
    );
    let next = initial.at(&child).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.stats().changed_triples, 0);
    assert_eq!(next.stats().work, 0);
    assert_eq!(next.result(), fresh(&child, q));
}

/// `FROM <urn:g>` makes the graph the default graph. `GRAPH` reads it only if `FROM NAMED` has it too.
#[test]
fn graph_does_not_read_a_default_graph_that_from_named_leaves_out() {
    let g = "<urn:g> { <urn:s> <urn:p> <urn:o> }";
    let h = "<urn:h> { <urn:t> <urn:p> <urn:o> }";
    let named = "FROM <urn:g> FROM NAMED <urn:h>";
    let both = "FROM <urn:g> FROM NAMED <urn:g> FROM NAMED <urn:h>";
    let any = "GRAPH ?g { ?s <urn:p> ?o }";
    let one = "GRAPH <urn:g> { ?s <urn:p> ?o }";
    for (dataset, pattern, reads_g) in [
        (named, any, false),
        ("FROM <urn:g>", any, false),
        (named, one, false),
        (named, "?s <urn:q> ?x GRAPH ?g { ?s <urn:p> ?o }", false),
        (named, "?s <urn:p> ?x GRAPH ?g { ?y <urn:p> ?o }", true),
        (
            named,
            "?s <urn:p> ?x OPTIONAL { GRAPH <urn:g> { ?s ?y ?o } }",
            true,
        ),
        (both, any, true),
        (both, one, true),
    ] {
        let q = format!("SELECT ?s {dataset} {{ {pattern} }}");
        for other in ["", h] {
            let v = graph(&format!("{g} {other}"));
            let without = replace(&v, other);
            let index = live(&v, &q);
            assert_eq!(index.result(), fresh(&v, &q), "{q}");
            let dynamic = index.at(&without).unwrap();
            assert_eq!(dynamic.mode(), UpdateMode::Incremental, "{q}");
            assert_eq!(dynamic.stats().changed_triples, reads_g.into(), "{q}");
            assert_eq!(dynamic.result(), fresh(&without, &q), "{q}");
            let index = index.with_policy(UpdatePolicy::Conservative);
            let kept = index.at(&without).unwrap();
            assert_eq!(kept.mode() == UpdateMode::Rebuild, reads_g, "{q}");
            assert_eq!(kept.result(), fresh(&without, &q), "{q}");

            let mut bad = v.branch();
            bad.add_node("not a term").unwrap();
            let none = [] as [(&str, Value); 0];
            bad.add_parallel_edge("not a term", "urn:o", Some("urn:p urn:g"), 1, none)
                .unwrap();
            let bad = bad.commit("not RDF");
            if !reads_g {
                assert!(live(&bad, &q).is_maintained(), "{q}");
                assert_eq!(live(&bad, &q).result(), fresh(&bad, &q), "{q}");
            }
        }
    }
}

#[test]
fn long_optional_runs_have_linear_keys_and_deep_algebra_uses_the_cursor() {
    let v = graph("<urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:a> .");
    let child = replace(&v, "<urn:b> <urn:p> <urn:a> .");
    let clauses = " OPTIONAL { ?x <urn:p> ?y }".repeat(56);
    let text = format!("SELECT ?x {{ ?x <urn:p> ?y {clauses} }} ORDER BY ?x");
    let moved = live(&v, &text).at(&child).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(moved.result(), fresh(&child, &text));
    let deep = "OPTIONAL {".repeat(70);
    let text = format!("ASK {{ {deep} ?x <urn:p> ?y {} }}", "}".repeat(70));
    let moved = live(&v, &text).at(&child).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert_eq!(moved.result(), fresh(&child, &text));
}

#[test]
fn errors_and_early_stops_follow_random_branches() {
    let mut rng = Rng::new(10724);
    let mut errors = 0;
    let mut successes = 0;
    for _ in (0..80).step_by(ONE_IN) {
        let query = *rng.pick(&[
            "SELECT * { ?s ?p ?o }",
            "ASK { ?s <urn:p> ?o }",
            "SELECT ?x { <urn:a> <urn:p> ?x } LIMIT 1",
            "SELECT ?x { ?x <urn:q> ?y OPTIONAL { ?y <urn:p> ?z } }",
            "SELECT ?o { ?s <urn:q> ?o FILTER NOT EXISTS { ?s <urn:p> ?x } }",
            "SELECT ?n { ?r <urn:note> ?n }",
            "SELECT ?x { ?x ?p ?o } ORDER BY ?o LIMIT 1",
        ]);
        let options = QueryOptions {
            max_solutions: (rng.below(5) == 0).then_some(2),
            ..Default::default()
        };
        let mut g = Graph::new_multi(true);
        g.add_nodes(["urn:a", "urn:b", "urn:c", "not RDF"]).unwrap();
        let root = g.commit("empty");
        let base = StandingQuery::build(&root, query, &options).unwrap();
        let mut history = vec![(root, base.clone())];
        for _ in 0..12 {
            let (v, parent) = rng.pick(&history);
            let mut g = v.branch();
            for _ in 0..=rng.below(2) {
                let s = *rng.pick(&["urn:a", "urn:b"]);
                let o = *rng.pick(&["urn:a", "urn:b", "urn:c", "not RDF"]);
                let p = *rng.pick(&["urn:p", "urn:q", "noPredicate"]);
                if g.parallel_edges_between(s, o)
                    .unwrap()
                    .iter()
                    .any(|e| &*e.key == p)
                {
                    g.remove_parallel_edge(s, o, p).unwrap();
                } else {
                    let invalid = ("urn:note", Value::from(vec![Value::from(2)]));
                    let attrs = (rng.below(6) == 0).then_some(invalid);
                    g.add_parallel_edge(s, o, Some(p), 1, attrs).unwrap();
                }
            }
            let target = g.commit("edit");
            let expected = sparql::query(&target, query, &options);
            let mut last = None;
            for from in [&base, parent] {
                for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
                    let actual = from.with_policy(policy).at(&target);
                    assert_eq!(
                        actual.as_ref().map(StandingQuery::result),
                        expected.as_ref().cloned(),
                        "{query}"
                    );
                    assert_eq!(
                        from.result(),
                        sparql::query(from.snapshot(), query, &options).unwrap()
                    );
                    last = actual.ok();
                }
            }
            if let Some(index) = last {
                successes += 1;
                history.push((target, index));
            } else {
                errors += 1;
            }
        }
    }
    assert!(
        errors > 10 && successes > 10,
        "errors {errors}, successes {successes}"
    );
}

fn random_query(rng: &mut Rng) -> String {
    let atom = rng.pick(&[
        "?x <urn:p> ?y",
        "?x <urn:q> ?y",
        "?x ?p ?y",
        "?x <urn:p>/<urn:q> ?y",
        "?x (<urn:p>|^<urn:q>) ?y",
        "?x <urn:p> ?y . ?y <urn:q> ?z",
        "?x <urn:p> ?y {| <urn:since> ?n |}",
        "<< ?x <urn:p> ?y >> <urn:since> ?n",
        "?x <urn:said> <<( ?y <urn:p> ?z )>>",
        "?x ?p ?x . ?x ?p ?y",
    ]);
    let named = rng.below(5);
    let start = match named {
        0 => format!("GRAPH ?g {{ {atom} }}"),
        1 => format!("GRAPH <urn:g> {{ {atom} }}"),
        _ => atom.to_string(),
    };
    let dataset = match (named, rng.below(3)) {
        (0 | 1, 0) => "FROM NAMED <urn:g>",
        (2, 0) => "FROM <urn:g> FROM <urn:h>",
        _ => "",
    };
    let tail = rng.pick(&[
        "OPTIONAL { ?y <urn:q> ?z FILTER(?z != ?x) }",
        "OPTIONAL { { ?y <urn:q> ?z FILTER(?z != ?x || !BOUND(?x)) } }",
        "FILTER NOT EXISTS { ?y <urn:p> ?x }",
        "FILTER EXISTS { { SELECT ?x { ?x ?p ?z } LIMIT 1 } }",
        "FILTER EXISTS { GRAPH ?g { ?x <urn:p> ?z } }",
        "MINUS { ?y <urn:p> ?z }",
        "BIND(CONCAT(STR(?x),STR(?y)) AS ?name)",
        "BIND(EXISTS { ?y ?test ?x } AS ?present)",
        "VALUES ?x { <urn:a> <urn:a> UNDEF }",
        "{ SELECT DISTINCT ?y { ?y <urn:p> ?z } ORDER BY ?y LIMIT 3 OFFSET 1 }",
        "OPTIONAL { ?y <urn:p> ?t . ?t <urn:q> ?x }",
        "",
    ]);
    let body = if rng.below(4) == 0 {
        format!("{{ {start} }} UNION {{ ?x <urn:q> ?y }} {tail}")
    } else {
        format!("{start} {tail}")
    };
    let (projection, group) = *rng.pick(&[
        ("ASK", ""),
        ("SELECT *", ""),
        ("SELECT DISTINCT ?x", ""),
        ("SELECT ?x ?y", ""),
        (
            "SELECT ?x (COUNT(*) AS ?count)",
            "GROUP BY ?x HAVING (COUNT(*) > 0)",
        ),
        (
            "SELECT (COUNT(DISTINCT ?y) AS ?count) (SAMPLE(?x) AS ?one)",
            "",
        ),
        (
            "SELECT ?x (MIN(?y) AS ?lo) (MAX(?y) AS ?hi) (GROUP_CONCAT(STR(?y)) AS ?list)",
            "GROUP BY ?x",
        ),
        ("SELECT (SUM(?y) AS ?sum) (AVG(?y) AS ?avg)", ""),
    ]);
    let sort = rng.pick(&["", "ORDER BY ?x", "ORDER BY DESC(?y) ?x", "ORDER BY ?y"]);
    let page = rng.pick(&["", "LIMIT 3", "OFFSET 2", "LIMIT 1 OFFSET 1", ""]);
    format!("{projection} {dataset} WHERE {{ {body} }} {group} {sort} {page}")
}

fn facts(rng: &mut Rng) -> Vec<String> {
    let mut set = BTreeSet::new();
    for _ in 0..36 {
        let subject = rng.pick(&["a", "b", "c", "d"]);
        let predicate = rng.pick(&["p", "q"]);
        let object = rng.pick(&[
            "<urn:a>", "<urn:b>", "<urn:c>", "1", "2", "3.1", "1.0", "01",
        ]);
        let fact = match rng.below(8) {
            0 => format!("<urn:{subject}> <urn:said> <<( <urn:b> <urn:p> {object} )>> ."),
            1 => format!("<urn:{subject}> <urn:p> {object} {{| <urn:since> 2021 |}} ."),
            _ => format!("<urn:{subject}> <urn:{predicate}> {object} ."),
        };
        set.insert(match rng.below(5) {
            0 => format!("<urn:g> {{ {fact} }}"),
            1 => format!("<urn:h> {{ {fact} }}"),
            _ => fact,
        });
    }
    set.into_iter().collect()
}

#[test]
fn random_branching_histories_follow_the_fresh_cursor_in_order() {
    let mut modes = BTreeMap::new();
    for seed in (0..360).step_by(ONE_IN) {
        let mut rng = Rng::new(seed as u64 + 724);
        let q = random_query(&mut rng);
        let pool = facts(&mut rng);
        let doc = |active: &BTreeSet<usize>| {
            active
                .iter()
                .map(|&i| pool[i].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut all = (0..pool.len()).collect::<Vec<_>>();
        rng.shuffle(&mut all);
        let initial = all[..all.len() / 2].iter().copied().collect();
        let v = graph(&doc(&initial));
        let dynamic = live(&v, &q);
        assert_eq!(dynamic.result(), fresh(&v, &q), "seed {seed}: {q}");
        assert!(dynamic.is_maintained(), "seed {seed}: {q}");
        let roots = [dynamic.with_policy(UpdatePolicy::Conservative), dynamic];
        let mut history = vec![(initial, roots.clone(), fresh(&v, &q))];
        for step in 0..14 {
            let (prior, parent, expected) = rng.pick(&history);
            let mut active = prior.clone();
            for _ in 0..rng.below(6) {
                let i = *rng.pick(&all);
                if !active.remove(&i) {
                    active.insert(i);
                }
            }
            let text = doc(&active);
            let target = replace(parent[0].snapshot(), &text);
            let want = fresh(&target, &q);
            let children = parent.each_ref().map(|index| index.at(&target).unwrap());
            for ((base, before), child) in roots.iter().zip(parent).zip(&children) {
                let jump = base.at(&target).unwrap();
                for index in [child, &jump] {
                    assert_eq!(index.result(), want, "seed {seed} step {step}: {q}\n{text}");
                    *modes.entry(index.mode().as_str()).or_insert(0) += 1;
                    if index.policy() == UpdatePolicy::Dynamic {
                        assert_eq!(
                            index.mode(),
                            UpdateMode::Incremental,
                            "seed {seed} step {step}: {q} {:?}",
                            index.stats()
                        );
                    }
                }
                assert_eq!(before.result(), *expected);
                check_feed(before, child, expected, &want);
                check_feed(base, &jump, &history[0].2, &want);
            }
            let (_, sibling, previous) = rng.pick(&history);
            check_feed(&sibling[1], &children[1], previous, &want);
            history.push((active, children, want));
        }
    }
    assert!(modes["incremental"] > modes["rebuild"] && modes["rebuild"] > 0);
}

/// What a query without a plan for updates depends on, and what it does not.
#[test]
fn a_query_that_is_not_maintained_keeps_its_answer_while_nothing_changes_that_it_reads() {
    let base = "<urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:c> .
        <urn:a> <urn:q> <urn:c> {| <urn:since> 1 |} .
        <urn:g> { <urn:a> <urn:p> <urn:c> . <urn:a> <urn:r> 1 }";
    let v = graph(base);
    let path = "?x <urn:p>+ ?y";
    let other = "<urn:x> <urn:r> <urn:y> .";
    let queries = |part: &str| format!("SELECT * {{ {part} }}");
    for (text, change, kept) in [
        (queries(path), other, true),
        (queries(path), "<urn:c> <urn:p> <urn:d> .", false),
        (queries(path), "<urn:h> { <urn:a> <urn:r> 1 }", true),
        // Every part of a query is read.
        (
            queries(&format!("?s <urn:t> ?o OPTIONAL {{ {path} }}")),
            other,
            true,
        ),
        (
            queries(&format!("{{ {path} }} UNION {{ ?x <urn:r> ?y }}")),
            other,
            false,
        ),
        (
            queries(&format!("{path} MINUS {{ ?x <urn:r> ?y }}")),
            other,
            false,
        ),
        (
            queries(&format!("{path} OPTIONAL {{ ?x <urn:r> ?z }}")),
            other,
            false,
        ),
        (
            queries(&format!(
                "{path} OPTIONAL {{ ?x <urn:q> ?z FILTER EXISTS {{ ?z <urn:r> ?w }} }}"
            )),
            other,
            false,
        ),
        (
            queries(&format!(
                "{path} FILTER(?x IN (?y, EXISTS {{ ?x <urn:r> ?w }}))"
            )),
            other,
            false,
        ),
        (
            queries(&format!(
                "{path} BIND(IF(EXISTS {{ ?x <urn:r> ?w }}, 1, 2) AS ?v)"
            )),
            other,
            false,
        ),
        (
            queries(&format!(
                "{path} {{ SELECT ?x {{ ?x <urn:r> ?w }} LIMIT 1 }}"
            )),
            other,
            false,
        ),
        (
            format!("SELECT (SUM(IF(EXISTS {{ ?x <urn:r> ?w }}, 1, 2)) AS ?n) {{ {path} }}"),
            other,
            false,
        ),
        (
            format!("SELECT ?x {{ {path} }} ORDER BY EXISTS {{ ?x <urn:r> ?w }}"),
            other,
            false,
        ),
        (format!("ASK {{ {path} }}"), other, true),
        // What stands for every predicate.
        (queries(&format!("{path} . ?x ?any ?z")), other, false),
        (queries("?x !<urn:p> ?y"), other, false),
        (queries("?x <urn:p>* ?y"), other, false),
        (queries("?x (<urn:p>/<urn:q>?) ?y"), other, false),
        (queries("?x (<urn:p>|^<urn:q>)+ ?y"), other, true),
        (queries("?x (<urn:p>/^<urn:r>)+ ?y"), other, false),
        (
            "SELECT (RAND() AS ?r) { ?x <urn:p> ?y }".into(),
            other,
            false,
        ),
        // Graphs come and go. How much is in them does not matter.
        (
            queries(&format!("GRAPH ?g {{ {path} }}")),
            "<urn:g> { <urn:a> <urn:r> 2 }",
            true,
        ),
        (
            queries(&format!("{path} GRAPH ?g {{}}")),
            "<urn:h> { <urn:a> <urn:r> 1 }",
            false,
        ),
        (
            queries(&format!("{path} GRAPH <urn:g> {{}}")),
            "<urn:h> { <urn:a> <urn:r> 1 }",
            true,
        ),
        (
            queries(&format!("{path} GRAPH <urn:h> {{}}")),
            "<urn:h> { <urn:a> <urn:r> 1 }",
            false,
        ),
        (
            format!("SELECT * FROM NAMED <urn:g> {{ GRAPH ?g {{ {path} }} }}"),
            "<urn:h> { <urn:a> <urn:r> 1 }",
            true,
        ),
        // Annotations are triples of their own.
        (
            queries(&format!("{path} . ?r <urn:since> ?n")),
            "<urn:s> <urn:r> 1 {| <urn:since> 2 |} .",
            false,
        ),
        (
            queries(&format!("{path} . ?r <urn:since> ?n")),
            "<urn:s> <urn:r> 1 {| <urn:rank> 2 |} .",
            true,
        ),
        (
            queries(&format!(
                "{path} . ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t"
            )),
            "<urn:s> <urn:r> 1 {| <urn:rank> 2 |} .",
            false,
        ),
        // A merge renames the blank nodes that several graphs share.
        (
            format!("SELECT * FROM <urn:g> FROM <urn:h> {{ {path} }}"),
            "<urn:h> { _:b <urn:r> 1 }",
            false,
        ),
        (
            format!("SELECT * FROM <urn:g> FROM <urn:h> {{ {path} }}"),
            "<urn:h> { <urn:b> <urn:r> 1 }",
            true,
        ),
    ] {
        let first = live(&v, &text);
        assert!(!first.is_maintained(), "{text}");
        let added = replace(&v, &format!("{base} {change}"));
        let removed = replace(&added, base);
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let first = first.with_policy(policy);
            let second = first.at(&added).unwrap();
            let third = second.at(&removed).unwrap();
            for (from, to) in [(&first, &second), (&second, &third)] {
                let stats = to.stats();
                assert_eq!(
                    to.mode() == UpdateMode::Incremental,
                    kept,
                    "{text}: {change}"
                );
                assert_eq!(stats.reason.is_none(), kept);
                assert_eq!(stats.work == 0, kept);
                assert!(!to.is_maintained());
                if !text.contains("RAND") {
                    let [before, after] = [from, to].map(|i| fresh(i.snapshot(), &text));
                    assert_eq!(to.result(), after);
                    check_feed(from, to, &before, &after);
                }
            }
            // The commits together change nothing.
            assert_eq!(first.at(&removed).unwrap().mode(), UpdateMode::Incremental);
        }
    }
    // A blank node that comes into a second graph of the merge gets another label in both.
    let text = "SELECT * FROM <urn:g> FROM <urn:h> { ?x <urn:p>+ ?y }";
    let first = live(
        &graph("<urn:g> { _:n <urn:p> 1 } <urn:x> <urn:r> 1 ."),
        text,
    );
    let label = occurrences(&first.result())[0][0].clone().unwrap();
    let mut g = first.snapshot().branch();
    let none = [] as [(&str, Value); 0];
    g.add_parallel_edge(&label, "urn:x", Some("urn:r urn:h"), 1, none)
        .unwrap();
    let shared = first.at(&g.commit("shared")).unwrap();
    assert_eq!(shared.mode(), UpdateMode::Rebuild);
    assert_ne!(shared.result(), first.result());
    assert_eq!(shared.result(), fresh(shared.snapshot(), text));
    // The last triple of a graph takes the graph with it, whatever its predicate.
    let graphs = live(&v, "SELECT * { ?x <urn:p>+ ?y GRAPH ?g {} }");
    let mut index = graphs;
    for (inside, mode) in [
        ("<urn:a> <urn:r> 1", UpdateMode::Rebuild),
        ("<urn:a> <urn:r> 1, 2", UpdateMode::Incremental),
        ("<urn:a> <urn:r> 2", UpdateMode::Incremental),
        ("", UpdateMode::Rebuild),
    ] {
        let text = format!("<urn:a> <urn:p> <urn:b> . <urn:g> {{ {inside} }}");
        index = index.at(&replace(index.snapshot(), &text)).unwrap();
        assert_eq!(index.mode(), mode, "{inside}");
        assert_eq!(index.result(), fresh(index.snapshot(), index.text()));
    }
}

/// The planner starts at the constant with fewer neighbors, and neighbors by other predicates count.
#[test]
fn a_kept_answer_has_the_order_of_a_fresh_one() {
    let mut doc = String::from("<urn:m> <urn:p> <urn:n> .\n");
    for (x, y) in [("1", "9"), ("2", "8"), ("3", "7")] {
        writeln!(
            doc,
            "<urn:a> <urn:p> <urn:{x}> . <urn:{y}> <urn:p> <urn:b> ."
        )
        .unwrap();
        writeln!(doc, "<urn:{x}> <urn:q> <urn:{y}> .").unwrap();
    }
    let v = graph(&doc);
    let text = "SELECT ?x ?y { <urn:a> <urn:p> ?x . ?x <urn:q> ?y . ?y <urn:p> <urn:b> \
        FILTER EXISTS { <urn:m> <urn:p>+ ?n } } LIMIT 2";
    let first = live(&v, text);
    let mut more = doc.clone();
    for i in 0..9 {
        writeln!(more, "<urn:a> <urn:r> <urn:z{i}> .").unwrap();
    }
    let v2 = replace(&v, &more);
    assert_ne!(
        first.result(),
        fresh(&v2, text),
        "the order must depend on it"
    );
    let next = first.at(&v2).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert_eq!(next.result(), fresh(&v2, text));
    let v3 = replace(&v2, &format!("{more} <urn:z1> <urn:r> <urn:z2> ."));
    let last = next.at(&v3).unwrap();
    assert_eq!(last.mode(), UpdateMode::Incremental);
    assert_eq!(last.result(), fresh(&v3, text));
}

#[test]
fn random_histories_keep_the_answers_that_nothing_has_changed() {
    let (mut kept, mut evaluated) = (0, 0);
    for seed in (0..360).step_by(ONE_IN) {
        let mut rng = Rng::new(seed as u64 + 959);
        let part = rng.pick(&[
            "?x <urn:p>+ ?y .",
            "?x (<urn:p>|<urn:q>)+ ?y .",
            "GRAPH ?g { ?x <urn:p>+ ?y }",
            "GRAPH <urn:g> { ?x <urn:p>+ ?w }",
            "OPTIONAL { ?x <urn:q>+ ?w }",
            "{ ?x <urn:p>+ ?y } UNION { ?x <urn:q> ?w }",
            "?x <urn:p> ?y MINUS { ?y <urn:p>+ ?w }",
            "?x <urn:q> ?y FILTER NOT EXISTS { ?y (<urn:p>/<urn:q>)+ ?w }",
            "{ SELECT ?x (COUNT(?w) AS ?c) { ?x <urn:p>+ ?w } GROUP BY ?x }",
            "<urn:a> <urn:p> ?y . ?y <urn:q> ?w . ?w <urn:p>+ ?v .",
            "?x <urn:p>* ?y .",
        ]);
        let q = random_query(&mut rng).replacen("WHERE {", &format!("WHERE {{ {part}"), 1);
        let mut pool = facts(&mut rng);
        for i in 0..24 {
            let s = rng.pick(&["a", "b", "c", "e", "f"]);
            let o = rng.pick(&["<urn:a>", "<urn:b>", "<urn:e>", "1"]);
            let fact = match rng.below(6) {
                0 => format!("<urn:{s}> <urn:p> {o} {{| <urn:rank> {i} |}} ."),
                1 => format!("<urn:{s}> <urn:r> {o} {{| <urn:since> {i} |}} ."),
                2 if seed % 3 == 0 => format!("_:b <urn:{}> {o} .", rng.pick(&["p", "r"])),
                _ => format!("<urn:{s}> <urn:r> {o} ."),
            };
            pool.push(match rng.below(6) {
                0 => format!("<urn:g> {{ {fact} }}"),
                1 => format!("<urn:h> {{ {fact} }}"),
                2 => format!("<urn:k> {{ {fact} }}"),
                _ => fact,
            });
        }
        let mut active: BTreeSet<usize> = (0..pool.len()).filter(|_| rng.below(2) == 0).collect();
        let doc = |active: &BTreeSet<usize>| {
            let lines: Vec<_> = active.iter().map(|&i| pool[i].as_str()).collect();
            lines.join("\n")
        };
        let v = graph(&doc(&active));
        let root = live(&v, &q);
        if root.is_maintained() {
            // `FROM` without `FROM NAMED` leaves nothing for `GRAPH`, so there is no path.
            assert!(
                q.contains("FROM <urn:g>") && part.starts_with("GRAPH"),
                "{q}"
            );
            continue;
        }
        let mut last =
            root.with_policy(*rng.pick(&[UpdatePolicy::Conservative, UpdatePolicy::Dynamic]));
        let start = fresh(&v, &q);
        let mut before = start.clone();
        for step in 0..14 {
            // Most of the last 24 facts have a predicate that few of the queries read.
            let from = [0, pool.len() - 24, pool.len() - 24][rng.below(3) as usize];
            for _ in 0..1 + rng.below(2) {
                let i = from + rng.below((pool.len() - from) as u64) as usize;
                if !active.remove(&i) {
                    active.insert(i);
                }
            }
            let target = replace(last.snapshot(), &doc(&active));
            let want = fresh(&target, &q);
            let (next, jump) = (last.at(&target).unwrap(), root.at(&target).unwrap());
            for index in [&next, &jump] {
                let mode = index.mode();
                assert_eq!(
                    index.result(),
                    want,
                    "seed {seed} step {step} {mode:?}: {q}"
                );
                match mode {
                    UpdateMode::Incremental => kept += 1,
                    _ => evaluated += 1,
                }
            }
            check_feed(&last, &next, &before, &want);
            check_feed(&root, &jump, &start, &want);
            (last, before) = (next, want);
        }
    }
    assert!(
        kept * 8 > evaluated && evaluated > 0,
        "{kept} kept, {evaluated} evaluated"
    );
}
