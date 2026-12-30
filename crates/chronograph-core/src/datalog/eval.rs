//! Evaluation: fresh materialization (semi-naive, stratum by stratum), incremental maintenance
//! (counting for non-recursive strata, delete-and-rederive for recursive ones, recomputed
//! groups for aggregates) and explanations.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::ontology::datatypes;
use crate::rdf::check::is_term;
use crate::slots::Numbers;
use crate::symbols::{Handle, NamesView};

use super::compile::{
    Arg, Bind, Col, DeltaPlan, Expr, Lit, Program, RelId, RelInfo, RelKind, Step, Stratum,
    StratumKind,
};
use super::edb::{self, Cell, TermFact};
use super::forecast::{self, Allowance, Deletions, Forecast, Losses};
use super::plan::{self, Sizes, plan_stratum};
use super::syntax::{AggFn, BinOp, CmpOp, Func, TestFn};
use super::term::{Dict, Full, Id, Term, UNDEFINED};
use super::tree::Tree;

/// The facts of one relation: the tuples in their natural column order with a payload (the
/// number of derivations in a counting stratum, the rank in a recursive one, 1 otherwise), and
/// a copy of the tuples in each other column order the program's plans scan.
#[derive(Clone)]
pub(crate) struct Rel {
    pub(crate) facts: Tree<u64>,
    alt: Vec<Tree<()>>,
}

fn permute(order: &[usize], t: &[Id], key: &mut Vec<Id>) {
    key.clear();
    key.extend(order.iter().map(|&c| t[c]));
}

impl Rel {
    fn new(info: &RelInfo) -> Self {
        Rel {
            facts: Tree::new(info.arity),
            alt: info.indexes[1..]
                .iter()
                .map(|_| Tree::new(info.arity))
                .collect(),
        }
    }

    /// Builds a relation from `metas.len()` sorted, distinct tuples (flat) and their payloads.
    fn from_sorted(info: &RelInfo, tuples: &[Id], metas: Vec<u64>) -> Self {
        let mut rel = Rel {
            facts: Tree::from_sorted(info.arity, tuples, metas),
            alt: Vec::with_capacity(info.indexes.len() - 1),
        };
        rel.add_indexes(info);
        rel
    }

    /// Builds the indexes of `info` that are not there yet.
    fn add_indexes(&mut self, info: &RelInfo) {
        let (n, ar) = (self.len(), info.arity);
        let mut key = Vec::with_capacity(ar);
        for order in &info.indexes[1 + self.alt.len()..] {
            cancel::poll_by(n);
            let mut flat = Vec::with_capacity(n * ar);
            self.facts.scan(&[], &mut |t, _| {
                permute(order, t, &mut key);
                flat.extend_from_slice(&key);
                true
            });
            let flat = sort_tuples(ar, flat);
            self.alt.push(Tree::from_sorted(ar, &flat, vec![(); n]));
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.facts.len()
    }

    /// Inserts a tuple (or replaces its payload); returns the previous payload.
    fn insert(&mut self, info: &RelInfo, t: &[Id], meta: u64, copies: &mut u64) -> Option<u64> {
        let old = self.facts.insert(t, meta, copies);
        if old.is_none() {
            let mut key = Vec::with_capacity(t.len());
            for (i, order) in info.indexes[1..].iter().enumerate() {
                permute(order, t, &mut key);
                self.alt[i].insert(&key, (), copies);
            }
        }
        old
    }

    fn remove(&mut self, info: &RelInfo, t: &[Id], copies: &mut u64) -> Option<u64> {
        let old = self.facts.remove(t, copies);
        if old.is_some() {
            let mut key = Vec::with_capacity(t.len());
            for (i, order) in info.indexes[1..].iter().enumerate() {
                permute(order, t, &mut key);
                self.alt[i].remove(&key, copies);
            }
        }
        old
    }

    /// Visits the tuples starting with `prefix` in index `index` (in that index's column
    /// order), with their payload when the index is the natural one.
    pub(super) fn scan(
        &self,
        index: usize,
        prefix: &[Id],
        f: &mut dyn FnMut(&[Id], Option<u64>) -> bool,
    ) {
        if index == 0 {
            self.facts.scan(prefix, &mut |k, m| f(k, Some(*m)));
        } else {
            self.alt[index - 1].scan(prefix, &mut |k, _| f(k, None));
        }
    }

    fn has_prefix(&self, index: usize, prefix: &[Id]) -> bool {
        if index == 0 {
            self.facts.has_prefix(prefix)
        } else {
            self.alt[index - 1].has_prefix(prefix)
        }
    }
}

/// Sorts flat tuples of `ar` words and removes duplicates.
fn sort_tuples(ar: usize, flat: Vec<Id>) -> Vec<Id> {
    if ar == 0 {
        return flat;
    }
    let n = flat.len() / ar;
    let mut idx: Vec<usize> = (0..n).collect();
    let tuple = |i: usize| &flat[i * ar..(i + 1) * ar];
    cancel::sort_by(&mut idx, |&a, &b| tuple(a).cmp(tuple(b)));
    cancel::poll_by(n);
    let mut out: Vec<Id> = Vec::with_capacity(flat.len());
    for i in idx {
        let t = &flat[i * ar..(i + 1) * ar];
        if out.len() >= ar && &out[out.len() - ar..] == t {
            continue;
        }
        out.extend_from_slice(t);
    }
    out
}

/// The materialization of one version: the dictionary and every relation the program reads or
/// defines (snapshot relations, defined relations, aggregate groups).
#[derive(Clone)]
pub(crate) struct Store {
    pub(crate) dict: Dict,
    pub(crate) rels: Vec<Rel>,
    /// The next unused rank (ranks only grow along the versions of an index).
    pub(crate) next_rank: u64,
}

impl Store {
    /// Derived facts: every relation but the snapshot ones (one fact per aggregate group).
    pub(crate) fn derived(&self, prog: &Program) -> u64 {
        prog.rels
            .iter()
            .zip(&self.rels)
            .filter(|(info, _)| !matches!(info.kind, RelKind::Snapshot(_)))
            .map(|(_, r)| r.len() as u64)
            .sum()
    }

    pub(crate) fn sizes(&self, prog: &Program) -> forecast::Sizes {
        let (mut recursive, mut others) = (0, 0);
        for s in &prog.strata {
            match s.kind {
                StratumKind::Recursive => recursive += stratum_size(self, s),
                _ => others += stratum_size(self, s),
            }
        }
        forecast::Sizes {
            facts: self.rels.iter().map(|r| r.len() as u64).sum(),
            recursive,
            others,
        }
    }
}

/// Work and size counters of one evaluation or update.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counters {
    /// Tuples read by scans, probes of negated atoms and aggregate groups, and facts written.
    pub(crate) work: u64,
    pub(crate) derivations: u64,
    pub(crate) iterations: u64,
    pub(crate) inserted: u64,
    pub(crate) deleted: u64,
    pub(crate) overdeleted: u64,
    pub(crate) rederived: u64,
    pub(crate) copies: u64,
    /// What an update may do before it gives up, and the work up to which `charge` need not look.
    allowance: Allowance,
    clear: u64,
}

impl Counters {
    /// From now on, `allowance` holds.
    fn allow(&mut self, allowance: Allowance) {
        self.allowance = allowance;
        self.clear = 0;
    }
}

/// Why an evaluation stopped early.
pub(crate) enum Stop {
    /// An update that takes longer than a full evaluation, for the reason given: the caller rebuilds.
    Rebuild(String),
    /// No ID is left for another value.
    Full,
    Fail(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fail(e)
    }
}

impl From<Full> for Stop {
    fn from(_: Full) -> Self {
        Stop::Full
    }
}

/// The error of an evaluation that needs more values than there are IDs.
pub(crate) fn too_many_values() -> Error {
    Error::LimitExceeded(format!(
        "a Datalog index holds at most {UNDEFINED} distinct values"
    ))
}

pub(crate) type R<T> = std::result::Result<T, Stop>;

/// Resource limits of one evaluation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) max_facts: u64,
    pub(crate) max_work: u64,
    /// For an update: what a full evaluation costs instead.
    pub(crate) forecast: Option<Forecast>,
}

fn charge(c: &mut Counters, limits: Limits, n: u64) -> R<()> {
    const POLL: u64 = 64;
    let before = c.work / POLL;
    c.work = c.work.saturating_add(n);
    if c.work / POLL > before {
        cancel::poll_by(POLL.max(n) as usize);
    }
    if c.work <= c.clear {
        return Ok(());
    }
    look(c, limits)
}

