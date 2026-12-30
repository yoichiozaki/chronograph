//! [`datalog_explain`]: the join plans of a program, read off the plans that the evaluation runs.
//!
//! Nothing here decides anything. With `run`, the evaluation notes what its steps do in a [`Trace`] that
//! exists only then.

use std::fmt;
use std::sync::Arc;

use super::DatalogOptions;
use super::compile::{Arg, Expr, Lit, Program, RelId, Step, StratumKind, Var, compile};
use super::eval::{self, Body, Counters, Limits, Run, Stop, Trace, Watch};
use super::syntax::{AggFn, BinOp, CmpOp};
use crate::error::Result;
use crate::graph::Snapshot;
use crate::plan::{PlanStep, short};

/// How a Datalog program is evaluated: for each rule the order in which its atoms are looked up.
///
/// The text form (`to_string`) has the text of each rule and below it one line for each step. It is for
/// people: later versions may word it differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatalogPlan {
    /// The rules in the order in which they are evaluated: those that a rule reads the facts of come
    /// before it.
    pub rules: Vec<RulePlan>,
    /// How many facts the program derived, as [`Datalog::fact_count`](super::Datalog::fact_count), if it
    /// was run.
    pub facts: Option<u64>,
    /// The work of the whole evaluation, as in [`DatalogStats`](super::DatalogStats), if it was run. It is
    /// more than that of the rules: reading the relations of the snapshot and storing the facts are parts of it.
    pub work: Option<u64>,
    /// The rounds of all recursive rules, `iterations` in [`DatalogStats`](super::DatalogStats), if the
    /// program was run.
    pub rounds: Option<u64>,
}

/// How one rule of a [`DatalogPlan`] is evaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulePlan {
    /// The relation that it derives.
    pub relation: String,
    /// The number of its clause in the program, from 0.
    pub clause: usize,
    /// The rule as it is written.
    pub text: String,
    /// Whether it reads facts that depend on its own. It is then evaluated from the new facts of each
    /// round: `steps` has one step of the kind `"new"` for each atom that such facts may stand for, and
    /// the other literals are its `steps`.
    pub recursive: bool,
    /// The literals of the body in the order in which they are looked up.
    pub steps: Vec<PlanStep>,
    /// How often the whole body held, if the program was run. The same fact may come from many matches.
    pub matches: Option<u64>,
    /// How many facts its relation has in the end, those of other rules included, if the program was run.
    pub facts: Option<u64>,
    /// What it read, its aggregates included, if the program was run.
    pub work: Option<u64>,
    /// How many rounds its relation took, if it is recursive and the program was run. (Relations
    /// that depend on each other share their rounds.)
    pub rounds: Option<u64>,
}

impl fmt::Display for DatalogPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for rule in &self.rules {
            writeln!(f, "{rule}")?;
        }
        write!(f, "{} rule{}", self.rules.len(), plural(self.rules.len()))?;
        if let (Some(facts), Some(work), Some(rounds)) = (self.facts, self.work, self.rounds) {
            write!(f, ": facts {facts}, work {work}, rounds {rounds}")?;
        }
        Ok(())
    }
}

