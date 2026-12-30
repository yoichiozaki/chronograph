//! The relationships of a node that have certain types, from the index, and the way back along them.

use std::collections::HashSet;

use super::super::eval::{Cx, Scope};
use super::super::matcher::type_fits;
use super::super::syntax::{Dir, RelPat};
use super::super::view::{GraphView, Neighbor};
#[cfg(test)]
use super::probes;
use super::{Hop, Lookup, Narrowed, SORTED, Seek, cost, eager, listed, types_of};
use crate::cancel;
use crate::cancel::Ticker;
use crate::lookup::{OfType, Types};

/// At which of their two ends the edges of the index have the node from which `dir` leads along them:
/// the first one (`false`), the second one, or either.
fn near<G: GraphView>(view: &G, dir: Dir) -> &'static [bool] {
    match dir {
        Dir::Out if view.is_directed() => &[false],
        Dir::In if view.is_directed() => &[true],
        _ => &[false, true],
    }
}

/// The nodes from which the relationships of `found` can lead along `dir`, each once.
pub(super) fn near_ends<G: GraphView>(view: &G, dir: Dir, found: &Narrowed<'_>) -> Vec<u32> {
    let ticker = Ticker::new();
    let mut out = Vec::new();
    let mut push = |end: u32| {
        ticker.tick();
        out.push(view.indexed(end));
    };
    for &second in near(view, dir) {
        match found {
            Narrowed::Types(types) => {
                types
                    .iter()
                    .for_each(|t| t.ends(second).for_each(&mut push));
            }
            Narrowed::Runs(r) => {
                let edges = r.runs.iter().flat_map(|run| r.index.edges(run.clone()));
                edges.for_each(|(u, v)| push(if second { v } else { u }));
            }
            Narrowed::Nodes(_) => unreachable!("a relationship is no node"),
        }
    }
    cancel::sort_by(&mut out, |a, b| a.cmp(b));
    out.dedup();
    out
}

/// A node with fewer neighbors is not worth asking an index.
const HUB: usize = 64;

/// The relationships of a node that have certain types, if they are few compared with all of it.
pub(super) struct Few<'a> {
    v: u32,
    dir: Dir,
    types: Vec<&'a OfType>,
    count: usize,
    /// The condition that names the types; the pattern does if there is none.
    by: Option<usize>,
}

