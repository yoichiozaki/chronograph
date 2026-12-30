//! Statements that look nodes up, against the same statements that try every node.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use super::super::lists::probes::{WALK, WALKED};
use super::super::matcher::probes::TRIED;
use super::super::{
    ExplainOptions, QueryOptions, StandingOptions, StandingQuery, execute, explain_with, query,
    query_with,
};
use super::probes::{DENSE, EAGER, FOUND, LIMIT, READ, SCAN};
use crate::attrs::Value;
use crate::graph::work::{HANDLES_ORDERED, take};
use crate::graph::{Graph, Snapshot};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::tests::ONE_IN;

type Params = BTreeMap<String, Value>;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }
}

/// How a statement finds nodes and reads the graph.
#[derive(Clone, Copy, Debug)]
struct Way {
    scan: bool,
    dense: bool,
    /// The number of adjacency lists that it may read by handles.
    limit: u64,
    /// Whether `IN` goes through every list.
    walk: bool,
    /// Whether it looks up the items of a list however many nodes there are.
    eager: bool,
}

/// The first is the oracle: it tries every node, goes through every list, and reads the dense
/// adjacency. The last one starts over on that in the middle of most statements.
const WAYS: [Way; 5] = [
    Way {
        scan: true,
        dense: true,
        limit: 0,
        walk: true,
        eager: false,
    },
    Way {
        scan: true,
        dense: false,
        limit: u64::MAX,
        walk: false,
        eager: false,
    },
    Way {
        scan: false,
        dense: true,
        limit: 0,
        walk: false,
        eager: true,
    },
    Way {
        scan: false,
        dense: false,
        limit: u64::MAX,
        walk: true,
        eager: true,
    },
    Way {
        scan: false,
        dense: false,
        limit: 3,
        walk: false,
        eager: false,
    },
];

impl Way {
    fn run<T>(self, f: impl FnOnce() -> T) -> T {
        SCAN.set(self.scan);
        DENSE.set(Some(self.dense));
        LIMIT.set(Some(self.limit));
        WALK.set(self.walk);
        EAGER.set(self.eager);
        let out = f();
        SCAN.set(false);
        DENSE.set(None);
        LIMIT.set(None);
        WALK.set(false);
        EAGER.set(false);
        out
    }
}

/// Writes statements. Many raise an error on some nodes, so that it shows whether a lookup keeps
/// a statement from getting there.
struct Writer {
    rng: Rng,
    /// The variables in scope: nodes and relationships (or null), and anything else.
    nodes: Vec<String>,
    rels: Vec<String>,
    /// Those of `rels` that are no lists.
    single: Vec<String>,
    values: Vec<String>,
    count: usize,
    /// Every how many operands and conditions have a subquery that takes nothing from outside (0: none).
    alone: usize,
}

/// See [`Writer::alone`]: a comment, so that nothing is asked of a row.
const OWN: &str = "/*own*/";

const KEYS: [&str; 3] = ["x", "x", "y"];
const LABELS: [&str; 6] = ["L", "L", "L", "M", "M", "Rare"];
const OPERANDS: [&str; 36] = [
    "0",
    "1",
    "1",
    "1",
    "1",
    "2",
    "2",
    "2",
    "3",
    "1.0",
    "2.5",
    "-0.0",
    "9007199254740993",
    "'a'",
    "'ab'",
    "'abc'",
    "''",
    "true",
    "null",
    "[1, 2]",
    "[1.0, 2]",
    "[1, null]",
    "[0]",
    "[]",
    "[[1, $nan], 2]",
    "{k: null}",
    "{k: 1}",
    "$nan",
    "$big",
    "$list",
    "$many",
    "$many",
    "$text",
    "$null",
    "1 / 0",
    "1 + 1",
];

fn params() -> Params {
    let list = vec![Value::Int(1), "ab".into(), Value::Null, Value::Float(2.5)];
    let all = [
        ("nan", Value::Float(f64::NAN)),
        ("big", Value::Float(9_007_199_254_740_992.0)),
        ("list", Value::from(list)),
        ("many", Value::from([stored(), stored()].concat())),
        (
            "ids",
            Value::from(vec!["n3".into(), "n8".into(), "zz".into(), 1.into()]),
        ),
        (
            "types",
            Value::from(vec!["S".into(), "R".into(), Value::Null, "S".into()]),
        ),
        ("text", "a".into()),
        ("null", Value::Null),
    ];
    all.map(|(k, v)| (k.to_owned(), v)).into()
}

/// The values of the attributes: of every type, and close to the operands.
fn stored() -> Vec<Value> {
    let map = |v: Value| Value::Map(Arc::new(BTreeMap::from([(Arc::from("k"), v)])));
    let mut out: Vec<Value> = [0, 1, 1, 1, 2, 2, 3, 9_007_199_254_740_993]
        .map(Value::Int)
        .to_vec();
    let floats = [-0.0, 1.0, 2.5, f64::NAN, 9_007_199_254_740_992.0];
    out.extend(floats.map(Value::Float));
    out.extend(["a", "ab", "ab", "abc", "b", ""].map(Value::from));
    out.extend([Value::Bool(true), Value::Bool(false)]);
    out.extend(lists());
    out.extend([map(Value::Int(1)), map(Value::Null)]);
    out
}

/// Lists that the first items decide about, or that nothing does.
fn lists() -> Vec<Value> {
    let (one, two) = (Value::Int(1), Value::Int(2));
    let (null, nan) = (Value::Null, Value::Float(f64::NAN));
    let list = |items: &[&Value]| Value::from(items.iter().copied().cloned().collect::<Vec<_>>());
    vec![
        list(&[]),
        list(&[&Value::Int(0)]),
        list(&[&one]),
        list(&[&one, &two]),
        list(&[&one, &null]),
        list(&[&two, &nan]),
        list(&[&nan]),
        list(&[&null, &one]),
        list(&[&list(&[&one, &null]), &two]),
        list(&[&list(&[&two]), &null]),
    ]
}

impl Writer {
    fn chance(&mut self, one_in: usize) -> bool {
        self.rng.below(one_in) == 0
    }

    fn fresh(&mut self) -> String {
        self.count += 1;
        format!("v{}", self.count)
    }

    fn node(&mut self) -> Option<String> {
        let n = self.nodes.len();
        (n > 0).then(|| self.nodes[self.rng.below(n)].clone())
    }

    /// A list or a map with a node or a relationship in it, which no attribute equals.
    fn around_an_element(&mut self) -> Option<String> {
        let elements = [self.node(), self.rels.last().cloned()];
        let element = elements[self.rng.below(2)].clone()?;
        let form = [
            "[?]",
            "[1, ?]",
            "[1, ?]",
            "[2, ?]",
            "[1, 2, ?]",
            "[?, 1]",
            "[null, ?]",
            "[[1, ?], 2]",
            "[$nan, ?]",
            "{k: ?}",
            "?",
        ];
        Some(self.rng.pick(&form).replace('?', &element))
    }

    fn operand(&mut self) -> String {
        if self.alone > 0 && self.chance(self.alone) {
            return self.alone(1).1;
        }
        if self.chance(12)
            && let Some(x) = self.around_an_element()
        {
            return x;
        }
        let n = self.values.len();
        if n > 0 && self.chance(3) {
            let value = self.values[self.rng.below(n)].clone();
            return if self.chance(8) {
                format!("{value}.y")
            } else {
                value
            };
        }
        if self.chance(6)
            && let Some(a) = self.node()
        {
            return format!("{a}.{}", self.rng.pick(&KEYS));
        }
        self.rng.pick(&OPERANDS).to_owned()
    }

    /// A subquery that takes nothing from outside, as a condition and as a value. Every `OWN` is a place for a
    /// condition that takes something.
    fn alone(&mut self, depth: usize) -> (String, String) {
        let q = self.fresh();
        let (label, key) = (self.rng.pick(&LABELS), self.rng.pick(&KEYS));
        let x = self.rng.pick(&["0", "1", "2", "'ab'", "$list", "null"]);
        let pattern = self
            .rng
            .pick(&[
                "(?:L)",
                "(?:L)",
                "(?)",
                "(?)-->()",
                "(?)-[:T]->(:M)",
                "()-[?]->()",
            ])
            .replace(":L", &format!(":{label}"))
            .replace('?', &q);
        let condition = match self.rng.below(12) {
            // These raise an error for some values, maybe only after the first match.
            0 => format!("{q}.{key} + 1 > 1"),
            1 => format!("10 / {q}.{key} > 2"),
            2 | 3 => format!("{q}.{key} = {x}"),
            4 | 5 if depth > 0 => self.alone(depth - 1).0,
            6 if depth > 0 => format!("{q}.{key} = {}", self.alone(depth - 1).1),
            7 if !pattern.starts_with("()") => format!("EXISTS {{ ({q})--(:M) WHERE true {OWN} }}"),
            _ => "true".to_owned(),
        };
        let matches = format!("MATCH {pattern} WHERE {condition} {OWN}");
        let n = self.rng.below(4);
        let op = self.rng.pick(&["=", "<>", "<", "<=", ">", ">="]);
        let end = self.rng.pick(&["", "DISTINCT "]);
        match self.rng.below(6) {
            0 | 1 => {
                let not = self.rng.pick(&["", "NOT "]);
                let exists = format!("EXISTS {{ {matches} }}");
                (format!("{not}{exists}"), exists)
            }
            2 | 3 => {
                let count = format!("COUNT {{ {matches} RETURN {end}{q}.{key} AS u }}");
                (format!("{count} {op} {n}"), count)
            }
            4 => {
                let count = format!(
                    "COUNT {{ {matches} RETURN {q}.{key} AS u UNION MATCH ({q}:M) WHERE true {OWN} \
                     RETURN {q}.x AS u }}"
                );
                (format!("{count} {op} {n}"), count)
            }
            _ => {
                let list = format!("[{pattern}-->() WHERE {condition} {OWN} | {q}.{key}]");
                let list = match pattern.ends_with("->()") || pattern.ends_with("(:M)") {
                    true => list.replacen("-->() WHERE", " WHERE", 1),
                    false => list,
                };
                (format!("size({list}) {op} {n}"), list)
            }
        }
    }

    /// The checks of a pattern node; `created` leaves out what cannot be created.
    fn checks(&mut self, created: bool) -> String {
        let mut out = String::new();
        for _ in 0..[0, 0, 0, 1, 1, 1, 2][self.rng.below(7)] {
            out += &format!(":{}", self.rng.pick(&LABELS));
        }
        if self.chance(5) || created {
            let x = self.operand();
            out += &format!(" {{x: {x}");
            if self.chance(4) {
                let y = self.operand();
                out += &format!(", y: {y}");
            }
            out += "}";
        }
        out
    }

    fn pattern_node(&mut self) -> String {
        let var = match self.rng.below(8) {
            0 | 1 => self.node().unwrap_or_default(),
            2 => String::new(),
            // A variable that may hold anything.
            3 if self.chance(4) && !self.values.is_empty() => {
                let i = self.rng.below(self.values.len());
                self.values[i].clone()
            }
            _ => {
                let var = self.fresh();
                self.nodes.push(var.clone());
                var
            }
        };
        let checks = self.checks(false);
        format!("({var}{checks})")
    }

    fn pattern(&mut self) -> String {
        let mut out = self.pattern_node();
        for _ in 0..[0, 0, 1, 1, 1, 2][self.rng.below(6)] {
            let name = if self.chance(4) {
                self.fresh()
            } else if self.chance(8) {
                // One that is bound already, maybe in this pattern.
                self.rels.last().cloned().unwrap_or_default()
            } else {
                String::new()
            };
            let types = self
                .rng
                .pick(&["", "", ":T", ":R", ":S", ":T|S", ":R|None", ":R|R"]);
            let hops = self.rng.pick(&["", "", "", "", "*1..2", "*0..1", "*2"]);
            self.rels.extend((!name.is_empty()).then(|| name.clone()));
            let props = self.rng.pick(&["", "", "", "", "", "", " {w: 1}"]);
            let named = !name.is_empty() && hops.is_empty();
            self.single.extend(named.then(|| name.clone()));
            let rel = format!("[{name}{types}{hops}{props}]");
            let node = self.pattern_node();
            out += &match self.rng.below(3) {
                0 => format!("-{rel}->{node}"),
                1 => format!("<-{rel}-{node}"),
                _ => format!("-{rel}-{node}"),
            };
        }
        out
    }

    /// A shortest path, with a name or without one.
    fn shortest(&mut self) -> String {
        let function = self.rng.pick(&["shortestPath", "allShortestPaths"]);
        let (path, name) = (self.fresh(), self.fresh());
        let (path, name) = match self.rng.below(4) {
            0 => {
                self.values.push(path.clone());
                (format!("{path} = "), String::new())
            }
            1 => {
                self.values.push(name.clone());
                (String::new(), name)
            }
            _ => (String::new(), String::new()),
        };
        let types = self.rng.pick(&["", "", ":T", ":T|S"]);
        let hops = self.rng.pick(&["*", "*", "*0..", "*..2"]);
        let arrow = self.rng.pick(&["->", "-"]);
        let (a, b) = (self.pattern_node(), self.pattern_node());
        format!("{path}{function}({a}-[{name}{types}{hops}]{arrow}{b})")
    }