/// The text of the rule and its steps, one in a line.
impl fmt::Display for RulePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words: Vec<&str> = self.text.split_whitespace().collect();
        write!(f, "{}", words.join(" "))?;
        if let (Some(matches), Some(facts), Some(work)) = (self.matches, self.facts, self.work) {
            let (name, es) = (&self.relation, if matches == 1 { "" } else { "es" });
            write!(f, "  [{matches} match{es}, {name}: {facts}, work {work}")?;
            if let Some(rounds) = self.rounds {
                write!(f, ", {rounds} round{}", plural(rounds as usize))?;
            }
            write!(f, "]")?;
        }
        // (On a list of its own: an aggregate may stand in another one.)
        let mut open: Vec<(usize, &PlanStep)> = self.steps.iter().rev().map(|s| (1, s)).collect();
        while let Some((depth, step)) = open.pop() {
            write!(f, "\n{:1$}{step}", "", 2 * depth)?;
            open.extend(step.steps.iter().rev().map(|s| (depth + 1, s)));
        }
        Ok(())
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// How [`datalog`](super::datalog()) evaluates `program` on `snapshot`: for each rule the order of its
/// atoms, how each finds its facts and about how many there are for each match of the steps before it.
/// With `run` the program is evaluated, and every step has the number of matches that it gave and of facts
/// that it read.
///
/// Without `run` no rule is evaluated: only the relations of the snapshot are read, and the facts that
/// the program lists. The sizes of what the rules derive are not known then, so an evaluation, which
/// knows them, may choose another order: the plan with `run` is the one that was used.
///
/// The errors are those of [`Datalog::build_with`](super::Datalog::build_with), with the same limits. The
/// `policy` of `options` is about updates and changes nothing here.
///
/// ```
/// use chronograph_core::Graph;
/// use chronograph_core::datalog::{DatalogOptions, datalog_explain};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 5)])?;
/// let program = "far(X, Z) :- edge(X, Y), edge(Y, Z, W), W > 2.";
/// let plan = datalog_explain(&g.commit("v1"), program, DatalogOptions::new(), true)?;
/// assert_eq!(plan.to_string(), "\
/// far(X, Z) :- edge(X, Y), edge(Y, Z, W), W > 2.  [1 match, far: 1, work 5]
///   edge(X, Y)  <- every fact, 3 candidates  [3 rows from 3]
///   edge(Y, Z, W)  <- facts with Y, 1 candidate  [2 rows from 2]
///   W > 2  [1 row]
/// 1 rule: facts 1, work 15, rounds 0");
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn datalog_explain(
    snapshot: &Snapshot,
    program: &str,
    options: DatalogOptions,
    run: bool,
) -> Result<DatalogPlan> {
    let program = compile(program)?;
    let limits = Limits {
        max_facts: options.max_facts,
        max_work: options.max_work,
        forecast: None,
    };
    let (mut c, mut trace) = (Counters::default(), Trace::default());
    let watch = if run {
        Watch::Run(&mut trace)
    } else {
        Watch::Plans
    };
    let (prog, store) =
        eval::evaluate(&program, limits, &mut c, snapshot, watch).map_err(|stop| match stop {
            Stop::Fail(e) => e,
            Stop::Full => eval::too_many_values(),
            Stop::Rebuild(_) => unreachable!("a full evaluation is no update"),
        })?;
    let e = Explain {
        prog: &prog,
        trace: run.then_some(&trace),
    };
    let mut rules = Vec::with_capacity(prog.rules.len());
    for (i, stratum) in prog.strata.iter().enumerate() {
        let rounds = (run && stratum.kind == StratumKind::Recursive).then(|| trace.rounds(i));
        for &r in &stratum.rules {
            let facts = run.then(|| store.rels[prog.rules[r].head].len() as u64);
            rules.push(e.rule(r, facts, rounds));
        }
    }
    Ok(DatalogPlan {
        rules,
        facts: run.then(|| store.derived(&prog)),
        work: run.then_some(c.work),
        rounds: run.then_some(c.iterations),
    })
}

struct Explain<'a> {
    prog: &'a Program,
    trace: Option<&'a Trace>,
}

/// A body with the names of its variables.
#[derive(Clone, Copy)]
struct Scope<'a> {
    lits: &'a [Lit],
    names: &'a [Option<Arc<str>>],
}

