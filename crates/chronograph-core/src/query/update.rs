//! The clauses that change the graph: `CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE` and
//! `FOREACH`, planned like the reading clauses and applied to a [`Store`] (see the
//! [module docs](super) for their semantics).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::eval::{Cx, Scope};
use super::exec::{Op, Plan, Planner, Program, Row, Segment};
use super::matcher::{ClausePlan, Flow, Matcher, Step};
use super::store::{EdgeState, Store};
use super::syntax::{Clause, ClauseKind, Dir, Expr, NodePat, Pattern, RemoveItem, SetItem};
use super::value::{V, err, labels};
use super::view::GraphView;
use crate::attrs::{Attrs, Value, check_value};
use crate::error::{Error, Result};

/// The attribute that holds a node's labels when a statement adds them.
const LABELS: &str = "labels";
/// The attribute that holds a node's single label.
const LABEL: &str = "label";
/// The attribute that holds a relationship's type.
const TYPE: &str = "type";
/// The property that stands for a relationship's weight.
const WEIGHT: &str = "weight";

pub(crate) enum WriteOp<'q> {
    Create {
        layout: usize,
        patterns: Vec<CreatePlan<'q>>,
    },
    Merge {
        layout: usize,
        matcher: ClausePlan<'q>,
        pattern: CreatePlan<'q>,
        on_create: Vec<SetPlan<'q>>,
        on_match: Vec<SetPlan<'q>>,
    },
    Set {
        layout: usize,
        items: Vec<SetPlan<'q>>,
    },
    Remove {
        layout: usize,
        items: Vec<RemovePlan<'q>>,
    },
    Delete {
        layout: usize,
        detach: bool,
        targets: Vec<&'q Expr>,
    },
    Foreach {
        layout: usize,
        list: &'q Expr,
        /// The number of slots of the rows before `FOREACH` that its body sees.
        outer: usize,
        body: Plan<'q>,
    },
}

impl WriteOp<'_> {
    fn layout(&self) -> usize {
        match self {
            WriteOp::Create { layout, .. }
            | WriteOp::Merge { layout, .. }
            | WriteOp::Set { layout, .. }
            | WriteOp::Remove { layout, .. }
            | WriteOp::Delete { layout, .. }
            | WriteOp::Foreach { layout, .. } => *layout,
        }
    }
}

/// A node of a pattern to create: a new node, or one bound earlier (`create` false).
pub(crate) struct NodeSpec<'q> {
    slot: Option<usize>,
    create: bool,
    pat: &'q NodePat,
}

/// A relationship of a pattern to create, between the nodes before and after it.
pub(crate) struct RelSpec<'q> {
    slot: Option<usize>,
    ty: &'q str,
    props: &'q [(String, Expr)],
    dir: Dir,
}

pub(crate) struct CreatePlan<'q> {
    nodes: Vec<NodeSpec<'q>>,
    rels: Vec<RelSpec<'q>>,
}

pub(crate) enum SetPlan<'q> {
    Property {
        target: &'q Expr,
        key: &'q str,
        value: &'q Expr,
    },
    Replace {
        var: &'q str,
        value: &'q Expr,
        merge: bool,
    },
    Labels {
        var: &'q str,
        labels: &'q [String],
    },
}

pub(crate) enum RemovePlan<'q> {
    Property { target: &'q Expr, key: &'q str },
    Labels { var: &'q str, labels: &'q [String] },
}

fn plan_set_items<'q>(
    planner: &mut Planner<'q, '_>,
    visible: &[String],
    items: &'q [SetItem],
) -> Result<Vec<SetPlan<'q>>> {
    let known = |var: &str| -> Result<()> {
        if visible.iter().any(|v| v == var) {
            Ok(())
        } else {
            Err(err(format!("unknown variable `{var}`")))
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(match item {
            SetItem::Property { target, key, value } => {
                planner.check_expr(target, visible, &[])?;
                planner.check_expr(value, visible, &[])?;
                SetPlan::Property { target, key, value }
            }
            SetItem::Replace { var, value } | SetItem::Merge { var, value } => {
                known(var)?;
                planner.check_expr(value, visible, &[])?;
                SetPlan::Replace {
                    var,
                    value,
                    merge: matches!(item, SetItem::Merge { .. }),
                }
            }
            SetItem::Labels { var, labels } => {
                known(var)?;
                SetPlan::Labels { var, labels }
            }
        });
    }
    Ok(out)
}

