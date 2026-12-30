//! Standing queries: random queries on random version histories (insertions, deletions, weight,
//! attribute, label and type changes, parallel edges, branches, `merge`, `revert`, `rebase` and
//! `amend`), checked at every version against a fresh
//! `query` — row for row, in order, errors included — for updates under both policies and for
//! jumps from the root, and every change feed against an independent multiset difference of
//! fresh results (from the parent, from a retained sibling or ancestor, along a timeline).
//! Then exact counters, policies, budgets, fallbacks, error fidelity and sharing on small
//! graphs. The rows of the random queries also check what `column_kinds` says of their columns.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use chronograph_core::query::{
    ColumnKind, ExplainOptions, PlanStep, QueryChanges, QueryOptions, StandingOptions,
    StandingQuery, column_kinds, explain_with, query_history, query_with,
};
use chronograph_core::{
    Error, Graph, QueryResult, Snapshot, UpdateMode, UpdatePolicy, Value, amend, cancel, diff,
    merge, query, rebase, revert,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

use common::small_stack;

#[path = "common/failing.rs"]
mod failing;
use failing::{CAN_FAIL, named};

// ---------------------------------------------------------------------------------------------
// Random queries.

#[derive(Default)]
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

/// Writes queries whose variables are in scope and used as what they are.
#[derive(Default)]
struct QueryGen {
    rng: Rng,
    nodes: Vec<String>,
    rels: Vec<String>,
    /// Relationships of variable length.
    trails: Vec<String>,
    /// Paths: the names of whole patterns.
    paths: Vec<String>,
    /// Numbers, strings and nulls.
    values: Vec<String>,
    /// Lists of nodes.
    lists: Vec<String>,
    names: usize,
    /// How many subqueries this is within.
    within: u32,
}

/// Marks around a condition that can fail. Its twin (see `fresh` in [`run_history`]) counts as one that can, whatever
/// it consists of, because arithmetic can fail. (To a filter null is false.)
const CHECK: [&str; 2] = ["/*(*/", "/*)*/"];

/// A name that only quotes allow, of a form that a planner might make up for itself.
fn odd_name(i: usize) -> String {
    format!("`\0{i}`")
}

impl QueryGen {
    fn fresh(&mut self, prefix: &str) -> String {
        self.names += 1;
        if self.rng.chance(8) {
            return odd_name(self.names);
        }
        format!("{prefix}{}", self.names)
    }

    fn any(&mut self, from: fn(&Self) -> &Vec<String>) -> Option<String> {
        let n = from(self).len() as u64;
        if n == 0 {
            return None;
        }
        let i = self.rng.below(n) as usize;
        Some(from(self)[i].clone())
    }

    fn node(&mut self) -> String {
        let var = if self.rng.chance(20) {
            String::new()
        } else if !self.nodes.is_empty() && self.rng.chance(if self.within > 0 { 55 } else { 35 }) {
            self.node_var().unwrap()
        } else {
            let v = self.fresh("n");
            self.nodes.push(v.clone());
            v
        };
        let labels = if self.rng.chance(25) {
            format!(":{}", self.rng.pick(&["A", "B", "A:B"]))
        } else {
            String::new()
        };
        let props = if self.rng.chance(10) {
            let value = self.any(|g| &g.values).filter(|_| self.rng.chance(50));
            let value = match self.asked(15, "COUNT") {
                Some(count) => count,
                None => value.unwrap_or_else(|| self.rng.below(3).to_string()),
            };
            format!(" {{k: {value}}}")
        } else {
            String::new()
        };
        format!("({var}{labels}{props})")
    }

    fn rel(&mut self) -> String {
        let hops = if self.rng.chance(20) {
            self.rng
                .pick(&["*1..2", "*1..2", "*0..1", "*2", "*..3", "*2..3", "*0..2"])
        } else {
            ""
        };
        let var = if !self.rng.chance(if hops.is_empty() { 60 } else { 40 }) {
            String::new()
        } else if hops.is_empty() {
            if self.rng.chance(8)
                && let Some(r) = self.rel_var()
            {
                // The same relationship again.
                r
            } else {
                let v = self.fresh("r");
                self.rels.push(v.clone());
                v
            }
        } else {
            let v = self.fresh("p");
            self.trails.push(v.clone());
            v
        };
        let r = &mut self.rng;
        let types = if r.chance(25) {
            format!(":{}", r.pick(&["T", "U", "T|U"]))
        } else {
            String::new()
        };
        let body = if var.is_empty() && types.is_empty() && hops.is_empty() {
            String::new()
        } else {
            format!("[{var}{types}{hops}]")
        };
        match r.below(3) {
            0 => format!("-{body}->"),
            1 => format!("<-{body}-"),
            _ => format!("-{body}-"),
        }
    }

    fn pattern(&mut self) -> String {
        self.pattern_from(0)
    }

    /// A pattern with at least so many relationships.
    fn pattern_from(&mut self, least: usize) -> String {
        let hops = match self.rng.below(10) {
            0..=1 => 0,
            2..=6 => 1,
            7..=8 => 2,
            _ => 3,
        }
        .max(least);
        let name = self.rng.chance(12).then(|| self.fresh("q"));
        let mut p = self.node();
        for _ in 0..hops {
            p += &self.rel();
            p += &self.node();
        }
        if let Some(name) = name {
            p = format!("{name} = {p}");
            self.paths.push(name);
        }
        p
    }

    fn node_var(&mut self) -> Option<String> {
        self.any(|g| &g.nodes)
    }

    fn rel_var(&mut self) -> Option<String> {
        self.any(|g| &g.rels)
    }

    /// At times a subquery of the `kind`, most of them with variables from outside.
    fn asked(&mut self, percent: u64, kind: &str) -> Option<String> {
        if self.within >= 3 || !self.rng.chance(percent) {
            return None;
        }
        if kind == "pattern" {
            // (It cannot introduce variables.)
            let end = |g: &mut Self| {
                let var = g
                    .node_var()
                    .filter(|_| g.rng.chance(65))
                    .unwrap_or_default();
                let label = if g.rng.chance(20) { ":A" } else { "" };
                format!("({var}{label})")
            };
            let hops = 1 + usize::from(self.rng.chance(25));
            let mut p = end(self);
            for _ in 0..hops {
                p += self
                    .rng
                    .pick(&["-->", "<--", "--", "-[:T]->", "<-[:T|U]-", "-[*1..2]->"]);
                p += &end(self);
            }
            return Some(p);
        }
        let outside = |g: &Self| {
            [&g.nodes, &g.rels, &g.trails, &g.paths, &g.values, &g.lists].map(Clone::clone)
        };
        let back = |g: &mut Self, kept| {
            [g.nodes, g.rels, g.trails, g.paths, g.values, g.lists] = kept;
        };
        let kept = outside(self);
        self.within += 1;
        let text = if kind == "list" {
            let p = self.pattern_from(1);
            let filter = if self.rng.chance(45) {
                format!(" WHERE {}", self.condition())
            } else {
                String::new()
            };
            format!("[{p}{filter} | {}]", self.plain_item())
        } else {
            let mut text = format!("{kind} {{");
            let union = self.rng.chance(20);
            for part in 0..1 + usize::from(union) {
                if part > 0 {
                    text += self.rng.pick(&[" UNION", " UNION ALL"]);
                    back(self, kept.clone());
                }
                for _ in 0..1 + usize::from(self.rng.chance(30)) {
                    write!(text, " MATCH {}", self.pattern()).unwrap();
                    if self.rng.chance(20) {
                        write!(text, ", {}", self.pattern()).unwrap();
                    }
                    if self.rng.chance(50) {
                        write!(text, " WHERE {}", self.condition()).unwrap();
                    }
                }
                if union {
                    write!(text, " RETURN {} AS u", self.plain_item()).unwrap();
                } else if self.rng.chance(35) {
                    text += &self.last_return();
                }
            }
            text + " }"
        };
        self.within -= 1;
        back(self, kept);
        Some(text)
    }

    /// What a subquery makes of its matches at its end.
    fn last_return(&mut self) -> String {
        let n = self.rng.below(3);
        match self.rng.below(7) {
            0 | 1 => format!(" RETURN DISTINCT {} AS u", self.plain_item()),
            2 => format!(" RETURN {} AS u", self.aggregate()),
            3 => format!(
                " RETURN {} AS u, {} AS v",
                self.plain_item(),
                self.aggregate()
            ),
            4 => format!(" RETURN {} AS u ORDER BY u SKIP {n}", self.plain_item()),
            5 => format!(" RETURN {} AS u LIMIT {n}", self.plain_item()),
            // A column that hides a variable, and an error if nothing leads from it.
            _ => match (self.node_var(), self.node_var()) {
                (Some(a), Some(b)) => {
                    format!(" RETURN {a} AS {b} ORDER BY 10 / COUNT {{ ({b})-->() }}")
                }
                _ => format!(" RETURN {} AS u", self.plain_item()),
            },
        }
    }

    /// At times a condition with a subquery.
    fn asked_condition(&mut self) -> Option<String> {
        let kind = self
            .rng
            .pick(&["EXISTS", "EXISTS", "COUNT", "pattern", "list"]);
        let text = self.asked(15, kind)?;
        let n = self.rng.below(4);
        Some(match kind {
            "COUNT" => format!("{text} {} {n}", self.rng.pick(&["=", ">", "<=", "<>"])),
            "list" => format!("size({text}) > {n}"),
            _ => text,
        })
    }

    fn atom(&mut self) -> String {
        if let Some(asked) = self.asked_condition() {
            return asked;
        }
        let n = self.node_var();
        let m = self.node_var();
        let r = self.rel_var();
        if let Some(p) = self.any(|g| &g.trails)
            && self.rng.chance(20)
        {
            return match self.rng.below(3) {
                0 => format!("size({p}) = {}", self.rng.below(3)),
                1 => format!("all(x IN {p} WHERE weight(x) >= 2)"),
                // What the relationships lead to, not only what is at the end.
                _ => format!("any(x IN {p} WHERE endNode(x).k >= 1)"),
            };
        }
        if let Some(p) = self.any(|g| &g.paths)
            && self.rng.chance(25)
        {
            return match self.rng.below(4) {
                0 => format!("length({p}) >= {}", self.rng.below(3)),
                1 => format!("any(x IN nodes({p}) WHERE x.k >= 1)"),
                2 => format!("all(x IN relationships({p}) WHERE weight(x) >= 2)"),
                _ => format!("nodes({p})[1]:A"),
            };
        }
        if let Some(v) = self.any(|g| &g.values)
            && self.rng.chance(20)
        {
            return match (self.rng.below(3), n) {
                (0, Some(n)) => format!("{n}.k = {v}"),
                (1, _) => format!("{v} IS NOT NULL"),
                _ => format!("{v} > {}", self.rng.below(3)),
            };
        }
        let rng = &mut self.rng;
        let choice = rng.below(16);
        match (choice, n, m, r) {
            (0, Some(n), ..) => format!("{n}.k > {}", rng.below(3)),
            (1, Some(n), ..) => format!("{n}.k = {}", rng.below(3)),
            (2, Some(n), ..) => format!("{n}.k IS NULL"),
            (3, Some(n), ..) => format!("{n}:{}", rng.pick(&["A", "B"])),
            (4, Some(n), ..) => format!("degree({n}) >= {}", 1 + rng.below(3)),
            (5, _, _, Some(r)) => format!("weight({r}) >= {}", 1 + rng.below(4)),
            (6, Some(n), Some(m), _) => format!("{n} <> {m}"),
            (7, Some(n), Some(m), _) => format!("id({n}) < id({m})"),
            (8, _, _, Some(r)) if rng.chance(50) => format!("{r}:{}", rng.pick(&["T", "U"])),
            (8, _, _, Some(r)) => format!("type({r}) = '{}'", rng.pick(&["T", "U"])),
            (9, Some(n), ..) => format!("{n}.k + 1 > 2"),
            // Raises for a zero (or a string) k: errors must match a fresh evaluation.
            (10, Some(n), ..) if rng.chance(30) => format!("10 / {n}.k > 2"),
            (11, Some(n), ..) => format!("size(labels({n})) > 0"),
            // The first items may decide before the comparison gets to the node.
            (12, Some(n), Some(m), _) => {
                let op = rng.pick(&["<", "<=", ">", ">="]);
                let list = rng.pick(&["[1, ?]", "[?]", "[0, ?]", "[1, null, ?]"]);
                format!("{n}.k {op} {}", list.replace('?', &m))
            }
            (13, Some(n), ..) => format!("{} < {n}.k", rng.pick(&["[]", "[0]", "[1, 2]"])),
            (14, Some(n), ..) => {
                let list = rng.pick(&["$ks", "$ks", "$ks + [[2, 1]]", "[1, null]", "null"]);
                format!("{n}.k IN {list}")
            }
            (15, Some(n), ..) => format!("id({n}) IN $ids"),
            _ => "true".to_string(),
        }
    }

    /// A subquery on its own, whose variable can have the name of one from before a projection, as what that
    /// was or as something else.
    fn subquery(&mut self, old: &[String]) -> String {
        let name = if !old.is_empty() && self.rng.chance(80) {
            old[self.rng.below(old.len() as u64) as usize].clone()
        } else {
            self.fresh("s")
        };
        let inside = match self.rng.below(4) {
            0 => format!("({name}) WHERE {name}.k = 1"),
            1 => format!("({name}) WHERE {name}:A"),
            2 => format!("()-[{name}]->() WHERE {name}:T"),
            _ => format!("()-[{name}]-() WHERE {name}.type = 'T'"),
        };
        match self.rng.below(2) {
            0 => format!("EXISTS {{ MATCH {inside} }}"),
            _ => format!("COUNT {{ MATCH {inside} }} > 1"),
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

    /// The filter of a `MATCH`.
    fn filter(&mut self) -> String {
        if self.rng.chance(25)
            && let Some(guarded) = self.guarded()
        {
            return guarded;
        }
        self.condition()
    }

    /// A condition that holds for few nodes or none, and one after it that can fail.
    fn guarded(&mut self) -> Option<String> {
        let last = self.nodes.last()?.clone();
        let a = self.any(|g| &g.nodes).filter(|a| *a != last);
        let r = self.rel_var();
        let u = match self.rng.below(3) {
            0 => self.any(|g| &g.values),
            1 => self.any(|g| &g.trails),
            _ => self.any(|g| &g.paths),
        };
        let names = [
            ("a", a.as_deref()),
            ("r", r.as_deref()),
            ("u", u.as_deref()),
            ("p", u.as_deref()),
            ("x", Some("k")),
            ("w", Some("type")),
        ];
        // (Not every form fits: some need a relationship or a value.)
        let mut forms = (0..8).map(|_| named(self.rng.pick(&CAN_FAIL), &names));
        let form = forms.find_map(|form| form)?;
        let guard = self.rng.pick(&["?.k = 'none'", "?:None", "?:B", "?.k = 1"]);
        let around = self
            .rng
            .pick(&["?", "?", "NOT (?)", "(?) IS NULL", "coalesce(?, true)"]);
        let form = around.replace('?', &form);
        let guard = guard.replace('?', &last);
        Some(format!("{guard} AND {}{form}{}", CHECK[0], CHECK[1]))
    }

    fn plain_item(&mut self) -> String {
        let kind = self.rng.pick(&["EXISTS", "COUNT", "COUNT", "list", "list"]);
        if let Some(asked) = self.asked(10, kind) {
            return asked;
        }
        let n = self.node_var();
        let r = self.rel_var();
        if self.rng.chance(20) {
            let item = match self.rng.below(4) {
                0 => self.any(|g| &g.values),
                1 => self.any(|g| &g.lists),
                2 => self.any(|g| &g.paths).map(|p| match self.rng.below(5) {
                    0 | 1 => p,
                    2 => format!("length({p})"),
                    3 => format!("[x IN nodes({p}) | x.k]"),
                    _ => format!("[x IN relationships({p}) | weight(x)]"),
                }),
                _ => self.any(|g| &g.trails).map(|p| match self.rng.below(3) {
                    0 => p,
                    1 => format!("size({p})"),
                    _ => format!("[x IN {p} | endNode(x).k]"),
                }),
            };
            if let Some(item) = item {
                return item;
            }
        }
        let rng = &mut self.rng;
        match (rng.below(9), n, r) {
            (0, Some(n), _) => n,
            (1, Some(n), _) => format!("{n}.k"),
            (2, _, Some(r)) => format!("weight({r})"),
            (3, Some(n), _) => format!("labels({n})"),
            (4, _, Some(r)) => r,
            (5, Some(n), _) if rng.chance(30) => format!("{n}.k ^ 2"),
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
        if let Some(asked) = self.asked(8, "COUNT") {
            return format!("{}({asked})", self.rng.pick(&["sum", "max", "collect"]));
        }
        if let Some(v) = self.any(|g| &g.values)
            && self.rng.chance(15)
        {
            return format!("{}({v})", self.rng.pick(&["count", "min", "collect"]));
        }
        let rng = &mut self.rng;
        match (rng.below(14), n, r) {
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
            (12, Some(n), _) => format!("{}({n}.k)", rng.pick(&["stDev", "stDevP"])),
            (13, _, Some(r)) => {
                let f = rng.pick(&["percentileDisc", "percentileCont"]);
                format!("{f}(weight({r}), 0.4)")
            }
            _ => "count(*)".into(),
        }
    }

    /// `ORDER BY`, `SKIP` and `LIMIT` after a projection with these `columns`.
    fn page(&mut self, columns: &[String], aggregating: bool, distinct: bool) -> String {
        let mut text = String::new();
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

    /// `width`: the number of columns, all with other names than the variables, for a part of a
    /// `UNION`.
    fn ret(&mut self, width: Option<usize>) -> String {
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
        if let Some(width) = width {
            items.truncate(width);
            while items.len() < width {
                let item = self.plain_item();
                items.insert(0, item);
            }
        }
        let aggregating = items.iter().any(|e| self.aggregates(e));
        let distinct = distinct && !aggregating;
        // Some columns take the name of a variable, which they hide from ORDER BY.
        let mut columns: Vec<String> = Vec::new();
        for i in 0..items.len() {
            let hidden = if width.is_some() || self.rng.chance(if aggregating { 50 } else { 75 }) {
                None
            } else if self.rng.chance(70) {
                self.node_var()
            } else {
                self.rel_var()
            };
            let odd = width.is_none() && self.rng.chance(15);
            let name = if odd { Some(odd_name(i)) } else { hidden };
            let name = name.filter(|v| !columns.contains(v));
            columns.push(name.unwrap_or_else(|| format!("c{i}")));
        }
        let body: Vec<String> = items
            .iter()
            .zip(&columns)
            .map(|(e, c)| format!("{e} AS {c}"))
            .collect();
        format!(
            "RETURN {}{}{}",
            if distinct { "DISTINCT " } else { "" },
            body.join(", "),
            self.page(&columns, aggregating, distinct)
        )
    }

    fn aggregates(&self, item: &str) -> bool {
        // (Those of a subquery are its own.)
        let mut depth = 0;
        let own: String = item
            .chars()
            .filter(|c| {
                depth += i32::from(*c == '{') - i32::from(*c == '}');
                depth == 0
            })
            .collect();
        [
            "count(",
            "sum(",
            "min(",
            "max(",
            "avg(",
            "collect(",
            "stDev",
            "percentile",
        ]
        .iter()
        .any(|f| own.contains(f))
    }

    /// A `WITH` that keeps some of the variables, some under another name (at times that of
    /// another variable), and perhaps groups.
    fn with(&mut self) -> String {
        if self.rng.chance(15) && !self.nodes.is_empty() {
            let filter = if self.rng.chance(50) {
                format!(" WHERE {}", self.condition())
            } else {
                String::new()
            };
            return format!("WITH *{filter} ");
        }
        let before = std::mem::take(self);
        *self = QueryGen {
            rng: Rng(before.rng.0),
            names: before.names,
            ..QueryGen::default()
        };
        let mut items: Vec<String> = Vec::new();
        let old = [
            &before.nodes,
            &before.rels,
            &before.trails,
            &before.paths,
            &before.values,
        ];
        let old: Vec<String> = old.into_iter().flatten().cloned().collect();
        let mut taken: Vec<String> = Vec::new();
        for (from, to) in [
            (&before.nodes, &mut self.nodes),
            (&before.rels, &mut self.rels),
            (&before.trails, &mut self.trails),
            (&before.paths, &mut self.paths),
            (&before.values, &mut self.values),
            (&before.lists, &mut self.lists),
        ] {
            for v in from {
                if !self.rng.chance(70) {
                    continue;
                }
                let name = if self.rng.chance(65) {
                    v.clone()
                } else if self.rng.chance(50) && !old.is_empty() {
                    old[self.rng.below(old.len() as u64) as usize].clone()
                } else {
                    self.names += 1;
                    format!("w{}", self.names)
                };
                if taken.contains(&name) {
                    continue;
                }
                items.push(if name == *v {
                    name.clone()
                } else {
                    format!("{v} AS {name}")
                });
                to.push(name.clone());
                taken.push(name);
            }
        }
        // Values read the variables before the projection.
        let after = std::mem::replace(
            self,
            QueryGen {
                rng: Rng(self.rng.0),
                names: self.names,
                ..before
            },
        );
        let (mut values, mut lists) = (after.values.clone(), after.lists.clone());
        let mut aggregating = false;
        for _ in 0..self.rng.below(3) {
            let name = self.fresh("v");
            let node = self.node_var();
            let item = match (self.rng.below(7), node) {
                (0, Some(n)) => format!("{n}.k"),
                (1, Some(n)) if self.rng.chance(70) => {
                    aggregating = true;
                    items.push(format!("collect({n}) AS {name}"));
                    lists.push(name);
                    continue;
                }
                (2, Some(n)) => format!("sum({n}.k)"),
                (3, Some(n)) => format!("coalesce({n}.k, 1)"),
                (4, _) => "count(*)".to_string(),
                (5, _) => self.asked(100, "COUNT").unwrap(),
                _ => self.rng.below(3).to_string(),
            };
            aggregating |= self.aggregates(&item);
            items.push(format!("{item} AS {name}"));
            values.push(name);
        }
        if items.is_empty() {
            let name = self.fresh("v");
            items.push(format!("1 AS {name}"));
            values.push(name);
        }
        let distinct = !aggregating && self.rng.chance(20);
        let columns: Vec<String> = items
            .iter()
            .map(|i| i.rsplit(' ').next().unwrap().to_string())
            .collect();
        let page = if self.rng.chance(35) {
            self.page(&columns, aggregating, distinct)
        } else {
            String::new()
        };
        *self = QueryGen {
            rng: Rng(self.rng.0),
            names: self.names,
            values,
            lists,
            ..after
        };
        let filter = if (aggregating || distinct) && self.rng.chance(12) {
            format!(" WHERE {}", self.subquery(&old))
        } else if self.rng.chance(35) {
            format!(" WHERE {}", self.condition())
        } else {
            String::new()
        };
        let distinct = if distinct { "DISTINCT " } else { "" };
        format!("WITH {distinct}{}{page}{filter} ", items.join(", "))
    }

    fn unwind(&mut self) -> String {
        // The elements of a list of nodes are nodes, and those of a trail relationships.
        if let Some(list) = self.any(|g| &g.lists)
            && self.rng.chance(60)
        {
            let v = self.fresh("u");
            self.nodes.push(v.clone());
            return format!("UNWIND {list} AS {v} ");
        }
        if let Some(p) = self.any(|g| &g.trails)
            && self.rng.chance(40)
        {
            let v = self.fresh("u");
            self.rels.push(v.clone());
            return format!("UNWIND {p} AS {v} ");
        }
        if let Some(p) = self.any(|g| &g.paths)
            && self.rng.chance(40)
        {
            let v = self.fresh("u");
            if self.rng.chance(50) {
                self.nodes.push(v.clone());
                return format!("UNWIND nodes({p}) AS {v} ");
            }
            self.rels.push(v.clone());
            return format!("UNWIND relationships({p}) AS {v} ");
        }
        let node = self.node_var();
        let v = self.fresh("v");
        let list = match (self.rng.below(4), node) {
            (0, Some(n)) => format!("labels({n})"),
            (1, Some(n)) => format!("[{n}.k, 1]"),
            (2, Some(n)) => format!("{n}.k"),
            _ => "[0, 1, null, 1]".to_string(),
        };
        self.values.push(v.clone());
        format!("UNWIND {list} AS {v} ")
    }

    fn part(&mut self, width: Option<usize>) -> String {
        let mut text = String::new();
        let clauses = [1, 1, 2, 2, 3, 4][self.rng.below(6) as usize];
        for c in 0..clauses {
            let choice = self.rng.below(100);
            match choice {
                0..12 if c > 0 => text += &self.unwind(),
                12..15 => text += &self.unwind(),
                15..38 if c > 0 => text += &self.with(),
                _ => {
                    let optional = if choice >= 75 && c > 0 {
                        "OPTIONAL "
                    } else {
                        ""
                    };
                    let patterns = if self.rng.chance(20) { 2 } else { 1 };
                    let ps: Vec<String> = (0..patterns).map(|_| self.pattern()).collect();
                    write!(text, "{optional}MATCH {}", ps.join(", ")).unwrap();
                    if self.rng.chance(45) {
                        write!(text, " WHERE {}", self.filter()).unwrap();
                    }
                    text.push(' ');
                }
            }
        }
        text + &self.ret(width)
    }
}

fn random_query(seed: u64) -> String {
    let mut g = QueryGen {
        rng: Rng(seed | 1),
        ..QueryGen::default()
    };
    for _ in 0..4 {
        g.rng.next();
    }
    let parts = [1, 1, 1, 1, 1, 1, 2, 2, 3][g.rng.below(9) as usize];
    if parts == 1 {
        return g.part(None);
    }
    let width = 1 + g.rng.below(2) as usize;
    let between = g.rng.pick(&[" UNION ", " UNION ALL "]);
    let texts: Vec<String> = (0..parts)
        .map(|_| {
            let mut own = QueryGen {
                rng: Rng(g.rng.next() | 1),
                ..QueryGen::default()
            };
            own.part(Some(width))
        })
        .collect();
    texts.join(between)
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
    // By what they print, which equal rows have in common.
    let mut left: HashMap<String, Vec<&Vec<Value>>> = HashMap::new();
    for row in old {
        left.entry(format!("{row:?}")).or_default().push(row);
    }
    let mut added = Vec::new();
    for row in new {
        let alike = left.get_mut(&format!("{row:?}"));
        let found = alike.and_then(|rows| {
            let i = rows.iter().rposition(|r| *r == row)?;
            Some(rows.swap_remove(i))
        });
        if found.is_none() {
            added.push(row.clone());
        }
    }
    let mut removed: Vec<Vec<Value>> = left.into_values().flatten().cloned().collect();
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
    /// The version so far with another one merged into it, without one of its commits, or on another one.
    Merge(u8),
    Revert(u8),
    Rebase(u8),
    /// The same with a node more in one of its commits.
    Amend(u8, u8),
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        1 => (0u8..7).prop_map(Edit::AddNode),
        1 => (0u8..7).prop_map(Edit::RemoveNode),
        5 => (0u8..7, 0u8..7, 1u8..5).prop_map(|(a, b, w)| Edit::AddEdge(a, b, w)),
        3 => (0u8..7, 0u8..7).prop_map(|(a, b)| Edit::RemoveEdge(a, b)),
        1 => (0u8..7, 0u8..7, 1u8..5).prop_map(|(a, b, w)| Edit::SetWeight(a, b, w)),
        2 => (0u8..7, -1i8..8).prop_map(|(a, k)| Edit::SetAttr(a, k)),
        1 => (0u8..7).prop_map(Edit::RemoveAttr),
        1 => (0u8..7, 0u8..4).prop_map(|(a, l)| Edit::SetLabel(a, l)),
        1 => (0u8..7, 0u8..7, 0u8..3).prop_map(|(a, b, t)| Edit::SetType(a, b, t)),
        3 => Just(Edit::Commit),
        1 => (0u8..32).prop_map(Edit::Branch),
        1 => (0u8..32).prop_map(Edit::Merge),
        1 => (0u8..32).prop_map(Edit::Revert),
        1 => (0u8..32).prop_map(Edit::Rebase),
        1 => (0u8..32, 0u8..7).prop_map(|(k, a)| Edit::Amend(k, a)),
    ]
}

fn node(i: u8) -> String {
    format!("n{i}")
}

/// `apply` for the edges of a multigraph.
fn apply_parallel(g: &mut Graph, e: &Edit) {
    let (Edit::AddEdge(a, b, _)
    | Edit::RemoveEdge(a, b)
    | Edit::SetWeight(a, b, _)
    | Edit::SetType(a, b, _)) = e
    else {
        return;
    };
    let (a, b) = (node(*a), node(*b));
    let last = g.parallel_edges_between(&a, &b).unwrap_or_default().pop();
    let _ = match (e, last) {
        (Edit::AddEdge(_, _, w), _) => {
            let types = [
                vec![],
                vec![("type", Value::from("T"))],
                vec![("type", "U".into())],
            ];
            let attrs = types[usize::from(w % 3)].clone();
            g.add_parallel_edge(&a, &b, None, u64::from(*w), attrs)
                .map(drop)
        }
        (Edit::RemoveEdge(..), Some(last)) => g.remove_parallel_edge(&a, &b, &last.key),
        (Edit::SetWeight(_, _, w), Some(last)) => {
            let none: [(&str, Value); 0] = [];
            g.set_parallel_edge(&a, &b, &last.key, u64::from(*w), none)
        }
        (Edit::SetType(_, _, t), Some(last)) => {
            let ty = Value::from(["T", "U", "V"][usize::from(*t)]);
            g.set_parallel_edge(&a, &b, &last.key, 1, [("type", ty)])
        }
        _ => Ok(()),
    };
}

/// The version that `e` makes of `versions[current]`, or `None` if there is a conflict or nothing to do.
fn rewritten(versions: &[Snapshot], current: usize, e: &Edit) -> Option<Snapshot> {
    let tip = &versions[current];
    let of = |k: &u8| &versions[usize::from(*k) % versions.len()];
    let made = match e {
        Edit::Merge(k) => merge(tip, of(k), "merge"),
        Edit::Revert(k) => revert(tip, of(k).version_id(), "revert"),
        Edit::Rebase(k) => rebase(tip, of(k)),
        Edit::Amend(k, a) => {
            let old = of(k);
            let mut more = old.branch();
            apply(&mut more, &Edit::AddNode(*a));
            apply(&mut more, &Edit::SetAttr(*a, 1));
            let changes = diff(old, &more.commit("more")).ok()?;
            amend(tip, old.version_id(), &changes, "amend")
        }
        _ => return None,
    };
    let made = made.ok()?;
    let known = versions.iter().any(|v| v.same_version(&made));
    (!known).then_some(made)
}

fn apply(g: &mut Graph, e: &Edit) {
    if g.is_multigraph() {
        apply_parallel(g, e);
    }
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
            // Lists, one with something that nothing is ordered with.
            6 => g.set_node_attr(&node(*a), "k", vec![Value::Int(0)]),
            7 => g.set_node_attr(&node(*a), "k", vec![Value::Int(2), Value::Null]),
            k => g.set_node_attr(&node(*a), "k", i64::from(*k % 5)),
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
        Edit::Commit
        | Edit::Branch(_)
        | Edit::Merge(_)
        | Edit::Revert(_)
        | Edit::Rebase(_)
        | Edit::Amend(..) => Ok(()),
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
    /// With a row limit: updates, and versions evaluated from scratch.
    limited: u64,
    over_the_limit: u64,
    /// With small budgets: versions evaluated from scratch, and updates that were stopped.
    poor: u64,
    stopped: u64,
    /// Versions of `merge`, `revert`, `rebase` and `amend`.
    rewritten: u64,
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
            let reason = sq.stats().reason.as_deref().unwrap_or_default();
            if (sq.mode() == UpdateMode::Rebuild) == reason.is_empty() {
                return Err(format!(
                    "{label}: mode {:?} with reason {reason:?}",
                    sq.mode()
                ));
            }
            // (A bug that a rebuild would hide.)
            if reason.contains("an error that a full evaluation does not") {
                return Err(format!("{label}: {reason}"));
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

/// Whether `cell` can be in a column of this kind. The histories have no other texts that begin
/// like the ID of a node.
fn fits(cell: &Value, kind: Option<ColumnKind>) -> bool {
    match (cell, kind) {
        (Value::Null | Value::Map(_), _) => *cell == Value::Null || kind.is_none(),
        (Value::Str(id), _) => id.starts_with('n') == (kind == Some(ColumnKind::Node)),
        (Value::List(ends), Some(ColumnKind::Relationship))
            if matches!(&ends[..], [Value::Str(_), Value::Str(_)]) =>
        {
            ends.iter().all(|end| fits(end, Some(ColumnKind::Node)))
        }
        (Value::List(items), _) => items.iter().all(|item| fits(item, kind)),
        _ => kind.is_none(),
    }
}

/// Follows `versions` (each after those that it descends from) with row limits around the smallest one
/// with which the query has a result on one of them, under both policies. A step counted too low shows
/// as rows where a fresh query fails, one counted too high as another state than that of a build.
fn limited_history(
    rng: &mut Rng,
    text: &str,
    params: &BTreeMap<String, Value>,
    versions: &[Snapshot],
) -> Result<(), String> {
    let fresh = |s: &Snapshot, max_rows| {
        let options = QueryOptions { max_rows };
        query_with(s, text, params, &options)
    };
    let some = &versions[rng.below(versions.len() as u64) as usize];
    let passes = |limit: &u64| !matches!(fresh(some, Some(*limit)), Err(Error::LimitExceeded(_)));
    let needed = (0..12).map(|i| 1 << i).find(passes).unwrap_or(1 << 12);
    let needed = (needed / 2..needed).find(passes).unwrap_or(needed);
    for limit in [needed.saturating_sub(1), needed, needed + 1 + rng.below(4)] {
        for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
            let options = StandingOptions::new()
                .with_policy(policy)
                .with_max_rows(Some(limit));
            let build = |s: &Snapshot| StandingQuery::build_with(s, text, params, options);
            let mut moved: Vec<Indexed> = Vec::new();
            for (i, s) in versions.iter().enumerate() {
                let label = format!("{policy:?} with the row limit {limit}");
                let before = moved.iter().zip(versions).rev();
                let mut before = before.filter(|(sq, v)| sq.is_ok() && v.is_ancestor_of(s));
                // (From time to time from another one than the last.)
                let skipped = usize::from(rng.chance(20));
                let sq = match before.nth(skipped) {
                    Some((Ok(sq), _)) => sq.at(s),
                    _ => build(s),
                };
                check(&label, &sq, &fresh(s, Some(limit)))?;
                let built = build(s);
                if let (Ok(sq), Ok(built)) = (&sq, &built) {
                    if sq.is_maintained() != built.is_maintained() {
                        return Err(format!(
                            "{label}: version {i} is maintained after an update: {}, built: {}",
                            sq.is_maintained(),
                            built.is_maintained()
                        ));
                    }
                    let whole = StandingQuery::build_with(s, text, params, StandingOptions::new());
                    if let Ok(whole) = whole {
                        let feed = sq.changes(&whole).map_err(|e| e.to_string())?;
                        if !feed.added.is_empty() || !feed.removed.is_empty() {
                            return Err(format!("{label}: {feed:?} without the limit"));
                        }
                    }
                    TALLY.with(|t| {
                        let mut t = t.borrow_mut();
                        match (sq.is_maintained(), sq.mode()) {
                            (true, UpdateMode::Incremental) => t.limited += 1,
                            (false, _) => t.over_the_limit += 1,
                            _ => {}
                        }
                    });
                }
                moved.push(sq);
            }
        }
    }
    Ok(())
}

/// Follows `versions` with updates and full evaluations that may do little work, down to none. A version
/// evaluated from scratch then has to be the one that a build makes, and the next update from it as well.
fn poor_history(
    rng: &mut Rng,
    text: &str,
    params: &BTreeMap<String, Value>,
    versions: &[Snapshot],
) -> Result<(), String> {
    let rich = 1 << 40;
    let full = StandingQuery::build(&versions[0], text, params).map_or(64, |sq| sq.stats().work);
    let some = |rng: &mut Rng, most: u64| rng.below(most + 2);
    for (update, bound) in [
        (rng.below(8), rich),
        (some(rng, full / 4), rich),
        (some(rng, full), rich),
        (some(rng, 2 * full), some(rng, 2 * full)),
        (rich, some(rng, 2 * full)),
    ] {
        let options = StandingOptions::new()
            .with_policy(UpdatePolicy::Dynamic)
            .with_max_rows(rng.chance(30).then_some(1000))
            .with_budgets(update, bound);
        let label = format!("with the budgets {update} and {bound}");
        let fresh = |s: &Snapshot| {
            let max_rows = options.max_rows;
            query_with(s, text, params, &QueryOptions { max_rows })
        };
        let build = |s: &Snapshot| StandingQuery::build_with(s, text, params, options);
        // (With the version that a build made where the last one was evaluated from scratch.)
        let mut moved: Vec<(Indexed, Option<StandingQuery>)> = Vec::new();
        for (i, s) in versions.iter().enumerate() {
            let before = moved.iter().zip(versions).rev();
            let mut before = before.filter(|((sq, _), v)| sq.is_ok() && v.is_ancestor_of(s));
            let (sq, twin) = match before.nth(usize::from(rng.chance(20))) {
                Some(((Ok(sq), twin), _)) => {
                    // (What an update that is stopped has begun with is not there for the next one.)
                    let left = std::cell::Cell::new(rng.below(12));
                    let go_on = move || left.replace(left.get().saturating_sub(1)) > 0;
                    let pause = std::time::Duration::ZERO;
                    match cancel::run_while(&[], pause, go_on, || sq.at(s)) {
                        Ok(sq) => check(&label, &sq, &fresh(s))?,
                        Err(_) => TALLY.with(|t| t.borrow_mut().stopped += 1),
                    }
                    (sq.at(s), twin.as_ref().map(|sq| sq.at(s)))
                }
                _ => (build(s), None),
            };
            check(&label, &sq, &fresh(s))?;
            if let Some(twin) = twin {
                check(&label, &twin, &fresh(s))?;
                if let (Ok(sq), Ok(twin)) = (&sq, &twin)
                    && sq.stats() != twin.stats()
                {
                    return Err(format!(
                        "{label}: version {i} from one evaluated from scratch {:?}, from a build {:?}",
                        sq.stats(),
                        twin.stats()
                    ));
                }
            }
            let mut built = None;
            if let Ok(sq) = &sq
                && sq.mode() == UpdateMode::Rebuild
            {
                let new = build(s).map_err(|e| format!("{label}: {e}"))?;
                if sq.is_maintained() != new.is_maintained() {
                    return Err(format!("{label}: version {i} is maintained or not"));
                }
                TALLY.with(|t| t.borrow_mut().poor += 1);
                built = Some(new);
            }
            moved.push((sq, built));
        }
    }
    Ok(())
}

fn run_history(seed: u64, directed: bool, edits: &[Edit]) -> Result<(), String> {
    let text = random_query(seed);
    let params = BTreeMap::from([
        (
            "ks".to_string(),
            Value::from(vec![
                0.into(),
                2.0.into(),
                "s".into(),
                vec![Value::Int(0)].into(),
            ]),
        ),
        ("text".to_string(), "s".into()),
        (
            "ids".to_string(),
            Value::from(vec!["n1".into(), "n3".into(), "none".into()]),
        ),
    ]);
    let ctx = |what: &str| format!("{what}\nquery: {text}");
    let mut rng = Rng(seed.rotate_left(29) | 1);
    let mut g = match rng.chance(20) {
        true => Graph::new_multi(directed),
        false => Graph::new(directed),
    };
    // (Not in the order of their IDs.)
    for i in [3, 0, 4, 1, 2] {
        g.add_node(&node(i)).unwrap();
    }
    for i in 0..5u8 {
        apply(&mut g, &Edit::AddEdge(i, (i + 1) % 5, i % 3 + 1));
    }
    apply(&mut g, &Edit::AddEdge(0, 2, 2));
    g.set_node_attr("n0", "label", "A").unwrap();
    g.set_node_attr("n1", "k", 1).unwrap();
    g.set_node_attr("n2", "k", 2).unwrap();
    apply(&mut g, &Edit::SetType(0, 1, 0));
    let mut root = g.commit("root");
    if rng.chance(20) {
        root = root.without_history();
    }
    let twin = text.replace(CHECK[0], "coalesce(");
    let twin = twin.replace(CHECK[1], ", 1 + 1 = 3)");
    let fresh = |s: &Snapshot| {
        let found = query(s, &text, &params);
        // A condition that can fail must wait for the one before it. What waits in the twin did not fail there.
        if twin != text
            && let Ok(twin) = query(s, &twin, &params)
        {
            assert_eq!(found.as_ref().ok(), Some(&twin), "{found:?}: {text}");
        }
        found
    };
    let build = |s: &Snapshot, policy| -> Indexed {
        StandingQuery::build_with(
            s,
            &text,
            &params,
            StandingOptions::new().with_policy(policy),
        )
    };
    let plan = query::explain(&root, &text, &params).map_err(|e| ctx(&e.to_string()))?;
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
            Edit::Commit | Edit::Merge(_) | Edit::Revert(_) | Edit::Rebase(_) | Edit::Amend(..) => {
                let s = if let Edit::Commit = e {
                    ws.commit("step")
                } else {
                    let all: Vec<Snapshot> = versions.iter().map(|(s, ..)| s.clone()).collect();
                    let Some(made) = rewritten(&all, current, e) else {
                        continue;
                    };
                    TALLY.with(|t| t.borrow_mut().rewritten += 1);
                    // (Not the version so far, if commits were made again.)
                    let before = all.iter().rposition(|v| v.is_ancestor_of(&made));
                    current = before.expect("the root");
                    made
                };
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
                            // `explain` has said that there are such changes.
                            let why = sq.stats().reason.as_deref().unwrap_or("");
                            if why.contains("can concern every row") {
                                assert!(plan.maintained && !plan.rebuilds.is_empty(), "{text}");
                            }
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
    let snapshots: Vec<Snapshot> = versions.iter().map(|(s, ..)| s.clone()).collect();
    limited_history(&mut rng, &text, &params, &snapshots).map_err(|e| ctx(&e))?;
    poor_history(&mut rng, &text, &params, &snapshots).map_err(|e| ctx(&e))?;
    // What the statement says of its columns, at every version. (Of a UNION, one part may give
    // nodes and the other, which gives something else, no rows.)
    for (_, result, ..) in &versions {
        let Ok(result) = result else { continue };
        let kinds = column_kinds(&text, &params).map_err(|e| ctx(&e.to_string()))?;
        for row in &result.rows {
            for (cell, kind) in row.iter().zip(&kinds) {
                if !fits(cell, *kind) && (kind.is_some() || !text.contains(" UNION ")) {
                    return Err(ctx(&format!("{cell:?} in a column with {kind:?}")));
                }
            }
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
        .unwrap_or(180);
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
             incremental={} rebuilds={} errors={} feeds={} changed_rows={} limited={} \
             over_the_limit={} poor={} stopped={} rewritten={}",
            t.histories,
            t.versions,
            t.maintained,
            t.incremental,
            t.rebuilds,
            t.errors,
            t.feeds,
            t.changed_rows,
            t.limited,
            t.over_the_limit,
            t.poor,
            t.stopped,
            t.rewritten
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
    for (text, reason) in [
        (
            "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WHERE NOT EXISTS { \
             MATCH (y) OPTIONAL MATCH (y)-->(z) RETURN z } } RETURN x",
            "an OPTIONAL MATCH in a subquery",
        ),
        (
            "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) OPTIONAL MATCH (y)-->(z) RETURN z } RETURN x",
            "an OPTIONAL MATCH in a subquery",
        ),
        (
            "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WITH y WHERE y.k IS NULL RETURN y } RETURN x",
            "a WITH in a subquery",
        ),
        (
            "MATCH (x) WHERE COUNT { MATCH (x)-->(y) UNWIND [1, 2] AS i RETURN i } > 1 RETURN x",
            "an UNWIND in a subquery",
        ),
        (
            "MATCH shortestPath((x)-[*]->(y)) RETURN x, y",
            "shortestPath or allShortestPaths",
        ),
        (
            "MATCH p = allShortestPaths((x)-[*]->(y)) RETURN p",
            "shortestPath or allShortestPaths",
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
        assert!(why.contains(reason), "{text}: {why}");
        assert_fresh(&next);
    }
}

/// Every construct follows the same edits, one commit each.
#[test]
fn every_reading_clause_is_maintained() {
    let mut g = Graph::directed();
    for (i, id) in ["a", "b", "c", "d", "e"].iter().enumerate() {
        let label = Value::from(["A", "B"][i % 2]);
        g.add_node_with_attrs(id, [("k", Value::Int(i as i64)), ("label", label)])
            .unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "a", 3), ("d", "d", 4)])
        .unwrap();
    let base = g.commit("");
    let mut versions = Vec::new();
    for edit in 0..14 {
        match edit {
            0 => g.add_edge("a", "c", 2).unwrap(),
            1 => g.remove_edge("b", "c").unwrap(),
            2 => g.add_edges([("e", "a", 1), ("c", "e", 9)]).unwrap(),
            3 => g.set_node_attr("a", "k", 9).unwrap(),
            4 => g.set_weight("c", "a", 7).unwrap(),
            5 => g.remove_node("b").unwrap(),
            6 => g.set_node_attr("c", "label", "B").unwrap(),
            7 => g.add_node_with_attrs("b", [("k", Value::Int(2))]).unwrap(),
            8 => g
                .add_edges([("b", "a", 1), ("a", "b", 1), ("b", "b", 1)])
                .unwrap(),
            9 => g.set_edge_attr("a", "b", "type", "T").unwrap(),
            10 => g.remove_node_attr("d", "k").unwrap(),
            11 => g
                .remove_edges([("a", "b"), ("a", "c"), ("e", "a")])
                .unwrap(),
            12 => g.set_node_attr("d", "k", 1).unwrap(),
            _ => g.remove_nodes(["a", "d"]).unwrap(),
        }
        versions.push(g.commit(""));
    }
    for text in [
        "MATCH (x) OPTIONAL MATCH (x)-->(y) RETURN x, y",
        "MATCH (x) OPTIONAL MATCH (x)-->(y:B)-->(z) WHERE y.k < z.k RETURN x, y, z",
        "OPTIONAL MATCH (x:A)-->(y:A) RETURN x, y",
        "MATCH (x) OPTIONAL MATCH (x)-->(y) OPTIONAL MATCH (y)-->(z:B) RETURN x, y, z",
        "MATCH (x) OPTIONAL MATCH (x)-->(y) MATCH (y)-->(z) RETURN x, y, z",
        "MATCH (x) OPTIONAL MATCH (x)-->(y) RETURN x, count(y) AS n ORDER BY n DESC, x",
        "MATCH (x)-[*1..2]->(y) RETURN x, y",
        "MATCH (x)-[p*0..3]->(y) RETURN x, [r IN p | endNode(r).k] AS ks, size(p) AS n",
        "MATCH (x)-[*]-(y:B) RETURN x, count(*) AS trails",
        "MATCH (x)-->(y), (x)-[:T*2..]->(y) RETURN x, y",
        "MATCH (x)-->(y) MATCH (y)-[*..2]->(z)-->(x) RETURN x, y, z",
        "MATCH (x) UNWIND [x.k, 2] AS k RETURN x, k",
        "UNWIND [1, 2, 9] AS k MATCH (x {k: k})-->(y) RETURN k, x, y",
        "MATCH (x)-->(y) WITH x, collect(y) AS ys UNWIND ys AS y MATCH (y)-->(z) RETURN x, y, z",
        "MATCH (x) WITH x AS y WHERE y.k > 1 MATCH (y)-->(z) RETURN y, z",
        "MATCH (x)-->(y) WITH y, count(*) AS n, sum(x.k) AS s WHERE n > 1 RETURN y, n, s",
        "MATCH (x)-->(y) WITH DISTINCT y MATCH (y)-->(z) RETURN y, z",
        "MATCH (x) WITH x ORDER BY x.k DESC SKIP 1 LIMIT 2 MATCH (x)-->(y) RETURN x, y",
        "MATCH (x) WITH x ORDER BY x.k LIMIT 3 WHERE x:B RETURN x, x.k AS k",
        "MATCH (x) WITH x.k AS k, count(*) AS n WITH max(k) AS top, sum(n) AS all RETURN top, all",
        "MATCH (x)-[r]->(y) WITH r ORDER BY weight(r) LIMIT 2 MATCH (z)-[r]->() RETURN z, r",
        "MATCH (x:A) RETURN x UNION MATCH (x)-->(y) RETURN y AS x",
        "MATCH (x:A) RETURN x.k AS k UNION ALL MATCH (x:B) RETURN x.k AS k ORDER BY k LIMIT 1",
        "MATCH (x)-[r]->(y), (z)-[r]->(w) RETURN x, z",
        "MATCH (x)-[r]->(y) MATCH (z)-[r]->(w) RETURN x, z",
        "MATCH p = (x)-->(y) RETURN p",
        "MATCH p = (x:A) RETURN p, length(p)",
        "MATCH p = (x)-[*1..2]->()-->(y) WHERE length(p) > 2 RETURN [n IN nodes(p) | n.k] AS ks",
        "MATCH p = (x)-[:T*0..2]-(y), q = (y)<--() RETURN p, relationships(q) AS rs ORDER BY p DESC",
        "MATCH (x) OPTIONAL MATCH p = (x)-[*2]->() RETURN x, length(p), nodes(p)",
        "MATCH p = (x)-->(y) WHERE all(r IN relationships(p) WHERE weight(r) > 1) RETURN x, p",
        "MATCH p = (x)-->() WITH p, x UNWIND nodes(p) AS n MATCH (n)-->(m) RETURN p, m",
        "MATCH p = (x)-->() RETURN p, count(*) AS n UNION MATCH p = (x:A) RETURN p, 1 AS n",
    ] {
        let mut sq = standing(&base, text, UpdatePolicy::Dynamic);
        assert!(sq.is_maintained(), "{text}");
        assert_fresh(&sq);
        let mut before = sq.result();
        for v in &versions {
            let next = sq.at(v).unwrap();
            assert_eq!(next.mode(), UpdateMode::Incremental, "{text}");
            assert_fresh(&next);
            let after = next.result();
            let feed = sq.changes(&next).unwrap();
            check_changes(text, &feed, &before, &after).unwrap();
            (sq, before) = (next, after);
        }
        assert_fresh(&sq.at(&versions[13]).unwrap());
    }
}

/// One edit costs a few steps, whatever the size of the graph.
#[test]
fn updates_of_every_clause_cost_what_they_change() {
    let n = 1000;
    let ids: Vec<String> = (0..n).map(|i| format!("v{i:04}")).collect();
    let mut g = Graph::directed();
    for (i, id) in ids.iter().enumerate() {
        g.add_node_with_attrs(id, [("k", Value::Int(i as i64))])
            .unwrap();
    }
    for i in 0..n {
        g.add_edge(&ids[i], &ids[(i + 1) % n], 1).unwrap();
    }
    let base = g.commit("ring");
    g.add_edge(&ids[500], &ids[700], 1).unwrap();
    g.remove_edge(&ids[600], &ids[601]).unwrap();
    let next = g.commit("");
    for text in [
        "MATCH (a) OPTIONAL MATCH (a)-->(b) RETURN a, b",
        "MATCH (a) OPTIONAL MATCH (a)-->(b) OPTIONAL MATCH (b)-->(c) RETURN a, b, c",
        "MATCH (a)-[*1..3]->(b) RETURN a, b",
        "MATCH (a)-[p*2]->(b)-->(c) RETURN a, c, size(p) AS n",
        "MATCH (a) UNWIND [1, 2] AS i MATCH (a)-->(b) RETURN i, b",
        "MATCH (a) WITH a AS b WHERE b.k >= 0 MATCH (b)-->(c) RETURN b, c",
        "MATCH (a)-->(b) WITH b, count(*) AS n MATCH (b)-->(c) RETURN c, n",
        "MATCH (a)-->(b) WITH b, count(*) AS n WHERE n > 0 MATCH (c)-->(b) RETURN c, n",
        "MATCH (a) WITH a ORDER BY a.k SKIP 10 LIMIT 900 MATCH (a)-->(b) RETURN a, b",
        "MATCH (a)-->(b) RETURN a UNION MATCH (a)-->(b) RETURN b AS a",
        "MATCH (a)-->(b) RETURN a UNION ALL MATCH (a)-->(b) RETURN b AS a",
    ] {
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        let moved = sq.at(&next).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental, "{text}");
        assert_fresh(&moved);
        let (all, some) = (sq.stats().work, moved.stats().work);
        assert!(all >= 1000 && some <= 120, "{text}: {some} of {all}");
        assert!(
            moved.stats().copied_blocks <= 90,
            "{text}: {:?}",
            moved.stats()
        );
    }
}

/// People who live in one of two cities and each know the next one.
fn people(n: usize) -> Graph {
    let mut g = Graph::directed();
    let labeled = |label: &str| [("label", Value::from(label))];
    let typed = |g: &mut Graph, a: &str, b: &str, name: &str| {
        g.add_edge(a, b, 1).unwrap();
        g.set_edge_attr(a, b, "type", name).unwrap();
    };
    for (id, label) in [
        ("Kyoto", "City"),
        ("Nara", "City"),
        ("Japan", "Country"),
        ("Acme", "Company"),
    ] {
        g.add_node_with_attrs(id, labeled(label)).unwrap();
    }
    for i in 0..n {
        g.add_node_with_attrs(&format!("p{i}"), labeled("Person"))
            .unwrap();
    }
    for i in 0..n {
        let city = if i < 10 { "Nara" } else { "Kyoto" };
        typed(&mut g, &format!("p{i}"), city, "LIVES_IN");
        typed(
            &mut g,
            &format!("p{i}"),
            &format!("p{}", (i + 1) % n),
            "KNOWS",
        );
    }
    typed(&mut g, "Kyoto", "Japan", "IN");
    typed(&mut g, "Nara", "Japan", "IN");
    typed(&mut g, "Acme", "p3", "EMPLOYS");
    g
}

/// The update of the standing query `text` from what `g` holds to what it holds after `edit`.
fn updated(mut g: Graph, text: &str, edit: impl FnOnce(&mut Graph)) -> StandingQuery {
    let base = g.commit("");
    edit(&mut g);
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(
        moved.mode(),
        UpdateMode::Incremental,
        "{text}: {:?}",
        moved.stats()
    );
    assert_fresh(&moved);
    moved
}

/// The type of a relationship and the labels of a node say whether a step can bind what changed.
#[test]
fn changes_that_no_step_can_bind_cost_nothing() {
    let g = || people(300);
    let of = |name: &'static str, a: &'static str, b: &'static str| {
        move |g: &mut Graph| {
            g.add_edge(a, b, 1).unwrap();
            g.set_edge_attr(a, b, "type", name).unwrap();
        }
    };
    let knows = "MATCH (p:Person)-[:KNOWS]->(q:Person) RETURN q.x, count(*)";
    let country = "MATCH (p:Person)-[:LIVES_IN]->(c:City)-[:IN]->(r:Country) RETURN p, r";
    let employs = "MATCH (p:Person)-[:KNOWS]->(q:Person) MATCH (s:Company)-[:EMPLOYS]->(q) \
                   RETURN p, s";
    let unwound = "MATCH (p:Person)-[:KNOWS]->(q:Person) UNWIND [p, q] AS x \
                   MATCH (x)-[:LIVES_IN]->(c) RETURN x, c";
    let trails = "MATCH (p:Person)-[:LIVES_IN*1..2]->(c:Country) RETURN p, c";
    let homes = "MATCH (p:Person)-[:LIVES_IN]->(c:Country) RETURN c.x, count(*)";
    let visits = "MATCH (p:Person)-[:VISITED]->(c:City) RETURN c.x, count(*)";
    for moved in [
        updated(g(), knows, |g| g.set_node_attr("Kyoto", "x", 1).unwrap()),
        updated(g(), knows, |g| {
            g.set_node_attr("Kyoto", "label", "Town").unwrap()
        }),
        updated(g(), country, of("TWIN_OF", "Kyoto", "Nara")),
        updated(g(), employs, |g| {
            g.add_node_with_attrs("s", [("label", Value::from("Ship"))])
                .unwrap()
        }),
        updated(g(), unwound, of("LIKES", "p5", "p9")),
        updated(g(), trails, |g| {
            g.set_node_attr("Kyoto", "label", "Town").unwrap()
        }),
        // The relationship fits, but not the node at its end; or the node fits, but not what leads to it.
        updated(g(), homes, of("LIVES_IN", "p20", "Nara")),
        updated(g(), homes, |g| g.set_node_attr("Kyoto", "x", 1).unwrap()),
        updated(g(), visits, |g| g.set_node_attr("Kyoto", "x", 1).unwrap()),
    ] {
        let st = moved.stats();
        assert_eq!(
            (st.seeds, st.work, st.delta_rows),
            (0, 0, 0),
            "{}",
            moved.text()
        );
        assert!(st.changed_nodes + st.changed_edges > 0);
    }
}

/// Every form of a subquery, everywhere where one can stand, follows the changes.
#[test]
fn subqueries_follow_the_changes() {
    let mut g = Graph::directed();
    for (i, id) in ["a", "b", "c", "d", "e"].iter().enumerate() {
        g.add_node_with_attrs(id, [("k", Value::Int(i as i64))])
            .unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("d", "d", 4)])
        .unwrap();
    let base = g.commit("");
    let mut versions = Vec::new();
    for edit in 0..8 {
        match edit {
            0 => g.add_edge("a", "c", 2).unwrap(),
            1 => g.remove_edge("a", "b").unwrap(),
            2 => g.set_node_attr("c", "k", 0).unwrap(),
            3 => g.remove_edge("a", "c").unwrap(),
            4 => g.add_edges([("e", "a", 1), ("c", "e", 9)]).unwrap(),
            5 => g.set_edge_attr("e", "a", "type", "T").unwrap(),
            6 => g.remove_node("b").unwrap(),
            _ => g.add_node("f").unwrap(),
        }
        versions.push(g.commit(""));
    }
    for text in [
        "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WHERE y.k > 1 } RETURN x",
        "MATCH (x) WHERE NOT (x)-->() RETURN x",
        "MATCH (x), (y) WHERE x.k < y.k AND NOT (x)-->(y) RETURN x, y",
        "MATCH (x) WHERE COUNT { MATCH (x)--(y) } > 1 RETURN x",
        "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) MATCH (y)-->(z) WHERE z.k <> x.k } RETURN x",
        "MATCH (x) OPTIONAL MATCH (x)-->(y) WHERE NOT (y)-->() RETURN x, y",
        "MATCH (x) WITH x, COUNT { MATCH (x)<--() } AS n WHERE n = 0 RETURN x, n",
        "MATCH (x) WITH x ORDER BY COUNT { MATCH (x)-->() } DESC, x LIMIT 2 RETURN x",
        "MATCH (x) RETURN x, [(x)-[r]->(y) WHERE y.k >= 0 | [y, weight(r)]] AS ys",
        "MATCH (x) RETURN x ORDER BY COUNT { MATCH (x)-[*1..2]->() } DESC, x SKIP 1",
        "MATCH (x {k: COUNT { MATCH (:Nothing) }}) RETURN x",
        "MATCH (x)-[r]->() WHERE EXISTS { MATCH (y)-[r]->() WHERE y.k > 0 } RETURN x",
        "MATCH (x) RETURN COUNT { MATCH (x)-->() } AS n, count(*) AS c",
        "MATCH (x) RETURN x, EXISTS { MATCH ()-[:T]->() } AS t",
        "MATCH (x) RETURN x, COUNT { MATCH (x)-->(y) RETURN y.k AS k \
         UNION MATCH (x)<--(y) RETURN y.k AS k } AS n",
        "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WHERE y.k > 1 RETURN y \
         UNION ALL MATCH (x)<--(y) WHERE y.k = 0 RETURN y } RETURN x",
        // The rows have the node only from a list that a subquery gives.
        "MATCH (x) UNWIND [(x)-->(y) | y] AS z RETURN x, z, COUNT { MATCH (z)-->() } AS n",
        // Subqueries within subqueries: with variables of the outer one, of what is around both, and of both.
        "MATCH (x) WHERE EXISTS { MATCH (x)-->(y) WHERE NOT (y)-->(x) } RETURN x",
        "MATCH (x) RETURN x, COUNT { MATCH (x)--(y) WHERE (x)-->() OR (y)-->() } AS n",
        "MATCH (x) RETURN x, COUNT { (x)-->(y) WHERE EXISTS { (y)-->(z) WHERE NOT (z)-->() } } AS n",
        "MATCH (x) RETURN x, [(x)-->(y) WHERE NOT (y)-->() | y.k] AS ys, [(x)<--(y) | [(y)<--(z) | z]] AS zs",
        "MATCH (x) RETURN x, COUNT { (x)-->(y) WHERE any(z IN [(y)-->(z) | z] WHERE (z)-->()) } AS n",
        "MATCH (x) RETURN x, COUNT { (x)-->() WHERE EXISTS { ()-[:T]->() } } AS n",
        // What a subquery makes of its matches at its end.
        "MATCH (x) RETURN x, COUNT { MATCH (x)-->()-->(z) RETURN DISTINCT z } AS n",
        "MATCH (x) WHERE COUNT { MATCH (x)-->(y) RETURN y.k > 1, count(*) } > 1 RETURN x",
        "MATCH (x) RETURN x, COUNT { MATCH (x)--(y) RETURN y ORDER BY y.k SKIP 1 LIMIT 1 } AS n",
    ] {
        let mut sq = standing(&base, text, UpdatePolicy::Dynamic);
        assert_fresh(&sq);
        let mut incremental = 0;
        for s in &versions {
            let next = sq.at(s).unwrap();
            assert!(next.is_maintained(), "{text}: {:?}", next.stats());
            assert_fresh(&next);
            incremental += usize::from(next.mode() == UpdateMode::Incremental);
            sq = next;
        }
        assert!(incremental >= 5, "{text}: {incremental}");
        let history = query_history(versions.last().unwrap(), text, &no_params(), None).unwrap();
        let last = sq.result().rows.len();
        let now = history.spans.iter().filter(|x| x.until.is_none()).count();
        assert_eq!(now, last, "{text}");
    }
}

/// What an update costs does not depend on the rows that a change does not concern.
#[test]
fn a_change_in_a_subquery_concerns_the_rows_that_hold_its_variables() {
    let towns = |n: usize| {
        let mut g = people(n);
        for id in ["x", "y", "z"] {
            g.add_node_with_attrs(id, [("label", Value::from("Person"))])
                .unwrap();
        }
        g
    };
    let knows = |g: &mut Graph, a: &str, b: &str| {
        g.add_edge(a, b, 1).unwrap();
        g.set_edge_attr(a, b, "type", "KNOWS").unwrap();
    };
    let loners = "MATCH (p:Person) WHERE NOT EXISTS { MATCH (p)-[:KNOWS]->(q:Person) \
                  WHERE q.away IS NULL } RETURN p";
    // The first match, the second, the last one that goes, and an attribute that only the subquery reads.
    type Change<'a> = &'a dyn Fn(&mut Graph);
    let first: Change = &|g| knows(g, "x", "y");
    let second: Change = &|g| knows(g, "x", "z");
    let gone: Change = &|g| g.remove_edge("x", "y").unwrap();
    let away: Change = &|g| g.set_node_attr("y", "away", 1).unwrap();
    let nothing: Change = &|_| {};
    for (before, change, delta, looked_at) in [
        (nothing, first, -1, 1),
        (first, second, 0, 0),
        (first, gone, 1, 1),
        // (The row of `y` itself is looked at on both versions, too.)
        (first, away, 1, 3),
    ] {
        let work = [100, 1000].map(|n| {
            let mut g = towns(n);
            before(&mut g);
            let moved = updated(g, loners, change);
            let st = moved.stats();
            let rows = st.added_rows as i64 - st.removed_rows as i64;
            assert_eq!(rows, delta, "{st:?}");
            // A match more than the first changes no row, and so none is looked at again.
            assert_eq!(st.delta_rows, looked_at, "{st:?}");
            st.work
        });
        assert!(work[0] == work[1] && work[0] < 40, "{work:?}");
    }
    // Labels and types say that no subquery can use what is new at a hub.
    let sold = "MATCH (p:Person) WHERE NOT (p)-[:LIVES_IN]->(:City)-[:SELLS]->() RETURN p";
    for (text, a, b, name) in [
        (loners, "Kyoto", "x", "KNOWS"),
        (sold, "Japan", "x", "SELLS"),
        (sold, "Kyoto", "x", "BUYS"),
    ] {
        let work = [100, 1000].map(|n| {
            let moved = updated(towns(n), text, |g| {
                g.add_edge(a, b, 1).unwrap();
                g.set_edge_attr(a, b, "type", name).unwrap();
            });
            assert_eq!(moved.stats().delta_rows, 0);
            moved.stats().work
        });
        assert!(work[0] == work[1] && work[0] < 10, "{text}: {work:?}");
    }
}

/// A subquery is asked again because of what it reads itself, and not because of what the rest of the query reads.
#[test]
fn what_only_the_outer_part_reads_asks_no_subquery_again() {
    let star = |n: usize| {
        let mut g = people(10);
        for i in 0..n {
            g.add_node(&format!("fan{i}")).unwrap();
            for (a, b) in [
                (format!("fan{i}"), "p5".into()),
                ("p5".into(), format!("fan{i}")),
            ] {
                g.add_edge(&a, &b, 1).unwrap();
                g.set_edge_attr(&a, &b, "type", "KNOWS").unwrap();
            }
        }
        g
    };
    for text in [
        "MATCH (p:Person) RETURN p.name, COUNT { (p)-[:KNOWS]->(f) } AS friends",
        "MATCH (p:Person) RETURN p.name, EXISTS { (p)-[:KNOWS]->(f) WHERE f.age > 3 } AS e",
        "MATCH (p:Person) RETURN p.name, \
             EXISTS { (p)-[:KNOWS]->(f) WHERE f.age > 3 AND NOT (f)-[:KNOWS]->(p) } AS e",
        // The outer subquery reads the name, but not the inner one.
        "MATCH (p:Person) WHERE EXISTS { (p)-[:LIVES_IN]->(c) WHERE p.name IS NULL \
             AND COUNT { (p)-[:KNOWS]->(f) } > 0 } RETURN p.name",
    ] {
        let costs = [100, 1000].map(|n| {
            let rename = |g: &mut Graph| g.set_node_attr("p5", "name", "Eve").unwrap();
            let stats = updated(star(n), text, rename).stats().clone();
            assert!(stats.delta_rows <= 2, "{text}: {stats:?}");
            stats.work
        });
        // (The row itself asks again, on both versions.)
        assert!(costs[1] <= 2 * 1000 + 50, "{text}: {costs:?}");
    }
}

/// `DISTINCT` and aggregates make something of the matches only. So the rows whose matches change are asked again.
#[test]
fn what_a_subquery_makes_of_its_matches_costs_what_the_matches_cost() {
    for (text, change) in [
        (
            "MATCH (p:Person) RETURN p, COUNT { MATCH (p)-[:KNOWS]->()-[:KNOWS]->(q) RETURN DISTINCT q } AS n",
            true,
        ),
        (
            "MATCH (p:Person) RETURN p, COUNT { MATCH (p)-[:KNOWS]->(q) RETURN q.x, count(*) } AS n",
            false,
        ),
        (
            "MATCH (p:Person) WHERE EXISTS { MATCH (p)-[:KNOWS]->(q) RETURN q ORDER BY q SKIP 1 } RETURN p",
            true,
        ),
    ] {
        let work = [100, 1000].map(|n| {
            let mut g = people(n);
            let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
            g.add_edge("p20", "p40", 1).unwrap();
            g.set_edge_attr("p20", "p40", "type", "KNOWS").unwrap();
            let next = sq.at(&g.commit("")).unwrap();
            assert_eq!(
                next.mode(),
                UpdateMode::Incremental,
                "{text}: {:?}",
                next.stats()
            );
            assert_fresh(&next);
            assert_eq!(rows(&next) != rows(&sq), change, "{text}");
            next.stats().work
        });
        assert!(work[0] == work[1] && work[0] < 150, "{text}: {work:?}");
    }
}

/// A change in a subquery within others leads out of each of them, to the rows that hold their variables.
#[test]
fn a_change_leads_out_of_subqueries_in_subqueries() {
    for text in [
        "MATCH (p:Person) WHERE EXISTS { MATCH (p)-[:KNOWS]->(q) WHERE NOT (q)-[:KNOWS]->(p) } RETURN p",
        "MATCH (p:Person) WHERE NOT EXISTS { MATCH (p)-[:KNOWS]->(q) WHERE (q)-[:KNOWS]->(p) } RETURN p",
        "MATCH (p:Person) RETURN p, COUNT { MATCH (p)-[:KNOWS]->(q) \
         WHERE EXISTS { (q)-[:KNOWS]->(r) WHERE NOT (r)-[:KNOWS]->(q) } } AS n",
        "MATCH (p:Person) RETURN p, [(p)-[:KNOWS]->(q) WHERE NOT (q)-[:KNOWS]->(p) | q] AS qs",
        "MATCH (p:Person) RETURN p, [(p)-[:KNOWS]->(q) | [(q)-[:KNOWS]->(r) | r]] AS qs",
        "MATCH (p:Person) RETURN p, COUNT { (p)-[:KNOWS]->(q) \
         WHERE any(r IN [(q)-[:KNOWS]->(r) | r] WHERE (r)-[:KNOWS]->(q)) } AS n",
    ] {
        let work = [100, 1000].map(|n| {
            let mut g = people(n);
            let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
            g.add_edge("p21", "p20", 1).unwrap();
            g.set_edge_attr("p21", "p20", "type", "KNOWS").unwrap();
            let next = sq.at(&g.commit("")).unwrap();
            assert_eq!(
                next.mode(),
                UpdateMode::Incremental,
                "{text}: {:?}",
                next.stats()
            );
            assert_fresh(&next);
            assert_ne!(rows(&next), rows(&sq), "{text}");
            next.stats().work
        });
        assert!(work[0] == work[1] && work[0] < 300, "{text}: {work:?}");
    }
    // The answer of the inner one is the same for all rows. It matters only as far as the outer one changes.
    let any = "MATCH (p:Person) RETURN p, EXISTS { (c:Company) WHERE NOT EXISTS { \
               (:Person)-[:KNOWS]->(:City) } OR c.big } AS e";
    let knows = |g: &mut Graph| {
        g.add_edge("p7", "Kyoto", 1).unwrap();
        g.set_edge_attr("p7", "Kyoto", "type", "KNOWS").unwrap();
    };
    let mut g = people(50);
    g.set_node_attr("Acme", "big", true).unwrap();
    assert_eq!(updated(g, any, knows).stats().delta_rows, 0);
    let mut g = people(50);
    g.set_node_attr("Acme", "big", false).unwrap();
    let sq = standing(&g.commit(""), any, UpdatePolicy::Dynamic);
    knows(&mut g);
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let why = next.stats().reason.clone().unwrap();
    assert!(why.contains("the same for all rows"), "{why}");
    assert_fresh(&next);
}

/// `explain` names the steps from which no relationship leads to a variable from outside, and what they bind makes an
/// update evaluate everything.
#[test]
fn a_plan_names_the_steps_whose_changes_concern_every_row() {
    let rebuilds = |text: &str| {
        let s = people(20).commit("");
        let plan = query::explain(&s, text, &no_params()).unwrap();
        assert!(plan.maintained);
        (plan.rebuilds.clone(), plan.to_string())
    };
    let apart = "EXISTS { MATCH (x), (y) WHERE y.k = a.k }";
    let (steps, shown) = rebuilds(&format!("MATCH (a:Person) WHERE {apart} RETURN a"));
    assert_eq!(
        steps,
        [format!("(x) in {apart}"), format!("(y) in {apart}")]
    );
    let end = format!(
        "standing query: maintained, but evaluated from scratch after every change that one of these steps can bind:\n  \
         (x) in {apart}\n  (y) in {apart}"
    );
    assert!(shown.ends_with(&end), "{shown}");
    let base = people(20).commit("");
    for (text, listed) in [
        (
            "MATCH (a:Person) RETURN a, COUNT { (a)-[:KNOWS]->(b) WHERE NOT (b)-[:KNOWS]->(a) } AS n",
            vec![],
        ),
        // One answer for all rows: it is compared first, whatever is within it.
        (
            "MATCH (a:Person) WHERE EXISTS { (q:Person) WHERE EXISTS { (r:Person) WHERE r.k > q.k } } RETURN a",
            vec![],
        ),
        (
            "MATCH (a:Person) RETURN a, COUNT { (a)-->(b) WHERE EXISTS { (r:Person)-->(t) WHERE r.k > b.k } } AS n",
            vec!["(r:Person)", "-->(t)"],
        ),
        (
            "MATCH (a:Person) RETURN a, COUNT { (q:Person) WHERE q.k = a.k } AS n",
            vec!["(q:Person)"],
        ),
    ] {
        let (steps, _) = rebuilds(text);
        let steps: Vec<&str> = steps
            .iter()
            .map(|s| s.split(" in ").next().unwrap())
            .collect();
        assert_eq!(steps, listed, "{text}");
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        let mut w = base.branch();
        w.set_node_attr("p3", "k", 1).unwrap();
        let next = sq.at(&w.commit("")).unwrap();
        assert_fresh(&next);
        let why = next.stats().reason.clone().unwrap_or_default();
        assert_eq!(
            why.contains("can concern every row"),
            !listed.is_empty(),
            "{text}: {why}"
        );
    }
}

/// The search of a subquery that is asked again counts for the budget of the update.
#[test]
fn the_budget_of_an_update_counts_the_work_in_subqueries() {
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..3000).map(|i| format!("v{i:04}")).collect();
    g.add_nodes(&ids).unwrap();
    g.add_node_with_attrs("hub", [("label", Value::from("Hub"))])
        .unwrap();
    for id in &ids {
        g.add_edge("hub", id, 1).unwrap();
    }
    let text = "MATCH (h:Hub) RETURN h, COUNT { MATCH (h)-->(x) } AS n";
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    assert!(sq.stats().work > 3000, "{:?}", sq.stats());
    g.remove_edge("hub", &ids[0]).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    let why = moved.stats().reason.clone().unwrap();
    assert!(why.contains("budget of"), "{why}");
    assert!(moved.is_maintained());
    assert_eq!(rows(&moved), [[Value::from("hub"), Value::Int(2999)]]);
}

/// A subquery without a variable from outside has one answer for all rows.
#[test]
fn a_subquery_without_outer_variables_is_asked_once() {
    let any = "MATCH (p:Person) WHERE EXISTS { MATCH (c:Company)-[:EMPLOYS]->() } RETURN p";
    let hires = |g: &mut Graph| {
        g.add_edge("Acme", "p5", 1).unwrap();
        g.set_edge_attr("Acme", "p5", "type", "EMPLOYS").unwrap();
    };
    let work = [100, 1000].map(|n| updated(people(n), any, hires).stats().work);
    assert!(work[0] == work[1] && work[0] < 20, "{work:?}");
    let mut g = people(50);
    let sq = standing(&g.commit(""), any, UpdatePolicy::Dynamic);
    g.remove_edge("Acme", "p3").unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let why = next.stats().reason.clone().unwrap();
    assert!(why.contains("the same for all rows"), "{why}");
    assert!(next.is_maintained() && rows(&next).is_empty());
}

/// That answer stays with its version. An update asks for the new one, once, if a row has asked before, and an
/// evaluation from scratch goes on with it: so neither costs more than the subquery itself.
#[test]
fn an_answer_that_is_the_same_for_all_rows_is_found_once_for_each_version() {
    let older = "{ MATCH (q:Person)-[:KNOWS]->(r) WHERE q.age > r.age + 100 }";
    let build = |text: &str| {
        let mut g = people(1000);
        for i in 0..1000 {
            g.set_node_attr(&format!("p{i}"), "age", i % 50).unwrap();
        }
        g.set_node_attr("p0", "k", 0).unwrap();
        let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
        let work = sq.stats().work;
        (g, sq, work)
    };
    let (mut g, mut sq, once) = build(&format!(
        "MATCH (p {{k: 0}}) WHERE NOT EXISTS {older} RETURN p"
    ));
    assert!(once > 2000, "{once}");
    for age in 60..63 {
        g.set_node_attr("p7", "age", age).unwrap();
        sq = sq.at(&g.commit("")).unwrap();
        assert_eq!(sq.mode(), UpdateMode::Incremental, "{:?}", sq.stats());
        assert!(sq.stats().work < once + 50, "{once}: {:?}", sq.stats());
        assert_eq!(rows(&sq), strs(&[&["p0"]]));
    }
    // Another number: the rows are found again, but not the number.
    let (mut g, sq, once) = build(&format!("MATCH (p) WHERE p.k = COUNT {older} RETURN p"));
    g.set_node_attr("p7", "age", 500).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert!(next.stats().work < once + 50, "{once}: {:?}", next.stats());
    assert_fresh(&next);
    assert!(next.is_maintained() && rows(&next).is_empty());
    // Nobody has asked, so no row depends on the answer. The first one that asks gets the new one.
    let (mut g, sq, _) = build(&format!("MATCH (p:Nobody) RETURN p, EXISTS {older} AS e"));
    g.set_node_attr("p7", "age", 500).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert!(next.stats().work < 20, "{:?}", next.stats());
    g.set_node_attr("Acme", "label", "Nobody").unwrap();
    let last = next.at(&g.commit("")).unwrap();
    assert_fresh(&last);
    assert_eq!(rows(&last), [[Value::from("Acme"), Value::Bool(true)]]);
}

/// A property of a variable from outside cannot fail if a pattern has bound it there. So the subquery is searched
/// from that variable, whichever end its pattern begins with, and what changes leads to it.
#[test]
fn a_subquery_is_searched_from_its_variables_from_outside() {
    let older = |p: &str| {
        format!("COUNT {{ (q:Person)-[:KNOWS]->({p}) WHERE q.age > {p}.age AND id(q) <> id({p}) }}")
    };
    let town = |n: usize| {
        let mut g = people(n);
        for i in 0..n {
            g.set_node_attr(&format!("p{i}"), "age", (i % 7) as i64)
                .unwrap();
        }
        g
    };
    for text in [
        format!("MATCH (p:Person) RETURN p, {} AS n", older("p")),
        format!("MATCH (p:Person) WHERE {} > 0 RETURN p", older("p")),
        format!("MATCH (p:Person) WITH p AS o, 1 AS x RETURN o, {} AS n", older("o")),
        format!("MATCH (p:Person) RETURN p AS o ORDER BY {}, id(o)", older("o")),
        format!("MATCH (p:Person) RETURN DISTINCT p AS o ORDER BY {}, id(o)", older("p")),
        "MATCH (p:Person) OPTIONAL MATCH (p)-[r:EMPLOYS]-() \
         RETURN p, EXISTS { (q:Person)-[s:KNOWS]->(p) WHERE type(s) <> type(r) OR s.x > p.age } AS e"
            .to_owned(),
    ] {
        let work = [100, 1000].map(|n| {
            let mut g = town(n);
            let sq = standing(&g.commit(""), &text, UpdatePolicy::Dynamic);
            g.set_node_attr("p5", "age", 3).unwrap();
            let next = sq.at(&g.commit("")).unwrap();
            assert_fresh(&next);
            let why = next.stats();
            assert_eq!(next.mode(), UpdateMode::Incremental, "{text}: {why:?}");
            [sq.stats().work, why.work]
        });
        let [few, many] = work;
        assert!(many[0] < 11 * few[0], "{text}: {work:?}");
        assert!(many[1] == few[1] && many[1] < 100, "{text}: {work:?}");
    }
    // A name for something else is known to be nothing: the condition can fail, and every person is asked.
    let mut g = town(100);
    let text = "MATCH (p:Person) WITH p.age AS p WHERE \
                EXISTS { (q:Person)-[:KNOWS]->(r) WHERE q.age > p.age } RETURN p";
    let error = StandingQuery::build(&g.commit(""), text, &no_params()).unwrap_err();
    assert!(
        error.to_string().contains("cannot read property `age`"),
        "{error}"
    );
}

/// Neither a pattern predicate nor a property of a node that is bound can raise an error. So both are searched and
/// followed like conditions, whichever end a pattern begins with.
#[test]
fn a_predicate_or_a_property_of_a_bound_node_hides_no_lookup() {
    let town = |n: usize| {
        let mut g = people(n);
        for i in 0..n {
            g.set_node_attr(&format!("p{i}"), "age", (i / 10) as i64)
                .unwrap();
        }
        for i in (0..n).step_by(3) {
            let (a, b) = (format!("p{i}"), format!("p{}", (i + 40) % n));
            g.add_edge(&a, &b, 1).unwrap();
            g.set_edge_attr(&a, &b, "type", "LIKES").unwrap();
        }
        g
    };
    for text in [
        "MATCH (a:Person) MATCH (c:Person)-[:KNOWS]->(a) WHERE NOT (c)-[:LIKES]->() RETURN a, c",
        "MATCH (a:Person)-[:LIKES]->(b), (c:Person)-[:KNOWS]->(b) WHERE NOT (c)-[:LIKES]->() RETURN a, c",
        "MATCH (c:Person)-[:KNOWS]->(a) WHERE EXISTS { (c)-[r:LIKES]->(d) WHERE type(r) <> 'X' AND d.age > c.age } \
         RETURN a, c",
        "MATCH (a:Person) MATCH (c:Person)-[:KNOWS]->(a) WHERE coalesce(c.age, 0) > 1 \
         AND any(x IN [1, 2, 3] WHERE x = c.age) AND CASE WHEN c.age = 3 THEN c:Person ELSE c:City END RETURN a, c",
        "MATCH (r)-[:KNOWS]->(q), (p:Person {age: r.age})-[:KNOWS]->(r) RETURN p, q",
        "MATCH (p:Person) MATCH (q:Person {age: p.age})-[:KNOWS]->(p) RETURN p, q",
        "MATCH (p:Person) RETURN p, COUNT { (q:Person {age: p.age})-[:KNOWS]->(p) } AS same",
    ] {
        let work = [200, 2000].map(|n| {
            let mut g = town(n);
            let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
            g.add_edge("p7", "p90", 1).unwrap();
            g.set_edge_attr("p7", "p90", "type", "LIKES").unwrap();
            g.set_node_attr("p50", "age", 3).unwrap();
            let next = sq.at(&g.commit("")).unwrap();
            assert_fresh(&next);
            let stats = next.stats();
            assert_eq!(next.mode(), UpdateMode::Incremental, "{text}: {stats:?}");
            [sq.stats().work, stats.work]
        });
        let [few, many] = work;
        assert!(many[0] < 11 * few[0], "{text}: {work:?}");
        assert!(
            many[1] < 2 * few[1] + 20 && many[1] < 600,
            "{text}: {work:?}"
        );
    }
}

/// An aggregate counts the values that fail, since the query needs them only if it is evaluated. That a subquery has no
/// work left is no such failure: the values that the group loses are those that it has.
#[test]
fn an_update_gives_up_within_the_subqueries_of_an_aggregate() {
    let ids: Vec<String> = (0..1000).map(|i| format!("p{i}")).collect();
    for text in [
        "MATCH (h {hub: true}), (p) RETURN h.x, count(COUNT { (p)-->() }) AS n",
        "MATCH (h {hub: true}), (p) RETURN h.x, sum(COUNT { (p)-->() }) AS n",
        "MATCH (h {hub: true}), (p) WITH h.x AS x, p WHERE COUNT { (p)-->() } > 2 RETURN x, p",
    ] {
        let mut g = Graph::directed();
        let hub = [("hub", Value::from(true)), ("x", Value::from(1))];
        g.add_node_with_attrs("hub", hub).unwrap();
        g.add_nodes(&ids).unwrap();
        // The budget is the work on this graph, in which there is little to count.
        let mut sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
        for k in 0..200 {
            for i in 25 * k..25 * (k + 1) {
                let to = (i + 1 + k / 40) % ids.len();
                g.add_edge(&ids[i % ids.len()], &ids[to], 1).unwrap();
            }
            sq = sq.at(&g.commit("")).unwrap();
            assert_eq!(sq.mode(), UpdateMode::Incremental, "{:?}", sq.stats());
        }
        g.set_node_attr("hub", "x", 2).unwrap();
        let moved = sq.at(&g.commit("")).unwrap();
        assert_fresh(&moved);
        let why = moved.stats().reason.clone().unwrap_or_default();
        assert!(why.contains("exceeded its budget"), "{text}: {why}");
    }
}

/// Subqueries raise the errors that they have raised before, whatever stands beside them in the condition.
#[test]
fn errors_in_subqueries_stay_where_they_are() {
    let mut g = Graph::directed();
    for (id, x) in [("a", 1), ("b", 0), ("c", 2)] {
        g.add_node_with_attrs(id, [("x", Value::from(x))]).unwrap();
    }
    g.add_edges([("a", "b", 1), ("a", "c", 1), ("b", "a", 1)])
        .unwrap();
    let s = g.commit("");
    for (condition, error) in [
        // The error of `b` comes although `a` fails the check behind it.
        ("EXISTS { (n)-->(q) WHERE 1 / q.x > 9 } AND n.x = 7", "zero"),
        ("COUNT { (n)-->(q {x: 1 / n.x}) } > 5 AND n.x = 7", "zero"),
        (
            "EXISTS { MATCH (n)-->(q) RETURN 1 / q.x AS y } AND n.x = 7",
            "zero",
        ),
        (
            "COUNT { MATCH (n)-->(q) RETURN 1 / q.x AS y } = 7 AND n.x = 7",
            "zero",
        ),
        (
            "EXISTS { (n)-[five]->() } AND n.x = 7",
            "not a relationship",
        ),
        ("(five)-->(n) AND n.x = 7", "not a node"),
        ("(n)-->(five) AND n.x = 7", ""),
        ("size([(n)-->(q) | 1 / q.x]) = 7 AND n.x = 7", "zero"),
        ("none(n IN [1, 2] WHERE n.x = 1) AND n.x = 7", "property"),
        // Nothing here can fail, so the check that is behind comes first.
        ("EXISTS { (n)-->(q) WHERE q.x > n.x } AND n.x = 7", ""),
        ("NOT (n)-->() AND n.x = 7", ""),
    ] {
        let text = format!("WITH 5 AS five MATCH (n) WHERE {condition} RETURN n");
        let fresh = query(&s, &text, &no_params()).map(|r| r.rows);
        let built = StandingQuery::build(&s, &text, &no_params()).map(|q| q.result().rows);
        for found in [fresh, built] {
            match found {
                Ok(rows) => assert!(error.is_empty() && rows.is_empty(), "{condition}: {rows:?}"),
                Err(e) => {
                    let ok = !error.is_empty() && e.to_string().contains(error);
                    assert!(ok, "{condition}: {e}");
                }
            }
        }
    }
}

/// Both matchers say of the same checks that they cannot fail, so with a null behind them neither looks at
/// what the other variables hold.
#[test]
fn a_null_ends_the_search_behind_the_same_checks_in_both_matchers() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let s = g.commit("");
    for (props, sure) in [
        ("{x: 1}", true),
        ("{x: [1, 'a']}", true),
        ("{x: {k: [z.y, null]}}", true),
        ("{x: z.y}", true),
        ("{x: [1 / 0]}", false),
        ("{x: r.y}", false),
    ] {
        let text = format!(
            "MATCH (z {{y: null}}) RETURN z UNION ALL MATCH (z) UNWIND [1] AS r \
             OPTIONAL MATCH (m:Nope) MATCH (a)-[r {props}]->(m) RETURN z"
        );
        let fresh = query(&s, &text, &no_params());
        let built = StandingQuery::build(&s, &text, &no_params());
        assert_eq!(fresh.is_ok(), sure, "{props}: {fresh:?}");
        assert_eq!(built.is_ok(), sure, "{props}: {built:?}");
        if let (Ok(fresh), Ok(built)) = (fresh, built) {
            assert!(fresh.rows.is_empty() && built.is_maintained());
            assert!(built.result().rows.is_empty(), "{props}");
        }
    }
}

/// `max_rows` counts the rows within a subquery as `query` does.
#[test]
fn a_row_limit_counts_in_subqueries() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("a", "c", 1)]).unwrap();
    let base = g.commit("");
    g.add_edge("a", "d", 1).unwrap();
    let more = g.commit("");
    let limit = QueryOptions { max_rows: Some(2) };
    for text in [
        "MATCH (x {k: 1}) RETURN COUNT { MATCH (x)-->(y) } AS n",
        "MATCH (x) WHERE id(x) = 'a' RETURN COUNT { MATCH (x)-->(y) } AS n",
        "MATCH (x) WHERE id(x) = 'a' RETURN COUNT { MATCH (x)-->(y) MATCH (x)-->(z) } AS n",
        "MATCH (x) WHERE id(x) = 'a' AND EXISTS { MATCH (x)-->(y) } RETURN x",
    ] {
        let options = StandingOptions::new().with_max_rows(limit.max_rows);
        let built = StandingQuery::build_with(&base, text, &no_params(), options);
        let fresh = |s| query_with(s, text, &no_params(), &limit).map_err(|e| e.to_string());
        let result =
            |sq: Result<StandingQuery, Error>| sq.map(|sq| sq.result()).map_err(|e| e.to_string());
        assert_eq!(result(built.clone()), fresh(&base), "{text}");
        if let Ok(sq) = built {
            assert_eq!(result(sq.at(&more)), fresh(&more), "{text}");
        }
    }
}

