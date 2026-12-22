//! The pattern matcher of `MATCH`, `OPTIONAL MATCH`, `MERGE` and `EXISTS`: a depth-first search
//! over a [`GraphView`] that binds one clause's patterns in a row and hands every complete
//! binding to a continuation.

use std::collections::{HashMap, HashSet};

use super::eval::{Cx, Scope};
use super::exec::Row;
use super::syntax::{Expr, NodePat, RelPat};
use super::value::{V, equal, err, labels, truth};
use super::view::GraphView;
use crate::attrs::Value;
use crate::error::Result;

/// Whether the rows already produced are all that is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Stop,
}

/// One step of a pattern: the first node, or a relationship and the node after it, with the
/// slots of their variables.
pub(crate) enum Step<'q> {
    Start {
        pat: &'q NodePat,
        slot: Option<usize>,
    },
    Expand {
        rel: &'q RelPat,
        node: &'q NodePat,
        rel_slot: Option<usize>,
        node_slot: Option<usize>,
    },
}

/// The plan of one clause's patterns: steps in order and the `WHERE` conjuncts to check once
/// the variables bound by step `i` are known (`before`: before the first step).
pub(crate) struct ClausePlan<'q> {
    pub(crate) steps: Vec<Step<'q>>,
    pub(crate) before: Vec<&'q Expr>,
    pub(crate) after: Vec<Vec<&'q Expr>>,
}

/// A depth-first search frame: a node, its neighbors and edges, and the next one to try.
type Frame = (u32, Vec<(u32, (u32, u32))>, usize);

/// Finds the bindings of one clause plan for a row. Every complete binding goes to `emit`, which
/// may continue with later clauses (so only complete rows are ever kept) and may stop the
/// search.
pub(crate) struct Matcher<'c, 'a, 'q, G, F> {
    cx: &'c Cx<'a, G>,
    plan: &'c ClausePlan<'q>,
    slots: &'c HashMap<String, usize>,
    /// The edges bound so far, those of a variable-length trail being extended included
    /// (relationship uniqueness): `O(1)` to test, add and remove.
    used: HashSet<(u32, u32)>,
    emit: F,
}

