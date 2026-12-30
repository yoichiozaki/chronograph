//! The graph, predicate and possible bound positions of each access to the data. This includes
//! accesses inside expressions: an EXISTS can change even if none of its input solutions did.

use std::collections::{BTreeMap, BTreeSet};

use super::{Id, Name, Stop, Try};
use crate::sparql::algebra::{self, Atom, CExpr, Member, Op, Over, PTerm, Step};
use crate::sparql::eval::Dataset;
use crate::sparql::store::{GraphSel, Store};

const TOO_LARGE: &str = "more than 128 operators and pattern steps";

/// Bit `m` means there can be a scan with the positions in `m` bound (S = 1, P = 2, O = 4).
#[derive(Default)]
struct Scans {
    unanchored: u8,
    anchored: Vec<([Name; 2], u8)>,
}

impl Scans {
    fn masks(&self, ends: Option<[&str; 2]>) -> u8 {
        let mut masks = self.unanchored;
        for (constants, order) in &self.anchored {
            if ends.is_none_or(|ends| {
                constants
                    .iter()
                    .zip(ends)
                    .all(|(c, id)| c.as_deref().is_none_or(|x| x == id))
            }) {
                masks |= order;
            }
        }
        masks
    }
}

#[derive(Default)]
struct Predicates {
    any: Scans,
    some: BTreeMap<Id, Scans>,
    presence: bool,
}

impl Predicates {
    fn add(&mut self, atom: &Atom, store: &Store, bindable: u8) -> Try<()> {
        let t = match atom {
            Atom::Triple(t) => t,
            Atom::Term(..) => return Ok(()),
            Atom::Path(..) => {
                return Err(Stop::reason(
                    "a repeated, optional or negated property path",
                ));
            }
        };
        let mut constants = 0u8;
        for (i, term) in [t.s, t.p, t.o].iter().enumerate() {
            if matches!(term, PTerm::Const(_)) {
                constants |= 1 << i;
            }
        }
        let scans = match t.p {
            PTerm::Const(p) => self.some.entry(store.id_arc(p)).or_default(),
            PTerm::Var(_) => &mut self.any,
        };
        let mut masks = 0;
        for m in 0..8 {
            if m & constants == constants && m & !(constants | bindable) == 0 {
                masks |= 1 << m;
            }
        }
        if constants & 5 == 0 {
            scans.unanchored |= masks;
        } else {
            let ends = [t.s, t.o].map(|term| match term {
                PTerm::Var(_) => None,
                PTerm::Const(t) => Some(store.id_arc(t)),
            });
            scans.anchored.push((ends, masks));
        }
        Ok(())
    }

    fn masks(&self, p: &str, ends: Option<[&str; 2]>) -> u8 {
        self.any.masks(ends) | self.some.get(p).map_or(0, |s| s.masks(ends))
    }
}

#[derive(Clone)]
enum Scope {
    One(Name),
    AnyNamed,
}

/// Only the *first* step can make an absent predicate enough to skip a graph. A VALUES
/// or BIND before a required triple can fail without ever reaching that triple.
fn requires_triple(op: &Op) -> bool {
    match op {
        Op::Unit | Op::Table(..) | Op::Graph(..) => false,
        Op::Bgp(atoms) => !atoms.is_empty() && atoms.iter().all(|a| matches!(a, Atom::Triple(_))),
        Op::Steps(first, _) => requires_triple(first),
        Op::Union(branches) => branches.iter().all(requires_triple),
        Op::Group { keys, input, .. } => !keys.is_empty() && requires_triple(input),
        Op::Filter(_, a)
        | Op::OrderBy(a, _)
        | Op::Project(a, _)
        | Op::Distinct(a)
        | Op::Slice(a, ..) => requires_triple(a),
    }
}

pub(super) fn name(sel: &GraphSel) -> Name {
    match sel {
        GraphSel::Default | GraphSel::Union(_) => None,
        GraphSel::Named(g) => Some(g.clone()),
    }
}

