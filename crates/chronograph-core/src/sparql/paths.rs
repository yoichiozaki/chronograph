//! Property paths: the operators that the algebra keeps as paths, evaluated from node to node.
//!
//! Every operator is a cursor that gives the next node when somebody asks for it and reads no more triples
//! than that takes. Making one reads nothing. Only where a path between two variables can start is read
//! first.

use std::collections::{HashSet, VecDeque};

use super::Boxed as Result;
use super::algebra::{PTerm, PathOp};
use super::eval::{Eval, Row};
use super::store::{Scan, Tid};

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
        let target = start.and(end);
        Ok(Walk::Nodes(Box::new(Nodes {
            path,
            forward,
            current: from.map(|from| (from, Ends::new(from, path, forward, target, ev))),
            seen: HashSet::new(),
            others: starts.into_iter(),
            target,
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
    /// The other ends of the current node so far, if one of them can come again.
    seen: HashSet<Tid>,
    /// The nodes that come after the current one.
    others: std::vec::IntoIter<Tid>,
    /// The other end, if it is given.
    target: Option<Tid>,
    /// Whether only nodes of the graph have a path to themselves of length zero.
    of_graph: bool,
}

impl Nodes<'_> {
    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<[Tid; 2]>> {
        let is_closure = matches!(self.path, PathOp::ZeroOrMore(_) | PathOp::OneOrMore(_));
        loop {
            ev.store.tick();
            let Some((node, ends)) = &mut self.current else {
                let Some(node) = self.others.next() else {
                    return Ok(None);
                };
                let ends = Ends::new(node, self.path, self.forward, None, ev);
                self.current = Some((node, ends));
                self.seen = HashSet::new();
                continue;
            };
            let node = *node;
            let Some(end) = ends.next(ev)? else {
                self.current = None;
                continue;
            };
            let is_new = match self.target {
                Some(target) if target == end => {
                    self.current = None;
                    true
                }
                Some(_) => false,
                None => is_closure || self.seen.insert(end),
            };
            if !is_new {
                continue;
            }
            if self.of_graph && node == end && may_be_empty(self.path) && !ev.in_graph(node)? {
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

/// The nodes at the other end of a path from one node. Several ways can lead to one, and then it can come
/// again (except from closures): whoever must not see a node twice remembers those before it.
struct Ends<'q> {
    /// The node itself, until it is given, for a path that can be without a step.
    itself: Option<Tid>,
    others: Others<'q>,
}

enum Others<'q> {
    /// Of the triples with a predicate, their objects if this is true, and their subjects otherwise.
    Link(Scan, bool),
    /// As before, of the matches of a negated property set.
    Negated(Box<Negated<'q>>, bool),
    Closure(Box<Closure<'q>>),
    Alternative(Box<Alternative<'q>>),
    Sequence(Box<Sequence<'q>>),
}

impl<'q> Ends<'q> {
    /// The ends of `path` from `node`, or the starts of those that end there if it is not `forward`. Whoever
    /// wants to know of one node only names it as the `target`: then triples that cannot lead to it need
    /// not be read. (Other nodes can come all the same.)
    fn new(
        node: Tid,
        path: &'q PathOp,
        forward: bool,
        target: Option<Tid>,
        ev: &Eval<'_>,
    ) -> Ends<'q> {
        let (s, o) = if forward {
            (Some(node), target)
        } else {
            (target, Some(node))
        };
        let mut itself = None;
        let others = match path {
            PathOp::Link(p) => Others::Link(ev.store.scan([s, Some(*p), o], &ev.graph), forward),
            PathOp::Negated(fwd, inv) => {
                Others::Negated(Box::new(Negated::new(fwd, inv, s, o, ev)), forward)
            }
            PathOp::Inverse(p) => return Ends::new(node, p, !forward, target, ev),
            PathOp::ZeroOrOne(p) => {
                let mut ends = Ends::new(node, p, forward, target, ev);
                ends.itself = Some(node);
                return ends;
            }
            PathOp::ZeroOrMore(p) => {
                itself = Some(node);
                Others::Closure(Box::new(Closure::new(node, p, forward, itself)))
            }
            PathOp::OneOrMore(p) => {
                Others::Closure(Box::new(Closure::new(node, p, forward, itself)))
            }
            PathOp::Alt(items) => Others::Alternative(Box::new(Alternative {
                node,
                forward,
                target,
                items: items.iter(),
                ends: None,
            })),
            PathOp::Seq(items) => Others::Sequence(Box::new(Sequence {
                items,
                forward,
                start: node,
                target,
                steps: Vec::new(),
                open: 0,
                new: true,
            })),
        };
        Ends { itself, others }
    }

    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        if let Some(node) = self.itself.take() {
            return Ok(Some(node));
        }
        let (link, forward) = match &mut self.others {
            Others::Link(scan, forward) => (scan.next(ev.store)?.map(|[s, _, o]| [s, o]), *forward),
            Others::Negated(links, forward) => (links.next(ev)?, *forward),
            Others::Closure(closure) => return closure.next(ev),
            Others::Alternative(items) => return items.next(ev),
            Others::Sequence(items) => return items.next(ev),
        };
        Ok(link.map(|[s, o]| if forward { o } else { s }))
    }
}

/// The nodes that a node reaches by one or more applications of a path, breadth first and once each.
struct Closure<'q> {
    path: &'q PathOp,
    forward: bool,
    start: Tid,
    reached: HashSet<Tid>,
    /// Nodes from which the path has not been followed yet.
    queue: VecDeque<Tid>,
    /// The other ends of the path from the last node that left the queue.
    ends: Option<Ends<'q>>,
}

impl<'q> Closure<'q> {
    /// `known` is a node that the caller has already: the start, for a path of length zero.
    fn new(start: Tid, path: &'q PathOp, forward: bool, known: Option<Tid>) -> Closure<'q> {
        Closure {
            path,
            forward,
            start,
            reached: known.into_iter().collect(),
            queue: VecDeque::from([start]),
            ends: None,
        }
    }

    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        loop {
            ev.store.tick();
            let end = match &mut self.ends {
                Some(ends) => ends.next(ev)?,
                None => None,
            };
            let Some(end) = end else {
                let Some(node) = self.queue.pop_front() else {
                    return Ok(None);
                };
                self.follow(node, ev);
                continue;
            };
            if self.reached.insert(end) {
                // (The start was the first node in the queue.)
                if end != self.start {
                    self.queue.push_back(end);
                }
                ev.check_size(self.reached.len() as u64)?;
                return Ok(Some(end));
            }
        }
    }

    fn follow(&mut self, node: Tid, ev: &Eval<'_>) {
        self.ends = Some(Ends::new(node, self.path, self.forward, None, ev));
    }
}

/// The other ends of one alternative after the other.
struct Alternative<'q> {
    node: Tid,
    forward: bool,
    target: Option<Tid>,
    /// Those that come after the one of `ends`.
    items: std::slice::Iter<'q, PathOp>,
    ends: Option<Ends<'q>>,
}

impl<'q> Alternative<'q> {
    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        loop {
            ev.store.tick();
            if let Some(ends) = &mut self.ends
                && let Some(end) = ends.next(ev)?
            {
                return Ok(Some(end));
            }
            let Some(item) = self.items.next() else {
                return Ok(None);
            };
            self.follow(item, ev);
        }
    }

    fn follow(&mut self, item: &'q PathOp, ev: &Eval<'_>) {
        self.ends = Some(Ends::new(self.node, item, self.forward, self.target, ev));
    }
}

/// The other ends of a sequence. Each node to which its first items lead is followed as soon as it is
/// found, and once.
struct Sequence<'q> {
    items: &'q [PathOp],
    forward: bool,
    start: Tid,
    target: Option<Tid>,
    steps: Vec<Step<'q>>,
    /// How many steps are open, from the first one on: those with ends that are not read yet.
    open: usize,
    /// Whether nobody has asked for an end yet.
    new: bool,
}

/// An item of a sequence that is followed from the node that the step before has come to.
struct Step<'q> {
    ends: Ends<'q>,
    /// The nodes from which the next item has been followed.
    followed: HashSet<Tid>,
}

impl<'q> Sequence<'q> {
    fn next(&mut self, ev: &mut Eval<'_>) -> Result<Option<Tid>> {
        if std::mem::take(&mut self.new) {
            self.follow(self.start, ev);
        }
        while self.open > 0 {
            ev.store.tick();
            let step = &mut self.steps[self.open - 1];
            let Some(end) = step.ends.next(ev)? else {
                self.open -= 1;
                continue;
            };
            if self.open < self.items.len() {
                // One link leads from the start to different nodes, so only the start can come again.
                let is_new = self.open == 1
                    && end != self.start
                    && matches!(step.ends.others, Others::Link(..));
                if is_new || step.followed.insert(end) {
                    self.follow(end, ev);
                }
                continue;
            }
            // The steps of a sequence meet in variables, and a variable matches only the nodes of the
            // graph to themselves: a term outside it gets nowhere, not even to itself.
            if end == self.start && self.items.iter().all(may_be_empty) && !ev.in_graph(end)? {
                continue;
            }
            return Ok(Some(end));
        }
        Ok(None)
    }

    /// Follows the item after the open steps from `node`.
    fn follow(&mut self, node: Tid, ev: &Eval<'_>) {
        let (at, last) = (self.open, self.items.len() - 1);
        let item = &self.items[if self.forward { at } else { last - at }];
        let target = self.target.filter(|_| at == last);
        let ends = Ends::new(node, item, self.forward, target, ev);
        match self.steps.get_mut(at) {
            Some(step) => step.ends = ends,
            None => self.steps.push(Step {
                ends,
                followed: HashSet::new(),
            }),
        }
        self.open += 1;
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

/// Whether a path can be without a step.
fn may_be_empty(path: &PathOp) -> bool {
    match path {
        PathOp::Link(_) | PathOp::Negated(..) => false,
        PathOp::Inverse(p) | PathOp::OneOrMore(p) => may_be_empty(p),
        PathOp::ZeroOrMore(_) | PathOp::ZeroOrOne(_) => true,
        PathOp::Seq(items) => items.iter().all(may_be_empty),
        PathOp::Alt(items) => items.iter().any(may_be_empty),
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
}