impl<'a> Few<'a> {
    /// Those of `v` along `dir` with one of the types of `rel`, or of those that one of the `conditions`
    /// names, with the values of `scope`: whatever leaves the fewest.
    fn of<G: GraphView>(
        cx: &Cx<'a, G>,
        v: u32,
        dir: Dir,
        rel: &RelPat,
        conditions: (&[Lookup<'_>], &Scope<'_>),
    ) -> Option<Self> {
        let degree = Self::hub(cx.view, v, dir)?;
        let types = cx.view.types()?;
        let named = Self::named(cx.view, types, v, dir, rel);
        let (conditions, scope) = conditions;
        let mut found: Vec<Self> = named.into_iter().collect();
        for (i, l) in conditions.iter().enumerate() {
            // (If evaluating it fails, the relationships that come to it raise the error.)
            let Some(items) = listed(l, cx, scope) else {
                break;
            };
            if let Some(types) = types_of(l, &items, types, degree) {
                found.push(Self::new(cx.view, v, dir, types, Some(i)));
            }
        }
        found
            .into_iter()
            .min_by_key(|few| few.count)
            .filter(|few| few.pays(degree))
    }

    /// How many neighbors `v` has, if that is worth a lookup.
    fn hub<G: GraphView>(view: &G, v: u32, dir: Dir) -> Option<usize> {
        let degree = view.degree_along(v, dir);
        (degree >= HUB || eager()).then_some(degree)
    }

    fn named<G: GraphView>(
        view: &G,
        types: &'a Types,
        v: u32,
        dir: Dir,
        rel: &RelPat,
    ) -> Option<Self> {
        let mut names: Vec<&str> = rel.types.iter().map(|t| &**t).collect();
        names.sort_unstable();
        names.dedup();
        let types = names.iter().filter_map(|t| types.of(t)).collect();
        (!names.is_empty()).then(|| Self::new(view, v, dir, types, None))
    }

    fn new<G: GraphView>(
        view: &G,
        v: u32,
        dir: Dir,
        types: Vec<&'a OfType>,
        by: Option<usize>,
    ) -> Self {
        let h = view.entry(v);
        let at = |second: &bool| types.iter().map(|t| t.count_at(h, *second)).sum::<usize>();
        let count = near(view, dir).iter().map(at).sum();
        Self {
            v,
            dir,
            types,
            count,
            by,
        }
    }

    fn pays(&self, degree: usize) -> bool {
        cost(SORTED, self.count, None) <= degree || eager()
    }

    /// What [`GraphView::neighbors`] gives, without the relationships of other types.
    fn neighbors<G: GraphView>(&self, view: &G) -> Vec<Neighbor> {
        let h = view.entry(self.v);
        let mut ends = Vec::with_capacity(self.count);
        for &second in near(view, self.dir) {
            let at = self.types.iter().flat_map(|t| t.at(h, second));
            ends.extend(at.map(|end| view.indexed(end)));
        }
        cancel::sort_by(&mut ends, |&a, &b| view.node_order(a, b));
        ends.dedup();
        let edges = |end: u32| {
            let edges = view.between(self.v, end, self.dir).into_iter().flatten();
            edges.map(move |edge| (end, edge))
        };
        ends.into_iter().flat_map(edges).collect()
    }
}

/// What [`GraphView::neighbors`] gives for `v` along `dir`, without relationships that have none of the
/// types of `rel`, if there are few that have one compared with the neighbors of `v`.
pub(in super::super) fn typed_neighbors<G: GraphView>(
    view: &G,
    v: u32,
    rel: &RelPat,
    dir: Dir,
) -> Option<Vec<Neighbor>> {
    #[cfg(test)]
    if probes::SCAN.get() {
        return None;
    }
    if rel.types.is_empty() {
        return None;
    }
    let degree = Few::hub(view, v, dir)?;
    let few = Few::named(view, view.types()?, v, dir, rel)?;
    few.pays(degree).then(|| few.neighbors(view))
}

/// The same along `rel` also for the types that `conditions` name, with the number of the condition that
/// was used, if it was one. Notes the relationships that are tried because there is no index of types: at a
/// node with many, or everywhere if the search `lacks_types`.
pub(in super::super) fn neighbors_by_type<G: GraphView>(
    cx: &Cx<'_, G>,
    v: u32,
    rel: &RelPat,
    conditions: &[Lookup<'_>],
    scope: &Scope<'_>,
    lacks_types: bool,
) -> Option<(Vec<Neighbor>, Option<usize>)> {
    #[cfg(test)]
    if probes::SCAN.get() {
        return None;
    }
    let view = cx.view;
    if lacks_types {
        view.note_untyped(view.degree_along(v, rel.dir));
        return None;
    }
    if rel.types.is_empty() && conditions.is_empty() {
        return None;
    }
    if view.types().is_none() {
        if let Some(degree) = Few::hub(view, v, rel.dir) {
            view.note_untyped(degree);
        }
        return None;
    }
    let few = Few::of(cx, v, rel.dir, rel, (conditions, scope))?;
    Some((few.neighbors(view), few.by))
}

/// The nodes from which a relationship of the pattern `hop` leads to one of `ends`, each once. `None` if that
/// takes a look at `too_many` relationships, with those that were `looked` at before.
pub(super) fn sources<G: GraphView>(
    seek: &Seek<'_, '_, G>,
    hop: &Hop<'_>,
    ends: Vec<u32>,
    looked: &mut usize,
    too_many: &dyn Fn(usize) -> bool,
) -> Option<Vec<u32>> {
    let ticker = Ticker::new();
    let (view, rel) = (seek.cx.view, hop.rel);
    let dir = rel.dir.reverse();
    let scope = Scope::new(seek.row, seek.slots);
    // With a variable length, the walks of up to `max` relationships. (Those that use one twice are
    // no matches, but may show nodes that are none either.)
    let (min, max) = rel.hops.unwrap_or((1, Some(1)));
    let mut out: Vec<u32> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    if min == 0 {
        out.extend(ends.iter().filter(|&&v| seen.insert(v)));
    }
    let mut level = ends;
    let mut hops = 0;
    while !level.is_empty() && max.is_none_or(|max| hops < max) {
        hops += 1;
        let mut next = Vec::new();
        for v in level {
            ticker.tick();
            let few = Few::of(seek.cx, v, dir, rel, (&hop.types, &scope));
            let count = few
                .as_ref()
                .map_or_else(|| view.degree_along(v, dir), |few| few.count);
            let more = looked.saturating_add(count);
            if too_many(more) {
                return None;
            }
            *looked = more;
            let mut reach = |(u, (tail, head)): Neighbor| {
                if type_fits(rel, view.edge_attrs(tail, head)) && seen.insert(u) {
                    next.push(u);
                }
            };
            let reached = few.map_or_else(|| view.neighbors(v, dir), |few| few.neighbors(view));
            reached.into_iter().for_each(&mut reach);
        }
        out.extend(&next);
        level = next;
    }
    Some(out)
}