    fn condition(&mut self, a: &str) -> String {
        if self.alone > 0 && self.chance(self.alone) {
            return self.alone(1).0;
        }
        let key = self.rng.pick(&KEYS);
        let (x, y) = (self.operand(), self.operand());
        let label = self.rng.pick(&LABELS);
        match self.rng.below(42) {
            35 | 36 => self.subquery(a),
            39..42 => self.truth(a, 3),
            37 => format!("coalesce({a}.{key}, {x}) = {y}"),
            38 => match self.rng.below(3) {
                0 => format!("CASE {a}.{key} WHEN {x} THEN {a}:{label} ELSE {y} IS NULL END"),
                1 => format!("any(i IN $list WHERE i = {a}.{key})"),
                // The name is that of a number here, which has no properties.
                _ => format!("none({a} IN [1, {a}] WHERE {a}.{key} = {x})"),
            },
            30 => format!("({a}.{key} = {x} OR {a}.{key} = {y})"),
            31 => format!("({a}.{key} IN $list OR ({x} = {a}.{key} OR {a}.{key} IN [{y}]))"),
            32 => format!("(id({a}) = 'n1' OR id({a}) IN ['n5', {x}])"),
            33 => format!("({a}:{label} OR {a}:M:L)"),
            34 => format!("({a}.{key} = {x} OR {a}.{key} IN {y})"),
            24 => format!("NOT {a}.{key} IN $list"),
            25 => format!("({a}.{key} IN $many) IS NULL"),
            26 => format!("NOT {a}.{key} IN [{y}, [1, 2], [1, null], {{k: 1}}, 'ab']"),
            27 => format!("[{a}.{key}, {x}] IN [[1, 2], [1, null], ['ab', {y}], 3]"),
            28 => format!("{a}.{key} IN [i IN $many WHERE NOT i IN $list] + $list"),
            29 => format!("id({a}) IN $ids"),
            0..4 => format!("{a}.{key} = {x}"),
            4 => format!("{x} = {a}.{key}"),
            5 | 6 => format!("{a}.{key} {} {x}", self.rng.pick(&["<", "<=", ">", ">="])),
            7 => format!("{x} {} {a}.{key}", self.rng.pick(&["<", "<=", ">", ">="])),
            8 => format!("{x} < {a}.{key} <= {y}"),
            9 | 10 => format!("{a}.{key} IN [{x}, {y}, 2]"),
            11 => format!("{a}.{key} IN $list"),
            12 => format!("{a}.{key} IN {x}"),
            13 => format!("{a}.{key} STARTS WITH {x}"),
            14 => format!("{a}.{key} STARTS WITH 'a'"),
            15 => format!("{a}:{label}"),
            16 => format!("id({a}) = 'n{}'", self.rng.below(14)),
            17 => format!("id({a}) IN ['n1', 'n5', {x}, 'zz']"),
            18 => format!("{a}.{key} <> {x}"),
            19 => format!("{a}.{key} IS NOT NULL"),
            20 => format!("(NOT {a}.{key} = {x} OR {a}:{label})"),
            // These raise an error for some values.
            21 => format!("{a}.{key} + 1 > 1"),
            22 => format!("{a}.{key}"),
            _ => format!("exists(({a})-->(:{label}))"),
        }
    }

    /// A truth value out of nested parts, most of which cannot fail whatever they are given.
    fn truth(&mut self, a: &str, depth: usize) -> String {
        if depth == 0 {
            let label = self.rng.pick(&LABELS);
            return self
                .rng
                .pick(&["true", "false", "null", "$null", "?:L", "?.x = 1"])
                .replace('?', a)
                .replace(":L", &format!(":{label}"));
        }
        let d = depth - 1;
        match self.rng.below(12) {
            0 | 1 => {
                let op = self.rng.pick(&["AND", "OR", "OR", "XOR"]);
                format!("({} {op} {})", self.truth(a, d), self.truth(a, d))
            }
            2 => format!("NOT {}", self.truth(a, d)),
            3 | 4 => {
                let op = self.rng.pick(&["=", "<>", "<", ">="]);
                format!("({} {op} {})", self.part(a, d), self.part(a, d))
            }
            5 => format!("({}) IS NULL", self.part(a, d)),
            6 => {
                let op = self
                    .rng
                    .pick(&["STARTS WITH", "ENDS WITH", "CONTAINS", "IN"]);
                format!("({} {op} {})", self.part(a, d), self.part(a, d))
            }
            7 => {
                let list = self
                    .rng
                    .pick(&["$list", "$ids", "$null", "[1, null, ?]", "[]"]);
                format!("({} IN {})", self.part(a, d), list.replace('?', a))
            }
            8 | 9 => {
                // The variable hides the node, or has a name of its own.
                let quantifier = self.rng.pick(&["any", "all", "none", "single"]);
                let list = self.rng.pick(&["$list", "$types", "[?, null]", "[null]"]);
                let var = if self.chance(2) { a } else { "i" };
                let list = list.replace('?', a);
                format!("{quantifier}({var} IN {list} WHERE {})", self.truth(a, d))
            }
            10 => {
                let (when, then, other) = (self.truth(a, d), self.truth(a, d), self.truth(a, d));
                format!("CASE WHEN {when} THEN {then} ELSE {other} END")
            }
            _ => format!("coalesce({}, {})", self.truth(a, d), self.truth(a, d)),
        }
    }

    /// A value for `truth`.
    fn part(&mut self, a: &str, depth: usize) -> String {
        if depth == 0 || self.chance(3) {
            return self.operand();
        }
        let d = depth - 1;
        let r = match self.rels.last().cloned() {
            Some(r) if !self.chance(4) => r,
            _ => a.to_owned(),
        };
        match self.rng.below(14) {
            0 => format!("type({r})"),
            1 => format!("startNode({r}).x"),
            2 => format!("id(endNode({r}))"),
            3 => format!("labels(startNode({r}))"),
            4 => format!(
                "{}({a})",
                self.rng.pick(&["labels", "id", "degree", "type"])
            ),
            5 => format!("{{k: {}}}", self.part(a, d)),
            6 => format!("{{k: {}}}.k", self.part(a, d)),
            7 => format!("[{}, {}]", self.part(a, d), self.part(a, d)),
            8 => {
                let (when, then) = (self.part(a, d), self.part(a, d));
                format!("CASE {} WHEN {when} THEN {then} END", self.part(a, d))
            }
            9 => format!("coalesce({}, {})", self.part(a, d), self.part(a, d)),
            10 => format!(
                "[{a} IN [{a}, 1] WHERE {} | {}]",
                self.truth(a, d),
                self.part(a, d)
            ),
            11 => format!("COUNT {{ ({a})-->(q) WHERE {} }}", self.truth("q", d)),
            12 => format!("[({a})-[t]-(q) | {}]", self.part("q", d)),
            _ => format!("[({a})<--(q) WHERE {} | q.x]", self.truth(a, d)),
        }
    }

    /// A condition with a subquery. Some raise an error, on the way or at the end of their patterns, or because a
    /// variable from outside is no node.
    fn subquery(&mut self, a: &str) -> String {
        let (x, key) = (self.operand(), self.rng.pick(&KEYS));
        let (types, label) = (self.rng.pick(&["", ":T", ":T|S"]), self.rng.pick(&LABELS));
        let other = match self.values.last().filter(|_| self.rng.below(3) == 0) {
            Some(value) => value.clone(),
            None => self.node().unwrap_or_default(),
        };
        match self.rng.below(10) {
            0 => format!("NOT ({a})-[{types}]->()"),
            1 => format!("({a})-[{types}]-({other})"),
            2 => format!("EXISTS {{ ({a})-->(q {{{key}: {x}}}) }}"),
            3 => format!("EXISTS {{ ({a})-[{types}]-(q:{label}) WHERE q.{key} > {x} }}"),
            4 => format!("EXISTS {{ ({a})-[{types}]->(q) WHERE q.{key} + 1 > 1 }}"),
            5 => format!("COUNT {{ (q)-[t{types}]->({a}) WHERE t.w = 1 AND q.x = {a}.{key} }} > 0"),
            6 => format!("NOT EXISTS {{ ({a})-->(q)-[{types}]-({other}) }}"),
            7 => format!("size([({a})-[{types}]-(q) WHERE q:{label} | q.{key}]) < 2"),
            8 => format!("COUNT {{ MATCH ({a})-->(q) RETURN 1 / q.{key} AS i }} >= 1"),
            _ => format!(
                "EXISTS {{ MATCH ({a})-[t{types}]->(q) WHERE startNode(t).{key} = q.{key} RETURN q \
                 UNION MATCH (q:{label}) WHERE q.{key} = {x} RETURN q }}"
            ),
        }
    }

    fn rel_condition(&mut self, r: &str) -> String {
        let x = self.operand();
        let ty = self
            .rng
            .pick(&["'T'", "'S'", "'R'", "'None'", "null", "$text", "1"]);
        let order = self.rng.pick(&["<", "<=", ">", ">="]);
        match self.rng.below(18) {
            0 | 1 => format!("type({r}) = {ty}"),
            2 => format!("{ty} = type({r})"),
            3 | 4 => format!("type({r}) IN $types"),
            5 => format!("type({r}) IN [{ty}, 'R', {x}]"),
            6 | 7 => format!("{r}:{}", self.rng.pick(&["T", "S", "R", "None"])),
            8 => format!("({r}:R OR type({r}) = {ty})"),
            9 => format!("NOT type({r}) = {ty}"),
            10 | 11 => format!("{r}.w = {x}"),
            12 => format!("{x} = {r}.w"),
            13 => format!("{r}.w {order} {x}"),
            14 => format!("{r}.w IN [{x}, 1]"),
            15 => format!(
                "{r}.w STARTS WITH {}",
                self.rng.pick(&["'a'", "$text", "null"])
            ),
            // This raises an error for some values.
            16 => format!("{r}.w + 1 > 1"),
            _ => format!("{r}.type = {ty}"),
        }
    }

    fn filter(&mut self) -> String {
        let n = [0, 0, 1, 1, 1, 2, 3][self.rng.below(7)];
        let nodes: Vec<String> = (0..n).filter_map(|_| self.node()).collect();
        let mut all: Vec<String> = nodes.iter().map(|a| self.condition(a)).collect();
        let rels = self.single.len();
        if rels > 0 && self.chance(2) {
            let r = self.single[self.rng.below(rels)].clone();
            let at = self.rng.below(all.len() + 1);
            all.insert(at, self.rel_condition(&r));
        }
        if all.is_empty() {
            return String::new();
        }
        format!(" WHERE {}", all.join(" AND "))
    }

    fn reading(&mut self) -> String {
        match self.rng.below(10) {
            0 => {
                let items: Vec<String> = (0..3).map(|_| self.operand()).collect();
                let var = self.fresh();
                self.values.push(var.clone());
                format!("UNWIND [{}] AS {var} ", items.join(", "))
            }
            1 => {
                let page = self.rng.pick(&["", " LIMIT 2", " SKIP 1 LIMIT 3"]);
                format!("WITH *{page} ")
            }
            i => {
                let optional = if i == 2 { "OPTIONAL " } else { "" };
                let mut patterns = match self.chance(8) {
                    true => self.shortest(),
                    false => self.pattern(),
                };
                if self.chance(4) {
                    patterns += &format!(", {}", self.pattern());
                }
                let filter = self.filter();
                format!("{optional}MATCH {patterns}{filter} ")
            }
        }
    }

    fn writing(&mut self) -> String {
        // (What `MERGE` asks for cannot have a subquery.)
        let alone = std::mem::take(&mut self.alone);
        let checks = self.checks(true);
        self.alone = alone;
        if alone > 0 && self.chance(3) {
            return self.writing_alone(&checks);
        }
        let (x, y) = (self.operand(), self.operand());
        let (key, label) = (self.rng.pick(&KEYS), self.rng.pick(&LABELS));
        let bound = self.node();
        match (self.rng.below(12), bound) {
            (0 | 1, _) => {
                let var = self.fresh();
                self.nodes.push(var.clone());
                format!("CREATE ({var}{checks}) ")
            }
            (2, Some(a)) => format!("MERGE ({a})-[:T]->({checks}) "),
            (3, Some(a)) => format!("SET {a}.{key} = {x} "),
            (4, Some(a)) => format!("SET {a}:{label} "),
            (5, Some(a)) => format!("REMOVE {a}:{label} "),
            (6, Some(a)) => format!("REMOVE {a}.{key} "),
            (7, Some(a)) if self.chance(2) => format!("DETACH DELETE {a} "),
            (9, _) if !self.single.is_empty() => {
                let r = self.single[self.rng.below(self.single.len())].clone();
                match self.rng.below(3) {
                    0 => format!("REMOVE {r}.w "),
                    _ => format!("SET {r}.w = {x} "),
                }
            }
            (8, _) => {
                format!("FOREACH (i IN [{x}, {y}, 1] | MERGE (:{label} {{{key}: i}})) ")
            }
            _ => {
                let var = self.fresh();
                let set = match self.rng.below(4) {
                    0 => format!("ON CREATE SET {var}.{key} = {x} "),
                    1 => format!("ON MATCH SET {var}.{key} = {x} "),
                    _ => String::new(),
                };
                self.nodes.push(var.clone());
                format!("MERGE ({var}{checks}) {set}")
            }
        }
    }

