//! Planning and running statements (see the [module docs](super)).
//!
//! A statement is planned once, before anything runs: every clause becomes an [`Op`] over rows
//! of variable slots, with every variable, parameter and call checked, so that errors do not
//! depend on the data. Rows then flow through the operators of each part: reading operators
//! (`MATCH`, `OPTIONAL MATCH`, `UNWIND` and projections that need no other row) stream rows to
//! the next operator one at a time, and a `LIMIT` that is reached stops the operators before it;
//! the other projections and the clauses that change the graph collect every row first.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::QueryResult;
use super::analysis::{
    check_functions, free_vars, has_aggregate, mentioned, missing_param, subqueries, to_columns,
    ungrouped,
};
use super::eval::{Cx, Scope};
use super::matcher::{ClausePlan, Flow, Matcher, Step};
use super::syntax::{
    BinOp, Clause, ClauseKind, Dir, Expr, Pattern, Projection, RemoveItem, SetItem, SingleQuery,
    Statement,
};
use super::update::WriteOp;
use super::value::{Key, Slots, V, err, truth};
use super::view::{GraphView, SnapshotView};
use crate::attrs::{Attrs, Value};
use crate::error::Result;
use crate::graph::Snapshot;

pub(crate) type Row = Vec<Option<V>>;

/// The variables of one segment of a query (the clauses between two projections), each with
/// its slot in the rows of the segment.
#[derive(Debug, Default)]
pub(crate) struct Layout {
    pub(crate) names: Vec<String>,
    pub(crate) slots: Slots,
}

impl Layout {
    fn new(names: Vec<String>) -> Self {
        let slots = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();
        Layout { names, slots }
    }

    pub(crate) fn declare(&mut self, name: &str) -> usize {
        if let Some(&s) = self.slots.get(name) {
            return s;
        }
        self.slots.insert(name.to_owned(), self.names.len());
        self.names.push(name.to_owned());
        self.names.len() - 1
    }

    pub(crate) fn width(&self) -> usize {
        self.names.len()
    }
}

/// A planned statement.
pub(crate) struct Program<'q> {
    pub(crate) parts: Vec<Plan<'q>>,
    pub(crate) union_all: bool,
    /// The columns of the result (empty for a statement without `RETURN`).
    pub(crate) columns: Vec<String>,
    /// The planned subqueries of `EXISTS` and pattern predicates.
    pub(crate) subs: Vec<Option<SubPlan<'q>>>,
}

/// A planned subquery: the outer variables it reads, with their slots in its first segment.
pub(crate) struct SubPlan<'q> {
    pub(crate) imports: Vec<(String, usize)>,
    pub(crate) plan: Plan<'q>,
}

/// The operators of one single query and the layouts of its segments (the first segment is
/// layout 0).
pub(crate) struct Plan<'q> {
    pub(crate) layouts: Vec<Layout>,
    pub(crate) ops: Vec<Op<'q>>,
}

pub(crate) enum Op<'q> {
    Match(MatchOp<'q>),
    Unwind(UnwindOp<'q>),
    Project(ProjectOp),
    Write(WriteOp<'q>),
}

impl Op<'_> {
    /// Whether the operator needs every row before it produces any.
    fn blocking(&self) -> bool {
        match self {
            Op::Project(p) => !p.streamed,
            Op::Write(_) => true,
            Op::Match(_) | Op::Unwind(_) => false,
        }
    }
}

pub(crate) struct MatchOp<'q> {
    pub(crate) layout: usize,
    pub(crate) optional: bool,
    pub(crate) plan: ClausePlan<'q>,
    /// The slots this clause binds (set to null when an `OPTIONAL MATCH` finds nothing).
    pub(crate) binds: Vec<usize>,
}

pub(crate) struct UnwindOp<'q> {
    pub(crate) layout: usize,
    pub(crate) expr: &'q Expr,
    pub(crate) slot: usize,
}

/// `WITH` or `RETURN`.
pub(crate) struct ProjectOp {
    pub(crate) layout: usize,
    /// The layout of the rows a `WITH` produces; `None` for `RETURN`.
    pub(crate) next: Option<usize>,
    pub(crate) items: Vec<(Expr, String)>,
    pub(crate) distinct: bool,
    pub(crate) aggregating: bool,
    /// Sort keys, `true` for descending; after aggregation or `DISTINCT` they read the columns.
    pub(crate) order: Vec<(Expr, bool)>,
    /// `SKIP` and `LIMIT`, evaluated before anything runs.
    pub(crate) page: (usize, Option<usize>),
    /// `WITH ... WHERE`, applied after the page is taken.
    pub(crate) filter: Option<Expr>,
    /// Whether rows can be projected one at a time (no `ORDER BY`, `DISTINCT` or aggregate).
    pub(crate) streamed: bool,
}

/// The pattern kinds of the variables of the current segment (`None` for values of `WITH`,
/// `UNWIND` and the like, whose kind is known only when they are read).
pub(crate) struct Segment {
    pub(crate) layout: usize,
    pub(crate) kinds: HashMap<String, Option<&'static str>>,
}

/// A graph view without nodes, for the expressions evaluated before any graph is read (`SKIP`
/// and `LIMIT`).
pub(crate) struct EmptyView;

impl GraphView for EmptyView {
    type Nodes<'a> = std::ops::Range<u32>;

