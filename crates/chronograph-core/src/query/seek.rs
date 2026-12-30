//! Finding the nodes a pattern can start with, instead of trying every node of the graph.
//!
//! A search for the matches of a pattern goes through the nodes that its first node can be. Where
//! the checks of that node ask for an ID, a label, or a value or range of values of an attribute,
//! the nodes that pass are found directly, through the symbol table or an index
//! ([`crate::lookup`]). Where nothing is asked of the first node itself but the pattern leads from
//! it to one that is bound, or that is found this way, the search takes the nodes from which the
//! relationships of the pattern lead there. The same goes for a relationship with a type or with the
//! value of an attribute: an index names those that have it, and their ends lead back to the first
//! node.
//!
//! Either way gives *candidates*: every node that the check accepts, and perhaps others. The search
//! makes all of its checks on them, in the usual order, and takes them in ID order like it takes
//! all nodes. So the matches are the same, in the same order, and so are the errors: a node is
//! left out only if it fails the check in question, and only if none of the checks made before it
//! can raise an error ([`Planner::sure`]). An operand whose own evaluation fails is not used
//! either: trying the nodes then raises the error if any node gets that far.
//!
//! The nodes that a list names are found one by one and have to be sorted. That does not pay for a
//! list that is long compared with the nodes that are left to try, which are asked whether they are in
//! it instead ([`super::lists`]).

mod plan;
mod rels;
mod words;

use std::ops::Range;

pub(crate) use plan::Planner;
use rels::{near_ends, sources};
pub(super) use rels::{neighbors_by_type, typed_neighbors};
pub(super) use words::types_in_words;

use super::analysis::is_fixed;
use super::eval::{Cx, Scope};
use super::exec::Row;
use super::lists::{ListSet, Side};
use super::syntax::{BinOp, Expr, NodePat, Nth, RelPat};
use super::value::{Shared, Slots, V, cmp_values, same_type};
use super::view::GraphView;
use crate::attrs::Value;
use crate::cancel;
use crate::cancel::Ticker;
use crate::lookup::{Kind, Nodes, OfType, Types, Values};

/// What a check compares.
#[derive(Clone, PartialEq)]
enum Subject {
    Id,
    Entry(Kind),
}

#[derive(Clone)]
enum Operand<'q> {
    Value(Value),
    Expr(&'q Expr),
    /// The sides of an `OR`: equalities and lists for the same subject.
    Any(Vec<Lookup<'q>>),
}

/// A check of a node or a relationship by which it can be found: `subject op operand`.
#[derive(Clone)]
pub(crate) struct Lookup<'q> {
    subject: Subject,
    /// `=`, `IN`, `<`, `<=`, `>`, `>=`, `STARTS WITH` or `OR`.
    op: BinOp,
    operand: Operand<'q>,
}

/// The way back to the first node of a pattern from another one.
struct Via<'q> {
    /// The relationships from the first node to the other one.
    rels: Vec<Hop<'q>>,
    node: &'q NodePat,
    target: Target<'q>,
}

/// A relationship on the way back, with the conditions that name its types.
#[derive(Clone)]
struct Hop<'q> {
    rel: &'q RelPat,
    types: Vec<Lookup<'q>>,
}

enum Target<'q> {
    /// The node is bound before the search starts.
    Bound(usize),
    /// The relationship that follows, whose pattern and slot these are, is bound.
    End(&'q RelPat, usize),
    /// The relationship that follows can be found.
    Rel(&'q RelPat, Vec<Lookup<'q>>),
    Found(Vec<Lookup<'q>>),
}

/// How the first node of a pattern can be found.
#[derive(Default)]
pub(crate) struct Access<'q> {
    own: Vec<Lookup<'q>>,
    vias: Vec<Via<'q>>,
    /// Whether one of the nodes is known. Then the index of types is not made for the pattern, and only asked, if
    /// it is there, when no other way back is short.
    known: bool,
}

/// The indexes that a statement asks for.
#[derive(Default)]
pub(crate) struct Asked {
    pub(crate) kinds: Vec<Kind>,
    /// Whether it goes along relationships of certain types. At a node with many others, the index of types has
    /// them (see [`neighbors_by_type`]).
    pub(crate) typed: bool,
    /// Whether all matches are looked for, even if the statement gives only a page of them.
    pub(crate) all: bool,
}

