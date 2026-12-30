//! The query language against brute force on random graphs, three-valued logic, the graph
//! mapping, ordering and errors.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::query::{
    ColumnKind, ExplainOptions, StandingOptions, StandingQuery, column_kinds, explain, explain_with,
};
use chronograph_core::{
    BigInt, Error, Graph, QueryResult, Rational, Snapshot, Value, execute, query,
};
use common::{Rng, grows_linearly, small_stack};

#[test]
fn row_limits_bound_steps_not_the_sum_of_the_pipeline() {
    use chronograph_core::{QueryOptions, query_with};

    let mut graph = Graph::directed();
    graph.add_nodes(["a", "b", "c"]).unwrap();
    let snapshot = graph.commit("three");
    let limited = |text, n| {
        let options = QueryOptions { max_rows: Some(n) };
        query_with(&snapshot, text, &BTreeMap::new(), &options)
    };
    for (text, needed, clause) in [
        ("MATCH (n) RETURN n SKIP 1 LIMIT 1", 2, "MATCH"),
        ("MATCH (n) WITH n MATCH (m) RETURN count(*)", 9, "MATCH"),
        ("RETURN 1 AS x UNION RETURN 1 AS x", 2, "UNION"),
        ("MATCH (n) WHERE false RETURN count(*)", 1, "RETURN"),
        (
            "MATCH (n) WHERE false RETURN count(*) AS c ORDER BY c LIMIT 0",
            1,
            "ORDER BY",
        ),
        ("RETURN DISTINCT 1", 1, "DISTINCT"),
    ] {
        assert_eq!(limited(text, needed).unwrap(), run(&snapshot, text));
        assert!(
            matches!(limited(text, needed - 1), Err(Error::LimitExceeded(msg))
            if msg.contains("max_rows") && msg.contains(clause)),
            "{text}"
        );
    }
    assert!(limited("MATCH (n) RETURN n LIMIT 0", 0).is_ok());
}

fn run(s: &Snapshot, text: &str) -> QueryResult {
    query(s, text, &BTreeMap::new()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn with(s: &Snapshot, text: &str, params: &[(&str, Value)]) -> QueryResult {
    let params = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    query(s, text, &params).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn s(x: &str) -> Value {
    Value::from(x)
}

fn random_graph(seed: u64) -> Snapshot {
    let mut rng = Rng::new(seed);
    let mut g = Graph::new(seed.is_multiple_of(2));
    let n = 2 + rng.below(6) as usize;
    let ids: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
    g.add_nodes(&ids).unwrap();
    for _ in 0..rng.below(14) {
        let (u, v) = (rng.pick(&ids), rng.pick(&ids));
        let _ = g.add_edge(u, v, rng.below(5));
    }
    g.commit("random")
}

/// Every arc as (tail, head, weight): both orientations of an undirected edge (one for a loop).
fn arcs(s: &Snapshot) -> Vec<(String, String, u64)> {
    let mut out = Vec::new();
    for (u, v, w) in s.edges() {
        out.push((u.to_string(), v.to_string(), w));
        if !s.is_directed() && u != v {
            out.push((v.to_string(), u.to_string(), w));
        }
    }
    out.sort();
    out
}

/// The canonical identity of the edge an arc uses.
fn edge_key(s: &Snapshot, a: &str, b: &str) -> (String, String) {
    if s.is_directed() || a <= b {
        (a.into(), b.into())
    } else {
        (b.into(), a.into())
    }
}

#[test]
fn single_edge_patterns_and_parameters_match_brute_force() {
    for seed in 0..60 {
        let snap = random_graph(seed);
        for w in 0..4 {
            let got = with(
                &snap,
                "MATCH (a)-[e]->(b) WHERE weight(e) >= $w RETURN a, b, weight(e) AS w",
                &[("w", Value::Int(w))],
            );
            assert_eq!(got.columns, ["a", "b", "w"]);
            let expected: Vec<Vec<Value>> = arcs(&snap)
                .into_iter()
                .filter(|(_, _, x)| *x as i64 >= w)
                .map(|(a, b, x)| vec![s(&a), s(&b), Value::Int(x as i64)])
                .collect();
            assert_eq!(got.rows, expected, "seed {seed}");
        }
        // Backward patterns see the same arcs reversed.
        let back = run(&snap, "MATCH (b)<-[e]-(a) RETURN a, b ORDER BY a, b");
        let forward = run(&snap, "MATCH (a)-[e]->(b) RETURN a, b ORDER BY a, b");
        assert_eq!(back.rows, forward.rows);
    }
}

#[test]
fn cycles_respect_relationship_uniqueness() {
    for seed in 0..60 {
        let snap = random_graph(100 + seed);
        let got = run(&snap, "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*) AS n");
        let arcs = arcs(&snap);
        let mut expected = 0;
        for (a, b, _) in &arcs {
            for (b2, c, _) in &arcs {
                if b2 != b {
                    continue;
                }
                for (c2, a2, _) in &arcs {
                    if c2 != c || a2 != a {
                        continue;
                    }
                    let keys = [
                        edge_key(&snap, a, b),
                        edge_key(&snap, b, c),
                        edge_key(&snap, c, a),
                    ];
                    if keys[0] != keys[1] && keys[1] != keys[2] && keys[0] != keys[2] {
                        expected += 1;
                    }
                }
            }
        }
        assert_eq!(got.rows, [vec![Value::Int(expected)]], "seed {seed}");
    }
}

/// Every end node of a trail of `lo..=hi` arcs from `start` (no edge twice).
fn trail_ends(snap: &Snapshot, start: &str, lo: usize, hi: usize) -> BTreeSet<String> {
    fn walk(
        snap: &Snapshot,
        arcs: &[(String, String, u64)],
        at: &str,
        used: &mut Vec<(String, String)>,
        lo: usize,
        hi: usize,
        out: &mut BTreeSet<String>,
    ) {
        if used.len() >= lo {
            out.insert(at.to_string());
        }
        if used.len() == hi {
            return;
        }
        for (a, b, _) in arcs {
            let key = edge_key(snap, a, b);
            if a == at && !used.contains(&key) {
                used.push(key);
                walk(snap, arcs, b, used, lo, hi, out);
                used.pop();
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(snap, &arcs(snap), start, &mut Vec::new(), lo, hi, &mut out);
    out
}

#[test]
fn variable_length_patterns_enumerate_trails() {
    for seed in 0..60 {
        let snap = random_graph(200 + seed);
        for (lo, hi) in [(1, 3), (0, 2), (2, 2)] {
            let text = format!(
                "MATCH (s)-[*{lo}..{hi}]->(t) WHERE id(s) = 'n0' RETURN DISTINCT t ORDER BY t"
            );
            let got: BTreeSet<String> = run(&snap, &text)
                .rows
                .into_iter()
                .map(|r| r[0].as_str().unwrap().to_string())
                .collect();
            assert_eq!(got, trail_ends(&snap, "n0", lo, hi), "seed {seed} {text}");
        }
        // Path variables hold the edges in order.
        for row in run(&snap, "MATCH (s)-[p*2]->(t) RETURN s, p, t").rows {
            let Value::List(edges) = &row[1] else {
                panic!("a path is a list")
            };
            assert_eq!(edges.len(), 2);
        }
    }
}

/// Every trail of `lo..=hi` arcs from `start` avoiding the edges in `used`, as its end node and
/// edge keys.
fn trails(
    snap: &Snapshot,
    start: &str,
    lo: usize,
    hi: usize,
    used: &[(String, String)],
) -> Vec<(String, Vec<(String, String)>)> {
    fn walk(
        snap: &Snapshot,
        arcs: &[(String, String, u64)],
        at: &str,
        (lo, hi): (usize, usize),
        used: &mut Vec<(String, String)>,
        fixed: usize,
        out: &mut Vec<(String, Vec<(String, String)>)>,
    ) {
        let len = used.len() - fixed;
        if len >= lo {
            out.push((at.to_string(), used[fixed..].to_vec()));
        }
        if len == hi {
            return;
        }
        for (a, b, _) in arcs {
            let key = edge_key(snap, a, b);
            if a == at && !used.contains(&key) {
                used.push(key);
                walk(snap, arcs, b, (lo, hi), used, fixed, out);
                used.pop();
            }
        }
    }
    let mut out = Vec::new();
    let mut used = used.to_vec();
    let fixed = used.len();
    walk(
        snap,
        &arcs(snap),
        start,
        (lo, hi),
        &mut used,
        fixed,
        &mut out,
    );
    out
}

#[test]
fn consecutive_variable_length_steps_share_no_edge() {
    for seed in 0..60 {
        let snap = random_graph(600 + seed);
        let got = run(
            &snap,
            "MATCH (s)-[*1..2]->(m)-[*0..2]->(t) WHERE id(s) = 'n0' RETURN count(*)",
        );
        let mut expected = 0;
        for (m, first) in trails(&snap, "n0", 1, 2, &[]) {
            expected += trails(&snap, &m, 0, 2, &first).len();
        }
        assert_eq!(got.rows, [vec![Value::Int(expected as i64)]], "seed {seed}");
        // A cycle back to the start may not reuse an edge either.
        let back = run(
            &snap,
            "MATCH (s)-[*1..3]->(s) WHERE id(s) = 'n0' RETURN count(*)",
        );
        let cycles = trails(&snap, "n0", 1, 3, &[])
            .into_iter()
            .filter(|(end, _)| end == "n0")
            .count();
        assert_eq!(back.rows, [vec![Value::Int(cycles as i64)]], "seed {seed}");
    }
}

#[test]
fn aggregation_groups_like_brute_force() {
    for seed in 0..60 {
        let snap = random_graph(300 + seed);
        let got = run(
            &snap,
            "MATCH (a)-[e]->(b) RETURN a, count(*) AS n, sum(weight(e)) AS total, \
             collect(b) AS heads, min(weight(e)) AS low ORDER BY a",
        );
        let mut expected: BTreeMap<String, (i64, i64, Vec<Value>, i64)> = BTreeMap::new();
        for (a, b, w) in arcs(&snap) {
            let e = expected.entry(a).or_insert((0, 0, Vec::new(), i64::MAX));
            e.0 += 1;
            e.1 += w as i64;
            e.2.push(s(&b));
            e.3 = e.3.min(w as i64);
        }
        let expected: Vec<Vec<Value>> = expected
            .into_iter()
            .map(|(a, (n, total, heads, low))| {
                vec![
                    s(&a),
                    Value::Int(n),
                    Value::Int(total),
                    Value::from(heads),
                    Value::Int(low),
                ]
            })
            .collect();
        assert_eq!(got.rows, expected, "seed {seed}");
        // Global aggregates over no rows still return one row.
        let none = run(
            &snap,
            "MATCH (a) WHERE id(a) = 'missing' RETURN count(*), sum(1), avg(1), collect(a)",
        );
        assert_eq!(
            none.rows,
            [vec![
                Value::Int(0),
                Value::Int(0),
                Value::Null,
                Value::from(Vec::<Value>::new())
            ]]
        );
    }
}

#[test]
fn clauses_join_on_shared_variables() {
    for seed in 0..40 {
        let snap = random_graph(400 + seed);
        let got = run(
            &snap,
            "MATCH (a)-->(b) MATCH (b)-->(c) WHERE a <> c RETURN count(*)",
        );
        let arcs = arcs(&snap);
        let mut expected = 0;
        for (a, b, _) in &arcs {
            for (b2, c, _) in &arcs {
                if b2 == b && a != c {
                    expected += 1;
                }
            }
        }
        assert_eq!(got.rows, [vec![Value::Int(expected)]], "seed {seed}");
    }
}

#[test]
fn unsorted_pages_are_slices_of_the_whole_result() {
    let queries = [
        "MATCH (a)-[e]->(b) RETURN a, b, weight(e)",
        "MATCH (a)-[*1..3]-(b) RETURN a, b",
        "MATCH (a)-[p*0..2]->(b) RETURN p",
        "MATCH (a)-->(b)-->(c)-->(a) RETURN a, b, c",
        "MATCH (a), (b) WHERE a <> b RETURN a, b",
        "MATCH (a)-->(b) MATCH (b)-[r]-(c) WHERE a <> c RETURN a, r, c",
        "MATCH (a) WHERE id(a) <> 'n1' MATCH (a)-[*0..1]->(b) RETURN *",
        "RETURN 1 AS one",
    ];
    for seed in 0..30 {
        let snap = random_graph(700 + seed);
        for text in queries {
            let whole = run(&snap, text).rows;
            let len = whole.len();
            let counts = [0, 1, 2, len / 2, len.saturating_sub(1), len, len + 1];
            for skip in counts {
                let rest = &whole[skip.min(len)..];
                let skipped = format!("{text} SKIP {skip}");
                assert_eq!(run(&snap, &skipped).rows, rest, "{skipped}, seed {seed}");
                for limit in counts {
                    let paged = format!("{text} SKIP {skip} LIMIT {limit}");
                    let page = &rest[..limit.min(rest.len())];
                    assert_eq!(run(&snap, &paged).rows, page, "{paged}, seed {seed}");
                }
            }
        }
    }
}

#[test]
fn unsorted_pages_evaluate_only_their_rows() {
    let mut g = Graph::directed();
    for (id, d) in [("a", 1), ("b", 0), ("c", 1)] {
        g.add_node_with_attrs(id, [("d", Value::Int(d))]).unwrap();
    }
    let snap = g.commit("");
    let one = [vec![Value::Int(1)]];
    // `b` divides by zero, but only the rows of the page reach RETURN, and the search stops
    // once the page is complete.
    assert_eq!(run(&snap, "MATCH (n) RETURN 1 / n.d LIMIT 1").rows, one);
    assert_eq!(run(&snap, "MATCH (n) RETURN 1 / n.d SKIP 2").rows, one);
    assert!(
        run(&snap, "MATCH (n) RETURN 1 / n.d LIMIT 0")
            .rows
            .is_empty()
    );
    assert!(run(&snap, "RETURN 1 / 0 LIMIT 0").rows.is_empty());
    assert_eq!(
        run(&snap, "MATCH (n) WHERE 1 / n.d > 0 RETURN n LIMIT 1").rows,
        [vec![s("a")]]
    );
    let fails = |text: &str| {
        matches!(
            query(&snap, text, &BTreeMap::new()),
            Err(Error::InvalidArgument(_))
        )
    };
    for text in [
        // The page reaches `b`.
        "MATCH (n) RETURN 1 / n.d",
        "MATCH (n) RETURN 1 / n.d SKIP 1 LIMIT 1",
        // WHERE decides which rows the page skips.
        "MATCH (n) WHERE 1 / n.d > 0 RETURN n SKIP 2",
        // Sorting, removing duplicates and aggregating evaluate every row first.
        "MATCH (n) RETURN 1 / n.d AS x ORDER BY n LIMIT 1",
        "MATCH (n) RETURN DISTINCT 1 / n.d AS x LIMIT 1",
        "MATCH (n) RETURN sum(1 / n.d) LIMIT 1",
    ] {
        assert!(fails(text), "{text}");
    }
    // Page counts are checked before matching, even when nothing matches.
    let empty = Graph::directed().commit("");
    for text in [
        "MATCH (n) RETURN n LIMIT -1",
        "MATCH (n) RETURN n SKIP 'x'",
        "MATCH (n) RETURN n LIMIT n",
    ] {
        assert!(
            matches!(
                query(&empty, text, &BTreeMap::new()),
                Err(Error::InvalidArgument(_))
            ),
            "{text}"
        );
    }
}

#[test]
fn expressions_follow_cypher() {
    let snap = Graph::directed().commit("");
    let r = run(
        &snap,
        "RETURN null = null AS a, 1 = 1.0 AS b, null AND false AS c, null OR true AS d, \
         NOT null AS e, 1 IN [null, 1] AS f, 2 IN [null, 1] AS g, 2 IN [] AS h, \
         [1, null] = [1, null] AS i, 'abc' STARTS WITH 'ab' AS j, 1 < 2 < 3 AS k, \
         7 / 2 AS l, -7 % 3 AS m, 7.0 / 2 AS n, 'a' + 1 AS o, [1] + [2, 3] AS p, \
         size('héllo') AS q, coalesce(null, 'x') AS r, range(1, 7, 3) AS s, \
         toInteger('42') AS t, null IS NULL AS u, 1 IS NOT NULL AS v, \
         {k: [1, 2]}.k[-1] AS w, toString(2.5) AS x, true XOR true AS y",
    );
    let expected = [
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Bool(true),
        Value::Null,
        Value::Bool(true),
        Value::Null,
        Value::Bool(false),
        Value::Null,
        Value::Bool(true),
        Value::Bool(true),
        Value::Int(3),
        Value::Int(-1),
        Value::Float(3.5),
        s("a1"),
        Value::from(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        Value::Int(5),
        s("x"),
        Value::from(vec![Value::Int(1), Value::Int(4), Value::Int(7)]),
        Value::Int(42),
        Value::Bool(true),
        Value::Bool(true),
        Value::Int(2),
        s("2.5"),
        Value::Bool(false),
    ];
    assert_eq!(r.rows, [expected.to_vec()]);
    assert_eq!(r.columns.len(), 25);
}

#[test]
fn integers_and_floats_compare_exactly_at_the_64_bit_limits() {
    let snap = Graph::directed().commit("");
    // 2^63 - 1 against 2^63 and the floats next to both limits, in both operand orders
    // (9223372036854774784.0 is the float below 2^63, -9223372036854777856.0 the one below
    // -2^63).
    let r = run(
        &snap,
        "RETURN 9223372036854775807 = 9223372036854775808.0, \
         9223372036854775807 < 9223372036854775808.0, \
         9223372036854775808.0 = 9223372036854775807, \
         9223372036854775808.0 > 9223372036854775807, \
         9223372036854774784.0 < 9223372036854775807, \
         9223372036854775807 > 9223372036854774784.0, \
         -9223372036854775808 = -9223372036854775808.0, \
         -9223372036854775808.0 = -9223372036854775808, \
         -9223372036854777856.0 < -9223372036854775808, \
         -9223372036854775808 > -9223372036854777856.0, \
         -9223372036854775808 = -9223372036854777856.0",
    );
    let t = Value::Bool(true);
    let f = Value::Bool(false);
    assert_eq!(
        r.rows,
        [vec![
            f.clone(),
            t.clone(),
            f.clone(),
            t.clone(),
            t.clone(),
            t.clone(),
            t.clone(),
            t.clone(),
            t.clone(),
            t,
            f
        ]]
    );
    let r = run(
        &snap,
        "RETURN toInteger(9.2e18), toInteger(-9223372036854775808.0), \
         toInteger(9223372036854774784.0), toInteger(9223372036854775808.0), \
         toInteger(-9223372036854777856.0), toInteger('-9223372036854775808.0'), \
         toInteger('9223372036854775808.0'), toInteger(' 9.2e18 ')",
    );
    assert_eq!(
        r.rows,
        [vec![
            Value::Int(9_200_000_000_000_000_000),
            Value::Int(i64::MIN),
            Value::Int(9_223_372_036_854_774_784),
            Value::Null,
            Value::Null,
            Value::Int(i64::MIN),
            Value::Null,
            Value::Int(9_200_000_000_000_000_000),
        ]]
    );
    // Grouping, DISTINCT, ORDER BY, min and max agree on the same exact order.
    let mut g = Graph::directed();
    let two63 = 9_223_372_036_854_775_808.0;
    let values = [
        ("a", Value::Int(i64::MAX)),
        ("b", Value::Float(two63)),
        ("c", Value::Float(two63 + 2048.0)),
        ("d", Value::Int(i64::MIN)),
        ("e", Value::Float(-two63)),
        ("f", Value::Float(-two63 - 2048.0)),
    ];
    for (id, x) in &values {
        g.add_node_with_attrs(id, [("x", x.clone())]).unwrap();
    }
    let snap = g.commit("limits");
    assert_eq!(
        run(&snap, "MATCH (n) RETURN count(DISTINCT n.x)").rows,
        [vec![Value::Int(5)]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n.x AS x, count(*) AS c ORDER BY x").rows,
        [
            vec![Value::Float(-two63 - 2048.0), Value::Int(1)],
            vec![Value::Int(i64::MIN), Value::Int(2)],
            vec![Value::Int(i64::MAX), Value::Int(1)],
            vec![Value::Float(two63), Value::Int(1)],
            vec![Value::Float(two63 + 2048.0), Value::Int(1)],
        ]
    );
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n ORDER BY n.x DESC, n").rows,
        [
            vec![s("c")],
            vec![s("b")],
            vec![s("a")],
            vec![s("d")],
            vec![s("e")],
            vec![s("f")],
        ]
    );
    assert_eq!(
        run(
            &snap,
            "MATCH (n) WHERE id(n) < 'd' RETURN min(n.x), max(n.x)"
        )
        .rows,
        [vec![Value::Int(i64::MAX), Value::Float(two63 + 2048.0)]]
    );
}

#[test]
fn ranges_follow_the_direction_of_the_step() {
    let snap = Graph::directed().commit("");
    let ints = |xs: &[i64]| Value::from(xs.iter().map(|&x| Value::Int(x)).collect::<Vec<_>>());
    let cases: [(&str, &[i64]); 16] = [
        // The end lies behind the start: empty, whether the gap is below, equal to or above
        // the step's magnitude.
        ("range(1, 2, -2)", &[]),
        ("range(2, 1, 2)", &[]),
        ("range(2, 1)", &[]),
        ("range(1, 2, -1)", &[]),
        ("range(1, 3, -2)", &[]),
        ("range(5, 1, 2)", &[]),
        ("range(-1, -9223372036854775808)", &[]),
        // Equal endpoints: a singleton in both directions.
        ("range(1, 1)", &[1]),
        ("range(1, 1, -3)", &[1]),
        // Ordinary inclusive ranges.
        ("range(1, 2, 5)", &[1]),
        ("range(1, 4, 2)", &[1, 3]),
        ("range(1, 5, 2)", &[1, 3, 5]),
        ("range(5, 1, -2)", &[5, 3, 1]),
        ("range(2, 1, -5)", &[2]),
        ("range(-2, 2)", &[-2, -1, 0, 1, 2]),
        (
            "range(-9223372036854775808, 9223372036854775807, 9223372036854775807)",
            &[i64::MIN, -1, i64::MAX - 1],
        ),
    ];
    for (call, expected) in cases {
        let r = run(&snap, &format!("RETURN {call}, size({call}), 1 IN {call}"));
        assert_eq!(
            r.rows,
            [vec![
                ints(expected),
                Value::Int(expected.len() as i64),
                Value::Bool(expected.contains(&1)),
            ]],
            "{call}"
        );
    }
}

#[test]
fn predicates_bind_tighter_than_comparisons() {
    // Each pair is an expression and its explicitly parenthesized reading; all are true.
    let pairs = [
        ("1 IN [] IS NOT NULL", "(1 IN []) IS NOT NULL"),
        ("1 IN [null] IS NULL", "(1 IN [null]) IS NULL"),
        ("false = 1 IN [2]", "false = (1 IN [2])"),
        (
            "'ab' STARTS WITH 'a' = true",
            "('ab' STARTS WITH 'a') = true",
        ),
        ("true = 'ab' ENDS WITH 'b'", "true = ('ab' ENDS WITH 'b')"),
        (
            "'abc' CONTAINS 'x' IS NOT NULL",
            "('abc' CONTAINS 'x') IS NOT NULL",
        ),
        ("NOT (1 = null IS NULL)", "NOT (1 = (null IS NULL))"),
        ("1 IN [1] IN [true]", "(1 IN [1]) IN [true]"),
        ("1 IN [1, 2] = 2 IN [1, 2]", "(1 IN [1, 2]) = (2 IN [1, 2])"),
    ];
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let snap = g.commit("");
    for (bare, explicit) in pairs {
        for text in [bare, explicit] {
            assert_eq!(
                run(&snap, &format!("RETURN {text}")).rows,
                [vec![Value::Bool(true)]],
                "{text}"
            );
            assert_eq!(
                run(&snap, &format!("MATCH (n) WHERE {text} RETURN count(*)")).rows,
                [vec![Value::Int(2)]],
                "WHERE {text}"
            );
        }
    }
    // Comparison chains are unchanged.
    for (x, inside) in [(0, false), (1, false), (3, true), (5, false)] {
        assert_eq!(
            with(&snap, "RETURN 1 < $x < 5", &[("x", Value::Int(x))]).rows,
            [vec![Value::Bool(inside)]],
            "{x}"
        );
    }
}

#[test]
fn undirected_patterns_on_directed_graphs_list_neighbors_in_id_order() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "m", "z"]).unwrap();
    g.add_edge("m", "z", 1).unwrap();
    g.add_edge("a", "m", 1).unwrap();
    let snap = g.commit("");
    for text in [
        "MATCH (x)--(y) WHERE id(x) = 'm' RETURN y LIMIT 1",
        "MATCH (x)-[*1]-(y) WHERE id(x) = 'm' RETURN y LIMIT 1",
    ] {
        assert_eq!(run(&snap, text).rows, [vec![s("a")]], "{text}");
    }
    assert_eq!(
        run(&snap, "MATCH (x)--(y) WHERE id(x) = 'm' RETURN collect(y)").rows,
        [vec![Value::from(vec![s("a"), s("z")])]]
    );
    // Antiparallel arcs are two relationships (the outgoing one first); a self-loop is one.
    let mut g = snap.branch();
    g.add_edge("m", "a", 1).unwrap();
    g.add_edge("m", "m", 1).unwrap();
    let snap = g.commit("");
    let edge = |u: &str, v: &str| Value::from(vec![s(u), s(v)]);
    assert_eq!(
        run(&snap, "MATCH (x)-[r]-(y) WHERE id(x) = 'm' RETURN y, r").rows,
        [
            vec![s("a"), edge("m", "a")],
            vec![s("a"), edge("a", "m")],
            vec![s("m"), edge("m", "m")],
            vec![s("z"), edge("m", "z")],
        ]
    );
    assert_eq!(
        run(
            &snap,
            "MATCH (x)-[p*1]-(y) WHERE id(x) = 'm' RETURN y SKIP 2"
        )
        .rows,
        [vec![s("m")], vec![s("z")]]
    );
    // On random graphs, (a)-[e]-(b) lists every arc from both ends (a self-loop once), with
    // the rows in ID order of a and then b.
    for seed in 0..40 {
        let snap = random_graph(500 + seed * 2);
        assert!(snap.is_directed());
        let got: Vec<(String, String)> = run(&snap, "MATCH (a)-[e]-(b) RETURN a, b")
            .rows
            .into_iter()
            .map(|r| (r[0].as_str().unwrap().into(), r[1].as_str().unwrap().into()))
            .collect();
        assert!(got.windows(2).all(|w| w[0] <= w[1]), "seed {seed}: {got:?}");
        let mut expected: Vec<(String, String)> = Vec::new();
        for (u, v, _) in arcs(&snap) {
            if u != v {
                expected.push((v.clone(), u.clone()));
            }
            expected.push((u, v));
        }
        expected.sort();
        assert_eq!(got, expected, "seed {seed}");
    }
}

#[test]
fn column_names_are_unique() {
    let empty = Graph::directed().commit("");
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("x", Value::Int(1))]).unwrap();
    let full = g.commit("");
    // Explicit duplicates and collisions with implicit names, with and without matching rows.
    for (text, name) in [
        ("RETURN 1 AS c, 2 AS c", "c"),
        ("RETURN 1, 1", "1"),
        ("RETURN 2 AS `1`, 1", "1"),
        ("MATCH (n) RETURN n, n.x AS n", "n"),
        ("MATCH (n) RETURN n.x, n.x", "n.x"),
        ("MATCH (n) WHERE false RETURN count(*) AS n, n", "n"),
        ("MATCH (n) RETURN DISTINCT n AS m, n AS m ORDER BY m", "m"),
    ] {
        for snap in [&empty, &full] {
            match query(snap, text, &BTreeMap::new()) {
                Err(Error::InvalidArgument(m)) => assert!(m.contains(&format!("`{name}`")), "{m}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }
    let r = run(&full, "MATCH (n) RETURN n, n.x AS x, n.x");
    assert_eq!(r.columns, ["n", "x", "n.x"]);
}

#[test]
fn grouped_and_distinct_results_read_only_what_they_determine() {
    let mut graphs = Vec::new();
    for xs in [[3, 2, 1], [1, 2, 3]] {
        let mut g = Graph::directed();
        for (n, x) in ["a", "b", "c"].into_iter().zip(xs) {
            g.add_node_with_attrs(n, [("x", Value::Int(x))]).unwrap();
        }
        graphs.push(g.commit(""));
    }
    graphs.push(Graph::directed().commit("no rows"));
    // Values that differ between the rows of a group (or of equal DISTINCT rows), whatever the
    // number of rows.
    let rejected = [
        "MATCH (n) RETURN n.x + count(*)",
        "MATCH (n) RETURN [n.x, count(*)]",
        "MATCH (n) RETURN n.x % 2 AS p, n.x + count(*)",
        "MATCH (n) RETURN DISTINCT n.x % 2 AS p ORDER BY n.x",
        "MATCH (n) RETURN n.x % 2 AS p, count(*) ORDER BY n.x",
        "MATCH (n) RETURN count(*) ORDER BY n",
        "MATCH (n) RETURN n ORDER BY count(*)",
        "MATCH (n) RETURN DISTINCT n.x AS x ORDER BY count(*)",
    ];
    for snap in &graphs {
        for text in rejected {
            assert!(
                matches!(
                    query(snap, text, &BTreeMap::new()),
                    Err(Error::InvalidArgument(_))
                ),
                "{text} on {:?}",
                snap.message()
            );
        }
    }
    let snap = &graphs[0];
    let ints = |rows: &[&[i64]]| -> Vec<Vec<Value>> {
        rows.iter()
            .map(|r| r.iter().map(|&x| Value::Int(x)).collect())
            .collect()
    };
    // Grouping keys may appear next to aggregates (also inside other expressions), and sorting
    // may use the columns, expressions equal to RETURN items and aggregates of the groups.
    assert_eq!(
        run(snap, "MATCH (n) RETURN n.x, n.x + count(*)").rows,
        ints(&[&[3, 4], &[2, 3], &[1, 2]])
    );
    assert_eq!(
        run(snap, "MATCH (n) RETURN n, n.x + count(*) AS y ORDER BY y").rows,
        [
            vec![s("c"), Value::Int(2)],
            vec![s("b"), Value::Int(3)],
            vec![s("a"), Value::Int(4)],
        ]
    );
    assert_eq!(
        run(snap, "MATCH (n) RETURN DISTINCT n.x % 2 AS p ORDER BY p").rows,
        ints(&[&[0], &[1]])
    );
    assert_eq!(
        run(
            snap,
            "MATCH (n) RETURN DISTINCT n.x % 2 ORDER BY n.x % 2 DESC"
        )
        .rows,
        ints(&[&[1], &[0]])
    );
    assert_eq!(
        run(snap, "MATCH (n) RETURN DISTINCT n ORDER BY n.x").rows,
        [vec![s("c")], vec![s("b")], vec![s("a")]]
    );
    assert_eq!(
        run(
            snap,
            "MATCH (n) RETURN n.x % 2 AS p, count(*) AS c ORDER BY c DESC, p"
        )
        .rows,
        ints(&[&[1, 2], &[0, 1]])
    );
    assert_eq!(
        run(
            snap,
            "MATCH (n) RETURN n.x % 2 AS p, count(*) ORDER BY sum(n.x), count(*)"
        )
        .rows,
        ints(&[&[0, 1], &[1, 2]])
    );
    assert_eq!(
        run(snap, "MATCH (n) RETURN count(*) ORDER BY count(*)").rows,
        ints(&[&[3]])
    );
    // Without aggregation or DISTINCT, sorting may read any variable of the row.
    assert_eq!(
        run(snap, "MATCH (n) RETURN n.x % 2 AS p ORDER BY n.x").rows,
        ints(&[&[1], &[0], &[1]])
    );
}

#[test]
fn list_inequalities_are_null_when_an_element_is_undecided() {
    let snap = Graph::directed().commit("");
    let t = Value::Bool(true);
    let f = Value::Bool(false);
    let cases = [
        ("[1, 2] >= [1, null]", Value::Null),
        ("[1, 2] >= [3, null]", f.clone()),
        ("[1, null] >= [1]", t.clone()),
        ("[1, null] > [1, 2]", Value::Null),
        ("[1, null] < [1, 2]", Value::Null),
        ("[1, null] <= [1, null]", Value::Null),
        ("[null] < []", f.clone()),
        ("[] < [null]", t.clone()),
        ("[1, 'a'] < [1, 2]", Value::Null),
        ("[1, 'a'] < [2, 'b']", t.clone()),
        ("[[1, null]] < [[1, 2]]", Value::Null),
        ("[[1, null], 1] < [[2, null], 0]", t.clone()),
        ("[[1], 2] < [[1], 3]", t.clone()),
        ("[[1, 2]] > [[1]]", t.clone()),
        ("NOT ([1, null] > [1, 2])", Value::Null),
    ];
    for (text, expected) in cases {
        assert_eq!(
            run(&snap, &format!("RETURN {text}")).rows,
            [vec![expected]],
            "{text}"
        );
    }
    // Sorting and grouping keep their total order, in which null sorts last.
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("x", Value::from(vec![Value::Int(1), Value::Null]))])
        .unwrap();
    g.add_node_with_attrs(
        "b",
        [("x", Value::from(vec![Value::Int(1), Value::Int(2)]))],
    )
    .unwrap();
    let snap = g.commit("");
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n ORDER BY n.x").rows,
        [vec![s("b")], vec![s("a")]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) RETURN max(n.x)").rows,
        [vec![Value::from(vec![Value::Int(1), Value::Null])]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n ORDER BY n.x DESC LIMIT 1").rows,
        [vec![s("a")]]
    );
    for (text, expected) in [
        ("n.x > [1, 2]", vec![]),
        ("n.x < [1, 3]", vec![vec![s("b")]]),
        ("NOT (n.x >= [1, 3])", vec![vec![s("b")]]),
    ] {
        assert_eq!(
            run(&snap, &format!("MATCH (n) WHERE {text} RETURN n")).rows,
            expected,
            "{text}"
        );
    }
}

#[test]
fn inequalities_with_nan_are_false() {
    let snap = Graph::directed().commit("");
    let nan = Value::Float(f64::NAN);
    let row = |text: &str, v: &Value| with(&snap, text, &[("v", v.clone())]).rows;
    let all = |b: Option<bool>| vec![vec![b.map_or(Value::Null, Value::Bool); 4]];
    let four = |lhs: &str, rhs: &str| {
        format!("RETURN {lhs} > {rhs}, {lhs} >= {rhs}, {lhs} < {rhs}, {lhs} <= {rhs}")
    };
    // openCypher TCK Comparison2, example 5, on both sides.
    for (lhs, rhs, expected) in [
        ("0.0 / 0.0", "1", Some(false)),
        ("0.0 / 0.0", "1.0", Some(false)),
        ("1", "0.0 / 0.0", Some(false)),
        ("0.0 / 0.0", "0.0 / 0.0", Some(false)),
        ("$v", "-1", Some(false)),
        ("0.0 / 0.0", "'a'", None),
        ("0.0 / 0.0", "null", None),
        ("[0.0 / 0.0]", "[1]", Some(false)),
    ] {
        assert_eq!(row(&four(lhs, rhs), &nan), all(expected), "{lhs} vs {rhs}");
    }
    assert_eq!(
        row(
            "RETURN $v > 1, $v >= 1, $v < 1, $v <= 1, NOT ($v > 1)",
            &nan
        ),
        [vec![
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true)
        ]]
    );
    assert_eq!(
        row("RETURN [1, $v] < [2, 0], $v = $v, $v <> 1", &nan),
        [vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true)
        ]]
    );
    // Sorting keeps NaN after every other number.
    let mut g = Graph::directed();
    for (id, x) in [("a", f64::NAN), ("b", 2.0), ("c", f64::INFINITY)] {
        g.add_node_with_attrs(id, [("x", Value::Float(x))]).unwrap();
    }
    let snap = g.commit("");
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n ORDER BY n.x").rows,
        [vec![s("b")], vec![s("c")], vec![s("a")]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) WHERE NOT (n.x < 3) RETURN n").rows,
        [vec![s("a")], vec![s("c")]]
    );
}

