//! The pattern matcher of `MATCH`, `OPTIONAL MATCH`, `MERGE` and `EXISTS`: a depth-first search
//! over a [`GraphView`] that binds one clause's patterns in a row, one match after the other.
//!
//! The search keeps its own stack, a [`Frame`] per step of the patterns, because a statement
//! may have any number of steps and the thread's stack may be small.

use std::collections::HashSet;

use super::eval::{Cx, Scope};
use super::exec::Row;
use super::explain::Trace;
use super::seek::{Access, Found};
use super::syntax::{BinOp, Expr, NodePat, RelPat};
use super::update::{WEIGHT, stored, weight_of};
use super::value::{Slots, V, equal, err, has_label};
use super::view::GraphView;
use crate::attrs::{Attrs, Value};
use crate::cancel::Ticker;
use crate::error::Result;
use crate::lookup::{Kind, Nodes};

/// One step of a pattern: the first node, or a relationship and the node after it, with the
/// slots of their variables.
pub(crate) enum Step<'q> {
    Start {
        pat: &'q NodePat,
        slot: Option<usize>,
        /// How to find the node if it is not bound (empty until the clause is planned).
        access: Access<'q>,
    },
    Expand {
        rel: &'q RelPat,
        node: &'q NodePat,
        rel_slot: Option<usize>,
        node_slot: Option<usize>,
    },
}

/// One of the conditions that a `WHERE` joins with `AND`. A comparison chain gives one for every
/// pair of neighbors (`a < b < c` is `a < b` and `b < c`), so that each is checked as soon as its
/// variables are bound.
pub(crate) enum Condition<'q> {
    True(&'q Expr),
    Related(&'q Expr, BinOp, &'q Expr),
}

/// The plan of one clause's patterns: steps in order and the conditions to check once the
/// variables bound by step `i` are known (`before`: before the first step).
pub(crate) struct ClausePlan<'q> {
    pub(crate) steps: Vec<Step<'q>>,
    pub(crate) before: Vec<Condition<'q>>,
    pub(crate) after: Vec<Vec<Condition<'q>>>,
    /// Whether the property `weight` of a relationship is its edge weight, as for `MERGE`, which
    /// creates it so, and not an attribute of that name, as for the clauses that only read.
    pub(crate) weights: bool,
    /// The number of rows after which the search stops, if a page or an `EXISTS` sets one.
    pub(crate) wanted: Option<usize>,
}

impl RelPat {
    pub(crate) fn check_edge(&self, slot: Option<usize>, row: &Row) -> Result<()> {
        if let Some(value) = slot.and_then(|s| row[s].as_ref())
            && !matches!(value, V::Null | V::Edge(..))
        {
            return Err(err(format!(
                "variable `{}` is a {}, not a relationship",
                self.var.as_deref().unwrap_or(""),
                value.type_name()
            )));
        }
        Ok(())
    }
}

impl ClausePlan<'_> {
    /// Adds the indexes that the lookups of the clause can use.
    pub(crate) fn kinds(&self, out: &mut Vec<Kind>) {
        for step in &self.steps {
            if let Step::Start { access, .. } = step {
                access.kinds(self.wanted, out);
            }
        }
    }

    /// Whether the clause, run once, is sure to follow the relationships of every node.
    pub(crate) fn traverses_all(&self) -> bool {
        let first = match &self.steps[..] {
            [Step::Start { access, .. }, Step::Expand { .. }, ..] => Some(access),
            _ => None,
        };
        self.wanted.is_none() && first.is_some_and(Access::is_none)
    }
}

/// A neighbor and the edge that leads to it.
type Neighbor = (u32, (u32, u32));

