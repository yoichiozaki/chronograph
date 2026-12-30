//! [`explain`]: the plan of a query, read off the operators and lookups that run it.
//!
//! Nothing here decides anything. The steps are those of the planned statement (`exec`), the choice
//! of a lookup is made by the function that a search calls (`Access::choose`), and the counts of a run
//! are noted by the matcher and the operators themselves, in a [`Trace`] that exists only then.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ptr;

use super::analysis::{is_fixed, parts};
use super::eval::{Cx, Scope};
use super::exec::{self, Layout, Op, Plan, Program, Reading};
use super::matcher::{ClausePlan, Step};
use super::seek::{Access, Choice, Seek, Way, types_in_words};
use super::standing;
use super::syntax::{
    self, BinOp, Clause, ClauseKind, Expr, NodePat, Shortest, SingleQuery, Span, one_line,
};
use super::update::{self, WriteOp};
use super::value::Slots;
use super::view::StateView;
use super::{QueryOptions, named_params};
use crate::attrs::Value;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::plan::{PlanStep, QueryPlan, short};

/// What [`explain_with`] does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExplainOptions {
    /// Whether to run the query too, and count what every step does.
    pub run: bool,
    /// The limit that the query is to run with (see [`QueryOptions::max_rows`]).
    pub max_rows: Option<u64>,
}

