//! Planning the lookups of a clause: which checks name nodes or relationships, and which of them no error of
//! an earlier check forbids.

use std::collections::{BTreeMap, HashSet};

use super::super::analysis::{DEGREES, children, free_vars};
use super::super::exec::Segment;
use super::super::matcher::{Condition, EndFirst, NamedPath, Step};
use super::super::syntax::{BinOp, Expr, NodePat, RelPat};
use super::super::update::WEIGHT;
use super::super::value::Slots;
use super::{Access, Hop, Lookup, Operand, Subject, Target, Via};
use crate::attrs::Value;
use crate::lookup::Kind;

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

/// What is planned for one step.
#[derive(Default)]
struct Planned<'q> {
    access: Access<'q>,
    rel_sure: bool,
    node_sure: bool,
    end_first: Option<EndFirst>,
    types: Vec<Lookup<'q>>,
}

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
    /// Whether trails and paths count for `max_rows`. Then no node is left out for what lies behind them: how
    /// the start is found depends on the sizes and on the indexes that there are, and the count
    /// would, too.
    pub(crate) limited: bool,
}

impl Planner<'_> {
    /// Plans the access of every step of a clause that starts a pattern at a node that is not
    /// bound, and which steps check nothing that can fail.
    pub(crate) fn plan<'q>(&self, steps: &mut [Step<'q>], after: &[Vec<Condition<'q>>]) {
        let planned = self.accesses(steps, after);
        for (step, planned) in steps.iter_mut().zip(planned) {
            match step {
                Step::Start { access, sure, .. } => {
                    *access = planned.access;
                    *sure = planned.node_sure;
                }
                Step::Expand {
                    rel_sure,
                    node_sure,
                    end_first,
                    types,
                    ..
                } => {
                    *rel_sure = planned.rel_sure;
                    *node_sure = planned.node_sure;
                    *end_first = planned.end_first;
                    *types = planned.types;
                }
            }
        }
    }

    fn accesses<'q>(&self, steps: &[Step<'q>], after: &[Vec<Condition<'q>>]) -> Vec<Planned<'q>> {
        let mut out: Vec<Planned<'q>> = steps.iter().map(|_| Planned::default()).collect();
        let rels = steps.iter().filter(|s| matches!(s, Step::Expand { .. }));
        let alone = rels.take(2).count() == 1;
        // The slots that the steps so far bind, without those bound before the clause: a statement
        // can have thousands of clauses, each with all variables of those before it.
        let mut own: HashSet<usize> = HashSet::new();
        let mut paths = self.paths.iter().peekable();
        for (i, step) in steps.iter().enumerate() {
            let slot = match step {
                Step::Start { pat, slot, .. } => {
                    let known = |s: usize| s < self.bound || own.contains(&s);
                    out[i].node_sure = self.sure_props(pat, &known);
                    *slot
                }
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
                        out[i].end_first =
                            self.end_first(node, *node_slot, &after[i], &known, alone);
                    }
                    let rel_sure = self.sure_rel(rel, &known);
                    own.extend(rel_slot);
                    let known = |s: usize| s < self.bound || own.contains(&s);
                    // (Those of the node are checked before whether it is the one that is bound.)
                    let node_sure = self.sure_props(node, &known);
                    (out[i].rel_sure, out[i].node_sure) = (rel_sure, node_sure);
                    // (The conditions on the relationship of a shortest path are checked once it is found.)
                    if rel_sure && node_sure && shortest.is_none() {
                        let known = |s: usize| known(s) && Some(s) != *rel_slot;
                        out[i].types = self.types(rel, &after[i], &known);
                    }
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
                        Target::Rel(..) => false,
                        Target::Found(lookups) => lookups.iter().any(id),
                    });
                out[i].access = Access { own, vias, known };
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
                shortest,
                ..
            } = step
            else {
                break;
            };
            sure &= self.sure_rel(rel, &|s| bound(s) || own.contains(&s));
            if !sure || self.limited && shortest.is_some() {
                break;
            }
            own.extend(rel_slot);
            let known = |s: usize| bound(s) || own.contains(&s);
            let sure_props = self.sure_props(node, &known);
            let conditions = if sure_props { &after[j][..] } else { &[] };
            let target = match rel_slot {
                Some(s) if bound(*s) => rel.hops.is_none().then_some(Target::End(rel, *s)),
                // (Every trail that is not empty begins with a relationship that fits the pattern.)
                _ => {
                    let found = match rel.hops {
                        Some((0, _)) => Vec::new(),
                        _ => self.rel_lookups(rel, conditions, bound),
                    };
                    (!found.is_empty()).then_some(Target::Rel(rel, found))
                }
            };
            vias.extend(target.map(|target| Via {
                rels: rels.clone(),
                node: last,
                target,
            }));
            // (A start without a relationship that fits has no trail.)
            if self.limited && rel.hops.is_some() {
                break;
            }
            last = node;
            rels.push(Hop {
                rel,
                types: self.types(rel, conditions, bound),
            });
            let target = match node_slot {
                Some(s) if own.contains(s) => None,
                // (The properties of the pattern are checked before whether the node is this one.)
                Some(s) if bound(*s) => sure_props.then_some(Target::Bound(*s)),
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
        if let Some(var) = pat.var.as_deref() {
            self.conditions(Of::Node(var), conditions, bound, &mut out);
        }
        out
    }

    /// The same for a relationship of the pattern `rel`.
    fn rel_lookups<'q>(
        &self,
        rel: &'q RelPat,
        conditions: &[Condition<'q>],
        bound: Known<'_>,
    ) -> Vec<Lookup<'q>> {
        let mut out = Vec::new();
        let mut types = rel.types.iter().map(|t| Lookup {
            subject: Subject::Entry(Kind::Type),
            op: BinOp::Eq,
            operand: Operand::Value(Value::from(t.as_str())),
        });
        match rel.types.len() {
            0 | 1 => out.extend(types.next()),
            _ => out.push(Lookup {
                subject: Subject::Entry(Kind::Type),
                op: BinOp::Or,
                operand: Operand::Any(types.collect()),
            }),
        }
        for (key, e) in &rel.props {
            if !self.readable(e, bound) {
                return out;
            }
            out.push(Lookup {
                subject: Subject::Entry(Kind::EdgeAttr(key.as_str().into())),
                op: BinOp::Eq,
                operand: Operand::Expr(e),
            });
        }
        // (The variable of a trail is the list of its relationships.)
        if let (Some(var), None) = (rel.var.as_deref(), rel.hops) {
            self.conditions(Of::Rel(var), conditions, bound, &mut out);
        }
        out
    }

    /// The conditions that name the types of the relationship `rel`, up to the first one before which
    /// another check may fail.
    fn types<'q>(
        &self,
        rel: &'q RelPat,
        conditions: &[Condition<'q>],
        bound: Known<'_>,
    ) -> Vec<Lookup<'q>> {
        let mut out = Vec::new();
        if let (Some(var), None) = (rel.var.as_deref(), rel.hops) {
            let sure = |c: &&Condition<'q>| {
                let own = lookups_of(c, Of::Rel(var));
                self.sure_condition(c) || own.iter().any(Lookup::is_type)
            };
            for c in conditions.iter().take_while(sure) {
                let own = lookups_of(c, Of::Rel(var)).into_iter();
                out.extend(own.filter(Lookup::is_type));
            }
            let readable = |l: &Lookup<'_>| l.operands(&|e| self.readable(e, bound));
            if let Some(end) = out.iter().position(|l| !readable(l)) {
                out.truncate(end);
            }
        }
        out
    }

    /// Adds those among the `conditions` (see [`Planner::lookups`]).
    fn conditions<'q>(
        &self,
        of: Of<'_>,
        conditions: &[Condition<'q>],
        bound: Known<'_>,
        out: &mut Vec<Lookup<'q>>,
    ) {
        for c in conditions {
            let found = lookups_of(c, of);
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
    }

    /// Whether the checks of a node cannot fail, when they are made with the slots `known` bound.
    fn sure_node(&self, pat: &NodePat, conditions: &[Condition<'_>], known: Known<'_>) -> bool {
        self.sure_props(pat, known) && conditions.iter().all(|c| self.sure_condition(c))
    }

    fn sure_props(&self, pat: &NodePat, known: Known<'_>) -> bool {
        pat.props.iter().all(|(_, e)| self.sure_prop(e, known))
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
        let kind = |x: &Expr| match x {
            Expr::Var(v) => self.seg.kind(v),
            _ => None,
        };
        match e {
            Expr::Lit(v) => Some(of_value(v)),
            Expr::Null => Some(Sure::Truth),
            Expr::Param(name) => self.params.get(name).map(of_value),
            Expr::Var(_) => Some(Sure::Any),
            Expr::List(_) | Expr::Map(_) => {
                let mut items = children(e).into_iter();
                let sure = items.all(|x| self.sure(x).is_some());
                sure.then_some(Sure::Any)
            }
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

/// A variable of a pattern.
#[derive(Clone, Copy)]
enum Of<'v> {
    Node(&'v str),
    Rel(&'v str),
}

/// The lookups that find the nodes, or the relationships, for which the condition holds of the variable
/// `of` (all of them must hold), if there are any.
fn lookups_of<'q>(c: &Condition<'q>, of: Of<'_>) -> Vec<Lookup<'q>> {
    let (Of::Node(var) | Of::Rel(var)) = of;
    let own = |x: &Expr| matches!(x, Expr::Var(v) if v == var);
    let subject = |x: &Expr| match x {
        Expr::Prop(x, key) if own(x) => Some(Subject::Entry(match of {
            Of::Node(_) => Kind::Attr(key.as_str().into()),
            Of::Rel(_) => Kind::EdgeAttr(key.as_str().into()),
        })),
        Expr::Call { name, args, .. } if args.first().is_some_and(own) => {
            match (of, name.as_str()) {
                (Of::Node(_), "id") => Some(Subject::Id),
                (Of::Rel(_), "type") => Some(Subject::Entry(Kind::Type)),
                _ => None,
            }
        }
        _ => None,
    };
    let lookup = |x: &Expr, op: BinOp, operand: &'q Expr| {
        let subject = subject(x)?;
        let possible = match subject {
            Subject::Id | Subject::Entry(Kind::Type) => matches!(op, BinOp::Eq | BinOp::In(_)),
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
                subject: Subject::Entry(match of {
                    Of::Node(_) => Kind::Label,
                    Of::Rel(_) => Kind::Type,
                }),
                op: BinOp::Eq,
                operand: Operand::Value(Value::from(l.as_str())),
            })
            .collect(),
        Condition::True(Expr::Chain(x, rest)) => match &rest[..] {
            [(op @ (BinOp::In(_) | BinOp::StartsWith), operand)] => {
                lookup(x, *op, operand).into_iter().collect()
            }
            [(BinOp::Or, _), ..] => any_of(x, rest, of).into_iter().collect(),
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
fn any_of<'q>(first: &'q Expr, rest: &'q [(BinOp, Expr)], of: Of<'_>) -> Option<Lookup<'q>> {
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
        let side = lookups_of(&c, of).into_iter().next()?;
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