impl Asked {
    pub(crate) fn add(&mut self, kind: &Kind) {
        if !self.kinds.contains(kind) {
            self.kinds.push(kind.clone());
        }
    }
}

/// Nodes in ID order.
pub(crate) enum Found<'a> {
    /// Those that a run of an index names.
    Run(Nodes<'a>),
    Nodes(Vec<u32>),
}

/// How the nodes that a pattern can start with were found, for whoever asks ([`super::explain`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Way {
    #[default]
    All,
    Own(By),
    /// Back from another node, that of the `via` with this number.
    Back(usize, By),
}

/// The chosen lookup and, only for a trace, the others that intersect its run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct By {
    first: usize,
    others: Vec<usize>,
}

impl By {
    fn one(first: usize) -> Self {
        Self {
            first,
            others: Vec::new(),
        }
    }
}

/// What a search for the start of a pattern decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Choice {
    pub(crate) way: Way,
    /// The nodes that it leaves.
    pub(crate) left: usize,
    /// The best lookup that does not pay, and the nodes that it leaves.
    pub(crate) passed: Option<(Way, usize)>,
}

/// Entries of one index that a lookup gives.
struct Runs<'a> {
    index: &'a Values,
    runs: Vec<Range<usize>>,
    /// Whether the nodes of each run are in ID order, because they have the same value.
    single: bool,
}

impl Runs<'_> {
    fn len(&self) -> usize {
        self.runs.iter().map(Range::len).sum()
    }

    /// Whether the nodes come in ID order.
    fn in_order(&self) -> bool {
        self.runs.is_empty() || self.runs.len() == 1 && (self.single || self.len() <= 1)
    }
}

/// What the lookups of a node, or of a relationship, give.
enum Narrowed<'a> {
    Runs(Runs<'a>),
    /// The relationships of these types.
    Types(Vec<&'a OfType>),
    Nodes(Vec<u32>),
}

impl Narrowed<'_> {
    fn len(&self) -> usize {
        match self {
            Narrowed::Runs(r) => r.len(),
            Narrowed::Types(types) => types.iter().map(|t| t.len()).sum(),
            Narrowed::Nodes(nodes) => nodes.len(),
        }
    }

    /// What it takes to go through the nodes in ID order until `wanted` rows are found, in nodes
    /// that are tried in order.
    fn cost(&self, wanted: Option<usize>) -> usize {
        match self {
            Narrowed::Runs(r) if !r.in_order() => cost(SORTED, r.len(), wanted),
            _ => self.len(),
        }
    }
}

/// A node that is found on its own and then put in order takes as long as four that are tried in
/// order (measured with `IN` and lists of a quarter of 40,000 and of 200,000 nodes).
const SORTED: usize = 4;
/// The same for a node that is found through a relationship.
const REACHED: usize = 2;

/// Whether nodes are looked up one by one even where that takes longer than trying all, for tests.
fn eager() -> bool {
    #[cfg(test)]
    return probes::EAGER.get();
    #[cfg(not(test))]
    false
}

/// What `k` nodes take that have to be there before the first one is tried, if each takes `each`, in
/// nodes that are tried in order. Of `n` of those about one in `n / k` gives a row, so going through
/// them finds `wanted` rows after `wanted * n / k`: less than `k` if `n` is less than
/// `k * k / wanted`.
fn cost(each: usize, k: usize, wanted: Option<usize>) -> usize {
    let each = if eager() { 1 } else { each };
    let page = match wanted {
        Some(0) if k > 0 => usize::MAX,
        Some(w) if k > 0 => k.saturating_mul(k).div_ceil(w),
        _ => 0,
    };
    k.saturating_mul(each).max(page)
}