/// How [`query`](super::query) answers `text` on `snapshot`, without running it: the steps, and for
/// the start of every pattern how its nodes are found and how many there are. Of a statement for
/// [`execute`](super::execute) it shows the same, and names the clauses that change the graph: the
/// lookups are those on `snapshot`, before any change.
///
/// It fails like `query` or `execute` for a text or parameters that they refuse before they run. An index that
/// the choice needs and `snapshot` does not have is built and dropped again, which takes a pass over
/// the graph: later queries find everything as it was.
///
/// ```
/// use std::collections::BTreeMap;
/// use chronograph_core::{Graph, Value, query::explain};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["Tokyo", "Nagoya"])?;
/// g.add_edge("Tokyo", "Nagoya", 366)?;
/// g.set_node_attrs([("Tokyo", "pop", Value::Int(14))])?;
/// let s = g.commit("rail");
/// let plan = explain(&s, "MATCH (a {pop: 14})-->(b) RETURN id(b)", &BTreeMap::new())?;
/// assert_eq!(plan.steps[0].steps[0].access, Some("attribute"));
/// assert_eq!(plan.to_string(), "\
/// MATCH (a {pop: 14})-->(b)
///   (a {pop: 14})  <- attribute pop = 14, 1 candidate
///   -->(b)  <- neighbors of a
/// RETURN id(b)
/// standing query: maintained");
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn explain(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<QueryPlan> {
    explain_with(snapshot, text, params, &ExplainOptions::default())
}

/// [`explain`], which can also run the query and count what every step did. A run fails like the query,
/// and with `InvalidArgument` for a statement that changes the graph, as nothing is changed here.
pub fn explain_with(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
    options: &ExplainOptions,
) -> Result<QueryPlan> {
    let params = &*named_params(params)?;
    let stmt = syntax::parse(text, false)?;
    let mut clauses = stmt.parts.iter().flat_map(|part| &part.clauses);
    let writes = clauses.any(|clause| clause.kind.writes());
    if writes && options.run {
        return Err(Error::InvalidArgument(
            "explain changes nothing, so it cannot run a statement that changes the graph: leave out \
             `run` to see its plan"
                .to_owned(),
        ));
    }
    let limits = QueryOptions {
        max_rows: options.max_rows,
    };
    let mut program = exec::plan(&stmt, params, limits)?;
    if snapshot.is_multigraph() && program.parts.iter().any(update::merges_relationships) {
        return Err(Error::RequiresSimpleGraph);
    }
    let reading = program.reading_of(snapshot);
    let make = |r: &Reading| StateView::apart(snapshot, &r.kinds, r.dense);
    let (view, rows) = if options.run {
        program.trace = Some(Box::default());
        let (view, rows) = exec::on_a_view(&mut program, reading, make, |view, program| {
            exec::read(program, view, params)
        });
        (view, Some(rows?.len() as u64))
    } else {
        let dense = false;
        (make(&Reading { dense, ..reading }), None)
    };
    let cx = Cx {
        view: &view,
        params,
        program: Some(&program),
    };
    let walk = Walk {
        words: Words { text, cx: &cx },
        program: &program,
        asked: RefCell::default(),
    };
    let steps = walk.union(&stmt.parts, &program.parts, stmt.union_all, rows);
    let reason = if writes {
        Some("the statement changes the graph, and standing queries only read".to_owned())
    } else {
        standing::why_recomputed(&stmt)
    };
    let rebuilds = match reason {
        Some(_) => Vec::new(),
        None => standing::steps_that_rebuild(&stmt, &program),
    };
    let asked = walk.asked.borrow();
    let in_words = |(k, span)| format!("{} in {}", walk.words.part(span), asked[&k]);
    Ok(QueryPlan {
        steps,
        maintained: reason.is_none(),
        reason,
        rebuilds: rebuilds.into_iter().map(in_words).collect(),
    })
}

/// What the steps of a statement did in one run.
#[derive(Default)]
pub(crate) struct Trace {
    /// By the place in memory of the plan that a step belongs to, which stays where it is while the
    /// statement runs, and the number of the step there.
    steps: RefCell<HashMap<(usize, usize), Record>>,
}

/// The number under which the plan of a subquery counts how often it was asked.
const ASKED: usize = usize::MAX;

/// How many different choices of a step are told apart.
const MOST_CHOICES: usize = 8;

#[derive(Clone, Default)]
struct Record {
    rows: u64,
    tried: u64,
    /// What was decided, each once, without the numbers of nodes.
    choices: Vec<Choice>,
    /// The fewest and the most nodes that it left.
    left: Option<(usize, usize)>,
    /// At how many nodes the neighbors were asked for, and at how many the index of types gave them:
    /// with those that the pattern names, or by a condition.
    asked: u64,
    by_type: u64,
    by: BTreeSet<Option<usize>>,
}

impl Trace {
    fn note<P>(&self, plan: &P, step: usize, note: impl FnOnce(&mut Record)) {
        let key = (ptr::from_ref(plan).addr(), step);
        note(self.steps.borrow_mut().entry(key).or_default());
    }

    fn of<P>(&self, plan: &P, step: usize) -> Record {
        let key = (ptr::from_ref(plan).addr(), step);
        self.steps.borrow().get(&key).cloned().unwrap_or_default()
    }

    /// Step `i` of a pattern looks at one more candidate.
    pub(crate) fn note_tried(&self, plan: &ClausePlan<'_>, i: usize) {
        self.note(plan, i, |r| r.tried += 1);
    }

    /// Step `i` of a pattern goes on from one more node; the index of types gave its neighbors, if so
    /// by what [`super::seek::neighbors_by_type`] says.
    pub(crate) fn note_neighbors(
        &self,
        plan: &ClausePlan<'_>,
        i: usize,
        by: Option<Option<usize>>,
    ) {
        self.note(plan, i, |r| {
            r.asked += 1;
            r.by_type += u64::from(by.is_some());
            r.by.extend(by);
        });
    }

    /// Step `i` of `plan`, a clause or an operator, gives one more row.
    pub(crate) fn note_row<P>(&self, plan: &P, i: usize) {
        self.note(plan, i, |r| r.rows += 1);
    }

    pub(crate) fn note_rows(&self, plan: &Plan<'_>, i: usize, rows: u64) {
        self.note(plan, i, |r| r.rows += rows);
    }

    pub(crate) fn note_asked(&self, plan: &Plan<'_>, found: u64) {
        self.note(plan, ASKED, |r| {
            r.tried += 1;
            r.rows += found;
        });
    }

    /// Notes what `choose` decides for step `i`.
    pub(crate) fn note_choice<T>(
        &self,
        plan: &ClausePlan<'_>,
        i: usize,
        choose: impl FnOnce(&mut Choice) -> T,
    ) -> T {
        let mut made = Choice::default();
        let out = choose(&mut made);
        self.note(plan, i, |r| {
            let (least, most) = r.left.unwrap_or((made.left, made.left));
            r.left = Some((least.min(made.left), most.max(made.left)));
            let seen = |c: &Choice| {
                c.way == made.way
                    && c.passed.as_ref().map(|(way, _)| way)
                        == made.passed.as_ref().map(|(way, _)| way)
            };
            if r.choices.len() < MOST_CHOICES && !r.choices.iter().any(seen) {
                r.choices.push(made);
            }
        });
        out
    }
}

/// Puts parts of a statement into words.
pub(crate) struct Words<'a> {
    text: &'a str,
    cx: &'a Cx<'a, StateView>,
}

