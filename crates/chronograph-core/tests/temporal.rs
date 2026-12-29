//! Temporal paths and time windows checked against brute-force enumeration of journeys on small
//! random contact graphs (instantaneous contacts included, so same-instant chains are covered).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::algorithms::{
    TemporalLeg, earliest_arrival_legs, earliest_arrival_path, earliest_arrival_times,
    fastest_temporal_durations, latest_departure_times, shortest_temporal_distances, time_window,
};
use chronograph_core::{Attrs, Error, Graph, Snapshot, Value};
use common::Rng;

#[derive(Clone, Copy, Debug)]
struct Contact {
    u: usize,
    v: usize,
    t: f64,
    len: f64,
}

struct Case {
    n: usize,
    float: bool,
    contacts: Vec<Contact>,
    snapshot: Snapshot,
}

fn name(i: usize) -> String {
    format!("v{i}")
}

fn number(float: bool, x: f64) -> Value {
    if float {
        Value::Float(x)
    } else {
        Value::Int(x as i64)
    }
}

fn random_case(rng: &mut Rng, directed: bool, float: bool) -> Case {
    let n = 2 + rng.below(4) as usize;
    let mut g = Graph::new(directed);
    for i in 0..n {
        g.add_node(&name(i)).unwrap();
    }
    let mut contacts = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    let scale = if float { 0.5 } else { 1.0 };
    for _ in 0..rng.below(7) {
        let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
        let key = if directed || u <= v { (u, v) } else { (v, u) };
        if !used.insert(key) {
            continue;
        }
        g.add_edge(&name(key.0), &name(key.1), 1).unwrap();
        let k = 1 + rng.below(2) as usize;
        let times: Vec<f64> = (0..k).map(|_| rng.below(6) as f64 * scale).collect();
        let lens: Vec<f64> = (0..k).map(|_| rng.below(3) as f64 * scale).collect();
        let time_value = if k == 1 && rng.below(2) == 0 {
            number(float, times[0])
        } else {
            Value::from(times.iter().map(|&t| number(float, t)).collect::<Vec<_>>())
        };
        g.set_edge_attr(&name(key.0), &name(key.1), "time", time_value)
            .unwrap();
        let all_zero = lens.iter().all(|&l| l == 0.0);
        if !(all_zero && rng.below(2) == 0) {
            let len_value = if lens.windows(2).all(|w| w[0] == w[1]) && rng.below(2) == 0 {
                number(float, lens[0])
            } else {
                Value::from(lens.iter().map(|&l| number(float, l)).collect::<Vec<_>>())
            };
            g.set_edge_attr(&name(key.0), &name(key.1), "duration", len_value)
                .unwrap();
        }
        for (&t, &len) in times.iter().zip(&lens) {
            contacts.push(Contact {
                u: key.0,
                v: key.1,
                t,
                len,
            });
            if !directed && key.0 != key.1 {
                contacts.push(Contact {
                    u: key.1,
                    v: key.0,
                    t,
                    len,
                });
            }
        }
    }
    Case {
        n,
        float,
        contacts,
        snapshot: g.commit("contacts"),
    }
}

/// Every journey from `x` (each contact used at most once), as contact index lists, within the
/// window `[start, end]`.
fn journeys(case: &Case, x: usize, start: f64, end: f64) -> Vec<Vec<usize>> {
    fn extend(
        case: &Case,
        at: usize,
        ready: f64,
        end: f64,
        path: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) {
        out.push(path.clone());
        for (i, c) in case.contacts.iter().enumerate() {
            if c.u == at && c.t >= ready && c.t + c.len <= end && !path.contains(&i) {
                path.push(i);
                extend(case, c.v, c.t + c.len, end, path, out);
                path.pop();
            }
        }
    }
    let mut out = Vec::new();
    extend(case, x, start, end, &mut Vec::new(), &mut out);
    out
}

fn end_of(case: &Case, x: usize, journey: &[usize]) -> usize {
    journey.last().map_or(x, |&i| case.contacts[i].v)
}

/// The expected results; times are floats when a float time, duration or bound takes part.
fn expected(case: &Case, best: BTreeMap<usize, f64>, bounded: bool) -> BTreeMap<String, Value> {
    let float = case.float && (bounded || !case.contacts.is_empty());
    best.into_iter()
        .map(|(v, x)| (name(v), number(float, x)))
        .collect()
}

