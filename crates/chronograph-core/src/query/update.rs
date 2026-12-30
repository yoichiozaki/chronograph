//! The clauses that change the graph: `CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE` and
//! `FOREACH`, planned like the reading clauses and applied to a [`Store`] (see the
//! [module docs](super) for their semantics).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::analysis::{connections_in, mentioned};
use super::eval::{Cx, Scope};
use super::exec::{Layout, Names, Op, Plan, Planner, Program, Row, Segment, Wanted};
use super::links::Trail;
use super::lists::List;
use super::matcher::{ClausePlan, Matcher, NamedPath, Step};
use super::seek::{self, Asked};
use super::store::{EdgeState, Store};
use super::syntax::{BinOp, Clause, ClauseKind, Dir, Expr, NodePat, Pattern, RemoveItem, SetItem};
use super::value::{Bound, Slots, V, equal, err, labels};
use super::view::GraphView;
use crate::attrs::{Attrs, Value, check_value};
use crate::cancel::{Large, Ticker, poll};
use crate::error::{Error, Result};

/// The attribute that holds a node's labels when a statement adds them.
const LABELS: &str = "labels";
/// The attribute that holds a node's single label.
const LABEL: &str = "label";
/// The attribute that holds a relationship's type.
const TYPE: &str = "type";
/// The property that stands for a relationship's weight.
pub(super) const WEIGHT: &str = "weight";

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
        /// The slots of the rows before `FOREACH` that its body reads.
        reads: Vec<usize>,
        /// The slot of the element in the rows of the body, behind those of the rows before.
        element: usize,
        body: Plan<'q>,
    },
}

impl WriteOp<'_> {
    pub(crate) fn layout(&self) -> usize {
        match self {
            WriteOp::Create { layout, .. }
            | WriteOp::Merge { layout, .. }
            | WriteOp::Set { layout, .. }
            | WriteOp::Remove { layout, .. }
            | WriteOp::Delete { layout, .. }
            | WriteOp::Foreach { layout, .. } => *layout,
        }
    }

    /// The slots of the variables that the clause binds, in order.
    pub(crate) fn binds(&self) -> Vec<usize> {
        let patterns = match self {
            WriteOp::Create { patterns, .. } => &patterns[..],
            WriteOp::Merge { pattern, .. } => std::slice::from_ref(pattern),
            _ => &[],
        };
        let mut binds = Vec::new();
        for p in patterns {
            let nodes = p.nodes.iter().filter(|node| node.create);
            binds.extend(nodes.filter_map(|node| node.slot));
            binds.extend(p.rels.iter().filter_map(|rel| rel.slot));
            binds.extend(p.path);
        }
        binds.sort_unstable();
        binds
    }

    /// Adds the indexes that the lookups of the clause can use.
    pub(crate) fn kinds(&self, out: &mut Asked) {
        match self {
            WriteOp::Merge { matcher, .. } => matcher.kinds(out),
            WriteOp::Foreach { body, .. } => body.kinds(out),
            _ => {}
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
    /// The slot of the variable of the path.
    path: Option<usize>,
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

/// Refuses a variable that is not in scope.
fn known(layout: &Layout, var: &str) -> Result<()> {
    if layout.has(var) {
        Ok(())
    } else {
        Err(err(format!("unknown variable `{var}`")))
    }
}

fn plan_set_items<'q>(
    planner: &mut Planner<'q, '_>,
    layout: &Layout,
    items: &'q [SetItem],
) -> Result<Vec<SetPlan<'q>>> {
    let visible = Names::of(layout);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(match item {
            SetItem::Property { target, key, value } => {
                planner.check_expr(target, visible)?;
                planner.check_expr(value, visible)?;
                SetPlan::Property { target, key, value }
            }
            SetItem::Replace { var, value } | SetItem::Merge { var, value } => {
                known(layout, var)?;
                planner.check_expr(value, visible)?;
                SetPlan::Replace {
                    var,
                    value,
                    merge: matches!(item, SetItem::Merge { .. }),
                }
            }
            SetItem::Labels { var, labels } => {
                known(layout, var)?;
                SetPlan::Labels { var, labels }
            }
        });
    }
    Ok(out)
}

/// Plans the nodes and relationships of a pattern to create. Variables bound before or earlier
/// in the same clause are reused and cannot take labels or properties;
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
        let layout = &plan.layouts[seg.layout];
        for (_, e) in &pat.props {
            planner.check_expr(e, Names::of(layout))?;
        }
        if let Some(v) = &pat.var
            && layout.has(v)
        {
            if alone || !pat.labels.is_empty() || pat.has_props {
                return Err(err(format!(
                    "{clause}: variable `{v}` is already bound, so it cannot be created again \
                     (a bound node can only be the end of a new relationship, without labels or \
                     properties)"
                )));
            }
            let slot = planner.declare(plan, seg, &pat.var, Bound::Node)?;
            return Ok(NodeSpec {
                slot,
                create: false,
                pat,
            });
        }
        let slot = planner.declare(plan, seg, &pat.var, Bound::Node)?;
        Ok(NodeSpec {
            slot,
            create: true,
            pat,
        })
    };
    nodes.push(node(planner, plan, seg, &p.start, p.steps.is_empty())?);
    for (rel, end) in &p.steps {
        let layout = &plan.layouts[seg.layout];
        if let Some(v) = &rel.var
            && layout.has(v)
        {
            return Err(err(format!(
                "{clause}: variable `{v}` is already bound, so it cannot name a new relationship"
            )));
        }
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
        for (key, e) in &rel.props {
            if key == TYPE {
                return Err(err(
                    "a relationship's type is its `type` attribute: give it once, as -[:TYPE]->",
                ));
            }
            planner.check_expr(e, Names::of(layout))?;
        }
        let slot = planner.declare(plan, seg, &rel.var, Bound::Relationship)?;
        rels.push(RelSpec {
            slot,
            ty: &rel.types[0],
            props: &rel.props,
            dir: rel.dir,
        });
        nodes.push(node(planner, plan, seg, end, false)?);
    }
    let path = planner.declare_path(plan, seg, p)?;
    Ok(CreatePlan { nodes, rels, path })
}

