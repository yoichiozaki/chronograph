//! Datalog: an independent naive evaluator as the oracle for random programs (recursion,
//! negation, aggregates) along random version histories (insertions, deletions, attribute
//! changes, branches), checked at every step for fresh evaluations, incremental updates under
//! both policies, jumps from the root and the validity of explanations; then transitive
//! closure, same-generation and reachability against other oracles, the RDF view of a
//! multigraph with an OWL 2 RL-like rule set, errors, limits, policies and sharing.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use chronograph_core::datalog::{
    Datalog, DatalogOptions, DatalogPlan, Step, StepKind, Term, datalog_explain,
};
use chronograph_core::{
    BigInt, Error, Graph, Snapshot, UpdateMode, UpdatePolicy, Value, algorithms, merge,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

use common::small_stack;

// ---------------------------------------------------------------------------------------------
// The oracle: programs as data, rendered to text for the engine and evaluated naively here.

#[derive(Clone, Debug, PartialEq)]
enum A {
    V(String),
    C(Term),
    W,
}

#[derive(Clone, Debug)]
enum E {
    V(String),
    C(Term),
    Add(Box<E>, Box<E>),
    Mul(Box<E>, Box<E>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Agg {
    Count,
    Sum,
    Min,
    Max,
}

#[derive(Clone, Debug)]
enum L {
    Pos(String, Vec<A>),
    Neg(String, Vec<A>),
    Cmp(E, Op, E),
    Agg(String, Agg, Option<E>, Vec<L>),
}

#[derive(Clone, Debug)]
struct Clause {
    head: (String, Vec<A>),
    body: Vec<L>,
}

#[derive(Clone, Debug, Default)]
struct Prog {
    clauses: Vec<Clause>,
    /// Clause indices per stratum, lowest first.
    strata: Vec<Vec<usize>>,
    /// Defined relations and arities.
    defined: BTreeMap<String, usize>,
}

fn render_arg(a: &A) -> String {
    match a {
        A::V(x) => x.clone(),
        A::C(t) => t.to_string(),
        A::W => "_".into(),
    }
}

fn render_expr(e: &E) -> String {
    match e {
        E::V(x) => x.clone(),
        E::C(t) => t.to_string(),
        E::Add(a, b) => format!("({} + {})", render_expr(a), render_expr(b)),
        E::Mul(a, b) => format!("({} * {})", render_expr(a), render_expr(b)),
    }
}

fn render_atom(r: &str, args: &[A]) -> String {
    if args.is_empty() {
        return r.to_string();
    }
    let args: Vec<String> = args.iter().map(render_arg).collect();
    format!("{r}({})", args.join(", "))
}

fn render_lit(l: &L) -> String {
    match l {
        L::Pos(r, args) => render_atom(r, args),
        L::Neg(r, args) => format!("!{}", render_atom(r, args)),
        L::Cmp(a, op, b) => {
            let op = match op {
                Op::Eq => "=",
                Op::Ne => "!=",
                Op::Lt => "<",
                Op::Ge => ">=",
            };
            format!("{} {op} {}", render_expr(a), render_expr(b))
        }
        L::Agg(var, f, e, body) => {
            let f = match f {
                Agg::Count => "count".to_string(),
                Agg::Sum => format!("sum {}", render_expr(e.as_ref().unwrap())),
                Agg::Min => format!("min {}", render_expr(e.as_ref().unwrap())),
                Agg::Max => format!("max {}", render_expr(e.as_ref().unwrap())),
            };
            let body: Vec<String> = body.iter().map(render_lit).collect();
            format!("{var} = {f} : {{ {} }}", body.join(", "))
        }
    }
}

fn render(p: &Prog) -> String {
    let mut out = String::new();
    for c in &p.clauses {
        let head = render_atom(&c.head.0, &c.head.1);
        if c.body.is_empty() {
            let _ = writeln!(out, "{head}.");
        } else {
            let body: Vec<String> = c.body.iter().map(render_lit).collect();
            let _ = writeln!(out, "{head} :- {}.", body.join(", "));
        }
    }
    out
}

type Db = BTreeMap<String, BTreeSet<Vec<Term>>>;
type Env = BTreeMap<String, Term>;

fn key(r: &str, arity: usize) -> String {
    format!("{r}/{arity}")
}

/// The snapshot relations, through the public snapshot API.
fn snapshot_db(s: &Snapshot) -> Db {
    let mut db = Db::new();
    let mut add = |r: &str, t: Vec<Term>| {
        db.entry(key(r, t.len())).or_default().insert(t);
    };
    for n in s.nodes() {
        add("node", vec![Term::from(n.clone())]);
        let attrs = s.node_attrs(&n).unwrap();
        for (k, v) in attrs.iter() {
            add(
                "attr",
                vec![
                    Term::from(n.clone()),
                    Term::from(k.clone()),
                    Term::from_value(v).unwrap(),
                ],
            );
        }
        let mut labels = BTreeSet::new();
        if let Some(Value::Str(l)) = attrs.get("label") {
            labels.insert(l.clone());
        }
        if let Some(Value::List(items)) = attrs.get("labels") {
            for item in items.iter() {
                if let Value::Str(l) = item {
                    labels.insert(l.clone());
                }
            }
        }
        for l in labels {
            add("label", vec![Term::from(n.clone()), Term::from(l)]);
        }
    }
    let both = |u: &Arc<str>, v: &Arc<str>| {
        let (u, v) = (Term::from(u.clone()), Term::from(v.clone()));
        if s.is_directed() || u == v {
            vec![[u, v]]
        } else {
            vec![[u.clone(), v.clone()], [v, u]]
        }
    };
    for (u, v, w) in s.edges() {
        for [a, b] in both(&u, &v) {
            add("edge", vec![a.clone(), b.clone()]);
            add("edge", vec![a.clone(), b.clone(), Term::from(w)]);
            for (k, x) in s.edge_attrs(&u, &v).unwrap().iter() {
                let (k, x) = (Term::from(k.clone()), Term::from_value(x).unwrap());
                add("eattr", vec![a.clone(), b.clone(), k, x]);
            }
        }
    }
    if s.is_multigraph() {
        for e in s.parallel_edges().unwrap() {
            let k = Term::from(e.key.clone());
            for [a, b] in both(&e.u, &e.v) {
                add("pedge", vec![a.clone(), b.clone(), k.clone()]);
                let w = Term::from(e.weight);
                add("pedge", vec![a.clone(), b.clone(), k.clone(), w]);
                add("triple", vec![a.clone(), k.clone(), b.clone()]);
                let named = e.key.split_once(' ').filter(|(_, name)| !name.is_empty());
                let (p, name) = named.unwrap_or((&*e.key, ""));
                add("quad", vec![a.clone(), p.into(), b.clone(), name.into()]);
                for (name, x) in e.attrs.iter() {
                    let (name, x) = (Term::from(name.clone()), Term::from_value(x).unwrap());
                    add("pattr", vec![a.clone(), b.clone(), k.clone(), name, x]);
                }
            }
        }
    }
    db
}

fn eval_expr(e: &E, env: &Env) -> Option<Term> {
    match e {
        E::V(x) => env.get(x).cloned(),
        E::C(t) => Some(t.clone()),
        E::Add(a, b) => match (eval_expr(a, env)?, eval_expr(b, env)?) {
            (Term::Int(x), Term::Int(y)) => x.checked_add(y).map(Term::Int),
            _ => None,
        },
        E::Mul(a, b) => match (eval_expr(a, env)?, eval_expr(b, env)?) {
            (Term::Int(x), Term::Int(y)) => x.checked_mul(y).map(Term::Int),
            _ => None,
        },
    }
}

fn holds(op: Op, a: &Term, b: &Term) -> bool {
    match op {
        Op::Eq => a == b,
        Op::Ne => a != b,
        _ => {
            let ord = match (a, b) {
                (Term::Int(x), Term::Int(y)) => x.cmp(y),
                (Term::Str(x), Term::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
                _ => return false,
            };
            match op {
                Op::Lt => ord.is_lt(),
                _ => ord.is_ge(),
            }
        }
    }
}

fn matches(args: &[A], t: &[Term], env: &mut Env) -> bool {
    for (a, v) in args.iter().zip(t) {
        match a {
            A::W => {}
            A::C(c) => {
                if c != v {
                    return false;
                }
            }
            A::V(x) => match env.get(x) {
                Some(bound) if bound != v => return false,
                Some(_) => {}
                None => {
                    env.insert(x.clone(), v.clone());
                }
            },
        }
    }
    true
}

fn tuples<'a>(db: &'a Db, r: &str, arity: usize) -> impl Iterator<Item = &'a Vec<Term>> {
    db.get(&key(r, arity)).into_iter().flatten()
}

/// Wildcards of positive atoms become distinct hidden variables, so that matches differing
/// only there are different assignments (what aggregates count).
fn name_wildcards(body: &[L], next: &mut usize) -> Vec<L> {
    body.iter()
        .map(|l| match l {
            L::Pos(r, args) => L::Pos(
                r.clone(),
                args.iter()
                    .map(|a| match a {
                        A::W => {
                            *next += 1;
                            A::V(format!("_w{next}"))
                        }
                        other => other.clone(),
                    })
                    .collect(),
            ),
            L::Agg(v, f, e, inner) => L::Agg(v.clone(), *f, e.clone(), name_wildcards(inner, next)),
            other => other.clone(),
        })
        .collect()
}

fn aggregate(db: &Db, f: Agg, e: &Option<E>, body: &[L], env: &Env) -> Option<Term> {
    let mut assignments: BTreeSet<Vec<(String, Term)>> = BTreeSet::new();
    solve(db, body, 0, &mut env.clone(), &mut |m| {
        assignments.insert(m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    });
    match f {
        Agg::Count => Some(Term::Int(assignments.len() as i128)),
        Agg::Sum => {
            let mut s = BigInt::zero();
            for a in &assignments {
                let m: Env = a.iter().cloned().collect();
                match eval_expr(e.as_ref().unwrap(), &m)? {
                    Term::Int(x) => s = &s + &BigInt::from(x),
                    _ => return None,
                }
            }
            s.to_i128().map(Term::Int)
        }
        Agg::Min | Agg::Max => {
            let mut vals = Vec::new();
            for a in &assignments {
                let m: Env = a.iter().cloned().collect();
                vals.push(eval_expr(e.as_ref().unwrap(), &m)?);
            }
            if f == Agg::Min {
                vals.into_iter().min()
            } else {
                vals.into_iter().max()
            }
        }
    }
}

/// Every assignment satisfying `body[i..]` (written order) extending `env`.
fn solve(db: &Db, body: &[L], i: usize, env: &mut Env, out: &mut dyn FnMut(&Env)) {
    let Some(lit) = body.get(i) else {
        out(env);
        return;
    };
    match lit {
        L::Pos(r, args) => {
            for t in tuples(db, r, args.len()) {
                let mut e = env.clone();
                if matches(args, t, &mut e) {
                    solve(db, body, i + 1, &mut e, out);
                }
            }
        }
        L::Neg(r, args) => {
            let blocked = tuples(db, r, args.len()).any(|t| {
                let mut e = env.clone();
                let before = e.len();
                matches(args, t, &mut e) && e.len() == before
            });
            if !blocked {
                solve(db, body, i + 1, env, out);
            }
        }
        L::Cmp(a, op, b) => {
            if let (Op::Eq, E::V(x)) = (op, a)
                && !env.contains_key(x)
            {
                if let Some(v) = eval_expr(b, env) {
                    let mut e = env.clone();
                    e.insert(x.clone(), v);
                    solve(db, body, i + 1, &mut e, out);
                }
                return;
            }
            if let (Some(x), Some(y)) = (eval_expr(a, env), eval_expr(b, env))
                && holds(*op, &x, &y)
            {
                solve(db, body, i + 1, env, out);
            }
        }
        L::Agg(var, f, e, inner) => {
            if let Some(v) = aggregate(db, *f, e, inner, env) {
                match env.get(var) {
                    Some(bound) if *bound != v => {}
                    Some(_) => solve(db, body, i + 1, env, out),
                    None => {
                        let mut en = env.clone();
                        en.insert(var.clone(), v);
                        solve(db, body, i + 1, &mut en, out);
                    }
                }
            }
        }
    }
}

fn instantiate(args: &[A], env: &Env) -> Vec<Term> {
    args.iter()
        .map(|a| match a {
            A::V(x) => env[x].clone(),
            A::C(c) => c.clone(),
            A::W => panic!("wildcard in a head"),
        })
        .collect()
}

/// The least fixpoint, stratum by stratum, by naive iteration.
fn oracle(p: &Prog, s: &Snapshot) -> Db {
    let mut db = snapshot_db(s);
    for (r, arity) in &p.defined {
        db.entry(key(r, *arity)).or_default();
    }
    for stratum in &p.strata {
        loop {
            let mut changed = false;
            for &ci in stratum {
                let c = &p.clauses[ci];
                let body = name_wildcards(&c.body, &mut 0);
                let mut heads = Vec::new();
                solve(&db, &body, 0, &mut Env::new(), &mut |env| {
                    heads.push(instantiate(&c.head.1, env));
                });
                let set = db.get_mut(&key(&c.head.0, c.head.1.len())).unwrap();
                for h in heads {
                    changed |= set.insert(h);
                }
            }
            if !changed {
                break;
            }
        }
    }
    db
}

/// How many facts of the snapshot relations the program reads differ between two versions.
fn changed_inputs(p: &Prog, old: &Db, new: &Db) -> u64 {
    fn reads(body: &[L], out: &mut BTreeSet<String>) {
        for lit in body {
            match lit {
                L::Pos(r, args) | L::Neg(r, args) => {
                    out.insert(key(r, args.len()));
                }
                L::Agg(_, _, _, inner) => reads(inner, out),
                L::Cmp(..) => {}
            }
        }
    }
    let mut relations = BTreeSet::new();
    p.clauses
        .iter()
        .for_each(|c| reads(&c.body, &mut relations));
    let facts = |db: &Db, r: &String| db.get(r).cloned().unwrap_or_default();
    relations
        .iter()
        .map(|r| facts(old, r).symmetric_difference(&facts(new, r)).count() as u64)
        .sum()
}

// ---------------------------------------------------------------------------------------------
// Random programs.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn v(x: &str) -> A {
    A::V(x.into())
}
fn ev(x: &str) -> E {
    E::V(x.into())
}
fn ei(x: i64) -> E {
    E::C(Term::from(x))
}
fn pos(r: &str, args: Vec<A>) -> L {
    L::Pos(r.into(), args)
}
fn rule(head: &str, args: Vec<A>, body: Vec<L>) -> Clause {
    Clause {
        head: (head.into(), args),
        body,
    }
}

/// A random stratified program over `node`, `edge/2`, `edge/3`, `attr` and `label`: up to five
/// defined relations in up to four strata, with linear and non-linear recursion, mutual
/// recursion, negation and aggregates over lower strata, comparisons, arithmetic and facts.
fn random_program(seed: u64) -> Prog {
    let mut rng = Rng(seed | 1);
    let mut p = Prog::default();
    // (name, arity, stratum)
    let mut rels: Vec<(String, usize, usize)> = Vec::new();
    let strata = 2 + rng.below(3);
    for s in 0..strata {
        let members = if rng.chance(25) { 2 } else { 1 };
        let mut clauses = Vec::new();
        let first = rels.len();
        for m in 0..members {
            let arity = if rng.chance(60) { 2 } else { 1 };
            rels.push((format!("r{s}{m}"), arity, s));
            p.defined.insert(format!("r{s}{m}"), arity);
        }
        let lower: Vec<(String, usize)> = rels[..first]
            .iter()
            .map(|(n, a, _)| (n.clone(), *a))
            .collect();
        let mine: Vec<(String, usize)> = rels[first..]
            .iter()
            .map(|(n, a, _)| (n.clone(), *a))
            .collect();
        let pick = |rng: &mut Rng, from: &[(String, usize)], arity: usize| -> Option<String> {
            let c: Vec<&String> = from.iter().filter(|r| r.1 == arity).map(|r| &r.0).collect();
            (!c.is_empty()).then(|| c[rng.below(c.len())].clone())
        };
        for (name, arity) in &mine {
            let rules = 1 + rng.below(3);
            let mut has_base = false;
            for k in 0..rules + 1 {
                // The last clause guarantees a non-recursive base when none was made.
                if k == rules && has_base {
                    break;
                }
                let base_only = k == rules;
                let c = if *arity == 2 {
                    gen2(&mut rng, name, &lower, &mine, base_only, &pick)
                } else {
                    gen1(&mut rng, name, &lower, &mine, base_only, &pick)
                };
                let recursive = c
                    .body
                    .iter()
                    .any(|l| matches!(l, L::Pos(r, _) if mine.iter().any(|m| m.0 == *r)));
                has_base |= !recursive;
                clauses.push(p.clauses.len());
                p.clauses.push(c);
            }
            if rng.chance(20) {
                let head = if *arity == 2 {
                    vec![A::C(Term::from("n0")), A::C(Term::from("n1"))]
                } else {
                    vec![A::C(Term::from("n2"))]
                };
                clauses.push(p.clauses.len());
                p.clauses.push(rule(name, head, Vec::new()));
            }
        }
        p.strata.push(clauses);
    }
    p
}

type Pick<'a> = dyn Fn(&mut Rng, &[(String, usize)], usize) -> Option<String> + 'a;

fn gen2(
    rng: &mut Rng,
    name: &str,
    lower: &[(String, usize)],
    mine: &[(String, usize)],
    base_only: bool,
    pick: &Pick<'_>,
) -> Clause {
    let xy = || vec![v("X"), v("Y")];
    let choice = if base_only {
        rng.below(6)
    } else {
        rng.below(13)
    };
    match choice {
        0 => rule(name, xy(), vec![pos("edge", xy())]),
        1 => rule(
            name,
            xy(),
            vec![
                pos("edge", vec![v("X"), v("Y"), v("W")]),
                L::Cmp(ev("W"), Op::Ge, ei(2)),
            ],
        ),
        2 => rule(name, xy(), vec![pos("edge", vec![v("Y"), v("X")])]),
        3 => rule(
            name,
            vec![v("X"), v("N")],
            vec![
                pos("attr", vec![v("X"), A::C(Term::from("k")), v("V")]),
                L::Cmp(
                    ev("N"),
                    Op::Eq,
                    E::Add(
                        Box::new(E::Mul(Box::new(ev("V")), Box::new(ei(2)))),
                        Box::new(ei(1)),
                    ),
                ),
            ],
        ),
        4 => {
            let agg = rng.below(7);
            let (f, e, body) = match agg {
                0 => (Agg::Count, None, vec![pos("edge", vec![v("X"), A::W])]),
                // An aggregated expression that starts with a parenthesis.
                1 => (
                    Agg::Sum,
                    Some(E::Mul(
                        Box::new(E::Add(Box::new(ev("W")), Box::new(ei(1)))),
                        Box::new(ei(2)),
                    )),
                    vec![pos("edge", vec![v("X"), A::W, v("W")])],
                ),
                2 => (
                    Agg::Min,
                    Some(ev("W")),
                    vec![pos("edge", vec![A::W, v("X"), v("W")])],
                ),
                // Joins and negation inside an aggregate's body.
                3 => (
                    Agg::Count,
                    None,
                    vec![
                        pos("edge", vec![v("X"), v("Y")]),
                        pos("edge", vec![v("Y"), A::W]),
                    ],
                ),
                4 => (
                    Agg::Sum,
                    Some(ev("W")),
                    vec![
                        pos("edge", vec![v("X"), v("Y"), v("W")]),
                        L::Neg("label".into(), vec![v("Y"), A::W]),
                    ],
                ),
                5 => match pick(rng, lower, 1) {
                    Some(r) => (
                        Agg::Max,
                        Some(ev("W")),
                        vec![
                            pos("edge", vec![v("X"), v("Y"), v("W")]),
                            pos(&r, vec![v("Y")]),
                        ],
                    ),
                    None => (
                        Agg::Count,
                        None,
                        vec![
                            pos("edge", vec![v("X"), v("Y")]),
                            pos("label", vec![v("Y"), A::W]),
                        ],
                    ),
                },
                _ => match pick(rng, lower, 2) {
                    Some(r) => (Agg::Max, Some(ev("Z")), vec![pos(&r, vec![v("X"), v("Z")])]),
                    None => (Agg::Count, None, vec![pos("label", vec![v("X"), A::W])]),
                },
            };
            rule(
                name,
                vec![v("X"), v("N")],
                vec![pos("node", vec![v("X")]), L::Agg("N".into(), f, e, body)],
            )
        }
        5 => match pick(rng, lower, 2) {
            Some(r) => rule(
                name,
                xy(),
                vec![pos(&r, xy()), L::Neg("edge".into(), vec![v("Y"), v("X")])],
            ),
            None => rule(name, xy(), vec![pos("label", xy())]),
        },
        6 => match pick(rng, lower, 1) {
            Some(r) => rule(name, xy(), vec![pos("edge", xy()), L::Neg(r, vec![v("Y")])]),
            None => rule(
                name,
                xy(),
                vec![pos("edge", xy()), L::Cmp(ev("X"), Op::Lt, ev("Y"))],
            ),
        },
        7 => match pick(rng, lower, 2) {
            Some(r) => rule(
                name,
                xy(),
                vec![pos("edge", xy()), L::Neg(r, vec![v("X"), A::W])],
            ),
            None => rule(
                name,
                xy(),
                vec![pos("edge", xy()), L::Cmp(ev("X"), Op::Ne, ev("Y"))],
            ),
        },
        8 => rule(
            name,
            vec![v("X"), v("Z")],
            vec![pos(name, xy()), pos("edge", vec![v("Y"), v("Z")])],
        ),
        9 => rule(
            name,
            vec![v("X"), v("Z")],
            vec![pos(name, xy()), pos(name, vec![v("Y"), v("Z")])],
        ),
        10 => rule(
            name,
            vec![v("X"), v("Z")],
            vec![
                pos("edge", xy()),
                pos(name, vec![v("Y"), v("Z")]),
                L::Cmp(ev("X"), Op::Ne, ev("Z")),
            ],
        ),
        11 => {
            // Same generation through a sibling relation of the stratum, if any.
            let other = mine
                .iter()
                .find(|m| m.0 != name && m.1 == 1)
                .map(|m| m.0.clone());
            match other {
                Some(o) => rule(name, xy(), vec![pos(&o, vec![v("X")]), pos("edge", xy())]),
                None => rule(
                    name,
                    xy(),
                    vec![
                        pos("edge", vec![v("A"), v("X")]),
                        pos(name, vec![v("A"), v("B")]),
                        pos("edge", vec![v("B"), v("Y")]),
                    ],
                ),
            }
        }
        _ => rule(
            name,
            xy(),
            vec![
                pos("edge", vec![v("P"), v("X")]),
                pos("edge", vec![v("P"), v("Y")]),
                L::Cmp(ev("X"), Op::Ne, ev("Y")),
            ],
        ),
    }
}

fn gen1(
    rng: &mut Rng,
    name: &str,
    lower: &[(String, usize)],
    mine: &[(String, usize)],
    base_only: bool,
    pick: &Pick<'_>,
) -> Clause {
    let x = || vec![v("X")];
    let choice = if base_only {
        rng.below(6)
    } else {
        rng.below(10)
    };
    match choice {
        0 => rule(name, x(), vec![pos("edge", vec![v("X"), A::W])]),
        1 => rule(
            name,
            x(),
            vec![pos("label", vec![v("X"), A::C(Term::from("A"))])],
        ),
        2 => rule(
            name,
            x(),
            vec![
                pos("attr", vec![v("X"), A::C(Term::from("k")), v("V")]),
                L::Cmp(ev("V"), Op::Ge, ei(2)),
            ],
        ),
        3 => match pick(rng, lower, 2) {
            Some(r) => rule(
                name,
                x(),
                vec![pos("node", x()), L::Neg(r, vec![v("X"), A::W])],
            ),
            None => rule(
                name,
                x(),
                vec![pos("node", x()), L::Neg("edge".into(), vec![A::W, v("X")])],
            ),
        },
        4 => match pick(rng, lower, 1) {
            Some(r) => rule(name, x(), vec![pos("node", x()), L::Neg(r, x())]),
            None => rule(name, x(), vec![pos("edge", vec![A::W, v("X")])]),
        },
        5 => rule(
            name,
            x(),
            vec![
                pos("node", x()),
                L::Agg(
                    "N".into(),
                    Agg::Count,
                    None,
                    match pick(rng, lower, 1) {
                        Some(r) => vec![pos("edge", vec![v("Y"), v("X")]), L::Neg(r, vec![v("Y")])],
                        None => vec![pos("edge", vec![A::W, v("X")])],
                    },
                ),
                L::Cmp(ev("N"), Op::Ge, ei(2)),
            ],
        ),
        6 => rule(
            name,
            x(),
            vec![pos(name, vec![v("Y")]), pos("edge", vec![v("Y"), v("X")])],
        ),
        7 => {
            let other = mine.iter().find(|m| m.0 != name).cloned();
            match other {
                Some((o, 1)) => rule(
                    name,
                    x(),
                    vec![pos(&o, vec![v("Y")]), pos("edge", vec![v("X"), v("Y")])],
                ),
                Some((o, _)) => rule(name, x(), vec![pos(&o, vec![v("X"), A::W])]),
                None => rule(
                    name,
                    x(),
                    vec![pos(name, vec![v("Y")]), pos("edge", vec![v("X"), v("Y")])],
                ),
            }
        }
        8 => match pick(rng, lower, 2) {
            Some(r) => rule(
                name,
                x(),
                vec![
                    pos(&r, vec![v("X"), v("N")]),
                    L::Cmp(ev("N"), Op::Ge, ei(3)),
                ],
            ),
            None => rule(name, x(), vec![pos("node", x())]),
        },
        _ => rule(
            name,
            x(),
            vec![
                pos(name, vec![v("Y")]),
                pos("edge", vec![v("Y"), v("X"), v("W")]),
                L::Cmp(ev("W"), Op::Lt, ei(4)),
            ],
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// Checks.

fn relations(d: &Datalog, p: &Prog) -> BTreeMap<String, Vec<Vec<Term>>> {
    p.defined
        .keys()
        .map(|r| (r.clone(), d.relation(r).unwrap()))
        .collect()
}

fn expected(db: &Db, p: &Prog) -> BTreeMap<String, Vec<Vec<Term>>> {
    p.defined
        .iter()
        .map(|(r, a)| (r.clone(), db[&key(r, *a)].iter().cloned().collect()))
        .collect()
}

/// Reads by patterns against the filtered whole relation: values of a fact that holds, values from
/// anywhere in the program's results, one that no fact has, and gaps in every place.
fn check_patterns(
    d: &Datalog,
    want: &BTreeMap<String, Vec<Vec<Term>>>,
    rng: &mut Rng,
) -> Result<(), String> {
    let mut values: Vec<&Term> = want.values().flatten().flatten().collect();
    let unknown = Term::from("no such value");
    values.push(&unknown);
    for (name, arity) in d.relations() {
        let facts = &want[&*name];
        for _ in 0..4 {
            let fact = (!facts.is_empty()).then(|| &facts[rng.below(facts.len())]);
            let pattern: Vec<Option<Term>> = (0..arity)
                .map(|i| match fact {
                    _ if rng.chance(40) => None,
                    Some(fact) if rng.chance(80) => Some(fact[i].clone()),
                    _ => Some(values[rng.below(values.len())].clone()),
                })
                .collect();
            let agrees = |t: &&Vec<Term>| {
                let mut columns = pattern.iter().zip(*t);
                columns.all(|(p, x)| p.as_ref().is_none_or(|p| p == x))
            };
            let want: Vec<Vec<Term>> = facts.iter().filter(agrees).cloned().collect();
            let got = d.relation_matching(&name, &pattern).unwrap();
            let count = d.count_matching(&name, &pattern).unwrap();
            if got != want || count != want.len() {
                return Err(format!(
                    "{name} {pattern:?}: {count} facts {got:?} instead of {want:?}"
                ));
            }
        }
    }
    Ok(())
}

/// Every step is a fact that holds, listed once; every rule step is an instance of its clause
/// whose premises, all listed after it, are the facts of the body's positive atoms, whose negated
/// atoms are absent and whose comparisons and aggregates hold.
fn check_explanation(p: &Prog, db: &Db, steps: &[Step]) -> Result<(), String> {
    let snapshot_rels = ["node", "edge", "attr", "label", "quad"];
    let mut facts = BTreeSet::new();
    for (i, st) in steps.iter().enumerate() {
        if !facts.insert((&*st.relation, &st.tuple)) {
            return Err(format!("step {i} repeats a fact"));
        }
        let k = key(&st.relation, st.tuple.len());
        if !db.get(&k).is_some_and(|s| s.contains(&st.tuple)) {
            return Err(format!("step {i} ({k} {:?}) does not hold", st.tuple));
        }
        match &st.kind {
            StepKind::Snapshot => {
                if !snapshot_rels.contains(&&*st.relation) {
                    return Err(format!(
                        "step {i}: {} is not a snapshot relation",
                        st.relation
                    ));
                }
            }
            StepKind::Fact { clause } => {
                let c = &p.clauses[*clause];
                if !c.body.is_empty() || instantiate(&c.head.1, &Env::new()) != st.tuple {
                    return Err(format!("step {i}: clause {clause} is not this fact"));
                }
            }
            StepKind::Rule {
                clause,
                bindings,
                premises,
            } => {
                let c = &p.clauses[*clause];
                let env: Env = bindings
                    .iter()
                    .map(|(n, t)| (n.to_string(), t.clone()))
                    .collect();
                if c.head.0 != *st.relation || instantiate(&c.head.1, &env) != st.tuple {
                    return Err(format!(
                        "step {i}: the head of clause {clause} is not the fact"
                    ));
                }
                let mut k = 0;
                for lit in &c.body {
                    match lit {
                        L::Pos(r, args) => {
                            let Some(&pi) = premises.get(k) else {
                                return Err(format!("step {i}: missing premise"));
                            };
                            k += 1;
                            if pi <= i {
                                return Err(format!(
                                    "step {i}: premise {pi} is not listed after it"
                                ));
                            }
                            let prem = &steps[pi];
                            let mut e = env.clone();
                            if prem.relation.as_ref() != r
                                || prem.tuple.len() != args.len()
                                || !matches(args, &prem.tuple, &mut e)
                                || e.len() != env.len()
                            {
                                return Err(format!("step {i}: premise {pi} is not {r}{args:?}"));
                            }
                        }
                        L::Neg(r, args) => {
                            let present = tuples(db, r, args.len()).any(|t| {
                                let mut e = env.clone();
                                matches(args, t, &mut e) && e.len() == env.len()
                            });
                            if present {
                                return Err(format!("step {i}: negated {r} holds"));
                            }
                        }
                        L::Cmp(a, op, b) => {
                            let ok = match (eval_expr(a, &env), eval_expr(b, &env)) {
                                (Some(x), Some(y)) => holds(*op, &x, &y),
                                _ => false,
                            };
                            if !ok {
                                return Err(format!("step {i}: a comparison fails"));
                            }
                        }
                        L::Agg(var, f, e, inner) => {
                            let inner = name_wildcards(inner, &mut 0);
                            if aggregate(db, *f, e, &inner, &env).as_ref() != env.get(var) {
                                return Err(format!("step {i}: aggregate {var} is wrong"));
                            }
                        }
                    }
                }
                if k != premises.len() {
                    return Err(format!("step {i}: extra premises"));
                }
            }
            other => return Err(format!("unexpected step kind {other:?}")),
        }
    }
    Ok(())
}

fn check_explanations(d: &Datalog, p: &Prog, db: &Db, rng: &mut Rng) -> Result<(), String> {
    for r in p.defined.keys() {
        let facts = d.relation(r).unwrap();
        if facts.is_empty() {
            continue;
        }
        for _ in 0..2 {
            let f = &facts[rng.below(facts.len())];
            let steps = d
                .explain(r, f)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("no explanation for {r}{f:?}"))?;
            if steps[0].relation.as_ref() != r || steps[0].tuple != *f {
                return Err("the first step is not the fact".into());
            }
            check_explanation(p, db, &steps).map_err(|e| format!("{r}{f:?}: {e}"))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Random version histories.

#[derive(Clone, Debug)]
enum Edit {
    AddNode(u8),
    RemoveNode(u8),
    AddEdge(u8, u8, u8),
    RemoveEdge(u8, u8),
    SetWeight(u8, u8, u8),
    SetAttr(u8, i8),
    RemoveAttr(u8),
    SetLabel(u8, u8),
    Commit,
    Branch(u8),
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        1 => (0u8..8).prop_map(Edit::AddNode),
        1 => (0u8..8).prop_map(Edit::RemoveNode),
        4 => (0u8..8, 0u8..8, 1u8..6).prop_map(|(a, b, w)| Edit::AddEdge(a, b, w)),
        3 => (0u8..8, 0u8..8).prop_map(|(a, b)| Edit::RemoveEdge(a, b)),
        1 => (0u8..8, 0u8..8, 1u8..6).prop_map(|(a, b, w)| Edit::SetWeight(a, b, w)),
        1 => (0u8..8, -2i8..5).prop_map(|(a, k)| Edit::SetAttr(a, k)),
        1 => (0u8..8).prop_map(Edit::RemoveAttr),
        1 => (0u8..8, 0u8..3).prop_map(|(a, l)| Edit::SetLabel(a, l)),
        3 => Just(Edit::Commit),
        1 => (0u8..32).prop_map(Edit::Branch),
    ]
}

fn node(i: u8) -> String {
    format!("n{i}")
}

fn apply(g: &mut Graph, e: &Edit) {
    let _ = match e {
        Edit::AddNode(a) => g.add_node(&node(*a)),
        Edit::RemoveNode(a) => g.remove_node(&node(*a)),
        Edit::AddEdge(a, b, w) => g.add_edge(&node(*a), &node(*b), u64::from(*w)),
        Edit::RemoveEdge(a, b) => g.remove_edge(&node(*a), &node(*b)),
        Edit::SetWeight(a, b, w) => g.set_weight(&node(*a), &node(*b), u64::from(*w)),
        Edit::SetAttr(a, k) => g.set_node_attr(&node(*a), "k", i64::from(*k)),
        Edit::RemoveAttr(a) => g.remove_node_attr(&node(*a), "k"),
        Edit::SetLabel(a, l) => {
            let labels = ["A", "B", "C"];
            if *l == 2 {
                g.set_node_attr(
                    &node(*a),
                    "labels",
                    Value::List(vec![Value::from("A"), Value::from("C")].into()),
                )
            } else {
                g.set_node_attr(&node(*a), "label", labels[*l as usize])
            }
        }
        Edit::Commit | Edit::Branch(_) => Ok(()),
    };
}

#[derive(Default)]
struct Tally {
    histories: u64,
    versions: u64,
    dynamic_incremental: u64,
    dynamic_rebuilds: u64,
    conservative_incremental: u64,
    conservative_rebuilds: u64,
    overdeleted: u64,
    rederived: u64,
    explanations: u64,
    changes: u64,
}

thread_local! {
    static TALLY: std::cell::RefCell<Tally> = std::cell::RefCell::new(Tally::default());
}

/// `changes` between two versions, both ways, against the difference of the oracle's relations.
fn check_changes(
    (old, was): (&Datalog, &BTreeMap<String, Vec<Vec<Term>>>),
    (new, is): (&Datalog, &BTreeMap<String, Vec<Vec<Term>>>),
) -> Result<u64, String> {
    type Facts = BTreeMap<Arc<str>, Vec<Vec<Term>>>;
    let without = |a: &BTreeMap<String, Vec<Vec<Term>>>, b: &BTreeMap<String, Vec<Vec<Term>>>| {
        let rest = |(r, facts): (&String, &Vec<Vec<Term>>)| {
            let facts: Vec<_> = facts
                .iter()
                .filter(|f| !b[r].contains(f))
                .cloned()
                .collect();
            (Arc::from(r.as_str()), facts)
        };
        a.iter().map(rest).collect::<Facts>()
    };
    let (added, removed) = (without(is, was), without(was, is));
    let feed = old.changes(new).unwrap();
    let back = new.changes(old).unwrap();
    let versions = (feed.version_id, back.version_id);
    if (&feed.added, &feed.removed) != (&added, &removed)
        || (&back.added, &back.removed) != (&removed, &added)
        || versions != (new.version_id(), old.version_id())
    {
        return Err(format!(
            "expected {added:?} added and {removed:?} removed\nactual   {feed:?}\nback     {back:?}"
        ));
    }
    Ok(added
        .values()
        .chain(removed.values())
        .map(|f| f.len() as u64)
        .sum())
}

fn run_history(seed: u64, directed: bool, edits: &[Edit]) -> Result<(), String> {
    let p = random_program(seed);
    let text = render(&p);
    let mut rng = Rng(seed.rotate_left(17) | 1);
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    for i in 0..5 {
        g.add_node(&node(i)).unwrap();
    }
    for i in 0..5u8 {
        let _ = g.add_edge(&node(i), &node((i + 1) % 5), u64::from(i % 3 + 1));
    }
    g.set_node_attr("n0", "label", "A").unwrap();
    g.set_node_attr("n1", "k", 3).unwrap();
    let root = g.commit("root");
    let options = |policy| DatalogOptions::new().with_policy(policy);
    let ctx = |what: &str| format!("{what}\nprogram:\n{text}");
    let build = |s: &Snapshot, policy| {
        Datalog::build_with(s, &text, options(policy)).map_err(|e| ctx(&e.to_string()))
    };
    let root_dynamic = build(&root, UpdatePolicy::Dynamic)?;
    // (snapshot, dynamic chain, conservative chain, the oracle's relations)
    let mut versions = vec![(
        root.clone(),
        root_dynamic.clone(),
        build(&root, UpdatePolicy::Conservative)?,
        expected(&oracle(&p, &root), &p),
    )];
    let check = |s: &Snapshot, d: &Datalog, label: &str| -> Result<Db, String> {
        let db = oracle(&p, s);
        let want = expected(&db, &p);
        let got = relations(d, &p);
        if got != want {
            return Err(ctx(&format!(
                "{label}: relations differ from the oracle\nexpected {want:?}\nactual   {got:?}"
            )));
        }
        check_patterns(d, &want, &mut Rng(seed | 1)).map_err(|e| ctx(&e))?;
        Ok(db)
    };
    check(&root, &root_dynamic, "root build")?;
    let mut current = 0;
    let mut ws = root.branch();
    let mut edits_left = edits.to_vec();
    edits_left.push(Edit::Commit);
    for e in &edits_left {
        match e {
            Edit::Branch(k) => {
                current = *k as usize % versions.len();
                ws = versions[current].0.branch();
            }
            Edit::Commit => {
                let s = ws.commit("step");
                let fresh = build(&s, UpdatePolicy::Dynamic)?;
                let db = check(&s, &fresh, "fresh evaluation")?;
                let (parent, pd, pc, _) = &versions[current];
                let d = pd.at(&s).map_err(|e| ctx(&e.to_string()))?;
                let c = pc.at(&s).map_err(|e| ctx(&e.to_string()))?;
                let jump = root_dynamic.at(&s).map_err(|e| ctx(&e.to_string()))?;
                let inputs = snapshot_db(&s);
                for (label, from, was, idx) in [
                    ("dynamic update", parent, pd, &d),
                    ("conservative update", parent, pc, &c),
                    ("jump from the root", &root, &root_dynamic, &jump),
                ] {
                    check(&s, idx, label)?;
                    if idx.mode() == UpdateMode::Rebuild && idx.stats().reason.is_none() {
                        return Err(ctx(&format!("{label}: a rebuild without a reason")));
                    }
                    let st = idx.stats();
                    if st.mode == UpdateMode::Incremental
                        && was.fact_count() + st.inserted_facts
                            != idx.fact_count() + st.deleted_facts
                    {
                        let (from, to) = (was.fact_count(), idx.fact_count());
                        return Err(ctx(&format!("{label}: {from} facts to {to} with {st:?}")));
                    }
                    let want = changed_inputs(&p, &snapshot_db(from), &inputs);
                    let got = idx.stats().changed_facts;
                    if got != want {
                        let what = format!("{label}: {got} changed facts instead of {want}");
                        return Err(ctx(&what));
                    }
                }
                check_explanations(&d, &p, &db, &mut rng).map_err(|e| ctx(&e))?;
                check_explanations(&fresh, &p, &db, &mut rng).map_err(|e| ctx(&e))?;
                TALLY.with(|t| {
                    let mut t = t.borrow_mut();
                    t.versions += 1;
                    t.explanations += 4;
                    match d.mode() {
                        UpdateMode::Incremental => t.dynamic_incremental += 1,
                        _ => t.dynamic_rebuilds += 1,
                    }
                    match c.mode() {
                        UpdateMode::Incremental => t.conservative_incremental += 1,
                        _ => t.conservative_rebuilds += 1,
                    }
                    t.overdeleted += d.stats().overdeleted_facts;
                    t.rederived += d.stats().rederived_facts;
                });
                versions.push((s.clone(), d, c, expected(&db, &p)));
                let (_, d, c, facts) = versions.last().unwrap();
                // The parent, and any other version: an ancestor, a sibling, a cousin.
                for i in [current, rng.below(versions.len())] {
                    let (_, was_d, was_c, was) = &versions[i];
                    for (old, new) in [(was_d, d), (was_c, c), (was_d, &fresh), (was_c, d)] {
                        let n = check_changes((old, was), (new, facts)).map_err(|e| ctx(&e))?;
                        TALLY.with(|t| t.borrow_mut().changes += n);
                    }
                }
                current = versions.len() - 1;
                ws = s.branch();
            }
            other => apply(&mut ws, other),
        }
    }
    TALLY.with(|t| t.borrow_mut().histories += 1);
    Ok(())
}

fn campaign(name: &str, directed: bool, default_seed: u64) {
    let cases = std::env::var("CHRONOGRAPH_DATALOG_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let seed = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seed);
    let mut runner = TestRunner::new(Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        max_shrink_iters: 2048,
        ..Config::default()
    });
    let strategy = (any::<u64>(), prop::collection::vec(edit(), 8..48));
    let result = runner.run(&strategy, |(program_seed, edits)| {
        run_history(program_seed, directed, &edits).map_err(TestCaseError::fail)
    });
    TALLY.with(|t| {
        let t = t.borrow();
        eprintln!(
            "[datalog campaign] {name}: seed={seed} histories={} versions={} \
             dynamic_incremental={} dynamic_rebuilds={} conservative_incremental={} \
             conservative_rebuilds={} overdeleted={} rederived={} explanations={} changes={}",
            t.histories,
            t.versions,
            t.dynamic_incremental,
            t.dynamic_rebuilds,
            t.conservative_incremental,
            t.conservative_rebuilds,
            t.overdeleted,
            t.rederived,
            t.explanations,
            t.changes
        );
    });
    if let Err(e) = result {
        panic!("{name} failed (seed {seed}): {e}");
    }
}

#[test]
fn random_programs_on_directed_histories() {
    campaign("random_programs_on_directed_histories", true, 0x0DA7_A106);
}

#[test]
fn random_programs_on_undirected_histories() {
    campaign(
        "random_programs_on_undirected_histories",
        false,
        0x05EE_D260,
    );
}

// ---------------------------------------------------------------------------------------------
// Other oracles and deterministic checks.

fn dynamic(s: &Snapshot, program: &str) -> Datalog {
    Datalog::build_with(
        s,
        program,
        DatalogOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap()
}

fn strs(t: &[Term]) -> Vec<String> {
    t.iter()
        .map(|x| x.as_str().expect("string").to_string())
        .collect()
}

fn pairs(d: &Datalog, r: &str) -> BTreeSet<(String, String)> {
    d.relation(r)
        .unwrap()
        .iter()
        .map(|t| {
            let s = strs(t);
            (s[0].clone(), s[1].clone())
        })
        .collect()
}

fn random_graph(seed: u64, directed: bool, n: usize, m: usize, dag: bool) -> Graph {
    let mut rng = Rng(seed | 1);
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    for i in 0..n {
        g.add_node(&format!("v{i:02}")).unwrap();
    }
    for _ in 0..m {
        let (mut a, mut b) = (rng.below(n), rng.below(n));
        if dag {
            if a == b {
                continue;
            }
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
        }
        let _ = g.add_edge(
            &format!("v{a:02}"),
            &format!("v{b:02}"),
            1 + rng.below(5) as u64,
        );
    }
    g
}

const TC: &str = "tc(X, Y) :- edge(X, Y).\ntc(X, Z) :- tc(X, Y), edge(Y, Z).";

fn library_closure(s: &Snapshot) -> BTreeSet<(String, String)> {
    algorithms::transitive_closure(s, Some(false))
        .unwrap()
        .edges()
        .iter()
        .map(|(u, v, _)| (u.to_string(), v.to_string()))
        .collect()
}

/// Random batches of insertions and deletions applied to `g`.
fn mutate(g: &mut Graph, rng: &mut Rng, n: usize, edits: usize) {
    for _ in 0..edits {
        let (a, b) = (
            format!("v{:02}", rng.below(n)),
            format!("v{:02}", rng.below(n)),
        );
        if rng.chance(50) {
            let _ = g.add_edge(&a, &b, 1);
        } else {
            let _ = g.remove_edge(&a, &b);
        }
    }
}

#[test]
fn transitive_closure_matches_the_library_along_histories() {
    for seed in 1..=6u64 {
        let mut g = random_graph(seed, true, 40, 70, false);
        let base = g.commit("base");
        let mut idx = dynamic(&base, TC);
        let mut rng = Rng(seed * 7919);
        assert_eq!(pairs(&idx, "tc"), library_closure(&base));
        for step in 0..8 {
            mutate(&mut g, &mut rng, 40, 1 + step % 4);
            let s = g.commit("step");
            idx = idx.at(&s).unwrap();
            let fresh = dynamic(&s, TC);
            assert_eq!(
                pairs(&idx, "tc"),
                library_closure(&s),
                "seed {seed} step {step}"
            );
            assert_eq!(idx.relation("tc").unwrap(), fresh.relation("tc").unwrap());
        }
    }
}

/// Pairs of nodes at the ends of two walks of equal length from a common node whose first
/// steps differ: the same-generation relation, by enumeration on a DAG.
fn brute_same_generation(s: &Snapshot) -> BTreeSet<(String, String)> {
    let n = s.node_count();
    let out = |x: &str| -> Vec<String> {
        s.neighbors(x)
            .unwrap()
            .into_iter()
            .map(|(y, _)| y.to_string())
            .collect()
    };
    let mut result = BTreeSet::new();
    for p in s.nodes() {
        let kids = out(&p);
        for c1 in &kids {
            for c2 in &kids {
                if c1 == c2 {
                    continue;
                }
                let (mut l1, mut l2) = (BTreeSet::from([c1.clone()]), BTreeSet::from([c2.clone()]));
                for _ in 0..n {
                    for x in &l1 {
                        for y in &l2 {
                            result.insert((x.clone(), y.clone()));
                        }
                    }
                    l1 = l1.iter().flat_map(|x| out(x)).collect();
                    l2 = l2.iter().flat_map(|x| out(x)).collect();
                    if l1.is_empty() || l2.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    result
}

const SG: &str = "sg(X, Y) :- edge(P, X), edge(P, Y), X != Y.\n\
                  sg(X, Y) :- edge(A, X), sg(A, B), edge(B, Y).";

#[test]
fn same_generation_matches_brute_force_along_histories() {
    for seed in 1..=5u64 {
        let mut g = random_graph(seed, true, 24, 40, true);
        let base = g.commit("base");
        let mut idx = dynamic(&base, SG);
        assert_eq!(pairs(&idx, "sg"), brute_same_generation(&base));
        let mut rng = Rng(seed * 104729);
        for step in 0..6 {
            for _ in 0..3 {
                let (mut a, mut b) = (rng.below(24), rng.below(24));
                if a > b {
                    std::mem::swap(&mut a, &mut b);
                }
                let (a, b) = (format!("v{a:02}"), format!("v{b:02}"));
                if a != b && rng.chance(50) {
                    let _ = g.add_edge(&a, &b, 1);
                } else {
                    let _ = g.remove_edge(&a, &b);
                }
            }
            let s = g.commit("step");
            idx = idx.at(&s).unwrap();
            assert_eq!(
                pairs(&idx, "sg"),
                brute_same_generation(&s),
                "seed {seed} step {step}"
            );
        }
    }
}

#[test]
fn reachability_matches_breadth_first_search() {
    let program = "reach(X) :- start(X).\nreach(Y) :- reach(X), edge(X, Y).\nstart(\"v00\").";
    for directed in [true, false] {
        for seed in 1..=4u64 {
            let mut g = random_graph(seed, directed, 30, 35, false);
            let base = g.commit("base");
            let mut idx = dynamic(&base, program);
            let mut rng = Rng(seed * 31);
            for step in 0..10 {
                let s = if step == 0 {
                    base.clone()
                } else {
                    mutate(&mut g, &mut rng, 30, 3);
                    let s = g.commit("step");
                    idx = idx.at(&s).unwrap();
                    s
                };
                let want: BTreeSet<String> = chronograph_core::bfs(&s, "v00")
                    .unwrap()
                    .iter()
                    .map(|x| x.to_string())
                    .collect();
                let got: BTreeSet<String> = idx
                    .relation("reach")
                    .unwrap()
                    .iter()
                    .map(|t| strs(t)[0].clone())
                    .collect();
                assert_eq!(got, want, "directed {directed} seed {seed} step {step}");
            }
        }
    }
}

const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";

/// A small OWL 2 RL rule set (scm-sco, cax-sco, prp-trp, eq-sym, eq-trans, a list rule over
/// rdf:first / rdf:rest and an inequality) over the RDF view of a multigraph.
const OWL_RL: &str = r#"
@prefix ex: <http://example.org/> .
t(S, P, O) :- triple(S, P, O).
t(C1, rdfs:subClassOf, C3) :- t(C1, rdfs:subClassOf, C2), t(C2, rdfs:subClassOf, C3).
t(X, rdf:type, C2) :- t(X, rdf:type, C1), t(C1, rdfs:subClassOf, C2).
t(X, P, Z) :- t(P, rdf:type, owl:TransitiveProperty), t(X, P, Y), t(Y, P, Z).
t(Y, owl:sameAs, X) :- t(X, owl:sameAs, Y).
t(X, owl:sameAs, Z) :- t(X, owl:sameAs, Y), t(Y, owl:sameAs, Z).
member(L, X) :- t(L, rdf:first, X).
member(L, X) :- t(L, rdf:rest, R), member(R, X).
t(C, rdfs:subClassOf, D) :- t(C, owl:intersectionOf, L), member(L, D).
clash(X, Y) :- t(X, owl:sameAs, Y), t(X, owl:differentFrom, Y), X != Y.
"#;

fn iri(local: &str) -> String {
    if let Some(l) = local.strip_prefix("rdfs:") {
        format!("{RDFS}{l}")
    } else if let Some(l) = local.strip_prefix("rdf:") {
        format!("{RDF}{l}")
    } else if let Some(l) = local.strip_prefix("owl:") {
        format!("{OWL}{l}")
    } else if local.starts_with("_:") {
        local.to_string()
    } else {
        format!("http://example.org/{local}")
    }
}

fn add_triple(g: &mut Graph, s: &str, p: &str, o: &str) {
    let (s, p, o) = (iri(s), iri(p), iri(o));
    for n in [&s, &o] {
        if !g.has_node(n) {
            g.add_node(n).unwrap();
        }
    }
    g.add_parallel_edge(&s, &o, Some(&p), 1, Vec::<(&str, Value)>::new())
        .unwrap();
}

fn has_triple(d: &Datalog, s: &str, p: &str, o: &str) -> bool {
    d.contains("t", &[iri(s).into(), iri(p).into(), iri(o).into()])
        .unwrap()
}

#[test]
fn an_owl_rl_rule_set_runs_on_the_rdf_view_of_a_multigraph() {
    let mut g = Graph::new_multi(true);
    add_triple(&mut g, "Cat", "rdfs:subClassOf", "Mammal");
    add_triple(&mut g, "Mammal", "rdfs:subClassOf", "Animal");
    add_triple(&mut g, "tom", "rdf:type", "Cat");
    add_triple(&mut g, "partOf", "rdf:type", "owl:TransitiveProperty");
    add_triple(&mut g, "a", "partOf", "b");
    add_triple(&mut g, "b", "partOf", "c");
    add_triple(&mut g, "x", "owl:sameAs", "y");
    add_triple(&mut g, "y", "owl:sameAs", "z");
    add_triple(&mut g, "Pet", "owl:intersectionOf", "_:l1");
    add_triple(&mut g, "_:l1", "rdf:first", "Animal");
    add_triple(&mut g, "_:l1", "rdf:rest", "_:l2");
    add_triple(&mut g, "_:l2", "rdf:first", "Owned");
    add_triple(&mut g, "_:l2", "rdf:rest", "rdf:nil");
    add_triple(&mut g, "x", "owl:differentFrom", "z");
    // The same subject and object with two predicates: two parallel edges.
    add_triple(&mut g, "tom", "likes", "Cat");
    let v1 = g.commit("ontology");
    let d = dynamic(&v1, OWL_RL);
    assert!(has_triple(&d, "Cat", "rdfs:subClassOf", "Animal"));
    assert!(has_triple(&d, "tom", "rdf:type", "Animal"));
    assert!(has_triple(&d, "a", "partOf", "c"));
    assert!(has_triple(&d, "z", "owl:sameAs", "x"));
    assert!(has_triple(&d, "x", "owl:sameAs", "x"));
    assert!(has_triple(&d, "Pet", "rdfs:subClassOf", "Owned"));
    assert!(has_triple(&d, "Pet", "rdfs:subClassOf", "Animal"));
    assert!(
        d.contains("clash", &[iri("x").into(), iri("z").into()])
            .unwrap()
    );
    assert!(!has_triple(&d, "Animal", "rdfs:subClassOf", "Cat"));
    // Explanations end in triples of the snapshot.
    let steps = d
        .explain(
            "t",
            &[
                iri("tom").into(),
                iri("rdf:type").into(),
                iri("Animal").into(),
            ],
        )
        .unwrap()
        .unwrap();
    assert!(steps.iter().any(|s| s.relation.as_ref() == "triple"));
    // Remove a subClassOf triple: the inferences through it disappear, the others stay.
    let mut g2 = v1.branch();
    g2.remove_parallel_edge(&iri("Mammal"), &iri("Animal"), &iri("rdfs:subClassOf"))
        .unwrap();
    add_triple(&mut g2, "c", "partOf", "d");
    let v2 = g2.commit("edit");
    let d2 = d.at(&v2).unwrap();
    assert_eq!(d2.mode(), UpdateMode::Incremental);
    assert!(!has_triple(&d2, "tom", "rdf:type", "Animal"));
    assert!(has_triple(&d2, "tom", "rdf:type", "Mammal"));
    assert!(has_triple(&d2, "a", "partOf", "d"));
    assert!(has_triple(&d2, "Pet", "rdfs:subClassOf", "Animal"));
    assert_eq!(
        d2.relation("t").unwrap(),
        dynamic(&v2, OWL_RL).relation("t").unwrap()
    );
    // The parent version is unchanged.
    assert!(has_triple(&d, "tom", "rdf:type", "Animal"));
}

#[test]
fn snapshot_relations_follow_the_documented_mapping() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 5).unwrap();
    g.add_edge("c", "c", 2).unwrap();
    g.set_edge_attr("a", "b", "kind", "road").unwrap();
    g.set_node_attr("a", "label", "City").unwrap();
    g.set_node_attr(
        "a",
        "labels",
        Value::List(vec![Value::from("Port"), Value::from(1), Value::from("City")].into()),
    )
    .unwrap();
    g.set_node_attr("b", "tags", Value::List(vec![Value::from("x")].into()))
        .unwrap();
    let s = g.commit("");
    let program = "e(X, Y, W) :- edge(X, Y, W).\nea(X, Y, K, V) :- eattr(X, Y, K, V).\n\
                   l(X, L) :- label(X, L).\nat(X, K, V) :- attr(X, K, V).";
    let d = dynamic(&s, program);
    let t = |x: &[&str]| x.iter().map(|s| Term::from(*s)).collect::<Vec<Term>>();
    assert_eq!(
        d.relation("e").unwrap(),
        vec![
            vec![Term::from("a"), Term::from("b"), Term::from(5u64)],
            vec![Term::from("b"), Term::from("a"), Term::from(5u64)],
            vec![Term::from("c"), Term::from("c"), Term::from(2u64)],
        ]
    );
    assert_eq!(
        d.relation("ea").unwrap(),
        vec![
            t(&["a", "b", "kind", "road"]),
            t(&["b", "a", "kind", "road"])
        ]
    );
    assert_eq!(
        d.relation("l").unwrap(),
        vec![t(&["a", "City"]), t(&["a", "Port"])]
    );
    let tags = Term::List(vec![Value::from("x")].into());
    assert!(
        d.contains("at", &[Term::from("b"), Term::from("tags"), tags])
            .unwrap()
    );
    // Multigraphs: parallel edges, their weights and attributes, and the RDF view.
    let mut m = Graph::new_multi(false);
    m.add_nodes(["p", "q"]).unwrap();
    m.add_parallel_edge("p", "q", Some("k1"), 3, [("w", Value::from(1.5))])
        .unwrap();
    m.add_parallel_edge("p", "q", Some("k2"), u64::MAX, Vec::<(&str, Value)>::new())
        .unwrap();
    let ms = m.commit("");
    let program = "pe(X, Y, K, W) :- pedge(X, Y, K, W).\ntr(S, P, O) :- triple(S, P, O).\n\
                   pa(X, Y, K, A, V) :- pattr(X, Y, K, A, V).\nw(X, Y, W) :- edge(X, Y, W).";
    let md = dynamic(&ms, program);
    assert_eq!(md.count("pe").unwrap(), 4);
    assert!(
        md.contains(
            "pe",
            &[
                Term::from("q"),
                Term::from("p"),
                Term::from("k2"),
                Term::from(u64::MAX)
            ]
        )
        .unwrap()
    );
    assert!(md.contains("tr", &t(&["p", "k1", "q"])).unwrap());
    assert!(
        md.contains(
            "pa",
            &[
                Term::from("q"),
                Term::from("p"),
                Term::from("k1"),
                Term::from("w"),
                Term::from(1.5)
            ]
        )
        .unwrap()
    );
    assert!(
        md.contains("w", &[Term::from("p"), Term::from("q"), Term::from(3u64)])
            .unwrap()
    );
    // pedge, triple and pattr are empty on simple graphs.
    let sd = dynamic(&s, program);
    assert_eq!((sd.count("pe").unwrap(), sd.count("tr").unwrap()), (0, 0));
}

/// The key of a parallel edge is a predicate and the name of a graph, or a predicate alone. A program
/// that has a relation `quad` of its own keeps it; every other name of the snapshot's is reserved.
#[test]
fn quads_split_keys_unless_the_program_defines_the_relation() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["s", "o"]).unwrap();
    for key in ["p", "p ", "p g", "p g h"] {
        g.add_parallel_edge("s", "o", Some(key), 1, Vec::<(&str, Value)>::new())
            .unwrap();
    }
    let s = g.commit("");
    let quads = |program: &str| dynamic(&s, program).relation("q").unwrap();
    let t = |x: &[&str]| x.iter().map(|s| Term::from(*s)).collect::<Vec<Term>>();
    assert_eq!(
        quads("q(S, P, O, G) :- quad(S, P, O, G)."),
        [
            t(&["s", "p", "o", ""]),
            t(&["s", "p", "o", "g"]),
            t(&["s", "p", "o", "g h"]),
            t(&["s", "p ", "o", ""]),
        ]
    );
    let own = "quad(\"a\", \"b\", \"c\", \"d\"). q(X) :- quad(X, _, _, _).";
    assert_eq!(quads(own), [t(&["a"])]);
    assert_eq!(
        quads("quad(X) :- node(X). q(X) :- quad(X)."),
        [t(&["o"]), t(&["s"])]
    );
    let (message, position) = syntax_error("q(S) :- quad(S, _, _).");
    assert_eq!((message.as_str(), position), ("quad takes 4 arguments", 8));
}

/// Closures, sizes and gaps within each named graph equal the naive evaluator's at every version of
/// random multigraph histories, explanations included.
#[test]
fn per_graph_results_match_the_naive_evaluator_along_histories() {
    let quad = |args: [A; 4]| pos("quad", args.to_vec());
    let k = || A::C(Term::from("k"));
    let (x, y, z, g) = (|| v("X"), || v("Y"), || v("Z"), || v("G"));
    let any = || quad([A::W, A::W, A::W, g()]);
    let p = Prog {
        clauses: vec![
            rule(
                "all",
                vec![x(), v("P"), y(), g()],
                vec![quad([x(), v("P"), y(), g()])],
            ),
            rule(
                "near",
                vec![g(), x(), y()],
                vec![quad([x(), k(), y(), g()])],
            ),
            rule(
                "near",
                vec![g(), x(), z()],
                vec![pos("near", vec![g(), x(), y()]), quad([y(), k(), z(), g()])],
            ),
            rule(
                "size",
                vec![g(), v("N")],
                vec![any(), L::Agg("N".into(), Agg::Count, None, vec![any()])],
            ),
            rule(
                "gap",
                vec![g(), x(), y()],
                vec![
                    pos("near", vec![g(), x(), y()]),
                    L::Neg("quad".into(), vec![x(), A::W, y(), g()]),
                ],
            ),
        ],
        strata: vec![vec![0], vec![1, 2], vec![3], vec![4]],
        defined: [("all", 4), ("near", 3), ("size", 2), ("gap", 3)]
            .map(|(r, n)| (r.to_string(), n))
            .into(),
    };
    let text = render(&p);
    let mut largest = 0;
    for seed in 1..=8u64 {
        let mut rng = Rng(seed * 7919);
        let mut g = Graph::new_multi(seed % 2 == 0);
        for i in 0..4 {
            g.add_node(&format!("n{i}")).unwrap();
        }
        let mut d = dynamic(&g.commit(""), &text);
        for step in 0..60 {
            for _ in 0..1 + rng.below(3) {
                edit_anything(&mut g, &mut rng);
            }
            let s = g.commit("");
            d = d.at(&s).unwrap();
            assert_eq!(d.mode(), UpdateMode::Incremental);
            let db = oracle(&p, &s);
            for index in [&d, &dynamic(&s, &text)] {
                assert_eq!(
                    relations(index, &p),
                    expected(&db, &p),
                    "seed {seed}, step {step}"
                );
                check_explanations(index, &p, &db, &mut rng).unwrap();
            }
            // One fact for every parallel edge (and orientation).
            assert_eq!(
                d.count("all").unwrap(),
                db.get(&key("triple", 3)).map_or(0, |t| t.len())
            );
            largest = largest.max(d.count("gap").unwrap());
        }
    }
    assert!(largest > 3, "{largest} gaps");
}

fn syntax_error(program: &str) -> (String, usize) {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    match Datalog::build(&g.commit(""), program) {
        Err(Error::QuerySyntax { message, position }) => (message, position),
        Err(e) => panic!("unexpected error {e} for {program:?}"),
        Ok(_) => panic!("{program:?} compiled"),
    }
}

#[test]
fn programs_are_checked_with_positions() {
    // (program, the text the error points at, a phrase of the message)
    let cases: [(&str, &str, &str); 15] = [
        ("p(X, Y) :- node(X).", "Y)", "variable Y of the head"),
        (
            "p(X) :- node(X), !q(Y).\nq(X) :- node(X).",
            "q(Y)",
            "variable Y",
        ),
        ("p(X) :- node(X), Y > 2.", "Y >", "variable Y"),
        (
            "p(X) :- node(X), !q(X).\nq(X) :- node(X), !p(X).",
            "q(X).",
            "not stratifiable",
        ),
        (
            "p(X, N) :- node(X), N = count : { p(X, _) }.",
            "N = count",
            "not stratifiable",
        ),
        (
            "p(X) :- q(X, Y).\nq(X) :- node(X).",
            "q(X, Y)",
            "used with 2 argument(s)",
        ),
        ("p(X) :- missing(X).", "missing", "not defined"),
        (
            "edge(X, Y) :- node(X), node(Y).",
            "edge",
            "snapshot relation",
        ),
        ("p(_) :- node(X).", "_)", "'_' cannot appear in a rule head"),
        ("p(X).", "X)", "only constants"),
        ("p(X) :- node(X), Y = frob(X).", "frob", "unknown function"),
        (
            "p(X, N) :- node(X), N = count (X) : { edge(X, _) }.",
            "(X) : {",
            "expected ':' before the aggregate's body",
        ),
        (
            "p(X, N) :- node(X), N = count : { edge(X, Z), M = count : { node(Z) } }.",
            "M = count",
            "nested",
        ),
        (
            "p(X, N) :- node(X), N = count : { edge(X, N) }.",
            "N = count",
            "result variable",
        ),
        (
            "p(X, N) :- node(X), node(T), N = count : { edge(_, Y), Y > T }.",
            "Y > T",
            "variable T is not bound",
        ),
    ];
    for (program, at, needle) in cases {
        let (message, position) = syntax_error(program);
        assert!(message.contains(needle), "{program:?}: {message}");
        assert_eq!(
            position,
            program.find(at).unwrap(),
            "{program:?}: {message}"
        );
    }
    assert!(
        syntax_error("p(X) :- edge(X).")
            .0
            .contains("2 or 3 arguments")
    );
}

/// Runs `f` with the stack of the WebAssembly build, 1 MB (here without optimization).
fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
    small_stack(1).spawn(f).unwrap().join().unwrap();
}

#[test]
fn deep_nesting_is_refused_whatever_its_form() {
    on_a_small_stack(|| {
        let mut g = Graph::directed();
        g.add_node("a").unwrap();
        let s = g.commit("");
        let program = |expr: &str| format!("p(Y) :- node(N), X = 7, Y = {expr}.");
        let start = program("").len() - 1;
        // What opens some levels, how many, and what closes them. Each is worth 7 at 128 levels.
        for (open, levels, close) in [
            ("(", 1, ")"),
            ("-", 1, ""),
            ("to_int(", 1, ")"),
            ("(X - 1 * ", 1, ")"),
            ("-(", 2, ")"),
            ("to_int(7 * X - (6 * ", 2, "))"),
        ] {
            let nest = |n: usize| program(&format!("{}X{}", open.repeat(n), close.repeat(n)));
            let most = 128 / levels;
            let d = dynamic(&s, &nest(most));
            let seven = vec![Term::Int(7)];
            assert_eq!(d.relation("p").unwrap(), vec![seven.clone()], "{open}");
            assert_eq!(d.explain("p", &seven).unwrap().unwrap().len(), 2, "{open}");
            for n in [most + 1, 20_000] {
                let (message, position) = syntax_error(&nest(n));
                assert_eq!(message, "nested more than 128 levels deep", "{open}");
                assert_eq!(position, start + most * open.len(), "{open}");
            }
        }
        let aggregates = format!("p(N) :- {}node(X)", "N = count : { ".repeat(20_000));
        let (message, position) = syntax_error(&aggregates);
        assert_eq!(message, "aggregates cannot be nested");
        assert_eq!(position, "p(N) :- N = count : { ".len());
    });
}

#[test]
fn chains_of_any_length_are_evaluated_or_refused() {
    on_a_small_stack(|| {
        const N: usize = 100_000;
        let mut g = Graph::directed();
        g.add_node("a").unwrap();
        let s = g.commit("");
        g.add_node("b").unwrap();
        let t = g.commit("");
        let chain = |x: &str, by: &str| vec![x; N].join(by);
        for (expr, value) in [
            (chain("X", " + "), 7 * N),
            (chain("(X - 6)", " * "), 1),
            (format!("X * {N} - {}", chain("6", " - ")), N),
            (format!("strlen(concat({}))", chain("\"ab\"", ", ")), 2 * N),
        ] {
            let program = format!("p(Y) :- node(N), X = 7, Y = {expr}.");
            let want = vec![vec![Term::Int(value as i128)]];
            assert_eq!(dynamic(&s, &program).relation("p").unwrap(), want);
        }
        // A body may hold any number of assignments, comparisons and tests ...
        let mut program = "p(N, X199) :- node(N), X0 = 1".to_string();
        for i in 1..200 {
            let _ = write!(program, ", X{i} = X{} + 1", i - 1);
        }
        let _ = write!(program, ", {}.", chain("X0 < X9", ", "));
        let row = |n: &str| vec![Term::from(n), Term::Int(200)];
        let d = dynamic(&s, &program);
        assert_eq!(d.relation("p").unwrap(), vec![row("a")]);
        let moved = d.at(&t).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_eq!(moved.relation("p").unwrap(), vec![row("a"), row("b")]);
        // ... and 128 atoms, negated atoms and aggregates.
        let atoms = |n: usize| vec!["node(N)"; n].join(", ");
        let d = dynamic(&s, &format!("p(N) :- {}, N != \"\".", atoms(128)));
        assert_eq!(d.count("p").unwrap(), 1);
        assert_eq!(d.at(&t).unwrap().count("p").unwrap(), 2);
        let mut refused = vec![format!("p(N) :- {}.", atoms(N))];
        for last in ["node(N)", "!edge(N, N)", "K = count : { edge(N, _) }"] {
            refused.push(format!("p(N) :- {}, {last}.", atoms(128)));
        }
        for program in refused {
            let (message, position) = syntax_error(&program);
            assert!(message.starts_with("more than 128 atoms"), "{message}");
            assert_eq!(position, "p(N) :- ".len() + 128 * "node(N), ".len());
        }
    });
}

#[test]
fn a_clause_has_at_most_65535_variables() {
    let clause = |n: usize| {
        let body: Vec<String> = (0..n).map(|i| format!("X{i} = 0")).collect();
        format!("r :- {}.", body.join(", "))
    };
    assert_eq!(values(&clause(65_535), "r"), vec![Vec::<Term>::new()]);
    let program = clause(65_536);
    let (message, position) = syntax_error(&program);
    assert_eq!(message, "too many variables in one clause");
    assert_eq!(&program[position..], "X65535 = 0.");
}

fn values(program: &str, rel: &str) -> Vec<Vec<Term>> {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 3).unwrap();
    g.set_node_attr("a", "big", i64::MAX).unwrap();
    g.set_node_attr("b", "big", i64::MAX).unwrap();
    dynamic(&g.commit(""), program).relation(rel).unwrap()
}

#[test]
fn the_smallest_integer_has_a_remainder_by_minus_one() {
    let min = i128::MIN;
    for (expr, want) in [
        (format!("{min} % -1"), vec![vec![Term::Int(0)]]),
        (format!("{min} / -1"), vec![]),
        (format!("{min} % 0"), vec![]),
    ] {
        assert_eq!(values(&format!("r(X) :- X = {expr}."), "r"), want, "{expr}");
    }
}

#[test]
fn a_named_variable_has_a_letter_after_the_underscore() {
    for name in ["_1", "__", "_1a", "__a"] {
        let (message, position) = syntax_error(&format!("r({name}) :- {name} = 7."));
        assert_eq!(position, 2, "{name}: {message}");
    }
    assert_eq!(
        values("r(_a1) :- _a1 = 7, node(_).", "r"),
        vec![vec![Term::Int(7)]]
    );
}

#[test]
fn arithmetic_is_exact_and_partial() {
    let int = Term::Int;
    // Overflow, division by zero and wrong types give no value.
    assert_eq!(
        values("p(N) :- attr(\"a\", \"big\", V), N = V * V * V * 4.", "p"),
        Vec::<Vec<Term>>::new()
    );
    let big = i128::from(i64::MAX);
    assert_eq!(
        values("p(N) :- attr(\"a\", \"big\", V), N = V * V.", "p"),
        vec![vec![int(big * big)]]
    );
    assert!(values("p(N) :- edge(_, _, W), N = W / (W - 3).", "p").is_empty());
    assert!(values("p(N) :- node(X), N = X + 1.", "p").is_empty());
    assert_eq!(
        values("p(N, M) :- edge(_, _, W), N = -7 / 2, M = -7 % W.", "p"),
        vec![vec![int(-3), int(-1)]]
    );
    // Typed equality, numeric ordering across integers and floats.
    assert!(values("p(1) :- node(\"a\"), 1 = 1.0.", "p").is_empty());
    assert_eq!(
        values("p(1) :- node(\"a\"), 1 <= 1.0, 2 > 1.5.", "p"),
        vec![vec![int(1)]]
    );
    assert!(values("p(1) :- node(\"a\"), \"1\" < 2.", "p").is_empty());
    // Strings.
    assert_eq!(
        values(
            "p(S, N, U, T, I) :- node(\"a\"), S = concat(\"ab\", \"cé\"), N = strlen(S), \
             U = upper(substr(S, 1, 2)), T = to_string(N), I = to_int(\"-12\").",
            "p"
        ),
        vec![vec![
            Term::from("abcé"),
            int(4),
            Term::from("BC"),
            Term::from("4"),
            int(-12)
        ]]
    );
    assert_eq!(
        values(
            "p(X) :- node(X), starts_with(X, \"a\"), !ends_with(X, \"z\"), contains(X, \"\").",
            "p"
        ),
        vec![vec![Term::from("a")]]
    );
    // Aggregates: defaults, sums over distinct assignments, undefined sums.
    assert_eq!(
        values(
            "p(X, N, S) :- node(X), N = count : { edge(X, _) }, S = sum W : { edge(X, _, W) }.",
            "p"
        ),
        vec![
            vec![Term::from("a"), int(1), int(3)],
            vec![Term::from("b"), int(0), int(0)]
        ]
    );
    assert_eq!(
        values("p(X, M) :- node(X), M = min W : { edge(X, _, W) }.", "p"),
        vec![vec![Term::from("a"), int(3)]]
    );
    // The aggregated expression may start with a parenthesis, which need not span all of it.
    assert_eq!(
        values(
            "p(S, L, M, T) :- node(\"a\"), S = sum (W + 1) * 2 : { edge(_, _, W) }, \
             L = min (W + 1) : { edge(_, _, W) }, M = max (W - 1) : { edge(_, _, W) }, \
             T = sum ((W)) - (1) : { edge(_, _, W) }.",
            "p"
        ),
        vec![vec![int(8), int(4), int(2), int(2)]]
    );
    assert!(
        values(
            "p(S) :- node(\"a\"), S = sum V * V * 2 : { attr(_, \"big\", V) }.",
            "p"
        )
        .is_empty()
    );
    assert!(
        values(
            "p(S) :- node(\"a\"), S = sum V * V * 3 : { attr(\"a\", \"big\", V) }.",
            "p"
        )
        .is_empty()
    );
    assert_eq!(
        values(
            "p(S) :- node(\"a\"), S = sum V * V * 2 : { attr(\"a\", \"big\", V) }.",
            "p"
        ),
        vec![vec![int(big * big * 2)]]
    );
}

/// A string test of anything but two strings is neither true nor false: neither the test nor its
/// negation holds, whichever way the index got to the version.
#[test]
fn string_tests_and_their_negations_need_two_strings() {
    fn string(v: &Value) -> Option<String> {
        match v {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        }
    }
    // Arguments over the attribute value V, and the string each is worth, if it is one.
    type Worth = fn(&Value) -> Option<String>;
    let args: [(&str, Worth); 7] = [
        ("V", string),
        ("lower(V)", |v| string(v).map(|s| s.to_lowercase())),
        ("substr(V, 1 / 0, 2)", |_| None),
        ("to_string(to_int(V))", |v| match v {
            Value::Int(i) => Some(i.to_string()),
            Value::Str(s) => s.parse::<i64>().ok().map(|i| i.to_string()),
            _ => None,
        }),
        ("\"a\"", |_| Some("a".into())),
        ("\"\"", |_| Some(String::new())),
        ("1", |_| None),
    ];
    type Holds = fn(&str, &str) -> bool;
    let tests: [(&str, Holds); 3] = [
        ("starts_with", |s, p| s.starts_with(p)),
        ("ends_with", |s, p| s.ends_with(p)),
        ("contains", |s, p| s.contains(p)),
    ];
    let mut program = String::new();
    let mut rules: Vec<(String, Holds, Worth, Worth, bool)> = Vec::new();
    for (test, holds) in tests {
        for (a, left) in args {
            for (b, right) in args {
                for (sign, positive) in [("", true), ("!", false)] {
                    let name = format!("r{}", rules.len());
                    let _ = writeln!(
                        program,
                        "{name}(X) :- attr(X, \"v\", V), {sign}{test}({a}, {b})."
                    );
                    rules.push((name, holds, left, right, positive));
                }
            }
        }
    }
    let values = [
        Value::from("Abba"),
        Value::from("a"),
        Value::from(""),
        Value::from("12"),
        Value::from(12),
        Value::from(1.5),
        Value::from(true),
        Value::List(vec![Value::from("a")].into()),
    ];
    let mut g = Graph::directed();
    for (i, value) in values.iter().enumerate() {
        g.add_node(&format!("n{i}")).unwrap();
        g.set_node_attr(&format!("n{i}"), "v", value.clone())
            .unwrap();
    }
    let mut moved = dynamic(&g.commit(""), &program);
    // One node after the other loses its value, then takes the next one's.
    for step in 0..2 * values.len() {
        let id = format!("n{}", step / 2);
        if step % 2 == 0 {
            g.remove_node_attr(&id, "v").unwrap();
        } else {
            let next = values[(step / 2 + 1) % values.len()].clone();
            g.set_node_attr(&id, "v", next).unwrap();
        }
        let s = g.commit("");
        moved = moved.at(&s).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        let fresh = dynamic(&s, &program);
        for ((name, holds, left, right, positive), rule) in rules.iter().zip(program.lines()) {
            let want: Vec<Vec<Term>> = s
                .nodes()
                .into_iter()
                .filter(|n| {
                    let attrs = s.node_attrs(n).unwrap();
                    let worth = attrs.get("v").map(|v| (left(v), right(v)));
                    matches!(worth, Some((Some(a), Some(b))) if holds(&a, &b) == *positive)
                })
                .map(|n| vec![Term::from(n)])
                .collect();
            assert_eq!(fresh.relation(name).unwrap(), want, "step {step}: {rule}");
            assert_eq!(moved.relation(name).unwrap(), want, "step {step}: {rule}");
        }
    }
}

/// Every order of `0..n`.
fn permutations(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for p in permutations(n - 1) {
        for at in 0..n {
            let mut q = p.clone();
            q.insert(at, n - 1);
            out.push(q);
        }
    }
    out
}

/// The sums of an index moved from commit to commit and those of a fresh one must be the exact
/// sum of the values, or no value where that does not fit 128 bits, whatever the order in which
/// the values came and went: the additions may leave the range on the way.
#[test]
fn sums_are_exact_in_every_order() {
    const MAX: i128 = i128::MAX;
    const MIN: i128 = i128::MIN;
    // `none` holds where the sum has no value, which is what a wrong sum changes downstream.
    let program = "total(T) :- T = sum to_int(V) : { attr(_, \"val\", V) }.\n\
                   none(\"none\") :- !total(_).";
    let cases: [&[i128]; 7] = [
        &[MAX, 1, -1],
        &[MIN, -1, 1],
        &[MAX, MAX, MIN, MIN],
        &[MAX, MAX, MIN],
        &[MIN, MIN, MAX],
        &[MAX, 1],
        &[MAX, MAX, MAX, MIN, 3],
    ];
    for values in cases {
        for order in permutations(values.len()) {
            let mut g = Graph::directed();
            let mut present = BTreeSet::new();
            let mut index = dynamic(&g.commit(""), program);
            let mut check = |s: &Snapshot, present: &BTreeSet<usize>| {
                index = index.at(s).unwrap();
                assert_eq!(index.mode(), UpdateMode::Incremental);
                let mut exact = BigInt::zero();
                for &i in present {
                    exact = &exact + &BigInt::from(values[i]);
                }
                let want: Vec<Vec<Term>> = exact
                    .to_i128()
                    .map(|x| vec![x.into()])
                    .into_iter()
                    .collect();
                let what = format!("{values:?} in the order {order:?}, {present:?} present");
                for d in [&index, &dynamic(s, program)] {
                    assert_eq!(d.relation("total").unwrap(), want, "{what}");
                    assert_eq!(
                        d.count("none").unwrap(),
                        usize::from(want.is_empty()),
                        "{what}"
                    );
                }
            };
            let id = |i: usize| format!("n{i}");
            // The values come one by one, then go and come back one by one across history cuts.
            for &i in &order {
                g.add_node(&id(i)).unwrap();
                g.set_node_attr(&id(i), "val", values[i].to_string())
                    .unwrap();
                present.insert(i);
                check(&g.commit(""), &present);
            }
            for &i in &order {
                g.remove_node_attr(&id(i), "val").unwrap();
                present.remove(&i);
                let gone = g.commit("");
                check(&gone, &present);
                let cut = gone.without_history();
                check(&cut, &present);
                g = cut.branch();
                g.set_node_attr(&id(i), "val", values[i].to_string())
                    .unwrap();
                present.insert(i);
                check(&g.commit(""), &present);
            }
        }
    }
}

#[test]
fn limits_raise_clear_errors() {
    let mut g = Graph::directed();
    for i in 0..60 {
        g.add_node(&format!("v{i:02}")).unwrap();
    }
    for i in 0..59 {
        g.add_edge(&format!("v{i:02}"), &format!("v{:02}", i + 1), 1)
            .unwrap();
    }
    let s = g.commit("chain");
    let small = DatalogOptions::new().with_max_facts(1000);
    match Datalog::build_with(&s, TC, small) {
        Err(Error::LimitExceeded(m)) => assert!(m.contains("max_facts"), "{m}"),
        other => panic!("expected a fact limit error, got {other:?}"),
    }
    let tight = DatalogOptions::new().with_max_work(1000);
    match Datalog::build_with(&s, TC, tight) {
        Err(Error::LimitExceeded(m)) => assert!(m.contains("max_work"), "{m}"),
        other => panic!("expected a work limit error, got {other:?}"),
    }
    // Within the limits, the same program evaluates.
    let d = Datalog::build_with(&s, TC, DatalogOptions::new().with_max_facts(1770)).unwrap();
    assert_eq!(d.count("tc").unwrap(), 1770);
    // An update past the fact limit fails and leaves the index usable.
    let mut g2 = s.branch();
    g2.add_edge("v59", "v00", 1).unwrap();
    let cyc = g2.commit("cycle");
    assert!(matches!(d.at(&cyc), Err(Error::LimitExceeded(_))));
    assert_eq!(d.count("tc").unwrap(), 1770);
}

#[test]
fn the_conservative_policy_handles_insertions_into_monotone_programs() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    let tc = Datalog::build(&base, TC).unwrap();
    // Insertions: incremental.
    let mut ins = base.branch();
    ins.add_node("d").unwrap();
    ins.add_edge("c", "d", 1).unwrap();
    let v = tc.at(&ins.commit("")).unwrap();
    assert_eq!(v.mode(), UpdateMode::Incremental);
    assert_eq!(v.count("tc").unwrap(), 6);
    // A weight change does not touch edge/2: still incremental.
    let mut w = base.branch();
    w.set_weight("a", "b", 9).unwrap();
    assert_eq!(
        tc.at(&w.commit("")).unwrap().mode(),
        UpdateMode::Incremental
    );
    // A deletion on the way rebuilds with a reason, even if re-added later.
    let mut del = base.branch();
    del.remove_edge("a", "b").unwrap();
    let mid = del.commit("");
    del.add_edge("a", "b", 1).unwrap();
    let back = tc.at(&del.commit("")).unwrap();
    assert_eq!(back.mode(), UpdateMode::Rebuild);
    let reason = back.stats().reason.clone().unwrap();
    assert!(
        reason.contains("\"a\"") && reason.contains(&mid.version_id().to_string()),
        "{reason}"
    );
    // The dynamic policy repairs the same path incrementally.
    let dynamic = tc.with_policy(UpdatePolicy::Dynamic);
    assert_eq!(dynamic.at(&mid).unwrap().mode(), UpdateMode::Incremental);
    // Negation: the conservative policy rebuilds even for insertions.
    let neg = Datalog::build(&base, "src(X) :- node(X), !edge(_, X).").unwrap();
    let r = neg.at(&ins.head().unwrap()).unwrap();
    assert_eq!(r.mode(), UpdateMode::Rebuild);
    assert!(r.stats().reason.as_ref().unwrap().contains("negation"));
}

/// A random edit of what the snapshot relations read, on a graph of up to four nodes.
fn edit_anything(g: &mut Graph, rng: &mut Rng) {
    let (a, b) = (format!("n{}", rng.below(4)), format!("n{}", rng.below(4)));
    let label = ["A", "B"][rng.below(2)];
    let weight = 1 + rng.below(2) as u64;
    let _ = match rng.below(12) {
        0 => g.add_node(&a),
        1 => g.remove_node(&a),
        2 => g.set_node_attr(&a, "label", label),
        3 => g.set_node_attr(&a, "label", 1),
        4 => g.remove_node_attr(&a, "label"),
        5 => {
            let all = [Value::from("A"), Value::from("B"), Value::from(1)];
            let some: Vec<Value> = all.into_iter().filter(|_| rng.chance(60)).collect();
            g.set_node_attr(&a, "labels", Value::List(some.into()))
        }
        6 => g.remove_node_attr(&a, "labels"),
        _ if g.is_multigraph() => {
            let key = ["k", "k ", "k g", "k g h", "l g"][rng.below(5)];
            let attrs: Vec<(&str, Value)> = match rng.below(3) {
                0 => vec![("w", Value::from(label))],
                _ => Vec::new(),
            };
            match rng.below(4) {
                0 => g.remove_parallel_edge(&a, &b, key),
                1 => g.set_parallel_edge(&a, &b, key, weight, attrs),
                _ => g
                    .add_parallel_edge(&a, &b, Some(key), weight, attrs)
                    .map(drop),
            }
        }
        7 | 8 => g.add_edge(&a, &b, weight),
        9 => g.remove_edge(&a, &b),
        10 => g.set_weight(&a, &b, weight),
        _ if rng.chance(50) => g.set_edge_attr(&a, &b, "kind", label),
        _ => g.remove_edge_attr(&a, &b, "kind"),
    };
}

/// The conservative policy rebuilds exactly when a commit on the way deletes a fact of a relation
/// that the program reads, and names that commit: a later commit that brings the fact back does
/// not make up for it, and a change that deletes no fact is none.
#[test]
fn conservative_rebuilds_follow_the_facts_that_commits_delete() {
    const RELATIONS: [(&str, usize); 11] = [
        ("node", 1),
        ("edge", 2),
        ("edge", 3),
        ("attr", 3),
        ("eattr", 4),
        ("label", 2),
        ("pedge", 3),
        ("pedge", 4),
        ("triple", 3),
        ("quad", 4),
        ("pattr", 5),
    ];
    let programs = RELATIONS.map(|(r, n)| {
        let args: Vec<String> = (0..n).map(|i| format!("X{i}")).collect();
        format!("r({0}) :- {r}({0}).", args.join(", "))
    });
    let mut seen = BTreeSet::new();
    for seed in 1..=8u64 {
        let directed = seed % 2 == 0;
        let mut rng = Rng(seed * 7919);
        let mut g = match seed % 4 {
            0 | 1 => Graph::new_multi(directed),
            _ if directed => Graph::directed(),
            _ => Graph::undirected(),
        };
        for i in 0..4 {
            g.add_node(&format!("n{i}")).unwrap();
        }
        let mut versions: Vec<(Snapshot, Db, Vec<Datalog>)> = Vec::new();
        for _ in 0..40 {
            for _ in 0..1 + rng.below(2) {
                edit_anything(&mut g, &mut rng);
            }
            let s = g.commit("");
            let db = snapshot_db(&s);
            for first in versions.len().saturating_sub(3)..versions.len() {
                let mut path: Vec<(&Snapshot, &Db)> =
                    versions[first..].iter().map(|v| (&v.0, &v.1)).collect();
                path.push((&s, &db));
                for (i, (r, n)) in RELATIONS.into_iter().enumerate() {
                    let facts = |db: &Db| db.get(&key(r, n)).cloned().unwrap_or_default();
                    let culprit = path
                        .windows(2)
                        .find(|w| !facts(w[0].1).is_subset(&facts(w[1].1)))
                        .map(|w| w[1].0.version_id());
                    let moved = versions[first].2[i].at(&s).unwrap();
                    let reason = moved.stats().reason.clone().unwrap_or_default();
                    let what = format!("seed {seed}, {}: {reason}", programs[i]);
                    match culprit {
                        None => assert_eq!(moved.mode(), UpdateMode::Incremental, "{what}"),
                        Some(id) => {
                            assert_eq!(moved.mode(), UpdateMode::Rebuild, "{what}");
                            assert!(reason.contains(&format!("in version {id} (")), "{what}");
                        }
                    }
                    let want: Vec<Vec<Term>> = facts(&db).into_iter().collect();
                    assert_eq!(moved.relation("r").unwrap(), want, "{what}");
                    seen.insert((r, n, culprit.is_some()));
                }
            }
            let build = |p: &String| Datalog::build(&s, p).unwrap();
            let indexes = programs.iter().map(build).collect();
            versions.push((s, db, indexes));
        }
    }
    assert_eq!(seen.len(), 2 * RELATIONS.len(), "both outcomes for each");
}

/// Adds the paths numbered `paths`, of `length` nodes each.
fn add_paths(g: &mut Graph, paths: std::ops::Range<usize>, length: usize) {
    let node = |p: usize, i: usize| format!("p{p:03}n{i:03}");
    for p in paths {
        g.add_nodes((0..length).map(|i| node(p, i))).unwrap();
        g.add_edges((1..length).map(|i| (node(p, i - 1), node(p, i), 1)))
            .unwrap();
    }
}

/// Removes the arc into node `i` of every path in `paths`.
fn cut(g: &mut Graph, paths: std::ops::Range<usize>, i: usize) {
    for p in paths {
        g.remove_edge(&format!("p{p:03}n{:03}", i - 1), &format!("p{p:03}n{i:03}"))
            .unwrap();
    }
}

/// `at` gives the relations of a fresh index, twice in the same way. Returns the index and the
/// fresh one.
fn moved(d: &Datalog, s: &Snapshot) -> (Datalog, Datalog) {
    let (next, fresh) = (d.at(s).unwrap(), dynamic(s, d.program()));
    for (r, _) in d.relations() {
        assert_eq!(next.relation(&r).unwrap(), fresh.relation(&r).unwrap());
    }
    assert_eq!(next.stats(), d.at(s).unwrap().stats());
    let rebuilt = next.mode() == UpdateMode::Rebuild;
    assert_eq!(rebuilt, next.stats().reason.is_some());
    (next, fresh)
}

#[test]
fn facts_gained_are_no_reason_to_rebuild() {
    // An arc from the end of one path to the start of another doubles the closure. A full
    // evaluation has to derive the new half as well.
    let mut g = Graph::directed();
    add_paths(&mut g, 0..2, 120);
    let base = g.commit("two paths");
    g.add_edge("p000n119", "p001n000", 1).unwrap();
    let joined = g.commit("one path");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let d = dynamic(&base, TC).with_policy(policy);
        assert_eq!(d.count("tc").unwrap(), 2 * 120 * 119 / 2);
        let (next, _) = moved(&d, &joined);
        assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
        assert_eq!(next.stats().inserted_facts, 120 * 120);
    }
}

#[test]
fn an_update_that_undoes_most_of_a_result_gives_up_early() {
    // Three cuts leave a quarter of the 79,800 facts. Deleting the others one by one takes longer
    // than deriving that quarter, which shows after some of them, and long before the deletions have
    // cost as much as a full evaluation (17,280 facts and a third of the work).
    let mut g = Graph::directed();
    add_paths(&mut g, 0..1, 400);
    let d = dynamic(&g.commit("path"), TC);
    for i in [100, 200, 300] {
        cut(&mut g, 0..1, i);
    }
    let (next, fresh) = moved(&d, &g.commit("four paths"));
    let s = next.stats();
    let reason = s.reason.as_deref().unwrap();
    assert!(
        reason.contains("deleting facts of a recursive relation is expected to cost more")
            && reason.contains("of its 79800 facts have lost a derivation so far"),
        "{reason}"
    );
    assert!(s.overdeleted_facts < 79_800 / 6, "{s:?}");
    assert!(
        s.work - fresh.stats().work < d.stats().work / 4,
        "{s:?} against {:?}",
        fresh.stats()
    );
    // Cutting off the last nodes of the path costs a few facts, and stays an update.
    cut(&mut g, 0..1, 399);
    let (last, _) = moved(&next, &g.commit("one node less"));
    assert_eq!(last.mode(), UpdateMode::Incremental);
}

#[test]
fn facts_with_many_derivations_are_worth_checking() {
    // Every fact of this closure has up to a hundred derivations. Without a few arcs most of the
    // facts lose some, and nearly all of them keep others: checking them is much cheaper than
    // finding all derivations again. The first facts in doubt are single arcs, which do go.
    let mut g = Graph::directed();
    let node = |i: usize| format!("n{i:03}");
    g.add_nodes((0..100).map(node)).unwrap();
    for i in 0..100 {
        for j in (i + 1..i + 5).filter(|&j| j < 100) {
            g.add_edge(&node(i), &node(j), 1).unwrap();
        }
    }
    let base = g.commit("a wide path");
    let d = dynamic(
        &base,
        "tc(X, Y) :- edge(X, Y). tc(X, Z) :- tc(X, Y), tc(Y, Z).",
    );
    let edges = base.edges();
    for (cuts, seed) in [(3, 1), (8, 2), (32, 1), (32, 3), (32, 4), (32, 5)] {
        let (mut w, mut rng) = (base.branch(), Rng(seed));
        for _ in 0..cuts {
            let (u, v, _) = &edges[rng.below(edges.len())];
            let _ = w.remove_edge(u, v);
        }
        let (next, fresh) = moved(&d, &w.commit("some arcs less"));
        let (s, what) = (next.stats(), format!("{cuts} cuts, seed {seed}"));
        assert_eq!(next.mode(), UpdateMode::Incremental, "{what}: {s:?}");
        assert!(3 * s.work < 2 * fresh.stats().work, "{what}: {s:?}");
    }
}

#[test]
fn an_update_gives_up_on_a_join_that_loses_most_derivations_not_on_one_that_gains_them() {
    // A complete graph on 40 nodes without the arcs between nodes of the same parity has a quarter
    // of its paths of two arcs.
    let node = |i: usize| format!("n{i:02}");
    let arcs = || (0..40).flat_map(|u| (0..40).map(move |v| (u, v)));
    let mut g = Graph::directed();
    g.add_nodes((0..40).map(node)).unwrap();
    for (u, v) in arcs().filter(|(u, v)| u != v) {
        g.add_edge(&node(u), &node(v), 1).unwrap();
    }
    let same_parity = || arcs().filter(|(u, v)| u != v && (u + v) % 2 == 0);
    let d = dynamic(
        &g.commit("complete"),
        "hop(X, Z) :- edge(X, Y), edge(Y, Z).",
    );
    for (u, v) in same_parity() {
        g.remove_edge(&node(u), &node(v)).unwrap();
    }
    let (next, fresh) = moved(&d, &g.commit("bipartite"));
    let s = next.stats();
    let reason = s.reason.as_deref().unwrap();
    assert!(
        reason.contains("undoing derivations is expected to cost more than a full evaluation"),
        "{reason}"
    );
    let work = d.stats().work;
    assert!(s.work - fresh.stats().work < work / 3, "{s:?}");
    for (u, v) in same_parity() {
        g.add_edge(&node(u), &node(v), 1).unwrap();
    }
    let (again, _) = moved(&next, &g.commit("complete again"));
    assert_eq!(again.mode(), UpdateMode::Incremental, "{:?}", again.stats());
    assert!(again.stats().work > fresh.stats().work);
}

#[test]
fn updates_are_compared_with_the_version_they_start_from() {
    // Built on ten nodes, the index follows the growth to 100 paths with 19,000 facts.
    let mut g = Graph::directed();
    add_paths(&mut g, 0..1, 10);
    let mut d = dynamic(&g.commit("small"), TC);
    for step in 0..10 {
        add_paths(&mut g, 10 * step + 1..10 * step + 11, 20);
        d = moved(&d, &g.commit("grown")).0;
        assert_eq!(d.mode(), UpdateMode::Incremental, "{:?}", d.stats());
    }
    // Losing 1,500 of the facts is little for that version, though the last full evaluation was
    // one of 45 facts.
    let mut w = d.snapshot().branch();
    cut(&mut w, 1..16, 10);
    let (next, _) = moved(&d, &w.commit("some paths cut"));
    assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
    // An index that was built on the grown version follows it back to 40 paths. There 4,000 facts
    // are more than half of all.
    let mut d = dynamic(d.snapshot(), TC);
    for step in 0..12 {
        let paths = 5 * step + 1..5 * step + 6;
        g.remove_nodes(paths.flat_map(|p| (0..20).map(move |i| format!("p{p:03}n{i:03}"))))
            .unwrap();
        d = moved(&d, &g.commit("shrunk")).0;
        assert_eq!(d.mode(), UpdateMode::Incremental, "{:?}", d.stats());
    }
    cut(&mut g, 61..101, 10);
    let (next, _) = moved(&d, &g.commit("all paths cut"));
    assert_eq!(next.mode(), UpdateMode::Rebuild, "{:?}", next.stats());
}

#[test]
fn an_index_that_began_empty_knows_what_its_facts_cost() {
    // The only full evaluation is one of a version without arcs, as at the start of a stream.
    let check = |program: &str, paths: usize, length: usize, cuts: usize| {
        let mut g = Graph::directed();
        g.add_node("start").unwrap();
        let mut d = dynamic(&g.commit("no arcs"), program);
        for p in 0..paths {
            add_paths(&mut g, p..p + 1, length);
            d = d.at(&g.commit("a path more")).unwrap();
            assert_eq!(d.mode(), UpdateMode::Incremental, "{:?}", d.stats());
        }
        let half = length / 2;
        cut(&mut g, 0..cuts, half);
        let (next, _) = moved(&d, &g.commit("some paths cut in the middle"));
        let st = next.stats();
        let lost = (cuts * half * half) as u64;
        assert_eq!(
            (st.mode, st.deleted_facts),
            (UpdateMode::Incremental, lost),
            "{st:?}"
        );
    };
    // Here a fact has twenty derivations, as many as the insertions found.
    check(
        "tc(X, Y) :- edge(X, Y).  tc(X, Z) :- tc(X, Y), tc(Y, Z).",
        12,
        60,
        4,
    );
    // With negation, insertions do not tell. But every fact is derived and written once at least.
    check(
        &format!("{TC}  lonely(X) :- node(X), !edge(X, _), !edge(_, X)."),
        100,
        20,
        20,
    );
}

#[test]
fn joins_follow_the_sizes_of_what_they_read() {
    // 3,200 nodes in 16 groups, and a circle of arcs. All pairs of a group are 640,000, the arcs 3,200.
    let n = 3_200usize;
    let group = |i: usize| i64::try_from(i * 7 % 16).unwrap();
    let mut g = Graph::directed();
    for i in 0..n {
        let node = format!("n{i:04}");
        g.add_node(&node).unwrap();
        g.set_node_attr(&node, "k", group(i)).unwrap();
    }
    g.add_edges((0..n).map(|i| (format!("n{i:04}"), format!("n{:04}", (i * 5 + 16) % n), 1)))
        .unwrap();
    let s = g.commit("");
    let expected: BTreeSet<Vec<Term>> = (0..n)
        .map(|i| (i, (i * 5 + 16) % n))
        .filter(|(i, j)| group(*i) == group(*j))
        .map(|(i, j)| vec![format!("n{i:04}").into(), format!("n{j:04}").into()])
        .collect();
    assert!(!expected.is_empty());
    let atoms = ["edge(X, Y)", "attr(X, \"k\", K)", "attr(Y, \"k\", K)"];
    for order in [[0, 1, 2], [0, 2, 1], [1, 2, 0], [2, 0, 1]] {
        let body = order.map(|i| atoms[i]).join(", ");
        let d = dynamic(&s, &format!("p(X, Y) :- {body}."));
        assert!(d.stats().work < 40_000, "{body}: {:?}", d.stats());
        let found = d.relation("p").unwrap();
        assert_eq!(found, expected.iter().cloned().collect::<Vec<_>>());
        // The premises stand in the order of the rule, whatever is looked up first.
        let steps = d.explain("p", &found[0]).unwrap().unwrap();
        let StepKind::Rule { premises, .. } = &steps[0].kind else {
            panic!("{steps:?}")
        };
        let premises: Vec<&str> = premises.iter().map(|i| &*steps[*i].relation).collect();
        let written: Vec<&str> = order
            .iter()
            .map(|i| atoms[*i].split('(').next().unwrap())
            .collect();
        assert_eq!(premises, written);
    }
}

#[test]
fn an_arc_that_comes_and_goes_does_not_make_full_evaluations_dear() {
    // The arc to the hub closes no loop, but an update reads the 3,000 arcs from there to see that: on
    // average, a node has fewer arcs from it than to it.
    let program = "tc(X, Y) :- edge(X, Y, 1).  tc(X, Z) :- tc(X, Y), edge(Y, Z, 1).
                   loop(X) :- edge(X, Y, 2), edge(Y, Z, 2), edge(Z, X, 2).";
    let mut g = Graph::directed();
    add_paths(&mut g, 0..100, 20);
    g.add_nodes(["start", "hub", "sink"]).unwrap();
    g.add_edge("start", "sink", 2).unwrap();
    for i in 0..3_000 {
        let end = format!("end{i:04}");
        g.add_node(&end).unwrap();
        g.add_edge("hub", &end, 2).unwrap();
        g.add_edge(&end, "sink", 2).unwrap();
    }
    let mut d = dynamic(&g.commit("paths and a hub"), program);
    for _ in 0..60 {
        g.add_edge("start", "hub", 2).unwrap();
        d = d.at(&g.commit("comes")).unwrap();
        assert!(d.stats().work > 3_000, "{:?}", d.stats());
        g.remove_edge("start", "hub").unwrap();
        d = d.at(&g.commit("goes")).unwrap();
        assert_eq!(d.mode(), UpdateMode::Incremental, "{:?}", d.stats());
    }
    // A third of the closure goes, which costs an update more than deriving the rest.
    cut(&mut g, 0..60, 10);
    let (next, _) = moved(&d, &g.commit("most paths cut in the middle"));
    assert_eq!(next.mode(), UpdateMode::Rebuild, "{:?}", next.stats());
}

#[test]
fn an_update_stops_when_it_reads_a_relation_for_every_change_in_vain() {
    // No node has both an arc of weight 1 and one of weight 2, so a full evaluation reads the arcs of
    // weight 1 once, which are the fewest, and is done. An update begins with an arc of weight 3, which
    // is connected to neither of the others, and reads all of them for each.
    let body = "edge(X, Y, 1), edge(X, _, 2), edge(Z, _, 3)";
    let mut g = Graph::directed();
    add_paths(&mut g, 0..150, 20);
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 2), ("b", "c", 3)]).unwrap();
    for i in 0..3_500 {
        let other = format!("other{i:04}");
        g.add_node(&other).unwrap();
        g.add_edges([(other.as_str(), "a", 2), (&other, "b", 3)])
            .unwrap();
    }
    let nodes: Vec<String> = (0..100).map(|i| format!("z{i:03}")).collect();
    g.add_nodes(nodes.iter().map(String::as_str)).unwrap();
    let base = g.commit("base");
    g.add_edge("z000", "a", 3).unwrap();
    let one = g.commit("an arc");
    g.add_edges(nodes[1..].iter().map(|z| (z.as_str(), "a", 3)))
        .unwrap();
    let many = g.commit("a hundred arcs");
    g.remove_nodes(nodes.iter().map(String::as_str)).unwrap();
    let none = g.commit("without them");
    for program in [
        format!("pair(Y, Z) :- {body}."),
        format!("pair(Y, Z) :- {body}.  pair(Y, Z) :- pair(Z, Y)."),
        format!("n(C) :- C = count : {{ {body} }}."),
    ] {
        let (next, _) = moved(&dynamic(&base, &program), &one);
        assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
        for (from, to) in [(&one, &many), (&many, &none)] {
            let (next, fresh) = moved(&dynamic(from, &program), to);
            let stats = next.stats();
            assert_eq!(stats.mode, UpdateMode::Rebuild, "{stats:?}");
            assert!(
                stats.reason.as_ref().unwrap().contains("units of work"),
                "{stats:?}"
            );
            assert!(stats.work < 3 * fresh.stats().work, "{stats:?}");
        }
    }
    // With a relation for the part that is connected, there is nothing to read.
    let apart = "start(Y) :- edge(X, Y, 1), edge(X, _, 2).  pair(Y, Z) :- start(Y), edge(Z, _, 3).";
    let (next, _) = moved(&dynamic(&one, apart), &many);
    assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
    assert!(next.stats().work < 1_000, "{:?}", next.stats());
}

