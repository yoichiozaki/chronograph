//! Evaluation on demand. A [`Cursor`] gives the solutions of an operator one after the other, as
//! many as it is asked for, and computes no others, so whoever stops asking (`LIMIT`, `ASK`,
//! `EXISTS`) stops everything below. Only grouping and sorting need all solutions of their operand
//! first, `MINUS` those of its right side, and a path between two variables the nodes that it can start
//! from.
//!
//! An operator asks its operand for as many solutions as it still has to give, if one solution there
//! makes one here at most: a filter that is to give ten needs ten or more. A step of a group asks for
//! one, which can lead to many. So nothing is computed ahead, and yet the solutions of a query
//! without a limit come many in a call.
//!
//! The order is the one in which the algebra describes the operators, each of which reads the whole
//! table of its operand and writes one of its own. Every step here goes through its input in order
//! and gives what one solution leads to before what the next one leads to. That makes the same list,
//! whether the input is there at once or comes bit by bit. The functions with a state (`RAND`,
//! `UUID`, `STRUUID`, `BNODE`) would tell the difference, so an operator that holds one is evaluated
//! table by table ([`Eval::eager`]).
//!
//! What a query repeats without nesting (the steps of a group, the atoms of a pattern, the branches
//! of a union) is run by loops. Only nesting recurses.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

use super::Boxed as Result;
use super::algebra::{Atom, CExpr, Op, PTerm, Slot, Step, stateful};
use super::eval::{Bound, Eval, Row};
use super::paths::Walk;
use super::service::Calls;
use super::store::{GraphSel, Scan, Tid, UNBOUND};
use crate::cancel::{Large, Ticker};
use crate::rdf::mapping::{graph_name, is_graph_name};

/// The solutions of an operator, one after the other.
pub(crate) struct Cursor<'q> {
    state: State<'q>,
    /// How many solutions it has given.
    given: u64,
    /// The operator, unless something else counts its solutions.
    op: Option<&'q Op>,
}

enum State<'q> {
    /// Nobody has asked yet.
    New(&'q Op),
    /// The solutions are known.
    Known(Large<std::vec::IntoIter<Row>>),
    Table(&'q [Slot], std::slice::Iter<'q, Vec<Tid>>),
    Pattern(Box<Pattern<'q>>),
    Steps(Box<Steps<'q>>),
    Filter(&'q [CExpr], Box<Cursor<'q>>),
    /// The branches after the current one, and the current one.
    Union(std::slice::Iter<'q, Op>, Box<Cursor<'q>>),
    Graphs(Box<Graphs<'q>>),
    Project(&'q [(Slot, Slot)], Box<Cursor<'q>>),
    Distinct(HashSet<Vec<Tid>>, Box<Cursor<'q>>),
    Slice(Box<Slice<'q>>),
}

impl<'q> Cursor<'q> {
    pub(crate) fn new(op: &'q Op) -> Cursor<'q> {
        Cursor {
            state: State::New(op),
            given: 0,
            op: Some(op),
        }
    }

    /// Adds the next `want` solutions to `out`, or all that are left if they are fewer.
    pub(crate) fn fill(
        &mut self,
        want: usize,
        out: &mut Vec<Row>,
        ev: &mut Eval<'_>,
    ) -> Result<()> {
        if let State::New(op) = self.state {
            self.state = State::of(op, ev)?;
        }
        let start = out.len();
        match &mut self.state {
            State::New(_) => unreachable!("it has another state now"),
            State::Known(rows) => out.extend(rows.by_ref().take(want)),
            State::Table(slots, rows) => table(slots, rows, want, out, ev),
            State::Pattern(pattern) => pattern.fill(want, out, ev)?,
            State::Steps(steps) => steps.fill(want, out, ev)?,
            State::Filter(fs, input) => {
                fill_from(input, want, out, ev, &mut |row, ev| ev.passes(fs, row))?;
            }
            State::Union(ops, branch) => unite(ops, branch, want, out, ev)?,
            State::Graphs(graphs) => graphs.fill(want, out, ev)?,
            State::Project(map, input) => {
                let mut old = ev.unit();
                fill_from(input, want, out, ev, &mut |row, ev| {
                    std::mem::swap(row, &mut old);
                    ev.project(&old, map, row);
                    Ok(true)
                })?;
            }
            State::Distinct(seen, input) => {
                fill_from(input, want, out, ev, &mut |row, _| {
                    Ok(seen.insert(row.to_vec()))
                })?;
            }
            State::Slice(slice) => slice.fill(want, out, ev)?,
        }
        let more = (out.len() - start) as u64;
        self.given += more;
        if let (Some(trace), Some(op)) = (&mut ev.store.trace, self.op) {
            trace.count(op, more, 0);
        }
        ev.check_size(self.given)
    }

    /// Whether there is another solution.
    pub(crate) fn any(&mut self, ev: &mut Eval<'_>) -> Result<bool> {
        let mut out = Vec::with_capacity(1);
        self.fill(1, &mut out, ev)?;
        Ok(!out.is_empty())
    }

    /// The solutions that are left.
    pub(crate) fn rest(&mut self, ev: &mut Eval<'_>) -> Result<Vec<Row>> {
        let mut out = Large::new(Vec::new());
        self.fill(usize::MAX, &mut out, ev)?;
        Ok(out.into_inner())
    }
}

/// The most solutions that an operator takes from its operand at once.
const BATCH: usize = 1_024;

/// Adds solutions of `input` to `out` until `want` of them have passed `keep`, which may change them.
fn fill_from(
    input: &mut Cursor<'_>,
    want: usize,
    out: &mut Vec<Row>,
    ev: &mut Eval<'_>,
    keep: &mut dyn FnMut(&mut Row, &mut Eval<'_>) -> Result<bool>,
) -> Result<()> {
    let end = out.len().saturating_add(want);
    while out.len() < end {
        let start = out.len();
        input.fill((end - start).min(BATCH), out, ev)?;
        if out.len() == start {
            break;
        }
        let mut kept = start;
        for i in start..out.len() {
            ev.store.tick();
            if keep(&mut out[i], ev)? {
                out.swap(kept, i);
                kept += 1;
            }
        }
        out.truncate(kept);
    }
    Ok(())
}

impl<'q> From<State<'q>> for Cursor<'q> {
    fn from(state: State<'q>) -> Cursor<'q> {
        Cursor {
            state,
            given: 0,
            op: None,
        }
    }
}

impl<'q> State<'q> {
    /// The state of `op` before its first solution.
    fn of(op: &'q Op, ev: &mut Eval<'_>) -> Result<State<'q>> {
        let state = match op {
            Op::Unit => State::known(vec![ev.unit()]),
            Op::Bgp(atoms) => State::Pattern(Box::new(Pattern::of(atoms, ev.unit(), ev))),
            Op::Steps(first, steps) if ev.eager => State::known(step_by_step(first, steps, ev)?),
            Op::Steps(first, steps) => State::Steps(Box::new(Steps::new(first, steps))),
            Op::Filter(fs, a) => State::Filter(fs, operand(a, ev)?),
            Op::Union(ops) => State::Union(ops.iter(), Box::new(State::known(Vec::new()).into())),
            Op::Graph(name, inner) => State::Graphs(Box::new(Graphs::new(*name, inner, ev))),
            Op::Table(slots, rows) => State::Table(slots, rows.iter()),
            Op::Group { input, keys, aggs } => {
                let rows = ev.eval(input)?;
                State::known(ev.group(rows, keys, aggs)?)
            }
            Op::OrderBy(a, conds) => {
                let rows = ev.eval(a)?;
                State::known(ev.order(rows, conds)?)
            }
            Op::Project(a, map) => State::Project(map, operand(a, ev)?),
            Op::Distinct(a) => State::Distinct(HashSet::new(), operand(a, ev)?),
            Op::Slice(a, offset, limit) => {
                let input = if ev.eager && stateful(a) {
                    State::known(ev.eval(a)?).into()
                } else {
                    Cursor::new(a)
                };
                return Ok(State::Slice(Box::new(Slice {
                    skip: *offset,
                    take: limit.unwrap_or(u64::MAX),
                    input,
                })));
            }
        };
        match state {
            State::Known(_) => Ok(state),
            _ if ev.eager => Ok(State::known(Cursor::from(state).rest(ev)?)),
            _ => Ok(state),
        }
    }

    fn known(rows: Vec<Row>) -> State<'q> {
        State::Known(Large::new(rows.into_iter()))
    }
}

/// The solutions of an operand; all of them now if they are evaluated table by table.
fn operand<'q>(op: &'q Op, ev: &mut Eval<'_>) -> Result<Box<Cursor<'q>>> {
    Ok(Box::new(if ev.eager {
        State::known(ev.eval(op)?).into()
    } else {
        Cursor::new(op)
    }))
}

fn table(
    slots: &[Slot],
    rows: &mut std::slice::Iter<'_, Vec<Tid>>,
    want: usize,
    out: &mut Vec<Row>,
    ev: &Eval<'_>,
) {
    let row = |values: &Vec<Tid>| {
        ev.store.tick();
        let mut row = ev.unit();
        for (&s, &t) in slots.iter().zip(values) {
            // Under an EXISTS substitution, rows must agree with it.
            let outer = ev.substituted(s);
            if !outer.is_bound() {
                row[s] = t;
            } else if t.is_bound() && outer != t {
                return None;
            }
        }
        Some(row)
    };
    out.extend(rows.filter_map(row).take(want));
}

fn unite<'q>(
    ops: &mut std::slice::Iter<'q, Op>,
    branch: &mut Cursor<'q>,
    want: usize,
    out: &mut Vec<Row>,
    ev: &mut Eval<'_>,
) -> Result<()> {
    let end = out.len().saturating_add(want);
    loop {
        branch.fill(end - out.len(), out, ev)?;
        if out.len() == end {
            return Ok(());
        }
        match ops.next() {
            Some(op) => *branch = Cursor::new(op),
            None => return Ok(()),
        }
    }
}

/// `OFFSET` and `LIMIT`.
struct Slice<'q> {
    /// How many solutions to leave out, and how many to give after them.
    skip: u64,
    take: u64,
    input: Cursor<'q>,
}

impl Slice<'_> {
    fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        // An operand without a state can stop early also where another part of the query has one.
        let eager = std::mem::replace(&mut ev.eager, false);
        let result = self.fill_on_demand(want, out, ev);
        ev.eager = eager;
        result
    }

    fn fill_on_demand(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        let at_most = |n: u64, most: usize| usize::try_from(n).map_or(most, |n| n.min(most));
        let start = out.len();
        while self.skip > 0 && self.take > 0 {
            self.input.fill(at_most(self.skip, BATCH), out, ev)?;
            self.skip -= (out.len() - start) as u64;
            if out.len() == start {
                self.take = 0;
            }
            out.truncate(start);
        }
        if self.take > 0 {
            self.input.fill(at_most(self.take, want), out, ev)?;
            self.take -= (out.len() - start) as u64;
        }
        Ok(())
    }
}

/// `GRAPH`: the solutions of a pattern in one named graph after the other.
struct Graphs<'q> {
    name: PTerm,
    inner: &'q Op,
    /// The only graph, if the name is a term or has a value.
    only: Option<Arc<str>>,
    graphs: Arc<[Arc<str>]>,
    /// How many graphs have had their turn.
    done: usize,
    current: Option<InGraph<'q>>,
}