/// The trails of a variable-length relationship from one node (no edge twice, none bound
/// elsewhere in the clause), depth first. The bounds stay 64-bit: a trail uses each edge at most
/// once, so a minimum above the number of edges matches nothing and a larger maximum changes
/// nothing.
struct Trails {
    min: u64,
    max: Option<u64>,
    /// The trail given last. Its edges are in `Matcher::used` too, so that testing an edge
    /// against both the trail and the rest of the clause is `O(1)`, and the steps after this
    /// one see them without a copy.
    path: Vec<(u32, u32)>,
    /// The neighbors still to try from the nodes on the trail.
    open: Vec<std::vec::IntoIter<Neighbor>>,
    /// Where the trail given last ends, until the search goes on from it.
    end: Option<u32>,
    /// Whether the search has not begun: the first trail is the empty one.
    new: bool,
}

impl Trails {
    /// The trail given last, as the value of a relationship variable.
    fn value(&self) -> V {
        #[cfg(test)]
        probes::count_materialized(self.path.len());
        V::List(self.path.iter().map(|&(a, b)| V::Edge(a, b)).collect())
    }
}

/// What a step still has to try.
enum Candidates<'a, G: GraphView + 'a> {
    /// The node that is bound already, or nothing.
    Node(Option<u32>),
    Nodes(G::Nodes<'a>),
    /// Nodes that were looked up, all at once or one by one.
    Found(std::vec::IntoIter<u32>),
    Run(Nodes<'a>),
    Neighbors(std::vec::IntoIter<Neighbor>),
    Trails(Trails),
}

/// A step of the search: its candidates, and what the current one binds.
struct Frame<'a, G: GraphView + 'a> {
    candidates: Candidates<'a, G>,
    /// The slots that the current candidate bound.
    slots: [Option<usize>; 2],
    /// The edge that the current candidate uses (the edges of a trail are in [`Trails`]).
    edge: Option<(u32, u32)>,
}

/// Finds the matches of one clause plan for a row, one per call of [`Matcher::next`].
pub(crate) struct Matcher<'c, 'a, 'q, G: GraphView + 'a> {
    search: Search<'c, 'a, 'q, G>,
    /// The steps being tried.
    frames: Vec<Frame<'a, G>>,
    started: bool,
}

/// What every step of a search needs.
struct Search<'c, 'a, 'q, G> {
    cx: &'c Cx<'a, G>,
    plan: &'c ClausePlan<'q>,
    slots: &'c Slots,
    /// The edges bound so far (relationship uniqueness): `O(1)` to test, add and remove.
    used: HashSet<(u32, u32)>,
    ticker: Ticker,
    /// Counts what each step does, if the statement is explained.
    trace: Option<&'c Trace>,
}

/// Binds `slot` to `value` in `row`, or checks it against an earlier binding: `None` if that
/// differs, otherwise the slot if it was unbound.
fn bind(row: &mut Row, slot: Option<usize>, value: V) -> Option<Option<usize>> {
    let Some(s) = slot else {
        return Some(None);
    };
    match &row[s] {
        Some(existing) => (equal(existing, &value) == Some(true)).then_some(None),
        None => {
            row[s] = Some(value);
            Some(slot)
        }
    }
}

impl<'c, 'a, 'q, G: GraphView> Matcher<'c, 'a, 'q, G> {
    pub(crate) fn new(cx: &'c Cx<'a, G>, plan: &'c ClausePlan<'q>, slots: &'c Slots) -> Self {
        Matcher {
            search: Search {
                cx,
                plan,
                slots,
                used: HashSet::new(),
                ticker: Ticker::new(),
                trace: cx.program.and_then(|program| program.trace.as_deref()),
            },
            frames: Vec::new(),
            started: false,
        }
    }