/// Whether the default graph is a merge of several graphs.
pub(super) fn merges(dataset: &Dataset) -> bool {
    matches!(&dataset.default, GraphSel::Union(gs) if gs.len() > 1)
}

pub(super) struct Reads {
    pub(super) dataset: Dataset,
    graphs: BTreeMap<Name, Predicates>,
    wildcard: Option<Predicates>,
    /// The predicate estimate counts annotations of *every* graph.
    estimates: BTreeSet<Id>,
    pub(super) degrees: bool,
    size: usize,
}

impl Reads {
    pub(super) fn of(op: &Op, store: &Store, dataset: Dataset) -> Try<Self> {
        if algebra::stateful(op) {
            return Err(Stop::reason(
                "a call sequence (RAND, UUID, STRUUID or BNODE)",
            ));
        }
        if let (GraphSel::Union(default), Some(named)) = (&dataset.default, &dataset.named)
            && default.len() > 1
            && default.iter().flatten().any(|g| named.contains(g))
        {
            return Err(Stop::reason("a FROM merge with overlapping named graphs"));
        }
        let scope = Scope::One(name(&dataset.default));
        let mut reads = Reads {
            dataset,
            graphs: BTreeMap::new(),
            wildcard: None,
            estimates: BTreeSet::new(),
            degrees: false,
            size: 0,
        };
        reads.op(op, &scope, store, 0, false)?;
        Ok(reads)
    }

    pub(super) fn masks(&self, g: &Name, p: &str) -> u8 {
        self.select(g, p, None)
    }

    pub(super) fn select(&self, g: &Name, p: &str, ends: Option<[&str; 2]>) -> u8 {
        let mut masks = self.graphs.get(g).map_or(0, |s| s.masks(p, ends));
        // The name can also be that of the default graph (a single FROM).
        if let (Some(g), Some(s)) = (g, &self.wildcard)
            && self.admits(g)
        {
            masks |= s.masks(p, ends);
        }
        masks
    }

    pub(super) fn estimate(&self, p: &str) -> bool {
        self.estimates.contains(p)
    }

    pub(super) fn named(&self, g: &Id) -> bool {
        (self.wildcard.is_some() || self.graphs.contains_key(&Some(g.clone()))) && self.admits(g)
    }

    /// Whether `GRAPH` can read the graph with this name.
    fn admits(&self, g: &Id) -> bool {
        let named = self.dataset.named.as_ref();
        named.is_none_or(|names| names.contains(g))
    }

    pub(super) fn presence(&self, g: &Name) -> bool {
        self.graphs.get(g).is_some_and(|s| s.presence)
            || self.wildcard.as_ref().is_some_and(|s| s.presence)
    }

    pub(super) fn merges(&self) -> bool {
        merges(&self.dataset)
    }

    fn scope(&mut self, g: &Scope) -> &mut Predicates {
        match g {
            Scope::One(g) => self.graphs.entry(g.clone()).or_default(),
            Scope::AnyNamed => self.wildcard.get_or_insert_default(),
        }
    }