/// The part of `charge` that is seldom needed: whether the evaluation may go on, and up to which work
/// that is clear.
#[cold]
fn look(c: &mut Counters, limits: Limits) -> R<()> {
    let max_work = limits.max_work;
    if c.work > max_work {
        return Err(match limits.forecast {
            Some(_) => Stop::Rebuild(format!("the update's work exceeded max_work ({max_work})")),
            None => Stop::Fail(Error::LimitExceeded(format!(
                "the Datalog evaluation exceeded its work limit (max_work = {max_work})"
            ))),
        });
    }
    c.clear = c.allowance.until(c)?.min(max_work);
    Ok(())
}

fn limit_facts(limits: Limits, count: u64) -> R<()> {
    if count > limits.max_facts {
        return Err(Stop::Fail(Error::LimitExceeded(format!(
            "the Datalog program derives more than {} facts (max_facts)",
            limits.max_facts
        ))));
    }
    Ok(())
}

fn internal(what: &str) -> Stop {
    Stop::Fail(Error::Algorithm(format!("Datalog internal error: {what}")))
}

/// A body that a full evaluation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// All of a rule.
    Rule(usize),
    /// The other literals of a rule, from the new facts of a recursive one.
    Delta(usize, usize),
    Aggregate(usize),
}

/// What the plan of a body did.
#[derive(Default)]
pub(crate) struct Run {
    /// How often each step was reached, and at the end how often all of them held.
    pub(crate) reached: Vec<u64>,
    /// The facts that each step read.
    pub(crate) read: Vec<u64>,
    /// The new facts that it was started with.
    pub(crate) started: u64,
    pub(crate) work: u64,
}

/// What a full evaluation notes for [`super::datalog_explain`].
#[derive(Default)]
pub(crate) struct Trace {
    runs: Vec<(Body, Run)>,
    /// The one of `runs` that runs now.
    now: usize,
    /// The work that was done when it began.
    since: u64,
    /// The rounds of each recursive stratum.
    rounds: BTreeMap<usize, u64>,
}

impl Trace {
    fn begin(&mut self, body: Body, steps: &[Step], work: u64) {
        self.since = work;
        self.now = match self.runs.iter().position(|(b, _)| *b == body) {
            Some(i) => i,
            None => {
                let run = Run {
                    reached: vec![0; steps.len() + 1],
                    read: vec![0; steps.len()],
                    ..Run::default()
                };
                self.runs.push((body, run));
                self.runs.len() - 1
            }
        };
    }

    fn run(&mut self) -> &mut Run {
        &mut self.runs[self.now].1
    }

    pub(crate) fn of(&self, body: Body) -> Option<&Run> {
        self.runs.iter().find(|(b, _)| *b == body).map(|(_, r)| r)
    }

    pub(crate) fn rounds(&self, stratum: usize) -> u64 {
        self.rounds.get(&stratum).copied().unwrap_or(0)
    }
}

/// What the caller of [`evaluate`] wants to know besides the facts.
pub(crate) enum Watch<'a> {
    Nothing,
    /// The plans alone: no rule is evaluated.
    Plans,
    Run(&'a mut Trace),
}

/// Which version of the relations each literal reads.
#[derive(Clone, Copy)]
enum Split {
    New,
    Old,
    /// Literals before this one read the new version, those after it the old one.
    At(usize),
}

struct Ctx<'a> {
    prog: &'a Program,
    old: &'a [Rel],
    new: &'a [Rel],
    dict: &'a mut Dict,
    c: &'a mut Counters,
    limits: Limits,
    split: Split,
    /// Explanations: scans of the relations marked here skip facts of rank `>=` the bound.
    ranks: Option<(&'a [bool], u64)>,
    /// Counts the scans, which are no work if they find nothing.
    ticker: Ticker,
    trace: Option<&'a mut Trace>,
}

fn arg_value(a: &Arg, b: &[Id]) -> Id {
    match a {
        Arg::Var(v) => b[*v as usize],
        Arg::Const(c) => *c,
    }
}

/// Binds the values of a tuple; `false` if a check fails.
fn bind(binds: &[Bind], vals: &[Id], b: &mut [Id]) -> bool {
    for (op, &v) in binds.iter().zip(vals) {
        match op {
            Bind::Var(x) => b[*x as usize] = v,
            Bind::Check(x) => {
                if b[*x as usize] != v {
                    return false;
                }
            }
            Bind::Const(c) => {
                if *c != v {
                    return false;
                }
            }
        }
    }
    true
}

fn arith(op: BinOp, a: &Term, b: &Term) -> Option<Term> {
    let (Term::Int(x), Term::Int(y)) = (a, b) else {
        return None;
    };
    let r = match op {
        BinOp::Add => x.checked_add(*y),
        BinOp::Sub => x.checked_sub(*y),
        BinOp::Mul => x.checked_mul(*y),
        BinOp::Div => x.checked_div(*y),
        // The quotient of the smallest integer overflows, its remainder does not.
        BinOp::Mod if *y == -1 => Some(0),
        BinOp::Mod => x.checked_rem(*y),
    };
    r.map(Term::Int)
}

fn call(f: Func, args: &[Term]) -> Option<Term> {
    let s = |i: usize| args[i].as_str();
    Some(match f {
        Func::Strlen => Term::Int(s(0)?.chars().count() as i128),
        Func::Concat => {
            let mut out = String::new();
            for a in args {
                out.push_str(a.as_str()?);
            }
            Term::from(out)
        }
        Func::Substr => {
            let (start, len) = (args[1].as_int()?, args[2].as_int()?);
            if start < 0 || len < 0 {
                return None;
            }
            let start = usize::try_from(start).unwrap_or(usize::MAX);
            let len = usize::try_from(len).unwrap_or(usize::MAX);
            Term::from(s(0)?.chars().skip(start).take(len).collect::<String>())
        }
        Func::Lower => Term::from(s(0)?.to_lowercase()),
        Func::Upper => Term::from(s(0)?.to_uppercase()),
        Func::ToString => match &args[0] {
            Term::Str(x) => Term::Str(x.clone()),
            Term::Bool(b) => Term::from(b.to_string()),
            Term::Int(i) => Term::from(i.to_string()),
            Term::Float(x) => Term::from(format!("{x:?}")),
            other => Term::from(other.to_string()),
        },
        Func::ToInt => match &args[0] {
            Term::Int(i) => Term::Int(*i),
            Term::Str(x) => Term::Int(x.parse::<i128>().ok()?),
            _ => return None,
        },
        Func::DataValue => match datatypes::data_value(s(0)?)? {
            Cow::Borrowed(_) => args[0].clone(),
            Cow::Owned(value) => Term::from(value),
        },
        Func::IllTyped => Term::from(datatypes::ill_typed(s(0)?)?),
    })
}

/// Whether a string test holds; `None` if an argument is not a string (for `in_datatype`: if it is
/// not known).
fn test(t: TestFn, a: &Term, b: &Term) -> Option<bool> {
    let (a, b) = (a.as_str()?, b.as_str()?);
    Some(match t {
        TestFn::StartsWith => a.starts_with(b),
        TestFn::EndsWith => a.ends_with(b),
        TestFn::Contains => a.contains(b),
        TestFn::InDatatype => datatypes::in_datatype(a, b)?,
        TestFn::IsTerm => is_term(a) && is_term(b),
    })
}

/// The value of an expression, `None` if undefined (an operation on values of the wrong type,
/// an integer overflow, a division by zero).
fn eval(dict: &Dict, e: &Expr, b: &[Id]) -> Option<Term> {
    match e {
        Expr::Var(v) => Some(dict.term(b[*v as usize]).clone()),
        Expr::Const(c) => Some(dict.term(*c).clone()),
        Expr::Neg(x) => match eval(dict, x, b)? {
            Term::Int(i) => i.checked_neg().map(Term::Int),
            _ => None,
        },
        Expr::Chain(first, rest) => {
            let mut value = eval(dict, first, b)?;
            for (op, e) in rest {
                value = arith(*op, &value, &eval(dict, e, b)?)?;
            }
            Some(value)
        }
        Expr::Call(f, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(dict, a, b)?);
            }
            call(*f, &vals)
        }
    }
}

fn compare(dict: &Dict, op: CmpOp, lhs: &Expr, rhs: &Expr, b: &[Id]) -> bool {
    let simple = |e: &Expr| match e {
        Expr::Var(v) => Some(b[*v as usize]),
        Expr::Const(c) => Some(*c),
        _ => None,
    };
    if let (CmpOp::Eq | CmpOp::Ne, Some(x), Some(y)) = (op, simple(lhs), simple(rhs)) {
        return (x == y) == (op == CmpOp::Eq);
    }
    let (Some(x), Some(y)) = (eval(dict, lhs, b), eval(dict, rhs, b)) else {
        return false;
    };
    match op {
        CmpOp::Eq => x == y,
        CmpOp::Ne => x != y,
        _ => match x.compare(&y) {
            None => false,
            Some(o) => match op {
                CmpOp::Lt => o == Ordering::Less,
                CmpOp::Le => o != Ordering::Greater,
                CmpOp::Gt => o == Ordering::Greater,
                _ => o != Ordering::Less,
            },
        },
    }
}

