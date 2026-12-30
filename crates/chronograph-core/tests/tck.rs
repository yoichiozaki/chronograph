//! Runs the vendored subset of the openCypher Technology Compatibility Kit (`tests/data/tck`, see its
//! README) against [`execute`]: every scenario of every feature file, with the scenarios listed
//! in `tests/data/tck/exclusions.txt` expected to fail (each with its reason). A scenario that is
//! not excluded must pass and an excluded one must fail for its reason, so the list stays exact.
//!
//! A scenario that expects an error passes only with that error: `REPORTED_AS` lists how
//! Chronograph reports each error the TCK names, and any other error fails the scenario. The phase
//! counts too. The statement runs a second time with its clauses starting from no rows, where an
//! error of the TCK's compile time must still be raised and one of its runtime must not (unless it
//! is about `SKIP` or `LIMIT`, which no row reaches).
//!
//! The runner reads the Gherkin subset the TCK uses (scenarios and outlines, backgrounds, doc
//! strings, tables, tags and comments). Nodes in results are compared through the graph after the query
//! (an ID names a node whose labels and properties must equal the expected ones), relationships
//! likewise (`[u, v]` names an edge with the expected type and properties), and side effects are
//! counted as the TCK defines them: nodes, relationships, `(element, key, value)` properties and
//! distinct labels before and after. The tables tell nodes and relationships from other values, so
//! they also check what `column_kinds` says of each column.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chronograph_core::query::{ColumnKind, StandingOptions, StandingQuery, column_kinds};
use chronograph_core::{
    Error, ExecuteResult, Graph, Result, Snapshot, UpdateCounters, UpdateMode, UpdatePolicy, Value,
    execute, query,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tck")
}

/// A value of the TCK's result and parameter tables.
#[derive(Clone, Debug)]
enum Tv {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Tv>),
    Map(Vec<(String, Tv)>),
    Node(Vec<String>, Vec<(String, Tv)>),
    Rel(String, Vec<(String, Tv)>),
    /// The first node, then each relationship, whether it points forwards, and the node after it.
    Path(Box<Tv>, Vec<(Tv, bool, Tv)>),
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> std::result::Result<(), String> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(format!("expected {:?} at {}", c as char, self.i))
        }
    }

    fn word(&mut self) -> String {
        self.ws();
        if self.s.get(self.i) == Some(&b'`') {
            self.i += 1;
            let start = self.i;
            while self.i < self.s.len() && self.s[self.i] != b'`' {
                self.i += 1;
            }
            let w = String::from_utf8_lossy(&self.s[start..self.i]).into_owned();
            self.i += 1;
            return w;
        }
        let start = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
        {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.i]).into_owned()
    }

    fn props(&mut self) -> std::result::Result<Vec<(String, Tv)>, String> {
        let mut out = Vec::new();
        if !self.eat(b'{') {
            return Ok(out);
        }
        if self.eat(b'}') {
            return Ok(out);
        }
        loop {
            let k = self.word();
            self.expect(b':')?;
            out.push((k, self.value()?));
            if self.eat(b'}') {
                return Ok(out);
            }
            self.expect(b',')?;
        }
    }

    fn string(&mut self, quote: u8) -> String {
        self.i += 1;
        let mut out = Vec::new();
        while self.i < self.s.len() && self.s[self.i] != quote {
            if self.s[self.i] == b'\\' && self.i + 1 < self.s.len() {
                self.i += 1;
                out.push(match self.s[self.i] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    other => other,
                });
            } else {
                out.push(self.s[self.i]);
            }
            self.i += 1;
        }
        self.i += 1;
        String::from_utf8(out).expect("UTF-8 strings")
    }

    fn value(&mut self) -> std::result::Result<Tv, String> {
        match self.peek() {
            None => Err("expected a value".into()),
            Some(q @ (b'\'' | b'"')) => Ok(Tv::Str(self.string(q))),
            Some(b'[') => {
                self.i += 1;
                if self.peek() == Some(b':') {
                    self.i += 1;
                    let ty = self.word();
                    let props = self.props()?;
                    self.expect(b']')?;
                    return Ok(Tv::Rel(ty, props));
                }
                let mut items = Vec::new();
                if self.eat(b']') {
                    return Ok(Tv::List(items));
                }
                loop {
                    items.push(self.value()?);
                    if self.eat(b']') {
                        return Ok(Tv::List(items));
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'{') => Ok(Tv::Map(self.props()?)),
            Some(b'(') => {
                self.i += 1;
                let mut labels = Vec::new();
                while self.eat(b':') {
                    labels.push(self.word());
                }
                let props = self.props()?;
                self.expect(b')')?;
                Ok(Tv::Node(labels, props))
            }
            Some(b'<') => {
                self.i += 1;
                let start = Box::new(self.value()?);
                let mut steps = Vec::new();
                while !self.eat(b'>') {
                    let backwards = self.eat(b'<');
                    self.expect(b'-')?;
                    let rel = self.value()?;
                    self.expect(b'-')?;
                    if !backwards {
                        self.expect(b'>')?;
                    }
                    steps.push((rel, !backwards, self.value()?));
                }
                Ok(Tv::Path(start, steps))
            }
            Some(_) => {
                let start = self.i;
                while self.i < self.s.len() && !b",]}) \t".contains(&self.s[self.i]) {
                    self.i += 1;
                }
                let text = std::str::from_utf8(&self.s[start..self.i]).expect("UTF-8");
                Ok(match text {
                    "null" => Tv::Null,
                    "true" => Tv::Bool(true),
                    "false" => Tv::Bool(false),
                    "NaN" => Tv::Float(f64::NAN),
                    "Inf" => Tv::Float(f64::INFINITY),
                    "-Inf" => Tv::Float(f64::NEG_INFINITY),
                    _ if text.contains(['.', 'e', 'E']) => Tv::Float(
                        text.parse()
                            .map_err(|_| format!("unparsable value {text:?}"))?,
                    ),
                    _ => match text.parse::<i64>() {
                        Ok(n) => Tv::Int(n),
                        Err(_) => Tv::Float(
                            text.parse()
                                .map_err(|_| format!("unparsable value {text:?}"))?,
                        ),
                    },
                })
            }
        }
    }
}

fn parse_value(text: &str) -> std::result::Result<Tv, String> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(format!("trailing text in {text:?}"));
    }
    Ok(v)
}

