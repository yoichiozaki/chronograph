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
//! **Subqueries in subqueries** take variables of the outer one, or of what is around both. An element that is found for
//! an inner one is a seed for the outer one if a pattern of that binds it. If it is an import of both, it is one that
//! the outer one is asked again for. Each is only concerned by changes of what it reads itself ([`Reads`]).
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
use super::super::exec::{self, Given, MatchOp, Op, Plan, Program, SubPlan};
use super::super::matcher::{Step, type_fits};
use super::super::syntax::{Dir, Expr, RelPat, Span, Statement, SubqueryKind};
use super::super::value::{Slots, V, has_label};
use super::super::view::GraphView;
use super::search::{Changed, Res, Stop, Work};
use super::shape::{Reads, asked_in};
use super::state::rows;
use super::view::HandleView;
use super::{Compiled, still_changed, touches};
use crate::cancel;
use crate::error::Result;
use crate::graph::Snapshot;

type View<'v> = Cx<'v, HandleView<'v>>;

/// A node of the patterns: the slot of its variable, or a number of its own behind the slots.
type Point = usize;

/// The relationships of a way, by their steps, and whether they are followed from start to end.
type Way = Vec<(usize, bool)>;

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
struct AskedStep<'q> {
    span: Span,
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
    /// The variables of its patterns, those from outside first, and what its `RETURN` gives.
    names: &'p [String],
    items: &'p [(Expr, String)],
    steps: Vec<AskedStep<'q>>,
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
    links: Way,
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
        let mut steps: Vec<AskedStep<'q>> = Vec::new();
        let clauses = plan.ops.iter().filter_map(|op| match op {
            Op::Match(m) => Some(m),
            _ => None,
        });
        for m in clauses {
            let MatchOp { plan, sure, .. } = m;
            let first = steps.len();
            for (i, step) in plan.steps.iter().enumerate() {
                let own = layout.width() + steps.len();
                // (The rows of a clause and the paths of a variable length count for a limit.)
                let enter = i == 0 && (!plan.before.is_empty() || limited && first > 0);
                let late = !sure[i];
                steps.push(match step {
                    Step::Start {
                        pat, slot, sure, ..
                    } => AskedStep {
                        span: pat.span,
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
                        AskedStep {
                            span: Span {
                                start: rel.span.start,
                                end: node.span.end,
                            },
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
                                from: steps[first + i - 1].at,
                                rel,
                                slot: *rel_slot,
                                held: rel_slot.is_some() || named,
                            }),
                        }
                    }
                });
            }
        }
        let items = match plan.ops.last() {
            Some(Op::Project(p)) => p.items.as_slice(),
            _ => &[],
        };
        Asked {
            k,
            kind,
            sub,
            names: &layout.names,
            items,
            steps,
            loose: sub.imports.iter().any(|(_, kind)| kind.is_none()),
        }
    }

    fn imported(&self, slot: usize) -> bool {
        slot < self.sub.imports.len()
    }

    /// Whether something before the node of step `s` is matched has bound it.
    fn binds_before(&self, s: usize) -> bool {
        let step = &self.steps[s];
        self.imported(step.at)
            || self.steps[..s].iter().any(|p| p.at == step.at)
            || step.link.as_ref().is_some_and(|l| l.from == step.at)
    }

    /// What a changed element can be for step `s`.
    fn roles(&self, s: usize) -> impl Iterator<Item = Role> {
        let step = &self.steps[s];
        let bound = self.binds_before(s);
        let link = step.link.as_ref();
        let long = |link: &Link<'_>| link.rel.hops.is_some();
        // (A row with this very relationship is evaluated anew in any case.)
        let edge = |link: &Link<'_>| {
            long(link) || step.early || !link.slot.is_some_and(|r| self.imported(r))
        };
        [
            (Role::Edge, link.is_some_and(edge)),
            (Role::Node, !bound),
            (Role::Checked, bound && step.node_fails && link.is_some()),
            (Role::Within, link.is_some_and(|l| l.held && long(l))),
        ]
        .into_iter()
        .filter_map(|(role, can)| can.then_some(role))
    }

    /// The last step before anything but step `s` itself can have raised an error, given that `s`
    /// has bound the seed.
    fn reach(&self, s: usize) -> usize {
        let mut reach = s;
        if self.steps[s].early || self.steps[s].late {
            return reach;
        }
        for (t, step) in self.steps.iter().enumerate().skip(s + 1) {
            if step.enter || step.early {
                break;
            }
            reach = t;
            if step.late {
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
        self.steps.iter().enumerate().all(|(t, step)| {
            let asked = step.at == at && t <= reach && (t != s || !step.early);
            !asked || step.labels.iter().all(|l| has_label(attrs, l))
        })
    }

    /// The ways to the nearest imports from a seed that is `role` at step `s`.
    fn ways(&self, s: usize, role: Role) -> Ways {
        let reach = self.reach(s);
        let step = &self.steps[s];
        let mut routes = Vec::new();
        // The points found, each with the seed's end where the way starts and the way.
        let mut found: Vec<(Point, bool, Way)> = Vec::new();
        match (role, &step.link) {
            (Role::Node, _) => found.push((step.at, true, Vec::new())),
            (_, Some(link)) => {
                found.push((link.from, false, Vec::new()));
                if role != Role::Checked && !step.early && link.from != step.at {
                    found.push((step.at, true, Vec::new()));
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
                for (t, step) in self.steps.iter().enumerate().take(reach + 1) {
                    let Some(link) = &step.link else { continue };
                    // (What step `s` itself reaches from the start of its relationship is known.)
                    let back = link.from != at;
                    let to = if back { link.from } else { step.at };
                    let leads = step.at == at || link.from == at;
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

    /// The elements to ask about again because of `seed`: the import, by its number, and its values.
    /// `None` if there are no `ways` to one.
    fn values(
        &mut self,
        asked: &Asked<'_, '_>,
        ways: &Ways,
        seed: Seed<'_>,
    ) -> Res<Option<(usize, Vec<V>)>> {
        let view = self.cx.view;
        let mut best: Option<(usize, usize, Vec<V>)> = None;
        for route in &ways.routes {
            let mut nodes = if route.ahead { seed.ends } else { seed.starts }.to_vec();
            let mut edges = Vec::new();
            for &(t, forward) in &route.links {
                let step = &asked.steps[t];
                let link = step.link.as_ref().expect("a relationship");
                let (dir, to) = if forward {
                    (link.rel.dir, step.at)
                } else {
                    (link.rel.dir.reverse(), link.from)
                };
                (nodes, edges) = self.follow(&nodes, link.rel, dir, None)?;
                nodes.retain(|&v| asked.labels_fit(view, (seed.s, ways.reach), to, v));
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
    fn insert(&mut self, value: &V, view: &HandleView<'_>) {
        match value {
            V::Node(v) => self.nodes.insert(*v),
            V::Edge(a, b) => self.edges.insert(view.key(*a, *b)),
            _ => false,
        };
    }

    /// These and `changed`, unless that has them already.
    fn with(&self, changed: &Changed, target: &Snapshot) -> Option<Changed> {
        let (nodes, edges) = changed.sets();
        (!self.nodes.is_subset(nodes) || !self.edges.is_subset(edges))
            .then(|| Changed::new(nodes | &self.nodes, edges | &self.edges, target))
    }
}

/// What the changes lead to where subqueries are asked: in the query itself, or within a subquery.
#[derive(Default)]
struct Found {
    /// The elements that count as changed there.
    all: Elements,
    /// Those of them that an expression can have taken from the list of another subquery.
    loose: Elements,
    /// Within a subquery: the values that its variables from outside have, by their numbers. They count as
    /// changed where that is asked.
    imports: Vec<(usize, V)>,
    /// Values that may come from one of these, but nobody knows from which: as part of a list, for example.
    aside: Vec<V>,
}

/// The subqueries of a query while an update looks for the rows that have to ask them again.
struct Marks<'s, 'v> {
    cx: [&'s View<'v>; 2],
    work: &'s mut Work,
    versions: [&'s Snapshot; 2],
    /// What each subquery reads.
    reads: &'s BTreeMap<usize, Reads>,
    /// The parts of every subquery, by its number.
    asked: &'s [Vec<Asked<'v, 'v>>],
    /// The subqueries within each of them, and the one that it is in.
    within: &'s [Vec<usize>],
    parents: &'s [Option<usize>],
    /// The most that an evaluation of the second version from scratch does in subqueries.
    most: u64,
}

/// A subquery whose answers are looked at.
struct Turn<'t> {
    k: usize,
    /// What counts as changed within the subquery.
    seeds: &'t Changed,
    /// What counts as changed where it is asked, also without the subqueries there.
    known: &'t Changed,
    /// The subquery that it is in.
    inside: Option<usize>,
    found: &'t mut Found,
    /// The imports with their values that have been looked at.
    done: HashSet<(usize, bool, (u32, u32))>,
}

/// Where a changed element is in a pattern.
#[derive(Clone, Copy)]
struct Seed<'s> {
    /// The step that binds it.
    s: usize,
    /// The number of the version.
    i: usize,
    /// The nodes where the relationship of the step starts and ends then.
    starts: &'s [u32],
    ends: &'s [u32],
}

/// The elements that count as changed besides `changed` in an update from the first of the `versions` to the
/// second, those of `cx`: some import of every subquery whose answer may differ. `None` if there
/// are no such elements.
pub(crate) fn mark(
    cx: [&View<'_>; 2],
    query: &Compiled,
    changed: &Changed,
    versions: [&Snapshot; 2],
    work: &mut Work,
) -> Res<Option<Changed>> {
    let program: &Program<'_> = cx[0].program.expect("a planned query");
    if changed.is_empty() || program.subs.iter().all(Option::is_none) {
        return Ok(None);
    }
    let stmt = &query.stmt;
    let asked = all_asked(program, &stmt.kinds);
    let within = within(stmt);
    let mut marks = Marks {
        cx,
        work,
        versions,
        reads: &query.reads.within,
        asked: &asked,
        within: &within,
        parents: &parents(&within),
        most: super::bound(program, versions[1]).1,
    };
    let found = marks.level(None, &asked_in(&stmt.parts), changed)?;
    Ok(found.all.with(changed, versions[1]))
}

/// The steps of subqueries that no relationships lead from to a variable from outside, each with the number of its
/// subquery: [`mark`] gives up for whatever changes there. (What is within a subquery that is the same for all rows
/// matters only if the answer of that changes.)
pub(crate) fn steps_that_rebuild(stmt: &Statement, program: &Program<'_>) -> Vec<(usize, Span)> {
    let asked = all_asked(program, &stmt.kinds);
    let parents = parents(&within(stmt));
    let alone = |k: usize| asked[k].iter().any(|part| part.sub.imports.is_empty());
    let mut out = Vec::new();
    for (k, parts) in asked.iter().enumerate() {
        if std::iter::successors(Some(k), |&k| parents[k]).any(alone) {
            continue;
        }
        for part in parts {
            let leads_nowhere = |s: &usize| {
                part.roles(*s)
                    .any(|role| part.ways(*s, role).routes.is_empty())
            };
            let steps = (0..part.steps.len()).filter(leads_nowhere);
            out.extend(steps.map(|s| (k, part.steps[s].span)));
        }
    }
    out
}

/// The numbers of the subqueries within each one.
fn within(stmt: &Statement) -> Vec<Vec<usize>> {
    let each = stmt.subqueries.iter();
    each.map(|q| asked_in(&q.parts)).collect()
}

/// The parts of every subquery of `program`, by its number.
fn all_asked<'p, 'q>(program: &'p Program<'q>, kinds: &[SubqueryKind]) -> Vec<Vec<Asked<'p, 'q>>> {
    let limited = program.options.max_rows.is_some();
    let subs = program.subs.iter().zip(kinds).enumerate();
    let parts = subs.map(|(k, (sub, kind))| {
        let sub = sub
            .iter()
            .flat_map(|sub| sub.parts.iter().map(move |plan| (sub, plan)));
        sub.map(|part| Asked::new(k, *kind, part, limited))
            .collect()
    });
    parts.collect()
}

/// The slot in the patterns of a subquery with these `parts` of a variable that one within it takes from there.
/// `None` if something else may have the name: a column of a `RETURN`, or a variable of a list comprehension.
fn slot(parts: &[Asked<'_, '_>], (name, kind): &Given) -> Option<usize> {
    kind.as_ref()?;
    let is_other =
        |(e, column): &(Expr, String)| column == name && !matches!(e, Expr::Var(v) if v == name);
    if parts.iter().any(|part| part.items.iter().any(is_other)) {
        return None;
    }
    let mut names = parts.iter().map(|part| part.names);
    names.find_map(|names| names.iter().position(|v| v == name))
}

/// The subquery that each one is in, given the subqueries `within` each.
fn parents(within: &[Vec<usize>]) -> Vec<Option<usize>> {
    let mut out = vec![None; within.len()];
    for (k, inner) in within.iter().enumerate() {
        inner.iter().for_each(|&i| out[i] = Some(k));
    }
    out
}

impl Marks<'_, '_> {
    /// Finds what counts as changed besides `known` where the subqueries `asked` are asked, `inside` of another one or
    /// in the query itself.
    fn level(&mut self, inside: Option<usize>, asked: &[usize], known: &Changed) -> Res<Found> {
        let [old, target] = self.versions;
        let mut found = Found::default();
        // The elements of a list are read outside of its subquery, and what other subqueries ask about them there as
        // well: those that come later in the text, which have the higher numbers. So these are first. (All else in a
        // subquery depends on what it reads itself.)
        for &k in asked.iter().rev() {
            let Some(first) = self.asked[k].first() else {
                continue;
            };
            let own = if first.kind == SubqueryKind::Comprehension {
                found.loose.with(known, target)
            } else {
                let (nodes, edges) = known.sets();
                let sets = (nodes.clone(), edges.clone());
                Some(still_changed(sets, [old, target], &self.reads[&k]))
            };
            let own = own.as_ref().unwrap_or(known);
            let within = self.within;
            let inner = self.level(Some(k), &within[k], own)?;
            let seeds = inner.all.with(own, target);
            let mut turn = Turn {
                k,
                seeds: seeds.as_ref().unwrap_or(own),
                known,
                inside,
                found: &mut found,
                done: HashSet::new(),
            };
            for (import, value) in &inner.imports {
                self.note(&mut turn, Some(*import), value)?;
            }
            for value in &inner.aside {
                self.note(&mut turn, None, value)?;
            }
            for part in &self.asked[k] {
                self.ask(part, &mut turn)?;
            }
        }
        Ok(found)
    }

    /// Marks `value`, which an import of the subquery has (`None`: or a part of one), unless that counts as changed
    /// already or the answer is the same.
    fn note(&mut self, turn: &mut Turn<'_>, import: Option<usize>, value: &V) -> Res<()> {
        let view = self.cx[1].view;
        let (edge, key) = match value {
            V::Edge(a, b) => (true, view.key(*a, *b)),
            V::Node(v) => (false, (*v, *v)),
            _ => return Ok(()),
        };
        let known = if edge {
            turn.known.edge(key)
        } else {
            turn.known.node(key.0)
        };
        let number = import.unwrap_or(usize::MAX);
        if known || !turn.done.insert((number, edge, key)) {
            return Ok(());
        }
        let asked = &self.asked[turn.k][0];
        let imports = &asked.sub.imports;
        if let (Some(_), [(name, _)]) = (import, &imports[..]) {
            let row = HashMap::from([(name.clone(), value.clone())]);
            if !self.differs(asked, &row, turn.seeds)? {
                return Ok(());
            }
        }
        let found = &mut *turn.found;
        if asked.loose || import.is_none() {
            found.loose.insert(value, view);
        }
        let Some(outer) = turn.inside.map(|k| &self.asked[k]) else {
            found.all.insert(value, view);
            return Ok(());
        };
        let slot = import.and_then(|i| slot(outer, &imports[i]));
        match slot {
            Some(slot) if outer[0].imported(slot) => found.imports.push((slot, value.clone())),
            _ => {
                found.all.insert(value, view);
                if slot.is_none() && !outer[0].sub.imports.is_empty() {
                    found.aside.push(value.clone());
                }
            }
        }
        Ok(())
    }

    /// Marks an import of `asked` for every one of the seeds that it can bind.
    fn ask(&mut self, asked: &Asked<'_, '_>, turn: &mut Turn<'_>) -> Res<()> {
        let seeds = turn.seeds;
        let mut ways: HashMap<(usize, Role), Ways> = HashMap::new();
        for i in [0, 1] {
            let cx = self.cx[i];
            let view = cx.view;
            for (s, step) in asked.steps.iter().enumerate() {
                let roles: Vec<Role> = asked.roles(s).collect();
                for &(a, b) in &seeds.edges {
                    let link = step.link.as_ref();
                    let Some(link) = link.filter(|_| roles.contains(&Role::Edge)) else {
                        break;
                    };
                    if view.edge_weight(a, b).is_none() {
                        continue;
                    }
                    let edge = view.edge(a, b);
                    if !type_fits(link.rel, view.edge_attrs(edge.0, edge.1)) {
                        continue;
                    }
                    let single = link.rel.hops.is_none();
                    let ways = ways
                        .entry((s, Role::Edge))
                        .or_insert_with(|| asked.ways(s, Role::Edge));
                    for (cur, next) in super::search::ways(view, edge, link.rel.dir) {
                        let near = (s, ways.reach);
                        let (starts, ends) = if single {
                            if !asked.labels_fit(view, near, step.at, next) {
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
                            let (starts, ends) = (&starts, &ends);
                            self.follow(asked, ways, Seed { s, i, starts, ends }, turn)?;
                        }
                    }
                }
                for &v in &seeds.nodes {
                    if !view.has_node(v) {
                        continue;
                    }
                    let has_labels = {
                        let attrs = view.node_attrs(v);
                        step.labels.iter().all(|l| has_label(attrs, l))
                    };
                    if has_labels && roles.contains(&Role::Node) {
                        let ways = ways
                            .entry((s, Role::Node))
                            .or_insert_with(|| asked.ways(s, Role::Node));
                        let (starts, ends) = (&[], &[v]);
                        self.follow(asked, ways, Seed { s, i, starts, ends }, turn)?;
                    }
                    let Some(link) = &step.link else { continue };
                    let back = link.rel.dir.reverse();
                    if has_labels && roles.contains(&Role::Checked) {
                        let ways = ways
                            .entry((s, Role::Checked))
                            .or_insert_with(|| asked.ways(s, Role::Checked));
                        let mut walk = Walk {
                            cx,
                            work: &mut *self.work,
                        };
                        let (starts, _) = walk.follow(&[v], link.rel, back, None)?;
                        if !starts.is_empty() {
                            let (starts, ends) = (&starts, &[]);
                            self.follow(asked, ways, Seed { s, i, starts, ends }, turn)?;
                        }
                    }
                    if roles.contains(&Role::Within) {
                        let ways = ways
                            .entry((s, Role::Within))
                            .or_insert_with(|| asked.ways(s, Role::Within));
                        let (starts, ends) = around(cx, self.work, (v, v), link.rel)?;
                        let (starts, ends) = (&starts, &ends);
                        self.follow(asked, ways, Seed { s, i, starts, ends }, turn)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Marks what `seed` leads to.
    fn follow(
        &mut self,
        asked: &Asked<'_, '_>,
        ways: &Ways,
        seed: Seed<'_>,
        turn: &mut Turn<'_>,
    ) -> Res<()> {
        let mut walk = Walk {
            cx: self.cx[seed.i],
            work: &mut *self.work,
        };
        walk.count(1)?;
        let Some((import, values)) = walk.values(asked, ways, seed)? else {
            return self.everywhere(turn);
        };
        for value in values {
            self.note(turn, Some(import), &value)?;
        }
        Ok(())
    }

    /// What seeds mean that lead to no import: the answer may be another one for every row. If it is asked within a
    /// subquery that is the same for all rows, only the answer of that matters.
    fn everywhere(&mut self, turn: &Turn<'_>) -> Res<()> {
        let mut reason = "a change in a subquery can concern every row: no relationship of its patterns \
                          leads from there to a variable from outside";
        let nothing = Changed::default();
        let mut next = Some((turn.k, turn.seeds));
        while let Some((k, seeds)) = next {
            if self.asked[k][0].sub.imports.is_empty() {
                if !self.has_another_answer(k, seeds)? {
                    return Ok(());
                }
                reason = "the answer of a subquery that is the same for all rows has changed";
            }
            next = self.parents[k].map(|k| (k, &nothing));
        }
        Err(Stop::Everywhere(reason))
    }

    /// Whether the answer of subquery `k`, which is the same for all rows, has changed or holds one of `seeds`.
    fn has_another_answer(&mut self, k: usize, seeds: &Changed) -> Res<bool> {
        let [before, after] = self.cx;
        // (If the first version has not asked for the answer, no row depends on it.)
        let Some(old) = before.program.and_then(|p| p.kept_answer(k)) else {
            return Ok(false);
        };
        let slots = Slots::default();
        let program = after.program.expect("a planned query");
        let allowed = program.allowed.replace(self.most);
        let new = exec::answer(after, self.asked[k][0].kind, k, &Scope::new(&[], &slots));
        if program.is_spent() {
            return Err(Stop::Budget);
        }
        program.allowed.set(allowed);
        // (An evaluation from scratch goes on with the answer, so the budget is not for that.)
        self.work.add_beside(program.work.take());
        Ok(self.is_another(&Ok(old), &new, seeds))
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