/// Plans the nodes and relationships of a pattern to create. Variables bound before
/// (`visible`) or earlier in the same clause are reused and cannot take labels or properties;
/// every relationship needs exactly one type, and (`directed`) a direction.
fn plan_create<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &mut Plan<'q>,
    seg: &mut Segment,
    p: &'q Pattern,
    clause: &str,
    directed: bool,
) -> Result<CreatePlan<'q>> {
    let mut nodes = Vec::new();
    let mut rels = Vec::new();
    let node = |planner: &mut Planner<'q, '_>,
                plan: &mut Plan<'q>,
                seg: &mut Segment,
                pat: &'q NodePat,
                alone: bool|
     -> Result<NodeSpec<'q>> {
        let visible = plan.layouts[seg.layout].names.clone();
        for (_, e) in &pat.props {
            planner.check_expr(e, &visible, &[])?;
        }
        if let Some(v) = &pat.var
            && visible.contains(v)
        {
            if alone || !pat.labels.is_empty() || pat.has_props {
                return Err(err(format!(
                    "{clause}: variable `{v}` is already bound, so it cannot be created again \
                     (a bound node can only be the end of a new relationship, without labels or \
                     properties)"
                )));
            }
            let slot = planner.declare(plan, seg, &pat.var, "node")?;
            return Ok(NodeSpec {
                slot,
                create: false,
                pat,
            });
        }
        let slot = planner.declare(plan, seg, &pat.var, "node")?;
        Ok(NodeSpec {
            slot,
            create: true,
            pat,
        })
    };
    nodes.push(node(planner, plan, seg, &p.start, p.steps.is_empty())?);
    for (rel, end) in &p.steps {
        if rel.types.len() != 1 {
            return Err(err(format!(
                "{clause} needs exactly one type for each relationship, like -[:KNOWS]->"
            )));
        }
        if rel.hops.is_some() {
            return Err(err(format!(
                "{clause} cannot create a variable-length relationship"
            )));
        }
        if directed && rel.dir == Dir::Both {
            return Err(err(format!(
                "{clause} needs a direction for each relationship, like -[:KNOWS]->"
            )));
        }
        let visible = plan.layouts[seg.layout].names.clone();
        for (_, e) in &rel.props {
            planner.check_expr(e, &visible, &[])?;
        }
        if let Some(v) = &rel.var
            && visible.contains(v)
        {
            return Err(err(format!(
                "{clause}: variable `{v}` is already bound, so it cannot name a new relationship"
            )));
        }
        let slot = planner.declare(plan, seg, &rel.var, "relationship")?;
        rels.push(RelSpec {
            slot,
            ty: &rel.types[0],
            props: &rel.props,
            dir: rel.dir,
        });
        nodes.push(node(planner, plan, seg, end, false)?);
    }
    Ok(CreatePlan { nodes, rels })
}