/// A new relationship is not worth a look at all the others of its node if the node lacks the label that the
/// pattern asks for there.
#[test]
fn a_new_relationship_at_a_hub_without_the_label_costs_little() {
    let sells = |g: &mut Graph, a: &str, b: &str| {
        g.add_edge(a, b, 1).unwrap();
        g.set_edge_attr(a, b, "type", "SELLS").unwrap();
    };
    let town = |n: usize| {
        let mut g = people(n);
        g.add_node_with_attrs("Uji", [("label", Value::from("Village"))])
            .unwrap();
        g.add_nodes(["tea", "gifts"]).unwrap();
        g.add_edge("p1", "Uji", 1).unwrap();
        g.set_edge_attr("p1", "Uji", "type", "LIVES_IN").unwrap();
        g
    };
    for (text, forwards) in [
        (
            "MATCH (p:Person)-[:LIVES_IN]->(v:Village)-[:SELLS]->(x) RETURN p, x",
            true,
        ),
        (
            "MATCH (v:Village)<-[:LIVES_IN]-(p:Person) MATCH (x)-[:SELLS]->(v) RETURN p, x",
            false,
        ),
    ] {
        let sell = |place, x| {
            let (a, b) = if forwards { (place, x) } else { (x, place) };
            move |g: &mut Graph| sells(g, a, b)
        };
        let work = [100, 1000].map(|n| updated(town(n), text, sell("Kyoto", "gifts")).stats().work);
        assert!(work[0] == work[1] && work[0] < 10, "{text}: {work:?}");
        let found = updated(town(100), text, sell("Uji", "tea"));
        assert_eq!(rows(&found), strs(&[&["p1", "tea"]]));
    }
}