fn actual(map: chronograph_core::algorithms::NodeMap<Value>) -> BTreeMap<String, Value> {
    map.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn improve(best: &mut BTreeMap<usize, f64>, v: usize, x: f64, smaller: bool) {
    let e = best.entry(v).or_insert(x);
    if (smaller && x < *e) || (!smaller && x > *e) {
        *e = x;
    }
}

#[test]
fn temporal_paths_match_brute_force() {
    let mut rng = Rng::new(0x7e3);
    let (mut reached, mut chained) = (0, 0);
    for round in 0..500 {
        let case = random_case(&mut rng, round % 2 == 0, round % 3 == 0);
        let s = &case.snapshot;
        let start = rng.below(3) as f64 * if case.float { 0.5 } else { 1.0 };
        let end = start + rng.below(6) as f64;
        let (open_start, open_end) = (f64::NEG_INFINITY, f64::INFINITY);
        for x in 0..case.n {
            let id = name(x);
            // Earliest arrival (bounded start, open or bounded end).
            for bounded_end in [false, true] {
                let e = if bounded_end { end } else { open_end };
                let mut best = BTreeMap::new();
                best.insert(x, start);
                let all = journeys(&case, x, start, e);
                for j in &all {
                    if let Some(&last) = j.last() {
                        let c = case.contacts[last];
                        improve(&mut best, c.v, c.t + c.len, true);
                        chained += usize::from(j.len() > 1 && c.len == 0.0);
                    }
                }
                let end_value = bounded_end.then(|| number(case.float, end));
                let got = earliest_arrival_times(
                    s,
                    &id,
                    &number(case.float, start),
                    end_value.as_ref(),
                    "time",
                    "duration",
                )
                .unwrap();
                assert_eq!(
                    actual(got),
                    expected(&case, best.clone(), true),
                    "round {round}"
                );
                reached += best.len();
                for y in 0..case.n {
                    let path = earliest_arrival_path(
                        s,
                        &id,
                        &name(y),
                        &number(case.float, start),
                        end_value.as_ref(),
                        "time",
                        "duration",
                    )
                    .unwrap();
                    let legs = earliest_arrival_legs(
                        s,
                        &id,
                        &name(y),
                        &number(case.float, start),
                        end_value.as_ref(),
                        "time",
                        "duration",
                    )
                    .unwrap();
                    let short = legs.as_ref().map(|legs| {
                        let step =
                            |l: &TemporalLeg| (l.u.clone(), l.v.clone(), l.departure.clone());
                        legs.iter().map(step).collect::<Vec<_>>()
                    });
                    assert_eq!(short, path, "round {round}");
                    if let Some(last) = legs.as_ref().and_then(|legs| legs.last()) {
                        assert_eq!(last.arrival, number(case.float, best[&y]), "round {round}");
                    }
                    for l in legs.iter().flatten() {
                        // The leg names a contact that the attributes of its edge hold.
                        let attrs = s.edge_attrs(&l.u, &l.v).unwrap();
                        let at = |name: &str| match attrs.get(name) {
                            Some(Value::List(all)) => all[l.position].clone(),
                            Some(one) => one.clone(),
                            None => number(case.float, 0.0),
                        };
                        let float = |x: &Value| match x {
                            Value::Int(i) => *i as f64,
                            Value::Float(f) => *f,
                            other => panic!("{other}"),
                        };
                        assert_eq!(l.key, None);
                        assert_eq!(at("time"), l.departure);
                        let arrival = float(&at("time")) + float(&at("duration"));
                        assert_eq!(arrival, float(&l.arrival), "round {round}");
                    }
                    match (path, best.get(&y)) {
                        (None, None) => {}
                        (Some(steps), Some(&arrive)) => {
                            let mut at = x;
                            let mut ready = start;
                            let mut arrival = start;
                            for (u, v, t) in &steps {
                                let t = match t {
                                    Value::Int(i) => *i as f64,
                                    Value::Float(f) => *f,
                                    other => panic!("{other}"),
                                };
                                assert_eq!(u.as_ref(), name(at));
                                let c = case
                                    .contacts
                                    .iter()
                                    .filter(|c| name(c.u) == **u && name(c.v) == **v && c.t == t)
                                    .min_by(|a, b| a.len.total_cmp(&b.len))
                                    .expect("the step is a contact");
                                assert!(t >= ready);
                                ready = t + c.len;
                                arrival = ready;
                                at = c.v;
                            }
                            assert_eq!((at, arrival), (y, arrive), "round {round}");
                        }
                        other => panic!("path and arrival disagree: {other:?}"),
                    }
                }
            }
            // Latest departure towards x by `end`, departures from `start` on.
            for bounded_start in [false, true] {
                let st = if bounded_start { start } else { open_start };
                let mut best = BTreeMap::new();
                best.insert(x, end);
                for u in 0..case.n {
                    for j in journeys(&case, u, st, end) {
                        if let Some(&first) = j.first()
                            && end_of(&case, u, &j) == x
                        {
                            improve(&mut best, u, case.contacts[first].t, false);
                        }
                    }
                }
                let start_value = bounded_start.then(|| number(case.float, start));
                let got = latest_departure_times(
                    s,
                    &id,
                    &number(case.float, end),
                    start_value.as_ref(),
                    "time",
                    "duration",
                )
                .unwrap();
                // The target itself always maps to `end`, even when another journey of it
                // starts later: leaving the target is never needed.
                let mut expected_map = expected(&case, best, true);
                expected_map.insert(name(x), number(case.float, end));
                assert_eq!(actual(got), expected_map, "round {round}");
            }
            // Fastest and shortest, open window and bounded window.
            for (st, en) in [(open_start, open_end), (start, end)] {
                let (mut fast, mut total, mut hops) =
                    (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
                fast.insert(x, 0.0);
                total.insert(x, 0.0);
                hops.insert(x, 0.0);
                for j in journeys(&case, x, st, en) {
                    if j.is_empty() {
                        continue;
                    }
                    let v = end_of(&case, x, &j);
                    let first = case.contacts[j[0]];
                    let last = case.contacts[*j.last().unwrap()];
                    if v != x {
                        improve(&mut fast, v, last.t + last.len - first.t, true);
                    }
                    let sum: f64 = j.iter().map(|&i| case.contacts[i].len).sum();
                    improve(&mut total, v, sum, true);
                    improve(&mut hops, v, j.len() as f64, true);
                }
                let bounds = (
                    st.is_finite().then(|| number(case.float, st)),
                    en.is_finite().then(|| number(case.float, en)),
                );
                let got = fastest_temporal_durations(
                    s,
                    &id,
                    bounds.0.as_ref(),
                    bounds.1.as_ref(),
                    "time",
                    "duration",
                )
                .unwrap();
                assert_eq!(
                    actual(got),
                    expected(&case, fast, st.is_finite()),
                    "fastest, round {round}"
                );
                let got = shortest_temporal_distances(
                    s,
                    &id,
                    bounds.0.as_ref(),
                    bounds.1.as_ref(),
                    "time",
                    "duration",
                    false,
                )
                .unwrap();
                assert_eq!(
                    actual(got),
                    expected(&case, total, st.is_finite()),
                    "shortest, round {round}"
                );
                let got = shortest_temporal_distances(
                    s,
                    &id,
                    bounds.0.as_ref(),
                    bounds.1.as_ref(),
                    "time",
                    "duration",
                    true,
                )
                .unwrap();
                let hops: BTreeMap<String, Value> = hops
                    .into_iter()
                    .map(|(v, h)| (name(v), Value::Int(h as i64)))
                    .collect();
                assert_eq!(actual(got), hops, "hops, round {round}");
            }
        }
    }
    assert!(
        reached > 2000 && chained > 50,
        "{reached} reached, {chained} same-instant chains"
    );
}

#[test]
fn time_windows_keep_the_contacts_inside() {
    let mut rng = Rng::new(0x51d);
    for round in 0..200 {
        let case = random_case(&mut rng, round % 2 == 1, round % 4 == 0);
        let (lo, hi) = (rng.below(4) as f64, rng.below(7) as f64);
        let scale = |x: f64| number(case.float, x);
        let w = time_window(&case.snapshot, &scale(lo), &scale(hi), "time", "duration").unwrap();
        assert!(!w.same_lineage(&case.snapshot));
        assert_eq!(w.nodes(), case.snapshot.nodes());
        let mut expected: Vec<(usize, usize)> = case
            .contacts
            .iter()
            .filter(|c| c.t >= lo && c.t < hi)
            .map(|c| {
                if case.snapshot.is_directed() || c.u <= c.v {
                    (c.u, c.v)
                } else {
                    (c.v, c.u)
                }
            })
            .collect();
        expected.sort_unstable();
        expected.dedup();
        let got: Vec<(usize, usize)> = w
            .edges()
            .iter()
            .map(|(u, v, _)| (u[1..].parse().unwrap(), v[1..].parse().unwrap()))
            .collect();
        assert_eq!(got, expected, "round {round}");
        for (u, v, _, attrs) in w.edges_with_attrs() {
            if let Some(Value::List(times)) = attrs.get("time") {
                for t in times.iter() {
                    let t = match t {
                        Value::Int(i) => *i as f64,
                        Value::Float(f) => *f,
                        other => panic!("{other}"),
                    };
                    assert!(t >= lo && t < hi, "{u} {v} {t}");
                }
                if let Some(Value::List(lens)) = attrs.get("duration") {
                    assert_eq!(lens.len(), times.len());
                }
            }
        }
    }
}

/// Windows that share their bounds partition the contacts, at times that are integers in one
/// place and floats in another and too large for floats to tell all integers apart.
#[test]
fn adjacent_windows_never_split_an_instant() {
    let mut rng = Rng::new(0x282);
    for round in 0..300 {
        let center = [1i64 << 53, -(1 << 53), 0][round % 3];
        // A time and its exact value, as a float where one has that value.
        let instant = |rng: &mut Rng| -> (i64, Value) {
            let t = center + rng.below(9) as i64 - 4;
            if t as f64 as i64 == t && rng.below(2) == 0 {
                (t, Value::Float(t as f64))
            } else {
                (t, Value::Int(t))
            }
        };
        let multi = round % 2 == 1;
        let mut g = if multi {
            Graph::new_multi(true)
        } else {
            Graph::directed()
        };
        g.add_nodes(["a", "b", "c"]).unwrap();
        // The contacts of three edges, told apart by their durations.
        let edges = if multi {
            [("a", "b", "k"), ("a", "b", "l"), ("a", "c", "k")]
        } else {
            [("a", "b", ""), ("a", "c", ""), ("b", "c", "")]
        };
        let mut contacts: Vec<(i64, Value)> = Vec::new();
        for (u, v, key) in edges {
            let first = contacts.len();
            contacts.extend((0..1 + rng.below(4)).map(|_| instant(&mut rng)));
            let times: Vec<Value> = contacts[first..].iter().map(|c| c.1.clone()).collect();
            let lens: Vec<Value> = (first..contacts.len())
                .map(|i| Value::Int(i as i64))
                .collect();
            let attrs = [
                ("time", Value::from(times)),
                ("duration", Value::from(lens)),
            ];
            if multi {
                g.add_parallel_edge(u, v, Some(key), 1, attrs).unwrap();
            } else {
                g.add_edge_with_attrs(u, v, 1, attrs).unwrap();
            }
        }
        let s = g.commit("contacts");
        let mut bounds: Vec<(i64, Value)> = (0..5).map(|_| instant(&mut rng)).collect();
        bounds.sort_by_key(|b| b.0);
        for pair in bounds.windows(2) {
            let (start, end) = (&pair[0], &pair[1]);
            let w = time_window(&s, &start.1, &end.1, "time", "duration").unwrap();
            let kept: Vec<Arc<Attrs>> = if multi {
                let parallel = w.parallel_edges().unwrap();
                parallel.into_iter().map(|e| e.attrs).collect()
            } else {
                w.edges_with_attrs().into_iter().map(|e| e.3).collect()
            };
            let mut got: Vec<(i64, Value)> = kept
                .iter()
                .flat_map(|attrs| {
                    let list = |key: &str| attrs[key].as_list().unwrap().to_vec();
                    let ids = list("duration").into_iter().map(|d| d.as_i64().unwrap());
                    ids.zip(list("time"))
                })
                .collect();
            got.sort_by_key(|c| c.0);
            // The contacts of the window with their times as they were stored.
            let want: Vec<(i64, Value)> = (0..)
                .zip(&contacts)
                .filter(|(_, (t, _))| start.0 <= *t && *t < end.0)
                .map(|(i, (_, value))| (i, value.clone()))
                .collect();
            assert_eq!(got, want, "round {round}: [{}, {})", start.1, end.1);
        }
    }
}

#[test]
fn modes_bounds_and_validation() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.add_edge("b", "c", 1).unwrap();
    g.set_edge_attr("a", "b", "time", 1_700_000_000_000_000_000i64)
        .unwrap();
    g.set_edge_attr(
        "b",
        "c",
        "time",
        vec![Value::Int(1_700_000_000_000_000_001)],
    )
    .unwrap();
    let s = g.commit("nanoseconds");
    // Large integer times stay exact.
    let arrival =
        earliest_arrival_times(&s, "a", &Value::Int(0), None, "time", "duration").unwrap();
    assert_eq!(arrival["c"], Value::Int(1_700_000_000_000_000_001));
    // A float bound switches to floating mode.
    let arrival =
        earliest_arrival_times(&s, "a", &Value::Float(0.0), None, "time", "duration").unwrap();
    assert!(matches!(arrival["c"], Value::Float(_)));
    assert_eq!(
        earliest_arrival_path(&s, "a", "a", &Value::Int(0), None, "time", "duration").unwrap(),
        Some(vec![])
    );
    for bad in [Value::Float(f64::NAN), Value::from("x"), Value::Bool(true)] {
        let mut w = s.branch();
        w.set_edge_attr("a", "b", "time", bad).unwrap();
        let w = w.commit("bad");
        assert!(matches!(
            earliest_arrival_times(&w, "a", &Value::Int(0), None, "time", "duration"),
            Err(Error::InvalidArgument(_))
        ));
    }
    let mut w = s.branch();
    w.set_edge_attr("a", "b", "duration", -1).unwrap();
    assert!(
        fastest_temporal_durations(&w.commit("negative"), "a", None, None, "time", "duration")
            .is_err()
    );
    let mut w = s.branch();
    w.set_edge_attr("b", "c", "duration", vec![Value::Int(1), Value::Int(2)])
        .unwrap();
    assert!(
        latest_departure_times(
            &w.commit("lengths"),
            "c",
            &Value::Int(0),
            None,
            "time",
            "duration"
        )
        .is_err()
    );
    let mut w = s.branch();
    w.set_edge_attr("b", "c", "duration", i64::MAX).unwrap();
    assert!(matches!(
        earliest_arrival_times(
            &w.commit("overflow"),
            "a",
            &Value::Int(0),
            None,
            "time",
            "duration"
        ),
        Err(Error::Overflow(_))
    ));
    assert!(matches!(
        earliest_arrival_times(&s, "zz", &Value::Int(0), None, "time", "duration"),
        Err(Error::NodeNotFound(_))
    ));
    assert!(
        time_window(
            &s,
            &Value::Float(f64::INFINITY),
            &Value::Int(1),
            "time",
            "duration"
        )
        .is_err()
    );
    // Edges without contacts are ignored by the paths and dropped by windows.
    let plain = Graph::undirected().commit("empty");
    assert!(
        time_window(&plain, &Value::Int(0), &Value::Int(1), "time", "duration")
            .unwrap()
            .edges()
            .is_empty()
    );
}

#[test]
fn derived_times_beyond_the_range_overflow_in_both_modes() {
    let snapshot = |arcs: &[(&str, &str, Value, Value)]| {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        for (u, v, t, len) in arcs {
            g.add_edge(u, v, 1).unwrap();
            g.set_edge_attr(u, v, "time", t.clone()).unwrap();
            g.set_edge_attr(u, v, "duration", len.clone()).unwrap();
        }
        g.commit("far")
    };
    let overflow = |r: Result<_, Error>| {
        assert_eq!(
            r.map(|_: BTreeMap<String, Value>| ()),
            Err(Error::Overflow("time"))
        )
    };
    // One contact whose arrival is not representable, with and without an upper bound.
    for (t, len, end) in [
        (
            Value::Float(1e308),
            Value::Float(1e308),
            Value::Float(f64::MAX),
        ),
        (
            Value::Int(i64::MAX - 1),
            Value::Int(2),
            Value::Int(i64::MAX),
        ),
    ] {
        let s = snapshot(&[("a", "b", t, len)]);
        for end in [None, Some(&end)] {
            let zero = Value::Int(0);
            overflow(earliest_arrival_times(&s, "a", &zero, end, "time", "duration").map(actual));
            overflow(
                fastest_temporal_durations(&s, "a", None, end, "time", "duration").map(actual),
            );
            for hops in [false, true] {
                overflow(
                    shortest_temporal_distances(&s, "a", None, end, "time", "duration", hops)
                        .map(actual),
                );
            }
        }
    }
    // Representable arrivals, but the elapsed time and the total duration are not.
    for (low, high) in [
        (Value::Float(-1e308), Value::Float(1e308)),
        (Value::Int(i64::MIN + 1), Value::Int(i64::MAX - 1)),
    ] {
        let zero = if matches!(low, Value::Int(_)) {
            Value::Int(0)
        } else {
            Value::Float(0.0)
        };
        let s = snapshot(&[
            ("a", "b", low.clone(), zero.clone()),
            ("b", "c", high.clone(), zero.clone()),
        ]);
        overflow(fastest_temporal_durations(&s, "a", None, None, "time", "duration").map(actual));
    }
    let s = snapshot(&[
        ("a", "b", Value::Float(-1e308), Value::Float(1e308)),
        ("b", "c", Value::Float(0.0), Value::Float(1e308)),
    ]);
    overflow(
        shortest_temporal_distances(&s, "a", None, None, "time", "duration", false).map(actual),
    );
    overflow(fastest_temporal_durations(&s, "a", None, None, "time", "duration").map(actual));
    // Hop counts and arrivals stay representable.
    assert_eq!(
        actual(shortest_temporal_distances(&s, "a", None, None, "time", "duration", true).unwrap())
            ["c"],
        Value::Int(2)
    );
}