/// The stored value of an aggregate group, if the group has matches.
fn group_value(r: &Rel, key: &[Id]) -> Option<Id> {
    let mut found = None;
    r.facts.scan(key, &mut |t, _| {
        found = Some(t[key.len()]);
        false
    });
    found
}

fn head_tuple(args: &[Arg], b: &[Id]) -> Vec<Id> {
    args.iter().map(|a| arg_value(a, b)).collect()
}

type Emit<'e> = dyn FnMut(&Dict, &[Id]) -> R<bool> + 'e;

impl<'a> Ctx<'a> {
    fn tick(&mut self, n: u64) -> R<()> {
        charge(self.c, self.limits, n)
    }

    /// What follows, up to [`Ctx::end`], belongs to `body` in the trace, if there is one.
    fn begin(&mut self, body: Body, steps: &[Step]) {
        if let Some(trace) = &mut self.trace {
            trace.begin(body, steps, self.c.work);
        }
    }

    fn end(&mut self) {
        if let Some(trace) = &mut self.trace {
            let since = trace.since;
            trace.run().work += self.c.work - since;
        }
    }

    fn rel(&self, lit: usize, rel: RelId) -> &'a Rel {
        let old = match self.split {
            Split::New => false,
            Split::Old => true,
            Split::At(i) => lit > i,
        };
        if old { &self.old[rel] } else { &self.new[rel] }
    }

    /// Runs `steps[k..]` with bindings `b`, calling `emit` for every complete match; returns
    /// `false` if `emit` stopped the enumeration. Recurses once per scan: filters, of which a body
    /// may have any number, run in a loop.
    fn run(&mut self, steps: &[Step], mut k: usize, b: &mut [Id], emit: &mut Emit<'_>) -> R<bool> {
        let prog: &'a Program = self.prog;
        while let Some(step) = steps.get(k) {
            if let Some(trace) = &mut self.trace {
                trace.run().reached[k] += 1;
            }
            let Step::Scan {
                lit,
                rel,
                index,
                prefix,
                rest,
                ..
            } = step
            else {
                if !self.holds(step, b)? {
                    return Ok(true);
                }
                k += 1;
                continue;
            };
            self.ticker.tick();
            let r = self.rel(*lit, *rel);
            let key: Vec<Id> = prefix.iter().map(|a| arg_value(a, b)).collect();
            let order: &[usize] = &prog.rels[*rel].indexes[*index];
            let limit = self
                .ranks
                .filter(|(rels, _)| rels[*rel])
                .map(|(_, max)| max);
            let mut out: R<bool> = Ok(true);
            let mut natural = Vec::new();
            r.scan(*index, &key, &mut |t, meta| {
                if let Err(e) = self.tick(1) {
                    out = Err(e);
                    return false;
                }
                if let Some(trace) = &mut self.trace {
                    trace.run().read[k] += 1;
                }
                if let Some(max) = limit {
                    let m = meta.unwrap_or_else(|| {
                        natural.clear();
                        natural.resize(t.len(), 0);
                        for (j, &c) in order.iter().enumerate() {
                            natural[c] = t[j];
                        }
                        r.facts.get(&natural).copied().unwrap_or(u64::MAX)
                    });
                    if m >= max {
                        return true;
                    }
                }
                for (j, col) in rest.iter().enumerate() {
                    let v = t[key.len() + j];
                    match col {
                        Col::Bind(x) => b[*x as usize] = v,
                        Col::Check(x) => {
                            if b[*x as usize] != v {
                                return true;
                            }
                        }
                    }
                }
                match self.run(steps, k + 1, b, emit) {
                    Ok(true) => true,
                    other => {
                        out = other;
                        false
                    }
                }
            });
            return out;
        }
        if let Some(trace) = &mut self.trace {
            trace.run().reached[k] += 1;
        }
        self.c.derivations += 1;
        emit(self.dict, b)
    }

    /// Whether a step other than a scan holds for the bindings; binds the variable of an
    /// assignment or an aggregate.
    fn holds(&mut self, step: &Step, b: &mut [Id]) -> R<bool> {
        Ok(match step {
            Step::Scan { .. } => unreachable!("scans enumerate"),
            Step::Neg {
                lit,
                rel,
                index,
                prefix,
            } => {
                let r = self.rel(*lit, *rel);
                let key: Vec<Id> = prefix.iter().map(|a| arg_value(a, b)).collect();
                self.tick(1)?;
                !r.has_prefix(*index, &key)
            }
            Step::Agg {
                lit,
                agg,
                rel,
                key,
                out,
                out_bound,
            } => {
                let r = self.rel(*lit, *rel);
                let key: Vec<Id> = key.iter().map(|v| b[*v as usize]).collect();
                self.tick(1)?;
                match group_value(r, &key).or(self.prog.aggs[*agg].default) {
                    None | Some(UNDEFINED) => false,
                    Some(v) if *out_bound => b[*out as usize] == v,
                    Some(v) => {
                        b[*out as usize] = v;
                        true
                    }
                }
            }
            Step::Test { neg, test: t, args } => {
                // Without two strings the test is neither true nor false: its negation fails too.
                let holds = match (eval(self.dict, &args[0], b), eval(self.dict, &args[1], b)) {
                    (Some(x), Some(y)) => test(*t, &x, &y),
                    _ => None,
                };
                holds == Some(!*neg)
            }
            Step::Cmp { op, lhs, rhs } => compare(self.dict, *op, lhs, rhs, b),
            Step::Assign { var, expr } => {
                let id = match expr {
                    Expr::Var(v) => b[*v as usize],
                    Expr::Const(c) => *c,
                    _ => match eval(self.dict, expr, b) {
                        Some(t) => self.dict.intern(t, &mut self.c.copies)?,
                        None => return Ok(false),
                    },
                };
                b[*var as usize] = id;
                true
            }
        })
    }

    /// The change entries of a literal: `(values, sign)` with the values its delta plan binds
    /// (see [`super::compile::DeltaPlan`]); `+1` where the literal became true for those
    /// values, `-1` where it became false. `chg` holds the net changes of the relations.
    fn entries(&mut self, lit: &Lit, chg: &Changes) -> R<Vec<(Vec<Id>, i8)>> {
        let prog: &'a Program = self.prog;
        Ok(match lit {
            Lit::Pos { rel, .. } => chg[*rel].clone(),
            Lit::Neg { rel, args } => {
                let index = prog.neg_index(*rel, args);
                let cols: Vec<usize> = (0..args.len()).filter(|c| args[*c].is_some()).collect();
                let keys: BTreeSet<Vec<Id>> = chg[*rel]
                    .iter()
                    .map(|(t, _)| cols.iter().map(|&c| t[c]).collect())
                    .collect();
                let mut out = Vec::new();
                for key in keys {
                    self.tick(2)?;
                    let was = !self.old[*rel].has_prefix(index, &key);
                    let is = !self.new[*rel].has_prefix(index, &key);
                    if was != is {
                        out.push((key, if is { 1 } else { -1 }));
                    }
                }
                out
            }
            Lit::Agg { agg, rel, key, .. } => {
                let n = key.len();
                let keys: BTreeSet<Vec<Id>> =
                    chg[*rel].iter().map(|(t, _)| t[..n].to_vec()).collect();
                let default = prog.aggs[*agg].default;
                let mut out = Vec::new();
                for g in keys {
                    self.tick(2)?;
                    let was = group_value(&self.old[*rel], &g).or(default);
                    let is = group_value(&self.new[*rel], &g).or(default);
                    if was == is {
                        continue;
                    }
                    for (v, sign) in [(was, -1), (is, 1)] {
                        if let Some(v) = v.filter(|v| *v != UNDEFINED) {
                            let mut t = g.clone();
                            t.push(v);
                            out.push((t, sign));
                        }
                    }
                }
                out
            }
            _ => Vec::new(),
        })
    }
}

/// An exact sum of `i128` values, `low + wraps · 2^128`: no intermediate result is lost, so only
/// the total has to fit 128 bits, whatever the order of the additions (which follows the order in
/// which an index met the values, and so differs between an updated and a fresh one).
#[derive(Clone, Copy, Default)]
struct ExactSum {
    low: i128,
    wraps: i64,
}

impl ExactSum {
    fn add(&mut self, x: i128) {
        let (low, wrapped) = self.low.overflowing_add(x);
        self.low = low;
        if wrapped {
            self.wraps += if x < 0 { -1 } else { 1 };
        }
    }

    fn total(self) -> Option<i128> {
        (self.wraps == 0).then_some(self.low)
    }
}

/// An aggregate's running value.
enum Acc {
    Count(u64),
    /// `None` once a value was undefined or not an integer.
    Sum(Option<ExactSum>),
    Best {
        min: bool,
        best: Option<Term>,
        undefined: bool,
    },
}