fn to_param(v: &Tv) -> std::result::Result<Value, String> {
    Ok(match v {
        Tv::Null => Value::Null,
        Tv::Bool(b) => Value::Bool(*b),
        Tv::Int(i) => Value::Int(*i),
        Tv::Float(x) => Value::Float(*x),
        Tv::Str(s) => Value::from(s.as_str()),
        Tv::List(items) => Value::from(
            items
                .iter()
                .map(to_param)
                .collect::<std::result::Result<Vec<_>, _>>()?,
        ),
        Tv::Map(entries) => {
            let mut map = chronograph_core::Attrs::new();
            for (k, x) in entries {
                map.insert(k.as_str().into(), to_param(x)?);
            }
            Value::Map(map.into())
        }
        other => return Err(format!("unsupported parameter {other:?}")),
    })
}

/// The labels and properties of a node of `s`.
fn node_parts(s: &Snapshot, id: &str) -> Option<(BTreeSet<String>, BTreeMap<String, Value>)> {
    let attrs = s.node_attrs(id).ok()?;
    let mut labels = BTreeSet::new();
    if let Some(Value::Str(l)) = attrs.get("label") {
        labels.insert(l.to_string());
    }
    if let Some(Value::List(items)) = attrs.get("labels") {
        for item in items.iter() {
            if let Value::Str(l) = item {
                labels.insert(l.to_string());
            }
        }
    }
    let props = attrs
        .iter()
        .filter(|(k, _)| &***k != "label" && &***k != "labels")
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    Some((labels, props))
}

/// The type and properties of an edge of `s`.
fn edge_parts(s: &Snapshot, u: &str, v: &str) -> Option<(Option<String>, BTreeMap<String, Value>)> {
    let attrs = s.edge_attrs(u, v).ok()?;
    let ty = match attrs.get("type") {
        Some(Value::Str(t)) => Some(t.to_string()),
        _ => None,
    };
    let props = attrs
        .iter()
        .filter(|(k, _)| &***k != "type")
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    Some((ty, props))
}

fn props_match(actual: &BTreeMap<String, Value>, expected: &[(String, Tv)], s: &Snapshot) -> bool {
    actual.len() == expected.len()
        && expected
            .iter()
            .all(|(k, x)| actual.get(k).is_some_and(|a| matches(a, x, s, false)))
}

fn matches(actual: &Value, expected: &Tv, s: &Snapshot, unordered: bool) -> bool {
    match (actual, expected) {
        (Value::Null, Tv::Null) => true,
        (Value::Bool(a), Tv::Bool(b)) => a == b,
        (Value::Int(a), Tv::Int(b)) => a == b,
        (Value::Float(a), Tv::Float(b)) => {
            (a.is_nan() && b.is_nan()) || a == b || (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
        }
        (Value::Str(a), Tv::Str(b)) => **a == **b,
        (Value::Str(id), Tv::Node(labels, props)) => node_parts(s, id).is_some_and(|(l, p)| {
            l == labels.iter().cloned().collect::<BTreeSet<_>>() && props_match(&p, props, s)
        }),
        (Value::List(items), Tv::Rel(ty, props)) => match &items[..] {
            [Value::Str(u), Value::Str(v)] => edge_parts(s, u, v)
                .is_some_and(|(t, p)| t.as_deref() == Some(ty) && props_match(&p, props, s)),
            _ => false,
        },
        (Value::List(a), Tv::List(b)) => {
            if a.len() != b.len() {
                return false;
            }
            if !unordered {
                return a.iter().zip(b).all(|(x, y)| matches(x, y, s, unordered));
            }
            let mut used = vec![false; a.len()];
            b.iter().all(|y| {
                let found = (0..a.len()).find(|&i| !used[i] && matches(&a[i], y, s, unordered));
                found.map(|i| used[i] = true).is_some()
            })
        }
        (Value::Map(path), Tv::Path(start, steps)) => {
            let (Some(Value::List(nodes)), Some(Value::List(rels))) =
                (path.get("nodes"), path.get("relationships"))
            else {
                return false;
            };
            nodes.len() == steps.len() + 1
                && rels.len() == steps.len()
                && matches(&nodes[0], start, s, unordered)
                && steps.iter().enumerate().all(|(i, (rel, forwards, node))| {
                    let (from, to) = (&nodes[i], &nodes[i + 1]);
                    let ends = if *forwards { [from, to] } else { [to, from] };
                    rels[i] == Value::from(ends.map(Value::clone).to_vec())
                        && matches(&rels[i], rel, s, unordered)
                        && matches(to, node, s, unordered)
                })
        }
        (Value::Map(a), Tv::Map(b)) => {
            a.len() == b.len()
                && b.iter().all(|(k, y)| {
                    a.get(k.as_str())
                        .is_some_and(|x| matches(x, y, s, unordered))
                })
        }
        _ => false,
    }
}

/// The side-effect measures of the TCK: nodes, relationships, properties as
/// `(element, key, value)` and distinct labels, each a set of records.
struct Measures {
    nodes: BTreeSet<String>,
    rels: BTreeSet<String>,
    props: BTreeSet<String>,
    labels: BTreeSet<String>,
}

fn measure(s: &Snapshot) -> Measures {
    let mut props = BTreeSet::new();
    let mut labels = BTreeSet::new();
    let mut rels = BTreeSet::new();
    for id in s.nodes() {
        let (l, p) = node_parts(s, &id).expect("listed nodes exist");
        labels.extend(l);
        for (k, v) in p {
            props.insert(format!("node {id:?} {k:?} {v}"));
        }
    }
    for (u, v, _) in s.edges() {
        rels.insert(format!("{u:?} {v:?}"));
        let (_, p) = edge_parts(s, &u, &v).expect("listed edges exist");
        for (k, x) in p {
            props.insert(format!("edge {u:?} {v:?} {k:?} {x}"));
        }
    }
    Measures {
        nodes: s.nodes().iter().map(|n| format!("{n:?}")).collect(),
        rels,
        props,
        labels,
    }
}

#[derive(Clone)]
struct Step {
    text: String,
    doc: Option<String>,
    table: Vec<Vec<String>>,
}

struct Scenario {
    feature: String,
    number: String,
    name: String,
    steps: Vec<Step>,
}

/// Splits a table row into its cells (`\|` is a literal bar, `\\` a backslash).
fn cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|');
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('|' | '\\')) => cur.extend(chars.next()),
            '|' => out.push(std::mem::take(&mut cur).trim().to_owned()),
            c => cur.push(c),
        }
    }
    out.push(cur.trim().to_owned());
    out
}

