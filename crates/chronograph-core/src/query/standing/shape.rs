//! Which queries standing queries maintain, and the static facts the maintenance needs: the
//! stages of a query with their instructions, what the query reads of nodes and edges, and the
//! aggregates.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::super::analysis::{DEGREES, children, has_aggregate, is_aggregate, parts};
use super::super::exec::{Layout, MatchOp, Op, Plan, Program, ProjectOp, UnwindOp, clause_exprs};
use super::super::matcher::{Condition, Step};
use super::super::seek::Access;
use super::super::syntax::{ClauseKind, Dir, Expr, NodePat, RelPat, SingleQuery, Statement};
use super::super::value::Slots;
use super::keys::Part;
use crate::attrs::Value;

/// The most steps of one part of a maintained query: the start of each pattern and each of its hops
/// (a relationship with the node after it), `UNWIND` and `WITH`. The standing matcher recurses once
/// per step, unlike the matcher of queries, so that patterns of any length would run out of stack.
const MAX_STEPS: usize = 128;

/// The construct that makes a query unmaintainable, or `None` when standing queries maintain it:
/// its expressions read only the elements that its patterns match and subqueries that can be
/// followed (see [`super::subqueries`]).
pub(crate) fn unsupported(stmt: &Statement) -> Option<&'static str> {
    let mut subqueries = stmt.subqueries.iter().flat_map(|q| &q.parts);
    if let Some(what) = subqueries.find_map(unfollowed) {
        return Some(what);
    }
    for part in &stmt.parts {
        let mut steps = 0;
        for clause in &part.clauses {
            match &clause.kind {
                ClauseKind::Match { patterns, .. } => {
                    if patterns.iter().any(|p| p.shortest.is_some()) {
                        return Some("shortestPath or allShortestPaths");
                    }
                    steps += patterns.iter().map(|p| 1 + p.steps.len()).sum::<usize>();
                }
                ClauseKind::Unwind { .. } | ClauseKind::With(_) => steps += 1,
                ClauseKind::Return(_) => {}
                _ => return Some("a clause that changes the graph"),
            }
        }
        if steps > MAX_STEPS {
            return Some(
                "more than 128 steps in its patterns (the start and each hop count one, like an \
                 UNWIND or a WITH)",
            );
        }
    }
    None
}

/// The construct of a subquery that makes a query unmaintainable, if it has one.
fn unfollowed(query: &SingleQuery) -> Option<&'static str> {
    fn asks(e: &Expr) -> bool {
        matches!(e, Expr::Exists(..) | Expr::Count(..) | Expr::Collect(..))
            || parts(e).into_iter().any(|(_, x)| asks(x))
    }
    for clause in &query.clauses {
        match &clause.kind {
            ClauseKind::Match { optional: true, .. } => {
                return Some("an OPTIONAL MATCH in a subquery");
            }
            ClauseKind::Match { patterns, .. } => {
                if patterns.iter().any(|p| p.shortest.is_some()) {
                    return Some("shortestPath or allShortestPaths");
                }
            }
            ClauseKind::Return(p) => {
                let plain = !p.distinct
                    && p.order.is_empty()
                    && p.skip.is_none()
                    && p.limit.is_none()
                    && !p.items.iter().any(|(e, _)| has_aggregate(e));
                if !plain {
                    return Some("an aggregate, DISTINCT, ORDER BY, SKIP or LIMIT in a subquery");
                }
            }
            ClauseKind::With(_) => return Some("a WITH in a subquery"),
            ClauseKind::Unwind { .. } => return Some("an UNWIND in a subquery"),
            _ => return Some("a clause that changes the graph"),
        }
    }
    let mut exprs = Vec::new();
    clause_exprs(&query.clauses, &mut exprs);
    let nested = exprs.into_iter().any(asks);
    nested.then_some("a subquery within a subquery")
}