    fn nodes(&self) -> std::ops::Range<u32> {
        0..0
    }
    fn edge_count(&self) -> usize {
        0
    }
    fn neighbors(&self, _: u32, _: Dir) -> Vec<(u32, (u32, u32))> {
        Vec::new()
    }
    fn node_attrs(&self, _: u32) -> Option<&Attrs> {
        None
    }
    fn edge_attrs(&self, _: u32, _: u32) -> Option<&Attrs> {
        None
    }
    fn weight(&self, _: u32, _: u32) -> u64 {
        unreachable!("an empty view has no edges")
    }
    fn id(&self, _: u32) -> &std::sync::Arc<str> {
        unreachable!("an empty view has no nodes")
    }
    fn out_degree(&self, _: u32) -> usize {
        0
    }
    fn in_degree(&self, _: u32) -> usize {
        0
    }
    fn degree(&self, _: u32) -> usize {
        0
    }
    fn node_order(&self, a: u32, b: u32) -> Ordering {
        a.cmp(&b)
    }
}

/// Every expression of `clauses`, recursively (patterns, conditions, projections, updates).
fn clause_exprs<'q>(clauses: &'q [Clause], out: &mut Vec<&'q Expr>) {
    fn pattern<'q>(p: &'q Pattern, out: &mut Vec<&'q Expr>) {
        out.extend(p.start.props.iter().map(|(_, e)| e));
        for (rel, node) in &p.steps {
            out.extend(rel.props.iter().map(|(_, e)| e));
            out.extend(node.props.iter().map(|(_, e)| e));
        }
    }
    fn set_item<'q>(item: &'q SetItem, out: &mut Vec<&'q Expr>) {
        match item {
            SetItem::Property { target, value, .. } => out.extend([target, value]),
            SetItem::Replace { value, .. } | SetItem::Merge { value, .. } => out.push(value),
            SetItem::Labels { .. } => {}
        }
    }
    for c in clauses {
        match &c.kind {
            ClauseKind::Match {
                patterns, filter, ..
            } => {
                patterns.iter().for_each(|p| pattern(p, out));
                out.extend(filter);
            }
            ClauseKind::Unwind { expr, .. } => out.push(expr),
            ClauseKind::With(p) | ClauseKind::Return(p) => {
                out.extend(p.items.iter().map(|(e, _)| e));
                out.extend(p.order.iter().map(|(e, _)| e));
                out.extend(p.skip.iter().chain(&p.limit).chain(&p.filter));
            }
            ClauseKind::Create(patterns) => patterns.iter().for_each(|p| pattern(p, out)),
            ClauseKind::Merge {
                pattern: p,
                on_create,
                on_match,
            } => {
                pattern(p, out);
                on_create
                    .iter()
                    .chain(on_match)
                    .for_each(|i| set_item(i, out));
            }
            ClauseKind::Set(items) => items.iter().for_each(|i| set_item(i, out)),
            ClauseKind::Remove(items) => {
                for item in items {
                    if let RemoveItem::Property { target, .. } = item {
                        out.push(target);
                    }
                }
            }
            ClauseKind::Delete { targets, .. } => out.extend(targets),
            ClauseKind::Foreach { list, body, .. } => {
                out.push(list);
                clause_exprs(body, out);
            }
        }
    }
}

/// Splits a condition into its `AND`ed parts.
fn conjuncts<'q>(e: &'q Expr, out: &mut Vec<&'q Expr>) {
    match e {
        Expr::Binary(BinOp::And, a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        other => out.push(other),
    }
}

/// The value of `SKIP` or `LIMIT` (`None` without one): a nonnegative integer.
fn page_count(
    params: &BTreeMap<String, Value>,
    e: &Option<Expr>,
    what: &str,
) -> Result<Option<usize>> {
    let Some(e) = e else { return Ok(None) };
    let cx = Cx {
        view: &EmptyView,
        params,
        program: None,
    };
    let slots = Slots::default();
    match cx.eval(e, &Scope::new(&[], &slots), None)? {
        // No result has more than `usize::MAX` rows, so a larger count (possible where `usize`
        // has 32 bits) means the same as `usize::MAX`.
        V::Int(n) if n >= 0 => Ok(Some(usize::try_from(n).unwrap_or(usize::MAX))),
        other => Err(err(format!(
            "{what} needs a nonnegative integer, got {}",
            match other {
                V::Int(n) => n.to_string(),
                other => format!("a {}", other.type_name()),
            }
        ))),
    }
}

/// Plans statements: checks every expression and builds the operators.
pub(crate) struct Planner<'q, 'p> {
    pub(crate) stmt: &'q Statement,
    pub(crate) params: &'p BTreeMap<String, Value>,
    subs: Vec<Option<SubPlan<'q>>>,
    /// The outer variables each planned subquery reads.
    pub(crate) imports: Vec<Vec<String>>,
}