impl Acc {
    fn new(f: AggFn) -> Self {
        match f {
            AggFn::Count => Acc::Count(0),
            AggFn::Sum => Acc::Sum(Some(ExactSum::default())),
            AggFn::Min | AggFn::Max => Acc::Best {
                min: f == AggFn::Min,
                best: None,
                undefined: false,
            },
        }
    }

    /// Adds one match whose aggregated value is `v` (`None`: undefined; ignored by `count`).
    fn add(&mut self, v: Option<Term>) {
        match self {
            Acc::Count(n) => *n += 1,
            Acc::Sum(sum) => match (sum.as_mut(), v) {
                (Some(s), Some(Term::Int(x))) => s.add(x),
                _ => *sum = None,
            },
            Acc::Best {
                min,
                best,
                undefined,
            } => match v {
                None => *undefined = true,
                Some(v) => {
                    let better = match best {
                        None => true,
                        Some(b) => match v.cmp(b) {
                            Ordering::Less => *min,
                            Ordering::Greater => !*min,
                            Ordering::Equal => false,
                        },
                    };
                    if better {
                        *best = Some(v);
                    }
                }
            },
        }
    }

    fn finish(self, dict: &mut Dict, copies: &mut u64) -> std::result::Result<Id, Full> {
        Ok(match self {
            Acc::Count(n) => dict.intern(Term::Int(i128::from(n)), copies)?,
            Acc::Sum(s) => match s.and_then(ExactSum::total) {
                Some(total) => dict.intern(Term::Int(total), copies)?,
                None => UNDEFINED,
            },
            Acc::Best {
                best: Some(b),
                undefined: false,
                ..
            } => dict.intern(b, copies)?,
            Acc::Best { .. } => UNDEFINED,
        })
    }
}

/// Everything an evaluation needs besides the stores.
pub(crate) struct Env<'a> {
    pub(crate) prog: &'a Program,
    pub(crate) limits: Limits,
    pub(crate) c: &'a mut Counters,
    trace: Option<&'a mut Trace>,
}

impl<'a> Env<'a> {
    pub(crate) fn new(prog: &'a Program, limits: Limits, c: &'a mut Counters) -> Self {
        Env {
            prog,
            limits,
            c,
            trace: None,
        }
    }

    fn ctx<'b>(&'b mut self, old: &'b [Rel], new: &'b [Rel], dict: &'b mut Dict) -> Ctx<'b> {
        Ctx {
            prog: self.prog,
            old,
            new,
            dict,
            c: self.c,
            limits: self.limits,
            split: Split::New,
            ranks: None,
            ticker: Ticker::new(),
            trace: self.trace.as_deref_mut(),
        }
    }
}

fn stratum_size(store: &Store, stratum: &Stratum) -> u64 {
    stratum
        .rels
        .iter()
        .map(|&r| store.rels[r].len() as u64)
        .sum()
}

/// Evaluates the program on `s` from scratch. The program comes back with the plans that this has
/// used, for the updates. With [`Watch::Plans`], only the relations that the program lists are there:
/// the plans then know the sizes of these and of the snapshot's.
pub(crate) fn evaluate<'p>(
    prog: &'p Program,
    limits: Limits,
    c: &mut Counters,
    s: &Snapshot,
    mut watch: Watch<'_>,
) -> R<(Cow<'p, Program>, Store)> {
    let (mut prog, mut sizes) = if prog.fixed {
        (Cow::Borrowed(prog), None)
    } else {
        let sizes = Sizes::new(prog, !matches!(watch, Watch::Nothing));
        (Cow::Owned(prog.unplanned()), Some(sizes))
    };
    let mut store = Store {
        dict: Dict::new(&prog.consts)?,
        rels: prog.rels.iter().map(Rel::new).collect(),
        next_rank: 0,
    };
    load(&mut Env::new(&prog, limits, c), s, &mut store)?;
    if let Some(sizes) = &mut sizes {
        for (_, r) in &prog.builtins {
            sizes.measure(*r, &store.rels[*r].facts);
        }
    }
    let mut done = 0u64;
    for i in 0..prog.strata.len() {
        if let (Some(sizes), Cow::Owned(prog)) = (&mut sizes, &mut prog) {
            plan_stratum(prog, i, sizes);
        }
        let env = &mut Env::new(&prog, limits, c);
        let stratum = &prog.strata[i];
        match &mut watch {
            Watch::Nothing => {}
            Watch::Plans if stratum.kind == StratumKind::Static => {}
            Watch::Plans => continue,
            Watch::Run(trace) => env.trace = Some(trace),
        }
        let rounds = env.c.iterations;
        add_indexes(env, &mut store, stratum)?;
        match stratum.kind {
            StratumKind::Static => {
                let r = stratum.rels[0];
                let info = &prog.rels[r];
                let ticker = Ticker::new();
                let mut facts = Collected::new(env.limits, done);
                for (vals, _) in &prog.facts[r] {
                    ticker.tick();
                    facts.add(&vals[..], || ())?;
                }
                let n = facts.tuples.len();
                charge(env.c, env.limits, n as u64)?;
                let flat: Vec<Id> = facts.tuples.into_keys().flatten().copied().collect();
                store.rels[r] = Rel::from_sorted(info, &flat, vec![1; n]);
            }
            StratumKind::Count => fresh_count(env, &mut store, stratum, done)?,
            StratumKind::Recursive => fresh_recursive(env, &mut store, stratum, done)?,
            StratumKind::Aggregate(a) => fresh_aggregate(env, &mut store, a, done)?,
        }
        if let Some(trace) = &mut env.trace {
            trace.rounds.insert(i, env.c.iterations - rounds);
        }
        done += stratum_size(&store, stratum);
        limit_facts(limits, done)?;
        if let Some(sizes) = &mut sizes {
            for r in &stratum.rels {
                sizes.measure(*r, &store.rels[*r].facts);
            }
        }
    }
    c.inserted = done;
    let mut uses = vec![0u64; store.dict.bound()];
    for r in &store.rels {
        r.facts.scan(&[], &mut |t, _| {
            for id in t.iter().filter(|id| **id != UNDEFINED) {
                uses[*id as usize] += 1;
            }
            true
        });
    }
    store.dict.settle_all(&uses);
    if let Cow::Owned(prog) = &mut prog {
        prog.sizes = sizes;
    }
    Ok((prog, store))
}

/// Builds the indexes that the plans of a stratum read. They cost what they do for a relation that has
/// them from the start.
fn add_indexes(env: &mut Env<'_>, store: &mut Store, stratum: &Stratum) -> R<()> {
    let prog = env.prog;
    for &r in stratum.reads.iter().chain(&stratum.rels) {
        let (info, rel) = (&prog.rels[r], &mut store.rels[r]);
        let missing = info.indexes.len() - 1 - rel.alt.len();
        let kind = info.stratum.map(|s| prog.strata[s].kind);
        if matches!(kind, None | Some(StratumKind::Count)) {
            charge(env.c, env.limits, (rel.len() * missing) as u64)?;
        }
        rel.add_indexes(info);
    }
    Ok(())
}