/// Whether evaluating one of the properties `props` of a pattern can raise an error. (A variable can:
/// the pattern may bind it only later.)
pub(crate) fn can_fail(props: &[(String, Expr)]) -> bool {
    fn safe(e: &Expr) -> bool {
        match e {
            Expr::Lit(_) | Expr::Null | Expr::Param(_) => true,
            Expr::List(_) | Expr::Map(_) => children(e).into_iter().all(safe),
            _ => false,
        }
    }
    !props.iter().all(|(_, e)| safe(e))
}

/// The least numbers of edges of the trails that a query looks for only in graphs with so many
/// edges, and whose relationships have properties that can raise an error: the edges that are there
/// already raise it once there are enough. (With a least number of 1 there are none.)
pub(crate) fn late_trails(stmt: &Statement) -> Vec<u64> {
    let subqueries = stmt.subqueries.iter().flat_map(|q| &q.parts);
    let queries = stmt.parts.iter().chain(subqueries);
    let clauses = queries.flat_map(|query| &query.clauses);
    let patterns = clauses.flat_map(|clause| match &clause.kind {
        ClauseKind::Match { patterns, .. } => patterns.as_slice(),
        _ => &[],
    });
    let rels = patterns.flat_map(|p| p.steps.iter().map(|(rel, _)| rel));
    rels.filter(|rel| can_fail(&rel.props))
        .filter_map(|rel| rel.hops.map(|(min, _)| min))
        .filter(|min| *min > 1)
        .collect()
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
    /// What the variables are that each subquery can take from outside, by its number and their
    /// names there.
    pub(crate) outside: HashMap<(usize, String), Base>,
}

/// What a value is, as far as the statement says: whose attributes `.key` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Base {
    Node,
    Edge,
    /// A map, a list or another value without attributes in the graph.
    Value,
    Unknown,
}

/// Variables with their values.
type Scope<'q> = HashMap<&'q str, Base>;

/// The variables that the parts of an expression can read.
#[derive(Clone, Copy)]
struct Scopes<'s, 'q> {
    /// Those of the expression itself.
    own: &'s Scope<'q>,
    /// Those that its subqueries take from outside. Any other name is a new variable there.
    outer: &'s Scope<'q>,
    /// Those of the arguments of its aggregates.
    rows: &'s Scope<'q>,
}

impl<'s, 'q> From<&'s Scope<'q>> for Scopes<'s, 'q> {
    fn from(scope: &'s Scope<'q>) -> Self {
        Scopes {
            own: scope,
            outer: scope,
            rows: scope,
        }
    }
}