/// What connects a seed to the patterns before it can come after it, in the rest of its pattern.
#[test]
fn a_seed_finds_the_patterns_before_it_through_the_rest_of_its_own() {
    // A ring with chords, in which every node has two relationships of each type at most.
    let graph = |n: usize| {
        let mut g = Graph::directed();
        for i in 0..n {
            let label = Value::from(["A", "B"][i % 2]);
            g.add_node_with_attrs(&format!("v{i}"), [("label", label)])
                .unwrap();
        }
        for i in 0..n {
            for (step, name) in [(1, "R"), (5, "S"), (7, "T")] {
                let (a, b) = (format!("v{i}"), format!("v{}", (i + step) % n));
                g.add_edge(&a, &b, 1).unwrap();
                g.set_edge_attr(&a, &b, "type", name).unwrap();
            }
        }
        g
    };
    fn node(g: &mut Graph) {
        g.add_node_with_attrs("z", [("label", Value::from("A"))])
            .unwrap();
    }
    fn label(g: &mut Graph) {
        g.set_node_attr("v41", "label", "A").unwrap();
    }
    fn edge(g: &mut Graph) {
        for name in ["R", "T"] {
            let end = if name == "R" { "v60" } else { "v70" };
            g.add_edge("v40", end, 1).unwrap();
            g.set_edge_attr("v40", end, "type", name).unwrap();
        }
    }
    for text in [
        "MATCH (a:A) MATCH (c)-[:T]->(a) RETURN a, c",
        "MATCH (a:A)-[:R]->(b) MATCH (c:A)-[:R]->(b) RETURN a, c",
        "MATCH (a)-->(b), (c)-->(b) RETURN a, c",
        "MATCH (a)-->(b) MATCH (c)-->(b) RETURN a, c",
        "MATCH (a)-->(b) OPTIONAL MATCH (c)-->(b) RETURN a, c",
        "MATCH (a)-->(b) WITH a, b MATCH (c)-->(b) RETURN a, c",
        "MATCH (a)-->(b) WITH b, count(*) AS n MATCH (c)-->(b) RETURN n, c",
        "MATCH (a:A)-->(b) MATCH (c:A)-->(b) RETURN a, c",
        "MATCH (a)-[:R]->(b) MATCH (c)-[*1..2]->(b) RETURN a, c",
        "MATCH (a)-[:R]->(b) MATCH (c:A)-[:T]->(d)-[:S]->(b) RETURN a, c",
    ] {
        for edit in [node, label, edge] {
            let work = [150, 600].map(|n| updated(graph(n), text, edit).stats().work);
            assert!(work[0] == work[1] && work[0] < 1500, "{text}: {work:?}");
        }
    }
    // The rest of a pattern can lead to several patterns before it.
    let text = "MATCH (a) MATCH (b:B) MATCH (c)-[:T]->(a)-[:S]->(b) RETURN a, b, c";
    let work = [150, 600].map(|n| updated(graph(n), text, edge).stats().work);
    assert!(work[0] == work[1] && work[0] < 100, "{text}: {work:?}");
    // An `OPTIONAL MATCH` between two nodes that the seed leads to need not have matched.
    let text = "MATCH (a)-[:R]->(b) OPTIONAL MATCH (a)-[:T {no: 1}]->(b) OPTIONAL MATCH (a)<-[r:S]-() \
                RETURN a, b, r";
    let moved = updated(graph(150), text, |g| {
        g.remove_edge("v9", "v14").unwrap();
    });
    assert_eq!(moved.stats().removed_rows, 1);
    // An error on the way to the common node is raised whether or not that leads anywhere.
    let mut g = graph(150);
    let base = g.commit("");
    node(&mut g);
    let next = g.commit("");
    for text in [
        "MATCH (a:B) MATCH (c:A {x: 1 / size(labels(a))})-[:T]->(a) RETURN c",
        "MATCH (a:B) MATCH (c)-[:T]->(a) WHERE 1 / size(c.label) > 0 RETURN c",
    ] {
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        assert_fresh(&sq.at(&next).unwrap());
    }
    let sq = standing(
        &base,
        "MATCH (a:B) MATCH (c)-[:T]->(a) WHERE 1 / c.x > 0 OR c.x IS NULL RETURN c",
        UpdatePolicy::Dynamic,
    );
    g.set_node_attr("z", "x", 0).unwrap();
    let bad = g.commit("");
    assert_eq!(
        sq.at(&bad).unwrap_err(),
        query(&bad, sq.text(), sq.params()).unwrap_err()
    );
}