    /// Clauses that change what the subqueries in them ask for.
    fn writing_alone(&mut self, checks: &str) -> String {
        let (key, label) = (self.rng.pick(&KEYS), self.rng.pick(&LABELS));
        let ((_, x), (is, y)) = (self.alone(1), self.alone(1));
        let var = self.fresh();
        match self.rng.below(6) {
            0 => format!("CREATE (:{label} {{{key}: {x}}})-[:T]->(:M {{x: {y}}}) "),
            1 => format!("FOREACH (i IN [{x}, 1, {y}] | CREATE (:{label} {{{key}: i, y: {x}}})) "),
            2 => format!(
                "FOREACH (i IN CASE WHEN {is} THEN [1, 2] ELSE [3] END | \
                 MERGE (m:{label} {{{key}: i}}) ON CREATE SET m.y = {x} ON MATCH SET m:M, m.x = {y}) "
            ),
            3 => match self.node() {
                Some(a) => format!("SET {a}.{key} = {x} SET {a}.y = {y}, {a}:{label} "),
                None => format!("CREATE (:{label}) CREATE (:M {{{key}: {y}}}) "),
            },
            i => {
                self.nodes.push(var.clone());
                let set = match i {
                    4 => format!("ON CREATE SET {var}.{key} = {x} ON MATCH SET {var}.{key} = {y}"),
                    _ => format!("ON MATCH SET {var}:{label}, {var}.{key} = {x}"),
                };
                format!("MERGE ({var}{checks}) {set} ")
            }
        }
    }

    fn end(&mut self) -> String {
        if self.nodes.is_empty() && self.values.is_empty() {
            return "RETURN count(*)".into();
        }
        let page = self
            .rng
            .pick(&["", "", " LIMIT 1", " LIMIT 4", " SKIP 2 LIMIT 5"]);
        format!("RETURN {}*{page}", self.rng.pick(&["", "", "DISTINCT "]))
    }

    /// A statement, which changes the graph if `writes` is set.
    fn statement(&mut self, writes: bool) -> String {
        self.nodes.clear();
        self.rels.clear();
        self.single.clear();
        self.values.clear();
        let mut out = String::new();
        if !writes || self.chance(2) {
            for i in 0..[1, 1, 2, 2, 3][self.rng.below(5)] {
                // Keeps the rows from multiplying.
                if i > 1 || i > 0 && self.chance(2) {
                    out += "WITH * LIMIT 3 ";
                }
                out += &self.reading();
            }
        }
        if writes {
            out += &self.writing();
            if self.chance(2) {
                out += "WITH * ";
                out += &self.reading();
            }
            if self.chance(3) {
                out += &self.writing();
            }
        }
        out + &self.end()
    }
}

/// A graph whose ID order is not the order in which its nodes came.
fn graph(rng: &mut Rng) -> Graph {
    let mut g = match rng.below(6) {
        0 => Graph::new_multi(true),
        i => Graph::new(i > 1),
    };
    let values = stored();
    let n = 3 + rng.below(6);
    for i in 0..n {
        let id = format!("n{}", (i * 5 + 3) % 14);
        let mut attrs: Vec<(&str, Value)> = Vec::new();
        for key in ["x", "y"] {
            if rng.below(4) > 0 {
                attrs.push((key, values[rng.below(values.len())].clone()));
            }
        }
        match rng.below(6) {
            0..3 => attrs.push(("label", rng.pick(&LABELS).into())),
            3 => attrs.push(("labels", Value::from(vec!["L".into(), "M".into()]))),
            4 => attrs.push(("label", Value::Int(1))),
            _ => {}
        }
        g.add_node_with_attrs(&id, attrs).unwrap();
    }
    let ids: Vec<Arc<str>> = g.commit("nodes").nodes();
    for _ in 0..n / 2 + rng.below(2 * n) {
        let (u, v) = (&ids[rng.below(n)], &ids[rng.below(n)]);
        if g.has_edge(u, v) {
            continue;
        }
        let mut attrs = vec![("type", Value::from(rng.pick(&["T", "S", "T", "S", "R"])))];
        if rng.below(12) == 0 {
            // No type, or one that is no name.
            attrs.clear();
            attrs.extend((rng.below(2) == 0).then(|| ("type", Value::Int(1))));
        }
        match rng.below(6) {
            0 | 1 => attrs.push(("w", Value::Int(1))),
            2 => attrs.push(("w", values[rng.below(values.len())].clone())),
            _ => {}
        }
        if g.is_multigraph() {
            g.add_parallel_edge(u, v, None, 1, attrs).unwrap();
        } else {
            g.add_edge_with_attrs(u, v, 1, attrs).unwrap();
        }
    }
    g
}

fn verify(g: &mut Graph) {
    let state = g.with_lookups(&[]);
    state.lookups.verify(&state, &g.lineage);
}

/// What a query gives with a limit of rows, or its error.
fn answer(s: &Snapshot, text: &str, params: &Params, max_rows: Option<u64>) -> String {
    match query_with(s, text, params, &QueryOptions { max_rows }) {
        Ok(r) => format!("{:?} {:?}", r.columns, r.rows),
        Err(e) => format!("{e:?}"),
    }
}

/// What a standing query gives, or its error.
fn standing_answer(s: &Snapshot, text: &str, params: &Params, max_rows: Option<u64>) -> String {
    let options = StandingOptions::new().with_max_rows(max_rows);
    match StandingQuery::build_with(s, text, params, options) {
        Ok(q) => {
            let r = q.result();
            format!("{:?} {:?}", r.columns, r.rows)
        }
        Err(e) => format!("{e:?}"),
    }
}

fn cases(default: u64) -> u64 {
    let cases = std::env::var("CHRONOGRAPH_LOOKUP_CASES").ok();
    let default = default / ONE_IN as u64;
    cases.map_or(default, |n| n.parse().expect("a number"))
}

#[test]
fn queries_with_lookups_answer_like_scans() {
    let params = params();
    let (mut rows, mut errors) = (0, 0);
    FOUND.set(0);
    for seed in 1..=cases(480) {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        // Each way has versions of its own, so that none reads what another one prepared.
        let versions: Vec<Snapshot> = WAYS
            .iter()
            .map(|_| graph(&mut Rng(rng.0)).commit("graph"))
            .collect();
        let mut writer = Writer {
            rng: Rng(rng.0 ^ 0xA5A5),
            nodes: Vec::new(),
            rels: Vec::new(),
            single: Vec::new(),
            values: Vec::new(),
            count: 0,
            alone: 0,
        };
        for i in 0..25 {
            writer.alone = if i % 3 == 0 { 6 } else { 0 };
            let text = writer.statement(false);
            // (What a limit counts is the same, too, whatever is looked up.)
            let limit = (i % 4 == 3).then(|| rng.below(80) as u64);
            let mut answers = WAYS.iter().zip(&versions).map(|(way, s)| {
                // A version without the dense adjacency that an earlier statement left.
                let s = if i % 5 == 0 { &s.without_history() } else { s };
                way.run(|| answer(s, &text, &params, limit))
            });
            let expected = answers.next().unwrap();
            // (What is not read compares nothing.)
            assert!(!expected.contains("Syntax"), "{text}: {expected}");
            for (way, answer) in WAYS[1..].iter().zip(answers) {
                assert_eq!(answer, expected, "seed {seed}, {way:?}, {limit:?}: {text}");
            }
            // A standing query has the same lookups, and reads the graph in another way.
            let standing = WAYS[2].run(|| standing_answer(&versions[2], &text, &params, limit));
            assert_eq!(
                standing, expected,
                "seed {seed}, standing, {limit:?}: {text}"
            );
            if expected.starts_with('[') {
                rows += usize::from(!expected.ends_with(" []"));
            } else {
                errors += 1;
            }
        }
        rng.below(2);
    }
    let found = FOUND.get();
    // (Three ways look nodes up.)
    assert!(
        rows > 2500 / ONE_IN && errors > 700 / ONE_IN && found > 10_000 / ONE_IN,
        "{rows} with rows, {errors} errors, {found} lookups"
    );
}

#[test]
fn statements_with_lookups_change_the_graph_like_scans() {
    let params = params();
    let (mut changed, mut errors) = (0, 0);
    FOUND.set(0);
    for seed in 1..=cases(400) {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        let start = graph(&mut Rng(rng.0));
        let state = rng.0;
        let mut workspaces: Vec<Graph> = WAYS.iter().map(|_| graph(&mut Rng(state))).collect();
        drop(start);
        let mut writer = Writer {
            rng: Rng(rng.0 ^ 0x5A5A),
            nodes: Vec::new(),
            rels: Vec::new(),
            single: Vec::new(),
            values: Vec::new(),
            count: 0,
            alone: 0,
        };
        for i in 0..12 {
            let writes = rng.below(5) > 0;
            writer.alone = if i % 3 == 0 { 6 } else { 0 };
            let text = writer.statement(writes);
            let mut answers = WAYS.iter().zip(&mut workspaces).map(|(way, g)| {
                let answer = way.run(|| execute(g, &text, &params));
                verify(g);
                match answer {
                    Ok(r) => format!("{:?} {:?} {:?}", r.columns, r.rows, r.counters),
                    Err(e) => format!("{e:?}"),
                }
            });
            let expected = answers.next().unwrap();
            // (What is not read compares nothing.)
            assert!(!expected.contains("Syntax"), "{text}: {expected}");
            for (way, answer) in WAYS[1..].iter().zip(answers) {
                assert_eq!(answer, expected, "seed {seed}, {way:?}: {text}");
            }
            if expected.starts_with('[') {
                changed += usize::from(writes);
            } else {
                errors += 1;
            }
            if i % 4 == 3 {
                // The workspace goes on from its version, or a branch of it does.
                let own = rng.below(2) == 0;
                let mut digests = Vec::new();
                for g in &mut workspaces {
                    let s = g.commit("step");
                    digests.push(s.content_digest());
                    if own {
                        *g = s.branch();
                    }
                }
                assert!(
                    digests.iter().all(|d| *d == digests[0]),
                    "seed {seed}: {text}"
                );
            }
        }
    }
    let found = FOUND.get();
    assert!(
        changed > 1500 / ONE_IN && errors > 500 / ONE_IN && found > 5000 / ONE_IN,
        "{changed} changes, {errors} errors, {found} lookups"
    );
}

/// The answer of a subquery that takes nothing from outside is kept while the graph stays as it is. It is that of the
/// same subquery with a condition that takes something from the row, which changes nothing but is asked for every row.
#[test]
fn kept_answers_are_those_of_every_row() {
    let params = params();
    let (mut changed, mut errors, mut asked) = (0, 0, 0);
    for seed in 1..=cases(200) {
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407));
        let state = rng.0;
        // (One graph for the subqueries that keep their answers, and one for the others.)
        let mut pairs = WAYS.map(|_| [0, 1].map(|_| graph(&mut Rng(state))));
        let mut writer = Writer {
            rng: Rng(rng.0 ^ 0x9696),
            nodes: Vec::new(),
            rels: Vec::new(),
            single: Vec::new(),
            values: Vec::new(),
            count: 0,
            alone: 3,
        };
        for i in 0..12 {
            let writes = rng.below(4) > 0;
            let union = rng.below(6) == 0;
            let parts = (0..1 + usize::from(union)).map(|_| {
                let rows = writer.rng.pick(&["[1]", "[1, 2]", "[1, 2, 3]"]);
                let part = writer.statement(writes);
                let part = match (union, part.rfind("RETURN")) {
                    (true, Some(end)) => format!("{}RETURN count(*) AS c", &part[..end]),
                    _ => part,
                };
                format!("UNWIND {rows} AS z {part}")
            });
            let parts: Vec<String> = parts.collect();
            let kept = parts.join(writer.rng.pick(&[" UNION ", " UNION ALL "]));
            // (Some keep an inner one's answer, or that of one beside it.)
            let places = kept.matches(OWN).count();
            let only = (rng.below(3) == 0 && places > 0).then(|| rng.below(places));
            let mut every = String::new();
            for (at, part) in kept.split(OWN).enumerate() {
                if at > 0 && only.is_none_or(|only| only == at - 1) {
                    every += "AND [z] IS NOT NULL";
                }
                every += part;
            }
            asked += usize::from(places > 0);
            let max_rows = (i % 4 == 3).then(|| rng.below(80) as u64);
            let options = QueryOptions { max_rows };
            for (way, [with, without]) in WAYS.iter().zip(&mut pairs) {
                let run = |g: &mut Graph, text: &str| {
                    let answer = way.run(|| super::super::execute_with(g, text, &params, &options));
                    match answer {
                        Ok(r) => format!("{:?} {:?} {:?}", r.columns, r.rows, r.counters),
                        Err(e) => format!("{e:?}"),
                    }
                };
                let (a, b) = (run(with, &kept), run(without, &every));
                // (What is not read compares nothing.)
                assert!(!a.contains("Syntax"), "{kept}: {a}");
                assert_eq!(a, b, "seed {seed}, {way:?}, {max_rows:?}: {kept}\n{every}");
                changed += usize::from(writes && a.starts_with('['));
                errors += usize::from(!a.starts_with('['));
                if writes {
                    continue;
                }
                let s = with.commit("step");
                let expected = way.run(|| answer(&s, &every, &params, max_rows));
                let explained = way.run(|| {
                    let options = ExplainOptions {
                        run: true,
                        max_rows,
                    };
                    explain_with(&s, &kept, &params, &options)
                });
                let queried = way.run(|| answer(&s, &kept, &params, max_rows));
                let standing = way.run(|| standing_answer(&s, &kept, &params, max_rows));
                for found in [queried, standing] {
                    assert_eq!(
                        found, expected,
                        "seed {seed}, {way:?}, {max_rows:?}: {kept}"
                    );
                }
                if let Err(e) = explained {
                    assert_eq!(format!("{e:?}"), expected, "seed {seed}, {way:?}: {kept}");
                } else {
                    assert!(expected.starts_with('['), "seed {seed}, {way:?}: {kept}");
                }
            }
            if i % 4 == 3 {
                let digests = pairs.each_mut().map(|pair| {
                    let versions = pair.each_mut().map(|g| g.commit("step"));
                    versions.map(|s| s.content_digest())
                });
                let first = &digests[0][0];
                let same = digests.iter().flatten().all(|d| d == first);
                assert!(same, "seed {seed}: {kept}");
            }
        }
    }
    assert!(
        changed > 2500 / ONE_IN && errors > 1000 / ONE_IN && asked > 1000 / ONE_IN,
        "{changed} changes, {errors} errors, {asked} statements with subqueries"
    );
}

