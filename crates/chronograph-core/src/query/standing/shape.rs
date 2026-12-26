//! Which queries standing queries maintain, and the static facts the maintenance needs: the
//! steps of the patterns, what the query reads of nodes and edges, and the aggregates.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::analysis::{children, is_aggregate};
use super::super::exec::{MatchOp, Op, Program, ProjectOp};
use super::super::matcher::Step;
use super::super::syntax::{ClauseKind, Dir, Expr, Pattern, Statement};
use crate::attrs::Value;

/// The most steps (nodes and relationships of its patterns) of a maintained query. The standing
/// matcher recurses once per step, unlike the matcher of queries, so that patterns of any length
/// would run out of stack.
const MAX_STEPS: usize = 128;

/// The construct that makes a query unmaintainable, or `None` when standing queries maintain
/// it: one `RETURN` after one or more `MATCH` clauses of fixed-length patterns, whose
/// expressions read only the elements they match.
pub(crate) fn unsupported(stmt: &Statement) -> Option<&'static str> {
    if stmt.parts.len() > 1 {
        return Some("UNION");
    }
    if !stmt.subqueries.is_empty() {
        return Some("a pattern predicate or an EXISTS subquery");
    }
    let mut rel_vars = BTreeSet::new();
    let mut steps = 0;
    for clause in &stmt.parts[0].clauses {
        match &clause.kind {
            ClauseKind::Match { optional: true, .. } => return Some("OPTIONAL MATCH"),
            ClauseKind::Match { patterns, .. } => {
                for p in patterns {
                    steps += 1 + p.steps.len();
                    if let Some(what) = pattern_problem(p, &mut rel_vars) {
                        return Some(what);
                    }
                }
            }
            ClauseKind::Unwind { .. } => return Some("UNWIND"),
            ClauseKind::With(_) => return Some("WITH"),
            ClauseKind::Return(_) => {}
            _ => return Some("a clause that changes the graph"),
        }
    }
    (steps > MAX_STEPS).then_some("more than 128 nodes and relationships in its patterns")
}

fn pattern_problem(p: &Pattern, rel_vars: &mut BTreeSet<String>) -> Option<&'static str> {
    let reserved = |v: &Option<String>| v.as_deref().is_some_and(|v| v.starts_with('\0'));
    if reserved(&p.start.var) {
        return Some("a variable name that starts with NUL");
    }
    for (rel, node) in &p.steps {
        if rel.hops.is_some() {
            return Some("a variable-length relationship");
        }
        if reserved(&rel.var) || reserved(&node.var) {
            return Some("a variable name that starts with NUL");
        }
        if let Some(v) = &rel.var
            && !rel_vars.insert(v.clone())
        {
            return Some("a relationship variable bound twice");
        }
    }
    None
}

/// Attribute keys a query reads.
#[derive(Clone, Debug)]
pub(crate) enum Keys {
    /// These keys (and no others).
    Some(BTreeSet<Arc<str>>),
    /// Any key (`properties`, `keys`, a computed index).
    All,
}

impl Keys {
    fn add(&mut self, key: &str) {
        if let Keys::Some(set) = self {
            set.insert(Arc::from(key));
        }
    }

    pub(crate) fn reads(&self, key: &str) -> bool {
        match self {
            Keys::Some(set) => set.contains(key),
            Keys::All => true,
        }
    }
}

/// What a query reads of the graph besides the elements' existence and IDs.
#[derive(Clone, Debug)]
pub(crate) struct Reads {
    pub(crate) node_keys: Keys,
    pub(crate) edge_keys: Keys,
    /// `weight(r)`.
    pub(crate) weights: bool,
    /// `degree`, `in_degree`, `out_degree`: a node's degree is part of what the query reads.
    pub(crate) degrees: bool,
}

impl Reads {
    /// What a statement reads, also outside of what standing queries maintain: every part of a
    /// `UNION`, every clause and every subquery.
    pub(crate) fn of(stmt: &Statement) -> Reads {
        let mut r = Reads {
            node_keys: Keys::Some(BTreeSet::new()),
            edge_keys: Keys::Some(BTreeSet::new()),
            weights: false,
            degrees: false,
        };
        let queries = stmt.parts.iter().chain(&stmt.subqueries);
        for clause in queries.flat_map(|q| &q.clauses) {
            match &clause.kind {
                ClauseKind::Match {
                    patterns, filter, ..
                } => {
                    for p in patterns {
                        let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
                        for n in nodes {
                            if !n.labels.is_empty() {
                                r.node_keys.add("label");
                                r.node_keys.add("labels");
                            }
                            for (key, e) in &n.props {
                                r.node_keys.add(key);
                                r.expr(e);
                            }
                        }
                        for (rel, _) in &p.steps {
                            if !rel.types.is_empty() {
                                r.edge_keys.add("type");
                            }
                            for (key, e) in &rel.props {
                                r.edge_keys.add(key);
                                r.expr(e);
                            }
                        }
                    }
                    if let Some(f) = filter {
                        r.expr(f);
                    }
                }
                ClauseKind::Unwind { expr, .. } => r.expr(expr),
                ClauseKind::With(p) | ClauseKind::Return(p) => {
                    for (e, _) in &p.items {
                        r.expr(e);
                    }
                    for (e, _) in &p.order {
                        r.expr(e);
                    }
                    if let Some(f) = &p.filter {
                        r.expr(f);
                    }
                }
                _ => {}
            }
        }
        r
    }