impl Words<'_> {
    fn part(&self, span: Span) -> String {
        one_line(self.text, span)
    }

    /// The variable of `pat`, or else its pattern.
    pub(crate) fn node(&self, pat: &NodePat) -> String {
        match &pat.var {
            Some(var) => var.clone(),
            None => self.part(pat.span),
        }
    }

    /// The value of `e` if it is the same for every row, and otherwise `e` itself.
    pub(crate) fn value(&self, e: &Expr) -> String {
        let none = Slots::default();
        let value = is_fixed(e).then(|| self.cx.eval(e, &Scope::new(&[], &none), None));
        match value {
            Some(Ok(v)) => match self.cx.to_value(&v) {
                Value::List(ref items) if items.len() > 5 => {
                    format!(
                        "[{}, ... {} values]",
                        short(&items[0].to_string()),
                        items.len()
                    )
                }
                v => short(&v.to_string()),
            },
            _ => short(&written(e)),
        }
    }
}

/// `e` as it could be written, with `...` for what is not simple.
fn written(e: &Expr) -> String {
    let all = |list: &[Expr]| list.iter().map(written).collect::<Vec<_>>().join(", ");
    match e {
        Expr::Lit(v) => v.to_string(),
        Expr::Null => "null".to_owned(),
        Expr::Param(name) => format!("${name}"),
        Expr::Var(name) => name.clone(),
        Expr::Prop(of, key) => format!("{}.{key}", written(of)),
        Expr::List(items) => format!("[{}]", all(items)),
        Expr::Call {
            name,
            distinct: false,
            star: false,
            args,
        } => format!("{name}({})", all(args)),
        Expr::Chain(first, rest) => {
            let operand = |e: &Expr| match e {
                Expr::Chain(..) => format!("({})", written(e)),
                _ => written(e),
            };
            let rest = rest.iter().map(|(op, e)| match arithmetic(*op) {
                Some(op) => format!(" {op} {}", operand(e)),
                None => " ...".to_owned(),
            });
            operand(first) + &rest.collect::<String>()
        }
        _ => "...".to_owned(),
    }
}

fn arithmetic(op: BinOp) -> Option<char> {
    match op {
        BinOp::Add => Some('+'),
        BinOp::Sub => Some('-'),
        BinOp::Mul => Some('*'),
        BinOp::Div => Some('/'),
        BinOp::Mod => Some('%'),
        BinOp::Pow => Some('^'),
        _ => None,
    }
}

/// Makes the steps of a planned statement.
struct Walk<'a, 'q> {
    words: Words<'a>,
    program: &'a Program<'q>,
    /// The text of every subquery so far, by its number.
    asked: RefCell<HashMap<usize, String>>,
}