/// The run of the values `v` for which `v op operand` can hold, if they are one.
fn run_of(index: &Values, op: BinOp, operand: &V) -> Option<Range<usize>> {
    let range = matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
    let x = match operand {
        // The first items that differ order two lists, whatever comes after them: a node, which no
        // attribute holds, or a null or NaN, which the index puts in an order of its own. So the
        // run is that of all lists, from the empty one on.
        V::List(_) if range => Value::from(Vec::new()),
        // An attribute holds no node or relationship, and nothing relates to null.
        _ => match operand.to_attr() {
            Some(x) if !x.is_null() => x,
            _ => return Some(0..0),
        },
    };
    let x = &x;
    let below = |v: &Value| cmp_values(v, x).is_lt();
    let upto = |v: &Value| cmp_values(v, x).is_le();
    // Before the values of the same type, or among them.
    let smaller_type = |v: &Value| !same_type(v, x) && below(v);
    let type_end = |v: &Value| same_type(v, x) || below(v);
    match op {
        BinOp::Eq => Some(index.equal(x)),
        BinOp::StartsWith => match x {
            Value::Str(prefix) => Some(index.run(below, |v| {
                below(v) || matches!(v, Value::Str(s) if s.starts_with(&**prefix))
            })),
            _ => Some(0..0),
        },
        _ if matches!(x, Value::List(_)) => Some(index.run(below, type_end)),
        // Nothing is ordered with a map.
        _ if matches!(x, Value::Map(_)) => Some(0..0),
        BinOp::Lt => Some(index.run(smaller_type, below)),
        BinOp::Le => Some(index.run(smaller_type, upto)),
        BinOp::Gt => Some(index.run(upto, type_end)),
        BinOp::Ge => Some(index.run(below, type_end)),
        _ => None,
    }
}

/// The items of a list that a node can be found by.
enum Listed<'a> {
    Set(&'a ListSet),
    Items(Shared<Vec<V>>),
}

impl<'a> Listed<'a> {
    /// The items of `list`, the right side of the `IN` number `n`; `None` if it is no list (an error
    /// for the nodes that get there) or cannot be evaluated.
    fn of<G: GraphView>(cx: &Cx<'a, G>, n: Nth, list: &Expr, scope: &Scope<'_>) -> Option<Self> {
        let value = match cx.side(n, list).ok()? {
            Side::Set(set) => return Some(Listed::Set(set)),
            Side::Value(value) => value.clone(),
            Side::Varies => cx.eval(list, scope, None).ok()?,
        };
        match value {
            V::Null => Some(Listed::Items(Vec::new().into())),
            V::List(items) => Some(Listed::Items(items.into_items())),
            _ => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Listed::Set(set) => set.len(),
            Listed::Items(items) => items.len(),
        }
    }

    /// What `find` gives for the items (in no particular order).
    fn find<T>(&self, find: impl FnMut(&V) -> Option<T>) -> Vec<T> {
        match self {
            Listed::Set(set) => set.items().filter_map(find).collect(),
            Listed::Items(items) => items.iter().filter_map(find).collect(),
        }
    }
}

/// The items by which `lookup`, an equality, a list or an `OR` of them, finds its nodes; `None` as in
/// [`Listed::of`].
fn listed<'a, G: GraphView>(
    lookup: &Lookup<'_>,
    cx: &Cx<'a, G>,
    scope: &Scope<'_>,
) -> Option<Vec<Listed<'a>>> {
    let one = |v: V| vec![Listed::Items(vec![v].into())];
    match (lookup.op, &lookup.operand) {
        (_, Operand::Any(sides)) => {
            let mut all = Vec::new();
            for side in sides {
                all.extend(listed(side, cx, scope)?);
            }
            Some(all)
        }
        (BinOp::In(n), Operand::Expr(e)) => Some(vec![Listed::of(cx, n, e, scope)?]),
        (_, Operand::Expr(e)) => cx.eval(e, scope, None).ok().map(one),
        (_, Operand::Value(v)) => Some(one(V::from_value(v))),
    }
}

/// The types that `lookup` names, for the relationships to have one of them; `None` if they cannot be
/// used. A value that is no string can be the attribute `type` of a relationship all the same, which the
/// index does not have. (`most` is how many values may be looked up.)
fn types_of<'a>(
    lookup: &Lookup<'_>,
    items: &[Listed<'_>],
    types: &'a Types,
    most: usize,
) -> Option<Vec<&'a OfType>> {
    let count = items.iter().map(Listed::len).sum();
    if !lookup.is_named() && cost(SORTED, count, None) > most {
        return None;
    }
    let mut strings = true;
    let mut find = |x: &V| match x {
        V::Str(name) => types.of(name),
        other => {
            strings &= matches!(other, V::Null);
            None
        }
    };
    let mut out: Vec<&OfType> = items.iter().flat_map(|l| l.find(&mut find)).collect();
    strings.then(|| {
        out.sort_unstable_by_key(|t| std::ptr::from_ref(*t).addr());
        out.dedup_by(|a, b| std::ptr::eq(*a, *b));
        out
    })
}