/// `toInteger` truncates the decimal number that a string writes, against arithmetic on `BigInt`;
/// what counts as a number is what does for a float.
#[test]
fn decimal_strings_convert_to_integers_exactly() {
    let snap = Graph::directed().commit("");
    let convert = |texts: &[String]| -> Vec<Value> {
        let xs = Value::from(texts.iter().map(|t| s(t)).collect::<Vec<_>>());
        let r = with(&snap, "UNWIND $xs AS x RETURN toInteger(x)", &[("xs", xs)]);
        r.rows.into_iter().map(|row| row[0].clone()).collect()
    };
    let int = |i: Option<i64>| i.map_or(Value::Null, Value::Int);
    let table = [
        ("-9223372036854775809", None),
        ("9223372036854775807.0", Some(i64::MAX)),
        ("9007199254740993.0", Some(9_007_199_254_740_993)),
        ("1.99999999999999999", Some(1)),
        ("-0.99999999999999999999", Some(0)),
        ("9223372036854775807", Some(i64::MAX)),
        ("9223372036854775807.9999", Some(i64::MAX)),
        ("9223372036854775808", None),
        ("+9223372036854775807", Some(i64::MAX)),
        ("-9223372036854775808", Some(i64::MIN)),
        ("-9223372036854775808.9", Some(i64::MIN)),
        ("-9223372036854775809.0", None),
        ("9.223372036854775807e18", Some(i64::MAX)),
        ("0.00009223372036854775807E+23", Some(i64::MAX)),
        ("-922337203685477580800000e-5", Some(i64::MIN)),
        ("9.223372036854775808e18", None),
        (" 42 ", Some(42)),
        ("1e3", Some(1000)),
        (".5e1", Some(5)),
        ("5.", Some(5)),
        ("-0", Some(0)),
        ("0e99999999999999999999", Some(0)),
        ("1e99999999999999999999", None),
        ("1e-99999999999999999999", Some(0)),
        ("inf", None),
        ("-infinity", None),
        ("NaN", None),
        ("", None),
        (".", None),
        ("1e", None),
        ("e5", None),
        ("1.2.3", None),
        ("0x10", None),
        ("1_000", None),
        ("١", None),
    ];
    let texts: Vec<String> = table.iter().map(|(t, _)| t.to_string()).collect();
    for ((text, want), got) in table.iter().zip(convert(&texts)) {
        assert_eq!(got, int(*want), "{text:?}");
    }
    let mut rng = Rng::new(331);
    let digits = |rng: &mut Rng, n: u64| -> String {
        (0..rng.below(n + 1))
            .map(|_| char::from(b'0' + rng.below(10) as u8))
            .collect()
    };
    let ten = |k: usize| format!("1{}", "0".repeat(k)).parse::<BigInt>().unwrap();
    let (mut texts, mut expected) = (Vec::new(), Vec::new());
    for _ in 0..4_000 {
        // Random digits, or those of a number near a limit, with the point and the exponent
        // moved against each other.
        let (sign, mut all) = if rng.below(2) == 0 {
            (*rng.pick(&["", "-", "+"]), digits(&mut rng, 24))
        } else {
            let near = i128::from(i64::MAX) + 3 - i128::from(rng.below(6));
            (
                *rng.pick(&["", "-"]),
                format!("{near}{}", digits(&mut rng, 4)),
            )
        };
        if all.is_empty() {
            all.push('7');
        }
        let point = rng.below(all.len() as u64 + 1) as usize;
        let near = 19 - point as i64;
        let exponent = match rng.below(3) {
            0 => 0,
            1 => near + rng.below(3) as i64 - 1,
            _ => rng.below(60) as i64 - 30,
        };
        let mut text = format!("{sign}{}", &all[..point]);
        if point < all.len() || rng.below(2) == 0 {
            text += &format!(".{}", &all[point..]);
        }
        if exponent != 0 {
            text += &format!("{}{exponent}", rng.pick(&["e", "E"]));
        }
        let value: BigInt = all.parse().unwrap();
        let shift = exponent - (all.len() - point) as i64;
        let value = if shift >= 0 {
            &value * &ten(shift as usize)
        } else {
            value
                .div_rem(&ten(shift.unsigned_abs() as usize))
                .unwrap()
                .0
        };
        expected.push(int(if sign == "-" { -value } else { value }.to_i64()));
        texts.push(text);
    }
    // Short texts of any characters, which a float converts exactly.
    for _ in 0..4_000 {
        let text: String = (0..rng.below(8))
            .map(|_| *rng.pick(&['0', '1', '5', '9', '+', '-', '.', 'e', 'E', ' ']))
            .collect();
        let float = text.trim().parse::<f64>().ok();
        expected.push(int(float.filter(|x| x.abs() < 9.2e18).map(|x| x as i64)));
        texts.push(text);
    }
    assert!(expected.iter().filter(|v| !v.is_null()).count() > 3_000);
    for ((text, want), got) in texts.iter().zip(&expected).zip(convert(&texts)) {
        assert_eq!(got, *want, "{text:?}");
    }
}

