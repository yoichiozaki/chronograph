//! Finding the nodes a pattern can start with, instead of trying every node of the graph.
//!
//! A search for the matches of a pattern goes through the nodes that its first node can be. Where
//! the checks of that node ask for an ID, a label, or a value or range of values of an attribute,
//! the nodes that pass are found directly, through the symbol table or an index
//! ([`crate::lookup`]). Where nothing is asked of the first node itself but the pattern leads from
//! it to one that is bound, or that is found this way, the search takes the nodes from which the
//! relationships of the pattern lead there. The same goes for a relationship with a type: an index
//! names those of its types, and their ends lead back to the first node.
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

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use super::analysis::{DEGREES, free_vars, is_fixed};
use super::eval::{Cx, Scope};
use super::exec::{Row, Segment};
use super::explain::Words;
use super::lists::{ListSet, Side};
use super::matcher::{Condition, EndFirst, NamedPath, Step, type_fits};
use super::syntax::{BinOp, Dir, Expr, NodePat, Nth, RelPat};
use super::update::WEIGHT;
use super::value::{Shared, Slots, V, cmp_values, same_type};
use super::view::{GraphView, Neighbor};
use crate::attrs::Value;
use crate::cancel::{self, Ticker};
use crate::lookup::{Index, Kind, Nodes};

/// What a check compares.
#[derive(Clone, PartialEq)]
enum Subject {
    Id,
    Entry(Kind),
}

enum Operand<'q> {
    Value(Value),
    Expr(&'q Expr),
    /// The sides of an `OR`: equalities and lists for the same subject.
    Any(Vec<Lookup<'q>>),
}

/// A check of a node by which it can be found: `subject op operand`.
pub(crate) struct Lookup<'q> {
    subject: Subject,
    /// `=`, `IN`, `<`, `<=`, `>`, `>=`, `STARTS WITH` or `OR`.
    op: BinOp,
    operand: Operand<'q>,
}

/// The way back to the first node of a pattern from another one.
struct Via<'q> {
    /// The relationships from the first node to the other one.
    rels: Vec<&'q RelPat>,
    node: &'q NodePat,
    target: Target<'q>,
}

enum Target<'q> {
    /// The node is bound before the search starts.
    Bound(usize),
    /// The relationship that follows, whose pattern and slot these are, is bound.
    End(&'q RelPat, usize),
    /// The relationship that follows has a type.
    Typed(&'q RelPat),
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
    /// them (see [`typed_neighbors`]).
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

/// What is known of the value of an expression before it is evaluated, if evaluating it cannot
/// fail.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sure {
    /// A boolean or null.
    Truth,
    Any,
}

/// Whether a slot is bound at some point of a clause.
type Known<'k> = &'k dyn Fn(usize) -> bool;

/// Plans the lookups of one clause.
pub(crate) struct Planner<'p> {
    /// The variables with those of the clause.
    pub(crate) seg: &'p Segment,
    pub(crate) params: &'p BTreeMap<String, Value>,
    pub(crate) imports: &'p [Vec<String>],
    pub(crate) paths: &'p [NamedPath],
    pub(crate) slots: &'p Slots,
    /// The slots below this one are bound before the clause.
    pub(crate) bound: usize,
    /// Whether the property `weight` of a relationship is its weight, whose check may fail.
    pub(crate) weights: bool,
}