/// Plans `stmt` (see [`Planner`]).
pub(crate) fn plan<'q>(
    stmt: &'q Statement,
    params: &BTreeMap<String, Value>,
) -> Result<Program<'q>> {
    // Parameters and function calls are checked before anything else, so that a missing
    // parameter or a malformed call is an error whether or not any row reaches it.
    let mut all = Vec::new();
    for part in &stmt.parts {
        clause_exprs(&part.clauses, &mut all);
    }
    for sub in &stmt.subqueries {
        clause_exprs(&sub.clauses, &mut all);
    }
    if let Some(name) = all.iter().find_map(|e| missing_param(e, params)) {
        return Err(err(format!("missing parameter ${name}")));
    }
    all.into_iter().try_for_each(check_functions)?;
    let mut planner = Planner {
        stmt,
        params,
        subs: stmt.subqueries.iter().map(|_| None).collect(),
        imports: vec![Vec::new(); stmt.subqueries.len()],
    };
    let mut parts = Vec::with_capacity(stmt.parts.len());
    let mut columns: Option<Vec<String>> = None;
    for part in &stmt.parts {
        let (plan, part_columns) = planner.query(part, Vec::new())?;
        let part_columns = part_columns.unwrap_or_default();
        if let Some(first) = &columns
            && *first != part_columns
        {
            return Err(err(format!(
                "every part of a UNION must return the same columns: {first:?} and \
                 {part_columns:?}"
            )));
        }
        columns.get_or_insert(part_columns);
        parts.push(plan);
    }
    Ok(Program {
        parts,
        union_all: stmt.union_all,
        columns: columns.unwrap_or_default(),
        subs: planner.subs,
    })
}