/// Loads the snapshot relations of `s`.
fn load(env: &mut Env<'_>, s: &Snapshot, store: &mut Store) -> R<()> {
    let prog = env.prog;
    if prog.builtins.is_empty() {
        return Ok(());
    }
    let used = prog.used();
    let names = s.names();
    let mut cache = Numbers::new(s.state(), UNDEFINED);
    let mut flat: Vec<Vec<Id>> = vec![Vec::new(); prog.rels.len()];
    let mut failure: Option<Full> = None;
    let dict = &mut store.dict;
    let copies = &mut env.c.copies;
    edb::all_facts(s, used, &mut |facts| {
        if failure.is_some() {
            return;
        }
        for (b, cells) in facts.drain(..) {
            let r = prog
                .rel_of(b)
                .expect("only the relations the program reads are produced");
            for cell in cells {
                let id = match cell {
                    Cell::Node(h) => node_id(&mut cache, dict, &names, h, copies),
                    Cell::Term(t) => dict.intern(t, copies),
                };
                match id {
                    Ok(id) => flat[r].push(id),
                    Err(e) => {
                        failure = Some(e);
                        return;
                    }
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e.into());
    }
    for (_, r) in &prog.builtins {
        let info = &prog.rels[*r];
        let tuples = sort_tuples(info.arity, std::mem::take(&mut flat[*r]));
        let n = tuples.len() / info.arity;
        charge(env.c, env.limits, (n * info.indexes.len()) as u64)?;
        store.rels[*r] = Rel::from_sorted(info, &tuples, vec![1; n]);
    }
    Ok(())
}

fn node_id(
    cache: &mut Numbers,
    dict: &mut Dict,
    names: &NamesView,
    h: Handle,
    copies: &mut u64,
) -> std::result::Result<Id, Full> {
    let mut id = cache.get(h);
    if id == UNDEFINED {
        id = dict.intern(Term::Str(names.arc(h)), copies)?;
        cache.set(h, id);
    }
    Ok(id)
}

/// Distinct tuples of a stratum, checked before the next match, not at materialization.
struct Collected<K, V> {
    tuples: BTreeMap<K, V>,
    limits: Limits,
    count: u64,
}

impl<K: Ord, V> Collected<K, V> {
    fn new(limits: Limits, done: u64) -> Self {
        Self {
            tuples: BTreeMap::new(),
            limits,
            count: done,
        }
    }

    fn add(&mut self, key: K, init: impl FnOnce() -> V) -> R<&mut V> {
        match self.tuples.entry(key) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(e) => {
                self.count += 1;
                limit_facts(self.limits, self.count)?;
                Ok(e.insert(init()))
            }
        }
    }
}

impl<V: Default> Collected<Vec<Id>, V> {
    /// Old keys can disappear. A counting delta can even contain heads from mixed
    /// old/new joins that cancel out, so let a fresh evaluation decide in that case.
    fn change(&mut self, key: Vec<Id>, old: &Rel) -> R<&mut V> {
        match self.tuples.entry(key) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(e) => {
                if !old.facts.has_prefix(e.key()) {
                    self.count += 1;
                }
                if self.count > self.limits.max_facts {
                    return Err(Stop::Rebuild(
                        "the update collected too many distinct changes".into(),
                    ));
                }
                Ok(e.insert(V::default()))
            }
        }
    }
}

fn fresh_count(env: &mut Env<'_>, store: &mut Store, stratum: &Stratum, done: u64) -> R<()> {
    let prog = env.prog;
    let rel = stratum.rels[0];
    let mut counts = Collected::new(env.limits, done);
    for (vals, _) in &prog.facts[rel] {
        *counts.add(vals.clone(), || 0u64)? += 1;
    }
    {
        let Store { dict, rels, .. } = &mut *store;
        let mut ctx = env.ctx(rels, rels, dict);
        for &ri in &stratum.rules {
            let rule = &prog.rules[ri];
            let mut b = vec![0; rule.nvars];
            ctx.begin(Body::Rule(ri), &rule.full);
            ctx.run(&rule.full, 0, &mut b, &mut |_, b| {
                *counts.add(head_tuple(&rule.head_args, b), || 0)? += 1;
                Ok(true)
            })?;
            ctx.end();
        }
    }
    let info = &prog.rels[rel];
    let counts = counts.tuples;
    let mut flat = Vec::with_capacity(counts.len() * info.arity);
    let mut metas = Vec::with_capacity(counts.len());
    let ticker = Ticker::new();
    for (t, n) in counts {
        ticker.tick();
        flat.extend_from_slice(&t);
        metas.push(n);
    }
    charge(env.c, env.limits, (metas.len() * info.indexes.len()) as u64)?;
    store.rels[rel] = Rel::from_sorted(info, &flat, metas);
    Ok(())
}

type Fresh = Collected<(RelId, Vec<Id>), ()>;
/// Receives the heads a round derives, with the current relations.
type Sink<'a> = dyn FnMut(&[Rel], RelId, Vec<Id>) -> R<()> + 'a;
type Frontier = BTreeMap<RelId, Vec<Vec<Id>>>;

/// One semi-naive round: every match of the recursive rules' delta plans started from the
/// `frontier` facts, handed to `sink` with the stratum's current relations.
fn round(
    env: &mut Env<'_>,
    old: Option<&[Rel]>,
    store: &mut Store,
    stratum: &Stratum,
    frontier: &Frontier,
    split: Split,
    sink: &mut Sink<'_>,
) -> R<()> {
    let prog = env.prog;
    let Store { dict, rels, .. } = &mut *store;
    let rels: &[Rel] = rels;
    let mut ctx = env.ctx(old.unwrap_or(rels), rels, dict);
    ctx.split = split;
    for &ri in &stratum.rules {
        let rule = &prog.rules[ri];
        for (i, lit) in rule.lits.iter().enumerate() {
            if !rule.recursive[i] {
                continue;
            }
            let Lit::Pos { rel, .. } = lit else {
                unreachable!("recursive literals are positive atoms")
            };
            let Some(delta) = frontier.get(rel) else {
                continue;
            };
            let plan = rule.deltas[i].as_ref().expect("planned");
            ctx.begin(Body::Delta(ri, i), &plan.steps);
            if let Some(trace) = &mut ctx.trace {
                trace.run().started += delta.len() as u64;
            }
            let mut b = vec![0; rule.nvars];
            for t in delta {
                ctx.ticker.tick();
                if !bind(&plan.bind, t, &mut b) {
                    continue;
                }
                ctx.run(&plan.steps, 0, &mut b, &mut |_, b| {
                    sink(rels, rule.head, head_tuple(&rule.head_args, b))?;
                    Ok(true)
                })?;
            }
            ctx.end();
        }
    }
    Ok(())
}

/// Inserts the facts of `fresh` with rank `rank`; returns those that were new.
fn insert_round(env: &mut Env<'_>, store: &mut Store, fresh: &mut Fresh, rank: u64) -> R<Frontier> {
    let prog = env.prog;
    let mut frontier: Frontier = BTreeMap::new();
    for ((r, t), ()) in std::mem::take(&mut fresh.tuples) {
        let info = &prog.rels[r];
        charge(env.c, env.limits, 1)?;
        if store.rels[r]
            .insert(info, &t, rank, &mut env.c.copies)
            .is_none()
        {
            frontier.entry(r).or_default().push(t);
        }
    }
    Ok(frontier)
}

/// Semi-naive evaluation of a recursive stratum. Facts derived in round `t` get rank
/// `base + t`: every fact has a derivation whose premises in the stratum have lower ranks.
fn fresh_recursive(env: &mut Env<'_>, store: &mut Store, stratum: &Stratum, done: u64) -> R<()> {
    let prog = env.prog;
    let base = store.next_rank;
    let mut fresh = Fresh::new(env.limits, done);
    for &r in &stratum.rels {
        for (vals, _) in &prog.facts[r] {
            fresh.add((r, vals.clone()), || ())?;
        }
    }
    {
        let Store { dict, rels, .. } = &mut *store;
        let mut ctx = env.ctx(rels, rels, dict);
        for &ri in &stratum.rules {
            let rule = &prog.rules[ri];
            if rule.recursive.iter().any(|x| *x) {
                continue;
            }
            let mut b = vec![0; rule.nvars];
            ctx.begin(Body::Rule(ri), &rule.full);
            ctx.run(&rule.full, 0, &mut b, &mut |_, b| {
                fresh.add((rule.head, head_tuple(&rule.head_args, b)), || ())?;
                Ok(true)
            })?;
            ctx.end();
        }
    }
    let mut t = 0u64;
    loop {
        let frontier = insert_round(env, store, &mut fresh, base + t)?;
        limit_facts(env.limits, done + stratum_size(store, stratum))?;
        if frontier.is_empty() {
            break;
        }
        env.c.iterations += 1;
        t += 1;
        round(
            env,
            None,
            store,
            stratum,
            &frontier,
            Split::New,
            &mut |rels, r, h| {
                if !rels[r].facts.contains(&h) {
                    fresh.add((r, h), || ())?;
                }
                Ok(())
            },
        )?;
    }
    store.next_rank = base + t + 1;
    Ok(())
}

fn fresh_aggregate(env: &mut Env<'_>, store: &mut Store, a: usize, done: u64) -> R<()> {
    let prog = env.prog;
    let agg = &prog.aggs[a];
    let mut groups = Collected::new(env.limits, done);
    {
        let Store { dict, rels, .. } = &mut *store;
        let mut ctx = env.ctx(rels, rels, dict);
        let mut b = vec![0; agg.nvars];
        ctx.begin(Body::Aggregate(a), &agg.full);
        ctx.run(&agg.full, 0, &mut b, &mut |dict, b| {
            let key: Vec<Id> = agg.key.iter().map(|v| b[*v as usize]).collect();
            let v = agg.expr.as_ref().and_then(|e| eval(dict, e, b));
            groups.add(key, || Acc::new(agg.func))?.add(v);
            Ok(true)
        })?;
        ctx.end();
    }
    let info = &prog.rels[agg.rel];
    let groups = groups.tuples;
    let n = groups.len();
    let mut flat = Vec::with_capacity(n * info.arity);
    let ticker = Ticker::new();
    for (key, acc) in groups {
        ticker.tick();
        flat.extend_from_slice(&key);
        flat.push(acc.finish(&mut store.dict, &mut env.c.copies)?);
    }
    charge(env.c, env.limits, n as u64)?;
    store.rels[agg.rel] = Rel::from_sorted(info, &flat, vec![1; n]);
    Ok(())
}

/// If a relation has outgrown the plans of the rules that an update by `changes` may run: the program with
/// new plans, and `old` with the indexes that they read.
pub(crate) fn replan(
    env: &mut Env<'_>,
    old: &Store,
    changes: [&[TermFact]; 2],
) -> R<Option<(Program, Store)>> {
    let mut changed = vec![false; env.prog.rels.len()];
    for (b, _) in changes.into_iter().flatten() {
        let r = env.prog.rel_of(*b);
        changed[r.expect("only the relations the program reads change")] = true;
    }
    let Some(of) = plan::outgrown(env.prog, changed, |r| old.rels[r].len() as u64) else {
        return Ok(None);
    };
    let read = old.rels.iter().zip(&of).filter(|(_, of)| **of);
    let read = read.map(|(rel, _)| rel.len() as u64).sum();
    charge(env.c, env.limits, read)?;
    let mut prog = env.prog.clone();
    plan::replan(&mut prog, &of, |r| &old.rels[r].facts);
    let mut store = old.clone();
    for (info, rel) in prog.rels.iter().zip(&mut store.rels) {
        let missing = info.indexes.len() - 1 - rel.alt.len();
        charge(env.c, env.limits, (rel.len() * missing) as u64)?;
        rel.add_indexes(info);
    }
    Ok(Some((prog, store)))
}

/// Net changes per relation, `(tuple, +1 inserted / -1 deleted)`.
pub(crate) type Changes = Vec<Vec<(Vec<Id>, i8)>>;

/// Advances `old` to the version whose snapshot facts differ by `deleted` and `inserted`.
pub(crate) fn update(
    env: &mut Env<'_>,
    old: &Store,
    deleted: &[TermFact],
    inserted: &[TermFact],
) -> R<Store> {
    let prog = env.prog;
    let mut new = old.clone();
    let mut chg: Changes = vec![Vec::new(); prog.rels.len()];
    for (b, terms) in deleted {
        let r = prog
            .rel_of(*b)
            .expect("only the relations the program reads change");
        let ids: Option<Vec<Id>> = terms.iter().map(|t| new.dict.lookup(t)).collect();
        let Some(ids) = ids else { continue };
        charge(env.c, env.limits, 1)?;
        if new.rels[r]
            .remove(&prog.rels[r], &ids, &mut env.c.copies)
            .is_some()
        {
            chg[r].push((ids, -1));
        }
    }
    for (b, terms) in inserted {
        let r = prog
            .rel_of(*b)
            .expect("only the relations the program reads change");
        let mut ids = Vec::with_capacity(terms.len());
        for t in terms {
            ids.push(new.dict.intern(t.clone(), &mut env.c.copies)?);
        }
        charge(env.c, env.limits, 1)?;
        if new.rels[r]
            .insert(&prog.rels[r], &ids, 1, &mut env.c.copies)
            .is_none()
        {
            chg[r].push((ids, 1));
        }
    }
    let forecast = env.limits.forecast.expect("an update has a forecast");
    env.c.allow(Allowance::search(forecast, env.c));
    let mut done = 0u64;
    for stratum in &prog.strata {
        let touched = stratum.reads.iter().any(|r| !chg[*r].is_empty());
        if touched {
            match stratum.kind {
                StratumKind::Static => {}
                StratumKind::Count => update_count(env, old, &mut new, &mut chg, stratum, done)?,
                StratumKind::Recursive => {
                    update_recursive(env, old, &mut new, &mut chg, stratum, done)?
                }
                StratumKind::Aggregate(a) => {
                    update_aggregate(env, old, &mut new, &mut chg, a, done)?
                }
            }
        }
        done += stratum_size(&new, stratum);
        limit_facts(env.limits, done)?;
    }
    // `chg` holds the net changes of every stored relation.
    let mut uses: BTreeMap<Id, i64> = BTreeMap::new();
    let ticker = Ticker::new();
    for (t, sign) in chg.iter().flatten() {
        ticker.tick();
        for id in t.iter().filter(|id| **id != UNDEFINED) {
            *uses.entry(*id).or_default() += i64::from(*sign);
        }
    }
    new.dict.settle(uses, &mut env.c.copies);
    Ok(new)
}

fn changed_literals<'a>(
    lits: &'a [Lit],
    chg: &'a Changes,
    exclude: &'a [RelId],
) -> impl Iterator<Item = (usize, &'a Lit)> {
    lits.iter().enumerate().filter(move |(_, lit)| {
        lit.reads()
            .is_some_and(|r| !exclude.contains(&r) && !chg[r].is_empty())
    })
}

