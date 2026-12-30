//! What the answer of a query that is not maintained depends on. While no commit changes any of it, a
//! fresh evaluation would read the same and return the same, so the answer stays.

use std::collections::{BTreeMap, HashSet};

use super::data::check_label;
use super::{Id, reads};
use crate::Snapshot;
use crate::attrs::Attrs;
use crate::cancel;
use crate::diff::compose_all;
use crate::multi::decode_record;
use crate::pmap::PMap;
use crate::rdf::RDF_REIFIES;
use crate::rdf::check::is_triple;
use crate::rdf::mapping::{attribute_triples, graph_name, is_annotation, split_key};
use crate::sparql::algebra::{self, Atom, CExpr, Member, Op, Over, PTerm, PathOp, Step};
use crate::sparql::eval::Dataset;
use crate::sparql::store::{Source, Store};
use crate::version::VersionMeta;

/// How many triples each named graph has that `GRAPH` can ask for.
pub(super) type Sizes = PMap<Id, usize>;

pub(super) struct Depends {
    /// The predicates of all patterns and paths, in whatever graph. `None` stands for every triple.
    predicates: Option<HashSet<Id>>,
    dataset: Dataset,
    /// The names after `GRAPH`, and whether one of them is a variable.
    graphs: HashSet<Id>,
    any_graph: bool,
    /// The nodes whose neighbors the planner has counted, outgoing (`true`) or incoming: the order of
    /// the solutions depends on the counts, and an edge with any predicate can change them.
    pub(super) degrees: HashSet<(Id, bool)>,
}

impl Depends {
    pub(super) fn of(op: &Op, store: &Store, dataset: Dataset) -> Self {
        let mut depends = Depends {
            predicates: Some(HashSet::new()),
            dataset,
            graphs: HashSet::new(),
            any_graph: false,
            degrees: HashSet::new(),
        };
        // (`BNODE` looks for labels that no node has. What `RAND` returns depends on how often it is called.)
        if algebra::stateful(op) || !depends.read(op, store) {
            depends.predicates = None;
        }
        depends
    }