impl<'q> Planner<'q, '_> {
    /// Plans a single query whose first segment starts with the variables `initial`; returns the
    /// plan and the columns of its `RETURN`, if it has one.
    pub(crate) fn query(
        &mut self,
        q: &'q SingleQuery,
        initial: Vec<String>,
    ) -> Result<(Plan<'q>, Option<Vec<String>>)> {
        self.clauses(&q.clauses, initial)
    }

    /// Plans a sequence of clauses (see [`Planner::query`]).
    pub(crate) fn clauses(
        &mut self,
        clauses: &'q [Clause],
        initial: Vec<String>,
    ) -> Result<(Plan<'q>, Option<Vec<String>>)> {
        let mut plan = Plan {
            layouts: vec![Layout::new(initial.clone())],
            ops: Vec::new(),
        };
        let mut seg = Segment {
            layout: 0,
            kinds: initial.into_iter().map(|n| (n, None)).collect(),
        };
        let mut columns = None;
        for clause in clauses {
            match &clause.kind {
                ClauseKind::Match {
                    optional,
                    patterns,
                    filter,
                } => {
                    let op = self.plan_match(&mut plan, &mut seg, patterns, filter.as_ref())?;
                    plan.ops.push(Op::Match(MatchOp {
                        optional: *optional,
                        ..op
                    }));
                }
                ClauseKind::Unwind { expr, var } => {
                    let visible = plan.layouts[seg.layout].names.clone();
                    self.check_expr(expr, &visible, &[])?;
                    if visible.contains(var) {
                        return Err(err(format!(
                            "UNWIND ... AS {var}: variable `{var}` is already bound"
                        )));
                    }
                    let slot = plan.layouts[seg.layout].declare(var);
                    seg.kinds.insert(var.clone(), None);
                    plan.ops.push(Op::Unwind(UnwindOp {
                        layout: seg.layout,
                        expr,
                        slot,
                    }));
                }
                ClauseKind::With(p) | ClauseKind::Return(p) => {
                    let with = matches!(clause.kind, ClauseKind::With(_));
                    let op = self.plan_projection(&mut plan, &seg, p, with)?;
                    if let Some(next) = op.next {
                        let kinds = op
                            .items
                            .iter()
                            .map(|(e, name)| {
                                let kind = match e {
                                    Expr::Var(v) => seg.kinds.get(v).copied().flatten(),
                                    _ => None,
                                };
                                (name.clone(), kind)
                            })
                            .collect();
                        seg = Segment {
                            layout: next,
                            kinds,
                        };
                    } else {
                        columns = Some(op.items.iter().map(|(_, c)| c.clone()).collect());
                    }
                    plan.ops.push(Op::Project(op));
                }
                _ => {
                    let op = super::update::plan_write(self, &mut plan, &mut seg, clause)?;
                    plan.ops.push(Op::Write(op));
                }
            }
        }
        Ok((plan, columns))
    }

    /// Records the kind of a pattern variable, refusing one variable used as two kinds.
    pub(crate) fn declare(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &mut Segment,
        var: &Option<String>,
        kind: &'static str,
    ) -> Result<Option<usize>> {
        let Some(v) = var else { return Ok(None) };
        if let Some(Some(previous)) = seg.kinds.get(v)
            && *previous != kind
        {
            return Err(err(format!(
                "variable `{v}` is used both as a {previous} and as a {kind}"
            )));
        }
        seg.kinds.insert(v.clone(), Some(kind));
        Ok(Some(plan.layouts[seg.layout].declare(v)))
    }

    /// Plans the subqueries `e` tests, which see the variables `visible`. Pattern predicates
    /// may not introduce variables, and bare ones may appear only in `WHERE` (`in_where`).
    fn plan_subqueries(&mut self, e: &Expr, visible: &[String], in_where: bool) -> Result<()> {
        let mut found = Vec::new();
        subqueries(e, &mut found);
        for k in found {
            let predicate = self.stmt.predicates[k];
            if predicate == Some(true) && !in_where {
                return Err(err(
                    "a pattern can be used as a predicate only in WHERE; elsewhere test it with \
                     EXISTS { MATCH ... }",
                ));
            }
            if self.subs[k].is_some() {
                continue;
            }
            let body: &'q SingleQuery = &self.stmt.subqueries[k];
            let mut names = BTreeSet::new();
            mentioned(body, &self.stmt.subqueries, &mut names);
            if predicate.is_some()
                && let Some(v) = names.iter().find(|n| !visible.contains(n))
            {
                return Err(err(format!(
                    "a pattern predicate cannot introduce the variable `{v}`; bind it before, or \
                     use EXISTS {{ MATCH ... }}"
                )));
            }
            let imported: Vec<String> = visible
                .iter()
                .filter(|v| names.contains(*v))
                .cloned()
                .collect();
            self.imports[k] = imported.clone();
            let (plan, _) = self.query(body, imported.clone())?;
            let imports = imported
                .into_iter()
                .enumerate()
                .map(|(i, n)| (n, i))
                .collect();
            self.subs[k] = Some(SubPlan { imports, plan });
        }
        Ok(())
    }

    /// Checks that `e` reads only the variables `visible` and `extra` (and plans its
    /// subqueries).
    pub(crate) fn check_expr(
        &mut self,
        e: &Expr,
        visible: &[String],
        extra: &[String],
    ) -> Result<()> {
        self.check(e, visible, extra, false)
    }

    /// [`Planner::check_expr`] for a `WHERE` condition, where patterns are predicates, and which
    /// must not be a node, a relationship or a path.
    fn check_where(
        &mut self,
        e: &Expr,
        seg: &Segment,
        visible: &[String],
        extra: &[String],
    ) -> Result<()> {
        if let Expr::Var(v) = e
            && !extra.contains(v)
            && let Some(Some(kind)) = seg.kinds.get(v)
        {
            return Err(err(format!("WHERE needs a boolean, and `{v}` is a {kind}")));
        }
        self.check(e, visible, extra, true)
    }

    fn check(
        &mut self,
        e: &Expr,
        visible: &[String],
        extra: &[String],
        in_where: bool,
    ) -> Result<()> {
        let mut scope = visible.to_vec();
        scope.extend(extra.iter().cloned());
        self.plan_subqueries(e, &scope, in_where)?;
        let mut vars = Vec::new();
        free_vars(e, &self.imports, &mut vars);
        match vars.into_iter().find(|v| !scope.iter().any(|s| s == v)) {
            Some(v) => Err(err(format!("unknown variable `{v}`"))),
            None => Ok(()),
        }
    }

    /// The variables `e` reads (subqueries included), which must be planned.
    pub(crate) fn reads<'e>(&'e self, e: &'e Expr) -> Vec<&'e str> {
        let mut vars = Vec::new();
        free_vars(e, &self.imports, &mut vars);
        vars
    }

    fn plan_match(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &mut Segment,
        patterns: &'q [Pattern],
        filter: Option<&'q Expr>,
    ) -> Result<MatchOp<'q>> {
        let bound: BTreeSet<usize> = (0..plan.layouts[seg.layout].width()).collect();
        let mut steps = Vec::new();
        for p in patterns {
            let slot = self.declare(plan, seg, &p.start.var, "node")?;
            steps.push(Step::Start {
                pat: &p.start,
                slot,
            });
            for (rel, node) in &p.steps {
                let kind = if rel.hops.is_some() {
                    "path"
                } else {
                    "relationship"
                };
                let rel_slot = self.declare(plan, seg, &rel.var, kind)?;
                let node_slot = self.declare(plan, seg, &node.var, "node")?;
                steps.push(Step::Expand {
                    rel,
                    node,
                    rel_slot,
                    node_slot,
                });
            }
        }
        let visible = plan.layouts[seg.layout].names.clone();
        // Slots each step binds, to place every WHERE conjunct right after its last variable.
        let mut known = bound.clone();
        let mut ready_after: Vec<BTreeSet<usize>> = Vec::new();
        for s in &steps {
            match s {
                Step::Start { slot, .. } => known.extend(*slot),
                Step::Expand {
                    rel_slot,
                    node_slot,
                    ..
                } => known.extend(rel_slot.iter().chain(node_slot)),
            }
            ready_after.push(known.clone());
        }
        for p in patterns {
            let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
            for n in nodes {
                for (_, e) in &n.props {
                    self.check_expr(e, &visible, &[])?;
                }
            }
            for (r, _) in &p.steps {
                for (_, e) in &r.props {
                    self.check_expr(e, &visible, &[])?;
                }
            }
        }
        let mut before = Vec::new();
        let mut after: Vec<Vec<&Expr>> = vec![Vec::new(); steps.len()];
        if let Some(filter) = filter {
            self.check_where(filter, seg, &visible, &[])?;
            if has_aggregate(filter) {
                return Err(err("aggregates are not allowed in WHERE"));
            }
            let mut parts = Vec::new();
            conjuncts(filter, &mut parts);
            let slots = &plan.layouts[seg.layout].slots;
            for part in parts {
                let needed: BTreeSet<usize> = self.reads(part).iter().map(|v| slots[*v]).collect();
                if needed.is_subset(&bound) {
                    before.push(part);
                } else {
                    let at = ready_after
                        .iter()
                        .position(|k| needed.is_subset(k))
                        .ok_or_else(|| {
                            err("WHERE uses a variable that this MATCH does not bind (it is bound only by a later MATCH)")
                        })?;
                    after[at].push(part);
                }
            }
        }
        let binds = known.difference(&bound).copied().collect();
        Ok(MatchOp {
            layout: seg.layout,
            optional: false,
            plan: ClausePlan {
                steps,
                before,
                after,
            },
            binds,
        })
    }

    fn plan_projection(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &Segment,
        p: &Projection,
        with: bool,
    ) -> Result<ProjectOp> {
        let clause = if with { "WITH" } else { "RETURN" };
        let names = plan.layouts[seg.layout].names.clone();
        let mut items: Vec<(Expr, String)> = Vec::new();
        if p.star {
            if names.is_empty() && !with {
                return Err(err(format!("{clause} * needs at least one variable")));
            }
            items.extend(names.iter().map(|n| (Expr::Var(n.clone()), n.clone())));
        }
        items.extend(p.items.iter().cloned());
        // Results are read by column name (and rows as name-to-value maps), so names are unique.
        for (i, (_, name)) in items.iter().enumerate() {
            if items[..i].iter().any(|(_, earlier)| earlier == name) {
                return Err(err(format!(
                    "two {clause} items are named `{name}`; give them different names with AS"
                )));
            }
        }
        for (e, _) in &items {
            self.check_expr(e, &names, &[])?;
        }
        let columns: Vec<String> = items.iter().map(|(_, c)| c.clone()).collect();
        let aggregating = items.iter().any(|(e, _)| has_aggregate(e));
        if aggregating {
            // Outside its aggregates, an aggregating item may only read the grouping keys (the
            // items without aggregates): anything else differs between the rows of a group.
            let keys: Vec<&Expr> = items
                .iter()
                .filter(|(e, _)| !has_aggregate(e))
                .map(|(e, _)| e)
                .collect();
            for (e, column) in items.iter().filter(|(e, _)| has_aggregate(e)) {
                if let Some(v) = ungrouped(e, &keys, &|_| false, &self.imports) {
                    return Err(err(format!(
                        "{clause} item `{column}` reads `{v}` outside its aggregates, but `{v}` \
                         is not a grouping key; return it as an item of its own, or aggregate it"
                    )));
                }
            }
        }
        let projected = aggregating || p.distinct;
        let after = || {
            if aggregating {
                "aggregation".to_owned()
            } else {
                format!("{clause} DISTINCT")
            }
        };
        let mut order = Vec::with_capacity(p.order.len());
        for (e, desc) in &p.order {
            self.check_expr(e, &names, &columns)?;
            if !aggregating && has_aggregate(e) {
                return Err(err(format!(
                    "ORDER BY can use aggregates only when a {clause} item aggregates"
                )));
            }
            if !projected {
                order.push((e.clone(), *desc));
                continue;
            }
            let e = to_columns(e, &items);
            let column = |v: &str| columns.iter().any(|c| c == v);
            if let Some(v) = ungrouped(&e, &[], &column, &self.imports) {
                return Err(err(format!(
                    "after {} ORDER BY can only use the returned columns (or expressions \
                     equal to {clause} items), and `{v}` is not one",
                    after()
                )));
            }
            order.push((e, *desc));
        }
        let filter = match &p.filter {
            None => None,
            Some(e) => {
                self.check_where(e, seg, &names, &columns)?;
                if has_aggregate(e) {
                    return Err(err("aggregates are not allowed in WHERE"));
                }
                if projected {
                    let e = to_columns(e, &items);
                    let column = |v: &str| columns.iter().any(|c| c == v);
                    if let Some(v) = ungrouped(&e, &[], &column, &self.imports) {
                        return Err(err(format!(
                            "after {} WHERE can only use the projected columns (or \
                             expressions equal to WITH items), and `{v}` is not one",
                            after()
                        )));
                    }
                    Some(e)
                } else {
                    Some(e.clone())
                }
            }
        };
        let page = (
            page_count(self.params, &p.skip, "SKIP")?.unwrap_or(0),
            page_count(self.params, &p.limit, "LIMIT")?,
        );
        let next = with.then(|| {
            plan.layouts.push(Layout::new(columns.clone()));
            plan.layouts.len() - 1
        });
        Ok(ProjectOp {
            layout: seg.layout,
            next,
            items,
            distinct: p.distinct,
            aggregating,
            order,
            page,
            filter,
            streamed: !p.distinct && p.order.is_empty() && !aggregating,
        })
    }
}

