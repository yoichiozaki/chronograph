//! Name resolution, safety (range restriction) and stratification checks, and join plans.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::rdf::Graphs;
use crate::rdf::check::{is_term, is_triple};

use super::demand;
use super::edb::Used;
use super::syntax::{
    self, AggFn, ArgAst, AtomAst, BinOp, CmpOp, ExprAst, Func, Label, LitAst, TestFn, syntax_error,
};
use super::term::{Id, Term};

pub(crate) type RelId = usize;
pub(crate) type Var = u16;

/// The relations every program can read from its snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Builtin {
    Node,
    Edge,
    WEdge,
    PEdge,
    WPEdge,
    Triple,
    Quad,
    Attr,
    EAttr,
    PAttr,
    Label,
}

impl Builtin {
    pub(crate) const ALL: [Builtin; 11] = [
        Builtin::Node,
        Builtin::Edge,
        Builtin::WEdge,
        Builtin::PEdge,
        Builtin::WPEdge,
        Builtin::Triple,
        Builtin::Quad,
        Builtin::Attr,
        Builtin::EAttr,
        Builtin::PAttr,
        Builtin::Label,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Builtin::Node => "node",
            Builtin::Edge | Builtin::WEdge => "edge",
            Builtin::PEdge | Builtin::WPEdge => "pedge",
            Builtin::Triple => "triple",
            Builtin::Quad => "quad",
            Builtin::Attr => "attr",
            Builtin::EAttr => "eattr",
            Builtin::PAttr => "pattr",
            Builtin::Label => "label",
        }
    }

    pub(crate) fn arity(self) -> usize {
        match self {
            Builtin::Node => 1,
            Builtin::Edge | Builtin::Label => 2,
            Builtin::WEdge | Builtin::PEdge | Builtin::Triple | Builtin::Attr => 3,
            Builtin::WPEdge | Builtin::Quad | Builtin::EAttr => 4,
            Builtin::PAttr => 5,
        }
    }

    fn arities(name: &str) -> Option<&'static str> {
        Some(match name {
            "node" => "1 argument",
            "edge" => "2 or 3 arguments",
            "pedge" => "3 or 4 arguments",
            "triple" | "attr" => "3 arguments",
            "quad" | "eattr" => "4 arguments",
            "pattr" => "5 arguments",
            "label" => "2 arguments",
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RelKind {
    /// Read from the snapshot.
    Snapshot(Builtin),
    /// Defined by the program's facts and rules.
    Defined,
    /// The groups and values of one aggregate literal (hidden).
    Aggregate(usize),
}

pub(crate) struct RelInfo {
    pub(crate) name: Arc<str>,
    pub(crate) arity: usize,
    pub(crate) kind: RelKind,
    /// The stratum computing it (snapshot relations: none).
    pub(crate) stratum: Option<usize>,
    /// Column orders of its indexes; the first is the natural order.
    pub(crate) indexes: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arg {
    Var(Var),
    Const(Id),
}

#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Var(Var),
    Const(Id),
    Neg(Box<Expr>),
    /// Operands joined by operators of one precedence, applied from the left.
    Chain(Box<Expr>, Vec<(BinOp, Expr)>),
    Call(Func, Vec<Expr>),
}

impl Expr {
    fn vars(&self, out: &mut Vec<Var>) {
        match self {
            Expr::Var(v) => out.push(*v),
            Expr::Const(_) => {}
            Expr::Neg(e) => e.vars(out),
            Expr::Chain(first, rest) => {
                first.vars(out);
                rest.iter().for_each(|(_, e)| e.vars(out));
            }
            Expr::Call(_, args) => args.iter().for_each(|a| a.vars(out)),
        }
    }

    fn bound(&self, bound: &[bool]) -> bool {
        let mut vs = Vec::new();
        self.vars(&mut vs);
        vs.iter().all(|v| bound[*v as usize])
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Lit {
    Pos {
        rel: RelId,
        args: Vec<Arg>,
    },
    /// `None` arguments are wildcards (existential inside the negation).
    Neg {
        rel: RelId,
        args: Vec<Option<Arg>>,
    },
    Agg {
        agg: usize,
        rel: RelId,
        key: Vec<Var>,
        out: Var,
    },
    Test {
        neg: bool,
        test: TestFn,
        args: Vec<Expr>,
    },
    Cmp {
        op: CmpOp,
        lhs: Expr,
        rhs: Expr,
    },
}

impl Lit {
    /// The relation this literal reads, if any.
    pub(crate) fn reads(&self) -> Option<RelId> {
        match self {
            Lit::Pos { rel, .. } | Lit::Neg { rel, .. } | Lit::Agg { rel, .. } => Some(*rel),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Col {
    Bind(Var),
    Check(Var),
}

/// How one value of a tuple binds a variable: binds it, checks it against an already bound
/// one, or checks it against a constant.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Bind {
    Var(Var),
    Check(Var),
    Const(Id),
}

#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// Every tuple of `rel` (through index `index`) starting with `prefix`; the remaining
    /// columns of the index order bind or check variables.
    Scan {
        lit: usize,
        rel: RelId,
        index: usize,
        prefix: Vec<Arg>,
        rest: Vec<Col>,
    },
    /// No tuple of `rel` starts with `prefix` in index `index`.
    Neg {
        lit: usize,
        rel: RelId,
        index: usize,
        prefix: Vec<Arg>,
    },
    /// The value of aggregate `agg` for the group `key` (its default if the group has no
    /// match; no binding if it has none), bound to or checked against `out`.
    Agg {
        lit: usize,
        agg: usize,
        rel: RelId,
        key: Vec<Var>,
        out: Var,
        out_bound: bool,
    },
    Test {
        neg: bool,
        test: TestFn,
        args: Vec<Expr>,
    },
    Cmp {
        op: CmpOp,
        lhs: Expr,
        rhs: Expr,
    },
    Assign {
        var: Var,
        expr: Expr,
    },
}

/// A plan started from the changes of one literal: `bind` binds the values of a change entry
/// (a tuple for positive atoms, the values of the non-wildcard arguments for negated atoms,
/// the group key and value for aggregates), `steps` evaluates the other literals.
#[derive(Clone, Debug)]
pub(crate) struct DeltaPlan {
    pub(crate) bind: Vec<Bind>,
    pub(crate) steps: Vec<Step>,
}

pub(crate) struct Rule {
    pub(crate) clause: usize,
    pub(crate) head: RelId,
    pub(crate) head_args: Vec<Arg>,
    pub(crate) lits: Vec<Lit>,
    pub(crate) nvars: usize,
    /// Variable names (`None` for anonymous variables), for explanations.
    pub(crate) names: Vec<Option<Arc<str>>>,
    pub(crate) full: Vec<Step>,
    /// Per literal: the plan started from its changes (literals that read a relation).
    pub(crate) deltas: Vec<Option<DeltaPlan>>,
    /// The plan with the head's variables bound from a fact (rederivation, explanations).
    pub(crate) bound: DeltaPlan,
    /// Literals reading a relation of the rule's own (recursive) stratum.
    pub(crate) recursive: Vec<bool>,
}

pub(crate) struct Aggregate {
    pub(crate) rel: RelId,
    pub(crate) func: AggFn,
    pub(crate) lits: Vec<Lit>,
    pub(crate) nvars: usize,
    /// Group variables, in the order of the relation's key columns.
    pub(crate) key: Vec<Var>,
    pub(crate) expr: Option<Expr>,
    pub(crate) full: Vec<Step>,
    /// The plan with the group's variables bound.
    pub(crate) group: DeltaPlan,
    pub(crate) deltas: Vec<Option<DeltaPlan>>,
    /// Value of a group without matches: `0` for `count` and `sum`.
    pub(crate) default: Option<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StratumKind {
    /// A relation defined by facts only.
    Static,
    /// A relation whose rules do not read it: maintained by counting derivations.
    Count,
    /// Mutually recursive relations: semi-naive evaluation, DRed maintenance.
    Recursive,
    /// The hidden relation of one aggregate: groups recomputed when their inputs change.
    Aggregate(usize),
}

pub(crate) struct Stratum {
    pub(crate) kind: StratumKind,
    pub(crate) rels: Vec<RelId>,
    pub(crate) rules: Vec<usize>,
    /// Relations read by its rules (or by its aggregate), its own included.
    pub(crate) reads: Vec<RelId>,
}

/// A compiled program.
pub(crate) struct Program {
    pub(crate) text: Arc<str>,
    /// Byte ranges of the clauses.
    pub(crate) clauses: Vec<(usize, usize)>,
    /// Constants, interned first (constant `i` has ID `i` in every dictionary).
    pub(crate) consts: Vec<Term>,
    pub(crate) rels: Vec<RelInfo>,
    /// Defined relations by name.
    pub(crate) defined: BTreeMap<String, RelId>,
    /// The snapshot relations the program reads.
    pub(crate) builtins: Vec<(Builtin, RelId)>,
    pub(crate) rules: Vec<Rule>,
    /// Inline facts per relation: values and clause.
    pub(crate) facts: Vec<Vec<(Vec<Id>, usize)>>,
    pub(crate) aggs: Vec<Aggregate>,
    pub(crate) strata: Vec<Stratum>,
    /// No negation and no aggregate: insertions only ever add facts.
    pub(crate) monotone: bool,
    /// The graphs that `triple/3` reads as one RDF graph, its predicates without graph names
    /// (`None`: it holds every parallel edge with its key).
    pub(crate) graphs: Option<Graphs>,
}

impl Program {
    /// What the program reads of a snapshot.
    pub(crate) fn used(&self) -> Used<'_> {
        Used::new(self.builtins.iter().map(|(b, _)| *b), self.graphs.as_ref())
    }

    pub(crate) fn rel_of(&self, builtin: Builtin) -> Option<RelId> {
        self.builtins
            .iter()
            .find(|(b, _)| *b == builtin)
            .map(|(_, r)| *r)
    }

    pub(crate) fn clause_text(&self, clause: usize) -> &str {
        let (a, b) = self.clauses[clause];
        &self.text[a..b]
    }

    /// The index a negated atom with these arguments probes (registered by the planner).
    pub(crate) fn neg_index(&self, rel: RelId, args: &[Option<Arg>]) -> usize {
        let mut order: Vec<usize> = (0..args.len()).filter(|c| args[*c].is_some()).collect();
        order.extend((0..args.len()).filter(|c| args[*c].is_none()));
        self.rels[rel]
            .indexes
            .iter()
            .position(|o| *o == order)
            .expect("the planner registers the index of every negated atom")
    }
}

/// Variables of one clause (or aggregate body) under construction.
#[derive(Default)]
struct Scope {
    names: Vec<Option<Arc<str>>>,
    by_name: BTreeMap<String, Var>,
    /// First position of each variable.
    pos: Vec<usize>,
}

impl Scope {
    fn named(&mut self, name: &str, pos: usize) -> Result<Var> {
        if let Some(v) = self.by_name.get(name) {
            return Ok(*v);
        }
        let v = self.fresh(Some(name), pos)?;
        self.by_name.insert(name.to_string(), v);
        Ok(v)
    }

    fn fresh(&mut self, name: Option<&str>, pos: usize) -> Result<Var> {
        if self.names.len() >= usize::from(Var::MAX) {
            return Err(syntax_error("too many variables in one clause", pos));
        }
        self.names.push(name.map(Arc::from));
        self.pos.push(pos);
        Ok((self.names.len() - 1) as Var)
    }
}

struct Compiler {
    consts: Vec<Term>,
    const_ids: BTreeMap<Term, Id>,
    rels: Vec<RelInfo>,
    defined: BTreeMap<String, (RelId, usize)>,
    builtins: BTreeMap<Builtin, RelId>,
    rules: Vec<Rule>,
    facts: Vec<Vec<(Vec<Id>, usize)>>,
    aggs: Vec<Aggregate>,
    /// Dependencies: `(from, to, negative, position)`.
    deps: Vec<(RelId, RelId, bool, usize)>,
    monotone: bool,
}

/// Compiles a program: parses it, resolves relations, checks safety and stratification, and
/// plans every rule.
pub(crate) fn compile(text: &str) -> Result<Program> {
    compile_ast(text, &syntax::parse(text)?)
}

/// [`compile`] for a rule set of this crate, which may use the functions of [`syntax::parse_rules`].
pub(crate) fn compile_rules(text: &str) -> Result<Program> {
    compile_ast(text, &syntax::parse_rules(text)?)
}

/// [`compile_rules`] with the clauses of `own` after those of the rule set `rules`, in one fixpoint,
/// and the names that `own` gives to its clauses, with their positions. Both derive the triples
/// `t/3`. The clauses of `own` may read them and those of the snapshot (`triple/3`), and define
/// relations with names that are not `reserved`, the names of the rule set. A fact `t(S, P, O)` that
/// they derive from other values than RDF terms does not hold. If the rule set knows the values of
/// literals, clauses for what `own` reads of them follow ([`demand`]); the last result has the names of
/// their rules. Positions of errors are those in `own`.
pub(crate) fn compile_with_own(
    rules: &str,
    own: &str,
    reserved: &[&str],
) -> Result<(Program, Vec<Label>, Vec<&'static str>)> {
    let text = format!("{rules}{own}");
    let compiled = || {
        let mut ast = syntax::parse_rules(rules)?;
        let mut added = syntax::parse_own(&text, rules.len())?.clauses;
        for clause in &mut added {
            check_own(clause, reserved)?;
        }
        let labels = added.iter_mut().map(|c| c.label.take()).collect();
        let (mut demanded, names) = if ast.clauses.iter().any(|c| c.head.name == "literal") {
            demand::clauses(&added).into_iter().unzip()
        } else {
            (Vec::new(), Vec::new())
        };
        ast.clauses.append(&mut added);
        ast.clauses.append(&mut demanded);
        Ok((compile_ast(&text, &ast)?, labels, names))
    };
    let (program, mut labels, names): (_, Vec<Label>, _) = compiled().map_err(|e| match e {
        Error::QuerySyntax { message, position } => {
            syntax_error(message, position.saturating_sub(rules.len()))
        }
        e => e,
    })?;
    for (_, at) in labels.iter_mut().flatten() {
        *at -= rules.len();
    }
    Ok((program, labels, names))
}

/// Checks the relations and the terms of a clause for [`compile_with_own`], and makes it derive
/// triples of RDF terms only.
fn check_own(clause: &mut syntax::ClauseAst, reserved: &[&str]) -> Result<()> {
    let relation = |atom: &AtomAst, head: bool| {
        let taken = Builtin::arities(&atom.name).is_some() || reserved.contains(&&*atom.name);
        if taken && (head || atom.name != "triple") {
            return Err(syntax_error(
                format!(
                    "the relation {:?} is not for rules of one's own: they read t(S, P, O) and \
                     triple(S, P, O), and derive t(S, P, O) and relations with other names",
                    atom.name
                ),
                atom.pos,
            ));
        }
        Ok(())
    };
    relation(&clause.head, true)?;
    let mut lits: Vec<&LitAst> = clause.body.iter().collect();
    while let Some(lit) = lits.pop() {
        match lit {
            LitAst::Atom(a) | LitAst::Neg(a) => {
                relation(a, false)?;
                check_terms(a, a.name == "t")?;
            }
            LitAst::Agg { body, .. } => lits.extend(body),
            LitAst::Test { .. } | LitAst::Cmp { .. } => {}
        }
    }
    if clause.head.name != "t" || clause.head.args.len() != 3 {
        return Ok(());
    }
    check_terms(&clause.head, false)?;
    // What a triple in the body has bound is a term already, and what the body does not mention is
    // an error of its own.
    let mut mentioned = Vec::new();
    clause
        .body
        .iter()
        .for_each(|lit| outer_vars(lit, &mut mentioned));
    let mut terms: Vec<&str> = Vec::new();
    for lit in &clause.body {
        if let LitAst::Atom(a) = lit
            && matches!(&*a.name, "t" | "triple")
        {
            outer_vars(lit, &mut terms);
        }
    }
    let mut tests = Vec::new();
    for arg in &clause.head.args {
        if let ArgAst::Var(v, pos) = arg
            && mentioned.contains(&&**v)
            && !terms.contains(&&**v)
        {
            let var = || ExprAst::Var(v.clone(), *pos);
            tests.push(LitAst::Test {
                neg: false,
                test: TestFn::IsTerm,
                args: vec![var(), var()],
                pos: *pos,
            });
        }
    }
    clause.body.append(&mut tests);
    Ok(())
}

/// Checks the constants of a triple in a rule of one's own: a value that no triple has would make the
/// atom fail, and its negation hold, without a word. `generalized`: whether any term may stand at any
/// place.
fn check_terms(atom: &AtomAst, generalized: bool) -> Result<()> {
    if !matches!(&*atom.name, "t" | "triple") || atom.args.len() != 3 {
        return Ok(());
    }
    for (i, arg) in atom.args.iter().enumerate() {
        let ArgAst::Const(value, pos) = arg else {
            continue;
        };
        let id = value.as_str().unwrap_or("");
        let mut triple = ["_:s", "urn:p", "_:o"];
        triple[i] = id;
        let (valid, place) = if generalized {
            (is_term(id), "")
        } else {
            let place = [
                " that can be the subject",
                " that can be the predicate",
                " that can be the object",
            ][i];
            (is_triple(triple[0], triple[1], triple[2]), place)
        };
        if !valid {
            return Err(syntax_error(
                format!("{value} is not the node ID of an RDF term{place}"),
                *pos,
            ));
        }
    }
    Ok(())
}

fn compile_ast(text: &str, ast: &syntax::ProgramAst) -> Result<Program> {
    let mut c = Compiler {
        consts: Vec::new(),
        const_ids: BTreeMap::new(),
        rels: Vec::new(),
        defined: BTreeMap::new(),
        builtins: BTreeMap::new(),
        rules: Vec::new(),
        facts: Vec::new(),
        aggs: Vec::new(),
        deps: Vec::new(),
        monotone: true,
    };
    for clause in &ast.clauses {
        c.declare(&clause.head)?;
    }
    let mut clauses = Vec::with_capacity(ast.clauses.len());
    for (i, clause) in ast.clauses.iter().enumerate() {
        crate::cancel::poll_by(8);
        clauses.push((clause.start, clause.end));
        c.clause(i, clause)?;
    }
    let strata = c.stratify()?;
    let defined = c
        .defined
        .iter()
        .map(|(name, (rel, _))| (name.clone(), *rel))
        .collect();
    let builtins = c.builtins.iter().map(|(b, r)| (*b, *r)).collect();
    Ok(Program {
        text: text.into(),
        clauses,
        consts: c.consts,
        rels: c.rels,
        defined,
        builtins,
        rules: c.rules,
        facts: c.facts,
        aggs: c.aggs,
        strata,
        monotone: c.monotone,
        graphs: None,
    })
}

impl Compiler {
    fn constant(&mut self, t: Term) -> Id {
        if let Some(id) = self.const_ids.get(&t) {
            return *id;
        }
        let id = self.consts.len() as Id;
        self.consts.push(t.clone());
        self.const_ids.insert(t, id);
        id
    }

    fn add_rel(&mut self, name: &str, arity: usize, kind: RelKind) -> RelId {
        self.rels.push(RelInfo {
            name: name.into(),
            arity,
            kind,
            stratum: None,
            indexes: vec![(0..arity).collect()],
        });
        self.facts.push(Vec::new());
        self.rels.len() - 1
    }

    /// Registers the relation defined by a head. A program may define `quad` itself, a name that
    /// programs without RDF use for facts of their own; it then hides the snapshot relation.
    fn declare(&mut self, head: &AtomAst) -> Result<()> {
        if Builtin::arities(&head.name).is_some() && head.name != Builtin::Quad.name() {
            return Err(syntax_error(
                format!(
                    "{:?} is a snapshot relation and cannot be defined by the program",
                    head.name
                ),
                head.pos,
            ));
        }
        match self.defined.get(&head.name) {
            Some(&(rel, _)) => self.check_arity(rel, head),
            None => {
                let rel = self.add_rel(&head.name, head.args.len(), RelKind::Defined);
                self.defined.insert(head.name.clone(), (rel, head.pos));
                Ok(())
            }
        }
    }

    fn check_arity(&self, rel: RelId, atom: &AtomAst) -> Result<()> {
        let arity = self.rels[rel].arity;
        if atom.args.len() != arity {
            return Err(syntax_error(
                format!(
                    "relation {:?} is used with {} argument(s) here but {arity} elsewhere",
                    atom.name,
                    atom.args.len()
                ),
                atom.pos,
            ));
        }
        Ok(())
    }

    /// The relation a body atom reads.
    fn resolve(&mut self, atom: &AtomAst) -> Result<RelId> {
        if let Some(arities) = Builtin::arities(&atom.name)
            && !self.defined.contains_key(&atom.name)
        {
            let b = Builtin::ALL
                .into_iter()
                .find(|b| b.name() == atom.name && b.arity() == atom.args.len())
                .ok_or_else(|| syntax_error(format!("{} takes {arities}", atom.name), atom.pos))?;
            if let Some(rel) = self.builtins.get(&b) {
                return Ok(*rel);
            }
            let rel = self.add_rel(b.name(), b.arity(), RelKind::Snapshot(b));
            self.builtins.insert(b, rel);
            return Ok(rel);
        }
        match self.defined.get(&atom.name) {
            Some(&(rel, _)) => {
                self.check_arity(rel, atom)?;
                Ok(rel)
            }
            None => Err(syntax_error(
                format!(
                    "relation {:?} is not defined by any fact or rule",
                    atom.name
                ),
                atom.pos,
            )),
        }
    }

    fn clause(&mut self, index: usize, clause: &syntax::ClauseAst) -> Result<()> {
        let head_rel = self.defined[&clause.head.name].0;
        if !clause.is_rule {
            let mut values = Vec::with_capacity(clause.head.args.len());
            for arg in &clause.head.args {
                match arg {
                    ArgAst::Const(t, _) => values.push(self.constant(t.clone())),
                    other => {
                        return Err(syntax_error(
                            "a fact contains only constants (variables need a rule body)",
                            other.pos(),
                        ));
                    }
                }
            }
            self.facts[head_rel].push((values, index));
            return Ok(());
        }
        // Variables occurring outside every aggregate body: the head's and the other
        // literals'. Inside an aggregate, these are the group variables.
        let mut outer: Vec<&str> = Vec::new();
        for arg in &clause.head.args {
            if let ArgAst::Var(v, _) = arg {
                outer.push(v);
            }
        }
        for lit in &clause.body {
            outer_vars(lit, &mut outer);
        }
        let mut scope = Scope::default();
        let mut head_args = Vec::with_capacity(clause.head.args.len());
        for arg in &clause.head.args {
            head_args.push(match arg {
                ArgAst::Var(v, p) => Arg::Var(scope.named(v, *p)?),
                ArgAst::Const(t, _) => Arg::Const(self.constant(t.clone())),
                ArgAst::Wild(p) => {
                    return Err(syntax_error("'_' cannot appear in a rule head", *p));
                }
            });
        }
        let mut lits = Vec::with_capacity(clause.body.len());
        let mut positions = Vec::with_capacity(clause.body.len());
        for lit in &clause.body {
            positions.push(lit_pos(lit));
            lits.push(self.literal(lit, &mut scope, &outer, head_rel)?);
        }
        let nvars = scope.names.len();
        // The full plan doubles as the safety check.
        let mut bound = vec![false; nvars];
        let full = match self.plan(&lits, &mut bound, None) {
            Ok(steps) => steps,
            Err(lit) => return Err(unsafe_literal(&lits[lit], &scope, positions[lit], &bound)),
        };
        for (arg, ast) in head_args.iter().zip(&clause.head.args) {
            if let Arg::Var(v) = arg
                && !bound[*v as usize]
            {
                return Err(syntax_error(
                    format!(
                        "variable {} of the head is not bound by the body (range restriction)",
                        scope.names[*v as usize].as_deref().unwrap_or("_")
                    ),
                    ast.pos(),
                ));
            }
        }
        let mut deltas = Vec::with_capacity(lits.len());
        for i in 0..lits.len() {
            deltas.push(lits[i].reads().map(|_| self.delta_plan(&lits, i, nvars)));
        }
        let bound_plan = self.bound_plan(&lits, nvars, None, head_args.iter().copied());
        self.rules.push(Rule {
            clause: index,
            head: head_rel,
            head_args,
            lits,
            nvars,
            names: scope.names,
            full,
            deltas,
            bound: bound_plan,
            recursive: Vec::new(),
        });
        Ok(())
    }

    fn arg(&mut self, arg: &ArgAst, scope: &mut Scope) -> Result<Arg> {
        Ok(match arg {
            ArgAst::Var(v, p) => Arg::Var(scope.named(v, *p)?),
            ArgAst::Wild(p) => Arg::Var(scope.fresh(None, *p)?),
            ArgAst::Const(t, _) => Arg::Const(self.constant(t.clone())),
        })
    }

    fn expr(&mut self, e: &ExprAst, scope: &mut Scope) -> Result<Expr> {
        Ok(match e {
            ExprAst::Var(v, p) => Expr::Var(scope.named(v, *p)?),
            ExprAst::Const(t) => Expr::Const(self.constant(t.clone())),
            ExprAst::Neg(a) => Expr::Neg(Box::new(self.expr(a, scope)?)),
            ExprAst::Chain(first, rest) => {
                let first = Box::new(self.expr(first, scope)?);
                let mut out = Vec::with_capacity(rest.len());
                for (op, e) in rest {
                    out.push((*op, self.expr(e, scope)?));
                }
                Expr::Chain(first, out)
            }
            ExprAst::Call(f, args) => {
                let mut out = Vec::with_capacity(args.len());
                for a in args {
                    out.push(self.expr(a, scope)?);
                }
                Expr::Call(*f, out)
            }
        })
    }

    fn literal(
        &mut self,
        lit: &LitAst,
        scope: &mut Scope,
        outer: &[&str],
        head: RelId,
    ) -> Result<Lit> {
        Ok(match lit {
            LitAst::Atom(atom) => {
                let rel = self.resolve(atom)?;
                self.deps.push((head, rel, false, atom.pos));
                let mut args = Vec::with_capacity(atom.args.len());
                for a in &atom.args {
                    args.push(self.arg(a, scope)?);
                }
                Lit::Pos { rel, args }
            }
            LitAst::Neg(atom) => {
                let rel = self.resolve(atom)?;
                self.deps.push((head, rel, true, atom.pos));
                self.monotone = false;
                let mut args = Vec::with_capacity(atom.args.len());
                for a in &atom.args {
                    args.push(match a {
                        ArgAst::Wild(_) => None,
                        other => Some(self.arg(other, scope)?),
                    });
                }
                Lit::Neg { rel, args }
            }
            LitAst::Test {
                neg, test, args, ..
            } => {
                let mut out = Vec::with_capacity(args.len());
                for a in args {
                    out.push(self.expr(a, scope)?);
                }
                Lit::Test {
                    neg: *neg,
                    test: *test,
                    args: out,
                }
            }
            LitAst::Cmp { op, lhs, rhs, .. } => Lit::Cmp {
                op: *op,
                lhs: self.expr(lhs, scope)?,
                rhs: self.expr(rhs, scope)?,
            },
            LitAst::Agg {
                var,
                var_pos,
                func,
                expr,
                body,
                pos,
            } => {
                self.monotone = false;
                let out = scope.named(var, *var_pos)?;
                self.aggregate(
                    *func,
                    expr.as_ref(),
                    body,
                    (var, *var_pos),
                    *pos,
                    scope,
                    outer,
                    head,
                )
                .map(|(agg, rel, key)| Lit::Agg { agg, rel, key, out })?
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn aggregate(
        &mut self,
        func: AggFn,
        expr: Option<&ExprAst>,
        body: &[LitAst],
        (var, var_pos): (&str, usize),
        pos: usize,
        scope: &mut Scope,
        outer: &[&str],
        head: RelId,
    ) -> Result<(usize, RelId, Vec<Var>)> {
        let mut inner = Scope::default();
        let mut lits = Vec::with_capacity(body.len());
        let mut positions = Vec::with_capacity(body.len());
        let agg = self.aggs.len();
        let name = format!("#aggregate{agg}");
        // The relation is created first so that the dependencies below can name it; its arity
        // is fixed once the group is known.
        let rel = self.add_rel(&name, 0, RelKind::Aggregate(agg));
        self.deps.push((head, rel, true, pos));
        for lit in body {
            positions.push(lit_pos(lit));
            let l = self.literal(lit, &mut inner, &[], rel)?;
            // Everything an aggregate reads must be complete before it is computed.
            if let Some((_, _, negative, _)) = self.deps.last_mut()
                && l.reads().is_some()
            {
                *negative = true;
            }
            lits.push(l);
        }
        if inner.by_name.contains_key(var) {
            return Err(syntax_error(
                format!("the aggregate's result variable {var} also occurs in its body"),
                var_pos,
            ));
        }
        let expr = match expr {
            Some(e) => Some(self.expr(e, &mut inner)?),
            None => None,
        };
        // Group variables: the body's variables that occur outside every aggregate.
        let mut key = Vec::new();
        let mut outer_key = Vec::new();
        for (name, &v) in &inner.by_name {
            if outer.contains(&name.as_str()) {
                key.push(v);
                outer_key.push(scope.named(name, inner.pos[v as usize])?);
            }
        }
        // Key columns in the order of first occurrence in the body.
        let mut order: Vec<usize> = (0..key.len()).collect();
        order.sort_by_key(|&i| (inner.pos[key[i] as usize], key[i]));
        let key: Vec<Var> = order.iter().map(|&i| key[i]).collect();
        let outer_key: Vec<Var> = order.iter().map(|&i| outer_key[i]).collect();
        let nvars = inner.names.len();
        let mut bound = vec![false; nvars];
        let full = match self.plan(&lits, &mut bound, None) {
            Ok(steps) => steps,
            Err(lit) => return Err(unsafe_literal(&lits[lit], &inner, positions[lit], &bound)),
        };
        for &v in &key {
            if !bound[v as usize] {
                return Err(syntax_error(
                    format!(
                        "group variable {} must occur in a positive atom of the aggregate's body",
                        inner.names[v as usize].as_deref().unwrap_or("_")
                    ),
                    inner.pos[v as usize],
                ));
            }
        }
        if let Some(e) = &expr
            && !e.bound(&bound)
        {
            return Err(syntax_error(
                "the aggregated expression uses a variable the aggregate's body does not bind",
                pos,
            ));
        }
        let mut deltas = Vec::with_capacity(lits.len());
        for i in 0..lits.len() {
            deltas.push(lits[i].reads().map(|_| self.delta_plan(&lits, i, nvars)));
        }
        let key_args: Vec<Arg> = key.iter().map(|v| Arg::Var(*v)).collect();
        let group = self.bound_plan(&lits, nvars, None, key_args.iter().copied());
        let default =
            matches!(func, AggFn::Count | AggFn::Sum).then(|| self.constant(Term::Int(0)));
        self.rels[rel].arity = key.len() + 1;
        self.rels[rel].indexes = vec![(0..=key.len()).collect()];
        self.aggs.push(Aggregate {
            rel,
            func,
            lits,
            nvars,
            key,
            expr,
            full,
            group,
            deltas,
            default,
        });
        Ok((agg, rel, outer_key))
    }

    /// The index of `rel` whose order starts with the columns `bound` (ascending), registering
    /// it if needed.
    fn index_for(&mut self, rel: RelId, bound: &[usize]) -> usize {
        let arity = self.rels[rel].arity;
        let mut order: Vec<usize> = bound.to_vec();
        order.extend((0..arity).filter(|c| !bound.contains(c)));
        let indexes = &mut self.rels[rel].indexes;
        match indexes.iter().position(|o| *o == order) {
            Some(i) => i,
            None => {
                indexes.push(order);
                indexes.len() - 1
            }
        }
    }

    /// Greedy join order: every literal whose inputs are bound is applied as soon as possible
    /// (in written order); otherwise the positive atom with the most bound columns is scanned
    /// (fully bound atoms first, ties in written order). `Err(literal)` if no literal can run:
    /// the body is not range-restricted.
    fn plan(
        &mut self,
        lits: &[Lit],
        bound: &mut [bool],
        skip: Option<usize>,
    ) -> std::result::Result<Vec<Step>, usize> {
        let mut todo: VecDeque<usize> = (0..lits.len()).filter(|i| Some(*i) != skip).collect();
        let mut steps = Vec::new();
        while !todo.is_empty() {
            if let Some(k) = todo.iter().position(|&i| self.ready(&lits[i], bound)) {
                let i = todo.remove(k).expect("a position in the list");
                steps.push(self.filter_step(i, &lits[i], bound));
                continue;
            }
            let mut best: Option<(usize, (bool, usize, bool))> = None;
            for (k, &i) in todo.iter().enumerate() {
                if let Lit::Pos { rel, args } = &lits[i] {
                    let n = args.iter().filter(|a| is_bound(a, bound)).count();
                    // Ties go to snapshot relations, usually smaller than derived ones (a
                    // node's arcs rather than everything it reaches).
                    let snapshot = matches!(self.rels[*rel].kind, RelKind::Snapshot(_));
                    let score = (n == args.len(), n, snapshot);
                    if best.is_none_or(|(_, s)| score > s) {
                        best = Some((k, score));
                    }
                }
            }
            let Some((k, _)) = best else {
                return Err(todo[0]);
            };
            let i = todo.remove(k).expect("a position in the list");
            let Lit::Pos { rel, args } = &lits[i] else {
                unreachable!("positive atom")
            };
            steps.push(self.scan_step(i, *rel, args, bound));
        }
        Ok(steps)
    }

    fn ready(&self, lit: &Lit, bound: &[bool]) -> bool {
        match lit {
            Lit::Pos { .. } => false,
            Lit::Neg { args, .. } => args.iter().flatten().all(|a| is_bound(a, bound)),
            Lit::Agg { key, .. } => key.iter().all(|v| bound[*v as usize]),
            Lit::Test { args, .. } => args.iter().all(|a| a.bound(bound)),
            Lit::Cmp { op, lhs, rhs } => {
                let (l, r) = (lhs.bound(bound), rhs.bound(bound));
                (l && r)
                    || (*op == CmpOp::Eq
                        && ((l && matches!(rhs, Expr::Var(_)))
                            || (r && matches!(lhs, Expr::Var(_)))))
            }
        }
    }

    fn filter_step(&mut self, i: usize, lit: &Lit, bound: &mut [bool]) -> Step {
        match lit {
            Lit::Pos { .. } => unreachable!("scanned"),
            Lit::Neg { rel, args } => {
                let cols: Vec<usize> = (0..args.len()).filter(|c| args[*c].is_some()).collect();
                let index = self.index_for(*rel, &cols);
                Step::Neg {
                    lit: i,
                    rel: *rel,
                    index,
                    prefix: args.iter().flatten().copied().collect(),
                }
            }
            Lit::Agg {
                agg, rel, key, out, ..
            } => {
                let out_bound = bound[*out as usize];
                bound[*out as usize] = true;
                Step::Agg {
                    lit: i,
                    agg: *agg,
                    rel: *rel,
                    key: key.clone(),
                    out: *out,
                    out_bound,
                }
            }
            Lit::Test { neg, test, args } => Step::Test {
                neg: *neg,
                test: *test,
                args: args.clone(),
            },
            Lit::Cmp { op, lhs, rhs } => {
                let (l, r) = (lhs.bound(bound), rhs.bound(bound));
                if l && r {
                    Step::Cmp {
                        op: *op,
                        lhs: lhs.clone(),
                        rhs: rhs.clone(),
                    }
                } else {
                    let (var, expr) = match (lhs, rhs) {
                        (Expr::Var(v), e) if !l => (*v, e.clone()),
                        (e, Expr::Var(v)) => (*v, e.clone()),
                        _ => unreachable!("ready assignment"),
                    };
                    bound[var as usize] = true;
                    Step::Assign { var, expr }
                }
            }
        }
    }

    fn scan_step(&mut self, i: usize, rel: RelId, args: &[Arg], bound: &mut [bool]) -> Step {
        let cols: Vec<usize> = (0..args.len())
            .filter(|c| is_bound(&args[*c], bound))
            .collect();
        let index = self.index_for(rel, &cols);
        let prefix = cols.iter().map(|c| args[*c]).collect();
        let mut rest = Vec::new();
        for (c, arg) in args.iter().enumerate() {
            if cols.contains(&c) {
                continue;
            }
            let Arg::Var(v) = arg else {
                unreachable!("constants are bound")
            };
            if bound[*v as usize] {
                rest.push(Col::Check(*v));
            } else {
                bound[*v as usize] = true;
                rest.push(Col::Bind(*v));
            }
        }
        Step::Scan {
            lit: i,
            rel,
            index,
            prefix,
            rest,
        }
    }

    /// The plan started from the changes of literal `i`.
    fn delta_plan(&mut self, lits: &[Lit], i: usize, nvars: usize) -> DeltaPlan {
        match &lits[i] {
            Lit::Pos { args, .. } => self.bound_plan(lits, nvars, Some(i), args.iter().copied()),
            Lit::Neg { args, .. } => {
                self.bound_plan(lits, nvars, Some(i), args.iter().flatten().copied())
            }
            Lit::Agg { key, out, .. } => {
                let args = key.iter().chain([out]).copied().map(Arg::Var);
                self.bound_plan(lits, nvars, Some(i), args)
            }
            _ => unreachable!("only literals that read a relation have changes"),
        }
    }

    /// The plan with the variables of `args` bound from a tuple.
    fn bound_plan(
        &mut self,
        lits: &[Lit],
        nvars: usize,
        skip: Option<usize>,
        args: impl Iterator<Item = Arg>,
    ) -> DeltaPlan {
        let mut bound = vec![false; nvars];
        let bind = args
            .map(|a| match a {
                Arg::Const(c) => Bind::Const(c),
                Arg::Var(v) if bound[v as usize] => Bind::Check(v),
                Arg::Var(v) => {
                    bound[v as usize] = true;
                    Bind::Var(v)
                }
            })
            .collect();
        let steps = self
            .plan(lits, &mut bound, skip)
            .expect("a range-restricted body stays plannable with more bound variables");
        DeltaPlan { bind, steps }
    }

    /// Strongly connected components of the dependency graph, dependencies first; checks that
    /// no cycle goes through negation or an aggregate.
    fn stratify(&mut self) -> Result<Vec<Stratum>> {
        let n = self.rels.len();
        let mut adj: Vec<Vec<RelId>> = vec![Vec::new(); n];
        for &(from, to, _, _) in &self.deps {
            adj[from].push(to);
        }
        let (comp, count) = tarjan(&adj);
        for &(from, to, negative, pos) in &self.deps {
            if negative && comp[from] == comp[to] {
                let what = |r: RelId| match self.rels[r].kind {
                    RelKind::Aggregate(_) => "an aggregate".to_string(),
                    _ => format!("{:?}", &*self.rels[r].name),
                };
                return Err(syntax_error(
                    format!(
                        "the program is not stratifiable: {} depends on {} through negation or \
                         aggregation within a recursive cycle",
                        what(from),
                        what(to)
                    ),
                    pos,
                ));
            }
        }
        let mut members: Vec<Vec<RelId>> = vec![Vec::new(); count];
        for (r, c) in comp.iter().enumerate() {
            members[*c].push(r);
        }
        let mut strata = Vec::new();
        for rels in members {
            let first = rels[0];
            let rules: Vec<usize> = (0..self.rules.len())
                .filter(|&r| rels.contains(&self.rules[r].head))
                .collect();
            let kind = match self.rels[first].kind {
                // Snapshot relations depend on nothing and form no stratum.
                RelKind::Snapshot(_) => continue,
                RelKind::Aggregate(a) => StratumKind::Aggregate(a),
                _ if rels.len() > 1 => StratumKind::Recursive,
                _ if rules.is_empty() => StratumKind::Static,
                _ if adj[first].contains(&first) => StratumKind::Recursive,
                _ => StratumKind::Count,
            };
            let mut reads: Vec<RelId> = Vec::new();
            match kind {
                StratumKind::Aggregate(a) => {
                    reads.extend(self.aggs[a].lits.iter().filter_map(Lit::reads));
                }
                _ => {
                    for &r in &rules {
                        reads.extend(self.rules[r].lits.iter().filter_map(Lit::reads));
                    }
                }
            }
            reads.sort_unstable();
            reads.dedup();
            let s = strata.len();
            for &r in &rels {
                self.rels[r].stratum = Some(s);
            }
            for &r in &rules {
                let rule = &mut self.rules[r];
                rule.recursive = rule
                    .lits
                    .iter()
                    .map(|l| matches!(l, Lit::Pos { rel, .. } if rels.contains(rel)))
                    .collect();
            }
            strata.push(Stratum {
                kind,
                rels,
                rules,
                reads,
            });
        }
        Ok(strata)
    }
}

/// Strongly connected components (iterative Tarjan), numbered so that every node's
/// dependencies (the targets of its edges) come first; members are found in node order.
fn tarjan(adj: &[Vec<RelId>]) -> (Vec<usize>, usize) {
    let n = adj.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut next_index = 0;
    let mut next_comp = 0;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut frames: Vec<(RelId, usize)> = vec![(root, 0)];
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(frame) = frames.last_mut() {
            let (v, k) = (frame.0, frame.1);
            if k < adj[v].len() {
                frame.1 += 1;
                let w = adj[v][k];
                if index[w] == usize::MAX {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    frames.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                loop {
                    let w = stack.pop().expect("on stack");
                    on_stack[w] = false;
                    comp[w] = next_comp;
                    if w == v {
                        break;
                    }
                }
                next_comp += 1;
            }
        }
    }
    (comp, next_comp)
}

fn is_bound(a: &Arg, bound: &[bool]) -> bool {
    match a {
        Arg::Const(_) => true,
        Arg::Var(v) => bound[*v as usize],
    }
}

fn lit_pos(lit: &LitAst) -> usize {
    match lit {
        LitAst::Atom(a) | LitAst::Neg(a) => a.pos,
        LitAst::Test { pos, .. } | LitAst::Cmp { pos, .. } | LitAst::Agg { pos, .. } => *pos,
    }
}

/// Variables of `lit` outside aggregate bodies.
pub(super) fn outer_vars<'a>(lit: &'a LitAst, out: &mut Vec<&'a str>) {
    fn expr<'a>(e: &'a ExprAst, out: &mut Vec<&'a str>) {
        match e {
            ExprAst::Var(v, _) => out.push(v),
            ExprAst::Const(_) => {}
            ExprAst::Neg(a) => expr(a, out),
            ExprAst::Chain(first, rest) => {
                expr(first, out);
                rest.iter().for_each(|(_, e)| expr(e, out));
            }
            ExprAst::Call(_, args) => args.iter().for_each(|a| expr(a, out)),
        }
    }
    match lit {
        LitAst::Atom(a) | LitAst::Neg(a) => {
            for arg in &a.args {
                if let ArgAst::Var(v, _) = arg {
                    out.push(v);
                }
            }
        }
        LitAst::Test { args, .. } => args.iter().for_each(|a| expr(a, out)),
        LitAst::Cmp { lhs, rhs, .. } => {
            expr(lhs, out);
            expr(rhs, out);
        }
        LitAst::Agg { var, .. } => out.push(var),
    }
}

/// The error for a literal the planner could not run: its first unbound variable.
fn unsafe_literal(lit: &Lit, scope: &Scope, pos: usize, bound: &[bool]) -> crate::Error {
    let mut vars = Vec::new();
    match lit {
        Lit::Pos { args, .. } => {
            for a in args {
                if let Arg::Var(v) = a {
                    vars.push(*v);
                }
            }
        }
        Lit::Neg { args, .. } => {
            for a in args.iter().flatten() {
                if let Arg::Var(v) = a {
                    vars.push(*v);
                }
            }
        }
        Lit::Agg { key, .. } => vars.extend(key),
        Lit::Test { args, .. } => args.iter().for_each(|a| a.vars(&mut vars)),
        Lit::Cmp { lhs, rhs, .. } => {
            lhs.vars(&mut vars);
            rhs.vars(&mut vars);
        }
    }
    let name = vars
        .iter()
        .find(|v| !bound[**v as usize])
        .and_then(|v| scope.names[*v as usize].clone())
        .map_or_else(|| "a variable".to_string(), |n| format!("variable {n}"));
    syntax_error(
        format!(
            "{name} is not bound by a positive atom before it is used here (range restriction)"
        ),
        pos,
    )
}