/// Plans a clause that changes the graph. (Every kind of clause has a function of its own, here
/// and in [`apply`], because `FOREACH` contains others: a level of it takes the stack of one.)
pub(crate) fn plan_write<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &mut Plan<'q>,
    seg: &mut Segment,
    clause: &'q Clause,
) -> Result<WriteOp<'q>> {
    let layout = seg.layout;
    match &clause.kind {
        ClauseKind::Create(patterns) => {
            let mut planned = Vec::with_capacity(patterns.len());
            for p in patterns {
                planned.push(plan_create(planner, plan, seg, p, "CREATE", true)?);
            }
            Ok(WriteOp::Create {
                layout,
                patterns: planned,
            })
        }
        ClauseKind::Merge {
            pattern,
            on_create,
            on_match,
        } => plan_merge(planner, plan, seg, pattern, on_create, on_match),
        ClauseKind::Set(items) => Ok(WriteOp::Set {
            layout,
            items: plan_set_items(planner, &plan.layouts[layout], items)?,
        }),
        ClauseKind::Remove(items) => plan_remove(planner, plan, layout, items),
        ClauseKind::Delete { detach, targets } => {
            plan_delete(planner, plan, layout, *detach, targets)
        }
        ClauseKind::Foreach { var, list, body } => {
            plan_foreach(planner, plan, layout, var, list, body)
        }
        _ => unreachable!("reading clauses are planned elsewhere"),
    }
}

/// Refuses a pattern of `MERGE` with a property that asks how nodes are connected. Creating a
/// pattern changes nothing else that an expression reads, but this it can change, for the same row
/// or one before it, and then the pattern does not match what it created.
fn refuse_connections(pattern: &Pattern) -> Result<()> {
    let ends = pattern.steps.iter().map(|(_, node)| &node.props);
    let rels = pattern.steps.iter().map(|(rel, _)| &rel.props);
    let props = std::iter::once(&pattern.start.props)
        .chain(ends)
        .chain(rels);
    for (key, e) in props.flatten() {
        if let Some(what) = connections_in(e) {
            return Err(err(format!(
                "MERGE: the property `{key}` of the pattern uses `{what}`, which creating the \
                 pattern can change, so MERGE might not find what it created: compute the value \
                 before, in a WITH, or set it with ON CREATE SET"
            )));
        }
    }
    Ok(())
}

fn plan_merge<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &mut Plan<'q>,
    seg: &mut Segment,
    pattern: &'q Pattern,
    on_create: &'q [SetItem],
    on_match: &'q [SetItem],
) -> Result<WriteOp<'q>> {
    let layout = seg.layout;
    let rows = &plan.layouts[layout];
    if pattern.steps.is_empty()
        && let Some(v) = &pattern.start.var
        && rows.has(v)
    {
        return Err(err(format!(
            "MERGE: variable `{v}` is already bound, so it cannot be merged again"
        )));
    }
    for (rel, _) in &pattern.steps {
        if let Some(v) = &rel.var
            && rows.has(v)
        {
            return Err(err(format!(
                "MERGE: variable `{v}` is already bound, so it cannot name a merged relationship"
            )));
        }
    }
    // The pattern is matched like a MATCH clause on the current graph, and created like a CREATE
    // clause where it has no match; both bind the same slots.
    let bound = rows.width();
    let created = plan_create(planner, plan, seg, pattern, "MERGE", false)?;
    refuse_connections(pattern)?;
    let rows = &plan.layouts[layout];
    let slot = |v: &Option<String>| v.as_ref().map(|v| rows.slots[v]);
    let mut steps = vec![Step::start(&pattern.start, slot(&pattern.start.var))];
    for (rel, node) in &pattern.steps {
        let slots = [slot(&rel.var), slot(&node.var)];
        steps.push(Step::expand(rel, node, slots, None));
    }
    let after: Vec<Vec<_>> = (0..steps.len()).map(|_| Vec::new()).collect();
    seek::Planner {
        seg,
        params: planner.params,
        imports: &planner.imports,
        paths: &[],
        slots: &rows.slots,
        bound,
        weights: true,
        limited: planner.limited,
    }
    .plan(&mut steps, &after);
    Ok(WriteOp::Merge {
        layout,
        matcher: ClausePlan {
            steps,
            before: Vec::new(),
            after,
            paths: NamedPath::of(created.path, 0, pattern)
                .into_iter()
                .collect(),
            weights: true,
            wanted: None,
        },
        pattern: created,
        on_create: plan_set_items(planner, rows, on_create)?,
        on_match: plan_set_items(planner, rows, on_match)?,
    })
}