impl Planner<'_> {
    /// Plans the access of every step of a clause that starts a pattern at a node that is not
    /// bound, and which other steps are direct.
    pub(crate) fn plan<'q>(&self, steps: &mut [Step<'q>], after: &[Vec<Condition<'q>>]) {
        let planned = self.accesses(steps, after);
        for (step, planned) in steps.iter_mut().zip(planned) {
            match step {
                Step::Start { access, .. } => *access = planned.0,
                Step::Expand {
                    direct, end_first, ..
                } => {
                    *direct = planned.1;
                    *end_first = planned.2;
                }
            }
        }
    }

    /// For each step the access of its node, whether it is direct, and whether the end of a shortest
    /// path is checked first.
    fn accesses<'q>(
        &self,
        steps: &[Step<'q>],
        after: &[Vec<Condition<'q>>],
    ) -> Vec<(Access<'q>, bool, Option<EndFirst>)> {
        let mut out: Vec<(Access, bool, Option<EndFirst>)> =
            steps.iter().map(|_| Default::default()).collect();
        let rels = steps.iter().filter(|s| matches!(s, Step::Expand { .. }));
        let alone = rels.take(2).count() == 1;
        // The slots that the steps so far bind, without those bound before the clause: a statement
        // can have thousands of clauses, each with all variables of those before it.
        let mut own: HashSet<usize> = HashSet::new();
        let mut paths = self.paths.iter().peekable();
        for (i, step) in steps.iter().enumerate() {
            let slot = match step {
                Step::Start { slot, .. } => *slot,
                Step::Expand {
                    rel,
                    node,
                    node_slot,
                    rel_slot,
                    shortest,
                    ..
                } => {
                    let known = |s: usize| s < self.bound || own.contains(&s);
                    if shortest.is_some() {
                        out[i].2 = self.end_first(node, *node_slot, &after[i], &known, alone);
                    }
                    let sure = self.sure_rel(rel, &known);
                    own.extend(rel_slot);
                    let known = |s: usize| s < self.bound || own.contains(&s);
                    // (Those of the node are checked before whether it is the one that is bound.)
                    out[i].1 = sure && node.props.iter().all(|(_, e)| self.sure_prop(e, &known));
                    *node_slot
                }
            };
            let bound = |s: usize| s < self.bound || own.contains(&s);
            if let Step::Start { pat, .. } = step
                && slot.is_none_or(|s| !bound(s))
            {
                let own = self.lookups(pat, &after[i], &bound);
                let vias = self.vias(i, steps, after, &bound);
                let id = |l: &Lookup| l.subject == Subject::Id && l.op == BinOp::Eq;
                let known = own.iter().any(id)
                    || vias.iter().any(|via| match &via.target {
                        Target::Bound(_) | Target::End(..) => true,
                        Target::Typed(_) => false,
                        Target::Found(lookups) => lookups.iter().any(id),
                    });
                out[i].0 = Access { own, vias, known };
            }
            own.extend(slot);
            if let Some(path) = paths.next_if(|p| p.last == i) {
                own.insert(path.slot);
            }
        }
        out
    }

    /// What of the end `node` of a shortest path can be checked before the path is known: all that
    /// comes before the first check that reads the path. If the path is not `alone`, one that shares
    /// an edge with another pattern is no candidate, so a check that may fail has to wait too.
    fn end_first(
        &self,
        node: &NodePat,
        slot: Option<usize>,
        conditions: &[Condition<'_>],
        known: Known<'_>,
        alone: bool,
    ) -> Option<EndFirst> {
        let mut props = node.props.iter();
        let ready =
            props.all(|(_, e)| self.readable(e, known) && (alone || self.sure(e).is_some()));
        let known = |s: usize| known(s) || Some(s) == slot;
        let first = conditions.iter().take_while(|c| {
            let readable = match c {
                Condition::True(e) => self.readable(e, &known),
                Condition::Related(a, _, b) => self.readable(a, &known) && self.readable(b, &known),
            };
            readable && (alone || self.sure_condition(c))
        });
        ready.then(|| EndFirst {
            conditions: first.count(),
            alone,
        })
    }

    /// The ways to the start of the pattern at step `i` from its other nodes.
    fn vias<'q>(
        &self,
        i: usize,
        steps: &[Step<'q>],
        after: &[Vec<Condition<'q>>],
        bound: Known<'_>,
    ) -> Vec<Via<'q>> {
        let mut vias = Vec::new();
        let Step::Start { pat, slot, .. } = &steps[i] else {
            return vias;
        };
        let mut rels = Vec::new();
        let mut last = *pat;
        // Whether no check so far can fail.
        let mut sure = self.sure_node(pat, &after[i], bound);
        // The slots of this pattern, which hold nothing when its start is looked for.
        let mut own: HashSet<usize> = slot.iter().copied().collect();
        for (j, step) in steps.iter().enumerate().skip(i + 1) {
            let Step::Expand {
                rel,
                node,
                rel_slot,
                node_slot,
                ..
            } = step
            else {
                break;
            };
            sure &= self.sure_rel(rel, &|s| bound(s) || own.contains(&s));
            if !sure {
                break;
            }
            let target = match rel_slot {
                Some(s) if bound(*s) => rel.hops.is_none().then_some(Target::End(rel, *s)),
                // (Every trail that is not empty begins with a relationship of the type.)
                _ => (!rel.types.is_empty() && rel.hops.is_none_or(|(min, _)| min > 0))
                    .then_some(Target::Typed(rel)),
            };
            vias.extend(target.map(|target| Via {
                rels: rels.clone(),
                node: last,
                target,
            }));
            last = node;
            own.extend(rel_slot);
            let known = |s: usize| bound(s) || own.contains(&s);
            rels.push(*rel);
            let target = match node_slot {
                Some(s) if own.contains(s) => None,
                // (The properties of the pattern are checked before whether the node is this one.)
                Some(s) if bound(*s) => {
                    let mut props = node.props.iter();
                    let sure = props.all(|(_, e)| self.sure_prop(e, &known));
                    sure.then_some(Target::Bound(*s))
                }
                _ => {
                    let found = self.lookups(node, &after[j], bound);
                    (!found.is_empty()).then_some(Target::Found(found))
                }
            };
            vias.extend(target.map(|target| Via {
                rels: rels.clone(),
                node,
                target,
            }));
            sure &= self.sure_node(node, &after[j], &known);
            own.extend(node_slot);
        }
        vias
    }

    /// The lookups among the checks of a node, in the order in which they are made, up to the
    /// first check that may fail or needs a slot not yet bound when the search starts.
    fn lookups<'q>(
        &self,
        pat: &'q NodePat,
        conditions: &[Condition<'q>],
        bound: Known<'_>,
    ) -> Vec<Lookup<'q>> {
        let mut out = Vec::new();
        for l in &pat.labels {
            out.push(Lookup {
                subject: Subject::Entry(Kind::Label),
                op: BinOp::Eq,
                operand: Operand::Value(Value::from(l.as_str())),
            });
        }
        // (The operands are evaluated before a lookup is made.)
        for (key, e) in &pat.props {
            if !self.readable(e, bound) {
                return out;
            }
            out.push(Lookup {
                subject: Subject::Entry(Kind::Attr(key.as_str().into())),
                op: BinOp::Eq,
                operand: Operand::Expr(e),
            });
        }
        let Some(var) = pat.var.as_deref() else {
            return out;
        };
        for c in conditions {
            let found = lookups_of(c, var);
            if found.is_empty() && !self.sure_condition(c) {
                break;
            }
            if !found
                .iter()
                .all(|l| l.operands(&|e| self.readable(e, bound)))
            {
                break;
            }
            out.extend(found);
        }
        out
    }

    /// Whether the checks of a node cannot fail, when they are made with the slots `known` bound.
    fn sure_node(&self, pat: &NodePat, conditions: &[Condition<'_>], known: Known<'_>) -> bool {
        pat.props.iter().all(|(_, e)| self.sure_prop(e, known))
            && conditions.iter().all(|c| self.sure_condition(c))
    }

    fn sure_rel(&self, rel: &RelPat, known: Known<'_>) -> bool {
        let mut props = rel.props.iter();
        props.all(|(key, e)| self.sure_prop(e, known) && !(self.weights && key == WEIGHT))
    }

    /// Whether evaluating the value of a property in a pattern cannot fail. (Unlike a condition, it
    /// may read variables that are not bound yet, which is an error.)
    fn sure_prop(&self, e: &Expr, known: Known<'_>) -> bool {
        self.readable(e, known) && self.sure(e).is_some()
    }

    fn readable(&self, e: &Expr, known: Known<'_>) -> bool {
        let mut bound = true;
        free_vars(e, self.imports, &mut |v| {
            bound &= self.slots.get(v).is_some_and(|&s| known(s));
        });
        bound
    }

    /// Whether checking `c` cannot raise an error.
    pub(crate) fn sure_condition(&self, c: &Condition<'_>) -> bool {
        match c {
            Condition::True(e) => self.sure(e) == Some(Sure::Truth),
            Condition::Related(a, _, b) => self.sure(a).is_some() && self.sure(b).is_some(),
        }
    }

    /// Whether evaluating `e` cannot raise an error, whatever the graph holds, and what it gives
    /// (`None` also if that is only not obvious).
    fn sure(&self, e: &Expr) -> Option<Sure> {
        let truth = |ok: bool| ok.then_some(Sure::Truth);
        let of_value = |v: &Value| match v {
            Value::Bool(_) | Value::Null => Sure::Truth,
            _ => Sure::Any,
        };
        // What a variable is if it is not null.
        let kind = |x: &Expr| match x {
            Expr::Var(v) if !self.seg.given.contains(v) => self.seg.kinds.get(v).copied().flatten(),
            _ => None,
        };
        match e {
            Expr::Lit(v) => Some(of_value(v)),
            Expr::Null => Some(Sure::Truth),
            Expr::Param(name) => self.params.get(name).map(of_value),
            Expr::Var(_) => Some(Sure::Any),
            Expr::Prop(x, _) => matches!(kind(x)?, "node" | "relationship").then_some(Sure::Any),
            Expr::Not(x) => truth(self.sure(x)? == Sure::Truth),
            Expr::IsNull(x, _) => truth(self.sure(x).is_some()),
            Expr::HasLabels(x, _) => truth(matches!(kind(x)?, "node" | "relationship")),
            Expr::Compare(first, rest) => {
                let mut operands = std::iter::once(&**first).chain(rest.iter().map(|(_, x)| x));
                truth(operands.all(|x| self.sure(x).is_some()))
            }
            Expr::Chain(first, rest) => {
                let mut value = self.sure(first)?;
                for (op, x) in rest {
                    let operand = self.sure(x);
                    let ok = match op {
                        BinOp::And | BinOp::Or | BinOp::Xor => {
                            value == Sure::Truth && operand == Some(Sure::Truth)
                        }
                        BinOp::In(_) => self.sure_list(x),
                        BinOp::StartsWith | BinOp::EndsWith | BinOp::Contains => operand.is_some(),
                        _ => false,
                    };
                    value = truth(ok)?;
                }
                Some(value)
            }
            Expr::Call { name, args, .. } => match (name.as_str(), &args[..]) {
                ("id", [x]) => matches!(kind(x)?, "node" | "relationship").then_some(Sure::Any),
                (name, [x]) if name == "labels" || DEGREES.contains(&name) => {
                    (kind(x)? == "node").then_some(Sure::Any)
                }
                ("type" | "startnode" | "endnode", [x]) => {
                    (kind(x)? == "relationship").then_some(Sure::Any)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `e` is sure to be a list or null.
    fn sure_list(&self, e: &Expr) -> bool {
        match e {
            Expr::Null => true,
            Expr::List(items) => items.iter().all(|x| matches!(x, Expr::Lit(_) | Expr::Null)),
            Expr::Param(name) => {
                matches!(self.params.get(name), Some(Value::List(_) | Value::Null))
            }
            _ => false,
        }
    }
}

/// The lookups that find the nodes for which the condition holds of the variable `var` (all of
/// them must hold), if there are any.
fn lookups_of<'q>(c: &Condition<'q>, var: &str) -> Vec<Lookup<'q>> {
    let own = |x: &Expr| matches!(x, Expr::Var(v) if v == var);
    let subject = |x: &Expr| match x {
        Expr::Prop(x, key) if own(x) => Some(Subject::Entry(Kind::Attr(key.as_str().into()))),
        Expr::Call { name, args, .. } if name == "id" && args.first().is_some_and(own) => {
            Some(Subject::Id)
        }
        _ => None,
    };
    let lookup = |x: &Expr, op: BinOp, operand: &'q Expr| {
        let subject = subject(x)?;
        let possible = match subject {
            Subject::Id => matches!(op, BinOp::Eq | BinOp::In(_)),
            Subject::Entry(_) => !matches!(op, BinOp::Ne | BinOp::EndsWith | BinOp::Contains),
        };
        possible.then_some(Lookup {
            subject,
            op,
            operand: Operand::Expr(operand),
        })
    };
    match c {
        Condition::True(Expr::HasLabels(x, labels)) if own(x) => labels
            .iter()
            .map(|l| Lookup {
                subject: Subject::Entry(Kind::Label),
                op: BinOp::Eq,
                operand: Operand::Value(Value::from(l.as_str())),
            })
            .collect(),
        Condition::True(Expr::Chain(x, rest)) => match &rest[..] {
            [(op @ (BinOp::In(_) | BinOp::StartsWith), operand)] => {
                lookup(x, *op, operand).into_iter().collect()
            }
            [(BinOp::Or, _), ..] => any_of(x, rest, var).into_iter().collect(),
            _ => Vec::new(),
        },
        Condition::True(_) => Vec::new(),
        Condition::Related(a, op, b) => {
            let flipped = match op {
                BinOp::Lt => BinOp::Gt,
                BinOp::Le => BinOp::Ge,
                BinOp::Gt => BinOp::Lt,
                BinOp::Ge => BinOp::Le,
                same => *same,
            };
            let found = lookup(a, *op, b).or_else(|| lookup(b, flipped, a));
            found.into_iter().collect()
        }
    }
}

/// The lookup for `first OR rest...` if each side finds its nodes by the same subject, with `=` or
/// `IN`.
fn any_of<'q>(first: &'q Expr, rest: &'q [(BinOp, Expr)], var: &str) -> Option<Lookup<'q>> {
    let mut sides: Vec<Lookup<'q>> = Vec::new();
    for x in std::iter::once(first).chain(rest.iter().map(|(_, x)| x)) {
        let c = match x {
            Expr::Compare(a, rest) => match &rest[..] {
                [(op, b)] => Condition::Related(a, *op, b),
                _ => return None,
            },
            _ => Condition::True(x),
        };
        // (Of several labels, which a node must all have, the first one finds it.)
        let side = lookups_of(&c, var).into_iter().next()?;
        if sides.first().is_some_and(|s| s.subject != side.subject) {
            return None;
        }
        match side.operand {
            Operand::Any(more) => sides.extend(more),
            _ if matches!(side.op, BinOp::Eq | BinOp::In(_)) => sides.push(side),
            _ => return None,
        }
    }
    Some(Lookup {
        subject: sides.first()?.subject.clone(),
        op: BinOp::Or,
        operand: Operand::Any(sides),
    })
}

/// Entries of one index that a lookup gives.
struct Runs<'a> {
    index: &'a Index,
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

/// What the lookups of a node give.
enum Narrowed<'a> {
    Runs(Runs<'a>),
    Nodes(Vec<u32>),
}

impl Narrowed<'_> {
    fn len(&self) -> usize {
        match self {
            Narrowed::Runs(r) => r.len(),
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

/// What `k` nodes take that have to be there before the first one is tried, if each takes `each`, in
/// nodes that are tried in order. Of `n` of those about one in `n / k` gives a row, so going through
/// them finds `wanted` rows after `wanted * n / k`: less than `k` if `n` is less than
/// `k * k / wanted`.
fn cost(each: usize, k: usize, wanted: Option<usize>) -> usize {
    #[cfg(test)]
    let each = if probes::EAGER.get() { 1 } else { each };
    let page = match wanted {
        Some(0) if k > 0 => usize::MAX,
        Some(w) if k > 0 => k.saturating_mul(k).div_ceil(w),
        _ => 0,
    };
    k.saturating_mul(each).max(page)
}

/// The run of the values `v` for which `v op operand` can hold, if they are one.
fn run_of(index: &Index, op: BinOp, operand: &V) -> Option<Range<usize>> {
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

/// What one of `lookups` leaves, the one for which that has the least `price`, with the lookup (as in
/// [`Way`]); `None` if none can be made.
/// The row must be the one with which the search starts.
fn narrow<'a, G: GraphView>(
    lookups: &[Lookup<'_>],
    cx: &Cx<'a, G>,
    row: &Row,
    slots: &Slots,
    price: &dyn Fn(&Narrowed<'a>) -> usize,
    trace: bool,
) -> Option<(Narrowed<'a>, By)> {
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
    let scope = Scope::new(row, slots);
    // Nodes that would come to a check whose operand cannot be used raise the error.
    for (i, l) in lookups.iter().enumerate() {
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
    /// The nodes that the pattern can start with, given the row on which the search starts;
    /// `None` if all nodes are to be tried. `wanted` is the number of rows after which the
    /// search stops, if it is known. With `every_trail` no node is left out because of what lies
    /// behind a variable-length relationship: that depends on the sizes of the graph, and so
    /// would the number of trails.
    pub(crate) fn find<'a, G: GraphView>(
        &self,
        cx: &Cx<'a, G>,
        row: &Row,
        slots: &Slots,
        wanted: Option<usize>,
        every_trail: bool,
    ) -> Option<Found<'a>> {
        self.choose(cx, row, slots, wanted, every_trail, None)
    }

    /// [`Access::find`], which also tells `why` what it has decided.
    pub(crate) fn choose<'a, G: GraphView>(
        &self,
        cx: &Cx<'a, G>,
        row: &Row,
        slots: &Slots,
        wanted: Option<usize>,
        every_trail: bool,
        mut why: Option<&mut Choice>,
    ) -> Option<Found<'a>> {
        if let Some(why) = &mut why {
            **why = Choice {
                way: Way::All,
                left: cx.view.node_count(),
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
        let nodes = cx.view.node_count();
        let price = |found: &Narrowed<'a>| found.cost(wanted);
        let own = narrow(&self.own, cx, row, slots, &price, why.is_some());
        let count = own.as_ref().map_or(nodes, |(own, _)| price(own).min(nodes));
        let back = (count > 1).then(|| {
            self.back(
                cx,
                row,
                slots,
                count,
                wanted,
                every_trail,
                why.as_deref_mut(),
            )
        });
        let (found, way, left) = match back.flatten() {
            Some((nodes, way)) => {
                let left = nodes.len();
                (Found::Nodes(nodes), way, left)
            }
            None => {
                let (own, by) = own?;
                let left = own.len();
                if price(&own) > nodes {
                    if let Some(why) = why {
                        why.passed = Some((Way::Own(by), left));
                    }
                    return None;
                }
                (collected(own, cx.view), Way::Own(by), left)
            }
        };
        if let Some(why) = why {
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
    #[allow(clippy::too_many_arguments)]
    fn back<G: GraphView>(
        &self,
        cx: &Cx<'_, G>,
        row: &Row,
        slots: &Slots,
        count: usize,
        wanted: Option<usize>,
        every_trail: bool,
        why: Option<&mut Choice>,
    ) -> Option<(Vec<u32>, Way)> {
        let view = cx.view;
        let too_many = |k: usize| cost(REACHED, k, wanted) > count;
        let mut ways: Vec<(&Via<'q>, Narrowed<'_>, Way)> = Vec::new();
        for (i, via) in self.vias.iter().enumerate() {
            if every_trail && via.rels.iter().any(|rel| rel.hops.is_some()) {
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
                Target::Typed(rel) => match view.index(&Kind::Type) {
                    Some(index) => {
                        let (runs, single) = (runs_of_types(index, &rel.types), true);
                        let runs = Runs {
                            index,
                            runs,
                            single,
                        };
                        (Narrowed::Runs(runs), By::default())
                    }
                    None => continue,
                },
                Target::Found(lookups) => {
                    match narrow(lookups, cx, row, slots, &Narrowed::len, why.is_some()) {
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
        if let Some(why) = why {
            why.passed = first;
        }
        let mut before = 0;
        for (via, found, way) in ways {
            if too_many(found.len()) {
                return None;
            }
            let reached = match (found, &via.target) {
                (Narrowed::Nodes(nodes), _) => nodes,
                (Narrowed::Runs(r), Target::Typed(rel)) => near_ends(view, rel.dir, &r),
                (Narrowed::Runs(r), _) => {
                    let entries = r.runs.iter().flat_map(|run| r.index.nodes(run.clone()));
                    entries.map(|e| view.indexed(e)).collect()
                }
            };
            // All together may take twice the work of one.
            let mut looked = 0;
            let over = |looked: usize| too_many(looked) || too_many((before + looked) / 2);
            let back = via.rels.iter().rev();
            let reached = back.copied().try_fold(reached, |ends, rel| {
                sources(view, rel, ends, &mut looked, &over)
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
        let targets = self.vias.iter().filter_map(|via| match &via.target {
            Target::Found(lookups) => Some(lookups),
            Target::Bound(_) | Target::End(..) | Target::Typed(_) => None,
        });
        for l in targets.chain([&self.own]).flatten() {
            let range = matches!(l.op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
            if let Subject::Entry(kind) = &l.subject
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
        !self.known && targets.any(|t| matches!(t, Target::Typed(_)))
    }

    /// Whether the search tries nodes and relationships that it would not with an index of types, which
    /// `view` does not have.
    pub(crate) fn lacks_types<G: GraphView>(&self, view: &G) -> bool {
        #[cfg(test)]
        if probes::SCAN.get() {
            return false;
        }
        self.asks_for_types() && view.index(&Kind::Type).is_none()
    }

    /// Whether every node has to be tried.
    pub(crate) fn is_none(&self) -> bool {
        self.own.is_empty() && self.vias.is_empty()
    }

    /// Whether every node has to be tried unless relationships are found by their types.
    pub(crate) fn has_only_types(&self) -> bool {
        let mut targets = self.vias.iter().map(|via| &via.target);
        self.own.is_empty() && targets.all(|t| matches!(t, Target::Typed(_)))
    }
}

/// In words, for [`super::explain`].
impl Access<'_> {
    /// The kind of `way` and what it is.
    pub(crate) fn describe(&self, way: &Way, text: &Words<'_>) -> (&'static str, String) {
        match way {
            Way::All => ("all nodes", "all nodes".to_owned()),
            Way::Own(by) => {
                let kind = self.own[by.first].subject.kind();
                (kind, chosen(&self.own, by, text))
            }
            Way::Back(i, by) => {
                let via = &self.vias[*i];
                let kind = match (&via.target, &via.rels[..]) {
                    (Target::End(..), []) => "ends",
                    (Target::Typed(_), []) => "type",
                    _ => "neighbors",
                };
                (kind, via.describe(by, text))
            }
        }
    }

    /// Every way that a row can lead to.
    pub(crate) fn ways(&self) -> Vec<Way> {
        let own = (0..self.own.len()).map(|i| Way::Own(By::one(i)));
        let vias = self.vias.iter().enumerate().flat_map(|(i, via)| {
            let lookups = match &via.target {
                Target::Typed(_) if self.known => 0..0,
                Target::Bound(_) | Target::End(..) | Target::Typed(_) => 0..1,
                Target::Found(lookups) => 0..lookups.len(),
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
                Target::Typed(_) => true,
                Target::Found(lookups) => lookups.iter().all(Lookup::is_fixed),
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

impl Subject {
    fn kind(&self) -> &'static str {
        match self {
            Subject::Id => "id",
            Subject::Entry(Kind::Label) => "label",
            Subject::Entry(Kind::Attr(_)) => "attribute",
            Subject::Entry(Kind::Type) => "type",
        }
    }
}

impl Lookup<'_> {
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

    fn describe(&self, text: &Words<'_>) -> String {
        let operand = match &self.operand {
            // (The operand of a label.)
            Operand::Value(Value::Str(label)) => return format!("label {label}"),
            Operand::Value(v) => v.to_string(),
            Operand::Expr(e) => text.value(e),
            Operand::Any(sides) if sides.len() > 5 => {
                let first = sides[0].describe(text);
                return format!("{first} OR ... {} conditions", sides.len());
            }
            Operand::Any(sides) => {
                let sides: Vec<String> = sides.iter().map(|l| l.describe(text)).collect();
                return sides.join(" OR ");
            }
        };
        let subject = match &self.subject {
            Subject::Entry(Kind::Attr(key)) => format!("attribute {key}"),
            subject => subject.kind().to_owned(),
        };
        let op = match self.op {
            BinOp::In(_) => "IN",
            BinOp::StartsWith => "STARTS WITH",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            _ => "=",
        };
        format!("{subject} {op} {operand}")
    }
}

impl Via<'_> {
    fn describe(&self, by: &By, text: &Words<'_>) -> String {
        let node = text.node(self.node);
        let ends = match &self.target {
            Target::End(rel, _) => format!("ends of {}", rel.var.as_deref().unwrap_or("")),
            Target::Typed(rel) => format!("type {}", rel.types.join(" or ")),
            _ => String::new(),
        };
        let near = match &self.rels[..] {
            [] => return ends,
            [rel] if rel.hops.is_none() => format!("neighbors of {node}"),
            _ => format!("nodes that lead to {node}"),
        };
        match &self.target {
            Target::Bound(_) => near,
            Target::End(..) => format!("{near}, found by the {ends}"),
            Target::Typed(_) => format!("{near}, found by {ends}"),
            Target::Found(lookups) => {
                format!("{near}, found by {}", chosen(lookups, by, text))
            }
        }
    }
}

fn chosen(lookups: &[Lookup<'_>], by: &By, text: &Words<'_>) -> String {
    let used = std::iter::once(by.first).chain(by.others.iter().copied());
    let used: Vec<String> = used.map(|i| lookups[i].describe(text)).collect();
    used.join(" and ")
}

/// The runs of `types` in the index of types.
fn runs_of_types(index: &Index, types: &[String]) -> Vec<Range<usize>> {
    let runs = types.iter().map(|t| index.equal(&Value::from(t.as_str())));
    let mut runs: Vec<Range<usize>> = runs.filter(|run| !run.is_empty()).collect();
    runs.sort_unstable_by_key(|run| run.start);
    runs.dedup();
    runs
}

/// The nodes from which the relationships of `found` can lead along `dir`, each once.
fn near_ends<G: GraphView>(view: &G, dir: Dir, found: &Runs<'_>) -> Vec<u32> {
    let ticker = Ticker::new();
    let mut out = Vec::new();
    for run in &found.runs {
        for (tail, head) in found.index.edges(run.clone()) {
            ticker.tick();
            let both = dir == Dir::Both || !view.is_directed();
            if both || dir == Dir::Out {
                out.push(view.indexed(tail));
            }
            if both || dir == Dir::In {
                out.push(view.indexed(head));
            }
        }
    }
    cancel::sort_by(&mut out, |a, b| a.cmp(b));
    out.dedup();
    out
}

/// A node with fewer neighbors is not worth asking an index.
const HUB: usize = 64;

/// What [`GraphView::neighbors`] gives for `v` along `rel`, without relationships that have none of its
/// types, if there are few that have one compared with the neighbors of `v`. Notes the relationships that
/// are tried because there is no index of types: at a node with many, or everywhere if the search
/// `lacks_types`.
pub(super) fn typed_neighbors<G: GraphView>(
    view: &G,
    v: u32,
    rel: &RelPat,
    lacks_types: bool,
) -> Option<Vec<Neighbor>> {
    #[cfg(test)]
    if probes::SCAN.get() {
        return None;
    }
    if rel.types.is_empty() && !lacks_types {
        return None;
    }
    let degree = degree(view, v, rel.dir);
    if lacks_types {
        view.note_untyped(degree);
        return None;
    }
    #[cfg(test)]
    let eager = probes::EAGER.get();
    #[cfg(not(test))]
    let eager = false;
    if degree < HUB && !eager {
        return None;
    }
    let Some(index) = view.index(&Kind::Type) else {
        view.note_untyped(degree);
        return None;
    };
    let runs = runs_of_types(index, &rel.types);
    if cost(SORTED, runs.iter().map(Range::len).sum(), None) > degree && !eager {
        return None;
    }
    let mut ends = Vec::new();
    for (tail, head) in runs.into_iter().flat_map(|run| index.edges(run)) {
        let (tail, head) = (view.indexed(tail), view.indexed(head));
        if tail == v {
            ends.push(head);
        } else if head == v {
            ends.push(tail);
        }
    }
    cancel::sort_by(&mut ends, |&a, &b| view.node_order(a, b));
    ends.dedup();
    let edges = |end: u32| {
        let edges = view.between(v, end, rel.dir).into_iter().flatten();
        edges.map(move |edge| (end, edge))
    };
    Some(ends.into_iter().flat_map(edges).collect())
}

fn degree<G: GraphView>(view: &G, v: u32, dir: Dir) -> usize {
    match dir {
        Dir::Out => view.out_degree(v),
        Dir::In => view.in_degree(v),
        Dir::Both => view.degree(v),
    }
}

/// The nodes from which a relationship of the pattern `rel` leads to one of `ends`, each once. `None` if that
/// takes a look at `too_many` relationships, with those that were `looked` at before.
fn sources<G: GraphView>(
    view: &G,
    rel: &RelPat,
    ends: Vec<u32>,
    looked: &mut usize,
    too_many: &dyn Fn(usize) -> bool,
) -> Option<Vec<u32>> {
    let ticker = Ticker::new();
    let dir = match rel.dir {
        Dir::Out => Dir::In,
        Dir::In => Dir::Out,
        Dir::Both => Dir::Both,
    };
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
            let more = looked.saturating_add(degree(view, v, dir));
            if too_many(more) {
                return None;
            }
            *looked = more;
            for (u, (tail, head)) in view.neighbors(v, dir) {
                if type_fits(rel, view.edge_attrs(tail, head)) && seen.insert(u) {
                    next.push(u);
                }
            }
        }
        out.extend(&next);
        level = next;
    }
    Some(out)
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