struct InGraph<'q> {
    name: Tid,
    checked: bool,
    /// The active graph for `solutions`; while they are read, the one around it.
    graph: GraphSel,
    solutions: Cursor<'q>,
}

impl<'q> Graphs<'q> {
    fn new(name: PTerm, inner: &'q Op, ev: &Eval<'_>) -> Graphs<'q> {
        let only = match name {
            PTerm::Const(t) => t,
            PTerm::Var(s) => ev.substituted(s),
        };
        Graphs {
            name,
            inner,
            only: only.is_bound().then(|| ev.store.id_arc(only)),
            graphs: ev.store.graph_names(),
            done: 0,
            current: None,
        }
    }

    fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        let end = out.len().saturating_add(want);
        while out.len() < end {
            let Some(current) = &mut self.current else {
                let Some(name) = self.next_graph(ev)? else {
                    break;
                };
                self.current = Some(InGraph {
                    name: ev.store.intern_id(&name),
                    checked: ev.store.standing.is_some(),
                    graph: GraphSel::Named(name),
                    solutions: Cursor::new(self.inner),
                });
                continue;
            };
            let binds = match (self.name, &self.only) {
                (PTerm::Var(s), None) => Some((s, current.name)),
                _ => None,
            };
            let start = out.len();
            std::mem::swap(&mut current.graph, &mut ev.graph);
            let filled = current.solutions.fill((end - start).min(BATCH), out, ev);
            std::mem::swap(&mut current.graph, &mut ev.graph);
            filled?;
            if out.len() > start && !current.checked {
                let name = ev.store.id_arc(current.name);
                ev.store.has_graph(&name)?;
                current.checked = true;
            }
            if out.len() == start {
                self.current = None;
            } else if let Some((s, name)) = binds {
                let mut kept = start;
                for i in start..out.len() {
                    if !out[i][s].is_bound() || out[i][s] == name {
                        out[i][s] = name;
                        out.swap(kept, i);
                        kept += 1;
                    }
                }
                out.truncate(kept);
            }
        }
        Ok(())
    }

    /// The name of the next graph of the dataset. An error if it can be none.
    fn next_graph(&mut self, ev: &Eval<'_>) -> Result<Option<Arc<str>>> {
        let graphs = &self.graphs;
        let named = ev.dataset.named.as_ref();
        loop {
            ev.store.tick();
            self.done += 1;
            let next = match &self.only {
                None => Some(self.done - 1),
                // (No graph has another term as its name, even if a key says so.)
                Some(only) if self.done == 1 && is_graph_name(only) => {
                    graphs.binary_search(only).ok()
                }
                Some(_) => None,
            };
            let Some(name) = next.and_then(|i| graphs.get(i)) else {
                return Ok(None);
            };
            if named.is_none_or(|named| named.contains(name)) {
                graph_name(name)?;
                return Ok(Some(name.clone()));
            }
        }
    }
}

