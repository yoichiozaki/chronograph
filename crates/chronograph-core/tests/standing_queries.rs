//! Standing queries: random queries on random version histories (insertions, deletions, weight,
//! attribute, label and type changes, branches), checked at every version against a fresh
//! `query` — row for row, in order, errors included — for updates under both policies and for
//! jumps from the root, and every change feed against an independent multiset difference of
//! fresh results (from the parent, from a retained sibling or ancestor, along a timeline).
//! Then exact counters, policies, budgets, fallbacks, error fidelity and sharing on small
//! graphs.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use chronograph_core::query::{QueryChanges, StandingOptions, StandingQuery};
use chronograph_core::{
    Error, Graph, QueryResult, Snapshot, UpdateMode, UpdatePolicy, Value, query,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

// ---------------------------------------------------------------------------------------------
// Random queries.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

const NODE_VARS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

struct QueryGen {
    rng: Rng,
    nodes: Vec<String>,
    rels: Vec<String>,
}

impl QueryGen {
    fn node(&mut self) -> String {
        let r = &mut self.rng;
        let var = if r.chance(20) {
            String::new()
        } else if !self.nodes.is_empty() && r.chance(35) {
            self.nodes[r.below(self.nodes.len() as u64) as usize].clone()
        } else {
            match NODE_VARS
                .iter()
                .find(|v| !self.nodes.iter().any(|n| n == *v))
            {
                Some(v) => {
                    self.nodes.push(v.to_string());
                    v.to_string()
                }
                None => String::new(),
            }
        };
        let r = &mut self.rng;
        let labels = if r.chance(25) {
            format!(":{}", r.pick(&["A", "B", "A:B"]))
        } else {
            String::new()
        };
        let props = if r.chance(10) {
            format!(" {{k: {}}}", r.below(3))
        } else {
            String::new()
        };
        format!("({var}{labels}{props})")
    }

    fn rel(&mut self) -> String {
        let var = if self.rng.chance(60) {
            let v = format!("r{}", self.rels.len());
            self.rels.push(v.clone());
            v
        } else {
            String::new()
        };
        let r = &mut self.rng;
        let types = if r.chance(25) {
            format!(":{}", r.pick(&["T", "U", "T|U"]))
        } else {
            String::new()
        };
        let body = if var.is_empty() && types.is_empty() {
            String::new()
        } else {
            format!("[{var}{types}]")
        };
        match r.below(3) {
            0 => format!("-{body}->"),
            1 => format!("<-{body}-"),
            _ => format!("-{body}-"),
        }
    }

    fn pattern(&mut self) -> String {
        let hops = match self.rng.below(10) {
            0..=1 => 0,
            2..=6 => 1,
            7..=8 => 2,
            _ => 3,
        };
        let mut p = self.node();
        for _ in 0..hops {
            p += &self.rel();
            p += &self.node();
        }
        p
    }

    fn node_var(&mut self) -> Option<String> {
        if self.nodes.is_empty() {
            return None;
        }
        Some(self.nodes[self.rng.below(self.nodes.len() as u64) as usize].clone())
    }

    fn rel_var(&mut self) -> Option<String> {
        if self.rels.is_empty() {
            return None;
        }
        Some(self.rels[self.rng.below(self.rels.len() as u64) as usize].clone())
    }

    fn atom(&mut self) -> String {
        let n = self.node_var();
        let m = self.node_var();
        let r = self.rel_var();
        let rng = &mut self.rng;
        let choice = rng.below(12);
        match (choice, n, m, r) {
            (0, Some(n), ..) => format!("{n}.k > {}", rng.below(3)),
            (1, Some(n), ..) => format!("{n}.k = {}", rng.below(3)),
            (2, Some(n), ..) => format!("{n}.k IS NULL"),
            (3, Some(n), ..) => format!("{n}:{}", rng.pick(&["A", "B"])),
            (4, Some(n), ..) => format!("degree({n}) >= {}", 1 + rng.below(3)),
            (5, _, _, Some(r)) => format!("weight({r}) >= {}", 1 + rng.below(4)),
            (6, Some(n), Some(m), _) => format!("{n} <> {m}"),
            (7, Some(n), Some(m), _) => format!("id({n}) < id({m})"),
            (8, _, _, Some(r)) => format!("type({r}) = '{}'", rng.pick(&["T", "U"])),
            (9, Some(n), ..) => format!("{n}.k + 1 > 2"),
            // Raises for a zero (or a string) k: errors must match a fresh evaluation.
            (10, Some(n), ..) if rng.chance(30) => format!("10 / {n}.k > 2"),
            (11, Some(n), ..) => format!("size(labels({n})) > 0"),
            _ => "true".to_string(),
        }
    }

    fn condition(&mut self) -> String {
        let a = self.atom();
        match self.rng.below(5) {
            0 => format!("{a} AND {}", self.atom()),
            1 => format!("{a} OR {}", self.atom()),
            2 => format!("NOT ({a})"),
            _ => a,
        }
    }

    fn plain_item(&mut self) -> String {
        let n = self.node_var();
        let r = self.rel_var();
        let rng = &mut self.rng;
        match (rng.below(9), n, r) {
            (0, Some(n), _) => n,
            (1, Some(n), _) => format!("{n}.k"),
            (2, _, Some(r)) => format!("weight({r})"),
            (3, Some(n), _) => format!("labels({n})"),
            (4, _, Some(r)) => r,
            (5, Some(n), _) => format!("{n}.k * 2"),
            (6, _, Some(r)) => format!("type({r})"),
            (7, Some(n), _) => format!("properties({n})"),
            (8, Some(n), _) => format!("id({n})"),
            _ => format!("{}", rng.below(3)),
        }
    }

    fn aggregate(&mut self) -> String {
        let n = self.node_var();
        let r = self.rel_var();
        let rng = &mut self.rng;
        match (rng.below(12), n, r) {
            (0, ..) => "count(*)".into(),
            (1, Some(n), _) => format!("count({n}.k)"),
            (2, Some(n), _) => format!("sum({n}.k)"),
            (3, _, Some(r)) => format!("sum(weight({r}))"),
            (4, Some(n), _) => format!("min({n}.k)"),
            (5, Some(n), _) => format!("max({n})"),
            (6, Some(n), _) => format!("avg({n}.k)"),
            (7, Some(n), _) => format!("collect({n})"),
            (8, Some(n), _) => format!("collect(DISTINCT {n}.k)"),
            (9, Some(n), _) => format!("count(DISTINCT {n})"),
            (10, ..) => "count(*) * 2 + 1".into(),
            (11, Some(n), _) => format!("CASE WHEN count(*) > 1 THEN sum({n}.k) ELSE -1 END"),
            _ => "count(*)".into(),
        }
    }

    fn ret(&mut self) -> String {
        let mut items = Vec::new();
        let aggregating = self.rng.chance(40);
        let distinct = !aggregating && self.rng.chance(20);
        if aggregating {
            for _ in 0..self.rng.below(3) {
                items.push(self.plain_item());
            }
            for _ in 0..1 + self.rng.below(2) {
                items.push(self.aggregate());
            }
        } else {
            for _ in 0..1 + self.rng.below(3) {
                items.push(self.plain_item());
            }
        }
        // Some columns take the name of a variable, which they hide from ORDER BY.
        let mut columns: Vec<String> = Vec::new();
        for i in 0..items.len() {
            let hidden = if self.rng.chance(if aggregating { 50 } else { 75 }) {
                None
            } else if self.rng.chance(70) {
                self.node_var()
            } else {
                self.rel_var()
            };
            let name = hidden.filter(|v| !columns.contains(v));
            columns.push(name.unwrap_or_else(|| format!("c{i}")));
        }
        let body: Vec<String> = items
            .iter()
            .zip(&columns)
            .map(|(e, c)| format!("{e} AS {c}"))
            .collect();
        let mut text = format!(
            " RETURN {}{}",
            if distinct { "DISTINCT " } else { "" },
            body.join(", ")
        );
        if self.rng.chance(if aggregating { 70 } else { 45 }) {
            let keys: Vec<String> = (0..1 + self.rng.below(2))
                .map(|_| {
                    let c = &columns[self.rng.below(columns.len() as u64) as usize];
                    let key = match self.rng.below(10) {
                        // Aggregates read the rows of the group, everything else the columns
                        // first and then, without groups, the row.
                        0..=3 if aggregating => self.aggregate(),
                        0..=2 if !distinct => self.plain_item(),
                        4 => format!("{c} = {c}"),
                        5 => format!("{c}.k"),
                        _ => c.clone(),
                    };
                    let dir = if self.rng.chance(40) { " DESC" } else { "" };
                    format!("{key}{dir}")
                })
                .collect();
            write!(text, " ORDER BY {}", keys.join(", ")).unwrap();
        }
        if self.rng.chance(15) {
            write!(text, " SKIP {}", self.rng.below(3)).unwrap();
        }
        if self.rng.chance(15) {
            write!(text, " LIMIT {}", self.rng.below(4)).unwrap();
        }
        text
    }
}

fn random_query(seed: u64) -> String {
    let mut g = QueryGen {
        rng: Rng(seed | 1),
        nodes: Vec::new(),
        rels: Vec::new(),
    };
    for _ in 0..4 {
        g.rng.next();
    }
    let mut text = String::new();
    // A few queries use constructs that standing queries recompute.
    let unsupported = g.rng.below(14);
    let clauses = if g.rng.chance(25) { 2 } else { 1 };
    for c in 0..clauses {
        let patterns = if g.rng.chance(25) { 2 } else { 1 };
        let ps: Vec<String> = (0..patterns).map(|_| g.pattern()).collect();
        let optional = if c > 0 && unsupported == 0 {
            "OPTIONAL "
        } else {
            ""
        };
        write!(text, "{}MATCH {}", optional, ps.join(", ")).unwrap();
        if g.rng.chance(45) {
            write!(text, " WHERE {}", g.condition()).unwrap();
        }
        text.push(' ');
    }
    match unsupported {
        1 => text = text.replacen("]->", "*1..2]->", 1),
        2 => {
            if let Some(n) = g.node_var() {
                write!(text, "WITH {n} ").unwrap();
                g.nodes = vec![n];
                g.rels.clear();
            }
        }
        _ => {}
    }
    text.push_str(g.ret().trim_start());
    text
}

// ---------------------------------------------------------------------------------------------
// The oracle of change feeds: an independent multiset difference of fresh results, in the
// documented order of rows.

/// The documented order of values: by type (null, booleans, integers, floats, strings, lists,
/// maps), then by value.
fn value_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    let rank = |v: &Value| match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int(_) => 2,
        Value::Float(_) => 3,
        Value::Str(_) => 4,
        Value::List(_) => 5,
        Value::Map(_) => 6,
    };
    match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.total_cmp(y),
        (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::List(x), Value::List(y)) => row_order(x, y),
        (Value::Map(x), Value::Map(y)) => x
            .iter()
            .zip(y.iter())
            .map(|((kx, vx), (ky, vy))| kx.as_bytes().cmp(ky.as_bytes()).then(value_order(vx, vy)))
            .find(|o| o.is_ne())
            .unwrap_or(x.len().cmp(&y.len())),
        _ => rank(a).cmp(&rank(b)),
    }
}

