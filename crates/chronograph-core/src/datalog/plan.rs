//! Join plans: in which order the atoms of a rule are looked up, and through which indexes.
//!
//! A program is planned twice. The compiler plans it without a snapshot, by the bound columns alone, which
//! shows that every body can be evaluated. A full evaluation then plans the rules of each stratum
//! again when everything they read from earlier strata is there, by the sizes that it finds. Updates keep
//! the plans of the last full evaluation. The order changes the work, never the facts.

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::cancel::{self, Ticker};

use super::compile::{
    Arg, Bind, Col, DeltaPlan, Expr, Lit, Program, RelId, RelInfo, RelKind, Step, StratumKind, Var,
};
use super::syntax::CmpOp;
use super::term::Id;
use super::tree::Tree;

/// The constants of an atom, `None` for its variables.
type Pattern = Vec<Option<Id>>;

/// The facts that fit the constants of an atom.
#[derive(Default)]
struct Fitting {
    facts: u64,
    /// The numbers of different values in the columns of join variables; 0 for the other columns, which
    /// are not counted.
    distinct: Vec<u64>,
}

/// The sizes of the relations that are complete.
pub(crate) struct Sizes {
    facts: Vec<Option<u64>>,
    /// Per relation, for the atoms that read it.
    fitting: Vec<BTreeMap<Pattern, Fitting>>,
    /// The largest relation that the stratum being planned reads: what is assumed of those that are not
    /// complete.
    largest: u64,
}

impl Sizes {
    /// Finds out which numbers the plans of `prog` need: those of bodies with several positive atoms, or
    /// of every body if `all`.
    pub(crate) fn new(prog: &Program, all: bool) -> Self {
        let mut sizes = Sizes {
            facts: vec![None; prog.rels.len()],
            fitting: prog.rels.iter().map(|_| BTreeMap::new()).collect(),
            largest: 1,
        };
        for rule in &prog.rules {
            let head = rule.head_args.iter().filter_map(|a| match a {
                Arg::Var(v) => Some(*v),
                Arg::Const(_) => None,
            });
            // What a recursion makes is not complete when its rules are planned.
            let own = prog.rels[rule.head].stratum;
            let complete = |rel: RelId| prog.rels[rel].stratum != own;
            sizes.need(&rule.lits, rule.nvars, head, complete, all);
        }
        for agg in &prog.aggs {
            let key = agg.key.iter().copied();
            sizes.need(&agg.lits, agg.nvars, key, |_| true, all);
        }
        sizes
    }

    fn need(
        &mut self,
        lits: &[Lit],
        nvars: usize,
        outer: impl Iterator<Item = Var>,
        complete: impl Fn(RelId) -> bool,
        all: bool,
    ) {
        let atoms = lits.iter().filter(|l| matches!(l, Lit::Pos { .. })).count();
        if atoms < 2 && !all {
            return;
        }
        let mut vars: Vec<Var> = outer.collect();
        lits.iter().for_each(|l| l.vars(&mut vars));
        let mut uses = vec![0u32; nvars];
        vars.iter().for_each(|v| uses[*v as usize] += 1);
        for lit in lits {
            let Lit::Pos { rel, args } = lit else {
                continue;
            };
            if !complete(*rel) {
                continue;
            }
            let found = self.fitting[*rel].entry(pattern(args)).or_default();
            found.distinct.resize(args.len(), 0);
            for (n, arg) in found.distinct.iter_mut().zip(args) {
                if let Arg::Var(v) = arg
                    && uses[*v as usize] > 1
                {
                    *n = 1;
                }
            }
        }
    }