    fn both(&mut self, key: &str) {
        self.node_keys.add(key);
        self.edge_keys.add(key);
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            // The base may be a node, an edge or a map: count the key for both kinds.
            Expr::Prop(_, key) => self.both(key),
            Expr::Index(_, i) => match &**i {
                Expr::Lit(Value::Str(key)) => self.both(key),
                _ => {
                    self.node_keys = Keys::All;
                    self.edge_keys = Keys::All;
                }
            },
            Expr::HasLabels(..) => {
                self.node_keys.add("label");
                self.node_keys.add("labels");
            }
            Expr::Call { name, .. } => match name.as_str() {
                "labels" => {
                    self.node_keys.add("label");
                    self.node_keys.add("labels");
                }
                "type" => self.edge_keys.add("type"),
                "properties" | "keys" => {
                    self.node_keys = Keys::All;
                    self.edge_keys = Keys::All;
                }
                "weight" => self.weights = true,
                "degree" | "out_degree" | "outdegree" | "in_degree" | "indegree" => {
                    self.degrees = true;
                }
                _ => {}
            },
            _ => {}
        }
        for c in children(e) {
            self.expr(c);
        }
    }
}

/// One step of the patterns of all `MATCH` clauses, numbered across clauses in the order the
/// matcher runs them (a *position*: the step that first binds a node, or the step of an edge).
#[derive(Clone, Debug)]
pub(crate) struct StepInfo {
    /// The `MATCH` clause (counted from 0).
    pub(crate) clause: usize,
    /// The step within the clause's plan.
    pub(crate) local: usize,
    /// An edge step (`Expand`) rather than the start of a pattern.
    pub(crate) expand: bool,
    /// Whether the step binds a node that no earlier step bound.
    pub(crate) new_node: bool,
    /// The position of the node this step binds (this step if `new_node`).
    pub(crate) node_pos: usize,
    /// For an edge step: the position of the node it starts from (bound by the step before).
    pub(crate) src: usize,
    /// For an edge step: the direction of its relationship.
    pub(crate) dir: Dir,
    /// For an edge step: whether its key records the direction of the edge (`Both` on a
    /// directed graph, where an outgoing and an incoming arc can lead to the same node).
    pub(crate) bit: bool,
}

/// The steps of the `MATCH` operators of `program`'s single part.
pub(crate) fn steps(program: &Program<'_>, directed: bool) -> Vec<StepInfo> {
    let plan = &program.parts[0];
    let mut out: Vec<StepInfo> = Vec::new();
    // Slot → position of the step that bound it.
    let mut bound: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut clause = 0;
    for op in &plan.ops {
        let Op::Match(m) = op else { continue };
        for (local, step) in m.plan.steps.iter().enumerate() {
            let t = out.len();
            let (expand, slot, dir) = match step {
                Step::Start { slot, .. } => (false, *slot, Dir::Out),
                Step::Expand { node_slot, rel, .. } => (true, *node_slot, rel.dir),
            };
            let earlier = slot.and_then(|s| bound.get(&s).copied());
            let new_node = earlier.is_none();
            if let (Some(s), true) = (slot, new_node) {
                bound.insert(s, t);
            }
            let src = if expand { out[t - 1].node_pos } else { t };
            out.push(StepInfo {
                clause,
                local,
                expand,
                new_node,
                node_pos: earlier.unwrap_or(t),
                src,
                dir,
                bit: expand && directed && dir == Dir::Both,
            });
        }
        clause += 1;
    }
    out
}

/// The `MATCH` operators of a planned single query, in order, and its `RETURN`.
pub(crate) fn operators<'p, 'q>(program: &'p Program<'q>) -> (Vec<&'p MatchOp<'q>>, &'p ProjectOp) {
    let plan = &program.parts[0];
    let mut matches = Vec::new();
    let mut ret = None;
    for op in &plan.ops {
        match op {
            Op::Match(m) => matches.push(m),
            Op::Project(p) => ret = Some(p),
            _ => unreachable!("maintained queries only match and return"),
        }
    }
    (matches, ret.expect("a query ends with RETURN"))
}

/// How a group maintains an aggregate call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agg {
    /// `count(*)`: the number of members.
    Rows,
    /// `count(x)`: members whose `x` is not null.
    NonNull,
    /// `sum(x)`: the exact integer total, while every value is an integer.
    Sum,
    /// Every other aggregate (`min`, `max`, `avg`, `collect`, `DISTINCT`): recomputed from the
    /// group's members when the group changes.
    Recomputed,
}

/// Every aggregate call of the `RETURN` items, then of its `ORDER BY` keys, in a fixed order
/// (pre-order), so that every planning of the same text finds them in the same order.
pub(crate) fn aggregate_calls(p: &ProjectOp) -> Vec<&Expr> {
    fn walk<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        if let Expr::Call { name, .. } = e
            && is_aggregate(name)
        {
            out.push(e);
            return;
        }
        for c in children(e) {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for (e, _) in &p.items {
        walk(e, &mut out);
    }
    for (e, _) in &p.order {
        walk(e, &mut out);
    }
    out
}

/// How an aggregate call is maintained.
pub(crate) fn classify(e: &Expr) -> Agg {
    match e {
        Expr::Call {
            name,
            distinct: false,
            star,
            ..
        } => match (name.as_str(), star) {
            ("count", true) => Agg::Rows,
            ("count", false) => Agg::NonNull,
            ("sum", false) => Agg::Sum,
            _ => Agg::Recomputed,
        },
        _ => Agg::Recomputed,
    }
}

/// The argument of an aggregate call (`None` for `count(*)`).
pub(crate) fn argument(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Call { args, .. } => args.first(),
        _ => None,
    }
}
