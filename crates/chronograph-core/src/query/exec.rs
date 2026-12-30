//! Planning and running statements (see the [module docs](super)).
//!
//! A statement is planned once, before anything runs: every clause becomes an [`Op`] over rows
//! of variable slots, with every variable, parameter and call checked, so that errors do not
//! depend on the data. Rows then flow through the operators of each part: reading operators
//! (`MATCH`, `OPTIONAL MATCH`, `UNWIND` and projections that need no other row) stream rows to
//! the next operator one at a time, and a `LIMIT` that is reached stops the operators before it;
//! the other projections and the clauses that change the graph collect every row first. (`RETURN DISTINCT`
//! streams too where a subquery needs only some of its rows.)

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use super::analysis::{
    check_functions, children, free_vars, has_aggregate, has_subquery, is_aggregate, is_fixed,
    mentioned, mentioned_in, missing_param, no_aggregates, parts, to_columns, ungrouped,
};
use super::eval::{Cx, Members, Scope};
use super::explain::Trace;
use super::lists::{Lists, Recent};
use super::matcher::{ClausePlan, Condition, Matcher, NamedPath, Step};
use super::seek::{self, Asked};
use super::syntax::{
    self, BinOp, Clause, ClauseKind, Dir, Expr, Pattern, RemoveItem, SetItem, SingleQuery,
    Statement, SubqueryKind,
};
use super::update::WriteOp;
use super::value::{Bound, Key, Slots, V, err, truth};
use super::view::{GraphView, Lack, StateView, Walk};
use super::{ColumnKind, QueryOptions, QueryResult};
use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Large, Ticker};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::lookup::{Kind, Lookups};
use crate::version::Lineage;

pub(crate) type Row = Vec<Option<V>>;

/// The variables of one segment of a query (the clauses between two projections), each with
/// its slot in the rows of the segment.
#[derive(Debug, Default)]
pub(crate) struct Layout {
    pub(crate) names: Vec<String>,
    pub(crate) slots: Slots,
}

impl Layout {
    pub(crate) fn new(names: Vec<String>) -> Self {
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

    pub(crate) fn has(&self, name: &str) -> bool {
        self.slots.contains_key(name)
    }
}

/// The names an expression may read: the variables of the rows, and after a projection its
/// columns.
#[derive(Clone, Copy)]
pub(crate) struct Names<'n> {
    pub(crate) rows: &'n Layout,
    pub(crate) columns: &'n [(Expr, String)],
    /// Whether the expression is an argument of an aggregate: that goes through the rows before
    /// the projection, which have no columns.
    aggregated: bool,
    /// Whether the projection aggregates or is `DISTINCT`, so that only its columns are left.
    projected: bool,
    /// What the variables of `rows` are, if whoever asks needs to know.
    seg: Option<&'n Segment>,
}

impl<'n> Names<'n> {
    /// The variables of `rows` alone.
    pub(crate) fn of(rows: &'n Layout) -> Self {
        Names::after(rows, &[], false)
    }

    /// The columns of a projection of `rows`, and the variables of `rows`.
    fn after(rows: &'n Layout, columns: &'n [(Expr, String)], projected: bool) -> Self {
        Names {
            rows,
            columns,
            aggregated: false,
            projected,
            seg: None,
        }
    }

    /// The same names, for subqueries that are told what those are that they take from here.
    pub(crate) fn within(self, seg: &'n Segment) -> Self {
        Names {
            seg: Some(seg),
            ..self
        }
    }

    fn is_column(&self, name: &str) -> bool {
        self.columns.iter().any(|(_, c)| c == name)
    }

    fn has(&self, name: &str) -> bool {
        self.rows.has(name) || !self.aggregated && self.is_column(name)
    }

    /// The name under which a subquery inside comprehensions that bind `locals` reads `name` from
    /// outside. `None` if it is a new variable of the subquery, as it is when only the columns are
    /// left and it is neither one of them nor the expression of one.
    fn outer<'v>(&self, name: &'v str, locals: &[&str]) -> Option<&'v str>
    where
        'n: 'v,
    {
        let local = locals.contains(&name);
        if local || self.aggregated || !self.projected {
            return (local || self.has(name)).then_some(name);
        }
        let column = column_of(self.columns, name)?;
        // A comprehension that binds the name of the column would capture it: the variable stays,
        // and is refused like one that the comprehension itself reads.
        let captured = locals.contains(&column);
        Some(if captured { name } else { column })
    }

    /// What the variable or the column `name` is (see [`Segment::kind`]) inside comprehensions that bind `locals`.
    fn kind(&self, name: &str, locals: &[&str]) -> Option<Bound> {
        let seg = self.seg.filter(|_| !locals.contains(&name))?;
        let mut columns = self.columns.iter().filter(|_| !self.aggregated);
        match columns.find(|(_, column)| column == name) {
            None => seg.kind(name),
            Some((Expr::Var(v), _)) => seg.kind(v),
            Some(_) => None,
        }
    }

    /// The error for `name`, which is not among them.
    #[cold]
    #[inline(never)]
    fn unknown(&self, name: &str) -> Error {
        if self.is_column(name) {
            err(format!(
                "unknown variable `{name}`: an aggregate in ORDER BY reads the rows before the \
                 projection, which have no column `{name}`; aggregate the column's expression"
            ))
        } else {
            err(format!("unknown variable `{name}`"))
        }
    }
}

/// The column in which a subquery finds `name` when a projection leaves only its columns: the one of that
/// name, or else the first one whose expression is the variable.
pub(crate) fn column_of<'n>(columns: &'n [(Expr, String)], name: &str) -> Option<&'n str> {
    let is_name = |e: &Expr| matches!(e, Expr::Var(v) if v == name);
    let named = columns.iter().find(|(_, column)| column == name);
    let (_, column) = named.or_else(|| columns.iter().find(|(e, _)| is_name(e)))?;
    Some(column)
}

/// A planned statement.
pub(crate) struct Program<'q> {
    pub(crate) options: QueryOptions,
    pub(crate) parts: Vec<Plan<'q>>,
    pub(crate) union_all: bool,
    /// The columns of the result (empty for a statement without `RETURN`).
    pub(crate) columns: Vec<String>,
    /// What each of them holds (see [`super::column_kinds`]).
    pub(crate) column_kinds: Vec<Option<ColumnKind>>,
    /// The planned subqueries of `EXISTS` and pattern predicates.
    pub(crate) subs: Vec<Option<SubPlan<'q>>>,
    /// The lists that are the same for every row, as far as they were needed.
    pub(crate) lists: Arc<Lists>,
    /// Those that came with the last rows.
    pub(crate) recent: Recent,
    /// How many candidate nodes and edges its matchers examined.
    pub(crate) work: Cell<u64>,
    /// How many they may, before they end with an error.
    pub(crate) allowed: Cell<u64>,
    /// What each step does, if the statement is explained.
    pub(crate) trace: Option<Box<Trace>>,
    /// The answers of the subqueries that take nothing from outside, if they are kept: the program
    /// may run on one graph only then, and on one view of it, whose numbers the nodes in them have.
    pub(crate) kept: Option<Kept>,
}

/// What a subquery that takes nothing from outside has answered: `None` if that was an error.
pub(crate) type Answer = Option<V>;

/// An answer with what it took to find it.
pub(crate) struct Found {
    answer: V,
    /// Without what the subqueries in it did that it asked.
    work: u64,
    asked: Vec<usize>,
}

/// The answers of the subqueries that take nothing from outside, by their numbers.
#[derive(Default)]
pub(crate) struct Kept {
    answers: Vec<OnceCell<Answer>>,
    /// What an update has found on the version, for an evaluation from scratch, which takes an answer and its
    /// work when it asks for it.
    found: RefCell<Vec<Option<Found>>>,
    /// Whether the answers are noted there.
    notes: Cell<bool>,
    /// The work of the answers found within the one that is looked for, and which that has asked for.
    within: Cell<u64>,
    asked: RefCell<Vec<usize>>,
    /// The work of the answers taken from `found`.
    pub(crate) spared: Cell<u64>,
}

impl Kept {
    /// Those that are known `answers`, and none yet of the other ones of `n` subqueries.
    pub(crate) fn new(n: usize, answers: &[Option<Answer>]) -> Kept {
        let known = answers.iter().cloned().chain(std::iter::repeat(None));
        let answers = known.map(|answer| answer.map_or_else(OnceCell::new, OnceCell::from));
        Kept {
            answers: answers.take(n).collect(),
            ..Kept::default()
        }
    }

    /// Has the answers that are found from now on noted for an evaluation from scratch.
    pub(crate) fn note(&self) {
        let n = self.answers.len();
        *self.found.borrow_mut() = (0..n).map(|_| None).collect();
        self.notes.set(true);
    }

    /// Takes over what `other` has noted.
    pub(crate) fn take_found(&self, other: &Kept) {
        *self.found.borrow_mut() = other.found.take();
    }

    /// Takes the answer of subquery `k`, and those that it has asked for, from what was found. Gives their work.
    fn take(&self, k: usize) -> u64 {
        let found = self.found.borrow_mut().get_mut(k).and_then(Option::take);
        let Some(found) = found else {
            return 0;
        };
        self.answers[k].get_or_init(|| Some(found.answer));
        let within = found.asked.into_iter().map(|k| self.take(k));
        found.work + within.sum::<u64>()
    }
}

impl Program<'_> {
    /// Whether its matchers have examined more than they may.
    pub(crate) fn is_spent(&self) -> bool {
        self.work.get() > self.allowed.get()
    }

    /// Whether a clause takes only so many rows, so that a run can end long before it has seen all matches.
    pub(crate) fn has_limit(&self) -> bool {
        let mut ops = self.parts.iter().flat_map(|plan| &plan.ops);
        ops.any(|op| matches!(op, Op::Project(p) if p.page.1.is_some()))
    }

    /// Room for the answers of all subqueries, none of which was asked yet (see `kept`).
    pub(crate) fn unasked(&self) -> Option<Kept> {
        Some(Kept::new(self.subs.len(), &[]))
    }

    /// The answer that is kept of subquery `k`, if it was asked.
    pub(crate) fn kept_answer(&self, k: usize) -> Option<Answer> {
        self.kept.as_ref()?.answers[k].get().cloned()
    }

    /// All answers that are kept, by the numbers of the subqueries.
    pub(crate) fn answers(&self) -> Vec<Option<Answer>> {
        let kept = self.kept.iter().flat_map(|kept| &kept.answers);
        kept.map(|answer| answer.get().cloned()).collect()
    }

    /// Keeps these answers, too, where there is none yet. They are from another version, so what is found
    /// from now on is not noted.
    pub(crate) fn keep(&self, answers: &[Option<Answer>]) {
        let Some(kept) = &self.kept else { return };
        kept.notes.set(false);
        for (kept, answer) in kept.answers.iter().zip(answers) {
            if let Some(answer) = answer {
                kept.get_or_init(|| answer.clone());
            }
        }
    }
}

