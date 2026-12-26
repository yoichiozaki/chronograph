//! Evaluation of the algebra over a [`Store`]: multisets of solutions, bottom up, with index
//! nested loops for basic graph patterns.
//!
//! The order of solutions is deterministic: it depends only on the query, its parameters and
//! the content of the data (never on hash order, node handles or threads). A basic graph
//! pattern is matched triple by triple in a fixed order chosen from the bound positions,
//! reading adjacency (sorted by node ID) and edge keys (sorted); joins keep the order of their
//! left side and, within one left solution, of their right side; groups appear in the order of
//! their first solution.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::algebra::{Agg, Atom, CExpr, Op, PTerm, PathOp, Slot};
use super::ast::AggFunc;
use super::expr::{Fail, Val};
use super::store::{GraphSel, Store, Tid, UNBOUND};
use crate::error::{Error, Result};
use crate::rdf::Literal;

/// A solution: one term (or [`UNBOUND`]) per slot.
pub(crate) type Row = Vec<Tid>;

/// The dataset of a query: the default graph and the named graphs it may read.
#[derive(Clone, Debug)]
pub(crate) struct Dataset {
    pub(crate) default: GraphSel,
    /// `None`: every named graph of the store.
    pub(crate) named: Option<Vec<Arc<str>>>,
}

/// Limits and inputs of an evaluation that are not part of the query text.
#[derive(Clone, Debug, Default)]
pub(crate) struct Settings {
    /// The value of `NOW()`.
    pub(crate) now: Option<Literal>,
    /// Seed of `RAND()`, `UUID()`, `STRUUID()` and `BNODE()` labels.
    pub(crate) seed: u64,
    /// The base IRI of `IRI()`.
    pub(crate) base: Option<String>,
    /// The most solutions any operator may hold (`None`: no limit).
    pub(crate) max_solutions: Option<u64>,
}

pub(crate) struct Eval<'a> {
    pub(crate) store: &'a mut Store,
    pub(crate) slots: usize,
    pub(crate) dataset: Dataset,
    /// The active graph.
    pub(crate) graph: GraphSel,
    /// The substitution of the enclosing `EXISTS` (variables bound outside), or empty.
    pub(crate) subst: Row,
    pub(crate) settings: Settings,
    pub(crate) rng: u64,
    pub(crate) bnodes: u64,
    /// The blank nodes of `BNODE(string)` in the current solution.
    pub(crate) bnode_labels: HashMap<String, Arc<str>>,
    /// The regular expressions of `REGEX` and `REPLACE`, compiled once.
    pub(crate) patterns: super::regex::Patterns,
}

fn limit_error(n: u64) -> Error {
    Error::LimitExceeded(format!(
        "the query produced more than {n} intermediate solutions (max_solutions)"
    ))
}