#[test]
fn averages_are_exact_for_integers_and_do_not_overflow() {
    let avg = |xs: &[Value]| -> Value {
        let mut g = Graph::directed();
        for (i, x) in xs.iter().enumerate() {
            g.add_node_with_attrs(&format!("n{i}"), [("x", x.clone())])
                .unwrap();
        }
        let r = run(&g.commit(""), "MATCH (n) RETURN avg(n.x)");
        r.rows[0][0].clone()
    };
    let int = Value::Int;
    let p53 = 1i64 << 53;
    assert_eq!(
        avg(&[int((1 << 62) + 1), int(-(1 << 62))]),
        Value::Float(0.5)
    );
    for xs in [
        [int(p53), int(1), int(-p53)],
        [int(p53), int(-p53), int(1)],
        [int(1), int(p53), int(-p53)],
    ] {
        assert_eq!(avg(&xs), Value::Float(1.0 / 3.0), "{xs:?}");
    }
    assert_eq!(
        avg(&[int(i64::MAX), int(i64::MAX)]),
        Value::Float(i64::MAX as f64)
    );
    assert_eq!(
        avg(&[int(i64::MIN), int(i64::MIN), int(i64::MIN)]),
        Value::Float(i64::MIN as f64)
    );
    // Floats: no overflow of an intermediate total of finite values.
    assert_eq!(
        avg(&[Value::Float(1e308), Value::Float(1e308)]),
        Value::Float(1e308)
    );
    assert_eq!(
        avg(&[
            Value::Float(1e308),
            Value::Float(1e308),
            Value::Float(-1e308)
        ]),
        Value::Float(1e308 / 3.0)
    );
    assert_eq!(
        avg(&[Value::Float(-1e308), Value::Float(-1e308)]),
        Value::Float(-1e308)
    );
    // Integers and floats together: the integers still cancel exactly.
    assert_eq!(
        avg(&[int((1 << 62) + 1), int(-(1 << 62)), Value::Float(0.5)]),
        Value::Float(0.5)
    );
    // Infinite inputs keep their IEEE meaning.
    assert_eq!(
        avg(&[Value::Float(f64::INFINITY), Value::Float(1.0)]),
        Value::Float(f64::INFINITY)
    );
    let Value::Float(nan) = avg(&[Value::Float(f64::INFINITY), Value::Float(f64::NEG_INFINITY)])
    else {
        panic!("avg is a float")
    };
    assert!(nan.is_nan());
    // The mean of equal values is that value, whatever their number.
    for x in [f64::MAX, -f64::MAX, 0.1, f64::MIN_POSITIVE, 5e-324, -3.0] {
        for n in [1, 2, 3, 9, 11, 100] {
            assert_eq!(
                avg(&vec![Value::Float(x); n]),
                Value::Float(x),
                "{n} x {x:e}"
            );
        }
    }
    // The nearest float to the exact mean of any numbers in any order, within their range.
    let mut rng = Rng::new(330);
    for case in 0..400 {
        let kind = rng.below(4);
        let xs: Vec<Value> = (0..1 + rng.below(12))
            .map(|_| match kind {
                0 => Value::Int(rng.next_u64() as i64),
                1 => Value::Float(*rng.pick(&[f64::MAX, -f64::MAX, 1e308, 1.0, -1e-300])),
                2 if rng.below(2) == 0 => Value::Int(rng.below(1_000) as i64 - 500),
                // Any finite float, or decimal fractions.
                2 => Value::Float((rng.below(2_000) as f64 - 1_000.0) / 100.0),
                _ => Value::Float(f64::from_bits(rng.next_u64() & !(1 << 62))),
            })
            .collect();
        let exact = |x: &Value| match x {
            Value::Int(i) => Rational::from(*i),
            Value::Float(x) => Rational::from_f64(*x).unwrap(),
            _ => unreachable!(),
        };
        let total = xs.iter().fold(Rational::zero(), |t, x| &t + &exact(x));
        let mean = total.checked_div(&Rational::from(xs.len())).unwrap();
        let expected = Value::Float(mean.to_f64());
        assert_eq!(avg(&xs), expected, "case {case}: {xs:?}");
        let mut reversed = xs.clone();
        reversed.reverse();
        assert_eq!(avg(&reversed), expected, "case {case}: {xs:?}");
        let (low, high) = (xs.iter().map(exact).min(), xs.iter().map(exact).max());
        assert!(low.unwrap() <= mean && mean <= high.unwrap());
        assert!(mean.to_f64().is_finite());
    }
    // DISTINCT, ignored nulls and empty groups.
    let mut g = Graph::directed();
    for (id, x) in [("a", Some(1)), ("b", Some(1)), ("c", Some(2)), ("d", None)] {
        match x {
            Some(x) => g.add_node_with_attrs(id, [("x", Value::Int(x))]).unwrap(),
            None => g.add_node(id).unwrap(),
        }
    }
    let snap = g.commit("");
    assert_eq!(
        run(
            &snap,
            "MATCH (n) RETURN avg(n.x), avg(DISTINCT n.x), sum(n.x), sum(DISTINCT n.x)"
        )
        .rows,
        [vec![
            Value::Float(4.0 / 3.0),
            Value::Float(1.5),
            Value::Int(4),
            Value::Int(3)
        ]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) WHERE n.x > 5 RETURN avg(n.x), sum(n.x)").rows,
        [vec![Value::Null, Value::Int(0)]]
    );
    // sum() is exact as well: an intermediate overflow that cancels is no error, a total
    // outside 64 bits is.
    let mut g = Graph::directed();
    for (id, x) in [("a", i64::MAX), ("b", 1), ("c", -1)] {
        g.add_node_with_attrs(id, [("x", Value::Int(x))]).unwrap();
    }
    let snap = g.commit("");
    assert_eq!(
        run(&snap, "MATCH (n) RETURN sum(n.x)").rows,
        [vec![Value::Int(i64::MAX)]]
    );
    assert!(matches!(
        query(
            &snap,
            "MATCH (n) WHERE n.x > 0 RETURN sum(n.x)",
            &BTreeMap::new()
        ),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn missing_parameters_and_sort_variables_fail_without_rows() {
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("x", Value::Int(1))]).unwrap();
    let full = g.commit("");
    let empty = Graph::directed().commit("");
    let texts = [
        "MATCH (n) RETURN $missing",
        "MATCH (n {x: $missing}) RETURN count(*)",
        "MATCH (n) RETURN n ORDER BY missing",
        "MATCH (n) RETURN n ORDER BY $missing",
        "MATCH (n) WHERE n.x = $missing RETURN n",
        "MATCH (n)-[r {w: $missing}]->(m) RETURN n",
        "MATCH (n) RETURN n SKIP $missing",
        "MATCH (n) WHERE false RETURN [n, $missing]",
    ];
    for snap in [&empty, &full] {
        for text in texts {
            match query(snap, text, &BTreeMap::new()) {
                Err(Error::InvalidArgument(m)) => {
                    assert!(m.contains("missing"), "{text}: {m}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
        // Present parameters (null included) and sorting by output columns still work.
        let null = with(
            snap,
            "MATCH (n) WHERE n.x = $p OR $p IS NULL RETURN count(*) AS c ORDER BY c",
            &[("p", Value::Null)],
        );
        assert_eq!(null.rows.len(), 1);
        let aliased = run(snap, "MATCH (n) RETURN n.x AS y ORDER BY y");
        assert_eq!(aliased.columns, ["y"]);
    }
}

#[test]
fn implicit_column_names_are_the_item_text() {
    let snap = Graph::directed().commit("");
    for text in [
        "RETURN 42",
        "RETURN 42;",
        "RETURN 42 ;",
        "RETURN 42 //note",
        "RETURN 42 /*note*/",
        "RETURN 42/*note*/;",
        "RETURN 42 // note\n",
    ] {
        assert_eq!(run(&snap, text).columns, ["42"], "{text:?}");
    }
    // Comments before a comma or ORDER BY stay out; spelling inside an item stays in.
    let r = run(
        &snap,
        "RETURN 1 /* one */, 2 // two\n, '//not a comment' , 1 +  /* in */ 2 ORDER BY 1",
    );
    assert_eq!(
        r.columns,
        ["1", "2", "'//not a comment'", "1 +  /* in */ 2"]
    );
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("x", Value::Int(1))]).unwrap();
    let r = run(&g.commit(""), "MATCH (n) RETURN n.x /* x */\nORDER BY n.x;");
    assert_eq!(r.columns, ["n.x"]);
}

/// In the rows a node is a text and a relationship a list of two, which other values can equal.
#[test]
fn the_statement_says_which_columns_hold_nodes_or_relationships() {
    let ends = "MATCH (a)-[r]->(b)";
    for (text, want) in [
        // Variables of patterns, and their IDs.
        (
            "RETURN a, id(b), r, id(r), startNode(r), id(endNode(r))",
            "nnrrnn",
        ),
        ("RETURN *", "nrn"),
        ("OPTIONAL MATCH (b)-[q]->(c) RETURN c, q", "nr"),
        (
            "MATCH (b)-[p*1..2]->() RETURN p, p[0], endNode(last(p))",
            "rrn",
        ),
        // A text that equals the ID of a node is not one.
        ("RETURN a.kind, 'a', $p, a['kind'], labels(a)", "-----"),
        (
            "RETURN reverse(id(a)), id(a) + '', properties(a), [], null",
            "-----",
        ),
        ("RETURN [a IN ['a'] | a], r.ends, weight(r), a = b", "----"),
        // Lists of them and choices between them, as far as nothing else is among them.
        (
            "RETURN collect(a), collect(DISTINCT id(b)), collect(r), collect(id(r))",
            "nnrr",
        ),
        (
            "RETURN min(a), max(id(b)), count(a), size(collect(a))",
            "nn--",
        ),
        (
            "RETURN [a, id(b)], [a, b][0], [a, b][-1], [a, b][..1], head([a]), last([a]), tail([a])",
            "nnnnnnn",
        ),
        ("RETURN [[r], null], [a, r], [a, 'a'], [a, $p][0]", "r---"),
        (
            "RETURN coalesce(a, b), coalesce(a, null), coalesce(a, 'a'), coalesce(r, a)",
            "nn--",
        ),
        (
            "RETURN CASE WHEN a = b THEN a ELSE b END, CASE a WHEN b THEN r END",
            "nr",
        ),
        ("RETURN CASE WHEN a = b THEN a ELSE 'a' END", "-"),
        // The ID of a relationship is a list: its elements are nodes, not relationships.
        (
            "RETURN id(r)[0], head(id(r)), id(r)[..1], tail([id(r)])",
            "nnnr",
        ),
        ("UNWIND id(r) AS x RETURN x, collect(x), [id(r)]", "nnr"),
        // As an element of another list, it is whole.
        (
            "RETURN collect(id(r))[0], head([id(r)]), [[id(r)]][0][0], [[id(r)]][0][0][1]",
            "rrrn",
        ),
        (
            "WITH collect(id(r)) AS rs UNWIND rs AS one RETURN one, one[1], rs[..1], last(rs)",
            "rnrr",
        ),
        (
            "RETURN coalesce(r, id(r)), [id(r), r], coalesce(id(r), [r]), coalesce(id(r), [r])[0]",
            "rrr-",
        ),
        // What other clauses hand on, under any name.
        (
            "WITH a.kind AS a, b AS x, id(b) AS y, collect(r) AS rs UNWIND rs AS one \
             WITH *, x AS z RETURN a, one, rs, x, y, z",
            "-rrnnn",
        ),
        ("WITH 1 AS one RETURN one UNION MATCH (one) RETURN one", "-"),
        ("RETURN a AS x UNION MATCH (b) RETURN id(b) AS x", "n"),
        (
            "RETURN r AS x UNION ALL MATCH ()-[q]->() RETURN id(q) AS x",
            "r",
        ),
        ("RETURN a AS x UNION MATCH ()-[r]->() RETURN r AS x", "-"),
        // Paths and what is on them, and the elements of comprehensions.
        (
            "MATCH p = (a)-->(c) RETURN p, nodes(p), relationships(p) AS rs, length(p), \
             head(nodes(p)) AS one, [x IN nodes(p) | x] AS ns, [r IN nodes(p)] AS other",
            "-nr-nnn",
        ),
        (
            "RETURN [(a)-->(c) | c], [(a)-[q]->() | q], [(a)-->(c) | c.k], [q = (a)-->() | q], \
             [(a)-->(r) | r], [q = (a)-->() | nodes(q)], [(a)-->(c) | [(c)-->(d) | [a, d]]]",
            "nr--nnn",
        ),
        // A statement that changes the graph.
        (
            "CREATE (c)<-[q:T]-(a) MERGE (d {k: 1}) RETURN c, q, id(d)",
            "nrn",
        ),
        ("SET a.k = 1", ""),
    ] {
        let params = BTreeMap::from([("p".to_string(), s("a"))]);
        let text = format!("{ends} {text}");
        let kinds = column_kinds(&text, &params).unwrap_or_else(|e| panic!("{text}: {e}"));
        let kinds: String = kinds
            .into_iter()
            .map(|kind| match kind {
                Some(ColumnKind::Node) => 'n',
                Some(ColumnKind::Relationship) => 'r',
                None => '-',
            })
            .collect();
        assert_eq!(kinds, want, "{text}");
    }
    // A pattern without a match leaves what other clauses gave as it is.
    let text = "WITH 'a' AS x, ['a', 'b'] AS r \
                OPTIONAL MATCH (:None)-[r]->(x)-->(y) RETURN x, r, y";
    let r = run(&one_edge(), text);
    let list = Value::from(vec![s("a"), s("b")]);
    assert_eq!(r.rows, [vec![s("a"), list, Value::Null]]);
    let kinds = column_kinds(text, &BTreeMap::new()).unwrap();
    assert_eq!(kinds, [None, None, Some(ColumnKind::Node)]);
}

#[test]
fn malformed_calls_are_rejected_before_evaluation() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let full = g.commit("");
    let empty = Graph::directed().commit("");
    for snap in [&empty, &full] {
        match query(
            snap,
            "MATCH (n) RETURN count(DISTINCT *), count(*)",
            &BTreeMap::new(),
        ) {
            Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, 32),
            other => panic!("{other:?}"),
        }
        for text in [
            "MATCH (n) RETURN coalesce()",
            "MATCH (n) RETURN n, sum(*)",
            "MATCH (n) RETURN n, count(n, n)",
            "MATCH (n) WHERE id() = 'a' RETURN n",
            "MATCH (n) RETURN n ORDER BY range(1)",
            "MATCH (n) RETURN DISTINCT n, toInteger(DISTINCT 1)",
            "MATCH (n) RETURN n LIMIT abs(1, 2)",
            "MATCH (n) WHERE false RETURN id(*)",
        ] {
            assert!(
                matches!(
                    query(snap, text, &BTreeMap::new()),
                    Err(Error::InvalidArgument(_))
                ),
                "{text}"
            );
        }
    }
    // Valid forms.
    assert_eq!(
        run(
            &full,
            "MATCH (n) RETURN count(*), count(DISTINCT n), coalesce(null, 1), size(range(1, 2)), \
             size(range(1, 5, 2))"
        )
        .rows,
        [vec![
            Value::Int(2),
            Value::Int(2),
            Value::Int(1),
            Value::Int(2),
            Value::Int(3)
        ]]
    );
}

#[test]
fn unicode_escapes_take_exactly_four_hex_digits() {
    let snap = Graph::directed().commit("");
    for (text, expected) in [
        (r"RETURN '\u0041'", "A"),
        (r"RETURN '\u00e9\u00E9'", "éé"),
        (r"RETURN 'é\u0041'", "éA"),
    ] {
        assert_eq!(run(&snap, text).rows, [vec![s(expected)]], "{text}");
    }
    // The position is the byte offset of the backslash (`é` takes two bytes).
    for (text, position) in [
        (r"RETURN '\u+041'", 8),
        (r"RETURN '\u-041'", 8),
        (r"RETURN '\u 041'", 8),
        (r"RETURN '\u004'", 8),
        (r"RETURN 'é\u+041'", 10),
        (r"RETURN '\uD800'", 8),
    ] {
        match query(&snap, text, &BTreeMap::new()) {
            Err(Error::QuerySyntax { position: p, .. }) => assert_eq!(p, position, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
}

/// The same expectations as the wasm32 smoke test (tests/wasm/smoke.mjs), where `usize` has 32
/// bits: counts and bounds at and beyond `2^32` must not wrap.
#[test]
fn counts_and_length_bounds_are_64_bit() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let snap = g.commit("");
    let pairs = |xs: &[(&str, &str)]| -> Vec<Vec<Value>> {
        xs.iter().map(|(n, m)| vec![s(n), s(m)]).collect()
    };
    for k in [
        "4294967295",
        "4294967296",
        "4294967297",
        "9223372036854775807",
    ] {
        assert!(
            run(&snap, &format!("MATCH (n) RETURN n SKIP {k}"))
                .rows
                .is_empty()
        );
        assert_eq!(
            run(&snap, &format!("MATCH (n) RETURN n LIMIT {k}")).rows,
            [vec![s("a")], vec![s("b")]]
        );
        for pattern in [format!("[*{k}]"), format!("[*{k}..]"), format!("[*2..{k}]")] {
            let text = format!("MATCH (n)-{pattern}->(m) RETURN n, m");
            assert!(run(&snap, &text).rows.is_empty(), "{text}");
        }
        assert_eq!(
            run(&snap, &format!("MATCH (n)-[*0..{k}]->(m) RETURN n, m")).rows,
            pairs(&[("a", "a"), ("a", "b"), ("b", "b")])
        );
        assert_eq!(
            run(&snap, &format!("MATCH (n)-[*1..{k}]->(m) RETURN n, m")).rows,
            pairs(&[("a", "b")])
        );
    }
    let k = Value::Int(1 << 32);
    assert!(
        with(&snap, "MATCH (n) RETURN n SKIP $k", &[("k", k.clone())])
            .rows
            .is_empty()
    );
    assert_eq!(
        with(&snap, "MATCH (n) RETURN n LIMIT $k", &[("k", k)]).rows,
        [vec![s("a")], vec![s("b")]]
    );
}

#[test]
fn labels_keep_the_first_occurrence_of_each_string() {
    let mut g = Graph::directed();
    g.add_nodes(["a"]).unwrap();
    g.set_node_attr("a", "label", "Z").unwrap();
    g.set_node_attr(
        "a",
        "labels",
        Value::from(vec![s("B"), Value::Int(1), s("Z"), s("A"), s("B")]),
    )
    .unwrap();
    assert_eq!(
        run(&g.commit(""), "MATCH (n) RETURN labels(n)").rows,
        [[Value::from(vec![s("Z"), s("B"), s("A")])]]
    );
}

#[test]
fn labels_types_properties_ordering_and_paging() {
    let mut g = Graph::directed();
    g.add_node_with_attrs("tokyo", [("label", s("City")), ("pop", Value::Int(37))])
        .unwrap();
    g.add_node_with_attrs(
        "osaka",
        [
            ("labels", Value::from(vec![s("City"), s("Port")])),
            ("pop", Value::Int(19)),
        ],
    )
    .unwrap();
    g.add_node_with_attrs("fuji", [("label", s("Mountain"))])
        .unwrap();
    g.add_edge_with_attrs("tokyo", "osaka", 500, [("type", s("RAIL"))])
        .unwrap();
    g.add_edge_with_attrs("tokyo", "fuji", 100, [("type", s("ROAD"))])
        .unwrap();
    g.add_edge_with_attrs("osaka", "tokyo", 500, [("type", s("RAIL"))])
        .unwrap();
    let snap = g.commit("japan");
    assert_eq!(
        run(&snap, "MATCH (c:City) RETURN c ORDER BY c.pop DESC").rows,
        [vec![s("tokyo")], vec![s("osaka")]]
    );
    assert_eq!(
        run(&snap, "MATCH (c:City:Port) RETURN c").rows,
        [vec![s("osaka")]]
    );
    assert_eq!(
        run(
            &snap,
            "MATCH (a {pop: 37})-[:ROAD|BRIDGE]->(b) RETURN b, labels(b)"
        )
        .rows,
        [vec![s("fuji"), Value::from(vec![s("Mountain")])]]
    );
    assert_eq!(
        run(
            &snap,
            "MATCH (a)-[r:RAIL]->(b) RETURN r, type(r), startNode(r) ORDER BY r"
        )
        .rows,
        [
            vec![
                Value::from(vec![s("osaka"), s("tokyo")]),
                s("RAIL"),
                s("osaka")
            ],
            vec![
                Value::from(vec![s("tokyo"), s("osaka")]),
                s("RAIL"),
                s("tokyo")
            ],
        ]
    );
    let all = run(
        &snap,
        "MATCH (a)-[r]->(b) RETURN * ORDER BY weight(r), a SKIP 1 LIMIT 1",
    );
    assert_eq!(all.columns, ["a", "r", "b"]);
    assert_eq!(
        all.rows,
        [vec![
            s("osaka"),
            Value::from(vec![s("osaka"), s("tokyo")]),
            s("tokyo")
        ]]
    );
    let grouped = run(
        &snap,
        "MATCH (a)-[r]->() RETURN type(r) AS kind, count(*) AS n ORDER BY n DESC, kind",
    );
    assert_eq!(
        grouped.rows,
        [
            vec![s("RAIL"), Value::Int(2)],
            vec![s("ROAD"), Value::Int(1)]
        ]
    );
    let distinct = run(
        &snap,
        "MATCH (a)-[r]-(b) RETURN DISTINCT type(r) AS t ORDER BY t DESC",
    );
    assert_eq!(distinct.rows, [vec![s("ROAD")], vec![s("RAIL")]]);
    // Undirected patterns traverse each edge both ways; nulls sort last.
    assert_eq!(
        run(&snap, "MATCH (a)-[r]-(b) RETURN count(*)").rows,
        [vec![Value::Int(6)]]
    );
    assert_eq!(
        run(&snap, "MATCH (n) RETURN n.pop AS p ORDER BY p").rows,
        [
            vec![Value::Int(19)],
            vec![Value::Int(37)],
            vec![Value::Null]
        ]
    );
}

#[test]
fn cypher_repeated_exists_orders_by_the_distinct_item() {
    for seed in 0..20 {
        let snap = random_graph(seed);
        for item in [
            "EXISTS { MATCH (a)-->(b) }",
            "EXISTS { MATCH (n) WHERE n = a }",
            "NOT EXISTS { MATCH (b)-->(a) }",
            "a.x",
        ] {
            let q = format!("MATCH (a)-->(b) RETURN DISTINCT {item} AS x ORDER BY");
            assert_eq!(
                run(&snap, &format!("{q} {item}")).rows,
                run(&snap, &format!("{q} x")).rows
            );
        }
    }
}

#[test]
fn cypher_integer_limits_agree_with_wider_arithmetic() {
    let snap = random_graph(1);
    for x in [i128::from(i64::MIN), i128::from(i64::MAX)] {
        for y in [-1, 0, 1] {
            for (op, exact) in [
                ("+", Some(x + y)),
                ("-", Some(x - y)),
                ("*", Some(x * y)),
                ("/", x.checked_div(y)),
                ("%", x.checked_rem(y)),
            ] {
                let text = format!("UNWIND [{x}] AS x RETURN x {op} {y}");
                let result = query(&snap, &text, &BTreeMap::new());
                if let Some(n) = exact.and_then(|n| i64::try_from(n).ok()) {
                    assert_eq!(result.unwrap().rows, [vec![Value::Int(n)]], "{text}");
                } else {
                    assert!(matches!(result, Err(Error::InvalidArgument(_))), "{text}");
                }
            }
        }
    }
}

#[test]
fn cypher_float_literals_must_be_finite() {
    let snap = random_graph(1);
    assert_eq!(
        run(&snap, "RETURN 1.7976931348623157e308").rows,
        [vec![Value::Float(f64::MAX)]]
    );
    for text in ["RETURN 1e999", "RETURN -1.8e308"] {
        assert!(
            matches!(
                query(&snap, text, &BTreeMap::new()),
                Err(Error::QuerySyntax { .. })
            ),
            "{text}"
        );
    }
}

#[test]
fn cypher_empty_hop_ranges_match_nothing() {
    let snap = one_edge();
    for range in ["3..1", "2..1", "1..0", "..0"] {
        assert!(
            run(&snap, &format!("MATCH (a)-[*{range}]->(b) RETURN a"))
                .rows
                .is_empty()
        );
    }
}

#[test]
fn cypher_two_arrowheads_match_either_direction() {
    let snap = one_edge();
    for rel in ["<-->", "<-[e]->", "<-[*1..2]->"] {
        let q = |r: &str| run(&snap, &format!("MATCH (a){r}(b) RETURN a, b ORDER BY a, b")).rows;
        assert_eq!(q(rel), q(&rel[1..rel.len() - 1]));
    }
}

#[test]
fn cypher_list_can_start_with_membership() {
    assert_eq!(
        run(&random_graph(1), "WITH 1 AS x RETURN [x IN [1, 2], 3]").rows,
        [vec![Value::List([Value::Bool(true), Value::Int(3)].into())]]
    );
}

#[test]
fn cypher_doubled_backticks_quote_a_backtick() {
    assert_eq!(
        run(&random_graph(1), "RETURN {`b``c`: 1}.`b``c` AS `a``b`").columns,
        ["a`b"]
    );
}

#[test]
fn cypher_unary_plus_requires_a_number() {
    let snap = random_graph(1);
    assert!(matches!(
        query(&snap, "RETURN +'a'", &BTreeMap::new()),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(
        run(&snap, "RETURN +-9223372036854775808, +null").rows,
        [vec![Value::Int(i64::MIN), Value::Null]]
    );
}

#[test]
fn cypher_logical_operators_refuse_other_literals_and_guard_what_follows() {
    // What cannot be a boolean is an error before the statement runs, wherever it stands.
    for text in [
        "RETURN false AND 1",
        "RETURN true OR 'a'",
        "RETURN null XOR 1.5",
        "RETURN NOT []",
        "MATCH (n) WHERE false AND ({a: 1} OR true) RETURN n",
        "UNWIND [] AS x RETURN x AND [1]",
    ] {
        assert!(
            matches!(
                query(&random_graph(1), text, &BTreeMap::new()),
                Err(Error::InvalidArgument(m)) if m.contains("needs a boolean, got a")
            ),
            "{text}"
        );
    }
    // Any other operand is evaluated only if those before it leave the result open.
    let rows = |text: &str| run(&random_graph(1), text).rows;
    let guarded = "UNWIND [0, 2, null] AS x RETURN x <> 0 AND 6 / x = 3, x = 0 OR 6 / x = 3";
    assert_eq!(
        rows(guarded),
        [
            [Value::Bool(false), Value::Bool(true)],
            [Value::Bool(true), Value::Bool(true)],
            [Value::Null, Value::Null]
        ]
    );
    let within = "RETURN [x IN [0, 2] WHERE NOT (x = 0 OR 6 / x = 3)] AS none";
    assert_eq!(rows(within), [[Value::List([].into())]]);
    for open in [
        "true AND 1 / 0 = 1",
        "null AND 1 / 0 = 1",
        "false OR 1 / 0 = 1",
    ] {
        assert!(
            query(
                &random_graph(1),
                &format!("RETURN {open}"),
                &BTreeMap::new()
            )
            .is_err(),
            "{open}"
        );
    }
}

#[test]
fn cypher_relationship_variables_reject_booleans() {
    assert!(matches!(
        query(
            &one_edge(),
            "WITH true AS r MATCH ()-[r]-() RETURN r",
            &BTreeMap::new()
        ),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn cypher_round_uses_the_exact_half() {
    let snap = random_graph(1);
    for sign in [1.0, -1.0] {
        for (x, expected) in [
            (0.5_f64.next_down(), 0.0),
            (0.5, 1.0),
            (0.5_f64.next_up(), 1.0),
        ] {
            assert_eq!(
                with(&snap, "RETURN round($x)", &[("x", Value::Float(sign * x))]).rows,
                [vec![Value::Float(sign * expected)]]
            );
        }
    }
}

#[test]
fn syntax_and_runtime_errors() {
    let snap = random_graph(1);
    let syntax = [
        ("MATCH (a RETURN a", 9),
        ("RETURN 'abc", 7),
        ("MATCH (a)<-[e]->>(b) RETURN a", 16),
        ("CREATE (a) RETURN a", 0),
        ("MATCH (a) RETURN a LIMIT", 24),
        ("RETURN 1 +", 10),
        ("MATCH (a)-[*-3..1]->(b) RETURN a", 12),
        ("RETURN 99999999999999999999", 7),
        ("RETURN $", 7),
        ("RETURN 1 ;; 2", 9),
    ];
    for (text, position) in syntax {
        match query(&snap, text, &BTreeMap::new()) {
            Err(Error::QuerySyntax { position: p, .. }) => assert_eq!(p, position, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    let runtime = [
        "MATCH (a) RETURN b",
        "MATCH (a) WHERE b.x = 1 MATCH (b) RETURN a",
        "RETURN foo(1)",
        "RETURN $missing",
        "RETURN 1 + 'a' - 1",
        "RETURN 1 / 0",
        "RETURN 9223372036854775807 + 1",
        "MATCH (a) WHERE count(*) > 1 RETURN a",
        "MATCH (a) WHERE id(a) RETURN a",
        "RETURN count(count(*))",
        "MATCH (a)-[a]->(b) RETURN a",
        "RETURN 1 LIMIT -1",
        "RETURN *",
    ];
    for text in runtime {
        assert!(
            matches!(
                query(&snap, text, &BTreeMap::new()),
                Err(Error::InvalidArgument(_))
            ),
            "{text}"
        );
    }
    assert_eq!(
        run(&snap, "RETURN -9223372036854775808 AS min").rows,
        [vec![Value::Int(i64::MIN)]]
    );
}

#[test]
fn multigraph_relationships_are_projected_edges() {
    let mut g = Graph::new_multi(false);
    g.add_nodes(["a", "b"]).unwrap();
    for w in [3, 1, 2] {
        g.add_parallel_edge("a", "b", None, w, Vec::<(&str, Value)>::new())
            .unwrap();
    }
    let snap = g.commit("");
    assert_eq!(
        run(
            &snap,
            "MATCH (x)-[e]->(y) WHERE id(x) = 'a' RETURN weight(e), size(keys(e))"
        )
        .rows,
        [vec![Value::Int(1), Value::Int(3)]]
    );
}

/// An aggregate in ORDER BY goes through the rows of its group, so that what the columns are
/// called does not matter: brute force, and the same queries with other names.
#[test]
fn aggregates_in_order_by_read_the_rows_before_the_projection() {
    for seed in 0..60 {
        let base = random_graph(2_000 + seed);
        let mut g = base.branch();
        let mut rng = Rng::new(seed);
        let mut values = BTreeMap::new();
        for id in base.nodes() {
            let v = rng.below(5) as i64;
            g.set_node_attr(&id, "v", v).unwrap();
            values.insert(id.to_string(), v);
        }
        let snap = g.commit("");
        // The sum of the predecessors' values, for each node that has any.
        let mut sums: BTreeMap<String, i64> = BTreeMap::new();
        for (a, b, _) in arcs(&snap) {
            *sums.entry(b).or_default() += values[&a];
        }
        let mut order: Vec<(i64, String)> = sums.into_iter().map(|(b, x)| (x, b)).collect();
        order.sort();
        let expected: Vec<Vec<Value>> = order.iter().map(|(_, b)| vec![s(b)]).collect();
        for text in [
            "MATCH (n)-->(m) WITH m AS n, count(*) AS c ORDER BY sum(n.v), id(n) RETURN n",
            "MATCH (n)-->(m) WITH m AS x, count(*) AS c ORDER BY sum(n.v), id(x) RETURN x",
            "MATCH (n)-->(m) WITH m AS n, sum(n.v) AS c ORDER BY sum(n.v), id(n) RETURN n",
        ] {
            assert_eq!(run(&snap, text).rows, expected, "seed {seed}: {text}");
        }
        // Every aggregate; a column of the same name with values of another type.
        for key in [
            "count(n.v)",
            "sum(n.v)",
            "avg(n.v)",
            "min(n.v)",
            "max(n)",
            "collect(n.v)",
            "count(DISTINCT n.v)",
            "sum(CASE WHEN EXISTS { MATCH (n)-->() } THEN 1 ELSE 0 END)",
            "sum(size([m IN [1, 2, 3] WHERE m > n.v]))",
            "count(*) * 10 + sum(n.v)",
        ] {
            let ask = |column: &str| {
                let text = format!(
                    "MATCH (n)-->(m) RETURN id(m) AS {column}, count(*) AS c \
                     ORDER BY {key} DESC, {column} SKIP 1 LIMIT 3"
                );
                run(&snap, &text).rows
            };
            assert_eq!(ask("n"), ask("other"), "seed {seed}: {key}");
        }
    }
    // Outside aggregates, a column hides the variable.
    let mut g = Graph::directed();
    for (id, v) in [("a", 1), ("b", 2)] {
        g.add_node_with_attrs(id, [("v", Value::Int(v))]).unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "a", 1)]).unwrap();
    let snap = g.commit("");
    let first = |key: &str| {
        let text = format!("MATCH (n)-->(m) RETURN m AS n, count(*) AS c ORDER BY {key} LIMIT 1");
        run(&snap, &text).rows[0][0].clone()
    };
    assert_eq!((first("n.v"), first("sum(n.v)")), (s("a"), s("b")));
    // A column that is no variable of the rows is unknown to an aggregate, with or without rows.
    for snap in [&snap, &Graph::directed().commit("")] {
        let text = "MATCH (n) RETURN n.v AS k, count(*) AS c ORDER BY sum(k)";
        let e = query(snap, text, &BTreeMap::new()).unwrap_err().to_string();
        assert!(e.contains("which have no column `k`"), "{e}");
    }
}

/// After aggregation or `DISTINCT` too, a column hides the variable of its name: a naive
/// computation, and the same projection of rows that are distinct anyway without `DISTINCT`.
#[test]
fn columns_hide_variables_after_distinct_and_aggregation() {
    let snap = Graph::directed().commit("");
    let rows = "UNWIND [[1, 2], [2, 1], [3, 0], [0, 3]] AS p WITH p[0] AS a, p[1] AS b";
    let ask = |text: &str| -> Vec<Vec<i64>> {
        let int = |v: &Value| match v {
            Value::Int(x) => *x,
            other => panic!("{text}: {other:?}"),
        };
        let r = run(&snap, &format!("{rows} {text}"));
        r.rows
            .iter()
            .map(|row| row.iter().map(int).collect())
            .collect()
    };
    let up = [[0, 3], [1, 2], [2, 1], [3, 0]];
    let down = [[3, 0], [2, 1], [1, 2], [0, 3]];
    for (text, expected) in [
        (
            "WITH DISTINCT a AS b, b AS c WHERE b = 1 RETURN b, c",
            &up[1..2],
        ),
        (
            "WITH a AS b, b AS c, count(*) AS n WHERE b = 1 RETURN b, c",
            &up[1..2],
        ),
        ("RETURN DISTINCT a AS b, b AS c ORDER BY b", &up),
        (
            "RETURN DISTINCT a AS b, b AS c ORDER BY b DESC LIMIT 1",
            &down[..1],
        ),
        ("RETURN a AS b, sum(b) AS a ORDER BY a", &down),
        // The aggregate still reads the variable.
        (
            "RETURN a AS b, sum(b) AS a ORDER BY sum(b) + b, sum(b)",
            &down,
        ),
    ] {
        assert_eq!(ask(text), expected, "{text}");
    }
    for items in [
        "a AS b, b AS c",
        "b AS a, a AS b",
        "a AS a, b AS b",
        "a % 3 AS a, a AS b, b AS c",
        "a AS b, b + 1 AS c",
        "a AS b, b + 1 AS a",
        "a + 1 AS a, b + 1 AS b",
    ] {
        for key in ["a", "b", "-b", "a + 1", "b + 1", "b + 1 + a", "a % 3 - b"] {
            for rest in [
                format!("ORDER BY {key}"),
                format!("ORDER BY {key} DESC LIMIT 2"),
                format!("WHERE {key} > 1"),
            ] {
                let expected = ask(&format!("WITH {items}, 1 AS n {rest} RETURN *"));
                for text in [
                    format!("WITH DISTINCT {items}, 1 AS n {rest} RETURN *"),
                    format!("WITH {items}, count(*) AS n {rest} RETURN *"),
                ] {
                    assert_eq!(ask(&text), expected, "{text}");
                }
            }
        }
    }
}

/// After aggregation or `DISTINCT`, a subquery reads the columns (and variables that are items);
/// every other name is a new variable in it: brute force on the arcs.
#[test]
fn subqueries_after_distinct_and_aggregation_may_use_the_names_that_are_gone() {
    for seed in 0..60 {
        let snap = random_graph(3_000 + seed);
        let arcs = arcs(&snap);
        let leads = |a: &str, b: &str| arcs.iter().any(|(u, v, _)| u == a && v == b);
        let starts: BTreeSet<&String> = arcs.iter().map(|(a, ..)| a).collect();
        let ends: BTreeSet<&String> = arcs.iter().map(|(_, b, _)| b).collect();
        let both: Vec<Vec<Value>> = starts.intersection(&ends).map(|a| vec![s(a)]).collect();
        let ask = |text: &str| run(&snap, &format!("MATCH (a)-->(b) {text}")).rows;
        for text in [
            "WITH a, count(*) AS n WHERE EXISTS { MATCH (b)-->(a) } RETURN id(a) ORDER BY id(a)",
            "WITH DISTINCT a WHERE EXISTS { MATCH (b)-->(a) } RETURN id(a) ORDER BY id(a)",
            // A variable that is an item is read from its column.
            "WITH DISTINCT a AS x WHERE EXISTS { MATCH (b)-->(a) } RETURN id(x) ORDER BY id(x)",
            "WITH a AS x, count(*) AS n WHERE EXISTS { MATCH (b)-->(x) WHERE \
             EXISTS { MATCH (b)-->(a) } } RETURN id(x) ORDER BY id(x)",
            "WITH DISTINCT a AS x WHERE any(y IN [x] WHERE EXISTS { MATCH (b)-->(a) WHERE a = y }) \
             RETURN id(x) ORDER BY id(x)",
        ] {
            assert_eq!(ask(text), both, "seed {seed}: {text}");
        }
        // The column `a` hides the variable `a`, although that is an item too.
        let back: Vec<Vec<Value>> = arcs
            .iter()
            .filter(|(x, a, _)| leads(a, x))
            .map(|(x, a, _)| vec![s(x), s(a)])
            .collect();
        for text in [
            "WITH DISTINCT b AS a, a AS x WHERE EXISTS { MATCH (a)-->(x) } \
             RETURN id(x), id(a) ORDER BY id(x), id(a)",
            "WITH b AS a, a AS x, count(*) AS n WHERE (a)-->(x) \
             RETURN id(x), id(a) ORDER BY id(x), id(a)",
        ] {
            assert_eq!(ask(text), back, "seed {seed}: {text}");
        }
        let ids =
            |order: &[&String]| -> Vec<Vec<Value>> { order.iter().map(|a| vec![s(a)]).collect() };
        let mut order: Vec<&String> = starts.iter().copied().collect();
        order.sort_by_key(|a| (ends.contains(a), *a));
        assert_eq!(
            ask(
                "WITH DISTINCT a ORDER BY EXISTS { MATCH (b)-->(a) }, id(a) \
                 RETURN id(a)"
            ),
            ids(&order),
            "seed {seed}"
        );
        // Inside an aggregate it reads the rows before the projection.
        let returned = |a: &str| {
            let back = arcs.iter().filter(|(u, v, _)| u == a && leads(v, a));
            back.count()
        };
        order.sort_by_key(|a| (returned(a), *a));
        assert_eq!(
            ask("WITH a, count(*) AS n \
                 ORDER BY sum(CASE WHEN EXISTS { MATCH (b)-->(a) } THEN 1 ELSE 0 END), id(a) \
                 RETURN id(a)"),
            ids(&order),
            "seed {seed}"
        );
    }
    let snap = random_graph(0);
    for (text, why) in [
        (
            "MATCH (a)-->(b) WITH DISTINCT a WHERE (a)-->(b) RETURN a",
            "cannot introduce the variable `b`",
        ),
        // The variable of the comprehension must not capture the column.
        (
            "MATCH (a)-->(b) WITH DISTINCT a AS x WHERE any(x IN [1] WHERE (a)-->()) RETURN x",
            "`a` is not one",
        ),
    ] {
        let e = query(&snap, text, &BTreeMap::new())
            .unwrap_err()
            .to_string();
        assert!(e.contains(why), "{text}: {e}");
    }
}

/// A subquery inside a comprehension or quantifier reads its variable: the same tests as for the
/// variable of a row, and as brute force on the arcs.
#[test]
fn subqueries_read_the_variables_of_comprehensions() {
    let names = |ids: Vec<&String>| Value::from(ids.into_iter().map(|x| s(x)).collect::<Vec<_>>());
    for seed in 0..60 {
        let snap = random_graph(1_000 + seed);
        let arcs = arcs(&snap);
        let ids: Vec<String> = snap.nodes().iter().map(|n| n.to_string()).collect();
        let leads = |a: &str, b: &str| arcs.iter().any(|(u, v, _)| u == a && v == b);
        let starts = |a: &str| arcs.iter().any(|(u, ..)| u == a);
        let out: Vec<&String> = ids.iter().filter(|a| starts(a)).collect();
        let ask = |text: &str| {
            let r = run(&snap, &format!("MATCH (n) WITH collect(n) AS ns {text}"));
            r.rows[0][0].clone()
        };
        assert_eq!(
            ask(
                "UNWIND ns AS x WITH x WHERE EXISTS { MATCH (x)-->() } RETURN collect(id(x)) AS ids"
            ),
            names(out.clone())
        );
        for test in [
            "EXISTS { MATCH (x)-->() }",
            "EXISTS { MATCH (a)-->() WHERE a = x }",
            "EXISTS { MATCH (a) WHERE a = x AND EXISTS { MATCH (x)-->(b) WHERE a = x } }",
            "exists((x)-->())",
            "(x)-->()",
        ] {
            assert_eq!(
                ask(&format!("RETURN [x IN ns WHERE {test} | id(x)]")),
                names(out.clone()),
                "seed {seed}: {test}"
            );
            for (quantifier, holds) in [
                ("all", out.len() == ids.len()),
                ("any", !out.is_empty()),
                ("none", out.is_empty()),
                ("single", out.len() == 1),
            ] {
                assert_eq!(
                    ask(&format!("RETURN {quantifier}(x IN ns WHERE {test})")),
                    Value::Bool(holds),
                    "seed {seed}: {quantifier} {test}"
                );
            }
        }
        let flags: Vec<Value> = ids.iter().map(|a| Value::Bool(starts(a))).collect();
        assert_eq!(
            ask("RETURN [x IN ns | EXISTS { MATCH (x)-->() }]"),
            Value::from(flags)
        );
        // Comprehensions inside each other, on either side of a subquery.
        let adjacency: Vec<Value> = ids
            .iter()
            .map(|a| names(ids.iter().filter(|b| leads(a, b)).collect()))
            .collect();
        for text in [
            "RETURN [x IN ns | [y IN ns WHERE EXISTS { MATCH (x)-->(y) } | id(y)]]",
            "RETURN [x IN ns | [y IN ns WHERE EXISTS { MATCH (a) WHERE a = x AND (a)-->(y) } | id(y)]]",
            "RETURN [x IN ns | [y IN ns WHERE EXISTS { MATCH (a)-->(b) \
             WHERE all(z IN [a, x] WHERE z = x) AND b = y } | id(y)]]",
        ] {
            assert_eq!(
                ask(text),
                Value::from(adjacency.clone()),
                "seed {seed}: {text}"
            );
        }
        // The variable hides one of the same name, only in the condition and the result: the list
        // is outside, where `x` is the row's, or a new variable of the subquery.
        for row in run(
            &snap,
            "MATCH (n) WITH collect(n) AS ns MATCH (x) RETURN id(x), exists((x)-->()), \
             [x IN ns WHERE EXISTS { MATCH (x)-->() } | id(x)], \
             [x IN [y IN ns WHERE EXISTS { MATCH (x)-->(y) }] | id(x)]",
        )
        .rows
        {
            let x = row[0].as_str().unwrap();
            let next = ids.iter().filter(|b| leads(x, b)).collect();
            assert_eq!(
                row[1..],
                [Value::Bool(starts(x)), names(out.clone()), names(next)],
                "seed {seed}: {x}"
            );
        }
        let entered = ids.iter().filter(|b| arcs.iter().any(|(_, v, _)| v == *b));
        assert_eq!(
            ask("RETURN [x IN [y IN ns WHERE EXISTS { MATCH (x)-->(y) }] | id(x)]"),
            names(entered.collect())
        );
        // In the condition of a MATCH, with an aggregate as the list, and as an aggregate's
        // argument.
        let got = run(
            &snap,
            "MATCH (a), (b) WHERE any(x IN [a, b] WHERE EXISTS { MATCH (x)-->(a) }) \
             RETURN id(a), id(b)",
        );
        let pairs = ids.iter().flat_map(|a| ids.iter().map(move |b| (a, b)));
        let expected: Vec<Vec<Value>> = pairs
            .filter(|(a, b)| leads(a, a) || leads(b, a))
            .map(|(a, b)| vec![s(a), s(b)])
            .collect();
        assert_eq!(got.rows, expected, "seed {seed}");
        let got = run(
            &snap,
            "MATCH (n) RETURN all(x IN collect(n) WHERE (x)-->()), \
             collect(size([x IN [n] WHERE (x)-->()]))",
        );
        let sizes: Vec<Value> = ids.iter().map(|a| Value::Int(starts(a).into())).collect();
        assert_eq!(
            got.rows,
            [[Value::Bool(out.len() == ids.len()), Value::from(sizes)]]
        );
        // The rows that a write goes through.
        let mut g = snap.branch();
        let text = "MATCH (n) WITH collect(n) AS ns \
                    FOREACH (x IN [n IN ns WHERE NOT (n)--()] | DELETE x)";
        execute(&mut g, text, &BTreeMap::new()).unwrap();
        let lonely = |a: &String| !arcs.iter().any(|(u, v, _)| u == a || v == a);
        let left: Vec<&String> = ids.iter().filter(|a| !lonely(a)).collect();
        assert_eq!(g.node_count(), left.len());
        assert!(left.iter().all(|a| g.has_node(a)));
    }
    let empty = Graph::directed().commit("");
    let text = "MATCH (n) WITH collect(n) AS ns RETURN [x IN ns WHERE EXISTS { MATCH (x)-->() }]";
    assert_eq!(run(&empty, text).rows, [[Value::from(vec![])]]);
    // Values other than nodes, too.
    let snap = one_edge();
    let text = "RETURN [x IN ['b', 'c'] WHERE EXISTS { MATCH (n) WHERE id(n) = x }]";
    assert_eq!(run(&snap, text).rows, [[names(vec![&"b".to_string()])]]);
    for (text, why) in [
        (
            "MATCH (n) RETURN [x IN [n] WHERE (x)-->(y)]",
            "cannot introduce the variable `y`",
        ),
        (
            "RETURN [x IN [1] WHERE EXISTS { MATCH (n) WHERE n.k = y }]",
            "unknown variable `y`",
        ),
        ("MATCH (n) RETURN [x IN [n] | (x)-->()]", "only in WHERE"),
        (
            "RETURN [x IN [1] WHERE EXISTS { MATCH (x)-->() }]",
            "variable `x` is a integer, not a node",
        ),
    ] {
        let e = query(&snap, text, &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains(why), "{text}: {e}");
    }
}

/// A random expression in parentheses, written with every parenthesis (first) and with only those
/// that the documented precedence of the operators needs, and how tightly the latter binds.
fn random_expression(rng: &mut Rng, depth: u32) -> (String, String, u32) {
    const ATOM: u32 = 10;
    if depth == 0 || rng.below(6) == 0 {
        let atom = *rng.pick(&[
            "0",
            "1",
            "2",
            "3",
            "2.5",
            "true",
            "false",
            "null",
            "'a'",
            "'ab'",
            "[1, 2]",
            "[]",
            "n.k",
            "n.l",
            "size('ab')",
        ]);
        return (atom.to_string(), atom.to_string(), ATOM);
    }
    // (text before the first operand, between the operands, after the last; precedence, the least
    // of the first operand and of the second)
    let forms: [(&str, &str, &str, u32, u32, u32); 22] = [
        ("", " OR ", "", 0, 0, 1),
        ("", " XOR ", "", 1, 1, 2),
        ("", " AND ", "", 2, 2, 3),
        ("NOT ", "", "", 3, 3, 0),
        ("", " = ", "", 4, 5, 5),
        ("", " <> ", "", 4, 5, 5),
        ("", " < ", "", 4, 5, 5),
        ("", " >= ", "", 4, 5, 5),
        ("", " IN ", "", 5, 5, 6),
        ("", " STARTS WITH ", "", 5, 5, 6),
        ("", " CONTAINS ", "", 5, 5, 6),
        ("", "", " IS NULL", 5, 5, 0),
        ("", "", " IS NOT NULL", 5, 5, 0),
        ("", " + ", "", 6, 6, 7),
        ("", " - ", "", 6, 6, 7),
        ("", " * ", "", 7, 7, 8),
        ("", " / ", "", 7, 7, 8),
        ("", " % ", "", 7, 7, 8),
        ("", " ^ ", "", 8, 8, 9),
        ("- ", "", "", 9, 9, 0),
        ("", "[", "]", ATOM, ATOM, 0),
        // `[x IN ...` starts a comprehension.
        ("[", ", ", "]", ATOM, 6, 0),
    ];
    let (before, between, after, level, first, second) = *rng.pick(&forms);
    let mut operand = |least: u32| {
        let (full, bare, level) = random_expression(rng, depth - 1);
        let bare = if level < least {
            format!("({bare})")
        } else {
            bare
        };
        (full, bare)
    };
    let (full, bare) = operand(first);
    let (mut full, mut bare) = (format!("({before}{full}"), format!("{before}{bare}"));
    if !between.is_empty() {
        let (f, b) = operand(second);
        full += &format!("{between}{f}");
        bare += &format!("{between}{b}");
    }
    (format!("{full}{after})"), format!("{bare}{after}"), level)
}

#[test]
fn operators_bind_as_documented() {
    let mut g = Graph::directed();
    g.add_node_with_attrs(
        "n",
        [("k", Value::Int(2)), ("l", Value::from(vec![s("a")]))],
    )
    .unwrap();
    let snap = g.commit("");
    let ask = |e: &str| match query(
        &snap,
        &format!("MATCH (n) RETURN {e} AS x"),
        &BTreeMap::new(),
    ) {
        Ok(r) => format!("{:?}", r.rows),
        Err(e) => e.to_string(),
    };
    let mut rng = Rng::new(20261226);
    let (mut values, mut errors) = (0, 0);
    for _ in 0..4_000 {
        let (full, bare, _) = random_expression(&mut rng, 4);
        let got = ask(&full);
        assert_eq!(ask(&bare), got, "{bare} is not {full}");
        if got.starts_with("[[") {
            values += 1;
        } else {
            errors += 1;
        }
        // The same condition, checked conjunct by conjunct.
        let keeps = |e: &str| {
            query(
                &snap,
                &format!("MATCH (n) WHERE {e} RETURN 1 AS x"),
                &BTreeMap::new(),
            )
            .map(|r| r.rows.len())
            .map_err(|e| e.to_string())
        };
        assert_eq!(
            keeps(&bare),
            keeps(&full),
            "WHERE {bare} is not WHERE {full}"
        );
    }
    assert!(
        values > 1_000 && errors > 500,
        "{values} values, {errors} errors"
    );
    // Arithmetic cannot follow what binds weaker, and a pattern predicate ends where no further
    // relationship starts.
    for (text, at) in [
        ("RETURN n.k IS NULL + 1", 19),
        ("RETURN n.k IS NOT NULL * 2", 23),
        ("RETURN n.k = NOT true", 13),
        ("RETURN n.k IN NOT [true]", 14),
    ] {
        match query(&snap, &format!("MATCH (n) {text}"), &BTreeMap::new()) {
            Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, 10 + at, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    let r = run(&snap, "MATCH (n) WHERE (n)-->() < true RETURN n.k");
    assert_eq!(r.rows, [[Value::Int(2)]]);
    // A chain of comparisons is its neighbors joined by AND.
    for _ in 0..1_000 {
        let n = 2 + rng.below(4) as usize;
        let operands: Vec<String> = (0..n)
            .map(|_| {
                rng.pick(&["1", "2", "2.0", "3", "null", "n.k", "'a'", "n.k + 1"])
                    .to_string()
            })
            .collect();
        let ops: Vec<&str> = (1..n)
            .map(|_| *rng.pick(&["<", "<=", ">", ">=", "=", "<>"]))
            .collect();
        let mut chain = operands[0].clone();
        let mut joined = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            chain += &format!(" {op} {}", operands[i + 1]);
            joined.push(format!("({} {op} {})", operands[i], operands[i + 1]));
        }
        assert_eq!(ask(&chain), ask(&joined.join(" AND ")), "{chain}");
    }
}

/// Runs `f` on a thread whose stack is as small as the ones statements meet: Windows gives a main
/// thread 1 MiB, and so has WebAssembly. A debug build keeps every temporary of a function on
/// the stack and takes about three times as much.
fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
    let mib = if cfg!(debug_assertions) { 3 } else { 1 };
    small_stack(mib).spawn(f).unwrap().join().unwrap();
}

/// A graph with the edge a -> b.
fn one_edge() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.commit("")
}

/// `inner` inside `n` levels of `open ... close`.
fn nest(open: &str, inner: &str, close: &str, n: usize) -> String {
    format!("{}{inner}{}", open.repeat(n), close.repeat(n))
}

#[test]
fn statements_nest_at_most_128_levels() {
    on_a_small_stack(|| {
        let snap = one_edge();
        let int = |k: i64| Some(Value::Int(k));
        let yes = Some(Value::Bool(true));
        let list = |n: usize| {
            let wrap = |v: Value, _| Value::from(vec![v]);
            Some((0..n).fold(Value::Int(1), wrap))
        };
        // Every kind of nesting: what comes before it, one level of it around `inner`, how many
        // levels fit (fewer where `inner` or the level itself nests once more), and the value.
        let cases = [
            ("RETURN ", "(", "1", ")", 128, int(1)),
            ("RETURN ", "[", "1", "]", 128, list(128)),
            ("RETURN ", "{a: ", "1", "}", 128, None),
            ("RETURN ", "[1][", "0", "]", 127, Some(Value::Null)),
            ("RETURN ", "[0, 1][", "1", "..]", 127, None),
            ("RETURN ", "abs(", "-1", ")", 128, int(1)),
            ("RETURN ", "coalesce(null, ", "1", ")", 128, int(1)),
            ("RETURN ", "size([", "1", "])", 64, int(1)),
            ("RETURN ", "NOT ", "true", "", 128, yes.clone()),
            ("RETURN ", "- ", "$one", "", 128, int(1)),
            ("RETURN ", "+ ", "$one", "", 128, int(1)),
            ("RETURN ", "CASE WHEN true THEN ", "1", " END", 128, int(1)),
            ("RETURN ", "CASE ", "1", " WHEN 1 THEN 1 END", 128, int(1)),
            ("RETURN ", "[x IN [1] | ", "1", "]", 127, list(127)),
            ("RETURN ", "size([x IN ", "[1]", " | x])", 63, None),
            (
                "RETURN ",
                "all(x IN [1] WHERE ",
                "true",
                ")",
                127,
                yes.clone(),
            ),
            ("RETURN ", "exists(", "1", ")", 128, yes.clone()),
            ("RETURN ", "EXISTS { RETURN ", "1", " }", 128, yes.clone()),
            (
                "RETURN ",
                "EXISTS { MATCH (n)-->(m) WHERE ",
                "true",
                " }",
                128,
                yes.clone(),
            ),
            (
                "RETURN ",
                "EXISTS { MATCH (n) WITH n ORDER BY n WHERE ",
                "true",
                " }",
                128,
                yes.clone(),
            ),
            (
                "MATCH (a) RETURN ",
                "exists((a {k: ",
                "1",
                "})-->())",
                128,
                None,
            ),
            // Operators of every precedence at every level, also around the constructs that take
            // the most stack.
            (
                "RETURN ",
                "false OR false XOR true AND true = 1 IN [1, 2] + 1 * CASE WHEN ",
                "true",
                " THEN 1 END",
                128,
                yes.clone(),
            ),
            (
                "RETURN ",
                "false OR false XOR true AND true = 1 IN [1, 2] + 1 * \
                 EXISTS { MATCH (n)-[{k: ",
                "1",
                "}]->() }",
                128,
                None,
            ),
            (
                "RETURN ",
                "false OR false XOR true AND true = 1 IN [1, 2] + 1 * \
                 EXISTS { MATCH (n) WITH n ORDER BY n WHERE ",
                "true",
                " }",
                128,
                None,
            ),
            (
                "RETURN ",
                "EXISTS { MATCH (n) WHERE NOT false XOR ",
                "true",
                " }",
                127,
                None,
            ),
            (
                "RETURN ",
                "false OR false XOR true AND true = 1 IN [1, 2] + 1 * [()-[{k: ",
                "1",
                "}]->() | 1]",
                128,
                None,
            ),
            ("RETURN ", "[()-[{k: ", "1", "}]->() | 1]", 128, None),
            ("RETURN ", "[()-->() | ", "1", "]", 128, None),
            (
                "WITH $one AS m RETURN 1 IN [m] AND ",
                "(true = ",
                "true",
                ")",
                128,
                yes,
            ),
            ("RETURN ", "1 + (", "1", ")", 128, int(129)),
        ];
        for (before, open, inner, close, levels, value) in cases {
            let ask = |n: usize| {
                let text = format!("{before}{}", nest(open, inner, close, n));
                let params = BTreeMap::from([("one".to_string(), Value::Int(1))]);
                query(&snap, &text, &params)
            };
            match ask(levels) {
                Ok(r) => {
                    if let Some(v) = &value {
                        assert_eq!(r.rows[0][0], *v, "{levels} x {open}");
                    }
                }
                // Valid text whose values do not fit the operators is an error of its own.
                Err(Error::InvalidArgument(_)) if value.is_none() => {}
                Err(e) => panic!("{levels} x {open}: {e}"),
            }
            for n in [levels + 1, 5_000, 100_000] {
                match ask(n) {
                    Err(Error::QuerySyntax { message, position }) => {
                        assert_eq!(message, "nested more than 128 levels deep", "{n} x {open}");
                        // Within the level that is one too many.
                        let level = before.len() + open.len() * (levels + 1);
                        assert!(
                            position.abs_diff(level) < 2 * open.len(),
                            "{n} x {open}: position {position}, level {level}"
                        );
                    }
                    other => panic!("{n} x {open}: {other:?}"),
                }
            }
        }
        // Operators after their operand nest it: `m.k.k` is `k(k(m))`. The position is the
        // operator's.
        for (after, first) in [
            (".k", 0),
            ("[0]", 0),
            ("[..]", 0),
            (" IS NULL", 1),
            (":A.k", 0),
        ] {
            let ask = |n: usize| {
                let text = format!("WITH null AS m RETURN m{}", after.repeat(n));
                query(&snap, &text, &BTreeMap::new())
            };
            let per = if after == ":A.k" { 2 } else { 1 };
            assert_eq!(ask(128 / per).unwrap().rows.len(), 1, "{after}");
            for n in [128 / per + 1, 100_000] {
                match ask(n) {
                    Err(Error::QuerySyntax { position, .. }) => {
                        assert_eq!(position, 23 + after.len() * (128 / per) + first, "{after}");
                    }
                    other => panic!("{n} x {after}: {other:?}"),
                }
            }
        }
        // They count together with what is around their operand and within it.
        for (inside, ok) in [(64, true), (65, false)] {
            let text = format!("RETURN {}", nest("(", "null", ").k", inside));
            assert_eq!(
                query(&snap, &text, &BTreeMap::new()).is_ok(),
                ok,
                "{inside}"
            );
        }
        // FOREACH in FOREACH, and property maps of patterns to match and to create.
        for (levels, ok) in [(127, true), (128, false), (5_000, false)] {
            let mut text = String::new();
            for i in 0..levels {
                text += &format!("FOREACH (x{i} IN [1] | ");
            }
            text += &format!("CREATE ({{k: x0}}){}", ")".repeat(levels));
            let mut g = snap.branch();
            let done = execute(&mut g, &text, &BTreeMap::new());
            assert_eq!(done.is_ok(), ok, "{levels}: {done:?}");
            assert_eq!(g.node_count(), if ok { 3 } else { 2 });
            let plan = explain(&snap, &text, &BTreeMap::new());
            assert_eq!(plan.is_ok(), ok, "{levels}");
        }
        // The targets of DELETE, whose form is looked at before the statement runs.
        for (open, inner, close, levels) in [
            ("[", "n", "]", 128),
            ("coalesce(null, ", "n", ")", 128),
            ("CASE WHEN true THEN ", "n", " ELSE 1 END", 128),
            ("[x IN ", "[n]", " WHERE true]", 127),
            ("([1] + ", "[n]", ")[1..]", 63),
            ("head([", "n", ", 1])", 64),
        ] {
            for (levels, ok) in [(levels, true), (levels + 1, false)] {
                let target = nest(open, inner, close, levels);
                let text = format!("MATCH (n {{k: 1}}) DETACH DELETE {target}");
                let mut g = snap.branch();
                g.set_node_attr("a", "k", 1).unwrap();
                let done = execute(&mut g, &text, &BTreeMap::new());
                assert_eq!(done.is_ok(), ok, "{levels} x {open}: {done:?}");
                assert_eq!(g.node_count(), if ok { 1 } else { 2 }, "{levels} x {open}");
            }
        }
    });
}

#[test]
fn chains_of_any_length_run_on_a_small_stack() {
    on_a_small_stack(|| {
        let snap = one_edge();
        let value = |text: String| run(&snap, &text).rows[0][0].clone();
        let n = 100_000;
        let join = |op: &str, x: &str| vec![x; n].join(op);
        assert_eq!(
            value(format!("RETURN {}", join(" + ", "1"))),
            Value::Int(n as i64)
        );
        assert_eq!(
            value(format!("RETURN {}", join(" * ", "-1"))),
            Value::Int(1)
        );
        assert_eq!(
            value(format!("RETURN {}", join(" AND ", "true"))),
            Value::Bool(true)
        );
        assert_eq!(
            value(format!("RETURN {}", join(" OR ", "false"))),
            Value::Bool(false)
        );
        assert_eq!(
            value(format!("RETURN {}", join(" XOR ", "true"))),
            Value::Bool(false)
        );
        assert_eq!(
            value(format!("RETURN {}", join(" = ", "1"))),
            Value::Bool(true)
        );
        assert_eq!(
            value(format!("RETURN true{}", " IN [true, false]".repeat(n))),
            Value::Bool(true)
        );
        let ascending: Vec<String> = (0..n).map(|i| i.to_string()).collect();
        assert_eq!(
            value(format!("RETURN {} < 5", ascending.join(" < "))),
            Value::Bool(false)
        );
        // Operators of every precedence in one long chain, against the same fold in Rust.
        let mut rng = Rng::new(438);
        let (mut text, mut sum, mut term) = ("RETURN 1".to_string(), 0i64, 1i64);
        for _ in 0..n {
            let k = 1 + rng.below(9) as i64;
            match rng.below(4) {
                0 => {
                    text += &format!(" * {k} % 1000");
                    term = term * k % 1000;
                }
                1 => {
                    text += &format!(" / {k}");
                    term /= k;
                }
                2 => {
                    text += &format!(" - {k}");
                    sum += std::mem::replace(&mut term, -k);
                }
                _ => {
                    text += &format!(" + {k}");
                    sum += std::mem::replace(&mut term, k);
                }
            }
        }
        // (`- k * j` is `- (k * j)`, and the fold carries the sign in the term, which gives the
        // same for products, quotients truncated toward zero and remainders.)
        assert_eq!(value(text), Value::Int(sum + term));
        // As a condition, every conjunct for every row.
        let conjuncts = join(" AND ", "id(a) < id(b) < 'c'");
        assert_eq!(
            run(
                &snap,
                &format!("MATCH (a), (b) WHERE {conjuncts} RETURN a, b")
            )
            .rows,
            [vec![s("a"), s("b")]]
        );
        // Clauses, patterns in a clause, and steps in a pattern.
        let many = 20_000;
        assert_eq!(
            value(format!("MATCH (a){} RETURN a", ", (a)".repeat(many))),
            s("a")
        );
        assert_eq!(
            value(format!(
                "MATCH (a) {}RETURN count(*)",
                "MATCH (a) ".repeat(many)
            )),
            Value::Int(2)
        );
        assert_eq!(
            value(format!(
                "MATCH (b) WHERE id(b) = 'b' {}RETURN b",
                "OPTIONAL MATCH (b)-->() ".repeat(many)
            )),
            s("b")
        );
        let unwinds: String = (0..many)
            .map(|i| format!("UNWIND [{i}] AS x{i} "))
            .collect();
        assert_eq!(
            value(format!("{unwinds}RETURN x0 + x{}", many - 1)),
            Value::Int(many as i64 - 1)
        );
        assert_eq!(
            value(format!(
                "WITH 1 AS x {}RETURN x",
                "WITH x + 1 AS x ".repeat(many)
            )),
            Value::Int(many as i64 + 1)
        );
        assert_eq!(
            run(
                &snap,
                &format!("RETURN 1 AS x{}", " UNION ALL RETURN 1 AS x".repeat(many))
            )
            .rows
            .len(),
            many + 1
        );
        let steps = 2_000;
        let ids: Vec<String> = (0..=steps).map(|i| format!("v{i:05}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let path = g.commit("");
        assert_eq!(
            run(
                &path,
                &format!("MATCH (a){}-->(b) RETURN a, b", "-->()".repeat(steps - 1))
            )
            .rows,
            [vec![s("v00000"), s(&ids[steps])]]
        );
        // Statements that write.
        let creates: String = (0..many)
            .map(|i| format!("CREATE (n{i} {{k: {i}}}) "))
            .collect();
        let mut g = Graph::directed();
        let r = execute(&mut g, &creates, &BTreeMap::new()).unwrap();
        assert_eq!(r.counters.nodes_created, many as u64);
    });
}

#[test]
fn clauses_that_name_their_nodes_are_planned_in_linear_time() {
    on_a_small_stack(|| {
        assert!(grows_linearly(2_500, &|n| {
            let merges: String = (0..n)
                .map(|i| format!("MERGE (n{i}:N {{k: {i}}}) "))
                .collect();
            let start = std::time::Instant::now();
            let r = execute(&mut Graph::directed(), &merges, &BTreeMap::new()).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(r.counters.nodes_created, n as u64);
            elapsed
        }));
    });
}

#[test]
fn values_nest_at_most_128_levels() {
    on_a_small_stack(|| {
        let snap = Graph::directed().commit("");
        // Clauses that wrap a value once more each time, in every way that builds a list or map.
        for (wrap, levels) in [
            ("WITH [x] AS x ", 128),
            ("WITH {k: x} AS x ", 128),
            ("WITH collect(x) AS x ", 128),
            ("WITH [] + {k: x} AS x ", 64),
            ("WITH {k: x} + [] AS x ", 64),
            ("WITH [y IN [1] | x] AS x ", 128),
        ] {
            let ask = |n: usize| {
                let text = format!("WITH 1 AS x {}RETURN x", wrap.repeat(n));
                query(&snap, &text, &BTreeMap::new())
            };
            assert_eq!(ask(levels).unwrap().rows[0][0].depth(), 128, "{wrap}");
            for n in [levels + 1, 20_000] {
                match ask(n) {
                    Err(Error::InvalidArgument(m)) => {
                        assert!(m.contains("may nest at most 128 levels"), "{m}");
                    }
                    other => panic!("{n} x {wrap}: {other:?}"),
                }
            }
        }
        // Parameters may be built without a statement.
        let deep = (0..100_000).fold(Value::Int(1), |v, _| Value::from(vec![v]));
        let params = BTreeMap::from([("deep".to_string(), deep)]);
        assert!(matches!(
            query(&snap, "RETURN 1", &params),
            Err(Error::InvalidArgument(m)) if m.contains("$deep is nested more than 128 levels")
        ));
        assert!(execute(&mut snap.branch(), "RETURN 1", &params).is_err());
    });
}

/// A parameter may be given by the name that the statement writes, as in SPARQL.
#[test]
fn a_parameter_is_named_with_its_sign_or_without() {
    let snap = one_edge();
    let text = "RETURN $a + $b AS sum";
    let of = |names: &[&str]| -> BTreeMap<String, Value> {
        let named = names.iter().map(|n| (n.to_string(), Value::Int(2)));
        named.collect()
    };
    let expected = run(&snap, "RETURN 4 AS sum");
    let (bare, signed, twice) = (of(&["a", "b"]), of(&["$a", "b"]), of(&["$a", "a", "b"]));
    assert_eq!(query(&snap, text, &signed).unwrap(), expected);
    let done = execute(&mut snap.branch(), text, &signed).unwrap();
    assert_eq!(done.rows, expected.rows);
    assert_eq!(explain(&snap, text, &signed).unwrap().steps.len(), 1);
    assert_eq!(column_kinds(text, &signed).unwrap().len(), 1);
    let build = |params| StandingQuery::build(&snap, text, params).unwrap();
    let standing = build(&signed);
    assert_eq!(standing.params(), &bare);
    assert!(standing.changes(&build(&bare)).unwrap().added.is_empty());
    // With two signs, the names of a standing query would mean something else when they are given again.
    for (wrong, message) in [
        (twice, "parameter $a is bound twice"),
        (of(&["$$a", "a", "b"]), "$$a is not the name of a parameter"),
    ] {
        for e in [
            query(&snap, text, &wrong).unwrap_err(),
            execute(&mut snap.branch(), text, &wrong).unwrap_err(),
            explain(&snap, text, &wrong).unwrap_err(),
            StandingQuery::build(&snap, text, &wrong).unwrap_err(),
        ] {
            assert!(e.to_string().contains(message), "{e}");
        }
    }
}

/// These took twice as long with every level: an operand between two comparisons was copied and
/// evaluated twice, and a parenthesis was parsed as a pattern first and then again as an
/// expression.
#[test]
fn nesting_costs_no_more_than_its_length() {
    on_a_small_stack(|| {
        let snap = one_edge();
        let chain = nest("0 < (", "1", ") + 1 < 3", 60).replace(") + 1 < 3", ") < 2");
        let r = query(&snap, &format!("RETURN {chain}"), &BTreeMap::new()).unwrap();
        // 0 < true is null, and so is everything around it.
        assert_eq!(r.rows, [vec![Value::Null]]);
        let sums = nest("0 < 1 + size([", "1", "]) < 3", 60);
        assert_eq!(
            run(&snap, &format!("RETURN {sums}")).rows,
            [vec![Value::Bool(true)]]
        );
        let maps = nest("({k: ", "1", "})", 64);
        assert_eq!(run(&snap, &format!("RETURN {maps}")).rows[0][0].depth(), 64);
        let maps = nest("(a {k: ", "1", "})", 120);
        assert!(
            query(
                &snap,
                &format!("MATCH (a) WHERE {maps} RETURN a"),
                &BTreeMap::new()
            )
            .is_err()
        );
    });
}

/// Every function that takes texts, numbers or a percentile, against the values that the standard
/// library or the definition gives.
#[test]
fn functions_of_texts_and_numbers() {
    let snap = Graph::directed().commit("empty");
    let value = |x: &str| run(&snap, &format!("RETURN {x} AS x")).rows[0][0].clone();
    let list = |items: &[&str]| Value::from(items.iter().map(|x| s(x)).collect::<Vec<_>>());
    for (text, expected) in [
        // Positions count characters: these are of 1, 2, 3 and 4 bytes.
        ("substring('aéあ😀z', 1)", s("éあ😀z")),
        ("substring('aéあ😀z', 1, 2)", s("éあ")),
        ("substring('aéあ😀z', 3, 9223372036854775807)", s("😀z")),
        ("substring('abc', 3)", s("")),
        ("substring('abc', 9, 1)", s("")),
        ("left('aéあ😀z', 3)", s("aéあ")),
        ("left('abc', 9)", s("abc")),
        ("right('aéあ😀z', 2)", s("😀z")),
        ("right('abc', 0) + right('abc', 9)", s("abc")),
        ("replace('banana', 'an', 'AN')", s("bANANa")),
        ("replace('aaa', 'aa', 'b')", s("ba")),
        ("replace('ab', '', '-')", s("-a-b-")),
        ("split('one1two', '1')", list(&["one", "two"])),
        ("split(',a,,b,', ',')", list(&["", "a", "", "b", ""])),
        ("split('aé', '')", list(&["a", "é"])),
        ("split('', ',') + split('', '')", list(&["", ""])),
        ("ltrim(' \t a ') + '|' + rtrim(' a\n ')", s("a | a")),
        ("reverse('aé😀')", s("😀éa")),
        ("toBoolean(' TRUE ')", Value::Bool(true)),
        ("toBoolean('False')", Value::Bool(false)),
        ("toBoolean('yes')", Value::Null),
        ("toBoolean(0)", Value::Bool(false)),
        ("toBoolean(-7)", Value::Bool(true)),
        ("log10(1000)", Value::Float(3.0)),
        ("pi()", Value::Float(std::f64::consts::PI)),
        ("e()", Value::Float(std::f64::consts::E)),
        ("degrees(pi())", Value::Float(180.0)),
        ("radians(180)", Value::Float(std::f64::consts::PI)),
        ("cos(0)", Value::Float(1.0)),
        ("cot(0.0)", Value::Float(f64::INFINITY)),
        ("atan2(-1, -1) * 4 / 3", Value::Float(-std::f64::consts::PI)),
    ] {
        assert_eq!(value(text), expected, "{text}");
    }
    let close = |x: Value, y: f64| {
        let x = x.as_f64().unwrap();
        assert!((x - y).abs() <= 1e-15 * y.abs().max(1.0), "{x} {y}");
    };
    for x in [-0.9_f64, -0.3, 0.0, 0.2, 0.7] {
        for (name, y) in [
            ("sin", x.sin()),
            ("cos", x.cos()),
            ("tan", x.tan()),
            ("asin", x.asin()),
            ("acos", x.acos()),
            ("atan", x.atan()),
            ("haversin", (1.0 - x.cos()) / 2.0),
        ] {
            close(value(&format!("{name}({x:?})")), y);
        }
    }
    for call in [
        "substring(null, -1)",
        "substring('a', null)",
        "substring('a', 0, null)",
        "left('a', null)",
        "right(null, 1)",
        "replace('a', 'a', null)",
        "split('a', null)",
        "ltrim(null)",
        "toBoolean(null)",
        "atan2(1, null)",
        "sin(null)",
        "log10(null)",
    ] {
        assert_eq!(value(call), Value::Null, "{call}");
    }
    for (call, message) in [
        (
            "substring('a', -1)",
            "substring() needs a number from 0, got -1",
        ),
        (
            "substring('a', 0, -1)",
            "substring() needs a number from 0, got -1",
        ),
        ("left('a', -1)", "left() needs a number from 0, got -1"),
        ("right('a', 1.0)", "right() needs an integer, got a float"),
        ("left(1, 1)", "left() needs a string, got a integer"),
        (
            "replace('a', 'a', 1)",
            "replace() needs a string, got a integer",
        ),
        ("split(['a'], 'a')", "split() needs a string, got a list"),
        ("sin('0')", "sin() needs a number, got a string"),
        ("atan2(1, true)", "atan2() needs a number, got a boolean"),
        ("toBoolean(1.0)", "toBoolean() cannot convert a float"),
        (
            "substring('a')",
            "substring() takes 2 or 3 arguments, got 1",
        ),
        ("replace('a', 'b')", "replace() takes 3 arguments, got 2"),
        ("left('a')", "left() takes 2 arguments, got 1"),
        ("pi(1)", "pi() takes no argument, got 1"),
        (
            "percentileDisc(1)",
            "percentiledisc() takes 2 arguments, got 1",
        ),
        ("stDev(1, 2)", "stdev() takes 1 argument, got 2"),
        (
            "percentileCont(1, 1.5)",
            "percentilecont() needs a percentile between 0 and 1, got 1.5",
        ),
        (
            "percentileDisc(1, 'a')",
            "percentiledisc() needs a percentile between 0 and 1, got a string",
        ),
        (
            "percentileDisc('a', 1)",
            "percentiledisc() needs numbers, got a string",
        ),
        ("stDevP('a')", "stdevp() needs numbers, got a string"),
    ] {
        let e = query(&snap, &format!("RETURN {call} AS x"), &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains(message), "{call}: {e}");
    }
}

/// Deviations and percentiles against their definitions, with fractions; the order of the rows
/// does not matter.
#[test]
fn deviations_and_percentiles_follow_their_definitions() {
    let snap = Graph::directed().commit("empty");
    let mut rng = Rng::new(839);
    for round in 0..200 {
        let mut values: Vec<Value> = (0..rng.below(9))
            .map(|_| match rng.below(3) {
                0 => Value::Int(rng.below(20) as i64 - 10),
                1 => Value::Int(i64::MAX - rng.below(5) as i64),
                _ => Value::Float((rng.below(2001) as f64 - 1000.0) / 7.0),
            })
            .collect();
        let place = f64::from(rng.below(21) as u32) / 20.0;
        let text = "UNWIND $xs + [null] AS x RETURN stDev(x), stDevP(x), \
                    percentileDisc(x, $p), percentileCont(x, $p)";
        let ask = |xs: &[Value]| {
            let params = [("xs", Value::from(xs.to_vec())), ("p", Value::Float(place))];
            with(&snap, text, &params).rows[0].clone()
        };
        let got = ask(&values);
        let exact = |v: &Value| match v {
            Value::Int(i) => Rational::from_integer(BigInt::from(i128::from(*i))),
            v => Rational::from_f64(v.as_f64().unwrap()).unwrap(),
        };
        values.sort_by_key(|v| exact(v));
        assert_eq!(
            format!("{got:?}"),
            format!("{:?}", ask(&values)),
            "round {round}"
        );
        let n = values.len();
        if n == 0 {
            assert_eq!(got, [0.0.into(), 0.0.into(), Value::Null, Value::Null]);
            continue;
        }
        let whole = |n: usize| Rational::from_integer(BigInt::from(n));
        let xs: Vec<_> = values.iter().map(exact).collect();
        let sum = xs.iter().fold(Rational::zero(), |a, x| &a + x);
        let mean = &sum / &whole(n);
        let squares = xs.iter().fold(Rational::zero(), |a, x| {
            let d = x - &mean;
            &a + &(&d * &d)
        });
        for (got, freedom) in [(&got[0], 1), (&got[1], 0)] {
            let got = got.as_f64().unwrap();
            if squares.is_zero() {
                assert_eq!(got, 0.0);
                continue;
            }
            let variance = &squares / &whole(n - freedom);
            let root = Rational::from_f64(got).unwrap();
            assert!(root.is_positive());
            for neighbor in [got.next_down(), got.next_up()] {
                let mid = (&root + &Rational::from_f64(neighbor).unwrap()) / whole(2);
                let square = &mid * &mid;
                if variance == square {
                    assert_eq!(got.to_bits() & 1, 0);
                } else {
                    assert_eq!(neighbor < got, square < variance, "{values:?}: {got}");
                }
            }
        }
        // The smallest value that at least this part of all values does not exceed.
        let p = Rational::from_f64(place).unwrap();
        let disc = (0..n).find(|i| whole(i + 1) / whole(n) >= p).unwrap();
        assert_eq!(exact(&got[2]), xs[disc]);
        let at = p * whole(n - 1);
        let low = (0..n).rfind(|&i| whole(i) <= at).unwrap();
        let high = (0..n).find(|&i| whole(i) >= at).unwrap();
        let want = (&xs[high] - &xs[low]) * (at - whole(low)) + &xs[low];
        assert_eq!(got[3].as_f64(), Some(want.to_f64()));
    }
    let one = |text: &str| run(&snap, text).rows[0][0].clone();
    // Neither squares nor sums leave the range of floats on the way.
    let far = one("UNWIND [1e200, 3e200] AS x RETURN stDevP(x)")
        .as_f64()
        .unwrap();
    assert!((far / 1e200 - 1.0).abs() < 1e-15);
    let near = one("UNWIND [1e-200, 3e-200] AS x RETURN stDevP(x)")
        .as_f64()
        .unwrap();
    assert!((near / 1e-200 - 1.0).abs() < 1e-15);
    assert_eq!(
        one("UNWIND [1, 1, 3] AS x RETURN stDevP(DISTINCT x)"),
        Value::Float(1.0)
    );
    assert_eq!(
        one("UNWIND [1, 2] AS x RETURN percentileDisc(x, null)"),
        Value::Null
    );
    assert_eq!(
        one("UNWIND [] AS x RETURN percentileDisc(x, 7)"),
        Value::Null
    );
    let e = query(
        &snap,
        "UNWIND [0.1, 0.2] AS x RETURN percentileCont(x, x)",
        &BTreeMap::new(),
    );
    assert!(
        e.unwrap_err()
            .to_string()
            .contains("the same percentile for every row")
    );
}

#[test]
fn powers_and_the_spellings_of_numbers() {
    let snap = Graph::directed().commit("empty");
    let float = Value::Float;
    for (text, expected) in [
        ("2 ^ 10", float(1024.0)),
        ("2 ^ 3 ^ 2", float(64.0)),
        ("-3 ^ 2", float(9.0)),
        ("-(3 ^ 2)", float(-9.0)),
        ("2 ^ -1", float(0.5)),
        ("2 * 3 ^ 2 % 5", float(3.0)),
        ("(-8) ^ 3 + 0.5", float(-511.5)),
        ("0 ^ 0", float(1.0)),
        ("0 ^ -1", float(f64::INFINITY)),
        ("2 ^ 1024", float(f64::INFINITY)),
        ("null ^ 2", Value::Null),
        ("2 ^ null", Value::Null),
        (".5", float(0.5)),
        ("-.25e1", float(-2.5)),
        ("1 +.5", float(1.5)),
        ("[1, 2, 3][1..2]", Value::from(vec![Value::Int(2)])),
        ("[.5, 2][0]", float(0.5)),
        ("1e3", float(1000.0)),
        ("0x1F", Value::Int(31)),
        ("0XaF", Value::Int(175)),
        ("-0x1F", Value::Int(-31)),
        ("0o17", Value::Int(15)),
        ("0x7FFFFFFFFFFFFFFF", Value::Int(i64::MAX)),
        ("-0x8000000000000000", Value::Int(i64::MIN)),
        ("-0o1000000000000000000000", Value::Int(i64::MIN)),
        ("007", Value::Int(7)),
    ] {
        let got = run(&snap, &format!("RETURN {text} AS x")).rows[0][0].clone();
        assert_eq!(got, expected, "{text}");
    }
    let nan = run(&snap, "RETURN (-8) ^ .5 AS x").rows[0][0].clone();
    assert!(nan.as_f64().unwrap().is_nan());
    for (text, why) in [
        ("0x", "malformed number"),
        ("0o", "malformed number"),
        ("0o18", "malformed number"),
        ("0x1G", "malformed number"),
        ("0x_1", "malformed number"),
        ("10x1", "malformed number"),
        ("0x8000000000000000", "outside the 64-bit range"),
        ("-0x8000000000000001", "outside the 64-bit range"),
        ("0x10000000000000000", "outside the 64-bit range"),
        ("'a' ^ 2", "cannot apply Pow to a string and a integer"),
        ("[1] ^ 2", "cannot apply Pow to a list and a integer"),
        ("2 ^", "expected an expression"),
    ] {
        let e = query(&snap, &format!("RETURN {text} AS x"), &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains(why), "{text}: {e}");
    }
}

#[test]
fn types_of_relationships_are_tested_like_labels() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("a", "c", 1), ("a", "d", 1)])
        .unwrap();
    g.set_edge_attr("a", "b", "type", "KNOWS").unwrap();
    g.set_edge_attr("a", "c", "type", "LIKES").unwrap();
    let snap = g.commit("typed");
    let ends = |test: &str| -> Vec<String> {
        let text = format!("MATCH (x)-[r]->(y) WHERE {test} RETURN y ORDER BY y");
        let rows = run(&snap, &text).rows;
        rows.iter().map(|row| row[0].to_string()).collect()
    };
    assert_eq!(ends("r:KNOWS"), ends("type(r) = 'KNOWS'"));
    assert_eq!(ends("r:KNOWS").len(), 1);
    assert_eq!(ends("NOT r:KNOWS").len(), 2);
    assert_eq!(ends("r:KNOWS OR r:LIKES").len(), 2);
    assert_eq!(ends("r:KNOWS:LIKES").len(), 0);
    assert_eq!(ends("y:KNOWS").len(), 0);
    let text = "MATCH (x) OPTIONAL MATCH (x)-[r]->() RETURN DISTINCT x, r:KNOWS AS k ORDER BY x, k";
    let k: Vec<Value> = run(&snap, text).rows.iter().map(|r| r[1].clone()).collect();
    let (yes, no) = (Value::Bool(true), Value::Bool(false));
    assert_eq!(k, [no, yes, Value::Null, Value::Null, Value::Null]);
    let e = query(&snap, "WITH 1 AS r RETURN r:KNOWS AS x", &BTreeMap::new()).unwrap_err();
    assert!(
        e.to_string()
            .contains("needs a node or a relationship, got a integer")
    );
}

/// Cities with every tenth one a port, in a ring with chords.
fn cities() -> Snapshot {
    let mut g = Graph::directed();
    let id = |i: i64| format!("c{:02}", i % 100);
    for i in 0..100 {
        let label = if i % 10 == 0 { "Port" } else { "City" };
        let name = s(&format!("N{i}"));
        g.add_node_with_attrs(
            &id(i),
            [("label", s(label)), ("pop", Value::Int(i)), ("name", name)],
        )
        .unwrap();
    }
    for i in 0..100 {
        g.add_edge(&id(i), &id(i + 1), 1).unwrap();
        g.add_edge(&id(i), &id(i + 7), 1).unwrap();
    }
    g.commit("cities")
}

#[test]
fn plans_show_every_kind_of_lookup() {
    let snap = cities();
    let params = BTreeMap::from([("ids".to_string(), Value::from(vec![s("c03"), s("c04")]))]);
    // (statement, access of the last start, what it says, candidates)
    for (text, access, lookup, estimate) in [
        ("MATCH (a) RETURN a", "all nodes", "all nodes", Some(100)),
        (
            "MATCH (a) WHERE id(a) = 'c05' RETURN a",
            "id",
            "id = \"c05\"",
            Some(1),
        ),
        (
            "MATCH (a) WHERE id(a) IN $ids RETURN a",
            "id",
            "id IN [\"c03\", \"c04\"]",
            Some(2),
        ),
        ("MATCH (a:Port) RETURN a", "label", "label Port", Some(10)),
        (
            "MATCH (a) WHERE a:Port RETURN a",
            "label",
            "label Port",
            Some(10),
        ),
        (
            "MATCH (a {name: 'N7'}) RETURN a",
            "attribute",
            "attribute name = \"N7\"",
            Some(1),
        ),
        (
            "MATCH (a) WHERE a.pop IN [2, 3] RETURN a",
            "attribute",
            "attribute pop IN [2, 3]",
            Some(2),
        ),
        (
            "MATCH (a) WHERE 10 <= a.pop < 20 RETURN a",
            "attribute",
            "attribute pop >= 10 and attribute pop < 20",
            Some(10),
        ),
        (
            "MATCH (a) WHERE a.name STARTS WITH 'N1' RETURN a",
            "attribute",
            "attribute name STARTS WITH \"N1\"",
            Some(11),
        ),
        // The check that leaves the fewest nodes counts.
        (
            "MATCH (a:Port {pop: 20}) RETURN a",
            "attribute",
            "attribute pop = 20",
            Some(1),
        ),
        (
            "MATCH (a:Port) WHERE a.pop > 20 RETURN a",
            "label",
            "label Port",
            Some(10),
        ),
        (
            "MATCH (a) WHERE a.pop > 10 RETURN a",
            "all nodes",
            "all nodes (attribute pop > 10 leaves 89)",
            Some(100),
        ),
        (
            "MATCH (a)-->(b {name: 'N7'}) RETURN a",
            "neighbors",
            "neighbors of b, found by attribute name = \"N7\"",
            Some(2),
        ),
        (
            "MATCH (a)-[*1..2]->(b {name: 'N7'}) RETURN a",
            "neighbors",
            "nodes that lead to b, found by attribute name = \"N7\"",
            Some(5),
        ),
        (
            "MATCH (b:Port) MATCH (b)-->(c) RETURN c",
            "bound",
            "b, bound before",
            None,
        ),
        (
            "MATCH (b:Port) MATCH (c {pop: b.pop + 1}) RETURN c",
            "attribute",
            "attribute pop = b.pop + 1",
            None,
        ),
        (
            "MATCH (b:Port) MATCH (a)-->(b) RETURN a",
            "per row",
            "neighbors of b or all nodes, chosen for each row",
            None,
        ),
    ] {
        let plan = explain(&snap, text, &params).unwrap();
        let clause = plan
            .steps
            .iter()
            .rfind(|step| step.kind == "match")
            .unwrap();
        let start = &clause.steps[0];
        assert_eq!(
            (start.kind, start.access, &*start.lookup, start.estimate),
            ("start", Some(access), lookup, estimate),
            "{text}"
        );
        assert!(plan.steps.iter().all(|step| step.rows.is_none()), "{text}");
        assert!(plan.maintained, "{text}");
    }
}

#[test]
fn plans_of_a_run_count_rows_and_candidates() {
    for seed in 0..40 {
        let snap = random_graph(seed);
        let ids: Vec<String> = snap.nodes().iter().map(|n| n.to_string()).collect();
        let arcs = arcs(&snap);
        let out = |of: &str| arcs.iter().filter(|(u, _, _)| u == of).count();
        let nodes = ids.len() as u64;
        let text = "MATCH (a)-->(b)-->(c) WHERE id(b) <> 'n0' RETURN DISTINCT id(a) AS a \
                    UNION ALL RETURN 'x' AS a";
        let options = ExplainOptions {
            run: true,
            max_rows: None,
        };
        let plan = explain_with(&snap, text, &BTreeMap::new(), &options).unwrap();
        let steps = &plan.steps[0].steps;
        let counts = |i: usize| (steps[i].rows.unwrap(), steps[i].tried.unwrap());
        assert_eq!(counts(0), (nodes, nodes));
        let first: Vec<_> = arcs.iter().filter(|(_, v, _)| v != "n0").collect();
        assert_eq!(counts(1), (first.len() as u64, arcs.len() as u64));
        let tried: usize = first.iter().map(|(_, v, _)| out(v)).sum();
        let mut starts = BTreeSet::new();
        let mut rows = 0;
        for (u, v, _) in &first {
            for (_, w, _) in arcs.iter().filter(|(x, _, _)| x == v) {
                if edge_key(&snap, u, v) != edge_key(&snap, v, w) {
                    rows += 1;
                    starts.insert(u);
                }
            }
        }
        assert_eq!(counts(2), (rows, tried as u64), "seed {seed}");
        assert_eq!(plan.steps[0].rows, Some(rows));
        assert_eq!(plan.steps[1].rows, Some(starts.len() as u64));
        let result = run(&snap, text).rows.len() as u64;
        assert_eq!(plan.steps.last().unwrap().rows, Some(result));
    }
}

#[test]
fn plans_nest_subqueries_and_say_what_standing_queries_do() {
    let snap = cities();
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let text =
        "MATCH (a:Port) // the ports\n WHERE EXISTS { (a)-->(:Port) } OR a.pop = 0 RETURN a.pop";
    let none = BTreeMap::new();
    let plan = explain_with(&snap, text, &none, &options).unwrap();
    assert_eq!(
        plan.to_string(),
        "\
MATCH (a:Port) WHERE EXISTS { (a)-->(:Port) } OR a.pop = 0  [1 row]
  (a:Port)  <- label Port, 10 candidates  [1 row from 10]
  EXISTS { (a)-->(:Port) }  [0 rows from 10]
    (a)  <- a, bound before  [10 rows from 10]
    -->(:Port)  <- neighbors of a  [0 rows from 20]
RETURN a.pop  [1 row]
standing query: maintained"
    );
    // The reason is the one that the standing query itself gives, and `max_rows` is none.
    for text in [
        text,
        "MATCH (a) RETURN a",
        "MATCH (a:Port) RETURN [(a)-->(b) | b.pop] AS near",
        "MATCH p = (:Port)-->() RETURN p",
        "MATCH p = shortestPath((:Port {pop: 0})-[*]->({pop: 5})) RETURN p",
        "MATCH (:Port {pop: 0})-[*1..2]->(b) RETURN b",
        "MATCH (a:Port) RETURN a LIMIT 3",
    ] {
        for max_rows in [None, Some(1000)] {
            let options = ExplainOptions {
                run: false,
                max_rows,
            };
            let plan = explain_with(&snap, text, &none, &options).unwrap();
            let standing = StandingOptions::new().with_max_rows(max_rows);
            let first = StandingQuery::build_with(&snap, text, &none, standing).unwrap();
            let mut later = snap.branch();
            later
                .add_node_with_attrs("later", [("label", Value::from("Port"))])
                .unwrap();
            let next = first.at(&later.commit("next")).unwrap();
            assert_eq!(plan.maintained, first.is_maintained(), "{text}");
            assert_eq!(plan.reason, next.stats().reason, "{text}");
        }
    }
    // It fails where the query fails.
    for text in ["MATCH (a", "RETURN x", "RETURN $x"] {
        let expected = query(&snap, text, &none).unwrap_err().to_string();
        assert_eq!(
            explain(&snap, text, &none).unwrap_err().to_string(),
            expected
        );
    }
    let few = ExplainOptions {
        run: true,
        max_rows: Some(5),
    };
    let e = explain_with(&snap, "MATCH (a) RETURN a", &none, &few).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)));
}

#[test]
fn the_plan_of_a_statement_that_changes_the_graph() {
    let snap = cities();
    let params = BTreeMap::from([("pop".to_owned(), Value::Int(5))]);
    let text = "MATCH (a:Port) MERGE (b:Port {pop: $pop}) ON CREATE SET b.n = COUNT { (b)-->() } \
                MERGE (a)-[r:R]->(b) CREATE p = (a)-[:S]->(c:New) \
                FOREACH (x IN [(a)-->(d) | d] | SET x.k = 1 MERGE (:Port {pop: x.k})) \
                REMOVE a.k WITH c DETACH DELETE c";
    let plan = explain(&snap, text, &params).unwrap();
    assert_eq!(
        plan.to_string(),
        "\
MATCH (a:Port)
  (a:Port)  <- label Port, 10 candidates
MERGE (b:Port {pop: $pop}) ON CREATE SET b.n = COUNT { (b)-->() }
  (b:Port {pop: $pop})  <- attribute pop = 5, 1 candidate
  COUNT { (b)-->() }
    (b)  <- b, bound before
    -->()  <- neighbors of b
MERGE (a)-[r:R]->(b)
  (a)  <- a, bound before
  -[r:R]->(b)  <- between a and b
CREATE p = (a)-[:S]->(c:New)
FOREACH (x IN [(a)-->(d) | d] | SET x.k = 1 MERGE (:Port {pop: x.k}))
  [(a)-->(d) | d]
    (a)  <- a, bound before
    -->(d)  <- neighbors of a
  SET x.k = 1
  MERGE (:Port {pop: x.k})
    (:Port {pop: x.k})  <- label Port or attribute pop = x.k or all nodes, chosen for each row
REMOVE a.k
WITH c
DETACH DELETE c
standing query: not maintained, the statement changes the graph, and standing queries only read"
    );
    let of = plan.steps.iter().map(|s| (s.kind, s.binds.join(" ")));
    let expected = [
        ("match", "a"),
        ("merge", "b"),
        ("merge", "r"),
        ("create", "c p"),
        ("foreach", ""),
        ("remove", ""),
        ("with", "c"),
        ("delete", ""),
    ];
    assert_eq!(of.collect::<Vec<_>>(), expected.map(|(k, b)| (k, b.into())));
    // The changes are only shown, and what `execute` refuses is refused.
    let run = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let error = explain_with(&snap, text, &params, &run).unwrap_err();
    assert!(
        matches!(&error, Error::InvalidArgument(m) if m.contains("changes nothing")),
        "{error}"
    );
    let mut multi = Graph::new_multi(true);
    multi.add_nodes(["a"]).unwrap();
    let multi = multi.commit("");
    for (snap, text) in [
        (&snap, "MATCH (a"),
        (&snap, "CREATE (a)-->(b)"),
        (&snap, "MATCH (a) MERGE (a)"),
        (&snap, "CREATE (a {k: $x})"),
        (&multi, "MERGE (a)-[:R]->(b)"),
        (&multi, "FOREACH (x IN [] | MERGE (a)-[:R]->(b))"),
    ] {
        let expected = chronograph_core::execute(&mut snap.branch(), text, &params).unwrap_err();
        let error = explain(snap, text, &params).unwrap_err();
        assert_eq!(error.to_string(), expected.to_string(), "{text}");
    }
}

#[test]
fn plans_show_paths_and_comprehensions() {
    let snap = cities();
    let none = BTreeMap::new();
    let text = "MATCH p = shortestPath((a:Port)-[*]->(b {pop: 5})) \
                MATCH q = allShortestPaths((a)-[*..3]->(b)), (b)-->(c) \
                RETURN [r = (c)-->(d) WHERE d.pop > 0 | d.pop + 1] AS near";
    let plan = explain(&snap, text, &none).unwrap();
    assert_eq!(
        plan.to_string(),
        "\
MATCH p = shortestPath((a:Port)-[*]->(b {pop: 5}))
  (a:Port)  <- label Port, 10 candidates
  -[*]->(b {pop: 5})  <- a shortest path from a to every node
MATCH q = allShortestPaths((a)-[*..3]->(b)), (b)-->(c)
  (a)  <- a, bound before
  -[*..3]->(b)  <- all shortest paths from a to b
  (b)  <- b, bound before
  -->(c)  <- neighbors of b
RETURN [r = (c)-->(d) WHERE d.pop > 0 | d.pop + 1] AS near
  [r = (c)-->(d) WHERE d.pop > 0 | d.pop + 1]
    (c)  <- c, bound before
    -->(d)  <- neighbors of c
standing query: not maintained, the query uses shortestPath or allShortestPaths, which standing queries \
evaluate from scratch"
    );
    assert_eq!(plan.steps[0].steps[1].binds, ["b", "p"]);
    assert_eq!(plan.steps[2].steps[0].steps[1].binds, ["d", "r"]);
    for seed in 0..40 {
        let snap = random_graph(seed);
        let arcs = arcs(&snap);
        let options = ExplainOptions {
            run: true,
            max_rows: None,
        };
        let text = "MATCH (a) RETURN [(a)-->(b) WHERE id(b) <> 'n0' | id(b)] AS near";
        let plan = explain_with(&snap, text, &none, &options).unwrap();
        let of_return = &plan.steps[1].steps[0];
        let nodes = snap.node_count() as u64;
        let found = arcs.iter().filter(|(_, v, _)| v != "n0").count() as u64;
        assert_eq!(of_return.kind, "collect");
        assert_eq!(
            (of_return.rows, of_return.tried),
            (Some(found), Some(nodes))
        );
        let hop = of_return.steps.last().unwrap();
        assert_eq!(
            (hop.rows, hop.tried),
            (Some(found), Some(arcs.len() as u64))
        );

        let text = "MATCH p = allShortestPaths((a)-[*]->(b)) WHERE id(a) = 'n0' RETURN p";
        let plan = explain_with(&snap, text, &none, &options).unwrap();
        let rows = run(&snap, text).rows.len() as u64;
        let hop = &plan.steps[0].steps[1];
        // Every relationship of a node that can be reached is looked at once.
        let mut reached = vec!["n0"];
        let mut tried = 0;
        for i in 0.. {
            let Some(&from) = reached.get(i) else { break };
            for (_, to, _) in arcs.iter().filter(|(u, _, _)| u == from) {
                tried += 1;
                if !reached.contains(&to.as_str()) {
                    reached.push(to);
                }
            }
        }
        assert_eq!((hop.rows, hop.tried), (Some(rows), Some(tried)), "{seed}");
    }
}

#[test]
fn shortest_paths_are_the_shortest_of_all_trails() {
    for seed in 0..60 {
        let snap = random_graph(seed);
        let ids: Vec<String> = snap.nodes().iter().map(|n| n.to_string()).collect();
        for (hops, low, high) in [
            ("*", 1, usize::MAX),
            ("*0..", 0, usize::MAX),
            ("*..2", 1, 2),
            ("*0..1", 0, 1),
            ("", 1, 1),
        ] {
            // (ends, relationships) of every shortest trail that is long enough and not too long.
            let mut all = Vec::new();
            for start in &ids {
                let found = trails(&snap, start, 0, ids.len() - 1, &[]);
                for (end, trail) in &found {
                    let of_end = found.iter().filter(|(other, _)| other == end);
                    let least = of_end.map(|(_, t)| t.len()).min().unwrap();
                    if trail.len() == least && (low..=high).contains(&least) {
                        let edges = trail.iter().map(|(u, v)| Value::from(vec![s(u), s(v)]));
                        let edges = Value::from(edges.collect::<Vec<_>>());
                        all.push(format!("{:?}", vec![s(start), s(end), edges]));
                    }
                }
            }
            all.sort();
            let found = |function: &str| {
                let text = format!(
                    "MATCH p = {function}((a)-[{hops}]->(b)) RETURN id(a), id(b), relationships(p)"
                );
                let rows = run(&snap, &text).rows;
                let mut rows: Vec<_> = rows.iter().map(|row| format!("{row:?}")).collect();
                rows.sort();
                rows
            };
            assert_eq!(found("allShortestPaths"), all, "seed {seed}: [{hops}]");
            // One for each pair of ends.
            let one = found("shortestPath");
            assert!(one.iter().all(|row| all.contains(row)), "seed {seed}");
            let pairs = format!(
                "MATCH allShortestPaths((a)-[{hops}]->(b)) WITH DISTINCT a, b RETURN count(*)"
            );
            let pairs = run(&snap, &pairs).rows;
            assert_eq!(pairs, [vec![Value::Int(one.len() as i64)]], "seed {seed}");
            let distinct =
                format!("MATCH p = shortestPath((a)-[{hops}]->(b)) RETURN count(DISTINCT [a, b])");
            assert_eq!(run(&snap, &distinct).rows, pairs, "seed {seed}");
        }
    }
}

/// a -> b -> d and a -> c -> d, and a loop at d.
fn diamond() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("a", "c", 1),
        ("b", "d", 1),
        ("c", "d", 1),
        ("d", "d", 1),
    ])
    .unwrap();
    g.commit("diamond")
}

#[test]
fn paths_are_values_with_nodes_and_relationships() {
    let snap = diamond();
    // Each statement gives what the other one says without a path.
    for (text, same) in [
        (
            "MATCH p = (a)-->()-->(d) WHERE id(a) = 'a' RETURN p LIMIT 1",
            "RETURN {nodes: ['a', 'b', 'd'], relationships: [['a', 'b'], ['b', 'd']]} AS p",
        ),
        // The nodes in the order of the pattern, the relationships as they are.
        (
            "MATCH p = (d)<--(c)<--(a) WHERE id(c) = 'c' AND id(d) = 'd' RETURN p",
            "RETURN {nodes: ['d', 'c', 'a'], relationships: [['c', 'd'], ['a', 'c']]} AS p",
        ),
        (
            "MATCH p = (a) WHERE id(a) = 'a' RETURN p, length(p), nodes(p), relationships(p)",
            "RETURN {nodes: ['a'], relationships: []} AS p, 0 AS `length(p)`, ['a'] AS `nodes(p)`, \
             [] AS `relationships(p)`",
        ),
        (
            "MATCH p = (a)-[*0..]->(b) WHERE id(a) = 'a' AND id(b) = 'd' \
             RETURN length(p) AS n, count(*) AS c ORDER BY n",
            "UNWIND [2, 3] AS n RETURN n, 2 AS c",
        ),
        (
            "MATCH (a) WHERE id(a) = 'd' OPTIONAL MATCH p = (a)-->()-->() \
             RETURN p, length(p) AS n, nodes(p) AS ns",
            "RETURN null AS p, null AS n, null AS ns",
        ),
        // Two paths are equal if they have the same nodes and relationships.
        (
            "MATCH p = (a)-->(b) MATCH q = (x)-[*1]->(y) WHERE p = q RETURN count(*) AS n",
            "RETURN 5 AS n",
        ),
        (
            "MATCH p = (a)-[*1..2]->(b) MATCH q = (a)-[*1..2]->(b) RETURN count(DISTINCT p) AS n",
            "RETURN 9 AS n",
        ),
        // By the first node, then relationship by relationship, the shorter one first.
        (
            "MATCH p = (a)-[*0..2]->() WHERE id(a) = 'a' WITH p ORDER BY p DESC \
             RETURN [n IN nodes(p) | id(n)] AS ids",
            "UNWIND [['a', 'c', 'd'], ['a', 'c'], ['a', 'b', 'd'], ['a', 'b'], ['a']] AS ids \
             RETURN ids",
        ),
        // Among the types a path stands after lists and before strings.
        (
            "MATCH p = (a) WHERE id(a) = 'a' UNWIND ['x', p, [1]] AS v WITH v ORDER BY v \
             RETURN collect(v) AS vs",
            "RETURN [[1], {nodes: ['a'], relationships: []}, 'x'] AS vs",
        ),
        // `WHERE` goes through what the function gave, and does not search again.
        (
            "MATCH p = shortestPath((a)-[*]->(b)) WHERE id(a) = 'a' AND id(b) = 'd' \
             AND length(p) > 2 RETURN p",
            "UNWIND [] AS p RETURN p",
        ),
        (
            "MATCH (a), (d) WHERE id(a) = 'a' AND id(d) = 'd' \
             MATCH p = shortestPath((a)-[*]->(d)), q = allShortestPaths((a)-[*]->(d)) \
             RETURN [n IN nodes(p) | id(n)] AS p, [n IN nodes(q) | id(n)] AS q",
            "RETURN ['a', 'b', 'd'] AS p, ['a', 'c', 'd'] AS q",
        ),
        // From a node to itself: the path of length zero, or none.
        (
            "MATCH (d) WHERE id(d) = 'd' OPTIONAL MATCH p = shortestPath((d)-[*0..]->(d)) \
             OPTIONAL MATCH q = shortestPath((d)-[*]->(d)) RETURN length(p) AS p, q",
            "RETURN 0 AS p, null AS q",
        ),
        // A comprehension lists its matches in their order, inside of another one too.
        (
            "MATCH (a) WHERE id(a) = 'a' RETURN [(a)-->(b) | id(b)] AS bs, \
             [(a)-->(b) WHERE id(b) > 'b' | [(b)-->(c) | id(a) + id(b) + id(c)]] AS nested, \
             [p = (a)-[*]->() | length(p)] AS lengths, [(a)<--(b) | b] AS none",
            "RETURN ['b', 'c'] AS bs, [['acd']] AS nested, [1, 2, 3, 1, 2, 3] AS lengths, [] AS none",
        ),
        (
            "MATCH (n) WHERE size([(n)-->(m) | m]) = 2 RETURN n",
            "RETURN 'a' AS n",
        ),
        (
            "MATCH (n) WITH n ORDER BY size([(n)<--(m) | m]) DESC, n LIMIT 1 RETURN n",
            "RETURN 'd' AS n",
        ),
    ] {
        let (found, want) = (run(&snap, text), run(&snap, same));
        assert_eq!(found.columns, want.columns, "{text}");
        assert_eq!(found.rows, want.rows, "{text}");
    }
}

#[test]
fn count_subqueries_count_what_a_comprehension_lists() {
    let none = BTreeMap::new();
    for seed in 0..40 {
        let snap = random_graph(seed);
        for (count, list) in [
            ("COUNT { (a)-->() }", "[(a)-->(b) | b]"),
            (
                "count{ MATCH (a)-->(b) WHERE b <> a }",
                "[(a)-->(b) WHERE b <> a | b]",
            ),
            (
                "COUNT { (a)-->(b)-->(c) WHERE COUNT { (c)-->() } > 1 }",
                "[(a)-->(b)-->(c) WHERE size([(c)-->(d) | d]) > 1 | c]",
            ),
            (
                "COUNT { MATCH (a)-->(b) RETURN id(b) AS b }",
                "[(a)-->(b) | b]",
            ),
        ] {
            let text = format!("MATCH (a) RETURN {count} AS n, size({list}) AS m");
            for row in run(&snap, &text).rows {
                assert_eq!(row[0], row[1], "seed {seed}: {text}");
            }
        }
        // What the clauses of the subquery leave over is counted, and `count(*)` is as before.
        let row = &run(
            &snap,
            "RETURN COUNT { MATCH (a)-->(b) RETURN DISTINCT b } AS last, \
             COUNT { MATCH (a) RETURN a ORDER BY id(a) SKIP 1 LIMIT 2 } AS page, \
             COUNT { MATCH (a) RETURN count(*) AS n } AS one, COUNT { MATCH (a) RETURN a LIMIT 2 } AS two, \
             count(*) AS rows",
        )
        .rows[0];
        let ends: BTreeSet<_> = arcs(&snap).into_iter().map(|(_, v, _)| v).collect();
        let nodes = snap.node_count() as i64;
        let counts = [
            ends.len() as i64,
            (nodes - 1).clamp(0, 2),
            1,
            nodes.min(2),
            1,
        ];
        assert_eq!(*row, counts.map(Value::Int), "seed {seed}");
    }
    let snap = diamond();
    let text = "MATCH (a) WHERE COUNT { (a)-->() } = 2 RETURN a";
    assert_eq!(run(&snap, text).rows, [[s("a")]]);
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let plan = explain_with(&snap, text, &none, &options).unwrap();
    let count = &plan.steps[0].steps[1];
    assert_eq!(
        (count.kind, &*count.part, count.rows, count.tried),
        ("count", "COUNT { (a)-->() }", Some(5), Some(4))
    );
    assert!(plan.maintained && plan.reason.is_none());
    let nested = "MATCH (a) WHERE COUNT { MATCH (a)-->(b) WHERE (b)-->() } = 1 RETURN a";
    let plan = explain_with(&snap, nested, &none, &options).unwrap();
    assert!(plan.maintained && plan.reason.is_none());
    let through = "MATCH (a) WHERE COUNT { MATCH (a)-->(b) WITH b RETURN b } = 1 RETURN a";
    let plan = explain_with(&snap, through, &none, &options).unwrap();
    assert!(plan.reason.unwrap().contains("a WITH in a subquery"));

    for (text, message) in [
        ("RETURN COUNT { }", "expected"),
        (
            "RETURN COUNT { CREATE (a) }",
            "cannot appear in a COUNT subquery",
        ),
        (
            "MATCH (a) MERGE (b {k: COUNT { (a)-->() }})",
            "COUNT { ... }",
        ),
        ("RETURN COUNT { (a) WHERE 1 }", "WHERE"),
        ("RETURN COUNT { MATCH (a) RETURN 1 / 0 }", "zero"),
    ] {
        let error = chronograph_core::execute(&mut snap.branch(), text, &none).unwrap_err();
        assert!(error.to_string().contains(message), "{text}: {error}");
    }
}

#[test]
fn paths_and_comprehensions_refuse_what_they_cannot_be() {
    let (snap, empty) = (diamond(), Graph::directed().commit(""));
    let result = |snap: &Snapshot, text: &str| query(snap, text, &BTreeMap::new());
    for text in [
        "MATCH shortestPath((a)) RETURN a",
        "MATCH shortestPath((a)-->()-->(b)) RETURN a",
        "MATCH p = allShortestPaths((a)-[*2..3]->(b)) RETURN p",
        "MATCH (a), (b) RETURN shortestPath((a)-[*]->(b))",
        "MATCH (a), (b) WHERE EXISTS { MATCH (a) WHERE shortestPath((a)-[*]->(b)) } RETURN a",
        "MATCH shortestPath(p = (a)-->(b)) RETURN p",
        "MATCH (a) RETURN [(a) | a]",
        "MATCH (a) RETURN [(a)-->()]",
    ] {
        let error = result(&empty, text).unwrap_err();
        assert!(
            matches!(error, Error::QuerySyntax { .. }),
            "{text}: {error}"
        );
    }
    // Before any row.
    for text in [
        "MATCH p = (p)-->() RETURN p",
        "MATCH p = (a), p = (b) RETURN p",
        "MATCH (a) MATCH a = (b)-->() RETURN a",
        "MATCH p = (a) MATCH (p)-->() RETURN p",
        "MATCH (a) RETURN [(a)-->(b) | count(*)]",
        "MATCH (a) RETURN [(a)-->(b) | c]",
        "MATCH (a) WITH [(a)-->(b) | b] AS bs RETURN b",
    ] {
        let error = result(&empty, text).unwrap_err();
        assert!(
            matches!(error, Error::InvalidArgument(_)),
            "{text}: {error}"
        );
    }
    for text in [
        "MATCH (a) RETURN nodes(a)",
        "MATCH (a) RETURN relationships([1])",
        "MATCH p = (a)-->() RETURN size(p)",
        "MATCH p = (a)-->() RETURN p.nodes",
        "MATCH p = (a)-->() RETURN toString(p)",
        "MATCH (a) RETURN [(a)-->(b) WHERE 1 | b]",
    ] {
        let error = result(&snap, text).unwrap_err();
        assert!(
            matches!(error, Error::InvalidArgument(_)),
            "{text}: {error}"
        );
        assert!(result(&empty, text).is_ok(), "{text}");
    }
}

#[test]
fn row_limits_count_shortest_paths_and_what_comprehensions_collect() {
    use chronograph_core::{QueryOptions, query_with};

    let snap = diamond();
    let limited = |text: &str, n| {
        let options = QueryOptions { max_rows: Some(n) };
        query_with(&snap, text, &BTreeMap::new(), &options)
    };
    for (text, needed) in [
        // For each row again, not for all of them.
        ("RETURN [(a)-->(b) | b]", 5),
        (
            "UNWIND [1, 2] AS x RETURN [(a)-->(b) WHERE id(b) = 'd' | b]",
            3,
        ),
        ("RETURN [(a)-->(b) | [(c)-[*]->(d) | d]]", 11),
        ("RETURN COUNT { (a)-->(b) }", 5),
        ("RETURN COUNT { UNWIND [1, 2, 3] AS x RETURN x }", 3),
        // b, c, d from a; d from b and c.
        ("MATCH shortestPath((a)-[*]->(b)) RETURN 1", 5),
        // Two of them lead from a to d.
        ("MATCH allShortestPaths((a)-[*]->(b)) RETURN 1", 6),
        ("MATCH shortestPath((a)-[*0..]->(b)) RETURN 1", 9),
    ] {
        assert_eq!(limited(text, needed).unwrap(), run(&snap, text), "{text}");
        let error = limited(text, needed - 1).unwrap_err();
        assert!(matches!(error, Error::LimitExceeded(_)), "{text}: {error}");
    }
}

#[test]
fn a_count_stops_when_its_comparison_is_settled() {
    let params = [
        ("two", Value::Int(2)),
        ("half", Value::Float(1.5)),
        ("nan", Value::Float(f64::NAN)),
        ("nothing", Value::Null),
        ("list", Value::from(vec![Value::Int(7), Value::Int(8)])),
    ];
    // What it finds until then is enough for every comparison, on either side.
    let (count, list) = ("COUNT { (a)-->(b) }", "size([(a)-->(b) | 1])");
    let mut comparisons: Vec<String> = ["1 < # <= 3", "# > 0 AND # < 3", "3 > # >= $two", "# = #"]
        .map(str::to_owned)
        .to_vec();
    for number in [
        "0",
        "1",
        "3",
        "-1",
        "-0.5",
        "1.5",
        "2.0",
        "$two",
        "-$two",
        "$half",
        "$nan",
        "$nothing",
        "9223372036854775807",
        "1e300",
        "-1e300",
        "$two + 1",
        "1 + 2",
        "+3",
        "size($list)",
        "$nothing + 1",
    ] {
        for op in ["=", "<>", "<", "<=", ">", ">="] {
            comparisons.push(format!("# {op} {number}"));
            comparisons.push(format!("{number} {op} #"));
        }
    }
    for seed in 0..12 {
        let snap = random_graph(seed);
        for comparison in &comparisons {
            let (counted, listed) = (
                comparison.replace('#', count),
                comparison.replace('#', list),
            );
            let text = format!("MATCH (a) RETURN {counted} AS n, {listed} AS m");
            for row in with(&snap, &text, &params).rows {
                assert_eq!(row[0], row[1], "seed {seed}: {text}");
            }
        }
    }

    let snap = diamond();
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let edges = "COUNT { (a)-->(b) }";
    for (comparison, lookup, rows) in [
        (format!("{edges} > 0"), "at most 1 row", 1),
        (format!("3 <= {edges}"), "at most 3 rows", 3),
        (format!("{edges} = 0"), "at most 1 row", 1),
        (format!("{edges} < 5"), "at most 5 rows", 5),
        (format!("1 < {edges} < 4"), "at most 4 rows", 4),
        (format!("{edges} >= 0"), "at most 0 rows", 0),
        (format!("{edges} > $two + 1"), "at most 4 rows", 4),
        (format!("1 + 2 > {edges}"), "at most 3 rows", 3),
        (format!("{edges} >= +3"), "at most 3 rows", 3),
        (format!("{edges} > size($list)"), "at most 3 rows", 3),
        (format!("{edges} + 1 > 0"), "", 5),
        (format!("{edges} > COUNT {{ (a) }}"), "", 5),
    ] {
        let text = format!("RETURN {comparison} AS found");
        let params = params.iter().map(|(k, v)| (k.to_string(), v.clone()));
        let plan = explain_with(&snap, &text, &params.collect(), &options).unwrap();
        let step = &plan.steps[0].steps[0];
        let access = (!lookup.is_empty()).then_some("at most");
        assert_eq!(
            (step.kind, step.access, &*step.lookup, step.rows),
            ("count", access, lookup, Some(rows)),
            "{text}"
        );
        assert_eq!(step.steps.last().unwrap().rows, Some(rows), "{text}");
    }
    // A projection that needs all rows first takes them all.
    for end in ["b ORDER BY id(b)", "DISTINCT b ORDER BY b", "count(b) AS n"] {
        let text = format!("RETURN COUNT {{ MATCH (a)-->(b) RETURN {end} }} > 0 AS found");
        let plan = explain_with(&snap, &text, &BTreeMap::new(), &options).unwrap();
        let step = &plan.steps[0].steps[0];
        assert_eq!((step.access, &*step.lookup), (None, ""), "{text}");
        assert_eq!(step.steps[0].rows, Some(5), "{text}");
    }

    // As with `EXISTS`, what a later match would raise is not raised, unless all are counted.
    let failing = "COUNT { UNWIND [1, 0] AS x RETURN 1 / x }";
    for holds in [format!("{failing} > 0"), format!("0 < {failing}")] {
        assert_eq!(
            run(&snap, &format!("RETURN {holds}")).rows,
            [[Value::Bool(true)]]
        );
    }
    // (What it is compared with fails after it, and only if a row gets there.)
    for text in [
        format!("RETURN {failing}"),
        format!("RETURN {failing} > 1"),
        format!("RETURN {failing} > $two + 'x'"),
        format!("RETURN {edges} > 1 / 0"),
    ] {
        let params = BTreeMap::from([("two".to_owned(), Value::Int(2))]);
        let error = query(&snap, &text, &params).unwrap_err();
        assert!(error.to_string().contains("zero"), "{text}: {error}");
    }
    let nobody = format!("MATCH (x:Nobody) RETURN {edges} > 1 / 0");
    assert_eq!(run(&snap, &nobody).rows, Vec::<Vec<Value>>::new());
}

/// `RETURN DISTINCT` in a `COUNT` that is compared gives its rows as they come, and they are those that it
/// gives if all are counted.
#[test]
fn different_rows_are_counted_as_they_come() {
    let ends = [
        "MATCH (a)--(b) RETURN DISTINCT b",
        "MATCH (a)--()--(b) RETURN DISTINCT b.x AS x, a.x = b.x AS same",
        "MATCH (a)--(b) RETURN DISTINCT b SKIP 1",
        "MATCH (a)--(b) RETURN DISTINCT b SKIP 1 LIMIT 2",
        "MATCH (a)--(b) RETURN DISTINCT b LIMIT 0",
        "MATCH (a)--(b) RETURN DISTINCT b UNION ALL MATCH (a)-->(b) RETURN DISTINCT b",
        "MATCH (a)--(b) RETURN DISTINCT b UNION MATCH (b) RETURN DISTINCT b",
    ];
    for seed in 0..12 {
        let snap = random_graph(seed);
        for end in ends {
            for n in 0..5 {
                let text = format!(
                    "MATCH (a) WITH a, COUNT {{ {end} }} AS n \
                     RETURN n > {n} AS a, COUNT {{ {end} }} > {n} AS b, n > 0 AS c, EXISTS {{ {end} }} AS d"
                );
                for row in run(&snap, &text).rows {
                    assert_eq!((&row[0], &row[2]), (&row[1], &row[3]), "{seed}: {text}");
                }
            }
        }
    }
    // Of 1, 1, 2, 2, ... the first 7 have 4 different ones.
    let end = "UNWIND range(2, 99) AS i RETURN DISTINCT i / 2 AS half";
    let options = ExplainOptions {
        run: true,
        max_rows: Some(7),
    };
    let text = format!("RETURN COUNT {{ {end} }} > 3 AS found");
    let plan = explain_with(&diamond(), &text, &BTreeMap::new(), &options).unwrap();
    let count = &plan.steps[0].steps[0];
    let rows: Vec<_> = count.steps.iter().map(|step| step.rows).collect();
    assert_eq!((&*count.lookup, count.rows), ("at most 4 rows", Some(4)));
    assert_eq!(rows, [Some(7), Some(4)]);
}

#[test]
fn a_chain_of_comparisons_asks_once() {
    let snap = diamond();
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let text = "MATCH (a) WHERE 0 < COUNT { (a)-->(b) } <= 1 RETURN id(a)";
    let plan = explain_with(&snap, text, &BTreeMap::new(), &options).unwrap();
    let count = plan.steps[0].steps.last().unwrap();
    assert_eq!(
        (count.kind, count.rows, count.tried),
        ("count", Some(5), Some(4))
    );
    assert_eq!(run(&snap, text).rows, [[s("b")], [s("c")], [s("d")]]);
    // The first comparison that is not true ends it.
    let text = "MATCH (a) WHERE null < COUNT { (a)-->(b) } < 1 / 0 RETURN a";
    assert_eq!(run(&snap, text).rows, Vec::<Vec<Value>>::new());
}

#[test]
fn subqueries_take_whole_queries_with_union() {
    for seed in 0..40 {
        let snap = random_graph(seed);
        for id in ["n0", "n1"] {
            // The rows of the same statement, with the node looked up in every part.
            let body = |a: &str, all: &str| {
                format!(
                    "MATCH {a}-->(b) RETURN id(b) AS x UNION{all} MATCH {a}<--(b) RETURN id(b) AS x \
                     UNION{all} UNWIND ['n0', 'n0'] AS x WITH x WHERE x <> id(a) RETURN x"
                )
            };
            for all in ["", " ALL"] {
                let alone = body(&format!("(a {{id: '{id}'}})"), all)
                    .replace("id(a)", &format!("'{id}'"))
                    .replace(&format!("(a {{id: '{id}'}})"), "(a)")
                    .replace(
                        " RETURN id(b)",
                        &format!(" WHERE id(a) = '{id}' RETURN id(b)"),
                    );
                let want = run(&snap, &alone).rows.len() as i64;
                let inside = body("(a)", all);
                let text = format!(
                    "MATCH (a) WHERE id(a) = '{id}' RETURN COUNT {{ {inside} }}, \
                     COUNT {{ {inside} }} > 2, 2 >= COUNT {{ {inside} }}, EXISTS {{ {inside} }}"
                );
                assert_eq!(
                    run(&snap, &text).rows,
                    [[
                        Value::Int(want),
                        Value::Bool(want > 2),
                        Value::Bool(want <= 2),
                        Value::Bool(want > 0),
                    ]],
                    "seed {seed}: {text}"
                );
            }
        }
    }

    let (snap, none) = (diamond(), BTreeMap::new());
    let text =
        "RETURN COUNT { MATCH (a) RETURN 1 AS x UNION RETURN 2 AS x UNION RETURN 1.0 AS x } AS n";
    assert_eq!(run(&snap, text).rows, [[Value::Int(2)]]);
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let plan = explain_with(&snap, text, &none, &options).unwrap();
    let count = &plan.steps[0].steps[0];
    let kinds: Vec<_> = count.steps.iter().map(|step| step.kind).collect();
    assert_eq!(kinds, ["match", "return", "return", "return", "union"]);
    let union = count.steps.last().unwrap();
    assert_eq!((count.rows, union.rows), (Some(2), Some(2)));
    assert_eq!(
        (&*union.part, &*union.binds),
        ("UNION", &["x".to_owned()][..])
    );

    for (body, message) in [
        (
            "RETURN 1 AS x UNION RETURN 1 AS x UNION ALL RETURN 1 AS x",
            "cannot be mixed",
        ),
        ("RETURN 1 AS x UNION RETURN 1 AS y", "the same columns"),
        ("MATCH (a) UNION RETURN 1 AS y", "must end with RETURN"),
        ("RETURN 1 AS x UNION CREATE (a)", "cannot appear in"),
    ] {
        for kind in ["EXISTS", "COUNT"] {
            let text = format!("RETURN {kind} {{ {body} }}");
            let error = query(&snap, &text, &none).unwrap_err();
            assert!(error.to_string().contains(message), "{text}: {error}");
        }
    }
}

/// The list of a variable-length relationship is the one that is written out relationship by relationship,
/// for every operator that reads it, and so is the one of a path; standing queries give the same.
#[test]
fn lists_of_relationships_are_equal_to_lists_that_are_written_out() {
    let patterns = [
        "(a)-[r*]->(b)",
        "(a)-[r*0..3]-(b)",
        "(a)-[r*2..3]->(b)",
        "(a)-->(c)-[r*0..2]-(b)",
        "(b)<-[r*1..3]-(c)<--(a)",
        "shortestPath((a)-[r*]-(b))",
        "allShortestPaths((a)-[r*]->(b))",
    ];
    // `w` is `r` written out.
    let same = [
        "r = w",
        "w = r",
        "NOT r <> w",
        // (Relationships have no order for `<`: null, unless the lists are empty.)
        "coalesce(r <= w, 0) = coalesce(w <= w, 0) AND coalesce(r < w, 0) = coalesce(w < w, 0)",
        "r IN [w] AND w IN [r]",
        "size(r) = size(w)",
        "[head(r), last(r), r[0], r[-1], r[1], r[-2], coalesce(r[9], 0)]
         = [head(w), last(w), w[0], w[-1], w[1], w[-2], coalesce(w[9], 0)]
         OR size(w) < 2",
        "coalesce(head(r) = head(w), size(w) = 0)",
        "coalesce(last(r) = last(w), size(w) = 0)",
        "tail(r) = tail(w) AND tail(tail(r)) = tail(tail(w))",
        "r[1..] = w[1..] AND r[..-1] = w[..-1] AND r[-2..5] = w[-2..5] AND r[2..1] = w[2..1]",
        "r[1..][0..1] = w[1..][0..1]",
        "reverse(r) = reverse(w)",
        "r + w = w + r",
        "r + 1 = w + 1",
        "all(x IN r WHERE x IN w) AND all(x IN w WHERE x IN r)",
        "[x IN r | startNode(x)] = [x IN w | startNode(x)]",
    ];
    for seed in 0..12 {
        let snap = random_graph(seed);
        for pattern in patterns {
            let written = format!("MATCH p = {pattern} WITH p, r, [x IN r | x] AS w");
            for test in same {
                let text = format!("{written} WHERE NOT coalesce({test}, false) RETURN r, w");
                let Ok(out) = query(&snap, &text, &BTreeMap::new()) else {
                    panic!("{text}: {:?}", query(&snap, &text, &BTreeMap::new()));
                };
                assert_eq!(out.rows, Vec::<Vec<Value>>::new(), "{text}");
            }
            // Results, their order, and what counts as the same value.
            for (mine, plain) in [
                ("r ORDER BY r", "w ORDER BY w"),
                ("r ORDER BY r DESC", "w ORDER BY w DESC"),
                ("DISTINCT r", "DISTINCT w"),
                ("DISTINCT tail(r) AS t", "DISTINCT tail(w) AS t"),
                ("r, count(*) AS n", "w, count(*) AS n"),
                (
                    "min(r), max(r), count(DISTINCT r)",
                    "min(w), max(w), count(DISTINCT w)",
                ),
                ("collect(DISTINCT r)", "collect(DISTINCT w)"),
                ("relationships(p) AS r", "[x IN relationships(p) | x] AS r"),
                (
                    "tail(relationships(p)) AS r",
                    "[x IN tail(relationships(p)) | x] AS r",
                ),
            ] {
                let (mine, plain) = (
                    format!("{written} RETURN {mine}"),
                    format!("{written} RETURN {plain}"),
                );
                let expected = run(&snap, &plain).rows;
                assert_eq!(run(&snap, &mine).rows, expected, "{mine}");
                let sq = StandingQuery::build(&snap, &mine, &BTreeMap::new()).unwrap();
                assert_eq!(sq.result().rows, expected, "standing: {mine}");
            }
            let both = format!("{written} UNWIND [r, w] AS x WITH DISTINCT p, x RETURN count(*)");
            let one = format!("{written} WITH DISTINCT p, r RETURN count(*)");
            assert_eq!(run(&snap, &both).rows, run(&snap, &one).rows, "{both}");
        }
    }
}

/// Paths have the nodes and relationships that the pattern has, whichever steps it is made of.
#[test]
fn paths_have_the_nodes_and_relationships_of_their_pattern() {
    for seed in 0..12 {
        let snap = random_graph(seed);
        for (pattern, nodes, rels) in [
            ("(a)-[x]->(b)", "[a, b]", "[x]"),
            ("(a)-[x]-(b)-[y]-(c)", "[a, b, c]", "[x, y]"),
            ("(a)<-[x]-(b)-[y]->(c)", "[a, b, c]", "[x, y]"),
            (
                "(a)-[x]-(b)-[y*0..2]-(c)-[z]-(d)",
                "[a, b] + inner + [d]",
                "[x] + y + [z]",
            ),
            (
                "(a)-[x*1..2]-(b)-[y*1..2]-(c)",
                "[a] + inner + [c]",
                "x + y",
            ),
        ] {
            // From the end, from a node in the middle, and from what is bound already.
            for before in ["", "MATCH (b) ", "MATCH (c) ", "MATCH (a), (b) "] {
                if before.contains("(c)") && !pattern.contains("(c)") {
                    continue;
                }
                let test = match nodes.contains("inner") {
                    false => format!("nodes(p) = {nodes} AND relationships(p) = {rels}"),
                    // Each relationship joins the nodes beside it.
                    true => format!(
                        "relationships(p) = {rels} AND head(nodes(p)) = a AND b IN nodes(p)
                         AND all(i IN range(0, length(p) - 1) WHERE
                             [nodes(p)[i], nodes(p)[i + 1]] IN
                             [[startNode(relationships(p)[i]), endNode(relationships(p)[i])],
                              [endNode(relationships(p)[i]), startNode(relationships(p)[i])]])"
                    ),
                };
                let text = format!(
                    "{before}MATCH p = {pattern} WITH *, {test} AS ok WHERE NOT ok RETURN p"
                );
                assert_eq!(run(&snap, &text).rows, Vec::<Vec<Value>>::new(), "{text}");
                let text =
                    format!("{before}MATCH p = {pattern} RETURN p, nodes(p), relationships(p)");
                let sq = StandingQuery::build(&snap, &text, &BTreeMap::new()).unwrap();
                assert_eq!(sq.result(), run(&snap, &text), "{text}");
            }
        }
    }
}

/// The chain n0 -> n1 -> ... of `n` relationships, with the `k` of its first node 0 and of its last 1.
fn chain(n: usize) -> Graph {
    let ids: Vec<String> = (0..=n).map(|i| format!("n{i}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    g.set_node_attr(&ids[0], "k", 0).unwrap();
    g.set_node_attr(&ids[n], "k", 1).unwrap();
    let edges = ids.windows(2).map(|w| (&*w[0], &*w[1], 1));
    g.add_edges(edges).unwrap();
    g
}

/// A long trail is a long chain of links: nothing that is done with one goes down it by recursion.
#[test]
fn long_trails_need_no_stack() {
    let ask = || {
        let n = 300_000;
        let mut g = chain(n);
        let first = g.commit("");
        g.remove_edge("n0", "n1").unwrap();
        let second = g.commit("");
        let length = Value::Int(n as i64);
        // Two trails that share no link are compared to their first relationship.
        let two = "MATCH p = (a {k: 0})-[r*]->(b {k: 1}) MATCH q = (a)-[s*]->(b)";
        for (text, expected) in [
            (
                "RETURN p = q AND r = s AND (r <= s) IS NULL",
                Value::Bool(true),
            ),
            (
                "RETURN r IN [s] AND relationships(p) = s",
                Value::Bool(true),
            ),
            ("UNWIND [r, s] AS x RETURN count(DISTINCT x)", Value::Int(1)),
            ("UNWIND [p, q] AS x RETURN count(DISTINCT x)", Value::Int(1)),
            ("RETURN size(tail(r)) + 1", length.clone()),
            ("RETURN size([x IN s | 1])", length.clone()),
        ] {
            let text = format!("{two} {text}");
            assert_eq!(run(&first, &text).rows, [[expected]], "{text}");
        }
        for text in [
            "MATCH p = (a {k: 0})-[*]->(b {k: 1}) RETURN p, length(p)",
            "MATCH (a {k: 0})-[r*]->(b {k: 1}) RETURN r, size(r)",
        ] {
            let out = run(&first, text);
            assert_eq!(out.rows[0][1], length, "{text}");
            let built = StandingQuery::build(&first, text, &BTreeMap::new()).unwrap();
            assert!(built.result() == out, "{text}");
            let moved = built.at(&second).unwrap();
            assert_eq!(moved.row_count(), 0, "{text}");
            drop(moved);
        }
    };
    small_stack(1).spawn(ask).unwrap().join().unwrap();
}

/// A property that raises an error does so at the same row with a path or a list as without.
#[test]
fn errors_come_at_the_same_row_with_and_without_a_path() {
    let mut g = chain(12);
    for i in 0..=12 {
        g.set_node_attr(&format!("n{i}"), "z", i64::from(i != 7))
            .unwrap();
        for j in ["x", "y"] {
            let leaf = format!("{j}{i}");
            g.add_node(&leaf).unwrap();
            g.add_edge(&format!("n{i}"), &leaf, 1).unwrap();
        }
    }
    let snap = g.commit("");
    for (plain, named, all) in [
        // Behind the trail.
        (
            "(a {k: 0})-[*]->(c)-[{w: 1 / c.z}]->(d)",
            "p = (a {k: 0})-[r*]->(c)-[{w: 1 / c.z}]->(d)",
            "d",
        ),
        (
            "(a {k: 0})-[*]->(c {w: 1 / a.k})",
            "p = (a {k: 0})-[r*]->(c {w: 1 / a.k})",
            "c",
        ),
        // Before it.
        (
            "(a)-[{w: 1 / a.z}]->(c)-[*]->(d)",
            "p = (a)-[{w: 1 / a.z}]->(c)-[r*]->(d)",
            "d",
        ),
        // On it.
        (
            "(a)-[*1..3 {w: 1 / a.z}]->(d)",
            "p = (a)-[r*1..3 {w: 1 / a.z}]->(d)",
            "d",
        ),
        (
            "shortestPath((a)-[*]->(d {w: 1 / a.z}))",
            "p = shortestPath((a)-[r*]->(d {w: 1 / a.z}))",
            "d",
        ),
    ] {
        let mut seen = BTreeSet::new();
        for limit in 0..60 {
            let ask = |pattern: &str| {
                let text = format!("MATCH {pattern} RETURN {all} LIMIT {limit}");
                let error = |e: Error| e.to_string();
                let fresh = query(&snap, &text, &BTreeMap::new()).map_err(error);
                let built = StandingQuery::build(&snap, &text, &BTreeMap::new());
                assert_eq!(built.map(|b| b.result()).map_err(error), fresh, "{text}");
                fresh.map(|out| out.rows)
            };
            let expected = ask(plain);
            seen.insert(expected.is_ok());
            assert_eq!(ask(named), expected, "{named} LIMIT {limit}");
        }
        assert!(seen.contains(&false), "{named} raises no error");
    }
}

/// The numbers `m` from which on `op n` says the same of every one: the first is where the comparison itself is
/// settled, the second where the order of `m` and `n` is. `None` if `n` is no number. (`truth` is asked for 0, 1, ...)
fn settled_from(op: &str, n: &str, truth: &dyn Fn(&str, usize) -> Value) -> Option<(usize, usize)> {
    let from = |op: &str| {
        let last = truth(op, MOST);
        (0..MOST)
            .rev()
            .find(|&m| truth(op, m) != last)
            .map_or(0, |m| m + 1)
    };
    if ["null", "$none", "'x'"].contains(&n) {
        return None;
    }
    let order = if [">=", "<"].contains(&op) { op } else { ">" };
    let last = match truth("<", MOST) == Value::Bool(true) {
        // (No query of the test comes there.)
        true => usize::MAX,
        // (NaN: nothing is settled by a match, but the first one may end it.)
        false => from(order).max(usize::from(n == "$nan")),
    };
    Some((from(op), last))
}

/// More matches than any query of the test has.
const MOST: usize = 40;

/// What a match of the model does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Match {
    /// Its condition does not hold.
    Out,
    /// Its condition cannot be evaluated.
    Fails,
    /// Its value cannot be evaluated.
    FailsLater,
    Gives(i64),
}

struct Branch {
    matches: Vec<Match>,
    distinct: bool,
    order: Option<bool>,
    skip: usize,
    limit: Option<usize>,
}

/// How many rows the branches have, or `enough` of them, going through the matches in order; or why it fails.
/// (Without `enough`, `DISTINCT` needs all rows before it takes a page, as `ORDER BY` always does.)
fn count_in_order(
    branches: &[Branch],
    union: bool,
    enough: Option<usize>,
    max_rows: usize,
) -> Result<usize, &'static str> {
    let all_first = |b: &Branch| b.order.is_some() || b.distinct && enough.is_none();
    let enough = enough.unwrap_or(usize::MAX);
    let (mut all, mut different, mut arrived) = (0, BTreeSet::new(), 0);
    for b in branches {
        if enough == 0 || (enough <= if union { different.len() } else { all }) {
            break;
        }
        let page = b.skip.saturating_add(b.limit.unwrap_or(usize::MAX));
        let (mut passed, mut rows, mut found) = (0, Vec::new(), Vec::new());
        let mut arrive = |value: i64, together: usize| {
            arrived += together;
            if branches.len() > 1 && arrived > max_rows {
                return Err("limit");
            }
            all += 1;
            different.insert(value);
            Ok(enough <= if union { different.len() } else { all })
        };
        for m in &b.matches {
            if !all_first(b) && rows.len() >= page || b.limit == Some(0) && !all_first(b) {
                break;
            }
            if *m == Match::Out {
                continue;
            }
            if *m == Match::Fails {
                return Err("zero");
            }
            passed += 1;
            if passed > max_rows {
                return Err("limit");
            }
            // (What is skipped as it comes is not evaluated.)
            if !b.distinct && !all_first(b) && rows.len() < b.skip {
                rows.push(0);
                continue;
            }
            if all_first(b) {
                found.push(*m);
                continue;
            }
            let Match::Gives(value) = *m else {
                return Err("zero");
            };
            if b.distinct && rows.contains(&value) {
                continue;
            }
            rows.push(value);
            if !all_first(b) && rows.len() > b.skip && arrive(value, 1)? {
                break;
            }
        }
        if all_first(b) {
            for m in found {
                let Match::Gives(value) = m else {
                    return Err("zero");
                };
                if !(b.distinct && rows.contains(&value)) {
                    rows.push(value);
                }
            }
            if let Some(down) = b.order {
                rows.sort();
                if down {
                    rows.reverse();
                }
            }
            // (These are there at once, so all of them count.)
            let page = rows.into_iter().skip(b.skip);
            let page: Vec<i64> = page.take(b.limit.unwrap_or(usize::MAX)).collect();
            for (i, &value) in page.iter().enumerate() {
                if arrive(value, if i == 0 { page.len() } else { 0 })? {
                    break;
                }
            }
        }
    }
    Ok(if union { different.len() } else { all })
}

/// A `COUNT { ... }` that is compared with a number answers as if all were counted. It fails if a match fails that comes
/// before the answer is certain, and only then; the same is true of `max_rows`. The model goes through the matches in order.
#[test]
fn counts_stop_where_their_comparison_is_settled() {
    use chronograph_core::{QueryOptions, query_with};
    let numbers = [
        "0",
        "1",
        "2",
        "3",
        "5",
        "-1",
        "-0.0",
        "0.5",
        "1.0",
        "1.5",
        "2.0",
        "2.5",
        "-0.5",
        "3.0000001",
        "9223372036854775807",
        "-9223372036854775808",
        "1e300",
        "-1e300",
        "9223372036854775808.0",
        "$nan",
        "$inf",
        "-$inf",
        "$two",
        "$two + 1",
        "1 + 1",
        "7 / 2",
        "size([1, 2])",
        "null",
        "'x'",
        "$none",
    ];
    let params = BTreeMap::from([
        ("nan".to_owned(), Value::Float(f64::NAN)),
        ("inf".to_owned(), Value::Float(f64::INFINITY)),
        ("two".to_owned(), Value::Int(2)),
        ("none".to_owned(), Value::Null),
    ]);
    let ops = ["=", "<>", "<", "<=", ">", ">="];
    let empty = Graph::directed().commit("empty");
    let ask = |text: &str| {
        query(&empty, &format!("RETURN {text}"), &params)
            .unwrap()
            .rows[0][0]
            .clone()
    };
    let seeds = std::env::var("CHRONOGRAPH_COUNT_CASES").map_or(40, |n| n.parse().unwrap());
    let (mut early, mut failed, mut limits, mut answers) = (0, 0, 0, 0u64);
    for seed in 0..seeds {
        let mut rng = Rng::new(seed);
        // The nodes of a branch have its label, and an edge each, so that a pattern can count them, too.
        let mut graph = Graph::directed();
        let mut nodes: Vec<Vec<[i64; 4]>> = Vec::new();
        for b in 0..3 {
            let mut of_branch = Vec::new();
            for i in 0..rng.below(8) {
                let zero = |rng: &mut Rng| i64::from(rng.below(9) > 0);
                let node = [
                    rng.below(4) as i64,
                    rng.below(3) as i64,
                    zero(&mut rng),
                    zero(&mut rng),
                ];
                // (Matches come in the order of the ids.)
                let (id, end) = (format!("{b}{i}"), format!("end{b}{i}"));
                graph.add_nodes([&id, &end]).unwrap();
                graph.add_edge(&id, &end, 1).unwrap();
                graph
                    .set_node_attr(&id, "labels", Value::List([s(&format!("L{b}"))].into()))
                    .unwrap();
                for (key, value) in ["x", "k", "d", "e"].into_iter().zip(node) {
                    graph.set_node_attr(&id, key, Value::Int(value)).unwrap();
                }
                of_branch.push(node);
            }
            nodes.push(of_branch);
        }
        let snap = graph.commit("nodes");
        for _ in 0..40 {
            let outside = rng.below(2) == 0;
            let several = rng.below(3) == 0;
            let plain = rng.below(3) == 0;
            let union = several && !plain && rng.below(2) == 0;
            let written: Vec<_> = (0..if several && !plain {
                2 + rng.below(2)
            } else {
                1
            })
                .map(|_| {
                    let simple = plain || rng.below(2) == 0;
                    let limit = (!simple && rng.below(2) == 0).then(|| rng.below(4) as usize);
                    (
                        rng.below(3) as usize,
                        !simple && rng.below(2) == 0,
                        (!simple && rng.below(3) == 0).then(|| rng.below(2) == 0),
                        if simple { 0 } else { rng.below(3) as usize },
                        limit,
                    )
                })
                .collect();
            let differs = if outside { " AND q.k <> a" } else { "" };
            let mut inside: Vec<String> = Vec::new();
            for &(b, distinct, order, skip, limit) in &written {
                let mut text = format!("MATCH (q:L{b})-->() WHERE 1 / q.d > 0{differs} ");
                text += if distinct {
                    "RETURN DISTINCT "
                } else {
                    "RETURN "
                };
                text += "[q.x, 1 / q.e][0] AS x";
                if let Some(down) = order {
                    text += if down {
                        " ORDER BY x DESC"
                    } else {
                        " ORDER BY x"
                    };
                }
                if skip > 0 {
                    text += &format!(" SKIP {skip}");
                }
                if let Some(limit) = limit {
                    text += &format!(" LIMIT {limit}");
                }
                inside.push(text);
            }
            let mut inside = inside.join(if union { " UNION " } else { " UNION ALL " });
            let b = written[0].0;
            let short = plain && rng.below(2) == 0;
            if short {
                inside = format!("(q:L{b})-->() WHERE 1 / q.d > 0{differs}");
            }
            let count = format!("COUNT {{ {inside} }}");
            let list =
                format!("size([(q:L{b})-->() WHERE 1 / q.d > 0{differs} | [q.x, 1 / q.e][0]])");

            let (n, m) = (*rng.pick(&numbers), *rng.pick(&numbers));
            let (op, other) = (*rng.pick(&ops), *rng.pick(&ops));
            let turned = |op: &str| {
                match op {
                    "<" => ">",
                    "<=" => ">=",
                    ">" => "<",
                    ">=" => "<=",
                    same => same,
                }
                .to_owned()
            };
            // (In a chain every comparison has to be settled.)
            let (text, sides) = match rng.below(5) {
                0 => (format!("# {op} {n}"), vec![(op.to_owned(), n)]),
                1 => (format!("{n} {op} #"), vec![(turned(op), n)]),
                2 => (
                    format!("{n} {op} # {other} {m}"),
                    vec![(turned(op), n), (other.to_owned(), m)],
                ),
                3 => (
                    format!("NOT (# {op} {n}) OR false"),
                    vec![(op.to_owned(), n)],
                ),
                _ => (format!("# {op} {n} {other} {m}"), vec![(op.to_owned(), n)]),
            };
            let bounds: Option<Vec<_>> = sides
                .iter()
                .map(|(op, n)| settled_from(op, n, &|op, m| ask(&format!("{m} {op} {n}"))))
                .collect();
            let (least, most) = bounds.map_or((None, None), |bounds| {
                let max = |of: fn(&(usize, usize)) -> usize| bounds.iter().map(of).max().unwrap();
                (Some(max(|b| b.0)), Some(max(|b| b.1)))
            });
            let max_rows = (rng.below(3) == 0).then(|| 3 + rng.below(6));
            let options = QueryOptions { max_rows };
            let max = max_rows.map_or(usize::MAX, |n| n as usize);
            // All rows that ask, for a number of matches that is enough.
            let model = |enough: Option<usize>| -> Result<Vec<Vec<Value>>, &'static str> {
                let row = |a: i64| {
                    let branch = |&(b, distinct, order, skip, limit): &(
                        usize,
                        bool,
                        Option<bool>,
                        usize,
                        Option<usize>,
                    )| {
                        let of = |&[x, k, d, e]: &[i64; 4]| match (d, outside && k == a, e) {
                            (0, _, _) => Match::Fails,
                            (_, true, _) => Match::Out,
                            (_, _, 0) if !short => Match::FailsLater,
                            _ => Match::Gives(x),
                        };
                        let matches = nodes[b].iter().map(of).collect();
                        Branch {
                            matches,
                            distinct,
                            order,
                            skip,
                            limit,
                        }
                    };
                    let branches: Vec<Branch> = written.iter().map(branch).collect();
                    let found = count_in_order(&branches, union, enough, max)?;
                    Ok(vec![ask(&text.replace('#', &found.to_string()))])
                };
                (0..3).map(row).collect()
            };
            let answer = |s: &Snapshot, asked: &str| -> Result<Vec<Vec<Value>>, &'static str> {
                let text = format!("UNWIND [0, 1, 2] AS a {asked}");
                match query_with(s, &text, &params, &options) {
                    Ok(r) => Ok(r.rows),
                    Err(Error::LimitExceeded(_)) => Err("limit"),
                    Err(e) if e.to_string().contains("zero") => Err("zero"),
                    Err(e) => panic!("{text}: {e}"),
                }
            };
            let compared = format!("RETURN {}", text.replace('#', &count));
            let what = format!("seed {seed}, {max_rows:?}: {compared}");
            let found = answer(&snap, &compared);
            let some = least
                .zip(most)
                .map(|(a, b)| (a..=b.min(a + MOST)).map(Some));
            let possible: Vec<_> = some
                .into_iter()
                .flatten()
                .chain([most])
                .map(model)
                .collect();
            assert!(
                possible.contains(&found),
                "{what}: {found:?}, not {possible:?}; {nodes:?}"
            );
            let all = model(None);
            let counted = format!("WITH a, {count} AS c RETURN {}", text.replace('#', "c"));
            assert_eq!(answer(&snap, &counted), all, "{what}");
            if plain && !short {
                let listed = format!("RETURN {}", text.replace('#', &list));
                assert_eq!(answer(&snap, &listed), all, "{what}: {listed}");
            }
            if let (Ok(found), Ok(all)) = (&found, &all) {
                assert_eq!(found, all, "{what}");
            }
            let limited = StandingOptions::new().with_max_rows(max_rows);
            let standing = StandingQuery::build_with(
                &snap,
                &format!("UNWIND [0, 1, 2] AS a {compared}"),
                &params,
                limited,
            );
            match (standing, &found) {
                (Ok(q), Ok(rows)) => assert_eq!(&q.result().rows, rows, "{what}"),
                (Err(_), Err(_)) => {}
                (q, _) => panic!(
                    "{what}: {found:?}, standing {:?}",
                    q.map(|q| q.result().rows.clone())
                ),
            }
            early += u64::from(found.is_ok() && all.is_err());
            match found {
                Ok(_) => answers += 1,
                Err("limit") => limits += 1,
                Err(_) => failed += 1,
            }
        }
    }
    assert!(
        early > 3 * seeds && failed > 3 * seeds && limits > seeds / 4 && answers > 10 * seeds,
        "{early} early, {failed} failed, {limits} limits, {answers} answers"
    );
}