/// Plans a clause that changes the graph.
pub(crate) fn plan_write<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &mut Plan<'q>,
    seg: &mut Segment,
    clause: &'q Clause,
) -> Result<WriteOp<'q>> {
    let layout = seg.layout;
    let visible = plan.layouts[layout].names.clone();
    Ok(match &clause.kind {
        ClauseKind::Create(patterns) => {
            let mut planned = Vec::with_capacity(patterns.len());
            for p in patterns {
                planned.push(plan_create(planner, plan, seg, p, "CREATE", true)?);
            }
            WriteOp::Create {
                layout,
                patterns: planned,
            }
        }
        ClauseKind::Merge {
            pattern,
            on_create,
            on_match,
        } => {
            if pattern.steps.is_empty()
                && let Some(v) = &pattern.start.var
                && visible.contains(v)
            {
                return Err(err(format!(
                    "MERGE: variable `{v}` is already bound, so it cannot be merged again"
                )));
            }
            for (rel, _) in &pattern.steps {
                if let Some(v) = &rel.var
                    && visible.contains(v)
                {
                    return Err(err(format!(
                        "MERGE: variable `{v}` is already bound, so it cannot name a merged \
                         relationship"
                    )));
                }
            }
            // The pattern is matched like a MATCH clause on the current graph, and created
            // like a CREATE clause where it has no match; both bind the same slots.
            let created = plan_create(planner, plan, seg, pattern, "MERGE", false)?;
            let slots = &plan.layouts[layout].slots;
            let slot = |v: &Option<String>| v.as_ref().map(|v| slots[v]);
            let mut steps = vec![Step::Start {
                pat: &pattern.start,
                slot: slot(&pattern.start.var),
            }];
            for (rel, node) in &pattern.steps {
                steps.push(Step::Expand {
                    rel,
                    node,
                    rel_slot: slot(&rel.var),
                    node_slot: slot(&node.var),
                });
            }
            let after = (0..steps.len()).map(|_| Vec::new()).collect();
            let visible = plan.layouts[layout].names.clone();
            let on_create = plan_set_items(planner, &visible, on_create)?;
            let on_match = plan_set_items(planner, &visible, on_match)?;
            WriteOp::Merge {
                layout,
                matcher: ClausePlan {
                    steps,
                    before: Vec::new(),
                    after,
                },
                pattern: created,
                on_create,
                on_match,
            }
        }
        ClauseKind::Set(items) => WriteOp::Set {
            layout,
            items: plan_set_items(planner, &visible, items)?,
        },
        ClauseKind::Remove(items) => {
            let mut planned = Vec::with_capacity(items.len());
            for item in items {
                planned.push(match item {
                    RemoveItem::Property { target, key } => {
                        planner.check_expr(target, &visible, &[])?;
                        RemovePlan::Property { target, key }
                    }
                    RemoveItem::Labels { var, labels } => {
                        if !visible.contains(var) {
                            return Err(err(format!("unknown variable `{var}`")));
                        }
                        RemovePlan::Labels { var, labels }
                    }
                });
            }
            WriteOp::Remove {
                layout,
                items: planned,
            }
        }
        ClauseKind::Delete { detach, targets } => {
            for t in targets {
                planner.check_expr(t, &visible, &[])?;
                // Expressions that can never be a node or a relationship.
                if matches!(
                    t,
                    Expr::Lit(_)
                        | Expr::Param(_)
                        | Expr::Binary(..)
                        | Expr::Neg(_)
                        | Expr::Not(_)
                        | Expr::IsNull(..)
                        | Expr::HasLabels(..)
                        | Expr::List(_)
                        | Expr::Map(_)
                        | Expr::Slice(..)
                        | Expr::ListComp { .. }
                        | Expr::Quantified { .. }
                        | Expr::Exists(_)
                ) {
                    return Err(err(
                        "DELETE needs nodes or relationships (labels are removed with REMOVE)",
                    ));
                }
            }
            WriteOp::Delete {
                layout,
                detach: *detach,
                targets: targets.iter().collect(),
            }
        }
        ClauseKind::Foreach { var, list, body } => {
            planner.check_expr(list, &visible, &[])?;
            if visible.contains(var) {
                return Err(err(format!(
                    "FOREACH ({var} IN ...): variable `{var}` is already bound"
                )));
            }
            let mut inner = visible.clone();
            inner.push(var.clone());
            let (body, _) = planner.clauses(body, inner)?;
            WriteOp::Foreach {
                layout,
                list,
                outer: visible.len(),
                body,
            }
        }
        _ => unreachable!("reading clauses are planned elsewhere"),
    })
}

/// An element whose properties a clause changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Elem {
    Node(u32),
    Edge(u32, u32),
}

/// A property to write: key and new value (`None` removes it).
type PropWrite = (Arc<str>, Option<Value>);

/// The changes of one `SET` (or `REMOVE`) clause, collected from every row on the graph as it
/// was before the clause and applied at once.
#[derive(Default)]
struct Changes {
    /// New property values (`None` removes the property), by element and key.
    props: BTreeMap<(Elem, Arc<str>), Option<Value>>,
    /// Labels to add and to remove, per node, in order of first mention.
    add: BTreeMap<u32, Vec<Arc<str>>>,
    remove: BTreeMap<u32, Vec<Arc<str>>>,
}

/// The evaluation context of a statement on the store.
fn cx<'a>(
    store: &'a Store,
    program: &'a Program<'a>,
    params: &'a BTreeMap<String, Value>,
) -> Cx<'a, Store> {
    Cx {
        view: store,
        params,
        program: Some(program),
    }
}

/// Describes an element for error messages.
fn describe(store: &Store, e: Elem) -> String {
    match e {
        Elem::Node(v) => format!("node `{}`", store.id(v)),
        Elem::Edge(a, b) => format!("relationship ({}, {})", store.id(a), store.id(b)),
    }
}