impl Walk<'_, '_> {
    /// The steps of the parts of a `UNION`, which gave `rows`, or of the only one.
    fn union(
        &self,
        parts: &[SingleQuery],
        plans: &[Plan<'_>],
        all: bool,
        rows: Option<u64>,
    ) -> Vec<PlanStep> {
        let each = parts.iter().zip(plans);
        let mut steps: Vec<PlanStep> = each
            .flat_map(|(part, plan)| self.clauses(&part.clauses, plan))
            .collect();
        if parts.len() > 1 {
            let all = if all { " ALL" } else { "" };
            steps.push(PlanStep {
                kind: "union",
                part: format!("UNION{all}"),
                // (Every part ends with a `RETURN` of the same columns.)
                binds: steps.last().map_or_else(Vec::new, |s| s.binds.clone()),
                rows,
                ..PlanStep::default()
            });
        }
        steps
    }

    fn clauses(&self, clauses: &[Clause], plan: &Plan<'_>) -> Vec<PlanStep> {
        // (Every clause is one operator.)
        let ops = clauses.iter().zip(&plan.ops).enumerate();
        ops.map(|(i, (clause, op))| self.clause(clause, plan, op, i))
            .collect()
    }

    fn clause(&self, clause: &Clause, plan: &Plan<'_>, op: &Op<'_>, i: usize) -> PlanStep {
        let mut step = PlanStep {
            part: self.words.part(clause.span),
            rows: self.program.trace.as_ref().map(|t| t.of(plan, i).rows),
            ..PlanStep::default()
        };
        match op {
            Op::Match(m) => {
                step.kind = if m.optional {
                    "optional match"
                } else {
                    "match"
                };
                step.binds = plan.layouts[m.layout].names[m.binds.clone()].to_vec();
                step.steps = self.patterns(&plan.layouts[m.layout], &m.plan, m.binds.start);
            }
            Op::Unwind(u) => {
                step.kind = "unwind";
                step.binds = vec![plan.layouts[u.layout].names[u.slot].clone()];
            }
            Op::Project(p) => {
                let with = matches!(clause.kind, ClauseKind::With(_));
                step.kind = if with { "with" } else { "return" };
                step.binds = p.items.iter().map(|(_, name)| name.clone()).collect();
            }
            Op::Write(op) => {
                let layout = &plan.layouts[op.layout()];
                step.kind = match op {
                    WriteOp::Create { .. } => "create",
                    WriteOp::Merge { .. } => "merge",
                    WriteOp::Set { .. } => "set",
                    WriteOp::Remove { .. } => "remove",
                    WriteOp::Delete { .. } => "delete",
                    WriteOp::Foreach { .. } => "foreach",
                };
                let binds = op.binds();
                step.binds = binds.iter().map(|&s| layout.names[s].clone()).collect();
                if let WriteOp::Merge { matcher, .. } = op {
                    let bound = binds.first().map_or(layout.width(), |&s| s);
                    step.steps = self.patterns(layout, matcher, bound);
                }
            }
        }
        self.subqueries(clause, &mut step.steps);
        if let (ClauseKind::Foreach { body, .. }, Op::Write(WriteOp::Foreach { body: of, .. })) =
            (&clause.kind, op)
        {
            step.steps.extend(self.clauses(body, of));
        }
        step
    }

    /// The subqueries in the expressions of `clause`, without those of the clauses in it.
    fn subqueries(&self, clause: &Clause, out: &mut Vec<PlanStep>) {
        let mut exprs = Vec::new();
        match &clause.kind {
            ClauseKind::Foreach { list, .. } => exprs.push(list),
            _ => exec::clause_exprs(std::slice::from_ref(clause), &mut exprs),
        }
        exprs.reverse();
        let mut seen = HashSet::new();
        while let Some(e) = exprs.pop() {
            let (Expr::Exists(k, query) | Expr::Count(k, query) | Expr::Collect(k, query)) = e
            else {
                exprs.extend(parts(e).into_iter().rev().map(|(_, e)| e));
                continue;
            };
            let sub = self.program.subs[k.0].as_ref();
            let (true, Some(sub)) = (seen.insert(k.0), sub) else {
                continue;
            };
            let (Some(first), Some(last)) = (query.clauses().next(), query.clauses().last()) else {
                continue;
            };
            let span = Span {
                start: first.span.start,
                end: last.span.end,
            };
            let part = self.words.part(span);
            let trace = self.program.trace.as_ref();
            let asked = trace.map(|t| t.of(&sub.parts[0], ASKED));
            let rows = asked.as_ref().map(|r| r.rows);
            let mut steps = self.union(&query.parts, &sub.parts, query.union_all, rows);
            let (kind, part) = if let Expr::Collect(..) = e {
                // (Its clauses are not written as such.)
                steps = steps.into_iter().flat_map(|step| step.steps).collect();
                ("collect", format!("[{part}]"))
            } else {
                if let [only] = &mut steps[..] {
                    steps = std::mem::take(&mut only.steps);
                }
                match e {
                    Expr::Count(..) => ("count", format!("COUNT {{ {part} }}")),
                    _ => ("exists", format!("EXISTS {{ {part} }}")),
                }
            };
            self.asked.borrow_mut().insert(k.0, part.clone());
            // (Without a projection at the end that needs all rows first.)
            let mut parts = sub.parts.iter();
            let ends = parts.all(|plan| plan.ops.last().is_none_or(|op| !op.blocking()));
            let enough = sub.enough.filter(|_| ends);
            let at_most = |n| match n {
                1 => "at most 1 row".to_owned(),
                n => format!("at most {n} rows"),
            };
            out.push(PlanStep {
                kind,
                part,
                access: enough.map(|_| "at most"),
                lookup: enough.map_or_else(String::new, at_most),
                rows,
                tried: asked.map(|r| r.tried),
                steps,
                ..PlanStep::default()
            });
        }
    }

    /// The steps of the patterns of a `MATCH` or `MERGE`, in the order in which they are searched.
    /// The first `bound` variables of `layout` are bound before.
    fn patterns(&self, layout: &Layout, plan: &ClausePlan<'_>, bound: usize) -> Vec<PlanStep> {
        let mut bound: HashSet<usize> = (0..bound).collect();
        let mut out = Vec::new();
        let mut from = String::new();
        for (i, step) in plan.steps.iter().enumerate() {
            let record = self.program.trace.as_ref().map(|t| t.of(plan, i));
            let mut made = PlanStep {
                rows: record.as_ref().map(|r| r.rows),
                tried: record.as_ref().map(|r| r.tried),
                ..PlanStep::default()
            };
            let slots = match step {
                Step::Start {
                    pat, slot, access, ..
                } => {
                    made.kind = "start";
                    made.part = self.words.part(pat.span);
                    let chosen = match slot {
                        Some(s) if bound.contains(s) => {
                            ("bound", format!("{}, bound before", layout.names[*s]), None)
                        }
                        _ => self.start(access, plan, &layout.slots, layout.width(), record),
                    };
                    made.access = Some(chosen.0);
                    (made.lookup, made.estimate) = (chosen.1, chosen.2);
                    from = self.words.node(pat);
                    [None, *slot]
                }
                Step::Expand {
                    rel,
                    node,
                    rel_slot,
                    node_slot,
                    shortest,
                    rel_sure,
                    node_sure,
                    types,
                    ..
                } => {
                    made.kind = "expand";
                    made.part = self.words.part(Span {
                        start: rel.span.start,
                        end: node.span.end,
                    });
                    let sure = *rel_sure && *node_sure;
                    let direct = sure && shortest.is_none() && rel.hops.is_none();
                    let held = |s: &Option<usize>| direct && s.is_some_and(|s| bound.contains(&s));
                    made.access = Some(match held(rel_slot) {
                        true => "bound",
                        false if held(node_slot) => "ends",
                        false => "neighbors",
                    });
                    made.lookup = match (shortest, rel.hops) {
                        _ if held(rel_slot) => {
                            format!("{}, bound before", rel.var.as_deref().unwrap_or(""))
                        }
                        _ if held(node_slot) => {
                            format!("between {from} and {}", self.words.node(node))
                        }
                        (None, None) => format!("neighbors of {from}"),
                        (None, Some(_)) => format!("paths from {from}"),
                        (Some(which), _) => {
                            let paths = match which {
                                Shortest::One => "a shortest path",
                                Shortest::All => "all shortest paths",
                            };
                            let to = match node_slot {
                                Some(s) if bound.contains(s) => &layout.names[*s],
                                _ => "every node",
                            };
                            format!("{paths} from {from} to {to}")
                        }
                    };
                    if let Some(record) = record.filter(|r| r.by_type > 0) {
                        let by = record.by.iter();
                        let by = by.map(|by| types_in_words(rel, types, *by, &self.words));
                        let by = by.collect::<Vec<_>>().join(" or by ");
                        made.lookup += &format!(", found by {by}");
                        if record.by_type < record.asked {
                            let (some, all) = (record.by_type, record.asked);
                            made.lookup += &format!(" at {some} of {all} nodes");
                        }
                    }
                    from = self.words.node(node);
                    [*rel_slot, *node_slot]
                }
            };
            let path = plan.paths.iter().find(|p| p.last == i);
            for slot in slots.into_iter().chain([path.map(|p| p.slot)]).flatten() {
                if bound.insert(slot) {
                    made.binds.push(layout.names[slot].clone());
                }
            }
            out.push(made);
        }
        out
    }

    /// How the first node of a pattern is found: the access, in words, and the candidates.
    fn start(
        &self,
        access: &Access<'_>,
        plan: &ClausePlan<'_>,
        slots: &Slots,
        width: usize,
        record: Option<Record>,
    ) -> (&'static str, String, Option<u64>) {
        let record = record.filter(|r| r.left.is_some()).unwrap_or_else(|| {
            let mut record = Record::default();
            if access.is_fixed() {
                let mut made = Choice::default();
                let row = vec![None; width];
                access.choose(Seek {
                    cx: self.words.cx,
                    row: &row,
                    slots,
                    wanted: plan.wanted,
                    why: Some(&mut made),
                });
                record.left = Some((made.left, made.left));
                record.choices.push(made);
            }
            record
        });
        let estimate = record.left.filter(|(least, most)| least == most);
        let estimate = estimate.map(|(n, _)| n as u64);
        let later = match access.lacks_types(self.words.cx.view) {
            true => " (or by the types of the relationships, if that takes long)",
            false => "",
        };
        if let [made] = &record.choices[..] {
            let (kind, mut lookup) = access.describe(&made.way, &self.words);
            if let Some((way, left)) = &made.passed {
                let (kind, other) = access.describe(way, &self.words);
                lookup = match way {
                    Way::Back(..) if matches!(kind, "type" | "relationship attribute") => {
                        format!("{lookup} ({other} has {left} relationships)")
                    }
                    Way::Back(..) => {
                        format!("{lookup} (going back from the {other} is no shorter)")
                    }
                    _ => format!("{lookup} ({other} leaves {left})"),
                };
            }
            return (kind, lookup + later, estimate);
        }
        if let (true, Some(way)) = (record.choices.is_empty(), access.only()) {
            let (kind, lookup) = access.describe(&way, &self.words);
            return (kind, lookup, None);
        }
        let dry = record.choices.is_empty();
        let ways: Vec<Way> = if dry {
            access.ways()
        } else {
            record.choices.into_iter().map(|c| c.way).collect()
        };
        let mut texts: Vec<String> = Vec::new();
        for way in ways {
            let (_, text) = access.describe(&way, &self.words);
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
        if dry && !texts.iter().any(|t| t == "all nodes") {
            texts.push("all nodes".to_owned());
        }
        let texts = texts.join(" or ");
        ("per row", format!("{texts}, chosen for each row"), estimate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;
    use crate::lookup::probes;

    #[test]
    fn a_version_keeps_nothing_of_an_explanation() {
        let mut g = Graph::directed();
        g.add_nodes((0..200).map(|i| format!("n{i}"))).unwrap();
        for i in 0..200 {
            g.add_edge(&format!("n{i}"), &format!("n{}", i / 2), 1)
                .unwrap();
            g.set_node_attrs([(format!("n{i}"), "pop", Value::Int(i))])
                .unwrap();
        }
        let s = g.commit("tree");
        let kept = || {
            let ranks = s.state().ranks(&s.inner.lineage.symbols, false);
            (
                s.frozen_if_built().is_some(),
                s.lists_read(),
                ranks.is_some(),
            )
        };
        let before = kept();
        let params = BTreeMap::new();
        for run in [false, true] {
            let options = ExplainOptions {
                run,
                max_rows: None,
            };
            for text in [
                "MATCH (a {pop: 3})<--(b) RETURN b",
                "MATCH (a)-->(b)-->(c) RETURN count(*)",
                "MATCH (a) MATCH (b)-->(a) WHERE b.pop > 190 RETURN count(*)",
            ] {
                explain_with(&s, text, &params, &options).unwrap();
                assert_eq!(kept(), before, "{text}");
            }
        }
        // The first query that needs the index still has to build it, and the second has not.
        let text = "MATCH (a {pop: 3})<--(b) RETURN b";
        for built in [1, 0] {
            probes::take();
            crate::query::query(&s, text, &params).unwrap();
            assert_eq!(probes::take().0, built);
        }
    }

    #[test]
    fn a_step_says_that_the_index_gave_its_relationships() {
        let mut g = Graph::directed();
        g.add_nodes(["hub", "small"].map(String::from)).unwrap();
        for i in 0..300 {
            g.add_node(&format!("n{i}")).unwrap();
            let ty = if i == 7 { "OWNS" } else { "KNOWS" };
            g.add_edge_with_attrs("hub", &format!("n{i}"), 1, [("type", ty.into())])
                .unwrap();
        }
        g.add_edge_with_attrs("small", "n1", 1, [("type", "OWNS".into())])
            .unwrap();
        let s = g.commit("hub");
        let lookup = |text: &str, run| {
            let options = ExplainOptions {
                run,
                max_rows: None,
            };
            let plan = explain_with(&s, text, &BTreeMap::new(), &options).unwrap();
            let step = &plan.steps[0].steps[1];
            (step.lookup.clone(), step.tried)
        };
        let of = |ids: &str, rel: &str, more: &str| {
            format!("MATCH (a)-[{rel}]->(b) WHERE id(a) IN {ids}{more} RETURN b")
        };
        let typed = of("['hub']", ":OWNS", "");
        let named = "neighbors of a, found by type OWNS".to_owned();
        assert_eq!(lookup(&typed, true), (named, Some(1)));
        // Without a run nobody knows.
        assert_eq!(lookup(&typed, false), ("neighbors of a".to_owned(), None));
        let both = lookup(&of("['hub', 'small']", ":OWNS", ""), true);
        let some = "neighbors of a, found by type OWNS at 1 of 2 nodes".to_owned();
        assert_eq!(both, (some, Some(2)));
        let condition = lookup(&of("['hub']", "r", " AND type(r) IN ['OWNS']"), true);
        assert!(
            condition.0.starts_with("neighbors of a, found by type IN "),
            "{condition:?}"
        );
        assert_eq!(condition.1, Some(1));
        let many = lookup(&of("['hub']", ":KNOWS", ""), true);
        assert_eq!(many, ("neighbors of a".to_owned(), Some(300)));
    }
}