fn row_order(a: &[Value], b: &[Value]) -> std::cmp::Ordering {
    a.iter()
        .zip(b)
        .map(|(x, y)| value_order(x, y))
        .find(|o| o.is_ne())
        .unwrap_or(a.len().cmp(&b.len()))
}

/// Rows of `new` not matched by an equal row of `old` (each matched once), and the rows of
/// `old` left unmatched, both sorted.
fn multiset_difference(
    old: &[Vec<Value>],
    new: &[Vec<Value>],
) -> (Vec<Vec<Value>>, Vec<Vec<Value>>) {
    let mut used = vec![false; old.len()];
    let mut added = Vec::new();
    for row in new {
        match (0..old.len()).find(|&i| !used[i] && old[i] == *row) {
            Some(i) => used[i] = true,
            None => added.push(row.clone()),
        }
    }
    let mut removed: Vec<Vec<Value>> = old
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|(r, _)| r.clone())
        .collect();
    added.sort_by(|x, y| row_order(x, y));
    removed.sort_by(|x, y| row_order(x, y));
    (added, removed)
}

fn check_changes(
    label: &str,
    got: &QueryChanges,
    old: &QueryResult,
    new: &QueryResult,
) -> Result<(), String> {
    let (added, removed) = multiset_difference(&old.rows, &new.rows);
    if got.added != added || got.removed != removed {
        return Err(format!(
            "{label}: changes differ from the multiset difference\nold {:?}\nnew {:?}\n\
             expected +{added:?} -{removed:?}\nactual   +{:?} -{:?}",
            old.rows, new.rows, got.added, got.removed
        ));
    }
    if got.columns != new.columns {
        return Err(format!("{label}: change feed columns differ"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Random histories.

#[derive(Clone, Debug)]
enum Edit {
    AddNode(u8),
    RemoveNode(u8),
    AddEdge(u8, u8, u8),
    RemoveEdge(u8, u8),
    SetWeight(u8, u8, u8),
    SetAttr(u8, i8),
    RemoveAttr(u8),
    SetLabel(u8, u8),
    SetType(u8, u8, u8),
    Commit,
    Branch(u8),
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        1 => (0u8..7).prop_map(Edit::AddNode),
        1 => (0u8..7).prop_map(Edit::RemoveNode),
        5 => (0u8..7, 0u8..7, 1u8..5).prop_map(|(a, b, w)| Edit::AddEdge(a, b, w)),
        3 => (0u8..7, 0u8..7).prop_map(|(a, b)| Edit::RemoveEdge(a, b)),
        1 => (0u8..7, 0u8..7, 1u8..5).prop_map(|(a, b, w)| Edit::SetWeight(a, b, w)),
        2 => (0u8..7, -1i8..5).prop_map(|(a, k)| Edit::SetAttr(a, k)),
        1 => (0u8..7).prop_map(Edit::RemoveAttr),
        1 => (0u8..7, 0u8..4).prop_map(|(a, l)| Edit::SetLabel(a, l)),
        1 => (0u8..7, 0u8..7, 0u8..3).prop_map(|(a, b, t)| Edit::SetType(a, b, t)),
        3 => Just(Edit::Commit),
        1 => (0u8..32).prop_map(Edit::Branch),
    ]
}

fn node(i: u8) -> String {
    format!("n{i}")
}

fn apply(g: &mut Graph, e: &Edit) {
    let _ = match e {
        Edit::AddNode(a) => g.add_node(&node(*a)),
        Edit::RemoveNode(a) => g.remove_node(&node(*a)),
        Edit::AddEdge(a, b, w) => g.add_edge(&node(*a), &node(*b), u64::from(*w)),
        Edit::RemoveEdge(a, b) => g.remove_edge(&node(*a), &node(*b)),
        Edit::SetWeight(a, b, w) => g.set_weight(&node(*a), &node(*b), u64::from(*w)),
        Edit::SetAttr(a, k) => match k {
            // A float, a string (type errors in arithmetic) and integers (0: division by zero).
            -1 => g.set_node_attr(&node(*a), "k", 2.5),
            4 => g.set_node_attr(&node(*a), "k", "s"),
            k => g.set_node_attr(&node(*a), "k", i64::from(*k)),
        },
        Edit::RemoveAttr(a) => g.remove_node_attr(&node(*a), "k"),
        Edit::SetLabel(a, l) => match l {
            0 => g.set_node_attr(&node(*a), "label", "A"),
            1 => g.set_node_attr(&node(*a), "label", "B"),
            2 => g.set_node_attr(
                &node(*a),
                "labels",
                Value::List(vec![Value::from("A"), Value::from("B")].into()),
            ),
            _ => g
                .remove_node_attr(&node(*a), "label")
                .and_then(|()| g.remove_node_attr(&node(*a), "labels")),
        },
        Edit::SetType(a, b, t) => match t {
            0 => g.set_edge_attr(&node(*a), &node(*b), "type", "T"),
            1 => g.set_edge_attr(&node(*a), &node(*b), "type", "U"),
            _ => g.remove_edge_attr(&node(*a), &node(*b), "type"),
        },
        Edit::Commit | Edit::Branch(_) => Ok(()),
    };
}

#[derive(Default)]
struct Tally {
    histories: u64,
    versions: u64,
    maintained: u64,
    incremental: u64,
    rebuilds: u64,
    errors: u64,
    feeds: u64,
    changed_rows: u64,
}

thread_local! {
    static TALLY: std::cell::RefCell<Tally> = std::cell::RefCell::new(Tally::default());
}

/// A standing query on a version (or the error a fresh query raises there).
type Indexed = Result<StandingQuery, Error>;

fn same_error(a: &Error, b: &Error) -> bool {
    a.to_string() == b.to_string()
}

/// Checks a standing query on `s` against the fresh result.
fn check(label: &str, got: &Indexed, fresh: &Result<QueryResult, Error>) -> Result<(), String> {
    match (got, fresh) {
        (Ok(sq), Ok(want)) => {
            let result = sq.result();
            if result != *want {
                return Err(format!(
                    "{label}: result differs from a fresh query\nexpected {:?}\nactual   {:?}\n\
                     mode {:?} stats {:?}",
                    want.rows,
                    result.rows,
                    sq.mode(),
                    sq.stats()
                ));
            }
            if sq.row_count() != want.rows.len() {
                return Err(format!("{label}: row_count {}", sq.row_count()));
            }
            if sq.mode() == UpdateMode::Rebuild && sq.stats().reason.is_none() {
                return Err(format!("{label}: a rebuild without a reason"));
            }
            Ok(())
        }
        (Err(e), Err(f)) if same_error(e, f) => Ok(()),
        (got, fresh) => Err(format!(
            "{label}: expected {:?}, got {:?}",
            fresh.as_ref().map(|r| &r.rows),
            got.as_ref().map(|sq| sq.result().rows)
        )),
    }
}

fn run_history(seed: u64, directed: bool, edits: &[Edit]) -> Result<(), String> {
    let text = random_query(seed);
    let params = BTreeMap::new();
    let ctx = |what: &str| format!("{what}\nquery: {text}");
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    for i in 0..5 {
        g.add_node(&node(i)).unwrap();
    }
    for i in 0..5u8 {
        let _ = g.add_edge(&node(i), &node((i + 1) % 5), u64::from(i % 3 + 1));
    }
    let _ = g.add_edge(&node(0), &node(2), 2);
    g.set_node_attr("n0", "label", "A").unwrap();
    g.set_node_attr("n1", "k", 1).unwrap();
    g.set_node_attr("n2", "k", 2).unwrap();
    g.set_edge_attr("n0", "n1", "type", "T").unwrap();
    let root = g.commit("root");
    let fresh = |s: &Snapshot| query(s, &text, &params);
    let build = |s: &Snapshot, policy| -> Indexed {
        StandingQuery::build_with(
            s,
            &text,
            &params,
            StandingOptions::new().with_policy(policy),
        )
    };
    let root_fresh = fresh(&root);
    let root_dynamic = build(&root, UpdatePolicy::Dynamic);
    check("root build", &root_dynamic, &root_fresh).map_err(|e| ctx(&e))?;
    if let Err(Error::QuerySyntax { .. }) = &root_fresh {
        return Err(ctx("the generator wrote a malformed query"));
    }
    // (snapshot, fresh result, dynamic chain, conservative chain)
    let mut versions = vec![(
        root.clone(),
        root_fresh,
        root_dynamic.clone(),
        build(&root, UpdatePolicy::Conservative),
    )];
    let mut rng = Rng(seed.rotate_left(29) | 1);
    let mut current = 0;
    let mut ws = root.branch();
    let mut edits_left = edits.to_vec();
    edits_left.push(Edit::Commit);
    for e in &edits_left {
        match e {
            Edit::Branch(k) => {
                current = *k as usize % versions.len();
                ws = versions[current].0.branch();
            }
            Edit::Commit => {
                let s = ws.commit("step");
                let want = fresh(&s);
                let (_, parent_fresh, pd, pc) = &versions[current];
                let step = |idx: &Indexed| -> Indexed {
                    match idx {
                        Ok(sq) => sq.at(&s),
                        Err(_) => build(&s, UpdatePolicy::Dynamic),
                    }
                };
                let d = step(pd);
                let c = step(pc);
                let jump = step(&root_dynamic);
                if let (Ok(_), Ok(_), Ok(d), Ok(c)) = (pd, pc, &d, &c) {
                    let (d, c) = (d.stats(), c.stats());
                    if (d.changed_nodes, d.changed_edges) != (c.changed_nodes, c.changed_edges) {
                        return Err(ctx("the policies count different changes"));
                    }
                }
                for (label, idx) in [
                    ("dynamic update", &d),
                    ("conservative update", &c),
                    ("jump from the root", &jump),
                ] {
                    check(label, idx, &want).map_err(|e| ctx(&e))?;
                }
                // The change feed from the parent version, and from a retained version.
                if let (Ok(p), Ok(child), Ok(old), Ok(new)) = (pd, &d, parent_fresh, &want) {
                    let feed = p.changes(child).map_err(|e| ctx(&e.to_string()))?;
                    check_changes("feed from the parent", &feed, old, new).map_err(|e| ctx(&e))?;
                    let back = child.changes(p).map_err(|e| ctx(&e.to_string()))?;
                    check_changes("feed back to the parent", &back, new, old)
                        .map_err(|e| ctx(&e))?;
                    TALLY.with(|t| {
                        let mut t = t.borrow_mut();
                        t.feeds += 2;
                        t.changed_rows += (feed.added.len() + feed.removed.len()) as u64;
                    });
                }
                let other = rng.below(versions.len() as u64) as usize;
                if let (Ok(o), Ok(child), Ok(old), Ok(new)) =
                    (&versions[other].2, &c, &versions[other].1, &want)
                {
                    let feed = o.changes(child).map_err(|e| ctx(&e.to_string()))?;
                    check_changes("feed from another version", &feed, old, new)
                        .map_err(|e| ctx(&e))?;
                    TALLY.with(|t| t.borrow_mut().feeds += 1);
                }
                TALLY.with(|t| {
                    let mut t = t.borrow_mut();
                    t.versions += 1;
                    match &d {
                        Ok(sq) => {
                            t.maintained += u64::from(sq.is_maintained());
                            match sq.mode() {
                                UpdateMode::Incremental => t.incremental += 1,
                                _ => t.rebuilds += 1,
                            }
                        }
                        Err(_) => t.errors += 1,
                    }
                });
                versions.push((s.clone(), want, d, c));
                current = versions.len() - 1;
                ws = s.branch();
            }
            other => apply(&mut ws, other),
        }
    }
    // A timeline from the root along the last branch's lineage.
    let tip = &versions[current].0;
    let chain: Vec<Snapshot> = {
        let mut chain = Vec::new();
        for (s, ..) in &versions {
            if s.is_ancestor_of(tip) && !s.same_version(&root) {
                chain.push(s.clone());
            }
        }
        chain.sort_by_key(|s| s.depth());
        chain
    };
    if let Ok(sq) = &root_dynamic {
        let results: Vec<Result<QueryResult, Error>> = chain.iter().map(&fresh).collect();
        if results.iter().all(Result::is_ok) {
            let line = sq.timeline(&chain).map_err(|e| ctx(&e.to_string()))?;
            let mut previous = fresh(&root).map_err(|e| ctx(&e.to_string()))?;
            for (i, (changes, want)) in line.iter().zip(results).enumerate() {
                let want = want.expect("checked");
                if changes.version_id != chain[i].version_id() {
                    return Err(ctx("a timeline entry names another version"));
                }
                check_changes(&format!("timeline step {i}"), changes, &previous, &want)
                    .map_err(|e| ctx(&e))?;
                previous = want;
            }
        }
    }
    TALLY.with(|t| t.borrow_mut().histories += 1);
    Ok(())
}

fn campaign(name: &str, directed: bool, default_seed: u64) {
    let cases = std::env::var("CHRONOGRAPH_STANDING_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let seed = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seed);
    let mut runner = TestRunner::new(Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        max_shrink_iters: 4096,
        ..Config::default()
    });
    let strategy = (any::<u64>(), prop::collection::vec(edit(), 8..48));
    let result = runner.run(&strategy, |(query_seed, edits)| {
        run_history(query_seed, directed, &edits).map_err(TestCaseError::fail)
    });
    TALLY.with(|t| {
        let t = t.borrow();
        eprintln!(
            "[standing campaign] {name}: seed={seed} histories={} versions={} maintained={} \
             incremental={} rebuilds={} errors={} feeds={} changed_rows={}",
            t.histories,
            t.versions,
            t.maintained,
            t.incremental,
            t.rebuilds,
            t.errors,
            t.feeds,
            t.changed_rows
        );
    });
    if let Err(e) = result {
        panic!("{name} failed (seed {seed}): {e}");
    }
}

#[test]
fn random_queries_on_directed_histories() {
    campaign("random_queries_on_directed_histories", true, 0x57A0_D106);
}

#[test]
fn random_queries_on_undirected_histories() {
    campaign("random_queries_on_undirected_histories", false, 0x57A0_0D26);
}

// ---------------------------------------------------------------------------------------------
// Counters, policies, fallbacks, errors and sharing on small graphs.

fn no_params() -> BTreeMap<String, Value> {
    BTreeMap::new()
}

fn standing(s: &Snapshot, text: &str, policy: UpdatePolicy) -> StandingQuery {
    StandingQuery::build_with(
        s,
        text,
        &no_params(),
        StandingOptions::new().with_policy(policy),
    )
    .unwrap()
}

fn rows(sq: &StandingQuery) -> Vec<Vec<Value>> {
    sq.result().rows
}

fn strs(items: &[&[&str]]) -> Vec<Vec<Value>> {
    items
        .iter()
        .map(|r| r.iter().map(|x| Value::from(*x)).collect())
        .collect()
}

fn assert_fresh(sq: &StandingQuery) {
    let fresh = query(sq.snapshot(), sq.text(), sq.params()).unwrap();
    assert_eq!(sq.result(), fresh, "{}", sq.text());
}

const TRIANGLES: &str = "MATCH (a)-->(b)-->(c)-->(a) RETURN a, b, c";

/// The counters of an update that closes a directed triangle, counted by hand: one changed edge
/// seeds each of the three edge steps; the prefixes before steps 2 and 3 are found from the
/// seed (one and two adjacency entries), and each replay tries 4 nodes and 3 edges.
#[test]
fn an_update_counts_its_seeds_matches_and_rows() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y", "z", "w"]).unwrap();
    g.add_edges([("x", "y", 1), ("y", "z", 1)]).unwrap();
    let sq = standing(&g.commit(""), TRIANGLES, UpdatePolicy::Dynamic);
    assert!(rows(&sq).is_empty());
    assert_eq!(sq.mode(), UpdateMode::Build);
    g.add_edge("z", "x", 1).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(
        rows(&next),
        strs(&[&["x", "y", "z"], &["y", "z", "x"], &["z", "x", "y"]])
    );
    let st = next.stats();
    assert_eq!(
        (st.version_steps, st.changed_nodes, st.changed_edges),
        (1, 0, 1)
    );
    assert_eq!((st.seeds, st.delta_rows), (3, 3));
    assert_eq!(
        (st.added_rows, st.removed_rows, st.affected_groups),
        (3, 0, 0)
    );
    assert_eq!(st.work, 8 + 9 + 10);
    assert!(st.copied_blocks > 0 && st.reason.is_none());
    // Removing it again loses the three matches, found on the previous version.
    g.remove_edge("x", "y").unwrap();
    let gone = next.at(&g.commit("")).unwrap();
    assert_eq!(gone.mode(), UpdateMode::Incremental);
    assert!(rows(&gone).is_empty());
    assert_eq!((gone.stats().delta_rows, gone.stats().removed_rows), (3, 3));
    let feed = next.changes(&gone).unwrap();
    assert_eq!(
        feed.removed,
        strs(&[&["x", "y", "z"], &["y", "z", "x"], &["z", "x", "y"]])
    );
    assert!(feed.added.is_empty());
}

#[test]
fn the_conservative_policy_rebuilds_on_removals_and_changes_it_reads() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y", "z"]).unwrap();
    g.add_edges([("x", "y", 1), ("y", "z", 1), ("z", "x", 1)])
        .unwrap();
    g.set_node_attr("x", "label", "City").unwrap();
    let base = g.commit("");
    let sq = StandingQuery::build(&base, "MATCH (a:City)-->(b) RETURN a, b", &no_params()).unwrap();
    assert_eq!(sq.policy(), UpdatePolicy::Conservative);
    // Insertions, and changes the query does not read, are maintained.
    let mut w = base.branch();
    w.add_node("v").unwrap();
    w.add_node_with_attrs("u", [("label", Value::from("City"))])
        .unwrap();
    w.add_edge("u", "v", 1).unwrap();
    w.set_weight("x", "y", 5).unwrap();
    w.set_node_attr("y", "pop", 3).unwrap();
    let grown = sq.at(&w.commit("")).unwrap();
    assert_eq!(grown.mode(), UpdateMode::Incremental);
    assert_eq!(rows(&grown), strs(&[&["u", "v"], &["x", "y"]]));
    for (edit, reason) in [
        (0, "edge (\"x\", \"y\") removed"),
        (1, "node \"z\" removed"),
        (2, "attribute \"label\" of node \"y\" changed"),
    ] {
        let mut w = base.branch();
        match edit {
            0 => w.remove_edge("x", "y").unwrap(),
            1 => w.remove_node("z").unwrap(),
            _ => w.set_node_attr("y", "label", "City").unwrap(),
        }
        let target = w.commit("");
        let moved = sq.at(&target).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Rebuild);
        let why = moved.stats().reason.clone().unwrap();
        assert!(why.starts_with(reason), "{why}");
        assert_fresh(&moved);
        let dynamic = sq.with_policy(UpdatePolicy::Dynamic).at(&target).unwrap();
        assert_eq!(dynamic.mode(), UpdateMode::Incremental);
        assert_eq!(dynamic.result(), moved.result());
    }
}

