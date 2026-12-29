//! The standing matcher: finds the matches of a stage (see [`super::shape`]) with their keys,
//! either all that go on from a row (a build, and the rows that the stage before gained or lost)
//! or those that involve a changed element (an update), and checks every candidate exactly as the
//! query's own matcher does, in the same order.
//!
//! **Delta queries.** A match whose elements did not change between two versions exists in
//! both or in neither, with the same values. The others are found from the changes, as in
//! Delta Generic Join (Kankanamge et al., SIGMOD 2017): for every step `s` and every changed
//! element that step can bind (a seed: a changed node at a pattern start, a changed edge in
//! either orientation its direction allows, a changed node reached through an unchanged edge),
//! the matcher finds the *prefixes* that bind the steps before `s` to unchanged elements only
//! (a search that starts from the nodes the seed fixes) and then runs the query's own
//! depth-first search from the beginning, forced through that prefix and the seed and free
//! after it. Each match with a changed element is found exactly once, from its first step that
//! binds a changed element, and every check (labels, properties, `WHERE` conjuncts) is
//! evaluated on exactly the partial matches the query itself evaluates it on, so an update
//! raises an error exactly when a fresh evaluation of the target does. Run on the previous
//! version this finds the matches lost, on the target the matches gained.
//!
//! The other constructs fit in as follows.
//!
//! * A **variable-length relationship** binds its edges, and its nodes in between only if a
//!   variable holds the trail: only then can the query read them. A changed edge is a seed at every
//!   place of a trail, after the unchanged trails that lead to it and before all its extensions; a
//!   changed node is one at the end of the unchanged trails to it, or if the trail is held, within.
//! * What the search back from the seed does not fix (an `UNWIND`, clauses that the seed is not
//!   connected to) is free in the forced run, but takes only what did not change.
//! * An **`OPTIONAL MATCH`** without a match goes on with a row of nulls. Its steps are seeds like
//!   any other. Besides, a prefix goes from a match to the row of nulls or back if the clause
//!   matched something that changed after it, and nothing that did not: the prefixes with changed
//!   matches are noted, and tested once both versions are searched.
//! * A **later stage** goes on from the rows of the one before. Those that this gained or lost are
//!   run through the stage as a whole. The other ones hold only unchanged elements, and a search
//!   back that ends at one of their columns finds the rows by an index of the nodes there.
//!
//! **Counting rows** (only with a row limit, see [`Rows`]). The rows that a clause gives are the
//! matches of the query that ends behind it. So a search that finds the matches with a changed
//! element, each once, also passes each such row of every clause once, if it counts only from the
//! instruction that binds the first changed element: what comes before is in both versions. A
//! trail counts before the node at its end is tested, as in the query's own matcher, and so it is
//! a changed one at its own step only if one of its edges changed.

use std::collections::HashSet;
use std::sync::Arc;

use super::super::eval::{Cx, Scope};
use super::super::exec::{self, ProjectOp, Row, UnwindOp};
use super::super::matcher::{Condition, type_fits};
use super::super::seek::Found;
use super::super::syntax::{Dir, Expr, NodePat, RelPat};
use super::super::value::{Slots, V, equal, err, has_label};
use super::super::view::GraphView;
use super::keys::{END, MatchKey, OutKey, Values};
use super::shape::{Instr, NodeStep, Place, RelStep, Stage};
use super::state::Untouched;
use super::view::HandleView;
use crate::attrs::Attrs;
use crate::cancel;
use crate::error::Error;
use crate::graph::Snapshot;
use crate::order::IdOrder;

/// Why a search stopped early.
pub(crate) enum Stop {
    /// An error, as the query would report it.
    Fail(Error),
    /// The update spent its work budget.
    Budget,
    /// The clause in question has a match (see [`Search::matches_unchanged`]).
    Matched,
    /// A step gives more rows than the row limit allows.
    Rows,
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fail(e)
    }
}

pub(crate) type Res<T> = std::result::Result<T, Stop>;

/// The elements whose state, as far as the query reads it, differs between the two versions of
/// an update, in ID order (see [`crate::order`]).
#[derive(Default)]
pub(crate) struct Changed {
    pub(crate) nodes: Vec<u32>,
    /// Undirected edges begin with the smaller ID.
    pub(crate) edges: Vec<(u32, u32)>,
    node_set: HashSet<u32>,
    /// Storage keys of the edges (the smaller handle first if undirected).
    edge_set: HashSet<(u32, u32)>,
}