struct Change<'a> {
    plan: &'a DeltaPlan,
    vals: &'a [Id],
    bindings: &'a mut [Id],
}

impl Change<'_> {
    /// Whether the entry bound, even if the rest of the plan found no matches.
    fn run(self, ctx: &mut Ctx<'_>, emit: &mut Emit<'_>) -> R<bool> {
        if !bind(&self.plan.bind, self.vals, self.bindings) {
            return Ok(false);
        }
        ctx.run(&self.plan.steps, 0, self.bindings, emit)?;
        Ok(true)
    }
}

impl Ctx<'_> {
    fn walk(
        &mut self,
        plan: &Option<DeltaPlan>,
        nvars: usize,
        entries: &[(Vec<Id>, i8)],
        mut visit: impl FnMut(&mut Self, i8, Change<'_>) -> R<()>,
    ) -> R<()> {
        let plan = plan.as_ref().expect("planned");
        let mut bindings = vec![0; nvars];
        for (vals, sign) in entries {
            self.ticker.tick();
            visit(
                self,
                *sign,
                Change {
                    plan,
                    vals,
                    bindings: &mut bindings,
                },
            )?;
        }
        Ok(())
    }
}

/// Counting: the change of every fact's number of derivations is the sum, over the literals
/// whose relation changed, of the derivations through that literal's changes, with the
/// literals before it read in the new version and those after it in the old one (the
/// telescoping identity of products), signed by the change.
fn update_count(
    env: &mut Env<'_>,
    old: &Store,
    new: &mut Store,
    chg: &mut Changes,
    stratum: &Stratum,
    done: u64,
) -> R<()> {
    let prog = env.prog;
    let rel = stratum.rels[0];
    let mut delta = Collected::<_, i64>::new(env.limits, done);
    {
        let Store { dict, rels, .. } = &mut *new;
        let mut ctx = env.ctx(&old.rels, rels, dict);
        let mut changed = Vec::new();
        for &ri in &stratum.rules {
            let rule = &prog.rules[ri];
            for (i, lit) in changed_literals(&rule.lits, chg, &[]) {
                changed.push((rule, i, ctx.entries(lit, chg)?));
            }
        }
        let forecast = ctx.limits.forecast.expect("an update has a forecast");
        let mut losses = Losses::new(forecast, changed.iter().map(|x| x.2.len() as u64).sum());
        let search = ctx.c.allowance;
        for (rule, i, entries) in &changed {
            ctx.split = Split::At(*i);
            ctx.walk(&rule.deltas[*i], rule.nvars, entries, |ctx, sign, entry| {
                let lost = sign < 0;
                // (For the last one it is that of the search in any case.)
                let allowance = if lost {
                    losses.allowance(search, ctx.c)
                } else {
                    search
                };
                ctx.c.allow(allowance);
                let before = ctx.c.work;
                entry.run(ctx, &mut |_, b| {
                    *delta.change(head_tuple(&rule.head_args, b), &old.rels[rel])? +=
                        i64::from(sign);
                    Ok(true)
                })?;
                losses.go_on(if lost { ctx.c.work - before } else { 0 }, ctx.c)?;
                Ok(())
            })?;
        }
    }
    let info = &prog.rels[rel];
    for (h, d) in delta.tuples {
        if d == 0 {
            continue;
        }
        charge(env.c, env.limits, 1)?;
        let before = new.rels[rel].facts.get(&h).copied().unwrap_or(0);
        let after = i64::try_from(before)
            .ok()
            .and_then(|x| x.checked_add(d))
            .and_then(|x| u64::try_from(x).ok())
            .ok_or_else(|| internal("a derivation count became negative"))?;
        if after == 0 {
            new.rels[rel].remove(info, &h, &mut env.c.copies);
            chg[rel].push((h, -1));
            env.c.deleted += 1;
        } else {
            new.rels[rel].insert(info, &h, after, &mut env.c.copies);
            if before == 0 {
                chg[rel].push((h, 1));
                env.c.inserted += 1;
            }
        }
    }
    Ok(())
}

struct RecursiveUpdate<'a> {
    old: &'a Store,
    new: &'a mut Store,
    stratum: &'a Stratum,
    deletions: Deletions,
    inline: BTreeMap<RelId, BTreeSet<&'a Vec<Id>>>,
    gone: BTreeMap<RelId, BTreeSet<Vec<Id>>>,
}

