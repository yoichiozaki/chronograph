//! The rows whose subqueries an update has to ask again.
//!
//! What a subquery answers depends on the version and on the nodes and relationships that it takes
//! from outside, its *imports*. So the answer is treated like the degree of a node: where it may
//! differ between the two versions, one of the imports counts as changed. The delta queries (see
//! [`super::search`]) then evaluate every row that holds this element again, on both versions.
//!
//! [`mark`] finds these elements from the changes. A changed element that a step of the subquery
//! can bind is a seed, and the relationships of the patterns lead from there to the nearest import.
//! Conditions are not checked on the way, so that some elements are found in vain. With one import
//! the answers of both versions are compared, and an element with the same answer is left out: a
//! second match of an `EXISTS` changes no row.
//!
//! **Errors.** A query raises an error of a subquery also where the match would fail later. So what
//! leads from the seed to the import has to be checked before anything can raise an error,
//! or the change can concern rows that the relationships do not lead to.
//!
//! If nothing leads to an import, the change can concern every row, and the version is evaluated as
//! a whole ([`Stop::Everywhere`]). A subquery without imports has one answer for all rows: that
//! is compared first.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::eval::{Cx, Scope};
use super::super::exec::{self, MatchOp, Op, Plan, Program, SubPlan};
use super::super::matcher::{Step, type_fits};
use super::super::syntax::{Dir, RelPat, SubqueryKind};
use super::super::value::{Slots, V, has_label};
use super::super::view::GraphView;
use super::search::{Changed, Res, Stop, Work};
use super::state::rows;
use super::touches;
use super::view::HandleView;
use crate::cancel;
use crate::error::Result;
use crate::graph::Snapshot;

type View<'v> = Cx<'v, HandleView<'v>>;

/// A node of the patterns: the slot of its variable, or a number of its own behind the slots.
type Point = usize;

/// The relationships of a way, by their steps, and whether they are followed from start to end.
type Links = Vec<(usize, bool)>;

/// The nodes that a relationship leads to, and the edges that it takes there.
type Reached = (Vec<u32>, Vec<(u32, u32)>);

/// A relationship of a pattern.
struct Link<'q> {
    from: Point,
    rel: &'q RelPat,
    /// The slot of its variable.
    slot: Option<usize>,
    /// Whether a variable holds the nodes of its trail.
    held: bool,
}

/// A step of the patterns of a subquery, and where an error can come from.
struct Place<'q> {
    at: Point,
    labels: &'q [String],
    link: Option<Link<'q>>,
    /// Whether an error can come before the clause of the step binds anything.
    enter: bool,
    /// Before the step has compared what it binds with what is bound.
    early: bool,
    /// After that.
    late: bool,
    /// Whether checking the properties of the node can raise an error.
    node_fails: bool,
}

/// A subquery, or a part of its `UNION`, with the steps of all of its clauses.
struct Asked<'p, 'q> {
    k: usize,
    kind: SubqueryKind,
    sub: &'p SubPlan<'q>,
    places: Vec<Place<'q>>,
    /// Whether it asks about elements that no pattern may have bound, but an expression may have
    /// taken from a list.
    loose: bool,
}

/// What a changed element is for a step.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Role {
    /// The relationship, or one of its trail.
    Edge,
    /// The node, which nothing before has bound.
    Node,
    /// A node that is not bound, but whose properties are checked.
    Checked,
    /// A node within the trail.
    Within,
}

/// The ways from the elements that a seed fixes to the imports that are nearest to it.
struct Ways {
    /// The last step whose relationships and labels hold for every row that the seed concerns.
    reach: usize,
    routes: Vec<Route>,
}

struct Route {
    /// Whether it starts at the end of the relationship of the seed, and not where that starts.
    ahead: bool,
    links: Links,
    /// The number of the import.
    import: usize,
    /// Whether the import is the last relationship, and not the node that it leads to.
    edge: bool,
}