// ----- the elements of a group -----

/// The solutions of the first element of a group, changed by one step after the other.
struct Steps<'q> {
    first: Cursor<'q>,
    stages: Vec<Stage<'q>>,
    /// How many stages have a solution that they are not done with, from the first one on.
    busy: usize,
    /// Nothing comes any more from the stages before this one.
    over: usize,
    /// A solution on its way to the next stage.
    moving: Vec<Row>,
}

impl<'q> Steps<'q> {
    fn new(first: &'q Op, steps: &'q [Step]) -> Steps<'q> {
        Steps {
            first: Cursor::new(first),
            stages: steps.iter().map(Stage::new).collect(),
            busy: 0,
            over: 0,
            moving: Vec::new(),
        }
    }

    /// The last busy stage goes on. A solution that it gives goes to the stage behind it, and when it
    /// is done, the one before it goes on.
    fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        let end = out.len().saturating_add(want);
        while out.len() < end {
            ev.store.tick();
            if self.busy == self.stages.len() {
                self.stages[self.busy - 1].fill(end - out.len(), out, ev)?;
                if out.len() < end {
                    self.busy -= 1;
                }
                continue;
            }
            match self.busy.checked_sub(1) {
                Some(last) => self.stages[last].fill(1, &mut self.moving, ev)?,
                None => self.first.fill(1, &mut self.moving, ev)?,
            }
            match self.moving.pop() {
                Some(row) => {
                    if self.stages[self.busy].start(row, ev)? {
                        self.busy += 1;
                    }
                }
                None if self.busy == self.over => {
                    // The last block of a service is as large as it is.
                    let mut next = self.over;
                    while next < self.stages.len() && !self.stages[next].ask_for_rest(ev)? {
                        next += 1;
                    }
                    if next == self.stages.len() {
                        break;
                    }
                    (self.over, self.busy) = (next, next + 1);
                }
                None => self.busy -= 1,
            }
        }
        Ok(())
    }
}

/// The solutions of a group table by table: every step has all solutions of the one before it.
fn step_by_step(first: &Op, steps: &[Step], ev: &mut Eval<'_>) -> Result<Vec<Row>> {
    let mut rows = ev.eval(first)?;
    for step in steps {
        if rows.is_empty()
            && let Step::Join(b) | Step::LeftJoin(b, _) | Step::Minus(b) = step
            && stateful(b)
        {
            // Nothing asks for its solutions, but the state goes on.
            ev.eval(b)?;
        }
        let mut stage = Stage::new(step);
        let mut out = Large::new(Vec::new());
        for row in Large::new(rows.into_iter()).by_ref() {
            ev.store.tick();
            if stage.start(row, ev)? {
                stage.fill(usize::MAX, &mut out, ev)?;
            }
        }
        if stage.ask_for_rest(ev)? {
            stage.fill(usize::MAX, &mut out, ev)?;
        }
        rows = out.into_inner();
    }
    Ok(rows)
}

/// A step of a group with the solution that it is at.
struct Stage<'q> {
    step: &'q Step,
    /// The other side of a join, from the first solution on.
    right: Option<Right<'q>>,
    /// (A pattern that is joined holds the solution itself.)
    left: Option<Row>,
    /// Whether the right side of a left join has had a match for `left`.
    matched: bool,
    /// How many solutions it has given.
    given: u64,
    calls: Option<Box<Calls<'q>>>,
}