fn base(e: &Expr, scope: &Scope<'_>) -> Base {
    match e {
        Expr::Var(v) => scope.get(v.as_str()).copied().unwrap_or(Base::Unknown),
        Expr::Lit(_) | Expr::Null | Expr::List(_) | Expr::Map(_) => Base::Value,
        _ => Base::Unknown,
    }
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
            outside: HashMap::new(),
        };
        for part in &stmt.parts {
            r.query(part, Scope::new());
        }
        r
    }

    /// Adds what `query` reads, which starts with the variables in `scope`.
    fn query<'q>(&mut self, query: &'q SingleQuery, mut scope: Scope<'q>) {
        for clause in &query.clauses {
            match &clause.kind {
                ClauseKind::Match {
                    patterns, filter, ..
                } => {
                    // A variable that has a value keeps it, whatever a pattern takes it for.
                    for p in patterns {
                        let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
                        for v in nodes.filter_map(|n| n.var.as_deref()) {
                            scope.entry(v).or_insert(Base::Node);
                        }
                        for (rel, _) in &p.steps {
                            // The variable of a trail is a list.
                            let kind = match rel.hops {
                                None => Base::Edge,
                                Some(_) => Base::Value,
                            };
                            if let Some(v) = rel.var.as_deref() {
                                scope.entry(v).or_insert(kind);
                            }
                        }
                    }
                    for p in patterns {
                        let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
                        for n in nodes {
                            if !n.labels.is_empty() {
                                self.labels();
                            }
                            for (key, e) in &n.props {
                                self.node_keys.add(key);
                                self.expr(e, (&scope).into());
                            }
                        }
                        for (rel, _) in &p.steps {
                            if !rel.types.is_empty() {
                                self.edge_keys.add("type");
                            }
                            for (key, e) in &rel.props {
                                self.edge_keys.add(key);
                                self.expr(e, (&scope).into());
                            }
                        }
                    }
                    if let Some(f) = filter {
                        self.expr(f, (&scope).into());
                    }
                }
                ClauseKind::Unwind { expr, var } => {
                    self.expr(expr, (&scope).into());
                    scope.insert(var.as_str(), Base::Unknown);
                }
                ClauseKind::With(p) | ClauseKind::Return(p) => {
                    let mut columns = if p.star { scope.clone() } else { Scope::new() };
                    for (e, name) in &p.items {
                        self.expr(e, (&scope).into());
                        columns.insert(name.as_str(), base(e, &scope));
                    }
                    // A column hides the variable of its name, except in an aggregate.
                    let mut visible = scope.clone();
                    visible.extend(&columns);
                    let mut outer = visible.clone();
                    if p.distinct || p.items.iter().any(|(e, _)| has_aggregate(e)) {
                        // Only the columns are left, and the variables that are items.
                        let is = |e: &Expr, v: &str| matches!(e, Expr::Var(x) if x == v);
                        let is_item = |v: &str| p.items.iter().any(|(e, _)| is(e, v));
                        outer.retain(|v, _| columns.contains_key(v) || is_item(v));
                    }
                    let scopes = Scopes {
                        own: &visible,
                        outer: &outer,
                        rows: &scope,
                    };
                    for e in p.order.iter().map(|(e, _)| e).chain(&p.filter) {
                        self.expr(e, scopes);
                    }
                    scope = columns;
                }
                _ => {}
            }
        }
    }

    fn labels(&mut self) {
        self.node_keys.add("label");
        self.node_keys.add("labels");
    }

    /// Notes with `add` which attributes of a value of the kind `of` are read.
    fn attrs(&mut self, of: Base, add: impl Fn(&mut Keys)) {
        if matches!(of, Base::Node | Base::Unknown) {
            add(&mut self.node_keys);
        }
        if matches!(of, Base::Edge | Base::Unknown) {
            add(&mut self.edge_keys);
        }
    }

    /// Adds what `e` reads.
    fn expr<'q>(&mut self, e: &'q Expr, mut scopes: Scopes<'_, 'q>) {
        let all = |keys: &mut Keys| *keys = Keys::All;
        let scope = scopes.own;
        match e {
            Expr::Prop(x, key) => self.attrs(base(x, scope), |keys| keys.add(key)),
            Expr::Index(x, i) => match &**i {
                Expr::Lit(Value::Str(key)) => self.attrs(base(x, scope), |keys| keys.add(key)),
                // The position of an item in a list.
                Expr::Lit(_) => {}
                _ => self.attrs(base(x, scope), all),
            },
            Expr::HasLabels(x, _) => {
                let of = base(x, scope);
                if matches!(of, Base::Node | Base::Unknown) {
                    self.labels();
                }
                if matches!(of, Base::Edge | Base::Unknown) {
                    self.edge_keys.add("type");
                }
            }
            Expr::Call { name, args, .. } => match name.as_str() {
                "labels" => self.labels(),
                "type" => self.edge_keys.add("type"),
                "properties" | "keys" => {
                    let of = args.first().map_or(Base::Unknown, |x| base(x, scope));
                    self.attrs(of, all);
                }
                "weight" => self.weights = true,
                name if DEGREES.contains(&name) => self.degrees = true,
                name if is_aggregate(name) => scopes = scopes.rows.into(),
                _ => {}
            },
            Expr::Exists(k, query) | Expr::Count(k, query) | Expr::Collect(k, query) => {
                for (v, of) in scopes.outer {
                    let known = self.outside.entry((k.0, (*v).to_owned())).or_insert(*of);
                    if known != of {
                        *known = Base::Unknown;
                    }
                }
                for part in &query.parts {
                    self.query(part, scopes.outer.clone());
                }
            }
            _ => {}
        }
        for (var, x) in parts(e) {
            match var {
                None => self.expr(x, scopes),
                Some(var) => {
                    let with = |scope: &Scope<'q>| {
                        let mut scope = scope.clone();
                        scope.insert(var, Base::Unknown);
                        scope
                    };
                    let (own, outer) = (with(scopes.own), with(scopes.outer));
                    let rows = with(scopes.rows);
                    self.expr(
                        x,
                        Scopes {
                            own: &own,
                            outer: &outer,
                            rows: &rows,
                        },
                    );
                }
            }
        }
    }
}