#[test]
fn queries_standing_queries_do_not_maintain_are_recomputed_with_a_reason() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    for (text, construct) in [
        (
            "MATCH (x) OPTIONAL MATCH (x)-->(y) RETURN x, y",
            "OPTIONAL MATCH",
        ),
        (
            "MATCH (x)-[*1..2]->(y) RETURN x, y",
            "a variable-length relationship",
        ),
        ("MATCH (x) WITH x WHERE x.k IS NULL RETURN x", "WITH"),
        ("UNWIND [1, 2] AS i MATCH (x) RETURN i, x", "UNWIND"),
        (
            "MATCH (x) RETURN x UNION MATCH (x)-->(y) RETURN y AS x",
            "UNION",
        ),
        (
            "MATCH (x) WHERE (x)-->() RETURN x",
            "a pattern predicate or an EXISTS subquery",
        ),
        (
            "MATCH (x)-[r]->(y), (y)-[r]->(z) RETURN x",
            "a relationship variable bound twice",
        ),
    ] {
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        assert!(!sq.is_maintained(), "{text}");
        assert_eq!(sq.mode(), UpdateMode::Build);
        assert_fresh(&sq);
        let mut w = base.branch();
        w.add_edge("c", "a", 1).unwrap();
        let next = sq.at(&w.commit("")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Rebuild);
        let why = next.stats().reason.clone().unwrap();
        assert!(why.contains(construct), "{text}: {why}");
        assert_fresh(&next);
    }
}