impl Changed {
    /// Of an update to `target`, given the storage keys of the edges.
    pub(crate) fn new(
        node_set: HashSet<u32>,
        edge_set: HashSet<(u32, u32)>,
        target: &Snapshot,
    ) -> Self {
        let mut nodes: Vec<u32> = node_set.iter().copied().collect();
        let mut edges: Vec<(u32, u32)> = edge_set.iter().copied().collect();
        let order = IdOrder::new(target, nodes.len() + edges.len());
        order.sort(&mut nodes);
        order.sort_edges(&mut edges, target.is_directed());
        Changed {
            nodes,
            edges,
            node_set,
            edge_set,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.edges.is_empty()
    }

    pub(crate) fn node(&self, h: u32) -> bool {
        self.node_set.contains(&h)
    }

    pub(crate) fn edge(&self, key: (u32, u32)) -> bool {
        self.edge_set.contains(&key)
    }
}

/// Work units (candidate nodes and edges examined) and the most an update may spend.
pub(crate) struct Work {
    pub(crate) done: u64,
    pub(crate) budget: u64,
    /// Seeds the delta queries started from.
    pub(crate) seeds: u64,
}

/// The rows that the steps of a stage give, counted as a query with a row limit counts them.
#[derive(Clone)]
pub(crate) struct Rows {
    /// The most rows of a step, beyond which the search stops.
    limit: u64,
    /// By instruction: the rows of a clause at its first one, the trails of a variable-length
    /// relationship at its step.
    pub(crate) counts: Vec<u64>,
}

impl Rows {
    pub(crate) fn new(stage: &Stage<'_, '_>, limit: u64) -> Rows {
        Rows {
            limit,
            counts: vec![0; stage.code.len()],
        }
    }
}

/// A relationship of a trail: the node after it and the edge `(tail, head)`.
type Hop = (u32, (u32, u32));

/// What an instruction chooses.
#[derive(Clone, Debug)]
enum Choice {
    Node(u32),
    /// The next node and the edge to it.
    Edge(Hop),
    /// The trail of a variable-length relationship, or its first hops if it may go on (`true`).
    Trail(Arc<[Hop]>, bool),
    /// An element of an `UNWIND`.
    Element(u32),
    /// Whether an `OPTIONAL MATCH` matches.
    Matched(bool),
}

/// One operation of the search for the unchanged prefixes of a seed.
#[derive(Clone, Copy, Debug)]
enum BackOp {
    /// Bind the relationship of step `t` from the bound end (its start if `from_src`), and the
    /// other end.
    Extend { t: usize, from_src: bool },
    /// Bind the relationship of step `t` between its two bound ends.
    Check(usize),
}

/// How the unchanged prefixes of the seeds at a step are searched: from the nodes the seed fixes
/// along the relationships of the steps before.
struct Back {
    ops: Vec<BackOp>,
    /// The `OPTIONAL MATCH`es that are sure to have matched, as they bind one of these nodes.
    matched: Vec<usize>,
}

impl Back {
    fn new(stage: &Stage<'_, '_>, s: usize) -> Back {
        let optional = |k: usize| matches!(&stage.code[k], Instr::Clause { op, .. } if op.optional);
        let seed = stage.step(s);
        let mut known: Vec<Place> = Vec::new();
        let mut matched: Vec<usize> = Vec::new();
        let sure = |k: usize, matched: &[usize]| !optional(k) || matched.contains(&k);
        let learn = |place: Place, known: &mut Vec<Place>, matched: &mut Vec<usize>| {
            if let Place::Step(t) = place {
                let clause = stage.step(t).clause;
                if !sure(clause, matched) {
                    matched.push(clause);
                }
            }
            known.push(place);
        };
        if optional(seed.clause) {
            matched.push(seed.clause);
        }
        if let Some(rel) = &seed.rel {
            learn(rel.src, &mut known, &mut matched);
            // (A trail may go on from the seed, to any end.)
            if seed.returns() && rel.pat.hops.is_none() {
                learn(seed.place, &mut known, &mut matched);
            }
        }
        // The relationships before the seed with where their ends come from.
        let mut edges: Vec<(usize, Place, Place, bool)> = Vec::new();
        for (t, instr) in stage.code[..s].iter().enumerate() {
            if let Instr::Node(step) = instr
                && let Some(rel) = &step.rel
            {
                edges.push((t, rel.src, step.place, rel.pat.hops.is_some()));
            }
        }
        let mut ops = Vec::new();
        loop {
            // (A computed value says nothing about the row that it comes from.)
            let knows = |p: Place| p != Place::Value && known.contains(&p);
            let usable = |t: usize| sure(stage.step(t).clause, &matched);
            if let Some(i) = edges
                .iter()
                .position(|&(t, a, b, _)| usable(t) && knows(a) && knows(b))
            {
                let (t, _, _, trail) = edges.remove(i);
                // (The forced run finds the trails between two nodes.)
                if !trail {
                    ops.push(BackOp::Check(t));
                }
                continue;
            }
            let Some(i) = edges.iter().position(|&(t, a, b, _)| {
                usable(t) && a != Place::Value && b != Place::Value && (knows(a) || knows(b))
            }) else {
                break;
            };
            let (t, a, b, _) = edges.remove(i);
            let from_src = knows(a);
            learn(if from_src { b } else { a }, &mut known, &mut matched);
            ops.push(BackOp::Extend { t, from_src });
        }
        Back { ops, matched }
    }
}

/// What the search back from a seed has bound.
struct Fixed {
    /// Relationships, by the instruction of their step.
    choices: Vec<Option<Choice>>,
    /// Nodes, by the instruction that binds them first, and by the column.
    nodes: Vec<Option<u32>>,
    columns: Vec<Option<u32>>,
}

impl Fixed {
    fn node(&self, place: Place) -> Option<u32> {
        match place {
            Place::Step(t) => self.nodes[t],
            Place::Column(c) => self.columns[c],
            Place::Value => None,
        }
    }