/// A variable that a query starts with, and what it is (see [`Segment::kind`]).
pub(crate) type Given = (String, Option<Bound>);

/// A planned subquery.
pub(crate) struct SubPlan<'q> {
    /// The variables that it takes from outside, by their names there. They have the first slots of the first
    /// segment of each of its parts.
    pub(crate) imports: Vec<Given>,
    /// The parts of its `UNION`, or its only one.
    pub(crate) parts: Vec<Plan<'q>>,
    /// Whether a `UNION` takes out the rows that are there already.
    distinct: bool,
    /// How many rows settle what is asked: one for `EXISTS`, and of a `COUNT { ... }` as many as every
    /// comparison needs that it stands in. `None` if all are wanted.
    pub(crate) enough: Option<usize>,
}

/// The operators of one single query and the layouts of its segments (the first segment is
/// layout 0).
pub(crate) struct Plan<'q> {
    pub(crate) layouts: Vec<Layout>,
    pub(crate) ops: Vec<Op<'q>>,
    /// What the columns of its `RETURN` hold.
    column_kinds: Vec<Option<ColumnKind>>,
}

/// What a statement reads the graph with.
pub(crate) struct Reading {
    /// The indexes that its lookups can use.
    pub(crate) kinds: Vec<Kind>,
    /// Whether it reads the dense adjacency from the start on (see [`super::view::StateView`]).
    pub(crate) dense: bool,
}

impl Program<'_> {
    /// What the statement is to begin with on a graph of `lineage` with the content `state` and the indexes
    /// `there`.
    pub(crate) fn reading(
        &self,
        lineage: &Lineage,
        state: &GraphState,
        there: &Lookups,
    ) -> Reading {
        Reading {
            kinds: self.kinds(Asked::default(), lineage, state, there),
            dense: self.traverses_all(),
        }
    }

    /// [`Program::reading`] on a version.
    pub(crate) fn reading_of(&self, s: &Snapshot) -> Reading {
        self.reading(&s.inner.lineage, s.state(), &s.lookups())
    }

    /// The indexes for whoever looks for all matches of the statement on a version, whatever page of them it gives.
    pub(crate) fn kinds_for_all(&self, s: &Snapshot) -> Vec<Kind> {
        let asked = Asked {
            all: true,
            ..Asked::default()
        };
        self.kinds(asked, &s.inner.lineage, s.state(), &s.lookups())
    }

    /// Adds to `asked` the indexes that the lookups of the statement can use.
    fn kinds(
        &self,
        mut asked: Asked,
        lineage: &Lineage,
        state: &GraphState,
        there: &Lookups,
    ) -> Vec<Kind> {
        let subs = self.subs.iter().flatten().flat_map(|sub| &sub.parts);
        for plan in self.parts.iter().chain(subs) {
            plan.kinds(&mut asked);
        }
        // What the statements so far have tried for want of the index would have paid for it.
        let pays = || lineage.untyped() > StateView::untyped_limit(state);
        if asked.typed && (there.types().is_some() || pays()) {
            asked.add(&Kind::Type);
        }
        if lineage.multi {
            // (The attributes of an edge are its parallel edges there.)
            asked
                .kinds
                .retain(|kind| !matches!(kind, Kind::EdgeAttr(_)));
        }
        asked.kinds
    }

    /// Whether the statement is sure to follow the relationships of every node.
    fn traverses_all(&self) -> bool {
        #[cfg(test)]
        if let Some(dense) = seek::probes::DENSE.get() {
            return dense;
        }
        self.parts.iter().any(|part| match part.ops.first() {
            Some(Op::Match(m)) => m.plan.traverses_all(),
            _ => false,
        })
    }
}

impl Plan<'_> {
    pub(crate) fn kinds(&self, out: &mut Asked) {
        for op in &self.ops {
            match op {
                Op::Match(m) => m.plan.kinds(out),
                Op::Write(w) => w.kinds(out),
                Op::Unwind(_) | Op::Project(_) => {}
            }
        }
    }

    /// Notes in every `MATCH` after how many rows its search stops, if only `last` rows of the plan
    /// are wanted (`None`: all of them).
    fn note_wanted(&mut self, last: Option<usize>) {
        let mut wanted = last;
        for op in self.ops.iter_mut().rev() {
            match op {
                Op::Match(m) => m.plan.wanted = wanted,
                Op::Unwind(_) => {}
                Op::Project(p) if p.streamed => {
                    let (skip, limit) = p.page;
                    let rows = wanted.into_iter().chain(limit).min();
                    wanted = rows.map(|n| n.saturating_add(skip));
                    if p.distinct {
                        // (Rows that are there already do not count.)
                        wanted = wanted.filter(|&n| n <= 1);
                    }
                }
                Op::Project(_) | Op::Write(_) => wanted = None,
            }
        }
    }

    /// Lets a `RETURN DISTINCT` at the end give its rows as they come, if their order needs no other row.
    fn stream_distinct(&mut self) {
        if let Some(Op::Project(p)) = self.ops.last_mut() {
            p.streamed = p.order.is_empty() && !p.aggregating;
        }
    }
}

pub(crate) enum Op<'q> {
    Match(MatchOp<'q>),
    Unwind(UnwindOp<'q>),
    Project(ProjectOp),
    Write(WriteOp<'q>),
}

impl Op<'_> {
    /// Whether the operator needs every row before it produces any.
    pub(crate) fn blocking(&self) -> bool {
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
    pub(crate) binds: Range<usize>,
    /// By step: whether the conditions checked after it are sure to raise no error.
    pub(crate) sure: Vec<bool>,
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
    /// Whether rows are projected one at a time: without `ORDER BY` and aggregates, and with `DISTINCT`
    /// only in the `RETURN` of a subquery that stops once enough rows are there.
    pub(crate) streamed: bool,
}

/// The pattern kinds of the variables of the current segment (`None` for values of `WITH`,
/// `UNWIND` and the like, whose kind is known only when they are read).
#[derive(Default)]
pub(crate) struct Segment {
    pub(crate) layout: usize,
    pub(crate) kinds: HashMap<String, Option<Bound>>,
    /// The variables that some other clause than a pattern gave a value, which may be of any type,
    /// also if a pattern uses them since.
    pub(crate) given: HashSet<String>,
    /// What those of them are that a subquery has from a pattern outside.
    outside: HashMap<String, Bound>,
    /// Those of them that hold nodes or relationships, as the clause says.
    held: HashMap<String, Held>,
}

/// What an expression gives, alone or in lists: nodes or relationships, or their IDs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Node,
    Relationship,
    /// The IDs of relationships, each of which is a list itself, of two nodes, and in how many lists they
    /// are (`None`: that differs, or relationships themselves are among them).
    Ends(Option<usize>),
}

impl From<Held> for ColumnKind {
    fn from(held: Held) -> ColumnKind {
        match held {
            Held::Node => ColumnKind::Node,
            Held::Relationship | Held::Ends(_) => ColumnKind::Relationship,
        }
    }
}

impl Held {
    /// What a list of these gives.
    fn listed(self) -> Held {
        match self {
            Held::Ends(lists) => Held::Ends(lists.map(|n| n + 1)),
            held => held,
        }
    }

    /// What a part of the list gives.
    fn part(self) -> Option<Held> {
        match self {
            Held::Ends(Some(0)) => Some(Held::Node),
            Held::Ends(None) => None,
            held => Some(held),
        }
    }

    /// What an element of the list gives.
    fn element(self) -> Option<Held> {
        match self {
            Held::Ends(Some(lists @ 1..)) => Some(Held::Ends(Some(lists - 1))),
            held => held.part(),
        }
    }

    /// What gives either.
    fn or(self, other: Held) -> Option<Held> {
        match (self, other) {
            _ if self == other => Some(self),
            (Held::Node, _) | (_, Held::Node) => None,
            _ => Some(Held::Ends(None)),
        }
    }
}

impl Segment {
    /// What the variable `name` is if it is not null, where a pattern says so: a node, for example.
    pub(crate) fn kind(&self, name: &str) -> Option<Bound> {
        match self.given.contains(name) {
            true => self.outside.get(name).copied(),
            false => self.kinds.get(name).copied().flatten(),
        }
    }

    /// What `e` gives, if the statement says so. (Any expression can also give null.)
    fn holds(&self, e: &Expr) -> Option<Held> {
        self.holds_in(e, &[])
    }

    /// The same inside of comprehensions, with what their variables hold, the innermost one last.
    fn holds_in(&self, e: &Expr, locals: &[(&str, Option<Held>)]) -> Option<Held> {
        let holds = |x: &Expr| self.holds_in(x, locals);
        match e {
            Expr::Var(v) if locals.iter().any(|(local, _)| local == v) => {
                locals.iter().rfind(|(local, _)| local == v)?.1
            }
            Expr::Var(v) if self.given.contains(v) => self.held.get(v).copied(),
            Expr::Var(v) => Some(match (*self.kinds.get(v)?)? {
                Bound::Node => Held::Node,
                Bound::Relationship | Bound::Trail => Held::Relationship,
                Bound::Path | Bound::Value => return None,
            }),
            Expr::List(items) => self.all_hold(items, locals).map(Held::listed),
            Expr::Case { whens, default, .. } => self.all_hold(
                whens.iter().map(|(_, x)| x).chain(default.as_deref()),
                locals,
            ),
            // (With a text in the brackets, it can be a property.)
            Expr::Index(x, i) if matches!(**i, Expr::Lit(Value::Int(_))) => holds(x)?.element(),
            Expr::Slice(x, ..) => holds(x)?.part(),
            Expr::Call { name, args, .. } => match (name.as_str(), &args[..]) {
                ("startnode" | "endnode" | "nodes", _) => Some(Held::Node),
                ("relationships", _) => Some(Held::Relationship),
                ("id", [x]) => Some(match holds(x)? {
                    Held::Node => Held::Node,
                    _ => Held::Ends(Some(0)),
                }),
                ("collect", [x]) => holds(x).map(Held::listed),
                ("min" | "max", [x]) => holds(x),
                ("head" | "last", [x]) => holds(x)?.element(),
                ("tail", [x]) => holds(x)?.part(),
                ("coalesce", _) => self.all_hold(args, locals),
                _ => None,
            },
            Expr::ListComp { var, list, map, .. } => {
                let list = holds(list);
                match map {
                    None => list?.part(),
                    Some(map) => {
                        let local = (&**var, list.and_then(Held::element));
                        let inner = [locals, &[local]].concat();
                        self.holds_in(map, &inner).map(Held::listed)
                    }
                }
            }
            Expr::Collect(_, query) => {
                let [
                    Clause {
                        kind: ClauseKind::Match { patterns, .. },
                        ..
                    },
                    Clause {
                        kind: ClauseKind::Return(p),
                        ..
                    },
                ] = &query.parts[0].clauses[..]
                else {
                    return None;
                };
                let mut inner = locals.to_vec();
                for p in patterns {
                    let nodes = [&p.start].into_iter().chain(p.steps.iter().map(|(_, n)| n));
                    let nodes = nodes.filter_map(|n| n.var.as_deref());
                    inner.extend(nodes.map(|v| (v, Some(Held::Node))));
                    let rels = p.steps.iter().filter_map(|(r, _)| r.var.as_deref());
                    inner.extend(rels.map(|v| (v, Some(Held::Relationship))));
                    inner.extend(p.path.as_deref().map(|v| (v, None)));
                }
                self.holds_in(&p.items[0].0, &inner).map(Held::listed)
            }
            _ => None,
        }
    }

    /// What every one of `exprs` gives, if they agree. (`null` does with all.)
    fn all_hold<'e>(
        &self,
        exprs: impl IntoIterator<Item = &'e Expr>,
        locals: &[(&str, Option<Held>)],
    ) -> Option<Held> {
        let exprs = exprs.into_iter().filter(|e| !matches!(e, Expr::Null));
        let held = exprs.map(|e| self.holds_in(e, locals));
        held.reduce(|a, b| a?.or(b?)).flatten()
    }
}