/// A value to store as a property: `None` for null; an error for nodes, relationships and
/// values that are too deep.
fn stored(v: &V, key: &str) -> Result<Option<Value>> {
    if matches!(v, V::Null) {
        return Ok(None);
    }
    let value = v.to_attr().ok_or_else(|| {
        err(format!(
            "property `{key}` cannot hold a node or a relationship"
        ))
    })?;
    check_value(&value)?;
    Ok(Some(value))
}

/// The weight a relationship property sets: a nonnegative integer.
fn weight_of(value: &Option<Value>) -> Result<u64> {
    match value {
        Some(Value::Int(w)) if *w >= 0 => Ok(*w as u64),
        Some(other) => Err(err(format!(
            "a relationship's weight must be a nonnegative integer, got {other}"
        ))),
        None => Err(err(
            "a relationship's weight cannot be removed (it is not an attribute); set another \
             nonnegative integer",
        )),
    }
}

impl Changes {
    /// Records `key := value`, refusing a different value for the same property.
    fn assign(&mut self, store: &Store, e: Elem, key: &str, value: Option<Value>) -> Result<()> {
        if let Elem::Edge(..) = e {
            if store.multigraph() {
                return Err(Error::RequiresSimpleGraph);
            }
            if key == WEIGHT {
                weight_of(&value)?;
            }
        }
        match self.props.get(&(e, Arc::from(key))) {
            Some(previous) if *previous != value => {
                let show = |v: &Option<Value>| v.as_ref().map_or("null".into(), Value::to_string);
                Err(err(format!(
                    "conflicting SET: property `{key}` of {} is set to {} and to {} in one clause \
                     (a clause's assignments happen at once, so they must agree)",
                    describe(store, e),
                    show(previous),
                    show(&value)
                )))
            }
            Some(_) => Ok(()),
            None => {
                self.props.insert((e, Arc::from(key)), value);
                Ok(())
            }
        }
    }

    /// Records one `SET` item for one row.
    fn record_set(
        &mut self,
        cx: &Cx<'_, Store>,
        scope: &Scope<'_>,
        item: &SetPlan<'_>,
    ) -> Result<()> {
        let store = cx.view;
        match item {
            SetPlan::Property { target, key, value } => {
                let Some(e) = element(cx.eval(target, scope, None)?, "SET")? else {
                    return Ok(());
                };
                let value = stored(&cx.eval(value, scope, None)?, key)?;
                self.assign(store, e, key, value)
            }
            SetPlan::Replace { var, value, merge } => {
                let Some(e) = element(variable(scope, var)?, "SET")? else {
                    return Ok(());
                };
                let map: Vec<(Arc<str>, V)> = match cx.eval(value, scope, None)? {
                    V::Map(m) => m.into_iter().collect(),
                    V::Node(n) => properties(store.node_attrs(n), &[LABEL, LABELS]),
                    V::Edge(a, b) => properties(store.edge_attrs(a, b), &[TYPE]),
                    V::Null if *merge => Vec::new(),
                    other => {
                        return Err(err(format!(
                            "SET {var} {} needs a map, got a {}",
                            if *merge { "+=" } else { "=" },
                            other.type_name()
                        )));
                    }
                };
                if !merge {
                    // Every property the map does not name is removed (the labels and the
                    // type stay: they are not properties).
                    let (attrs, kept): (Option<&Attrs>, &[&str]) = match e {
                        Elem::Node(n) => (store.node_attrs(n), &[LABEL, LABELS]),
                        Elem::Edge(a, b) => (store.edge_attrs(a, b), &[TYPE]),
                    };
                    let stale: Vec<Arc<str>> = attrs
                        .into_iter()
                        .flat_map(|m| m.keys())
                        .filter(|k| !kept.contains(&&***k) && !map.iter().any(|(m, _)| m == *k))
                        .cloned()
                        .collect();
                    for k in stale {
                        self.assign(store, e, &k, None)?;
                    }
                }
                for (k, v) in map {
                    let value = stored(&v, &k)?;
                    self.assign(store, e, &k, value)?;
                }
                Ok(())
            }
            SetPlan::Labels { var, labels } => {
                match element(variable(scope, var)?, "SET")? {
                    None => {}
                    Some(Elem::Node(n)) => {
                        let list = self.add.entry(n).or_default();
                        for l in labels.iter() {
                            if !list.iter().any(|x| **x == **l) {
                                list.push(Arc::from(l.as_str()));
                            }
                        }
                    }
                    Some(Elem::Edge(..)) => {
                        return Err(err(format!(
                            "SET {var}:...: labels belong to nodes, and `{var}` is a relationship"
                        )));
                    }
                }
                Ok(())
            }
        }
    }