/// What the commits changed is counted whether an update is maintained, refused by the policy or
/// never tried, as far as the query reads it (in any of its clauses and subqueries).
#[test]
fn changes_are_counted_however_the_result_is_obtained() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    g.set_node_attr("a", "k", 1).unwrap();
    g.set_node_attr("b", "unread", 1).unwrap();
    g.set_weight("a", "b", 2).unwrap();
    g.remove_edge("b", "c").unwrap();
    let changed = g.commit("");
    // Two commits whose changes cancel out.
    let mut back = base.branch();
    back.remove_edge("b", "c").unwrap();
    back.commit("");
    back.add_edge("b", "c", 1).unwrap();
    let back = back.commit("");
    for (text, nodes) in [
        ("MATCH (x)-->(y) RETURN x, y", 0),
        ("MATCH (x) RETURN x.k", 1),
        ("MATCH (x) OPTIONAL MATCH (x)-->(y) RETURN x, y", 0),
        ("MATCH (x) WITH x WHERE x.k IS NULL RETURN x", 1),
        ("MATCH (x) WITH x.k AS k RETURN k", 1),
        ("MATCH (x) UNWIND [x.k] AS k RETURN k", 1),
        (
            "MATCH (x) RETURN x UNION MATCH (x) WHERE x.k = 1 RETURN x",
            1,
        ),
        (
            "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WHERE x.k = 1 } RETURN x",
            1,
        ),
    ] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let sq = standing(&base, text, policy);
            for (target, want) in [(&changed, (nodes, 1)), (&back, (0, 0))] {
                let moved = sq.at(target).unwrap();
                assert_fresh(&moved);
                let st = moved.stats();
                let got = (st.changed_nodes, st.changed_edges);
                assert_eq!(got, want, "{text}, {policy:?}: {:?}", st.mode);
            }
        }
    }
}

