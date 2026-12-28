//! What a query has returned along a history (`query_history`), against running it on every version.

mod common;

use std::collections::{BTreeMap, HashMap};

use chronograph_core::{
    Error, Graph, QueryHistory, Snapshot, Value, VersionId, merge, query, query_history,
};
use common::{ONE_IN, Rng};

fn none() -> BTreeMap<String, Value> {
    BTreeMap::new()
}

/// The versions of a history from the first one to `tip`.
fn versions(tip: &Snapshot) -> Vec<Snapshot> {
    let mut out: Vec<Snapshot> =
        std::iter::successors(Some(tip.clone()), Snapshot::parent).collect();
    out.reverse();
    out
}

/// By the definition: the k-th occurrence of a row is there as long as the result has it k times.
fn by_definition(line: &[Snapshot], text: &str) -> Vec<(String, VersionId, Option<VersionId>)> {
    let mut out = Vec::new();
    // For every row and k: where the run began that has not ended.
    let mut open: HashMap<(String, usize), VersionId> = HashMap::new();
    for version in line {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for row in query(version, text, &none()).unwrap().rows {
            *counts.entry(format!("{row:?}")).or_default() += 1;
        }
        let ended: Vec<_> = open
            .keys()
            .filter(|(row, k)| counts.get(row).is_none_or(|n| n < k))
            .cloned()
            .collect();
        for key in ended {
            let since = open.remove(&key).unwrap();
            out.push((key.0, since, Some(version.version_id())));
        }
        for (row, n) in counts {
            for k in 1..=n {
                let began = open.entry((row.clone(), k));
                began.or_insert(version.version_id());
            }
        }
    }
    out.extend(open.into_iter().map(|((row, _), since)| (row, since, None)));
    out.sort();
    out
}

fn found(history: &QueryHistory) -> Vec<(String, VersionId, Option<VersionId>)> {
    let spans = history.spans.iter();
    let spans = spans.map(|s| (format!("{:?}", s.row), s.since, s.until));
    let mut out: Vec<_> = spans.collect();
    out.sort();
    out
}

fn random_history(rng: &mut Rng, commits: usize, directed: bool) -> Snapshot {
    let ids = ["a", "b", "c", "d", "e"];
    let mut g = Graph::new(directed);
    let mut tip = g.commit("empty");
    for i in 0..commits {
        for _ in 0..1 + rng.below(3) {
            let (u, v) = (*rng.pick(&ids), *rng.pick(&ids));
            match rng.below(8) {
                0 => drop(g.remove_node(u)),
                1 | 2 => drop(g.add_node(u)),
                3 => drop(g.remove_edge(u, v)),
                4 => drop(g.set_node_attr(u, "n", rng.below(3) as i64)),
                5 => drop(g.set_node_attr(u, "label", *rng.pick(&["A", "B"]))),
                _ => {
                    let _ = g.add_edge(u, v, rng.below(4));
                }
            }
        }
        tip = g.commit_at("", i as i64 / 2).unwrap();
        if rng.below(6) == 0 {
            // History goes on from an older version, and later merges what was left.
            let line = versions(&tip);
            let older = rng.pick(&line[line.len().saturating_sub(4)..]).clone();
            let other = older.branch().commit("aside");
            tip = merge(&other, &tip, "").unwrap();
            g = tip.branch();
        }
    }
    tip
}