/// The scenarios of one feature file, outlines expanded with their examples.
fn scenarios(path: &Path) -> Vec<Scenario> {
    let text = std::fs::read_to_string(path).expect("readable feature file");
    let feature = path.file_stem().unwrap().to_string_lossy().into_owned();
    let mut out: Vec<(Scenario, Vec<Vec<String>>)> = Vec::new();
    let mut lines = text.lines().peekable();
    let mut in_examples = false;
    // The steps before the first scenario, which every scenario starts with.
    let mut background = Scenario {
        feature: feature.clone(),
        number: String::new(),
        name: String::new(),
        steps: Vec::new(),
    };
    let mut no_examples = Vec::new();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('@') {
            continue;
        }
        if let Some(rest) = t
            .strip_prefix("Scenario Outline:")
            .or_else(|| t.strip_prefix("Scenario:"))
        {
            let rest = rest.trim();
            let (number, name) = match rest.split_once(']') {
                Some((n, name)) => (n.trim_start_matches('[').to_owned(), name.trim().to_owned()),
                None => (String::new(), rest.to_owned()),
            };
            out.push((
                Scenario {
                    feature: feature.clone(),
                    number,
                    name,
                    steps: Vec::new(),
                },
                Vec::new(),
            ));
            in_examples = false;
            continue;
        }
        if t.starts_with("Feature:") || t == "Background:" {
            continue;
        }
        if t.starts_with("Examples:") {
            in_examples = true;
            continue;
        }
        let (scenario, examples) = match out.last_mut() {
            Some((scenario, examples)) => (scenario, examples),
            None => (&mut background, &mut no_examples),
        };
        if t.starts_with('|') {
            if in_examples {
                examples.push(cells(t));
            } else if let Some(step) = scenario.steps.last_mut() {
                step.table.push(cells(t));
            }
            continue;
        }
        if t.starts_with("\"\"\"") {
            let indent = line.len() - line.trim_start().len();
            let mut doc = Vec::new();
            for l in lines.by_ref() {
                if l.trim().starts_with("\"\"\"") {
                    break;
                }
                doc.push(
                    l.get(indent.min(l.len() - l.trim_start().len())..)
                        .unwrap_or(""),
                );
            }
            if let Some(step) = scenario.steps.last_mut() {
                step.doc = Some(doc.join("\n"));
            }
            continue;
        }
        let keyword = ["Given ", "When ", "Then ", "And ", "But "]
            .iter()
            .find(|k| t.starts_with(**k));
        if let Some(k) = keyword {
            let text = t[k.len()..].to_owned();
            // `When executing query: TEXT` on one line.
            let (text, doc) = match text.split_once("executing query: ") {
                Some((head, query)) if !query.trim().is_empty() => {
                    (format!("{head}executing query:"), Some(query.to_owned()))
                }
                _ => (text, None),
            };
            scenario.steps.push(Step {
                text,
                doc,
                table: Vec::new(),
            });
        }
    }
    let mut expanded = Vec::new();
    for (mut s, examples) in out {
        s.steps.splice(0..0, background.steps.iter().cloned());
        if examples.is_empty() {
            expanded.push(s);
            continue;
        }
        let header = &examples[0];
        for row in &examples[1..] {
            let fill = |text: &str| {
                let mut t = text.to_owned();
                for (h, v) in header.iter().zip(row) {
                    t = t.replace(&format!("<{h}>"), v);
                }
                t
            };
            expanded.push(Scenario {
                feature: s.feature.clone(),
                number: s.number.clone(),
                name: s.name.clone(),
                steps: s
                    .steps
                    .iter()
                    .map(|st| Step {
                        text: fill(&st.text),
                        doc: st.doc.as_deref().map(fill),
                        table: st
                            .table
                            .iter()
                            .map(|r| r.iter().map(|c| fill(c)).collect())
                            .collect(),
                    })
                    .collect(),
            });
        }
    }
    expanded
}

fn compare_rows(
    r: &ExecuteResult,
    table: &[Vec<String>],
    s: &Snapshot,
    ordered: bool,
    unordered_lists: bool,
) -> std::result::Result<(), String> {
    let header = &table[0];
    let mut want: BTreeSet<&str> = header.iter().map(String::as_str).collect();
    want.retain(|c| !c.is_empty());
    let got: BTreeSet<&str> = r.columns.iter().map(String::as_str).collect();
    if !(header.len() == 1 && header[0].is_empty() && r.columns.is_empty()) && want != got {
        return Err(format!("columns {:?}, expected {header:?}", r.columns));
    }
    let index: Vec<usize> = header
        .iter()
        .filter(|c| !c.is_empty())
        .map(|c| r.columns.iter().position(|x| x == c).unwrap())
        .collect();
    let expected: Vec<Vec<Tv>> = table[1..]
        .iter()
        .map(|row| row.iter().map(|c| parse_value(c)).collect())
        .collect::<std::result::Result<_, _>>()?;
    if expected.len() != r.rows.len() {
        return Err(format!(
            "{} rows, expected {}: {:?}",
            r.rows.len(),
            expected.len(),
            r.rows
        ));
    }
    let row_matches = |actual: &Vec<Value>, want: &Vec<Tv>| {
        index
            .iter()
            .zip(want)
            .all(|(&i, w)| matches(&actual[i], w, s, unordered_lists))
    };
    if ordered {
        for (k, (a, w)) in r.rows.iter().zip(&expected).enumerate() {
            if !row_matches(a, w) {
                return Err(format!("row {k} is {a:?}, expected {w:?}"));
            }
        }
        return Ok(());
    }
    let mut used = vec![false; r.rows.len()];
    for w in &expected {
        match (0..r.rows.len()).find(|&i| !used[i] && row_matches(&r.rows[i], w)) {
            Some(i) => used[i] = true,
            None => return Err(format!("no row matches {w:?} in {:?}", r.rows)),
        }
    }
    Ok(())
}