    /// Takes the sizes of a complete relation, in one pass over its facts.
    pub(crate) fn measure(&mut self, rel: RelId, facts: &Tree<u64>) {
        self.facts[rel] = Some(facts.len() as u64);
        if self.fitting[rel].is_empty() {
            return;
        }
        struct Count<'a> {
            of: &'a mut Fitting,
            /// The columns whose values are counted, with the values.
            values: Vec<(usize, Vec<Id>)>,
        }
        // The atoms with constants in the same columns, by the constants.
        type Group<'a> = HashMap<Vec<Id>, Count<'a>>;
        let mut groups: Vec<(Vec<usize>, Group<'_>)> = Vec::new();
        for (pattern, of) in &mut self.fitting[rel] {
            let cols: Vec<usize> = (0..pattern.len())
                .filter(|c| pattern[*c].is_some())
                .collect();
            let key: Vec<Id> = pattern.iter().flatten().copied().collect();
            let values = (0..pattern.len()).filter(|c| of.distinct[*c] > 0);
            let values = values.map(|c| (c, Vec::new())).collect();
            let count = Count { of, values };
            match groups.iter_mut().find(|(c, _)| *c == cols) {
                Some((_, group)) => {
                    group.insert(key, count);
                }
                None => groups.push((cols, HashMap::from([(key, count)]))),
            }
        }
        let ticker = Ticker::new();
        let mut key = Vec::new();
        facts.scan(&[], &mut |t, _| {
            ticker.tick();
            for (cols, group) in &mut groups {
                key.clear();
                key.extend(cols.iter().map(|c| t[*c]));
                let Some(count) = group.get_mut(&key) else {
                    continue;
                };
                count.of.facts += 1;
                for (c, values) in &mut count.values {
                    if values.last() != Some(&t[*c]) {
                        values.push(t[*c]);
                    }
                }
            }
            true
        });
        for count in groups
            .into_iter()
            .flat_map(|(_, group)| group.into_values())
        {
            for (c, mut values) in count.values {
                cancel::sort_by(&mut values, Ord::cmp);
                values.dedup();
                count.of.distinct[c] = values.len().max(1) as u64;
            }
        }
    }

    /// About how many facts fit an atom for one binding of the bound variables: those that fit its
    /// constants, spread evenly over the values of each bound column. The flag is unset for a
    /// relation that is not complete: such a one is assumed to be as large as the largest that the
    /// stratum reads.
    fn estimate(&self, rel: RelId, args: &[Arg], bound: &[bool]) -> (f64, bool) {
        let Some(facts) = self.facts[rel] else {
            let free = args.iter().filter(|a| !is_bound(a, bound)).count();
            let part = free as f64 / args.len().max(1) as f64;
            // (Rounded, because the last digits of a power depend on the platform.)
            return ((self.largest as f64).powf(part).round(), false);
        };
        let Some(found) = self.fitting[rel].get(&pattern(args)) else {
            return (facts as f64, true);
        };
        let mut n = found.facts as f64;
        for (arg, distinct) in args.iter().zip(&found.distinct) {
            if matches!(arg, Arg::Var(v) if bound[*v as usize]) {
                n /= (*distinct).max(1) as f64;
            }
        }
        (n, true)
    }
}

fn pattern(args: &[Arg]) -> Pattern {
    args.iter()
        .map(|a| match a {
            Arg::Const(c) => Some(*c),
            Arg::Var(_) => None,
        })
        .collect()
}

