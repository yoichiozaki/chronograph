//! Property paths: the operators that the algebra keeps as paths, evaluated from node to node.

use std::collections::{HashSet, VecDeque};

use super::Boxed as Result;
use super::algebra::{PTerm, PathOp};
use super::eval::{Eval, Row};
use super::store::{Scan, Tid};
use crate::cancel::Ticker;

/// The matches of a path pattern, found one after the other, as pairs of a start and an end. The
/// operators that stay paths are sets, so each pair comes once (but see [`Links`]).
pub(super) enum Walk<'q> {
    Nodes(Box<Nodes<'q>>),
    Links(Box<Negated<'q>>),
}

impl<'q> Walk<'q> {
    /// The matches of `s path o` that extend the solution `row`.
    pub(super) fn new(
        s: PTerm,
        path: &'q PathOp,
        o: PTerm,
        row: &Row,
        ev: &mut Eval<'_>,
    ) -> Result<Walk<'q>> {
        let (start, end) = (ev.resolve(row, s), ev.resolve(row, o));
        if let PathOp::Negated(forward, inverse) = path {
            let links = Negated::new(forward, inverse, start, end, ev);
            return Ok(Walk::Links(Box::new(links)));
        }
        let (from, forward, starts) = match (start, end) {
            (Some(x), _) => (Some(x), true, Vec::new()),
            (None, Some(y)) => (Some(y), false, Vec::new()),
            (None, None) => (None, true, ev.starts(path)?),
        };
        // A path from a term or to one matches the term to itself, whether it is in the graph or
        // not; a path between two variables does so for the nodes of the graph (section 18.4),
        // also when an earlier solution already binds one of them. An enclosing EXISTS puts terms
        // in place of its variables.
        let variable = |t: PTerm| matches!(t, PTerm::Var(s) if !ev.substituted(s).is_bound());
        let of_graph = variable(s) && variable(o) && from.is_some();
        Ok(Walk::Nodes(Box::new(Nodes {
            path,
            forward,
            current: match from {
                Some(from) => Some((from, Ends::new(from, path, forward, ev)?)),
                None => None,
            },
            others: starts.into_iter(),
            target: start.and(end),
            of_graph,
        })))
    }

    pub(super) fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<[Tid; 2]>> {
        match self {
            Walk::Nodes(nodes) => nodes.next(ev),
            Walk::Links(links) => links.next(ev),
        }
    }
}

/// A path from one node, or from every node of the graph that has one.
pub(super) struct Nodes<'q> {
    path: &'q PathOp,
    /// Whether the node is the start of the path or its end.
    forward: bool,
    current: Option<(Tid, Ends<'q>)>,
    /// The nodes that come after the current one.
    others: std::vec::IntoIter<Tid>,
    /// The other end, if it is given.
    target: Option<Tid>,
    /// Whether only nodes of the graph have a path to themselves of length zero.
    of_graph: bool,
}

impl Nodes<'_> {
    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<[Tid; 2]>> {
        loop {
            ev.store.tick();
            let Some((node, ends)) = &mut self.current else {
                let Some(node) = self.others.next() else {
                    return Ok(None);
                };
                self.current = Some((node, Ends::new(node, self.path, self.forward, ev)?));
                continue;
            };
            let node = *node;
            let end = ends.next(ev)?;
            if self.target.is_some() && self.target == end || end.is_none() {
                // (No end comes twice.)
                self.current = None;
            }
            let Some(end) = end.filter(|&end| self.target.is_none_or(|t| t == end)) else {
                continue;
            };
            if self.of_graph && node == end && !ev.in_graph(node)? {
                continue;
            }
            return Ok(Some(if self.forward {
                [node, end]
            } else {
                [end, node]
            }));
        }
    }
}

/// The nodes at the other end of a path from one node, once each.
enum Ends<'q> {
    Known(std::vec::IntoIter<Tid>),
    Closure(Closure<'q>),
}

impl<'q> Ends<'q> {
    fn new(node: Tid, path: &'q PathOp, forward: bool, ev: &mut Eval<'_>) -> Result<Ends<'q>> {
        Ok(match path {
            PathOp::ZeroOrMore(p) => Ends::Closure(Closure::new(node, p, forward, true)),
            PathOp::OneOrMore(p) => Ends::Closure(Closure::new(node, p, forward, false)),
            _ => Ends::Known(ev.path_from(node, path, forward)?.into_iter()),
        })
    }

    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        match self {
            Ends::Known(nodes) => Ok(nodes.next()),
            Ends::Closure(closure) => closure.next(ev),
        }
    }
}