    fn op(&mut self, op: &Op, g: &Scope, store: &Store, depth: usize, outer: bool) -> Try<()> {
        self.size += 1;
        if depth > 24 {
            return Err(Stop::reason("more than 24 nested operators"));
        }
        if self.size > 128 {
            return Err(Stop::reason(TOO_LARGE));
        }
        let d = depth + 1;
        match op {
            Op::Unit | Op::Table(..) => {}
            Op::Bgp(atoms) => {
                self.size += atoms.len();
                self.degrees |= atoms.len() > 1;
                if self.size > 128 {
                    return Err(Stop::reason(TOO_LARGE));
                }
                for (i, atom) in atoms.iter().enumerate() {
                    // Without an outer binding, only another atom of this BGP can bind
                    // a variable before the scan. Do not store unused permutations.
                    let mut bindable = 0;
                    for (pos, term) in atom.terms().enumerate() {
                        if outer
                            || atoms
                                .iter()
                                .enumerate()
                                .any(|(j, other)| j != i && other.terms().any(|t| t == term))
                        {
                            bindable |= 1 << pos;
                        }
                    }
                    self.scope(g).add(atom, store, bindable)?;
                    if atoms.len() > 1
                        && let Atom::Triple(t) = atom
                        && let (PTerm::Var(_), PTerm::Const(p), PTerm::Var(_)) = (t.s, t.p, t.o)
                    {
                        self.estimates.insert(store.id_arc(p));
                    }
                }
            }
            Op::Graph(t, inner) => {
                let scope = match t {
                    PTerm::Const(t) => {
                        let g = store.id_arc(*t);
                        if !self.admits(&g) {
                            return Ok(());
                        }
                        Scope::One(Some(g))
                    }
                    PTerm::Var(_) => Scope::AnyNamed,
                };
                self.op(inner, &scope, store, d, outer)?;
                self.scope(&scope).presence |= !requires_triple(inner);
            }
            Op::Steps(first, steps) => {
                self.op(first, g, store, d, outer)?;
                for step in steps {
                    match step {
                        Step::Join(b) => {
                            self.op(b, g, store, d, outer || matches!(b, Op::Bgp(_)))?
                        }
                        Step::Minus(b) => self.op(b, g, store, d, outer)?,
                        Step::LeftJoin(b, filter) => {
                            self.op(b, g, store, d, outer || matches!(b, Op::Bgp(_)))?;
                            if let Some(e) = filter {
                                self.expr(e, g, store, d)?;
                            }
                        }
                        Step::Service(_) => unreachable!("a standing query calls no service"),
                        Step::Extend(items) => {
                            for (_, e) in items {
                                self.expr(e, g, store, d)?;
                            }
                        }
                    }
                }
            }
            Op::Union(branches) => {
                for b in branches {
                    self.op(b, g, store, d, outer)?;
                }
            }
            Op::Group { input, aggs, .. } => {
                self.op(input, g, store, d, outer)?;
                for (_, a) in aggs {
                    if let Over::Values(e) = &a.over {
                        self.expr(e, g, store, d)?;
                    }
                }
            }
            Op::Filter(fs, input) => {
                self.op(input, g, store, d, outer)?;
                for e in fs {
                    self.expr(e, g, store, d)?;
                }
            }
            Op::OrderBy(input, conditions) => {
                self.op(input, g, store, d, outer)?;
                for (e, _) in conditions {
                    self.expr(e, g, store, d)?;
                }
            }
            Op::Slice(input, ..) | Op::Project(input, _) | Op::Distinct(input) => {
                self.op(input, g, store, d, outer)?;
            }
        }
        Ok(())
    }

    fn expr(&mut self, e: &CExpr, g: &Scope, store: &Store, depth: usize) -> Try<()> {
        if depth > 48 {
            return Err(Stop::reason("a deeply nested expression"));
        }
        let d = depth + 1;
        match e {
            CExpr::Exists(e) => self.op(&e.pattern, g, store, d, true)?,
            CExpr::Var(_) | CExpr::Const(_) | CExpr::Bound(_) | CExpr::Unknown => {}
            CExpr::And(es) | CExpr::Or(es) | CExpr::Builtin(_, es) => {
                for a in es {
                    self.expr(a, g, store, d)?;
                }
            }
            CExpr::Cmp(_, a, b) => {
                self.expr(a, g, store, d)?;
                self.expr(b, g, store, d)?;
            }
            CExpr::In(a, members, _) => {
                self.expr(a, g, store, d)?;
                for member in members {
                    if let Member::Expr(b) = member {
                        self.expr(b, g, store, d)?;
                    }
                }
            }
            CExpr::Arith(a, rest) => {
                self.expr(a, g, store, d)?;
                for (_, b) in rest {
                    self.expr(b, g, store, d)?;
                }
            }
            CExpr::Not(a) | CExpr::Neg(a) | CExpr::Plus(a) | CExpr::Cast(_, a) => {
                self.expr(a, g, store, d)?;
            }
        }
        Ok(())
    }
}
