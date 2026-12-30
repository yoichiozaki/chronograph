//! What [`super::super::explain`] says about lookups.

use super::super::explain::Words;
use super::super::syntax::{BinOp, RelPat};
use super::{Access, By, Lookup, Operand, Subject, Target, Via, Way};
use crate::attrs::Value;
use crate::lookup::Kind;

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
                    (Target::Rel(_, lookups), []) => lookups[by.first].subject.kind(),
                    _ => "neighbors",
                };
                (kind, via.describe(by, text))
            }
        }
    }
}

impl Subject {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Subject::Id => "id",
            Subject::Entry(Kind::Label) => "label",
            Subject::Entry(Kind::Attr(_)) => "attribute",
            Subject::Entry(Kind::Type) => "type",
            Subject::Entry(Kind::EdgeAttr(_)) => "relationship attribute",
        }
    }
}

impl Lookup<'_> {
    pub(super) fn describe(&self, text: &Words<'_>) -> String {
        let operand = match &self.operand {
            // (A label or a type.)
            Operand::Value(Value::Str(name)) => return format!("{} {name}", self.subject.kind()),
            Operand::Value(v) => v.to_string(),
            Operand::Expr(e) => text.value(e),
            Operand::Any(sides) if self.is_type() && self.is_named() => {
                let names = sides.iter().map(|l| match &l.operand {
                    Operand::Value(Value::Str(name)) => &**name,
                    _ => "",
                });
                return format!("type {}", names.collect::<Vec<_>>().join(" or "));
            }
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
            Subject::Entry(Kind::Attr(key) | Kind::EdgeAttr(key)) => {
                format!("{} {key}", self.subject.kind())
            }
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
    pub(super) fn describe(&self, by: &By, text: &Words<'_>) -> String {
        let node = text.node(self.node);
        let ends = match &self.target {
            Target::End(rel, _) => format!("ends of {}", rel.var.as_deref().unwrap_or("")),
            Target::Rel(_, lookups) => chosen(lookups, by, text),
            _ => String::new(),
        };
        let near = match &self.rels[..] {
            [] => return ends,
            [hop] if hop.rel.hops.is_none() => format!("neighbors of {node}"),
            _ => format!("nodes that lead to {node}"),
        };
        match &self.target {
            Target::Bound(_) => near,
            Target::End(..) => format!("{near}, found by the {ends}"),
            Target::Rel(..) => format!("{near}, found by {ends}"),
            Target::Found(lookups) => {
                format!("{near}, found by {}", chosen(lookups, by, text))
            }
        }
    }
}

pub(super) fn chosen(lookups: &[Lookup<'_>], by: &By, text: &Words<'_>) -> String {
    let used = std::iter::once(by.first).chain(by.others.iter().copied());
    let used: Vec<String> = used.map(|i| lookups[i].describe(text)).collect();
    used.join(" and ")
}

/// How [`super::explain`] says that the index gave the relationships of a node: by the types of the pattern
/// `rel`, or by the condition number `by` of `types`.
pub(in super::super) fn types_in_words(
    rel: &RelPat,
    types: &[Lookup<'_>],
    by: Option<usize>,
    text: &Words<'_>,
) -> String {
    match by {
        None => format!("type {}", rel.types.join(" or ")),
        Some(i) => types[i].describe(text),
    }
}