/// The nodes that a node reaches by one or more applications of a path (and itself for zero),
/// breadth first.
struct Closure<'q> {
    path: &'q PathOp,
    forward: bool,
    start: Tid,
    reached: HashSet<Tid>,
    /// Nodes from which the path has not been followed yet.
    queue: VecDeque<Tid>,
    /// The other ends of the path from the last node that left the queue.
    found: std::vec::IntoIter<Tid>,
}

impl<'q> Closure<'q> {
    fn new(start: Tid, path: &'q PathOp, forward: bool, zero: bool) -> Closure<'q> {
        let found = if zero { vec![start] } else { Vec::new() };
        Closure {
            path,
            forward,
            start,
            reached: HashSet::new(),
            queue: VecDeque::from([start]),
            found: found.into_iter(),
        }
    }

    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        loop {
            for node in self.found.by_ref() {
                if self.reached.insert(node) {
                    // (The start was the first node in the queue.)
                    if node != self.start {
                        self.queue.push_back(node);
                    }
                    ev.check_size(self.reached.len() as u64)?;
                    return Ok(Some(node));
                }
            }
            let Some(node) = self.queue.pop_front() else {
                return Ok(None);
            };
            self.found = ev.path_from(node, self.path, self.forward)?.into_iter();
        }
    }
}

/// The matches of a negated property set. `!(a|^b)` is the union of `!(a)` and `!(^b)`.
pub(super) struct Negated<'q> {
    forward: Option<Links<'q>>,
    inverse: Option<Links<'q>>,
}

/// The pairs of a subject and an object that a predicate not in `except` links. They are a set: a
/// pair comes once, however many predicates link it ("{ μ | ∃ triple(μ'(μ,x), p, μ'(μ,y)) in G, such
/// that the IRI of p ∉ S }", section 18.4).
struct Links<'q> {
    except: &'q [Tid],
    scan: Scan,
    seen: HashSet<[Tid; 2]>,
}

impl<'q> Negated<'q> {
    fn new(
        forward: &'q [Tid],
        inverse: &'q [Tid],
        s: Option<Tid>,
        o: Option<Tid>,
        ev: &Eval<'_>,
    ) -> Negated<'q> {
        let links = |except, s, o| Links {
            except,
            scan: ev.store.scan([s, None, o], &ev.graph),
            seen: HashSet::new(),
        };
        Negated {
            forward: (!forward.is_empty() || inverse.is_empty()).then(|| links(forward, s, o)),
            inverse: (!inverse.is_empty()).then(|| links(inverse, o, s)),
        }
    }

    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<[Tid; 2]>> {
        if let Some(links) = &mut self.forward {
            if let Some(pair) = links.next(ev)? {
                return Ok(Some(pair));
            }
            self.forward = None;
        }
        match &mut self.inverse {
            Some(links) => Ok(links.next(ev)?.map(|[s, o]| [o, s])),
            None => Ok(None),
        }
    }
}

impl Links<'_> {
    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<[Tid; 2]>> {
        while let Some([s, p, o]) = self.scan.next(ev.store)? {
            if !self.except.contains(&p) && self.seen.insert([s, o]) {
                return Ok(Some([s, o]));
            }
        }
        Ok(None)
    }
}

/// Finds the triples that can be the first step of a path: their predicates (`None` for any), each with
/// whether the step goes from the subject to the object. Says whether every path has a step.
fn first_steps(path: &PathOp, forward: bool, out: &mut Vec<(Option<Tid>, bool)>) -> bool {
    match path {
        PathOp::Link(p) => {
            out.push((Some(*p), forward));
            true
        }
        PathOp::Inverse(p) => first_steps(p, !forward, out),
        // Items without a step can come before the one that has the first.
        PathOp::Seq(items) if forward => items.iter().any(|p| first_steps(p, forward, out)),
        PathOp::Seq(items) => items.iter().rev().any(|p| first_steps(p, forward, out)),
        PathOp::Alt(items) => {
            let mut always = true;
            for p in items {
                always &= first_steps(p, forward, out);
            }
            always
        }
        PathOp::OneOrMore(p) => first_steps(p, forward, out),
        PathOp::ZeroOrMore(p) | PathOp::ZeroOrOne(p) => {
            first_steps(p, forward, out);
            false
        }
        PathOp::Negated(..) => {
            out.extend([(None, forward), (None, !forward)]);
            true
        }
    }
}

