//! The pattern matcher of `MATCH`, `OPTIONAL MATCH`, `MERGE` and `EXISTS`: a depth-first search
//! over a [`GraphView`] that binds one clause's patterns in a row, one match after the other.
//!
//! The search keeps its own stack, a [`Frame`] per step of the patterns, because a statement
//! may have any number of steps and the thread's stack may be small.

use std::collections::{HashMap, HashSet};

use super::eval::{Cx, Scope};
use super::exec::{Program, Row};
use super::explain::Trace;
use super::links::{Consecutive, Links, Part, Trail};
use super::lists::List;
use super::seek::{Access, Asked, Choice, Found, Lookup, Seek, neighbors_by_type};
use super::syntax::{BinOp, Expr, NodePat, Pattern, RelPat, Shortest};
use super::update::{WEIGHT, stored, weight_of};
use super::value::{Slots, V, equal, err, has_label};
use super::view::{GraphView, Neighbor, Walk};
use crate::attrs::{Attrs, Value};
use crate::cancel::Ticker;
use crate::error::Result;
use crate::lookup::Nodes;

/// One step of a pattern: the first node, or a relationship and the node after it, with the
/// slots of their variables.
pub(crate) enum Step<'q> {
    Start {
        pat: &'q NodePat,
        slot: Option<usize>,
        /// How to find the node if it is not bound (empty until the clause is planned).
        access: Access<'q>,
        /// Whether evaluating its properties is sure to raise no error.
        sure: bool,
    },
    Expand {
        rel: &'q RelPat,
        node: &'q NodePat,
        rel_slot: Option<usize>,
        node_slot: Option<usize>,
        /// Whether only the shortest trails match, or the first of them.
        shortest: Option<Shortest>,
        /// Whether evaluating the properties of the relationship is sure to raise no error, and those of the
        /// node. If both are, a relationship or an end that the row holds is looked up, instead of
        /// compared with every neighbor.
        rel_sure: bool,
        node_sure: bool,
        /// How a shortest path to an end that does not fit is left alone, if that can be.
        end_first: Option<EndFirst>,
        /// The conditions that name the types of the relationship.
        types: Vec<Lookup<'q>>,
    },
}

impl<'q> Step<'q> {
    /// The first node of a pattern, before the clause is planned.
    pub(crate) fn start(pat: &'q NodePat, slot: Option<usize>) -> Self {
        Step::Start {
            pat,
            slot,
            access: Access::default(),
            sure: false,
        }
    }

    /// A relationship and the node after it, likewise.
    pub(crate) fn expand(
        rel: &'q RelPat,
        node: &'q NodePat,
        [rel_slot, node_slot]: [Option<usize>; 2],
        shortest: Option<Shortest>,
    ) -> Self {
        Step::Expand {
            rel,
            node,
            rel_slot,
            node_slot,
            shortest,
            rel_sure: false,
            node_sure: false,
            end_first: None,
            types: Vec::new(),
        }
    }
}

/// The end of a shortest path is checked before the path is put together.
#[derive(Clone, Copy)]
pub(crate) struct EndFirst {
    /// How many of the conditions of the step are checked then: they read nothing of the path.
    pub(crate) conditions: usize,
    /// Whether the clause has no other relationship, with which the path could share an edge.
    pub(crate) alone: bool,
}

/// The variable of a whole pattern: the slot of the path along the steps from `first` to `last`.
pub(crate) struct NamedPath {
    pub(crate) first: usize,
    pub(crate) last: usize,
    pub(crate) slot: usize,
}

impl NamedPath {
    /// The variable of `pattern`, whose first step is `first`, if it has the slot `slot`.
    pub(crate) fn of(slot: Option<usize>, first: usize, pattern: &Pattern) -> Option<Self> {
        let last = first + pattern.steps.len();
        slot.map(|slot| NamedPath { first, last, slot })
    }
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
    pub(crate) paths: Vec<NamedPath>,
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
    /// The named path that step `i` belongs to.
    pub(crate) fn path_at(&self, i: usize) -> Option<&NamedPath> {
        self.paths.iter().find(|p| (p.first..=p.last).contains(&i))
    }