impl<'p, 'q> Asked<'p, 'q> {
    fn new(
        k: usize,
        kind: SubqueryKind,
        (sub, plan): (&'p SubPlan<'q>, &'p Plan<'q>),
        limited: bool,
    ) -> Self {
        let layout = &plan.layouts[0];
        // Whether using the variable as `wanted` can fail, since something else may be in it.
        let unsure = |slot: Option<usize>, wanted: &str| {
            let import = slot.and_then(|s| sub.imports.get(s));
            import.is_some_and(|(_, kind)| *kind != Some(wanted))
        };
        let mut places: Vec<Place<'q>> = Vec::new();
        let clauses = plan.ops.iter().filter_map(|op| match op {
            Op::Match(m) => Some(m),
            _ => None,
        });
        for m in clauses {
            let MatchOp { plan, sure, .. } = m;
            let first = places.len();
            for (i, step) in plan.steps.iter().enumerate() {
                let own = layout.width() + places.len();
                // (The rows of a clause and the paths of a variable length count for a limit.)
                let enter = i == 0 && (!plan.before.is_empty() || limited && first > 0);
                let late = !sure[i];
                places.push(match step {
                    Step::Start {
                        pat, slot, sure, ..
                    } => Place {
                        at: slot.unwrap_or(own),
                        labels: &pat.labels,
                        link: None,
                        enter,
                        early: !sure || unsure(*slot, "node"),
                        late,
                        node_fails: !sure,
                    },
                    Step::Expand {
                        rel,
                        node,
                        rel_slot,
                        node_slot,
                        rel_sure,
                        node_sure,
                        ..
                    } => {
                        let named = plan.path_at(i).is_some();
                        Place {
                            at: node_slot.unwrap_or(own),
                            labels: &node.labels,
                            enter,
                            early: !rel_sure
                                || !node_sure
                                || unsure(*rel_slot, "relationship")
                                || limited && rel.hops.is_some(),
                            late,
                            node_fails: !node_sure,
                            link: Some(Link {
                                from: places[first + i - 1].at,
                                rel,
                                slot: *rel_slot,
                                held: rel_slot.is_some() || named,
                            }),
                        }
                    }
                });
            }
        }
        Asked {
            k,
            kind,
            sub,
            places,
            loose: sub.imports.iter().any(|(_, kind)| kind.is_none()),
        }
    }

    fn imported(&self, slot: usize) -> bool {
        slot < self.sub.imports.len()
    }

    /// The last step before anything but step `s` itself can have raised an error, given that `s`
    /// has bound the seed.
    fn reach(&self, s: usize) -> usize {
        let mut reach = s;
        if self.places[s].early || self.places[s].late {
            return reach;
        }
        for (t, place) in self.places.iter().enumerate().skip(s + 1) {
            if place.enter || place.early {
                break;
            }
            reach = t;
            if place.late {
                break;
            }
        }
        reach
    }

    /// Whether the node `v` has the labels that the patterns ask for at `at`, as far as they are
    /// checked for every row that a seed at step `s` concerns.
    fn labels_fit(
        &self,
        view: &HandleView<'_>,
        (s, reach): (usize, usize),
        at: Point,
        v: u32,
    ) -> bool {
        let attrs = view.node_attrs(v);
        self.places.iter().enumerate().all(|(t, place)| {
            let asked = place.at == at && t <= reach && (t != s || !place.early);
            !asked || place.labels.iter().all(|l| has_label(attrs, l))
        })
    }