/// What the cells hold, alone or in lists: `None` if nothing but null, which any column can, and
/// `Some(None)` if anything else than nodes or than relationships is among it.
fn held(cells: &[Tv]) -> Option<Option<ColumnKind>> {
    let kinds = cells.iter().filter_map(|cell| match cell {
        Tv::Null => None,
        Tv::Node(..) => Some(Some(ColumnKind::Node)),
        Tv::Rel(..) => Some(Some(ColumnKind::Relationship)),
        Tv::List(items) => held(items),
        _ => Some(None),
    });
    kinds.reduce(|a, b| if a == b { a } else { None })
}

/// Checks what `column_kinds` says of the statement `text`, which gave `columns` and has the result
/// `table`.
fn compare_kinds(
    text: &str,
    params: &BTreeMap<String, Value>,
    columns: &[String],
    table: &[Vec<String>],
) -> std::result::Result<(), String> {
    let kinds = column_kinds(text, params).map_err(|e| e.to_string())?;
    assert_eq!(kinds.len(), columns.len(), "{text}");
    for (column, kind) in columns.iter().zip(kinds) {
        let i = table[0].iter().position(|c| c == column).unwrap();
        let cells = table[1..].iter().map(|row| parse_value(&row[i]));
        let cells = cells.collect::<std::result::Result<Vec<_>, _>>()?;
        if let Some(want) = held(&cells)
            && want != kind
        {
            return Err(format!("column {column} holds {want:?}, not {kind:?}"));
        }
    }
    Ok(())
}

/// The kinds of errors a statement reports, apart from those of the graph's own rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    /// `Error::QuerySyntax`.
    Syntax,
    /// `Error::InvalidArgument`.
    Argument,
}
use Report::{Argument, Syntax};

/// How Chronograph reports each error the TCK names: the kind of error and words of its message
/// that no other cause has. An error of the TCK without an entry fails its scenarios, and so does one
/// without words: Chronograph has no such error.
const REPORTED_AS: &[(&str, &[(Report, &str)])] = &[
    (
        "AmbiguousAggregationExpression",
        &[(Argument, "outside its aggregates, but `")],
    ),
    (
        "ColumnNameConflict",
        &[
            (Argument, "two WITH items are named `"),
            (Argument, "two RETURN items are named `"),
        ],
    ),
    (
        "CreatingVarLength",
        &[(Argument, "cannot create a variable-length relationship")],
    ),
    (
        "DeleteConnectedNode",
        &[(Argument, "it still has relationships")],
    ),
    (
        "DifferentColumnsInUnion",
        &[(
            Argument,
            "every part of a UNION must return the same columns",
        )],
    ),
    (
        "InvalidAggregation",
        &[
            (
                Argument,
                "aggregates are not allowed in a list comprehension",
            ),
            (
                Argument,
                "ORDER BY can use aggregates only when a WITH item aggregates",
            ),
            (Argument, "aggregates are not allowed in WHERE"),
            (
                Argument,
                "ORDER BY can use aggregates only when a RETURN item aggregates",
            ),
        ],
    ),
    (
        "InvalidArgumentType",
        &[
            (Argument, "WHERE needs a boolean"),
            (Argument, "cannot apply "),
            // An expression that is never a node or a relationship, whatever it computes.
            (Argument, "DELETE needs nodes or relationships"),
            (Argument, "cannot index a boolean with "),
            (Argument, "cannot index a integer with "),
            (Argument, "cannot index a float with "),
            (Argument, "cannot index a string with "),
            (Argument, "IN needs a list, got a "),
            (Argument, "range() needs integers, got a "),
            (Argument, "cannot read property `"),
            (Argument, "SKIP needs a nonnegative integer, got a "),
            (Argument, "LIMIT needs a nonnegative integer, got a "),
        ],
    ),
    (
        "InvalidClauseComposition",
        &[
            (Syntax, "UNION and UNION ALL cannot be mixed"),
            (Syntax, "cannot appear in an EXISTS subquery"),
        ],
    ),
    (
        "InvalidDelete",
        &[(Argument, "DELETE needs nodes or relationships")],
    ),
    // The grammar has no parameter in place of a property map.
    ("InvalidParameterUse", &[(Syntax, ", found \"$param\"")]),
    (
        "InvalidPropertyType",
        &[(Argument, "cannot hold a node or a relationship")],
    ),
    (
        "MergeReadOwnWrites",
        &[(Argument, "MERGE cannot create an element whose property `")],
    ),
    (
        "NoExpressionAlias",
        &[(Syntax, "an expression in WITH needs a name")],
    ),
    (
        "NoSingleRelationshipType",
        &[(Argument, "needs exactly one type for each relationship")],
    ),
    (
        "RequiresDirectedRelationship",
        &[
            (Argument, "needs a direction for each relationship"),
            (Syntax, "points in one direction or none"),
        ],
    ),
    (
        "UndefinedVariable",
        &[
            (Argument, "unknown variable `"),
            (
                Argument,
                "a pattern predicate cannot introduce the variable `",
            ),
            (Argument, "ORDER BY can only use the returned columns"),
        ],
    ),
    (
        "UnexpectedSyntax",
        &[
            (Syntax, "a pattern can be used as a predicate only in WHERE"),
            (Syntax, "malformed number"),
            (Syntax, "unexpected character '#'"),
            (Syntax, "expected an expression, found \",\""),
            (Syntax, "expected an expression, found \"]\""),
            (Syntax, "expected ',', found \"AS\""),
            (Syntax, "expected ':', found \".\""),
            (Syntax, "expected a property key, found \""),
        ],
    ),
    ("VariableAlreadyBound", &[(Argument, "is already bound")]),
    (
        "*",
        &[
            (Argument, "cannot index a boolean with "),
            (Argument, "cannot index a integer with "),
            (Argument, "cannot index a float with "),
            (Argument, "cannot index a string with "),
            (Argument, "cannot index a list with a "),
        ],
    ),
    ("DeletedEntityAccess", &[]),
    (
        "FloatingPointOverflow",
        &[(Syntax, "floating-point literal out of range")],
    ),
    (
        "IntegerOverflow",
        &[(Syntax, "integer literal outside the 64-bit range")],
    ),
    (
        "InvalidArgumentValue",
        &[(Argument, "() cannot convert a ")],
    ),
    ("InvalidNumberLiteral", &[(Syntax, "malformed number")]),
    (
        "InvalidRelationshipPattern",
        &[
            (Syntax, "expected ']', found \"..\""),
            (Syntax, "expected ']', found \"-\""),
        ],
    ),
    (
        "InvalidUnicodeCharacter",
        &[(Syntax, "unexpected character '—'")],
    ),
    ("InvalidUnicodeLiteral", &[(Syntax, "invalid \\u escape")]),
    (
        "MapElementAccessByNonString",
        &[(Argument, "cannot index a map with a ")],
    ),
    (
        "NegativeIntegerArgument",
        &[
            (Argument, "SKIP needs a nonnegative integer, got -"),
            (Argument, "LIMIT needs a nonnegative integer, got -"),
        ],
    ),
    (
        "NestedAggregation",
        &[(Argument, "aggregates cannot be nested")],
    ),
    (
        "NoVariablesInScope",
        &[(Argument, "RETURN * needs at least one variable")],
    ),
    // `SKIP` and `LIMIT` see no variables.
    ("NonConstantExpression", &[(Argument, "unknown variable `")]),
    (
        "NumberOutOfRange",
        &[
            (
                Argument,
                "percentilecont() needs a percentile between 0 and 1, got ",
            ),
            (
                Argument,
                "percentiledisc() needs a percentile between 0 and 1, got ",
            ),
            (Argument, "range() step must not be zero"),
        ],
    ),
    ("RelationshipUniquenessViolation", &[]),
    ("UnknownFunction", &[(Argument, "unknown function foo()")]),
    (
        "VariableTypeConflict",
        &[
            (Argument, "is used both as a "),
            (Argument, ", not a node"),
            (Argument, ", not a relationship"),
        ],
    ),
];