/// What counts for `max_rows` does not depend on the indexes that earlier statements have left, nor on how the
/// start of a pattern is found: every trail and every path from it counts.
#[test]
fn a_row_limit_counts_the_same_whatever_is_looked_up() {
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..60).map(|i| format!("p{i:02}")).collect();
    g.add_nodes(&ids).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let next = &ids[(i + 1) % 60];
        g.add_edge_with_attrs(id, next, 1, [("type", "KNOWS".into())])
            .unwrap();
    }
    g.add_edge_with_attrs("p07", "p30", 1, [("type", "OWNS".into())])
        .unwrap();
    g.set_node_attr("p30", "label", "Shop").unwrap();
    for (text, paths) in [
        ("MATCH (a)-[*0..1]->(b)-[:OWNS]->(c) RETURN a, c", 121),
        ("MATCH (a)-[:KNOWS*1..3]->(b)-[:OWNS]->(c) RETURN a", 180),
        ("MATCH (a)-[*1..2]->(b:Shop) RETURN a", 123),
        (
            "MATCH shortestPath((a)-[r]->(b)) WHERE type(r) = 'OWNS' RETURN a",
            61,
        ),
        (
            "MATCH shortestPath((a)-[:OWNS|KNOWS*..2]->(b:Shop)) RETURN a",
            123,
        ),
        // Nobody else has a trail that begins like this.
        ("MATCH (a)-[:OWNS*1..2]->(b) RETURN a", 1),
    ] {
        for (limit, fits) in [(paths, true), (paths - 1, false)] {
            let options = QueryOptions {
                max_rows: Some(limit),
            };
            let run = |s: &Snapshot| query_with(s, text, &Params::new(), &options).is_ok();
            let s = g.commit("graph").without_history();
            assert_eq!(run(&s), fits, "{text}, {limit}");
            for other in [
                "MATCH ()-[:OWNS]->() RETURN count(*)",
                "MATCH ()-[:KNOWS]->() RETURN count(*)",
                "MATCH (n:Shop) RETURN n",
            ] {
                query(&s, other, &Params::new()).unwrap();
                assert_eq!(run(&s), fits, "{text}, {limit}, after {other}");
            }
        }
    }
}