impl Eval<'_> {
    /// The nodes of the active graph from which there can be a path, in node ID order. Only the triples
    /// that can be a first step tell, unless a path of length zero leads from every node to itself.
    fn starts(&mut self, path: &PathOp) -> Result<Vec<Tid>> {
        let mut steps = Vec::new();
        if !first_steps(path, true, &mut steps) {
            steps = vec![(None, true), (None, false)];
        }
        steps.sort_unstable();
        steps.dedup();
        let mut found = HashSet::new();
        for of_p in steps.chunk_by(|a, b| a.0 == b.0) {
            let mut scan = self.store.scan([None, of_p[0].0, None], &self.graph);
            while let Some([s, _, o]) = scan.next(self.store)? {
                found.extend(of_p.iter().map(|&(_, forward)| if forward { s } else { o }));
            }
        }
        Ok(self.store.in_id_order(found))
    }

    /// Whether `t` is a subject or an object of the active graph.
    fn in_graph(&mut self, t: Tid) -> Result<bool> {
        Ok(self.store.in_graph(t, &self.graph)?)
    }

    /// The ends of `path` from `start` (forward) or the starts that reach `start` (backward), as
    /// a set: only closures and what is inside them are evaluated from node to node.
    fn path_from(&mut self, start: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        match path {
            PathOp::Link(p) => self.link(start, *p, forward),
            PathOp::Inverse(p) => self.path_from(start, p, !forward).map(unique),
            PathOp::Seq(items) => self.sequence(start, items, forward),
            PathOp::Alt(items) => self.alternatives(start, items, forward),
            PathOp::ZeroOrMore(p) => self.closure(start, p, forward, true),
            PathOp::OneOrMore(p) => self.closure(start, p, forward, false),
            PathOp::ZeroOrOne(p) => self.path_from(start, p, forward).map(|ends| {
                // The ends of a step are distinct.
                let mut out = vec![start];
                out.extend(ends);
                unique(out)
            }),
            PathOp::Negated(..) => self.negated(start, path, forward),
        }
    }

    /// The other ends of the triples of `node` with predicate `p`.
    fn link(&mut self, node: Tid, p: Tid, forward: bool) -> Result<Vec<Tid>> {
        let (s, o) = ends(node, forward);
        let mut scan = self.store.scan([s, Some(p), o], &self.graph);
        let mut found = Vec::new();
        while let Some([s, _, o]) = scan.next(self.store)? {
            found.push(if forward { o } else { s });
        }
        Ok(unique(found))
    }

    /// A sequence inside a closure (set semantics).
    fn sequence(&mut self, node: Tid, items: &[PathOp], forward: bool) -> Result<Vec<Tid>> {
        let mut frontier = vec![node];
        for k in 0..items.len() {
            let item = &items[if forward { k } else { items.len() - 1 - k }];
            // The steps of a sequence meet in variables, and the next step matches only the nodes
            // of the graph to themselves: a term outside it has taken no step so far.
            if k == 1 && frontier.contains(&node) && !self.in_graph(node)? {
                return Ok(Vec::new());
            }
            let mut next = Vec::new();
            for f in frontier {
                next.extend(self.path_from(f, item, forward)?);
            }
            frontier = unique(next);
        }
        Ok(frontier)
    }

    /// An alternative inside a closure (set semantics).
    fn alternatives(&mut self, node: Tid, items: &[PathOp], forward: bool) -> Result<Vec<Tid>> {
        let mut out = Vec::new();
        for item in items {
            out.extend(self.path_from(node, item, forward)?);
        }
        Ok(unique(out))
    }

    fn closure(&mut self, start: Tid, p: &PathOp, forward: bool, zero: bool) -> Result<Vec<Tid>> {
        let mut closure = Closure::new(start, p, forward, zero);
        let mut out = Vec::new();
        while let Some(node) = closure.next(self)? {
            out.push(node);
        }
        Ok(out)
    }

    fn negated(&mut self, node: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        let PathOp::Negated(fwd, inv) = path else {
            unreachable!("a negated property set")
        };
        let (s, o) = ends(node, forward);
        let mut links = Negated::new(fwd, inv, s, o, self);
        let mut out = Vec::new();
        while let Some([s, o]) = links.next(self)? {
            out.push(if forward { o } else { s });
        }
        Ok(unique(out))
    }
}

/// The bound ends of a triple of `node`, as its subject (forward) or its object.
fn ends(node: Tid, forward: bool) -> (Option<Tid>, Option<Tid>) {
    if forward {
        (Some(node), None)
    } else {
        (None, Some(node))
    }
}

/// The items without repetitions, in the order of their first occurrence.
fn unique(mut items: Vec<Tid>) -> Vec<Tid> {
    if items.len() > 1 {
        let ticker = Ticker::new();
        let mut seen = HashSet::with_capacity(items.len());
        items.retain(|t| {
            ticker.tick();
            seen.insert(*t)
        });
    }
    items
}