    /// Adds the indexes that the lookups of the clause can use.
    pub(crate) fn kinds(&self, out: &mut Asked) {
        let wanted = self.wanted.filter(|_| !out.all);
        for step in &self.steps {
            match step {
                Step::Start { access, .. } => access.kinds(wanted, out),
                Step::Expand { rel, types, .. } => {
                    out.typed |= !rel.types.is_empty() || !types.is_empty();
                }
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

    /// The same if no lookup pays off at step `i`, where relationships could have been found by their
    /// types.
    fn traverses_all_then(&self, i: usize, access: &Access<'_>) -> bool {
        i == 0
            && self.wanted.is_none()
            && access.has_only_relationships()
            && matches!(self.steps.get(1), Some(Step::Expand { .. }))
    }
}

/// The trails of a variable-length relationship from one node (no edge twice, none bound
/// elsewhere in the clause), depth first. The bounds stay 64-bit: a trail uses each edge at most
/// once, so a minimum above the number of edges matches nothing and a larger maximum changes
/// nothing.
struct Trails<'a> {
    min: u64,
    max: Option<u64>,
    /// The trail given last. Its edges are in `Matcher::used` too, so that testing an edge
    /// against both the trail and the rest of the clause is `O(1)`, and the steps after this
    /// one see them without a copy.
    path: Vec<(u32, u32)>,
    /// The neighbors still to try from the nodes on the trail.
    open: Vec<Walk<'a>>,
    /// Where the trail given last ends, until the search goes on from it.
    end: Option<u32>,
    /// Whether the search has not begun: the first trail is the empty one.
    new: bool,
}

/// The shortest paths from one node to the others, or to one of them: breadth first, so that the
/// nodes come in the order of their distance. A shortest path visits no node and so no edge twice.
struct ShortestPaths {
    min: u64,
    max: Option<u64>,
    which: Shortest,
    /// The only end that is wanted.
    target: Option<u32>,
    reached: HashMap<u32, Reached>,
    /// The nodes at the distance `level`, in the order in which they were found.
    frontier: Vec<u32>,
    level: u64,
    /// How many nodes of the frontier had their turn as an end.
    tried: usize,
    /// The way back from the current end to the start: each node, and which of its edges to take.
    back: Vec<(u32, usize)>,
    /// The edges of the path given last, from the start, if `needed`. They are in `Matcher::used`
    /// too, unless the path is `alone`.
    path: Vec<(u32, u32)>,
    links: Consecutive,
    needed: bool,
    alone: bool,
    /// How many conditions are checked, with the end itself, before a path to it is put together.
    first: Option<usize>,
}

/// How the shortest paths reach a node.
struct Reached {
    level: u64,
    /// The last edges, each with the node before it: only the first one for `shortestPath`.
    from: Vec<Neighbor>,
}

impl ShortestPaths {
    fn new(from: u32, hops: (u64, Option<u64>), which: Shortest, target: Option<u32>) -> Self {
        let start = Reached {
            level: 0,
            from: Vec::new(),
        };
        ShortestPaths {
            min: hops.0,
            max: hops.1,
            which,
            target,
            reached: HashMap::from([(from, start)]),
            frontier: vec![from],
            level: 0,
            tried: 0,
            back: Vec::new(),
            path: Vec::new(),
            links: Consecutive::default(),
            needed: true,
            alone: false,
            first: None,
        }
    }

    /// The path given last, behind `before`.
    fn links(&mut self, before: &Links) -> Links {
        let back = self.back.iter().rev();
        let hops: Vec<_> = back
            .map(|&(node, choice)| (node, self.reached[&node].from[choice].1))
            .collect();
        self.links.next(before, &hops)
    }

    /// Goes on to the next path to the current end; `false` without one.
    fn turn(&mut self) -> bool {
        while let Some((node, choice)) = self.back.pop() {
            if choice + 1 < self.reached[&node].from.len() {
                self.back.push((node, choice + 1));
                self.complete();
                return true;
            }
        }
        false
    }

    /// Completes the way back with the first edge of every further node.
    fn complete(&mut self) {
        while let Some(&(node, choice)) = self.back.last() {
            let before = self.reached[&node].from[choice].0;
            if self.reached[&before].level == 0 {
                break;
            }
            self.back.push((before, 0));
        }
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
    Neighbors(Walk<'a>),
    Trails(Trails<'a>),
    Shortest(ShortestPaths),
}

/// A step of the search: its candidates, and what the current one binds.
struct Frame<'a, G: GraphView + 'a> {
    candidates: Candidates<'a, G>,
    /// The slots that the current candidate bound.
    slots: [Option<usize>; 3],
    /// The node that the current candidate reached.
    node: u32,
    /// The edge that the current candidate uses (those of a trail are with the candidates).
    edge: Option<(u32, u32)>,
    /// Whether a path or a list takes the relationships of the step. The others are not linked.
    linked: bool,
    /// The relationships of the path before the step, and with those of the current candidate.
    before: Links,
    links: Links,
}

impl<'a, G: GraphView + 'a> Frame<'a, G> {
    /// The edges of the trail given last.
    fn trail(&self) -> &[(u32, u32)] {
        match &self.candidates {
            Candidates::Trails(trails) => &trails.path,
            Candidates::Shortest(paths) => &paths.path,
            _ => &[],
        }
    }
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
    /// By step, whether its pattern is searched without an index of types that would spare it much
    /// ([`Access::lacks_types`]). Empty if none is.
    untyped: Vec<bool>,
    ticker: Ticker,
    /// Counts what each step does, if the statement is explained.
    trace: Option<&'c Trace>,
}

/// Binds `slot` to `value` in `row`, or checks it against an earlier binding: `None` if that
/// differs, otherwise the slot if it was unbound.
pub(super) fn bind(row: &mut Row, slot: Option<usize>, value: V) -> Option<Option<usize>> {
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
                untyped: Vec::new(),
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
            let (before, current) = self.frames.split_at_mut(step);
            let frame = &mut current[0];
            search.undo(frame, row);
            match search.advance(before, frame, row, paths)? {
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
    fn open(
        &mut self,
        i: usize,
        from: u32,
        row: &Row,
        frames: &mut Vec<Frame<'a, G>>,
    ) -> Result<()> {
        self.check()?;
        let view = self.cx.view;
        let untyped = match &self.plan.steps[i] {
            Step::Start { access, .. } => access.lacks_types(view),
            Step::Expand { .. } => self.is_untyped(i - 1),
        };
        if untyped || !self.untyped.is_empty() {
            self.untyped.resize(self.plan.steps.len(), false);
            self.untyped[i] = untyped;
        }
        let candidates = match &self.plan.steps[i] {
            Step::Expand {
                rel,
                rel_slot,
                node_slot,
                shortest,
                rel_sure: true,
                node_sure: true,
                ..
            } if ends_at_null(
                row,
                [*rel_slot, *node_slot],
                rel.hops.is_none() && shortest.is_none() || !self.limited(),
            ) =>
            {
                Candidates::Node(None)
            }
            Step::Start {
                pat, slot, access, ..
            } => match slot.and_then(|s| row[s].as_ref()) {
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
            Step::Expand {
                rel,
                rel_slot,
                node_slot,
                shortest: Some(shortest),
                end_first,
                ..
            } => {
                if rel.hops.is_none() {
                    rel.check_edge(*rel_slot, row)?;
                }
                let target = match node_slot.and_then(|s| row[s].as_ref()) {
                    None => Some(None),
                    Some(V::Node(n)) => Some(Some(*n)),
                    Some(_) => None,
                };
                let hops = rel.hops.unwrap_or((1, Some(1)));
                let paths = target.map(|end| {
                    let mut paths = ShortestPaths::new(from, hops, *shortest, end);
                    if let Some(end_first) = end_first {
                        self.check_end_first(i, *end_first, *rel_slot, row, &mut paths);
                    }
                    paths
                });
                paths.map_or(Candidates::Node(None), Candidates::Shortest)
            }
            Step::Expand {
                rel,
                rel_slot,
                node_slot,
                rel_sure,
                node_sure,
                ..
            } => match rel.hops {
                None => {
                    rel.check_edge(*rel_slot, row)?;
                    let direct = *rel_sure && *node_sure;
                    #[cfg(test)]
                    let direct = direct && !super::seek::probes::SCAN.get();
                    let held = |slot: &Option<usize>| slot.and_then(|s| row[s].as_ref());
                    let one = match (held(rel_slot), held(node_slot)) {
                        _ if !direct => None,
                        (Some(&V::Edge(a, b)), _) => {
                            let end = if from == a { b } else { a };
                            Some((end, Some((a, b))))
                        }
                        (None, Some(&V::Node(end))) => Some((end, None)),
                        _ => None,
                    };
                    Candidates::Neighbors(match one {
                        Some((end, only)) => self.between(from, end, only, rel)?,
                        None => self.neighbors(i, from, rel, row)?,
                    })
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
        let in_path = self.plan.path_at(i).is_some();
        let before = match frames.last() {
            Some(frame) if in_path && matches!(self.plan.steps[i], Step::Expand { .. }) => {
                frame.links.clone()
            }
            _ => Links::default(),
        };
        let is_list = |step: &Step<'_>| matches!(step, Step::Expand { rel, rel_slot, .. } if rel.hops.is_some() && rel_slot.is_some());
        frames.push(Frame {
            candidates,
            slots: [None; 3],
            node: 0,
            edge: None,
            linked: in_path || is_list(&self.plan.steps[i]),
            links: before.clone(),
            before,
        });
        Ok(())
    }

    /// Whether the statement runs with `max_rows`, which counts every trail and every path.
    fn limited(&self) -> bool {
        let program = self.cx.program;
        program.is_some_and(|p| p.options.max_rows.is_some())
    }

    /// Lets `paths` of step `i` ask for the end first, where that changes neither what is found nor
    /// what `max_rows` counts.
    fn check_end_first(
        &self,
        i: usize,
        EndFirst { conditions, alone }: EndFirst,
        rel_slot: Option<usize>,
        row: &Row,
        paths: &mut ShortestPaths,
    ) {
        #[cfg(test)]
        if super::seek::probes::SCAN.get() {
            return;
        }
        // (Every path counts for `max_rows`, but not one that shares an edge.)
        if rel_slot.is_some_and(|s| row[s].is_some())
            || self.limited() && !(alone && paths.which == Shortest::One)
        {
            return;
        }
        paths.first = Some(conditions);
        paths.alone = alone;
        paths.needed = !alone || rel_slot.is_some() || self.plan.path_at(i).is_some();
    }

    /// The nodes to try at step `i`, which `access` finds.
    fn start(&self, i: usize, access: &Access<'_>, row: &Row) -> Option<Found<'a>> {
        let find = |why: Option<&mut Choice>| {
            access.choose(Seek {
                cx: self.cx,
                row,
                slots: self.slots,
                wanted: self.plan.wanted,
                why,
            })
        };
        let found = match self.trace {
            None => find(None),
            Some(trace) => trace.note_choice(self.plan, i, |why| find(Some(why))),
        };
        if found.is_none() && self.plan.traverses_all_then(i, access) {
            self.cx.view.give_up();
        }
        found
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

    /// What [`Search::neighbors`] gives for `v`, but only the edges to `end`, or of those only
    /// `only`.
    fn between(
        &self,
        v: u32,
        end: u32,
        only: Option<(u32, u32)>,
        rel: &RelPat,
    ) -> Result<Walk<'a>> {
        let edges = self.cx.view.between(v, end, rel.dir).into_iter().flatten();
        let edges = edges.filter(|e| only.is_none_or(|o| o == *e));
        let edges: Vec<Neighbor> = edges.map(|e| (end, e)).collect();
        self.check()?;
        Ok(Box::new(edges.into_iter()))
    }

    /// Ends the statement if it has read too much without an index, to start over on another view, or if it has done
    /// all the work that it may.
    fn check(&self) -> Result<()> {
        if self.cx.program.is_some_and(Program::is_spent) {
            return Err(err("this takes more work than allowed"));
        }
        match self.cx.view.exhausted() {
            None => Ok(()),
            Some(lack) => Err(err(format!("too much was read without {lack:?}"))),
        }
    }

    fn is_untyped(&self, i: usize) -> bool {
        self.untyped.get(i) == Some(&true)
    }

    /// The neighbors of `v` in the direction of `rel`, the relationship of step `i`.
    fn neighbors(&self, i: usize, v: u32, rel: &RelPat, row: &Row) -> Result<Walk<'a>> {
        let types = match &self.plan.steps[i] {
            Step::Expand { types, .. } => &types[..],
            Step::Start { .. } => &[],
        };
        let scope = Scope::new(row, self.slots);
        let few = neighbors_by_type(self.cx, v, rel, types, &scope, self.is_untyped(i));
        if let Some(trace) = self.trace {
            trace.note_neighbors(self.plan, i, few.as_ref().map(|(_, by)| *by));
        }
        let neighbors = match few {
            Some((few, _)) => Box::new(few.into_iter()),
            None => self.cx.view.walk(v, rel.dir),
        };
        self.check()?;
        Ok(neighbors)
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

    /// Binds the next candidate of the step after `before` that fits its pattern and conditions; the
    /// node it reaches, or `None` when there is none left.
    fn advance(
        &mut self,
        before: &[Frame<'a, G>],
        frame: &mut Frame<'a, G>,
        row: &mut Row,
        paths: &mut Vec<u64>,
    ) -> Result<Option<u32>> {
        let i = before.len();
        let (rel, rel_slot, pat, slot) = match &self.plan.steps[i] {
            Step::Start { pat, slot, .. } => (None, None, *pat, *slot),
            Step::Expand {
                rel,
                node,
                rel_slot,
                node_slot,
                ..
            } => (Some(*rel), *rel_slot, *node, *node_slot),
        };
        // How many conditions the next node has passed, if it was checked before.
        let mut checked = None;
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
                (Candidates::Trails(_) | Candidates::Shortest(_), Some(rel)) => {
                    let end = match &mut frame.candidates {
                        Candidates::Trails(trails) => {
                            let links = frame.linked.then_some(&mut frame.links);
                            self.next_trail(i, trails, links, rel, row)?
                        }
                        Candidates::Shortest(s) => {
                            checked = s.first;
                            let end = self.next_shortest(i, s, rel, row, paths)?;
                            if end.is_some() && frame.linked {
                                frame.links = s.links(&frame.before);
                            }
                            end
                        }
                        _ => None,
                    };
                    if end.is_some() && checked.is_none() {
                        self.count_path(i, paths)?;
                    }
                    if end.is_some() && rel_slot.is_some() {
                        let value = match (rel.hops, frame.trail()) {
                            (None, &[(tail, head)]) => V::Edge(tail, head),
                            _ => {
                                let from = frame.before.len();
                                V::List(List::Trail(Part::new(frame.links.clone(), from)))
                            }
                        };
                        let Some(bound) = bind(row, rel_slot, value) else {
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
                if self.is_untyped(i) {
                    self.cx.view.note_untyped(1);
                    self.check()?;
                }
            } else {
                self.count();
            }
            #[cfg(test)]
            probes::count_tried();
            if (checked.is_some() || self.node_fits(pat, node, row)?)
                && let Some(bound) = bind(row, slot, V::Node(node))
            {
                frame.slots[1] = bound;
                frame.node = node;
                if let Some(edge) = edge
                    && frame.linked
                {
                    frame.links = frame.before.clone();
                    frame.links.push(node, edge);
                }
                if let Some(path) = self.plan.path_at(i).filter(|p| p.last == i) {
                    row[path.slot] = Some(V::Path(Trail {
                        start: before.get(path.first).unwrap_or(frame).node,
                        links: frame.links.clone(),
                    }));
                    frame.slots[2] = Some(path.slot);
                }
                let conditions = &self.plan.after[i][checked.unwrap_or(0)..];
                if self.cx.holds(conditions, row, self.slots)? {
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

    /// Counts a path of step `i` for `max_rows`.
    fn count_path(&self, i: usize, paths: &mut Vec<u64>) -> Result<()> {
        if let Some(program) = self.cx.program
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
        Ok(())
    }

    /// Whether the node `end` fits step `i` and the first `conditions` of its conditions.
    fn end_fits(&self, i: usize, end: u32, conditions: usize, row: &mut Row) -> Result<bool> {
        let Step::Expand {
            node, node_slot, ..
        } = &self.plan.steps[i]
        else {
            return Ok(false);
        };
        if !self.node_fits(node, end, row)? {
            return Ok(false);
        }
        let Some(bound) = bind(row, *node_slot, V::Node(end)) else {
            return Ok(false);
        };
        let holds = self
            .cx
            .holds(&self.plan.after[i][..conditions], row, self.slots);
        if let Some(slot) = bound {
            row[slot] = None;
        }
        holds
    }

    /// Goes on to the next trail of step `i`, with `links` if they are wanted, and returns the node
    /// where it ends.
    fn next_trail(
        &mut self,
        i: usize,
        t: &mut Trails<'a>,
        mut links: Option<&mut Links>,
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
                    t.open.push(self.neighbors(i, end, rel, row)?);
                } else {
                    self.shorten(t, links.as_deref_mut());
                }
            }
            let Some(neighbors) = t.open.last_mut() else {
                return Ok(None);
            };
            let Some((next, edge)) = neighbors.next() else {
                t.open.pop();
                self.shorten(t, links.as_deref_mut());
                continue;
            };
            self.count_candidate(i);
            if self.used.contains(&edge) || !self.edge_fits(rel, edge, row)? {
                continue;
            }
            t.path.push(edge);
            self.used.insert(edge);
            if let Some(links) = links.as_deref_mut() {
                links.push(next, edge);
            }
            t.end = Some(next);
            if t.path.len() as u64 >= t.min {
                return Ok(Some(next));
            }
        }
    }

    /// Takes back the last relationship of a trail, if it has one.
    fn shorten(&mut self, t: &mut Trails<'a>, links: Option<&mut Links>) {
        if let Some(edge) = t.path.pop() {
            self.used.remove(&edge);
            if let Some(links) = links {
                links.pop();
            }
        }
    }

    /// Goes on to the next shortest path that shares no edge with the rest of the clause and returns
    /// the node where it ends. (The search itself does not look at the rest, so that what the
    /// shortest path is does not depend on the order of the patterns.)
    fn next_shortest(
        &mut self,
        i: usize,
        s: &mut ShortestPaths,
        rel: &RelPat,
        row: &mut Row,
        paths: &mut Vec<u64>,
    ) -> Result<Option<u32>> {
        for edge in s.path.drain(..) {
            self.used.remove(&edge);
        }
        let mut found = s.turn();
        loop {
            self.ticker.tick();
            if found && !s.needed {
                return Ok(Some(s.frontier[s.tried - 1]));
            }
            if found {
                let edges = s.back.iter().rev();
                let edges = edges.map(|(node, choice)| s.reached[node].from[*choice].1);
                s.path.extend(edges);
                self.ticker.tick_by(s.path.len() / 8);
                #[cfg(test)]
                probes::count_materialized(s.path.len());
                if s.alone {
                    return Ok(Some(s.frontier[s.tried - 1]));
                }
                if !s.path.iter().any(|edge| self.used.contains(edge)) {
                    self.used.extend(&s.path);
                    return Ok(Some(s.frontier[s.tried - 1]));
                }
                s.path.clear();
                found = s.turn();
                continue;
            }
            let Some(&end) = s.frontier.get(s.tried) else {
                if s.frontier.is_empty()
                    || s.max.is_some_and(|max| s.level >= max)
                    || s.target.is_some_and(|t| s.reached.contains_key(&t))
                {
                    return Ok(None);
                }
                self.next_level(i, s, rel, row)?;
                continue;
            };
            s.tried += 1;
            if s.level < s.min || s.target.is_some_and(|t| t != end) {
                continue;
            }
            if let Some(conditions) = s.first {
                self.count_path(i, paths)?;
                if !self.end_fits(i, end, conditions, row)? {
                    self.count();
                    #[cfg(test)]
                    probes::count_tried();
                    continue;
                }
            }
            // (Of several paths to one node, each is found.)
            if s.level > 0 && (s.needed || s.which == Shortest::All) {
                s.back.push((end, 0));
                s.complete();
            }
            found = true;
        }
    }

    /// Replaces the frontier by the nodes that are one edge further from the start.
    fn next_level(&self, i: usize, s: &mut ShortestPaths, rel: &RelPat, row: &Row) -> Result<()> {
        s.level += 1;
        s.tried = 0;
        for from in std::mem::take(&mut s.frontier) {
            for (next, edge) in self.neighbors(i, from, rel, row)? {
                self.ticker.tick();
                self.count_candidate(i);
                let known = s.reached.get(&next);
                let wanted = known.is_none_or(|r| r.level == s.level && s.which == Shortest::All);
                if !wanted || !self.edge_fits(rel, edge, row)? {
                    continue;
                }
                let reached = s.reached.entry(next).or_insert_with(|| {
                    s.frontier.push(next);
                    Reached {
                        level: s.level,
                        from: Vec::new(),
                    }
                });
                reached.from.push((from, edge));
            }
        }
        Ok(())
    }

    fn node_fits(&self, pat: &NodePat, v: u32, row: &Row) -> Result<bool> {
        self.cx.node_fits(pat, v, row, self.slots)
    }

    fn edge_fits(&self, pat: &RelPat, edge: (u32, u32), row: &Row) -> Result<bool> {
        self.cx
            .edge_fits(pat, edge, row, self.slots, self.plan.weights)
    }
}

impl<G: GraphView> Cx<'_, G> {
    /// Whether an element with the attributes `attrs` has the properties `props`; `edge` is the
    /// edge if it is one whose property `weight` is its weight.
    fn props_fit(
        &self,
        props: &[(String, Expr)],
        attrs: Option<&Attrs>,
        edge: Option<(u32, u32)>,
        row: &Row,
        slots: &Slots,
    ) -> Result<bool> {
        let scope = Scope::new(row, slots);
        for (key, expr) in props {
            let want = self.eval(expr, &scope, None)?;
            let fits = match edge {
                Some((tail, head)) if key == WEIGHT => match stored(&want, key)? {
                    None => false,
                    weight => weight_of(&weight)? == self.view.weight(tail, head),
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

    pub(super) fn node_fits(
        &self,
        pat: &NodePat,
        v: u32,
        row: &Row,
        slots: &Slots,
    ) -> Result<bool> {
        if pat.labels.is_empty() && pat.props.is_empty() {
            return Ok(true);
        }
        let attrs = self.view.node_attrs(v);
        if !pat.labels.iter().all(|l| has_label(attrs, l)) {
            return Ok(false);
        }
        self.props_fit(&pat.props, attrs, None, row, slots)
    }

    pub(super) fn edge_fits(
        &self,
        pat: &RelPat,
        (tail, head): (u32, u32),
        row: &Row,
        slots: &Slots,
        weights: bool,
    ) -> Result<bool> {
        if pat.types.is_empty() && pat.props.is_empty() {
            return Ok(true);
        }
        let attrs = self.view.edge_attrs(tail, head);
        if !type_fits(pat, attrs) {
            return Ok(false);
        }
        let edge = weights.then_some((tail, head));
        self.props_fit(&pat.props, attrs, edge, row, slots)
    }
}

/// Whether a relationship with the attributes `attrs` has one of the types of `pat`.
pub(crate) fn type_fits(pat: &RelPat, attrs: Option<&Attrs>) -> bool {
    pat.types.is_empty()
        || matches!(attrs.and_then(|m| m.get("type")), Some(Value::Str(t)) if pat.types.iter().any(|x| **x == **t))
}

/// Whether a step whose relationship and node have these `slots` ends at the null of an `OPTIONAL MATCH`,
/// which no candidate equals. Only if there is `nothing_to_check` can that be said without a look at the
/// candidates: no condition that can raise an error, and no trails that `max_rows` counts.
pub(crate) fn ends_at_null(row: &Row, slots: [Option<usize>; 2], nothing_to_check: bool) -> bool {
    #[cfg(test)]
    if super::seek::probes::SCAN.get() {
        return false;
    }
    let mut slots = slots.into_iter().flatten();
    nothing_to_check && slots.any(|s| matches!(row[s], Some(V::Null)))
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
