//! Random statements on random graphs against an independent reference interpreter on map
//! models: after `execute`, the workspace equals the model graph, and the rows and counters
//! equal the model's; a statement the model rejects must fail and leave the workspace
//! unchanged. The interpreter shares no code with the engine: it works on its own statement
//! tree (rendered to text for `execute`) and plain ordered maps, clause by clause, with the
//! documented semantics (row order, MERGE row by row, atomic SET with conflicts, DELETE
//! constraints, generated IDs, label and weight mapping, counters).
//!
//! `CHRONOGRAPH_PROPTEST_CASES` sets the number of statements (default 1,000) and
//! `CHRONOGRAPH_PROPTEST_SEED` the seed.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::{Attrs, Graph, UpdateCounters, Value, execute};
use common::Rng;

type Props = BTreeMap<String, Value>;

/// The model graph: node attributes by ID, and edges (canonical keys) with weight and
/// attributes.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    directed: bool,
    nodes: BTreeMap<String, Props>,
    edges: BTreeMap<(String, String), (u64, Props)>,
}

impl Model {
    fn key(&self, u: &str, v: &str) -> (String, String) {
        if self.directed || u <= v {
            (u.into(), v.into())
        } else {
            (v.into(), u.into())
        }
    }

    fn labels(&self, id: &str) -> Vec<String> {
        let attrs = &self.nodes[id];
        let mut out = Vec::new();
        if let Some(Value::Str(s)) = attrs.get("label") {
            out.push(s.to_string());
        }
        if let Some(Value::List(items)) = attrs.get("labels") {
            for item in items.iter() {
                if let Value::Str(s) = item
                    && !out.contains(&s.to_string())
                {
                    out.push(s.to_string());
                }
            }
        }
        out
    }

    /// Neighbors of `a` in ID order as (neighbor, edge key), like `(a)-[r]->(b)` follows them.
    fn out(&self, a: &str) -> Vec<(String, (String, String))> {
        let mut out: Vec<(String, (String, String))> = Vec::new();
        for (u, v) in self.edges.keys() {
            if u == a {
                out.push((v.clone(), (u.clone(), v.clone())));
            } else if !self.directed && v == a {
                out.push((u.clone(), (u.clone(), v.clone())));
            }
        }
        out.sort();
        out
    }