/// Delete and rederive, with deletion decided in rank order: a fact that lost a derivation is
/// kept if it still has a derivation whose premises in the stratum have lower ranks and are
/// kept (they are all decided first, since candidates are taken in rank order), and deleted
/// otherwise; facts with a derivation through a deleted fact become candidates in turn. Deleted
/// facts still derivable from what remains (through premises of higher ranks) are rederived in
/// one step, then facts are inserted semi-naively from the rederived ones and those gained
/// through lower literals. Kept facts keep their ranks; rederived and inserted facts get ranks
/// above every rank in use, so every fact keeps a derivation from lower ranks.
fn update_recursive(
    env: &mut Env<'_>,
    old: &Store,
    new: &mut Store,
    chg: &mut Changes,
    stratum: &Stratum,
    done: u64,
) -> R<()> {
    let forecast = env.limits.forecast.expect("an update has a forecast");
    let mut update = RecursiveUpdate {
        old,
        new,
        stratum,
        deletions: Deletions::new(forecast, stratum_size(old, stratum)),
        inline: stratum
            .rels
            .iter()
            .map(|&r| (r, env.prog.facts[r].iter().map(|(v, _)| v).collect()))
            .collect(),
        gone: BTreeMap::new(),
    };
    let (search, start) = update.delete(env, chg)?;
    let mut fresh = Fresh::new(env.limits, done + stratum_size(update.new, stratum));
    update.rederive(env, &mut fresh)?;
    env.c.allow(search.without(&start, env.c));
    update.gains(env, chg, &mut fresh)?;
    update.insert(env, chg, fresh, done)
}