    fn set(&mut self, place: Place, node: Option<u32>) {
        match place {
            Place::Step(t) => self.nodes[t] = node,
            Place::Column(c) => self.columns[c] = node,
            Place::Value => {}
        }
    }
}

/// The match so far at the start of an `OPTIONAL MATCH`: its key, and what leads to it again.
pub(crate) struct Prefix {
    key: MatchKey,
    input: Option<(Arc<OutKey>, Values)>,
    path: Vec<Option<Choice>>,
}

/// Binds `slot` to `value` in `row`, or checks it against an earlier binding (as the query
/// matcher does).
fn bind(row: &mut Row, slot: Option<usize>, value: V) -> Option<Option<V>> {
    let Some(s) = slot else {
        return Some(None);
    };
    match &row[s] {
        Some(existing) => (equal(existing, &value) == Some(true)).then_some(Some(existing.clone())),
        None => {
            row[s] = Some(value);
            Some(None)
        }
    }
}

/// Undoes a [`bind`] that gave `previous`.
fn unbind(row: &mut Row, slot: Option<usize>, previous: Option<V>) {
    if let (Some(s), None) = (slot, previous) {
        row[s] = None;
    }
}

/// The ways in which a relationship in the direction `dir` can go along `edge`: from which node
/// to which.
fn ways(view: &HandleView<'_>, edge: (u32, u32), dir: Dir) -> Vec<(u32, u32)> {
    let back = (edge.1, edge.0);
    match dir {
        Dir::Out if view.directed => vec![edge],
        Dir::In if view.directed => vec![back],
        _ if edge.0 == edge.1 => vec![edge],
        _ => vec![edge, back],
    }
}

/// Finds matches on one version (see the module documentation).
pub(crate) struct Search<'s, 'a, 'p, 'q> {
    cx: &'s Cx<'a, HandleView<'a>>,
    stage: &'s Stage<'p, 'q>,
    changed: &'s Changed,
    /// The prefixes of the `OPTIONAL MATCH`es after which these have a changed match.
    touched: &'s HashSet<MatchKey>,
    work: &'s mut Work,
    /// The row that the match goes on from.
    input: Option<(Arc<OutKey>, Values)>,
    /// The key so far.
    choices: Vec<u32>,
    /// The edges bound so far, by the instruction of their clause.
    used: HashSet<(usize, (u32, u32))>,
    /// What the instructions so far chose, while an `OPTIONAL MATCH` is watched.
    path: Vec<Option<Choice>>,
    /// What instructions must choose.
    forced: Vec<Option<Choice>>,
    /// The nodes that relationships must lead to, by instruction.
    ends: Vec<Option<u32>>,
    /// Instructions before this one may choose only what did not change.
    clean: usize,
    /// By the instruction of each `OPTIONAL MATCH`: where its choices start, and whether it has
    /// matched.
    starts: Vec<usize>,
    matched: Vec<bool>,
    /// The `OPTIONAL MATCH` whose prefixes are noted when it matches.
    watched: Option<usize>,
    /// The one of which only the first match is wanted.
    probed: Option<usize>,
    noted: Vec<Prefix>,
    noted_keys: HashSet<MatchKey>,
    /// The rows of every step, if they are counted.
    rows: Option<&'s mut Rows>,
    /// Only the rows of instructions from this one on count: those before are in both versions.
    count_from: usize,
}

/// Receives every match found, with its key and row.
pub(crate) type Emit<'e> = dyn FnMut(MatchKey, &Row) -> Res<()> + 'e;

/// Receives a trail: where it ends and its hops.
type OnTrail<'e, S> = dyn FnMut(&mut S, u32, &[Hop]) -> Res<()> + 'e;

impl<'s, 'a, 'p, 'q> Search<'s, 'a, 'p, 'q> {
    pub(crate) fn new(
        cx: &'s Cx<'a, HandleView<'a>>,
        stage: &'s Stage<'p, 'q>,
        changed: &'s Changed,
        touched: &'s HashSet<MatchKey>,
        work: &'s mut Work,
        rows: Option<&'s mut Rows>,
    ) -> Self {
        let n = stage.code.len();
        Search {
            cx,
            stage,
            changed,
            touched,
            work,
            input: None,
            choices: Vec::new(),
            used: HashSet::new(),
            path: vec![None; n],
            forced: vec![None; n],
            ends: vec![None; n],
            clean: 0,
            starts: vec![0; n],
            matched: vec![false; n],
            watched: None,
            probed: None,
            noted: Vec::new(),
            noted_keys: HashSet::new(),
            rows,
            count_from: 0,
        }
    }

    /// Counts a row that instruction `t` gives, as one of the step at `at`.
    #[inline]
    fn count(&mut self, t: usize, at: usize) -> Res<()> {
        if let Some(rows) = &mut self.rows
            && t >= self.count_from
        {
            rows.counts[at] += 1;
            if rows.counts[at] > rows.limit {
                return Err(Stop::Rows);
            }
        }
        Ok(())
    }

    /// Counts the trail `hops` of step `t`. If the search starts from a change at this very step,
    /// the trail is in both versions unless one of its edges changed.
    fn count_trail(&mut self, t: usize, hops: &[Hop]) -> Res<()> {
        let (view, changed) = (self.cx.view, self.changed);
        let new = |(_, (a, b)): &Hop| changed.edge(view.key(*a, *b));
        if self.forced[t].is_none() || hops.iter().any(new) {
            self.count(t, t)?;
        }
        Ok(())
    }

    #[inline]
    fn tick(&mut self) -> Res<()> {
        cancel::poll();
        self.work.done += 1;
        if self.work.done > self.work.budget {
            return Err(Stop::Budget);
        }
        Ok(())
    }

    /// Every match that goes on from `input`, a row of the stage before (`None` in the first
    /// stage), through what is forced.
    pub(crate) fn all(
        &mut self,
        input: Option<(Arc<OutKey>, Values)>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let columns = match &input {
            Some((_, values)) => values[..self.stage.columns].to_vec(),
            None => Vec::new(),
        };
        self.input = input;
        self.choices.clear();
        self.used.clear();
        let mut row = exec::into_row(columns, self.stage.width);
        self.advance(0, 0, &mut row, emit)
    }

    /// Every match whose first changed element is bound by the clause at `k`, from the rows
    /// `inputs`. The prefixes after which an `OPTIONAL MATCH` there matched are noted.
    fn clause_delta(
        &mut self,
        k: usize,
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let Instr::Clause { op, next, .. } = &self.stage.code[k] else {
            unreachable!("a clause starts with its instruction")
        };
        self.watched = op.optional.then_some(k);
        for s in k + 1..*next {
            if let Instr::Node(step) = &self.stage.code[s] {
                self.step_delta(s, step, inputs, emit)?;
            }
        }
        self.watched = None;
        Ok(())
    }

