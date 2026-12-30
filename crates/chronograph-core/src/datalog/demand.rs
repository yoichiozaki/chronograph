//! What rules of one's own read of the literals of OWL 2 RL.
//!
//! Which datatypes a literal belongs to and which literals are different is derived only where a rule
//! can read it. For the rules of the profile their own guards say where (`dt-type2`, `dt-diff`), for
//! rules of one's own the clauses made here. Each has the atoms beside the one that reads: so a rule
//! that binds both literals asks for these pairs only, not for all. A rule for any predicate reads what
//! others ask for, but asks for no pair itself: there is one for every two different literals.

use std::collections::BTreeSet;

use crate::ontology::{OWL, RDF_TYPE};

use super::compile::outer_vars;
use super::syntax::{ArgAst, AtomAst, ClauseAst, CmpOp, ExprAst, LitAst};
use super::term::Term;

/// The clauses that derive what the clauses `own` read, each with the name of its rule. They contain
/// neither negation nor aggregates.
pub(super) fn clauses(own: &[ClauseAst]) -> Vec<(ClauseAst, &'static str)> {
    let different = format!("{OWL}differentFrom");
    let context = Context {
        different: &different,
        unsafe_names: unsafe_names(own),
    };
    let mut out = Vec::new();
    for clause in own {
        let outer: Vec<&LitAst> = clause.body.iter().collect();
        for lit in &clause.body {
            match lit {
                LitAst::Atom(a) | LitAst::Neg(a) => {
                    // By eq-ref every term has a triple with itself.
                    let any = matches!(
                        &a.args[..],
                        [ArgAst::Wild(_), ArgAst::Wild(_), _]
                            | [_, ArgAst::Wild(_), ArgAst::Wild(_)]
                    );
                    if !any {
                        context.read(clause, a, &outer, &mut out);
                    }
                }
                LitAst::Agg { body, .. } => {
                    let all: Vec<&LitAst> = outer.iter().copied().chain(body).collect();
                    for lit in body {
                        if let LitAst::Atom(a) | LitAst::Neg(a) = lit {
                            context.read(clause, a, &all, &mut out);
                        }
                    }
                }
                LitAst::Test { .. } | LitAst::Cmp { .. } => {}
            }
        }
    }
    out
}

struct Context<'a> {
    different: &'a str,
    /// See [`unsafe_names`].
    unsafe_names: BTreeSet<&'a str>,
}

impl Context<'_> {
    /// Adds the clauses for what `atom` reads, in a body with the literals `lits`.
    fn read(
        &self,
        clause: &ClauseAst,
        atom: &AtomAst,
        lits: &[&LitAst],
        out: &mut Vec<(ClauseAst, &'static str)>,
    ) {
        if atom.name != "t" || atom.args.len() != 3 {
            return;
        }
        let pos = atom.pos;
        for (predicate, types) in [(RDF_TYPE, true), (self.different, false)] {
            if !may_be(&atom.args[1], predicate) || (!types && !self.names_pairs(atom, lits)) {
                continue;
            }
            // The predicate is known now.
            let known = |v: &str| matches!(&atom.args[1], ArgAst::Var(p, _) if p == v);
            let value = |arg: &ArgAst| match arg {
                ArgAst::Var(v, p) if known(v) => ArgAst::Const(Term::from(predicate), *p),
                other => other.clone(),
            };
            // No program can write names with a space.
            let end = |i: usize| match value(&atom.args[i]) {
                ArgAst::Wild(p) => var(&format!("any {i}"), p),
                other => other,
            };
            let (s, o) = (end(0), end(2));
            if !may_be_literal(&s) || (!types && !may_be_literal(&o)) {
                continue;
            }
            let mut body = if types {
                vec![LitAst::Atom(make("datatype", vec![o.clone()], pos))]
            } else {
                let data = |x: &ArgAst, v: &str| {
                    LitAst::Atom(make("literal", vec![x.clone(), var(v, pos)], pos))
                };
                vec![data(&s, "value 0"), data(&o, "value 2")]
            };
            // The types that a rule reads concern the datatype only, whichever literal it is.
            let concerns = |arg: &ArgAst| {
                matches!(arg, ArgAst::Var(v, _)
                    if known(v) || matches!(&o, ArgAst::Var(d, _) if d == v))
            };
            for lit in lits {
                if let LitAst::Atom(a) = lit
                    && self.may_restrict(a, types)
                    && (!types || a.args.iter().any(concerns))
                {
                    let args = a.args.iter().map(value).collect();
                    body.push(LitAst::Atom(make(&a.name, args, a.pos)));
                }
            }
            let mut bound = Vec::new();
            body.iter().for_each(|lit| outer_vars(lit, &mut bound));
            let mut tests = Vec::new();
            for lit in lits {
                let mut vars = Vec::new();
                outer_vars(lit, &mut vars);
                if !vars.iter().all(|v| known(v) || bound.contains(v)) {
                    continue;
                }
                let mut lit = (*lit).clone();
                match &mut lit {
                    LitAst::Test { args, .. } => {
                        args.iter_mut().for_each(|e| replace(e, &known, predicate));
                    }
                    LitAst::Cmp { lhs, rhs, .. } => {
                        replace(lhs, &known, predicate);
                        replace(rhs, &known, predicate);
                    }
                    _ => continue,
                }
                tests.push(lit);
            }
            body.append(&mut tests);
            let (head, rule) = if types {
                (make("typed", vec![o], pos), "dt-type2")
            } else {
                body.push(LitAst::Cmp {
                    op: CmpOp::Ne,
                    lhs: ExprAst::Var("value 0".to_owned(), pos),
                    rhs: ExprAst::Var("value 2".to_owned(), pos),
                    pos,
                });
                let p = ArgAst::Const(Term::from(predicate), pos);
                (make("t", vec![s, p, o], pos), "dt-diff")
            };
            let (start, end) = (clause.start, clause.end);
            let clause = ClauseAst {
                head,
                body,
                start,
                end,
                is_rule: true,
                label: None,
            };
            out.push((clause, rule));
        }
    }

    /// Whether the body names `owl:differentFrom`, or has another atom that says which predicates `atom`
    /// is about.
    fn names_pairs(&self, atom: &AtomAst, lits: &[&LitAst]) -> bool {
        let predicate = match &atom.args[1] {
            ArgAst::Const(..) => return true,
            ArgAst::Wild(_) => return false,
            ArgAst::Var(v, _) => v,
        };
        lits.iter().any(|lit| match lit {
            // (By eq-ref every term has a triple with itself: `t` for any predicate says nothing.)
            LitAst::Atom(a) => {
                !std::ptr::eq(a, atom)
                    && (a.name != "t" || self.may_restrict(a, false))
                    && a.args
                        .iter()
                        .any(|x| matches!(x, ArgAst::Var(v, _) if v == predicate))
            }
            LitAst::Test { args, .. } => args.iter().any(|e| mentions(e, self.different)),
            LitAst::Cmp { lhs, rhs, .. } => {
                mentions(lhs, self.different) || mentions(rhs, self.different)
            }
            LitAst::Neg(_) | LitAst::Agg { .. } => false,
        })
    }

    /// Whether `atom` may stand in the body of a clause made here. It must not read what such clauses
    /// derive, or two of them could wait for each other; only the types, which wait for no pair, may
    /// restrict the pairs. And it must not make a negation part of a cycle.
    fn may_restrict(&self, atom: &AtomAst, types: bool) -> bool {
        if atom.name != "t" {
            return !self.unsafe_names.contains(&*atom.name);
        }
        atom.args.get(1).is_some_and(|p| match p {
            ArgAst::Const(..) => !may_be(p, self.different) && !(types && may_be(p, RDF_TYPE)),
            _ => false,
        })
    }
}