    /// Binds the next match in `row`, the row of the call before (first a row whose slots of this
    /// clause's new variables are unbound). Without another match it returns `false`, and `row`
    /// is as it was at first.
    pub(crate) fn next(&mut self, row: &mut Row, paths: &mut Vec<u64>) -> Result<bool> {
        let search = &mut self.search;
        if !self.started {
            self.started = true;
            if search.cx.holds(&search.plan.before, row, search.slots)? {
                search.open(0, 0, row, &mut self.frames)?;
            }
        }
        while let Some(step) = self.frames.len().checked_sub(1) {
            let frame = &mut self.frames[step];
            search.undo(frame, row);
            match search.advance(step, frame, row, paths)? {
                None => {
                    self.frames.pop();
                }
                Some(_) if step + 1 == search.plan.steps.len() => return Ok(true),
                Some(node) => search.open(step + 1, node, row, &mut self.frames)?,
            }
        }
        Ok(false)
    }
}

impl<'a, G: GraphView> Search<'_, 'a, '_, G> {
    /// Adds a frame for step `i`, after the step before it reached the node `from`.
    #[inline(never)]
    fn open(&self, i: usize, from: u32, row: &Row, frames: &mut Vec<Frame<'a, G>>) -> Result<()> {
        let view = self.cx.view;
        let candidates = match &self.plan.steps[i] {
            Step::Start { pat, slot, access } => match slot.and_then(|s| row[s].as_ref()) {
                Some(V::Node(n)) => Candidates::Node(Some(*n)),
                // A variable that an OPTIONAL MATCH left null matches nothing.
                Some(V::Null) => Candidates::Node(None),
                Some(other) => {
                    return Err(err(format!(
                        "variable `{}` is a {}, not a node",
                        pat.var.as_deref().unwrap_or(""),
                        other.type_name()
                    )));
                }
                None => match self.start(i, access, row) {
                    None => Candidates::Nodes(view.nodes()),
                    Some(Found::Nodes(nodes)) => Candidates::Found(nodes.into_iter()),
                    Some(Found::Run(nodes)) => Candidates::Run(nodes),
                },
            },
            Step::Expand { rel, rel_slot, .. } => match rel.hops {
                None => {
                    rel.check_edge(*rel_slot, row)?;
                    Candidates::Neighbors(self.neighbors(from, rel)?)
                }
                Some((min, max))
                    if max.is_some_and(|m| m < min) || min > view.edge_count() as u64 =>
                {
                    Candidates::Node(None)
                }
                Some((min, max)) => Candidates::Trails(Trails {
                    min,
                    max,
                    path: Vec::new(),
                    open: Vec::new(),
                    end: Some(from),
                    new: true,
                }),
            },
        };
        frames.push(Frame {
            candidates,
            slots: [None; 2],
            edge: None,
        });
        Ok(())
    }