/// Between two nodes that are known, the one with fewer relationships says whether there is one.
#[test]
fn a_hub_whose_other_end_is_known_is_not_gone_through() {
    let graph = |n: usize| {
        let mut g = Graph::directed();
        let typed = |g: &mut Graph, a: &str, b: &str, name: &str| {
            g.add_edge(a, b, 1).unwrap();
            g.set_edge_attr(a, b, "type", name).unwrap();
        };
        g.add_node_with_attrs("h", [("label", Value::from("Hub"))])
            .unwrap();
        g.add_node_with_attrs("x", [("label", Value::from("X"))])
            .unwrap();
        for i in 0..n {
            g.add_node(&format!("n{i}")).unwrap();
        }
        for i in 0..n {
            typed(&mut g, "h", &format!("n{i}"), "H");
            typed(&mut g, &format!("n{i}"), &format!("n{}", (i + 1) % n), "R");
        }
        typed(&mut g, "x", "h", "S");
        typed(&mut g, "x", "n3", "T");
        g
    };
    for (text, seed) in [
        (
            "MATCH (h:Hub)-[:H]->(n)-[:R]->(m)<-[:H]-(h) RETURN n, m",
            true,
        ),
        (
            "MATCH (x:X)-[:S]->(h) MATCH (x)-[:T]->(n) MATCH (h)-[:H]->(n) RETURN h, n",
            false,
        ),
    ] {
        let work = [100, 800].map(|n| {
            let moved = updated(graph(n), text, |g| {
                if seed {
                    g.remove_edge("h", "n7").unwrap();
                } else {
                    g.add_edge("x", "n5", 1).unwrap();
                    g.set_edge_attr("x", "n5", "type", "T").unwrap();
                }
            });
            assert!(moved.stats().delta_rows > 0);
            moved.stats().work
        });
        assert!(work[0] == work[1] && work[0] < 60, "{text}: {work:?}");
    }
    // An error at any relationship of the hub is still one.
    let mut g = graph(150);
    let base = g.commit("");
    g.add_node_with_attrs("y", [("label", Value::from("Y"))])
        .unwrap();
    let next = g.commit("");
    let text = "MATCH (y:Y), (h:Hub) MATCH (h)-[:H {x: 1 / 0}]->(y) RETURN h";
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert_eq!(
        sq.at(&next).unwrap_err(),
        query(&next, text, &no_params()).unwrap_err()
    );
}

