//! Which expressions cannot raise an error, whatever the graph holds. A search leaves out only nodes that fail behind
//! such checks, and only such a check may come before one that is written first.

use super::super::analysis::{DEGREES, children, free_vars, has_subquery};
use super::super::matcher::Condition;
use super::super::syntax::{BinOp, ClauseKind, Expr, NodePat, Pattern, Query, RelPat};
use super::super::update::WEIGHT;
use super::plan::{Known, Planner};
use crate::attrs::Value;

/// What is known of the value of an expression before it is evaluated, if evaluating it cannot
/// fail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sure {
    /// A boolean or null.
    Truth,
    Any,
}

/// What one of several expressions gives.
fn one_of(all: impl IntoIterator<Item = Option<Sure>>) -> Option<Sure> {
    let mut all = all.into_iter();
    all.try_fold(Sure::Truth, |known, sure| {
        Some(if sure? == Sure::Truth {
            known
        } else {
            Sure::Any
        })
    })
}

/// A variable that a part of an expression binds, and what it is if that is known: `"node"` or `"relationship"`.
type Own<'e> = (&'e str, Option<&'static str>);

impl Planner<'_> {
    /// Whether the checks of a node cannot fail, when they are made with the slots `known` bound.
    pub(super) fn sure_node(
        &self,
        pat: &NodePat,
        conditions: &[Condition<'_>],
        known: Known<'_>,
    ) -> bool {
        self.sure_props(pat, known) && conditions.iter().all(|c| self.sure_condition(c))
    }

    pub(super) fn sure_props(&self, pat: &NodePat, known: Known<'_>) -> bool {
        pat.props.iter().all(|(_, e)| self.sure_prop(e, known))
    }

    pub(super) fn sure_rel(&self, rel: &RelPat, known: Known<'_>) -> bool {
        let mut props = rel.props.iter();
        props.all(|(key, e)| self.sure_prop(e, known) && !(self.weights && key == WEIGHT))
    }

    /// Whether evaluating the value of a property in a pattern cannot fail. (Unlike a condition, it
    /// may read variables that are not bound yet, which is an error.)
    fn sure_prop(&self, e: &Expr, known: Known<'_>) -> bool {
        self.readable(e, known) && self.sure(e).is_some()
    }

    pub(super) fn readable(&self, e: &Expr, known: Known<'_>) -> bool {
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
    pub(super) fn sure(&self, e: &Expr) -> Option<Sure> {
        self.sure_in(e, &[])
    }

    /// The same for a part of an expression that sees the variables `own`, the innermost last.
    fn sure_in(&self, e: &Expr, own: &[Own<'_>]) -> Option<Sure> {
        let truth = |ok: bool| ok.then_some(Sure::Truth);
        let of_value = |v: &Value| match v {
            Value::Bool(_) | Value::Null => Sure::Truth,
            _ => Sure::Any,
        };
        let sure = |x: &Expr| self.sure_in(x, own);
        let kind = |x: &Expr| self.kind(x, own);
        match e {
            Expr::Lit(v) => Some(of_value(v)),
            Expr::Null => Some(Sure::Truth),
            Expr::Param(name) => self.params.get(name).map(of_value),
            Expr::Var(_) => Some(Sure::Any),
            Expr::List(_) | Expr::Map(_) => {
                let all = one_of(children(e).into_iter().map(sure));
                all.map(|_| Sure::Any)
            }
            Expr::Prop(x, _) => matches!(kind(x)?, "node" | "relationship").then_some(Sure::Any),
            Expr::Not(x) => truth(sure(x)? == Sure::Truth),
            Expr::IsNull(x, _) => truth(sure(x).is_some()),
            Expr::HasLabels(x, _) => truth(matches!(kind(x)?, "node" | "relationship")),
            Expr::Compare(..) => truth(children(e).into_iter().all(|x| sure(x).is_some())),
            Expr::Chain(first, rest) => {
                let mut value = sure(first)?;
                for (op, x) in rest {
                    let operand = sure(x);
                    let ok = match op {
                        BinOp::And | BinOp::Or | BinOp::Xor => {
                            value == Sure::Truth && operand == Some(Sure::Truth)
                        }
                        BinOp::In(_) => self.sure_list(x, own),
                        BinOp::StartsWith | BinOp::EndsWith | BinOp::Contains => operand.is_some(),
                        _ => false,
                    };
                    value = truth(ok)?;
                }
                Some(value)
            }
            Expr::Call { name, args, .. } => match (name.as_str(), &args[..]) {
                ("coalesce", args) => one_of(args.iter().map(sure)),
                ("id", [x]) => matches!(kind(x)?, "node" | "relationship").then_some(Sure::Any),
                (name, [x]) if name == "labels" || DEGREES.contains(&name) => {
                    (kind(x)? == "node").then_some(Sure::Any)
                }
                ("type" | "startnode" | "endnode", [x]) => {
                    (kind(x)? == "relationship").then_some(Sure::Any)
                }
                _ => None,
            },
            Expr::Case {
                operand,
                whens,
                default,
            } => {
                let tests = one_of(whens.iter().map(|(when, _)| sure(when)))?;
                let tested = match operand {
                    Some(x) => sure(x).is_some(),
                    None => tests == Sure::Truth,
                };
                let then = whens.iter().map(|(_, then)| then);
                let gives = one_of(then.chain(default.as_deref()).map(sure))?;
                tested.then_some(gives)
            }
            Expr::Quantified {
                var, list, pred, ..
            } => {
                let inner = [own, &[(var, None)]].concat();
                let ok = self.sure_list(list, own);
                truth(ok && self.sure_in(pred, &inner) == Some(Sure::Truth))
            }
            Expr::ListComp {
                var,
                list,
                filter,
                map,
            } => {
                let inner = [own, &[(var, None)]].concat();
                let filter = filter.as_ref().map(|e| self.sure_in(e, &inner));
                let map = map.as_ref().map(|e| self.sure_in(e, &inner));
                let ok = filter.is_none_or(|sure| sure == Some(Sure::Truth))
                    && map.is_none_or(|sure| sure.is_some());
                (ok && self.sure_list(list, own)).then_some(Sure::Any)
            }
            Expr::Exists(_, query) => truth(self.sure_query(query, own)),
            Expr::Count(_, query) | Expr::Collect(_, query) => {
                self.sure_query(query, own).then_some(Sure::Any)
            }
            _ => None,
        }
    }

    /// Whether `e` is sure to be a list or null.
    fn sure_list(&self, e: &Expr, own: &[Own<'_>]) -> bool {
        match e {
            Expr::Null => true,
            Expr::List(_) | Expr::ListComp { .. } | Expr::Collect(..) => {
                self.sure_in(e, own).is_some()
            }
            Expr::Param(name) => {
                matches!(self.params.get(name), Some(Value::List(_) | Value::Null))
            }
            _ => false,
        }
    }

    /// What `e` gives if that is not null: a node or a relationship.
    fn kind(&self, e: &Expr, own: &[Own<'_>]) -> Option<&'static str> {
        match e {
            Expr::Var(v) => self.held(v, own)?,
            Expr::Call { name, args, .. } if name == "startnode" || name == "endnode" => {
                (self.kind(args.first()?, own)? == "relationship").then_some("node")
            }
            _ => None,
        }
    }

    /// What the variable `name` holds, if there is one.
    fn held(&self, name: &str, own: &[Own<'_>]) -> Option<Option<&'static str>> {
        match own.iter().rev().find(|(v, _)| *v == name) {
            Some((_, kind)) => Some(*kind),
            None => self.slots.contains_key(name).then(|| self.seg.kind(name)),
        }
    }

    /// Whether a run of the subquery `query` cannot raise an error.
    fn sure_query(&self, query: &Query, own: &[Own<'_>]) -> bool {
        // (A limit does.)
        !self.limited
            && query.parts.iter().all(|part| {
                let mut own = own.to_vec();
                part.clauses.iter().all(|clause| match &clause.kind {
                    ClauseKind::Match {
                        patterns, filter, ..
                    } => {
                        let filter = filter.as_ref();
                        self.sure_patterns(patterns, &mut own)
                            && filter.is_none_or(|e| self.sure_in(e, &own) == Some(Sure::Truth))
                    }
                    ClauseKind::Return(p) => {
                        let plain = p.order.is_empty() && p.skip.is_none() && p.limit.is_none();
                        plain && p.items.iter().all(|(e, _)| self.sure_in(e, &own).is_some())
                    }
                    _ => false,
                })
            })
    }

    /// The same for the patterns of a `MATCH` in one, whose variables are added to `own`.
    fn sure_patterns<'e>(&self, patterns: &'e [Pattern], own: &mut Vec<Own<'e>>) -> bool {
        let before = own.len();
        let mut fits = |var: &'e Option<String>, kind: Option<&'static str>| {
            let Some(var) = var else { return true };
            match self.held(var, own) {
                // Something else than what it is taken for would be an error.
                Some(held) => kind.is_some() && held == kind,
                None => {
                    own.push((var, kind));
                    true
                }
            }
        };
        let mut props: Vec<&Expr> = Vec::new();
        for p in patterns {
            let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, node)| node));
            for node in nodes {
                if !fits(&node.var, Some("node")) {
                    return false;
                }
                props.extend(node.props.iter().map(|(_, e)| e));
            }
            for (rel, _) in &p.steps {
                if !fits(&rel.var, rel.hops.is_none().then_some("relationship")) {
                    return false;
                }
                props.extend(rel.props.iter().map(|(_, e)| e));
            }
            if p.shortest.is_some() || !fits(&p.path, None) {
                return false;
            }
        }
        // A property may read only what is bound before the clause.
        let before = &own[..before];
        props.into_iter().all(|e| {
            let mut bound = !has_subquery(e);
            free_vars(e, &[], &mut |v| bound &= self.held(v, before).is_some());
            bound && self.sure_in(e, before).is_some()
        })
    }
}
