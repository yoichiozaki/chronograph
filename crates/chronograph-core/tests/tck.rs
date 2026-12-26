//! Runs the vendored subset of the openCypher Technology Compatibility Kit (`tests/data/tck`, see its
//! README) against [`execute`]: every scenario of every feature file, with the scenarios listed
//! in `tests/data/tck/exclusions.txt` expected to fail (each with its reason). A scenario that is
//! not excluded must pass and an excluded one must fail, so the list stays exact.
//!
//! The runner reads the Gherkin subset the TCK uses (scenarios and outlines, doc strings,
//! tables, tags and comments). Nodes in results are compared through the graph after the query
//! (an ID names a node whose labels and properties must equal the expected ones), relationships
//! likewise (`[u, v]` names an edge with the expected type and properties), and side effects are
//! counted as the TCK defines them: nodes, relationships, `(element, key, value)` properties and
//! distinct labels before and after.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chronograph_core::{ExecuteResult, Graph, Result, Snapshot, Value, execute};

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
    Path,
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
                let mut depth = 0;
                while self.i < self.s.len() {
                    match self.s[self.i] {
                        b'<' => depth += 1,
                        b'>' if self.s.get(self.i.wrapping_sub(1)) != Some(&b'-') => {
                            depth -= 1;
                            if depth == 0 {
                                self.i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
                Ok(Tv::Path)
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

/// Splits a table row into its cells (`\|` is a literal bar).
fn cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|');
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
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
        if t.starts_with("Feature:") {
            continue;
        }
        if t.starts_with("Examples:") {
            in_examples = true;
            continue;
        }
        let Some((scenario, examples)) = out.last_mut() else {
            continue;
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
    for (s, examples) in out {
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

/// Runs one scenario; `Err` describes why it does not pass.
fn run(sc: &Scenario) -> std::result::Result<(), String> {
    let mut g = Graph::directed();
    let mut params = BTreeMap::new();
    let mut before: Option<Snapshot> = None;
    let mut last: Option<Result<ExecuteResult>> = None;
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
            let result = execute(&mut g, q, &params);
            if result.is_err() && g.has_uncommitted_edits() {
                return Err("a failed statement changed the workspace".into());
            }
            after = Some(g.commit("after"));
            if t == "executing query:" {
                before = Some(b);
            }
            last = Some(result);
            continue;
        }
        let result = last.as_ref().ok_or("no query before the expectation")?;
        let snap = after.as_ref().expect("after a query");
        if let Some(rest) = t.strip_prefix("a ").or_else(|| t.strip_prefix("an "))
            && rest.contains(" should be raised at ")
        {
            return match result {
                Err(_) => {
                    let b = before.as_ref().unwrap();
                    if b.content_digest() != snap.content_digest() {
                        Err("the failed statement changed the graph".into())
                    } else {
                        Ok(())
                    }
                }
                Ok(r) => Err(format!("expected an error ({rest}), got {:?}", r.rows)),
            };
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
            let failure = run(&sc).err();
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
            (Some(_), Some((_, reason))) => {
                excluded_failing += 1;
                let category = reason.split(':').next().unwrap_or(reason).trim().to_owned();
                *by_reason.entry(category).or_default() += 1;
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