/// The counters of an update that gives a node its first neighbor, counted by hand. The new edge is
/// a seed on the new version (1), whose run tries the node `a` in both clauses, the edge and the
/// node `b` (4). After the prefix with `a` alone nothing matches that did not change (`a` twice and
/// the edge, 3), so it had a row of nulls on the previous version (`a`, 1).
#[test]
fn an_optional_match_trades_places_with_its_row_of_nulls() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y"]).unwrap();
    let text = "MATCH (a) OPTIONAL MATCH (a)-->(b) RETURN a, b";
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    let null = |id: &str| vec![Value::from(id), Value::Null];
    assert_eq!(rows(&sq), [null("x"), null("y")]);
    g.add_edge("x", "y", 1).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(rows(&next), [strs(&[&["x", "y"]]).remove(0), null("y")]);
    let st = next.stats();
    assert_eq!((st.seeds, st.delta_rows, st.work), (1, 2, 1 + 4 + 3 + 1));
    assert_eq!((st.added_rows, st.removed_rows), (1, 1));
    // A second neighbor changes nothing for the row of nulls; without both it comes back.
    g.add_edge("x", "x", 1).unwrap();
    let two = next.at(&g.commit("")).unwrap();
    assert_eq!((two.row_count(), two.stats().delta_rows), (3, 1));
    g.remove_edges([("x", "x"), ("x", "y")]).unwrap();
    let none = two.at(&g.commit("")).unwrap();
    assert_eq!(rows(&none), rows(&sq));
    assert_eq!(none.stats().delta_rows, 3);
}

