//! `execute` and the read pipeline: `WITH`, `UNWIND`, `OPTIONAL MATCH`, `UNION`, `CASE`, list
//! comprehensions, quantifiers, pattern predicates and `EXISTS`; `CREATE`, `MERGE`, `SET`,
//! `REMOVE`, `DELETE` and `FOREACH` with their atomicity, counters, IDs and determinism.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::{
    Attrs, Error, ExecuteResult, Graph, QueryResult, Snapshot, UpdateCounters, Value, algorithms,
    diff, execute, query,
};
use common::Rng;

fn q(s: &Snapshot, text: &str) -> QueryResult {
    query(s, text, &BTreeMap::new()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn x(g: &mut Graph, text: &str) -> ExecuteResult {
    execute(g, text, &BTreeMap::new()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn s(v: &str) -> Value {
    Value::from(v)
}

fn i(v: i64) -> Value {
    Value::Int(v)
}

fn list(items: Vec<Value>) -> Value {
    Value::from(items)
}

fn rows(r: &QueryResult) -> Vec<Vec<Value>> {
    r.rows.clone()
}

/// Tokyo -> Nagoya -> Osaka, Tokyo -> Osaka, and an isolated Sapporo; labels and properties.
fn cities() -> Snapshot {
    let mut g = Graph::directed();
    x(
        &mut g,
        "CREATE (:City {name: 'Tokyo', pop: 37}), (:City {name: 'Nagoya', pop: 9}), \
         (:City:Port {name: 'Osaka', pop: 19}), (:City {name: 'Sapporo', pop: 2})",
    );
    x(
        &mut g,
        "MATCH (a {name: 'Tokyo'}), (b {name: 'Nagoya'}), (c {name: 'Osaka'}) \
         CREATE (a)-[:RAIL {km: 366, weight: 3}]->(b)-[:RAIL {km: 186, weight: 2}]->(c), \
         (a)-[:ROAD {km: 500, weight: 9}]->(c)",
    );
    g.commit("cities")
}

#[test]
fn with_projects_aggregates_filters_and_pages() {
    let c = cities();
    // Only the projected variables are in scope afterwards.
    assert!(matches!(
        query(&c, "MATCH (n) WITH n.name AS name RETURN n", &BTreeMap::new()),
        Err(Error::InvalidArgument(m)) if m.contains("unknown variable `n`")
    ));
    let r = q(
        &c,
        "MATCH (a)-[r]->(b) WITH a, count(*) AS out, sum(r.km) AS km WHERE out > 1 \
         RETURN a.name AS from, out, km",
    );
    assert_eq!(rows(&r), [vec![s("Tokyo"), i(2), i(866)]]);
    // ORDER BY, SKIP and LIMIT in WITH, then WHERE on the page.
    let r = q(
        &c,
        "MATCH (n) WITH n.name AS name ORDER BY n.pop DESC SKIP 1 LIMIT 2 WHERE name <> 'Osaka' \
         RETURN name",
    );
    assert_eq!(rows(&r), [vec![s("Nagoya")]]);
    // WHERE after a WITH that projects without aggregating may read the variables before it.
    let r = q(
        &c,
        "MATCH (n) WITH n.name AS name WHERE n.pop > 10 RETURN name ORDER BY name",
    );
    assert_eq!(rows(&r), [vec![s("Osaka")], vec![s("Tokyo")]]);
    // WITH DISTINCT, WITH *, and a WITH that reuses a name.
    let r = q(
        &c,
        "MATCH (n)-->() WITH DISTINCT n WITH *, n.pop AS n2 RETURN n2 ORDER BY n2",
    );
    assert_eq!(rows(&r), [vec![i(9)], vec![i(37)]]);
    let r = q(&c, "MATCH (n:Port) WITH n.name AS n RETURN n");
    assert_eq!(rows(&r), [vec![s("Osaka")]]);
    // An unaliased expression in WITH is a syntax error.
    assert!(matches!(
        query(&c, "MATCH (n) WITH n.name RETURN 1", &BTreeMap::new()),
        Err(Error::QuerySyntax { position: 15, .. })
    ));
}

/// An aggregate needs groups. Where there are none it is refused before anything runs, whether or
/// not a row would reach it, and pending edits stay.
#[test]
fn misplaced_aggregates_are_refused_whatever_the_graph() {
    let misplaced = [
        // Patterns, conditions and lists.
        "MATCH (n {v: count(*)}) RETURN n",
        "MATCH (n)-[{v: max(n.v)}]->() RETURN n",
        "MATCH (n)-->({v: 1 + sum(n.v)}) RETURN n",
        "OPTIONAL MATCH (n {v: [min(1)]}) RETURN n",
        "MATCH (n) WHERE count(*) = 1 RETURN n",
        "MATCH (n) WITH n WHERE count(n) > 1 RETURN n",
        "MATCH (n) WHERE EXISTS { MATCH (m {v: avg(n.v)}) } RETURN n",
        "MATCH (n) UNWIND collect(n) AS x RETURN x",
        // Pages, where only the branch taken is evaluated.
        "MATCH (n) RETURN n SKIP count(*)",
        "MATCH (n) RETURN n LIMIT CASE WHEN true THEN 1 ELSE count(*) END",
        // Clauses that change the graph.
        "MATCH (n) CREATE (x {v: count(*)}) RETURN x",
        "MATCH (n) CREATE (n)-[:T {v: count(*)}]->(x)",
        "MATCH (n) CREATE (n)-[:T]->(x {v: count(*)})",
        "MATCH (n) MERGE (x {v: count(*)})",
        "MATCH (n) MERGE (x {v: 1}) ON CREATE SET x.w = count(*)",
        "MATCH (n) MERGE (x {v: 1}) ON MATCH SET x += {w: count(*)}",
        "MATCH (n) SET n.v = count(*) RETURN n",
        "MATCH (n) SET n = {v: count(*)}",
        "MATCH (n) SET (head(collect(n))).v = 1",
        "MATCH (n) REMOVE (head(collect(n))).v",
        "MATCH (n) DETACH DELETE head(collect(n))",
        "MATCH (n) FOREACH (k IN collect(n) | DELETE k)",
        "MATCH (n) FOREACH (k IN [1] | SET n.v = count(*))",
        // An aggregate of aggregates.
        "MATCH (n) RETURN n, count(1 + count(*))",
        "MATCH (n) RETURN n, count(*) AS c ORDER BY max(count(*))",
    ];
    let mut empty = Graph::directed();
    let mut full = Graph::directed();
    full.add_node_with_attrs("a", [("v", i(1))]).unwrap();
    full.add_edge("a", "a", 1).unwrap();
    for g in [&mut empty, &mut full] {
        let base = g.commit("base");
        g.add_node("pending").unwrap();
        for text in misplaced {
            match execute(g, text, &BTreeMap::new()) {
                Err(Error::InvalidArgument(m)) => assert!(m.contains("aggregate"), "{text}: {m}"),
                other => panic!("{text}: {other:?}"),
            }
        }
        let changes = diff(&base, &g.commit("")).unwrap();
        assert_eq!(changes.added_nodes, ["pending".into()]);
        assert_eq!(changes.len(), 1, "{changes:?}");
    }
    // WITH makes the groups.
    let text = "MATCH (n) WITH collect(n) AS ns UNWIND ns AS x WITH count(x) AS c \
                CREATE (m {v: c}) RETURN c";
    assert_eq!(x(&mut empty, text).rows, [[i(1)]]);
    assert_eq!(x(&mut full, text).rows, [[i(2)]]);
}

#[test]
fn unwind_optional_match_and_union() {
    let c = cities();
    let r = q(
        &c,
        "UNWIND [3, 1, 2] AS k UNWIND range(1, k) AS j RETURN k, j",
    );
    assert_eq!(
        rows(&r),
        [
            vec![i(3), i(1)],
            vec![i(3), i(2)],
            vec![i(3), i(3)],
            vec![i(1), i(1)],
            vec![i(2), i(1)],
            vec![i(2), i(2)]
        ]
    );
    assert_eq!(q(&c, "UNWIND null AS k RETURN k").rows.len(), 0);
    assert_eq!(rows(&q(&c, "UNWIND 5 AS k RETURN k")), [vec![i(5)]]);
    // Every node keeps a row; nodes without outgoing roads get nulls.
    let r = q(
        &c,
        "MATCH (n:City) OPTIONAL MATCH (n)-[r:ROAD]->(m) RETURN n.name, type(r), m.name ORDER BY n.name",
    );
    assert_eq!(
        rows(&r),
        [
            vec![s("Nagoya"), Value::Null, Value::Null],
            vec![s("Osaka"), Value::Null, Value::Null],
            vec![s("Sapporo"), Value::Null, Value::Null],
            vec![s("Tokyo"), s("ROAD"), s("Osaka")],
        ]
    );
    // A WHERE that rejects every match keeps the row with nulls; a later MATCH on a null
    // variable matches nothing.
    let r = q(
        &c,
        "MATCH (n {name: 'Tokyo'}) OPTIONAL MATCH (n)-->(m) WHERE m.pop > 100 \
         OPTIONAL MATCH (m)-->(k) RETURN n.name, m, k",
    );
    assert_eq!(rows(&r), [vec![s("Tokyo"), Value::Null, Value::Null]]);
    let r = q(
        &c,
        "MATCH (n:Port) RETURN n.name AS x UNION ALL MATCH (n {pop: 9}) RETURN n.name AS x UNION ALL RETURN 'Osaka' AS x",
    );
    assert_eq!(
        rows(&r),
        [vec![s("Osaka")], vec![s("Nagoya")], vec![s("Osaka")]]
    );
    let r = q(
        &c,
        "MATCH (n:Port) RETURN n.name AS x UNION RETURN 'Osaka' AS x",
    );
    assert_eq!(rows(&r), [vec![s("Osaka")]]);
    for (text, at) in [
        (
            "RETURN 1 AS x UNION RETURN 2 AS x UNION ALL RETURN 3 AS x",
            "UNION ALL",
        ),
        ("MATCH (n) UNION RETURN 1", "UNION"),
    ] {
        let position = text.find(at).unwrap();
        assert!(
            matches!(query(&c, text, &BTreeMap::new()), Err(Error::QuerySyntax { position: p, .. }) if p == position),
            "{text}"
        );
    }
    assert!(matches!(
        query(&c, "RETURN 1 AS x UNION RETURN 2 AS y", &BTreeMap::new()),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn case_comprehensions_quantifiers_and_slices() {
    let c = cities();
    let r = q(
        &c,
        "MATCH (n) RETURN n.name, CASE WHEN n.pop > 30 THEN 'big' WHEN n.pop > 5 THEN 'mid' ELSE 'small' END AS size, \
         CASE n.name WHEN 'Tokyo' THEN 1 WHEN 'Osaka' THEN 2 END AS rank ORDER BY n.name",
    );
    assert_eq!(
        rows(&r),
        [
            vec![s("Nagoya"), s("mid"), Value::Null],
            vec![s("Osaka"), s("mid"), i(2)],
            vec![s("Sapporo"), s("small"), Value::Null],
            vec![s("Tokyo"), s("big"), i(1)],
        ]
    );
    let r = q(
        &c,
        "RETURN [x IN range(1, 6) WHERE x % 2 = 0 | x * 10] AS a, [x IN [1, 2] | [y IN [x, x] | y + x]] AS b, \
         [x IN null | x] AS c, [1, 2, 3, 4][1..3] AS d, [1, 2, 3][-2..] AS e, [1, 2, 3][..null] AS f",
    );
    assert_eq!(
        rows(&r),
        [vec![
            list(vec![i(20), i(40), i(60)]),
            list(vec![list(vec![i(2), i(2)]), list(vec![i(4), i(4)])]),
            Value::Null,
            list(vec![i(2), i(3)]),
            list(vec![i(2), i(3)]),
            Value::Null,
        ]]
    );
    let r = q(
        &c,
        "RETURN all(x IN [1, 2] WHERE x > 0), any(x IN [1, null] WHERE x > 1), none(x IN [] WHERE x), \
         single(x IN [1, 2, 3] WHERE x > 2), all(x IN [1, null] WHERE x > 0), single(x IN [3, 4] WHERE x > 2)",
    );
    assert_eq!(
        rows(&r),
        [vec![
            Value::Bool(true),
            Value::Null,
            Value::Bool(true),
            Value::Bool(true),
            Value::Null,
            Value::Bool(false),
        ]]
    );
    // Comprehension variables shadow and do not leak.
    let r = q(
        &c,
        "MATCH (n:Port) RETURN [n IN [1, 2] | n] AS a, n.name AS b",
    );
    assert_eq!(rows(&r), [vec![list(vec![i(1), i(2)]), s("Osaka")]]);
    assert!(query(&c, "RETURN [x IN [1] | count(*)]", &BTreeMap::new()).is_err());
}

#[test]
fn pattern_predicates_exists_and_label_tests() {
    let c = cities();
    let names =
        |text: &str| -> Vec<Value> { q(&c, text).rows.into_iter().map(|r| r[0].clone()).collect() };
    assert_eq!(
        names("MATCH (n) WHERE (n)-[:RAIL]->() RETURN n.name ORDER BY n.name"),
        [s("Nagoya"), s("Tokyo")]
    );
    assert_eq!(
        names("MATCH (n) WHERE NOT (n)--() RETURN n.name"),
        [s("Sapporo")]
    );
    assert_eq!(
        names("MATCH (a), (b) WHERE a.name = 'Tokyo' AND exists((a)-[:ROAD]->(b)) RETURN b.name"),
        [s("Osaka")]
    );
    // EXISTS subqueries may bind new variables, filter and aggregate, and are correlated.
    assert_eq!(
        names("MATCH (n) WHERE EXISTS { MATCH (n)-[r]->(m) WHERE r.km > 400 } RETURN n.name"),
        [s("Tokyo")]
    );
    assert_eq!(
        names(
            "MATCH (n) WHERE EXISTS { MATCH (n)-->(m) WITH n, count(m) AS k WHERE k = 1 RETURN k } \
             RETURN n.name"
        ),
        [s("Nagoya")]
    );
    assert_eq!(
        names("MATCH (n) WHERE n:Port OR n:Missing RETURN n.name"),
        [s("Osaka")]
    );
    assert_eq!(
        rows(&q(
            &c,
            "MATCH (n:City) RETURN count(n), sum(CASE WHEN n:Port THEN 1 ELSE 0 END)"
        )),
        [vec![i(4), i(1)]]
    );
    for text in [
        // Pattern predicates cannot introduce variables.
        "MATCH (n) WHERE (n)-->(m) RETURN n",
        // EXISTS subqueries only read.
        "MATCH (n) WHERE EXISTS { MATCH (n)-->(m) SET m.x = 1 } RETURN n",
    ] {
        assert!(query(&c, text, &BTreeMap::new()).is_err(), "{text}");
    }
    // A bare pattern outside WHERE is a syntax error where it starts, whatever surrounds it.
    for (text, position) in [
        ("MATCH (n) RETURN (n)-->()", 17),
        ("MATCH (n) WITH n, (n)-->() AS x RETURN x", 18),
        ("MATCH (n) RETURN n ORDER BY (n)-->()", 28),
        ("MATCH (n) RETURN nodes(head((n)-->()))", 28),
        (
            "MATCH (n) WHERE EXISTS { MATCH (n) RETURN (n)-->() } RETURN n",
            42,
        ),
    ] {
        assert!(
            matches!(query(&c, text, &BTreeMap::new()), Err(Error::QuerySyntax { position: p, .. }) if p == position),
            "{text}: {:?}",
            query(&c, text, &BTreeMap::new())
        );
    }
}

#[test]
fn query_is_read_only_and_points_to_execute() {
    let c = cities();
    for (text, position) in [
        ("CREATE (n)", 0),
        ("MATCH (n) SET n.x = 1 RETURN n", 10),
        ("MATCH (n) DETACH DELETE n", 10),
        ("MATCH (n) WITH n MERGE (m) RETURN m", 17),
        ("UNWIND [1] AS x FOREACH (y IN [x] | CREATE ())", 16),
        ("MATCH (n) REMOVE n.x RETURN n", 10),
    ] {
        match query(&c, text, &BTreeMap::new()) {
            Err(Error::QuerySyntax {
                message,
                position: p,
            }) => {
                assert_eq!(p, position, "{text}");
                assert!(message.contains("execute"), "{message}");
            }
            other => panic!("{text}: {other:?}"),
        }
    }
}

#[test]
fn create_takes_the_last_property_even_when_null() {
    for last in [Value::Null, i(5)] {
        let r = execute(
            &mut Graph::directed(),
            "CREATE (a {x: 1, x: null})-[r:T {x: 2, x: $last, weight: 3, weight: $last}]->() \
             RETURN a.x, r.x, weight(r)",
            &BTreeMap::from([("last".into(), last.clone())]),
        )
        .unwrap();
        let (weight, count) = if last == Value::Null { (1, 0) } else { (5, 2) };
        assert_eq!(r.rows, [vec![Value::Null, last, i(weight)]]);
        assert_eq!(r.counters.properties_set, count);
    }
}

#[test]
fn create_assigns_ids_labels_types_and_weights() {
    let mut g = Graph::directed();
    g.add_nodes(["2", "x"]).unwrap();
    // Two nodes at the start: the counter starts at 2 and skips the taken "2".
    let r = x(
        &mut g,
        "CREATE (a:A:B:A {n: 1, z: null})-[r:T {w: 0.5, weight: 7}]->(b), (b)-[:U]->(a) \
         RETURN id(a), id(b), labels(a), type(r), weight(r), r",
    );
    assert_eq!(
        r.rows,
        [vec![
            s("3"),
            s("4"),
            list(vec![s("A"), s("B")]),
            s("T"),
            i(7),
            list(vec![s("3"), s("4")])
        ]]
    );
    assert_eq!(
        r.counters,
        UpdateCounters {
            nodes_created: 2,
            edges_created: 2,
            properties_set: 3,
            labels_added: 2,
            ..Default::default()
        }
    );
    let snap = g.commit("created");
    assert_eq!(
        snap.node_attr("3", "labels").unwrap(),
        Some(list(vec![s("A"), s("B")]))
    );
    assert_eq!(snap.edge_attr("3", "4", "type").unwrap(), Some(s("T")));
    assert_eq!(snap.edge_attr("4", "3", "type").unwrap(), Some(s("U")));
    assert_eq!(
        (
            snap.weight("3", "4").unwrap(),
            snap.weight("4", "3").unwrap()
        ),
        (7, 1)
    );
    assert_eq!(snap.edge_attr("3", "4", "weight").unwrap(), None);
    // The counter continues within a statement (UNION parts included), never reuses an ID
    // deleted by the statement, and a created edge that exists is EdgeExists.
    let mut w = snap.branch();
    let r = x(
        &mut w,
        "MATCH (n) WHERE id(n) = 'x' DETACH DELETE n CREATE (m) RETURN id(m) AS id \
         UNION ALL CREATE (m) RETURN id(m) AS id",
    );
    assert_eq!(r.rows, [vec![s("5")], vec![s("6")]]);
    assert!(matches!(
        execute(&mut w, "MATCH (a), (b) WHERE id(a) = '3' AND id(b) = '4' CREATE (a)-[:V]->(b)", &BTreeMap::new()),
        Err(Error::EdgeExists(u, v)) if u == "3" && v == "4"
    ));
    for text in [
        "CREATE ()-[:A|B]->()",
        "CREATE ()-[]->()",
        "CREATE ()-[:A]-()",
        "CREATE ()-[:A*2]->()",
        "MATCH (a) CREATE (a)",
        "MATCH (a) CREATE (a:L)-[:T]->()",
        "MATCH (a)-[r]->() CREATE ()-[r:T]->()",
        "CREATE ({w: -1})-[:T {weight: -1}]->()",
        "CREATE ()-[:T {weight: 1.5}]->()",
        "CREATE ()-[:T {type: 'U'}]->()",
        "MATCH (a) CREATE ({p: a})",
    ] {
        let before = w.commit("before").content_digest();
        assert!(execute(&mut w, text, &BTreeMap::new()).is_err(), "{text}");
        assert!(!w.has_uncommitted_edits(), "{text}");
        assert_eq!(w.commit("after").content_digest(), before, "{text}");
    }
}

#[test]
fn merge_works_row_by_row() {
    let mut g = Graph::directed();
    let r = x(
        &mut g,
        "UNWIND [1, 2, 1, 1] AS k MERGE (n:N {k: k}) ON CREATE SET n.created = k \
         ON MATCH SET n.seen = coalesce(n.seen, 0) + 1 RETURN id(n), n.created, n.seen",
    );
    // Rows see what earlier rows created and set; RETURN reads the graph after the clause.
    assert_eq!(
        r.rows,
        [
            vec![s("0"), i(1), i(2)],
            vec![s("1"), i(2), Value::Null],
            vec![s("0"), i(1), i(2)],
            vec![s("0"), i(1), i(2)],
        ]
    );
    assert_eq!((r.counters.nodes_created, r.counters.labels_added), (2, 2));
    // Relationships: bound ends are joined, an undirected pattern matches either direction and
    // creates from left to right.
    let r = x(
        &mut g,
        "MATCH (a:N {k: 1}), (b:N {k: 2}) MERGE (a)-[r:R]->(b) MERGE (b)-[s:R]-(a) \
         MERGE (b)-[t:S]-(a) RETURN r = s, type(t), startNode(t) = b",
    );
    assert_eq!(r.rows, [vec![Value::Bool(true), s("S"), Value::Bool(true)]]);
    assert_eq!(r.counters.edges_created, 2);
    for text in [
        "MATCH (a) MERGE (a)",
        "MERGE (n {k: null})",
        "MATCH (a)-[r]->() MERGE (a)-[r:R]->()",
        "MERGE ()-[:A*2]->()",
    ] {
        assert!(execute(&mut g, text, &BTreeMap::new()).is_err(), "{text}");
    }
}

#[test]
fn set_is_atomic_and_refuses_conflicts() {
    let mut g = Graph::directed();
    x(
        &mut g,
        "CREATE ({id: 1, v: 10}), ({id: 2, v: 20}), ({id: 3, v: 30})",
    );
    let base = g.commit("base");
    // Every item reads the graph before the clause: a swap.
    let mut w = base.branch();
    let r = x(
        &mut w,
        "MATCH (a {id: 1}), (b {id: 2}) SET a.v = b.v, b.v = a.v RETURN a.v, b.v",
    );
    assert_eq!(r.rows, [vec![i(20), i(10)]]);
    assert_eq!(r.counters.properties_set, 2);
    // The same value twice is fine; two values for one property are an error, and nothing
    // changes.
    let mut w = base.branch();
    x(
        &mut w,
        "MATCH (a {id: 1}), (b) WHERE b.id > 1 SET a.flag = true",
    );
    let before = w.commit("w").content_digest();
    let e = execute(
        &mut w,
        "MATCH (a {id: 1}), (b) WHERE b.id > 1 SET a.v = b.v",
        &BTreeMap::new(),
    );
    assert!(
        matches!(&e, Err(Error::InvalidArgument(m)) if m.contains("conflicting SET")),
        "{e:?}"
    );
    assert!(
        execute(
            &mut w,
            "MATCH (a {id: 1}) SET a.v = 1, a.v = 2",
            &BTreeMap::new()
        )
        .is_err()
    );
    assert!(
        execute(
            &mut w,
            "MATCH (a {id: 1}) SET a = {x: 1}, a.v = 5",
            &BTreeMap::new()
        )
        .is_err()
    );
    assert!(!w.has_uncommitted_edits());
    assert_eq!(w.commit("w").content_digest(), before);
    // `=` replaces the properties (labels stay), `+=` merges, null removes, labels append to
    // the `labels` list; writing the current value counts as no change.
    let mut w = base.branch();
    x(&mut w, "MATCH (a {id: 1}) SET a:L, a.label = 'K'");
    let r = x(
        &mut w,
        "MATCH (a {id: 1}) SET a = {id: 1, w: 5}, a:M:L RETURN labels(a), properties(a)",
    );
    assert_eq!(
        r.rows,
        [vec![
            list(vec![s("K"), s("L"), s("M")]),
            Value::Map(
                [
                    ("id".into(), i(1)),
                    ("label".into(), s("K")),
                    ("labels".into(), list(vec![s("L"), s("M")])),
                    ("w".into(), i(5)),
                ]
                .into_iter()
                .collect::<chronograph_core::Attrs>()
                .into()
            )
        ]]
    );
    assert_eq!((r.counters.properties_set, r.counters.labels_added), (2, 1));
    let r = x(
        &mut w,
        "MATCH (a {id: 1}) SET a += {w: null, z: 3}, a.id = 1 RETURN a.w, a.z",
    );
    assert_eq!(r.rows, [vec![Value::Null, i(3)]]);
    assert_eq!(r.counters.properties_set, 2);
    // Null targets are skipped; other values are errors.
    let r = x(
        &mut w,
        "OPTIONAL MATCH (n {id: 99}) SET n.x = 1, n:L RETURN n",
    );
    assert_eq!(
        (r.rows.clone(), r.counters),
        (vec![vec![Value::Null]], UpdateCounters::default())
    );
    for text in [
        "WITH {a: 1} AS m SET m.a = 2",
        "MATCH (a {id: 1}) SET a.labels = 'x' SET a:Q",
        "MATCH (a {id: 1}) SET a.p = a",
        "MATCH (a {id: 1}) SET a = 5",
    ] {
        assert!(execute(&mut w, text, &BTreeMap::new()).is_err(), "{text}");
    }
}

/// MERGE matches the relationships it creates: `weight` in its pattern is the edge weight in both,
/// and what a pattern cannot match it does not create.
#[test]
fn merge_matches_the_weighted_relationships_it_creates() {
    let outcome = |g: &mut Graph, text: &str| {
        let r = x(g, text);
        let created = (r.counters.nodes_created, r.counters.edges_created);
        (r.rows, created)
    };
    let yes = Value::Bool(true);
    for mut g in [Graph::directed(), Graph::undirected()] {
        let text = "MERGE (a:A)-[r:T {weight: 3}]->(b:B) ON CREATE SET r.new = true \
                    ON MATCH SET r.seen = true RETURN id(a), id(b), weight(r), r.new, r.seen";
        let row = |seen| [vec![s("0"), s("1"), i(3), yes.clone(), seen]].to_vec();
        assert_eq!(outcome(&mut g, text), (row(Value::Null), (2, 1)));
        assert_eq!(outcome(&mut g, text), (row(yes.clone()), (0, 0)));
        // Rows see what the rows before them created.
        let text = "UNWIND [5, 5, 6, 3] AS w MERGE (:A)-[r:T {weight: w}]->(:B) RETURN weight(r)";
        let weights = [5, 5, 6, 3].map(|w| vec![i(w)]).to_vec();
        assert_eq!(outcome(&mut g, text), (weights, (4, 2)));
    }
    // Between bound nodes: another weight is another pattern, which the edge that exists is in
    // the way of; without a weight every weight matches.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let ends = "MATCH (a), (b) WHERE id(a) = 'a' AND id(b) = 'b'";
    let merge = |g: &mut Graph, map: &str| {
        let text = format!("{ends} MERGE (a)-[r:T {map}]->(b) RETURN weight(r)");
        execute(g, &text, &BTreeMap::new())
    };
    let weight = |r: chronograph_core::Result<ExecuteResult>| {
        let r = r.unwrap();
        (r.rows[0][0].clone(), r.counters.edges_created)
    };
    assert_eq!(weight(merge(&mut g, "{weight: 10}")), (i(10), 1));
    assert_eq!(weight(merge(&mut g, "{weight: 10}")), (i(10), 0));
    assert_eq!(weight(merge(&mut g, "")), (i(10), 0));
    for map in ["{weight: 20}", "{weight: 10, k: 1}"] {
        assert!(
            matches!(merge(&mut g, map), Err(Error::EdgeExists(..))),
            "{map}"
        );
    }
    // An attribute called `weight` does not count for MERGE; MATCH reads it.
    g.set_edge_attr("a", "b", "weight", 99).unwrap();
    assert_eq!(weight(merge(&mut g, "{weight: 10}")), (i(10), 0));
    assert!(matches!(
        merge(&mut g, "{weight: 99}"),
        Err(Error::EdgeExists(..))
    ));
    for (w, count) in [(10, 0), (99, 1)] {
        let text = format!("MATCH ()-[r {{weight: {w}}}]->() RETURN count(r)");
        assert_eq!(x(&mut g, &text).rows, [[i(count)]]);
    }
    // No query integer is a weight above 2^63 - 1.
    g.set_weight("a", "b", 1 << 63).unwrap();
    for w in ["9223372036854775807", "-9223372036854775808"] {
        assert!(merge(&mut g, &format!("{{weight: {w}}}")).is_err(), "{w}");
    }
    // What is no weight, or a second type, is an error whether or not there is an edge.
    g.set_weight("a", "b", 1).unwrap();
    let mut without = Graph::directed();
    without.add_nodes(["a", "b"]).unwrap();
    for g in [&mut g, &mut without] {
        for map in [
            "{weight: -1}",
            "{weight: 1.0}",
            "{weight: '1'}",
            "{weight: null}",
            "{type: 'T'}",
        ] {
            let e = merge(g, map).unwrap_err();
            assert!(matches!(e, Error::InvalidArgument(_)), "{map}: {e}");
        }
    }
    // The type is refused even if no row reaches the clause.
    let mut empty = Graph::directed();
    for text in [
        "MATCH (n) MERGE (n)-[:T {type: 'T'}]->(m)",
        "MATCH (n) CREATE (n)-[:T {type: null}]->(m)",
    ] {
        let e = execute(&mut empty, text, &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains("give it once"), "{text}: {e}");
    }
    // Labels are attributes, too: a list that lacks the pattern's label would grow by it, and
    // the pattern would not match the node.
    for (text, ok) in [
        ("MERGE (n:A {labels: ['A', 'B']})", true),
        ("MERGE (n:A {label: 'B'})", true),
        ("MERGE (n:A {labels: ['B']})", false),
        ("CREATE (n:A {labels: ['B']})", true),
    ] {
        let mut g = Graph::directed();
        let first = execute(&mut g, text, &BTreeMap::new());
        assert_eq!(first.is_ok(), ok, "{text}: {first:?}");
        if ok && text.starts_with("MERGE") {
            assert_eq!(
                x(&mut g, text).counters,
                UpdateCounters::default(),
                "{text}"
            );
        }
    }
}

/// A value with nulls and NaNs in it, or without.
fn any_value(rng: &mut Rng, depth: u64) -> Value {
    let map = |v: Value| Value::Map(Arc::new(Attrs::from([("k".into(), v)])));
    match rng.below(if depth == 0 { 7 } else { 13 }) {
        0 => Value::Null,
        1 => Value::Float(f64::NAN),
        2 => i(1),
        3 => Value::Float(1.0),
        4 => Value::Float(-0.0),
        5 => s("NaN"),
        6 => Value::Bool(true),
        7 | 8 => map(any_value(rng, depth - 1)),
        _ => {
            let n = rng.below(4);
            list((0..n).map(|_| any_value(rng, depth - 1)).collect())
        }
    }
}

/// Null and NaN equal nothing, not even themselves, and so does what holds one of them. A pattern
/// with such a value never matches, and MERGE would create it again for every row and every time:
/// it refuses, like Neo4j does for null and NaN. (The openCypher TCK has the case of null and calls
/// it MergeReadOwnWrites.) Everything else it creates once.
#[test]
fn merge_creates_only_what_it_finds_again() {
    fn equals_itself(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::Float(x) => !x.is_nan(),
            Value::List(items) => items.iter().all(equals_itself),
            Value::Map(map) => map.values().all(equals_itself),
            _ => true,
        }
    }
    let nan = Value::Float(f64::NAN);
    let mut values = vec![
        list(vec![i(1), i(2)]),
        list(vec![i(1), Value::Null]),
        Value::Map(Arc::new(Attrs::from([("key".into(), Value::Null)]))),
        nan.clone(),
        list(vec![list(vec![]), nan.clone()]),
        Value::Null,
    ];
    let mut rng = Rng::new(474);
    values.extend((0..200).map(|_| any_value(&mut rng, 3)));
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let mut refused = 0;
    for (v, form) in values.iter().flat_map(|v| {
        [
            ("MERGE (n {v: $v})", (1, 0)),
            ("MERGE (n:L {u: 1, v: $v, u: 1.0})", (1, 0)),
            ("MERGE (a)-[r:T {v: $v}]->(b)", (0, 1)),
            ("MERGE (:A)-[:T {v: $v, weight: 2}]->(:B {v: $v})", (2, 1)),
            ("FOREACH (x IN [1, 2] | MERGE (:N {v: $v}))", (1, 0)),
        ]
        .map(|form| (v, form))
    }) {
        let (merge, created) = form;
        // Two equal rows, after a clause that changed something.
        let text = format!(
            "MATCH (a), (b) WHERE id(a) = 'a' AND id(b) = 'b' SET a.seen = 1 WITH a, b \
             UNWIND [1, 2] AS row {merge}"
        );
        let params = BTreeMap::from([("v".to_string(), v.clone())]);
        let mut g = base.branch();
        g.add_node("pending").unwrap();
        let first = execute(&mut g, &text, &params);
        if equals_itself(v) {
            let c = first
                .unwrap_or_else(|e| panic!("{merge}, {v}: {e}"))
                .counters;
            assert_eq!((c.nodes_created, c.edges_created), created, "{merge}, {v}");
            let again = execute(&mut g, &text, &params).unwrap().counters;
            assert_eq!(again, UpdateCounters::default(), "{merge}, {v}");
        } else {
            refused += 1;
            let what = format!("MERGE cannot create an element whose property `v` is {v}");
            assert!(
                matches!(&first, Err(Error::InvalidArgument(m)) if m.contains(&what)),
                "{merge}, {v}: {first:?}"
            );
            let changes = diff(&base, &g.commit("")).unwrap();
            assert_eq!(changes.added_nodes, ["pending".into()], "{merge}, {v}");
            assert_eq!(changes.len(), 1, "{merge}, {v}: {changes:?}");
        }
        // CREATE takes any value.
        if merge == "MERGE (n {v: $v})" {
            let text = text.replace("MERGE", "CREATE");
            let r = execute(&mut base.branch(), &text, &params).unwrap();
            assert_eq!(r.counters.nodes_created, 2, "{v}");
        }
    }
    assert!((200..800).contains(&refused), "{refused}");
    // A property that the pattern names twice has one value in the end.
    for (map, matches) in [
        ("{x: 1, x: 2}", false),
        ("{x: [1], y: 0, x: [1, 1]}", false),
        ("{weight: 1, weight: 2}", false),
        ("{x: 1, x: 1.0}", true),
        ("{weight: 2, weight: 2}", true),
    ] {
        for pattern in ["(:A)-[:T MAP]->(:B)", "(n MAP)"] {
            let text = format!("UNWIND [1, 2] AS i MERGE {}", pattern.replace("MAP", map));
            let mut g = base.branch();
            match execute(&mut g, &text, &BTreeMap::new()) {
                Ok(r) => {
                    assert!(matches, "{text}");
                    assert!(r.counters.nodes_created <= 2, "{text}");
                    assert_eq!(
                        x(&mut g, &text).counters,
                        UpdateCounters::default(),
                        "{text}"
                    );
                }
                Err(e) => {
                    assert!(!matches, "{text}: {e}");
                    assert!(e.to_string().contains("has two values"), "{text}: {e}");
                }
            }
        }
    }
}

/// What a pattern of MERGE asks for must not change when the pattern is created, or the next row and
/// the next statement create it again. Of all that an expression can read, only the connections of
/// the nodes do: MERGE refuses to ask for them, whatever the graph and the rows are.
#[test]
fn merge_asks_for_nothing_that_it_changes() {
    // What reads the node or relationship `x`, and what the error names if it is refused.
    let of_node = [
        ("x.k", ""),
        ("x['k']", ""),
        ("properties(x).k", ""),
        ("coalesce(x.none, 0)", ""),
        ("size(keys(x))", ""),
        ("labels(x)", ""),
        ("x:A", ""),
        ("id(x)", ""),
        ("exists(x.k)", ""),
        ("[y IN [x] WHERE y.k = 1 | y.k]", ""),
        ("degree(x)", "degree"),
        ("in_degree(x)", "in_degree"),
        ("inDegree(x)", "indegree"),
        ("out_degree(x)", "out_degree"),
        ("outDegree(x)", "outdegree"),
        ("[y IN [x] | 1 + degree(y)]", "degree"),
        ("CASE WHEN x.k = 1 THEN 1 ELSE degree(x) END", "degree"),
        ("EXISTS { MATCH (x)-->() }", "EXISTS"),
        ("EXISTS { (x)--() }", "EXISTS"),
        ("NOT EXISTS { MATCH (y:N) RETURN y }", "EXISTS"),
        ("exists((x)-->())", "EXISTS"),
        ("size([y IN [x] WHERE (y)--()])", "EXISTS"),
    ];
    let of_relationship = [
        ("x.k", ""),
        ("properties(x).k", ""),
        ("size(keys(x))", ""),
        ("type(x)", ""),
        ("weight(x)", ""),
        ("id(x)", ""),
        ("[startNode(x).k, endNode(x).k]", ""),
        ("degree(startNode(x))", "degree"),
    ];
    // Where `x` comes from, the pattern around the value `?`, and what creating it once counts.
    let with_node = [
        ("MATCH (x:H) ", "(:N {v: ?})", (1, 0)),
        ("MATCH (x:H) ", "(x)-[:T {v: ?}]->(:N)", (1, 1)),
        ("MATCH (x:H) ", "(x)<-[:T]-(:N {v: ?})", (1, 1)),
        ("MATCH (x:H) ", "(:M {v: ?})-[:T {v: ?}]->(:N)", (2, 1)),
        ("", "(x:A {k: 1})-[:T {v: ?}]->(:N)", (2, 1)),
        ("", "(x:A {k: 1})-[:T]->(:N {v: ?})", (2, 1)),
        (
            "",
            "(:M)-[:T]->(x:A {k: 1})<-[:U {v: ?}]-(:N {v: ?})",
            (3, 2),
        ),
    ];
    let with_relationship = [
        ("MATCH (:H)-[x:E]->(:P) ", "(:N {v: ?})", (1, 0)),
        (
            "MATCH (h:H)-[x:E]->(:P) ",
            "(h)-[:T {v: ?}]->(:N {v: ?})",
            (1, 1),
        ),
        (
            "",
            "(:M {k: 1})-[x:R {k: 1, weight: 3}]->(:A {k: 2})-[:T {v: ?}]->(:N)",
            (3, 2),
        ),
    ];
    let unchanged = |base: &Snapshot, g: &mut Graph, text: &str| {
        let changes = diff(base, &g.commit("")).unwrap();
        assert_eq!(changes.added_nodes, ["pending".into()], "{text}");
        assert_eq!(changes.len(), 1, "{text}: {changes:?}");
    };
    let check = |base: &Snapshot, value: (&str, &str), place: (&str, &str, (u64, u64))| {
        let ((value, refused), (before, pattern, created)) = (value, place);
        let pattern = pattern.replace('?', value);
        let merge = format!("{before}MERGE {pattern}");
        if refused.is_empty() {
            // Two equal rows, the clause a second time, and then the statement a second time.
            let text = format!("UNWIND [1, 2] AS row {merge} WITH count(*) AS rows {merge}");
            let mut g = base.branch();
            let c = x(&mut g, &text).counters;
            assert_eq!((c.nodes_created, c.edges_created), created, "{text}");
            let again = x(&mut g, &text).counters;
            assert_eq!(again, UpdateCounters::default(), "{text}");
            return;
        }
        for text in [
            merge.clone(),
            format!("UNWIND [1, 2] AS row {merge}"),
            format!("UNWIND [] AS row {merge}"),
            format!("CREATE (:Z) WITH 1 AS one {merge}"),
            format!("{before}FOREACH (row IN [1, 2] | MERGE {pattern})"),
        ] {
            let mut g = base.branch();
            g.add_node("pending").unwrap();
            let result = execute(&mut g, &text, &BTreeMap::new());
            let what = format!("the property `v` of the pattern uses `{refused}`");
            assert!(
                matches!(&result, Err(Error::InvalidArgument(m)) if m.contains(&what)),
                "{text}: {result:?}"
            );
            unchanged(base, &mut g, &text);
        }
    };
    for mut g in [Graph::directed(), Graph::undirected()] {
        let two = "CREATE (:H {k: 1})-[:E {k: 1, weight: 2}]->(:P {k: 2})";
        x(&mut g, two);
        let base = g.commit("base");
        for value in of_node {
            for place in with_node {
                check(&base, value, place);
            }
        }
        for value in of_relationship {
            for place in with_relationship {
                check(&base, value, place);
            }
        }
        // What the error proposes: a value from before the clause, or one that is set afterwards.
        let before = "MATCH (h:H) WITH h, degree(h) AS d MERGE (:S {of: id(h), d: d})";
        let after = "MERGE (a:A)-[r:R]->(:B) ON CREATE SET r.d = degree(a)";
        for (text, created) in [(before, (1, 0)), (after, (2, 1))] {
            let c = x(&mut g, text).counters;
            assert_eq!((c.nodes_created, c.edges_created), created, "{text}");
            let again = x(&mut g, text).counters;
            assert_eq!(again, UpdateCounters::default(), "{text}");
        }
        let read = "MATCH (s:S), (:A)-[r:R]->(:B) RETURN s.d, r.d";
        assert_eq!(rows(&q(&g.commit(""), read)), [[i(1), i(1)]]);
        // A statement may itself change what the pattern asked for.
        let text = "UNWIND [1, 2] AS row MERGE (n:N {k: 1}) ON CREATE SET n.k = 2";
        assert_eq!(x(&mut g, text).counters.nodes_created, 2);
        // The nodes are created first: none can have a value from a relationship of the pattern.
        let text = "MERGE (:M)-[x:R {k: 1}]->(:N {v: x.k})";
        let mut g = base.branch();
        g.add_node("pending").unwrap();
        let e = execute(&mut g, text, &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains("`x` is used before"), "{e}");
        unchanged(&base, &mut g, text);
    }
}

/// `x = map` also sets the properties that the map leaves out, to null: whether that conflicts
/// with another item, or another row, does not depend on what the element has.
#[test]
fn replacing_maps_conflict_on_what_they_leave_out() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 3).unwrap();
    g.set_node_attr("a", "label", "L").unwrap();
    g.set_edge_attr("a", "b", "type", "T").unwrap();
    let base = g.commit("base");
    // The properties of node `a` or of the relationship, without the label or type.
    let props = |g: &Graph, on: &str| -> Vec<(String, Value)> {
        let attrs = match on {
            "n" => g.node_attrs("a").unwrap(),
            _ => g.edge_attrs("a", "b").unwrap(),
        };
        let own = attrs.iter().filter(|(k, _)| k.len() == 1);
        own.map(|(k, v)| (k.to_string(), v.clone())).collect()
    };
    for on in ["n", "r"] {
        for before in [&[][..], &["x"], &["y"], &["x", "y", "z"]] {
            let start = || {
                let mut g = base.branch();
                for k in before {
                    g.set_node_attr("a", k, 0).unwrap();
                    g.set_edge_attr("a", "b", k, 0).unwrap();
                }
                g
            };
            let run = |g: &mut Graph, rows: &str, set: &str| {
                let text = format!("{rows} MATCH (n)-[r]->(m) SET {}", set.replace('@', on));
                (execute(g, &text, &BTreeMap::new()), text)
            };
            for (rows, set) in [
                ("UNWIND [{x: 1}, {y: 2}] AS v", "@ = v"),
                ("UNWIND [{x: 1}, {x: 1, y: 2}] AS v", "@ = v"),
                ("UNWIND [{x: 1, y: 2}, {x: 1, y: null}] AS v", "@ = v"),
                ("UNWIND [{}, {x: 1}] AS v", "@ = v"),
                ("", "@ = {x: 1}, @.y = 2"),
                ("", "@.y = 2, @ = {x: 1}"),
                ("", "@ = {x: 1}, @ += {y: 2}"),
                ("", "@ += {y: 2, x: 1}, @ = {x: 1}"),
                ("", "@ = {x: 1}, @ = {y: 2}"),
            ] {
                let mut g = start();
                match run(&mut g, rows, set) {
                    (Err(Error::InvalidArgument(m)), text) => {
                        assert!(m.contains("conflicting SET"), "{text}: {m}");
                    }
                    other => panic!("{before:?}: {other:?}"),
                }
                assert_eq!(props(&g, on), props(&start(), on), "{before:?} {on} {set}");
            }
            // What agrees is no conflict: equal maps, null for what is left out, and items on
            // the labels, the type and the weight, which are not left out but kept.
            let kept = match on {
                "n" => "@ = {x: 1}, @:M, @.label = 'L'",
                _ => "@ = {x: 1}, @.weight = 3, @.type = 'T'",
            };
            for (rows, set) in [
                ("UNWIND [{x: 1}, {x: 1}] AS v", "@ = v"),
                ("UNWIND [{x: 1}, {x: 1, y: null}] AS v", "@ = v"),
                ("", "@ = {x: 1}, @.x = 1"),
                ("", "@ = {x: 1}, @.y = null"),
                ("", "@.y = null, @ = {x: 1}"),
                ("", kept),
            ] {
                let mut g = start();
                let (result, text) = run(&mut g, rows, set);
                assert!(result.is_ok(), "{before:?} {text}: {result:?}");
                assert_eq!(props(&g, on), [("x".into(), i(1))], "{before:?} {text}");
                assert_eq!(g.weight("a", "b").unwrap(), 3);
            }
            // Maps that only add still merge.
            let mut g = start();
            let (result, text) = run(&mut g, "UNWIND [{x: 1}, {y: 2}] AS v", "@ += v");
            assert!(result.is_ok(), "{text}: {result:?}");
            let merged = props(&g, on);
            assert_eq!(merged[..2], [("x".into(), i(1)), ("y".into(), i(2))]);
        }
    }
    // The same in the actions of MERGE.
    let mut g = Graph::directed();
    x(&mut g, "CREATE (:N {k: 1})");
    for (k, action) in [(1, "ON MATCH"), (2, "ON CREATE")] {
        let text = format!("MERGE (n:N {{k: {k}}}) {action} SET n = {{k: {k}}}, n.y = 2");
        assert!(execute(&mut g, &text, &BTreeMap::new()).is_err(), "{text}");
    }
}

#[test]
fn relationship_weights_and_properties() {
    let mut g = Graph::directed();
    x(&mut g, "CREATE (a {n: 'a'})-[:T {x: 1}]->(b {n: 'b'})");
    let r = x(
        &mut g,
        "MATCH ()-[r:T]->() SET r.weight = 40, r.y = 2 RETURN weight(r), properties(r)",
    );
    assert_eq!(r.rows[0][0], i(40));
    assert_eq!(r.counters.properties_set, 2);
    // `=` keeps the type and the weight unless the map sets it.
    let r = x(
        &mut g,
        "MATCH ()-[r]->() SET r = {z: 3} RETURN weight(r), type(r), keys(r)",
    );
    assert_eq!(r.rows, [vec![i(40), s("T"), list(vec![s("type"), s("z")])]]);
    let r = x(
        &mut g,
        "MATCH ()-[r]->() SET r += {weight: 5} RETURN weight(r)",
    );
    assert_eq!(r.rows, [vec![i(5)]]);
    for text in [
        "MATCH ()-[r]->() REMOVE r.weight",
        "MATCH ()-[r]->() SET r.weight = null",
        "MATCH ()-[r]->() SET r.weight = -2",
        "MATCH ()-[r]->() SET r.weight = 'heavy'",
        "MATCH ()-[r]->() SET r:Label",
    ] {
        assert!(execute(&mut g, text, &BTreeMap::new()).is_err(), "{text}");
    }
    assert_eq!(g.weight("0", "1").unwrap(), 5);
}

/// An attribute named `weight` is not the weight of a relationship: copying one relationship to
/// another (or to itself) and replacing its properties leave both alone.
#[test]
fn relationship_copies_keep_the_weight_and_an_attribute_of_that_name() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let props = |w: i64, cost: i64| [("type", s("T")), ("weight", i(w)), ("cost", i(cost))];
    g.add_edge_with_attrs("a", "b", 4, props(7, 3)).unwrap();
    g.add_edge_with_attrs("b", "c", 5, props(9, 8)).unwrap();
    g.set_node_attr("c", "weight", 2).unwrap();
    let base = g.commit("base");
    let find = "MATCH (a)-[r]->(b)-[s]->(c) ";
    // (weight, the attribute, cost) of a -> b and the changes counted.
    let after = |clause: &str| {
        let mut g = base.branch();
        let r = x(&mut g, &format!("{find}{clause}"));
        // The other relationship and the node stay as they are.
        assert_eq!(g.weight("b", "c").unwrap(), 5);
        let attrs = g.edge_attrs("a", "b").unwrap();
        let attr = |k: &str| attrs.get(k).cloned();
        assert_eq!(attr("type"), Some(s("T")), "{clause}");
        assert_eq!(
            g.has_uncommitted_edits(),
            r.counters.properties_set > 0,
            "{clause}"
        );
        (
            (
                g.weight("a", "b").unwrap(),
                attr("weight"),
                attr("cost"),
                attr("new"),
            ),
            r.counters.properties_set,
        )
    };
    let shadow = Some(i(7));
    for (clause, weight, cost, new, set) in [
        ("SET r = r", 4, Some(3), None, 0),
        ("SET r += r", 4, Some(3), None, 0),
        ("SET r = s", 4, Some(8), None, 1),
        ("SET r += s", 4, Some(8), None, 1),
        ("SET r = {cost: 3}", 4, Some(3), None, 0),
        ("SET r = {}", 4, None, None, 1),
        ("SET r = {new: 1}", 4, None, Some(1), 2),
        // `weight` as an item of a map is the weight, wherever the map comes from.
        ("SET r.weight = 6", 6, Some(3), None, 1),
        ("SET r += {weight: 6}", 6, Some(3), None, 1),
        ("SET r = {weight: 6}", 6, None, None, 2),
        ("SET r += properties(r)", 7, Some(3), None, 1),
        ("SET r += c", 2, Some(3), None, 1),
    ] {
        assert_eq!(
            after(clause),
            (
                (weight, shadow.clone(), cost.map(i), new.map(i)),
                set as u64
            ),
            "{clause}"
        );
    }
    // The history of the edge has the changes that the statements made, and routes the weights.
    let mut g = base.branch();
    x(&mut g, &format!("{find}SET r = r, s += s"));
    let same = g.commit("same");
    assert!(diff(&base, &same).unwrap().is_empty());
    let length = algorithms::shortest_path_length(&same, "a", "c", true);
    assert_eq!(length.unwrap(), Some(9));
    // For a node it is an attribute like any other.
    let mut g = base.branch();
    x(&mut g, &format!("{find}SET a = r, c += r"));
    for id in ["a", "c"] {
        let attrs = g.node_attrs(id).unwrap();
        assert_eq!(attrs.len(), 2, "{attrs:?}");
        assert_eq!(
            (attrs["cost"].clone(), attrs["weight"].clone()),
            (i(3), i(7))
        );
    }
}

#[test]
fn update_errors_follow_the_first_row() {
    let mut g = Graph::directed();
    x(&mut g, "CREATE ({labels: 1})-[:T]->({labels: 2})");
    for clause in ["SET n:X", "DELETE n"] {
        for (order, first) in [("DESC", "1"), ("ASC", "0")] {
            let text = format!("MATCH (n) WITH n ORDER BY id(n) {order} {clause}");
            let error = execute(&mut g, &text, &BTreeMap::new()).unwrap_err();
            assert!(
                error.to_string().contains(&format!("node `{first}`")),
                "{text}: {error}"
            );
        }
    }
}

#[test]
fn label_changes_count_each_name_once_and_name_the_failing_clause() {
    let mut g = Graph::directed();
    let r = x(
        &mut g,
        "CREATE (a)-[:T]->() SET a:B:A:B, a:C REMOVE a:A, a:A RETURN labels(a)",
    );
    assert_eq!(r.rows, [[list(vec![s("B"), s("C")])]]);
    assert_eq!((r.counters.labels_added, r.counters.labels_removed), (3, 1));
    for clause in ["SET", "REMOVE"] {
        let text = format!("MATCH ()-[r]->() {clause} r:L");
        let expected =
            format!("query: {clause} r:...: labels belong to nodes, and `r` is a relationship");
        assert!(matches!(
            execute(&mut g, &text, &BTreeMap::new()),
            Err(Error::InvalidArgument(m)) if m == expected
        ));
    }
}

#[test]
fn remove_and_delete() {
    let mut g = Graph::directed();
    x(
        &mut g,
        "CREATE (a:A {label: 'B', p: 1, q: 2})-[:T]->(b:A), (b)-[:T]->(c), (c)-[:T]->(a)",
    );
    let base = g.commit("base");
    let mut w = base.branch();
    let r = x(
        &mut w,
        "MATCH (n {p: 1}) REMOVE n:B, n.p, n.missing RETURN labels(n), keys(n)",
    );
    assert_eq!(
        r.rows,
        [vec![list(vec![s("A")]), list(vec![s("labels"), s("q")])]]
    );
    assert_eq!(
        (r.counters.labels_removed, r.counters.properties_set),
        (1, 1)
    );
    // DELETE refuses nodes that keep relationships; nothing changes.
    let mut w = base.branch();
    let e = execute(&mut w, "MATCH (n:A) DELETE n", &BTreeMap::new());
    assert!(
        matches!(&e, Err(Error::InvalidArgument(m)) if m.contains("DETACH DELETE")),
        "{e:?}"
    );
    assert!(!w.has_uncommitted_edits());
    // Deleting a node and all of its relationships in one clause works; references become
    // null, also inside lists and maps.
    let r = x(
        &mut w,
        "MATCH (n {p: 1})-[r]-() WITH n, collect(r) AS rs DELETE n, rs[0], rs[1] \
         RETURN n, rs, {n: n}",
    );
    assert_eq!(
        r.rows,
        [vec![
            Value::Null,
            list(vec![Value::Null, Value::Null]),
            Value::Map(
                [("n".into(), Value::Null)]
                    .into_iter()
                    .collect::<chronograph_core::Attrs>()
                    .into()
            )
        ]]
    );
    assert_eq!((r.counters.nodes_deleted, r.counters.edges_deleted), (1, 2));
    let r = x(&mut w, "MATCH (n) DETACH DELETE n RETURN count(*)");
    assert_eq!(r.rows, [vec![i(2)]]);
    assert_eq!((r.counters.nodes_deleted, r.counters.edges_deleted), (2, 1));
    assert_eq!(w.node_count() + w.edge_count(), 0);
    for text in [
        "MATCH (n) DELETE n:A",
        "MATCH (n) DELETE 1 + 1",
        "WITH [1] AS l DELETE l",
    ] {
        assert!(
            execute(&mut base.branch(), text, &BTreeMap::new()).is_err(),
            "{text}"
        );
    }
    // Null targets are ignored.
    let r = x(
        &mut base.branch(),
        "OPTIONAL MATCH (n:Missing) DETACH DELETE n RETURN n",
    );
    assert_eq!(r.rows, [vec![Value::Null]]);
}

/// The targets of DELETE may be lists of elements: collected ones, the trail of a variable-length
/// relationship, or a list written there, nested ones and nulls included.
#[test]
fn delete_takes_lists_of_elements() {
    // a -> b -> c -> d, and e alone.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1)])
        .unwrap();
    let base = g.commit("base");
    let null = Value::Null;
    let nulls = |n: usize| list(vec![Value::Null; n]);
    let ids = "MATCH (a), (b), (c), (d), (e) \
               WHERE [id(a), id(b), id(c), id(d), id(e)] = ['a', 'b', 'c', 'd', 'e'] ";
    // (statement, first row, nodes and edges deleted)
    for (text, row, deleted) in [
        (
            "MATCH (n) WITH collect(n) AS ns DETACH DELETE ns RETURN ns".to_string(),
            vec![nulls(5)],
            (5, 3),
        ),
        // Each edge is on several trails, and counts once.
        (
            "MATCH (a)-[rs*2]->(b) DELETE rs RETURN rs, id(a)".into(),
            vec![nulls(2), s("a")],
            (0, 3),
        ),
        (
            "MATCH (n)-[rs*0..]->(m) DELETE rs, n RETURN count(*)".into(),
            vec![i(11)],
            (5, 3),
        ),
        (
            format!("{ids} DETACH DELETE [a, null, [b, a, [[]]]] RETURN a, c = c"),
            vec![null.clone(), Value::Bool(true)],
            (2, 2),
        ),
        // A path is its nodes and relationships.
        (
            "MATCH p = ()-[*3]->() DELETE p RETURN p".into(),
            vec![null.clone()],
            (4, 3),
        ),
        (
            "MATCH p = ()-[*3]->() DELETE relationships(p) RETURN p".into(),
            vec![null.clone()],
            (0, 3),
        ),
        (
            "MATCH (n)-->() WITH collect([(n)-[r]->() | r]) AS rs DELETE rs RETURN rs = [], size(rs)"
                .into(),
            vec![Value::Bool(false), i(3)],
            (0, 3),
        ),
        // Every expression that gives a list or an element of one.
        (
            format!("{ids} WITH [a, b] AS l, [e] AS k DETACH DELETE l[1..], l + k, k RETURN l, k"),
            vec![nulls(2), nulls(1)],
            (3, 2),
        ),
        (
            format!("{ids} DETACH DELETE [x IN [a, b, c] WHERE id(x) <> 'b'] RETURN a, id(b), c"),
            vec![null.clone(), s("b"), null.clone()],
            (2, 3),
        ),
        (
            format!(
                "{ids} DETACH DELETE [x IN [1, 2] | e], CASE WHEN true THEN [a] ELSE 1 END RETURN 1"
            ),
            vec![i(1)],
            (2, 1),
        ),
        (
            format!(
                "{ids} DETACH DELETE head([[a, e]]), coalesce(null, [e]), reverse([null]) RETURN 1"
            ),
            vec![i(1)],
            (2, 1),
        ),
        (
            "MATCH (a)-[r]->(b) DELETE startNode(r), [r, endNode(r)] RETURN count(*)".into(),
            vec![i(3)],
            (4, 3),
        ),
        (
            "MATCH (n) DELETE [], [null], null RETURN count(*)".into(),
            vec![i(5)],
            (0, 0),
        ),
    ] {
        let mut w = base.branch();
        let r = x(&mut w, &text);
        assert_eq!(r.rows[0], row, "{text}");
        let c = r.counters;
        assert_eq!((c.nodes_deleted, c.edges_deleted), deleted, "{text}");
        assert_eq!(w.node_count(), 5 - deleted.0 as usize, "{text}");
        assert_eq!(w.edge_count(), 3 - deleted.1 as usize, "{text}");
    }
    // Every parallel edge between the ends of a trail's edges.
    let mut m = Graph::new_multi(true);
    m.add_nodes(["a", "b", "c"]).unwrap();
    for (u, v) in [("a", "b"), ("a", "b"), ("b", "c")] {
        m.add_parallel_edge(u, v, None, 1, [("type", s("T"))])
            .unwrap();
    }
    let r = x(&mut m, "MATCH ()-[rs*2]->() DELETE rs RETURN rs");
    assert_eq!(
        (r.rows, r.counters.edges_deleted),
        (vec![vec![nulls(2)]], 3)
    );
    // A node on the list that keeps a relationship is an error, and so is anything else in a list,
    // wherever it is; nothing changes, pending edits included.
    let mut w = base.branch();
    w.add_node("pending").unwrap();
    for (text, why) in [
        (
            "MATCH (n) WITH collect(n) AS ns DELETE ns",
            "it still has relationships",
        ),
        (
            "MATCH (n) WITH collect(n) + [1] AS l DETACH DELETE l",
            "got a integer",
        ),
        (
            "MATCH (n) WITH [[n], [{n: n}]] AS l DETACH DELETE l",
            "got a map",
        ),
        ("MATCH (n) DETACH DELETE n, [id(n), 'x'][0]", "got a string"),
        ("MATCH (n) WITH {n: n} AS m DETACH DELETE m", "got a map"),
    ] {
        let e = execute(&mut w, text, &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains(why), "{text}: {e}");
    }
    // Of several such nodes on a path or a list, the error names the first one.
    let mut p = Graph::directed();
    p.add_nodes(["a", "b", "c", "d", "x"]).unwrap();
    for (u, v) in ["dc", "cb", "ba", "xc", "xb", "xa"].map(|e| e.split_at(1)) {
        p.add_edge(u, v, 1).unwrap();
    }
    for (text, first) in [
        ("MATCH p = (n)-[*3]->() DELETE p", "b"),
        ("MATCH p = (n)-->()-->()-->() DELETE p", "b"),
        ("MATCH p = (n)-[*3]->() WITH nodes(p) AS ns DELETE ns", "d"),
    ] {
        let e = execute(&mut p, text, &BTreeMap::new()).unwrap_err();
        let why = format!("cannot delete node `{first}`");
        assert!(e.to_string().contains(&why), "{text}: {e}");
    }
    let changes = diff(&base, &w.commit("")).unwrap();
    assert_eq!(changes.added_nodes, ["pending".into()]);
    assert_eq!(changes.len(), 1, "{changes:?}");
    // What can never be deleted is an error on every graph.
    for text in [
        "MATCH (n) DELETE 1",
        "MATCH (n) DELETE [n, 1]",
        "MATCH (n) DELETE [1, 2]",
        "MATCH (n) DELETE {n: n}",
        "MATCH (n) DELETE [1] + 2",
        "MATCH (n) DELETE [n] - 1",
        "MATCH (n) DELETE [x IN [n] | id(x)]",
        "MATCH (n) DELETE [x IN labels(n) WHERE true]",
        "MATCH (n) DELETE range(1, 2)[0..1]",
        "MATCH (n) DELETE CASE WHEN true THEN 1 ELSE 'x' END",
        "MATCH (n) DELETE coalesce(id(n), 1)",
        "MATCH (n) DELETE id(n)",
        "MATCH (n) DELETE n = n",
        "MATCH (n) DELETE NOT true",
        "MATCH (n) DELETE n IS NULL",
        "MATCH (n) DELETE n:L",
        "MATCH (n) DELETE EXISTS { (n) }",
        "MATCH (n) FOREACH (x IN [1] | DELETE x - 1)",
        // Which part of a list written there they take is known.
        "MATCH (n) DELETE head([1, n])",
        "MATCH (n) DELETE last([n, 1])",
        "MATCH (n) DELETE tail([n, 1])",
        "MATCH (n) DELETE head([[n, 1], n])",
        "MATCH (n) DELETE reverse([n, 1])",
        "MATCH (n) DELETE [x IN [n, 1]]",
        "MATCH (n) DELETE [1, 2][..0]",
    ] {
        for g in [&mut Graph::directed(), &mut base.branch()] {
            match execute(g, text, &BTreeMap::new()) {
                Err(Error::InvalidArgument(m)) => {
                    assert!(
                        m.contains("DELETE needs nodes or relationships"),
                        "{text}: {m}"
                    );
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }
}

/// Expressions whose value may hold the node `n`, the relationship `r`, both or neither, with parts
/// of lists that hold something else as well.
fn target(rng: &mut Rng, depth: u64) -> String {
    let leaves = [
        "n",
        "n",
        "r",
        "m",
        "null",
        "1",
        "'x'",
        "[]",
        "startNode(r)",
        "n.list",
    ];
    if depth == 0 {
        return rng.pick(&leaves).to_string();
    }
    let mut sub = || target(rng, depth - 1);
    let (a, b, c) = (sub(), sub(), sub());
    match rng.below(24) {
        0..5 => format!("[{a}, {b}]"),
        5 => format!("[{a}, {b}, {c}]"),
        6 => format!("[{a}]"),
        7 => format!("head({a})"),
        8 => format!("last({a})"),
        9 => format!("tail({a})"),
        10 => format!("reverse({a})"),
        11 => format!("{a}[..1]"),
        12 => format!("{a}[1..]"),
        13 => format!("{a}[0]"),
        14 => format!("[x IN {a} WHERE x = n]"),
        15 => format!("[x IN {a} WHERE x IS NOT NULL | {b}]"),
        16 => format!("[x IN {a} | [x, {b}]]"),
        17 => format!("[x IN {a}]"),
        18 => format!("coalesce({a}, {b})"),
        19 => format!("CASE WHEN true THEN {a} ELSE {b} END"),
        20 => format!("CASE WHEN false THEN {a} END"),
        21 => format!("({a} + {b})"),
        22 => format!("{{k: {a}}}.k"),
        _ => format!("{{k: {a}}}"),
    }
}

/// Behind a `WITH`, the form of a target does not show, so a row decides. The check of the form that
/// comes before may refuse only what the row would refuse, too, or what gives no element.
#[test]
fn delete_refuses_by_form_only_what_a_row_refuses() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    g.set_node_attr("a", "list", list(vec![i(1), i(2)]))
        .unwrap();
    let base = g.commit("base");
    let mut rng = Rng::new(477);
    // Statements that delete, and those refused by their form or by the row.
    let (mut deleting, mut form, mut row) = (0, 0, 0);
    for round in 0..4000 {
        let text = target(&mut rng, 1 + round % 3);
        let run = |clauses: &str| {
            let mut w = base.branch();
            let pattern = "MATCH (n)-[r]->(m) WHERE id(n) = 'a'";
            let r = execute(&mut w, &format!("{pattern} {clauses}"), &BTreeMap::new());
            r.map(|r| (r.counters, w.commit("").content_digest()))
        };
        let expected = run(&format!("WITH n, r, m, {text} AS d DETACH DELETE d"));
        match (run(&format!("DETACH DELETE {text}")), expected) {
            (Ok(got), Ok(expected)) => {
                assert_eq!(got, expected, "{text}");
                deleting += u32::from(got.0 != UpdateCounters::default());
            }
            (Err(e), expected) => {
                let by_form = e
                    .to_string()
                    .contains("DELETE needs nodes or relationships, or");
                match expected {
                    Ok((counters, _)) => {
                        assert!(by_form, "{text}: {e}");
                        assert_eq!(counters, UpdateCounters::default(), "{text}: {e}");
                    }
                    Err(expected) if !by_form => {
                        assert_eq!(e.to_string(), expected.to_string(), "{text}");
                    }
                    Err(_) => {}
                }
                *(if by_form { &mut form } else { &mut row }) += 1;
            }
            (Ok(_), Err(e)) => panic!("{text}: a row refuses it: {e}"),
        }
    }
    assert!(
        deleting > 400 && form > 700 && row > 1200,
        "{deleting} delete, {form} are refused by their form, {row} by a row"
    );
    // Parts of lists that hold something else as well: the node, or only its relationship.
    for (text, nodes) in [
        ("head([n, 42])", 1),
        ("last([42, n])", 1),
        ("tail([42, n, r])", 1),
        ("[n, 42][0]", 1),
        ("[n, 42][..1]", 1),
        ("[x IN [n, 42] WHERE x = n]", 1),
        ("head(reverse([42, n]))", 1),
        ("head([[n], 42])", 1),
        ("last(head([[42, n], 42]))", 1),
        ("coalesce(null, head(['x', n][1..]))", 1),
        ("[1, 2, [r]][2..]", 0),
    ] {
        let text = format!("MATCH (n {{list: [1, 2]}})-[r]->() DETACH DELETE {text}");
        let c = x(&mut base.branch(), &text).counters;
        assert_eq!((c.nodes_deleted, c.edges_deleted), (nodes, 1), "{text}");
    }
}

#[test]
fn foreach_and_clauses_read_earlier_writes() {
    let mut g = Graph::directed();
    let r = x(
        &mut g,
        "FOREACH (k IN range(1, 3) | CREATE (:K {k: k}) FOREACH (j IN [k] | MERGE (:J {j: j % 2}))) \
         MATCH (n:K) WITH count(n) AS ks MATCH (j:J) RETURN ks, count(j)",
    );
    assert_eq!(r.rows, [vec![i(3), i(2)]]);
    assert_eq!(r.counters.nodes_created, 5);
    // A write followed by reads without WITH (the revised syntax), and a LIMIT after a write
    // limits the rows, not the changes.
    let r = x(
        &mut g,
        "MATCH (n:K) SET n.x = n.k * 2 MATCH (m:K) WHERE m.x = 4 RETURN m.k",
    );
    assert_eq!(r.rows, vec![vec![i(2)]; 3]);
    let r = x(
        &mut g,
        "MATCH (n:K) CREATE (n)-[:C]->(:Copy) RETURN n.k LIMIT 1",
    );
    assert_eq!((r.rows.len(), r.counters.nodes_created), (1, 3));
}

/// A subquery that takes nothing from the row is asked again once the graph is another one.
#[test]
fn subqueries_count_what_was_written_before() {
    let mut g = Graph::directed();
    let r = x(
        &mut g,
        "FOREACH (k IN range(1, 3) | CREATE (:K {n: COUNT { (o:K) }})) \
         WITH 1 AS one MATCH (k:K) RETURN k.n, COUNT { (o:K) }",
    );
    assert_eq!(r.rows, [[i(0), i(3)], [i(1), i(3)], [i(2), i(3)]]);
    let r = x(
        &mut g,
        "MATCH (k:K) WITH k, COUNT { (o:K) } AS before CREATE (:K) \
         WITH before, COUNT { (o:K) } AS after RETURN before, after",
    );
    assert_eq!(r.rows, vec![vec![i(3), i(6)]; 3]);
}

/// What an iteration of FOREACH deletes is null in everything after it: the later iterations of
/// its row and of the other rows, the elements still to come, and the rows after the clause. A
/// relationship created again between the same nodes is another one.
#[test]
fn foreach_forgets_what_its_iterations_delete() {
    let null = Value::Null;
    let content = |g: &mut Graph| {
        let s = g.commit("");
        let nodes: Vec<String> = s.nodes().iter().map(|n| n.to_string()).collect();
        let edges = s.edges_with_attrs();
        let edges: Vec<String> = edges
            .iter()
            .map(|(u, v, w, attrs)| format!("{u}-{v} {w} {}", Value::Map(attrs.clone())))
            .collect();
        (nodes.join(" "), edges.join(", "))
    };
    // A node does not come back, however it is reached.
    for text in [
        "MATCH (a) FOREACH (k IN [1, 2] | SET a.v = k DELETE CASE WHEN k = 1 THEN a END) RETURN a",
        "MATCH (a) FOREACH (x IN [a, a, null] | SET x.v = 1 DELETE x) RETURN a",
        "MATCH (a) FOREACH (x IN [{n: a}, {n: a}] | SET (x.n).v = 1 DELETE x.n) RETURN a",
        "MATCH (a) FOREACH (x IN [1, 2] | FOREACH (y IN [a, a] | SET y.v = 1, a:L DELETE y)) RETURN a",
        "MATCH (a) FOREACH (x IN [1, 2] | SET a.v = 1 FOREACH (y IN [1] | DELETE a) SET a.w = 1) RETURN a",
        "MATCH (a) FOREACH (x IN [1, 2] | REMOVE a.old, a:L FOREACH (y IN [1] | DELETE a)) RETURN a",
        "MATCH (a) FOREACH (x IN [1, 2] | SET a = {v: x} SET a += {w: 1} DETACH DELETE a) RETURN a",
    ] {
        let mut g = Graph::directed();
        g.add_node_with_attrs("a", [("old", i(1))]).unwrap();
        let r = x(&mut g, text);
        assert_eq!(
            (r.rows, r.counters.nodes_deleted),
            (vec![vec![null.clone()]], 1),
            "{text}"
        );
        assert_eq!(content(&mut g).0, "", "{text}");
    }
    // Two rows with the same node, and with lists and maps that hold it.
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let r = x(
        &mut g,
        "UNWIND [1, 2] AS i MATCH (a) WITH i, a, [a, i] AS l, {n: a} AS m \
         FOREACH (k IN [i] | SET a.v = k DELETE a) RETURN i, a, l, m",
    );
    let map = |v: Value| Value::Map([("n".into(), v)].into_iter().collect::<Attrs>().into());
    let row = |k| {
        vec![
            i(k),
            null.clone(),
            list(vec![null.clone(), i(k)]),
            map(null.clone()),
        ]
    };
    assert_eq!(r.rows, [row(1), row(2)]);
    assert_eq!(
        (r.counters.nodes_deleted, r.counters.properties_set),
        (1, 1)
    );
    // A relationship that is replaced: neither the variable nor an element still to come, a list
    // or a map means the new one.
    let replace = "DELETE r CREATE (a)-[:NEW]->(b)";
    for (text, returned) in [
        (
            format!("FOREACH (k IN [1] | {replace}) SET r.note = 'old' RETURN r"),
            null.clone(),
        ),
        (
            format!(
                "WITH a, b, r, [r] AS l FOREACH (k IN [1] | {replace} SET r.note = 'old') RETURN l"
            ),
            list(vec![null.clone()]),
        ),
        (
            format!(
                "FOREACH (x IN [[r, 1], [r, 2]] | FOREACH (y IN x[1..2] | SET (x[0]).k = y) \
                     FOREACH (y IN [1][x[1] - 1..] | {replace})) RETURN r"
            ),
            null.clone(),
        ),
    ] {
        for (directed, multigraph) in [(true, false), (false, false), (true, true)] {
            let mut g = if multigraph {
                Graph::new_multi(directed)
            } else {
                Graph::new(directed)
            };
            g.add_nodes(["a", "b"]).unwrap();
            // In an undirected graph the edge is matched against the order of its ends.
            if multigraph {
                g.add_parallel_edge("b", "a", Some("k"), 4, [("type", s("OLD"))])
                    .unwrap();
            } else {
                g.add_edge_with_attrs("b", "a", 4, [("type", s("OLD"))])
                    .unwrap();
            }
            let text = format!("MATCH (a)-[r]->(b) WHERE id(a) = 'b' {text}");
            // A multigraph's relationships have no properties to set.
            if multigraph && text.contains("SET (x[0]).k") {
                continue;
            }
            let r = x(&mut g, &text);
            assert_eq!(r.rows, [[returned.clone()]], "{text}");
            assert_eq!((r.counters.edges_created, r.counters.edges_deleted), (1, 1));
            let (nodes, edges) = content(&mut g);
            assert_eq!(nodes, "a b");
            assert!(
                edges.contains("NEW") && !edges.contains("note"),
                "{text}: {edges}"
            );
            assert!(
                !edges.contains("OLD") && !edges.contains("\"k\""),
                "{text}: {edges}"
            );
        }
    }
    // An element that is gone cannot be the end of a relationship, and a later error undoes
    // everything, pending edits aside.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 4).unwrap();
    let base = g.commit("base");
    g.add_node("pending").unwrap();
    for (text, why) in [
        (
            "MATCH (a)-[r]->(b) FOREACH (k IN [1, 2] | DETACH DELETE a CREATE (b)-[:T]->(:N) CREATE (a)-[:T]->(b))",
            "`a`, which is null",
        ),
        (
            "MATCH (a)-[r]->(b) FOREACH (k IN [1] | DELETE r CREATE (a)-[:NEW]->(b)) SET r.note = 'old' \
             WITH a MATCH (n) DELETE n",
            "DETACH",
        ),
        (
            "MATCH (n) FOREACH (k IN [1, 2] | SET n.v = k DETACH DELETE n) WITH n RETURN 1 / 0",
            "division by zero",
        ),
    ] {
        let e = execute(&mut g, text, &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains(why), "{text}: {e}");
    }
    let changes = diff(&base, &g.commit("")).unwrap();
    assert_eq!(changes.added_nodes, ["pending".into()]);
    assert_eq!(changes.len(), 1, "{changes:?}");
}

#[test]
fn failing_statements_leave_the_workspace_unchanged() {
    let mut g = Graph::directed();
    x(&mut g, "CREATE (a {v: 1})-[:T]->(b {v: 2})");
    let base = g.commit("base");
    let mut w = base.branch();
    x(&mut w, "CREATE ({uncommitted: 1})");
    let attrs = |w: &Graph| -> Vec<_> {
        ["0", "1", "2"]
            .iter()
            .map(|n| w.node_attrs(n).unwrap())
            .collect()
    };
    let before = (w.node_count(), w.edge_count(), attrs(&w));
    for text in [
        // Errors after earlier clauses changed the working copy.
        "CREATE (c {v: 3}) SET c.v = 4 WITH c MATCH (n) DELETE n",
        "MATCH (n) SET n.v = n.v + 1 WITH n RETURN n.v / 0",
        "UNWIND [1, 2] AS k MERGE (m:M {k: k}) ON CREATE SET m.x = 1 / (k - 2)",
        "MATCH (a)-[r]->(b) CREATE (a)-[:U]->(b)",
        "CREATE (n) SET n.x = n",
        "RETURN $missing",
    ] {
        assert!(execute(&mut w, text, &BTreeMap::new()).is_err(), "{text}");
        assert!(
            w.has_uncommitted_edits(),
            "{text}: the earlier edit is still pending"
        );
        assert_eq!(
            (w.node_count(), w.edge_count(), attrs(&w)),
            before,
            "{text}"
        );
    }
    let changes = diff(&base, &w.commit("after")).unwrap();
    assert_eq!(
        changes.added_nodes,
        ["2".into()] as [std::sync::Arc<str>; 1]
    );
    assert!(changes.removed_nodes.is_empty() && changes.added_edges.is_empty());
}

#[test]
fn statements_are_deterministic() {
    let base = cities();
    let text = "MATCH (a)-[r]->(b) WITH a, b, r ORDER BY r.km \
                MERGE (a)-[:NEAR {km: r.km / 10}]->(m:Mid {between: [a.name, b.name]}) \
                SET m.k = r.km, a.visited = coalesce(a.visited, 0) + 1 \
                WITH m UNWIND range(1, 2) AS k CREATE (m)-[:STEP {k: k}]->(:Leaf {k: k}) \
                RETURN id(m), k";
    let mut first = base.branch();
    let mut second = base.branch();
    let a = x(&mut first, text);
    let b = x(&mut second, text);
    assert_eq!(a, b);
    let (sa, sb) = (first.commit("a"), second.commit("b"));
    assert_eq!(sa.content_digest(), sb.content_digest());
    assert_eq!(diff(&base, &sa).unwrap(), diff(&base, &sb).unwrap());
    assert_eq!((a.counters.nodes_created, a.counters.edges_created), (9, 9));
}

#[test]
fn multigraph_set_checks_the_target_even_for_empty_maps() {
    let mut g = Graph::new_multi(true);
    x(&mut g, "CREATE ()-[:T]->()");
    for op in ["=", "+="] {
        for map in ["{}", "{x: 1}"] {
            x(&mut g, &format!("MATCH (n) SET n {op} {map}"));
            let text = format!("MATCH ()-[r]->() SET r {op} {map}");
            assert!(
                matches!(
                    execute(&mut g, &text, &BTreeMap::new()),
                    Err(Error::RequiresSimpleGraph)
                ),
                "{text}"
            );
        }
    }
}

#[test]
fn both_directions_in_a_statement_take_outgoing_first_and_loops_once() {
    let mut g = Graph::directed();
    let result = x(
        &mut g,
        "CREATE (a)-[:INCOMING]->(b), (b)-[:OUTGOING]->(a), (b)-[:LOOP]->(b) \
         WITH b MATCH (b)-[r]-() RETURN type(r)",
    );
    assert_eq!(result.rows, [[s("OUTGOING")], [s("INCOMING")], [s("LOOP")]]);
}

#[test]
fn undirected_graphs_and_multigraphs() {
    let mut g = Graph::undirected();
    x(&mut g, "CREATE (a {n: 1})-[:T]->(b {n: 2})");
    // One edge per pair, in either orientation.
    assert!(matches!(
        execute(
            &mut g,
            "MATCH (a {n: 2}), (b {n: 1}) CREATE (a)-[:U]->(b)",
            &BTreeMap::new()
        ),
        Err(Error::EdgeExists(..))
    ));
    let r = x(
        &mut g,
        "MATCH (a {n: 2})-[r]-(b) MERGE (b)-[s:T]->(a) RETURN r = s, r",
    );
    assert_eq!(
        r.rows,
        [vec![Value::Bool(true), list(vec![s("0"), s("1")])]]
    );
    // A multigraph adds keyed parallel edges; its relationships are projected edges.
    let mut m = Graph::new_multi(true);
    x(&mut m, "CREATE (a {n: 1})-[:T {w: 1}]->(b {n: 2})");
    let r = x(
        &mut m,
        "MATCH (a {n: 1}), (b {n: 2}) CREATE (a)-[:T {weight: 5}]->(b), (a)-[:U]->(b)",
    );
    assert_eq!(r.counters.edges_created, 2);
    let snap = m.commit("parallel");
    let keys: Vec<String> = snap
        .parallel_edges()
        .unwrap()
        .iter()
        .map(|p| format!("{}{}{}:{}", p.u, p.v, p.key, p.weight))
        .collect();
    assert_eq!(keys, ["010:1", "011:5", "012:1"]);
    let mut m = snap.branch();
    for text in [
        "MATCH ()-[r]->() SET r.x = 1",
        "MATCH ()-[r]->() REMOVE r.x",
        "MATCH (a), (b) MERGE (a)-[:T]->(b)",
    ] {
        assert!(
            matches!(
                execute(&mut m, text, &BTreeMap::new()),
                Err(Error::RequiresSimpleGraph)
            ),
            "{text}"
        );
    }
    let r = x(&mut m, "MATCH ()-[r]->() DELETE r");
    assert_eq!(r.counters.edges_deleted, 3);
    assert_eq!(m.commit("deleted").parallel_edges().unwrap().len(), 0);
}

#[test]
fn created_and_merged_patterns_can_have_a_name() {
    let mut g = Graph::directed();
    let path = "RETURN [n IN nodes(p) | n.k] AS ks, length(p) AS n, \
                [r IN relationships(p) | [startNode(r).k, type(r)]] AS rs";
    let row = |ks: &[i64], rs: &[(i64, &str)]| {
        let ks = ks.iter().map(|&k| i(k)).collect();
        let n = i(rs.len() as i64);
        let rs = rs.iter().map(|&(k, t)| list(vec![i(k), s(t)])).collect();
        vec![list(ks), n, list(rs)]
    };
    let r = x(
        &mut g,
        &format!("CREATE p = ({{k: 1}})-[:R]->({{k: 2}})<-[:S]-({{k: 3}}) {path}"),
    );
    assert_eq!(r.rows, [row(&[1, 2, 3], &[(1, "R"), (3, "S")])]);
    // One that is found, one that is created and one without a relationship.
    let r = x(
        &mut g,
        &format!("MATCH (a {{k: 1}}), (b {{k: 2}}) MERGE p = (a)-[:R]->(b) {path}"),
    );
    assert_eq!(r.rows, [row(&[1, 2], &[(1, "R")])]);
    assert_eq!(r.counters.edges_created, 0);
    let r = x(
        &mut g,
        &format!("MATCH (b {{k: 2}}), (c {{k: 3}}) MERGE p = (b)-[:T]->(c) {path}"),
    );
    assert_eq!(r.rows, [row(&[2, 3], &[(2, "T")])]);
    assert_eq!(r.counters.edges_created, 1);
    let r = x(&mut g, &format!("MERGE p = ({{k: 4}}) {path}"));
    assert_eq!(r.rows, [row(&[4], &[])]);
    for text in [
        "CREATE shortestPath((a)-[:R]->(b))",
        "MERGE p = shortestPath((a)-[:R]->(b))",
        "MATCH (p) CREATE p = (a)-[:R]->(b)",
        "MERGE (a {k: [(b)-->(c) | 1]})",
    ] {
        assert!(execute(&mut g, text, &BTreeMap::new()).is_err(), "{text}");
    }
}