impl<'a> Eval<'a> {
    pub(crate) fn new(
        store: &'a mut Store,
        slots: usize,
        dataset: Dataset,
        settings: Settings,
    ) -> Eval<'a> {
        let graph = dataset.default.clone();
        let rng = settings.seed ^ 0x9E37_79B9_7F4A_7C15;
        Eval {
            store,
            slots,
            dataset,
            graph,
            subst: Vec::new(),
            settings,
            rng,
            bnodes: 0,
            bnode_labels: HashMap::new(),
            patterns: super::regex::Patterns::default(),
        }
    }

    fn check_size(&self, n: usize) -> Result<()> {
        match self.settings.max_solutions {
            Some(max) if n as u64 > max => Err(limit_error(max)),
            _ => Ok(()),
        }
    }

    /// The value of slot `s` in `row`, or in the substitution of an enclosing `EXISTS`.
    #[inline]
    pub(crate) fn lookup(&self, row: &[Tid], s: Slot) -> Tid {
        let t = row[s];
        if t.is_bound() {
            return t;
        }
        self.subst.get(s).copied().unwrap_or(UNBOUND)
    }

    fn resolve(&self, row: &[Tid], t: PTerm) -> Option<Tid> {
        match t {
            PTerm::Const(c) => Some(c),
            PTerm::Var(s) => {
                let v = self.lookup(row, s);
                v.is_bound().then_some(v)
            }
        }
    }

    fn unit(&self) -> Row {
        vec![UNBOUND; self.slots]
    }

    pub(crate) fn eval(&mut self, op: &Op) -> Result<Vec<Row>> {
        let rows = match op {
            Op::Unit => vec![self.unit()],
            Op::Bgp(atoms) => {
                let seed = self.unit();
                self.bgp(atoms, seed)?
            }
            Op::Join(a, b) => {
                let left = self.eval(a)?;
                if let Op::Bgp(atoms) = &**b
                    && shares_vars(&left, atoms)
                {
                    let mut out = Vec::new();
                    for row in left {
                        out.extend(self.bgp(atoms, row)?);
                        self.check_size(out.len())?;
                    }
                    out
                } else {
                    let right = self.eval(b)?;
                    self.join(left, &right)?
                }
            }
            Op::LeftJoin(a, b, f) => {
                let left = self.eval(a)?;
                self.left_join(left, b, f.as_ref())?
            }
            Op::Filter(fs, a) => {
                let rows = self.eval(a)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    let mut keep = true;
                    for f in fs {
                        if !self.ebv_of(f, &row)? {
                            keep = false;
                            break;
                        }
                    }
                    if keep {
                        out.push(row);
                    }
                }
                out
            }
            Op::Union(ops) => {
                let mut out = Vec::new();
                for o in ops {
                    out.extend(self.eval(o)?);
                    self.check_size(out.len())?;
                }
                out
            }
            Op::Minus(a, b) => {
                let left = self.eval(a)?;
                let right = self.eval(b)?;
                self.minus(left, &right)
            }
            Op::Graph(name, inner) => self.graph(*name, inner)?,
            Op::Extend(a, items) => {
                let mut rows = self.eval(a)?;
                for row in &mut rows {
                    // BNODE(string) gives one blank node per string and solution.
                    self.bnode_labels.clear();
                    for (s, e) in items {
                        if let Some(t) = self.value_tid(e, row)? {
                            row[*s] = t;
                        }
                    }
                }
                rows
            }
            Op::Table(slots, data) => {
                let mut out = Vec::with_capacity(data.len());
                'rows: for d in data {
                    let mut row = self.unit();
                    for (&s, &t) in slots.iter().zip(d) {
                        // Under an EXISTS substitution, rows must agree with it.
                        let outer = self.subst.get(s).copied().unwrap_or(UNBOUND);
                        if outer.is_bound() && t.is_bound() && outer != t {
                            continue 'rows;
                        }
                        if !outer.is_bound() {
                            row[s] = t;
                        }
                    }
                    out.push(row);
                }
                out
            }
            Op::Service(silent, message) => {
                if *silent {
                    vec![self.unit()]
                } else {
                    return Err(Error::InvalidArgument(message.clone()));
                }
            }
            Op::Group { input, keys, aggs } => {
                let rows = self.eval(input)?;
                self.group(rows, keys, aggs)?
            }
            Op::OrderBy(a, conds) => {
                let rows = self.eval(a)?;
                self.order(rows, conds)?
            }
            Op::Project(a, map) => {
                let rows = self.eval(a)?;
                rows.into_iter()
                    .map(|r| {
                        let mut out = vec![UNBOUND; self.slots];
                        for &(from, to) in map {
                            out[to] = r[from];
                        }
                        out
                    })
                    .collect()
            }
            Op::Distinct(a) => {
                let rows = self.eval(a)?;
                let mut seen: HashSet<Row> = HashSet::with_capacity(rows.len());
                rows.into_iter()
                    .filter(|r| seen.insert(r.clone()))
                    .collect()
            }
            Op::Slice(a, offset, limit) => {
                let rows = self.eval(a)?;
                let start = (*offset).min(rows.len() as u64) as usize;
                let end = match limit {
                    Some(l) => start
                        .saturating_add((*l).min(usize::MAX as u64) as usize)
                        .min(rows.len()),
                    None => rows.len(),
                };
                rows[start..end].to_vec()
            }
        };
        self.check_size(rows.len())?;
        Ok(rows)
    }

    // ----- joins -----

    /// `left ⋈ right`: for each left solution, the compatible right solutions merged, in
    /// order. A hash index on the variables bound in every solution of both sides narrows the
    /// candidates.
    fn join(&mut self, left: Vec<Row>, right: &[Row]) -> Result<Vec<Row>> {
        if left.is_empty() || right.is_empty() {
            return Ok(Vec::new());
        }
        let keys = common_certain(&left, right, self.slots);
        let index = build_index(right, &keys);
        let mut out = Vec::new();
        for l in &left {
            let candidates = probe(&index, right.len(), l, &keys);
            for i in candidates.as_slice() {
                if let Some(m) = merge(l, &right[i]) {
                    out.push(m);
                }
            }
            self.check_size(out.len())?;
        }
        Ok(out)
    }

    fn left_join(&mut self, left: Vec<Row>, b: &Op, f: Option<&CExpr>) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        if let Op::Bgp(atoms) = b {
            for l in left {
                let matches = self.bgp(atoms, l.clone())?;
                let mut any = false;
                for m in matches {
                    if f.map_or(Ok(true), |f| self.ebv_of(f, &m))? {
                        any = true;
                        out.push(m);
                    }
                }
                if !any {
                    out.push(l);
                }
                self.check_size(out.len())?;
            }
            return Ok(out);
        }
        let right = self.eval(b)?;
        let keys = common_certain(&left, &right, self.slots);
        let index = build_index(&right, &keys);
        for l in left {
            let candidates = probe(&index, right.len(), &l, &keys);
            let mut any = false;
            for i in candidates.as_slice() {
                if let Some(m) = merge(&l, &right[i])
                    && f.map_or(Ok(true), |f| self.ebv_of(f, &m))?
                {
                    any = true;
                    out.push(m);
                }
            }
            if !any {
                out.push(l);
            }
            self.check_size(out.len())?;
        }
        Ok(out)
    }

    /// `left − right`: the left solutions with no compatible right solution that shares a
    /// bound variable. An index narrows the candidates as in [`join`](Self::join).
    fn minus(&self, left: Vec<Row>, right: &[Row]) -> Vec<Row> {
        let keys = common_certain(&left, right, self.slots);
        let index = build_index(right, &keys);
        let removes = |l: &Row, r: &Row| {
            let mut shared = false;
            for (a, b) in l.iter().zip(r) {
                if a.is_bound() && b.is_bound() {
                    if a != b {
                        return false;
                    }
                    shared = true;
                }
            }
            shared
        };
        left.into_iter()
            .filter(|l| match probe(&index, right.len(), l, &keys) {
                Candidates::All(_) => !right.iter().any(|r| removes(l, r)),
                Candidates::Some(list) => !list.iter().any(|&i| removes(l, &right[i])),
            })
            .collect()
    }

    fn graph(&mut self, name: PTerm, inner: &Op) -> Result<Vec<Row>> {
        let names: Vec<Arc<str>> = match &self.dataset.named {
            Some(list) => list.clone(),
            None => self.store.named_graphs(),
        };
        let saved = self.graph.clone();
        let mut out = Vec::new();
        let fixed = match name {
            PTerm::Const(t) => Some(t),
            PTerm::Var(s) => {
                let v = self.subst.get(s).copied().unwrap_or(UNBOUND);
                v.is_bound().then_some(v)
            }
        };
        let result = (|| -> Result<()> {
            for g in &names {
                let gt = self.store.intern_id(g);
                if fixed.is_some_and(|f| f != gt) {
                    continue;
                }
                self.graph = GraphSel::Named(g.clone());
                let rows = self.eval(inner)?;
                for mut row in rows {
                    if let PTerm::Var(s) = name
                        && fixed.is_none()
                    {
                        if row[s].is_bound() && row[s] != gt {
                            continue;
                        }
                        row[s] = gt;
                    }
                    out.push(row);
                }
                self.check_size(out.len())?;
            }
            Ok(())
        })();
        self.graph = saved;
        result?;
        Ok(out)
    }

    // ----- basic graph patterns -----

    /// The solutions of a basic graph pattern that extend `seed`.
    pub(crate) fn bgp(&mut self, atoms: &[Atom], seed: Row) -> Result<Vec<Row>> {
        let order = self.order_atoms(atoms, &seed);
        let mut current = vec![seed];
        for &k in &order {
            let mut next = Vec::new();
            for row in &current {
                self.extend_atom(&atoms[k], row, &mut next)?;
                self.check_size(next.len())?;
            }
            current = next;
            if current.is_empty() {
                break;
            }
        }
        Ok(current)
    }

    /// A matching order: repeatedly the atom expected to match the fewest triples given the
    /// variables bound by the atoms before it (both ends bound; then one end bound, by the
    /// number of neighbors of that end; then the predicate alone, by its triples; then paths
    /// and unbound patterns), ties in written order. Every estimate depends only on the content,
    /// so the order of solutions does too.
    fn order_atoms(&mut self, atoms: &[Atom], seed: &Row) -> Vec<usize> {
        let mut bound: HashSet<Slot> = (0..self.slots)
            .filter(|&s| self.lookup(seed, s).is_bound())
            .collect();
        let mut left: Vec<usize> = (0..atoms.len()).collect();
        let mut order = Vec::with_capacity(atoms.len());
        while !left.is_empty() {
            let mut best = 0;
            let mut best_score = u64::MAX;
            for (i, &k) in left.iter().enumerate() {
                let score = self.score(&atoms[k], &bound, seed);
                if score < best_score {
                    best_score = score;
                    best = i;
                }
            }
            let k = left.remove(best);
            for t in atoms[k].terms() {
                if let PTerm::Var(s) = t {
                    bound.insert(s);
                }
            }
            order.push(k);
        }
        order
    }

    /// The expected matches of `t` at one end of a triple pattern: the number of neighbors of
    /// a constant or of a value bound by the seed, and 1 for a variable that an earlier atom
    /// binds (a join variable, whose values are not known yet).
    fn end_estimate(&self, t: PTerm, seed: &Row, outgoing: bool) -> u64 {
        let value = match t {
            PTerm::Const(c) => c,
            PTerm::Var(s) => self.lookup(seed, s),
        };
        if value.is_bound() {
            self.store.degree(value, outgoing)
        } else {
            1
        }
    }

    fn score(&mut self, atom: &Atom, bound: &HashSet<Slot>, seed: &Row) -> u64 {
        const MAX: u64 = (1 << 40) - 1;
        let is_bound = |t: &PTerm| match t {
            PTerm::Const(_) => true,
            PTerm::Var(s) => bound.contains(s),
        };
        // The class of the atom, then an estimate, then the bound positions.
        let rank =
            |class: u64, estimate: u64, sub: u64| (class << 48) | (estimate.min(MAX) << 4) | sub;
        match atom {
            Atom::Triple(t) => match (is_bound(&t.s), is_bound(&t.p), is_bound(&t.o)) {
                (true, _, true) => rank(0, 0, 0),
                (true, p, false) => {
                    rank(1, self.end_estimate(t.s, seed, true), if p { 1 } else { 3 })
                }
                (false, p, true) => rank(
                    1,
                    self.end_estimate(t.o, seed, false),
                    if p { 2 } else { 4 },
                ),
                (false, true, false) => {
                    let count = match t.p {
                        PTerm::Const(p) => self.store.predicate_count(p),
                        PTerm::Var(_) => MAX,
                    };
                    rank(2, count, 0)
                }
                (false, false, false) => rank(4, 0, 0),
            },
            Atom::Path(s, _, o) => {
                if is_bound(s) || is_bound(o) {
                    rank(3, 0, 0)
                } else {
                    rank(5, 0, 0)
                }
            }
        }
    }

    /// Extends `row` with every match of `atom`.
    fn extend_atom(&mut self, atom: &Atom, row: &Row, out: &mut Vec<Row>) -> Result<()> {
        match atom {
            Atom::Triple(t) => {
                let (s, p, o) = (
                    self.resolve(row, t.s),
                    self.resolve(row, t.p),
                    self.resolve(row, t.o),
                );
                // The positions this match binds: variables unbound in the row and in the
                // substitution of an enclosing EXISTS (substituted ones were read from it).
                let target = |pos: PTerm| match pos {
                    PTerm::Var(slot) if !self.lookup(row, slot).is_bound() => Some(slot),
                    _ => None,
                };
                let targets = [target(t.s), target(t.p), target(t.o)];
                let graph = self.graph.clone();
                self.store
                    .match_quads(s, p, o, &graph, &mut |_, ms, mp, mo| {
                        let mut new = row.clone();
                        for (target, value) in targets.iter().zip([ms, mp, mo]) {
                            if let Some(slot) = *target {
                                if new[slot].is_bound() {
                                    if new[slot] != value {
                                        return Ok(());
                                    }
                                } else {
                                    new[slot] = value;
                                }
                            }
                        }
                        out.push(new);
                        Ok(())
                    })?;
                Ok(())
            }
            Atom::Path(s, path, o) => {
                let (bs, bo) = (self.resolve(row, *s), self.resolve(row, *o));
                let pairs = self.path_pairs(bs, path, bo)?;
                // An end bound by an earlier solution (not by the pattern or an EXISTS
                // substitution) stands for the variable of a separately evaluated path: a
                // zero-length match needs it to be a node of the graph.
                let row_bound =
                    |pos: &PTerm| matches!(pos, PTerm::Var(slot) if row[*slot].is_bound());
                let check_zero = row_bound(s) || row_bound(o);
                for (x, y) in pairs {
                    if check_zero && x == y && !self.in_graph(x)? {
                        continue;
                    }
                    let mut new = row.clone();
                    let mut ok = true;
                    for (pos, value) in [(*s, x), (*o, y)] {
                        if let PTerm::Var(slot) = pos {
                            let sub = self.subst.get(slot).copied().unwrap_or(UNBOUND);
                            if sub.is_bound() && !new[slot].is_bound() {
                                if sub != value {
                                    ok = false;
                                }
                                continue;
                            }
                            if new[slot].is_bound() {
                                if new[slot] != value {
                                    ok = false;
                                }
                            } else {
                                new[slot] = value;
                            }
                        }
                    }
                    if ok {
                        out.push(new);
                    }
                }
                Ok(())
            }
        }
    }

    // ----- property paths -----

    /// Whether `t` is a subject or an object of the active graph.
    fn in_graph(&mut self, t: Tid) -> Result<bool> {
        let graph = self.graph.clone();
        let mut found = false;
        self.store
            .match_quads(Some(t), None, None, &graph, &mut |_, _, _, _| {
                found = true;
                Ok(())
            })?;
        if !found {
            self.store
                .match_quads(None, None, Some(t), &graph, &mut |_, _, _, _| {
                    found = true;
                    Ok(())
                })?;
        }
        Ok(found)
    }

    /// The `(start, end)` pairs of a path with optionally bound ends. Closures are sets: each
    /// pair occurs once.
    fn path_pairs(
        &mut self,
        s: Option<Tid>,
        path: &PathOp,
        o: Option<Tid>,
    ) -> Result<Vec<(Tid, Tid)>> {
        match (s, o) {
            (Some(x), _) => {
                // With both ends bound a closure stops as soon as it reaches the end.
                let ends = match (path, o) {
                    (PathOp::ZeroOrMore(p), Some(_)) => self.closure(x, p, true, true, o)?,
                    (PathOp::OneOrMore(p), Some(_)) => self.closure(x, p, true, false, o)?,
                    _ => self.path_from(x, path, true)?,
                };
                Ok(ends
                    .into_iter()
                    .filter(|e| o.is_none_or(|o| o == *e))
                    .map(|e| (x, e))
                    .collect())
            }
            (None, Some(y)) => {
                let starts = self.path_from(y, path, false)?;
                Ok(starts.into_iter().map(|b| (b, y)).collect())
            }
            (None, None) => {
                let graph = self.graph.clone();
                let mut out = Vec::new();
                match path {
                    PathOp::Negated(..) => {
                        self.negated_pairs(path, None, None, &mut out)?;
                    }
                    _ => {
                        for x in self.store.graph_nodes(&graph)? {
                            for e in self.path_from(x, path, true)? {
                                out.push((x, e));
                            }
                        }
                    }
                }
                Ok(out)
            }
        }
    }

    /// The ends of `path` from `start` (forward) or the starts that reach `start` (backward).
    /// Closures and their insides have set semantics; a top-level negated property set keeps
    /// one result per triple.
    fn path_from(&mut self, start: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        match path {
            PathOp::ZeroOrMore(p) => self.closure(start, p, forward, true, None),
            PathOp::OneOrMore(p) => self.closure(start, p, forward, false, None),
            PathOp::ZeroOrOne(p) => {
                // The ends of a step are distinct.
                let mut out = vec![start];
                let ends = self.step(start, p, forward)?;
                out.extend(ends.into_iter().filter(|&e| e != start));
                Ok(out)
            }
            PathOp::Negated(..) => {
                let mut pairs = Vec::new();
                if forward {
                    self.negated_pairs(path, Some(start), None, &mut pairs)?;
                    Ok(pairs.into_iter().map(|(_, e)| e).collect())
                } else {
                    self.negated_pairs(path, None, Some(start), &mut pairs)?;
                    Ok(pairs.into_iter().map(|(b, _)| b).collect())
                }
            }
            _ => self.step(start, path, forward),
        }
    }

    /// One application of a path (set semantics), forward or backward.
    fn step(&mut self, node: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        let graph = self.graph.clone();
        let mut out: Vec<Tid> = Vec::new();
        let mut seen: HashSet<Tid> = HashSet::new();
        let mut push = |t: Tid, out: &mut Vec<Tid>| {
            if seen.insert(t) {
                out.push(t);
            }
        };
        match path {
            PathOp::Link(p) => {
                let mut found = Vec::new();
                if forward {
                    self.store.match_quads(
                        Some(node),
                        Some(*p),
                        None,
                        &graph,
                        &mut |_, _, _, o| {
                            found.push(o);
                            Ok(())
                        },
                    )?;
                } else {
                    self.store.match_quads(
                        None,
                        Some(*p),
                        Some(node),
                        &graph,
                        &mut |_, s, _, _| {
                            found.push(s);
                            Ok(())
                        },
                    )?;
                }
                for t in found {
                    push(t, &mut out);
                }
            }
            PathOp::Inverse(p) => {
                for t in self.step(node, p, !forward)? {
                    push(t, &mut out);
                }
            }
            PathOp::Seq(items) => {
                let mut frontier = vec![node];
                let order: Vec<&PathOp> = if forward {
                    items.iter().collect()
                } else {
                    items.iter().rev().collect()
                };
                for item in order {
                    let mut next = Vec::new();
                    let mut seen_next = HashSet::new();
                    for f in frontier {
                        for t in self.path_from(f, item, forward)? {
                            if seen_next.insert(t) {
                                next.push(t);
                            }
                        }
                    }
                    frontier = next;
                }
                for t in frontier {
                    push(t, &mut out);
                }
            }
            PathOp::Alt(items) => {
                for item in items {
                    for t in self.path_from(node, item, forward)? {
                        push(t, &mut out);
                    }
                }
            }
            PathOp::ZeroOrMore(_)
            | PathOp::OneOrMore(_)
            | PathOp::ZeroOrOne(_)
            | PathOp::Negated(..) => {
                for t in self.path_from(node, path, forward)? {
                    push(t, &mut out);
                }
            }
        }
        Ok(out)
    }

    /// The nodes reachable by one or more applications of `p` (and `start` itself when
    /// `zero`), breadth first; only `[target]` once it is reached, if one is given.
    fn closure(
        &mut self,
        start: Tid,
        p: &PathOp,
        forward: bool,
        zero: bool,
        target: Option<Tid>,
    ) -> Result<Vec<Tid>> {
        let mut seen: HashSet<Tid> = HashSet::new();
        let mut out = Vec::new();
        if zero {
            if target == Some(start) {
                return Ok(vec![start]);
            }
            seen.insert(start);
            out.push(start);
        }
        let mut frontier = vec![start];
        let mut visited_from: HashSet<Tid> = HashSet::new();
        while !frontier.is_empty() {
            let mut next = Vec::new();
            for f in frontier {
                if !visited_from.insert(f) {
                    continue;
                }
                for t in self.step(f, p, forward)? {
                    if target == Some(t) {
                        return Ok(vec![t]);
                    }
                    if seen.insert(t) {
                        out.push(t);
                    }
                    next.push(t);
                }
            }
            self.check_size(out.len())?;
            frontier = next;
        }
        Ok(out)
    }

    /// The pairs of a negated property set: one per triple whose predicate is not excluded.
    fn negated_pairs(
        &mut self,
        path: &PathOp,
        s: Option<Tid>,
        o: Option<Tid>,
        out: &mut Vec<(Tid, Tid)>,
    ) -> Result<()> {
        let PathOp::Negated(fwd, inv) = path else {
            unreachable!("a negated property set")
        };
        let graph = self.graph.clone();
        let forward_part = !fwd.is_empty() || inv.is_empty();
        if forward_part {
            self.store
                .match_quads(s, None, o, &graph, &mut |_, a, p, b| {
                    if !fwd.contains(&p) {
                        out.push((a, b));
                    }
                    Ok(())
                })?;
        }
        if !inv.is_empty() {
            // `^p` in the set: links from the end to the start whose predicate is not excluded.
            self.store
                .match_quads(o, None, s, &graph, &mut |_, a, p, b| {
                    if !inv.contains(&p) {
                        out.push((b, a));
                    }
                    Ok(())
                })?;
        }
        Ok(())
    }

    // ----- grouping -----

    fn group(
        &mut self,
        rows: Vec<Row>,
        keys: &[(CExpr, Slot)],
        aggs: &[(Slot, Agg)],
    ) -> Result<Vec<Row>> {
        let mut groups: Vec<(Vec<Tid>, Vec<usize>)> = Vec::new();
        if keys.is_empty() {
            groups.push((Vec::new(), (0..rows.len()).collect()));
        } else {
            let mut index: HashMap<Vec<Tid>, usize> = HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                let mut key = Vec::with_capacity(keys.len());
                for (e, _) in keys {
                    key.push(self.value_tid(e, row)?.unwrap_or(UNBOUND));
                }
                match index.get(&key) {
                    Some(&g) => groups[g].1.push(i),
                    None => {
                        index.insert(key.clone(), groups.len());
                        groups.push((key, vec![i]));
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(groups.len());
        for (key, members) in groups {
            let mut row = self.unit();
            for ((_, s), t) in keys.iter().zip(&key) {
                row[*s] = *t;
            }
            for (s, agg) in aggs {
                if let Some(v) = self.aggregate(agg, &rows, &members)? {
                    row[*s] = v;
                }
            }
            out.push(row);
        }
        Ok(out)
    }

    /// The value of an aggregate over the solutions `members` of `rows` (`None`: an error, the
    /// variable stays unbound).
    fn aggregate(&mut self, agg: &Agg, rows: &[Row], members: &[usize]) -> Result<Option<Tid>> {
        let Some(expr) = &agg.expr else {
            // COUNT(*) and COUNT(DISTINCT *).
            let n = if agg.distinct {
                let mut seen: HashSet<&Row> = HashSet::new();
                members.iter().filter(|&&i| seen.insert(&rows[i])).count()
            } else {
                members.len()
            };
            return Ok(Some(self.integer(n as u64)));
        };
        let mut values: Vec<Tid> = Vec::with_capacity(members.len());
        let mut errors = 0usize;
        for &i in members {
            match self.value_tid(expr, &rows[i])? {
                Some(t) => values.push(t),
                None => errors += 1,
            }
        }
        if agg.distinct {
            let mut seen = HashSet::new();
            values.retain(|t| seen.insert(*t));
        }
        Ok(match agg.func {
            AggFunc::Count => Some(self.integer(values.len() as u64)),
            AggFunc::Sum | AggFunc::Avg => {
                if errors > 0 {
                    return Ok(None);
                }
                let mut total = Val::integer(0);
                for &t in &values {
                    match self.add_values(&total, &Val::Id(t)) {
                        Ok(v) => total = v,
                        Err(Fail::Expr) => return Ok(None),
                        Err(Fail::Hard(e)) => return Err(e),
                    }
                }
                if agg.func == AggFunc::Avg && !values.is_empty() {
                    let count = Val::integer(values.len() as u64);
                    match self.divide_values(&total, &count) {
                        Ok(v) => total = v,
                        Err(Fail::Expr) => return Ok(None),
                        Err(Fail::Hard(e)) => return Err(e),
                    }
                }
                Some(self.intern_val(total))
            }
            AggFunc::Min | AggFunc::Max => {
                let mut best: Option<Tid> = None;
                for &t in &values {
                    best = Some(match best {
                        None => t,
                        Some(b) => {
                            let c = self.order_cmp(Some(t), Some(b));
                            let better = if agg.func == AggFunc::Min {
                                c == Ordering::Less
                            } else {
                                c == Ordering::Greater
                            };
                            if better { t } else { b }
                        }
                    });
                }
                best
            }
            AggFunc::Sample => values.first().copied(),
            AggFunc::GroupConcat => {
                let mut parts = Vec::with_capacity(values.len());
                for &t in &values {
                    match self.string_of(t) {
                        Some(s) => parts.push(s),
                        None => return Ok(None),
                    }
                }
                let text = parts.join(&agg.separator);
                Some(self.intern_val(Val::Str(text, None)))
            }
        })
    }

    // ----- ordering -----

    fn order(&mut self, rows: Vec<Row>, conds: &[(CExpr, bool)]) -> Result<Vec<Row>> {
        let mut keyed: Vec<(Vec<Option<Tid>>, Row)> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut key = Vec::with_capacity(conds.len());
            for (e, _) in conds {
                key.push(self.value_tid(e, &row)?);
            }
            keyed.push((key, row));
        }
        let mut sort_keys: HashMap<Tid, super::expr::SortKey> = HashMap::new();
        for (key, _) in &keyed {
            for t in key.iter().flatten() {
                if !sort_keys.contains_key(t) {
                    let k = self.sort_key(*t);
                    sort_keys.insert(*t, k);
                }
            }
        }
        keyed.sort_by(|(a, _), (b, _)| {
            for ((x, y), (_, descending)) in a.iter().zip(b).zip(conds) {
                let c =
                    super::expr::compare_keys(x.map(|t| &sort_keys[&t]), y.map(|t| &sort_keys[&t]));
                let c = if *descending { c.reverse() } else { c };
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        });
        Ok(keyed.into_iter().map(|(_, r)| r).collect())
    }
}

/// Whether some solution in `rows` binds a variable of `atoms` (so that matching them per
/// solution narrows the search).
fn shares_vars(rows: &[Row], atoms: &[Atom]) -> bool {
    let Some(first) = rows.first() else {
        return false;
    };
    rows.len() < 2
        || atoms.iter().any(|a| {
            a.terms().iter().any(|t| match t {
                PTerm::Var(s) => first[*s].is_bound(),
                PTerm::Const(_) => false,
            })
        })
}

/// The slots bound in every solution of both sides.
fn common_certain(left: &[Row], right: &[Row], slots: usize) -> Vec<Slot> {
    (0..slots)
        .filter(|&s| left.iter().all(|r| r[s].is_bound()) && right.iter().all(|r| r[s].is_bound()))
        .collect()
}

enum Candidates<'i> {
    All(usize),
    Some(&'i [usize]),
}

impl Candidates<'_> {
    fn as_slice(&self) -> Vec<usize> {
        match self {
            Candidates::All(n) => (0..*n).collect(),
            Candidates::Some(s) => s.to_vec(),
        }
    }
}

fn build_index(rows: &[Row], keys: &[Slot]) -> HashMap<Vec<Tid>, Vec<usize>> {
    let mut index: HashMap<Vec<Tid>, Vec<usize>> = HashMap::new();
    if keys.is_empty() {
        return index;
    }
    for (i, r) in rows.iter().enumerate() {
        index
            .entry(keys.iter().map(|&s| r[s]).collect())
            .or_default()
            .push(i);
    }
    index
}

fn probe<'i>(
    index: &'i HashMap<Vec<Tid>, Vec<usize>>,
    n: usize,
    row: &Row,
    keys: &[Slot],
) -> Candidates<'i> {
    if keys.is_empty() {
        return Candidates::All(n);
    }
    let key: Vec<Tid> = keys.iter().map(|&s| row[s]).collect();
    match index.get(&key) {
        Some(list) => Candidates::Some(list),
        None => Candidates::Some(&[]),
    }
}

/// The union of two compatible solutions, `None` if they disagree on a variable.
pub(crate) fn merge(a: &Row, b: &Row) -> Option<Row> {
    let mut out = a.clone();
    for (x, y) in out.iter_mut().zip(b) {
        if y.is_bound() {
            if x.is_bound() {
                if x != y {
                    return None;
                }
            } else {
                *x = *y;
            }
        }
    }
    Some(out)
}