/// When the TCK wants an error.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Before the statement runs, and therefore whatever the graph holds.
    Compile,
    Run,
    Any,
}

/// An error that a scenario expects.
struct Expected<'a> {
    /// What the TCK names it, such as `UndefinedVariable`.
    detail: &'a str,
    phase: Phase,
}

impl<'a> Expected<'a> {
    /// Reads `a SyntaxError should be raised at compile time: UndefinedVariable`.
    fn of(step: &'a str) -> Option<Self> {
        let (_, rest) = step.split_once(" should be raised at ")?;
        let (phase, detail) = rest.split_once(": ")?;
        Some(Expected {
            detail: detail.trim(),
            phase: match phase {
                "compile time" => Phase::Compile,
                "any time" => Phase::Any,
                _ => Phase::Run,
            },
        })
    }

    /// Whether `e` is this error; `Err` says what it is instead.
    fn check(&self, e: &Error) -> std::result::Result<(), String> {
        let (report, message) = match e {
            Error::QuerySyntax { message, .. } => (Syntax, message),
            Error::InvalidArgument(message) => (Argument, message),
            other => return Err(format!("expected {}, got {other:?}", self.detail)),
        };
        let words = REPORTED_AS
            .iter()
            .find(|(detail, _)| *detail == self.detail)
            .ok_or_else(|| format!("REPORTED_AS has no entry for {}, got {e:?}", self.detail))?
            .1;
        if words
            .iter()
            .any(|(r, w)| *r == report && message.contains(w))
        {
            Ok(())
        } else {
            Err(format!("expected {}, got {e:?}", self.detail))
        }
    }
}

/// Whether `e` is about `SKIP` or `LIMIT`, which are computed once for a statement and not for a row.
fn about_the_page(e: &Error) -> bool {
    let words = ["SKIP needs ", "LIMIT needs "];
    matches!(e, Error::InvalidArgument(m) if words.iter().any(|w| m.contains(w)))
}

/// Runs a statement, like [`execute`].
type Executor<'a> = &'a dyn Fn(&mut Graph, &str, &BTreeMap<String, Value>) -> Result<ExecuteResult>;

/// Whether `query` fails with `expected` on `before`, in the phase it names: a statement whose
/// clauses start from no rows evaluates nothing, so it raises the errors of compile time only.
fn check_error(
    run: Executor<'_>,
    query: &str,
    params: &BTreeMap<String, Value>,
    before: &Snapshot,
    expected: &Expected<'_>,
) -> std::result::Result<(), String> {
    let mut g = before.branch();
    match run(&mut g, query, params) {
        Err(e) => expected.check(&e)?,
        Ok(r) => {
            return Err(format!(
                "expected {}, got the rows {:?}",
                expected.detail, r.rows
            ));
        }
    }
    if g.has_uncommitted_edits() {
        return Err("a failed statement changed the workspace".into());
    }
    let idle = format!("MATCH (:`no rows`) {query}");
    match (expected.phase, run(&mut g, &idle, params)) {
        (Phase::Compile | Phase::Any, Err(e)) => expected.check(&e),
        (Phase::Compile, Ok(_)) => Err(format!(
            "{} is raised only when a row reaches it, not at compile time",
            expected.detail
        )),
        (Phase::Run | Phase::Any, Ok(_)) => Ok(()),
        (Phase::Run, Err(e)) if about_the_page(&e) => expected.check(&e),
        (Phase::Run, Err(e)) => Err(format!("raised although no row reaches it: {e}")),
    }
}