/// A search for the nodes that a pattern can start with.
pub(crate) struct Seek<'s, 'a, G> {
    pub(crate) cx: &'s Cx<'a, G>,
    /// The row on which it starts.
    pub(crate) row: &'s Row,
    pub(crate) slots: &'s Slots,
    /// The number of rows after which it stops, if it is known.
    pub(crate) wanted: Option<usize>,
    /// No node is left out because of what lies behind a variable-length relationship: that depends on
    /// the sizes of the graph, and so would the number of trails.
    pub(crate) every_trail: bool,
    /// Where to write what is decided.
    pub(crate) why: Option<&'s mut Choice>,
}

/// What one of `lookups` leaves, the one for which that has the least `price`, with the lookup (as in
/// [`Way`]); `None` if none can be made.
fn narrow<'a, G: GraphView>(
    lookups: &[Lookup<'_>],
    seek: &Seek<'_, 'a, G>,
    price: &dyn Fn(&Narrowed<'a>) -> usize,
) -> Option<(Narrowed<'a>, By)> {
    let (cx, trace) = (seek.cx, seek.why.is_some());
    let ticker = Ticker::new();
    let view = cx.view;
    let mut best: Option<(Narrowed<'a>, By)> = None;
    let take = |best: &mut Option<(Narrowed<'a>, By)>, found: Narrowed<'a>, by: By| {
        if best.as_ref().is_none_or(|(b, _)| price(&found) < price(b)) {
            *best = Some((found, by));
        }
    };
    // The runs of single lookups, which another one of the same index may cut shorter.
    let mut cuts: Vec<(Runs<'a>, By)> = Vec::new();
    let mut lists: Vec<(&Subject, Vec<Listed<'a>>, usize)> = Vec::new();
    let scope = Scope::new(seek.row, seek.slots);
    // Nodes that would come to a check whose operand cannot be used raise the error.
    for (i, l) in lookups.iter().enumerate() {
        if l.is_type() {
            let Some(items) = listed(l, cx, &scope) else {
                break;
            };
            let types = view.types();
            if let Some(found) = types.and_then(|t| types_of(l, &items, t, view.node_count())) {
                take(&mut best, Narrowed::Types(found), By::one(i));
            }
            continue;
        }
        let operand = match (l.op, &l.operand) {
            (BinOp::In(_), _) | (_, Operand::Any(_)) => match listed(l, cx, &scope) {
                Some(items) => {
                    lists.push((&l.subject, items, i));
                    continue;
                }
                None => break,
            },
            (_, Operand::Value(v)) => V::from_value(v),
            (_, Operand::Expr(e)) => match cx.eval(e, &scope, None) {
                Ok(v) => v,
                Err(_) => break,
            },
        };
        match &l.subject {
            Subject::Id => {
                let node = match &operand {
                    V::Str(id) => view.find(id),
                    _ => None,
                };
                let nodes = node.into_iter().collect();
                take(&mut best, Narrowed::Nodes(nodes), By::one(i));
            }
            Subject::Entry(kind) => {
                let Some(index) = view.index(kind) else {
                    continue;
                };
                let Some(mut run) = run_of(index, l.op, &operand) else {
                    continue;
                };
                let single = l.op == BinOp::Eq;
                match cuts.iter_mut().find(|(c, _)| std::ptr::eq(c.index, index)) {
                    // Two labels or values in one index are different sets of nodes.
                    Some((c, by)) if c.single && single => {
                        if run.len() < c.runs[0].len() {
                            c.runs[0] = run;
                            *by = By::one(i);
                        }
                    }
                    Some((c, by)) => {
                        let other = &mut c.runs[0];
                        run.start = run.start.max(other.start);
                        run.end = run.end.min(other.end).max(run.start);
                        *other = run;
                        c.single |= single;
                        if trace {
                            by.others.push(i);
                        }
                    }
                    None => cuts.push((
                        Runs {
                            index,
                            runs: vec![run],
                            single,
                        },
                        By::one(i),
                    )),
                }
            }
        }
    }
    for (c, by) in cuts {
        take(&mut best, Narrowed::Runs(c), by);
    }
    // The nodes of a list are found one by one, which has to pay off compared with what is left.
    let nodes = view.node_count();
    for (subject, items, by) in lists {
        let left = best.as_ref().map_or(nodes, |(b, _)| price(b).min(nodes));
        if cost(SORTED, items.iter().map(Listed::len).sum(), None) > left {
            continue;
        }
        let found = match subject {
            Subject::Id => {
                let find = |x: &V| {
                    ticker.tick();
                    match x {
                        V::Str(id) => view.find(id),
                        _ => None,
                    }
                };
                let mut nodes: Vec<u32> = items.iter().flat_map(|l| l.find(find)).collect();
                cancel::sort_by(&mut nodes, |&a, &b| view.node_order(a, b));
                nodes.dedup();
                Narrowed::Nodes(nodes)
            }
            Subject::Entry(kind) => {
                let Some(index) = view.index(kind) else {
                    continue;
                };
                let find = |x: &V| {
                    ticker.tick();
                    run_of(index, BinOp::Eq, x).filter(|run| !run.is_empty())
                };
                let mut runs: Vec<Range<usize>> = items.iter().flat_map(|l| l.find(find)).collect();
                // Equal values have the same run.
                runs.sort_unstable_by_key(|run| run.start);
                runs.dedup();
                Narrowed::Runs(Runs {
                    index,
                    single: true,
                    runs,
                })
            }
        };
        take(&mut best, found, By::one(by));
    }
    best
}

/// The nodes of `found` in ID order.
fn collected<'a, G: GraphView>(found: Narrowed<'a>, view: &G) -> Found<'a> {
    let ticker = Ticker::new();
    let runs = match found {
        Narrowed::Nodes(nodes) => return Found::Nodes(nodes),
        Narrowed::Runs(runs) => runs,
        Narrowed::Types(_) => unreachable!("a node has no type"),
    };
    if runs.in_order() {
        return match &runs.runs[..] {
            [run] => Found::Run(runs.index.nodes(run.clone())),
            _ => Found::Nodes(Vec::new()),
        };
    }
    let mut out = Vec::with_capacity(runs.len());
    for run in &runs.runs {
        ticker.tick();
        out.extend(runs.index.nodes(run.clone()).map(|e| view.indexed(e)));
    }
    cancel::sort_by(&mut out, |&a, &b| view.node_order(a, b));
    // A node with several labels is in the run of each.
    out.dedup();
    Found::Nodes(out)
}

impl<'q> Access<'q> {
    /// The nodes that the pattern can start with; `None` if all nodes are to be tried.
    pub(crate) fn choose<'a, G: GraphView>(&self, mut seek: Seek<'_, 'a, G>) -> Option<Found<'a>> {
        let view = seek.cx.view;
        let nodes = view.node_count();
        if let Some(why) = &mut seek.why {
            **why = Choice {
                way: Way::All,
                left: nodes,
                passed: None,
            };
        }
        if self.is_none() {
            return None;
        }
        #[cfg(test)]
        if probes::SCAN.get() {
            return None;
        }
        let wanted = seek.wanted;
        let price = |found: &Narrowed<'a>| found.cost(wanted);
        let own = narrow(&self.own, &seek, &price);
        let count = own.as_ref().map_or(nodes, |(own, _)| price(own).min(nodes));
        let back = if count > 1 {
            self.back(&mut seek, count)
        } else {
            None
        };
        let (found, way, left) = match back {
            Some((nodes, way)) => {
                let left = nodes.len();
                (Found::Nodes(nodes), way, left)
            }
            None => {
                let (own, by) = own?;
                let left = own.len();
                if price(&own) > nodes {
                    if let Some(why) = seek.why {
                        why.passed = Some((Way::Own(by), left));
                    }
                    return None;
                }
                (collected(own, view), Way::Own(by), left)
            }
        };
        if let Some(why) = seek.why {
            *why = Choice {
                way,
                left,
                passed: None,
            };
        }
        #[cfg(test)]
        probes::FOUND.set(probes::FOUND.get() + 1);
        Some(found)
    }

    /// The nodes from which the pattern leads to a node that is bound or can be found, if that
    /// takes less work than trying `count` nodes. Otherwise `why` records the best way back.
    fn back<G: GraphView>(
        &self,
        seek: &mut Seek<'_, '_, G>,
        count: usize,
    ) -> Option<(Vec<u32>, Way)> {
        let (view, row, wanted) = (seek.cx.view, seek.row, seek.wanted);
        let too_many = |k: usize| cost(REACHED, k, wanted) > count;
        let mut ways: Vec<(&Via<'q>, Narrowed<'_>, Way)> = Vec::new();
        for (i, via) in self.vias.iter().enumerate() {
            if seek.every_trail && via.rels.iter().any(|hop| hop.rel.hops.is_some()) {
                continue;
            }
            let (found, by) = match &via.target {
                Target::Bound(slot) => match row[*slot] {
                    Some(V::Node(v)) => (Narrowed::Nodes(vec![v]), By::default()),
                    // No relationship leads to null or another value.
                    Some(_) => (Narrowed::Nodes(Vec::new()), By::default()),
                    None => continue,
                },
                Target::End(rel, slot) => match row[*slot] {
                    Some(V::Edge(a, b)) => {
                        let mut ends = vec![a, b];
                        ends.dedup();
                        ends.retain(|&from| {
                            let to = if from == a { b } else { a };
                            view.between(from, to, rel.dir).contains(&Some((a, b)))
                        });
                        (Narrowed::Nodes(ends), By::default())
                    }
                    Some(V::Null) => (Narrowed::Nodes(Vec::new()), By::default()),
                    // (Another value is an error.)
                    _ => continue,
                },
                Target::Rel(_, lookups) | Target::Found(lookups) => {
                    match narrow(lookups, seek, &Narrowed::len) {
                        Some(found) => found,
                        None => continue,
                    }
                }
            };
            ways.push((via, found, Way::Back(i, by)));
        }
        // The one that begins with the fewest comes first. If it leads through a node with too many others,
        // the next one can be short all the same.
        ways.sort_by_key(|(_, found, _)| found.len());
        let first = ways
            .first()
            .map(|(_, found, way)| (way.clone(), found.len()));
        if let Some(why) = &mut seek.why {
            why.passed = first;
        }
        let mut before = 0;
        for (via, found, way) in ways {
            if too_many(found.len()) {
                return None;
            }
            let reached = match (found, &via.target) {
                (Narrowed::Nodes(nodes), _) => nodes,
                (found, Target::Rel(rel, _)) => near_ends(view, rel.dir, &found),
                (Narrowed::Runs(r), _) => {
                    let entries = r.runs.iter().flat_map(|run| r.index.nodes(run.clone()));
                    entries.map(|e| view.indexed(e)).collect()
                }
                (Narrowed::Types(_), _) => unreachable!("a node has no type"),
            };
            // All together may take twice the work of one.
            let mut looked = 0;
            let over = |looked: usize| too_many(looked) || too_many((before + looked) / 2);
            let back = via.rels.iter().rev();
            let reached = back.into_iter().try_fold(reached, |ends, hop| {
                sources(seek, hop, ends, &mut looked, &over)
            });
            if let Some(mut reached) = reached {
                cancel::sort_by(&mut reached, |&a, &b| view.node_order(a, b));
                return Some((reached, way));
            }
            before += looked;
        }
        None
    }

    /// Adds the kinds of the indexes that can serve, except for those of ranges and of types if few rows
    /// are `wanted`: building one would seldom pay off then.
    pub(crate) fn kinds(&self, wanted: Option<usize>, out: &mut Asked) {
        // An index of the values of relationships is made only where the nodes say nothing.
        let silent = self.has_only_relationships();
        let targets = self.vias.iter().filter_map(|via| match &via.target {
            Target::Found(lookups) => Some(lookups),
            Target::Rel(_, lookups) if silent => Some(lookups),
            Target::Bound(_) | Target::End(..) | Target::Rel(..) => None,
        });
        for l in targets.chain([&self.own]).flatten() {
            let range = matches!(l.op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
            if let Subject::Entry(kind) = &l.subject
                && *kind != Kind::Type
                && !(range && wanted.is_some())
            {
                out.add(kind);
            }
        }
        if wanted.is_none() && self.asks_for_types() {
            out.add(&Kind::Type);
        }
    }

    /// Whether an index of types can find the first node better than all else.
    fn asks_for_types(&self) -> bool {
        let mut targets = self.vias.iter().map(|via| &via.target);
        !self.known
            && targets.any(|t| matches!(t, Target::Rel(_, by) if by.iter().any(Lookup::is_type)))
    }

    /// Whether the search tries nodes and relationships that it would not with an index of types, which
    /// `view` does not have.
    pub(crate) fn lacks_types<G: GraphView>(&self, view: &G) -> bool {
        #[cfg(test)]
        if probes::SCAN.get() {
            return false;
        }
        self.asks_for_types() && view.types().is_none()
    }

    /// Whether every node has to be tried.
    pub(crate) fn is_none(&self) -> bool {
        self.own.is_empty() && self.vias.is_empty()
    }

    /// Whether every node has to be tried unless relationships are found.
    pub(crate) fn has_only_relationships(&self) -> bool {
        let mut targets = self.vias.iter().map(|via| &via.target);
        self.own.is_empty() && targets.all(|t| matches!(t, Target::Rel(..)))
    }
}

/// In words, for [`super::explain`].
impl Access<'_> {
    /// Every way that a row can lead to.
    pub(crate) fn ways(&self) -> Vec<Way> {
        let own = (0..self.own.len()).map(|i| Way::Own(By::one(i)));
        let vias = self.vias.iter().enumerate().flat_map(|(i, via)| {
            let lookups = match &via.target {
                Target::Rel(..) if self.known => 0..0,
                Target::Bound(_) | Target::End(..) => 0..1,
                Target::Rel(_, lookups) | Target::Found(lookups) => 0..lookups.len(),
            };
            lookups.map(move |l| Way::Back(i, By::one(l)))
        });
        own.chain(vias).collect()
    }

    /// Whether what is chosen is the same for every row.
    pub(crate) fn is_fixed(&self) -> bool {
        self.own.iter().all(Lookup::is_fixed)
            && self.vias.iter().all(|via| match &via.target {
                Target::Bound(_) | Target::End(..) => false,
                Target::Rel(_, lookups) | Target::Found(lookups) => {
                    lookups.iter().all(Lookup::is_fixed)
                }
            })
    }

    /// The only lookup there is, if it is made for every row: by one ID, label or value.
    pub(crate) fn only(&self) -> Option<Way> {
        match &self.own[..] {
            [l] if l.op == BinOp::Eq && self.vias.is_empty() => Some(Way::Own(By::one(0))),
            _ => None,
        }
    }
}

impl Lookup<'_> {
    fn is_type(&self) -> bool {
        self.subject == Subject::Entry(Kind::Type)
    }

    /// Whether it compares with nothing but words of the statement: labels, or types.
    fn is_named(&self) -> bool {
        match &self.operand {
            Operand::Value(_) => true,
            Operand::Expr(_) => false,
            Operand::Any(sides) => sides.iter().all(Lookup::is_named),
        }
    }

    /// Whether `ok` holds for each expression with which the node is compared.
    fn operands(&self, ok: &dyn Fn(&Expr) -> bool) -> bool {
        match &self.operand {
            Operand::Value(_) => true,
            Operand::Expr(e) => ok(e),
            Operand::Any(sides) => sides.iter().all(|l| l.operands(ok)),
        }
    }

    fn is_fixed(&self) -> bool {
        self.operands(&is_fixed)
    }
}

/// Switches and counters for tests.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;

    thread_local! {
        /// Every node is tried.
        pub(crate) static SCAN: Cell<bool> = const { Cell::new(false) };
        /// Nodes are looked up one by one even where that takes longer than trying all.
        pub(crate) static EAGER: Cell<bool> = const { Cell::new(false) };
        /// Whether statements start on the dense adjacency, whatever they are.
        pub(crate) static DENSE: Cell<Option<bool>> = const { Cell::new(None) };
        /// How many adjacency lists a statement may read by handles.
        pub(crate) static LIMIT: Cell<Option<u64>> = const { Cell::new(None) };
        /// How often nodes were looked up.
        pub(crate) static FOUND: Cell<usize> = const { Cell::new(0) };
        /// How many neighbors were read from the lists of a version.
        pub(crate) static READ: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn count_read(neighbors: usize) {
        READ.set(READ.get() + neighbors);
    }
}

#[cfg(test)]
mod tests;