    /// The ways to the nearest imports from a seed that is `role` at step `s`.
    fn ways(&self, s: usize, role: Role) -> Ways {
        let reach = self.reach(s);
        let place = &self.places[s];
        let mut routes = Vec::new();
        // The points found, each with the seed's end where the way starts and the way.
        let mut found: Vec<(Point, bool, Links)> = Vec::new();
        match (role, &place.link) {
            (Role::Node, _) => found.push((place.at, true, Vec::new())),
            (_, Some(link)) => {
                found.push((link.from, false, Vec::new()));
                if role != Role::Checked && !place.early && link.from != place.at {
                    found.push((place.at, true, Vec::new()));
                }
            }
            (_, None) => {}
        }
        let mut level = 0..found.len();
        loop {
            for (at, ahead, links) in &found[level.clone()] {
                if self.imported(*at) {
                    routes.push(Route {
                        ahead: *ahead,
                        links: links.clone(),
                        import: *at,
                        edge: false,
                    });
                }
            }
            if !routes.is_empty() || level.is_empty() {
                return Ways { reach, routes };
            }
            let mut next = Vec::new();
            for i in level {
                let (at, ahead, links) = found[i].clone();
                for (t, place) in self.places.iter().enumerate().take(reach + 1) {
                    let Some(link) = &place.link else { continue };
                    // (What step `s` itself reaches from the start of its relationship is known.)
                    let back = link.from != at;
                    let to = if back { link.from } else { place.at };
                    let leads = place.at == at || link.from == at;
                    if !leads || t == s && !(role == Role::Node && back) {
                        continue;
                    }
                    let mut links = links.clone();
                    links.push((t, !back));
                    if let Some(slot) = link.slot
                        && self.imported(slot)
                        && link.rel.hops.is_none()
                    {
                        routes.push(Route {
                            ahead,
                            links,
                            import: slot,
                            edge: true,
                        });
                    } else if !found.iter().chain(&next).any(|(p, ..)| *p == to) {
                        next.push((to, ahead, links));
                    }
                }
            }
            if !routes.is_empty() {
                return Ways { reach, routes };
            }
            level = found.len()..found.len() + next.len();
            found.append(&mut next);
        }
    }
}

/// Looks for the imports that the changes lead to, on one version.
struct Walk<'s, 'v> {
    cx: &'s View<'v>,
    work: &'s mut Work,
}

impl Walk<'_, '_> {
    /// The nodes that `rel` leads to from `starts`, and the relationships that it takes there, with a
    /// number of hops between those given (`None`: those of `rel`).
    fn follow(
        &mut self,
        starts: &[u32],
        rel: &RelPat,
        dir: Dir,
        hops: Option<(u64, Option<u64>)>,
    ) -> Res<Reached> {
        let view = self.cx.view;
        let (min, max) = hops.or(rel.hops).unwrap_or((1, Some(1)));
        let (mut nodes, mut edges) = (Vec::new(), Vec::new());
        let mut seen = HashSet::new();
        if min == 0 {
            nodes.extend(starts.iter().filter(|v| seen.insert(**v)));
        }
        let mut level = starts.to_vec();
        let mut n = 0;
        while !level.is_empty() && max.is_none_or(|max| n < max) {
            n += 1;
            let mut next = Vec::new();
            for v in level {
                for (u, edge) in view.typed_arcs(v, rel, dir) {
                    self.count(1)?;
                    if type_fits(rel, view.edge_attrs(edge.0, edge.1)) {
                        edges.push(edge);
                        if seen.insert(u) {
                            next.push(u);
                        }
                    }
                }
            }
            nodes.extend(&next);
            level = next;
        }
        Ok((nodes, edges))
    }

    fn count(&mut self, units: u64) -> Res<()> {
        cancel::poll();
        self.work.add(units)
    }

    /// The elements to ask about again if the seed at step `s` fixes the nodes `starts` where its
    /// relationship starts and `ends` where that ends: the import, by its number, and its values.
    /// `None` if there are no `ways` to one.
    fn values(
        &mut self,
        asked: &Asked<'_, '_>,
        s: usize,
        ways: &Ways,
        starts: &[u32],
        ends: &[u32],
    ) -> Res<Option<(usize, Vec<V>)>> {
        let view = self.cx.view;
        let mut best: Option<(usize, usize, Vec<V>)> = None;
        for route in &ways.routes {
            let mut nodes = if route.ahead { ends } else { starts }.to_vec();
            let mut edges = Vec::new();
            for &(t, forward) in &route.links {
                let place = &asked.places[t];
                let link = place.link.as_ref().expect("a relationship");
                let (dir, to) = if forward {
                    (link.rel.dir, place.at)
                } else {
                    (link.rel.dir.reverse(), link.from)
                };
                (nodes, edges) = self.follow(&nodes, link.rel, dir, None)?;
                nodes.retain(|&v| asked.labels_fit(view, (s, ways.reach), to, v));
            }
            let values: Vec<V> = if route.edge {
                edges.iter().map(|&(a, b)| V::Edge(a, b)).collect()
            } else {
                nodes.iter().map(|&v| V::Node(v)).collect()
            };
            // Of several imports, the one that is in fewer rows as far as its relationships say.
            let rows = nodes.iter().map(|&v| view.degree(v)).sum();
            if best.as_ref().is_none_or(|(least, ..)| rows < *least) {
                best = Some((rows, route.import, values));
            }
        }
        Ok(best.map(|(_, import, values)| (import, values)))
    }
}