/// Runs one scenario with `executor` for the statements it tests; `Err` describes why it does
/// not pass.
fn run(sc: &Scenario, executor: Executor<'_>) -> std::result::Result<(), String> {
    let mut g = Graph::directed();
    let mut params = BTreeMap::new();
    let mut before: Option<Snapshot> = None;
    let mut last: Option<(&str, Result<ExecuteResult>)> = None;
    let mut after: Option<Snapshot> = None;
    for step in &sc.steps {
        let t = step.text.as_str();
        if t == "an empty graph" || t == "any graph" {
            continue;
        }
        if t.starts_with("the ") && t.ends_with(" graph") {
            return Err(format!("named graph: {t}"));
        }
        if t == "having executed:" || t == "after having executed:" {
            let q = step.doc.as_deref().ok_or("setup without a query")?;
            execute(&mut g, q, &BTreeMap::new()).map_err(|e| format!("setup failed: {e}"))?;
            continue;
        }
        if t == "parameters are:" || t == "parameter values are:" {
            for row in &step.table {
                params.insert(row[0].clone(), to_param(&parse_value(&row[1])?)?);
            }
            continue;
        }
        if t == "executing query:" || t == "executing control query:" {
            let q = step.doc.as_deref().ok_or("no query")?;
            let b = g.commit("before");
            let result = executor(&mut g, q, &params);
            if result.is_err() && g.has_uncommitted_edits() {
                return Err("a failed statement changed the workspace".into());
            }
            after = Some(g.commit("after"));
            if t == "executing query:" {
                before = Some(b);
            }
            last = Some((q, result));
            continue;
        }
        let (query, result) = last.as_ref().ok_or("no query before the expectation")?;
        let snap = after.as_ref().expect("after a query");
        if let Some(expected) = Expected::of(t) {
            let b = before.as_ref().unwrap();
            check_error(executor, query, &params, b, &expected)?;
            if b.content_digest() != snap.content_digest() {
                return Err("the failed statement changed the graph".into());
            }
            continue;
        }
        let r = match result {
            Ok(r) => r,
            Err(e) => return Err(format!("error: {e}")),
        };
        match t {
            "the result should be empty" => {
                if !r.rows.is_empty() {
                    return Err(format!("expected no rows, got {:?}", r.rows));
                }
            }
            "the result should be, in any order:" => {
                compare_rows(r, &step.table, snap, false, false)?;
            }
            "the result should be, in order:" => {
                compare_rows(r, &step.table, snap, true, false)?;
            }
            "the result should be (ignoring element order for lists):" => {
                compare_rows(r, &step.table, snap, false, true)?;
            }
            "the result should be, in order (ignoring element order for lists):" => {
                compare_rows(r, &step.table, snap, true, true)?;
            }
            "no side effects" | "the side effects should be:" => {
                let (b, a) = (measure(before.as_ref().unwrap()), measure(snap));
                let count = |x: &BTreeSet<String>, y: &BTreeSet<String>| x.difference(y).count();
                let got = BTreeMap::from([
                    ("+nodes", count(&a.nodes, &b.nodes)),
                    ("-nodes", count(&b.nodes, &a.nodes)),
                    ("+relationships", count(&a.rels, &b.rels)),
                    ("-relationships", count(&b.rels, &a.rels)),
                    ("+properties", count(&a.props, &b.props)),
                    ("-properties", count(&b.props, &a.props)),
                    ("+labels", count(&a.labels, &b.labels)),
                    ("-labels", count(&b.labels, &a.labels)),
                ]);
                let mut want: BTreeMap<&str, usize> = got.keys().map(|k| (*k, 0)).collect();
                for row in &step.table {
                    want.insert(
                        got.keys()
                            .find(|k| **k == row[0])
                            .ok_or("unknown side effect")?,
                        row[1].parse().map_err(|_| "bad count")?,
                    );
                }
                if want != got {
                    return Err(format!("side effects {got:?}, expected {want:?}"));
                }
            }
            other => return Err(format!("unsupported step: {other}")),
        }
        if t.starts_with("the result should be") && step.table.len() > 1 {
            compare_kinds(query, &params, &r.columns, &step.table)?;
        }
    }
    Ok(())
}

/// A scenario: feature file, number and title.
type Key = (String, String, String);

/// `Feature [n] Title => category: details` → reason (an empty title stands for every scenario
/// with that number).
fn exclusions() -> BTreeMap<Key, String> {
    let text = std::fs::read_to_string(root().join("exclusions.txt")).expect("exclusions.txt");
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (scenario, reason) = line
            .split_once(" => ")
            .expect("`Feature [n] Title => reason` lines");
        let (feature, rest) = scenario.trim().split_once(" [").expect("`Feature [n]`");
        let (number, title) = rest.split_once(']').expect("`[n]`");
        let key = (
            feature.to_owned(),
            number.to_owned(),
            title.trim().to_owned(),
        );
        let previous = out.insert(key, reason.trim().to_owned());
        assert!(previous.is_none(), "{scenario} is listed twice");
    }
    out
}

/// The exclusion that applies to a scenario, if any.
fn excluded_by<'a>(
    excluded: &'a BTreeMap<Key, String>,
    key: &Key,
) -> Option<(&'a Key, &'a String)> {
    excluded
        .get_key_value(key)
        .or_else(|| excluded.get_key_value(&(key.0.clone(), key.1.clone(), String::new())))
}

/// How the scenarios of each category of `exclusions.txt` fail. One that fails otherwise hides
/// something else.
const EXCLUDED_FOR: &[(&str, &[&str])] = &[
    (
        "attribute model",
        &[
            "\"type->TYPE\"",
            "no row matches [Int(1)] in [[2]]",
            "expected InvalidPropertyType, got the rows []",
        ],
    ),
    (
        "conversions",
        &["expected InvalidArgumentValue, got the rows [["],
    ),
    (
        "deleted elements",
        &[
            "no row matches [Str(\"T\")] in [[null]]",
            "expected DeletedEntityAccess, got the rows [[null]]",
        ],
    ),
    (
        "grouping",
        &[
            "expected AmbiguousAggregationExpression, got the rows ",
            "expected UndefinedVariable, got the rows ",
            "an expression in WITH needs a name",
        ],
    ),
    ("nondeterminism", &["unknown function rand()"]),
    ("parallel edges", &[" already exists"]),
    (
        "repeated relationships",
        &["expected RelationshipUniquenessViolation, got the rows []"],
    ),
    (
        "temporal values",
        &[
            "unknown function date()",
            "unknown function time()",
            "unknown function localtime()",
            "unknown function datetime()",
            "unknown function localdatetime()",
        ],
    ),
    (
        "type errors",
        &[
            "InvalidArgumentType is raised only when a row reaches it, not at compile time",
            "VariableTypeConflict is raised only when a row reaches it, not at compile time",
            // No row reaches it in the graph of the scenario.
            "expected InvalidArgumentType, got the rows []",
            "expected VariableTypeConflict, got the rows []",
        ],
    ),
];

fn feature_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("tests/data/tck/features exists")
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            feature_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "feature") {
            out.push(path);
        }
    }
}