impl<'c, 'a, 'q, G, F> Matcher<'c, 'a, 'q, G, F>
where
    G: GraphView,
    F: FnMut(&mut Row) -> Result<Flow>,
{
    pub(crate) fn new(
        cx: &'c Cx<'a, G>,
        plan: &'c ClausePlan<'q>,
        slots: &'c HashMap<String, usize>,
        emit: F,
    ) -> Self {
        Matcher {
            cx,
            plan,
            slots,
            used: HashSet::new(),
            emit,
        }
    }

    /// Matches the clause on `row` (whose slots of this clause's new variables are unbound);
    /// `row` is restored afterwards.
    pub(crate) fn run(&mut self, row: &mut Row) -> Result<Flow> {
        if !self.holds(&self.plan.before, row)? {
            return Ok(Flow::Continue);
        }
        self.step(0, 0, row)
    }

    fn holds(&self, conditions: &[&Expr], row: &Row) -> Result<bool> {
        let scope = Scope::new(row, self.slots);
        for c in conditions {
            if truth(&self.cx.eval(c, &scope, None)?, "WHERE")? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn props_fit(
        &self,
        props: &[(String, Expr)],
        attrs: Option<&crate::attrs::Attrs>,
        row: &Row,
    ) -> Result<bool> {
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

    fn node_fits(&self, pat: &NodePat, v: u32, row: &Row) -> Result<bool> {
        let attrs = self.cx.view.node_attrs(v);
        if !pat.labels.is_empty() {
            let have = labels(attrs);
            if !pat.labels.iter().all(|l| have.iter().any(|h| **h == **l)) {
                return Ok(false);
            }
        }
        self.props_fit(&pat.props, attrs, row)
    }

    fn edge_fits(&self, pat: &RelPat, tail: u32, head: u32, row: &Row) -> Result<bool> {
        let attrs = self.cx.view.edge_attrs(tail, head);
        if !pat.types.is_empty() {
            let ok = matches!(attrs.and_then(|m| m.get("type")), Some(Value::Str(t)) if pat.types.iter().any(|x| **x == **t));
            if !ok {
                return Ok(false);
            }
        }
        self.props_fit(&pat.props, attrs, row)
    }

    /// Binds `slot` to `value` in `row`, or checks it against an earlier binding.
    fn bind(row: &mut Row, slot: Option<usize>, value: V) -> Option<Option<V>> {
        let Some(s) = slot else {
            return Some(None);
        };
        match &row[s] {
            Some(existing) => {
                (equal(existing, &value) == Some(true)).then_some(Some(existing.clone()))
            }
            None => {
                row[s] = Some(value);
                Some(None)
            }
        }
    }

    /// Continues the clause on `row` at step `i` (`cur` is the node the previous step reached);
    /// past the last step, the binding is complete.
    fn step(&mut self, i: usize, cur: u32, row: &mut Row) -> Result<Flow> {
        let plan = self.plan;
        if i == plan.steps.len() {
            return (self.emit)(row);
        }
        match &plan.steps[i] {
            Step::Start { pat, slot } => {
                let slot = *slot;
                match slot.and_then(|s| row[s].clone()) {
                    Some(V::Node(n)) => self.try_node(i, pat, slot, n, row),
                    // A variable that an OPTIONAL MATCH left null matches nothing.
                    Some(V::Null) => Ok(Flow::Continue),
                    Some(other) => Err(err(format!(
                        "variable `{}` is a {}, not a node",
                        pat.var.as_deref().unwrap_or(""),
                        other.type_name()
                    ))),
                    None => {
                        let view = self.cx.view;
                        for v in view.nodes() {
                            if self.try_node(i, pat, slot, v, row)? == Flow::Stop {
                                return Ok(Flow::Stop);
                            }
                        }
                        Ok(Flow::Continue)
                    }
                }
            }
            Step::Expand {
                rel,
                node,
                rel_slot,
                node_slot,
            } => match rel.hops {
                None => {
                    for (next, (tail, head)) in self.cx.view.neighbors(cur, rel.dir) {
                        if self.used.contains(&(tail, head))
                            || !self.edge_fits(rel, tail, head, row)?
                        {
                            continue;
                        }
                        let Some(previous) = Self::bind(row, *rel_slot, V::Edge(tail, head)) else {
                            continue;
                        };
                        self.used.insert((tail, head));
                        let outcome = self.try_node(i, node, *node_slot, next, row);
                        self.used.remove(&(tail, head));
                        if let (Some(s), None) = (*rel_slot, previous) {
                            row[s] = None;
                        }
                        if outcome? == Flow::Stop {
                            return Ok(Flow::Stop);
                        }
                    }
                    Ok(Flow::Continue)
                }
                Some((min, max)) => {
                    self.expand_variable(i, rel, node, *rel_slot, *node_slot, cur, min, max, row)
                }
            },
        }
    }

    /// Checks node `v` against the pattern, binds it, checks the conditions of step `i` and
    /// continues with the next step.
    fn try_node(
        &mut self,
        i: usize,
        pat: &NodePat,
        slot: Option<usize>,
        v: u32,
        row: &mut Row,
    ) -> Result<Flow> {
        #[cfg(test)]
        probes::count_tried();
        if !self.node_fits(pat, v, row)? {
            return Ok(Flow::Continue);
        }
        let Some(previous) = Self::bind(row, slot, V::Node(v)) else {
            return Ok(Flow::Continue);
        };
        let plan = self.plan;
        let outcome = if self.holds(&plan.after[i], row)? {
            self.step(i + 1, v, row)
        } else {
            Ok(Flow::Continue)
        };
        if let (Some(s), None) = (slot, previous) {
            row[s] = None;
        }
        outcome
    }

    /// Trails of `min..=max` edges from `start` (no edge twice, none bound elsewhere in the
    /// clause), depth first with an explicit stack. The bounds stay 64-bit: a trail uses each
    /// edge at most once, so a minimum above the number of edges matches nothing and a larger
    /// maximum changes nothing.
    #[allow(clippy::too_many_arguments)]
    fn expand_variable(
        &mut self,
        i: usize,
        rel: &RelPat,
        pat: &NodePat,
        rel_slot: Option<usize>,
        node_slot: Option<usize>,
        start: u32,
        min: u64,
        max: Option<u64>,
        row: &mut Row,
    ) -> Result<Flow> {
        if min > self.cx.view.edge_count() as u64 {
            return Ok(Flow::Continue);
        }
        // (node, its neighbors, next neighbor to try)
        let mut stack: Vec<Frame> = Vec::new();
        // The trail being extended. Its edges are in `self.used` too while they are on it, so
        // that testing an edge against both the trail and the rest of the clause is `O(1)`, and
        // the steps after this one see them without a copy.
        let mut path: Vec<(u32, u32)> = Vec::new();
        let visit = |me: &mut Self, path: &[(u32, u32)], end: u32, row: &mut Row| -> Result<Flow> {
            // Only a relationship variable needs the trail as a value.
            let previous = match rel_slot {
                Some(_) => {
                    #[cfg(test)]
                    probes::count_materialized(path.len());
                    let edges = V::List(path.iter().map(|&(a, b)| V::Edge(a, b)).collect());
                    let Some(previous) = Self::bind(row, rel_slot, edges) else {
                        return Ok(Flow::Continue);
                    };
                    previous
                }
                None => None,
            };
            let outcome = me.try_node(i, pat, node_slot, end, row);
            if let (Some(s), None) = (rel_slot, previous) {
                row[s] = None;
            }
            outcome
        };
        if min == 0 && visit(self, &path, start, row)? == Flow::Stop {
            return Ok(Flow::Stop);
        }
        if max == Some(0) {
            return Ok(Flow::Continue);
        }
        stack.push((start, self.cx.view.neighbors(start, rel.dir), 0));
        while let Some(top) = stack.last_mut() {
            let (_, ref neighbors, ref mut k) = *top;
            if *k == neighbors.len() {
                stack.pop();
                if let Some(edge) = path.pop() {
                    self.used.remove(&edge);
                }
                continue;
            }
            let (next, edge) = neighbors[*k];
            *k += 1;
            if self.used.contains(&edge) || !self.edge_fits(rel, edge.0, edge.1, row)? {
                continue;
            }
            path.push(edge);
            self.used.insert(edge);
            let len = path.len() as u64;
            if len >= min && visit(self, &path, next, row)? == Flow::Stop {
                // Every row wanted is found: leave the clause's edges as they were.
                for edge in &path {
                    self.used.remove(edge);
                }
                return Ok(Flow::Stop);
            }
            if max.is_none_or(|m| len < m) {
                let around = self.cx.view.neighbors(next, rel.dir);
                stack.push((next, around, 0));
            } else {
                path.pop();
                self.used.remove(&edge);
            }
        }
        Ok(Flow::Continue)
    }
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