impl RecursiveUpdate<'_> {
    fn delete(&mut self, env: &mut Env<'_>, chg: &Changes) -> R<(Allowance, Counters)> {
        let prog = env.prog;
        let (old, new, stratum) = (self.old, &mut *self.new, self.stratum);
        let deletions = &mut self.deletions;
        let srels = &stratum.rels;
        let rank_of = |r: RelId, h: &[Id]| old.rels[r].facts.get(h).copied();
        // Candidates: the facts derived in the old materialization through a literal that became false.
        let mut queue: BTreeSet<(u64, RelId, Vec<Id>)> = BTreeSet::new();
        {
            let Store { dict, rels, .. } = &mut *new;
            let mut ctx = env.ctx(&old.rels, rels, dict);
            ctx.split = Split::Old;
            for &ri in &stratum.rules {
                let rule = &prog.rules[ri];
                for (i, lit) in changed_literals(&rule.lits, chg, srels) {
                    let entries = ctx.entries(lit, chg)?;
                    ctx.walk(&rule.deltas[i], rule.nvars, &entries, |ctx, sign, entry| {
                        if sign > 0 {
                            return Ok(());
                        }
                        if entry.run(ctx, &mut |_, b| {
                            let h = head_tuple(&rule.head_args, b);
                            if let Some(rank) = rank_of(rule.head, &h) {
                                queue.insert((rank, rule.head, h));
                            }
                            Ok(!deletions.hopeless(queue.len() as u64))
                        })? {
                            deletions.go_on(0, queue.len() as u64, ctx.c)?;
                        }
                        Ok(())
                    })?;
                }
            }
        }
        let in_s: Vec<bool> = (0..prog.rels.len()).map(|r| srels.contains(&r)).collect();
        let mut decided: BTreeSet<(RelId, Vec<Id>)> = BTreeSet::new();
        let ticker = Ticker::new();
        // The losses have allowances of their own.
        let (search, start) = (env.c.allowance, *env.c);
        while let Some((rank, r, h)) = queue.pop_first() {
            ticker.tick();
            let allowance = deletions.go_on(decided.len() as u64, queue.len() as u64 + 1, env.c)?;
            env.c.allow(allowance);
            if !decided.insert((r, h.clone())) {
                continue;
            }
            let mut alive = self.inline[&r].contains(&h);
            {
                let Store { dict, rels, .. } = &mut *new;
                let rels: &[Rel] = rels;
                let mut ctx = env.ctx(&old.rels, rels, dict);
                ctx.ranks = Some((&in_s, rank));
                for &ri in &stratum.rules {
                    let rule = &prog.rules[ri];
                    if alive || rule.head != r {
                        continue;
                    }
                    let mut b = vec![0; rule.nvars];
                    if !bind(&rule.bound.bind, &h, &mut b) {
                        continue;
                    }
                    ctx.run(&rule.bound.steps, 0, &mut b, &mut |_, _| {
                        alive = true;
                        Ok(false)
                    })?;
                }
            }
            if alive {
                continue;
            }
            charge(env.c, env.limits, 1)?;
            new.rels[r].remove(&prog.rels[r], &h, &mut env.c.copies);
            env.c.overdeleted += 1;
            let frontier: Frontier = BTreeMap::from([(r, vec![h.clone()])]);
            self.gone.entry(r).or_default().insert(h);
            round(
                env,
                Some(&old.rels),
                new,
                stratum,
                &frontier,
                Split::Old,
                &mut |_, rel, g| {
                    if !decided.contains(&(rel, g.clone()))
                        && let Some(rank) = rank_of(rel, &g)
                    {
                        queue.insert((rank, rel, g));
                    }
                    Ok(())
                },
            )?;
        }
        env.c
            .allow(deletions.rederivation(decided.len() as u64, env.c));
        Ok((search, start))
    }

    fn rederive(&mut self, env: &mut Env<'_>, fresh: &mut Fresh) -> R<()> {
        let prog = env.prog;
        let Store { dict, rels, .. } = &mut *self.new;
        let mut ctx = env.ctx(&self.old.rels, rels, dict);
        for (r, set) in &self.gone {
            for t in set {
                let mut found = self.inline[r].contains(t);
                for &ri in &self.stratum.rules {
                    let rule = &prog.rules[ri];
                    if found || rule.head != *r {
                        continue;
                    }
                    let mut b = vec![0; rule.nvars];
                    if !bind(&rule.bound.bind, t, &mut b) {
                        continue;
                    }
                    ctx.run(&rule.bound.steps, 0, &mut b, &mut |_, _| {
                        found = true;
                        Ok(false)
                    })?;
                }
                if found {
                    fresh.add((*r, t.clone()), || ())?;
                }
            }
        }
        Ok(())
    }

    fn gains(&mut self, env: &mut Env<'_>, chg: &Changes, fresh: &mut Fresh) -> R<()> {
        let prog = env.prog;
        let stratum = self.stratum;
        let Store { dict, rels, .. } = &mut *self.new;
        let rels: &[Rel] = rels;
        let mut ctx = env.ctx(&self.old.rels, rels, dict);
        for &ri in &stratum.rules {
            let rule = &prog.rules[ri];
            for (i, lit) in changed_literals(&rule.lits, chg, &stratum.rels) {
                let entries = ctx.entries(lit, chg)?;
                ctx.walk(&rule.deltas[i], rule.nvars, &entries, |ctx, sign, entry| {
                    if sign < 0 {
                        return Ok(());
                    }
                    entry.run(ctx, &mut |_, b| {
                        let h = head_tuple(&rule.head_args, b);
                        if !rels[rule.head].facts.contains(&h) {
                            fresh.add((rule.head, h), || ())?;
                        }
                        Ok(true)
                    })?;
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    fn insert(
        &mut self,
        env: &mut Env<'_>,
        chg: &mut Changes,
        mut fresh: Fresh,
        done: u64,
    ) -> R<()> {
        let (old, new, stratum) = (self.old, &mut *self.new, self.stratum);
        let base = new.next_rank;
        let mut added: Frontier = BTreeMap::new();
        let mut t = 0u64;
        loop {
            let frontier = insert_round(env, new, &mut fresh, base + t)?;
            limit_facts(env.limits, done + stratum_size(new, stratum))?;
            if frontier.is_empty() {
                break;
            }
            for (r, ts) in &frontier {
                added.entry(*r).or_default().extend(ts.iter().cloned());
            }
            env.c.iterations += 1;
            t += 1;
            round(
                env,
                None,
                new,
                stratum,
                &frontier,
                Split::New,
                &mut |rels, r, h| {
                    if !rels[r].facts.contains(&h) {
                        fresh.add((r, h), || ())?;
                    }
                    Ok(())
                },
            )?;
        }
        new.next_rank = base + t + 1;
        // Net changes.
        let ticker = Ticker::new();
        for (r, set) in &self.gone {
            for h in set {
                ticker.tick();
                if new.rels[*r].facts.contains(h) {
                    env.c.rederived += 1;
                } else {
                    chg[*r].push((h.clone(), -1));
                    env.c.deleted += 1;
                }
            }
        }
        for (r, ts) in added {
            for h in ts {
                ticker.tick();
                if !old.rels[r].facts.contains(&h) {
                    chg[r].push((h, 1));
                    env.c.inserted += 1;
                }
            }
        }
        Ok(())
    }
}

/// Aggregates: the groups whose matches changed (found from the changes of the body's
/// literals, in the old version for lost matches and the new one for gained ones) are
/// recomputed in the new version.
fn update_aggregate(
    env: &mut Env<'_>,
    old: &Store,
    new: &mut Store,
    chg: &mut Changes,
    a: usize,
    done: u64,
) -> R<()> {
    let prog = env.prog;
    let agg = &prog.aggs[a];
    let mut values: Vec<(Vec<Id>, Option<Id>)> = Vec::new();
    {
        let Store { dict, rels, .. } = &mut *new;
        let mut ctx = env.ctx(&old.rels, rels, dict);
        let mut affected = Collected::<_, ()>::new(ctx.limits, done);
        for (i, lit) in changed_literals(&agg.lits, chg, &[]) {
            let entries = ctx.entries(lit, chg)?;
            ctx.walk(&agg.deltas[i], agg.nvars, &entries, |ctx, sign, entry| {
                ctx.split = if sign < 0 { Split::Old } else { Split::New };
                entry.run(ctx, &mut |_, b| {
                    affected.change(
                        agg.key.iter().map(|v| b[*v as usize]).collect(),
                        &old.rels[agg.rel],
                    )?;
                    Ok(true)
                })?;
                Ok(())
            })?;
        }
        ctx.split = Split::New;
        for g in affected.tuples.into_keys() {
            let mut b = vec![0; agg.nvars];
            if !bind(&agg.group.bind, &g, &mut b) {
                continue;
            }
            let mut acc = Acc::new(agg.func);
            let mut any = false;
            ctx.run(&agg.group.steps, 0, &mut b, &mut |dict, b| {
                any = true;
                acc.add(agg.expr.as_ref().and_then(|e| eval(dict, e, b)));
                Ok(true)
            })?;
            let v = if any {
                Some(acc.finish(ctx.dict, &mut ctx.c.copies)?)
            } else {
                None
            };
            values.push((g, v));
        }
    }
    let info = &prog.rels[agg.rel];
    for (g, v) in values {
        charge(env.c, env.limits, 1)?;
        let was = group_value(&old.rels[agg.rel], &g);
        if was == v {
            continue;
        }
        if let Some(w) = was {
            charge(env.c, env.limits, 1)?;
            let mut t = g.clone();
            t.push(w);
            new.rels[agg.rel].remove(info, &t, &mut env.c.copies);
            chg[agg.rel].push((t, -1));
            env.c.deleted += 1;
        }
        if let Some(v) = v {
            charge(env.c, env.limits, 1)?;
            let mut t = g;
            t.push(v);
            new.rels[agg.rel].insert(info, &t, 1, &mut env.c.copies);
            chg[agg.rel].push((t, 1));
            env.c.inserted += 1;
        }
    }
    Ok(())
}

/// One step of an explanation, with interned values.
pub(crate) struct RawStep {
    pub(crate) rel: RelId,
    pub(crate) tuple: Vec<Id>,
    pub(crate) kind: RawKind,
}

pub(crate) enum RawKind {
    Snapshot,
    Fact(usize),
    Rule {
        rule: usize,
        bindings: Vec<Id>,
        premises: Vec<usize>,
    },
}

impl RawStep {
    fn premises(&self) -> &[usize] {
        match &self.kind {
            RawKind::Rule { premises, .. } => premises,
            _ => &[],
        }
    }
}

/// Numbers the steps of a derivation, found breadth first, so that each comes before its premises
/// even if several steps share one. Where that leaves a choice, the step found first comes first,
/// so a derivation without shared facts stays in breadth-first order.
fn premises_last(steps: Vec<RawStep>) -> Vec<RawStep> {
    // How often steps without a place use each step.
    let mut uses = vec![0usize; steps.len()];
    for &p in steps.iter().flat_map(RawStep::premises) {
        uses[p] += 1;
    }
    let mut place = vec![0; steps.len()];
    let mut order = Vec::with_capacity(steps.len());
    let mut ready = BTreeSet::from([0]);
    while let Some(i) = ready.pop_first() {
        place[i] = order.len();
        order.push(i);
        for &p in steps[i].premises() {
            uses[p] -= 1;
            if uses[p] == 0 {
                ready.insert(p);
            }
        }
    }
    let mut steps: Vec<Option<RawStep>> = steps.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|i| {
            let mut step = steps[i].take().expect("every step has one place");
            if let RawKind::Rule { premises, .. } = &mut step.kind {
                premises.iter_mut().for_each(|p| *p = place[*p]);
            }
            step
        })
        .collect()
}

/// A derivation of `tuple` (a fact of `rel` in `store`) down to snapshot facts and program
/// facts, each fact explained once: for a derived fact, the first rule (in program order) with
/// an instance that derives it, and among its instances the one whose bindings are smallest in
/// the order of terms. In a recursive stratum only instances whose premises in the stratum have
/// a lower rank than the fact qualify, which makes the derivation well-founded. Every step comes
/// before the steps of its premises. `dict` is a scratch copy of the store's dictionary (rules may
/// compute values).
pub(crate) fn explain(
    prog: &Program,
    store: &Store,
    dict: &mut Dict,
    rel: RelId,
    tuple: Vec<Id>,
) -> Result<Vec<RawStep>> {
    let mut steps = vec![RawStep {
        rel,
        tuple: tuple.clone(),
        kind: RawKind::Snapshot,
    }];
    let mut memo: BTreeMap<(RelId, Vec<Id>), usize> = BTreeMap::new();
    memo.insert((rel, tuple), 0);
    let mut queue = VecDeque::from([0usize]);
    let mut counters = Counters::default();
    let limits = Limits {
        max_facts: u64::MAX,
        max_work: u64::MAX,
        forecast: None,
    };
    while let Some(i) = queue.pop_front() {
        let (rel, tuple) = (steps[i].rel, steps[i].tuple.clone());
        if !matches!(prog.rels[rel].kind, RelKind::Defined) {
            continue;
        }
        if let Some((_, clause)) = prog.facts[rel].iter().find(|(v, _)| *v == tuple) {
            steps[i].kind = RawKind::Fact(*clause);
            continue;
        }
        let stratum = &prog.strata[prog.rels[rel].stratum.expect("defined relations")];
        let in_s: Vec<bool> = (0..prog.rels.len())
            .map(|r| stratum.rels.contains(&r))
            .collect();
        let ranks = match (stratum.kind, store.rels[rel].facts.get(&tuple)) {
            (StratumKind::Recursive, Some(r)) => Some((&in_s[..], *r)),
            _ => None,
        };
        let mut chosen = None;
        for &ri in &stratum.rules {
            let rule = &prog.rules[ri];
            if rule.head != rel {
                continue;
            }
            let mut b = vec![0; rule.nvars];
            if !bind(&rule.bound.bind, &tuple, &mut b) {
                continue;
            }
            let mut ctx = Ctx {
                prog,
                old: &store.rels,
                new: &store.rels,
                dict,
                c: &mut counters,
                limits,
                split: Split::New,
                ranks,
                ticker: Ticker::new(),
                trace: None,
            };
            let mut best: Option<Vec<Id>> = None;
            let run = ctx.run(&rule.bound.steps, 0, &mut b, &mut |dict, b| {
                let better = match &best {
                    None => true,
                    Some(cur) => {
                        let mut o = Ordering::Equal;
                        for (x, y) in b.iter().zip(cur) {
                            o = dict.term(*x).cmp(dict.term(*y));
                            if o != Ordering::Equal {
                                break;
                            }
                        }
                        o == Ordering::Less
                    }
                };
                if better {
                    best = Some(b.to_vec());
                }
                Ok(true)
            });
            match run {
                Ok(_) => {}
                Err(Stop::Fail(e)) => return Err(e),
                Err(Stop::Full) => return Err(too_many_values()),
                Err(Stop::Rebuild(_)) => unreachable!("an explanation is no update"),
            }
            if let Some(b) = best {
                chosen = Some((ri, b));
                break;
            }
        }
        let Some((ri, bindings)) = chosen else {
            return Err(Error::Algorithm(
                "Datalog internal error: a stored fact has no derivation".into(),
            ));
        };
        let rule = &prog.rules[ri];
        let mut premises = Vec::new();
        for lit in &rule.lits {
            if let Lit::Pos { rel: pr, args } = lit {
                let t = head_tuple(args, &bindings);
                let next = steps.len();
                let idx = *memo.entry((*pr, t.clone())).or_insert(next);
                if idx == next {
                    steps.push(RawStep {
                        rel: *pr,
                        tuple: t,
                        kind: RawKind::Snapshot,
                    });
                    queue.push_back(idx);
                }
                premises.push(idx);
            }
        }
        steps[i].kind = RawKind::Rule {
            rule: ri,
            bindings,
            premises,
        };
    }
    Ok(premises_last(steps))
}