/// A hub with `n` arcs of weight 2 and as many of weight 3, to `x000`... and `y000`..., and an arc of
/// weight 1. The first `matching` of the latter nodes have an arc of weight 5 to where that begins.
/// Away from the hub there are another arc of weight 1 and of weight 5, some of weight 4, and nodes with one arc.
fn hub(n: usize, matching: usize) -> Graph {
    let mut g = Graph::directed();
    g.add_nodes(["hub", "a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "b", 5), ("hub", "c", 8)])
        .unwrap();
    g.add_edges([("b", "c", 1), ("a", "c", 5)]).unwrap();
    for i in 0..100 {
        let other = format!("other{i}");
        g.add_node(&other).unwrap();
        g.add_edge(&other, "a", if i < 5 { 4 } else { 10 }).unwrap();
    }
    for (kind, weight) in [("x", 2), ("y", 3)] {
        let nodes: Vec<String> = (0..n).map(|i| format!("{kind}{i:03}")).collect();
        g.add_nodes(nodes.iter().map(String::as_str)).unwrap();
        g.add_edges(nodes.iter().map(|v| ("hub", v.as_str(), weight)))
            .unwrap();
    }
    g.add_edges((0..matching).map(|i| (format!("y{i:03}"), "a".to_string(), 5)))
        .unwrap();
    g
}

/// The version of `g`, one with an arc more, and one without it again.
fn with_and_without(g: &mut Graph, arc: (&str, &str, u64)) -> [Snapshot; 3] {
    let before = g.commit("before");
    g.add_edge(arc.0, arc.1, arc.2).unwrap();
    let with = g.commit("with");
    g.remove_edge(arc.0, arc.1).unwrap();
    [before, with, g.commit("without")]
}

/// The pairs at a hub with an arc of weight 4 whose second node has an arc of weight 5 to `A`. A full
/// evaluation begins with the arc of weight 1 and comes to the few nodes that match. An update begins
/// with the arc of weight 4 and joins all arcs of weight 2 with all of weight 3.
const PAIRS_AT_HUBS: &str =
    "edge(A, B, 1), edge(H, X, 2), edge(H, Y, 3), edge(H, _, 4), edge(Y, A, 5)";

#[test]
fn one_changed_fact_takes_an_update_no_further_than_an_evaluation() {
    let check = |program: &str, from: &Snapshot, to: &Snapshot| {
        let d = dynamic(from, program);
        let (next, fresh) = moved(&d, to);
        let st = next.stats();
        assert_eq!(st.mode, UpdateMode::Rebuild, "{program}: {st:?}");
        // To join the arcs of the hub in pairs takes a million units, an evaluation some thousands.
        let evaluations = d.stats().work + fresh.stats().work;
        assert!(st.work < 3 * evaluations, "{program}: {st:?}");
    };
    let out = format!("out(X, Y) :- {PAIRS_AT_HUBS}.");
    let recursive = format!("{out}  out(X, Y) :- out(Y, X).");
    let aggregate = format!("n(C) :- C = count : {{ {PAIRS_AT_HUBS} }}.");
    let [before, with, without] = with_and_without(&mut hub(1_000, 0), ("hub", "a", 4));
    for program in [&out, &recursive, &aggregate] {
        check(program, &before, &with);
        check(program, &with, &without);
    }
    // The hub loses its derivation, and the search for another one is that join.
    let in_doubt = "p(H) :- edge(H, _, 4).  p(X) :- p(Y), edge(Y, X, 7).
         p(H) :- edge(A, _, 1), edge(H, X, 2), edge(H, Y, 3), edge(Y, A, 5).";
    check(in_doubt, &with, &without);
    // In an evaluation, `on` comes first, and each fact of `q` joins with nothing. An update joins `on`
    // with all of `p` and `q`.
    let rounds = "s(H) :- edge(H, _, 8).  s(H) :- r(H, H).  t(H) :- s(H).
         p(H, X) :- s(H), edge(H, X, 2).  q(H, Y) :- t(H), edge(H, Y, 3).
         on(H) :- edge(H, _, 4).  on(H) :- r(H, H).
         r(X, Y) :- on(H), p(H, X), q(H, Y), edge(Y, _).";
    check(rounds, &before, &with);
    check(rounds, &with, &without);
    // The few pairs that match do not make up for the others.
    for matching in [1, 10] {
        let [before, with, without] = with_and_without(&mut hub(1_000, matching), ("hub", "a", 4));
        check(&out, &before, &with);
        check(&out, &with, &without);
    }
    // One match changes the number of every `Y`, and counting for one reads all arcs of weight 2.
    let groups = "k(Y, C) :- edge(_, Y, 3),
             C = count : { edge(H, X, 2), edge(X, _, 9), edge(H, Y, 3) }.";
    let mut g = hub(1_000, 0);
    g.add_edges([("x000", "c", 9), ("b", "a", 9)]).unwrap();
    let [before, with, without] = with_and_without(&mut g, ("x001", "c", 9));
    check(groups, &before, &with);
    check(groups, &with, &without);
    // The facts of `q` are as old as the one of `p`, so they do not keep it. They may derive it again,
    // but only if some `X` has an arc of weight 5, and that is asked for each pair.
    let again = "p(H, K) :- pedge(H, _, K, 4).  q(X) :- pedge(_, X, _, 2).
         p(H, K) :- pedge(H, Y, _, 3), pedge(X, _, _, 5), q(X), pedge(H, X, K, 2).
         q(X) :- p(X, _), pedge(X, _, _, 6).";
    let simple = hub(1_000, 0).commit("simple");
    let mut g = Graph::new_multi(true);
    g.add_nodes(simple.nodes().iter().map(|v| &**v)).unwrap();
    let none = || Vec::<(&str, Value)>::new();
    for (u, v, w) in simple.edges() {
        g.add_parallel_edge(&u, &v, Some("k"), w, none()).unwrap();
    }
    // (An arc of weight 3 elsewhere, so that a node has fewer of these on average than of weight 2.)
    g.add_parallel_edge("a", "c", Some("l"), 3, none()).unwrap();
    g.add_parallel_edge("hub", "a", Some("k"), 4, none())
        .unwrap();
    let with = g.commit("with");
    g.remove_parallel_edge("hub", "a", "k").unwrap();
    check(again, &with, &g.commit("without"));
}

#[test]
fn one_changed_fact_that_gives_many_is_followed() {
    // A quarter of the pairs match.
    let [before, with, _] = with_and_without(&mut hub(200, 50), ("hub", "a", 4));
    let program = format!("out(X, Y) :- {PAIRS_AT_HUBS}.");
    let d = dynamic(&before, &program);
    let (next, _) = moved(&d, &with);
    let st = next.stats();
    assert_eq!(
        (st.mode, st.inserted_facts),
        (UpdateMode::Incremental, 10_000)
    );
    assert!(st.work > 5 * d.stats().work, "{st:?}");
}

#[test]
fn facts_in_doubt_may_take_more_than_a_search_in_vain() {
    // Twenty nodes lose their way from the root. To see that, each of three rules reads the 500 arcs to
    // each of them from nodes that are not reached either. That is one and a half times the work of an
    // evaluation, but reading along arcs is the cheap part of it.
    let mut g = Graph::directed();
    g.add_nodes(["root", "way", "new", "end"]).unwrap();
    let name = |kind: &'static str| move |i: usize| format!("{kind}{i:03}");
    g.add_nodes((0..20).map(name("lost"))).unwrap();
    g.add_nodes((0..500).map(name("other"))).unwrap();
    g.add_edges([("root", "way", 1), ("new", "end", 1)])
        .unwrap();
    for lost in (0..20).map(name("lost")) {
        g.add_edge("way", &lost, 1).unwrap();
        g.add_edges((0..500).map(|i| (name("other")(i), lost.clone(), 1)))
            .unwrap();
    }
    let program = "r(\"root\").  r(Y) :- r(X), edge(X, Y).
         r(Y) :- r(X), edge(X, Y), X != \"a\".  r(Y) :- r(X), edge(X, Y), X != \"b\".";
    let d = dynamic(&g.commit("before"), program);
    g.remove_edge("root", "way").unwrap();
    g.add_edge("root", "new", 1).unwrap();
    let (next, _) = moved(&d, &g.commit("another way"));
    let st = next.stats();
    assert_eq!(
        (st.mode, st.deleted_facts, st.inserted_facts),
        (UpdateMode::Incremental, 21, 2),
        "{st:?}"
    );
    assert!(
        2 * st.work > 2 * d.stats().work + d.stats().work / 2,
        "{st:?}"
    );
}

#[test]
fn one_changed_fact_that_takes_most_away_is_not_followed_to_the_end() {
    let [_, with, without] = with_and_without(&mut hub(200, 100), ("hub", "a", 4));
    let out = format!("out(X, Y) :- {PAIRS_AT_HUBS}.");
    for program in [&out, &format!("{out}  out(X, Y) :- out(Y, X).")] {
        let (next, fresh) = moved(&dynamic(&with, program), &without);
        let st = next.stats();
        assert_eq!(st.mode, UpdateMode::Rebuild, "{st:?}");
        // Of the 20,000 derivations through that arc.
        let undone = st.derivations - fresh.stats().derivations;
        assert!(undone < 10_000, "{program}: {st:?}");
    }
}

#[test]
fn changes_that_cost_more_than_a_full_evaluation_rebuild_at_once() {
    let check = |d: &Datalog, s: &Snapshot, why: &str| {
        let (next, fresh) = moved(d, s);
        let stats = next.stats();
        assert_eq!(stats.reason.as_deref(), Some(why));
        // Nothing was tried before.
        assert_eq!(stats.work, fresh.stats().work);
        assert_eq!(stats.changed_facts, 300);
    };
    let mut g = Graph::directed();
    add_paths(&mut g, 0..30, 20);
    let base = g.commit("paths");
    let mut w = base.branch();
    for i in 1..11 {
        cut(&mut w, 0..30, i);
    }
    let why = "applying 300 changed snapshot facts (300 deleted) is expected to cost more than a full \
               evaluation (the version before has 1140 facts)";
    check(
        &dynamic(&base, "from(X) :- edge(X, _)."),
        &w.commit("halved"),
        why,
    );
    // The first data of an index that began without any.
    let mut g = Graph::directed();
    g.add_node("start").unwrap();
    let d = dynamic(&g.commit("no arcs"), TC);
    add_paths(&mut g, 0..20, 16);
    let why = "applying 300 changed snapshot facts (0 deleted) is expected to cost more than a full \
               evaluation (the version before has 0 facts)";
    check(&d, &g.commit("paths"), why);
}

#[test]
fn losing_most_snapshot_facts_is_no_reason_to_rebuild_if_little_is_derived_from_them() {
    let mut g = Graph::directed();
    add_paths(&mut g, 0..1, 300);
    let things: Vec<String> = (0..2_000).map(|i| format!("thing{i:04}")).collect();
    g.add_nodes(&things).unwrap();
    for t in &things {
        g.set_node_attr(t, "note", "old").unwrap();
    }
    let program = format!("{TC}\nnoted(X, V) :- attr(X, \"note\", V).");
    let d = dynamic(&g.commit("noted"), &program);
    for t in &things {
        g.remove_node_attr(t, "note").unwrap();
    }
    let (next, fresh) = moved(&d, &g.commit("without notes"));
    let s = next.stats();
    assert_eq!((s.mode, s.changed_facts), (UpdateMode::Incremental, 2_000));
    assert!(20 * s.work < fresh.stats().work, "{s:?}");
}

#[test]
fn large_and_small_batches_give_fresh_results_whichever_way_is_taken() {
    let program = "tc(X, Y) :- edge(X, Y).
         tc(X, Z) :- tc(X, Y), edge(Y, Z).
         loop(X) :- tc(X, X).
         far(X, N) :- node(X), !loop(X), N = count : { tc(X, _) }.";
    let mut modes = [0, 0];
    for seed in 0..6 {
        let mut rng = Rng(100 + seed);
        let n = 90;
        let mut g = random_graph(seed, true, n, 200, seed % 2 == 0);
        let mut d = dynamic(&g.commit(""), program);
        for _ in 0..12 {
            let edges = d.snapshot().edges();
            for _ in 0..[1, 2, 5, 15, 40][rng.below(5)] {
                let (u, v, _) = &edges[rng.below(edges.len())];
                let _ = g.remove_edge(u, v);
            }
            let edits = [1, 5, 60][rng.below(3)];
            mutate(&mut g, &mut rng, n, edits);
            let s = g.commit("");
            let (next, _) = moved(&d, &s);
            modes[usize::from(next.mode() == UpdateMode::Rebuild)] += 1;
            for t in next.relation("tc").unwrap().into_iter().take(3) {
                assert!(next.explain("tc", &t).unwrap().is_some());
            }
            d = next;
        }
    }
    assert!(modes[0] > 15 && modes[1] > 5, "{modes:?}");
}

/// An index that follows a stream without end keeps the values of its own facts: each value goes
/// with the last version that holds it, while a version kept on the way still has its own.
#[test]
fn replaced_values_are_freed_with_the_versions_that_held_them() {
    let program = "now(V) :- attr(\"n\", \"v\", V).\nshout(U) :- now(V), U = upper(V).";
    let facts = |d: &Datalog| {
        let one = |r| strs(&d.relation(r).unwrap().concat());
        (one("now"), one("shout"))
    };
    let mut g = Graph::directed();
    g.add_node("n").unwrap();
    let mut s = g.commit("");
    let mut d = dynamic(&s, program);
    let mut kept = None;
    let mut values = Vec::new();
    for k in 0..2_000 {
        let value: Arc<str> = format!("value {k}").into();
        values.push(Arc::downgrade(&value));
        g = s.branch();
        g.set_node_attr("n", "v", Value::Str(value)).unwrap();
        s = g.commit("");
        d = d.at(&s).unwrap();
        assert_eq!(d.mode(), UpdateMode::Incremental);
        s = s.without_history();
        d = d.at(&s).unwrap();
        if k == 1_000 {
            kept = Some(d.clone());
        }
        g = s.branch();
        let alive = values.iter().filter(|v| v.strong_count() > 0).count();
        assert_eq!(alive, if k > 1_000 { 2 } else { 1 }, "after {k} values");
    }
    drop(g);
    let of = |k: u32| (vec![format!("value {k}")], vec![format!("VALUE {k}")]);
    assert_eq!(facts(&d), of(1_999));
    assert_eq!(facts(&kept.unwrap()), of(1_000));
}

#[test]
fn versions_share_storage_and_siblings_stay_independent() {
    let mut g = Graph::directed();
    let n = 20_000;
    for i in 0..n {
        g.add_node(&format!("v{i:05}")).unwrap();
    }
    for i in 0..n - 1 {
        g.add_edge(&format!("v{i:05}"), &format!("v{:05}", i + 1), 1)
            .unwrap();
    }
    let base = g.commit("chain");
    let program = "two(X, Z) :- edge(X, Y), edge(Y, Z).\nend(X) :- node(X), !edge(X, _).";
    let idx = dynamic(&base, program);
    let mut left = base.branch();
    left.add_edge("v00000", "v10000", 1).unwrap();
    let left = left.commit("left");
    let mut right = base.branch();
    right.remove_edge("v09999", "v10000").unwrap();
    let right = right.commit("right");
    let l = idx.at(&left).unwrap();
    let r = idx.at(&right).unwrap();
    for (x, s) in [(&l, &left), (&r, &right)] {
        assert_eq!(x.mode(), UpdateMode::Incremental);
        let fresh = dynamic(s, program);
        for rel in ["two", "end"] {
            assert_eq!(x.relation(rel).unwrap(), fresh.relation(rel).unwrap());
        }
        // A one-edge update copies a few paths of the persistent trees, not the relations.
        assert!(
            x.stats().copied_blocks < 60,
            "copied {}",
            x.stats().copied_blocks
        );
    }
    assert_eq!(l.count("two").unwrap(), n - 2 + 1);
    assert_eq!(r.count("two").unwrap(), n - 2 - 2);
    assert_eq!(r.count("end").unwrap(), 2);
    // The base index is unchanged and the siblings do not see each other's changes.
    assert_eq!(idx.count("two").unwrap(), n - 2);
    assert!(
        !r.contains("two", &[Term::from("v00000"), Term::from("v10001")])
            .unwrap()
    );
    // Relations an update did not touch are shared objects.
    let (shared, total) = idx.shared_relations(&l);
    assert!(shared >= 1 && shared < total, "{shared}/{total}");
}

#[test]
fn index_moves_are_checked() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let v1 = g.commit("");
    g.add_edge("a", "b", 1).unwrap();
    let v2 = g.commit("");
    let d2 = dynamic(&v2, TC);
    assert!(matches!(d2.at(&v1), Err(Error::NotDescendant { .. })));
    let other = Graph::directed().commit("");
    assert!(matches!(d2.at(&other), Err(Error::UnrelatedLineage)));
    assert_eq!(d2.at(&v2).unwrap().version_id(), v2.version_id());
    assert_eq!(d2.count("tc").unwrap(), 1);
    // Relation names and arities are checked.
    assert!(
        matches!(d2.relation("edge"), Err(Error::InvalidArgument(m)) if m.contains("snapshot"))
    );
    assert!(matches!(
        d2.relation("nope"),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        d2.contains("tc", &[Term::from("a")]),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(
        d2.explain("tc", &[Term::from("b"), Term::from("a")])
            .unwrap(),
        None
    );
    assert_eq!(d2.relations(), vec![("tc".into(), 2)]);
}

#[test]
fn change_feeds_compare_versions_of_one_program_in_one_lineage() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("base");
    let index = dynamic(&base, TC);
    let mut left = base.branch();
    left.add_edge("b", "c", 1).unwrap();
    let left = left.commit("left");
    let mut right = base.branch();
    right.add_edge("c", "d", 1).unwrap();
    right.set_weight("a", "b", 5).unwrap();
    let right = right.commit("right");
    let merged = merge(&left, &right, "both").unwrap();
    let (l, r) = (index.at(&left).unwrap(), index.at(&right).unwrap());
    let both = l.at(&merged).unwrap();
    let tc = |pairs: &[&str]| -> Vec<Vec<Term>> {
        let fact = |p: &&str| p.chars().map(|c| Term::from(c.to_string())).collect();
        pairs.iter().map(fact).collect()
    };
    for (old, new, added, removed) in [
        (&index, &both, vec!["ac", "ad", "bc", "bd", "cd"], vec![]),
        (&l, &both, vec!["ad", "bd", "cd"], vec![]),
        (&r, &both, vec!["ac", "ad", "bc", "bd"], vec![]),
        (&l, &r, vec!["cd"], vec!["ac", "bc"]),
        (&both, &index, vec![], vec!["ac", "ad", "bc", "bd", "cd"]),
        // Another policy and other limits compute the same facts.
        (
            &l,
            &Datalog::build(&right, TC).unwrap(),
            vec!["cd"],
            vec!["ac", "bc"],
        ),
    ] {
        let feed = old.changes(new).unwrap();
        assert_eq!(
            (&feed.added["tc"], &feed.removed["tc"]),
            (&tc(&added), &tc(&removed))
        );
        assert_eq!(feed.version_id, new.version_id());
    }
    let other = dynamic(&base, "tc(X, Y) :- edge(X, Y).");
    assert!(
        matches!(index.changes(&other), Err(Error::IndexMismatch(m)) if m.contains("programs"))
    );
    let foreign = dynamic(&g.commit("").without_history(), TC);
    assert!(
        index.changes(&foreign).unwrap().added["tc"].is_empty(),
        "the same lineage"
    );
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let foreign = dynamic(&g.commit(""), TC);
    assert!(matches!(
        index.changes(&foreign),
        Err(Error::UnrelatedLineage)
    ));
}

/// A fact that several steps use comes after all of them, so the list read backwards derives
/// every fact from facts it has met.
#[test]
fn explanations_list_shared_premises_after_every_use() {
    let g = Graph::directed().commit("");
    let d = dynamic(
        &g,
        "r(1). r(2) :- r(1). r(3) :- r(1), r(2). r(4) :- r(1), r(3), r(2).",
    );
    let steps: Vec<(Term, Vec<usize>)> = d
        .explain("r", &[Term::Int(4)])
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|s| match s.kind {
            StepKind::Rule { premises, .. } => (s.tuple[0].clone(), premises),
            _ => (s.tuple[0].clone(), Vec::new()),
        })
        .collect();
    let want: [(i64, Vec<usize>); 4] = [
        (4, vec![3, 1, 2]),
        (3, vec![3, 2]),
        (2, vec![3]),
        (1, vec![]),
    ];
    assert_eq!(steps, want.map(|(x, p)| (Term::from(x), p)));
}

#[test]
fn explanations_stay_well_founded_after_rederivation() {
    // A cycle a -> b -> c -> a plus a chain into it: after removing and re-adding edges,
    // facts are rederived with new ranks; every explanation still bottoms out in edges.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "s"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("s", "a", 1)])
        .unwrap();
    let v1 = g.commit("");
    let mut idx = dynamic(&v1, TC);
    for (i, edit) in [("s", "a"), ("b", "c"), ("s", "b")].iter().enumerate() {
        if g.has_edge(edit.0, edit.1) {
            g.remove_edge(edit.0, edit.1).unwrap();
        } else {
            g.add_edge(edit.0, edit.1, 1).unwrap();
        }
        if i == 1 {
            g.add_edge("s", "c", 1).unwrap();
        }
        idx = idx.at(&g.commit("")).unwrap();
        for f in idx.relation("tc").unwrap() {
            let steps = idx.explain("tc", &f).unwrap().unwrap();
            // Rule steps only point to later steps, and every leaf is an edge of the snapshot.
            for (k, st) in steps.iter().enumerate() {
                match &st.kind {
                    StepKind::Rule { premises, .. } => assert!(premises.iter().all(|p| *p > k)),
                    StepKind::Snapshot => {
                        let t = strs(&st.tuple);
                        assert!(g.has_edge(&t[0], &t[1]));
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
    }
}

#[test]
fn negated_changes_skip_wildcards_and_check_repeated_columns() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let d = dynamic(&g.commit(""), "p(X, X) :- node(X), !edge(X, X, _).");
    g.add_edge("a", "b", 7).unwrap();
    let d = d.at(&g.commit("ordinary edge")).unwrap();
    let pair = |x: &str| vec![Term::from(x), Term::from(x)];
    assert_eq!(d.relation("p").unwrap(), [pair("a"), pair("b")]);
    g.add_edge("a", "a", 9).unwrap();
    let d = d.at(&g.commit("loop")).unwrap();
    assert_eq!(d.stats().mode, UpdateMode::Incremental);
    assert_eq!(d.relation("p").unwrap(), [pair("b")]);
}

#[test]
fn work_counters_are_exact_on_a_tiny_graph() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        .unwrap();
    let v1 = g.commit("");
    let d1 = dynamic(&v1, TC);
    let s = d1.stats();
    assert_eq!(
        (s.mode, s.version_steps, s.inserted_facts, s.copied_blocks),
        (UpdateMode::Build, 0, 3, 0)
    );
    // Removing a -> c: tc(a, c) loses one of its two derivations; the other one, through
    // tc(a, b), has a premise of the same rank (both come from the first round), so tc(a, c) is
    // deleted, then rederived through b.
    g.remove_edge("a", "c").unwrap();
    let d2 = d1.at(&g.commit("")).unwrap();
    let s = d2.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(
        (
            s.version_steps,
            s.changed_facts,
            s.overdeleted_facts,
            s.rederived_facts
        ),
        (1, 1, 1, 1)
    );
    assert_eq!((s.inserted_facts, s.deleted_facts), (0, 0));
    // Adding c -> d: tc(c, d), and through the gained edge directly tc(b, d) and tc(a, d), all
    // in the first round; one more round finds nothing new.
    g.add_edge("c", "d", 1).unwrap();
    let d3 = d2.at(&g.commit("")).unwrap();
    let s = d3.stats();
    assert_eq!(
        (
            s.changed_facts,
            s.inserted_facts,
            s.deleted_facts,
            s.overdeleted_facts
        ),
        (1, 3, 0, 0)
    );
    assert_eq!(s.iterations, 1);
}

#[test]
fn facts_restored_in_later_rounds_count_as_rederived() {
    const RULES: &str = "r(\"n0\"). r(X) :- label(X, \"x\"). r(Y) :- r(X), edge(X, Y).";
    for n in [3u64, 9] {
        let mut g = Graph::directed();
        let node = |i: u64| format!("n{i}");
        for i in 0..n {
            g.add_node(&node(i)).unwrap();
        }
        for i in 1..n {
            g.add_edge(&node(i - 1), &node(i), 1).unwrap();
        }
        g.set_node_attr("n1", "label", "x").unwrap();
        let before = dynamic(&g.commit(""), RULES);
        g.remove_node_attr("n1", "label").unwrap();
        let after = before.at(&g.commit("")).unwrap();
        assert_eq!(after.relation("r").unwrap(), before.relation("r").unwrap());
        let s = after.stats();
        assert_eq!(
            (
                s.mode,
                s.overdeleted_facts,
                s.rederived_facts,
                s.deleted_facts,
                s.inserted_facts
            ),
            (UpdateMode::Incremental, n - 1, n - 1, 0, 0)
        );
    }
}

#[test]
fn the_facts_of_groups_count_in_an_update() {
    let mut g = Graph::undirected();
    let mut d = dynamic(&g.commit(""), "r(N) :- N = count : { node(_) }, N > 2.");
    assert_eq!((d.fact_count(), d.stats().inserted_facts), (0, 0));
    // The group comes, changes its value, changes it with a fact of `r`, and goes.
    let steps = [
        ("a", "", 1, 1, 0),
        ("b", "", 1, 1, 1),
        ("c", "", 2, 2, 1),
        ("", "b c", 1, 1, 2),
        ("", "a", 0, 0, 1),
    ];
    for (add, remove, facts, inserted, deleted) in steps {
        g.add_nodes(add.split_whitespace()).unwrap();
        for v in remove.split_whitespace() {
            g.remove_node(v).unwrap();
        }
        d = d.at(&g.commit("")).unwrap();
        let s = d.stats();
        assert_eq!(
            (s.mode, d.fact_count(), s.inserted_facts, s.deleted_facts),
            (UpdateMode::Incremental, facts, inserted, deleted),
            "+{add} -{remove}"
        );
    }
}

#[test]
fn deletion_keeps_facts_derived_from_lower_ranks() {
    // a -> b -> c -> d and a -> c. Removing b -> c: tc(a, c) keeps its first-round derivation
    // from edge(a, c), so it and tc(a, d) stay; only tc(b, c) and tc(b, d) are deleted, and
    // nothing has to be rederived.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1), ("a", "c", 1)])
        .unwrap();
    let d1 = dynamic(&g.commit(""), TC);
    g.remove_edge("b", "c").unwrap();
    let v2 = g.commit("");
    let d2 = d1.at(&v2).unwrap();
    let s = d2.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(
        (
            s.overdeleted_facts,
            s.rederived_facts,
            s.deleted_facts,
            s.inserted_facts
        ),
        (2, 0, 2, 0)
    );
    assert_eq!(pairs(&d2, "tc"), pairs(&dynamic(&v2, TC), "tc"));
    assert_eq!(pairs(&d2, "tc"), library_closure(&v2));
}

#[test]
fn deletion_drops_facts_that_only_support_each_other() {
    // s -> x, s -> y and the cycle x <-> y: tc(s, x) and tc(s, y) both come from the first
    // round and also derive each other through the cycle. Without the arcs out of s, neither
    // has a derivation left from a lower rank, so both go although each still "derives" the
    // other.
    let mut g = Graph::directed();
    g.add_nodes(["s", "x", "y"]).unwrap();
    g.add_edges([("s", "x", 1), ("s", "y", 1), ("x", "y", 1), ("y", "x", 1)])
        .unwrap();
    let d1 = dynamic(&g.commit(""), TC);
    g.remove_edge("s", "x").unwrap();
    g.remove_edge("s", "y").unwrap();
    let v2 = g.commit("");
    let d2 = d1.at(&v2).unwrap();
    assert_eq!(d2.mode(), UpdateMode::Incremental);
    assert_eq!(pairs(&d2, "tc"), library_closure(&v2));
    assert_eq!(
        (d2.stats().overdeleted_facts, d2.stats().deleted_facts),
        (2, 2)
    );
}

#[test]
fn a_plan_says_how_every_rule_is_evaluated() {
    // 40 nodes in a circle, half of them "even"; one is blocked.
    let mut g = Graph::directed();
    for i in 0..40 {
        let node = format!("n{i:02}");
        g.add_node(&node).unwrap();
        g.set_node_attr(&node, "k", i % 2).unwrap();
        g.set_node_attr(&node, "name", node.as_str()).unwrap();
    }
    g.add_edges((0..40).map(|i| (format!("n{i:02}"), format!("n{:02}", (i + 1) % 40), 1)))
        .unwrap();
    let s = g.commit("");
    let program = r#"reach(X, Y) :- edge(X, Y).
        far(X, N) :- node(X), N = count : { reach(X, Y), Y != X, !blocked(Y) }, N * 2 - 1 > (3 + 1) * 2.
        reach(X, Z) :- edge(Y, Z), reach(X, Y), !blocked(Y).
        blocked("n07"). blocked("n30").
        same(X, Y) :- attr(X, "k", K), attr(Y, "k", K), edge(X, Y).
        next(X, M) :- far(X, N), M = -N, !starts_with(X, "n1")."#;
    let options = DatalogOptions::new();
    let plan = datalog_explain(&s, program, options, true).unwrap();
    let index = Datalog::build(&s, program).unwrap();
    let stats = index.stats();
    assert_eq!(
        (plan.facts, plan.work, plan.rounds),
        (
            Some(index.fact_count()),
            Some(stats.work),
            Some(stats.iterations)
        )
    );
    // A rule comes after those that it reads, and every derivation belongs to one of them. (Those of
    // the aggregate are none of a rule.)
    let rule = |plan: &DatalogPlan, clause: usize| {
        let mut found = plan.rules.iter().filter(|r| r.clause == clause);
        found.next().cloned().unwrap()
    };
    let place = |clause| plan.rules.iter().position(|r| r.clause == clause);
    assert!(place(2) < place(1) && place(1) < place(6));
    assert!(plan.rules.iter().map(|r| r.work.unwrap()).sum::<u64>() < stats.work);
    for r in &plan.rules {
        assert_eq!(r.facts, Some(index.count(&r.relation).unwrap() as u64));
    }

    // From the new facts: every one of them is read once, and no arc from a blocked node is.
    let recursive = rule(&plan, 2);
    assert_eq!((recursive.recursive, recursive.rounds), (true, plan.rounds));
    let [new] = &recursive.steps[..] else {
        panic!("{recursive}")
    };
    assert_eq!((new.kind, new.part.as_str()), ("new", "reach(X, Y)"));
    let reached = index.count("reach").unwrap() as u64;
    assert_eq!((new.rows, new.tried), (Some(reached), Some(reached)));
    let kinds: Vec<_> = new
        .steps
        .iter()
        .map(|s| (s.kind, s.part.as_str(), s.access))
        .collect();
    assert_eq!(
        kinds,
        [
            ("negation", "!blocked(Y)", Some("fact")),
            ("atom", "edge(Y, Z)", Some("columns"))
        ]
    );
    let open = index.relation("reach").unwrap();
    let open = open
        .iter()
        .filter(|t| !matches!(t[1].as_str(), Some("n07" | "n30")))
        .count() as u64;
    assert_eq!(new.steps[1].tried, Some(open));
    assert_eq!(recursive.matches, Some(open));

    // The arc before the second attribute: not all pairs of nodes that have the same.
    let same = rule(&plan, 5);
    let order: Vec<&str> = same.steps.iter().map(|s| s.part.as_str()).collect();
    assert_eq!(
        order,
        ["attr(X, \"k\", K)", "edge(X, Y)", "attr(Y, \"k\", K)"]
    );
    let binds: Vec<String> = same.steps.iter().map(|s| s.binds.join(" ")).collect();
    assert_eq!(binds, ["X K", "Y", ""]);
    let estimates: Vec<_> = same.steps.iter().map(|s| s.estimate).collect();
    assert_eq!(estimates, [Some(40), Some(1), Some(1)]);
    assert_eq!(same.work, Some(40 + 40));
    assert_eq!((same.matches, same.facts), (Some(0), Some(0)));

    let far = rule(&plan, 1);
    let [node, count, test] = &far.steps[..] else {
        panic!("{far}")
    };
    assert_eq!((node.kind, node.rows), ("atom", Some(40)));
    assert_eq!(
        (count.kind, count.lookup.as_str()),
        ("aggregate", "the value for X")
    );
    let inner: Vec<&str> = count.steps.iter().map(|s| s.part.as_str()).collect();
    assert_eq!(inner, ["reach(X, Y)", "Y != X", "!blocked(Y)"]);
    assert_eq!(test.part, "N * 2 - 1 > (3 + 1) * 2");
    let parts: Vec<String> = rule(&plan, 6)
        .steps
        .iter()
        .map(|s| s.part.clone())
        .collect();
    assert_eq!(parts, ["far(X, N)", "M = -N", "!starts_with(X, \"n1\")"]);

    // Without a run nothing is counted, and what rules derive has no size.
    let least = options.with_max_work(400);
    let still = datalog_explain(&s, program, least, false).unwrap();
    assert!(datalog_explain(&s, program, least, true).is_err());
    assert_eq!((still.facts, still.work, still.rounds), (None, None, None));
    let same = rule(&still, 5);
    assert_eq!((same.matches, same.steps[0].tried), (None, None));
    assert_eq!(same.steps[1].part, "edge(X, Y)");
    assert_eq!(same.steps[0].estimate, Some(40));
    assert_eq!(rule(&still, 6).steps[0].estimate, None);
    let e = datalog_explain(&s, "p(X) :- q(X).", options, false).unwrap_err();
    assert!(matches!(e, Error::QuerySyntax { position: 8, .. }), "{e}");
}

/// A plan writes every rule in one line: its strings as they are, and without its comments.
#[test]
fn the_text_of_a_plan_keeps_strings_and_leaves_comments_out() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let program = "reach(X, Y) :- /* from\n here */ edge(X, Y).\n\
                   reach(X, Z) :-\n    reach(X, Y), // the first part\n    edge(Y, Z).\n\
                   note(X) :- attr(X, \"a   b // c\", 1).";
    let plan = datalog_explain(&g.commit(""), program, DatalogOptions::new(), false).unwrap();
    let text = plan.to_string();
    let mut rules: Vec<&str> = text.lines().filter(|line| line.contains(":-")).collect();
    rules.sort_unstable();
    let expected = [
        "note(X) :- attr(X, \"a   b // c\", 1).",
        "reach(X, Y) :- edge(X, Y).",
        "reach(X, Z) :- reach(X, Y), edge(Y, Z).",
    ];
    assert_eq!(rules, expected);
}

/// An index that begins on an empty graph guesses its plans. It has to look at the sizes again when the data
/// come, and when the large relation becomes the small one.
#[test]
fn plans_follow_the_sizes_of_the_relations() {
    let program = "a(Y, Z) :- edge(Y, Z, _), attr(Z, \"a\", 1).\n\
                   b(Y, Z) :- edge(Y, Z, _), attr(Z, \"b\", 1).\n\
                   both(X, Z) :- edge(X, Y, 1), a(Y, Z), b(Y, Z).\n\
                   most(X, N) :- node(X), N = count : { edge(X, Y, 1), a(Y, Z), b(Y, Z) }.\n\
                   far(X, W) :- both(X, Z), edge(Z, W, _).\n\
                   far(X, W) :- far(X, Y), edge(Y, W, _).";
    let mut g = Graph::directed();
    let mut moved = dynamic(&g.commit("empty"), program);
    g.add_nodes(["hub", "new"]).unwrap();
    let mut follow = |g: &mut Graph| {
        let s = g.commit("data");
        moved = moved.at(&s).unwrap();
        assert_eq!(moved.stats().mode, UpdateMode::Incremental);
        let fresh = dynamic(&s, program);
        for relation in ["a", "b", "both", "most", "far"] {
            let rows = |d: &Datalog| d.relation(relation).unwrap();
            assert_eq!(rows(&moved), rows(&fresh), "{relation}");
        }
        // What one more arc costs.
        let mut g = s.branch();
        g.add_edge("new", "hub", 1).unwrap();
        let next = g.commit("one more");
        [&moved, &fresh].map(|d| d.at(&next).unwrap().stats().work)
    };
    for i in 0..400 {
        let id = format!("n{i}");
        g.add_node(&id).unwrap();
        g.set_node_attr(&id, "a", 1).unwrap();
        if i % 100 == 0 {
            g.set_node_attr(&id, "b", 1).unwrap();
        }
        g.add_edge("hub", &id, 2).unwrap();
        if i % 20 == 0 {
            follow(&mut g);
        }
    }
    let [after, fresh] = follow(&mut g);
    assert!(after < 100 && fresh < 100, "{after} {fresh}");
    for i in 0..400 {
        let id = format!("n{i}");
        g.set_node_attr(&id, "b", 1).unwrap();
        if i % 100 != 0 {
            g.remove_node_attr(&id, "a").unwrap();
        }
        if i % 20 == 0 {
            follow(&mut g);
        }
    }
    let [after, fresh] = follow(&mut g);
    assert!(after < 100 && fresh < 100, "{after} {fresh}");
}