fn plan_remove<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &Plan<'q>,
    layout: usize,
    items: &'q [RemoveItem],
) -> Result<WriteOp<'q>> {
    let rows = &plan.layouts[layout];
    let mut planned = Vec::with_capacity(items.len());
    for item in items {
        planned.push(match item {
            RemoveItem::Property { target, key } => {
                planner.check_expr(target, Names::of(rows))?;
                RemovePlan::Property { target, key }
            }
            RemoveItem::Labels { var, labels } => {
                known(rows, var)?;
                RemovePlan::Labels { var, labels }
            }
        });
    }
    Ok(WriteOp::Remove {
        layout,
        items: planned,
    })
}

/// How much of the value of an expression `DELETE` could take, as far as the form of the expression
/// tells.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Deletable {
    /// It never is or has an element: a number, a condition, a map.
    Nothing,
    /// It is a list that has something else in it besides.
    Part,
    /// It may be a node, a relationship, null or a list of only those. (What a variable or a
    /// property holds is known when a row is there.)
    Whole,
}

/// A target of `DELETE` that is not `Whole` is refused before the statement runs, whether or not a
/// row reaches it.
fn deletable(e: &Expr) -> Deletable {
    use Deletable::{Nothing, Part, Whole};

    fn list(items: &[Expr]) -> Deletable {
        let all: Vec<Deletable> = items.iter().map(deletable).collect();
        match (all.iter().min(), all.iter().max()) {
            (None | Some(Whole), _) => Whole,
            (_, Some(Nothing)) => Nothing,
            _ => Part,
        }
    }

    /// One or some of the items of the list `x`, which may leave the others out.
    fn part_of(x: &Expr) -> Deletable {
        match deletable(x) {
            Nothing => Nothing,
            Part | Whole => Whole,
        }
    }

    match e {
        Expr::Null | Expr::Var(_) | Expr::Prop(..) | Expr::Index(..) => Whole,
        Expr::List(items) => list(items),
        // `+` with a list gives a list.
        Expr::Chain(first, rest) => {
            rest.iter()
                .fold(deletable(first), |before, (op, x)| match op {
                    BinOp::Add => before.max(deletable(x)),
                    _ => Nothing,
                })
        }
        Expr::Slice(x, ..) => part_of(x),
        Expr::ListComp {
            map: Some(item), ..
        } => deletable(item),
        Expr::ListComp {
            list,
            filter: Some(_),
            ..
        } => part_of(list),
        Expr::ListComp { list, .. } => deletable(list),
        Expr::Case { whens, default, .. } => {
            let default = default.as_deref().map_or(Whole, deletable);
            let branches = whens.iter().map(|(_, x)| deletable(x));
            branches.fold(default, Deletable::max)
        }
        Expr::Call { name, args, .. } => match (name.as_str(), &args[..]) {
            ("startnode" | "endnode" | "nodes" | "relationships", _) => Whole,
            ("coalesce", _) => args.iter().map(deletable).max().unwrap_or(Nothing),
            ("reverse", [x]) => deletable(x),
            // Which items of a list that is written there they take is known.
            ("head", [Expr::List(items)]) => items.first().map_or(Whole, deletable),
            ("last", [Expr::List(items)]) => items.last().map_or(Whole, deletable),
            ("tail", [Expr::List(items)]) => list(items.get(1..).unwrap_or_default()),
            ("head" | "last" | "tail", [x]) => part_of(x),
            _ => Nothing,
        },
        Expr::Lit(_)
        | Expr::Param(_)
        | Expr::Map(_)
        | Expr::Neg(_)
        | Expr::Pos(_)
        | Expr::Not(_)
        | Expr::Compare(..)
        | Expr::IsNull(..)
        | Expr::HasLabels(..)
        | Expr::Quantified { .. }
        | Expr::Exists(..)
        | Expr::Count(..) => Nothing,
        Expr::Collect(_, query) => match query.clauses().last().map(|c| &c.kind) {
            Some(ClauseKind::Return(p)) => deletable(&p.items[0].0),
            _ => Nothing,
        },
    }
}

fn plan_delete<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &Plan<'q>,
    layout: usize,
    detach: bool,
    targets: &'q [Expr],
) -> Result<WriteOp<'q>> {
    for t in targets {
        planner.check_expr(t, Names::of(&plan.layouts[layout]))?;
        if deletable(t) != Deletable::Whole {
            return Err(err(
                "DELETE needs nodes or relationships, or lists of them (labels are removed with \
                 REMOVE)",
            ));
        }
    }
    Ok(WriteOp::Delete {
        layout,
        detach,
        targets: targets.iter().collect(),
    })
}