/// Cutting a chain in its middle: the lost trails are those through the edge, from each of the
/// starts before it to each of the ends behind it.
#[test]
fn trails_are_lost_and_gained_through_any_of_their_edges() {
    let mut g = Graph::directed();
    g.add_nodes(["u", "v", "w", "x", "y"]).unwrap();
    g.add_edges([("u", "v", 1), ("v", "w", 1), ("w", "x", 1), ("x", "y", 1)])
        .unwrap();
    let base = g.commit("");
    g.remove_edge("v", "w").unwrap();
    let cut = g.commit("");
    for (hops, lost) in [
        ("*", 6),
        ("*1..2", 3),
        ("*2..3", 4),
        ("*4", 1),
        ("*0..1", 1),
    ] {
        let text = format!("MATCH (a)-[{hops}]->(b) RETURN a, b");
        let sq = standing(&base, &text, UpdatePolicy::Dynamic);
        let moved = sq.at(&cut).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_fresh(&moved);
        let st = moved.stats();
        assert_eq!((st.delta_rows, st.removed_rows), (lost, lost), "{hops}");
    }
    // A node in the middle of a trail matters only if the query can read it.
    let mut w = base.branch();
    w.set_node_attr("w", "k", 1).unwrap();
    let changed = w.commit("");
    for (text, delta) in [
        // The trail to it is lost, and the one from it lost and gained.
        ("MATCH (a)-[*2]->(b) WHERE b.k IS NULL RETURN a, b", 1 + 2),
        (
            "MATCH (a)-[p*2]->(b) WHERE b.k IS NULL RETURN a, b",
            1 + 2 + 2,
        ),
        (
            "MATCH (a)-[p*2]->(b) RETURN [r IN p | endNode(r).k] AS ks",
            2 * 3,
        ),
    ] {
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        let moved = sq.at(&changed).unwrap();
        assert_fresh(&moved);
        assert_eq!(moved.stats().delta_rows, delta, "{text}");
    }
}

/// The `WHERE` of a paged `WITH` is evaluated for the rows of the page only.
#[test]
fn errors_behind_the_page_of_a_with_are_not_raised() {
    let text = "MATCH (n) WITH n ORDER BY n.k DESC LIMIT 1 WHERE 10 / n.k > 1 RETURN n";
    let mut g = Graph::directed();
    for (id, k) in [("a", 5), ("b", 0)] {
        g.add_node_with_attrs(id, [("k", Value::Int(k))]).unwrap();
    }
    let base = g.commit("");
    let sq = standing(&base, text, UpdatePolicy::Dynamic);
    assert!(sq.is_maintained());
    assert_eq!(rows(&sq), strs(&[&["a"]]));
    g.set_node_attr("a", "k", 20).unwrap();
    let next = sq.at(&g.commit("")).unwrap();
    assert_eq!(
        (next.mode(), next.row_count()),
        (UpdateMode::Incremental, 0)
    );
    // Now `b` is the first row.
    g.set_node_attr("a", "k", -1).unwrap();
    let target = g.commit("");
    let fresh = query(&target, text, &no_params()).unwrap_err();
    assert_eq!(next.at(&target).unwrap_err().to_string(), fresh.to_string());
    assert!(fresh.to_string().contains("division by zero"), "{fresh}");
}

/// A row can move because the row that it goes on from moves, without a change of its own.
#[test]
fn regression_a_row_moves_with_the_row_it_goes_on_from() {
    let mut g = Graph::directed();
    for (id, k, label) in [("a", 1, "A"), ("b", 2, "B")] {
        let attrs = [("k", Value::Int(k)), ("label", Value::from(label))];
        g.add_node_with_attrs(id, attrs).unwrap();
    }
    let base = g.commit("");
    g.set_node_attr("a", "k", 3).unwrap();
    let next = g.commit("");
    let ordered = "MATCH (n) WITH n ORDER BY n.k RETURN labels(n)[0] AS l";
    for text in [
        ordered.to_string(),
        format!("{ordered} UNION MATCH (n:C) RETURN n.k AS l"),
        "MATCH (n) WITH n ORDER BY n.k WITH labels(n)[0] AS l RETURN collect(l) AS all".into(),
        "MATCH (n) WITH n ORDER BY n.k WITH DISTINCT labels(n)[0] AS l MATCH (m) RETURN l, m"
            .into(),
    ] {
        let sq = standing(&base, &text, UpdatePolicy::Dynamic);
        let moved = sq.at(&next).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_ne!(rows(&moved), rows(&sq), "{text}");
        assert_fresh(&moved);
    }
}

/// The standing matcher recurses per step: the longest query that it maintains runs on 1 MiB.
#[test]
fn the_longest_maintained_queries_fit_a_small_stack() {
    let run = || {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
        let base = g.commit("");
        g.add_edge("c", "a", 1).unwrap();
        let next = g.commit("");
        let group = |i: usize| {
            format!("OPTIONAL MATCH (x {{k: x.k}})-[*1..2]->(y{i}:A) WITH * UNWIND [1] AS u{i} ",)
        };
        let nested: String = (0..31).map(group).collect();
        let stages: String = (0..126)
            .map(|i| format!("WITH DISTINCT x, {i} AS i "))
            .collect();
        for text in [
            format!("MATCH (x) {nested}RETURN x, u0, y30"),
            format!("MATCH (x)-->(y) {stages}RETURN x, i"),
        ] {
            let sq = standing(&base, &text, UpdatePolicy::Dynamic);
            assert!(sq.is_maintained());
            assert_fresh(&sq);
            let moved = sq.at(&next).unwrap();
            assert_fresh(&moved);
        }
    };
    small_stack(1).spawn(run).unwrap().join().unwrap();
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

/// Columns with the names of variables that other items return: the rows follow every version.
#[test]
fn columns_hide_variables_after_distinct_and_aggregation_on_every_version() {
    let mut g = Graph::directed();
    for (id, a, b) in [("x", 1, 2), ("y", 2, 1), ("z", 3, 0)] {
        let attrs = [("a", Value::from(a)), ("b", Value::from(b))];
        g.add_node_with_attrs(id, attrs).unwrap();
    }
    let mut pairs = vec![(1, 2), (2, 1), (3, 0)];
    let mut versions = vec![(g.commit(""), pairs.clone())];
    for (at, id, a, b) in [(0, "x", 4, 1), (2, "z", 1, 5), (1, "y", 0, 3)] {
        g.set_node_attr(id, "a", a).unwrap();
        g.set_node_attr(id, "b", b).unwrap();
        pairs[at] = (a, b);
        versions.push((g.commit(""), pairs.clone()));
    }
    let row = |(a, b): &(i64, i64)| vec![Value::Int(*a), Value::Int(*b)];
    type Expected = fn(&mut Vec<(i64, i64)>);
    let cases: [(&str, Expected); 4] = [
        ("RETURN DISTINCT a AS b, b AS c ORDER BY b", |p| p.sort()),
        (
            "RETURN DISTINCT a AS b, b AS c ORDER BY b DESC LIMIT 1",
            |p| {
                p.sort();
                p.drain(..p.len() - 1);
            },
        ),
        ("RETURN a AS b, sum(b) AS a ORDER BY a", |p| {
            p.sort_by_key(|(_, b)| *b)
        }),
        (
            "WITH a AS b, b AS c, count(*) AS n WHERE b = 1 RETURN b, c",
            |p| p.retain(|(a, _)| *a == 1),
        ),
    ];
    for (text, expected) in cases {
        let text = format!("MATCH (n) WITH n.a AS a, n.b AS b {text}");
        for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
            let mut sq = standing(&versions[0].0, &text, policy);
            assert!(sq.is_maintained(), "{text}");
            for (version, pairs) in &versions {
                sq = sq.at(version).unwrap();
                let mut pairs = pairs.clone();
                expected(&mut pairs);
                let expected: Vec<_> = pairs.iter().map(row).collect();
                assert_eq!(rows(&sq), expected, "{text}");
                assert_fresh(&sq);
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

/// In quotes, a name can have any characters, so there is none that the engine could take for
/// something of its own: whatever a variable or a column is called, it means the same.
#[test]
fn a_name_in_quotes_can_be_anything() {
    let mut g = Graph::directed();
    for (id, v) in [("a", 1), ("b", 1), ("c", 2), ("e", 5)] {
        g.add_node_with_attrs(id, [("v", Value::from(v))]).unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        .unwrap();
    let base = g.commit("");
    g.add_node_with_attrs("d", [("v", Value::from(2))]).unwrap();
    g.add_edge("d", "a", 1).unwrap();
    g.remove_node("e").unwrap();
    let next = g.commit("");
    for text in [
        "MATCH (n) RETURN n.v AS ?, count(*) AS c ORDER BY ? LIMIT 1",
        "MATCH (n) RETURN n.v AS ?, count(*) AS c ORDER BY ? DESC LIMIT 1",
        "MATCH (n) WITH n RETURN n.v AS ?, count(*) AS c, sum(n.v) AS s ORDER BY -count(*), ? LIMIT 2",
        "MATCH (n) RETURN count(n) + sum(n.v) AS c, n.v AS ? ORDER BY sum(n.v) - ? DESC, c SKIP 1",
        "MATCH (n) WITH n.v AS ? RETURN ?, count(*) AS c, sum(?) AS s ORDER BY s DESC, ?",
        "MATCH (?)-[r]->(m) RETURN ?.v AS v, count(*) + sum(?.v) AS c, count(m) AS k ORDER BY c, v",
        "MATCH (n)-[?]->() RETURN n, count(*) AS c, count(?) AS k, collect(?) AS all ORDER BY k, n",
        "MATCH (n) UNWIND [n.v, 3, null] AS ? RETURN count(*) AS c, count(?) AS k, max(?) AS m",
        "MATCH (n) WITH n.v AS v, count(*) AS ? ORDER BY ? DESC, v LIMIT 2 RETURN v, ? AS k",
        "MATCH (n) WITH n.v AS v, count(*) AS ? WHERE ? > 1 RETURN v, count(*) AS c, sum(?) AS s",
        "MATCH (n) RETURN n.v AS v, count(*) AS c, [? IN [1, 2] | ? + 1] AS l ORDER BY count(*), v",
        "MATCH (n) RETURN DISTINCT n.v AS ? ORDER BY ? DESC",
        "MATCH (n) RETURN n.v AS ? UNION MATCH ()-->(m) RETURN m.v AS ?",
    ] {
        let ask = |name: &str, policy| {
            let sq = standing(&base, &text.replace('?', name), policy);
            assert!(sq.is_maintained(), "{name:?}: {text}");
            assert_fresh(&sq);
            let moved = sq.at(&next).unwrap();
            assert_fresh(&moved);
            let changes = sq.changes(&moved).unwrap();
            (
                rows(&sq),
                moved.mode(),
                rows(&moved),
                changes.added,
                changes.removed,
            )
        };
        for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
            let plain = ask("plain", policy);
            assert!(!plain.0.is_empty(), "{text}");
            for name in [
                "`\0`",
                "`\x000`",
                "`\x001`",
                "`\x002`",
                "`#0`",
                "`count(*)`",
                "`sum(n.v)`",
                "``",
            ] {
                assert_eq!(ask(name, policy), plain, "{name:?}: {text}");
            }
        }
    }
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
        assert_eq!(why.contains("more than 128 steps"), !maintained, "{why}");
    }
    // Many patterns and clauses count together.
    let text = format!("MATCH (a){} RETURN a", " MATCH (a), (a)".repeat(64));
    assert!(!standing(&base, &text, UpdatePolicy::Dynamic).is_maintained());
    // The same limit holds for each subquery, on its own.
    for (n, maintained) in [(127, true), (128, false), (600, false)] {
        let one = format!("EXISTS {{ (a){} }}", "-->()".repeat(n));
        let text = format!("MATCH (a) WHERE {one} OR {one} RETURN a");
        let sq = standing(&base, &text, UpdatePolicy::Dynamic);
        assert_eq!(sq.is_maintained(), maintained, "{n}");
        let mut w = base.branch();
        w.remove_edge(&ids[0], &ids[1]).unwrap();
        let next = sq.at(&w.commit("")).unwrap();
        assert_fresh(&next);
        let why = next.stats().reason.clone().unwrap_or_default();
        assert_eq!(why.contains("more than 128 steps"), !maintained, "{why}");
    }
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

/// Moves `text` from `base` to the version that `edit` makes of it: the update, under both policies,
/// and the history raise the error of a fresh query, the division by zero.
fn assert_moves_to_the_error(base: &Snapshot, text: &str, edit: impl FnOnce(&mut Graph)) {
    let sq = StandingQuery::build(base, text, &no_params()).unwrap();
    assert!(sq.is_maintained(), "{text}");
    let mut w = base.branch();
    edit(&mut w);
    let target = w.commit("");
    let fresh = query(&target, text, &no_params()).unwrap_err().to_string();
    assert!(fresh.contains("division by zero"), "{text}: {fresh}");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let moved = sq.with_policy(policy).at(&target);
        let got = moved.map(|sq| rows(&sq)).map_err(|e| e.to_string());
        assert_eq!(got, Err(fresh.clone()), "{text}, {policy:?}");
    }
    let history = query_history(&target, text, &no_params(), None);
    let got = history.map(|h| h.spans.len()).map_err(|e| e.to_string());
    let named = format!("version {}: {fresh}", target.version_id());
    assert_eq!(got, Err(named), "{text}");
}

#[test]
fn a_pattern_that_returns_to_a_node_raises_errors_on_the_way_to_others() {
    // The query checks a relationship and the node after it before it compares this node with the
    // one that is bound.
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("d", Value::Int(0))]).unwrap();
    g.add_node("b").unwrap();
    let base = g.commit("");
    for text in [
        "MATCH (a)-[{x: 1 / a.d}]->(a) RETURN a",
        "MATCH (a)-->(a {x: 1 / 0}) RETURN a",
        "MATCH (a)-[*]->(a {x: 1 / 0}) RETURN a",
        "MATCH (a) WITH DISTINCT a MATCH (a)-->(a {x: 1 / 0}) RETURN a",
    ] {
        assert_moves_to_the_error(&base, text, |g| {
            g.add_edge("a", "b", 1).unwrap();
        });
    }
    // Between the same nodes, a label can be what lets the query come to the expression.
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("");
    for text in [
        "MATCH (a)-->(a:L {x: 1 / 0}) RETURN a",
        "MATCH (a)-[*]->(a:L {x: 1 / 0}) RETURN a",
    ] {
        assert_moves_to_the_error(&base, text, |g| g.set_node_attr("b", "label", "L").unwrap());
    }
    // With the error already there, a fresh standing query raises it as well.
    for text in [
        "MATCH (a)-->(a {x: 1 / 0}) RETURN a",
        "MATCH (a)-[{x: 1 / 0}]->(a) RETURN a",
    ] {
        let got = StandingQuery::build(&base, text, &no_params()).unwrap_err();
        assert!(got.to_string().contains("division by zero"), "{got}");
    }
    // What cannot fail is followed as before, and what can but does not gives the same rows.
    for text in [
        "MATCH (a)-[{x: 1}]->(a) RETURN a",
        "MATCH (a)-[{x: 1 / a.k}]->(a {y: a.k * 2}) RETURN a",
    ] {
        let mut w = Graph::directed();
        for id in ["a", "b", "c"] {
            w.add_node_with_attrs(id, [("k", Value::Int(1)), ("y", Value::Int(2))])
                .unwrap();
        }
        let sq = standing(&w.commit(""), text, UpdatePolicy::Dynamic);
        for (tail, head) in [("a", "a"), ("a", "b"), ("b", "b")] {
            w.add_edge_with_attrs(tail, head, 1, [("x", Value::Int(1))])
                .unwrap();
        }
        w.set_node_attr("c", "y", 3).unwrap();
        let next = sq.at(&w.commit("")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(rows(&next), strs(&[&["a"], &["b"]]));
        assert_fresh(&next);
    }
}

#[test]
fn a_trail_that_gets_enough_edges_raises_the_errors_of_the_old_ones() {
    // A query does not look for trails longer than the number of edges, so the first edge is
    // checked only when there is a second one, wherever that is.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.set_node_attr("a", "d", 0).unwrap();
    g.add_edge_with_attrs("a", "b", 1, [("type", Value::from("T"))])
        .unwrap();
    let base = g.commit("");
    for text in [
        "MATCH ()-[:T*2 {x: 1 / 0}]->() RETURN count(*)",
        "MATCH (a)-[:T*2 {x: 1 / a.d}]->() RETURN count(*)",
    ] {
        assert_moves_to_the_error(&base, text, |g| {
            g.add_edge("c", "d", 1).unwrap();
        });
    }
    // Only an expression that can fail needs a full evaluation, and only at this number.
    let edges = [("c", "d"), ("d", "c")];
    for (text, modes) in [
        (
            "MATCH (a)-[*2 {x: 1}]->(b) RETURN a, b",
            [UpdateMode::Incremental; 2],
        ),
        (
            "MATCH (a)-[*2 {x: 2 / 2}]->(b) RETURN a, b",
            [UpdateMode::Rebuild, UpdateMode::Incremental],
        ),
    ] {
        let mut w = base.branch();
        let mut sq = standing(&base, text, UpdatePolicy::Dynamic);
        for ((tail, head), mode) in edges.into_iter().zip(modes) {
            w.add_edge_with_attrs(tail, head, 1, [("x", Value::Int(1))])
                .unwrap();
            sq = sq.at(&w.commit("")).unwrap();
            assert_eq!(sq.mode(), mode, "{text}");
            let why = sq.stats().reason.clone().unwrap_or_default();
            assert_eq!(
                why.contains("2 edges"),
                mode == UpdateMode::Rebuild,
                "{why}"
            );
            assert_fresh(&sq);
        }
        assert_eq!(rows(&sq), strs(&[&["c", "c"], &["d", "d"]]));
    }
}

/// The work of an evaluation by the matcher of queries, counted by hand: the candidate nodes and
/// edges, as for the matcher of standing queries.
#[test]
fn full_evaluations_count_their_work() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    g.add_edge("a", "a", 1).unwrap();
    let first = g.commit("");
    g.set_node_attr("a", "k", 1).unwrap();
    let second = g.commit("");
    for (text, work) in [
        // The node; then for the predicate the node, the edge and the node behind it.
        (
            "MATCH (n) WHERE EXISTS { MATCH (n)-->() WITH n LIMIT 1 RETURN n } RETURN n, n.k",
            1 + 3,
        ),
        (
            "MATCH (n) WHERE EXISTS { MATCH (n)-[*]->() WITH n LIMIT 1 RETURN n } RETURN n, n.k",
            1 + 3,
        ),
        (
            "MATCH (n) WHERE EXISTS { MATCH (m) WITH m LIMIT 1 RETURN m } RETURN n, n.k",
            1 + 1,
        ),
    ] {
        let sq = standing(&first, text, UpdatePolicy::Dynamic);
        assert_eq!(rows(&sq), [[Value::from("a"), Value::Null]]);
        let next = sq.at(&second).unwrap();
        assert_eq!(next.mode(), UpdateMode::Rebuild);
        assert_eq!((sq.stats().work, next.stats().work), (work, work), "{text}");
        let history = query_history(&second, text, &no_params(), None).unwrap();
        assert_eq!(history.stats.work, 2 * work, "{text}");
    }
    // An error behind the page: the standing matcher tries both nodes, and then the query one.
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("k", Value::Int(1))]).unwrap();
    g.add_node_with_attrs("b", [("k", Value::Int(0))]).unwrap();
    let text = "MATCH (n) WHERE 1 / n.k = 1 RETURN n LIMIT 1";
    let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    assert!(!sq.is_maintained());
    assert_eq!(sq.stats().work, 2 + 1);
    g.add_node("c").unwrap();
    assert_eq!(sq.at(&g.commit("")).unwrap().stats().work, 2 + 1);
}