    /// Every match whose first changed element is bound by step `s`.
    fn step_delta(
        &mut self,
        s: usize,
        step: &'s NodeStep<'p, 'q>,
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let (view, changed) = (self.cx.view, self.changed);
        let back = Back::new(self.stage, s);
        let Some(rel) = &step.rel else {
            if step.new {
                for &h in &changed.nodes {
                    if view.has_node(h) {
                        self.seed(s, &back, Choice::Node(h), None, inputs, emit)?;
                    }
                }
            }
            return Ok(());
        };
        // Changed edges, in every orientation the step's direction allows.
        for &(a, b) in &changed.edges {
            if view.edge_weight(a, b).is_none() {
                continue;
            }
            let edge = view.edge(a, b);
            for (cur, next) in ways(view, edge, rel.pat.dir) {
                if rel.pat.hops.is_none() {
                    self.seed(
                        s,
                        &back,
                        Choice::Edge((next, edge)),
                        Some(cur),
                        inputs,
                        emit,
                    )?;
                } else {
                    self.trail_seed(s, &back, (cur, next, edge), inputs, emit)?;
                }
            }
        }
        // Changed nodes that the step binds for the first time, reached through unchanged
        // edges (changed ones are seeds above). If it returns to a node, others give no match, but
        // the query checks them before it compares them, which can raise an error.
        let checked = step.new || step.can_fail;
        let from = HandleView::reverse(rel.pat.dir);
        if let Some((min, max)) = rel.pat.hops {
            let held = rel.slot.is_some();
            let min = if held { 1 } else { min.max(1) };
            if !checked && !held {
                return Ok(());
            }
            for &w in &changed.nodes {
                if !view.has_node(w) {
                    continue;
                }
                self.trails(s, w, from, (min, max), &mut |me, start, hops| {
                    let trail = Choice::Trail(turned(w, hops).into(), held);
                    me.seed(s, &back, trail, Some(start), inputs, emit)
                })?;
            }
            return Ok(());
        }
        if checked {
            for &w in &changed.nodes {
                if !view.has_node(w) {
                    continue;
                }
                for (cur, edge) in view.neighbors(w, from) {
                    if changed.edge(view.key(edge.0, edge.1)) {
                        continue;
                    }
                    self.seed(s, &back, Choice::Edge((w, edge)), Some(cur), inputs, emit)?;
                }
            }
        }
        Ok(())
    }

    /// The matches in which the changed `edge` is the first one of the trail of step `s`: after
    /// every unchanged trail to `cur`.
    fn trail_seed(
        &mut self,
        s: usize,
        back: &Back,
        (cur, next, edge): (u32, u32, (u32, u32)),
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let rel = self.stage.step(s).rel.as_ref().expect("a relationship");
        let (_, max) = rel.pat.hops.expect("a variable length");
        // (If the trail is held, the match binds `cur`.)
        let held = rel.slot.is_some();
        if max == Some(0) || held && self.changed.node(cur) || !self.edge_type_fits(rel.pat, edge) {
            return Ok(());
        }
        let before = (0, max.map(|max| max - 1));
        let from = HandleView::reverse(rel.pat.dir);
        self.trails(s, cur, from, before, &mut |me, start, hops| {
            let mut hops = turned(cur, hops);
            hops.push((next, edge));
            me.seed(
                s,
                back,
                Choice::Trail(hops.into(), true),
                Some(start),
                inputs,
                emit,
            )
        })
    }

    /// The trails of unchanged edges that the relationship of step `t` can take from `from` in the
    /// direction `dir`, with a number of hops between those given.
    fn trails(
        &mut self,
        t: usize,
        from: u32,
        dir: Dir,
        (min, max): (u64, Option<u64>),
        visit: &mut OnTrail<'_, Self>,
    ) -> Res<()> {
        let (view, changed) = (self.cx.view, self.changed);
        let rel = self.stage.step(t).rel.as_ref().expect("a relationship");
        let held = rel.slot.is_some();
        let mut hops: Vec<Hop> = Vec::new();
        let mut open: Vec<std::vec::IntoIter<Hop>> = Vec::new();
        let mut end = Some(from);
        loop {
            if let Some(v) = end.take() {
                if hops.len() as u64 >= min {
                    visit(self, v, &hops)?;
                }
                if max.is_none_or(|max| (hops.len() as u64) < max) {
                    open.push(view.neighbors(v, dir).into_iter());
                } else {
                    hops.pop();
                }
            }
            let Some(next) = open.last_mut() else {
                return Ok(());
            };
            let Some((v, edge)) = next.next() else {
                open.pop();
                hops.pop();
                continue;
            };
            self.tick()?;
            if changed.edge(view.key(edge.0, edge.1))
                || held && changed.node(v)
                || hops.iter().any(|(_, e)| *e == edge)
                || !self.edge_type_fits(rel.pat, edge)
            {
                continue;
            }
            hops.push((v, edge));
            end = Some(v);
        }
    }

    /// Runs the query through every unchanged prefix of `seed` at step `s` (`cur`: the node
    /// that its relationship starts from).
    fn seed(
        &mut self,
        s: usize,
        back: &Back,
        seed: Choice,
        cur: Option<u32>,
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        self.work.seeds += 1;
        self.tick()?;
        let n = self.stage.code.len();
        let mut fixed = Fixed {
            choices: vec![None; n],
            nodes: vec![None; n],
            columns: vec![None; self.stage.columns],
        };
        let step = self.stage.step(s);
        if let (Some(cur), Some(rel)) = (cur, &step.rel) {
            // The nodes the seed fixes before step s must be unchanged: otherwise the match's
            // first changed step comes earlier, and is that step's seed.
            if self.changed.node(cur) {
                return Ok(());
            }
            fixed.set(rel.src, Some(cur));
            if let Choice::Edge((next, _)) = &seed
                && step.returns()
            {
                if self.changed.node(*next) || fixed.node(step.place).is_some_and(|x| x != *next) {
                    return Ok(());
                }
                fixed.set(step.place, Some(*next));
            }
        }
        self.prefixes(s, back, 0, &mut fixed, &seed, inputs, emit)
    }