/// Where a node comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The step (by its instruction) that bound it first.
    Step(usize),
    /// A column of the row that the stage goes on from.
    Column(usize),
    /// A value computed from others, like an element of an `UNWIND`.
    Value,
}

/// A step of a pattern: a node, and for all but the first the relationship that leads to it.
pub(crate) struct NodeStep<'p, 'q> {
    /// The instruction that starts the clause.
    pub(crate) clause: usize,
    pub(crate) pat: &'q NodePat,
    pub(crate) slot: Option<usize>,
    /// The conditions to check once the node is bound.
    pub(crate) after: &'p [Condition<'q>],
    pub(crate) slots: &'p Slots,
    pub(crate) place: Place,
    /// Whether the step binds a node that nothing before it bound (`place` is the step then).
    pub(crate) new: bool,
    /// Whether checking the properties of the node can raise an error.
    pub(crate) can_fail: bool,
    /// Whether checking `after` is sure to raise no error.
    pub(crate) sure: bool,
    /// How to find the start of a pattern that is not bound.
    pub(crate) access: Option<&'p Access<'q>>,
    pub(crate) rel: Option<RelStep<'q>>,
    /// The path that ends here if its pattern has a name.
    pub(crate) path: Option<PathEnd>,
}

/// The end of a pattern with a name.
pub(crate) struct PathEnd {
    /// The slot of the path.
    pub(crate) slot: usize,
    /// The instruction of its first node.
    pub(crate) first: usize,
}

/// The relationship of a step.
pub(crate) struct RelStep<'q> {
    pub(crate) pat: &'q RelPat,
    pub(crate) slot: Option<usize>,
    /// Whether nothing before the step binds its variable.
    pub(crate) new: bool,
    /// Whether a variable holds its edges, its own or that of a path: so the query can read the
    /// nodes between them as well.
    pub(crate) held: bool,
    /// Where the node that it starts from comes from.
    pub(crate) src: Place,
    /// Whether keys record the direction of the edge (`Both` on a directed graph, where an outgoing
    /// and an incoming arc can lead to the same node).
    pub(crate) bit: bool,
    /// Whether checking its properties can raise an error.
    pub(crate) can_fail: bool,
}

impl NodeStep<'_, '_> {
    /// Whether the step goes on only to the node that is bound already. If a check on the way can
    /// raise an error, it goes to every neighbor, like the matcher of queries.
    pub(crate) fn returns(&self) -> bool {
        !self.new && !self.checks()
    }

    /// Whether a property of the relationship or of the node can raise an error.
    pub(crate) fn checks(&self) -> bool {
        self.can_fail || self.rel.as_ref().is_some_and(|rel| rel.can_fail)
    }
}

/// An instruction of a stage. A match goes through them in order, once each, except that an
/// `OPTIONAL MATCH` without a match skips its steps.
pub(crate) enum Instr<'p, 'q> {
    /// The start of a `MATCH`, whose steps follow; `next` is the instruction behind the clause.
    Clause {
        op: &'p MatchOp<'q>,
        slots: &'p Slots,
        next: usize,
    },
    Node(NodeStep<'p, 'q>),
    /// The end of the `OPTIONAL MATCH` that starts at the given instruction.
    End(usize),
    Unwind {
        op: &'p UnwindOp<'q>,
        slots: &'p Slots,
    },
    /// A `WITH` that takes one row after the other; `width` is that of its rows.
    With {
        op: &'p ProjectOp,
        slots: &'p Slots,
        width: usize,
    },
}