impl Explain<'_> {
    fn rule(&self, r: usize, facts: Option<u64>, rounds: Option<u64>) -> RulePlan {
        let rule = &self.prog.rules[r];
        let scope = Scope {
            lits: &rule.lits,
            names: &rule.names,
        };
        let recursive = rule.recursive.contains(&true);
        let mut bodies = Vec::new();
        let steps = if recursive {
            let mut steps = Vec::new();
            for (i, _) in rule.recursive.iter().enumerate().filter(|(_, r)| **r) {
                let plan = rule.deltas[i].as_ref().expect("planned");
                let body = Body::Delta(r, i);
                bodies.push(body);
                let Lit::Pos { rel, args } = &rule.lits[i] else {
                    unreachable!("recursive literals are positive atoms")
                };
                let mut bound = vec![false; rule.nvars];
                steps.push(PlanStep {
                    kind: "new",
                    part: self.atom(*rel, args.iter().map(Some), scope),
                    binds: bind(args.iter().filter_map(var), &mut bound, scope),
                    access: Some("new"),
                    lookup: "the new facts of each round".into(),
                    rows: self.count(body, |run| run.reached[0]),
                    tried: self.count(body, |run| run.started),
                    steps: self.steps(&plan.steps, body, scope, &mut bound),
                    ..PlanStep::default()
                });
            }
            steps
        } else {
            bodies.push(Body::Rule(r));
            self.steps(
                &rule.full,
                Body::Rule(r),
                scope,
                &mut vec![false; rule.nvars],
            )
        };
        let matches = |body: &Body| self.count(*body, |run| run.reached[run.read.len()]);
        let matches = bodies.iter().filter_map(matches).sum();
        let aggregates = rule.lits.iter().filter_map(|l| match l {
            Lit::Agg { agg, .. } => Some(Body::Aggregate(*agg)),
            _ => None,
        });
        // (An aggregate may stand in the body of another one.)
        let mut open: Vec<Body> = aggregates.collect();
        while let Some(body) = open.pop() {
            bodies.push(body);
            if let Body::Aggregate(a) = body {
                open.extend(self.prog.aggs[a].lits.iter().filter_map(|l| match l {
                    Lit::Agg { agg, .. } => Some(Body::Aggregate(*agg)),
                    _ => None,
                }));
            }
        }
        let work = bodies
            .iter()
            .filter_map(|body| self.count(*body, |run| run.work))
            .sum();
        RulePlan {
            relation: self.prog.rels[rule.head].name.to_string(),
            clause: rule.clause,
            text: self.prog.clause_text(rule.clause).to_owned(),
            recursive,
            steps,
            matches: self.trace.map(|_| matches),
            facts,
            work: self.trace.map(|_| work),
            rounds,
        }
    }

    /// A number of a run: 0 if the body never ran, `None` if the program did not.
    fn count(&self, body: Body, of: impl Fn(&Run) -> u64) -> Option<u64> {
        self.trace.map(|t| t.of(body).map_or(0, of))
    }

    fn steps(
        &self,
        steps: &[Step],
        body: Body,
        scope: Scope<'_>,
        bound: &mut [bool],
    ) -> Vec<PlanStep> {
        let step = |(k, step)| PlanStep {
            rows: self.count(body, |run| run.reached[k + 1]),
            ..self.step(k, step, body, scope, bound)
        };
        steps.iter().enumerate().map(step).collect()
    }

    fn step(
        &self,
        k: usize,
        step: &Step,
        body: Body,
        scope: Scope<'_>,
        bound: &mut [bool],
    ) -> PlanStep {
        match step {
            Step::Scan {
                lit,
                rel,
                prefix,
                estimate,
                ..
            } => {
                let Lit::Pos { args, .. } = &scope.lits[*lit] else {
                    unreachable!("scans are of positive atoms")
                };
                let (access, lookup) = self.lookup(*rel, prefix, scope);
                PlanStep {
                    kind: "atom",
                    part: self.atom(*rel, args.iter().map(Some), scope),
                    binds: bind(args.iter().filter_map(var), bound, scope),
                    access: Some(access),
                    lookup,
                    estimate: estimate.map(|n| n.ceil() as u64),
                    tried: self.count(body, |run| run.read[k]),
                    ..PlanStep::default()
                }
            }
            Step::Neg {
                lit, rel, prefix, ..
            } => {
                let Lit::Neg { args, .. } = &scope.lits[*lit] else {
                    unreachable!("a negated atom")
                };
                let (access, lookup) = self.lookup(*rel, prefix, scope);
                PlanStep {
                    kind: "negation",
                    part: format!(
                        "!{}",
                        self.atom(*rel, args.iter().map(Option::as_ref), scope)
                    ),
                    access: Some(access),
                    lookup: format!("not {lookup}"),
                    ..PlanStep::default()
                }
            }
            Step::Agg { agg, key, out, .. } => {
                let inner = &self.prog.aggs[*agg];
                let within = Scope {
                    lits: &inner.lits,
                    names: &inner.names,
                };
                let vars: Vec<String> = key.iter().map(|v| name(*v, scope)).collect();
                let group = if vars.is_empty() {
                    "the value".to_owned()
                } else {
                    format!("the value for {}", vars.join(", "))
                };
                PlanStep {
                    kind: "aggregate",
                    part: short(&self.aggregate(*agg, *out, scope)),
                    binds: bind([*out].into_iter(), bound, scope),
                    access: Some("group"),
                    lookup: group,
                    steps: self.steps(
                        &inner.full,
                        Body::Aggregate(*agg),
                        within,
                        &mut vec![false; inner.nvars],
                    ),
                    ..PlanStep::default()
                }
            }
            Step::Test { neg, test, args } => PlanStep {
                kind: "test",
                part: short(&self.test(*neg, test.name(), args, scope)),
                ..PlanStep::default()
            },
            Step::Cmp { op, lhs, rhs } => PlanStep {
                kind: "comparison",
                part: short(&self.comparison(*op, lhs, rhs, scope)),
                ..PlanStep::default()
            },
            Step::Assign { var, expr } => PlanStep {
                kind: "assignment",
                part: short(&format!(
                    "{} = {}",
                    name(*var, scope),
                    self.expr(expr, scope)
                )),
                binds: bind([*var].into_iter(), bound, scope),
                ..PlanStep::default()
            },
        }
    }

    /// How the facts are found that have these values in the bound columns.
    fn lookup(&self, rel: RelId, prefix: &[Arg], scope: Scope<'_>) -> (&'static str, String) {
        let values: Vec<String> = prefix.iter().map(|a| self.arg(a, scope)).collect();
        if values.len() == self.prog.rels[rel].arity {
            ("fact", "the fact".into())
        } else if values.is_empty() {
            ("all", "every fact".into())
        } else {
            ("columns", format!("facts with {}", values.join(", ")))
        }
    }

    fn arg(&self, arg: &Arg, scope: Scope<'_>) -> String {
        match arg {
            Arg::Var(v) => name(*v, scope),
            Arg::Const(c) => self.prog.consts[*c as usize].to_string(),
        }
    }

    fn atom<'b>(
        &self,
        rel: RelId,
        args: impl Iterator<Item = Option<&'b Arg>>,
        scope: Scope<'_>,
    ) -> String {
        let args: Vec<String> = args
            .map(|a| a.map_or_else(|| "_".into(), |a| self.arg(a, scope)))
            .collect();
        let name = &self.prog.rels[rel].name;
        if args.is_empty() {
            name.to_string()
        } else {
            format!("{name}({})", args.join(", "))
        }
    }

    fn aggregate(&self, agg: usize, out: Var, scope: Scope<'_>) -> String {
        let agg = &self.prog.aggs[agg];
        let within = Scope {
            lits: &agg.lits,
            names: &agg.names,
        };
        let func = match agg.func {
            AggFn::Count => "count",
            AggFn::Sum => "sum",
            AggFn::Min => "min",
            AggFn::Max => "max",
        };
        let of = agg.expr.as_ref().map(|e| self.expr(e, within));
        let of = of.map_or_else(String::new, |e| format!(" {e}"));
        let body: Vec<String> = agg.lits.iter().map(|l| self.literal(l, within)).collect();
        let (out, body) = (name(out, scope), body.join(", "));
        format!("{out} = {func}{of} : {{ {body} }}")
    }

    fn literal(&self, lit: &Lit, scope: Scope<'_>) -> String {
        match lit {
            Lit::Pos { rel, args } => self.atom(*rel, args.iter().map(Some), scope),
            Lit::Neg { rel, args } => {
                format!(
                    "!{}",
                    self.atom(*rel, args.iter().map(Option::as_ref), scope)
                )
            }
            Lit::Agg { agg, out, .. } => self.aggregate(*agg, *out, scope),
            Lit::Test { neg, test, args } => self.test(*neg, test.name(), args, scope),
            Lit::Cmp { op, lhs, rhs } => self.comparison(*op, lhs, rhs, scope),
        }
    }

    fn test(&self, neg: bool, name: &str, args: &[Expr], scope: Scope<'_>) -> String {
        format!(
            "{}{}",
            if neg { "!" } else { "" },
            self.call(name, args, scope)
        )
    }

    fn call(&self, name: &str, args: &[Expr], scope: Scope<'_>) -> String {
        let args: Vec<String> = args.iter().map(|a| self.expr(a, scope)).collect();
        format!("{name}({})", args.join(", "))
    }

    fn comparison(&self, op: CmpOp, lhs: &Expr, rhs: &Expr, scope: Scope<'_>) -> String {
        let op = match op {
            CmpOp::Eq => "=",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        };
        format!("{} {op} {}", self.expr(lhs, scope), self.expr(rhs, scope))
    }

    fn expr(&self, e: &Expr, scope: Scope<'_>) -> String {
        let sum = |rest: &[(BinOp, Expr)]| matches!(rest[0].0, BinOp::Add | BinOp::Sub);
        // An operand with its own operators needs parentheses, unless it is a product in a sum.
        let operand = |e: &Expr, in_sum: bool| match e {
            Expr::Chain(_, rest) if !in_sum || sum(rest) => format!("({})", self.expr(e, scope)),
            _ => self.expr(e, scope),
        };
        match e {
            Expr::Var(v) => name(*v, scope),
            Expr::Const(c) => self.prog.consts[*c as usize].to_string(),
            Expr::Neg(e) => format!("-{}", operand(e, false)),
            Expr::Chain(first, rest) => {
                let mut out = operand(first, sum(rest));
                for (op, e) in rest {
                    let op = match op {
                        BinOp::Add => "+",
                        BinOp::Sub => "-",
                        BinOp::Mul => "*",
                        BinOp::Div => "/",
                        BinOp::Mod => "%",
                    };
                    out.push_str(&format!(" {op} {}", operand(e, sum(rest))));
                }
                out
            }
            Expr::Call(f, args) => self.call(f.name(), args, scope),
        }
    }
}

fn name(v: Var, scope: Scope<'_>) -> String {
    scope.names[v as usize].as_deref().unwrap_or("_").to_owned()
}

fn var(arg: &Arg) -> Option<Var> {
    match arg {
        Arg::Var(v) => Some(*v),
        Arg::Const(_) => None,
    }
}

/// The names of the variables that were not bound before, which are now.
fn bind(vars: impl Iterator<Item = Var>, bound: &mut [bool], scope: Scope<'_>) -> Vec<String> {
    let new = vars.filter(|v| !std::mem::replace(&mut bound[*v as usize], true));
    let names: Vec<Option<&str>> = new.map(|v| scope.names[v as usize].as_deref()).collect();
    names.into_iter().flatten().map(str::to_owned).collect()
}