/// Plans the rules or the aggregate of a stratum by the sizes of what it reads.
pub(crate) fn plan_stratum(prog: &mut Program, stratum: usize, sizes: &mut Sizes) {
    let Program {
        rels,
        rules,
        aggs,
        strata,
        ..
    } = prog;
    let stratum = &strata[stratum];
    let read = stratum.reads.iter().filter_map(|r| sizes.facts[*r]).max();
    let any = || sizes.facts.iter().copied().flatten().max();
    sizes.largest = read.or_else(any).unwrap_or(1).max(1);
    let mut planner = Planner {
        rels,
        sizes: Some(sizes),
    };
    let ticker = Ticker::new();
    if let StratumKind::Aggregate(a) = stratum.kind {
        let agg = &mut aggs[a];
        agg.full = planner.full_plan(&agg.lits, agg.nvars);
        agg.group = planner.bound_plan(
            &agg.lits,
            agg.nvars,
            None,
            agg.key.iter().map(|v| Arg::Var(*v)),
        );
        for (i, delta) in agg.deltas.iter_mut().enumerate() {
            if delta.is_some() {
                *delta = Some(planner.delta_plan(&agg.lits, i, agg.nvars));
            }
        }
    }
    for &r in &stratum.rules {
        ticker.tick();
        let rule = &mut rules[r];
        rule.full = planner.full_plan(&rule.lits, rule.nvars);
        rule.bound =
            planner.bound_plan(&rule.lits, rule.nvars, None, rule.head_args.iter().copied());
        for (i, delta) in rule.deltas.iter_mut().enumerate() {
            if delta.is_some() {
                *delta = Some(planner.delta_plan(&rule.lits, i, rule.nvars));
            }
        }
    }
}

/// Plans bodies, and registers the indexes that the plans read.
pub(super) struct Planner<'a> {
    pub(super) rels: &'a mut [RelInfo],
    /// `None` before there is a snapshot.
    pub(super) sizes: Option<&'a Sizes>,
}

/// How soon an atom is looked up; the least comes first.
#[derive(PartialEq, PartialOrd)]
struct Rank {
    /// Fully bound, then connected to a bound variable or with one fact at most, then the others: they
    /// multiply what is there.
    class: u8,
    estimate: f64,
    /// Without sizes, and where they are equal: more bound columns first, then snapshot relations,
    /// which are usually smaller than derived ones (a node's arcs rather than everything it reaches).
    free: std::cmp::Reverse<usize>,
    derived: bool,
}

impl Planner<'_> {
    fn full_plan(&mut self, lits: &[Lit], nvars: usize) -> Vec<Step> {
        self.plan(lits, &mut vec![false; nvars], None)
            .expect("the compiler has planned this body")
    }

    fn rank(&self, rel: RelId, args: &[Arg], bound: &[bool]) -> Rank {
        let n = args.iter().filter(|a| is_bound(a, bound)).count();
        let (class, estimate) = match self.sizes {
            _ if n == args.len() => (0, 0.0),
            None => (1, 0.0),
            Some(sizes) => {
                let (estimate, _) = sizes.estimate(rel, args, bound);
                let connected = |a: &Arg| matches!(a, Arg::Var(v) if bound[*v as usize]);
                let class = if estimate <= 1.0 || args.iter().any(connected) {
                    1
                } else {
                    2
                };
                (class, estimate)
            }
        };
        Rank {
            class,
            estimate,
            free: std::cmp::Reverse(n),
            derived: !matches!(self.rels[rel].kind, RelKind::Snapshot(_)),
        }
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
    /// (in written order); otherwise the positive atom of the least [`Rank`] is scanned (ties in
    /// written order). `Err(literal)` if no literal can run:
    /// the body is not range-restricted.
    pub(super) fn plan(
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
            let mut best: Option<(usize, Rank)> = None;
            for (k, &i) in todo.iter().enumerate() {
                if let Lit::Pos { rel, args } = &lits[i] {
                    let rank = self.rank(*rel, args, bound);
                    if best.as_ref().is_none_or(|(_, least)| rank < *least) {
                        best = Some((k, rank));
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
        let known = |(n, known)| if known { Some(n) } else { None };
        let estimate = self
            .sizes
            .and_then(|sizes| known(sizes.estimate(rel, args, bound)));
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
            estimate,
        }
    }

    /// The plan started from the changes of literal `i`.
    pub(super) fn delta_plan(&mut self, lits: &[Lit], i: usize, nvars: usize) -> DeltaPlan {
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
    pub(super) fn bound_plan(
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
}

fn is_bound(a: &Arg, bound: &[bool]) -> bool {
    match a {
        Arg::Const(_) => true,
        Arg::Var(v) => bound[*v as usize],
    }
}