/// A page ordered by an aggregate, with a column that has the name of the variable it reads.
#[test]
fn a_column_does_not_hide_a_variable_from_an_aggregate() {
    let mut g = Graph::directed();
    for (id, v) in [("a", 1), ("b", 2)] {
        g.add_node_with_attrs(id, [("v", Value::from(v))]).unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "a", 1)]).unwrap();
    let base = g.commit("");
    g.set_node_attr("a", "v", 3).unwrap();
    let next = g.commit("");
    // Each node with the value of the other one: b has 1 and later 3, a has 2.
    for key in ["sum(n.v)", "min(n.v)", "avg(n.v)", "collect(n.v)"] {
        for column in ["n", "x"] {
            let text = format!(
                "MATCH (n)-->(m) RETURN m AS {column}, count(*) AS c ORDER BY {key} LIMIT 1"
            );
            for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
                let sq = standing(&base, &text, policy);
                assert!(sq.is_maintained());
                assert_eq!(rows(&sq), [[Value::from("b"), Value::Int(1)]], "{text}");
                assert_fresh(&sq);
                let moved = sq.at(&next).unwrap();
                assert_eq!(rows(&moved), [[Value::from("a"), Value::Int(1)]], "{text}");
                assert_fresh(&moved);
                let changes = sq.changes(&moved).unwrap();
                assert_eq!((changes.added, changes.removed), (rows(&moved), rows(&sq)));
            }
        }
    }
    // The column is a number: that is no error for the aggregate, in either evaluation.
    let text = "MATCH (n) RETURN n.v AS n, count(*) AS c ORDER BY count(n.v), n";
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert_fresh(&sq);
    assert_fresh(&sq.at(&next).unwrap());
    // Outside the aggregate it is one, in both.
    let text = "MATCH (n) RETURN n.v AS n, count(*) AS c ORDER BY n.w";
    let fresh = query(&base, text, &no_params()).unwrap_err();
    let built = StandingQuery::build(&base, text, &no_params()).unwrap_err();
    assert!(same_error(&fresh, &built), "{built}");
}