fn plan_foreach<'q>(
    planner: &mut Planner<'q, '_>,
    plan: &Plan<'q>,
    layout: usize,
    var: &'q str,
    list: &'q Expr,
    body: &'q [Clause],
) -> Result<WriteOp<'q>> {
    let rows = &plan.layouts[layout];
    planner.check_expr(list, Names::of(rows))?;
    if rows.has(var) {
        return Err(err(format!(
            "FOREACH ({var} IN ...): variable `{var}` is already bound"
        )));
    }
    let read = mentioned(body);
    let reads = rows.names.iter().enumerate();
    let reads = reads.filter(|(_, name)| read.contains(name.as_str()));
    let reads = reads.map(|(slot, _)| slot).collect();
    let mut inner = rows.names.clone();
    inner.push(var.to_owned());
    let inner = inner.into_iter().map(|name| (name, None)).collect();
    let (body, _) = planner.clauses(body, inner)?;
    Ok(WriteOp::Foreach {
        layout,
        list,
        reads,
        element: rows.width(),
        body,
    })
}

/// An element whose properties a clause changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Elem {
    Node(u32),
    Edge(u32, u32),
}

impl Elem {
    fn check_writable(self, store: &Store) -> Result<()> {
        if matches!(self, Elem::Edge(..)) && store.multigraph() {
            return Err(Error::RequiresSimpleGraph);
        }
        Ok(())
    }

    /// The attributes that a map which replaces every property leaves alone unless it names
    /// them: a node's labels, and a relationship's type and weight (an attribute of that name is
    /// not the weight, but `weight` in a map is, so none stands for the attribute).
    fn kept(self) -> &'static [&'static str] {
        match self {
            Elem::Node(_) => &[LABEL, LABELS],
            Elem::Edge(..) => &[TYPE, WEIGHT],
        }
    }
}

/// A property to write: key and new value (`None` removes it).
type PropWrite = (Arc<str>, Option<Value>);

/// Keep one entry per node in first-mention order, so errors detected only after
/// collecting all rows do not depend on the store's internal node numbers.
#[derive(Default)]
struct RowNodes<T> {
    positions: HashMap<u32, usize>,
    entries: Vec<(u32, T)>,
}

impl<T: Default> RowNodes<T> {
    fn record(&mut self, n: u32) -> &mut T {
        let index = self.positions.entry(n).or_insert_with(|| {
            self.entries.push((n, T::default()));
            self.entries.len() - 1
        });
        &mut self.entries[*index].1
    }
}

/// The changes of one `SET` (or `REMOVE`) clause, collected from every row on the graph as it
/// was before the clause and applied at once.
#[derive(Default)]
struct Changes {
    /// New property values (`None` removes the property), by element and key.
    props: BTreeMap<(Elem, Arc<str>), Option<Value>>,
    /// The elements that a map replaced every property of. A property of one of them that is not
    /// in `props` was left out by that map, which is the same as setting it to null.
    replaced: BTreeSet<Elem>,
    /// Labels to add and to remove, per node, in order of first mention.
    add: RowNodes<Vec<Arc<str>>>,
    remove: BTreeMap<u32, Vec<Arc<str>>>,
}

/// The statement that a clause belongs to, and the rows it works on.
#[derive(Clone, Copy)]
struct Within<'w> {
    program: &'w Program<'w>,
    params: &'w BTreeMap<String, Value>,
    plan: &'w Plan<'w>,
    layout: usize,
}