#[test]
fn opencypher_tck() {
    let mut files = Vec::new();
    feature_files(&root().join("features"), &mut files);
    assert!(files.len() >= 70, "the vendored feature files are missing");
    let excluded = exclusions();
    let mut used: BTreeSet<&Key> = BTreeSet::new();
    // Per scenario (an outline counts once): the first failure of its cases, if any.
    let mut outcome: BTreeMap<Key, Option<String>> = BTreeMap::new();
    let mut cases = 0;
    for path in &files {
        for sc in scenarios(path) {
            cases += 1;
            let key = (sc.feature.clone(), sc.number.clone(), sc.name.clone());
            let failure = run(&sc, &execute).err();
            let entry = outcome.entry(key).or_insert(None);
            if entry.is_none() {
                *entry = failure;
            }
        }
    }
    let mut report = String::new();
    let (mut passed, mut excluded_failing) = (0, 0);
    let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
    for (key, failure) in &outcome {
        let (feature, number, name) = key;
        let exclusion = excluded_by(&excluded, key);
        if let Some((k, _)) = exclusion {
            used.insert(k);
        }
        match (failure, exclusion) {
            (None, None) => passed += 1,
            (Some(why), Some((_, reason))) => {
                excluded_failing += 1;
                let category = reason.split(':').next().unwrap_or(reason).trim();
                *by_reason.entry(category.to_owned()).or_default() += 1;
                let explained = EXCLUDED_FOR
                    .iter()
                    .any(|(c, words)| *c == category && words.iter().any(|w| why.contains(w)));
                if !explained {
                    writeln!(
                        report,
                        "EXCLUDED FOR ANOTHER REASON {feature} [{number}] {name}: {why} ({reason})"
                    )
                    .unwrap();
                }
            }
            (Some(f), None) => {
                writeln!(report, "FAIL {feature} [{number}] {name}: {f}").unwrap();
            }
            (None, Some((_, reason))) => {
                writeln!(
                    report,
                    "PASSES BUT EXCLUDED {feature} [{number}] {name} ({reason})"
                )
                .unwrap();
            }
        }
    }
    for key in excluded.keys() {
        if !used.contains(key) {
            writeln!(report, "UNKNOWN EXCLUSION {} [{}] {}", key.0, key.1, key.2).unwrap();
        }
    }
    println!(
        "openCypher TCK: {} feature files, {} scenarios ({cases} cases): {passed} pass, \
         {excluded_failing} excluded; exclusions by reason: {by_reason:?}",
        files.len(),
        outcome.len()
    );
    assert!(report.is_empty(), "\n{report}");
}

/// How often [`follow`] moved a standing query, and how often that was incremental.
#[derive(Default)]
struct Moves {
    all: Cell<usize>,
    incremental: Cell<usize>,
}