/// The standing matcher recurses once per step of the patterns, so longer ones are evaluated like
/// a query, which does not.
#[test]
fn patterns_of_more_than_128_steps_are_recomputed() {
    let steps = 300;
    let ids: Vec<String> = (0..=steps).map(|i| format!("v{i:03}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    for w in ids.windows(2) {
        g.add_edge(&w[0], &w[1], 1).unwrap();
    }
    let base = g.commit("");
    // A path of n steps after the first node.
    let path = |n: usize| format!("MATCH (a){} RETURN count(*) AS n", "-->()".repeat(n));
    for (n, maintained) in [(127, true), (128, false), (300, false)] {
        let sq = standing(&base, &path(n), UpdatePolicy::Dynamic);
        assert_eq!(sq.is_maintained(), maintained, "{n}");
        assert_eq!(rows(&sq), [[Value::Int((steps - n) as i64 + 1)]]);
        let mut w = base.branch();
        w.remove_edge(&ids[0], &ids[1]).unwrap();
        let next = sq.at(&w.commit("")).unwrap();
        assert_eq!(rows(&next), [[Value::Int((steps - n) as i64)]]);
        assert_fresh(&next);
        let why = next.stats().reason.clone().unwrap_or_default();
        assert_eq!(
            why.contains("more than 128 nodes and relationships"),
            !maintained,
            "{why}"
        );
    }
    // Many patterns and clauses count together.
    let text = format!("MATCH (a){} RETURN a", " MATCH (a), (a)".repeat(64));
    assert!(!standing(&base, &text, UpdatePolicy::Dynamic).is_maintained());
}

#[test]
fn an_update_beyond_its_budget_rebuilds() {
    let n = 5000;
    let ids: Vec<String> = (0..n).map(|i| format!("v{i:05}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    for w in ids.windows(2) {
        g.add_edge(&w[0], &w[1], 1).unwrap();
    }
    let sq = standing(
        &g.commit(""),
        "MATCH (a)-->(b) RETURN count(*) AS n",
        UpdatePolicy::Dynamic,
    );
    assert_eq!(rows(&sq), vec![vec![Value::Int(n as i64 - 1)]]);
    let build_work = sq.stats().work;
    // One edge: a small update.
    g.remove_edge(&ids[0], &ids[1]).unwrap();
    let small = sq.at(&g.commit("")).unwrap();
    assert_eq!(small.mode(), UpdateMode::Incremental);
    assert!(small.stats().work < 10, "{:?}", small.stats());
    // Every edge: more work than a fresh evaluation.
    for w in ids.windows(2).skip(1) {
        g.remove_edge(&w[0], &w[1]).unwrap();
    }
    let big = small.at(&g.commit("")).unwrap();
    assert_eq!(big.mode(), UpdateMode::Rebuild);
    let why = big.stats().reason.clone().unwrap();
    assert!(
        why.contains(&format!("budget of {build_work} units")),
        "{why}"
    );
    assert_eq!(rows(&big), vec![vec![Value::Int(0)]]);
    assert_fresh(&big);
}

#[test]
fn updates_raise_the_errors_a_fresh_query_raises() {
    // The condition is checked as soon as y is bound, for every edge into y, whether or not
    // the match completes: a zero k anywhere raises.
    let text = "MATCH (x)-->(y)-->(z) WHERE 10 / y.k > 1 RETURN x, z";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.set_node_attr("b", "k", 5).unwrap();
    let base = g.commit("");
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert!(rows(&sq).is_empty());
    for edit in 0..2 {
        let mut w = base.branch();
        if edit == 0 {
            w.set_node_attr("b", "k", 0).unwrap();
        } else {
            w.add_node_with_attrs("d", [("k", Value::Int(0))]).unwrap();
            w.add_edge("c", "d", 1).unwrap();
        }
        let target = w.commit("");
        let fresh = query(&target, text, &no_params()).unwrap_err();
        let got = sq.at(&target).unwrap_err();
        assert_eq!(got.to_string(), fresh.to_string());
        assert!(got.to_string().contains("division by zero"), "{got}");
    }
    // A valid change is maintained afterwards.
    let mut w = base.branch();
    w.add_edge("b", "c", 1).unwrap();
    let next = sq.at(&w.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(rows(&next), strs(&[&["a", "c"]]));
}

#[test]
fn an_error_after_the_page_makes_the_query_recomputed_until_it_disappears() {
    let text = "MATCH (n) RETURN 10 / n.k AS x LIMIT 1";
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("k", Value::Int(5))]).unwrap();
    g.add_node_with_attrs("b", [("k", Value::Int(0))]).unwrap();
    let base = g.commit("");
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert_eq!(rows(&sq), vec![vec![Value::Int(2)]]);
    assert!(!sq.is_maintained());
    g.set_node_attr("b", "k", 1).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert!(next.is_maintained());
    assert!(
        next.stats()
            .reason
            .clone()
            .unwrap()
            .starts_with("the previous version")
    );
    g.add_node_with_attrs("0", [("k", Value::Int(2))]).unwrap();
    let again = next.at(&g.commit("")).unwrap();
    assert_eq!(again.mode(), UpdateMode::Incremental);
    assert_eq!(rows(&again), vec![vec![Value::Int(5)]]);
}

#[test]
fn aggregates_are_evaluated_only_where_the_query_evaluates_them() {
    // sum(n.k) of a string raises, but only for groups whose count exceeds 1.
    let text = "MATCH (n) RETURN n.g AS g, CASE WHEN count(*) > 1 THEN sum(n.k) ELSE 0 END AS s \
                ORDER BY g";
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("g", Value::Int(1)), ("k", Value::from("text"))])
        .unwrap();
    g.add_node_with_attrs("b", [("g", Value::Int(2)), ("k", Value::Int(4))])
        .unwrap();
    g.add_node_with_attrs("c", [("g", Value::Int(2)), ("k", Value::Int(5))])
        .unwrap();
    let base = g.commit("");
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert_eq!(
        rows(&sq),
        vec![
            vec![Value::Int(1), Value::Int(0)],
            vec![Value::Int(2), Value::Int(9)]
        ]
    );
    let mut w = base.branch();
    w.add_node_with_attrs("d", [("g", Value::Int(1)), ("k", Value::Int(1))])
        .unwrap();
    let target = w.commit("");
    let fresh = query(&target, text, &no_params()).unwrap_err();
    assert_eq!(sq.at(&target).unwrap_err().to_string(), fresh.to_string());
    let mut w = base.branch();
    w.set_node_attr("c", "k", 10).unwrap();
    let next = sq.at(&w.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.stats().affected_groups, 1);
    assert_eq!(rows(&next)[1], vec![Value::Int(2), Value::Int(14)]);
}