/// Moves rows of one segment through the streaming operators `start..end` of a plan (`end` is
/// the first operator that needs every row, or the end of the plan).
struct Stream<'s, 'a, 'q, G> {
    cx: &'s Cx<'a, G>,
    plan: &'s Plan<'q>,
    end: usize,
    /// Per streamed projection: rows still to skip, and rows taken so far.
    pages: Vec<(usize, usize)>,
    /// Rows that reached `end`.
    out: Vec<Row>,
    /// The values of a streamed final `RETURN`.
    results: &'s mut Vec<Vec<V>>,
    /// Stop at the first row that reaches the end of the plan (for `EXISTS`).
    first_only: bool,
}

impl<G: GraphView> Stream<'_, '_, '_, G> {
    fn push(&mut self, i: usize, row: &mut Row) -> Result<Flow> {
        let plan = self.plan;
        if i == self.end {
            #[cfg(test)]
            if matches!(plan.ops.get(i), Some(Op::Project(p)) if p.next.is_none()) {
                super::matcher::probes::count_kept();
            }
            self.out.push(row.clone());
            let finished = i == plan.ops.len() && self.first_only;
            return Ok(if finished { Flow::Stop } else { Flow::Continue });
        }
        let cx = self.cx;
        match &plan.ops[i] {
            Op::Match(m) => {
                let slots = &plan.layouts[m.layout].slots;
                if !m.optional {
                    return Matcher::new(cx, &m.plan, slots, |r: &mut Row| self.push(i + 1, r))
                        .run(row);
                }
                let mut found = false;
                let flow = Matcher::new(cx, &m.plan, slots, |r: &mut Row| {
                    found = true;
                    self.push(i + 1, r)
                })
                .run(row)?;
                if flow == Flow::Stop || found {
                    return Ok(flow);
                }
                for &s in &m.binds {
                    row[s] = Some(V::Null);
                }
                let flow = self.push(i + 1, row);
                for &s in &m.binds {
                    row[s] = None;
                }
                flow
            }
            Op::Unwind(u) => {
                let slots = &plan.layouts[u.layout].slots;
                let items = match cx.eval(u.expr, &Scope::new(row, slots), None)? {
                    V::Null => Vec::new(),
                    V::List(items) => items,
                    other => vec![other],
                };
                for item in items {
                    row[u.slot] = Some(item);
                    let flow = self.push(i + 1, row);
                    row[u.slot] = None;
                    if flow? == Flow::Stop {
                        return Ok(Flow::Stop);
                    }
                }
                Ok(Flow::Continue)
            }
            Op::Project(p) => {
                let (skip, taken) = &mut self.pages[i];
                if *skip > 0 {
                    *skip -= 1;
                    return Ok(Flow::Continue);
                }
                if p.page.1.is_some_and(|l| *taken >= l) {
                    return Ok(Flow::Stop);
                }
                *taken += 1;
                let full = p.page.1.is_some_and(|l| *taken >= l);
                #[cfg(test)]
                if p.next.is_none() {
                    super::matcher::probes::count_kept();
                }
                let slots = &plan.layouts[p.layout].slots;
                let scope = Scope::new(row, slots);
                let values = p
                    .items
                    .iter()
                    .map(|(e, _)| cx.eval(e, &scope, None))
                    .collect::<Result<Vec<_>>>()?;
                if let Some(f) = &p.filter {
                    let aliases: HashMap<String, V> = p
                        .items
                        .iter()
                        .map(|(_, c)| c.clone())
                        .zip(values.iter().cloned())
                        .collect();
                    let scope = Scope {
                        aliases: Some(&aliases),
                        ..scope
                    };
                    if truth(&cx.eval(f, &scope, None)?, "WHERE")? != Some(true) {
                        return Ok(if full { Flow::Stop } else { Flow::Continue });
                    }
                }
                let flow = match p.next {
                    None => {
                        self.results.push(values);
                        if self.first_only {
                            Flow::Stop
                        } else {
                            Flow::Continue
                        }
                    }
                    Some(next) => {
                        let mut next_row = into_row(values, plan.layouts[next].width());
                        self.push(i + 1, &mut next_row)?
                    }
                };
                Ok(if full { Flow::Stop } else { flow })
            }
            Op::Write(_) => unreachable!("writes end a stream"),
        }
    }
}