/// A part of the query that takes rows one by one: the clauses up to a projection that needs all
/// of them (for `ORDER BY`, `DISTINCT`, aggregates or a page) and up to the `RETURN`.
pub(crate) struct Stage<'p, 'q> {
    pub(crate) code: Vec<Instr<'p, 'q>>,
    /// The width of the rows that it starts with, and how many columns the stage before fills (none
    /// in the first stage).
    pub(crate) width: usize,
    pub(crate) columns: usize,
    /// The projection at its end, and the variables of the rows that this reads.
    pub(crate) end: &'p ProjectOp,
    pub(crate) layout: &'p Layout,
    /// The columns of the rows it starts with that patterns start or end at.
    pub(crate) anchors: Vec<usize>,
    /// Whether one of its patterns has a name.
    pub(crate) paths: bool,
}

impl<'q> Stage<'_, 'q> {
    /// The instructions that start a clause.
    pub(crate) fn clauses(&self) -> impl Iterator<Item = usize> {
        let starts = self.code.iter().enumerate();
        starts.filter_map(|(k, i)| matches!(i, Instr::Clause { .. }).then_some(k))
    }

    /// Step `t`, which must be one of a pattern.
    pub(crate) fn step(&self, t: usize) -> &NodeStep<'_, 'q> {
        match &self.code[t] {
            Instr::Node(step) => step,
            _ => unreachable!("instruction {t} is a step of a pattern"),
        }
    }

    /// The parts of the keys of its matches.
    pub(crate) fn parts(&self) -> Vec<Part> {
        let mut out = Vec::new();
        let mut optional = 0;
        for instr in &self.code {
            match instr {
                Instr::Clause { op, .. } if op.optional => {
                    optional = out.len();
                    out.push(Part::Matched(0));
                }
                Instr::Clause { .. } | Instr::With { .. } => {}
                Instr::End(_) => out[optional] = Part::Matched(out.len() - optional - 1),
                Instr::Unwind { .. } => out.push(Part::Number),
                Instr::Node(step) => match &step.rel {
                    Some(rel) if rel.pat.hops.is_some() => out.push(Part::Trail),
                    Some(rel) => {
                        out.push(Part::Node);
                        out.extend(rel.bit.then_some(Part::Number));
                    }
                    None => out.extend(step.new.then_some(Part::Node)),
                },
            }
        }
        out
    }
}