/// The value of `e`, or its error, if that is the same for every row and every graph.
pub(crate) fn constant(e: &Expr, params: &BTreeMap<String, Value>) -> Option<Result<V>> {
    is_fixed(e).then(|| before_any_graph(e, params))
}

/// The value of `e`, which reads no variable, on a graph without nodes.
fn before_any_graph(e: &Expr, params: &BTreeMap<String, Value>) -> Result<V> {
    let cx = Cx {
        view: &EmptyView,
        params,
        program: None,
    };
    cx.eval(e, &Scope::new(&[], &Slots::default()), None)
}

/// A graph view without nodes, for the expressions evaluated before any graph is read.
struct EmptyView;

impl GraphView for EmptyView {
    type Nodes<'a> = std::ops::Range<u32>;

    fn nodes(&self) -> std::ops::Range<u32> {
        0..0
    }

    fn node_count(&self) -> usize {
        0
    }

    fn find(&self, _: &str) -> Option<u32> {
        None
    }

    fn is_directed(&self) -> bool {
        true
    }

    fn edge_count(&self) -> usize {
        0
    }

    fn walk(&self, _: u32, _: Dir) -> Walk<'_> {
        Box::new(std::iter::empty())
    }

    fn edge_between(&self, _: u32, _: u32) -> Option<(u32, u32)> {
        None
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
pub(crate) fn clause_exprs<'q>(clauses: &'q [Clause], out: &mut Vec<&'q Expr>) {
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

/// The conditions that `e` joins with `AND`, in order.
fn conjuncts<'q>(e: &'q Expr, out: &mut Vec<Condition<'q>>) {
    match e {
        Expr::Chain(first, rest) if rest[0].0 == BinOp::And => {
            conjuncts(first, out);
            rest.iter().for_each(|(_, x)| conjuncts(x, out));
        }
        Expr::Compare(first, rest) => {
            let operands = std::iter::once(&**first).chain(rest.iter().map(|(_, x)| x));
            out.extend(
                operands
                    .zip(rest)
                    .map(|(left, (op, right))| Condition::Related(left, *op, right)),
            );
        }
        other => out.push(Condition::True(other)),
    }
}

/// Notes in `enough` for every `COUNT { ... }` in `e` that is only compared with numbers how many of
/// its rows settle that (see [`SubPlan::enough`]).
fn note_enough(e: &Expr, params: &BTreeMap<String, Value>, enough: &mut [Option<usize>]) {
    if let Expr::Compare(first, rest) = e {
        let operands: Vec<&Expr> = std::iter::once(&**first)
            .chain(rest.iter().map(|(_, x)| x))
            .collect();
        for (i, x) in operands.iter().enumerate() {
            let Expr::Count(k, _) = x else { continue };
            let before = i.checked_sub(1).map(|b| (rest[b].0.turned(), operands[b]));
            let after = rest.get(i).map(|(op, x)| (*op, x));
            enough[k.0] = before
                .into_iter()
                .chain(after)
                .map(|(op, x)| settled(op, x, params))
                .try_fold(0, |most, rows| Some(most.max(rows?)));
        }
    }
    children(e)
        .into_iter()
        .for_each(|x| note_enough(x, params, enough));
}

/// How many rows settle whether their number is `op` than the number `e`: more of them change
/// nothing. `None` if `e` is not the same number for every row. (An error of `e` is raised where the
/// comparison is evaluated.)
fn settled(op: BinOp, e: &Expr, params: &BTreeMap<String, Value>) -> Option<usize> {
    // `>= n` and `< n` ask whether there are `n`, the others whether there is one more.
    let whole = matches!(op, BinOp::Ge | BinOp::Lt);
    let least = match constant(e, params)?.ok()? {
        V::Int(n) => n,
        V::Float(x) if whole => x.ceil() as i64,
        V::Float(x) => x.floor() as i64,
        _ => return None,
    };
    let rows = least.saturating_add(i64::from(!whole)).max(0);
    Some(usize::try_from(rows).unwrap_or(usize::MAX))
}

/// The value of `SKIP` or `LIMIT` (`None` without one): a nonnegative integer.
fn page_count(
    planner: &mut Planner<'_, '_>,
    e: &Option<Expr>,
    what: &str,
) -> Result<Option<usize>> {
    let Some(e) = e else { return Ok(None) };
    planner.check_expr(e, Names::of(&Layout::default()))?;
    // (Not `constant`: a subquery in `e` is an error only if it is evaluated.)
    match before_any_graph(e, planner.params)? {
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
    /// Whether the statement runs with `max_rows`.
    pub(crate) limited: bool,
    /// The outer variables each subquery reads (once the expression that tests it was checked):
    /// those of the rows, and those of the comprehensions around it.
    pub(crate) imports: Vec<Vec<String>>,
    /// The subqueries found in expressions that are still to be planned, each with its own names
    /// for its `imports`.
    pending: VecDeque<(usize, Vec<Given>)>,
}

/// Plans `stmt` (see [`Planner`]).
pub(crate) fn plan<'q>(
    stmt: &'q Statement,
    params: &BTreeMap<String, Value>,
    options: QueryOptions,
) -> Result<Program<'q>> {
    // Parameters and function calls are checked before anything else, so that a missing
    // parameter or a malformed call is an error whether or not any row reaches it.
    let mut all = Vec::new();
    for part in &stmt.parts {
        clause_exprs(&part.clauses, &mut all);
    }
    for sub in &stmt.subqueries {
        sub.parts
            .iter()
            .for_each(|part| clause_exprs(&part.clauses, &mut all));
    }
    if let Some(name) = all.iter().find_map(|e| missing_param(e, params)) {
        return Err(err(format!("missing parameter ${name}")));
    }
    let mut enough = vec![None; stmt.subqueries.len()];
    for e in all {
        check_functions(e)?;
        note_enough(e, params, &mut enough);
    }
    for (enough, kind) in enough.iter_mut().zip(&stmt.kinds) {
        if matches!(kind, SubqueryKind::Exists | SubqueryKind::Predicate) {
            *enough = Some(1);
        }
    }
    let mut planner = Planner {
        stmt,
        params,
        limited: options.max_rows.is_some(),
        imports: vec![Vec::new(); stmt.subqueries.len()],
        pending: VecDeque::new(),
    };
    let (parts, columns) = planner.union(&stmt.parts, &[], |plan| plan.note_wanted(None))?;
    // Planning a subquery finds the ones inside it. They wait for their turn, because planning
    // each where it appears would recurse into every level.
    let mut subs: Vec<Option<SubPlan>> = stmt.subqueries.iter().map(|_| None).collect();
    while let Some((k, given)) = planner.pending.pop_front() {
        let query = &*stmt.subqueries[k];
        let distinct = query.parts.len() > 1 && !query.union_all;
        let (parts, _) = planner.union(&query.parts, &given, |plan| {
            if enough[k].is_some() {
                plan.stream_distinct();
            }
            // Rows that are there already do not count, so nobody knows how many it takes.
            plan.note_wanted(enough[k].filter(|&n| n <= 1 || !distinct));
        })?;
        let kinds = given.iter().map(|(_, kind)| *kind);
        let imports = planner.imports[k].iter().cloned().zip(kinds);
        subs[k] = Some(SubPlan {
            imports: imports.collect(),
            parts,
            distinct,
            enough: enough[k],
        });
    }
    // A column of a UNION holds what it does in every part.
    let mut column_kinds = parts[0].column_kinds.clone();
    for part in &parts[1..] {
        for (kind, other) in column_kinds.iter_mut().zip(&part.column_kinds) {
            if kind != other {
                *kind = None;
            }
        }
    }
    Ok(Program {
        options,
        parts,
        union_all: stmt.union_all,
        columns,
        column_kinds,
        subs,
        lists: Arc::new(Lists::new(stmt.lists, params)),
        recent: Recent::new(stmt.lists),
        work: Cell::new(0),
        allowed: Cell::new(u64::MAX),
        trace: None,
        kept: None,
    })
}