fn make(name: &str, args: Vec<ArgAst>, pos: usize) -> AtomAst {
    AtomAst {
        name: name.to_owned(),
        pos,
        args,
    }
}

fn var(name: &str, pos: usize) -> ArgAst {
    ArgAst::Var(name.to_owned(), pos)
}

fn may_be(arg: &ArgAst, id: &str) -> bool {
    match arg {
        ArgAst::Const(c, _) => c.as_str() == Some(id),
        _ => true,
    }
}

fn may_be_literal(arg: &ArgAst) -> bool {
    match arg {
        ArgAst::Const(c, _) => c.as_str().is_some_and(|c| c.starts_with('"')),
        _ => true,
    }
}

fn mentions(e: &ExprAst, id: &str) -> bool {
    match e {
        ExprAst::Var(..) => false,
        ExprAst::Const(c) => c.as_str() == Some(id),
        ExprAst::Neg(a) => mentions(a, id),
        ExprAst::Chain(first, rest) => {
            mentions(first, id) || rest.iter().any(|(_, e)| mentions(e, id))
        }
        ExprAst::Call(_, args) => args.iter().any(|e| mentions(e, id)),
    }
}

/// Replaces the variables that are `known` by the constant `value`.
fn replace(e: &mut ExprAst, known: &dyn Fn(&str) -> bool, value: &str) {
    match e {
        ExprAst::Var(v, _) if known(v) => *e = ExprAst::Const(Term::from(value)),
        ExprAst::Var(..) | ExprAst::Const(_) => {}
        ExprAst::Neg(a) => replace(a, known, value),
        ExprAst::Chain(first, rest) => {
            replace(first, known, value);
            rest.iter_mut().for_each(|(_, e)| replace(e, known, value));
        }
        ExprAst::Call(_, args) => args.iter_mut().for_each(|e| replace(e, known, value)),
    }
}

/// The relations of `own` that depend on a negation or an aggregate over more than asserted triples
/// before they depend on `t`. If a clause for `t` read one of them, a program that has a stratification
/// could lose it.
fn unsafe_names(own: &[ClauseAst]) -> BTreeSet<&str> {
    let mut out: BTreeSet<&str> = BTreeSet::new();
    loop {
        let before = out.len();
        for clause in own {
            let depends = clause.body.iter().any(|lit| match lit {
                LitAst::Atom(a) => out.contains(&*a.name),
                LitAst::Neg(a) => a.name != "triple",
                LitAst::Agg { body, .. } => body
                    .iter()
                    .any(|l| matches!(l, LitAst::Atom(a) | LitAst::Neg(a) if a.name != "triple")),
                LitAst::Test { .. } | LitAst::Cmp { .. } => false,
            });
            if depends && clause.head.name != "t" {
                out.insert(&clause.head.name);
            }
        }
        if out.len() == before {
            return out;
        }
    }
}