    /// Searches the unchanged prefixes of step `s` (operation `i` of `back` onwards), and runs the
    /// query through each one found.
    #[allow(clippy::too_many_arguments)]
    fn prefixes(
        &mut self,
        s: usize,
        back: &Back,
        i: usize,
        fixed: &mut Fixed,
        seed: &Choice,
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let view = self.cx.view;
        let Some(&op) = back.ops.get(i) else {
            return self.forced_run(s, back, fixed, seed, inputs, emit);
        };
        let (BackOp::Extend { t, .. } | BackOp::Check(t)) = op;
        let step = self.stage.step(t);
        let rel = step.rel.as_ref().expect("a relationship");
        let BackOp::Extend { from_src, .. } = op else {
            let ends = (fixed.node(rel.src), fixed.node(step.place));
            let (Some(a), Some(b)) = ends else {
                unreachable!("a checked relationship has bound ends")
            };
            for (next, edge) in self.between(a, b, rel.pat.dir) {
                self.tick()?;
                if self.edge_usable(t, edge, fixed) {
                    fixed.choices[t] = Some(Choice::Edge((next, edge)));
                    let r = self.prefixes(s, back, i + 1, fixed, seed, inputs, emit);
                    fixed.choices[t] = None;
                    r?;
                }
            }
            return Ok(());
        };
        let (from, to, dir) = if from_src {
            (rel.src, step.place, rel.pat.dir)
        } else {
            (step.place, rel.src, HandleView::reverse(rel.pat.dir))
        };
        let start = fixed
            .node(from)
            .expect("an extension starts from a bound node");
        if let Some(hops) = rel.pat.hops {
            return self.trails(t, start, dir, hops, &mut |me, end, hops| {
                if me.changed.node(end) || !me.labels_fit(to, end) {
                    return Ok(());
                }
                let trail = if from_src {
                    hops.to_vec()
                } else {
                    turned(start, hops)
                };
                fixed.set(to, Some(end));
                fixed.choices[t] = Some(Choice::Trail(trail.into(), false));
                let r = me.prefixes(s, back, i + 1, fixed, seed, inputs, emit);
                fixed.choices[t] = None;
                fixed.set(to, None);
                r
            });
        }
        for (n, edge) in view.neighbors(start, dir) {
            self.tick()?;
            if !self.edge_usable(t, edge, fixed) || self.changed.node(n) || !self.labels_fit(to, n)
            {
                continue;
            }
            // (The relationship leads to the later one of its two nodes.)
            let next = if from_src { n } else { start };
            fixed.set(to, Some(n));
            fixed.choices[t] = Some(Choice::Edge((next, edge)));
            let r = self.prefixes(s, back, i + 1, fixed, seed, inputs, emit);
            fixed.choices[t] = None;
            fixed.set(to, None);
            r?;
        }
        Ok(())
    }

    /// The relationships from `a` to `b`.
    fn between(&self, a: u32, b: u32, dir: Dir) -> Vec<Hop> {
        let view = self.cx.view;
        let mut out = Vec::with_capacity(2);
        let mut arc = |tail: u32, head: u32| {
            if view.edge_weight(tail, head).is_some() {
                out.push((b, view.edge(tail, head)));
            }
        };
        match (view.directed, dir) {
            (false, _) | (true, Dir::Out) => arc(a, b),
            (true, Dir::In) => arc(b, a),
            (true, Dir::Both) => {
                arc(a, b);
                if a != b {
                    arc(b, a);
                }
            }
        }
        out
    }

    fn edge_type_fits(&self, rel: &RelPat, edge: (u32, u32)) -> bool {
        type_fits(rel, self.cx.view.edge_attrs(edge.0, edge.1))
    }

    /// Whether `edge` can be the relationship of step `t` of a prefix: unchanged, of the step's
    /// type, and not bound to another step of the same `MATCH` clause.
    fn edge_usable(&self, t: usize, edge: (u32, u32), fixed: &Fixed) -> bool {
        let view = self.cx.view;
        let step = self.stage.step(t);
        if self.changed.edge(view.key(edge.0, edge.1)) {
            return false;
        }
        let rel = step.rel.as_ref().expect("a relationship");
        if !self.edge_type_fits(rel.pat, edge) {
            return false;
        }
        !fixed.choices.iter().enumerate().any(|(u, choice)| {
            let bound = match choice {
                Some(Choice::Edge((_, e))) => *e == edge,
                Some(Choice::Trail(hops, _)) => hops.iter().any(|(_, e)| *e == edge),
                _ => false,
            };
            bound && u != t && self.stage.step(u).clause == step.clause
        })
    }

    /// Whether node `v` has the labels of the pattern of the step that binds it (a pruning test;
    /// the run checks every occurrence).
    fn labels_fit(&self, place: Place, v: u32) -> bool {
        let Place::Step(t) = place else {
            return true;
        };
        let attrs = self.cx.view.node_attrs(v);
        let mut labels = self.stage.step(t).pat.labels.iter();
        labels.all(|l| has_label(attrs, l))
    }

    /// Runs the query from every row of `inputs` that fits, forced through a prefix and the seed
    /// at step `s`.
    fn forced_run(
        &mut self,
        s: usize,
        back: &Back,
        fixed: &Fixed,
        seed: &Choice,
        inputs: Option<&Untouched<'_>>,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        for t in 0..s {
            self.forced[t] = fixed.choices[t].clone();
            if let Instr::Node(step) = &self.stage.code[t] {
                if step.rel.is_none() && step.new {
                    self.forced[t] = fixed.nodes[t].map(Choice::Node);
                }
                self.ends[t] = fixed.node(step.place);
            }
        }
        for &k in &back.matched {
            self.forced[k] = Some(Choice::Matched(true));
        }
        self.forced[s] = Some(seed.clone());
        self.clean = s;
        self.count_from = s;
        let out = match inputs {
            None => self.all(None, emit),
            Some(rows) => rows.each(&fixed.columns, &mut |at, values| {
                self.tick()?;
                self.all(Some((at, values)), emit)
            }),
        };
        self.free();
        out
    }

    /// Lets every instruction choose freely again.
    fn free(&mut self) {
        self.forced.fill(None);
        self.ends.fill(None);
        self.clean = 0;
        self.count_from = 0;
    }