    fn incident(&self, a: &str) -> BTreeSet<(String, String)> {
        self.edges
            .keys()
            .filter(|(u, v)| u == a || v == a)
            .cloned()
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Mv {
    Null,
    Int(i64),
    Node(String),
    /// An edge and how often the statement had deleted an edge between its ends when this
    /// reference was taken: another one created since then is not the edge it means.
    Edge(String, String, u64),
}

#[derive(Clone, Debug)]
enum Ex {
    Int(i64),
    Null,
    Var(&'static str),
    Prop(&'static str, &'static str),
    Add(Box<Ex>, i64),
}

#[derive(Clone, Debug)]
enum SetI {
    Prop(&'static str, &'static str, Ex),
    Plus(&'static str, Vec<(&'static str, Ex)>),
    Replace(&'static str, Vec<(&'static str, Ex)>),
    /// `a = b`, or `a += b` (`true`), for the variables of two elements.
    Copy(&'static str, &'static str, bool),
    Label(&'static str, &'static str),
}

#[derive(Clone, Debug)]
enum RemI {
    Prop(&'static str, &'static str),
    Label(&'static str, &'static str),
}

/// A condition on a property of a node: its key, and what its value must be.
#[derive(Clone, Debug)]
enum Cond {
    /// `=`, `<`, `<=`, `>` or `>=` a value.
    Is(&'static str, &'static str, Ex),
    In(&'static str, Vec<Ex>),
}

#[derive(Clone, Debug)]
enum Clause {
    MatchNode {
        optional: bool,
        var: &'static str,
        label: Option<&'static str>,
        prop: Option<(&'static str, i64)>,
        cond: Option<Cond>,
    },
    MatchEdge {
        a: &'static str,
        r: &'static str,
        b: &'static str,
        ty: Option<&'static str>,
        /// A property of `b`.
        prop: Option<(&'static str, i64)>,
    },
    Unwind(Vec<Option<i64>>, &'static str),
    CreateNode {
        var: &'static str,
        label: Option<&'static str>,
        props: Vec<(&'static str, Ex)>,
    },
    CreateEdge {
        a: &'static str,
        b: &'static str,
        r: Option<&'static str>,
        props: Vec<(&'static str, Ex)>,
        weight: Option<Ex>,
    },
    Merge {
        var: &'static str,
        label: &'static str,
        key: &'static str,
        value: Ex,
        on_create: Vec<SetI>,
        on_match: Vec<SetI>,
    },
    /// `MERGE (a)-[r:T {p: ..., weight: ...}]->(b)` between bound nodes.
    MergeEdge {
        a: &'static str,
        b: &'static str,
        r: &'static str,
        prop: Option<Ex>,
        weight: Option<Ex>,
        on_create: Vec<SetI>,
        on_match: Vec<SetI>,
    },
    /// `FOREACH (var IN [items] | body)`.
    Foreach {
        var: &'static str,
        items: Vec<Ex>,
        body: Vec<Clause>,
    },
    /// `WITH` of variables.
    With(Vec<&'static str>),
    Set(Vec<SetI>),
    Remove(Vec<RemI>),
    /// `DELETE` or `DETACH DELETE` (`true`) of variables, one by one or (`true`) as a list.
    Delete(bool, Vec<&'static str>, bool),
    Return(Vec<Ex>),
    Count,
}

fn ex_text(e: &Ex) -> String {
    match e {
        Ex::Int(k) => k.to_string(),
        Ex::Null => "null".into(),
        Ex::Var(v) => (*v).into(),
        Ex::Prop(v, k) => format!("{v}.{k}"),
        Ex::Add(e, k) => format!("({} + {k})", ex_text(e)),
    }
}

fn map_text(items: &[(&str, Ex)]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|(k, e)| format!("{k}: {}", ex_text(e)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

fn set_text(items: &[SetI]) -> String {
    items
        .iter()
        .map(|i| match i {
            SetI::Prop(v, k, e) => format!("{v}.{k} = {}", ex_text(e)),
            SetI::Plus(v, m) => format!("{v} += {}", map_text(m)),
            SetI::Replace(v, m) => format!("{v} = {}", map_text(m)),
            SetI::Copy(v, s, plus) => format!("{v} {}= {s}", if *plus { "+" } else { "" }),
            SetI::Label(v, l) => format!("{v}:{l}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn text(clauses: &[Clause]) -> String {
    let mut out = Vec::new();
    for c in clauses {
        out.push(match c {
            Clause::MatchNode {
                optional,
                var,
                label,
                prop,
                cond,
            } => format!(
                "{}MATCH ({var}{}{}){}",
                if *optional { "OPTIONAL " } else { "" },
                label.map(|l| format!(":{l}")).unwrap_or_default(),
                prop.map(|(k, v)| format!(" {{{k}: {v}}}"))
                    .unwrap_or_default(),
                match cond {
                    None => String::new(),
                    Some(Cond::Is(k, op, e)) => format!(" WHERE {var}.{k} {op} {}", ex_text(e)),
                    Some(Cond::In(k, items)) => {
                        let items: Vec<String> = items.iter().map(ex_text).collect();
                        format!(" WHERE {var}.{k} IN [{}]", items.join(", "))
                    }
                }
            ),
            Clause::MatchEdge { a, r, b, ty, prop } => format!(
                "MATCH ({a})-[{r}{}]->({b}{})",
                ty.map(|t| format!(":{t}")).unwrap_or_default(),
                prop.map(|(k, v)| format!(" {{{k}: {v}}}"))
                    .unwrap_or_default()
            ),
            Clause::Unwind(items, var) => {
                let items: Vec<String> = items
                    .iter()
                    .map(|x| x.map_or("null".into(), |k| k.to_string()))
                    .collect();
                format!("UNWIND [{}] AS {var}", items.join(", "))
            }
            Clause::CreateNode { var, label, props } => format!(
                "CREATE ({var}{} {})",
                label.map(|l| format!(":{l}")).unwrap_or_default(),
                map_text(props)
            ),
            Clause::CreateEdge {
                a,
                b,
                r,
                props,
                weight,
            } => {
                let mut items = props.clone();
                if let Some(w) = weight {
                    items.push(("weight", w.clone()));
                }
                format!(
                    "CREATE ({a})-[{}:T {}]->({b})",
                    r.unwrap_or(""),
                    map_text(&items)
                )
            }
            Clause::Merge {
                var,
                label,
                key,
                value,
                on_create,
                on_match,
            } => {
                let mut t = format!("MERGE ({var}:{label} {{{key}: {}}})", ex_text(value));
                if !on_create.is_empty() {
                    t += &format!(" ON CREATE SET {}", set_text(on_create));
                }
                if !on_match.is_empty() {
                    t += &format!(" ON MATCH SET {}", set_text(on_match));
                }
                t
            }
            Clause::MergeEdge {
                a,
                b,
                r,
                prop,
                weight,
                on_create,
                on_match,
            } => {
                let props = prop.iter().map(|x| ("p", x.clone()));
                let weight = weight.iter().map(|x| ("weight", x.clone()));
                let map: Vec<(&str, Ex)> = props.chain(weight).collect();
                let mut t = format!("MERGE ({a})-[{r}:T {}]->({b})", map_text(&map));
                if !on_create.is_empty() {
                    t += &format!(" ON CREATE SET {}", set_text(on_create));
                }
                if !on_match.is_empty() {
                    t += &format!(" ON MATCH SET {}", set_text(on_match));
                }
                t
            }
            Clause::Foreach { var, items, body } => {
                let items: Vec<String> = items.iter().map(ex_text).collect();
                format!("FOREACH ({var} IN [{}] | {})", items.join(", "), text(body))
            }
            Clause::With(vars) => format!("WITH {}", vars.join(", ")),
            Clause::Set(items) => format!("SET {}", set_text(items)),
            Clause::Remove(items) => format!(
                "REMOVE {}",
                items
                    .iter()
                    .map(|i| match i {
                        RemI::Prop(v, k) => format!("{v}.{k}"),
                        RemI::Label(v, l) => format!("{v}:{l}"),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Clause::Delete(detach, vars, listed) => {
                let detach = if *detach { "DETACH " } else { "" };
                let targets = vars.join(", ");
                if *listed {
                    format!("{detach}DELETE [{targets}, null]")
                } else {
                    format!("{detach}DELETE {targets}")
                }
            }
            Clause::Return(items) => format!(
                "RETURN {}",
                items
                    .iter()
                    .enumerate()
                    .map(|(i, e)| format!("{} AS c{i}", ex_text(e)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Clause::Count => "RETURN count(*) AS c".into(),
        });
    }
    out.join(" ")
}

/// Why the model rejects a statement.
#[derive(Debug)]
struct Fail(String);

type Row = BTreeMap<&'static str, Mv>;

/// The reference interpreter: one statement on a model.
struct Interp {
    m: Model,
    counters: UpdateCounters,
    /// IDs of the nodes at the start of the statement, and those it created.
    taken: BTreeSet<String>,
    next_id: u64,
    /// How often an edge between two nodes was deleted.
    deleted: BTreeMap<(String, String), u64>,
}

impl Interp {
    fn new(m: &Model) -> Self {
        Interp {
            taken: m.nodes.keys().cloned().collect(),
            next_id: m.nodes.len() as u64,
            m: m.clone(),
            counters: UpdateCounters::default(),
            deleted: BTreeMap::new(),
        }
    }

    /// The value of a variable: null if it names an element that was deleted, however many
    /// clauses, iterations and rows ago.
    fn look(&self, row: &Row, v: &str) -> Mv {
        match &row[v] {
            Mv::Node(id) if !self.m.nodes.contains_key(id) => Mv::Null,
            Mv::Edge(a, b, n)
                if self.edge((a.clone(), b.clone())) != Mv::Edge(a.clone(), b.clone(), *n) =>
            {
                Mv::Null
            }
            value => value.clone(),
        }
    }

    /// The edge between two nodes as it is now, or null without one.
    fn edge(&self, key: (String, String)) -> Mv {
        if !self.m.edges.contains_key(&key) {
            return Mv::Null;
        }
        let deleted = self.deleted.get(&key).copied().unwrap_or(0);
        Mv::Edge(key.0, key.1, deleted)
    }

    fn eval(&self, e: &Ex, row: &Row) -> Mv {
        match e {
            Ex::Int(k) => Mv::Int(*k),
            Ex::Null => Mv::Null,
            Ex::Var(v) => self.look(row, v),
            Ex::Prop(v, k) => {
                let attrs = match self.look(row, v) {
                    Mv::Node(id) => self.m.nodes.get(&id),
                    Mv::Edge(a, b, _) => self.m.edges.get(&(a, b)).map(|e| &e.1),
                    _ => None,
                };
                match attrs.and_then(|a| a.get(*k)) {
                    Some(Value::Int(x)) => Mv::Int(*x),
                    _ => Mv::Null,
                }
            }
            Ex::Add(e, k) => match self.eval(e, row) {
                Mv::Int(x) => Mv::Int(x + k),
                _ => Mv::Null,
            },
        }
    }

    fn node_fits(&self, id: &str, label: Option<&str>, prop: Option<(&str, i64)>) -> bool {
        label.is_none_or(|l| self.m.labels(id).iter().any(|x| x == l))
            && prop.is_none_or(|(k, v)| self.m.nodes[id].get(k) == Some(&Value::Int(v)))
    }

    fn cond_fits(&self, id: &str, cond: &Cond, row: &Row) -> bool {
        let (key, wanted) = match cond {
            Cond::Is(k, _, e) => (*k, vec![self.eval(e, row)]),
            Cond::In(k, items) => (*k, items.iter().map(|e| self.eval(e, row)).collect()),
        };
        let Some(Value::Int(have)) = self.m.nodes[id].get(key) else {
            return false;
        };
        wanted.iter().any(|want| {
            let Mv::Int(want) = want else { return false };
            match cond {
                Cond::Is(_, "<", _) => have < want,
                Cond::Is(_, "<=", _) => have <= want,
                Cond::Is(_, ">", _) => have > want,
                Cond::Is(_, ">=", _) => have >= want,
                _ => have == want,
            }
        })
    }

    fn fresh_id(&mut self) -> String {
        loop {
            let id = self.next_id.to_string();
            self.next_id += 1;
            if self.taken.insert(id.clone()) {
                return id;
            }
        }
    }

    /// Writes `labels` to a node's attributes like the engine: missing ones are appended to the
    /// `labels` list.
    fn add_labels(&mut self, id: &str, labels: &[&str]) -> Result<u64, Fail> {
        let have = self.m.labels(id);
        let missing: Vec<&str> = labels
            .iter()
            .copied()
            .filter(|l| !have.iter().any(|h| h == l))
            .collect();
        if missing.is_empty() {
            return Ok(0);
        }
        let attrs = self.m.nodes.get_mut(id).unwrap();
        let mut list = match attrs.get("labels") {
            None => Vec::new(),
            Some(Value::List(items)) => items.to_vec(),
            Some(_) => return Err(Fail("labels is not a list".into())),
        };
        list.extend(missing.iter().map(|l| Value::from(*l)));
        attrs.insert("labels".into(), Value::from(list));
        Ok(missing.len() as u64)
    }

    fn remove_label(&mut self, id: &str, label: &str) -> u64 {
        if !self.m.labels(id).iter().any(|l| l == label) {
            return 0;
        }
        let attrs = self.m.nodes.get_mut(id).unwrap();
        if attrs.get("label") == Some(&Value::from(label)) {
            attrs.remove("label");
        }
        if let Some(Value::List(items)) = attrs.get("labels") {
            let kept: Vec<Value> = items
                .iter()
                .filter(|x| **x != Value::from(label))
                .cloned()
                .collect();
            if kept.is_empty() {
                attrs.remove("labels");
            } else {
                attrs.insert("labels".into(), Value::from(kept));
            }
        }
        1
    }

    /// One atomic SET (or ON CREATE / ON MATCH SET) over `rows`: what every item demands of the
    /// properties of an element, then for each property whether all demands agree.
    fn set(&mut self, items: &[SetI], rows: &[Row]) -> Result<(), Fail> {
        #[derive(Default)]
        struct Demands {
            /// Properties set one by one (`None`: to null).
            single: Vec<(String, Option<Value>)>,
            /// Maps that replace every property.
            whole: Vec<BTreeMap<String, Option<Value>>>,
        }
        let mut demands: BTreeMap<Mv2, Demands> = BTreeMap::new();
        let mut labels: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for row in rows {
            for item in items {
                let var = match item {
                    SetI::Prop(v, ..)
                    | SetI::Plus(v, _)
                    | SetI::Replace(v, _)
                    | SetI::Copy(v, ..)
                    | SetI::Label(v, _) => v,
                };
                let Some(e) = Mv2::of(&self.look(row, var)) else {
                    continue;
                };
                let value = |x: &Ex| match self.eval(x, row) {
                    Mv::Int(k) => Some(Value::Int(k)),
                    _ => None,
                };
                let written = |map: &[(&'static str, Ex)]| -> BTreeMap<String, Option<Value>> {
                    map.iter().map(|(k, x)| (k.to_string(), value(x))).collect()
                };
                let of = demands.entry(e.clone()).or_default();
                match item {
                    SetI::Prop(_, k, x) => of.single.push((k.to_string(), value(x))),
                    SetI::Plus(_, map) => of.single.extend(written(map)),
                    SetI::Replace(_, map) => of.whole.push(written(map)),
                    SetI::Copy(_, source, plus) => {
                        // Labels, types and weights are no properties to copy; an attribute
                        // that happens to be called `weight` is one for a node only, since the
                        // property of that name is the weight of a relationship.
                        let (attrs, skip): (&Props, &[&str]) =
                            match (Mv2::of(&self.look(row, source)), &e) {
                                (Some(Mv2::Node(id)), _) => {
                                    (&self.m.nodes[&id], &["label", "labels"])
                                }
                                (Some(Mv2::Edge(a, b)), Mv2::Node(_)) => {
                                    (&self.m.edges[&(a, b)].1, &["type"])
                                }
                                (Some(Mv2::Edge(a, b)), Mv2::Edge(..)) => {
                                    (&self.m.edges[&(a, b)].1, &["type", "weight"])
                                }
                                (None, _) if *plus => continue,
                                (None, _) => return Err(Fail("SET = null".into())),
                            };
                        let copied = attrs.iter().filter(|(k, _)| !skip.contains(&k.as_str()));
                        let copied = copied.map(|(k, v)| (k.clone(), Some(v.clone())));
                        if *plus {
                            of.single.extend(copied);
                        } else {
                            of.whole.push(copied.collect());
                        }
                    }
                    SetI::Label(_, l) => {
                        let Mv2::Node(id) = &e else {
                            return Err(Fail("label on a relationship".into()));
                        };
                        let list = labels.entry(id.clone()).or_default();
                        if !list.contains(l) {
                            list.push(l);
                        }
                    }
                }
            }
        }
        // (element, key) -> value (None removes).
        let mut writes: Vec<((Mv2, String), Option<Value>)> = Vec::new();
        for (e, Demands { single, whole }) in demands {
            let (current, kept): (&Props, &[&str]) = match &e {
                Mv2::Node(id) => (&self.m.nodes[id], &["label", "labels"]),
                Mv2::Edge(a, b) => (
                    &self.m.edges[&(a.clone(), b.clone())].1,
                    &["type", "weight"],
                ),
            };
            let mut keys: BTreeSet<&String> = single.iter().map(|(k, _)| k).collect();
            keys.extend(whole.iter().flat_map(|m| m.keys()));
            if !whole.is_empty() {
                keys.extend(current.keys());
            }
            for k in keys {
                let mut wanted: Vec<Option<Value>> = Vec::new();
                wanted.extend(
                    single
                        .iter()
                        .filter(|(x, _)| x == k)
                        .map(|(_, v)| v.clone()),
                );
                for map in &whole {
                    match map.get(k) {
                        Some(v) => wanted.push(v.clone()),
                        // Left out: null, unless it is no property.
                        None if !kept.contains(&k.as_str()) => wanted.push(None),
                        None => {}
                    }
                }
                let Some(first) = wanted.first() else {
                    continue;
                };
                if matches!(e, Mv2::Edge(..))
                    && k == "weight"
                    && !matches!(first, Some(Value::Int(w)) if *w >= 0)
                {
                    return Err(Fail("invalid weight".into()));
                }
                if wanted.iter().any(|v| v != first) {
                    return Err(Fail("conflicting SET".into()));
                }
                writes.push(((e.clone(), k.clone()), first.clone()));
            }
        }
        for ((e, k), v) in writes {
            match e {
                Mv2::Node(id) => {
                    let attrs = self.m.nodes.get_mut(&id).unwrap();
                    if write(attrs, &k, v) {
                        self.counters.properties_set += 1;
                    }
                }
                Mv2::Edge(a, b) => {
                    let edge = self.m.edges.get_mut(&(a, b)).unwrap();
                    if k == "weight" {
                        let Some(Value::Int(w)) = v else {
                            unreachable!()
                        };
                        if edge.0 != w as u64 {
                            edge.0 = w as u64;
                            self.counters.properties_set += 1;
                        }
                    } else if write(&mut edge.1, &k, v) {
                        self.counters.properties_set += 1;
                    }
                }
            }
        }
        for (id, ls) in labels {
            self.counters.labels_added += self.add_labels(&id, &ls)?;
        }
        Ok(())
    }

    fn create_node(
        &mut self,
        label: Option<&str>,
        props: &[(&str, Ex)],
        row: &Row,
        merge: bool,
    ) -> Result<String, Fail> {
        let mut attrs = Props::new();
        for (k, x) in props {
            match self.eval(x, row) {
                Mv::Int(v) => {
                    attrs.insert((*k).into(), Value::Int(v));
                }
                _ if merge => return Err(Fail("MERGE with null".into())),
                _ => {}
            }
        }
        let id = self.fresh_id();
        self.counters.nodes_created += 1;
        self.counters.properties_set += attrs.len() as u64;
        self.m.nodes.insert(id.clone(), attrs);
        if let Some(l) = label {
            self.counters.labels_added += self.add_labels(&id, &[l])?;
        }
        Ok(id)
    }

    fn run(&mut self, clauses: &[Clause]) -> Result<Vec<Vec<Value>>, Fail> {
        let mut rows: Vec<Row> = vec![Row::new()];
        for c in clauses {
            rows = match c {
                Clause::Return(items) => {
                    let value = |e: &Ex, row: &Row| match self.eval(e, row) {
                        Mv::Null => Value::Null,
                        Mv::Int(k) => Value::Int(k),
                        Mv::Node(id) => Value::from(id.as_str()),
                        Mv::Edge(a, b, _) => {
                            Value::from(vec![Value::from(a.as_str()), Value::from(b.as_str())])
                        }
                    };
                    return Ok(rows
                        .iter()
                        .map(|row| items.iter().map(|e| value(e, row)).collect())
                        .collect());
                }
                Clause::Count => return Ok(vec![vec![Value::Int(rows.len() as i64)]]),
                _ => self.step(c, rows)?,
            };
        }
        Ok(Vec::new())
    }

    /// The rows after one clause.
    fn step(&mut self, c: &Clause, rows: Vec<Row>) -> Result<Vec<Row>, Fail> {
        Ok(match c {
            Clause::Return(_) | Clause::Count => unreachable!("the last clause"),
            Clause::With(vars) => rows
                .iter()
                .map(|row| vars.iter().map(|v| (*v, self.look(row, v))).collect())
                .collect(),
            Clause::Foreach { var, items, body } => {
                for row in &rows {
                    let items: Vec<Mv> = items.iter().map(|e| self.eval(e, row)).collect();
                    for item in items {
                        let mut inner = row.clone();
                        inner.insert(var, item);
                        let mut inner = vec![inner];
                        for c in body {
                            inner = self.step(c, inner)?;
                        }
                    }
                }
                rows
            }
            Clause::MatchNode {
                optional,
                var,
                label,
                prop,
                cond,
            } => {
                let mut out = Vec::new();
                for row in rows {
                    let bound = row.get(var).map(|_| self.look(&row, var));
                    let candidates: Vec<String> = match bound {
                        Some(Mv::Node(id)) => vec![id],
                        Some(_) => Vec::new(),
                        None => self.m.nodes.keys().cloned().collect(),
                    };
                    let mut found = false;
                    for id in candidates {
                        let cond_fits = |c| self.cond_fits(&id, c, &row);
                        if self.node_fits(&id, *label, *prop) && cond.as_ref().is_none_or(cond_fits)
                        {
                            found = true;
                            let mut r = row.clone();
                            r.insert(var, Mv::Node(id));
                            out.push(r);
                        }
                    }
                    if !found && *optional {
                        let mut r = row.clone();
                        r.entry(var).or_insert(Mv::Null);
                        out.push(r);
                    }
                }
                out
            }
            Clause::MatchEdge { a, r, b, ty, prop } => {
                let mut out = Vec::new();
                for row in rows {
                    let bound = |v: &str| row.get(v).map(|_| self.look(&row, v));
                    let starts: Vec<String> = match bound(a) {
                        Some(Mv::Node(id)) => vec![id],
                        Some(_) => Vec::new(),
                        None => self.m.nodes.keys().cloned().collect(),
                    };
                    for s in starts {
                        for (n, key) in self.m.out(&s) {
                            if let Some(t) = ty
                                && self.m.edges[&key].1.get("type") != Some(&Value::from(*t))
                            {
                                continue;
                            }
                            if bound(b).is_some_and(|b| b != Mv::Node(n.clone()))
                                || !self.node_fits(&n, None, *prop)
                            {
                                continue;
                            }
                            let mut x = row.clone();
                            x.insert(a, Mv::Node(s.clone()));
                            x.insert(r, self.edge(key));
                            x.insert(b, Mv::Node(n));
                            out.push(x);
                        }
                    }
                }
                out
            }
            Clause::Unwind(items, var) => {
                let mut out = Vec::new();
                for row in rows {
                    for item in items {
                        let mut x = row.clone();
                        x.insert(var, item.map_or(Mv::Null, Mv::Int));
                        out.push(x);
                    }
                }
                out
            }
            Clause::CreateNode { var, label, props } => {
                let mut out = Vec::new();
                for mut row in rows {
                    let id = self.create_node(*label, props, &row, false)?;
                    row.insert(var, Mv::Node(id));
                    out.push(row);
                }
                out
            }
            Clause::CreateEdge {
                a,
                b,
                r,
                props,
                weight,
            } => {
                let mut out = Vec::new();
                for mut row in rows {
                    let (Mv::Node(u), Mv::Node(v)) = (self.look(&row, a), self.look(&row, b))
                    else {
                        return Err(Fail("CREATE at a null node".into()));
                    };
                    let key = self.m.key(&u, &v);
                    let mut attrs = Props::new();
                    for (k, x) in props {
                        if let Mv::Int(v) = self.eval(x, &row) {
                            attrs.insert((*k).into(), Value::Int(v));
                        }
                    }
                    let w = match weight.as_ref().map(|w| self.eval(w, &row)) {
                        Some(Mv::Int(w)) if w < 0 => {
                            return Err(Fail("negative weight".into()));
                        }
                        Some(Mv::Int(w)) => Some(w as u64),
                        _ => None,
                    };
                    if self.m.edges.contains_key(&key) {
                        return Err(Fail("edge exists".into()));
                    }
                    self.counters.edges_created += 1;
                    self.counters.properties_set += attrs.len() as u64 + u64::from(w.is_some());
                    attrs.insert("type".into(), Value::from("T"));
                    self.m.edges.insert(key.clone(), (w.unwrap_or(1), attrs));
                    if let Some(r) = r {
                        row.insert(r, self.edge(key));
                    }
                    out.push(row);
                }
                out
            }
            Clause::Merge {
                var,
                label,
                key,
                value,
                on_create,
                on_match,
            } => {
                let mut out = Vec::new();
                for mut row in rows {
                    let want = self.eval(value, &row);
                    let found: Vec<String> = match want {
                        Mv::Int(v) => self
                            .m
                            .nodes
                            .keys()
                            .filter(|id| self.node_fits(id, Some(label), Some((key, v))))
                            .cloned()
                            .collect(),
                        _ => Vec::new(),
                    };
                    if found.is_empty() {
                        let id =
                            self.create_node(Some(label), &[(key, value.clone())], &row, true)?;
                        row.insert(var, Mv::Node(id));
                        self.set(on_create, std::slice::from_ref(&row))?;
                        out.push(row);
                    } else {
                        let matched: Vec<Row> = found
                            .into_iter()
                            .map(|id| {
                                let mut r = row.clone();
                                r.insert(var, Mv::Node(id));
                                r
                            })
                            .collect();
                        self.set(on_match, &matched)?;
                        out.extend(matched);
                    }
                }
                out
            }
            Clause::MergeEdge {
                a,
                b,
                r,
                prop,
                weight,
                on_create,
                on_match,
            } => {
                let mut out = Vec::new();
                for mut row in rows {
                    let (Mv::Node(u), Mv::Node(v)) = (self.look(&row, a), self.look(&row, b))
                    else {
                        return Err(Fail("MERGE at a null node".into()));
                    };
                    let key = self.m.key(&u, &v);
                    // A null property matches nothing and cannot be created; a weight is a
                    // nonnegative integer.
                    let int = |x: &Option<Ex>| match x.as_ref().map(|x| self.eval(x, &row)) {
                        None => Ok(None),
                        Some(Mv::Int(k)) => Ok(Some(k)),
                        Some(_) => Err(Fail("MERGE with null".into())),
                    };
                    let (prop, weight) = (int(prop)?, int(weight)?);
                    if weight.is_some_and(|w| w < 0) {
                        return Err(Fail("negative weight".into()));
                    }
                    let fits = self.m.edges.get(&key).map(|(w, attrs)| {
                        attrs.get("type") == Some(&Value::from("T"))
                            && prop.is_none_or(|p| attrs.get("p") == Some(&Value::Int(p)))
                            && weight.is_none_or(|x| x as u64 == *w)
                    });
                    let actions = match fits {
                        Some(true) => on_match,
                        Some(false) => return Err(Fail("edge exists".into())),
                        None => {
                            let mut attrs = Props::new();
                            attrs.extend(prop.map(|p| ("p".to_string(), Value::Int(p))));
                            self.counters.edges_created += 1;
                            self.counters.properties_set +=
                                attrs.len() as u64 + u64::from(weight.is_some());
                            attrs.insert("type".into(), Value::from("T"));
                            let weight = weight.map_or(1, |w| w as u64);
                            self.m.edges.insert(key.clone(), (weight, attrs));
                            on_create
                        }
                    };
                    row.insert(r, self.edge(key));
                    self.set(actions, std::slice::from_ref(&row))?;
                    out.push(row);
                }
                out
            }
            Clause::Set(items) => {
                self.set(items, &rows)?;
                rows
            }
            Clause::Remove(items) => {
                let mut removals: BTreeSet<(Mv2, &str)> = BTreeSet::new();
                let mut labels: BTreeMap<String, Vec<&str>> = BTreeMap::new();
                for row in &rows {
                    for item in items {
                        match item {
                            RemI::Prop(v, k) => {
                                if let Some(e) = Mv2::of(&self.look(row, v)) {
                                    if matches!(e, Mv2::Edge(..)) && *k == "weight" {
                                        return Err(Fail("REMOVE weight".into()));
                                    }
                                    removals.insert((e, k));
                                }
                            }
                            RemI::Label(v, l) => match Mv2::of(&self.look(row, v)) {
                                Some(Mv2::Node(id)) => {
                                    let list = labels.entry(id).or_default();
                                    if !list.contains(l) {
                                        list.push(l);
                                    }
                                }
                                Some(Mv2::Edge(..)) => {
                                    return Err(Fail("label on a relationship".into()));
                                }
                                None => {}
                            },
                        }
                    }
                }
                for (e, k) in removals {
                    let attrs = match e {
                        Mv2::Node(id) => self.m.nodes.get_mut(&id).unwrap(),
                        Mv2::Edge(a, b) => &mut self.m.edges.get_mut(&(a, b)).unwrap().1,
                    };
                    if attrs.remove(k).is_some() {
                        self.counters.properties_set += 1;
                    }
                }
                for (id, ls) in labels {
                    for l in ls {
                        self.counters.labels_removed += self.remove_label(&id, l);
                    }
                }
                rows
            }
            Clause::Delete(detach, vars, _) => {
                let mut nodes = BTreeSet::new();
                let mut edges = BTreeSet::new();
                for row in &rows {
                    for v in vars {
                        match self.look(row, v) {
                            Mv::Node(id) => {
                                nodes.insert(id);
                            }
                            Mv::Edge(a, b, _) => {
                                edges.insert((a, b));
                            }
                            Mv::Null => {}
                            Mv::Int(_) => return Err(Fail("DELETE of an integer".into())),
                        }
                    }
                }
                for n in &nodes {
                    for e in self.m.incident(n) {
                        if *detach {
                            edges.insert(e);
                        } else if !edges.contains(&e) {
                            return Err(Fail("node still has relationships".into()));
                        }
                    }
                }
                for e in &edges {
                    if self.m.edges.remove(e).is_some() {
                        self.counters.edges_deleted += 1;
                        *self.deleted.entry(e.clone()).or_default() += 1;
                    }
                }
                for n in &nodes {
                    if self.m.nodes.remove(n).is_some() {
                        self.counters.nodes_deleted += 1;
                    }
                }
                // (`look` finds that they are gone.)
                rows
            }
        })
    }
}

/// An element whose properties change (a node or an edge key), ordered like the engine applies
/// changes (the order does not change the outcome).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mv2 {
    Node(String),
    Edge(String, String),
}

impl Mv2 {
    fn of(v: &Mv) -> Option<Mv2> {
        match v {
            Mv::Node(id) => Some(Mv2::Node(id.clone())),
            Mv::Edge(a, b, _) => Some(Mv2::Edge(a.clone(), b.clone())),
            _ => None,
        }
    }
}

const KEYS: [&str; 2] = ["p", "q"];
const LABELS: [&str; 2] = ["L", "M"];

fn write(attrs: &mut Props, k: &str, v: Option<Value>) -> bool {
    match v {
        Some(v) => attrs.insert(k.into(), v.clone()) != Some(v),
        None => attrs.remove(k).is_some(),
    }
}

/// A random small graph, as a model and as a workspace with the same content.
fn random_graph(rng: &mut Rng) -> (Model, Graph) {
    let directed = rng.below(4) != 0;
    let mut m = Model {
        directed,
        nodes: BTreeMap::new(),
        edges: BTreeMap::new(),
    };
    let pool = ["0", "1", "2", "3", "5", "a", "b", "c"];
    for id in pool {
        if rng.below(3) == 0 {
            continue;
        }
        let mut attrs = Props::new();
        for k in KEYS {
            if rng.below(2) == 0 {
                attrs.insert(k.into(), Value::Int(rng.below(4) as i64));
            }
        }
        match rng.below(4) {
            0 => {
                attrs.insert(
                    "labels".into(),
                    Value::from(vec![Value::from(*rng.pick(&LABELS))]),
                );
            }
            1 => {
                attrs.insert("label".into(), Value::from(*rng.pick(&LABELS)));
            }
            _ => {}
        }
        m.nodes.insert(id.into(), attrs);
    }
    let ids: Vec<String> = m.nodes.keys().cloned().collect();
    if !ids.is_empty() {
        for _ in 0..rng.below(8) {
            let (u, v) = (rng.pick(&ids).clone(), rng.pick(&ids).clone());
            let key = m.key(&u, &v);
            let mut attrs = Props::new();
            if rng.below(3) != 0 {
                attrs.insert("type".into(), Value::from("T"));
            }
            if rng.below(2) == 0 {
                attrs.insert("p".into(), Value::Int(rng.below(4) as i64));
            }
            // An attribute that is called `weight`, which is not the weight.
            if rng.below(3) == 0 {
                attrs.insert("weight".into(), Value::Int(rng.below(9) as i64));
            }
            m.edges.insert(key, (rng.below(5), attrs));
        }
    }
    let mut g = Graph::new(directed);
    for (id, attrs) in &m.nodes {
        g.add_node_with_attrs(id, attrs.iter().map(|(k, v)| (k.as_str(), v.clone())))
            .unwrap();
    }
    for ((u, v), (w, attrs)) in &m.edges {
        g.add_edge_with_attrs(u, v, *w, attrs.iter().map(|(k, v)| (k.as_str(), v.clone())))
            .unwrap();
    }
    (m, g)
}

type Vars = Vec<&'static str>;

fn random_ex(rng: &mut Rng, nodes: &[&'static str], ints: &[&'static str]) -> Ex {
    match rng.below(6) {
        0 => Ex::Null,
        1 if !ints.is_empty() => Ex::Var(rng.pick::<&str>(ints)),
        2 | 3 if !nodes.is_empty() => {
            let p = Ex::Prop(rng.pick::<&str>(nodes), rng.pick::<&str>(&KEYS));
            if rng.below(2) == 0 {
                Ex::Add(Box::new(p), 1)
            } else {
                p
            }
        }
        _ => Ex::Int(rng.below(4) as i64),
    }
}

/// One or two items of `SET` on `targets`: the nodes among them are in `nodes`.
fn random_set(
    rng: &mut Rng,
    targets: &[&'static str],
    nodes: &[&'static str],
    ints: &[&'static str],
) -> Vec<SetI> {
    let mut items = Vec::new();
    for _ in 0..1 + rng.below(2) {
        let t = *rng.pick(targets);
        let is_node = nodes.contains(&t);
        let key = if !is_node && rng.below(4) == 0 {
            "weight"
        } else {
            *rng.pick(&KEYS)
        };
        items.push(match rng.below(7) {
            0 => SetI::Plus(t, vec![(key, random_ex(rng, nodes, ints))]),
            1 => SetI::Replace(t, vec![(*rng.pick(&KEYS), random_ex(rng, nodes, ints))]),
            2 if is_node => SetI::Label(t, rng.pick::<&str>(&LABELS)),
            3 | 4 => SetI::Copy(t, rng.pick::<&str>(targets), rng.below(2) == 0),
            _ => SetI::Prop(t, key, random_ex(rng, nodes, ints)),
        });
    }
    items
}

/// A `FOREACH` over nodes, relationships or numbers, whose body changes, deletes and creates
/// elements again and may have another one inside.
fn random_foreach(rng: &mut Rng, nodes: &Vars, rels: &Vars, ints: &Vars, depth: usize) -> Clause {
    let (var, new_node, new_rel) = [("f", "g", "h"), ("f2", "g2", "h2")][depth];
    let (mut nodes, mut rels, mut ints) = (nodes.clone(), rels.clone(), ints.clone());
    let kind = rng.below(5);
    let pool = match kind {
        0 => Vec::new(),
        1 | 2 => rels.clone(),
        _ => nodes.clone(),
    };
    let items = (0..1 + rng.below(3))
        .map(|_| match rng.below(6) {
            0 => Ex::Null,
            _ if pool.is_empty() => Ex::Int(rng.below(4) as i64),
            _ => Ex::Var(rng.pick::<&str>(&pool)),
        })
        .collect();
    match kind {
        _ if pool.is_empty() => ints.push(var),
        1 | 2 => rels.push(var),
        _ => nodes.push(var),
    }
    let mut body = Vec::new();
    for _ in 0..1 + rng.below(3) {
        let targets: Vars = nodes.iter().chain(&rels).copied().collect();
        body.push(match rng.below(8) {
            0 if !nodes.contains(&new_node) => {
                nodes.push(new_node);
                Clause::CreateNode {
                    var: new_node,
                    label: None,
                    props: vec![("p", random_ex(rng, &nodes[..nodes.len() - 1], &ints))],
                }
            }
            1 | 2 if !nodes.is_empty() && !rels.contains(&new_rel) => {
                let (a, b) = (*rng.pick(&nodes), *rng.pick(&nodes));
                rels.push(new_rel);
                Clause::CreateEdge {
                    a,
                    b,
                    r: Some(new_rel),
                    props: Vec::new(),
                    weight: None,
                }
            }
            3 if depth == 0 => random_foreach(rng, &nodes, &rels, &ints, 1),
            4 | 5 if !targets.is_empty() => {
                Clause::Delete(rng.below(3) != 0, vec![*rng.pick(&targets)], false)
            }
            _ if !targets.is_empty() => Clause::Set(random_set(rng, &targets, &nodes, &ints)),
            _ => continue,
        });
    }
    if body.is_empty() {
        body.push(Clause::CreateNode {
            var: "i",
            label: None,
            props: Vec::new(),
        });
    }
    Clause::Foreach { var, items, body }
}

/// A random statement whose variables are always in scope.
fn random_statement(rng: &mut Rng) -> Vec<Clause> {
    let mut nodes: Vec<&'static str> = Vec::new();
    let mut rels: Vec<&'static str> = Vec::new();
    let mut ints: Vec<&'static str> = Vec::new();
    let fresh_nodes = ["a", "b", "c", "n", "m"];
    let mut clauses = Vec::new();
    let steps = 1 + rng.below(4);
    for _ in 0..steps {
        let unused: Vec<&'static str> = fresh_nodes
            .iter()
            .copied()
            .filter(|v| !nodes.contains(v))
            .collect();
        let choice = rng.below(17);
        let clause = match choice {
            0 | 1 if !unused.is_empty() => {
                let var = *rng.pick(&unused);
                let key = *rng.pick(&KEYS);
                let cond = match rng.below(4) {
                    0 => {
                        let op = *rng.pick(&["=", "<", "<=", ">", ">="]);
                        Some(Cond::Is(key, op, random_ex(rng, &nodes, &ints)))
                    }
                    1 => {
                        let items = (0..rng.below(4)).map(|_| random_ex(rng, &nodes, &ints));
                        Some(Cond::In(key, items.collect()))
                    }
                    _ => None,
                };
                nodes.push(var);
                Clause::MatchNode {
                    optional: rng.below(3) == 0,
                    var,
                    label: (rng.below(2) == 0).then(|| *rng.pick(&LABELS)),
                    prop: (rng.below(3) == 0).then(|| (*rng.pick(&KEYS), rng.below(4) as i64)),
                    cond,
                }
            }
            2 if unused.len() >= 2 && !rels.contains(&"r") => {
                let (a, b) = (unused[0], unused[1]);
                nodes.extend([a, b]);
                rels.push("r");
                Clause::MatchEdge {
                    a,
                    r: "r",
                    b,
                    ty: (rng.below(2) == 0).then_some("T"),
                    prop: (rng.below(3) == 0).then(|| (*rng.pick(&KEYS), rng.below(4) as i64)),
                }
            }
            3 if !ints.contains(&"x") => {
                ints.push("x");
                let items = (0..rng.below(4))
                    .map(|_| (rng.below(5) != 0).then(|| rng.below(4) as i64))
                    .collect();
                Clause::Unwind(items, "x")
            }
            4 if !unused.is_empty() => {
                let var = *rng.pick(&unused);
                let props = (0..rng.below(3))
                    .map(|_| (*rng.pick(&KEYS), random_ex(rng, &nodes, &ints)))
                    .collect();
                nodes.push(var);
                Clause::CreateNode {
                    var,
                    label: (rng.below(2) == 0).then(|| *rng.pick(&LABELS)),
                    props,
                }
            }
            5 if !nodes.is_empty() => {
                let (a, b) = (*rng.pick(&nodes), *rng.pick(&nodes));
                let r = (!rels.contains(&"s") && rng.below(2) == 0).then_some("s");
                rels.extend(r);
                Clause::CreateEdge {
                    a,
                    b,
                    r,
                    props: if rng.below(2) == 0 {
                        vec![("p", random_ex(rng, &nodes, &ints))]
                    } else {
                        Vec::new()
                    },
                    weight: (rng.below(3) == 0).then(|| random_ex(rng, &nodes, &ints)),
                }
            }
            6 if !unused.is_empty() => {
                let var = *rng.pick(&unused);
                let value = random_ex(rng, &nodes, &ints);
                nodes.push(var);
                let on_create = if rng.below(2) == 0 {
                    random_set(rng, &[var], &nodes, &ints)
                } else {
                    Vec::new()
                };
                let on_match = if rng.below(2) == 0 {
                    random_set(rng, &[var], &nodes, &ints)
                } else {
                    Vec::new()
                };
                Clause::Merge {
                    var,
                    label: rng.pick::<&str>(&LABELS),
                    key: rng.pick::<&str>(&KEYS),
                    value,
                    on_create,
                    on_match,
                }
            }
            13 | 14 => random_foreach(rng, &nodes, &rels, &ints, 0),
            15 if !nodes.is_empty() || !rels.is_empty() || !ints.is_empty() => {
                // Some of the variables, at least the first; the others are out of scope.
                let all: Vars = nodes.iter().chain(&rels).chain(&ints).copied().collect();
                let kept = |v: &&'static str| *v == all[0] || rng.below(3) != 0;
                let kept: Vars = all.iter().copied().filter(kept).collect();
                for scope in [&mut nodes, &mut rels, &mut ints] {
                    scope.retain(|v| kept.contains(v));
                }
                Clause::With(kept)
            }
            10..=12 if !nodes.is_empty() && !rels.contains(&"t") => {
                let (a, b) = (*rng.pick(&nodes), *rng.pick(&nodes));
                rels.push("t");
                let mut actions = || {
                    if rng.below(2) == 0 {
                        random_set(rng, &["t"], &nodes, &ints)
                    } else {
                        Vec::new()
                    }
                };
                let (on_create, on_match) = (actions(), actions());
                Clause::MergeEdge {
                    a,
                    b,
                    r: "t",
                    prop: (rng.below(3) == 0).then(|| random_ex(rng, &nodes, &ints)),
                    weight: (rng.below(2) == 0).then(|| random_ex(rng, &nodes, &ints)),
                    on_create,
                    on_match,
                }
            }
            7 if !nodes.is_empty() || !rels.is_empty() => {
                let targets: Vec<&'static str> = nodes.iter().chain(&rels).copied().collect();
                Clause::Set(random_set(rng, &targets, &nodes, &ints))
            }
            8 if !nodes.is_empty() || !rels.is_empty() => {
                let targets: Vec<&'static str> = nodes.iter().chain(&rels).copied().collect();
                let t = *rng.pick(&targets);
                Clause::Remove(vec![if nodes.contains(&t) && rng.below(2) == 0 {
                    RemI::Label(t, rng.pick::<&str>(&LABELS))
                } else {
                    RemI::Prop(
                        t,
                        if rng.below(8) == 0 {
                            "weight"
                        } else {
                            rng.pick::<&str>(&KEYS)
                        },
                    )
                }])
            }
            9 if !nodes.is_empty() || !rels.is_empty() => {
                let targets: Vec<&'static str> = nodes.iter().chain(&rels).copied().collect();
                let mut vars = vec![*rng.pick(&targets)];
                if rng.below(2) == 0 {
                    vars.push(*rng.pick(&targets));
                }
                vars.dedup();
                Clause::Delete(rng.below(2) == 0, vars, rng.below(3) == 0)
            }
            _ => continue,
        };
        clauses.push(clause);
    }
    if clauses.is_empty() {
        clauses.push(Clause::CreateNode {
            var: "n",
            label: None,
            props: Vec::new(),
        });
        nodes.push("n");
    }
    let last_writes = !matches!(
        clauses.last(),
        Some(
            Clause::MatchNode { .. }
                | Clause::MatchEdge { .. }
                | Clause::Unwind(..)
                | Clause::With(_)
        )
    );
    match rng.below(3) {
        0 => clauses.push(Clause::Count),
        1 => {
            let mut items = Vec::new();
            for v in nodes.iter().chain(&rels).chain(&ints) {
                if rng.below(2) == 0 {
                    items.push(Ex::Var(v));
                }
            }
            if let Some(n) = nodes.first() {
                items.push(Ex::Prop(n, "p"));
            }
            if items.is_empty() {
                clauses.push(Clause::Count);
            } else {
                clauses.push(Clause::Return(items));
            }
        }
        _ if !last_writes => clauses.push(Clause::Count),
        _ => {}
    }
    clauses
}

fn content(g: &mut Graph) -> (Model, [u8; 32]) {
    let s = g.commit("probe");
    let mut m = Model {
        directed: s.is_directed(),
        nodes: BTreeMap::new(),
        edges: BTreeMap::new(),
    };
    for (id, attrs) in s.nodes_with_attrs() {
        m.nodes.insert(id.to_string(), to_props(&attrs));
    }
    for (u, v, w, attrs) in s.edges_with_attrs() {
        m.edges
            .insert((u.to_string(), v.to_string()), (w, to_props(&attrs)));
    }
    let digest = s.content_digest();
    *g = s.branch();
    (m, digest)
}

fn to_props(attrs: &Attrs) -> Props {
    attrs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[test]
fn random_statements_match_the_reference_interpreter() {
    let cases: u64 = std::env::var("CHRONOGRAPH_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000);
    let seed: u64 = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20261222);
    let (mut ok, mut failed, mut rows_seen) = (0, 0, 0);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for case in 0..cases {
        let mut rng = Rng::new(seed.wrapping_mul(1_000_003).wrapping_add(case));
        let (model, mut g) = random_graph(&mut rng);
        // A few statements in a row, each on the graph the previous one left.
        let mut model = model;
        for step in 0..3 {
            let clauses = random_statement(&mut rng);
            let statement = text(&clauses);
            let (before, digest) = content(&mut g);
            assert_eq!(
                before, model,
                "case {case} step {step}: the workspace and the model differ before {statement}"
            );
            let mut interp = Interp::new(&model);
            let expected = interp.run(&clauses);
            let got = execute(&mut g, &statement, &BTreeMap::new());
            match (expected, got) {
                (Ok(rows), Ok(r)) => {
                    assert_eq!(r.rows, rows, "case {case} step {step}: rows of {statement}");
                    assert_eq!(
                        r.counters, interp.counters,
                        "case {case} step {step}: counters of {statement}"
                    );
                    let (after, _) = content(&mut g);
                    assert_eq!(
                        after, interp.m,
                        "case {case} step {step}: graph after {statement}"
                    );
                    model = interp.m;
                    ok += 1;
                    rows_seen += rows.len();
                }
                (Err(Fail(why)), Err(e)) => {
                    assert!(
                        !g.has_uncommitted_edits(),
                        "case {case}: {statement} failed ({e}) but left changes"
                    );
                    let (after, d) = content(&mut g);
                    assert_eq!(
                        (after, d),
                        (model.clone(), digest),
                        "case {case}: {statement} failed but changed the graph"
                    );
                    *kinds.entry(why).or_default() += 1;
                    failed += 1;
                }
                (Ok(rows), Err(e)) => panic!(
                    "case {case} step {step}: {statement} failed with {e}, expected {rows:?}"
                ),
                (Err(Fail(why)), Ok(r)) => panic!(
                    "case {case} step {step}: {statement} succeeded with {:?}, expected an error ({why})",
                    r.rows
                ),
            }
        }
    }
    println!(
        "{ok} statements succeeded ({rows_seen} rows), {failed} failed as expected: {kinds:?}"
    );
    assert!(
        ok > cases as usize && failed > cases as usize / 20,
        "too few statements of a kind: {ok} ok, {failed} failed"
    );
}