/// Runs a statement like [`execute`]; if it only reads, as a standing query that follows the graph
/// while it grows from nothing in a few versions, and then shrinks again.
fn follow(
    moves: &Moves,
    g: &mut Graph,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<ExecuteResult> {
    let whole = g.head().expect("the graph is committed");
    if let Err(Error::QuerySyntax { .. }) = query(&whole, text, params) {
        // It changes the graph, or it is malformed.
        return execute(g, text, params);
    }
    let (nodes, edges) = (whole.nodes_with_attrs(), whole.edges_with_attrs());
    let mut own = Graph::directed();
    let mut versions = vec![own.commit("nothing")];
    let ids = whole.nodes();
    for i in 0..3 {
        let part = |n: usize| n * i / 3..n * (i + 1) / 3;
        own.add_nodes(&ids[part(ids.len())]).unwrap();
        for (id, attrs) in &nodes {
            if own.has_node(id) {
                own.set_node_attrs(attrs.iter().map(|(k, v)| (id, k, v.clone())))
                    .unwrap();
            }
        }
        for (u, v, w, attrs) in &edges {
            if own.has_node(u) && own.has_node(v) && !own.has_edge(u, v) {
                let attrs = attrs.iter().map(|(k, v)| (k, v.clone()));
                own.add_edge_with_attrs(u, v, *w, attrs).unwrap();
            }
        }
        versions.push(own.commit("more"));
    }
    let last = versions.last().unwrap().clone();
    assert_eq!(last.content_digest(), whole.content_digest());
    for (u, v, ..) in edges.iter().step_by(2) {
        own.remove_edge(u, v).unwrap();
    }
    versions.push(own.commit("fewer edges"));
    own.remove_nodes(ids.iter().step_by(2)).unwrap();
    versions.push(own.commit("fewer nodes"));

    let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
    let build = |s: &Snapshot| StandingQuery::build_with(s, text, params, options);
    let mut standing = build(&versions[0]);
    let mut result = None;
    for (i, s) in versions.iter().enumerate() {
        if i > 0 {
            standing = match standing {
                Ok(sq) => {
                    let next = sq.at(s);
                    moves.all.set(moves.all.get() + 1);
                    if next
                        .as_ref()
                        .is_ok_and(|n| n.mode() == UpdateMode::Incremental)
                    {
                        moves.incremental.set(moves.incremental.get() + 1);
                    }
                    next
                }
                Err(_) => build(s),
            };
        }
        let got = standing
            .as_ref()
            .map(StandingQuery::result)
            .map_err(Clone::clone);
        assert_eq!(got, query(s, text, params), "version {i}: {text}");
        if s.same_version(&last) {
            result = Some(got);
        }
    }
    let result = result.expect("the whole graph is a version")?;
    Ok(ExecuteResult {
        columns: result.columns,
        rows: result.rows,
        counters: UpdateCounters::default(),
    })
}

/// Every scenario passes or fails with a standing query as it does with `execute`.
#[test]
fn opencypher_tck_as_standing_queries() {
    let mut files = Vec::new();
    feature_files(&root().join("features"), &mut files);
    let moves = Moves::default();
    for path in &files {
        for sc in scenarios(path) {
            let followed = run(&sc, &|g, text, params| follow(&moves, g, text, params));
            let name = format!("{} [{}] {}", sc.feature, sc.number, sc.name);
            assert_eq!(followed, run(&sc, &execute), "{name}");
        }
    }
    let (all, incremental) = (moves.all.get(), moves.incremental.get());
    println!("openCypher TCK: {incremental} of {all} moves of standing queries were incremental");
    // (The others have subqueries within subqueries, shortest paths, or results that change as a whole.)
    assert!(
        all > 4000 && incremental * 20 > all * 19,
        "{incremental} of {all}"
    );
}

/// The scenarios that expect an error, each with the step that names it.
fn negative_scenarios() -> Vec<(Scenario, String)> {
    let mut files = Vec::new();
    feature_files(&root().join("features"), &mut files);
    files
        .iter()
        .flat_map(|path| scenarios(path))
        .filter_map(|sc| {
            let step = sc.steps.iter().find(|s| Expected::of(&s.text).is_some())?;
            let text = step.text.clone();
            Some((sc, text))
        })
        .collect()
}

/// An error that a statement would report as `report` with `words` in its message.
fn sample((report, words): (Report, &str)) -> Error {
    let message = format!("query: `a`{words}b`");
    match report {
        Syntax => Error::QuerySyntax {
            message,
            position: 3,
        },
        Argument => Error::InvalidArgument(message),
    }
}

/// The runner accepts an error only if it is the one a scenario names: with every statement
/// failing with some other error, and the graph unchanged, no negative scenario passes.
#[test]
fn a_wrong_error_fails_every_negative_scenario() {
    let negative = negative_scenarios();
    assert!(negative.len() >= 80, "{} cases", negative.len());
    let unrelated = [
        Error::InvalidArgument("query: unknown function nodes()".into()),
        Error::InvalidArgument("query: missing parameter $param".into()),
        Error::QuerySyntax {
            message: "expected an expression, found \")\"".into(),
            position: 7,
        },
        Error::EdgeExists("a".into(), "b".into()),
        Error::RequiresSimpleGraph,
    ];
    for (sc, step) in &negative {
        let expected = Expected::of(step).unwrap();
        let own = REPORTED_AS
            .iter()
            .find(|(detail, _)| *detail == expected.detail)
            .unwrap_or_else(|| panic!("no entry for {}", expected.detail))
            .1;
        // What the errors of every other cause look like, without the words two causes share.
        let others = REPORTED_AS
            .iter()
            .flat_map(|(_, words)| words.iter().copied())
            .filter(|w| !own.contains(w))
            .map(sample);
        for wrong in unrelated.iter().cloned().chain(others) {
            let outcome = run(sc, &|_, _, _| Err(wrong.clone()));
            assert!(
                outcome.is_err(),
                "{} [{}] accepts {wrong:?} as {}",
                sc.feature,
                sc.number,
                expected.detail
            );
        }
        // Its own error passes, but only in its phase.
        let Some(right) = own.first().copied().map(sample) else {
            continue;
        };
        let always = |_: &mut Graph, _: &str, _: &BTreeMap<String, Value>| Err(right.clone());
        let on_rows = |g: &mut Graph, text: &str, params: &BTreeMap<String, Value>| {
            if text.starts_with("MATCH (:`no rows`) ") {
                execute(g, "RETURN 1", params)
            } else {
                Err(right.clone())
            }
        };
        let without_rows = expected.phase != Phase::Run || about_the_page(&right);
        assert_eq!(run(sc, &always).is_ok(), without_rows);
        assert_eq!(run(sc, &on_rows).is_ok(), expected.phase != Phase::Compile);
    }
}

/// Statements with a single fault, for the scenarios whose statement has a second one that
/// another implementation may report first.
#[test]
fn single_faults_are_reported_in_their_phase() {
    let mut g = Graph::directed();
    execute(
        &mut g,
        "CREATE (:Person {age: 3})-[:KNOWS]->(:Person {age: 4})",
        &BTreeMap::new(),
    )
    .unwrap();
    let s = g.commit("");
    for (origin, query, detail, phase) in [
        // The relationship has no type either.
        (
            "Create2 [23]",
            "MATCH ()-[r]->() CREATE ()-[r:T]->()",
            "VariableAlreadyBound",
            Phase::Compile,
        ),
        // The scenario calls `nodes()` with the pattern, which no other function takes either.
        (
            "Pattern1 [24]",
            "MATCH (n) SET n.prop = (n)-[:REL]->()",
            "UnexpectedSyntax",
            Phase::Compile,
        ),
        (
            "Pattern1 [24]",
            "MATCH (n) SET n.prop = head([(n)-[:REL]->()])",
            "UnexpectedSyntax",
            Phase::Compile,
        ),
        // Without the comprehension and the named path of the scenarios.
        (
            "Aggregation6 [5]",
            "MATCH (n) RETURN percentileDisc(0.90, degree(n) + 1)",
            "NumberOutOfRange",
            Phase::Run,
        ),
        (
            "Match1 [8]",
            "MATCH ()-[r*]-() MATCH (r) RETURN r",
            "VariableTypeConflict",
            Phase::Compile,
        ),
    ] {
        let expected = Expected { detail, phase };
        if let Err(why) = check_error(&execute, query, &BTreeMap::new(), &s, &expected) {
            panic!("{origin}: {query}: {why}");
        }
    }
    // TypeConversion1 [5] and what holds of 4 [10]. (`toInteger` and `toFloat` give null, and `toString`
    // the ID of a node, as documented.)
    for (function, invalid) in [
        ("toBoolean", "[], {}, 1.0, n, r, p"),
        ("toString", "[], {}, r, p"),
    ] {
        for value in invalid.split(", ") {
            let query = format!(
                "MATCH p = (n)-[r]->() RETURN [x IN [null, {value}] | {function}(x)] AS list"
            );
            let expected = Expected {
                detail: "InvalidArgumentValue",
                phase: Phase::Run,
            };
            if let Err(why) = check_error(&execute, &query, &BTreeMap::new(), &s, &expected) {
                panic!("{query}: {why}");
            }
        }
    }
    // WithOrderBy4 [20] with a name for its first item: the documented rule accepts it.
    let r = execute(
        &mut s.branch(),
        "MATCH (me:Person)--(you:Person) WITH me.age + you.age AS age, count(*) AS cnt \
         ORDER BY me.age + you.age + count(*) RETURN *",
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(r.rows, [vec![Value::Int(7), Value::Int(2)]]);
}