/// Where a join finds the solutions that go with the left one.
enum Right<'q> {
    /// In the data: the pattern is matched for every left solution.
    Pattern(Box<Pattern<'q>>),
    /// Among the solutions of any other operator.
    Kept(Box<Kept<'q>>),
}

impl<'q> Stage<'q> {
    fn new(step: &'q Step) -> Stage<'q> {
        Stage {
            step,
            right: None,
            left: None,
            matched: false,
            given: 0,
            calls: match step {
                Step::Service(call) => Some(Box::new(Calls::new(call))),
                _ => None,
            },
        }
    }

    /// Asks a service for the solutions that wait for that; whether there are some.
    fn ask_for_rest(&mut self, ev: &mut Eval<'_>) -> Result<bool> {
        match &mut self.calls {
            Some(calls) if calls.waits() => calls.ask(ev).map(|()| true),
            _ => Ok(false),
        }
    }

    /// Gives the stage its next solution; whether it can go on with it, and does not wait for more.
    fn start(&mut self, row: Row, ev: &mut Eval<'_>) -> Result<bool> {
        if let Some(calls) = &mut self.calls {
            return if calls.gather(row) {
                calls.ask(ev).map(|()| true)
            } else {
                Ok(false)
            };
        }
        if let Step::Join(b) | Step::LeftJoin(b, _) | Step::Minus(b) = self.step {
            let right = self.right.get_or_insert_with(|| {
                let pattern = match (self.step, b) {
                    // Matching it for every solution narrows the search if they share a variable.
                    (Step::Join(_), Op::Bgp(atoms)) => binds_variable(&row, atoms).then_some(atoms),
                    (Step::LeftJoin(..), Op::Bgp(atoms)) => Some(atoms),
                    _ => None,
                };
                if let (Some(trace), Step::Join(Op::Bgp(atoms))) = (&mut ev.store.trace, self.step)
                {
                    trace.join(atoms, pattern.is_some());
                }
                match pattern {
                    Some(atoms) => Right::Pattern(Box::new(Pattern::new(atoms))),
                    None => {
                        let must_share = matches!(self.step, Step::Minus(_));
                        Right::Kept(Box::new(Kept::new(b, must_share)))
                    }
                }
            });
            match right {
                Right::Pattern(pattern) if matches!(self.step, Step::Join(_)) => {
                    pattern.start(row.renew(), ev);
                    return Ok(true);
                }
                Right::Pattern(pattern) => pattern.start(row.renewed(), ev),
                Right::Kept(kept) => {
                    if let Step::Minus(_) = self.step {
                        kept.read_all(ev)?;
                    }
                    kept.look_up(&row);
                }
            }
        }
        self.matched = false;
        self.left = Some(row);
        Ok(true)
    }

    /// Adds the next `want` solutions that `left` leads to, or all that are left.
    fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        let start = out.len();
        match self.step {
            Step::Join(_) => self.joined(want, out, ev)?,
            Step::LeftJoin(_, f) => self.optional(f.as_ref(), want, out, ev)?,
            Step::Minus(_) => out.extend(self.not_removed(ev)),
            Step::Extend(items) => {
                if let Some(row) = self.left.take() {
                    out.extend(ev.extend(row, items)?);
                }
            }
            Step::Service(_) => {
                let calls = self.calls.as_mut().expect("a service has calls");
                calls.fill(want, out, ev)?;
            }
        }
        let more = (out.len() - start) as u64;
        self.given += more;
        if let Some(trace) = &mut ev.store.trace {
            trace.count(self.step, more, 0);
        }
        ev.check_size(self.given)
    }

    /// `left` together with each right solution that agrees with it.
    fn joined(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        match (&mut self.right, &self.left) {
            (Some(Right::Pattern(pattern)), _) => pattern.fill(want, out, ev)?,
            (Some(Right::Kept(kept)), Some(left)) => {
                let end = out.len().saturating_add(want);
                while out.len() < end
                    && let Some(i) = kept.next(end - out.len(), ev)?
                {
                    if agree(left, &kept.rows[i]) {
                        out.push(merge(left, &kept.rows[i]));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// As [`Stage::joined`], as far as the filter accepts it; `left` as it is if there is nothing.
    fn optional(
        &mut self,
        f: Option<&CExpr>,
        want: usize,
        out: &mut Vec<Row>,
        ev: &mut Eval<'_>,
    ) -> Result<()> {
        let end = out.len().saturating_add(want);
        while out.len() < end {
            let start = out.len();
            self.joined((end - start).min(BATCH), out, ev)?;
            if out.len() == start {
                out.extend(self.left.take().filter(|_| !self.matched));
                break;
            }
            if let Some(f) = f {
                let mut kept = start;
                for i in start..out.len() {
                    ev.store.tick();
                    if ev.ebv_of(f, &mut out[i])? {
                        out.swap(kept, i);
                        kept += 1;
                    }
                }
                out.truncate(kept);
                if let Some(trace) = &mut ev.store.trace {
                    trace.count(f, (kept - start) as u64, 0);
                }
            }
            self.matched |= out.len() > start;
        }
        Ok(())
    }

    /// `left`, unless a right solution agrees with it and binds one of its variables.
    fn not_removed(&mut self, ev: &mut Eval<'_>) -> Option<Row> {
        let left = self.left.take()?;
        let Some(Right::Kept(kept)) = &mut self.right else {
            unreachable!("the right side of MINUS is kept");
        };
        while let Some(i) = kept.next_known(ev) {
            if agree(&left, &kept.rows[i]) {
                return None;
            }
        }
        Some(left)
    }
}

/// Whether the solution binds a variable of the atoms.
fn binds_variable(row: &Row, atoms: &[Atom]) -> bool {
    let bound = |t: &PTerm| matches!(t, PTerm::Var(s) if row[*s].is_bound());
    atoms.iter().any(|a| a.terms().any(|t| bound(&t)))
}

/// Whether two solutions have the same value for every variable that both bind.
fn agree(a: &Row, b: &Row) -> bool {
    let mut both = a.iter().zip(b.iter());
    both.all(|(x, y)| x == y || !x.is_bound() || !y.is_bound())
}

/// The union of two solutions that agree.
fn merge(a: &Row, b: &Row) -> Row {
    let mut out = a.renewed();
    for (x, y) in out.iter_mut().zip(b.iter()) {
        if !x.is_bound() {
            *x = *y;
        }
    }
    out
}

/// The solutions on the right side of a join or a `MINUS`. The first left solution of a join reads them
/// as they come. From then on they are in groups by the variables that they bind. With a left solution all
/// rows of a group share the same variables, and an index by these finds the ones that agree with it.
struct Kept<'q> {
    /// Where the solutions come from, until all are read.
    source: Option<Cursor<'q>>,
    rows: Large<Vec<Row>>,
    /// How many of them the first left solution has met.
    met: usize,
    groups: Large<Vec<Group>>,
    /// Whether a left solution has nothing to do with rows that share no variable with it (`MINUS`).
    must_share: bool,
    /// Where left solutions find their rows, for the last few sets of variables that they bind, and which
    /// of these the current one has.
    choices: Vec<Choice>,
    choice: usize,
    /// The rows that the current left solution meets next, one of each index that has some: its position,
    /// the place of the index in the choice and its rank in the group.
    open: BinaryHeap<Reverse<(usize, usize, usize)>>,
    /// The values to look up.
    key: Vec<Tid>,
}

/// The groups that matter to a left solution that binds these variables, each with the index to use.
struct Choice {
    binds: Vec<bool>,
    indexes: Vec<(usize, usize)>,
}

/// The rows that bind the same variables.
struct Group {
    binds: Vec<bool>,
    /// Their positions, in order.
    rows: Vec<usize>,
    indexes: Vec<ByValues>,
}

/// The rows of a group by their values for some of its variables.
struct ByValues {
    slots: Vec<Slot>,
    /// The first row with these values, and the one after every row with the same values, as ranks in the
    /// group.
    first: HashMap<Vec<Tid>, usize>,
    after: Vec<usize>,
}

/// No row.
const NONE: usize = usize::MAX;

/// The most indexes of a group. Each one takes about as much memory as its rows.
const MAX_INDEXES: usize = 8;

const MAX_CHOICES: usize = 16;

/// Whether these are the variables that a solution binds.
fn binds_exactly(row: &Row, binds: &[bool]) -> bool {
    let mut both = row.iter().zip(binds);
    both.all(|(t, &bound)| t.is_bound() == bound)
}

impl Group {
    /// The position of an index that finds the rows of the group with some values for `shared`, perhaps
    /// among others that have only a part of these values.
    fn index(&mut self, mut shared: Vec<Slot>, rows: &[Row]) -> usize {
        if let Some(i) = self.indexes.iter().position(|x| x.slots == shared) {
            return i;
        }
        if self.indexes.len() >= MAX_INDEXES {
            let usable = |x: &ByValues| x.slots.iter().all(|s| shared.contains(s));
            let known = (0..self.indexes.len()).filter(|&i| usable(&self.indexes[i]));
            if let Some(i) = known.max_by_key(|&i| self.indexes[i].slots.len()) {
                return i;
            }
            shared.clear();
        }
        let ticker = Ticker::new();
        let mut first: Large<HashMap<Vec<Tid>, usize>> = Large::new(HashMap::new());
        let mut after = vec![NONE; self.rows.len()];
        for (rank, &row) in self.rows.iter().enumerate().rev() {
            ticker.tick();
            let key = shared.iter().map(|&s| rows[row][s]).collect();
            after[rank] = first.insert(key, rank).unwrap_or(NONE);
        }
        self.indexes.push(ByValues {
            slots: shared,
            first: first.into_inner(),
            after,
        });
        self.indexes.len() - 1
    }
}

impl<'q> Kept<'q> {
    fn new(op: &'q Op, must_share: bool) -> Kept<'q> {
        Kept {
            source: Some(Cursor::new(op)),
            rows: Large::new(Vec::new()),
            met: 0,
            groups: Large::new(Vec::new()),
            must_share,
            choices: Vec::new(),
            choice: 0,
            open: BinaryHeap::new(),
            key: Vec::new(),
        }
    }

    /// Goes to the first row that can agree with `left`.
    fn look_up(&mut self, left: &Row) {
        if self.source.is_some() {
            return;
        }
        let fits = |choice: &Choice| binds_exactly(left, &choice.binds);
        if !self.choices.get(self.choice).is_some_and(fits) {
            self.choice = match self.choices.iter().position(fits) {
                Some(known) => known,
                None => self.choose(left),
            };
        }
        self.open.clear();
        let indexes = &self.choices[self.choice].indexes;
        for (place, &(group, index)) in indexes.iter().enumerate() {
            let group = &self.groups[group];
            let index = &group.indexes[index];
            self.key.clear();
            self.key.extend(index.slots.iter().map(|&s| left[s]));
            if let Some(&rank) = index.first.get(&self.key[..]) {
                self.open.push(Reverse((group.rows[rank], place, rank)));
            }
        }
    }

    /// Chooses the indexes for left solutions that bind the same variables as this one.
    fn choose(&mut self, left: &Row) -> usize {
        let binds: Vec<bool> = left.iter().map(|t| t.is_bound()).collect();
        let mut indexes = Vec::new();
        for (i, group) in self.groups.iter_mut().enumerate() {
            let shared = (0..binds.len()).filter(|&s| binds[s] && group.binds[s]);
            let shared: Vec<Slot> = shared.collect();
            if !shared.is_empty() || !self.must_share {
                indexes.push((i, group.index(shared, &self.rows)));
            }
        }
        if self.choices.len() == MAX_CHOICES {
            self.choices.clear();
        }
        self.choices.push(Choice { binds, indexes });
        self.choices.len() - 1
    }

    /// The position of the next row that can agree with the current left solution, which is asked for
    /// `want` solutions.
    fn next(&mut self, want: usize, ev: &mut Eval<'_>) -> Result<Option<usize>> {
        let Some(source) = &mut self.source else {
            return Ok(self.next_known(ev));
        };
        if self.met == self.rows.len() {
            source.fill(want.min(BATCH), &mut self.rows, ev)?;
            if self.met == self.rows.len() {
                self.source = None;
                self.group();
                return Ok(None);
            }
        }
        self.met += 1;
        ev.store.tick();
        ev.store.compared += 1;
        Ok(Some(self.met - 1))
    }

    fn next_known(&mut self, ev: &mut Eval<'_>) -> Option<usize> {
        let Reverse((row, place, rank)) = self.open.pop()?;
        let (group, index) = self.choices[self.choice].indexes[place];
        let group = &self.groups[group];
        let after = group.indexes[index].after[rank];
        if after != NONE {
            self.open.push(Reverse((group.rows[after], place, after)));
        }
        ev.store.tick();
        ev.store.compared += 1;
        Some(row)
    }

    fn read_all(&mut self, ev: &mut Eval<'_>) -> Result<()> {
        if let Some(mut source) = self.source.take() {
            self.rows = Large::new(source.rest(ev)?);
            self.group();
        }
        Ok(())
    }

    /// Puts the rows into groups.
    fn group(&mut self) {
        let mut known: HashMap<Vec<bool>, usize> = HashMap::new();
        let mut last = 0;
        let ticker = Ticker::new();
        for (i, row) in self.rows.iter().enumerate() {
            ticker.tick();
            let fits = |group: &Group| binds_exactly(row, &group.binds);
            if !self.groups.get(last).is_some_and(fits) {
                let binds: Vec<bool> = row.iter().map(|t| t.is_bound()).collect();
                last = *known.entry(binds.clone()).or_insert(self.groups.len());
                if last == self.groups.len() {
                    self.groups.push(Group {
                        binds,
                        rows: Vec::new(),
                        indexes: Vec::new(),
                    });
                }
            }
            self.groups[last].rows.push(i);
        }
    }
}

// ----- basic graph patterns -----

/// The solutions of a basic graph pattern that extend a solution. The atoms are matched one after the
/// other, each for one match of those before it, in an order that [`Eval::next_atom`] chooses when
/// the first match gets that far.
struct Pattern<'q> {
    atoms: &'q [Atom],
    /// The solution to extend, with what the open levels bind.
    row: Row,
    /// Where the variables get their values from.
    bound: Vec<Bound>,
    /// The atoms without a level.
    left: Vec<usize>,
    levels: Vec<Level<'q>>,
    /// How many levels are open, from the first one on: those with matches that are not read yet.
    open: usize,
    /// Whether nobody has asked for a solution yet.
    new: bool,
}

impl<'q> Pattern<'q> {
    fn new(atoms: &'q [Atom]) -> Pattern<'q> {
        Pattern {
            atoms,
            row: Row::default(),
            bound: Vec::new(),
            left: Vec::new(),
            levels: Vec::new(),
            open: 0,
            new: false,
        }
    }

    fn of(atoms: &'q [Atom], row: Row, ev: &Eval<'_>) -> Pattern<'q> {
        let mut pattern = Pattern::new(atoms);
        pattern.start(row, ev);
        pattern
    }

    /// Goes back to the beginning, for another solution to extend.
    fn start(&mut self, row: Row, ev: &Eval<'_>) {
        self.bound.clear();
        let slots = 0..row.len();
        self.bound.extend(slots.map(|s| {
            if ev.lookup(&row, s).is_bound() {
                Bound::Before
            } else {
                Bound::No
            }
        }));
        self.row = row;
        self.left.clear();
        self.left.extend(0..self.atoms.len());
        self.levels.clear();
        self.open = 0;
        self.new = true;
    }

    fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Result<()> {
        let end = out.len().saturating_add(want);
        if std::mem::take(&mut self.new) {
            if self.atoms.is_empty() {
                out.push(self.row.renewed());
                return Ok(());
            }
            self.open_level(ev)?;
        }
        while self.open > 0 && out.len() < end {
            let innermost = self.open == self.atoms.len();
            let level = &mut self.levels[self.open - 1];
            if !level.next(&mut self.row, ev)? {
                self.open -= 1;
            } else if innermost {
                out.push(self.row.renewed());
                while out.len() < end && level.next(&mut self.row, ev)? {
                    out.push(self.row.renewed());
                }
            } else {
                self.open_level(ev)?;
            }
        }
        Ok(())
    }

    /// Starts matching the next atom for the solution so far.
    fn open_level(&mut self, ev: &mut Eval<'_>) -> Result<()> {
        if self.open == self.levels.len() {
            let i = ev.next_atom(self.atoms, &self.left, &self.bound, &self.row);
            let atom = &self.atoms[self.left.remove(i)];
            let binds = Binds::new(atom, &self.bound);
            for &(_, s) in binds.list() {
                self.bound[s] = Bound::Here;
            }
            self.levels.push(Level {
                atom,
                binds,
                matches: Matches::None,
                given: 0,
            });
            if let Some(trace) = &mut ev.store.trace {
                trace.order(self.atoms, self.levels.iter().map(|level| level.atom));
            }
        }
        let read = ev.store.matched;
        self.levels[self.open].start(&self.row, ev)?;
        if let Some(trace) = &mut ev.store.trace {
            let read = ev.store.matched - read;
            trace.count(self.levels[self.open].atom, 0, read);
        }
        self.open += 1;
        Ok(())
    }
}

/// An atom that is matched for the solution of the levels before it.
struct Level<'q> {
    atom: &'q Atom,
    binds: Binds,
    matches: Matches<'q>,
    /// How many matches there were, for all solutions of the levels before.
    given: u64,
}

enum Matches<'q> {
    None,
    Quads(Scan),
    Pairs(Walk<'q>),
    /// The parts of a triple term, or the term of the parts: one match at most.
    Parts,
}

impl Level<'_> {
    fn start(&mut self, row: &Row, ev: &mut Eval<'_>) -> Result<()> {
        self.matches = match self.atom {
            Atom::Triple(t) => {
                let pattern = [t.s, t.p, t.o].map(|t| ev.resolve(row, t));
                Matches::Quads(ev.store.scan(pattern, &ev.graph))
            }
            Atom::Path(s, path, o) => Matches::Pairs(Walk::new(*s, path, *o, row, ev)?),
            Atom::Term(..) => Matches::Parts,
        };
        Ok(())
    }

    /// Puts the values of the next match into `row`; `false` if there is none.
    #[inline]
    fn next(&mut self, row: &mut Row, ev: &mut Eval<'_>) -> Result<bool> {
        if ev.store.trace.is_none() {
            return self.advance(row, ev);
        }
        let read = ev.store.matched;
        let found = self.advance(row, ev)?;
        let read = ev.store.matched - read;
        if let Some(trace) = &mut ev.store.trace {
            trace.count(self.atom, u64::from(found), read);
        }
        Ok(found)
    }

    fn advance(&mut self, row: &mut Row, ev: &mut Eval<'_>) -> Result<bool> {
        loop {
            self.binds.clear(row);
            let fits = match &mut self.matches {
                Matches::None => return Ok(false),
                Matches::Quads(scan) => match scan.next(ev.store)? {
                    Some(quad) => self.binds.set(row, &quad),
                    None => return Ok(false),
                },
                Matches::Pairs(walk) => match walk.next(ev)? {
                    Some(pair) => self.binds.set(row, &pair),
                    None => return Ok(false),
                },
                Matches::Parts => {
                    self.matches = Matches::None;
                    match ev.triple_term(self.atom, row)? {
                        Some(terms) => self.binds.set(row, &terms),
                        None => return Ok(false),
                    }
                }
            };
            if fits {
                self.given += 1;
                ev.check_size(self.given)?;
                return Ok(true);
            }
        }
    }
}

/// The variables that get their values from an atom, each with its position in the atom.
struct Binds {
    slots: [(usize, Slot); 4],
    len: usize,
}

impl Binds {
    fn new(atom: &Atom, bound: &[Bound]) -> Binds {
        let mut binds = Binds {
            slots: [(0, 0); 4],
            len: 0,
        };
        for (i, t) in atom.terms().enumerate() {
            if let PTerm::Var(s) = t
                && bound[s] == Bound::No
            {
                binds.slots[binds.len] = (i, s);
                binds.len += 1;
            }
        }
        binds
    }

    #[inline]
    fn list(&self) -> &[(usize, Slot)] {
        &self.slots[..self.len]
    }

    #[inline]
    fn clear(&self, row: &mut Row) {
        for &(_, s) in self.list() {
            row[s] = UNBOUND;
        }
    }

    /// Gives the variables their values; `false` if one of them would get two.
    #[inline]
    fn set(&self, row: &mut Row, values: &[Tid]) -> bool {
        self.list().iter().all(|&(i, s)| {
            let fits = !row[s].is_bound() || row[s] == values[i];
            row[s] = values[i];
            fits
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::Store;
    use super::super::{QueryOptions, QueryResult, parser, query, run_query, settings};
    use crate::graph::Snapshot;
    use crate::rdf::{self, Format, ParseOptions};

    const N: u64 = 2_000;

    /// `N` links `:n0 :next :n1 :next ...`, each node with a label and one of three classes (one node in
    /// four has the third), each link with an annotation; and in two graphs `N` links from one node.
    fn chain() -> Snapshot {
        let mut doc = String::from("PREFIX : <urn:>\n");
        for i in 0..N {
            let class = if i % 4 == 0 {
                "C"
            } else {
                ["A", "B"][usize::from(i % 4 == 1)]
            };
            doc += &format!(
                ":n{i} :next :n{} {{| :since {i} |}} ; :label \"{i}\" ; a :{class} .\n",
                i + 1
            );
        }
        for g in ["g", "h"] {
            let links = (0..N).map(|i| format!(":hub :to _:x{i} . "));
            doc += &format!(":{g} {{ {} }}\n", links.collect::<String>());
        }
        rdf::parse(&doc, Format::TriG, &ParseOptions::default(), "").unwrap()
    }

    /// The answer, and the store with the counts of the work for it.
    fn run(s: &Snapshot, query: &str) -> (QueryResult, Store) {
        let q = parser::parse_query(&format!("PREFIX : <urn:> {query}"), None).unwrap();
        let mut store = Store::of_snapshot(s);
        let settings = settings(&None, &None, 0, None).unwrap();
        let result = run_query(&mut store, &q, &[], settings).unwrap();
        (result, store)
    }

    /// The size of the answer (1 for `true`), and how many quads were read for it.
    fn work(s: &Snapshot, query: &str) -> (usize, u64) {
        let (result, store) = run(s, query);
        let size = match result {
            QueryResult::Solutions(s) => s.len(),
            QueryResult::Boolean(b) => usize::from(b),
            QueryResult::Graph(g) => g.len(),
        };
        (size, store.matched)
    }

    #[test]
    fn nothing_is_read_that_the_answer_does_not_need() {
        let s = chain();
        let mut wrong = Vec::new();
        for (query, size, read) in [
            ("SELECT * { ?s :next ?o } LIMIT 10", 10, 10),
            ("SELECT * { ?s :next ?o } LIMIT 10 OFFSET 5", 10, 15),
            ("SELECT * { ?s :next ?o } LIMIT 0", 0, 0),
            ("ASK { ?s ?p ?o }", 1, 1),
            // One match of the first pattern after the other, not all of them first.
            (
                "SELECT * { ?a :next ?b . ?b :next ?c . ?c :label ?l } LIMIT 10",
                10,
                30,
            ),
            ("ASK { ?a :next ?b . ?b :next ?c . ?c :label ?l }", 1, 3),
            (
                "SELECT * { ?a :next ?b OPTIONAL { ?b :label ?l } } LIMIT 10",
                10,
                20,
            ),
            (
                "SELECT * { ?a :next ?b FILTER(?a != :n0) } LIMIT 10",
                10,
                11,
            ),
            (
                "SELECT * { { ?a :next ?b } UNION { ?a :label ?b } } LIMIT 10",
                10,
                10,
            ),
            ("SELECT DISTINCT ?c { ?a a ?c } LIMIT 3", 3, 3),
            ("SELECT * { ?a :next ?b {| :since ?y |} } LIMIT 10", 10, 30),
            ("SELECT * { GRAPH ?g { ?a :to ?b } } LIMIT 10", 10, 10),
            ("SELECT * FROM :g FROM :h { ?a :to ?b } LIMIT 10", 10, 10),
            // The first solution on the left meets the ones on the right as they come.
            (
                "ASK { ?a :label ?l { ?b :next ?c } UNION { ?b :label ?c } }",
                1,
                2,
            ),
            (
                "SELECT * { { SELECT ?a { ?a :next ?b } LIMIT 5 } ?a :label ?l }",
                5,
                10,
            ),
            ("SELECT ?n { ?a a :C . ?a :next ?n } LIMIT 5", 5, 10),
            // Paths stop at the first node that will do.
            ("ASK { :n0 :next+ ?x }", 1, 1),
            ("ASK { :n0 :next+ :n5 }", 1, 5),
            ("SELECT * { :n7 (:next|^:next)* ?x } LIMIT 4", 4, 3),
            ("SELECT * { :hub !:next ?x } LIMIT 4", 0, 0),
            // No operator in a path reads on either, neither a step with many ends nor a closure.
            ("SELECT * { :n0 (:next+)? ?x } LIMIT 1", 1, 0),
            ("SELECT * { :n0 (:next+)? ?x } LIMIT 3", 3, 2),
            ("SELECT * { :n0 (:next/:next)+ ?x } LIMIT 3", 3, 6),
            ("SELECT * { GRAPH :g { :hub :to? ?x } } LIMIT 3", 3, 2),
            ("SELECT * { GRAPH :g { :hub :to+ ?x } } LIMIT 3", 3, 3),
            (
                "SELECT * { GRAPH :g { :hub (:to|:none)+ ?x } } LIMIT 3",
                3,
                3,
            ),
            (
                "SELECT * { GRAPH :g { :hub (:to/^:to/:to)+ ?x } } LIMIT 3",
                3,
                5,
            ),
            (
                "SELECT * { GRAPH :g { ?x (^:to|:none)+ :hub } } LIMIT 3",
                3,
                3,
            ),
            ("ASK { GRAPH :g { :hub (!:none)+ ?x } }", 1, 1),
            // A step to a given node reads the triples between the two.
            ("ASK { :n0 :next? :n1 }", 1, 1),
            ("ASK { :n0 (:none|:next)? :n1 }", 1, 1),
            ("ASK { :n0 (:next/:next)? :n2 }", 1, 2),
            // Between two variables they read which nodes have a first step, here a class or a link.
            ("ASK { ?x a+ ?y }", 1, N + 1),
            ("ASK { ?x (a?/:next)+ ?y }", 1, 2 * N + 1),
            // One quad for every solution of the pattern, and one for each `EXISTS`.
            (
                "SELECT * { ?a a :C FILTER EXISTS { ?a :next+ ?x } }",
                500,
                1_000,
            ),
            (
                "SELECT * { ?a a :C FILTER EXISTS { GRAPH ?g { ?h :to ?x } } }",
                500,
                1_000,
            ),
            (
                "SELECT * { ?a a :C FILTER NOT EXISTS { ?r :since ?y } }",
                0,
                1_000,
            ),
            // Sorting and grouping need everything, and so do the functions with a state. MINUS needs its
            // right side; on its left, :n1999 is the first that stays, the last but 888 in node ID order.
            ("SELECT * { ?s :next ?o } ORDER BY ?o LIMIT 10", 10, N),
            ("SELECT (COUNT(*) AS ?n) { ?s :next ?o } LIMIT 1", 1, N),
            (
                "SELECT * { ?a :next ?b MINUS { ?b :label ?l } } LIMIT 1",
                1,
                N + 1_112,
            ),
            ("SELECT ?s (RAND() AS ?r) { ?s :next ?o } LIMIT 10", 10, N),
            // But not what they have nothing to do with.
            (
                "SELECT ?s (RAND() AS ?r) { { SELECT ?s { ?s :next ?o } LIMIT 10 } }",
                10,
                10,
            ),
        ] {
            let got = work(&s, query);
            if got != (size, read) {
                wrong.push(format!("{query}: {got:?}, not {:?}", (size, read)));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_limit_of_solutions_is_not_reached_by_what_nobody_asks_for() {
        let s = chain();
        let run = |text: &str, max| {
            let options = QueryOptions {
                max_solutions: Some(max),
                ..QueryOptions::default()
            };
            query(&s, &format!("PREFIX : <urn:> {text}"), &options).is_ok()
        };
        for (query, enough) in [
            ("SELECT * { ?s :next ?o }", N),
            ("SELECT * { ?s :next ?o } LIMIT 10", 10),
            ("SELECT * { ?s :next ?o } LIMIT 10 OFFSET 5", 15),
            ("ASK { ?s :next ?o . ?x :label ?l }", 1),
            ("SELECT * { :n0 :next+ ?x } LIMIT 7", 7),
            ("SELECT * { ?a a :C FILTER EXISTS { ?r :since ?y } }", 500),
        ] {
            assert!(run(query, enough), "{query}");
            assert!(!run(query, enough - 1), "{query}");
        }
    }

    /// `VALUES` for the variables `?v0`, `?v1`, ... with `<urn:i>` for a number and `UNDEF` for 0.
    fn table(rows: &[Vec<usize>]) -> String {
        let term = |&k: &usize| match k {
            0 => "UNDEF".to_string(),
            k => format!("<urn:{k}>"),
        };
        let row =
            |r: &Vec<usize>| format!("({})", r.iter().map(term).collect::<Vec<_>>().join(" "));
        let names: String = (0..rows[0].len()).map(|v| format!("?v{v} ")).collect();
        let rows: String = rows.iter().map(row).collect();
        format!("VALUES ({names}) {{ {rows} }}")
    }

    fn empty() -> Snapshot {
        rdf::parse("", Format::Turtle, &ParseOptions::default(), "").unwrap()
    }

    #[test]
    fn joins_compare_only_solutions_that_can_agree() {
        // Rows of three variables. Every second one of the right side has a partner on the left.
        let n = 500;
        let rows = |row: &dyn Fn(usize) -> [usize; 3], step: usize| -> Vec<Vec<usize>> {
            (1..=n).map(|i| row(i * step).to_vec()).collect()
        };
        let x = |i: usize| [i, 0, 0];
        let y = |i: usize| [0, i, 0];
        let xy = |i: usize| [i, i, 0];
        let both = |a: Vec<Vec<usize>>, b: Vec<Vec<usize>>| [a, b].concat();
        let (some, all, none) = (n / 2, n as u64, 0);
        for (keyword, left, right, size, compared) in [
            // Without a variable in common no pair matters to MINUS.
            ("MINUS", rows(&x, 1), rows(&y, 1), n, none),
            ("MINUS", rows(&x, 1), rows(&x, 2), n - some, all / 2),
            ("MINUS", rows(&xy, 1), rows(&x, 2), n - some, all / 2),
            // Some rows on the right have it, and others do not.
            (
                "MINUS",
                rows(&x, 1),
                both(rows(&y, 1), rows(&x, 2)),
                n - some,
                all / 2,
            ),
            // The same on the left.
            (
                "MINUS",
                both(rows(&x, 1), rows(&y, 1)),
                rows(&y, 2),
                2 * n - some,
                all / 2,
            ),
            (
                "MINUS",
                both(rows(&x, 1), rows(&y, 1)),
                rows(&xy, 2),
                2 * (n - some),
                all,
            ),
            // The first left solution of a join meets all rows of the right side.
            ("", rows(&xy, 1), rows(&x, 2), some, all + all / 2),
            (
                "OPTIONAL",
                rows(&x, 1),
                both(rows(&xy, 2), rows(&x, 1)),
                n + some,
                3 * all + all / 2 - 1,
            ),
        ] {
            let query = format!(
                "SELECT * {{ {} {keyword} {{ {} }} }}",
                table(&left),
                table(&right)
            );
            let (result, store) = run(&empty(), &query);
            let found = result.solutions().unwrap().len();
            assert_eq!(
                (found, store.compared),
                (size, compared),
                "{keyword} {:?} {:?}",
                left[n - 1],
                right[n - 1]
            );
        }
    }

    #[test]
    fn a_long_list_is_one_look_for_each_solution() {
        let s = chain();
        // The even numbers below 2 * N, of which half are below N, in several forms.
        let list = |item: &dyn Fn(u64) -> String| -> String {
            let items: Vec<String> = (0..N).map(|i| item(2 * i)).collect();
            items.join(", ")
        };
        let iris = list(&|i| format!(":n{i}"));
        let strings = list(&|i| format!("'{i}'"));
        let numbers = list(&|i| format!("{i}{}", ["", ".0", "e0"][i as usize % 3]));
        // Within the first second of a day, with and without a time zone.
        let date_time = "<http://www.w3.org/2001/XMLSchema#dateTime>";
        let times =
            |zone: &str| list(&|i| format!("'2024-01-01T00:00:00.{i}1{zone}'^^{date_time}"));
        let (local, utc) = (times(""), times("Z"));
        let time = format!(
            "?s :label ?l BIND(STRDT(CONCAT('2024-01-01T00:00:00.', ?l, '1'), {date_time}) AS ?x)"
        );
        let time = time.as_str();
        for (pattern, list, size, looks) in [
            ("?s :next ?x", iris.clone(), N / 2, N),
            ("?s :label ?x", strings, N / 2, N),
            ("?r :since ?x", numbers, N / 2, N),
            (time, local, N / 2, N),
            // None of these can be compared, so neither `IN` nor `NOT IN` is true.
            (time, utc, 0, N),
            // Other items are compared in their places, if none before them is equal.
            ("?s :next ?x", format!("?s, {iris}"), N / 2, 2 * N),
            ("?s :next ?x", format!("{iris}, ?s, {iris}"), N / 2, 2 * N),
        ] {
            for not in ["", "NOT "] {
                let query = format!("SELECT ?x {{ {pattern} FILTER(?x {not}IN ({list})) }}");
                let (result, store) = run(&s, &query);
                let found = result.solutions().unwrap().len() as u64;
                assert_eq!(
                    (found, store.equated),
                    (size, looks),
                    "{pattern} {not}IN ({}...)",
                    &list[..40]
                );
            }
        }
    }

    #[test]
    fn joins_follow_their_definitions_in_order() {
        let mut state = 481u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let mut removed = 0;
        for round in 0..60 {
            // With five variables a side can have 32 sets of bound ones, more than there are indexes.
            let (width, values) = (1 + below(5), 1 + below(3));
            let mut rows = |n: usize| -> Vec<Vec<usize>> {
                let row = |_| (0..width).map(|_| below(values + 1)).collect();
                (0..n).map(row).collect()
            };
            let (left, right) = (rows(1 + round), rows(80 - round));
            let agree =
                |a: &[usize], b: &[usize]| a.iter().zip(b).all(|(x, y)| x == y || x * y == 0);
            let share = |a: &[usize], b: &[usize]| a.iter().zip(b).any(|(x, y)| x * y != 0);
            let mut expected: [Vec<Vec<usize>>; 3] = Default::default();
            for a in &left {
                let partners = right.iter().filter(|b| agree(a, b));
                let merged = partners.map(|b| a.iter().zip(b).map(|(x, y)| *x.max(y)).collect());
                let merged: Vec<Vec<usize>> = merged.collect();
                expected[0].extend(merged.clone());
                expected[1].extend(if merged.is_empty() {
                    vec![a.clone()]
                } else {
                    merged
                });
                if right.iter().any(|b| agree(a, b) && share(a, b)) {
                    removed += 1;
                } else {
                    expected[2].push(a.clone());
                }
            }
            for (keyword, expected) in ["", "OPTIONAL", "MINUS"].iter().zip(expected) {
                let query = format!(
                    "SELECT * {{ {} {keyword} {{ {} }} }}",
                    table(&left),
                    table(&right)
                );
                let (result, ..) = run(&empty(), &query);
                let value = |t: &Option<rdf::Term>| match t {
                    None => 0,
                    Some(t) => t.to_node_id()["urn:".len()..].parse().unwrap(),
                };
                let solutions = result.solutions().unwrap().rows().iter();
                let got: Vec<Vec<usize>> =
                    solutions.map(|r| r.iter().map(value).collect()).collect();
                assert_eq!(got, expected, "{query}");
            }
        }
        assert!(removed > 200, "{removed}");
    }
}