impl<'q> Planner<'q, '_> {
    /// Plans the parts of a `UNION`, or the only one, and lets `finish` complete each plan; returns
    /// the plans and their columns.
    fn union(
        &mut self,
        parts: &'q [SingleQuery],
        initial: &[Given],
        finish: impl Fn(&mut Plan<'q>),
    ) -> Result<(Vec<Plan<'q>>, Vec<String>)> {
        let mut plans = Vec::with_capacity(parts.len());
        let mut columns: Option<Vec<String>> = None;
        for part in parts {
            let (mut plan, part_columns) = self.query(part, initial.to_vec())?;
            finish(&mut plan);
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
            plans.push(plan);
        }
        Ok((plans, columns.unwrap_or_default()))
    }

    /// Plans a single query whose first segment starts with the variables `initial`; returns the
    /// plan and the columns of its `RETURN`, if it has one.
    pub(crate) fn query(
        &mut self,
        q: &'q SingleQuery,
        initial: Vec<Given>,
    ) -> Result<(Plan<'q>, Option<Vec<String>>)> {
        self.clauses(&q.clauses, initial)
    }

    /// Plans a sequence of clauses (see [`Planner::query`]).
    pub(crate) fn clauses(
        &mut self,
        clauses: &'q [Clause],
        initial: Vec<Given>,
    ) -> Result<(Plan<'q>, Option<Vec<String>>)> {
        let names = || initial.iter().map(|(name, _)| name.clone());
        let mut plan = Plan {
            layouts: vec![Layout::new(names().collect())],
            ops: Vec::new(),
            column_kinds: Vec::new(),
        };
        let mut seg = Segment {
            layout: 0,
            given: names().collect(),
            kinds: names().map(|n| (n, None)).collect(),
            outside: (initial
                .iter()
                .filter_map(|(n, kind)| Some((n.clone(), (*kind)?))))
            .collect(),
            held: HashMap::new(),
        };
        let mut columns = None;
        for clause in clauses {
            cancel::poll();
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
                    let layout = &mut plan.layouts[seg.layout];
                    self.check_expr(expr, Names::of(layout).within(&seg))?;
                    if layout.has(var) {
                        return Err(err(format!(
                            "UNWIND ... AS {var}: variable `{var}` is already bound"
                        )));
                    }
                    let slot = layout.declare(var);
                    let held = seg.holds(expr).and_then(Held::element);
                    let held = held.map(|held| (var.clone(), held));
                    seg.held.extend(held);
                    seg.kinds.insert(var.clone(), None);
                    seg.given.insert(var.clone());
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
                        let mut renamed = Segment {
                            layout: next,
                            ..Segment::default()
                        };
                        for (e, name) in &op.items {
                            let (kind, given) = match e {
                                Expr::Var(v) => {
                                    (seg.kinds.get(v).copied().flatten(), seg.given.contains(v))
                                }
                                _ => (None, true),
                            };
                            renamed.kinds.insert(name.clone(), kind);
                            if given {
                                renamed.given.insert(name.clone());
                                let held = seg.holds(e).map(|held| (name.clone(), held));
                                renamed.held.extend(held);
                                if let Expr::Var(v) = e
                                    && let Some(kind) = seg.outside.get(v)
                                {
                                    renamed.outside.insert(name.clone(), *kind);
                                }
                            }
                        }
                        seg = renamed;
                    } else {
                        columns = Some(op.items.iter().map(|(_, c)| c.clone()).collect());
                        let held = op.items.iter().map(|(e, _)| seg.holds(e));
                        plan.column_kinds = held.map(|h| h.map(ColumnKind::from)).collect();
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
        kind: Bound,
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

    /// Declares the variable of the whole pattern `p`, which must be a new one.
    pub(crate) fn declare_path(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &mut Segment,
        p: &Pattern,
    ) -> Result<Option<usize>> {
        if let Some(v) = &p.path
            && plan.layouts[seg.layout].has(v)
        {
            return Err(err(format!(
                "variable `{v}` is already bound, so it cannot name a path"
            )));
        }
        self.declare(plan, seg, &p.path, Bound::Path)
    }

    /// Checks an expression outside a projection: it reads only the names `visible`, and has no
    /// aggregate, whether or not a row will reach it.
    pub(crate) fn check_expr(&mut self, e: &Expr, visible: Names<'_>) -> Result<()> {
        no_aggregates(e)?;
        self.check_names(e, visible)
    }

    /// Checks that `e` reads only the names `visible`, and notes its subqueries.
    fn check_names(&mut self, e: &Expr, visible: Names<'_>) -> Result<()> {
        self.check_within(e, visible, &mut Vec::new())
    }

    /// [`Planner::check_names`] for a part of an expression inside comprehensions and quantifiers
    /// that bind the variables `locals`.
    fn check_within<'e>(
        &mut self,
        e: &'e Expr,
        visible: Names<'_>,
        locals: &mut Vec<&'e str>,
    ) -> Result<()> {
        let known = |v: &str| locals.contains(&v) || visible.has(v);
        match e {
            Expr::Var(v) if !known(v) => Err(visible.unknown(v)),
            Expr::Exists(k, _) | Expr::Count(k, _) | Expr::Collect(k, _) => {
                self.note_subquery(k.0, visible, locals)
            }
            _ => {
                let aggregate = matches!(e, Expr::Call { name, .. } if is_aggregate(name));
                let visible = Names {
                    aggregated: visible.aggregated || aggregate,
                    ..visible
                };
                for (var, x) in parts(e) {
                    locals.extend(var);
                    self.check_within(x, visible, locals)?;
                    locals.truncate(locals.len() - usize::from(var.is_some()));
                }
                Ok(())
            }
        }
    }

    /// Notes subquery `k` to be planned later. It reads the variables around it (see
    /// [`Names::outer`]); a pattern predicate may not introduce others.
    #[inline(never)]
    fn note_subquery(&mut self, k: usize, visible: Names<'_>, locals: &[&str]) -> Result<()> {
        let query = &self.stmt.subqueries[k];
        // Nested subqueries can introduce names of their own, but still need outer imports.
        if self.stmt.kinds[k] == SubqueryKind::Predicate
            && let Some(v) = mentioned_in(query.clauses(), false)
                .into_iter()
                .find(|v| visible.outer(v, locals).is_none())
        {
            return Err(err(format!(
                "a pattern predicate cannot introduce the variable `{v}`; bind it before, or use \
                 EXISTS {{ MATCH ... }}"
            )));
        }
        let read = mentioned(query.clauses()).into_iter().filter_map(|v| {
            let outer = visible.outer(v, locals)?;
            let kind = visible.kind(outer, locals);
            Some((outer.to_owned(), (v.to_owned(), kind)))
        });
        let (outer, given) = read.unzip();
        self.imports[k] = outer;
        self.pending.push_back((k, given));
        Ok(())
    }

    /// [`Planner::check_expr`] for a `WHERE` condition, which must not be a node, a relationship
    /// or a path.
    fn check_where(&mut self, e: &Expr, seg: &Segment, visible: Names<'_>) -> Result<()> {
        if has_aggregate(e) {
            return Err(err("aggregates are not allowed in WHERE"));
        }
        if let Expr::Var(v) = e
            && !visible.is_column(v)
            && let Some(Some(kind)) = seg.kinds.get(v)
        {
            return Err(err(format!("WHERE needs a boolean, and `{v}` is a {kind}")));
        }
        self.check_names(e, visible)
    }

    fn plan_match(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &mut Segment,
        patterns: &'q [Pattern],
        filter: Option<&'q Expr>,
    ) -> Result<MatchOp<'q>> {
        let bound = plan.layouts[seg.layout].width();
        let mut steps = Vec::new();
        // For each variable the clause binds, in the order of their slots, the step that does.
        let mut binding_step: Vec<usize> = Vec::new();
        let mut paths = Vec::new();
        for p in patterns {
            let first = steps.len();
            let slot = self.declare(plan, seg, &p.start.var, Bound::Node)?;
            binding_step.resize(plan.layouts[seg.layout].width() - bound, steps.len());
            steps.push(Step::start(&p.start, slot));
            for (rel, node) in &p.steps {
                let rel_slot = self.declare(plan, seg, &rel.var, Bound::of(rel))?;
                let node_slot = self.declare(plan, seg, &node.var, Bound::Node)?;
                binding_step.resize(plan.layouts[seg.layout].width() - bound, steps.len());
                steps.push(Step::expand(rel, node, [rel_slot, node_slot], p.shortest));
            }
            let slot = self.declare_path(plan, seg, p)?;
            binding_step.resize(plan.layouts[seg.layout].width() - bound, steps.len() - 1);
            paths.extend(NamedPath::of(slot, first, p));
        }
        let layout = &plan.layouts[seg.layout];
        let visible = Names::of(layout).within(seg);
        for p in patterns {
            let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
            for n in nodes {
                for (_, e) in &n.props {
                    self.check_expr(e, visible)?;
                }
            }
            for (r, _) in &p.steps {
                for (_, e) in &r.props {
                    self.check_expr(e, visible)?;
                }
            }
        }
        let mut before = Vec::new();
        let mut after: Vec<Vec<Condition>> = steps.iter().map(|_| Vec::new()).collect();
        let mut conditions = Vec::new();
        if let Some(filter) = filter {
            self.check_where(filter, seg, visible)?;
            conjuncts(filter, &mut conditions);
        }
        let planner = seek::Planner {
            seg,
            params: self.params,
            imports: &self.imports,
            paths: &paths,
            slots: &layout.slots,
            bound,
            weights: false,
            limited: self.limited,
        };
        // The last step after which one of the conditions so far is checked.
        let mut latest: Option<usize> = None;
        for condition in conditions {
            // Each is checked right after the step that binds the last of its variables.
            let mut ready: Option<usize> = None;
            let mut read = |v: &str| {
                if let Some(new) = layout.slots[v].checked_sub(bound) {
                    ready = ready.max(Some(binding_step[new]));
                }
            };
            match condition {
                Condition::True(e) => free_vars(e, &self.imports, &mut read),
                Condition::Related(a, _, b) => {
                    free_vars(a, &self.imports, &mut read);
                    free_vars(b, &self.imports, &mut read);
                }
            }
            // But one that can fail waits for all those before it: they may guard it.
            if !planner.sure_condition(&condition) {
                ready = ready.max(latest);
            }
            latest = latest.max(ready);
            match ready {
                None => before.push(condition),
                Some(step) => after[step].push(condition),
            }
        }
        // A subquery takes the longest. So it waits for the checks behind it, as far as none of them can fail.
        let asks = |c: &Condition<'_>| match c {
            Condition::True(e) => has_subquery(e),
            Condition::Related(a, _, b) => has_subquery(a) || has_subquery(b),
        };
        for conditions in after.iter_mut().chain([&mut before]) {
            let sure = |c: &Condition<'_>| planner.sure_condition(c);
            let runs = conditions.chunk_by_mut(|a, b| sure(a) && sure(b));
            runs.for_each(|run| run.sort_by_key(asks));
        }
        planner.plan(&mut steps, &after);
        let binds = bound..layout.width();
        let sure = after.iter().map(|conditions| {
            let mut conditions = conditions.iter();
            conditions.all(|c| planner.sure_condition(c))
        });
        let sure = sure.collect();
        Ok(MatchOp {
            layout: seg.layout,
            optional: false,
            plan: ClausePlan {
                steps,
                before,
                after,
                paths,
                weights: false,
                wanted: None,
            },
            binds,
            sure,
        })
    }

    fn plan_projection(
        &mut self,
        plan: &mut Plan<'q>,
        seg: &Segment,
        p: &syntax::Projection,
        with: bool,
    ) -> Result<ProjectOp> {
        let clause = if with { "WITH" } else { "RETURN" };
        let layout = &plan.layouts[seg.layout];
        let mut items: Vec<(Expr, String)> = Vec::new();
        if p.star {
            if layout.names.is_empty() && !with {
                return Err(err(format!("{clause} * needs at least one variable")));
            }
            let all = layout.names.iter();
            items.extend(all.map(|n| (Expr::Var(n.clone()), n.clone())));
        }
        items.extend(p.items.iter().cloned());
        // Results are read by column name (and rows as name-to-value maps), so names are unique.
        let mut columns: HashSet<&str> = HashSet::with_capacity(items.len());
        for (_, name) in &items {
            if !columns.insert(name) {
                return Err(err(format!(
                    "two {clause} items are named `{name}`; give them different names with AS"
                )));
            }
        }
        for (e, _) in &items {
            self.check_names(e, Names::of(layout).within(seg))?;
        }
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
        // What `ORDER BY` and `WHERE` read: the columns, and the variables before the projection.
        let visible = Names::after(layout, &items, projected).within(seg);
        // The items that an equal expression stands for. A column hides the variable of its name:
        // where an item reads that variable, the same expression after it reads the column.
        let hides = |(e, c): &&(Expr, String)| !matches!(e, Expr::Var(v) if v == c);
        let hidden: HashSet<&str> = items.iter().filter(hides).map(|(_, c)| &**c).collect();
        let unhidden = |v: &str| !hidden.contains(v);
        let mut readable = items.clone();
        readable.retain(|(e, _)| ungrouped(e, &[], &unhidden, &self.imports).is_none());
        let after = || {
            if aggregating {
                "aggregation".to_owned()
            } else {
                format!("{clause} DISTINCT")
            }
        };
        let mut order = Vec::with_capacity(p.order.len());
        for (e, desc) in &p.order {
            // A repeated EXISTS reads the column, not a new subquery in the narrower scope.
            let e = if projected {
                to_columns(e, &readable, &self.imports)
            } else {
                e.clone()
            };
            self.check_names(&e, visible)?;
            if !aggregating && has_aggregate(&e) {
                return Err(err(format!(
                    "ORDER BY can use aggregates only when a {clause} item aggregates"
                )));
            }
            let column = |v: &str| columns.contains(v);
            if projected && let Some(v) = ungrouped(&e, &[], &column, &self.imports) {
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
                self.check_where(e, seg, visible)?;
                if projected {
                    let e = to_columns(e, &readable, &self.imports);
                    let column = |v: &str| columns.contains(v);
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
            page_count(self, &p.skip, "SKIP")?.unwrap_or(0),
            page_count(self, &p.limit, "LIMIT")?,
        );
        let next = with.then(|| {
            let names = items.iter().map(|(_, c)| c.clone()).collect();
            plan.layouts.push(Layout::new(names));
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

/// Whether the rows already produced are all that is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// An operator at work on one row: it gives the rows it makes of it one after the other, in the
/// buffer of the row it received.
enum Stage<'s, 'a, 'q, G: GraphView + 'a> {
    Match {
        matcher: Matcher<'s, 'a, 'q, G>,
        /// The slots that become null if nothing matches (`OPTIONAL MATCH`), until a row was
        /// given.
        unmatched: Option<Range<usize>>,
        /// The slots that are null because nothing matched.
        nulls: Option<Range<usize>>,
    },
    Unwind {
        items: std::vec::IntoIter<V>,
        slot: usize,
    },
    /// A projection gives one row, of the next segment.
    Project {
        /// The projected row, and once it was given the row that the projection received.
        other: Row,
        given: bool,
        /// Whether the row completes the projection's page, so that no further row is wanted.
        last: bool,
    },
}

impl<G: GraphView> Stage<'_, '_, '_, G> {
    /// Puts the next row into `row`; without another one, `row` is the row received.
    fn next(&mut self, row: &mut Row, paths: &mut Vec<u64>) -> Result<bool> {
        match self {
            Stage::Match {
                matcher,
                unmatched,
                nulls,
            } => {
                if let Some(slots) = nulls {
                    row[slots.clone()].fill(None);
                    return Ok(false);
                }
                if matcher.next(row, paths)? {
                    *unmatched = None;
                    return Ok(true);
                }
                let Some(slots) = unmatched.take() else {
                    return Ok(false);
                };
                row[slots.clone()].fill(Some(V::Null));
                *nulls = Some(slots);
                Ok(true)
            }
            Stage::Unwind { items, slot } => {
                row[*slot] = items.next();
                Ok(row[*slot].is_some())
            }
            Stage::Project { other, given, .. } => {
                std::mem::swap(row, other);
                *given = !*given;
                Ok(*given)
            }
        }
    }
}

#[derive(Default)]
struct Page {
    skip: usize,
    taken: u64,
    /// Paths yielded by each variable-length step, across all input rows.
    paths: Vec<u64>,
    /// Of a `DISTINCT`: how many rows it received, and the different ones among them.
    received: u64,
    different: BTreeSet<Key>,
}

/// What is wanted of the rows that a plan gives.
#[derive(Clone, Copy)]
pub(crate) enum Wanted<'c> {
    All,
    /// How many there are (for `EXISTS` and `COUNT { ... }`).
    Count(&'c Counted),
}

impl Wanted<'_> {
    /// Whether no further row is wanted.
    fn is_met(self) -> bool {
        match self {
            Wanted::All => false,
            Wanted::Count(counted) => counted
                .enough
                .is_some_and(|enough| counted.found() >= enough as u64),
        }
    }

    /// How many rows were given, `results` or those that were only counted.
    fn given(self, results: &[Vec<V>]) -> u64 {
        match self {
            Wanted::Count(counted) => counted.rows.get(),
            Wanted::All => results.len() as u64,
        }
    }
}

/// The rows of an `EXISTS` or a `COUNT { ... }` so far.
pub(crate) struct Counted {
    rows: Cell<u64>,
    /// The different ones, where a `UNION` takes out the others.
    different: Option<RefCell<BTreeSet<Key>>>,
    /// See [`SubPlan::enough`].
    enough: Option<usize>,
}

impl Counted {
    fn add(&self, values: Vec<V>) {
        self.rows.set(self.rows.get() + 1);
        if let Some(different) = &self.different {
            different.borrow_mut().insert(Key(values));
        }
    }

    fn found(&self) -> u64 {
        match &self.different {
            Some(different) => different.borrow().len() as u64,
            None => self.rows.get(),
        }
    }
}

/// Moves rows of one segment through the streaming operators `start..end` of a plan (`end` is
/// the first operator that needs every row, or the end of the plan).
struct Stream<'s, 'a, 'q, G> {
    cx: &'s Cx<'a, G>,
    plan: &'s Plan<'q>,
    start: usize,
    end: usize,
    options: QueryOptions,
    result_clause: &'static str,
    pages: Vec<Page>,
    /// Rows that reached `end`.
    out: Large<Vec<Row>>,
    /// The values of a streamed final `RETURN`.
    results: &'s mut Vec<Vec<V>>,
    wanted: Wanted<'s>,
    ticker: Ticker,
    trace: Option<&'s Trace>,
}

impl<'s, 'a, 'q, G: GraphView> Stream<'s, 'a, 'q, G> {
    /// Runs the operators on `row`, depth first: every row an operator gives goes through the
    /// operators after it before the operator gives its next one. The operators at work are kept
    /// on a stack of their own, as a statement may have any number of clauses.
    fn run(&mut self, mut row: Row) -> Result<Flow> {
        if self.start == self.end {
            return Ok(self.arrive(row));
        }
        let mut stages: Vec<Stage<'s, 'a, 'q, G>> = Vec::new();
        loop {
            self.ticker.tick();
            let op = self.start + stages.len();
            let flow = if op == self.end {
                self.arrive(row.clone())
            } else {
                match &self.plan.ops[op] {
                    Op::Match(m) => self.open_match(m, &mut stages),
                    Op::Unwind(u) => self.open_unwind(u, &row, &mut stages)?,
                    Op::Project(p) => self.open_project(op, p, &row, &mut stages)?,
                    Op::Write(_) => unreachable!("writes end a stream"),
                }
            };
            if flow == Flow::Stop {
                return Ok(Flow::Stop);
            }
            // The last operator that has another row goes on.
            loop {
                let Some(i) = stages.len().checked_sub(1) else {
                    return Ok(Flow::Continue);
                };
                let stage = &mut stages[i];
                let page = &mut self.pages[i];
                if stage.next(&mut row, &mut page.paths)? {
                    if let Some(trace) = self.trace
                        && !matches!(stage, Stage::Project { .. })
                    {
                        trace.note_row(self.plan, self.start + i);
                    }
                    // Projections already count their page in open_project.
                    if self.options.max_rows.is_some() && !matches!(stage, Stage::Project { .. }) {
                        page.taken += 1;
                        let clause = match &self.plan.ops[self.start + i] {
                            Op::Match(m) if m.optional => "OPTIONAL MATCH",
                            Op::Match(_) => "MATCH",
                            _ => "UNWIND",
                        };
                        self.options.check(page.taken, clause)?;
                    }
                    break;
                }
                if let Some(Stage::Project { last: true, .. }) = stages.pop() {
                    return Ok(Flow::Stop);
                }
            }
        }
    }

    /// Keeps a row that went through every operator.
    fn arrive(&mut self, row: Row) -> Flow {
        #[cfg(test)]
        if matches!(self.plan.ops.get(self.end), Some(Op::Project(p)) if p.next.is_none()) {
            super::matcher::probes::count_kept();
        }
        match self.wanted {
            Wanted::Count(counted) if self.end == self.plan.ops.len() => {
                counted.add(Vec::new());
                if self.wanted.is_met() {
                    return Flow::Stop;
                }
            }
            _ => self.out.push(row),
        }
        Flow::Continue
    }

    // Handing a row to an operator adds a stage if the operator can give rows, and says whether
    // further rows are wanted.

    #[inline(never)]
    fn open_match(&self, m: &'s MatchOp<'q>, stages: &mut Vec<Stage<'s, 'a, 'q, G>>) -> Flow {
        stages.push(Stage::Match {
            matcher: Matcher::new(self.cx, &m.plan, &self.plan.layouts[m.layout].slots),
            unmatched: m.optional.then(|| m.binds.clone()),
            nulls: None,
        });
        Flow::Continue
    }

    #[inline(never)]
    fn open_unwind(
        &self,
        u: &UnwindOp<'_>,
        row: &Row,
        stages: &mut Vec<Stage<'s, 'a, 'q, G>>,
    ) -> Result<Flow> {
        let scope = Scope::new(row, &self.plan.layouts[u.layout].slots);
        let items = match self.cx.eval(u.expr, &scope, None)? {
            V::Null => Vec::new(),
            V::List(items) => items.into_items().into_inner(),
            other => vec![other],
        };
        stages.push(Stage::Unwind {
            items: items.into_iter(),
            slot: u.slot,
        });
        Ok(Flow::Continue)
    }

    /// For the streamed projection `p`, operator `i`: the row counts for its page, is projected
    /// and, for `WITH`, filtered and handed on.
    #[inline(never)]
    fn open_project(
        &mut self,
        i: usize,
        p: &ProjectOp,
        row: &Row,
        stages: &mut Vec<Stage<'s, 'a, 'q, G>>,
    ) -> Result<Flow> {
        let mut different = None;
        if p.distinct {
            different = self.different(i, p, row)?;
            if different.is_none() {
                return Ok(Flow::Continue);
            }
        }
        let Page { skip, taken, .. } = &mut self.pages[i - self.start];
        if *skip > 0 {
            *skip -= 1;
            return Ok(Flow::Continue);
        }
        if p.page.1.is_some_and(|limit| *taken >= limit as u64) {
            return Ok(Flow::Stop);
        }
        *taken += 1;
        let last = p.page.1.is_some_and(|limit| *taken >= limit as u64);
        let done = if last { Flow::Stop } else { Flow::Continue };
        #[cfg(test)]
        if p.next.is_none() {
            super::matcher::probes::count_kept();
        }
        let slots = &self.plan.layouts[p.layout].slots;
        let values = match different {
            None => projected(self.cx, p, slots, row)?,
            values => values,
        };
        let Some(values) = values else {
            return Ok(done);
        };
        if let Some(trace) = self.trace {
            trace.note_row(self.plan, i);
        }
        let Some(next) = p.next else {
            let given = self.wanted.given(self.results);
            self.options.check(given + 1, self.result_clause)?;
            match self.wanted {
                Wanted::Count(counted) => counted.add(values),
                Wanted::All => self.results.push(values),
            }
            let met = self.wanted.is_met();
            return Ok(if met { Flow::Stop } else { done });
        };
        self.options.check(*taken, "WITH")?;
        stages.push(Stage::Project {
            other: into_row(values, self.plan.layouts[next].width()),
            given: false,
            last,
        });
        Ok(Flow::Continue)
    }

    /// The values that the streamed `RETURN DISTINCT` `p`, operator `i`, makes of `row`, unless it has made
    /// them of a row before.
    #[inline(never)]
    fn different(&mut self, i: usize, p: &ProjectOp, row: &Row) -> Result<Option<Vec<V>>> {
        let page = &mut self.pages[i - self.start];
        page.received += 1;
        self.options.check(page.received, "DISTINCT")?;
        let slots = &self.plan.layouts[p.layout].slots;
        let values = projected(self.cx, p, slots, row)?;
        Ok(values.filter(|values| page.different.insert(Key(values.clone()))))
    }
}

/// The values that the projection `p`, which takes one row after the other, makes of `row`, unless
/// its `WHERE` refuses them.
pub(crate) fn projected<G: GraphView>(
    cx: &Cx<'_, G>,
    p: &ProjectOp,
    slots: &Slots,
    row: &Row,
) -> Result<Option<Vec<V>>> {
    let mut values = Vec::with_capacity(p.items.len());
    for (e, _) in &p.items {
        values.push(cx.eval(e, &Scope::new(row, slots), None)?);
    }
    if let Some(filter) = &p.filter {
        let mut columns = HashMap::new();
        name_columns(&p.items, &values, &mut columns);
        let scope = Scope {
            aliases: Some(&columns),
            ..Scope::new(row, slots)
        };
        if truth(&cx.eval(filter, &scope, None)?, "WHERE")? != Some(true) {
            return Ok(None);
        }
    }
    Ok(Some(values))
}

/// Sets `columns` to the projected values by column name.
fn name_columns(items: &[(Expr, String)], values: &[V], columns: &mut HashMap<String, V>) {
    columns.clear();
    let names = items.iter().map(|(_, c)| c.clone());
    columns.extend(names.zip(values.iter().cloned()));
}

/// A row of a segment of `width` slots whose first slots hold `values`.
pub(crate) fn into_row(values: Vec<V>, width: usize) -> Row {
    let mut row: Row = values.into_iter().map(Some).collect();
    row.resize(width, None);
    row
}

/// Runs the operators of `plan` from `start` on `rows` up to the first operator that changes
/// the graph (or the end of the plan): returns its index and the rows that reached it. The
/// values of `RETURN` are appended to `results`, except for those that are only counted.
pub(crate) fn run_reads<G: GraphView>(
    cx: &Cx<'_, G>,
    plan: &Plan<'_>,
    mut start: usize,
    mut rows: Vec<Row>,
    results: &mut Vec<Vec<V>>,
    wanted: Wanted<'_>,
) -> Result<(usize, Vec<Row>)> {
    let ticker = Ticker::new();
    let program = cx.program.expect("planned statement");
    let (options, trace) = (program.options, program.trace.as_deref());
    let result_clause = match wanted.given(results) {
        0 => "RETURN",
        _ => "UNION",
    };
    loop {
        let end = plan.ops[start..]
            .iter()
            .position(Op::blocking)
            .map_or(plan.ops.len(), |p| start + p);
        // A page that is already full before the first row (LIMIT 0) needs no row at all.
        let empty_page = plan.ops[start..end]
            .iter()
            .any(|op| matches!(op, Op::Project(p) if p.page.1 == Some(0)));
        let pages = plan.ops[start..end]
            .iter()
            .map(|op| Page {
                skip: match op {
                    Op::Project(p) => p.page.0,
                    _ => 0,
                },
                ..Page::default()
            })
            .collect();
        let mut stream = Stream {
            cx,
            plan,
            start,
            end,
            options,
            result_clause,
            pages,
            out: Large::new(Vec::new()),
            results,
            wanted,
            ticker: Ticker::new(),
            trace,
        };
        if !empty_page {
            for row in rows {
                ticker.tick();
                if stream.run(row)? == Flow::Stop {
                    break;
                }
            }
        }
        let reached = stream.out;
        if end == plan.ops.len() {
            return Ok((end, reached.into_inner()));
        }
        // (In a function of its own: subqueries within subqueries keep the frame of this one.)
        match project_all(cx, plan, end, reached, results, (wanted, result_clause))? {
            Reached::Next(next) => (rows, start) = (next, end + 1),
            Reached::End(end, rows) => return Ok((end, rows)),
        }
    }
}

/// What follows the first operator that needs every row.
enum Reached {
    /// The rows of the next segment.
    Next(Vec<Row>),
    /// The end of the plan or an operator that changes the graph, with the rows that reach it.
    End(usize, Vec<Row>),
}

/// Applies the operator number `end` of `plan`, which needs all rows, to those that `reached` it.
#[inline(never)]
fn project_all<G: GraphView>(
    cx: &Cx<'_, G>,
    plan: &Plan<'_>,
    end: usize,
    reached: Large<Vec<Row>>,
    results: &mut Vec<Vec<V>>,
    (wanted, result_clause): (Wanted<'_>, &'static str),
) -> Result<Reached> {
    let program = cx.program.expect("planned statement");
    let (options, trace) = (program.options, program.trace.as_deref());
    match &plan.ops[end] {
        Op::Project(p) => {
            // The preceding operator already bounded the collection as it grew.
            // A leading projection can also receive the implicit unit row.
            let clause = if p.aggregating {
                if p.next.is_some() {
                    "WITH aggregation"
                } else {
                    "RETURN aggregation"
                }
            } else if p.distinct {
                "DISTINCT"
            } else {
                "ORDER BY"
            };
            options.check(reached.len() as u64, clause)?;
            let values = finish_projection(cx, plan, p, reached, options)?;
            if let Some(trace) = trace {
                trace.note_rows(plan, end, values.len() as u64);
            }
            match p.next {
                None => {
                    let given = wanted.given(results) + values.len() as u64;
                    options.check(given, result_clause)?;
                    match wanted {
                        Wanted::Count(counted) => values.into_iter().for_each(|v| counted.add(v)),
                        Wanted::All => results.extend(values),
                    }
                    Ok(Reached::End(plan.ops.len(), Vec::new()))
                }
                Some(next) => {
                    options.check(values.len() as u64, "WITH")?;
                    let width = plan.layouts[next].width();
                    let rows = values.into_iter().map(|v| into_row(v, width));
                    Ok(Reached::Next(rows.collect()))
                }
            }
        }
        Op::Write(_) => Ok(Reached::End(end, reached.into_inner())),
        Op::Match(_) | Op::Unwind(_) => unreachable!("only blocking operators end a stream"),
    }
}

/// Projected rows, each with the source rows it came from (the members of its group, or one).
type Projected = Vec<(Vec<V>, Vec<usize>)>;

/// Projects `rows` with a projection that needs every row: groups and aggregates, removes
/// duplicates, sorts, takes the page `(skip, limit)` and filters with `WHERE`.
fn finish_projection<G: GraphView>(
    cx: &Cx<'_, G>,
    plan: &Plan<'_>,
    p: &ProjectOp,
    rows: Large<Vec<Row>>,
    options: QueryOptions,
) -> Result<Vec<Vec<V>>> {
    let ticker = Ticker::new();
    let layout = &plan.layouts[p.layout];
    let projection = Projection {
        cx,
        p,
        slots: &layout.slots,
        rows: &rows,
        unbound: vec![None; layout.width()],
    };
    let mut projected = Large::new(if p.aggregating {
        projection.groups()?
    } else {
        projection.each()?
    });
    // A global aggregate can give DISTINCT or ORDER BY one row even on empty input.
    if p.aggregating && rows.is_empty() && (p.distinct || !p.order.is_empty()) {
        let clause = if p.distinct { "DISTINCT" } else { "ORDER BY" };
        options.check(projected.len() as u64, clause)?;
    }
    if p.distinct {
        let mut seen = BTreeSet::new();
        projected.retain(|(values, _)| {
            ticker.tick();
            seen.insert(Key(values.clone()))
        });
    }
    if !p.order.is_empty() {
        projected = Large::new(projection.sorted(projected)?);
    }
    let (skip, limit) = p.page;
    let page = projected
        .into_inner()
        .into_iter()
        .skip(skip)
        .take(limit.unwrap_or(usize::MAX));
    match &p.filter {
        None => Ok(page.map(|(values, _)| values).collect()),
        Some(filter) => projection.filtered(filter, page),
    }
}

/// A projection at work on all of its rows.
struct Projection<'s, 'a, G> {
    cx: &'s Cx<'a, G>,
    p: &'s ProjectOp,
    slots: &'s Slots,
    rows: &'s [Row],
    /// A row without any value.
    unbound: Row,
}

impl<G: GraphView> Projection<'_, '_, G> {
    /// The items of every row.
    #[inline(never)]
    fn each(&self) -> Result<Projected> {
        let ticker = Ticker::new();
        let mut out = Large::new(Vec::with_capacity(self.rows.len()));
        for (r, row) in self.rows.iter().enumerate() {
            ticker.tick();
            let mut values = Vec::with_capacity(self.p.items.len());
            for (e, _) in &self.p.items {
                let scope = Scope::new(row, self.slots);
                values.push(self.cx.eval(e, &scope, None)?);
            }
            out.push((values, vec![r]));
        }
        Ok(out.into_inner())
    }

    /// The items of every group: the rows with the same values of the items without aggregates,
    /// in order of first appearance. Without such items there is one group, even of no rows.
    #[inline(never)]
    fn groups(&self) -> Result<Projected> {
        let ticker = Ticker::new();
        let mut found: BTreeMap<Key, usize> = BTreeMap::new();
        let mut members: Vec<Vec<usize>> = Vec::new();
        for (r, row) in self.rows.iter().enumerate() {
            ticker.tick();
            let mut key = Vec::new();
            for (e, _) in self.p.items.iter().filter(|(e, _)| !has_aggregate(e)) {
                let scope = Scope::new(row, self.slots);
                key.push(self.cx.eval(e, &scope, None)?);
            }
            let group = *found.entry(Key(key)).or_insert(members.len());
            if group == members.len() {
                members.push(Vec::new());
            }
            members[group].push(r);
        }
        if members.is_empty() && self.p.items.iter().all(|(e, _)| has_aggregate(e)) {
            members.push(Vec::new());
        }
        let mut out = Vec::with_capacity(members.len());
        for sources in members {
            ticker.tick();
            let rows: Vec<&Row> = sources.iter().map(|&r| &self.rows[r]).collect();
            let first = rows.first().copied().unwrap_or(&self.unbound);
            let group = Members::of(&rows);
            let mut values = Vec::with_capacity(self.p.items.len());
            for (e, _) in &self.p.items {
                let scope = Scope::new(first, self.slots);
                values.push(self.cx.eval(e, &scope, Some(&group))?);
            }
            out.push((values, sources));
        }
        Ok(out)
    }

    /// The row that sort keys and `WHERE` read besides the columns: after aggregation or
    /// `DISTINCT` they read only the projected columns (and the aggregates of each group).
    fn source(&self, sources: &[usize]) -> &Row {
        match sources.first() {
            Some(&first) if !self.p.aggregating && !self.p.distinct => &self.rows[first],
            _ => &self.unbound,
        }
    }

    #[inline(never)]
    fn sorted(&self, projected: Large<Projected>) -> Result<Projected> {
        let ticker = Ticker::new();
        let mut keyed = Large::new(Vec::with_capacity(projected.len()));
        let mut columns = HashMap::new();
        let mut projected = Large::new(projected.into_inner().into_iter());
        for (values, sources) in projected.by_ref() {
            ticker.tick();
            name_columns(&self.p.items, &values, &mut columns);
            let rows: Vec<&Row> = sources.iter().map(|&r| &self.rows[r]).collect();
            let group = Members::of(&rows);
            let scope = Scope {
                aliases: Some(&columns),
                ..Scope::new(self.source(&sources), self.slots)
            };
            let mut keys = Vec::with_capacity(self.p.order.len());
            for (e, _) in &self.p.order {
                let group = self.p.aggregating.then_some(&group);
                keys.push(self.cx.eval(e, &scope, group)?);
            }
            keyed.push((keys, (values, sources)));
        }
        cancel::stable_sort_by(&mut keyed, |(a, _), (b, _)| {
            for (k, (_, desc)) in self.p.order.iter().enumerate() {
                let o = self.cx.order(&a[k], &b[k]);
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        let keyed = keyed.into_inner().into_iter();
        Ok(keyed.map(|(_, row)| row).collect())
    }

    /// The rows for which `filter` is true.
    #[inline(never)]
    fn filtered(
        &self,
        filter: &Expr,
        rows: impl Iterator<Item = (Vec<V>, Vec<usize>)>,
    ) -> Result<Vec<Vec<V>>> {
        let ticker = Ticker::new();
        let mut out = Vec::new();
        let mut columns = HashMap::new();
        for (values, sources) in rows {
            ticker.tick();
            name_columns(&self.p.items, &values, &mut columns);
            let scope = Scope {
                aliases: Some(&columns),
                ..Scope::new(self.source(&sources), self.slots)
            };
            if truth(&self.cx.eval(filter, &scope, None)?, "WHERE")? == Some(true) {
                out.push(values);
            }
        }
        Ok(out)
    }
}

/// The answer that `kept` has of subquery `k`, or else the one that `find` gives.
fn kept_or(
    program: &Program<'_>,
    kept: &Kept,
    k: usize,
    find: impl FnOnce() -> Result<V>,
) -> Result<V> {
    if kept.answers[k].get().is_none() {
        let spared = kept.take(k);
        if spared > 0 {
            kept.spared.update(|work| work + spared);
            program.work.update(|work| work + spared);
            if program.is_spent() {
                return Err(err("this takes more work than allowed"));
            }
        }
    }
    if kept.notes.get() && !kept.asked.borrow().contains(&k) {
        kept.asked.borrow_mut().push(k);
    }
    if let Some(Some(answer)) = kept.answers[k].get() {
        return Ok(answer.clone());
    }
    let before = program.work.get();
    let (around, others) = (kept.within.take(), kept.asked.take());
    let answer = find();
    let work = program.work.get() - before;
    let own = work - kept.within.replace(around + work);
    let asked = kept.asked.replace(others);
    if !program.is_spent() {
        kept.answers[k].get_or_init(|| answer.as_ref().ok().cloned());
        if kept.notes.get()
            && let Ok(answer) = &answer
        {
            kept.found.borrow_mut()[k] = Some(Found {
                answer: answer.clone(),
                work: own,
                asked,
            });
        }
    }
    answer
}

/// What subquery `k`, one of the `kind`, answers on the row of `scope`: once, if the answer is the same for all
/// rows and the program keeps it.
#[inline(never)]
pub(crate) fn answer<G: GraphView>(
    cx: &Cx<'_, G>,
    kind: SubqueryKind,
    k: usize,
    scope: &Scope<'_>,
) -> Result<V> {
    let program = cx.program.filter(|program| {
        let sub = program.subs[k].as_ref();
        sub.is_some_and(|sub| sub.imports.is_empty())
    });
    let kept = program.and_then(|program| Some((program, program.kept.as_ref()?)));
    let find = || {
        Ok(match kind {
            SubqueryKind::Exists | SubqueryKind::Predicate => {
                V::Bool(count(cx, k, scope, "EXISTS")? > 0)
            }
            SubqueryKind::Count => V::Int(count(cx, k, scope, "COUNT")?),
            SubqueryKind::Comprehension => collect(cx, k, scope)?,
        })
    };
    let answer = match kept {
        Some((program, kept)) => kept_or(program, kept, k, find)?,
        None => find()?,
    };
    if let Some(program) = cx.program
        && let (Some(trace), Some(sub)) = (&program.trace, &program.subs[k])
    {
        let found = match &answer {
            V::Bool(found) => u64::from(*found),
            V::Int(n) => *n as u64,
            V::List(items) => items.len() as u64,
            _ => unreachable!("no kind of subquery gives this"),
        };
        trace.note_asked(&sub.parts[0], found);
    }
    Ok(answer)
}

/// How many results subquery `k`, called `what`, has on the row of `scope`, or as many as settle what
/// is asked.
#[inline(never)]
fn count<G: GraphView>(cx: &Cx<'_, G>, k: usize, scope: &Scope<'_>, what: &str) -> Result<i64> {
    let sub = cx.program.and_then(|p| p.subs[k].as_ref());
    let counted = Counted {
        rows: Cell::new(0),
        different: sub.filter(|sub| sub.distinct).map(|_| RefCell::default()),
        enough: sub.and_then(|sub| sub.enough),
    };
    let wanted = Wanted::Count(&counted);
    run_subquery(cx, k, scope, what, &mut Vec::new(), wanted)?;
    Ok(counted.found() as i64)
}

/// The list of what subquery `k`, a pattern comprehension, returns on the row of `scope`.
#[inline(never)]
fn collect<G: GraphView>(cx: &Cx<'_, G>, k: usize, scope: &Scope<'_>) -> Result<V> {
    let mut results = Vec::new();
    run_subquery(
        cx,
        k,
        scope,
        "a pattern comprehension",
        &mut results,
        Wanted::All,
    )?;
    let values = results.into_iter().flatten().map(V::inner);
    Ok(V::List(values.collect::<Result<Vec<V>>>()?.into()))
}

/// Runs subquery `k`, called `what`, on the row of `scope`.
fn run_subquery<G: GraphView>(
    cx: &Cx<'_, G>,
    k: usize,
    scope: &Scope<'_>,
    what: &str,
    results: &mut Vec<Vec<V>>,
    wanted: Wanted<'_>,
) -> Result<()> {
    let program = cx
        .program
        .ok_or_else(|| err(format!("{what} is not allowed here")))?;
    let sub = program.subs[k]
        .as_ref()
        .expect("subqueries are planned before anything runs");
    for part in &sub.parts {
        if wanted.is_met() {
            break;
        }
        let mut row = unit_row(part);
        for (value, (name, _)) in row.iter_mut().zip(&sub.imports) {
            *value = Some(scope.value(name)?.clone());
        }
        run_reads(cx, part, 0, vec![row], results, wanted)?;
    }
    Ok(())
}

/// The first row of a part: one row of the first segment with nothing bound.
pub(crate) fn unit_row(plan: &Plan<'_>) -> Row {
    vec![None; plan.layouts[0].width()]
}

/// Combines the results of the parts of a `UNION` (duplicates removed unless `UNION ALL`).
pub(crate) fn combine(program: &Program<'_>, rows: Vec<Vec<V>>) -> Vec<Vec<V>> {
    let ticker = Ticker::new();
    if program.parts.len() < 2 || program.union_all {
        return rows;
    }
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .filter(|r| {
            ticker.tick();
            seen.insert(Key(r.clone()))
        })
        .collect()
}

/// Runs a statement on the view that `make` gives, and again on one with more if that is exhausted.
/// Only the run that ends is counted and traced, so the counters do not depend on what the version has
/// already. Returns the view of that run as well.
pub(crate) fn on_a_view<'p, W: GraphView, T>(
    program: &mut Program<'p>,
    mut reading: Reading,
    mut make: impl FnMut(&Reading) -> W,
    mut run: impl FnMut(&mut W, &mut Program<'p>) -> Result<T>,
) -> (W, Result<T>) {
    loop {
        let mut view = make(&reading);
        let result = run(&mut view, program);
        match view.exhausted().filter(|_| result.is_err()) {
            None => return (view, result),
            // (Each of them once: no view lacks what it was made with.)
            Some(Lack::Adjacency) => reading.dense = true,
            Some(Lack::Types) => reading.kinds.push(Kind::Type),
        }
        drop(view);
        program.work.set(0);
        if let Some(trace) = &mut program.trace {
            **trace = Default::default();
        }
    }
}

/// Runs a read-only statement and reports the number of candidate nodes and edges examined.
pub(crate) fn run_counted_with(
    snapshot: &Snapshot,
    stmt: &Statement,
    params: &BTreeMap<String, Value>,
    options: &QueryOptions,
) -> Result<(QueryResult, u64)> {
    let mut program = plan(stmt, params, *options)?;
    let reading = program.reading_of(snapshot);
    let make = |r: &Reading| StateView::of_version(snapshot, &r.kinds, r.dense);
    let (view, rows) = on_a_view(&mut program, reading, make, |view, program| {
        let rows = read(program, view, params);
        snapshot.note_lists_read(view.lists_read());
        rows
    });
    view.tell_untyped();
    let result = QueryResult {
        columns: std::mem::take(&mut program.columns),
        rows: rows?,
    };
    Ok((result, program.work.get()))
}

/// The rows of a planned read-only statement on `view`. It keeps the answers of the subqueries that take
/// nothing from outside, and none from a run before, which was on another view.
pub(crate) fn read(
    program: &mut Program<'_>,
    view: &StateView,
    params: &BTreeMap<String, Value>,
) -> Result<Vec<Vec<Value>>> {
    program.kept = program.unasked();
    let program = &*program;
    let ticker = Ticker::new();
    let cx = Cx {
        view,
        params,
        program: Some(program),
    };
    let mut results = Large::new(Vec::new());
    for part in &program.parts {
        run_reads(
            &cx,
            part,
            0,
            vec![unit_row(part)],
            &mut results,
            Wanted::All,
        )?;
    }
    let rows = Large::new(combine(program, results.into_inner()));
    let row = |values: &Vec<V>| {
        ticker.tick();
        values.iter().map(|v| cx.to_value(v)).collect()
    };
    Ok(cancel::collect(rows.iter().map(row)))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::super::links;
    use super::super::matcher::probes::{KEPT, MATERIALIZED, TRIED};
    use super::super::seek::probes::{DENSE, LIMIT};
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

    /// What a subquery answers for every row is worked out once, on one view of the graph.
    #[test]
    fn subqueries_that_take_nothing_from_the_row_are_asked_once() {
        let none = BTreeMap::new();
        for n in [20, 200] {
            // (The nodes come in another order than that of their IDs.)
            let ids: Vec<String> = (0..n).rev().map(|i| format!("v{i:03}")).collect();
            let mut g = Graph::directed();
            for id in &ids {
                g.add_nodes([id]).unwrap();
            }
            for pair in ids.windows(2) {
                g.add_edge(&pair[0], &pair[1], 1).unwrap();
            }
            let snap = g.commit("chain");
            for asked in [
                "COUNT { (q) WHERE id(q) > 'v' }",
                "EXISTS { (q) WHERE id(q) < 'v' }",
                "size([(q)-->() | q])",
            ] {
                let tried = |run: &dyn Fn()| {
                    TRIED.with(|t| t.set(0));
                    run();
                    TRIED.with(Cell::get)
                };
                let text = format!("MATCH (p) RETURN p, {asked} AS x");
                let read = tried(&|| {
                    crate::query::query(&snap, &text, &none).unwrap();
                });
                assert!((n + 1..=4 * n).contains(&read), "{text}, {n}: {read}");
                let text = format!("MATCH (p) WITH p, {asked} AS x SET p.x = x");
                let written = tried(&|| {
                    crate::query::execute(&mut snap.branch(), &text, &none).unwrap();
                });
                assert!((n + 1..=4 * n).contains(&written), "{text}, {n}: {written}");
            }

            // This one is answered before the statement starts over on the dense adjacency.
            let text = "MATCH (p)-->() RETURN [(q {x: 1})-->(r) | r] AS found";
            let mut g = snap.branch();
            let one = [(ids[1].as_str(), "x", crate::attrs::Value::Int(1))];
            g.set_node_attrs(one).unwrap();
            let snap = g.commit("one");
            DENSE.set(Some(false));
            LIMIT.set(Some(3));
            let rows = crate::query::query(&snap, text, &none).unwrap().rows;
            LIMIT.set(None);
            DENSE.set(None);
            let next = crate::attrs::Value::from(vec![ids[2].as_str().into()]);
            assert_eq!(rows, vec![vec![next]; n - 1]);
        }
    }

    #[test]
    fn trails_are_linked_once_and_copied_only_where_a_list_is_read() {
        for n in [300, 600] {
            let ids: Vec<String> = (0..=n).map(|i| format!("v{i:04}")).collect();
            let mut g = Graph::directed();
            g.add_nodes(&ids).unwrap();
            for pair in ids.windows(2) {
                g.add_edge(&pair[0], &pair[1], 1).unwrap();
            }
            let snap = g.commit("chain");
            // Relationships that were linked, and those that were written into lists. There are n
            // trails, one of each length.
            for (pattern, out, expected) in [
                ("(s)-[*]->(t)", "t", (0, 0)),
                ("(s)-[r*]->(t)", "t", (n, 0)),
                (
                    "(s)-[r*]->(t)",
                    "size(r), head(r), last(r), r[0], r[-2]",
                    (n, 0),
                ),
                ("(s)-[r*]->(t)", "size(tail(r)), size(r[1..3])", (n, 0)),
                ("(s)-[r*]->(t)", "size(r + [1])", (n, n * (n + 1) / 2)),
                ("p = (s)-[*]->(t)", "length(p)", (n, 0)),
                ("p = (s)-[*]->(t)", "size(relationships(p))", (n, 0)),
                ("p = (s)-[r*]->(t)", "length(p), size(r)", (n, 0)),
                ("(s)-[r*]->(t)", "collect(r)[0][0]", (n, 0)),
                // A single relationship is linked once it has an end that fits.
                ("p = (s)-->()-[*0..]->(t)", "length(p)", (n, 0)),
            ] {
                let text = format!("MATCH {pattern} WHERE id(s) = 'v0000' RETURN {out}");
                let (made, alive) = (links::probes::made(), links::probes::links());
                MATERIALIZED.with(|m| m.set(0));
                crate::query::query(&snap, &text, &BTreeMap::new()).unwrap();
                let made = links::probes::made() - made;
                assert_eq!(
                    (made, MATERIALIZED.with(Cell::get)),
                    expected,
                    "{text}, {n}"
                );
                assert_eq!(links::probes::links(), alive, "{text}");
            }
            // An end that does not fit costs no path.
            let text = "MATCH p = (s)-->(t:Nothing) RETURN p";
            let made = links::probes::made();
            crate::query::query(&snap, text, &BTreeMap::new()).unwrap();
            assert_eq!(links::probes::made(), made);
        }
    }

    /// The shortest paths that come one after the other share what they have in common.
    #[test]
    fn shortest_paths_share_their_beginnings() {
        for n in [100, 200] {
            let ids: Vec<String> = (0..=n).map(|i| format!("v{i:04}")).collect();
            let mut g = Graph::directed();
            g.add_nodes(&ids).unwrap();
            for pair in ids.windows(2) {
                g.add_edge(&pair[0], &pair[1], 1).unwrap();
            }
            let snap = g.commit("chain");
            let text = "MATCH p = shortestPath((s)-[r*]->(t)) WHERE id(s) = 'v0000' \
                        RETURN length(p), size(r)";
            // (The first run ends in the middle, for want of the adjacency, and starts again.)
            crate::query::query(&snap, text, &BTreeMap::new()).unwrap();
            let made = links::probes::made();
            let out = crate::query::query(&snap, text, &BTreeMap::new()).unwrap();
            assert_eq!((out.rows.len(), links::probes::made() - made), (n, n));
        }
    }

    #[test]
    fn a_shortest_path_is_put_together_only_for_an_end_that_fits() {
        let mut g = Graph::directed();
        let ids: Vec<String> = (0..=300).map(|i| format!("v{i:04}")).collect();
        for (i, id) in ids.iter().enumerate() {
            g.add_node_with_attrs(id, [("k", crate::Value::Int(i as i64))])
                .unwrap();
        }
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let snap = g.commit("chain");
        let run = |pattern: &str, rest: &str| {
            MATERIALIZED.with(|m| m.set(0));
            let text = format!("MATCH {pattern} WHERE id(a) = 'v0000' {rest}");
            let out = crate::query::query(&snap, &text, &BTreeMap::new()).unwrap();
            (out.rows.len(), MATERIALIZED.with(Cell::get))
        };
        for (pattern, rest, expected) in [
            ("p = shortestPath((a)-[*]->(b:Nothing))", "RETURN p", (0, 0)),
            (
                "p = shortestPath((a)-[*]->(b {k: 301}))",
                "RETURN p",
                (0, 0),
            ),
            ("shortestPath((a)-[*]->(b))", "RETURN b", (300, 0)),
            (
                "p = shortestPath((a)-[*]->(b))",
                "AND b.k = 7 RETURN p",
                (1, 7),
            ),
            (
                "p = allShortestPaths((a)-[*]->(b {k: 7}))",
                "RETURN p",
                (1, 7),
            ),
            // The other pattern could use the same edges.
            (
                "shortestPath((a)-[*]->(b {k: 7})), (a)-->(c)",
                "RETURN b",
                (0, 7),
            ),
        ] {
            assert_eq!(run(pattern, rest), expected, "{pattern} {rest}");
        }
    }
}