impl<'w> Within<'w> {
    /// The evaluation context on the graph as it is in `store`.
    fn cx(self, store: &'w Store) -> Cx<'w, Store> {
        Cx {
            view: store,
            params: self.params,
            program: Some(self.program),
        }
    }

    fn slots(self) -> &'w Slots {
        &self.plan.layouts[self.layout].slots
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
pub(super) fn stored(v: &V, key: &str) -> Result<Option<Value>> {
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
pub(super) fn weight_of(value: &Option<Value>) -> Result<u64> {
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

fn record_labels<'a>(
    scope: &Scope<'_>,
    clause: &str,
    var: &str,
    labels: &[String],
    record: impl FnOnce(u32) -> &'a mut Vec<Arc<str>>,
) -> Result<()> {
    let node = match element(scope.value(var)?.clone(), clause)? {
        None => return Ok(()),
        Some(Elem::Node(n)) => n,
        Some(Elem::Edge(..)) => {
            return Err(err(format!(
                "{clause} {var}:...: labels belong to nodes, and `{var}` is a relationship"
            )));
        }
    };
    let list = record(node);
    for label in labels {
        if !list.iter().any(|x| **x == **label) {
            list.push(Arc::from(label.as_str()));
        }
    }
    Ok(())
}

impl Changes {
    /// Records `key := value`, refusing a different value for the same property.
    fn assign(&mut self, store: &Store, e: Elem, key: &str, value: Option<Value>) -> Result<()> {
        if matches!(e, Elem::Edge(..)) && key == WEIGHT {
            weight_of(&value)?;
        }
        let previous = match self.props.get(&(e, Arc::from(key))) {
            None if self.replaced.contains(&e) && !e.kept().contains(&key) => Some(&None),
            recorded => recorded,
        };
        match previous {
            Some(previous) if *previous != value => {
                let show = |v: &Option<Value>| v.as_ref().map_or("null".into(), Value::to_string);
                let replaced = if previous.is_none() || value.is_none() {
                    "; a map that replaces every property sets those it leaves out to null"
                } else {
                    ""
                };
                Err(err(format!(
                    "conflicting SET: property `{key}` of {} is set to {} and to {} in one clause \
                     (a clause's assignments happen at once, so they must agree{replaced})",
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
                e.check_writable(store)?;
                self.assign(store, e, key, value)
            }
            SetPlan::Replace { var, value, merge } => {
                let Some(e) = element(scope.value(var)?.clone(), "SET")? else {
                    return Ok(());
                };
                e.check_writable(store)?;
                let map: Vec<(Arc<str>, V)> = match cx.eval(value, scope, None)? {
                    V::Map(m) => m.into_inner().into_iter().collect(),
                    V::Node(n) => properties(store.node_attrs(n), Elem::Node(n).kept()),
                    // An attribute `weight` is one like any other for a node; written to a
                    // relationship it would become its weight.
                    V::Edge(a, b) => properties(
                        store.edge_attrs(a, b),
                        match e {
                            Elem::Node(_) => &[TYPE],
                            Elem::Edge(..) => e.kept(),
                        },
                    ),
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
                    // Every property that the map leaves out is set to null: those that the
                    // element has here, and those that other items set. (For those that later
                    // items set, see `replaced`.)
                    let attrs = match e {
                        Elem::Node(n) => store.node_attrs(n),
                        Elem::Edge(a, b) => store.edge_attrs(a, b),
                    };
                    let set = self.props.range((e, Arc::from(""))..);
                    let set = set.take_while(|((x, _), _)| *x == e).map(|((_, k), _)| k);
                    let named: BTreeSet<&str> = map.iter().map(|(k, _)| &**k).collect();
                    let left_out: Vec<Arc<str>> = attrs
                        .into_iter()
                        .flat_map(|m| m.keys())
                        .chain(set)
                        .filter(|k| !named.contains(&***k) && !e.kept().contains(&&***k))
                        .cloned()
                        .collect();
                    for k in left_out {
                        self.assign(store, e, &k, None)?;
                    }
                }
                for (k, v) in map {
                    let value = stored(&v, &k)?;
                    self.assign(store, e, &k, value)?;
                }
                if !merge {
                    self.replaced.insert(e);
                }
                Ok(())
            }
            SetPlan::Labels { var, labels } => {
                record_labels(scope, "SET", var, labels, |n| self.add.record(n))
            }
        }
    }

    /// Records one `REMOVE` item for one row.
    fn record_removal(
        &mut self,
        cx: &Cx<'_, Store>,
        scope: &Scope<'_>,
        item: &RemovePlan<'_>,
    ) -> Result<()> {
        match item {
            RemovePlan::Property { target, key } => {
                let Some(e) = element(cx.eval(target, scope, None)?, "REMOVE")? else {
                    return Ok(());
                };
                e.check_writable(cx.view)?;
                self.assign(cx.view, e, key, None)
            }
            RemovePlan::Labels { var, labels } => {
                record_labels(scope, "REMOVE", var, labels, |n| {
                    self.remove.entry(n).or_default()
                })
            }
        }
    }

    /// Applies the changes: property values first, then labels added, then labels removed.
    fn apply(self, store: &mut Store) -> Result<()> {
        let ticker = Ticker::new();
        let mut by_elem: BTreeMap<Elem, Vec<PropWrite>> = BTreeMap::new();
        for ((e, k), v) in self.props {
            ticker.tick();
            by_elem.entry(e).or_default().push((k, v));
        }
        let mut nodes: BTreeMap<u32, Attrs> = BTreeMap::new();
        let node_attrs = |store: &Store, n: u32| store.node_attrs(n).cloned().unwrap_or_default();
        for (e, writes) in by_elem {
            ticker.tick();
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
        for (n, added) in self.add.entries {
            ticker.tick();
            let attrs = nodes.entry(n).or_insert_with(|| node_attrs(store, n));
            store.counters.labels_added += add_labels(attrs, &added, store.id(n))?;
        }
        for (n, removed) in self.remove {
            ticker.tick();
            let attrs = nodes.entry(n).or_insert_with(|| node_attrs(store, n));
            store.counters.labels_removed += remove_labels(attrs, &removed);
        }
        for (n, attrs) in nodes {
            ticker.tick();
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

/// The attributes of an element as a list of entries, without those named in `skip`.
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

/// Applies `items` to `rows` at once (one `SET` clause, `ON CREATE SET` or `ON MATCH SET`).
fn set_rows(store: &mut Store, at: Within<'_>, items: &[SetPlan<'_>], rows: &[Row]) -> Result<()> {
    let ticker = Ticker::new();
    if items.is_empty() {
        return Ok(());
    }
    let mut changes = Changes::default();
    for row in rows {
        ticker.tick();
        let scope = Scope::new(row, at.slots());
        for item in items {
            changes.record_set(&at.cx(store), &scope, item)?;
        }
    }
    changes.apply(store)
}

/// The attributes of a node to create, or of a relationship together with the weight its
/// `weight` property gives (`edge`). `MERGE` refuses those that its pattern does not match (see
/// `Matcher`): it would not find what it created, and create it again for every row.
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
        let wanted = cx.eval(e, scope, None)?;
        let value = stored(&wanted, key)?;
        if merge && equal(&wanted, &wanted) != Some(true) {
            let value = value.map_or("null".into(), |v| v.to_string());
            return Err(err(format!(
                "MERGE cannot create an element whose property `{key}` is {value}: null and NaN \
                 equal nothing, not even themselves, so the pattern would not match it"
            )));
        }
        // A property that is there twice gets the last value.
        let Some(value) = value else {
            if edge && key == WEIGHT {
                weight = None;
            } else {
                attrs.remove(key.as_str());
            }
            continue;
        };
        let before = if edge && key == WEIGHT {
            let before = weight.replace(weight_of(&Some(value))?);
            before.map(|w| V::Int(w as i64))
        } else {
            let before = attrs.insert(Arc::from(key.as_str()), value);
            before.map(|v| V::from_value(&v))
        };
        if merge && before.is_some_and(|before| equal(&before, &wanted) != Some(true)) {
            return Err(err(format!(
                "MERGE cannot create an element whose property `{key}` has two values: the \
                 pattern would not match it"
            )));
        }
    }
    Ok((attrs, weight))
}

/// Creates the elements of `pattern` for one row, binding their variables in `row`: the new
/// nodes first, in pattern order, then the relationships.
fn create_row(
    store: &mut Store,
    at: Within<'_>,
    pattern: &CreatePlan<'_>,
    row: &mut Row,
    merge: bool,
) -> Result<()> {
    let slots = at.slots();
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
        let scope = Scope::new(row, slots);
        let (mut attrs, _) = evaluate_props(&at.cx(store), &scope, &node.pat.props, merge, false)?;
        let props = attrs.len() as u64;
        let mut wanted: Vec<Arc<str>> = Vec::new();
        for l in &node.pat.labels {
            if !wanted.iter().any(|x| **x == **l) {
                wanted.push(Arc::from(l.as_str()));
            }
        }
        let listed = attrs.contains_key(LABELS);
        let added = add_labels(&mut attrs, &wanted, "(new)")?;
        if merge && listed && added > 0 {
            return Err(err(
                "MERGE cannot create a node whose property `labels` lacks a label of the pattern \
                 (the pattern would not match it)",
            ));
        }
        let v = store.create_node(attrs)?;
        store.counters.properties_set += props;
        store.counters.labels_added += added;
        if let Some(s) = node.slot {
            row[s] = Some(V::Node(v));
        }
        ends.push(v);
    }
    let mut edges = Vec::new();
    for (i, rel) in pattern.rels.iter().enumerate() {
        let (a, b) = (ends[i], ends[i + 1]);
        let (tail, head) = if rel.dir == Dir::In { (b, a) } else { (a, b) };
        let scope = Scope::new(row, slots);
        let (mut attrs, weight) = evaluate_props(&at.cx(store), &scope, rel.props, merge, true)?;
        let props = attrs.len() as u64 + u64::from(weight.is_some());
        attrs.insert(TYPE.into(), Value::from(rel.ty));
        let key = store.create_edge(tail, head, weight.unwrap_or(1), attrs)?;
        store.counters.properties_set += props;
        if let Some(s) = rel.slot {
            row[s] = Some(V::Edge(key.0, key.1));
        }
        edges.push(key);
    }
    if let Some(s) = pattern.path {
        row[s] = Some(V::Path(Trail::along(ends[0], edges)));
    }
    Ok(())
}

/// Replaces the deleted nodes and relationships in values with null. Nothing in the values was deleted
/// when there were `since` deletions. (A relationship may have been created again between the same
/// nodes since then, which is not the one that a value means.)
struct Forget {
    since: u64,
    /// The lists and maps that several values share, by address, and what has become of them, so that
    /// the values share that, too. (As long as an old one is kept, nothing else gets its address.)
    renewed: HashMap<(usize, u32), (V, V)>,
    /// How many deletions there were then.
    at: u64,
}

impl Forget {
    fn since(since: u64) -> Self {
        Forget {
            since,
            renewed: HashMap::new(),
            at: since,
        }
    }

    /// In the values of `rows`, if there were deletions.
    fn rows(&mut self, rows: &mut [Row], store: &Store) {
        let ticker = Ticker::new();
        if store.deletions() > self.since {
            for v in rows.iter_mut().flatten().flatten() {
                ticker.tick();
                self.value(v, store);
            }
        }
    }

    fn value(&mut self, v: &mut V, store: &Store) {
        if store.deletions() > self.at {
            self.at = store.deletions();
            self.renewed.clear();
        }
        if self.at > self.since {
            self.within(v, store);
        }
    }

    fn within(&mut self, v: &mut V, store: &Store) {
        match v {
            V::Node(n) if !store.node_alive(*n) => *v = V::Null,
            V::Edge(a, b) if store.edge_deleted_since((*a, *b), self.since) => *v = V::Null,
            V::Path(path)
                if !store.node_alive(path.start)
                    || path.links.back().any(|link| {
                        !store.node_alive(link.node)
                            || store.edge_deleted_since(link.edge, self.since)
                    }) =>
            {
                *v = V::Null;
            }
            V::List(_) | V::Map(_) => {
                let Some(at) = v.shared_at() else {
                    return self.parts(v, store);
                };
                if let Some((_, new)) = self.renewed.get(&at) {
                    *v = new.clone();
                    return;
                }
                let old = v.clone();
                self.parts(v, store);
                self.renewed.insert(at, (old, v.clone()));
                // The rows that have the new one already keep it.
                if let Some(at) = v.shared_at() {
                    self.renewed.insert(at, (v.clone(), v.clone()));
                }
            }
            _ => {}
        }
    }

    fn parts(&mut self, v: &mut V, store: &Store) {
        match v {
            V::List(List::Trail(part))
                if !part
                    .back()
                    .any(|link| store.edge_deleted_since(link.edge, self.since)) => {}
            V::List(items) => {
                let items = items.make_mut();
                items.iter_mut().for_each(|x| self.within(x, store));
            }
            V::Map(map) => {
                let map = map.make_mut();
                map.values_mut().for_each(|x| self.within(x, store));
            }
            _ => {}
        }
    }
}

/// Collects the elements that a target of `DELETE` gives: a node, a relationship, those of a path
/// or of a list, also of lists in it. Null gives none; any other value is refused.
fn deleted_in(v: &V, nodes: &mut RowNodes<()>, edges: &mut BTreeSet<(u32, u32)>) -> Result<()> {
    match v {
        V::Null => Ok(()),
        V::List(items) => {
            let items = items.items();
            items.iter().try_for_each(|x| deleted_in(x, nodes, edges))
        }
        V::Node(n) => {
            nodes.record(*n);
            Ok(())
        }
        V::Edge(a, b) => {
            edges.insert((*a, *b));
            Ok(())
        }
        V::Path(path) => {
            // (The first one that keeps a relationship is the one that an error names.)
            for n in path.nodes() {
                nodes.record(n);
            }
            edges.extend(path.links.back().map(|link| link.edge));
            Ok(())
        }
        other => Err(err(format!(
            "DELETE needs a node or a relationship, got a {}",
            other.type_name()
        ))),
    }
}

/// Applies the clause `op` of `plan` to `rows` and returns the rows that leave it.
fn apply(
    store: &mut Store,
    program: &Program<'_>,
    params: &BTreeMap<String, Value>,
    plan: &Plan<'_>,
    op: &WriteOp<'_>,
    rows: Vec<Row>,
) -> Result<Vec<Row>> {
    let ticker = Ticker::new();
    let mut rows = Large::new(rows);
    let at = Within {
        program,
        params,
        plan,
        layout: op.layout(),
    };
    if program.options.max_rows == Some(0) && !rows.is_empty() {
        let clause = match op {
            WriteOp::Create { .. } => "CREATE",
            WriteOp::Merge { .. } => "MERGE",
            WriteOp::Set { .. } => "SET",
            WriteOp::Remove { .. } => "REMOVE",
            WriteOp::Delete { .. } => "DELETE",
            WriteOp::Foreach { .. } => "FOREACH",
        };
        program.options.check(rows.len() as u64, clause)?;
    }
    match op {
        WriteOp::Create { patterns, .. } => {
            for row in rows.iter_mut() {
                for p in patterns {
                    ticker.tick();
                    create_row(store, at, p, row, false)?;
                }
            }
        }
        WriteOp::Merge {
            matcher,
            pattern,
            on_create,
            on_match,
            ..
        } => {
            let rows = rows.into_inner();
            return merge_rows(store, at, matcher, pattern, on_create, on_match, rows);
        }
        WriteOp::Set { items, .. } => set_rows(store, at, items, &rows)?,
        WriteOp::Remove { items, .. } => remove_from_rows(store, at, items, &rows)?,
        WriteOp::Delete {
            detach, targets, ..
        } => delete_rows(store, at, *detach, targets, &mut rows)?,
        WriteOp::Foreach {
            list,
            reads,
            element,
            body,
            ..
        } => foreach_rows(store, at, list, (reads, *element, body), &mut rows)?,
    }
    Ok(rows.into_inner())
}

/// `MERGE`, row by row, in order: each row sees what the rows before it created.
fn merge_rows(
    store: &mut Store,
    at: Within<'_>,
    matcher: &ClausePlan<'_>,
    pattern: &CreatePlan<'_>,
    on_create: &[SetPlan<'_>],
    on_match: &[SetPlan<'_>],
    rows: Vec<Row>,
) -> Result<Vec<Row>> {
    if store.multigraph() && !pattern.rels.is_empty() {
        return Err(Error::RequiresSimpleGraph);
    }
    let mut out = Large::new(Vec::with_capacity(rows.len()));
    let mut rows = Large::new(rows.into_iter());
    for mut row in rows.by_ref() {
        let mut found: Vec<Row> = Vec::new();
        {
            let cx = at.cx(store);
            let mut matches = Matcher::new(&cx, matcher, at.slots());
            let mut paths = Vec::new();
            while matches.next(&mut row, &mut paths)? {
                at.program
                    .options
                    .check((out.len() + found.len()) as u64 + 1, "MERGE")?;
                found.push(row.clone());
            }
        }
        if found.is_empty() {
            at.program.options.check(out.len() as u64 + 1, "MERGE")?;
            create_row(store, at, pattern, &mut row, true)?;
            set_rows(store, at, on_create, std::slice::from_ref(&row))?;
            out.push(row);
        } else {
            set_rows(store, at, on_match, &found)?;
            out.extend(found);
        }
    }
    Ok(out.into_inner())
}

fn remove_from_rows(
    store: &mut Store,
    at: Within<'_>,
    items: &[RemovePlan<'_>],
    rows: &[Row],
) -> Result<()> {
    let ticker = Ticker::new();
    let mut changes = Changes::default();
    for row in rows {
        ticker.tick();
        let scope = Scope::new(row, at.slots());
        for item in items {
            changes.record_removal(&at.cx(store), &scope, item)?;
        }
    }
    changes.apply(store)
}

fn delete_rows(
    store: &mut Store,
    at: Within<'_>,
    detach: bool,
    targets: &[&Expr],
    rows: &mut [Row],
) -> Result<()> {
    let ticker = Ticker::new();
    let before = store.deletions();
    let (mut nodes, mut edges) = (RowNodes::default(), BTreeSet::new());
    for row in &*rows {
        ticker.tick();
        let scope = Scope::new(row, at.slots());
        for t in targets {
            let value = at.cx(store).eval(t, &scope, None)?;
            deleted_in(&value, &mut nodes, &mut edges)?;
        }
    }
    for &(n, ()) in &nodes.entries {
        ticker.tick();
        for e in store.incident(n) {
            if detach {
                edges.insert(e);
            } else if !edges.contains(&e) {
                return Err(err(format!(
                    "cannot delete node `{}`: it still has relationships; delete them in the same \
                     clause or use DETACH DELETE",
                    store.id(n)
                )));
            }
        }
    }
    for e in edges {
        ticker.tick();
        if store.edge_alive(e) {
            store.delete_edge(e);
        }
    }
    for (n, ()) in nodes.entries {
        ticker.tick();
        if store.node_alive(n) {
            store.delete_node(n);
        }
    }
    Forget::since(before).rows(rows, store);
    Ok(())
}

/// `FOREACH`: runs the clauses of `body` for every element of every row's list, on a row of its
/// own that has the slots `reads` of the row, and the element in slot `element`. What an
/// iteration deletes is null in all later ones and in the rows after the clause.
fn foreach_rows(
    store: &mut Store,
    at: Within<'_>,
    list: &Expr,
    (reads, element, body): (&[usize], usize, &Plan<'_>),
    rows: &mut [Row],
) -> Result<()> {
    let width = body.layouts[0].width();
    let mut in_rows = Forget::since(store.deletions());
    for row in rows.iter_mut() {
        in_rows.rows(std::slice::from_mut(row), store);
        let items = match at
            .cx(store)
            .eval(list, &Scope::new(row, at.slots()), None)?
        {
            V::Null => Vec::new(),
            V::List(items) => items.into_items().into_inner(),
            other => {
                return Err(err(format!(
                    "FOREACH needs a list, got a {}",
                    other.type_name()
                )));
            }
        };
        let mut in_items = Forget::since(store.deletions());
        let mut current = store.deletions();
        for mut item in items {
            poll();
            in_items.value(&mut item, store);
            if store.deletions() > current {
                current = store.deletions();
                for &slot in reads {
                    row[slot].iter_mut().for_each(|v| in_rows.value(v, store));
                }
            }
            let mut inner: Row = vec![None; width];
            for &slot in reads {
                inner[slot] = row[slot].clone();
            }
            inner[element] = Some(item);
            let mut body_rows = vec![inner];
            for op in &body.ops {
                let Op::Write(w) = op else {
                    unreachable!("FOREACH contains only updates")
                };
                body_rows = apply(store, at.program, at.params, body, w, body_rows)?;
            }
        }
    }
    in_rows.rows(rows, store);
    Ok(())
}

/// Runs every part of a planned statement on `store`, clause by clause: the reading clauses of
/// a part stream rows (see [`run_reads`](super::exec::run_reads)), and each clause that changes
/// the graph receives every row before it applies its changes, so the clauses after it read the
/// changed graph. Answers of subqueries are kept while clauses read, and forgotten when one changes the
/// graph. Returns the values of `RETURN`.
pub(crate) fn run(
    store: &mut Store,
    program: &mut Program<'_>,
    params: &BTreeMap<String, Value>,
) -> Result<Vec<Vec<V>>> {
    let mut results = Large::new(Vec::new());
    for part in &program.parts {
        let mut rows = vec![super::exec::unit_row(part)];
        let mut start = 0;
        loop {
            program.kept = program.unasked();
            let cx = Cx {
                view: &*store,
                params,
                program: Some(&*program),
            };
            let (end, reached) =
                super::exec::run_reads(&cx, part, start, rows, &mut results, Wanted::All)?;
            let Some(Op::Write(op)) = part.ops.get(end) else {
                break;
            };
            #[cfg(test)]
            probes::REACHED.set(reached.clone());
            program.kept = None;
            rows = apply(store, program, params, part, op, reached)?;
            start = end + 1;
        }
    }
    Ok(results.into_inner())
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

/// What tests look at.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::RefCell;

    use super::Row;

    thread_local! {
        /// The rows that reached the last clause that changes the graph, if it is in no `FOREACH`.
        pub(crate) static REACHED: RefCell<Vec<Row>> = const { RefCell::new(Vec::new()) };
    }
}