#[test]
fn groups_count_sum_and_recompute_what_counts_cannot_give() {
    let text = "MATCH (a)-[r]->(b) RETURN a, count(*) AS n, sum(weight(r)) AS w, min(b) AS first, \
                collect(b) AS all, avg(weight(r)) AS mean ORDER BY n DESC, a";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("a", "c", 2), ("b", "c", 3), ("a", "d", 4)])
        .unwrap();
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    assert_fresh(&sq);
    g.remove_edge("a", "b").unwrap();
    g.add_edge("c", "d", 7).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.stats().affected_groups, 2);
    assert_fresh(&next);
    assert_eq!(
        rows(&next)[0],
        vec![
            Value::from("a"),
            Value::Int(2),
            Value::Int(6),
            Value::from("c"),
            Value::from(vec![Value::from("c"), Value::from("d")]),
            Value::Float(3.0)
        ]
    );
    // A global aggregate keeps its row when nothing matches.
    let total = standing(
        sq.snapshot(),
        "MATCH (a)-->(b) RETURN count(*) AS n, collect(a) AS l",
        UpdatePolicy::Dynamic,
    );
    let mut w = next.snapshot().branch();
    for (u, v, _) in next.snapshot().edges() {
        w.remove_edge(&u, &v).unwrap();
    }
    let empty = total.at(&w.commit("")).unwrap();
    assert_eq!(
        rows(&empty),
        vec![vec![Value::Int(0), Value::from(Vec::<Value>::new())]]
    );
    assert_fresh(&empty);
}

/// A match that moves from one group to another keeps its key, so the row of the group it
/// joins can take the position of the row of the group it left.
#[test]
fn regression_a_match_moving_between_groups_keeps_both_rows_right() {
    let text = "MATCH (a)-[r]->(c:A) RETURN DISTINCT weight(r) AS w, c.k AS k";
    let mut g = Graph::directed();
    g.add_nodes(["n0", "n1", "n2"]).unwrap();
    g.add_edges([("n1", "n0", 1), ("n2", "n0", 2)]).unwrap();
    g.set_node_attr("n0", "label", "A").unwrap();
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    assert_eq!(
        rows(&sq),
        vec![
            vec![Value::Int(1), Value::Null],
            vec![Value::Int(2), Value::Null]
        ]
    );
    g.set_node_attr("n0", "k", 0).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(
        rows(&next),
        vec![
            vec![Value::Int(1), Value::Int(0)],
            vec![Value::Int(2), Value::Int(0)]
        ]
    );
    assert_eq!(next.stats().affected_groups, 4);
}