#[test]
fn a_row_limit_follows_the_query_but_does_not_change_its_identity() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let first = g.commit("");
    g.add_node("b").unwrap();
    let second = g.commit("");
    let params = BTreeMap::new();
    let options = StandingOptions::new().with_max_rows(Some(1));
    let count = "MATCH (n) RETURN count(*)";
    let sq = StandingQuery::build_with(&first, count, &params, options).unwrap();
    let moved = sq.clone().with_policy(UpdatePolicy::Dynamic);
    let err = moved.at(&second).unwrap_err();
    assert!(matches!(err, Error::LimitExceeded(_)));
    let fresh = query_with(&second, count, &params, &QueryOptions { max_rows: Some(1) });
    assert_eq!(err.to_string(), fresh.unwrap_err().to_string());
    assert_eq!(moved.result(), query(&first, count, &params).unwrap());
    let unlimited = StandingQuery::build(&second, count, &params).unwrap();
    assert_eq!(
        moved.changes(&unlimited).unwrap().added,
        unlimited.result().rows
    );

    let page = "MATCH (n) RETURN n LIMIT 1";
    let sq = StandingQuery::build_with(&first, page, &params, options).unwrap();
    let next = sq.at(&second).unwrap();
    assert_eq!(next.result(), query(&second, page, &params).unwrap());
    assert!(!next.is_maintained());
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    assert!(next.stats().reason.as_ref().unwrap().contains("max_rows"));
}

/// The smallest row limit with which `text` is maintained on `s`.
fn rows_needed(s: &Snapshot, text: &str) -> u64 {
    let maintained = |limit: &u64| {
        let options = StandingOptions::new().with_max_rows(Some(*limit));
        StandingQuery::build_with(s, text, &no_params(), options).is_ok_and(|q| q.is_maintained())
    };
    (0..100).find(maintained).unwrap()
}

/// Every step counts, as a fresh query counts it: here the numbers are counted by hand.
#[test]
fn a_row_limit_counts_the_rows_of_every_step() {
    // a -> b -> c -> d, a -> c
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1), ("a", "c", 1)])
        .unwrap();
    let first = g.commit("");
    // d -> e
    g.add_node("e").unwrap();
    g.add_edge("d", "e", 1).unwrap();
    let second = g.commit("");
    for (text, before, after) in [
        ("MATCH (a)-->(b) RETURN a", 4, 5),
        ("MATCH (a)-->(b) RETURN count(*)", 4, 5),
        // The first clause gives more than the second one.
        ("MATCH (a) MATCH (a)-->(b {k: 1}) RETURN b", 4, 5),
        ("MATCH (a) MATCH (b) RETURN count(*)", 16, 25),
        // Rows of nulls count: b, two of a, c and one for d; then d has one of its own.
        ("MATCH (a) OPTIONAL MATCH (a)-->(b) RETURN b", 5, 6),
        // The trails count before the node at their end is tested: 4 of one hop, 3 of two (abc, acd,
        // bcd), 1 of three, and those that end in e.
        ("MATCH ({id: 'none'})-[*]->(b) RETURN b", 0, 0),
        ("MATCH (a)-[*]->(a) RETURN a", 8, 13),
        ("MATCH (a)-[r*]->(a) RETURN r", 8, 13),
        // (Also where nothing is at the end that the pattern asks for.)
        ("MATCH (a)-[*]->({k: 1}) RETURN a", 8, 13),
        ("MATCH (a)-[*2]->(b) RETURN a", 3, 4),
        ("MATCH (a) UNWIND [1, 2, 3] AS x RETURN count(*)", 12, 15),
        (
            "MATCH (a) WITH a ORDER BY id(a) LIMIT 1 MATCH (a)-->(b) RETURN b",
            4,
            5,
        ),
        ("MATCH (a) RETURN a UNION MATCH (a) RETURN a", 8, 10),
        (
            "MATCH (a) RETURN a LIMIT 3 UNION ALL MATCH (a) RETURN a LIMIT 3",
            6,
            6,
        ),
        ("MATCH (a) WHERE false RETURN count(*)", 1, 1),
        ("MATCH (a) WHERE false RETURN a", 0, 0),
        ("RETURN 1", 1, 1),
    ] {
        assert_eq!(rows_needed(&first, text), before, "{text}");
        assert_eq!(rows_needed(&second, text), after, "{text}");
        let options = StandingOptions::new().with_max_rows(Some(after));
        let sq = StandingQuery::build_with(&first, text, &no_params(), options).unwrap();
        let next = sq.at(&second).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental, "{text}");
        assert_fresh(&next);
    }
    // A fresh query counts them, too.
    let text = "MATCH (a)-[*]->({k: 1}) RETURN a";
    for (limit, fits) in [(7, false), (8, true)] {
        let max_rows = Some(limit);
        let fresh = query_with(&first, text, &no_params(), &QueryOptions { max_rows });
        assert_eq!(fresh.is_ok(), fits);
        let options = StandingOptions::new().with_max_rows(max_rows);
        let built = StandingQuery::build_with(&first, text, &no_params(), options);
        assert_eq!(built.is_ok(), fits);
    }
}

#[test]
fn a_query_beyond_its_row_limit_is_maintained_again_once_its_steps_fit() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let text = "MATCH (n) MATCH (m {k: 1}) RETURN m LIMIT 1";
    let options = StandingOptions::new()
        .with_policy(UpdatePolicy::Dynamic)
        .with_max_rows(Some(2));
    g.set_node_attr("a", "k", 1).unwrap();
    let within = StandingQuery::build_with(&g.commit(""), text, &no_params(), options).unwrap();
    assert!(within.is_maintained());
    // Three rows of the first clause, of which a fresh query needs one.
    g.add_node("c").unwrap();
    let over = within.at(&g.commit("")).unwrap();
    assert!(!over.is_maintained());
    let reason = over.stats().reason.clone().unwrap();
    assert!(reason.starts_with("a step of the query gives more than 2 rows (max_rows)"));
    assert_fresh(&over);
    // One node leaves and another one comes: still three, and then two.
    g.remove_node("c").unwrap();
    g.add_node("d").unwrap();
    let still = over.at(&g.commit("")).unwrap();
    assert!(!still.is_maintained());
    g.remove_node("d").unwrap();
    let back = still.at(&g.commit("")).unwrap();
    assert!(back.is_maintained());
    assert_eq!(back.mode(), UpdateMode::Rebuild);
    let reason = back.stats().reason.clone().unwrap();
    assert!(reason.starts_with("the previous version was evaluated from scratch"));
    // As many come as leave: the number of rows is within the limit.
    g.remove_node("b").unwrap();
    g.add_node("e").unwrap();
    let swapped = back.at(&g.commit("")).unwrap();
    assert_eq!(swapped.mode(), UpdateMode::Incremental);
    assert_fresh(&swapped);
}

/// An update that would find 40,000 rows stops once it has more than the limit.
#[test]
fn an_update_stops_at_the_row_limit() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y"]).unwrap();
    for i in 0..200 {
        g.add_node(&format!("a{i}")).unwrap();
        g.add_node(&format!("b{i}")).unwrap();
        g.add_edge(&format!("a{i}"), "x", 1).unwrap();
        g.add_edge("y", &format!("b{i}"), 1).unwrap();
    }
    let first = g.commit("");
    g.add_edge("x", "y", 1).unwrap();
    let second = g.commit("");
    let text = "MATCH (a)-->(b)-->(c)-->(d) RETURN d LIMIT 1";
    let work = |max_rows| {
        let options = StandingOptions::new().with_max_rows(max_rows);
        let sq = StandingQuery::build_with(&first, text, &no_params(), options).unwrap();
        let next = sq.at(&second).unwrap();
        assert_fresh(&next);
        next.stats().work
    };
    // (Without a limit the update gives up at its work budget, and a rebuild finds them all.)
    assert!(work(None) > 40_000);
    assert!(work(Some(1_000)) < 6_000, "{}", work(Some(1_000)));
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

/// A relationship of an undirected graph is one value, however a lookup gets to it. Here, the IDs are not in the
/// order in which the nodes came.
#[test]
fn the_relationships_of_an_undirected_graph_have_one_orientation() {
    let mut g = Graph::undirected();
    g.add_node("z").unwrap();
    for i in 0..70 {
        let n = format!("n{i:02}");
        g.add_node(&n).unwrap();
        g.add_edge("z", &n, 1).unwrap();
        g.set_edge_attr("z", &n, "type", "KNOWS").unwrap();
    }
    g.set_edge_attr("z", "n07", "type", "RARE").unwrap();
    let hub = g.commit("hub");
    g.set_edge_attr("z", "n09", "type", "RARE").unwrap();
    g.remove_edge("z", "n08").unwrap();
    let next = g.commit("next");
    for text in [
        "MATCH (a)-[r:RARE]-(b) RETURN a, r, b",
        "MATCH (a)-[r:RARE]-(b) RETURN id(startNode(r)), id(endNode(r))",
        "MATCH (a)-[:RARE]-(b)-[:RARE]-(c) RETURN a, b, c",
        "MATCH (a)-[r:RARE]-(b) MATCH (b)-[r]-(c) RETURN a, b, c",
        "MATCH (a)-[r]-(b) MATCH (c)-[r]-(d) RETURN a, b, c, d",
        "MATCH (a)-[r:RARE]-(b) WITH r MATCH (c)-[r]-(d) RETURN c, d",
    ] {
        let sq = standing(&hub, text, UpdatePolicy::Dynamic);
        assert_fresh(&sq);
        assert_fresh(&sq.at(&next).unwrap());
    }
}

/// An update goes on from a node with many relationships by those of the types that its pattern names.
#[test]
fn an_update_at_a_hub_takes_only_relationships_of_its_types() {
    let graph = |n: usize| {
        let mut g = Graph::directed();
        g.add_node("hub").unwrap();
        for i in 0..n {
            let id = format!("n{i}");
            let ty = if i < 2 { "OWNS" } else { "KNOWS" };
            g.add_node(&id).unwrap();
            g.add_edge_with_attrs("hub", &id, 1, [("type", ty.into())])
                .unwrap();
        }
        g.add_node("new").unwrap();
        g
    };
    let make = |g: &mut Graph| {
        g.add_edge_with_attrs("hub", "new", 1, [("type", "MADE".into())])
            .unwrap();
    };
    let label = |g: &mut Graph| g.set_node_attr("hub", "label", "Big").unwrap();
    let work = |text: &str, edit: &dyn Fn(&mut Graph)| {
        [500, 2000].map(|n| {
            let mut g = graph(n);
            let base = g.commit("");
            edit(&mut g);
            let next = g.commit("");
            for s in [&base, &next] {
                // This makes the index of types.
                query(s, "MATCH ()-[:OWNS]->() RETURN count(*)", &no_params()).unwrap();
            }
            let moved = standing(&base, text, UpdatePolicy::Dynamic)
                .at(&next)
                .unwrap();
            assert_eq!(moved.mode(), UpdateMode::Incremental, "{text}");
            assert_fresh(&moved);
            moved.stats().work
        })
    };
    for text in [
        "MATCH (b)<-[:OWNS]-(h)-[:MADE]->(c) RETURN b, c",
        "MATCH (b)<-[:OWNS*1..2]-(h)-[:MADE]->(c) RETURN b, c",
        "MATCH (b) WHERE EXISTS { (b)<-[:OWNS]-(h)-[:MADE]->(c) } RETURN b",
    ] {
        let [small, large] = work(text, &make);
        assert!(small == large && small < 100, "{text}: {small}, {large}");
    }
    let text = "MATCH (b)<-[:OWNS]-(h:Big) RETURN b";
    let [small, large] = work(text, &label);
    assert!(small == large && small < 100, "{text}: {small}, {large}");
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
    assert!(matches!(sq.changes(&other), Err(Error::IndexMismatch(_))));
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

#[test]
fn attributes_are_read_of_the_kind_of_element_that_a_name_stands_for() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    g.set_node_attr("a", "x", 1i64).unwrap();
    g.add_edge("a", "a", 1).unwrap();
    g.set_edge_attr("a", "a", "x", 2i64).unwrap();
    let base = g.commit("");
    let mut w = base.branch();
    w.set_node_attr("a", "x", 3i64).unwrap();
    let node = w.commit("");
    let mut w = base.branch();
    w.set_edge_attr("a", "a", "x", 3i64).unwrap();
    let edge = w.commit("");
    let params = BTreeMap::from([("p".to_string(), Value::Int(1))]);
    // The query, and whether it reads the attribute `x` of nodes and of edges.
    for (text, nodes, edges) in [
        ("RETURN {x: 1}.x", false, false),
        ("MATCH (n) RETURN n.x", true, false),
        ("MATCH (n {x: 1}) RETURN n", true, false),
        ("MATCH (n) RETURN n['x']", true, false),
        ("MATCH (n) RETURN keys(n), properties(n)", true, false),
        ("MATCH ()-[r]->() RETURN r.x", false, true),
        ("MATCH (n)-[r]->() RETURN n:L, r:T", false, false),
        ("MATCH ()-[r {x: 2}]->() RETURN count(*)", false, true),
        // A WITH changes what a name stands for, and ORDER BY sees the new meaning.
        ("MATCH (n)-[r]->() WITH r AS n RETURN n.x", false, true),
        ("MATCH (n)-[r]->() WITH n AS r RETURN r.x", true, false),
        (
            "MATCH (n)-[r]->() WITH {x: 1} AS n RETURN n.x",
            false,
            false,
        ),
        ("MATCH (n)-[r]->() WITH *, r AS m RETURN m.x", false, true),
        ("MATCH (n)-[r]->() RETURN r AS n ORDER BY n.x", false, true),
        // In an aggregate it still means the rows before.
        (
            "MATCH (n)-[r]->() RETURN type(r) AS n, count(*) ORDER BY sum(n.x)",
            true,
            false,
        ),
        // Behind a projection that groups or is DISTINCT, a subquery can use a name again.
        (
            "MATCH (n) WITH count(*) AS c WHERE EXISTS { MATCH ()-[n]->() WHERE n.x = 3 } RETURN c",
            false,
            true,
        ),
        (
            "WITH 1 AS n WITH DISTINCT 2 AS c WHERE EXISTS { MATCH (n) WHERE n.x = 3 } RETURN c",
            true,
            false,
        ),
        (
            "MATCH ()-[n*1..1]->() RETURN DISTINCT 2 AS c \
             ORDER BY c + COUNT { MATCH ()-[n]->() WHERE n.x = 3 }",
            false,
            true,
        ),
        (
            "MATCH (n) WITH n, 1 AS m WHERE EXISTS { MATCH (n)-[r]->() WHERE n.x = 3 } RETURN m",
            true,
            false,
        ),
        (
            "MATCH ()-[r]->() WITH DISTINCT r AS n WHERE EXISTS { MATCH ()-[r]->() WHERE r.x = 3 } \
             RETURN n",
            false,
            true,
        ),
        // Nothing says what these are.
        ("UNWIND [$p, null] AS v RETURN [v][1].x", true, true),
        (
            "MATCH (n)-[r]->() UNWIND [n, r] AS v RETURN v.x",
            true,
            true,
        ),
        ("MATCH (n) RETURN [n][0].x", true, true),
        ("MATCH (n)-[r]->() RETURN coalesce(r, n).x", true, true),
        ("MATCH (n)-[r]->() RETURN [n IN [r] | n.x]", true, true),
        ("MATCH ()-[rs*1..1]->() RETURN rs[0].x", true, true),
    ] {
        for (snapshot, read) in [(&node, nodes), (&edge, edges)] {
            let sq = StandingQuery::build(&base, text, &params).unwrap();
            let moved = sq.at(snapshot).unwrap();
            let stats = moved.stats();
            let mode = if read {
                UpdateMode::Rebuild
            } else {
                UpdateMode::Incremental
            };
            assert_eq!(moved.mode(), mode, "{text}");
            if !read {
                assert_eq!((stats.changed_nodes, stats.changed_edges), (0, 0), "{text}");
            }
            let fresh = query(snapshot, text, &params).unwrap();
            assert_eq!(moved.result().rows, fresh.rows, "{text}");
        }
    }
}

#[test]
fn a_test_of_a_type_and_the_new_aggregates_follow_the_attributes_they_read() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("a", "c", 4)]).unwrap();
    g.set_edge_attr("a", "b", "type", "T").unwrap();
    let first = g.commit("first");
    let filter = "MATCH (x)-[r]->(y) WHERE r:T RETURN y";
    let spread = "MATCH ()-[r]->() RETURN r:T AS t, stDevP(weight(r)) AS s, \
                  percentileCont(weight(r), 0.5) AS p";
    let queries = [filter, spread].map(|q| standing(&first, q, UpdatePolicy::Dynamic));
    g.set_edge_attr("a", "c", "type", "T").unwrap();
    let second = g.commit("second");
    let [filter, spread] = queries.map(|q| q.at(&second).unwrap());
    assert_eq!(rows(&filter).len(), 2);
    let expected = vec![Value::Bool(true), Value::Float(1.5), Value::Float(2.5)];
    assert_eq!(rows(&spread), [expected]);
    assert_fresh(&filter);
    assert_fresh(&spread);
}

/// What a query that is evaluated from scratch reads decides whether it is evaluated again.
#[test]
fn a_recomputed_query_keeps_its_result_while_nothing_changes_that_it_reads() {
    let mut g = people(20);
    let base = g.commit("");
    g.set_node_attr("p3", "age", 7).unwrap();
    let aged = g.commit("");
    g.remove_edge("p3", "p4").unwrap();
    let cut = g.commit("");
    for text in [
        "MATCH p = shortestPath((a:Person)-[:KNOWS*]->(b:Person)) WHERE a <> b RETURN a, b, length(p)",
        "MATCH (a:Person) WHERE NOT EXISTS { MATCH (a)-[:KNOWS]->(b) WITH b RETURN b } RETURN a",
    ] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let sq = standing(&base, text, policy);
            assert!(!sq.is_maintained());
            let same = sq.at(&aged).unwrap();
            let stats = same.stats();
            assert_eq!(same.mode(), UpdateMode::Incremental, "{text}: {stats:?}");
            assert_eq!((stats.work, &stats.reason), (0, &None), "{text}");
            assert!(!same.is_maintained());
            let feed = sq.changes(&same).unwrap();
            assert!(feed.added.is_empty() && feed.removed.is_empty());
            assert_fresh(&same);
            let moved = same.at(&cut).unwrap();
            assert_eq!(moved.mode(), UpdateMode::Rebuild, "{text}");
            assert_fresh(&moved);
        }
        let params = BTreeMap::new();
        let history = query::query_history(&aged, text, &params, None).unwrap();
        assert_eq!((history.stats.versions, history.stats.evaluated), (2, 1));
    }
}