    /// Applies the changes: property values first, then labels added, then labels removed.
    fn apply(self, store: &mut Store) -> Result<()> {
        let mut by_elem: BTreeMap<Elem, Vec<PropWrite>> = BTreeMap::new();
        for ((e, k), v) in self.props {
            by_elem.entry(e).or_default().push((k, v));
        }
        let mut nodes: BTreeMap<u32, Attrs> = BTreeMap::new();
        let node_attrs = |store: &Store, n: u32| store.node_attrs(n).cloned().unwrap_or_default();
        for (e, writes) in by_elem {
            match e {
                Elem::Node(n) => {
                    let attrs = nodes.entry(n).or_insert_with(|| node_attrs(store, n));
                    for (k, v) in writes {
                        if write(attrs, k, v) {
                            store.counters.properties_set += 1;
                        }
                    }
                }
                Elem::Edge(a, b) => {
                    let key = (a, b);
                    let mut state = EdgeState {
                        weight: store.weight(a, b),
                        attrs: Arc::new(store.edge_attrs(a, b).cloned().unwrap_or_default()),
                    };
                    let attrs = Arc::make_mut(&mut state.attrs);
                    for (k, v) in writes {
                        if &*k == WEIGHT {
                            let w = weight_of(&v)?;
                            if w != state.weight {
                                state.weight = w;
                                store.counters.properties_set += 1;
                            }
                        } else if write(attrs, k, v) {
                            store.counters.properties_set += 1;
                        }
                    }
                    store.set_edge(key, state);
                }
            }
        }
        for (n, added) in self.add {
            let attrs = nodes.entry(n).or_insert_with(|| node_attrs(store, n));
            store.counters.labels_added += add_labels(attrs, &added, store.id(n))?;
        }
        for (n, removed) in self.remove {
            let attrs = nodes.entry(n).or_insert_with(|| node_attrs(store, n));
            store.counters.labels_removed += remove_labels(attrs, &removed);
        }
        for (n, attrs) in nodes {
            store.set_node_attrs(n, attrs);
        }
        Ok(())
    }
}

/// Sets (or removes) one attribute; whether the stored value changed.
fn write(attrs: &mut Attrs, key: Arc<str>, value: Option<Value>) -> bool {
    match value {
        Some(v) => attrs.insert(key, v.clone()).as_ref() != Some(&v),
        None => attrs.remove(&key).is_some(),
    }
}

/// Adds labels to a node's `labels` list (creating it); the number added.
fn add_labels(attrs: &mut Attrs, add: &[Arc<str>], id: &str) -> Result<u64> {
    let have = labels(Some(attrs));
    let missing: Vec<&Arc<str>> = add.iter().filter(|l| !have.contains(l)).collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let mut list: Vec<Value> = match attrs.get(LABELS) {
        None => Vec::new(),
        Some(Value::List(items)) => items.to_vec(),
        Some(other) => {
            return Err(err(format!(
                "cannot add a label to node `{id}`: its attribute `labels` is {other}, not a list"
            )));
        }
    };
    list.extend(missing.iter().map(|l| Value::Str((*l).clone())));
    attrs.insert(LABELS.into(), Value::from(list));
    Ok(missing.len() as u64)
}

/// Removes labels from a node (from its `label` attribute and its `labels` list); the number
/// removed.
fn remove_labels(attrs: &mut Attrs, remove: &[Arc<str>]) -> u64 {
    let have = labels(Some(attrs));
    let mut removed = 0;
    for l in remove {
        if !have.contains(l) {
            continue;
        }
        removed += 1;
        if matches!(attrs.get(LABEL), Some(Value::Str(s)) if s == l) {
            attrs.remove(LABEL);
        }
        if let Some(Value::List(items)) = attrs.get(LABELS) {
            let kept: Vec<Value> = items
                .iter()
                .filter(|x| !matches!(x, Value::Str(s) if s == l))
                .cloned()
                .collect();
            if kept.is_empty() {
                attrs.remove(LABELS);
            } else {
                attrs.insert(LABELS.into(), Value::from(kept));
            }
        }
    }
    removed
}

/// The properties of an element as a list of entries, without the attributes `skip` (labels or
/// type).
fn properties(attrs: Option<&Attrs>, skip: &[&str]) -> Vec<(Arc<str>, V)> {
    attrs
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(|(k, _)| !skip.contains(&&***k))
        .map(|(k, v)| (k.clone(), V::from_value(v)))
        .collect()
}