/// A row of a segment of `width` slots whose first slots hold `values`.
pub(crate) fn into_row(values: Vec<V>, width: usize) -> Row {
    let mut row: Row = values.into_iter().map(Some).collect();
    row.resize(width, None);
    row
}

/// Runs the operators of `plan` from `start` on `rows` up to the first operator that changes
/// the graph (or the end of the plan): returns its index and the rows that reached it. The
/// values of `RETURN` are appended to `results`. With `first_only` it stops once a row reaches
/// the end of the plan.
pub(crate) fn run_reads<G: GraphView>(
    cx: &Cx<'_, G>,
    plan: &Plan<'_>,
    mut start: usize,
    mut rows: Vec<Row>,
    results: &mut Vec<Vec<V>>,
    first_only: bool,
) -> Result<(usize, Vec<Row>)> {
    loop {
        let end = plan.ops[start..]
            .iter()
            .position(Op::blocking)
            .map_or(plan.ops.len(), |p| start + p);
        // A page that is already full before the first row (LIMIT 0) needs no row at all.
        let empty_page = plan.ops[start..end]
            .iter()
            .any(|op| matches!(op, Op::Project(p) if p.page.1 == Some(0)));
        let pages = plan
            .ops
            .iter()
            .map(|op| match op {
                Op::Project(p) => (p.page.0, 0),
                _ => (0, 0),
            })
            .collect();
        let mut stream = Stream {
            cx,
            plan,
            end,
            pages,
            out: Vec::new(),
            results,
            first_only,
        };
        if !empty_page {
            for mut row in rows {
                if stream.push(start, &mut row)? == Flow::Stop {
                    break;
                }
            }
        }
        let reached = stream.out;
        if end == plan.ops.len() {
            return Ok((end, reached));
        }
        match &plan.ops[end] {
            Op::Project(p) => {
                let values = finish_projection(cx, plan, p, reached)?;
                match p.next {
                    None => {
                        results.extend(values);
                        return Ok((plan.ops.len(), Vec::new()));
                    }
                    Some(next) => {
                        let width = plan.layouts[next].width();
                        rows = values.into_iter().map(|v| into_row(v, width)).collect();
                        start = end + 1;
                    }
                }
            }
            Op::Write(_) => return Ok((end, reached)),
            Op::Match(_) | Op::Unwind(_) => unreachable!("only blocking operators end a stream"),
        }
    }
}