    /// The nodes to try at step `i`, which `access` finds.
    fn start(&self, i: usize, access: &Access<'_>, row: &Row) -> Option<Found<'a>> {
        let wanted = self.plan.wanted;
        match self.trace {
            None => access.find(self.cx, row, self.slots, wanted),
            Some(trace) => trace.note_choice(self.plan, i, |why| {
                access.choose(self.cx, row, self.slots, wanted, Some(why))
            }),
        }
    }

    /// Counts a candidate of step `i`: a node to start with, or a relationship to follow.
    fn count_candidate(&self, i: usize) {
        if let Some(trace) = self.trace {
            trace.note_tried(self.plan, i);
        }
        self.count();
    }

    /// Counts a candidate node or edge as work of the statement.
    fn count(&self) {
        if let Some(program) = self.cx.program {
            program.work.set(program.work.get() + 1);
        }
    }

    /// The neighbors of `v` in the direction of `rel`.
    fn neighbors(&self, v: u32, rel: &RelPat) -> Result<std::vec::IntoIter<Neighbor>> {
        let view = self.cx.view;
        let neighbors = view.neighbors(v, rel.dir);
        if view.exhausted() {
            // Ends the statement, which starts over on another view.
            return Err(err("too much was read by handles"));
        }
        self.ticker.tick_by(neighbors.len() / 8);
        Ok(neighbors.into_iter())
    }

    /// Unbinds what the current candidate of `frame` bound.
    fn undo(&mut self, frame: &mut Frame<'a, G>, row: &mut Row) {
        for slot in &mut frame.slots {
            if let Some(s) = slot.take() {
                row[s] = None;
            }
        }
        if let Some(edge) = frame.edge.take() {
            self.used.remove(&edge);
        }
    }

    /// Binds the next candidate of step `i` that fits its pattern and conditions; the node it
    /// reaches, or `None` when there is none left.
    fn advance(
        &mut self,
        i: usize,
        frame: &mut Frame<'a, G>,
        row: &mut Row,
        paths: &mut Vec<u64>,
    ) -> Result<Option<u32>> {
        let (rel, rel_slot, pat, slot) = match &self.plan.steps[i] {
            Step::Start { pat, slot, .. } => (None, None, *pat, *slot),
            Step::Expand {
                rel,
                node,
                rel_slot,
                node_slot,
            } => (Some(*rel), *rel_slot, *node, *node_slot),
        };
        loop {
            self.ticker.tick();
            // The next node to try, and the edge to it (those of a trail are used already).
            let (next, edge) = match (&mut frame.candidates, rel) {
                (Candidates::Node(n), _) => (n.take(), None),
                (Candidates::Nodes(nodes), _) => (nodes.next(), None),
                (Candidates::Found(nodes), _) => (nodes.next(), None),
                (Candidates::Run(nodes), _) => {
                    let entry = nodes.next();
                    (entry.map(|e| self.cx.view.indexed(e)), None)
                }
                (Candidates::Neighbors(neighbors), Some(rel)) => {
                    let Some((next, edge)) = neighbors.next() else {
                        return Ok(None);
                    };
                    self.count_candidate(i);
                    if self.used.contains(&edge) || !self.edge_fits(rel, edge, row)? {
                        continue;
                    }
                    let Some(bound) = bind(row, rel_slot, V::Edge(edge.0, edge.1)) else {
                        continue;
                    };
                    frame.slots[0] = bound;
                    (Some(next), Some(edge))
                }
                (Candidates::Trails(trails), Some(rel)) => {
                    let end = self.next_trail(i, trails, rel, row)?;
                    if end.is_some()
                        && let Some(program) = self.cx.program
                        && program.options.max_rows.is_some()
                    {
                        if paths.is_empty() {
                            paths.resize(self.plan.steps.len(), 0);
                        }
                        paths[i] += 1;
                        program
                            .options
                            .check(paths[i], "MATCH variable-length path")?;
                    }
                    // Only a relationship variable needs the trail as a value.
                    if end.is_some() && rel_slot.is_some() {
                        let Some(bound) = bind(row, rel_slot, trails.value()) else {
                            continue;
                        };
                        frame.slots[0] = bound;
                    }
                    (end, None)
                }
                (_, None) => unreachable!("only relationships have neighbors to try"),
            };
            let Some(node) = next else {
                return Ok(None);
            };
            if rel.is_none() {
                self.count_candidate(i);
            } else {
                self.count();
            }
            #[cfg(test)]
            probes::count_tried();
            if self.node_fits(pat, node, row)?
                && let Some(bound) = bind(row, slot, V::Node(node))
            {
                frame.slots[1] = bound;
                if self.cx.holds(&self.plan.after[i], row, self.slots)? {
                    self.used.extend(edge);
                    frame.edge = edge;
                    if let Some(trace) = self.trace {
                        trace.note_row(self.plan, i);
                    }
                    return Ok(Some(node));
                }
            }
            self.undo(frame, row);
        }
    }

    /// Goes on to the next trail of step `i` and returns the node where it ends.
    fn next_trail(
        &mut self,
        i: usize,
        t: &mut Trails,
        rel: &RelPat,
        row: &Row,
    ) -> Result<Option<u32>> {
        if std::mem::take(&mut t.new) && t.min == 0 {
            return Ok(t.end);
        }
        loop {
            self.ticker.tick();
            if let Some(end) = t.end.take() {
                // Go on from the end of the trail, or give up its last edge if it is as long as
                // it may be.
                if t.max.is_none_or(|max| (t.path.len() as u64) < max) {
                    t.open.push(self.neighbors(end, rel)?);
                } else if let Some(edge) = t.path.pop() {
                    self.used.remove(&edge);
                }
            }
            let Some(neighbors) = t.open.last_mut() else {
                return Ok(None);
            };
            let Some((next, edge)) = neighbors.next() else {
                t.open.pop();
                if let Some(edge) = t.path.pop() {
                    self.used.remove(&edge);
                }
                continue;
            };
            self.count_candidate(i);
            if self.used.contains(&edge) || !self.edge_fits(rel, edge, row)? {
                continue;
            }
            t.path.push(edge);
            self.used.insert(edge);
            t.end = Some(next);
            if t.path.len() as u64 >= t.min {
                return Ok(Some(next));
            }
        }
    }

    /// Whether an element with the attributes `attrs` has the properties `props`; `edge` is the
    /// edge if it is one whose property `weight` is its weight.
    fn props_fit(
        &self,
        props: &[(String, Expr)],
        attrs: Option<&Attrs>,
        edge: Option<(u32, u32)>,
        row: &Row,
    ) -> Result<bool> {
        let scope = Scope::new(row, self.slots);
        for (key, expr) in props {
            let want = self.cx.eval(expr, &scope, None)?;
            let fits = match edge {
                Some((tail, head)) if key == WEIGHT => match stored(&want, key)? {
                    None => false,
                    weight => weight_of(&weight)? == self.cx.view.weight(tail, head),
                },
                _ => {
                    let have = attrs.and_then(|m| m.get(key.as_str()));
                    equal(&have.map_or(V::Null, V::from_value), &want) == Some(true)
                }
            };
            if !fits {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn node_fits(&self, pat: &NodePat, v: u32, row: &Row) -> Result<bool> {
        if pat.labels.is_empty() && pat.props.is_empty() {
            return Ok(true);
        }
        let attrs = self.cx.view.node_attrs(v);
        if !pat.labels.iter().all(|l| has_label(attrs, l)) {
            return Ok(false);
        }
        self.props_fit(&pat.props, attrs, None, row)
    }

    fn edge_fits(&self, pat: &RelPat, (tail, head): (u32, u32), row: &Row) -> Result<bool> {
        if pat.types.is_empty() && pat.props.is_empty() {
            return Ok(true);
        }
        let attrs = self.cx.view.edge_attrs(tail, head);
        if !type_fits(pat, attrs) {
            return Ok(false);
        }
        let edge = self.plan.weights.then_some((tail, head));
        self.props_fit(&pat.props, attrs, edge, row)
    }
}

/// Whether a relationship with the attributes `attrs` has one of the types of `pat`.
pub(crate) fn type_fits(pat: &RelPat, attrs: Option<&Attrs>) -> bool {
    pat.types.is_empty()
        || matches!(attrs.and_then(|m| m.get("type")), Some(Value::Str(t)) if pat.types.iter().any(|x| **x == **t))
}

/// Counters of the matcher's work, for tests.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;

    thread_local! {
        pub(crate) static MATERIALIZED: Cell<usize> = const { Cell::new(0) };
        pub(crate) static TRIED: Cell<usize> = const { Cell::new(0) };
        pub(crate) static KEPT: Cell<usize> = const { Cell::new(0) };
    }

    /// Counts the trail edges copied into relationship values.
    pub(crate) fn count_materialized(edges: usize) {
        MATERIALIZED.with(|m| m.set(m.get() + edges));
    }

    /// Counts the candidate nodes that pattern steps try.
    pub(crate) fn count_tried() {
        TRIED.with(|t| t.set(t.get() + 1));
    }

    /// Counts the complete rows kept for `RETURN`.
    pub(crate) fn count_kept() {
        KEPT.with(|k| k.set(k.get() + 1));
    }
}