#[test]
fn a_history_has_the_rows_of_every_version() {
    let queries = [
        "MATCH (a)-[r]->(b) RETURN a, b, weight(r)",
        "MATCH (a)-->(b) RETURN b",
        "MATCH (a:A)-->(b)-->(c) RETURN a.n, c.n",
        "MATCH (a) RETURN a.n, count(*)",
        "MATCH (a) RETURN DISTINCT a.label",
        "MATCH (a) OPTIONAL MATCH (a)-->(b) WITH a, b WHERE b IS NULL RETURN a",
        "MATCH (a) RETURN a ORDER BY a.n DESC, a LIMIT 2",
        "MATCH (a) WHERE NOT (a)-->() RETURN a",
        "MATCH (a)-[*1..2]->(b) RETURN a, count(b)",
        "MATCH (a) RETURN a UNION ALL MATCH (a)-->(b) RETURN a",
        "RETURN 1.0 AS x",
    ];
    for seed in 0..(40 / ONE_IN) as u64 {
        let mut rng = Rng::new(seed);
        let commits = 5 + rng.below(30) as usize;
        let tip = random_history(&mut rng, commits, seed % 2 == 0);
        let line = versions(&tip);
        for text in queries {
            let history = query_history(&tip, text, &none(), None).unwrap();
            assert_eq!(
                found(&history),
                by_definition(&line, text),
                "seed {seed}: {text}"
            );
            let stats = &history.stats;
            assert_eq!(stats.versions, line.len() as u64);
            assert_eq!(stats.incremental + stats.evaluated, stats.versions);
            let recomputed = text.contains("NOT (a)-->()");
            assert!(
                !recomputed || (stats.incremental == 0 && stats.reason.is_some()),
                "{stats:?}"
            );

            // The order in which they came, and the times of the versions.
            let place = |id: VersionId| line.iter().position(|v| v.version_id() == id).unwrap();
            assert!(history.spans.is_sorted_by_key(|s| place(s.since)));
            let time = |id: VersionId| tip.ancestor(id).unwrap();
            for s in &history.spans {
                let before = |v: Snapshot| versions(&v).iter().rev().find_map(Snapshot::timestamp);
                assert_eq!(s.since_time, before(time(s.since)));
                assert_eq!(s.until_time, s.until.and_then(|id| before(time(id))));
            }

            // A part of the history: what is there at its beginning begins with it.
            let from = rng.below(line.len() as u64) as usize;
            let since = line[from].version_id();
            let part = query_history(&tip, text, &none(), Some(since)).unwrap();
            assert_eq!(
                found(&part),
                by_definition(&line[from..], text),
                "seed {seed}: {text}"
            );
        }
    }
}

/// More versions than are rebuilt at once, and changes that the query does not see.
#[test]
fn a_long_history_costs_what_its_changes_cost() {
    let mut g = Graph::directed();
    for i in 0..300 {
        g.add_node(&format!("n{i}")).unwrap();
    }
    for i in 1..300 {
        g.add_edge(&format!("n{}", i / 2), &format!("n{i}"), 1)
            .unwrap();
    }
    g.commit("start");
    let mut tip = None;
    for i in 0..5_000u64 {
        let (u, v) = (format!("n{}", i % 300), format!("n{}", i / 50 + 100));
        if i % 50 == 0 {
            g.add_edge("n299", &v, 9).unwrap();
        } else {
            g.set_node_attr(&u, "seen", i as i64).unwrap();
        }
        tip = Some(g.commit(""));
    }
    let tip = tip.unwrap();
    let text = "MATCH (a)-[r]->(b) WHERE weight(r) = 9 RETURN a, b";
    let history = query_history(&tip, text, &none(), None).unwrap();
    assert_eq!(history.stats.versions, 5_001);
    assert_eq!(
        (history.stats.incremental, history.stats.evaluated),
        (5_000, 1)
    );
    assert_eq!(
        history.spans.len(),
        query(&tip, text, &none()).unwrap().rows.len()
    );
    assert!(history.spans.len() == 100 && history.spans.iter().all(|s| s.until.is_none()));
    // Without the first evaluation, about one unit for every change that it sees.
    assert!(history.stats.work < 2_000, "{:?}", history.stats);
}

#[test]
fn errors_name_what_is_wrong() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let first = g.commit("");
    g.set_node_attr("a", "n", i64::MAX).unwrap();
    let second = g.commit("");
    let other = Graph::directed().commit("");
    let sibling = first.branch().commit("");
    let history = |since| query_history(&second, "MATCH (a) RETURN a.n + 1", &none(), since);
    assert!(matches!(history(None), Err(Error::InvalidArgument(_))));
    let text = "MATCH (a) RETURN a";
    let history =
        |since: &Snapshot| query_history(&second, text, &none(), Some(since.version_id()));
    assert_eq!(history(&second).unwrap().stats.versions, 1);
    assert!(matches!(history(&other), Err(Error::UnrelatedLineage)));
    assert!(matches!(
        history(&sibling),
        Err(Error::NotDescendant { .. })
    ));
    let e = query_history(&second, "MATCH (a", &none(), None).unwrap_err();
    assert!(matches!(e, Error::QuerySyntax { .. }));
}