/// The element a value names: `None` for null (the item is skipped, as in openCypher).
fn element(v: V, clause: &str) -> Result<Option<Elem>> {
    match v {
        V::Null => Ok(None),
        V::Node(n) => Ok(Some(Elem::Node(n))),
        V::Edge(a, b) => Ok(Some(Elem::Edge(a, b))),
        other => Err(err(format!(
            "{clause} needs a node or a relationship, got a {}",
            other.type_name()
        ))),
    }
}

fn variable(scope: &Scope<'_>, var: &str) -> Result<V> {
    scope
        .lookup(var)?
        .ok_or_else(|| err(format!("variable `{var}` is used before it is bound")))
}

/// Applies `items` to `rows` at once (one `SET` clause, `ON CREATE SET` or `ON MATCH SET`).
fn set_rows(
    store: &mut Store,
    program: &Program<'_>,
    params: &BTreeMap<String, Value>,
    plan: &Plan<'_>,
    layout: usize,
    items: &[SetPlan<'_>],
    rows: &[Row],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut changes = Changes::default();
    {
        let cx = cx(store, program, params);
        let slots = &plan.layouts[layout].slots;
        for row in rows {
            let scope = Scope::new(row, slots);
            for item in items {
                changes.record_set(&cx, &scope, item)?;
            }
        }
    }
    changes.apply(store)
}

/// The attributes of a node to create, or of a relationship together with the weight its
/// `weight` property gives (`edge`).
fn evaluate_props(
    cx: &Cx<'_, Store>,
    scope: &Scope<'_>,
    props: &[(String, Expr)],
    merge: bool,
    edge: bool,
) -> Result<(Attrs, Option<u64>)> {
    let mut attrs = Attrs::new();
    let mut weight = None;
    for (key, e) in props {
        let value = stored(&cx.eval(e, scope, None)?, key)?;
        let Some(value) = value else {
            if merge {
                return Err(err(format!(
                    "MERGE cannot create an element whose property `{key}` is null (a pattern \
                     with a null property matches nothing)"
                )));
            }
            continue;
        };
        if edge && key == WEIGHT {
            weight = Some(weight_of(&Some(value))?);
            continue;
        }
        attrs.insert(Arc::from(key.as_str()), value);
    }
    Ok((attrs, weight))
}

/// Creates the elements of `pattern` for one row, binding their variables in `row`: the new
/// nodes first, in pattern order, then the relationships.
#[allow(clippy::too_many_arguments)]
fn create_row(
    store: &mut Store,
    program: &Program<'_>,
    params: &BTreeMap<String, Value>,
    plan: &Plan<'_>,
    layout: usize,
    pattern: &CreatePlan<'_>,
    row: &mut Row,
    merge: bool,
) -> Result<()> {
    let slots = &plan.layouts[layout].slots;
    let mut ends = Vec::with_capacity(pattern.nodes.len());
    for node in &pattern.nodes {
        if !node.create {
            let slot = node.slot.expect("a bound node has a variable");
            let var = node.pat.var.as_deref().unwrap_or("");
            match &row[slot] {
                Some(V::Node(v)) => ends.push(*v),
                Some(V::Null) => {
                    return Err(err(format!(
                        "cannot create a relationship at `{var}`, which is null"
                    )));
                }
                Some(other) => {
                    return Err(err(format!(
                        "`{var}` is a {}, not a node",
                        other.type_name()
                    )));
                }
                None => {
                    return Err(err(format!("variable `{var}` is used before it is bound")));
                }
            }
            continue;
        }
        let (mut attrs, _) = {
            let cx = cx(store, program, params);
            evaluate_props(&cx, &Scope::new(row, slots), &node.pat.props, merge, false)?
        };
        let props = attrs.len() as u64;
        let mut wanted: Vec<Arc<str>> = Vec::new();
        for l in &node.pat.labels {
            if !wanted.iter().any(|x| **x == **l) {
                wanted.push(Arc::from(l.as_str()));
            }
        }
        let added = add_labels(&mut attrs, &wanted, "(new)")?;
        let v = store.create_node(attrs)?;
        store.counters.properties_set += props;
        store.counters.labels_added += added;
        if let Some(s) = node.slot {
            row[s] = Some(V::Node(v));
        }
        ends.push(v);
    }
    for (i, rel) in pattern.rels.iter().enumerate() {
        let (a, b) = (ends[i], ends[i + 1]);
        let (tail, head) = if rel.dir == Dir::In { (b, a) } else { (a, b) };
        let (mut attrs, weight) = {
            let cx = cx(store, program, params);
            evaluate_props(&cx, &Scope::new(row, slots), rel.props, merge, true)?
        };
        let props = attrs.len() as u64 + u64::from(weight.is_some());
        if attrs.contains_key(TYPE) {
            return Err(err(
                "a relationship's type is its `type` attribute: give it once, as -[:TYPE]->",
            ));
        }
        attrs.insert(TYPE.into(), Value::from(rel.ty));
        let key = store.create_edge(tail, head, weight.unwrap_or(1), attrs)?;
        store.counters.properties_set += props;
        if let Some(s) = rel.slot {
            row[s] = Some(V::Edge(key.0, key.1));
        }
    }
    Ok(())
}

/// Replaces every reference to a deleted node or relationship in `v` with null.
fn forget(v: &mut V, store: &Store) {
    match v {
        V::Node(n) if !store.node_alive(*n) => *v = V::Null,
        V::Edge(a, b) if !store.edge_alive((*a, *b)) => *v = V::Null,
        V::List(items) => items.iter_mut().for_each(|x| forget(x, store)),
        V::Map(map) => map.values_mut().for_each(|x| forget(x, store)),
        _ => {}
    }
}

/// Collects the elements a `DELETE` names in a value (nodes, relationships, and those inside
/// lists and maps), refusing other values.
fn deleted_in(v: V, nodes: &mut BTreeSet<u32>, edges: &mut BTreeSet<(u32, u32)>) -> Result<()> {
    match v {
        V::Null => Ok(()),
        V::Node(n) => {
            nodes.insert(n);
            Ok(())
        }
        V::Edge(a, b) => {
            edges.insert((a, b));
            Ok(())
        }
        other => Err(err(format!(
            "DELETE needs a node or a relationship, got a {}",
            other.type_name()
        ))),
    }
}

/// Applies the clause `op` of `plan` to `rows` and returns the rows that leave it.
pub(crate) fn apply(
    store: &mut Store,
    program: &Program<'_>,
    params: &BTreeMap<String, Value>,
    plan: &Plan<'_>,
    op: &WriteOp<'_>,
    mut rows: Vec<Row>,
) -> Result<Vec<Row>> {
    let layout = op.layout();
    let slots = &plan.layouts[layout].slots;
    match op {
        WriteOp::Create { patterns, .. } => {
            for row in &mut rows {
                for p in patterns {
                    create_row(store, program, params, plan, layout, p, row, false)?;
                }
            }
            Ok(rows)
        }
        WriteOp::Merge {
            matcher,
            pattern,
            on_create,
            on_match,
            ..
        } => {
            if store.multigraph() && !pattern.rels.is_empty() {
                return Err(Error::RequiresSimpleGraph);
            }
            let mut out = Vec::with_capacity(rows.len());
            // Row by row, in order: each row sees what the rows before it created.
            for mut row in rows {
                let mut found: Vec<Row> = Vec::new();
                {
                    let cx = cx(store, program, params);
                    Matcher::new(&cx, matcher, slots, |r: &mut Row| {
                        found.push(r.clone());
                        Ok(Flow::Continue)
                    })
                    .run(&mut row)?;
                }
                if found.is_empty() {
                    create_row(
                        store, program, params, plan, layout, pattern, &mut row, true,
                    )?;
                    set_rows(
                        store,
                        program,
                        params,
                        plan,
                        layout,
                        on_create,
                        std::slice::from_ref(&row),
                    )?;
                    out.push(row);
                } else {
                    set_rows(store, program, params, plan, layout, on_match, &found)?;
                    out.extend(found);
                }
            }
            Ok(out)
        }
        WriteOp::Set { items, .. } => {
            set_rows(store, program, params, plan, layout, items, &rows)?;
            Ok(rows)
        }
        WriteOp::Remove { items, .. } => {
            let mut changes = Changes::default();
            {
                let cx = cx(store, program, params);
                for row in &rows {
                    let scope = Scope::new(row, slots);
                    for item in items {
                        match item {
                            RemovePlan::Property { target, key } => {
                                if let Some(e) = element(cx.eval(target, &scope, None)?, "REMOVE")?
                                {
                                    if matches!(e, Elem::Edge(..)) && *key == WEIGHT {
                                        weight_of(&None)?;
                                    }
                                    changes.assign(store, e, key, None)?;
                                }
                            }
                            RemovePlan::Labels { var, labels } => {
                                match element(variable(&scope, var)?, "REMOVE")? {
                                    None => {}
                                    Some(Elem::Node(n)) => {
                                        let list = changes.remove.entry(n).or_default();
                                        for l in labels.iter() {
                                            if !list.iter().any(|x| **x == **l) {
                                                list.push(Arc::from(l.as_str()));
                                            }
                                        }
                                    }
                                    Some(Elem::Edge(..)) => {
                                        return Err(err(format!(
                                            "REMOVE {var}:...: labels belong to nodes, and \
                                             `{var}` is a relationship"
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            changes.apply(store)?;
            Ok(rows)
        }
        WriteOp::Delete {
            detach, targets, ..
        } => {
            let (mut nodes, mut edges) = (BTreeSet::new(), BTreeSet::new());
            {
                let cx = cx(store, program, params);
                for row in &rows {
                    let scope = Scope::new(row, slots);
                    for t in targets {
                        deleted_in(cx.eval(t, &scope, None)?, &mut nodes, &mut edges)?;
                    }
                }
            }
            for &n in &nodes {
                for e in store.incident(n) {
                    if *detach {
                        edges.insert(e);
                    } else if !edges.contains(&e) {
                        return Err(err(format!(
                            "cannot delete node `{}`: it still has relationships; delete them in \
                             the same clause or use DETACH DELETE",
                            store.id(n)
                        )));
                    }
                }
            }
            for e in edges {
                if store.edge_alive(e) {
                    store.delete_edge(e);
                }
            }
            for n in nodes {
                if store.node_alive(n) {
                    store.delete_node(n);
                }
            }
            for row in &mut rows {
                for v in row.iter_mut().flatten() {
                    forget(v, store);
                }
            }
            Ok(rows)
        }
        WriteOp::Foreach {
            list, body, outer, ..
        } => {
            let width = body.layouts[0].width();
            for row in &rows {
                let items = {
                    let cx = cx(store, program, params);
                    match cx.eval(list, &Scope::new(row, slots), None)? {
                        V::Null => Vec::new(),
                        V::List(items) => items,
                        other => {
                            return Err(err(format!(
                                "FOREACH needs a list, got a {}",
                                other.type_name()
                            )));
                        }
                    }
                };
                for item in items {
                    // The body sees the variables bound before FOREACH (the first slots of the
                    // row) and the list element.
                    let mut inner: Row = row[..*outer].to_vec();
                    inner.push(Some(item));
                    inner.resize(width, None);
                    let mut body_rows = vec![inner];
                    for op in &body.ops {
                        let Op::Write(w) = op else {
                            unreachable!("FOREACH contains only updates")
                        };
                        body_rows = apply(store, program, params, body, w, body_rows)?;
                    }
                }
            }
            for row in &mut rows {
                for v in row.iter_mut().flatten() {
                    forget(v, store);
                }
            }
            Ok(rows)
        }
    }
}

/// Runs every part of a planned statement on `store`, clause by clause: the reading clauses of
/// a part stream rows (see [`run_reads`](super::exec::run_reads)), and each clause that changes
/// the graph receives every row before it applies its changes, so the clauses after it read the
/// changed graph. Returns the values of `RETURN`.
pub(crate) fn run(
    store: &mut Store,
    program: &Program<'_>,
    params: &BTreeMap<String, Value>,
) -> Result<Vec<Vec<V>>> {
    let mut results = Vec::new();
    for part in &program.parts {
        let mut rows = vec![super::exec::unit_row(part)];
        let mut start = 0;
        loop {
            let (end, reached) = {
                let cx = cx(store, program, params);
                super::exec::run_reads(&cx, part, start, rows, &mut results, false)?
            };
            let Some(Op::Write(op)) = part.ops.get(end) else {
                break;
            };
            rows = apply(store, program, params, part, op, reached)?;
            start = end + 1;
        }
    }
    Ok(results)
}

/// Whether the clauses of `plan` (and of the `FOREACH` bodies in it) merge relationships, which
/// a multigraph cannot (its relationships are projected edges).
pub(crate) fn merges_relationships(plan: &Plan<'_>) -> bool {
    plan.ops.iter().any(|op| match op {
        Op::Write(WriteOp::Merge { pattern, .. }) => !pattern.rels.is_empty(),
        Op::Write(WriteOp::Foreach { body, .. }) => merges_relationships(body),
        _ => false,
    })
}