/// The stages of one part of a planned query.
pub(crate) fn stages<'p, 'q>(plan: &'p Plan<'q>, directed: bool) -> Vec<Stage<'p, 'q>> {
    let mut out = Vec::new();
    let mut code: Vec<Instr> = Vec::new();
    let (mut width, mut columns) = (plan.layouts[0].width(), 0);
    // Where the variables of the current layout come from, by slot (`None`: not bound yet).
    let mut places: Vec<Option<Place>> = Vec::new();
    for op in &plan.ops {
        match op {
            Op::Match(m) => {
                let layout = &plan.layouts[m.layout];
                places.resize(layout.width(), None);
                let clause = code.len();
                let next = clause + 1 + m.plan.steps.len() + usize::from(m.optional);
                let slots = &layout.slots;
                code.push(Instr::Clause { op: m, slots, next });
                // Where the node of the step before comes from.
                let mut last = Place::Value;
                let mut first = code.len();
                for (i, (step, after)) in m.plan.steps.iter().zip(&m.plan.after).enumerate() {
                    // The path that has this step, if its pattern has a name.
                    let mut paths = m.plan.paths.iter();
                    let path = paths.find(|p| (p.first..=p.last).contains(&i));
                    let here = Place::Step(code.len());
                    let (pat, slot, access, rel) = match step {
                        Step::Start { pat, slot, access } => {
                            first = code.len();
                            (*pat, *slot, Some(access), None)
                        }
                        Step::Expand {
                            rel,
                            node,
                            rel_slot,
                            node_slot,
                            ..
                        } => {
                            let rel = RelStep {
                                pat: rel,
                                slot: *rel_slot,
                                new: rel_slot.is_none_or(|s| places[s].is_none()),
                                held: rel_slot.is_some() || path.is_some(),
                                src: last,
                                bit: directed && rel.dir == Dir::Both,
                                can_fail: can_fail(&rel.props),
                            };
                            (*node, *node_slot, None, Some(rel))
                        }
                    };
                    if let Some(s) = rel.as_ref().and_then(|r| r.slot) {
                        places[s].get_or_insert(Place::Value);
                    }
                    let place = match slot {
                        Some(s) => *places[s].get_or_insert(here),
                        None => here,
                    };
                    last = place;
                    code.push(Instr::Node(NodeStep {
                        clause,
                        pat,
                        slot,
                        after,
                        slots,
                        place,
                        new: place == here,
                        can_fail: can_fail(&pat.props),
                        sure: m.sure[i],
                        access,
                        rel,
                        path: path.filter(|p| p.last == i).map(|p| PathEnd {
                            slot: p.slot,
                            first,
                        }),
                    }));
                }
                if m.optional {
                    code.push(Instr::End(clause));
                }
            }
            Op::Unwind(u) => {
                let layout = &plan.layouts[u.layout];
                places.resize(layout.width(), None);
                places[u.slot] = Some(Place::Value);
                code.push(Instr::Unwind {
                    op: u,
                    slots: &layout.slots,
                });
            }
            Op::Project(p) => {
                let layout = &plan.layouts[p.layout];
                places.resize(layout.width(), None);
                let next = p.next.map(|next| plan.layouts[next].width());
                if let Some(width) = next
                    && p.streamed
                    && p.page == (0, None)
                {
                    let place = |(e, _): &(Expr, String)| match e {
                        Expr::Var(v) => places[layout.slots[v]],
                        _ => None,
                    };
                    places = p
                        .items
                        .iter()
                        .map(|i| place(i).or(Some(Place::Value)))
                        .collect();
                    code.push(Instr::With {
                        op: p,
                        slots: &layout.slots,
                        width,
                    });
                    continue;
                }
                let code = std::mem::take(&mut code);
                out.push(Stage {
                    anchors: anchors(&code),
                    paths: has_path(&code),
                    code,
                    width,
                    columns,
                    end: p,
                    layout,
                });
                (width, columns) = (next.unwrap_or(0), p.items.len());
                places = (0..p.items.len()).map(|c| Some(Place::Column(c))).collect();
            }
            Op::Write(_) => unreachable!("maintained queries only read"),
        }
    }
    out
}

/// The projection that removes the duplicates of a `UNION`, and the variables that it reads: the
/// columns. `None` for any other query.
pub(crate) fn union(program: &Program<'_>) -> Option<(ProjectOp, Layout)> {
    if program.parts.len() < 2 || program.union_all {
        return None;
    }
    let columns = program.columns.iter();
    let op = ProjectOp {
        layout: 0,
        next: None,
        items: columns.map(|c| (Expr::Var(c.clone()), c.clone())).collect(),
        distinct: true,
        aggregating: false,
        order: Vec::new(),
        page: (0, None),
        filter: None,
        streamed: false,
    };
    Some((op, Layout::new(program.columns.clone())))
}

fn has_path(code: &[Instr<'_, '_>]) -> bool {
    let mut code = code.iter();
    code.any(|i| matches!(i, Instr::Node(step) if step.path.is_some()))
}

/// The columns at which the steps of `code` start or end.
fn anchors(code: &[Instr<'_, '_>]) -> Vec<usize> {
    let mut out = BTreeSet::new();
    for instr in code {
        if let Instr::Node(step) = instr {
            let src = step.rel.as_ref().map(|r| r.src);
            for place in [Some(step.place), src].into_iter().flatten() {
                if let Place::Column(c) = place {
                    out.insert(c);
                }
            }
        }
    }
    out.into_iter().collect()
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