#[test]
fn both_directions_and_self_loops_keep_the_order_of_a_fresh_query() {
    for directed in [true, false] {
        let mut g = if directed {
            Graph::directed()
        } else {
            Graph::undirected()
        };
        g.add_nodes(["b", "a", "c"]).unwrap();
        g.add_edges([("a", "b", 1), ("c", "a", 1)]).unwrap();
        let text = "MATCH (x)-[r]-(y) RETURN x, r, y, weight(r) AS w";
        let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
        assert_fresh(&sq);
        if directed {
            g.add_edge("b", "a", 2).unwrap();
        }
        g.add_edge("c", "c", 3).unwrap();
        g.set_weight("a", "b", 9).unwrap();
        let next = sq.at(&g.commit("")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_fresh(&next);
    }
}

#[test]
fn multigraphs_are_read_through_their_projected_edges() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_parallel_edge("a", "b", None, 5, Vec::<(&str, Value)>::new())
        .unwrap();
    g.add_parallel_edge("b", "c", None, 2, Vec::<(&str, Value)>::new())
        .unwrap();
    let text = "MATCH (x)-[r]->(y) RETURN x, y, weight(r) AS w, size(keys(r)) AS parallel";
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    assert_fresh(&sq);
    g.add_parallel_edge("a", "b", Some("fast"), 1, Vec::<(&str, Value)>::new())
        .unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_fresh(&next);
    assert_eq!(rows(&next)[0][2..], [Value::Int(1), Value::Int(2)]);
    g.remove_parallel_edge("b", "c", "0").unwrap();
    let gone = next.at(&g.commit("")).unwrap();
    assert_eq!(gone.mode(), UpdateMode::Incremental);
    assert_eq!(gone.row_count(), 1);
    assert_fresh(&gone);
}

#[test]
fn versions_share_the_rows_an_update_does_not_touch() {
    let n = 20_000;
    let ids: Vec<String> = (0..n).map(|i| format!("v{i:05}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    for w in ids.windows(2) {
        g.add_edge(&w[0], &w[1], 1).unwrap();
    }
    let sq = standing(
        &g.commit(""),
        "MATCH (a)-->(b) RETURN a, b",
        UpdatePolicy::Dynamic,
    );
    g.add_edge(&ids[10], &ids[5000], 1).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.row_count(), n);
    let (shared, total) = next.shared_rows(&sq);
    // One path of the persistent result is copied (a leaf and its ancestors, and the nodes a
    // split adds); every other node is shared.
    assert_eq!(total - shared, next.stats().copied_blocks as usize);
    assert!(next.stats().copied_blocks <= 8, "{:?}", next.stats());
    assert_eq!(sq.row_count(), n - 1, "the earlier version is unchanged");
}

#[test]
fn change_feeds_compare_versions_of_one_query_in_one_lineage() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("");
    let sq = standing(&base, "MATCH (x)-->(y) RETURN x, y", UpdatePolicy::Dynamic);
    let other = standing(&base, "MATCH (x)-->(y) RETURN y, x", UpdatePolicy::Dynamic);
    assert!(matches!(sq.changes(&other), Err(Error::InvalidArgument(_))));
    let mut g2 = Graph::directed();
    g2.add_nodes(["a", "b"]).unwrap();
    let elsewhere = standing(
        &g2.commit(""),
        "MATCH (x)-->(y) RETURN x, y",
        UpdatePolicy::Dynamic,
    );
    assert!(matches!(
        sq.changes(&elsewhere),
        Err(Error::UnrelatedLineage)
    ));
    assert!(matches!(
        sq.at(elsewhere.snapshot()),
        Err(Error::UnrelatedLineage)
    ));
    // Siblings, ancestors and the same version.
    let mut left = base.branch();
    left.add_node("c").unwrap();
    left.add_edge("b", "c", 1).unwrap();
    let left = sq.at(&left.commit("")).unwrap();
    let mut right = base.branch();
    right.remove_edge("a", "b").unwrap();
    right.add_edge("b", "a", 1).unwrap();
    let right = sq.at(&right.commit("")).unwrap();
    let feed = left.changes(&right).unwrap();
    assert_eq!(feed.added, strs(&[&["b", "a"]]));
    assert_eq!(feed.removed, strs(&[&["a", "b"], &["b", "c"]]));
    assert_eq!(feed.version_id, right.version_id());
    assert!(matches!(left.at(&base), Err(Error::NotDescendant { .. })));
    let same = sq.at(&base).unwrap();
    let none = sq.changes(&same).unwrap();
    assert!(none.added.is_empty() && none.removed.is_empty());
    // A row lost and regained unchanged is no change.
    let mut w = base.branch();
    w.set_weight("a", "b", 7).unwrap();
    let reweighted = standing(
        &base,
        "MATCH (x)-[r]->(y) RETURN x, y",
        UpdatePolicy::Dynamic,
    );
    let moved = reweighted.at(&w.commit("")).unwrap();
    assert_eq!(
        moved.stats().delta_rows,
        0,
        "weights the query does not read change nothing"
    );
    let text = "MATCH (x)-[r]->(y) WHERE weight(r) > 0 RETURN x, y";
    let reads = standing(&base, text, UpdatePolicy::Dynamic);
    let moved = reads.at(w.head().as_ref().unwrap()).unwrap();
    assert_eq!(moved.stats().delta_rows, 2);
    let feed = reads.changes(&moved).unwrap();
    assert!(feed.added.is_empty() && feed.removed.is_empty());
}

#[test]
fn timelines_list_the_changes_of_each_version() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let base = g.commit("");
    let sq = standing(
        &base,
        "MATCH (x)-->(y) RETURN count(*) AS n",
        UpdatePolicy::Dynamic,
    );
    let mut versions = Vec::new();
    g.add_edge("a", "b", 1).unwrap();
    versions.push(g.commit("1"));
    versions.push(g.commit("empty"));
    g.add_edge("b", "c", 1).unwrap();
    g.remove_edge("a", "b").unwrap();
    versions.push(g.commit("3"));
    let line = sq.timeline(&versions).unwrap();
    let n = |i: i64| vec![vec![Value::Int(i)]];
    assert_eq!(line.len(), 3);
    assert_eq!(
        (line[0].added.clone(), line[0].removed.clone()),
        (n(1), n(0))
    );
    assert!(line[1].added.is_empty() && line[1].removed.is_empty());
    assert!(line[2].added.is_empty() && line[2].removed.is_empty());
    assert_eq!(line[2].version_id, versions[2].version_id());
    assert!(
        sq.timeline(&[versions[2].clone(), versions[0].clone()])
            .is_err()
    );
}