/// A page can end a query that has far more matches than anybody can wait for.
#[test]
fn a_query_with_too_many_matches_is_asked_as_a_fresh_one() {
    let mut g = Graph::directed();
    let name = |i: usize| format!("n{:02}", i % 16);
    for i in 0..16 {
        g.add_node(&name(i)).unwrap();
    }
    for (i, step) in (0..16).flat_map(|i| (1..4).map(move |step| (i, step))) {
        g.add_edge(&name(i), &name(i + step), 1).unwrap();
    }
    let base = g.commit("");
    g.remove_edge("n03", "n04").unwrap();
    let cut = g.commit("");
    for text in [
        "MATCH (a)-[*]->(b) RETURN a, b LIMIT 1",
        "UNWIND range(1, 3000) AS x UNWIND range(1, 3000) AS y RETURN x, y LIMIT 1",
    ] {
        let sq = standing(&base, text, UpdatePolicy::Dynamic);
        assert!(!sq.is_maintained(), "{text}");
        assert_fresh(&sq);
        let next = sq.at(&cut).unwrap();
        let reason = next.stats().reason.clone().unwrap_or_default();
        assert!(reason.contains("1000000 units of work"), "{reason}");
        assert_fresh(&next);
    }
}

/// What a comprehension lists is read outside of it, also by other subqueries. So a change of an answer about one of its
/// elements leads back to the rows that have the list, through as many lists as there are, and no further.
#[test]
fn a_change_leads_back_through_the_lists_that_it_is_in() {
    let town = |n: usize| {
        let mut g = people(n);
        for i in 0..n {
            g.set_node_attr(&format!("p{i}"), "n", i as i64).unwrap();
        }
        for i in (0..n).step_by(10) {
            let team = format!("t{i:04}");
            g.add_node_with_attrs(&team, [("label", Value::from("Team"))])
                .unwrap();
            for k in 0..10 {
                let p = format!("p{}", i + k);
                g.add_edge(&p, &team, 1).unwrap();
                g.set_edge_attr(&p, &team, "type", "IN_TEAM").unwrap();
            }
        }
        g
    };
    let team = "[(t)<-[:IN_TEAM]-(p) | p]";
    for text in [
        "MATCH (t:Team)<-[:IN_TEAM]-(p) WITH t, collect(p) AS ps UNWIND ps AS p \
         RETURN t, p, [(p)-[:KNOWS]->(m) | m] AS friends"
            .to_owned(),
        format!(
            "MATCH (t:Team) UNWIND {team} AS p RETURN t, p, [(p)-[:KNOWS]->(m) | m] AS friends"
        ),
        format!(
            "MATCH (t:Team) RETURN t, [x IN {team} | size([(x)-[:KNOWS]->(m) | m])] AS friends"
        ),
        format!("MATCH (t:Team) RETURN t, [x IN {team} | [(x)-[:KNOWS]->(m) | m.n]] AS friends"),
        // A list in a list in a list, and a path.
        format!(
            "MATCH (t:Team) RETURN t, [x IN {team} | \
             [y IN [(x)-[:KNOWS]->(m) | m] | COUNT {{ (y)-[:KNOWS]->() }}]] AS friends"
        ),
        "MATCH (t:Team) RETURN t, [q IN [q = (t)<-[:IN_TEAM]-(p) | q] | \
         [x IN nodes(q) | [(x)-[:KNOWS]->(m) | m]]] AS friends"
            .to_owned(),
        // p19 leads another team, so its own answer changes as that of a variable, too: the list that it is in still
        // has to be found, whichever of the two comes first.
        format!(
            "MATCH (t:Team) OPTIONAL MATCH (t)<-[:LEADS]-(l) \
             RETURN t, COUNT {{ (l)-[:KNOWS]->()-[:KNOWS]->(:Company) }} AS n, \
             [x IN {team} | [y IN [(x)-[:KNOWS]->(m) | m] | EXISTS {{ (y)-[:KNOWS]->(:Company) }}]] AS e"
        ),
        format!(
            "MATCH (t:Team) OPTIONAL MATCH (t)<-[:LEADS]-(l) \
             RETURN t, \
             [x IN {team} | [y IN [(x)-[:KNOWS]->(m) | m] | EXISTS {{ (y)-[:KNOWS]->(:Company) }}]] AS e, \
             COUNT {{ (l)-[:KNOWS]->()-[:KNOWS]->(:Company) }} AS n"
        ),
    ] {
        let work = [100, 1000].map(|n| {
            let mut g = town(n);
            g.add_edge("p19", "t0050", 1).unwrap();
            g.set_edge_attr("p19", "t0050", "type", "LEADS").unwrap();
            let sq = standing(&g.commit(""), &text, UpdatePolicy::Dynamic);
            g.add_edge("p20", "Acme", 1).unwrap();
            g.set_edge_attr("p20", "Acme", "type", "KNOWS").unwrap();
            let next = sq.at(&g.commit("")).unwrap();
            let stats = next.stats();
            assert_eq!(next.mode(), UpdateMode::Incremental, "{text}: {stats:?}");
            assert_fresh(&next);
            assert_ne!(rows(&next), rows(&sq), "{text}");
            stats.work
        });
        assert!(work[0] == work[1] || work[1] < 1500, "{text}: {work:?}");
    }
}

/// A subquery ends as soon as the standing query has done all the work that it may, and not only when it has found
/// everything. Without a `LIMIT`, `query` runs the same subqueries, so they are no reason to give up.
#[test]
fn a_subquery_is_given_up_only_where_a_page_would_spare_it() {
    // A node alone, and six that all lead to each other, with more trails than anybody can wait for.
    let mut g = Graph::directed();
    let name = |i: usize| format!("n{i:03}");
    g.add_nodes((0..7).map(name)).unwrap();
    let alone = g.commit("");
    for (a, b) in (1..7).flat_map(|a| (1..7).map(move |b| (a, b))) {
        if a != b {
            g.add_edge(&name(a), &name(b), 1).unwrap();
        }
    }
    let all = g.commit("");
    for text in [
        "MATCH (n) RETURN n, COUNT { (n)-[*]->() } AS trails LIMIT 1",
        "MATCH (n) WHERE COUNT { (n)-[*]->() } % 2 = 0 RETURN n LIMIT 1",
        "MATCH (n) WITH n ORDER BY id(n) LIMIT 1 RETURN n, COUNT { (n)-[*]->() } AS k",
    ] {
        let few = !text.contains("WITH");
        let built = standing(&all, text, UpdatePolicy::Dynamic);
        let moved = standing(&alone, text, UpdatePolicy::Dynamic)
            .at(&all)
            .unwrap();
        for sq in [&built, &moved] {
            assert_fresh(sq);
            assert_eq!(sq.is_maintained(), !few, "{text}");
            assert!(sq.stats().work < 2_100_000, "{text}: {:?}", sq.stats());
        }
    }
    // Four neighbors each, and so 5,460 trails from every node.
    let mut g = Graph::directed();
    g.add_nodes((0..100).map(name)).unwrap();
    for (i, step) in (0..100).flat_map(|i| [1, 7, 31, 77].map(|step| (i, step))) {
        g.add_edge(&name(i), &name((i + step) % 100), 1).unwrap();
    }
    for text in [
        "MATCH (p) RETURN p, COUNT { (p)-[*1..6]->() } AS n",
        "MATCH (p) WHERE COUNT { (p)-[*1..6]->() } > 5000 RETURN count(p) AS n",
    ] {
        let sq = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
        assert!(sq.stats().work > 1_000_000, "{:?}", sq.stats());
        assert!(sq.is_maintained(), "{text}");
        g.add_node("one more").unwrap();
        let next = sq.at(&g.commit("")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert!(next.stats().work < 20, "{:?}", next.stats());
        g.remove_node("one more").unwrap();
    }
}

/// A snapshot keeps the dense adjacency that the first evaluation made for itself.
#[test]
fn the_work_of_an_evaluation_does_not_depend_on_an_earlier_one() {
    let mut g = Graph::directed();
    for i in 0..100 {
        g.add_node_with_attrs(&format!("n{i:03}"), [("k", Value::from(i as i64))])
            .unwrap();
    }
    for i in 0..99 {
        g.add_edge(&format!("n{i:03}"), &format!("n{:03}", i + 1), 1)
            .unwrap();
    }
    let s = g.commit("");
    let text = "MATCH (a {k: 0})-[*]->(b) WHERE (b)<--() RETURN count(*)";
    let work = || standing(&s, text, UpdatePolicy::Dynamic).stats().work;
    let first = work();
    assert!(first > 0);
    assert_eq!((work(), work()), (first, first));
}

/// The outer answer stays the same while the inner one changes with something else that it reads. Only the inner
/// one changes back then.
#[test]
fn an_answer_within_one_that_stays_the_same_is_kept_as_it_is_now() {
    let mut g = Graph::directed();
    g.add_node_with_attrs("a", [("label", "A".into()), ("k", Value::from(1))])
        .unwrap();
    g.add_node_with_attrs("b", [("label", Value::from("B"))])
        .unwrap();
    let text = "MATCH (n:A) RETURN n, COUNT { MATCH (x:A) WHERE x.k = COUNT { MATCH (y:B) } } AS c";
    let one = standing(&g.commit(""), text, UpdatePolicy::Dynamic);
    g.add_node_with_attrs("c", [("label", Value::from("B"))])
        .unwrap();
    g.set_node_attr("a", "k", 2).unwrap();
    let two = one.at(&g.commit("")).unwrap();
    assert_fresh(&two);
    g.remove_node("c").unwrap();
    let back = two.at(&g.commit("")).unwrap();
    assert_fresh(&back);
}

/// What fails is needed only later: by then the answer that is the same for all rows does not fail any more.
#[test]
fn an_answer_that_fails_is_asked_for_again() {
    let mut g = Graph::directed();
    for (id, label, k) in [("a", "A", 0), ("b", "A", 1), ("x", "X", 0)] {
        g.add_node_with_attrs(id, [("label", label.into()), ("k", Value::from(k))])
            .unwrap();
    }
    let fails = "COUNT { MATCH (x:X) WHERE 1 / x.k > 0 }";
    let texts = [
        format!("MATCH (n:A) WITH n ORDER BY n.k LIMIT 1 WHERE n.k = 0 OR {fails} > 0 RETURN n"),
        format!("MATCH (n:A) RETURN CASE WHEN count(*) < 2 THEN sum({fails}) ELSE 0 END AS s"),
    ];
    let mut each: Vec<_> = {
        let s = g.commit("");
        let build = |text: &String| standing(&s, text, UpdatePolicy::Dynamic);
        texts.iter().map(build).collect()
    };
    g.set_node_attr("x", "k", 1).unwrap();
    let mended = g.commit("");
    g.remove_node("a").unwrap();
    let fewer = g.commit("");
    g.add_node_with_attrs("c", [("label", "A".into()), ("k", Value::from(3))])
        .unwrap();
    let more = g.commit("");
    g.remove_node("b").unwrap();
    for s in [mended, fewer, more, g.commit("")] {
        for sq in &mut each {
            *sq = sq.at(&s).unwrap();
            assert_fresh(sq);
            let reason = sq.stats().reason.clone().unwrap_or_default();
            assert!(!reason.contains("met an error"), "{}: {reason}", sq.text());
        }
    }
}

/// What an update costs, and what a lookup tries, follows the change and what is found, whatever the graph holds beside
/// it: subqueries in subqueries, those that end with `DISTINCT`, an aggregate, an order or a page, and every kind of lookup.
#[test]
fn subqueries_and_lookups_cost_the_same_on_a_larger_graph() {
    // A ring with chords, in which every node has two relationships of each type at most.
    let graph = |n: usize| {
        let mut g = Graph::directed();
        for i in 0..n {
            let label = Value::from(["A", "B"][i % 2]);
            let (k, name) = (Value::Int(i as i64), Value::from(format!("name{i:04}")));
            g.add_node_with_attrs(
                &format!("v{i}"),
                [("label", label), ("k", k), ("name", name)],
            )
            .unwrap();
        }
        for i in 0..n {
            for (step, name) in [(1, "R"), (5, "S"), (7, "T")] {
                let (a, b) = (format!("v{i}"), format!("v{}", (i + step) % n));
                g.add_edge(&a, &b, 1).unwrap();
                g.set_edge_attr(&a, &b, "type", name).unwrap();
                g.set_edge_attr(&a, &b, "no", (i * 10 + step) as i64)
                    .unwrap();
            }
        }
        g.set_edge_attr("v20", "v21", "type", "RARE").unwrap();
        g
    };
    type Change = fn(&mut Graph);
    let changes: [(&str, Change); 7] = [
        ("node", |g| {
            g.add_node_with_attrs("z", [("label", Value::from("A")), ("k", Value::Int(3))])
                .unwrap();
        }),
        ("label", |g| g.set_node_attr("v41", "label", "A").unwrap()),
        ("value", |g| g.set_node_attr("v41", "k", 7).unwrap()),
        ("edge", |g| {
            g.add_edge("v40", "v60", 1).unwrap();
            g.set_edge_attr("v40", "v60", "type", "R").unwrap();
        }),
        ("no edge", |g| g.remove_edge("v41", "v42").unwrap()),
        ("type", |g| {
            g.set_edge_attr("v41", "v46", "type", "R").unwrap()
        }),
        ("no node", |g| g.remove_node("v41").unwrap()),
    ];
    let conditions = [
        "EXISTS { MATCH (a)-[:R]->(b) WHERE EXISTS { MATCH (b)-[:S]->(c:A) } }",
        "NOT EXISTS { MATCH (a)-[:R]->(b) WHERE NOT EXISTS { MATCH (b)-[:S]->(c:A) } }",
        "EXISTS { MATCH (a)-[:R]->(b) WHERE COUNT { MATCH (b)-->(c) WHERE NOT (c)-[:T]->(a) } > 2 }",
        "COUNT { MATCH (a)-[:R]->(b) WHERE EXISTS { MATCH (b)-[:S]->(c) WHERE EXISTS { MATCH (c)-[:T]->(:A) } } } = 1",
        "COUNT { MATCH (a)-->(b)-->(c) RETURN DISTINCT c } > 3",
        "COUNT { MATCH (a)-->(b)-->(c) RETURN DISTINCT c.label } = 1",
        "COUNT { MATCH (a)-->(b) RETURN b.label AS l, max(b.k) AS m } > 1",
        "COUNT { MATCH (a)-->(b) RETURN b ORDER BY b.k SKIP 1 LIMIT 1 } = 1",
        "EXISTS { MATCH (a)-->(b) RETURN b.label AS l ORDER BY l DESC SKIP 1 }",
        "COUNT { MATCH (a)-->(b) RETURN b UNION MATCH (a)<--(b) RETURN b } > 5",
        "COUNT { MATCH (a)-->(b) RETURN b.label AS l UNION ALL MATCH (a)<-[:S]-(b:B) RETURN b.k AS l } > 3",
        "size([(a)-->(b) WHERE EXISTS { (b)-->(:B) } | [(b)-->(c) | c.k]]) > 2",
        "a.k > size([(a)-->(b)-->(c:A) | c])",
        "any(x IN [(a)-->(b) | b] WHERE EXISTS { (x)-[:T]->(:A) })",
        "EXISTS { MATCH (a)-[*1..2]->(b:A) WHERE NOT (b)-[:T]->() }",
        "EXISTS { MATCH (b)-[:R]->(a) MATCH (c)-[:S]->(b) WHERE c.k > 3 }",
        "EXISTS { MATCH (a)-[r:R]->(b) WHERE r.no > 5 AND EXISTS { (b)-[s:S]->() WHERE s.no <> r.no } }",
        "EXISTS { MATCH (q) WHERE q.k = 7 AND q:A }",
        "COUNT { MATCH (q {name: 'name0012'})-->(b) RETURN DISTINCT b.label } > 0",
    ];
    let lookups = [
        "MATCH (a) WHERE id(a) = 'v40' MATCH (a)-->(b) RETURN b",
        "MATCH (a) WHERE id(a) IN ['v40', 'v41'] RETURN a",
        "MATCH (a:C) RETURN a",
        "MATCH (a {name: 'name0041'})-->(b) RETURN b",
        "MATCH (a) WHERE a.k IN [40, 41] MATCH (b)-->(a) RETURN b",
        "MATCH (a) WHERE a.k = 40 OR a.k = 41 RETURN a",
        "MATCH (a) WHERE 38 < a.k <= 43 RETURN a",
        "MATCH (a) WHERE a.k < 5 RETURN a",
        "MATCH (a) WHERE a.name STARTS WITH 'name004' RETURN a",
        "MATCH (a)-[:RARE]->(b) RETURN a, b",
        "MATCH ()-[:RARE|NONE]->(b) RETURN b",
        "MATCH (a)-[r]->(b) WHERE type(r) = 'RARE' RETURN a, b",
        "MATCH (a)-[r]->(b) WHERE type(r) IN ['RARE', 'NONE'] RETURN a, b",
        "MATCH (a)-[r]->(b) WHERE r:RARE RETURN a, b",
        "MATCH ()-[r {no: 411}]->(b) RETURN b",
        "MATCH ()-[r]->(b) WHERE r.no IN [411, 415] RETURN b",
        "MATCH ()-[r]->(b) WHERE r.no < 30 RETURN b",
        "MATCH (a)-[:R]->(b {name: 'name0042'}) RETURN a",
        "MATCH (a)-[:R]->()-[:S]->(b {k: 46}) RETURN a",
        "UNWIND [40, 41] AS x MATCH (a {k: x}) WHERE COUNT { (a)-->(:A) } > 0 RETURN a",
        "MATCH (a {k: 40}), (b {k: 60}) WHERE NOT (a)-->(b) RETURN a, b",
        "MATCH (a {k: 40}) WHERE EXISTS { MATCH (b {name: 'name0041'})<--(a) } RETURN a",
    ];
    fn tried(steps: &[PlanStep]) -> u64 {
        let all = |s: &PlanStep| s.tried.unwrap_or(0) + tried(&s.steps);
        steps.iter().map(all).sum()
    }
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let bases = [150, 600].map(|n| {
        let mut g = graph(n);
        let base = g.commit("");
        let next = changes.map(|(_, change)| {
            let mut g = base.branch();
            change(&mut g);
            g.commit("")
        });
        (base, next)
    });
    let filters = conditions.iter().flat_map(|c| {
        [
            format!("MATCH (a) WHERE {c} RETURN a"),
            format!("MATCH (a) RETURN a.label AS l, count(CASE WHEN {c} THEN 1 END) AS n"),
        ]
    });
    for text in filters {
        let sq = bases
            .each_ref()
            .map(|(base, _)| standing(base, &text, UpdatePolicy::Dynamic));
        for (i, (name, _)) in changes.iter().enumerate() {
            let moved = [0, 1].map(|size| sq[size].at(&bases[size].1[i]).unwrap());
            assert_fresh(&moved[0]);
            let stats = moved.each_ref().map(StandingQuery::stats);
            assert_eq!(
                moved[1].mode(),
                UpdateMode::Incremental,
                "{name}: {text}: {stats:?}"
            );
            assert_eq!(stats[0].work, stats[1].work, "{name}: {text}: {stats:?}");
        }
    }
    for text in lookups {
        let costs = bases.each_ref().map(|(base, _)| {
            let plan = explain_with(base, text, &no_params(), &options).unwrap();
            let work = standing(base, text, UpdatePolicy::Dynamic).stats().work;
            (tried(&plan.steps), work)
        });
        assert_eq!(costs[0], costs[1], "{text}");
        assert!(costs[1].0 <= 25, "{text}: {costs:?}");
    }
}
