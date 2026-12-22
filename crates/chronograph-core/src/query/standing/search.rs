//! The standing matcher: finds the matches of a query's `MATCH` clauses together with their
//! keys, either all of them (a build) or those that involve a changed element (an update), and
//! checks every candidate exactly as the query's own matcher does, in the same order.
//!
//! **Keys.** A query enumerates matches depth first: the nodes of a pattern's start in ID
//! order, the neighbors of an edge step in ID order (on a directed graph, `Both` takes the
//! outgoing arc before the incoming one), the clauses one inside the other. A match's *key*
//! lists, step by step, the node each step chose (and for `Both` on a directed graph whether
//! the edge was incoming), so comparing keys by node ID reproduces the query's order exactly,
//! on every version: handles are lineage-wide.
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

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use super::super::eval::{Cx, Scope};
use super::super::exec::{MatchOp, Row};
use super::super::matcher::Step;
use super::super::syntax::{Dir, Expr, NodePat, RelPat};
use super::super::value::{Slots, V, equal, err, has_label, truth};
use super::super::view::GraphView;
use super::shape::StepInfo;
use super::view::HandleView;
use crate::attrs::{Attrs, Value};
use crate::error::Error;
use crate::symbols::NamesView;

/// The position of a match in the order the query enumerates matches (see the module
/// documentation): node handles, and direction bits where [`KeyOrder`] says so.
pub(crate) type MatchKey = Arc<[u32]>;

/// Why a search stopped early.
pub(crate) enum Stop {
    /// An error, as the query would report it.
    Fail(Error),
    /// The update spent its work budget.
    Budget,
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fail(e)
    }
}

pub(crate) type Res<T> = std::result::Result<T, Stop>;

/// Compares match keys: node handles by their IDs, direction bits as numbers.
#[derive(Clone)]
pub(crate) struct KeyOrder {
    pub(crate) names: NamesView,
    /// For every part of a key, whether it is a direction bit.
    pub(crate) bits: Arc<[bool]>,
}

impl KeyOrder {
    /// The layout of the keys of `steps`.
    pub(crate) fn new(names: NamesView, steps: &[StepInfo]) -> Self {
        let mut bits = Vec::new();
        for s in steps {
            if s.expand || s.new_node {
                bits.push(false);
            }
            if s.bit {
                bits.push(true);
            }
        }
        KeyOrder {
            names,
            bits: bits.into(),
        }
    }