/// Nodes, and edges by their storage keys.
#[derive(Default)]
struct Elements {
    nodes: HashSet<u32>,
    edges: HashSet<(u32, u32)>,
}

impl Elements {
    fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.edges.is_empty()
    }

    fn insert(&mut self, value: &V, view: &HandleView<'_>) {
        match value {
            V::Node(v) => self.nodes.insert(*v),
            V::Edge(a, b) => self.edges.insert(view.key(*a, *b)),
            _ => false,
        };
    }

    fn extend(&mut self, more: &Elements) {
        self.nodes.extend(&more.nodes);
        self.edges.extend(&more.edges);
    }

    fn into_changed(self, target: &Snapshot) -> Changed {
        Changed::new(self.nodes, self.edges, target)
    }
}

/// The subqueries of a query while an update looks for the rows that have to ask them again.
struct Marks<'s, 'v> {
    cx: [&'s View<'v>; 2],
    work: &'s mut Work,
    /// What has changed by itself.
    changed: &'s Changed,
    /// The most that an evaluation of the second version from scratch does in subqueries.
    most: u64,
    found: Elements,
    /// Those of them that an expression can have taken from the list of another subquery, by the number of the
    /// subquery that asks about them.
    loose: BTreeMap<usize, Elements>,
}

/// The elements that count as changed besides `changed` in an update to `target` from the version of
/// `cx[0]` to that of `cx[1]`: some import of every subquery whose answer may differ. `None` if there
/// are no such elements.
pub(crate) fn mark(
    cx: [&View<'_>; 2],
    kinds: &[SubqueryKind],
    changed: &Changed,
    target: &Snapshot,
    work: &mut Work,
) -> Res<Option<Changed>> {
    let program: &Program<'_> = cx[0].program.expect("a planned query");
    let limited = program.options.max_rows.is_some();
    let most = super::bound(program, target).1;
    let subs = program.subs.iter().enumerate();
    let asked: Vec<Asked> = subs
        .filter_map(|(k, sub)| Some((k, sub.as_ref()?)))
        .flat_map(|(k, sub)| sub.parts.iter().map(move |plan| (k, (sub, plan))))
        .map(|(k, part)| Asked::new(k, kinds[k], part, limited))
        .collect();
    if asked.is_empty() || changed.is_empty() {
        return Ok(None);
    }
    let mut marks = Marks {
        cx,
        work,
        changed,
        most,
        found: Elements::default(),
        loose: BTreeMap::new(),
    };
    for asked in &asked {
        marks.ask(asked, changed)?;
    }
    // The elements of a list are read outside of its subquery, and what other subqueries ask about them there as
    // well: those that come later in the text, which have the higher numbers. (All else in a subquery depends on what
    // it matches alone.)
    let lists = asked.iter().rev();
    for asked in lists.filter(|asked| asked.kind == SubqueryKind::Comprehension) {
        let mut seeds = Elements::default();
        let behind = marks.loose.range(asked.k + 1..);
        behind.for_each(|(_, found)| seeds.extend(found));
        if !seeds.is_empty() {
            marks.ask(asked, &seeds.into_changed(target))?;
        }
    }
    let found = marks.found;
    Ok((!found.is_empty()).then(|| changed.with(&found.into_changed(target), target)))
}

impl Marks<'_, '_> {
    /// Marks an import of `asked` for every one of `seeds` that it can bind, unless that has changed by itself.
    fn ask(&mut self, asked: &Asked<'_, '_>, seeds: &Changed) -> Res<()> {
        let mut ways: HashMap<(usize, Role), Ways> = HashMap::new();
        let mut done: HashSet<(usize, bool, (u32, u32))> = HashSet::new();
        for i in [0, 1] {
            let cx = self.cx[i];
            let view = cx.view;
            for (s, place) in asked.places.iter().enumerate() {
                let bound = asked.imported(place.at)
                    || asked.places[..s].iter().any(|p| p.at == place.at)
                    || place.link.as_ref().is_some_and(|l| l.from == place.at);
                for &(a, b) in &seeds.edges {
                    let Some(link) = &place.link else { break };
                    if view.edge_weight(a, b).is_none() {
                        continue;
                    }
                    let edge = view.edge(a, b);
                    if !type_fits(link.rel, view.edge_attrs(edge.0, edge.1)) {
                        continue;
                    }
                    let single = link.rel.hops.is_none();
                    // (A row with this very relationship is evaluated anew in any case.)
                    if single && !place.early && link.slot.is_some_and(|r| asked.imported(r)) {
                        continue;
                    }
                    let ways = ways
                        .entry((s, Role::Edge))
                        .or_insert_with(|| asked.ways(s, Role::Edge));
                    for (cur, next) in super::search::ways(view, edge, link.rel.dir) {
                        let near = (s, ways.reach);
                        let (starts, ends) = if single {
                            if !asked.labels_fit(view, near, place.at, next) {
                                continue;
                            }
                            (vec![cur], vec![next])
                        } else {
                            around(cx, self.work, (cur, next), link.rel)?
                        };
                        let starts: Vec<u32> = starts
                            .into_iter()
                            .filter(|&v| asked.labels_fit(view, near, link.from, v))
                            .collect();
                        if !starts.is_empty() {
                            self.found(asked, s, i, ways, (&starts, &ends), seeds, &mut done)?;
                        }
                    }
                }
                for &v in &seeds.nodes {
                    if !view.has_node(v) {
                        continue;
                    }
                    let has_labels = {
                        let attrs = view.node_attrs(v);
                        place.labels.iter().all(|l| has_label(attrs, l))
                    };
                    if has_labels && !bound {
                        let ways = ways
                            .entry((s, Role::Node))
                            .or_insert_with(|| asked.ways(s, Role::Node));
                        self.found(asked, s, i, ways, (&[], &[v]), seeds, &mut done)?;
                    }
                    let Some(link) = &place.link else { continue };
                    let back = link.rel.dir.reverse();
                    if has_labels && bound && place.node_fails {
                        let ways = ways
                            .entry((s, Role::Checked))
                            .or_insert_with(|| asked.ways(s, Role::Checked));
                        let mut walk = Walk {
                            cx,
                            work: &mut *self.work,
                        };
                        let (starts, _) = walk.follow(&[v], link.rel, back, None)?;
                        if !starts.is_empty() {
                            self.found(asked, s, i, ways, (&starts, &[]), seeds, &mut done)?;
                        }
                    }
                    if link.held && link.rel.hops.is_some() {
                        let ways = ways
                            .entry((s, Role::Within))
                            .or_insert_with(|| asked.ways(s, Role::Within));
                        let (starts, ends) = around(cx, self.work, (v, v), link.rel)?;
                        self.found(asked, s, i, ways, (&starts, &ends), seeds, &mut done)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Marks what a seed at step `s` on version `i` leads to, given the nodes where its relationship
    /// starts and ends.
    #[allow(clippy::too_many_arguments)]
    fn found(
        &mut self,
        asked: &Asked<'_, '_>,
        s: usize,
        i: usize,
        ways: &Ways,
        (starts, ends): (&[u32], &[u32]),
        seeds: &Changed,
        done: &mut HashSet<(usize, bool, (u32, u32))>,
    ) -> Res<()> {
        let view = self.cx[i].view;
        let mut walk = Walk {
            cx: self.cx[i],
            work: &mut *self.work,
        };
        walk.count(1)?;
        let Some((import, values)) = walk.values(asked, s, ways, starts, ends)? else {
            return self.everywhere(asked, seeds);
        };
        for value in values {
            let (edge, key) = match value {
                V::Edge(a, b) => (true, view.key(a, b)),
                V::Node(v) => (false, (v, v)),
                _ => continue,
            };
            let known = if edge {
                self.changed.edge(key)
            } else {
                self.changed.node(key.0)
            };
            if known || !done.insert((import, edge, key)) {
                continue;
            }
            if let [(name, _)] = &asked.sub.imports[..] {
                let row = HashMap::from([(name.clone(), value.clone())]);
                if !self.differs(asked, &row, seeds)? {
                    continue;
                }
            }
            self.found.insert(&value, view);
            if asked.loose {
                self.loose.entry(asked.k).or_default().insert(&value, view);
            }
        }
        Ok(())
    }

    /// What `seeds` mean that lead to no import.
    fn everywhere(&mut self, asked: &Asked<'_, '_>, seeds: &Changed) -> Res<()> {
        if !asked.sub.imports.is_empty() {
            return Err(Stop::Everywhere(
                "a change in a subquery can concern every row: no relationship of its patterns \
                 leads from there to a variable from outside",
            ));
        }
        let [before, after] = self.cx;
        // (If the first version has not asked for the answer, no row depends on it.)
        let Some(old) = before.program.and_then(|p| p.kept_answer(asked.k)) else {
            return Ok(());
        };
        let slots = Slots::default();
        let program = after.program.expect("a planned query");
        let allowed = program.allowed.replace(self.most);
        let new = exec::answer(after, asked.kind, asked.k, &Scope::new(&[], &slots));
        if program.is_spent() {
            return Err(Stop::Budget);
        }
        program.allowed.set(allowed);
        // (An evaluation from scratch goes on with the answer, so the budget is not for that.)
        self.work.add_beside(program.work.take());
        if self.is_another(&Ok(old), &new, seeds) {
            return Err(Stop::Everywhere(
                "the answer of a subquery that is the same for all rows has changed",
            ));
        }
        Ok(())
    }

    /// Whether the answer of a subquery to a row with the variables `row` may be another one on the
    /// second version than on the first, or holds one of `seeds`.
    fn differs(
        &mut self,
        asked: &Asked<'_, '_>,
        row: &HashMap<String, V>,
        seeds: &Changed,
    ) -> Res<bool> {
        let slots = Slots::default();
        let scope = Scope {
            aliases: Some(row),
            ..Scope::new(&[], &slots)
        };
        let mut answers = Vec::with_capacity(2);
        for cx in self.cx {
            answers.push(exec::answer(cx, asked.kind, asked.k, &scope));
            self.work.subqueries(cx)?;
        }
        Ok(self.is_another(&answers[0], &answers[1], seeds))
    }

    /// Whether `new`, the answer of the second version, is another one than `old`, or holds one of `seeds`.
    fn is_another(&self, old: &Result<V>, new: &Result<V>, seeds: &Changed) -> bool {
        match (old, new) {
            (Ok(old), Ok(new)) => {
                rows(std::slice::from_ref(old), std::slice::from_ref(new)).is_ne()
                    || touches(old, seeds, self.cx[1].view)
            }
            (old, new) => old.is_ok() != new.is_ok(),
        }
    }
}

/// The nodes where a trail of `rel` along the edge from `cur` to `next` can start and end. (With the
/// same node twice: a trail through that node.)
fn around(
    cx: &View<'_>,
    work: &mut Work,
    (cur, next): (u32, u32),
    rel: &RelPat,
) -> Res<(Vec<u32>, Vec<u32>)> {
    let (_, max) = rel.hops.unwrap_or((1, Some(1)));
    if max == Some(0) {
        return Ok((Vec::new(), Vec::new()));
    }
    let hops = Some((0, max.map(|max| max - u64::from(cur != next))));
    let mut walk = Walk { cx, work };
    let (starts, _) = walk.follow(&[cur], rel, rel.dir.reverse(), hops)?;
    let (ends, _) = walk.follow(&[next], rel, rel.dir, hops)?;
    Ok((starts, ends))
}