    /// Whether the `OPTIONAL MATCH` at `k` has a match after `prefix` that binds nothing that
    /// changed.
    fn matches_unchanged(&mut self, k: usize, prefix: &Prefix) -> Res<bool> {
        let Instr::Clause { next, .. } = &self.stage.code[k] else {
            unreachable!("a clause starts with its instruction")
        };
        self.forced[..k].clone_from_slice(&prefix.path);
        self.forced[k] = Some(Choice::Matched(true));
        self.clean = *next;
        self.probed = Some(k);
        let out = self.all(prefix.input.clone(), &mut |_, _| Ok(()));
        self.probed = None;
        self.free();
        match out {
            Ok(()) => Ok(false),
            Err(Stop::Matched) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// The matches after `prefix` in which the `OPTIONAL MATCH` at `k` has none.
    fn unmatched(&mut self, k: usize, prefix: &Prefix, emit: &mut Emit<'_>) -> Res<()> {
        self.forced[..k].clone_from_slice(&prefix.path);
        self.forced[k] = Some(Choice::Matched(false));
        self.count_from = k;
        let out = self.all(prefix.input.clone(), emit);
        self.free();
        out
    }

    /// Goes on with instruction `t` (`cur`: the node that the step before bound).
    fn advance(&mut self, mut t: usize, cur: u32, row: &mut Row, emit: &mut Emit<'_>) -> Res<()> {
        let stage = self.stage;
        loop {
            match stage.code.get(t) {
                None => return emit(self.key(self.choices.len()), row),
                Some(Instr::Clause { op, .. }) if op.optional => {
                    return self.optional(t, row, emit);
                }
                Some(Instr::Clause { op, slots, .. }) => {
                    if !self.holds(&op.plan.before, slots, row)? {
                        return Ok(());
                    }
                }
                Some(Instr::Node(step)) => match &step.rel {
                    None => return self.start(t, step, row, emit),
                    Some(rel) if rel.pat.hops.is_some() => {
                        return self.trail(t, step, rel, cur, row, emit);
                    }
                    Some(rel) => return self.hop(t, step, rel, cur, row, emit),
                },
                Some(Instr::End(k)) => {
                    self.found(*k)?;
                    self.count(t, *k)?;
                }
                Some(Instr::Unwind { op, slots }) => {
                    return self.unwind(t, op, slots, row, emit);
                }
                Some(Instr::With { op, slots, width }) => {
                    return self.with(t, op, slots, *width, row, emit);
                }
            }
            t += 1;
        }
    }

    /// Keeps the choice of instruction `t` for a prefix that is noted.
    #[inline]
    fn note(&mut self, t: usize, choice: Choice) {
        if self.watched.is_some() {
            self.path[t] = Some(choice);
        }
    }

    /// The match with the first `len` choices.
    fn key(&self, len: usize) -> MatchKey {
        MatchKey {
            input: self.input.as_ref().map(|(at, _)| at.clone()),
            choices: self.choices[..len].into(),
        }
    }

    fn holds(&self, conditions: &[Condition<'_>], slots: &Slots, row: &Row) -> Res<bool> {
        Ok(self.cx.holds(conditions, row, slots)?)
    }

    /// The `OPTIONAL MATCH` at instruction `k`: its matches, or else the row of nulls.
    #[inline(never)]
    fn optional(&mut self, k: usize, row: &mut Row, emit: &mut Emit<'_>) -> Res<()> {
        let Instr::Clause { op, slots, next } = &self.stage.code[k] else {
            unreachable!("a clause starts with its instruction")
        };
        let forced = match self.forced[k] {
            Some(Choice::Matched(matched)) => Some(matched),
            _ => None,
        };
        let start = self.choices.len();
        self.starts[k] = start;
        if forced != Some(false) {
            self.matched[k] = false;
            self.choices.push(1);
            self.note(k, Choice::Matched(true));
            if self.holds(&op.plan.before, slots, row)? {
                self.advance(k + 1, 0, row, emit)?;
            }
            self.choices.truncate(start);
            // Without a match that did not change, the row of nulls belongs to both versions only
            // if there is no changed match in either.
            if self.matched[k]
                || forced.is_some()
                || k < self.clean && self.touched.contains(&self.key(start))
            {
                return Ok(());
            }
        }
        self.count(k, k)?;
        row[op.binds.clone()].fill(Some(V::Null));
        self.choices.push(0);
        self.note(k, Choice::Matched(false));
        let out = self.advance(*next, 0, row, emit);
        self.choices.truncate(start);
        row[op.binds.clone()].fill(None);
        out
    }

    /// Notes that the `OPTIONAL MATCH` at `k` has a match.
    #[inline(never)]
    fn found(&mut self, k: usize) -> Res<()> {
        if self.probed == Some(k) {
            return Err(Stop::Matched);
        }
        if self.watched == Some(k) && !self.matched[k] {
            let key = self.key(self.starts[k]);
            if self.noted_keys.insert(key.clone()) {
                self.noted.push(Prefix {
                    key,
                    input: self.input.clone(),
                    path: self.path[..k].to_vec(),
                });
            }
        }
        self.matched[k] = true;
        Ok(())
    }

    #[inline(never)]
    fn unwind(
        &mut self,
        t: usize,
        op: &UnwindOp<'q>,
        slots: &Slots,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let items = match self.cx.eval(op.expr, &Scope::new(row, slots), None)? {
            V::Null => Vec::new(),
            V::List(items) => items.into_inner(),
            other => vec![other],
        };
        let only = match self.forced[t] {
            Some(Choice::Element(i)) => Some(i),
            _ => None,
        };
        for (i, item) in (0u32..).zip(items) {
            if only.is_some_and(|only| only != i) {
                continue;
            }
            self.tick()?;
            self.count(t, t)?;
            row[op.slot] = Some(item);
            self.choices.push(i);
            self.note(t, Choice::Element(i));
            let out = self.advance(t + 1, 0, row, emit);
            self.choices.pop();
            out?;
        }
        row[op.slot] = None;
        Ok(())
    }

    #[inline(never)]
    fn with(
        &mut self,
        t: usize,
        op: &ProjectOp,
        slots: &Slots,
        width: usize,
        row: &Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let Some(values) = exec::projected(self.cx, op, slots, row)? else {
            return Ok(());
        };
        self.count(t, t)?;
        let mut row = exec::into_row(values, width);
        self.advance(t + 1, 0, &mut row, emit)
    }

    /// The first node of a pattern.
    #[inline(never)]
    fn start(
        &mut self,
        t: usize,
        step: &'s NodeStep<'p, 'q>,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        if let Some(Choice::Node(v)) = self.forced[t] {
            return self.try_node(t, step, v, row, emit);
        }
        match step.slot.and_then(|s| row[s].clone()) {
            Some(V::Node(v)) => return self.try_node(t, step, v, row, emit),
            Some(V::Null) => return Ok(()),
            Some(other) => {
                return Err(Stop::Fail(err(format!(
                    "variable `{}` is a {}, not a node",
                    step.pat.var.as_deref().unwrap_or(""),
                    other.type_name()
                ))));
            }
            None => {}
        }
        let access = step.access.expect("a pattern starts with its lookups");
        let found = access.find(self.cx, row, step.slots, None, self.rows.is_some());
        let nodes: Box<dyn Iterator<Item = u32> + 'a> = match found {
            Some(Found::Nodes(nodes)) => Box::new(nodes.into_iter()),
            Some(Found::Run(nodes)) => Box::new(nodes),
            None => Box::new(self.cx.view.nodes()),
        };
        for v in nodes {
            if t >= self.clean || !self.changed.node(v) {
                self.try_node(t, step, v, row, emit)?;
            }
        }
        Ok(())
    }

    /// A relationship of a pattern from `cur` and the node after it.
    #[inline(never)]
    fn hop(
        &mut self,
        t: usize,
        step: &'s NodeStep<'p, 'q>,
        rel: &'s RelStep<'q>,
        cur: u32,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        rel.pat.check_edge(rel.slot, row)?;
        let view = self.cx.view;
        let forced = match self.forced[t] {
            Some(Choice::Edge(hop)) => Some(hop),
            _ => None,
        };
        let free = match (forced, self.ends[t]) {
            (Some(_), _) => Vec::new(),
            (None, Some(end)) => self.between(cur, end, rel.pat.dir),
            (None, None) => view.neighbors(cur, rel.pat.dir),
        };
        // (What is forced was found among what did not change.)
        let clean = t < self.clean && forced.is_none();
        let forced = forced.filter(|hop| starts_from(*hop, cur));
        for (next, edge) in forced.into_iter().chain(free) {
            self.tick()?;
            if clean
                && (self.changed.edge(view.key(edge.0, edge.1))
                    || step.new && self.changed.node(next))
            {
                continue;
            }
            if self.used.contains(&(step.clause, edge)) || !self.edge_fits(step, rel, edge, row)? {
                continue;
            }
            let Some(previous) = bind(row, rel.slot, V::Edge(edge.0, edge.1)) else {
                continue;
            };
            self.used.insert((step.clause, edge));
            let len = self.choices.len();
            self.choices.push(next);
            if rel.bit {
                // 0 for an arc leaving the node the step started from, 1 for an arriving one.
                self.choices.push(u32::from(edge.0 != cur));
            }
            self.note(t, Choice::Edge((next, edge)));
            let outcome = self.try_node(t, step, next, row, emit);
            self.choices.truncate(len);
            self.used.remove(&(step.clause, edge));
            unbind(row, rel.slot, previous);
            outcome?;
        }
        Ok(())
    }

    /// The trails of a variable-length relationship from `cur`, each with the node at its end.
    #[inline(never)]
    fn trail(
        &mut self,
        t: usize,
        step: &'s NodeStep<'p, 'q>,
        rel: &'s RelStep<'q>,
        cur: u32,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let view = self.cx.view;
        let (min, max) = rel.pat.hops.expect("a variable length");
        if max.is_some_and(|m| m < min) || min > view.edge_count() as u64 {
            return Ok(());
        }
        let (first, more) = match &self.forced[t] {
            Some(Choice::Trail(hops, more)) => (Some(hops.clone()), *more),
            _ => (None, true),
        };
        let fixed = first.as_ref().map_or(0, |hops| hops.len());
        let clean = t < self.clean && first.is_none();
        let len = self.choices.len();
        let mut hops: Vec<Hop> = Vec::new();
        let mut open: Vec<std::vec::IntoIter<Hop>> = Vec::new();
        let mut end = Some(cur);
        loop {
            if let Some(v) = end.take() {
                let n = hops.len();
                let found = n as u64 >= min && n >= fixed;
                if found && self.rows.is_some() {
                    self.count_trail(t, &hops)?;
                }
                let given = found
                    && self.ends[t].is_none_or(|end| end == v)
                    && !(clean && step.new && self.changed.node(v));
                if given {
                    self.give(t, step, rel, &hops, v, row, emit)?;
                }
                if (n < fixed || more) && max.is_none_or(|max| (n as u64) < max) {
                    let next = match &first {
                        Some(first) if n < fixed && starts_from(first[n], v) => vec![first[n]],
                        Some(_) if n < fixed => Vec::new(),
                        _ => view.neighbors(v, rel.pat.dir),
                    };
                    open.push(next.into_iter());
                } else {
                    self.step_back(step, rel, &mut hops, len);
                }
            }
            let Some(next) = open.last_mut() else {
                return Ok(());
            };
            let Some((v, edge)) = next.next() else {
                open.pop();
                self.step_back(step, rel, &mut hops, len);
                continue;
            };
            self.tick()?;
            if clean
                && (self.changed.edge(view.key(edge.0, edge.1))
                    || rel.slot.is_some() && self.changed.node(v))
            {
                continue;
            }
            if self.used.contains(&(step.clause, edge)) || !self.edge_fits(step, rel, edge, row)? {
                continue;
            }
            self.used.insert((step.clause, edge));
            self.choices.push(v);
            if rel.bit {
                let from = hops.last().map_or(cur, |(v, _)| *v);
                self.choices.push(u32::from(edge.0 != from));
            }
            hops.push((v, edge));
            end = Some(v);
        }
    }

    /// Takes back the last of `hops`, if there is one, whose choices start at `len`.
    fn step_back(
        &mut self,
        step: &NodeStep<'_, '_>,
        rel: &RelStep<'_>,
        hops: &mut Vec<Hop>,
        len: usize,
    ) {
        if let Some((_, edge)) = hops.pop() {
            self.used.remove(&(step.clause, edge));
            let each = 1 + usize::from(rel.bit);
            self.choices.truncate(len + hops.len() * each);
        }
    }

    /// Goes on with the trail `hops` to `end`.
    #[allow(clippy::too_many_arguments)]
    fn give(
        &mut self,
        t: usize,
        step: &'s NodeStep<'p, 'q>,
        rel: &RelStep<'q>,
        hops: &[Hop],
        end: u32,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let mut previous = None;
        if rel.slot.is_some() {
            let trail = V::List(hops.iter().map(|(_, (a, b))| V::Edge(*a, *b)).collect());
            match bind(row, rel.slot, trail) {
                Some(bound) => previous = bound,
                None => return Ok(()),
            }
        }
        let len = self.choices.len();
        self.choices.push(END);
        if self.watched.is_some() {
            self.note(t, Choice::Trail(hops.into(), false));
        }
        let outcome = self.try_node(t, step, end, row, emit);
        self.choices.truncate(len);
        unbind(row, rel.slot, previous);
        outcome
    }

    fn try_node(
        &mut self,
        t: usize,
        step: &'s NodeStep<'p, 'q>,
        v: u32,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        self.tick()?;
        if !self.node_fits(step.pat, step.slots, v, row)? {
            return Ok(());
        }
        let Some(previous) = bind(row, step.slot, V::Node(v)) else {
            return Ok(());
        };
        let len = self.choices.len();
        if step.rel.is_none() && step.new {
            self.choices.push(v);
            self.note(t, Choice::Node(v));
        }
        let outcome = if self.holds(step.after, step.slots, row)? {
            if self.rows.is_some() && self.ends_match(t, step) {
                self.count(t, step.clause)?;
            }
            self.advance(t + 1, v, row, emit)
        } else {
            Ok(())
        };
        self.choices.truncate(len);
        unbind(row, step.slot, previous);
        outcome
    }

    /// Whether step `t` is the last one of a `MATCH` (an `OPTIONAL MATCH` has an instruction for its
    /// end).
    fn ends_match(&self, t: usize, step: &NodeStep<'_, '_>) -> bool {
        matches!(&self.stage.code[step.clause],
            Instr::Clause { op, next, .. } if !op.optional && *next == t + 1)
    }

    fn props_fit(
        &self,
        props: &[(String, Expr)],
        attrs: Option<&Attrs>,
        slots: &Slots,
        row: &Row,
    ) -> Res<bool> {
        let scope = Scope::new(row, slots);
        for (key, expr) in props {
            let want = self.cx.eval(expr, &scope, None)?;
            let have = attrs
                .and_then(|m| m.get(key.as_str()))
                .map_or(V::Null, V::from_value);
            if equal(&have, &want) != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn node_fits(&self, pat: &NodePat, slots: &Slots, v: u32, row: &Row) -> Res<bool> {
        let attrs = self.cx.view.node_attrs(v);
        if !pat.labels.iter().all(|l| has_label(attrs, l)) {
            return Ok(false);
        }
        self.props_fit(&pat.props, attrs, slots, row)
    }

    fn edge_fits(
        &self,
        step: &NodeStep<'_, '_>,
        rel: &RelStep<'_>,
        edge: (u32, u32),
        row: &Row,
    ) -> Res<bool> {
        let attrs = self.cx.view.edge_attrs(edge.0, edge.1);
        if !type_fits(rel.pat, attrs) {
            return Ok(false);
        }
        self.props_fit(&rel.pat.props, attrs, step.slots, row)
    }
}

/// Whether the relationship of `hop` starts from `cur` (the row may hold another node there if it
/// comes from a computed value).
fn starts_from((next, (tail, head)): Hop, cur: u32) -> bool {
    cur == if tail == next { head } else { tail }
}

/// The trail that goes back along `hops`, which lead away from `start`: it ends there.
fn turned(start: u32, hops: &[Hop]) -> Vec<Hop> {
    let ends = std::iter::once(start).chain(hops.iter().map(|(v, _)| *v));
    let mut out: Vec<Hop> = ends.zip(hops).map(|(v, (_, edge))| (v, *edge)).collect();
    out.reverse();
    out
}

/// One of the two versions of an update, and the matches that belong to it only.
pub(crate) struct Side<'s, 'a> {
    pub(crate) cx: &'s Cx<'a, HandleView<'a>>,
    pub(crate) found: Vec<(MatchKey, Row)>,
    /// The rows of every step that belong to this version only, if there is a row limit.
    pub(crate) rows: Option<Rows>,
}

/// Finds the matches of `stage`, going on from the untouched rows `inputs`, that involve a changed
/// element: those of the previous version that are lost, and those gained on the target.
pub(crate) fn delta(
    sides: &mut [Side<'_, '_>; 2],
    stage: &Stage<'_, '_>,
    changed: &Changed,
    inputs: Option<&Untouched<'_>>,
    work: &mut Work,
) -> Res<()> {
    if changed.is_empty() {
        return Ok(());
    }
    // The prefixes after which an `OPTIONAL MATCH` so far has a changed match on either version.
    let mut touched: HashSet<MatchKey> = HashSet::new();
    for k in stage.clauses() {
        // (Only an `OPTIONAL MATCH` notes prefixes.)
        let mut noted: [Vec<Prefix>; 2] = [Vec::new(), Vec::new()];
        let mut keys: [HashSet<MatchKey>; 2] = [HashSet::new(), HashSet::new()];
        for (i, side) in sides.iter_mut().enumerate() {
            let mut search =
                Search::new(side.cx, stage, changed, &touched, work, side.rows.as_mut());
            search.clause_delta(k, inputs, &mut |key, row| {
                side.found.push((key, row.clone()));
                Ok(())
            })?;
            (noted[i], keys[i]) = (search.noted, search.noted_keys);
        }
        for (here, there) in [(0, 1), (1, 0)] {
            for prefix in &noted[here] {
                if keys[there].contains(&prefix.key) {
                    continue;
                }
                // The clause has a changed match on this version and none on the other one.
                let mut search = Search::new(sides[here].cx, stage, changed, &touched, work, None);
                if search.matches_unchanged(k, prefix)? {
                    continue;
                }
                let side = &mut sides[there];
                let mut search =
                    Search::new(side.cx, stage, changed, &touched, work, side.rows.as_mut());
                search.unmatched(k, prefix, &mut |key, row| {
                    side.found.push((key, row.clone()));
                    Ok(())
                })?;
            }
        }
        touched.extend(keys.into_iter().flatten());
    }
    Ok(())
}