    pub(crate) fn cmp(&self, a: &[u32], b: &[u32]) -> Ordering {
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            let o = if self.bits[i] || x == y {
                x.cmp(y)
            } else {
                self.names.get(*x).cmp(self.names.get(*y))
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        a.len().cmp(&b.len())
    }
}

/// The elements whose state, as far as the query reads it, differs between the two versions of
/// an update (sorted, so that searches run in a fixed order).
#[derive(Default)]
pub(crate) struct Changed {
    pub(crate) nodes: Vec<u32>,
    /// Storage keys of edges (the smaller handle first if undirected).
    pub(crate) edges: Vec<(u32, u32)>,
    node_set: HashSet<u32>,
    edge_set: HashSet<(u32, u32)>,
}

impl Changed {
    pub(crate) fn new(mut nodes: Vec<u32>, mut edges: Vec<(u32, u32)>) -> Self {
        nodes.sort_unstable();
        nodes.dedup();
        edges.sort_unstable();
        edges.dedup();
        Changed {
            node_set: nodes.iter().copied().collect(),
            edge_set: edges.iter().copied().collect(),
            nodes,
            edges,
        }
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

/// A step's candidate fixed by a prefix or a seed.
#[derive(Clone, Copy)]
enum Forced {
    Node(u32),
    /// The next node and the edge `(tail, head)`.
    Edge(u32, (u32, u32)),
}

/// One operation of the search for the unchanged prefixes of a seed.
#[derive(Clone, Copy, Debug)]
enum BackOp {
    /// Bind the node position to every unchanged node.
    Scan(usize),
    /// Bind edge position `t` from the bound end (its start if `from_src`), and the other end.
    Extend { t: usize, from_src: bool },
    /// Bind edge position `t` between its two bound ends.
    Check(usize),
}

/// The order in which the prefix of seed step `s` is searched: from the nodes the seed fixes
/// along the edges, scanning a node only where no edge leads (patterns not connected to the
/// seed).
fn back_plan(steps: &[StepInfo], s: usize) -> Vec<BackOp> {
    let mut assigned: HashSet<usize> = HashSet::new();
    if steps[s].expand {
        assigned.insert(steps[s].src);
        if !steps[s].new_node {
            assigned.insert(steps[s].node_pos);
        }
    }
    let mut edges: Vec<usize> = (0..s).filter(|&t| steps[t].expand).collect();
    let nodes: Vec<usize> = (0..s).filter(|&p| steps[p].new_node).collect();
    let mut ops = Vec::new();
    loop {
        let ends = |t: usize| (steps[t].src, steps[t].node_pos);
        if let Some(i) = edges.iter().position(|&t| {
            let (a, b) = ends(t);
            assigned.contains(&a) && assigned.contains(&b)
        }) {
            ops.push(BackOp::Check(edges.remove(i)));
            continue;
        }
        if let Some(i) = edges.iter().position(|&t| {
            let (a, b) = ends(t);
            assigned.contains(&a) || assigned.contains(&b)
        }) {
            let t = edges.remove(i);
            let (a, b) = ends(t);
            let from_src = assigned.contains(&a);
            assigned.insert(if from_src { b } else { a });
            ops.push(BackOp::Extend { t, from_src });
            continue;
        }
        if let Some(&p) = nodes.iter().find(|p| !assigned.contains(p)) {
            assigned.insert(p);
            ops.push(BackOp::Scan(p));
            continue;
        }
        break;
    }
    ops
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

/// The type test of a relationship pattern.
fn type_fits(rel: &RelPat, attrs: Option<&Attrs>) -> bool {
    rel.types.is_empty()
        || matches!(attrs.and_then(|m| m.get("type")), Some(Value::Str(t)) if rel.types.iter().any(|x| **x == **t))
}

/// Finds matches on one version (see the module documentation).
pub(crate) struct Search<'s, 'a, 'q> {
    pub(crate) cx: &'s Cx<'a, HandleView<'a>>,
    pub(crate) matches: &'s [&'s MatchOp<'q>],
    pub(crate) steps: &'s [StepInfo],
    pub(crate) slots: &'s Slots,
    pub(crate) width: usize,
    pub(crate) work: &'s mut Work,
    used: HashSet<(usize, (u32, u32))>,
    nodes: Vec<u32>,
    edges: Vec<(u32, u32)>,
    forced: Vec<Option<Forced>>,
}

/// Receives every match found, with its key and row.
pub(crate) type Emit<'e> = dyn FnMut(MatchKey, &Row) -> Res<()> + 'e;

impl<'s, 'a, 'q> Search<'s, 'a, 'q> {
    pub(crate) fn new(
        cx: &'s Cx<'a, HandleView<'a>>,
        matches: &'s [&'s MatchOp<'q>],
        steps: &'s [StepInfo],
        slots: &'s Slots,
        width: usize,
        work: &'s mut Work,
    ) -> Self {
        let n = steps.len();
        Search {
            cx,
            matches,
            steps,
            slots,
            width,
            work,
            used: HashSet::new(),
            nodes: vec![0; n],
            edges: vec![(0, 0); n],
            forced: vec![None; n],
        }
    }

    #[inline]
    fn tick(&mut self) -> Res<()> {
        self.work.done += 1;
        if self.work.done > self.work.budget {
            return Err(Stop::Budget);
        }
        Ok(())
    }

    /// Every match of the query.
    pub(crate) fn all(&mut self, emit: &mut Emit<'_>) -> Res<()> {
        self.forced.iter_mut().for_each(|f| *f = None);
        let mut row: Row = vec![None; self.width];
        self.advance(0, 0, &mut row, emit)
    }

    /// Every match that binds a changed element.
    pub(crate) fn delta(&mut self, changed: &Changed, emit: &mut Emit<'_>) -> Res<()> {
        let view = self.cx.view;
        for s in 0..self.steps.len() {
            let info = self.steps[s].clone();
            if !info.expand && !info.new_node {
                continue;
            }
            let plan = back_plan(self.steps, s);
            if !info.expand {
                for &h in &changed.nodes {
                    if view.has_node(h) {
                        self.seed(s, &plan, Forced::Node(h), None, changed, emit)?;
                    }
                }
                continue;
            }
            // Changed edges, in every orientation the step's direction allows.
            for &(a, b) in &changed.edges {
                if view.edge_weight(a, b).is_none() {
                    continue;
                }
                let edge = view.edge(a, b);
                let mut seed = |me: &mut Self, cur: u32, next: u32| {
                    me.seed(s, &plan, Forced::Edge(next, edge), Some(cur), changed, emit)
                };
                let (tail, head) = edge;
                if !view.directed {
                    seed(self, tail, head)?;
                    if tail != head {
                        seed(self, head, tail)?;
                    }
                    continue;
                }
                match info.dir {
                    Dir::Out => seed(self, tail, head)?,
                    Dir::In => seed(self, head, tail)?,
                    Dir::Both => {
                        seed(self, tail, head)?;
                        if tail != head {
                            seed(self, head, tail)?;
                        }
                    }
                }
            }
            // Changed nodes that the step binds for the first time, reached through unchanged
            // edges (changed ones are seeds above).
            if info.new_node {
                for &w in &changed.nodes {
                    if !view.has_node(w) {
                        continue;
                    }
                    for (cur, edge) in view.neighbors(w, HandleView::reverse(info.dir)) {
                        if changed.edge(view.key(edge.0, edge.1)) {
                            continue;
                        }
                        self.seed(s, &plan, Forced::Edge(w, edge), Some(cur), changed, emit)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Runs the query through every unchanged prefix of `seed` at step `s` (`cur`: the node
    /// an edge step starts from).
    fn seed(
        &mut self,
        s: usize,
        plan: &[BackOp],
        seed: Forced,
        cur: Option<u32>,
        changed: &Changed,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        self.work.seeds += 1;
        self.tick()?;
        let n = self.steps.len();
        let mut nodes: Vec<Option<u32>> = vec![None; n];
        let mut edges: Vec<Option<(u32, u32)>> = vec![None; n];
        if let (Some(cur), Forced::Edge(next, _)) = (cur, seed) {
            let info = &self.steps[s];
            // The nodes the seed fixes before step s must be unchanged: otherwise the match's
            // first changed step comes earlier, and is that step's seed.
            if changed.node(cur) {
                return Ok(());
            }
            nodes[info.src] = Some(cur);
            if !info.new_node {
                if changed.node(next) || nodes[info.node_pos].is_some_and(|x| x != next) {
                    return Ok(());
                }
                nodes[info.node_pos] = Some(next);
            }
        }
        self.prefixes(s, plan, 0, &mut nodes, &mut edges, seed, changed, emit)
    }

    /// Searches the unchanged prefixes of step `s` (operation `i` of `plan` onwards), and
    /// replays the query through each one found.
    #[allow(clippy::too_many_arguments)]
    fn prefixes(
        &mut self,
        s: usize,
        plan: &[BackOp],
        i: usize,
        nodes: &mut Vec<Option<u32>>,
        edges: &mut Vec<Option<(u32, u32)>>,
        seed: Forced,
        changed: &Changed,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        let cx = self.cx;
        let view = cx.view;
        let Some(&op) = plan.get(i) else {
            return self.replay(s, nodes, edges, seed, emit);
        };
        match op {
            BackOp::Scan(p) => {
                for v in view.nodes() {
                    self.tick()?;
                    if changed.node(v) || !self.labels_fit(p, v) {
                        continue;
                    }
                    nodes[p] = Some(v);
                    let r = self.prefixes(s, plan, i + 1, nodes, edges, seed, changed, emit);
                    nodes[p] = None;
                    r?;
                }
            }
            BackOp::Extend { t, from_src } => {
                let info = &self.steps[t];
                let (from, to) = if from_src {
                    (info.src, info.node_pos)
                } else {
                    (info.node_pos, info.src)
                };
                let dir = if from_src {
                    info.dir
                } else {
                    HandleView::reverse(info.dir)
                };
                let start = nodes[from].expect("an extension starts from a bound node");
                for (n, edge) in view.neighbors(start, dir) {
                    self.tick()?;
                    if !self.edge_usable(t, edge, edges, changed) {
                        continue;
                    }
                    let fresh = match nodes[to] {
                        Some(x) if x != n => continue,
                        Some(_) => false,
                        None => {
                            if changed.node(n) || !self.labels_fit(to, n) {
                                continue;
                            }
                            nodes[to] = Some(n);
                            true
                        }
                    };
                    edges[t] = Some(edge);
                    let r = self.prefixes(s, plan, i + 1, nodes, edges, seed, changed, emit);
                    edges[t] = None;
                    if fresh {
                        nodes[to] = None;
                    }
                    r?;
                }
            }
            BackOp::Check(t) => {
                let info = &self.steps[t];
                let a = nodes[info.src].expect("a checked edge has bound ends");
                let b = nodes[info.node_pos].expect("a checked edge has bound ends");
                let mut candidates = Vec::with_capacity(2);
                let mut arc = |tail: u32, head: u32| {
                    if view.edge_weight(tail, head).is_some() {
                        candidates.push(view.edge(tail, head));
                    }
                };
                match (view.directed, info.dir) {
                    (false, _) | (true, Dir::Out) => arc(a, b),
                    (true, Dir::In) => arc(b, a),
                    (true, Dir::Both) => {
                        arc(a, b);
                        if a != b {
                            arc(b, a);
                        }
                    }
                }
                for edge in candidates {
                    self.tick()?;
                    if !self.edge_usable(t, edge, edges, changed) {
                        continue;
                    }
                    edges[t] = Some(edge);
                    let r = self.prefixes(s, plan, i + 1, nodes, edges, seed, changed, emit);
                    edges[t] = None;
                    r?;
                }
            }
        }
        Ok(())
    }

    /// Whether `edge` can be edge position `t` of a prefix: unchanged, of the step's type, and
    /// not bound to another edge position of the same `MATCH` clause.
    fn edge_usable(
        &self,
        t: usize,
        edge: (u32, u32),
        edges: &[Option<(u32, u32)>],
        changed: &Changed,
    ) -> bool {
        let view = self.cx.view;
        if changed.edge(view.key(edge.0, edge.1)) {
            return false;
        }
        let Step::Expand { rel, .. } = self.step_of(t) else {
            unreachable!("edge positions are edge steps")
        };
        if !type_fits(rel, view.edge_attrs(edge.0, edge.1)) {
            return false;
        }
        let clause = self.steps[t].clause;
        !edges
            .iter()
            .enumerate()
            .any(|(u, e)| u != t && *e == Some(edge) && self.steps[u].clause == clause)
    }

    /// Whether node `v` has the labels of the pattern at position `p` (a pruning test; the
    /// replay checks every occurrence).
    fn labels_fit(&self, p: usize, v: u32) -> bool {
        let pat = match self.step_of(p) {
            Step::Start { pat, .. } => pat,
            Step::Expand { node, .. } => node,
        };
        let attrs = self.cx.view.node_attrs(v);
        pat.labels.iter().all(|l| has_label(attrs, l))
    }

    fn step_of(&self, t: usize) -> &'s Step<'q> {
        let info = &self.steps[t];
        &self.matches[info.clause].plan.steps[info.local]
    }

    /// Runs the query forced through a prefix and the seed at step `s`.
    fn replay(
        &mut self,
        s: usize,
        nodes: &[Option<u32>],
        edges: &[Option<(u32, u32)>],
        seed: Forced,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        for t in 0..self.steps.len() {
            let info = &self.steps[t];
            self.forced[t] = if t == s {
                Some(seed)
            } else if t > s {
                None
            } else if info.expand {
                Some(Forced::Edge(
                    nodes[info.node_pos].expect("a bound prefix node"),
                    edges[t].expect("a bound prefix edge"),
                ))
            } else if info.new_node {
                Some(Forced::Node(nodes[t].expect("a bound prefix node")))
            } else {
                None
            };
        }
        let mut row: Row = vec![None; self.width];
        let out = self.advance(0, 0, &mut row, emit);
        self.forced.iter_mut().for_each(|f| *f = None);
        out
    }

    /// Continues a match at step `t` (`cur`: the node the step before bound).
    fn advance(&mut self, t: usize, cur: u32, row: &mut Row, emit: &mut Emit<'_>) -> Res<()> {
        let (steps, matches) = (self.steps, self.matches);
        if t == steps.len() {
            return emit(self.key(), row);
        }
        let info = &steps[t];
        if info.local == 0 && !self.holds(&matches[info.clause].plan.before, row)? {
            return Ok(());
        }
        self.step(t, cur, row, emit)
    }

    fn step(&mut self, t: usize, cur: u32, row: &mut Row, emit: &mut Emit<'_>) -> Res<()> {
        let cx = self.cx;
        let clause = self.steps[t].clause;
        match self.step_of(t) {
            Step::Start { pat, slot } => {
                if let Some(Forced::Node(v)) = self.forced[t] {
                    return self.try_node(t, pat, *slot, v, row, emit);
                }
                match slot.and_then(|s| row[s].clone()) {
                    Some(V::Node(n)) => self.try_node(t, pat, *slot, n, row, emit),
                    Some(V::Null) => Ok(()),
                    Some(other) => Err(Stop::Fail(err(format!(
                        "variable `{}` is a {}, not a node",
                        pat.var.as_deref().unwrap_or(""),
                        other.type_name()
                    )))),
                    None => {
                        for v in cx.view.nodes() {
                            self.try_node(t, pat, *slot, v, row, emit)?;
                        }
                        Ok(())
                    }
                }
            }
            Step::Expand {
                rel,
                node,
                rel_slot,
                node_slot,
            } => {
                let candidates = match self.forced[t] {
                    Some(Forced::Edge(next, edge)) => vec![(next, edge)],
                    _ => cx.view.neighbors(cur, rel.dir),
                };
                for (next, (tail, head)) in candidates {
                    self.tick()?;
                    if self.used.contains(&(clause, (tail, head)))
                        || !self.edge_fits(rel, tail, head, row)?
                    {
                        continue;
                    }
                    let Some(previous) = bind(row, *rel_slot, V::Edge(tail, head)) else {
                        continue;
                    };
                    self.used.insert((clause, (tail, head)));
                    self.edges[t] = (tail, head);
                    let outcome = self.try_node(t, node, *node_slot, next, row, emit);
                    self.used.remove(&(clause, (tail, head)));
                    if let (Some(s), None) = (*rel_slot, previous) {
                        row[s] = None;
                    }
                    outcome?;
                }
                Ok(())
            }
        }
    }

    fn try_node(
        &mut self,
        t: usize,
        pat: &NodePat,
        slot: Option<usize>,
        v: u32,
        row: &mut Row,
        emit: &mut Emit<'_>,
    ) -> Res<()> {
        self.tick()?;
        if !self.node_fits(pat, v, row)? {
            return Ok(());
        }
        let Some(previous) = bind(row, slot, V::Node(v)) else {
            return Ok(());
        };
        self.nodes[t] = v;
        let (steps, matches) = (self.steps, self.matches);
        let info = &steps[t];
        let after = &matches[info.clause].plan.after[info.local];
        let outcome = if self.holds(after, row)? {
            self.advance(t + 1, v, row, emit)
        } else {
            Ok(())
        };
        if let (Some(s), None) = (slot, previous) {
            row[s] = None;
        }
        outcome
    }

    /// The key of the match bound now (see [`KeyOrder`]).
    fn key(&self) -> MatchKey {
        let mut key = Vec::with_capacity(self.steps.len() + 1);
        for (t, s) in self.steps.iter().enumerate() {
            if s.expand || s.new_node {
                key.push(self.nodes[t]);
            }
            if s.bit {
                // 0 for an arc leaving the node the step started from, 1 for an arriving one.
                key.push(u32::from(self.edges[t].0 != self.nodes[t - 1]));
            }
        }
        key.into()
    }

    fn holds(&self, conditions: &[&Expr], row: &Row) -> Res<bool> {
        let scope = Scope::new(row, self.slots);
        for c in conditions {
            if truth(&self.cx.eval(c, &scope, None)?, "WHERE")? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn props_fit(&self, props: &[(String, Expr)], attrs: Option<&Attrs>, row: &Row) -> Res<bool> {
        let scope = Scope::new(row, self.slots);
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

    fn node_fits(&self, pat: &NodePat, v: u32, row: &Row) -> Res<bool> {
        let attrs = self.cx.view.node_attrs(v);
        if !pat.labels.iter().all(|l| has_label(attrs, l)) {
            return Ok(false);
        }
        self.props_fit(&pat.props, attrs, row)
    }

    fn edge_fits(&self, rel: &RelPat, tail: u32, head: u32, row: &Row) -> Res<bool> {
        let attrs = self.cx.view.edge_attrs(tail, head);
        if !type_fits(rel, attrs) {
            return Ok(false);
        }
        self.props_fit(&rel.props, attrs, row)
    }
}