/// Projects `rows` with a projection that needs every row: groups and aggregates, removes
/// duplicates, sorts, takes the page `(skip, limit)` and filters with `WHERE`.
fn finish_projection<G: GraphView>(
    cx: &Cx<'_, G>,
    plan: &Plan<'_>,
    p: &ProjectOp,
    rows: Vec<Row>,
) -> Result<Vec<Vec<V>>> {
    let layout = &plan.layouts[p.layout];
    let slots = &layout.slots;
    let empty: Row = vec![None; layout.width()];
    let items = &p.items;
    // Projected rows with the source rows they came from.
    let mut projected: Vec<(Vec<V>, Vec<usize>)> = Vec::new();
    if p.aggregating {
        let mut groups: BTreeMap<Key, usize> = BTreeMap::new();
        let mut members: Vec<(Vec<V>, Vec<usize>)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let scope = Scope::new(row, slots);
            let key: Vec<V> = items
                .iter()
                .filter(|(e, _)| !has_aggregate(e))
                .map(|(e, _)| cx.eval(e, &scope, None))
                .collect::<Result<_>>()?;
            match groups.get(&Key(key.clone())) {
                Some(&g) => members[g].1.push(r),
                None => {
                    groups.insert(Key(key.clone()), members.len());
                    members.push((key, vec![r]));
                }
            }
        }
        if members.is_empty() && items.iter().all(|(e, _)| has_aggregate(e)) {
            members.push((Vec::new(), Vec::new()));
        }
        for (_, sources) in members {
            let group: Vec<&Row> = sources.iter().map(|&r| &rows[r]).collect();
            let first = group.first().copied().unwrap_or(&empty);
            let scope = Scope::new(first, slots);
            let values = items
                .iter()
                .map(|(e, _)| cx.eval(e, &scope, Some(&group)))
                .collect::<Result<Vec<_>>>()?;
            projected.push((values, sources));
        }
    } else {
        for (r, row) in rows.iter().enumerate() {
            let scope = Scope::new(row, slots);
            let values = items
                .iter()
                .map(|(e, _)| cx.eval(e, &scope, None))
                .collect::<Result<Vec<_>>>()?;
            projected.push((values, vec![r]));
        }
    }
    if p.distinct {
        let mut seen = BTreeSet::new();
        projected.retain(|(values, _)| seen.insert(Key(values.clone())));
    }
    // After aggregation or DISTINCT, sort keys and WHERE read only the projected columns (and
    // the aggregates of each group); otherwise they read the row as well.
    let projection_only = p.aggregating || p.distinct;
    let fill = |values: &[V], aliases: &mut HashMap<String, V>| {
        aliases.clear();
        aliases.extend(
            items
                .iter()
                .map(|(_, c)| c.clone())
                .zip(values.iter().cloned()),
        );
    };
    if !p.order.is_empty() {
        let mut keyed = Vec::with_capacity(projected.len());
        let mut aliases = HashMap::new();
        for (values, sources) in projected {
            let group: Vec<&Row> = sources.iter().map(|&r| &rows[r]).collect();
            fill(&values, &mut aliases);
            let row: &Row = match sources.first() {
                Some(&first) if !projection_only => &rows[first],
                _ => &empty,
            };
            let scope = Scope {
                aliases: Some(&aliases),
                ..Scope::new(row, slots)
            };
            let keys = p
                .order
                .iter()
                .map(|(e, _)| cx.eval(e, &scope, p.aggregating.then_some(&group[..])))
                .collect::<Result<Vec<_>>>()?;
            keyed.push((keys, values, sources));
        }
        keyed.sort_by(|a, b| {
            for (k, (_, desc)) in p.order.iter().enumerate() {
                let o = cx.order(&a.0[k], &b.0[k]);
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        projected = keyed.into_iter().map(|(_, v, s)| (v, s)).collect();
    }
    let (skip, limit) = p.page;
    let page = projected
        .into_iter()
        .skip(skip)
        .take(limit.unwrap_or(usize::MAX));
    let Some(filter) = &p.filter else {
        return Ok(page.map(|(values, _)| values).collect());
    };
    let mut out = Vec::new();
    let mut aliases = HashMap::new();
    for (values, sources) in page {
        fill(&values, &mut aliases);
        let row: &Row = match sources.first() {
            Some(&first) if !projection_only => &rows[first],
            _ => &empty,
        };
        let scope = Scope {
            aliases: Some(&aliases),
            ..Scope::new(row, slots)
        };
        if truth(&cx.eval(filter, &scope, None)?, "WHERE")? == Some(true) {
            out.push(values);
        }
    }
    Ok(out)
}

/// Whether subquery `k` has a result on the row of `scope`.
pub(crate) fn exists<G: GraphView>(cx: &Cx<'_, G>, k: usize, scope: &Scope<'_>) -> Result<bool> {
    let program = cx
        .program
        .ok_or_else(|| err("EXISTS is not allowed here"))?;
    let sub = program.subs[k]
        .as_ref()
        .expect("subqueries are planned before anything runs");
    let mut row: Row = vec![None; sub.plan.layouts[0].width()];
    for (name, slot) in &sub.imports {
        row[*slot] = Some(
            scope
                .lookup(name)?
                .ok_or_else(|| err(format!("variable `{name}` is used before it is bound")))?,
        );
    }
    let mut results = Vec::new();
    let (_, reached) = run_reads(cx, &sub.plan, 0, vec![row], &mut results, true)?;
    Ok(!results.is_empty() || !reached.is_empty())
}

/// The first row of a part: one row of the first segment with nothing bound.
pub(crate) fn unit_row(plan: &Plan<'_>) -> Row {
    vec![None; plan.layouts[0].width()]
}

/// Combines the results of the parts of a `UNION` (duplicates removed unless `UNION ALL`).
pub(crate) fn combine(program: &Program<'_>, rows: Vec<Vec<V>>) -> Vec<Vec<V>> {
    if program.parts.len() < 2 || program.union_all {
        return rows;
    }
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .filter(|r| seen.insert(Key(r.clone())))
        .collect()
}

/// Runs a parsed read-only statement on a snapshot (see [`super::query`]).
pub(crate) fn run(
    snapshot: &Snapshot,
    stmt: &Statement,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult> {
    let mut program = plan(stmt, params)?;
    let g = snapshot.frozen();
    let view = SnapshotView {
        state: snapshot.state(),
        g: &g,
    };
    let cx = Cx {
        view: &view,
        params,
        program: Some(&program),
    };
    let mut results = Vec::new();
    for part in &program.parts {
        run_reads(&cx, part, 0, vec![unit_row(part)], &mut results, false)?;
    }
    let rows = combine(&program, results)
        .iter()
        .map(|values| values.iter().map(|v| cx.to_value(v)).collect())
        .collect();
    Ok(QueryResult {
        columns: std::mem::take(&mut program.columns),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::super::matcher::probes::{KEPT, MATERIALIZED, TRIED};
    use crate::graph::Graph;

    #[test]
    fn a_page_stops_the_search_once_complete() {
        let n = 100;
        let ids: Vec<String> = (0..n).map(|i| format!("v{i:03}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let snap = g.commit("chain");
        // (rows returned, nodes tried, rows kept for RETURN)
        let run = |text: &str| {
            TRIED.with(|t| t.set(0));
            KEPT.with(|k| k.set(0));
            let params = BTreeMap::from([("k".to_string(), crate::attrs::Value::Int(3))]);
            let rows = crate::query::query(&snap, text, &params)
                .unwrap()
                .rows
                .len();
            (rows, TRIED.with(Cell::get), KEPT.with(Cell::get))
        };
        assert_eq!(run("MATCH (n) RETURN n"), (n, n, n));
        assert_eq!(run("MATCH (n) RETURN n LIMIT 1"), (1, 1, 1));
        assert_eq!(run("MATCH (n) RETURN n LIMIT 0"), (0, 0, 0));
        assert_eq!(run("MATCH (n) RETURN n LIMIT $k"), (3, 3, 3));
        // Skipped rows are found but not kept.
        assert_eq!(run("MATCH (n) RETURN n SKIP 5 LIMIT 2"), (2, 7, 2));
        assert_eq!(run("MATCH (n) RETURN n SKIP 98"), (2, n, 2));
        assert_eq!(run("MATCH (n) RETURN n SKIP 200 LIMIT 1"), (0, n, 0));
        // Later clauses continue each row of earlier ones instead of waiting for all of them.
        assert_eq!(run("MATCH (a) MATCH (b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a), (b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a)-[*]->(b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a)-->(b) RETURN a, b LIMIT 1"), (1, 2, 1));
        // Sorting, removing duplicates and aggregating need every row.
        assert_eq!(run("MATCH (n) RETURN n ORDER BY n LIMIT 1"), (1, n, n));
        assert_eq!(run("MATCH (n) RETURN DISTINCT n LIMIT 1"), (1, n, n));
        assert_eq!(run("MATCH (n) RETURN count(*) LIMIT 1"), (1, n, n));
        // A page in WITH stops the search too, and so does the page after it.
        assert_eq!(run("MATCH (n) WITH n LIMIT 2 RETURN n"), (2, 2, 2));
        assert_eq!(run("MATCH (n) WITH n RETURN n LIMIT 2"), (2, 2, 2));
        assert_eq!(
            run("UNWIND range(1, 1000) AS i MATCH (n) RETURN n LIMIT 2"),
            (2, 2, 2)
        );
        // (The bound start node of the optional pattern is tried again for each row.)
        assert_eq!(
            run("MATCH (n) OPTIONAL MATCH (n)-->(m) RETURN m LIMIT 2"),
            (2, 6, 2)
        );
    }

    #[test]
    fn anonymous_trails_copy_no_prefix() {
        let n = 300;
        let ids: Vec<String> = (0..=n).map(|i| format!("v{i:04}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let snap = g.commit("chain");
        let run = |text: String| {
            MATERIALIZED.with(|m| m.set(0));
            let rows = crate::query::query(&snap, &text, &BTreeMap::new())
                .unwrap()
                .rows
                .len();
            (rows, MATERIALIZED.with(Cell::get))
        };
        // n trails, one per length; an anonymous pattern needs none of them as a value.
        let anonymous = format!("MATCH (s)-[*1..{n}]->(t) WHERE id(s) = 'v0000' RETURN t");
        assert_eq!(run(anonymous), (n, 0));
        // A relationship variable needs each trail: 1 + 2 + ... + n edges.
        let named = format!("MATCH (s)-[p*1..{n}]->(t) WHERE id(s) = 'v0000' RETURN t");
        assert_eq!(run(named), (n, n * (n + 1) / 2));
    }
}