/// Updates of standing queries use the same lookups, here at every node, whether that pays or not: also after a
/// change of a type, of a label or of what a pattern begins with.
#[test]
fn standing_queries_with_lookups_follow_changes() {
    let params = params();
    let (mut moved, mut rows) = (0, 0);
    for seed in 1..=cases(400) {
        let rng = Rng(seed.wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
        let mut g = graph(&mut Rng(rng.0));
        let mut writer = Writer {
            rng: Rng(rng.0 ^ 0x3C3C),
            nodes: Vec::new(),
            rels: Vec::new(),
            single: Vec::new(),
            values: Vec::new(),
            count: 0,
            alone: 0,
        };
        let texts: Vec<(String, Option<u64>)> = (0..10)
            .map(|i| {
                let limit = (i % 5 == 4).then(|| writer.rng.below(80) as u64);
                (writer.statement(false), limit)
            })
            .collect();
        let mut standing: Vec<Option<StandingQuery>> = texts.iter().map(|_| None).collect();
        for step in 0..8 {
            for _ in 0..writer.rng.below(4) {
                // (One that fails changes nothing.)
                let _ = execute(&mut g, &writer.statement(true), &params);
            }
            let s = g.commit("step");
            for ((text, limit), standing) in texts.iter().zip(&mut standing) {
                let expected = WAYS[0].run(|| answer(&s, text, &params, *limit));
                let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
                let next = WAYS[3].run(|| match &standing {
                    Some(q) => q.at(&s),
                    None => {
                        let options = options.with_max_rows(*limit);
                        StandingQuery::build_with(&s, text, &params, options)
                    }
                });
                let found = match &next {
                    Ok(q) => {
                        moved += usize::from(q.mode() == UpdateMode::Incremental);
                        let r = q.result();
                        rows += r.rows.len();
                        format!("{:?} {:?}", r.columns, r.rows)
                    }
                    Err(e) => format!("{e:?}"),
                };
                assert_eq!(
                    found, expected,
                    "seed {seed}, step {step}, {limit:?}: {text}"
                );
                *standing = next.ok();
            }
        }
    }
    assert!(
        moved > 2000 / ONE_IN && rows > 10_000 / ONE_IN,
        "{moved} updates, {rows} rows"
    );
}

/// Two lists are ordered by their first items that differ, whatever comes after them, so a node or a
/// relationship that no attribute holds does not keep an operand from being larger or smaller.
#[test]
fn ranges_of_lists_leave_none_out() {
    let params = params();
    let mut g = Graph::directed();
    for (i, x) in stored().into_iter().enumerate() {
        g.add_node_with_attrs(&format!("n{i:02}"), [("x", x)])
            .unwrap();
    }
    // So many others that a scan of all does not pay.
    for i in 0..300 {
        g.add_node(&format!("other{i}")).unwrap();
    }
    g.add_node("a").unwrap();
    g.add_edge("a", "other0", 1).unwrap();
    let s = g.commit("values");
    let text = |condition: &str| {
        format!("MATCH (a)-[r]->() WHERE id(a) = 'a' MATCH (b) WHERE {condition} RETURN b.x")
    };
    // By hand.
    for (condition, expected) in [
        ("b.x < [1, a]", "[], [0], [1]"),
        ("[1, a] > b.x", "[], [0], [1]"),
        ("b.x <= [1, r]", "[], [0], [1]"),
        ("b.x > [1, a]", "[2, NaN]"),
        ("[0, [a]] < b.x", "[1], [1, 2], [1, null], [2, NaN]"),
        ("[] < b.x < [1, {k: r}]", "[0], [1]"),
        ("b.x >= [[1], a]", "[[1, null], 2], [[2], null]"),
        ("b.x < [a]", "[]"),
        ("b.x <= []", "[]"),
        ("b.x < {k: a}", ""),
    ] {
        let rows = query(&s, &text(condition), &params).unwrap().rows;
        let found: Vec<String> = rows.iter().map(|row| row[0].to_string()).collect();
        assert_eq!(found.join(", "), expected, "{condition}");
    }
    let mut rows = 0;
    FOUND.set(0);
    for operand in [
        "[1, a]",
        "[1, r]",
        "[a, 1]",
        "[0, [a]]",
        "[2, {k: r}]",
        "[[1, a], 2]",
        "[[3], a]",
        "[a]",
        "[]",
        "[1]",
        "[1, 2]",
        "[1, null]",
        "[null]",
        "[$nan]",
        "[1, $nan]",
        "a",
        "r",
        "{k: a}",
        "{k: 1}",
        "null",
        "1",
        "$nan",
    ] {
        for op in ["<", "<=", ">", ">=", "=", "<>"] {
            for condition in [
                format!("b.x {op} {operand}"),
                format!("{operand} {op} b.x"),
                format!("b.x {op} {operand} AND b.x >= [0]"),
            ] {
                let text = text(&condition);
                SCAN.set(true);
                let expected = query(&s, &text, &params).unwrap().rows;
                SCAN.set(false);
                let found = query(&s, &text, &params).unwrap().rows;
                assert_eq!(found, expected, "{condition}");
                let found = execute(&mut s.branch(), &text, &params).unwrap().rows;
                assert_eq!(found, expected, "execute: {condition}");
                let found = StandingQuery::build(&s, &text, &params).unwrap().result();
                assert_eq!(found.rows, expected, "standing query: {condition}");
                rows += expected.len();
            }
        }
    }
    let found = FOUND.get();
    assert!(rows > 1000 && found > 1000, "{rows} rows, {found} lookups");
}

/// The rows of `text` and the number of nodes that its patterns tried.
fn tried(s: &Snapshot, text: &str) -> (usize, usize) {
    TRIED.with(|t| t.set(0));
    let rows = query(s, text, &params()).unwrap().rows.len();
    (rows, TRIED.with(Cell::get))
}

#[test]
fn lookups_try_only_what_they_find() {
    let n = 1000;
    let mut g = Graph::directed();
    for i in 0..n {
        let label = if i % 100 == 0 { "Rare" } else { "Common" };
        let attrs = [
            ("x", Value::Int(i)),
            ("name", Value::from(format!("name{i:03}"))),
            ("label", label.into()),
        ];
        g.add_node_with_attrs(&format!("n{i}"), attrs).unwrap();
    }
    for i in 0..n {
        let to = format!("n{}", (i + 1) % n);
        g.add_edge(&format!("n{i}"), &to, 1).unwrap();
    }
    let s = g.commit("ring");
    // (rows, nodes tried)
    for (text, expected) in [
        ("MATCH (a {x: 7}) RETURN a", (1, 1)),
        ("MATCH (a) WHERE a.x = 7 RETURN a", (1, 1)),
        ("MATCH (a) WHERE 7.0 = a.x RETURN a", (1, 1)),
        ("MATCH (a) WHERE a.x = 'seven' RETURN a", (0, 0)),
        ("MATCH (a) WHERE a.missing = 7 RETURN a", (0, 0)),
        ("MATCH (a) WHERE id(a) = 'n7' RETURN a", (1, 1)),
        (
            "MATCH (a) WHERE id(a) IN ['n7', 'n8', 'none'] RETURN a",
            (2, 2),
        ),
        ("MATCH (a) WHERE a.x IN [7, 8, 8.0, null] RETURN a", (2, 2)),
        ("MATCH (a) WHERE a.x IN range(0, 99) RETURN a", (100, 100)),
        ("MATCH (a)-->(b) WHERE b.x IN [7, 8] RETURN a", (2, 4)),
        // The rarest check counts again, and a list has to pay: to look for each of its items takes
        // longer than to ask few nodes, or all if it is long, whether they are in it.
        (
            "MATCH (a) WHERE a.x IN range(0, 99) AND a.x = 7 RETURN a",
            (1, 1),
        ),
        ("MATCH (a:Rare) WHERE a.x IN range(0, 99) RETURN a", (1, 10)),
        (
            "MATCH (a) WHERE a.x IN range(990, 5000) RETURN a",
            (10, 1000),
        ),
        (
            "MATCH (a) WHERE id(a) IN [i IN range(0, 499) | 'n' + i] RETURN a",
            (500, 1000),
        ),
        ("MATCH (a) WHERE a.x >= 990 RETURN a", (10, 10)),
        ("MATCH (a) WHERE 990 <= a.x < 995 RETURN a", (5, 5)),
        ("MATCH (a) WHERE a.x > 'text' RETURN a", (0, 0)),
        // Only lists are ordered with a list, and nothing is with a map.
        ("MATCH (a) WHERE a.x < [2000, a] RETURN a", (0, 1000)),
        ("MATCH (a) WHERE a.x < [2000] RETURN a", (0, 0)),
        ("MATCH (a) WHERE a.x < {k: 1} RETURN a", (0, 0)),
        (
            "MATCH (a) WHERE a.name STARTS WITH 'name99' RETURN a",
            (10, 10),
        ),
        ("MATCH (a:Rare) RETURN a", (10, 10)),
        ("MATCH (a) WHERE a:Rare RETURN a", (10, 10)),
        ("MATCH (a:Rare {x: 100}) RETURN a", (1, 1)),
        // The rarest check counts, wherever it is.
        ("MATCH (a:Common) WHERE a.x = 7 RETURN a", (1, 1)),
        ("MATCH (a:Common) WHERE a.x = 100 RETURN a", (0, 1)),
        // The start and its neighbor for each.
        ("MATCH (a {x: 7})-->(b) RETURN b", (1, 2)),
        // Back from the end of the pattern: again the start and its neighbor.
        ("MATCH (a)-->(b {x: 7}) RETURN a", (1, 2)),
        ("MATCH (a)-->()-->(b {x: 7}) RETURN a", (1, 3)),
        ("MATCH (a)<--(b {x: 7}) RETURN a", (1, 2)),
        ("MATCH (a:Common)-->(b {x: 7}) RETURN a", (1, 2)),
        ("MATCH (b {x: 7}) MATCH (a)-->(b) RETURN a", (1, 3)),
        ("MATCH (b {x: 7}), (a)-->(b) RETURN a", (1, 3)),
        // A check before it that no node fails with an error leaves the lookup alone.
        (
            "MATCH (a) WHERE outDegree(a) = 1 AND a.x = 7 RETURN a",
            (1, 1),
        ),
        // The operand comes from the row.
        ("UNWIND [7, 8, 9] AS x MATCH (a {x: x}) RETURN a", (3, 3)),
        (
            "MATCH (a {x: 7}) MATCH (b) WHERE b.x = a.x + 1 RETURN b",
            (1, 2),
        ),
        // A page and EXISTS need the first ones only.
        ("MATCH (a:Common) RETURN a LIMIT 1", (1, 1)),
        ("MATCH (a:Rare) RETURN a LIMIT 3", (3, 3)),
        (
            "MATCH (a {x: 7}) WHERE EXISTS { MATCH (b:Rare) } RETURN a",
            (1, 2),
        ),
        // The sides of an `OR` are one list.
        ("MATCH (a) WHERE a.x = 7 OR 8 = a.x RETURN a", (2, 2)),
        (
            "MATCH (a) WHERE a.x = 7 OR (a.x IN [8, 9] OR a.x = 8) OR a.x = 7 RETURN a",
            (3, 3),
        ),
        (
            "MATCH (a) WHERE id(a) = 'n7' OR id(a) IN ['n8', 'n9'] RETURN a",
            (3, 3),
        ),
        ("MATCH (a) WHERE a:Rare OR a:None:Common RETURN a", (10, 10)),
        (
            "MATCH (a) WHERE a.x = 7 OR a.name = 'name007' RETURN a",
            (1, 1000),
        ),
        ("MATCH (a) WHERE a.x = 7 OR a.x > 998 RETURN a", (2, 1000)),
        // Not a lookup, and one that would leave most nodes.
        ("MATCH (a) WHERE a.x + 0 = 7 RETURN a", (1, 1000)),
        ("MATCH (a) WHERE a.x >= 100 RETURN a", (900, 1000)),
    ] {
        assert_eq!(tried(&s, text), expected, "{text}");
    }
}

/// Relationships of a rare type are found by it, wherever a pattern stands, and hubs do not cost more.
#[test]
fn relationships_are_found_by_their_type() {
    let run = |n: i64| {
        let mut g = Graph::directed();
        for i in 0..n {
            g.add_node_with_attrs(&format!("n{i}"), [("x", Value::Int(i))])
                .unwrap();
        }
        for i in 0..n {
            let ty = if i == n / 2 { "RARE" } else { "KNOWS" };
            let to = format!("n{}", (i + 1) % n);
            g.add_edge_with_attrs(&format!("n{i}"), &to, 1, [("type", ty.into())])
                .unwrap();
            let (from, hub) = (format!("n{i}"), format!("n{}", n / 2));
            if !g.has_edge(&hub, &from) {
                g.add_edge_with_attrs(&hub, &from, 1, [("type", "KNOWS".into())])
                    .unwrap();
            }
        }
        g.commit("ring and hub")
    };
    let (small, large) = (run(500), run(1000));
    // (rows, nodes tried)
    for (text, expected) in [
        ("MATCH (a)-[:RARE]->(b) RETURN a, b", (1, 2)),
        ("MATCH ()-[r:RARE]->() RETURN count(r)", (1, 2)),
        ("MATCH (a)<-[:RARE]-(b) RETURN a, b", (1, 2)),
        ("MATCH (a)-[:RARE]-(b) RETURN a, b", (2, 4)),
        ("MATCH (a)-[:RARE|OTHER]->(b) RETURN a, b", (1, 2)),
        ("MATCH (a)-[:OTHER]->(b) RETURN a, b", (0, 0)),
        ("OPTIONAL MATCH (a)-[:OTHER]->(b) RETURN a, b", (1, 0)),
        ("RETURN EXISTS { (a)-[:RARE]->(b) }", (1, 2)),
        ("RETURN COUNT { (a)-[:RARE]->(b) }", (1, 2)),
        ("RETURN [(a)-[:RARE]->(b) | b.x]", (1, 2)),
        ("MATCH (a)-[:RARE*1..2]->(b) RETURN a, b", (1, 2)),
        ("MATCH (a)-[:RARE]->(b) RETURN a LIMIT 1", (1, 2)),
    ] {
        for s in [&small, &large] {
            assert_eq!(tried(s, text), expected, "{text}");
            TRIED.set(0);
            let rows = execute(&mut s.branch(), text, &params()).unwrap().rows;
            assert_eq!((rows.len(), TRIED.get()), expected, "execute: {text}");
        }
    }
    // An empty trail has no type, so every node starts one.
    let text = "MATCH (a)-[:RARE*0..1]->(b) RETURN count(*)";
    assert!(tried(&small, text).1 >= 500);
    for n in [&small, &large] {
        for text in [
            "MATCH (a)-[:RARE]->(b) RETURN a, b",
            "MATCH (a)-[:RARE*1..2]->(b) RETURN a, b",
        ] {
            let q = StandingQuery::build(n, text, &Params::new()).unwrap();
            assert!(q.stats().work < 20, "{text}: {}", q.stats().work);
        }
        // What a statement has written so far counts.
        let mut g = n.branch();
        let text = "MATCH (a {x: 1}), (b {x: 3}) CREATE (a)-[:RARE]->(b) \
                    WITH a MATCH (c)-[:RARE]->(d) RETURN c.x, d.x";
        TRIED.set(0);
        let rows = execute(&mut g, text, &Params::new()).unwrap().rows;
        assert_eq!((rows.len(), TRIED.get()), (2, 6));
        let text = "MATCH (a)-[r:RARE]->(b) DELETE r WITH count(*) AS n \
                    MATCH (c)-[:RARE]->(d) RETURN c";
        assert!(
            execute(&mut g, text, &Params::new())
                .unwrap()
                .rows
                .is_empty()
        );
        verify(&mut g);
    }
}

/// A graph with many relationships of one type at a node, two of another one there in each direction, and many
/// of that elsewhere.
fn hub_of_types(directed: bool) -> Snapshot {
    let mut g = Graph::new(directed);
    let mut add = |u: String, v: String, ty: &str, id: i64| {
        for n in [&u, &v] {
            if !g.has_node(n) {
                g.add_node(n).unwrap();
            }
        }
        let attrs = [("type", ty.into()), ("id", Value::Int(id))];
        g.add_edge_with_attrs(&u, &v, 1, attrs).unwrap();
    };
    for i in 0..3000 {
        let ty = if i % 1500 == 7 { "OWNS" } else { "KNOWS" };
        add("hub".into(), format!("to{i}"), ty, i);
        add(format!("from{i}"), "hub".into(), ty, 3000 + i);
    }
    for i in 0..1000 {
        add(format!("a{i}"), format!("b{i}"), "OWNS", 6000 + i);
    }
    g.commit("hub")
}

/// What each step of the first clause of `text` says about its lookup, and what it tried.
fn steps(s: &Snapshot, text: &str) -> Vec<(String, u64)> {
    let options = ExplainOptions {
        run: true,
        max_rows: None,
    };
    let plan = explain_with(s, text, &params(), &options).unwrap();
    let steps = plan.steps[0].steps.iter();
    steps
        .map(|step| (step.lookup.clone(), step.tried.unwrap()))
        .collect()
}

/// However common the type is elsewhere, and in each direction.
#[test]
fn the_relationships_of_a_node_are_found_by_their_type() {
    for directed in [true, false] {
        let s = hub_of_types(directed);
        // (A statement that stands at a node does not make the index for that.)
        query(&s, "MATCH ()-[:OWNS]->() RETURN count(*)", &params()).unwrap();
        for (pattern, count) in [
            ("-[r:OWNS]->", 2),
            ("<-[r:OWNS]-", 2),
            ("-[r:OWNS]-", 4),
            ("-[r:OWNS|NONE|OWNS]->", 2),
            ("-[r:NONE]-", 0),
        ] {
            let count = if directed || count == 0 { count } else { 4 };
            let text = format!("MATCH (a){pattern}(b) WHERE id(a) = 'hub' RETURN b");
            assert_eq!(query(&s, &text, &params()).unwrap().rows.len(), count);
            assert_eq!(steps(&s, &text)[1].1, count as u64, "{directed}: {text}");
        }
        // More than a lookup is worth.
        let text = "MATCH (a)-[:KNOWS]->(b) WHERE id(a) = 'hub' RETURN b";
        let (lookup, tried) = steps(&s, text).remove(1);
        assert_eq!(
            (lookup.as_str(), tried),
            ("neighbors of a", if directed { 3000 } else { 6000 })
        );
    }
}

/// A type that a condition names is as good as one in the pattern, but only if no condition before it can raise an
/// error.
#[test]
fn types_in_conditions_are_looked_up() {
    let mut g = Graph::directed();
    for i in 0..1000 {
        g.add_node(&format!("n{i:03}")).unwrap();
    }
    for i in 0..1000 {
        let (u, v) = (format!("n{i:03}"), format!("n{:03}", (i + 1) % 1000));
        let ty = if i == 500 { "S" } else { "KNOWS" };
        g.add_edge_with_attrs(&u, &v, 1, [("type", ty.into())])
            .unwrap();
    }
    let s = g.commit("ring");
    // (rows, nodes tried)
    for (text, expected) in [
        ("MATCH (a)-[r]->(b) WHERE type(r) = 'S' RETURN a, b", (1, 2)),
        ("MATCH (a)-[r]->(b) WHERE 'S' = type(r) RETURN a, b", (1, 2)),
        ("MATCH (a)-[r]->(b) WHERE r:S RETURN a, b", (1, 2)),
        (
            "MATCH (a)-[r]->(b) WHERE type(r) IN $types RETURN a, b",
            (1, 2),
        ),
        (
            "MATCH (a)-[r]->(b) WHERE type(r) IN ['S', 'T'] RETURN a, b",
            (1, 2),
        ),
        (
            "MATCH (a)-[r]->(b) WHERE type(r) = 'S' OR r:T RETURN a, b",
            (1, 2),
        ),
        (
            "MATCH (a)-[r:KNOWS|S]->(b) WHERE type(r) = 'S' RETURN a, b",
            (1, 2),
        ),
        (
            "MATCH (a)-[r]->(b) WHERE type(r) = null RETURN a, b",
            (0, 0),
        ),
        ("MATCH (a)-[r]->(b) WHERE type(r) = 'T' RETURN a, b", (0, 0)),
        (
            "MATCH (a)-[r]->(b) WHERE a.x IS NULL AND type(r) = 'S' RETURN a, b",
            (1, 2),
        ),
    ] {
        assert_eq!(tried(&s, text), expected, "{text}");
        let matched = steps(&s, text);
        assert!(matched[1].1 <= 1, "{text}: {matched:?}");
    }
    for text in [
        "MATCH (a)-[r]->(b) WHERE id(b) + r.none IS NULL AND type(r) = 'S' RETURN a, b",
        "MATCH (a)-[r]->(b) WHERE 1 / 0 = 1 AND type(r) = 'S' RETURN a, b",
        "MATCH (a)-[r*1..2]->(b) WHERE type(r) = 'S' RETURN a, b",
    ] {
        let found = answer(&s, text, &params(), None);
        assert_eq!(
            found,
            WAYS[0].run(|| answer(&s, text, &params(), None)),
            "{text}"
        );
    }
    let error = "MATCH (a)-[r]->(b) WHERE 1 / 0 = 1 AND type(r) = 'NONE' RETURN a, b";
    assert!(query(&s, error, &params()).is_err());
}

#[test]
fn relationships_are_found_by_any_attribute() {
    let s = hub_of_types(true);
    // (rows, nodes tried)
    for (text, expected) in [
        ("MATCH (a)-[r {id: 7}]->(b) RETURN a, b", (1, 2)),
        ("MATCH ()-[r]->() WHERE r.id = 6007 RETURN r", (1, 2)),
        ("MATCH (a)-[r]->(b) WHERE 6100 = r.id RETURN r", (1, 2)),
        ("MATCH (a)-[r {id: 6100}]-(b) RETURN r", (2, 4)),
        (
            "MATCH ()-[r]->() WHERE r.id IN [6100, 6200, 9999] RETURN r",
            (2, 4),
        ),
        ("MATCH ()-[r]->() WHERE r.id > 6997 RETURN r", (2, 4)),
        (
            "MATCH ()-[r]->() WHERE 6101 < r.id <= 6103 RETURN r",
            (2, 4),
        ),
        (
            "MATCH ()-[r]->() WHERE r.type STARTS WITH 'X' RETURN r",
            (0, 0),
        ),
        ("MATCH ()-[r]->() WHERE r.id = null RETURN r", (0, 0)),
    ] {
        assert_eq!(tried(&s, text), expected, "{text}");
    }
    // The weight is no attribute.
    let mut g = s.branch();
    let text = "MATCH (a {none: 1}) MERGE (a)-[:T {weight: 2}]->(b)";
    execute(&mut g, text, &params()).unwrap();
    let text = "MATCH ()-[r]->() WHERE r.weight = 1 RETURN count(*)";
    let (found, all) = (
        answer(&s, text, &params(), None),
        WAYS[0].run(|| answer(&s, text, &params(), None)),
    );
    assert_eq!(found, all);
}

/// Who wants a few rows does not wait for an index of all relationships, unless they do not come soon. Then
/// the statement starts over with it, and tries no more than about twice what it would have with the index
/// from the start on.
#[test]
fn a_page_gets_an_index_of_types_only_if_it_is_not_full_soon() {
    use crate::lookup::probes::take;
    let n: usize = 1000;
    let graph = || {
        let mut g = Graph::directed();
        for i in 0..n {
            g.add_node_with_attrs(&format!("n{i:04}"), [("x", Value::from(i as i64))])
                .unwrap();
        }
        for i in 0..n {
            for k in [1, 7, 31] {
                let ty = if (i, k) == (n - 2, 7) {
                    "RARE"
                } else {
                    "KNOWS"
                };
                let to = format!("n{:04}", (i + k) % n);
                g.add_edge_with_attrs(&format!("n{i:04}"), &to, 1, [("type", ty.into())])
                    .unwrap();
            }
        }
        g.commit("people")
    };
    let pages = [
        ("MATCH (a)-[:KNOWS]->(b) RETURN a, b LIMIT 1", 1),
        (
            "MATCH (a)-[:KNOWS]->()-[:KNOWS]->(b) RETURN a, b LIMIT 3",
            3,
        ),
        ("RETURN EXISTS { (a)-[:KNOWS]->(b) } AS some", 1),
    ];
    for (text, count) in pages {
        let s = graph();
        take();
        let (rows, tried) = tried(&s, text);
        assert!(rows == count && tried < 10, "{text}: {tried}");
        execute(&mut s.branch(), text, &params()).unwrap();
        assert_eq!(take(), (0, 0), "{text}");
        assert!(s.lookups().is_empty());
    }
    let whole = n + 2 * 3 * n;
    // Nothing of the type comes soon, but one pass over everything is not worth an index. Two are. (The first
    // one starts over on the dense adjacency.)
    let last = "MATCH (a)-[:RARE]->(b) RETURN a.x LIMIT 1";
    let s = graph();
    let passes = [0; 3].map(|_| tried(&s, last));
    assert!((n + 1..3 * n / 2).contains(&passes[0].1), "{passes:?}");
    assert_eq!(passes[1..], [(1, n), (1, 2)]);
    assert!(!s.lookups().is_empty());
    let mut w = graph().branch();
    let passes = [0; 3].map(|_| {
        TRIED.set(0);
        execute(&mut w, last, &params()).unwrap();
        TRIED.get()
    });
    assert!(passes[1] >= n && passes[2] == 2, "{passes:?}");
    // A subquery that every row asks makes many passes, so the statement starts over.
    let each = "MATCH (x) WHERE x.x < 50 AND EXISTS { MATCH (a)-[:RARE]->(b) WHERE b.x + 0 = x.x } RETURN x.x";
    for text in [
        each,
        "MATCH (x) WHERE x.x < 50 RETURN EXISTS { (a)-[:NONE]->(b) WHERE b <> x }",
    ] {
        let s = graph();
        take();
        let (_, tried) = tried(&s, text);
        assert!(tried < whole + 500, "{text}: {tried} of {}", 50 * n);
        assert_eq!(take().0, 2, "the types, and the values of x");
        execute(&mut graph().branch(), text, &params()).unwrap();
        assert_eq!(take().0, 2);
    }
    // One that takes nothing from the row is asked once, and that is one pass.
    let once = "MATCH (x) WHERE x.x < 50 RETURN EXISTS { (a)-[:NONE]->(b) }";
    let s = graph();
    take();
    let (_, tried) = tried(&s, once);
    assert!(tried < 2 * n, "{once}: {tried}");
    assert_eq!(take().0, 1, "the values of x");
    // The plan says so, and takes nothing with it.
    let s = graph();
    let plan = |run| {
        let options = ExplainOptions {
            run,
            max_rows: None,
        };
        let plan = explain_with(&s, last, &params(), &options).unwrap();
        let start = &plan.steps[0].steps[0];
        (start.access.unwrap(), start.lookup.clone(), start.tried)
    };
    let later = "all nodes (or by the types of the relationships, if that takes long)";
    assert_eq!(plan(false), ("all nodes", later.to_owned(), None));
    for _ in 0..3 {
        assert_eq!(
            plan(true),
            ("all nodes", later.to_owned(), Some(n as u64 - 1))
        );
    }
    query(&s, "MATCH (a)-[:RARE]->(b) RETURN a", &params()).unwrap();
    assert_eq!(plan(true), ("type", "type RARE".to_owned(), Some(1)));
    // A standing query looks for all rows, whatever page it gives.
    for text in [last, "MATCH (a) WHERE a.x > 990 RETURN a.x LIMIT 1"] {
        let q = StandingQuery::build(&graph(), text, &Params::new()).unwrap();
        assert!(q.stats().work < 30, "{text}: {}", q.stats().work);
    }
}

/// The way back that begins with the fewest nodes can lead through one that everybody is connected to. Then
/// another one is taken, so to ask for more of a node costs no more.
#[test]
fn a_way_back_through_a_hub_gives_way_to_another_one() {
    let run = |n: usize| {
        let mut g = Graph::directed();
        let company = [("label", "Company".into()), ("name", "ACME".into())];
        g.add_node_with_attrs("hub", company).unwrap();
        g.add_node("yard").unwrap();
        for i in 0..n {
            let k = Value::from((i % (n / 5)) as i64);
            g.add_node_with_attrs(&format!("p{i:04}"), [("k", k)])
                .unwrap();
        }
        for i in 0..n {
            let person = format!("p{i:04}");
            let ty = if i < 2 { "OWNS" } else { "WORKS_AT" };
            g.add_edge_with_attrs(&person, "hub", 1, [("type", ty.into())])
                .unwrap();
            let next = format!("p{:04}", (i + 7) % n);
            g.add_edge_with_attrs(&person, &next, 1, [("type", "KNOWS".into())])
                .unwrap();
        }
        g.add_edge_with_attrs("hub", "yard", 1, [("type", "RENTS".into())])
            .unwrap();
        g.commit("company")
    };
    let sizes = [run(500), run(1000)];
    // (rows, nodes tried)
    for (text, expected) in [
        ("MATCH (a)-[:OWNS]->(b) RETURN a, b", (2, 4)),
        ("MATCH (a)-[:OWNS]->(b:Company) RETURN a, b", (2, 4)),
        ("MATCH (a)-[:OWNS]->(b {name: 'ACME'}) RETURN a, b", (2, 4)),
        (
            "MATCH (a)-[:OWNS]->(b) WHERE id(b) = 'hub' RETURN a, b",
            (2, 4),
        ),
        (
            "MATCH (b:Company) MATCH (a)-[:OWNS]->(b) RETURN a, b",
            (2, 5),
        ),
        // The one relationship begins at the hub, but few know somebody with this value.
        (
            "MATCH (a)-[:KNOWS|WORKS_AT]->(b {k: 20})-[:RENTS]->(c) RETURN a, c",
            (0, 15),
        ),
        // Nobody knows the hub, and the index says so.
        (
            "MATCH (a)-[:KNOWS]->(b {k: 20})-[:RENTS]->(c) RETURN a, c",
            (0, 0),
        ),
    ] {
        for s in &sizes {
            assert_eq!(tried(s, text), expected, "{text}");
        }
    }
}

/// A statement that stands at a node with many relationships does not make the index of types for that, but the
/// index is there once it would have paid.
#[test]
fn types_at_a_known_hub_get_an_index_once_that_pays() {
    let graph = || {
        let mut g = Graph::directed();
        g.add_node("hub").unwrap();
        for i in 0..1000 {
            let n = format!("n{i}");
            g.add_node(&n).unwrap();
            let ty = if i == 500 { "OWNS" } else { "WORKS_AT" };
            g.add_edge_with_attrs(&n, "hub", 1, [("type", ty.into())])
                .unwrap();
        }
        g.commit("hub")
    };
    let text = "MATCH (b)<-[:OWNS]-(a) WHERE id(b) = 'hub' RETURN a";
    let (s, twin) = (graph(), graph());
    let ask = || {
        READ.set(0);
        assert_eq!(query(&s, text, &params()).unwrap().rows.len(), 1);
        READ.get()
    };
    let read: Vec<usize> = (0..5).map(|_| ask()).collect();
    assert!(read[0] >= 1000 && read[4] < 10, "{read:?}");
    // It stays with the lineage, and other graphs know nothing of it.
    let next = s.branch().commit("next");
    READ.set(0);
    query(&next, text, &params()).unwrap();
    assert!(READ.get() < 10);
    READ.set(0);
    query(&twin, text, &params()).unwrap();
    assert!(READ.get() >= 1000);
}

/// The nodes of a range or a prefix have to be sorted, those of one label or value do not.
#[test]
fn a_lookup_counts_by_what_it_takes() {
    let mut g = Graph::directed();
    for i in 0..100 {
        let some = i % 10 < 3;
        let attrs = [
            ("label", if some { "B" } else { "A" }.into()),
            ("k", some.into()),
            ("x", Value::Int(i)),
            (
                "s",
                Value::from(format!("{}{i}", if i < 26 { "p" } else { "q" })),
            ),
        ];
        g.add_node_with_attrs(&format!("n{i:02}"), attrs).unwrap();
    }
    for i in 0..3 {
        let labels = Value::from(vec!["C".into(), "D".into()]);
        g.add_node_with_attrs(&format!("two{i}"), [("labels", labels)])
            .unwrap();
    }
    let s = g.commit("graph");
    for (text, expected) in [
        ("MATCH (n) WHERE n:C OR n:D RETURN n", (3, 3)),
        ("MATCH (n:B) WHERE n.x >= 74 RETURN n", (6, 30)),
        ("MATCH (n:B) WHERE n.s STARTS WITH 'p' RETURN n", (9, 30)),
        ("MATCH (n {k: true}) WHERE n.x >= 74 RETURN n", (6, 30)),
        ("MATCH (n:B) WHERE n.x IN range(0, 25) RETURN n", (9, 30)),
        ("MATCH (n:B) WHERE n.x >= 93 RETURN n", (0, 7)),
        ("MATCH (n) WHERE n.x >= 75 RETURN n", (25, 25)),
        ("MATCH (n) WHERE n.x >= 74 RETURN n", (26, 103)),
    ] {
        assert_eq!(tried(&s, text), expected, "{text}");
    }
}

/// A relationship between nodes that are found already, or one that is bound itself, is looked up.
#[test]
fn a_relationship_between_bound_nodes_is_not_searched_for() {
    let mut g = Graph::directed();
    g.add_node_with_attrs("h", [("label", "Hub".into())])
        .unwrap();
    for k in 0..100 {
        let attrs = [("label", "N".into()), ("k", Value::Int(k))];
        g.add_node_with_attrs(&format!("n{k}"), attrs).unwrap();
        g.add_edge_with_attrs("h", &format!("n{k}"), 1, [("type", "R".into())])
            .unwrap();
    }
    let s = g.commit("graph");
    let ends = "MATCH (h:Hub), (n:N {k: 5})";
    for (text, expected) in [
        (format!("{ends} MATCH (h)-[:R]->(n) RETURN n"), (1, 4)),
        (format!("{ends} MATCH (n)<-[:R]-(h) RETURN n"), (1, 4)),
        (format!("{ends} MATCH (h)-[:R]-(n) RETURN n"), (1, 4)),
        (format!("{ends} MATCH (n)-[:R]->(h) RETURN n"), (0, 3)),
        (
            format!("{ends} WHERE EXISTS {{ (h)-[:R]->(n) }} RETURN n"),
            (1, 4),
        ),
        (
            format!("{ends} MATCH (h)-[r:R]->(n) WITH r MATCH (a)-[r]->(b) RETURN b"),
            (1, 6),
        ),
        (
            format!("{ends} MATCH (h)-[r:R]->(n) WITH r MATCH (a)-[r]-(b) RETURN b"),
            (2, 8),
        ),
    ] {
        assert_eq!(tried(&s, &text), expected, "{text}");
    }
    TRIED.set(0);
    let merge = format!("{ends} MERGE (h)-[:R]->(n) RETURN n");
    let out = execute(&mut s.branch(), &merge, &Params::new()).unwrap();
    assert_eq!((out.rows.len(), TRIED.get()), (1, 4));
    // Every relationship is still compared if that can fail.
    let fails = format!("{ends} MATCH (n)<-[:R]-(h) MATCH (h)-[:R {{x: 1 / 0}}]->(n) RETURN n");
    assert!(query(&s, &fails, &Params::new()).is_err());
}

/// A null that a pattern uses again has no match, so nothing is searched for one.
#[test]
fn a_pattern_with_a_null_is_not_searched() {
    let mut g = Graph::directed();
    g.add_node("h").unwrap();
    for k in 0..100 {
        g.add_node(&format!("n{k}")).unwrap();
        g.add_edge("h", &format!("n{k}"), 1).unwrap();
    }
    let s = g.commit("graph");
    let null = "MATCH (h) WHERE id(h) = 'h' \
                OPTIONAL MATCH (x)-[r:NONE]->(y)-[t:NONE*]->() WITH h, r, y, t";
    for pattern in [
        "(h)-->(y)",
        "(h)-[r]->()",
        "(h)-[*1..2]->(y)",
        "(h)-[t*]->()",
        "(h)-[:A|B]-(y {x: 1})",
    ] {
        let text = format!("{null} MATCH {pattern} RETURN h");
        assert_eq!(tried(&s, &text), (0, 2), "{text}");
        let q = StandingQuery::build(&s, &text, &Params::new()).unwrap();
        assert!(q.result().rows.is_empty() && q.stats().work < 20, "{text}");
        assert!(q.stats().work > 0);
        // Every trail counts for the limit, whatever its end is.
        let options = QueryOptions { max_rows: Some(50) };
        let limited = query_with(&s, &text, &Params::new(), &options);
        assert_eq!(limited.is_err(), pattern.contains('*'), "{text}");
    }
    // Every relationship is still compared if that can fail.
    for pattern in ["(h)-[{x: 1 / 0}]->(y)", "(h)-->(y {x: 1 / 0})"] {
        let text = format!("{null} MATCH {pattern} RETURN h");
        assert!(query(&s, &text, &Params::new()).is_err(), "{text}");
        assert!(StandingQuery::build(&s, &text, &Params::new()).is_err());
    }
}

/// `IN` against what defines it, a comparison with each item: as a row for each, and as a quantifier.
#[test]
fn the_first_rows_of_a_new_version_do_not_wait_for_the_others() {
    let mut g = Graph::directed();
    g.add_node_with_attrs("hub", [("hub", Value::Bool(true))])
        .unwrap();
    for i in 0..1000 {
        let id = format!("n{i:03}");
        g.add_node(&id).unwrap();
        g.add_edge("hub", &id, 1).unwrap();
    }
    let first = |s: &Snapshot, text: &str| {
        take(&HANDLES_ORDERED);
        READ.set(0);
        let rows = query(s, text, &Params::new()).unwrap().rows;
        let row: Vec<_> = rows[0].iter().map(|x| format!("{x:?}")).collect();
        (row.join(" "), take(&HANDLES_ORDERED), READ.get())
    };
    let s = g.commit("hub");
    assert_eq!(first(&s, "MATCH (n) RETURN id(n) LIMIT 1").1, 1001);
    g.add_node("a").unwrap();
    g.add_edge("hub", "a", 1).unwrap();
    g.remove_node("n000").unwrap();
    let s = g.commit("one more, one less");
    let page = |text: &str| first(&s, text);
    let id = |id: &str| {
        format!(
            "{:?}",
            query(&s, &format!("RETURN '{id}'"), &Params::new())
                .unwrap()
                .rows[0][0]
        )
    };
    assert_eq!(page("MATCH (n) RETURN id(n) LIMIT 1"), (id("a"), 1, 0));
    assert_eq!(
        page("MATCH (n) RETURN id(n) SKIP 2 LIMIT 1"),
        (id("n001"), 1, 0)
    );
    let hub = "MATCH (h {hub: true})";
    assert_eq!(page(&format!("{hub}-->(n) RETURN id(n) LIMIT 1")).2, 1);
    let exists = format!("{hub} WHERE EXISTS {{ (h)-->() }} RETURN id(h)");
    assert_eq!(page(&exists).2, 1);

    // A degree is counted without the list, also after changes.
    READ.set(0);
    let text = "MATCH (h {hub: true}) MATCH (h)-[r]->(a {x: 1}) DELETE r \
                CREATE (h)-[:R]->(), (h)-[:R]->(h) CREATE (h)-[:R]->(a) \
                RETURN [out_degree(h), in_degree(h), degree(h), in_degree(a), degree(a)]";
    let at = |g: &mut Graph| {
        let rows = execute(g, text, &Params::new()).unwrap().rows;
        format!("{:?}", rows[0][0])
    };
    g.set_node_attr("n001", "x", Value::Int(1)).unwrap();
    let mut back = Graph::undirected();
    back.add_node("h").unwrap();
    for id in ["a", "b", "c"] {
        back.add_node(id).unwrap();
        back.add_edge("h", id, 1).unwrap();
    }
    back.set_node_attr("h", "hub", Value::Bool(true)).unwrap();
    back.set_node_attr("a", "x", Value::Int(1)).unwrap();
    let numbers = |of: [i64; 5]| {
        let rows = query(&s, &format!("RETURN {of:?}"), &Params::new())
            .unwrap()
            .rows;
        format!("{:?}", rows[0][0])
    };
    assert_eq!(at(&mut g), numbers([1002, 1, 1003, 1, 1]));
    assert_eq!(at(&mut back), numbers([5, 5, 5, 1, 1]));
}

#[test]
fn a_list_finds_what_its_items_find() {
    let values = stored();
    let items = [stored(), vec![Value::Null]].concat();
    let ids: Vec<Value> = (0..14).map(|i| format!("n{i}").into()).collect();
    let mut rows = 0;
    FOUND.set(0);
    for seed in 1..=cases(400) {
        let mut rng = Rng(seed.wrapping_mul(0x9FB2_1C65_1E98_DF25));
        let mut g = graph(&mut rng);
        let s = g.commit("graph");
        let mut some = |from: &[Value]| {
            let n = [0, 1, 1, 2, 5, 12][rng.below(6)];
            Value::from(
                (0..n)
                    .map(|_| from[rng.below(from.len())].clone())
                    .collect::<Vec<_>>(),
            )
        };
        let params = Params::from([
            ("l".to_owned(), some(&items)),
            ("ids".to_owned(), some(&ids)),
        ]);
        // The next version, with other values.
        for id in ["n3", "n8"] {
            g.set_node_attr(id, "x", values[rng.below(values.len())].clone())
                .unwrap();
        }
        let next = g.commit("next");
        for (text, meaning) in [
            (
                "MATCH (a) WHERE a.x IN $l RETURN id(a) AS a",
                "UNWIND $l AS i MATCH (a) WHERE a.x = i RETURN DISTINCT id(a) AS a ORDER BY a",
            ),
            (
                "MATCH (a) WHERE id(a) IN $ids RETURN id(a) AS a",
                "UNWIND $ids AS i MATCH (a) WHERE id(a) = i RETURN DISTINCT id(a) AS a ORDER BY a",
            ),
            (
                "MATCH (a) RETURN a.x IN $l AS found",
                "MATCH (a) RETURN any(i IN $l WHERE a.x = i) AS found",
            ),
            (
                "WITH $l AS l MATCH (a) RETURN a.x IN l AS found",
                "MATCH (a) RETURN any(i IN $l WHERE a.x = i) AS found",
            ),
            (
                "WITH $l AS l MATCH (a) WHERE a.x IN l RETURN id(a) AS a",
                "MATCH (a) WHERE any(i IN $l WHERE a.x = i) RETURN id(a) AS a",
            ),
            (
                "MATCH (a) WHERE NOT a.x IN $l RETURN id(a) AS a",
                "MATCH (a) WHERE none(i IN $l WHERE a.x = i) RETURN id(a) AS a",
            ),
            (
                "MATCH (a)-->(b) WHERE b.x IN $l AND NOT id(a) IN $ids RETURN a, b",
                "MATCH (a)-->(b) WHERE any(i IN $l WHERE b.x = i) \
                 AND none(i IN $ids WHERE id(a) = i) RETURN a, b",
            ),
        ] {
            let [expected, then] = [&s, &next].map(|s| query(s, meaning, &params).unwrap());
            for eager in [false, true] {
                EAGER.set(eager);
                let what = format!("seed {seed}, eager {eager}, {params:?}: {text}");
                let standing = StandingQuery::build(&s, text, &params).unwrap();
                let found = [
                    query(&s, text, &params).unwrap().rows,
                    execute(&mut s.branch(), text, &params).unwrap().rows,
                    standing.result().rows,
                ];
                assert!(found.iter().all(|f| *f == expected.rows), "{what}");
                let moved = standing.at(&next).unwrap().result().rows;
                assert_eq!(moved, then.rows, "the next version, {what}");
                rows += expected.rows.len();
            }
            EAGER.set(false);
        }
    }
    let found = FOUND.get();
    assert!(
        rows > 9000 / ONE_IN && found > 3000 / ONE_IN,
        "{rows} rows, {found} lookups"
    );
}

/// A list that is the same for every row is gone through once, however many rows ask for it, and once
/// for all versions of a standing query. One from an earlier clause is gone through twice.
#[test]
fn lists_are_gone_through_once() {
    let mut g = Graph::directed();
    for i in 0..400 {
        let attrs = [("k", Value::Int(i)), ("label", "L".into())];
        g.add_node_with_attrs(&format!("n{i:03}"), attrs).unwrap();
    }
    let s = g.commit("nodes");
    g.set_node_attr("n007", "k", 8).unwrap();
    g.set_node_attr("n008", "k", 7).unwrap();
    let next = g.commit("next");
    g.set_node_attr("n009", "k", 200).unwrap();
    let last = g.commit("last");
    let even = |f: fn(i64) -> Value| Value::from((0..400).step_by(2).map(f).collect::<Vec<_>>());
    let params = Params::from([
        ("ids".to_owned(), even(|i| format!("n{i:03}").into())),
        ("ks".to_owned(), even(Value::Int)),
        (
            "pairs".to_owned(),
            even(|i| Value::from(vec![Value::Int(i), "L".into()])),
        ),
    ]);
    // The rows, and the items of the list.
    let fixed = [
        ("MATCH (a) WHERE id(a) IN $ids RETURN a", 200, 200),
        ("MATCH (a) WHERE a.k IN $ks RETURN a", 200, 200),
        ("MATCH (a) WHERE NOT a.k IN $ks RETURN a", 200, 200),
        (
            "MATCH (a) WHERE a.k IN $ks + [1, 3, null] RETURN a",
            202,
            203,
        ),
        (
            "MATCH (a) WHERE a.k IN [i IN range(0, 399) WHERE i % 5 = 0] RETURN a",
            80,
            80,
        ),
        ("MATCH (a) WHERE [a.k, 'L'] IN $pairs RETURN a", 200, 200),
        ("MATCH (a) RETURN a, a.k IN $ks AS even", 400, 200),
        ("MATCH (a) RETURN a.k IN $ks AS even, count(*)", 2, 200),
        (
            "MATCH (a) WITH a ORDER BY a.k IN $ks, a.k LIMIT 9 RETURN a",
            9,
            200,
        ),
        (
            "MATCH (a) WHERE EXISTS { MATCH (b) WHERE b.k = a.k AND a.k IN $ks } RETURN a",
            200,
            200,
        ),
    ];
    // Of the rows that share a list, the first one goes through it and the second one makes the set.
    let shared = [
        (
            "WITH $ks AS ks MATCH (a) WHERE a.k IN ks RETURN a",
            200,
            200,
        ),
        (
            "MATCH (a) WITH a, $ks AS ks WHERE NOT a.k IN ks RETURN a",
            200,
            200,
        ),
        (
            "MATCH (b) WHERE b.k % 2 = 0 WITH collect(b) AS bs MATCH (a) WHERE NOT a IN bs RETURN a",
            200,
            200,
        ),
        (
            "UNWIND [$ks, $ks + 1] AS ks MATCH (a) WHERE a.k IN ks RETURN a",
            401,
            401,
        ),
    ];
    let cases = fixed.map(|case| (case, 1)).into_iter();
    for ((text, rows, items), times) in cases.chain(shared.map(|case| (case, 2))) {
        let walked = |f: &dyn Fn() -> Vec<Vec<Value>>| {
            WALKED.set(0);
            let rows = f();
            (rows, WALKED.get())
        };
        let ask = |s: &Snapshot| query(s, text, &params).unwrap().rows;
        // By the letter: every node, and every item for each.
        SCAN.set(true);
        WALK.set(true);
        let (expected, all) = walked(&|| ask(&s));
        let then = ask(&last);
        SCAN.set(false);
        WALK.set(false);
        assert_eq!(expected.len(), rows, "{text}");
        assert!(all >= 400 * items, "{all}: {text}");
        let once = (expected.clone(), times * items);
        assert_eq!(walked(&|| ask(&s)), once, "{text}");
        let found = walked(&|| execute(&mut s.branch(), text, &params).unwrap().rows);
        assert_eq!(found, once, "execute: {text}");
        WALKED.set(0);
        let standing = StandingQuery::build(&s, text, &params).unwrap();
        assert_eq!(standing.result().rows, expected, "standing query: {text}");
        let moved = standing.at(&next).unwrap().at(&last).unwrap();
        assert_eq!(moved.result().rows, then, "the last version: {text}");
        // (Lists that come with rows are gone through anew for every version.)
        if times == 1 {
            assert_eq!(WALKED.get(), items, "standing query: {text}");
        }
    }
}

#[test]
fn a_lookup_does_not_hide_the_errors_of_other_nodes() {
    let mut g = Graph::directed();
    for (id, x, y) in [("a", 1, 1), ("b", 2, 2)] {
        let y = Value::Int(y);
        g.add_node_with_attrs(id, [("x", Value::Int(x)), ("y", y)])
            .unwrap();
    }
    g.add_node_with_attrs("c", [("x", Value::from("text"))])
        .unwrap();
    g.add_edge("b", "c", 1).unwrap();
    let s = g.commit("mixed");
    let ask = |text: &str| query(&s, text, &params()).map(|r| r.rows.len());
    // `c.x - 1` is an error, whatever its `y` is: the check that raises it comes first.
    assert!(ask("MATCH (a) WHERE a.x - 1 = 0 AND a.y = 1 RETURN a").is_err());
    // The other way around no node with that `y` raises it.
    assert_eq!(
        ask("MATCH (a) WHERE a.y = 1 AND a.x - 1 = 0 RETURN a").unwrap(),
        1
    );
    // The error of an operand needs a node to get there.
    assert!(ask("MATCH (a) WHERE a.y = 1 / 0 RETURN a").is_err());
    assert_eq!(ask("MATCH (a:None) WHERE a.y = 1 / 0 RETURN a").unwrap(), 0);
    assert!(ask("MATCH (a) WHERE a.y IN 1 RETURN a").is_err());
    // The properties of a pattern node are checked before whether it is the bound one, here on `c`.
    assert!(ask("MATCH (a {y: 1}) MATCH (b)-->(a {x: 1 / 0}) RETURN b").is_err());
    // A variable that a pattern uses may hold anything if it got its value elsewhere.
    let text = "WITH 5 AS a MATCH (b), (a) WHERE b.y <> a.x AND b.y = 9 RETURN b";
    assert!(ask(text).is_err());
    let text = "WITH 5 AS a OPTIONAL MATCH (:None)-->(a) \
                MATCH (b) WHERE b.y <> a.x AND b.y = 9 RETURN b";
    assert!(ask(text).is_err());
}

/// Conditions on `a` and `r`, and on `u`, which is 1. Each of them raises an error somewhere in the graph of the test.
const CAN_FAIL: [&str; 90] = [
    // What is no truth value.
    "a.x",
    "$text",
    "NOT a.x",
    "(u OR a.x = 0)",
    "(a.x = 0 OR u)",
    "(a.x = 0 XOR COUNT { (a)-->(q) })",
    "(a.x = 0 OR [i IN [1] | i])",
    "(a.x.y = 1 OR true)",
    "(true XOR a.x.y = 1)",
    "coalesce(5)",
    "coalesce([a.x])",
    "coalesce(a.x, true)",
    "CASE WHEN a.x THEN true ELSE true END",
    "CASE WHEN a.x = 0 THEN true WHEN $text THEN true ELSE true END",
    "CASE WHEN a.x = 0 THEN true WHEN {k: a.x} THEN true ELSE true END",
    "CASE WHEN true THEN a.x ELSE true END",
    "CASE WHEN false THEN true ELSE a.x END",
    "any(i IN [1] WHERE i)",
    "[i IN [1] WHERE i | 1] = [1]",
    "EXISTS { (a)-->(q) WHERE q.x }",
    // Parts that fail, in every place.
    "a.x.y = 1",
    "1 = a.x.y",
    "1 < 2 < a.x.y",
    "a.x - 1 = 0",
    "a.x.y IS NULL",
    "[a.x.y] = [1]",
    "{k: a.x.y} = 1",
    "a.x STARTS WITH a.x.y",
    "a.x ENDS WITH a.x.y",
    "a.x CONTAINS a.x.y",
    "a.x IN [a.x.y]",
    "coalesce(true, a.x.y)",
    "CASE a.x.y WHEN 1 THEN true ELSE true END",
    "CASE WHEN a.x.y = 1 THEN true ELSE true END",
    "CASE WHEN true THEN a.x.y = 1 ELSE true END",
    "CASE WHEN false THEN true ELSE a.x.y = 1 END",
    // What is no list.
    "a.x IN 5",
    "a.x IN $text",
    "a.x IN a.x",
    "any(i IN r.w WHERE true)",
    "any(i IN r.w.x WHERE true)",
    "[i IN r.w | 1] = [1]",
    "a.x IN [i IN r.w | 1]",
    // Variables that hold something else than what is asked for.
    "u.x = 1",
    "u:L",
    "id(u) = 1",
    "labels(r) = ['L']",
    "degree(r) = 1",
    "type(a) = 'T'",
    "startNode(a) = 1",
    "labels(endNode(a)) = []",
    "labels(startNode(a)) IS NULL",
    "EXISTS { ()-[t*1..2]->() WHERE t.w = 1 }",
    "EXISTS { ()-[t*1..2]->() WHERE t:T }",
    "EXISTS { ()-[t*1..2]->() WHERE id(t) = 1 }",
    "EXISTS { ()-[t*1..2]->() WHERE type(t) = 'T' }",
    "EXISTS { p = (a)-->() WHERE p.w = 1 }",
    "EXISTS { MATCH shortestPath((a)-[t*]->(q)) WHERE t.w = 1 }",
    "EXISTS { MATCH p = shortestPath((a)-[*]->(q)) WHERE p:T }",
    "EXISTS { (r) }",
    "EXISTS { (u)-->(q) }",
    "EXISTS { ()-[a]->() }",
    "EXISTS { ()-[u]->() }",
    "EXISTS { MATCH shortestPath((u)-[*]->(q)) }",
    // Variables of an expression, which can hide others.
    "any(i IN [1] WHERE i.x = 1)",
    "none(a IN [1] WHERE a.x = 1)",
    "[i IN [1] WHERE i.x = 1] = []",
    "[a IN [1] | a.x] = [1]",
    "any(a IN [1] WHERE EXISTS { (a)-->() })",
    "EXISTS { (a)-->(q) WHERE any(q IN [1] WHERE q.x = 1) }",
    // The parts of a subquery.
    "EXISTS { (a)-->(q) WHERE q.x.y = 1 }",
    "COUNT { (a)-->(q) WHERE q.x.y = 1 } > 0",
    "size([(a)-->(q) | q.x.y]) = 1",
    "[(a)-->(q) | q.x.y] = [1]",
    "EXISTS { MATCH (q) RETURN q.x.y AS u }",
    "EXISTS { MATCH (q) RETURN sum(q.x) AS u }",
    "EXISTS { MATCH (q) RETURN q.x AS u ORDER BY 1 - u }",
    "COUNT { MATCH (q) RETURN q.x AS u ORDER BY 1 - u LIMIT 1 } = 1",
    "EXISTS { MATCH (q:None) RETURN q UNION MATCH (q) WHERE q.x.y = 1 RETURN q }",
    "EXISTS { UNWIND [1] AS i MATCH (q) WHERE i.x = 1 }",
    "EXISTS { MATCH (q) WITH q.x AS s WHERE s.x = 1 RETURN s }",
    // The properties of its patterns, which can read only what is bound by then.
    "EXISTS { (q {x: a.x.y}) }",
    "EXISTS { (s)-[{w: a.x.y}]->() }",
    "EXISTS { (q)-->(s {x: q.x.y}) }",
    "EXISTS { MATCH shortestPath((s)-[*]->(q {x: s.x.y})) }",
    "EXISTS { (q {x: q}) }",
    "EXISTS { (s {x: q.x})-->(q) }",
    "EXISTS { ()-[t {w: t}]->() }",
    "EXISTS { (q {x: COUNT { (q)-->() }}) }",
    "EXISTS { (s {x: COUNT { (q)-->() }})-->(q) }",
];

/// Only a condition that cannot fail may be checked before one that is written first. Else the error comes although
/// nothing gets there.
#[test]
fn a_condition_that_can_fail_waits_for_those_before_it() {
    let mut g = Graph::directed();
    for (id, label, x) in [("a", "L", Value::Int(0)), ("b", "M", "text".into())] {
        g.add_node_with_attrs(id, [("label", label.into()), ("x", x)])
            .unwrap();
    }
    for (u, v, w) in [("a", "b", 1), ("b", "a", 2), ("a", "a", 1)] {
        let attrs = [("type", "T".into()), ("w", Value::Int(w))];
        g.add_edge_with_attrs(u, v, w as u64, attrs).unwrap();
    }
    let s = g.commit("graph");
    let params = params();
    let all = |condition: &str| {
        format!("UNWIND [1] AS u MATCH (a)-[r]->(b), (z) WHERE {condition} RETURN count(*)")
    };
    let nothing = r#"["count(*)"] [[0]]"#;
    for condition in CAN_FAIL {
        let found = answer(&s, &all(condition), &params, None);
        assert!(found.contains("InvalidArgument"), "{condition}: {found}");
        for before in ["z.x = 9 AND ", "z.x = 9 AND EXISTS { (z) } AND "] {
            let text = all(&format!("{before}{condition}"));
            for way in WAYS {
                let found = way.run(|| answer(&s, &text, &params, None));
                assert_eq!(found, nothing, "{way:?}: {text}");
            }
            let found = standing_answer(&s, &text, &params, None);
            assert_eq!(found, nothing, "standing: {text}");
        }
    }
    // With a limit of rows every subquery can fail: what it counts is counted only if something gets there.
    let least = |condition: &str| {
        let fits = |limit: &u64| answer(&s, &all(condition), &params, Some(*limit)) == nothing;
        (0..100).find(fits).expect("a limit that is enough")
    };
    let limit = least("z.x = 9");
    for subquery in [
        "EXISTS { (a)-->(q) WHERE q.x = 7 }",
        "COUNT { (a)-->(q) } > 1",
        "size([(a)-->(q) | q.x]) > 1",
    ] {
        assert_eq!(
            least(&format!("z.x = 9 AND {subquery}")),
            limit,
            "{subquery}"
        );
    }
}

/// `MERGE` compares `weight` with the weight of a relationship, which is no attribute that a lookup could find.
#[test]
fn a_weight_to_merge_is_not_looked_up() {
    let mut g = Graph::directed();
    for i in 0..40 {
        let label = if i % 2 == 0 { "L" } else { "M" };
        g.add_node_with_attrs(&format!("n{i:02}"), [("label", label.into())])
            .unwrap();
    }
    g.add_edge_with_attrs("n00", "n01", 5, [("type", "T".into())])
        .unwrap();
    for (text, created) in [
        ("MERGE (a:L)-[:T {weight: 5}]->(b:M)", 0),
        ("MERGE (a:L)-[r:T {weight: 5}]->(b:M) SET r.w = 1", 0),
        ("MERGE (b:M)<-[:T {weight: 5}]-(a:L)", 0),
        ("MERGE (a:L)-[:T {weight: 6}]->(b:M)", 1),
    ] {
        for way in WAYS {
            let run = |g: &mut Graph| execute(g, text, &Params::new()).unwrap().counters;
            let counters = way.run(|| run(&mut g.commit("weights").branch()));
            assert_eq!(counters.edges_created, created, "{way:?}: {text}");
        }
    }
    // One that is no weight is an error as soon as a relationship is compared with it.
    let text = "MATCH (a {x: 1}), (b {x: 2}) MERGE (a)-[:T {weight: 'x'}]->(b)";
    let mut g = Graph::directed();
    for (id, x) in [("a", 1), ("b", 2), ("c", 3)] {
        g.add_node_with_attrs(id, [("x", Value::Int(x))]).unwrap();
    }
    g.add_edge_with_attrs("a", "c", 1, [("type", "T".into())])
        .unwrap();
    for way in WAYS {
        let e = way
            .run(|| execute(&mut g, text, &Params::new()))
            .unwrap_err();
        assert!(
            e.to_string().contains("nonnegative integer"),
            "{way:?}: {e}"
        );
    }
}

#[test]
fn a_statement_that_reads_much_starts_over_on_the_dense_adjacency() {
    let mut g = Graph::directed();
    let n = 2000;
    for i in 0..n {
        let attrs = [("label", Value::from(["Even", "Odd"][i % 2]))];
        g.add_node_with_attrs(&format!("n{i}"), attrs).unwrap();
    }
    for i in 0..n {
        g.add_edge(&format!("n{i}"), &format!("n{}", (i + 1) % n), 1)
            .unwrap();
    }
    let s = g.commit("ring");
    let rows = |s: &Snapshot, text: &str| query(s, text, &params()).unwrap().rows.len();
    let some = "MATCH (a:Even)-->(b) RETURN b LIMIT 300";
    // Few lists are read as they are.
    assert_eq!(rows(&s, some), 300);
    assert!(s.frozen_if_built().is_none());
    // Later statements add to them.
    assert_eq!(rows(&s, some), 300);
    assert!(s.frozen_if_built().is_some());
    let other = s.without_history();
    assert_eq!(
        rows(&g.commit("again"), "MATCH (a:Even)-->(b) RETURN b"),
        1000
    );
    assert!(other.frozen_if_built().is_some());
}