    /// Adds what an operator reads. False if that is everything.
    fn read(&mut self, op: &Op, store: &Store) -> bool {
        let Some(predicates) = &mut self.predicates else {
            return false;
        };
        let (mut ops, mut exprs, mut paths) = (vec![op], Vec::<&CExpr>::new(), Vec::new());
        while let Some(op) = ops.pop() {
            match op {
                Op::Unit | Op::Table(..) => {}
                Op::Bgp(atoms) => {
                    for atom in atoms {
                        match atom {
                            Atom::Triple(t) => match t.p {
                                PTerm::Const(p) => {
                                    predicates.insert(store.id_arc(p));
                                }
                                PTerm::Var(_) => return false,
                            },
                            Atom::Path(_, path, _) => paths.push(path),
                            // Its parts come from the triples of other atoms.
                            Atom::Term(..) => {}
                        }
                    }
                }
                Op::Steps(first, steps) => {
                    ops.push(first);
                    for step in steps {
                        match step {
                            Step::Join(b) | Step::Minus(b) => ops.push(b),
                            Step::LeftJoin(b, filter) => {
                                ops.push(b);
                                exprs.extend(filter);
                            }
                            Step::Extend(items) => exprs.extend(items.iter().map(|(_, e)| e)),
                            Step::Service(_) => return false,
                        }
                    }
                }
                Op::Filter(filters, input) => {
                    ops.push(input);
                    exprs.extend(filters);
                }
                Op::Union(branches) => ops.extend(branches),
                Op::Graph(name, inner) => {
                    match name {
                        PTerm::Const(g) => {
                            self.graphs.insert(store.id_arc(*g));
                        }
                        PTerm::Var(_) => self.any_graph = true,
                    }
                    ops.push(inner);
                }
                Op::Group { input, aggs, .. } => {
                    ops.push(input);
                    exprs.extend(aggs.iter().filter_map(|(_, a)| match &a.over {
                        Over::Values(e) => Some(e),
                        Over::Solutions(_) => None,
                    }));
                }
                Op::OrderBy(input, conditions) => {
                    ops.push(input);
                    exprs.extend(conditions.iter().map(|(e, _)| e));
                }
                Op::Project(input, _) | Op::Distinct(input) | Op::Slice(input, ..) => {
                    ops.push(input);
                }
            }
            while let Some(e) = exprs.pop() {
                match e {
                    CExpr::Exists(e) => ops.push(&e.pattern),
                    CExpr::Var(_) | CExpr::Const(_) | CExpr::Bound(_) | CExpr::Unknown => {}
                    CExpr::And(es) | CExpr::Or(es) | CExpr::Builtin(_, es) => exprs.extend(es),
                    CExpr::Cmp(_, a, b) => exprs.extend([&**a, &**b]),
                    CExpr::In(a, members, _) => {
                        exprs.push(a);
                        exprs.extend(members.iter().filter_map(|m| match m {
                            Member::Expr(e) => Some(e),
                            Member::Constants(_) => None,
                        }));
                    }
                    CExpr::Arith(a, rest) => {
                        exprs.push(a);
                        exprs.extend(rest.iter().map(|(_, e)| e));
                    }
                    CExpr::Not(a) | CExpr::Neg(a) | CExpr::Plus(a) | CExpr::Cast(_, a) => {
                        exprs.push(a);
                    }
                }
            }
            while let Some(path) = paths.pop() {
                match path {
                    PathOp::Link(p) => {
                        predicates.insert(store.id_arc(*p));
                    }
                    PathOp::Inverse(p) | PathOp::OneOrMore(p) => paths.push(p),
                    PathOp::Seq(items) | PathOp::Alt(items) => paths.extend(items),
                    // A path without a step leads from every node of the graph to itself.
                    PathOp::ZeroOrMore(_) | PathOp::ZeroOrOne(_) | PathOp::Negated(..) => {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn asks_for(&self, g: &str) -> bool {
        let named = self.dataset.named.as_ref();
        (self.any_graph || self.graphs.contains(g)) && named.is_none_or(|names| names.contains(g))
    }

    pub(super) fn sizes(&self, src: &Source) -> Sizes {
        let mut sizes: BTreeMap<Id, usize> = BTreeMap::new();
        if self.predicates.is_some() && (self.any_graph || !self.graphs.is_empty()) {
            for s in src.sorted_nodes() {
                for edge in src.state.out(s) {
                    let records = src.state.edge_attr_map((s, edge.node));
                    for key in records.iter().flat_map(|records| records.keys()) {
                        cancel::poll();
                        if let (p, Some(g)) = split_key(key)
                            && self.asks_for(g)
                            && is_triple(src.names.get(s), p, src.names.get(edge.node))
                        {
                            *sizes.entry(g.into()).or_default() += 1;
                        }
                    }
                }
            }
        }
        PMap::from_sorted(sizes.into_iter().collect())
    }

    /// The sizes of the named graphs after the commits of `path`, and `None` if these change
    /// something that the answer depends on.
    pub(super) fn unchanged(
        &self,
        sizes: &Sizes,
        old: &Snapshot,
        path: &[&VersionMeta],
        copies: &mut u64,
    ) -> Option<Sizes> {
        let names = old.names();
        let net = compose_all(path);
        let merges = reads::merges(&self.dataset);
        // A merge gives blank nodes labels that no other one has.
        let relabels = |id: &str| check_label(id).is_err() || merges && id.contains("_:");
        for (h, (was, now)) in net.nodes {
            cancel::poll();
            if was != now && (self.predicates.is_none() || relabels(names.get(h))) {
                return None;
            }
        }
        for ((s, o), (was, now)) in net.edges {
            cancel::poll();
            if was.is_some() != now.is_some()
                && !self.degrees.is_empty()
                && (self.degrees.contains(&(names.arc(s), true))
                    || self.degrees.contains(&(names.arc(o), false)))
            {
                return None;
            }
        }
        let mut grown: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for (((s, o), key), (before, after)) in &net.edge_attrs {
            cancel::poll();
            let presence = before.is_some() != after.is_some();
            let attrs = |record: &Option<_>| record.as_ref().and_then(decode_record).map(|r| r.1);
            let (old, new) = (attrs(before), attrs(after));
            if !presence && old == new {
                continue;
            }
            let predicates = self.predicates.as_ref()?;
            let (p, graph) = split_key(key);
            let (s, o) = (names.get(*s), names.get(*o));
            if presence {
                if predicates.contains(p) || merges && (relabels(s) || relabels(o)) {
                    return None;
                }
                if let Some(g) = graph {
                    // Errors depend on what is no RDF.
                    if check_label(g).is_err()
                        || self.asks_for(g) && (graph_name(g).is_err() || !is_triple(s, p, o))
                    {
                        return None;
                    }
                    if self.asks_for(g) {
                        let (more, fewer) = grown.entry(g).or_default();
                        *if after.is_some() { more } else { fewer } += 1;
                    }
                }
            }
            if annotations_changed(old.as_deref(), new.as_deref(), |p| predicates.contains(p)) {
                return None;
            }
        }
        let mut sizes = sizes.clone();
        for (g, (more, fewer)) in grown {
            let g = Id::from(g);
            let was = sizes.get(&g, &Ord::cmp).copied().unwrap_or(0);
            let now = (was + more).saturating_sub(fewer);
            if (was == 0) != (now == 0) {
                return None;
            }
            sizes.insert(g, now, &Ord::cmp, copies);
        }
        Some(sizes)
    }
}

/// Whether two states of an edge's attributes differ in an annotation triple with a predicate that is `read`.
fn annotations_changed(
    old: Option<&Attrs>,
    new: Option<&Attrs>,
    read: impl Fn(&str) -> bool,
) -> bool {
    let sides = [old, new].map(|attrs| attrs.filter(|a| !a.is_empty()));
    let whole = sides[0].is_some() != sides[1].is_some();
    // An attribute that can be no annotation is an error for whoever reads one of the others.
    let all = whole || sides.iter().flatten().any(|attrs| !is_annotation(attrs));
    let other = [sides[1], sides[0]];
    sides.iter().zip(other).any(|(attrs, other)| {
        attrs.is_some_and(|attrs| {
            all && read(RDF_REIFIES)
                || attrs
                    .iter()
                    .zip(attribute_triples(attrs))
                    .any(|((key, value), (p, _))| {
                        (all || other.and_then(|b| b.get(key)) != Some(value)) && read(&p)
                    })
        })
    })
}
