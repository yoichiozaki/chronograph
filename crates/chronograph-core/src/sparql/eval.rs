//! Evaluation of the algebra over a [`Store`]: multisets of solutions, bottom up, with index
//! nested loops for basic graph patterns.
//!
//! The order of solutions is deterministic: it depends only on the query, its parameters and
//! the content of the data (never on hash order, node handles or threads). A basic graph
//! pattern is matched triple by triple in an order chosen from the bound positions and the data,
//! reading adjacency (sorted by node ID) and edge keys (sorted); joins keep the order of their
//! left side and, within one left solution, of their right side; groups appear in the order of
//! their first solution.
//!
//! [`Eval::eval`] and the evaluation of expressions recurse along the nesting of the query (at
//! most `parser::MAX_NESTING` levels), so what one operator does is in a function of its own:
//! the frames on the way down stay small.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::Boxed as Result;
use super::algebra::{Agg, Atom, CExpr, Op, Over, PTerm, PathOp, Slot, Step, TPos};
use super::ast::{AggFunc, DatasetClause};
use super::expr::{Fail, Val, too_deep};
use super::store::{GraphSel, Store, Tid, UNBOUND};
use crate::error::Error;
use crate::rdf::{self, Iri, Literal, Term, Triple};

/// A solution: one term (or [`UNBOUND`]) per slot.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    terms: Vec<Tid>,
    /// Which solution this is to `BNODE(string)`, 0 before the first expression is evaluated
    /// for it. Filters, assignments and sorting keep a solution, joins and projections make new
    /// ones.
    scope: u64,
}

impl Row {
    fn new(terms: Vec<Tid>) -> Row {
        Row { terms, scope: 0 }
    }

    pub(crate) fn scope(&self) -> u64 {
        self.scope
    }

    /// The start of another solution with the same bindings.
    fn renewed(&self) -> Row {
        Row::new(self.terms.clone())
    }
}

impl std::ops::Deref for Row {
    type Target = [Tid];

    fn deref(&self) -> &[Tid] {
        &self.terms
    }
}

impl std::ops::DerefMut for Row {
    fn deref_mut(&mut self) -> &mut [Tid] {
        &mut self.terms
    }
}

/// The dataset of a query: the default graph and the named graphs it may read.
#[derive(Clone, Debug)]
pub(crate) struct Dataset {
    pub(crate) default: GraphSel,
    /// The only named graphs, if the store has them (`None`: every named graph of the store).
    pub(crate) named: Option<BTreeSet<Arc<str>>>,
}

impl Dataset {
    /// The dataset that `FROM` and `FROM NAMED` (or `USING` and `USING NAMED`) describe. "Using
    /// the same IRI in two or more FROM NAMED clauses results in one named graph" (section
    /// 13.2.2), and one graph is merged once.
    pub(crate) fn of_clause(clause: &DatasetClause) -> Dataset {
        let names = |iris: &[Iri]| -> BTreeSet<Arc<str>> {
            iris.iter().map(|i| i.as_arc().clone()).collect()
        };
        let mut merged = names(&clause.default);
        Dataset {
            default: match merged.pop_first() {
                Some(one) if merged.is_empty() => GraphSel::Named(one),
                first => GraphSel::Union(first.into_iter().chain(merged).collect()),
            },
            named: Some(names(&clause.named)),
        }
    }
}

/// Limits and inputs of an evaluation that are not part of the query text.
#[derive(Clone, Debug, Default)]
pub(crate) struct Settings {
    /// The value of `NOW()`.
    pub(crate) now: Option<Literal>,
    /// The seed of [`Random`].
    pub(crate) seed: u64,
    /// The base IRI of `IRI()`.
    pub(crate) base: Option<String>,
    /// The most solutions any operator may hold (`None`: no limit).
    pub(crate) max_solutions: Option<u64>,
    /// Whether the solutions are those of an update, which gives new blank nodes their labels when
    /// it writes them.
    pub(crate) update: bool,
}

/// The random numbers behind `RAND()`, `UUID()` and `STRUUID()`: a reproducible sequence
/// (xorshift64*) for each seed. An update request has one for all its operations.
#[derive(Debug)]
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Random {
        const START: u64 = 0x9E37_79B9_7F4A_7C15;
        // The state 0 would stay 0.
        Random(if seed == START { START } else { seed ^ START })
    }

    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// The score of a triple pattern with a constant predicate and two unbound ends (see
/// [`Eval::next_atom`]).
const SCAN: u64 = 2 << 48;

pub(crate) struct Eval<'a> {
    pub(crate) store: &'a mut Store,
    pub(crate) slots: usize,
    pub(crate) dataset: Dataset,
    /// The active graph.
    pub(crate) graph: GraphSel,
    /// The substitution of the enclosing `EXISTS`, or empty: the values of the variables that
    /// are bound outside. A solution inside never binds such a variable to anything else.
    pub(crate) subst: Vec<Tid>,
    pub(crate) settings: Settings,
    pub(crate) random: &'a mut Random,
    pub(crate) bnodes: u64,
    /// The last scope given to a solution (see [`Row`]).
    scopes: u64,
    /// The blank nodes of `BNODE(string)`, by the scope of the solution and the string.
    pub(crate) bnode_labels: HashMap<(u64, String), Arc<str>>,
    /// The regular expressions of `REGEX` and `REPLACE`, compiled once.
    pub(crate) patterns: super::regex::Patterns,
}

fn limit_error(n: u64) -> Box<Error> {
    Box::new(Error::LimitExceeded(format!(
        "the query produced more than {n} intermediate solutions (max_solutions)"
    )))
}

impl<'a> Eval<'a> {
    pub(crate) fn new(
        store: &'a mut Store,
        slots: usize,
        dataset: Dataset,
        settings: Settings,
        random: &'a mut Random,
    ) -> Eval<'a> {
        let graph = dataset.default.clone();
        if let (GraphSel::Union(graphs), Some(named)) = (&graph, &dataset.named)
            && graphs.len() > 1
        {
            store.merge(graphs, named);
        }
        Eval {
            store,
            slots,
            dataset,
            graph,
            subst: Vec::new(),
            settings,
            random,
            bnodes: 0,
            scopes: 0,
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
        self.substituted(s)
    }

    /// The value an enclosing `EXISTS` gives to slot `s`.
    #[inline]
    fn substituted(&self, s: Slot) -> Tid {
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
        Row::new(vec![UNBOUND; self.slots])
    }

    /// Makes `row` a solution that expressions can be evaluated for.
    pub(crate) fn begin(&mut self, row: &mut Row) {
        if row.scope == 0 {
            self.scopes += 1;
            row.scope = self.scopes;
        }
    }

    pub(crate) fn eval(&mut self, op: &Op) -> Result<Vec<Row>> {
        let rows = match op {
            Op::Unit => Ok(vec![self.unit()]),
            Op::Bgp(atoms) => self.bgp(atoms, self.unit()),
            Op::Steps(first, steps) => self.steps(first, steps),
            Op::Filter(fs, a) => self.filter(fs, a),
            Op::Union(ops) => self.union(ops),
            Op::Graph(name, inner) => self.graph(*name, inner),
            Op::Table(slots, data) => Ok(self.table(slots, data)),
            Op::Service(true, _) => Ok(vec![self.unit()]),
            Op::Service(false, message) => Err(Error::InvalidArgument(message.clone()).into()),
            Op::Group { input, keys, aggs } => {
                self.eval(input).and_then(|r| self.group(r, keys, aggs))
            }
            Op::OrderBy(a, conds) => self.eval(a).and_then(|r| self.order(r, conds)),
            Op::Project(a, map) => self.eval(a).map(|r| self.project(&r, map)),
            Op::Distinct(a) => self.eval(a).map(distinct),
            Op::Slice(a, offset, limit) => self.eval(a).map(|r| slice(&r, *offset, *limit)),
        }?;
        self.check_size(rows.len())?;
        Ok(rows)
    }

    fn steps(&mut self, first: &Op, steps: &[Step]) -> Result<Vec<Row>> {
        let mut rows = self.eval(first)?;
        for step in steps {
            rows = self.follow(rows, step)?;
            self.check_size(rows.len())?;
        }
        Ok(rows)
    }

    fn filter(&mut self, fs: &[CExpr], a: &Op) -> Result<Vec<Row>> {
        let rows = self.eval(a)?;
        let mut out = Vec::with_capacity(rows.len());
        'rows: for mut row in rows {
            for f in fs {
                if !self.ebv_of(f, &mut row)? {
                    continue 'rows;
                }
            }
            out.push(row);
        }
        Ok(out)
    }

    fn union(&mut self, ops: &[Op]) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        for o in ops {
            out.extend(self.eval(o)?);
            self.check_size(out.len())?;
        }
        Ok(out)
    }

    fn table(&self, slots: &[Slot], data: &[Vec<Tid>]) -> Vec<Row> {
        let mut out = Vec::with_capacity(data.len());
        'rows: for d in data {
            let mut row = self.unit();
            for (&s, &t) in slots.iter().zip(d) {
                // Under an EXISTS substitution, rows must agree with it.
                let outer = self.substituted(s);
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

    fn project(&self, rows: &[Row], map: &[(Slot, Slot)]) -> Vec<Row> {
        rows.iter()
            .map(|r| {
                let mut out = self.unit();
                for &(from, to) in map {
                    if !self.substituted(to).is_bound() {
                        out[to] = r[from];
                    }
                }
                out
            })
            .collect()
    }

    /// The solutions `rows` after one more element of their group.
    fn follow(&mut self, rows: Vec<Row>, step: &Step) -> Result<Vec<Row>> {
        match step {
            Step::Join(Op::Bgp(atoms)) if shares_vars(&rows, atoms) => {
                let mut out = Vec::new();
                for row in rows {
                    out.extend(self.bgp(atoms, row.renewed())?);
                    self.check_size(out.len())?;
                }
                Ok(out)
            }
            Step::Join(b) => {
                let right = self.eval(b)?;
                self.join(rows, &right)
            }
            Step::LeftJoin(b, f) => self.left_join(rows, b, f.as_ref()),
            Step::Minus(b) => {
                let right = self.eval(b)?;
                Ok(self.minus(rows, &right))
            }
            Step::Extend(items) => self.extend(rows, items),
        }
    }

    /// Assigns the values of the expressions in every solution. A variable that an enclosing
    /// `EXISTS` gives a value keeps it: only the solutions that assign the same one remain.
    fn extend(&mut self, rows: Vec<Row>, items: &[(Slot, CExpr)]) -> Result<Vec<Row>> {
        let mut out = Vec::with_capacity(rows.len());
        'rows: for mut row in rows {
            for (s, e) in items {
                let Some(t) = self.value_tid(e, &mut row)? else {
                    continue;
                };
                let outer = self.substituted(*s);
                if !outer.is_bound() {
                    row[*s] = t;
                } else if outer != t {
                    continue 'rows;
                }
            }
            out.push(row);
        }
        Ok(out)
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
                let matches = self.bgp(atoms, l.renewed())?;
                let mut any = false;
                for mut m in matches {
                    if f.map_or(Ok(true), |f| self.ebv_of(f, &mut m))? {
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
                if let Some(mut m) = merge(&l, &right[i])
                    && f.map_or(Ok(true), |f| self.ebv_of(f, &mut m))?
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
            for (a, b) in l.iter().zip(r.iter()) {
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
        let fixed = match name {
            PTerm::Const(t) => t,
            PTerm::Var(s) => self.substituted(s),
        };
        let mut names = self.store.named_graphs();
        if fixed.is_bound() {
            let id = self.store.id_arc(fixed);
            names.retain(|g| *g == id);
        }
        if let Some(only) = &self.dataset.named {
            names.retain(|g| only.contains(g));
        }
        let mut out = Vec::new();
        for g in names {
            let value = self.store.intern_id(&g);
            let saved = std::mem::replace(&mut self.graph, GraphSel::Named(g));
            let rows = self.eval(inner);
            self.graph = saved;
            for mut row in rows? {
                if let PTerm::Var(s) = name
                    && !fixed.is_bound()
                {
                    if row[s].is_bound() && row[s] != value {
                        continue;
                    }
                    row[s] = value;
                }
                out.push(row);
            }
            self.check_size(out.len())?;
        }
        Ok(out)
    }

    // ----- basic graph patterns -----

    /// The solutions of a basic graph pattern that extend `seed`, matching one atom after the
    /// other (see [`Eval::next_atom`]).
    pub(crate) fn bgp(&mut self, atoms: &[Atom], seed: Row) -> Result<Vec<Row>> {
        let mut bound: HashSet<Slot> = (0..self.slots)
            .filter(|&s| self.lookup(&seed, s).is_bound())
            .collect();
        let mut left: Vec<usize> = (0..atoms.len()).collect();
        let mut current = vec![seed.clone()];
        while !left.is_empty() && !current.is_empty() {
            let i = self.next_atom(atoms, &left, &bound, &seed);
            let atom = &atoms[left.remove(i)];
            for t in atom.terms() {
                if let PTerm::Var(s) = t {
                    bound.insert(s);
                }
            }
            let mut next = Vec::new();
            for row in &current {
                self.extend_atom(atom, row, &mut next)?;
                self.check_size(next.len())?;
            }
            current = next;
        }
        Ok(current)
    }

    /// The position in `left` of the atom to match next: the one expected to match the fewest
    /// triples given the variables that are `bound` (both ends bound; then one end bound, by the
    /// number of neighbors of that end; then the predicate alone, by its triples; then paths and
    /// unbound patterns), the first in written order among equals. A triple term comes as soon as it
    /// or all of its parts are bound, and not before. Every estimate depends only on the content of
    /// the data, so the order of solutions does too.
    fn next_atom(
        &mut self,
        atoms: &[Atom],
        left: &[usize],
        bound: &HashSet<Slot>,
        seed: &Row,
    ) -> usize {
        let scores = left.iter().map(|&k| self.score(&atoms[k], bound, seed));
        let scores: Vec<u64> = scores.collect();
        let best = *scores.iter().min().expect("an atom is left");
        let equal: Vec<usize> = (0..left.len()).filter(|&i| scores[i] == best).collect();
        if best != SCAN || equal.len() == 1 {
            return equal[0];
        }
        // The next atom reads the index of the data in any case, so its counts cost nothing more
        // than building it now, and the choice is the same if it exists already.
        let graph = self.graph.clone();
        let mut fewest = (u64::MAX, equal[0]);
        for i in equal {
            if let Atom::Triple(t) = &atoms[left[i]]
                && let PTerm::Const(p) = t.p
            {
                let count = self.store.predicate_count(p, &graph);
                fewest = fewest.min((count, i));
            }
        }
        fewest.1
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

    /// The class of an atom, then the expected matches, then the bound positions.
    fn score(&self, atom: &Atom, bound: &HashSet<Slot>, seed: &Row) -> u64 {
        const MAX: u64 = (1 << 40) - 1;
        let is_bound = |t: &PTerm| match t {
            PTerm::Const(_) => true,
            PTerm::Var(s) => bound.contains(s),
        };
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
                (false, true, false) if matches!(t.p, PTerm::Const(_)) => SCAN,
                (false, true, false) => rank(2, MAX, 0),
                (false, false, false) => rank(4, 0, 0),
            },
            Atom::Path(s, _, o) => {
                if is_bound(s) || is_bound(o) {
                    rank(3, 0, 0)
                } else {
                    rank(5, 0, 0)
                }
            }
            Atom::Term(t, parts, _) => {
                if is_bound(&PTerm::Var(*t)) || parts.iter().all(is_bound) {
                    rank(0, 0, 0)
                } else {
                    u64::MAX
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
                        let mut new = row.renewed();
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
                // A path from a term or to one matches the term to itself, whether it is in the
                // graph or not; a path between two variables does so for the nodes of the graph
                // (section 18.4), also when an earlier solution already binds one of them. An
                // enclosing EXISTS puts terms in place of its variables.
                let variable = |pos: &PTerm| match pos {
                    PTerm::Var(slot) => !self.substituted(*slot).is_bound(),
                    PTerm::Const(_) => false,
                };
                let of_nodes = variable(s) && variable(o) && (bs.is_some() || bo.is_some());
                for (x, y) in pairs {
                    if of_nodes && x == y && !self.in_graph(x)? {
                        continue;
                    }
                    let mut new = row.renewed();
                    let mut ok = true;
                    for (pos, value) in [(*s, x), (*o, y)] {
                        if let PTerm::Var(slot) = pos {
                            let sub = self.substituted(slot);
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
            Atom::Term(t, parts, object) => {
                out.extend(self.triple_term(*t, parts, *object, row)?);
                Ok(())
            }
        }
    }

    /// `row` with the triple term in slot `t` and its parts in theirs, if they fit together: a
    /// bound triple term is taken apart, and an unbound one put together from its parts.
    fn triple_term(
        &mut self,
        t: Slot,
        parts: &[PTerm; 3],
        object: bool,
        row: &Row,
    ) -> Result<Option<Row>> {
        let mut new = row.renewed();
        let value = self.lookup(row, t);
        if !value.is_bound() {
            let parts = parts.map(|p| self.resolve(row, p).expect("the parts are bound"));
            let Some(value) = self.store.triple(parts, object)? else {
                return Ok(None);
            };
            new[t] = value;
            return Ok(Some(new));
        }
        let Some(values) = self.store.parts(value)? else {
            return Ok(None);
        };
        for (part, value) in parts.iter().zip(values) {
            match (self.resolve(&new, *part), part) {
                (Some(bound), _) if bound != value => return Ok(None),
                (None, PTerm::Var(s)) => new[*s] = value,
                _ => {}
            }
        }
        Ok(Some(new))
    }

    // ----- templates -----

    /// The term that a position of a template is for the solution `row`; `None` if a variable has no
    /// value or if RDF has no such term. `blank` gives the blank nodes of the template.
    pub(crate) fn instance(
        &mut self,
        p: &TPos,
        row: &Row,
        blank: &mut dyn FnMut(&mut Self, &Arc<str>) -> Option<Term>,
    ) -> crate::error::Result<Option<Term>> {
        Ok(match p {
            TPos::Const(c) => Some(c.clone()),
            TPos::Var(s) if row[*s].is_bound() => Some(self.store.term(row[*s])?),
            TPos::Var(_) => None,
            TPos::Blank(b) => blank(self, b),
            TPos::Triple(parts) => {
                let [s, p, o] = &**parts;
                let (Some(s), Some(Term::Iri(p)), Some(o)) = (
                    self.instance(s, row, blank)?,
                    self.instance(p, row, blank)?,
                    self.instance(o, row, blank)?,
                ) else {
                    return Ok(None);
                };
                if o.nesting() >= rdf::MAX_NESTING {
                    return Err(too_deep());
                }
                s.is_resource()
                    .then(|| Term::from(Triple::unchecked(s, p, o)))
            }
        })
    }

    // ----- property paths -----

    /// Whether `t` is a subject or an object of the active graph.
    fn in_graph(&mut self, t: Tid) -> Result<bool> {
        let graph = self.graph.clone();
        Ok(self.store.in_graph(t, &graph)?)
    }

    /// The `(start, end)` pairs of a path with optionally bound ends, once each (but see
    /// [`Eval::negated_pairs`]): the operators that stay paths are sets.
    fn path_pairs(
        &mut self,
        s: Option<Tid>,
        path: &PathOp,
        o: Option<Tid>,
    ) -> Result<Vec<(Tid, Tid)>> {
        if let PathOp::Negated(..) = path {
            return self.negated_pairs(path, s, o);
        }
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
                for x in self.store.graph_nodes(&graph)? {
                    for e in self.path_from(x, path, true)? {
                        out.push((x, e));
                    }
                }
                Ok(out)
            }
        }
    }

    /// The ends of `path` from `start` (forward) or the starts that reach `start` (backward), as
    /// a set: only closures and what is inside them are evaluated from node to node.
    fn path_from(&mut self, start: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        match path {
            PathOp::Link(p) => self.link(start, *p, forward),
            PathOp::Inverse(p) => self.path_from(start, p, !forward).map(unique),
            PathOp::Seq(items) => self.sequence(start, items, forward),
            PathOp::Alt(items) => self.alternatives(start, items, forward),
            PathOp::ZeroOrMore(p) => self.closure(start, p, forward, true, None),
            PathOp::OneOrMore(p) => self.closure(start, p, forward, false, None),
            PathOp::ZeroOrOne(p) => self.path_from(start, p, forward).map(|ends| {
                // The ends of a step are distinct.
                let mut out = vec![start];
                out.extend(ends);
                unique(out)
            }),
            PathOp::Negated(..) => self.negated(start, path, forward),
        }
    }

    fn negated(&mut self, start: Tid, path: &PathOp, forward: bool) -> Result<Vec<Tid>> {
        let ends = if forward {
            let pairs = self.negated_pairs(path, Some(start), None)?;
            pairs.into_iter().map(|(_, e)| e).collect()
        } else {
            let pairs = self.negated_pairs(path, None, Some(start))?;
            pairs.into_iter().map(|(b, _)| b).collect()
        };
        Ok(unique(ends))
    }

    /// The other ends of the triples of `node` with predicate `p`.
    fn link(&mut self, node: Tid, p: Tid, forward: bool) -> Result<Vec<Tid>> {
        let graph = self.graph.clone();
        let (s, o) = if forward {
            (Some(node), None)
        } else {
            (None, Some(node))
        };
        let mut found = Vec::new();
        self.store
            .match_quads(s, Some(p), o, &graph, &mut |_, s, _, o| {
                found.push(if forward { o } else { s });
                Ok(())
            })?;
        Ok(unique(found))
    }

    /// A sequence inside a closure (set semantics).
    fn sequence(&mut self, node: Tid, items: &[PathOp], forward: bool) -> Result<Vec<Tid>> {
        let mut frontier = vec![node];
        for k in 0..items.len() {
            let item = &items[if forward { k } else { items.len() - 1 - k }];
            // The steps of a sequence meet in variables, and the next step matches only the nodes
            // of the graph to themselves: a term outside it has taken no step so far.
            if k == 1 && frontier.contains(&node) && !self.in_graph(node)? {
                return Ok(Vec::new());
            }
            let mut next = Vec::new();
            for f in frontier {
                next.extend(self.path_from(f, item, forward)?);
            }
            frontier = unique(next);
        }
        Ok(frontier)
    }

    /// An alternative inside a closure (set semantics).
    fn alternatives(&mut self, node: Tid, items: &[PathOp], forward: bool) -> Result<Vec<Tid>> {
        let mut out = Vec::new();
        for item in items {
            out.extend(self.path_from(node, item, forward)?);
        }
        Ok(unique(out))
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
                for t in self.path_from(f, p, forward)? {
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

    /// The pairs of a negated property set. `!(a|^b)` is the union of `!(a)` and `!(^b)`, and
    /// each of these is a set: a pair occurs once, however many predicates link it
    /// ("{ μ | ∃ triple(μ'(μ,x), p, μ'(μ,y)) in G, such that the IRI of p ∉ S }", section 18.4).
    fn negated_pairs(
        &mut self,
        path: &PathOp,
        s: Option<Tid>,
        o: Option<Tid>,
    ) -> Result<Vec<(Tid, Tid)>> {
        let PathOp::Negated(fwd, inv) = path else {
            unreachable!("a negated property set")
        };
        let mut out = Vec::new();
        if !fwd.is_empty() || inv.is_empty() {
            out = self.linked_except(fwd, s, o)?;
        }
        if !inv.is_empty() {
            let pairs = self.linked_except(inv, o, s)?;
            out.extend(pairs.into_iter().map(|(a, b)| (b, a)));
        }
        Ok(out)
    }

    /// The pairs of a subject and an object that a predicate not in `except` links, once each.
    fn linked_except(
        &mut self,
        except: &[Tid],
        s: Option<Tid>,
        o: Option<Tid>,
    ) -> Result<Vec<(Tid, Tid)>> {
        let graph = self.graph.clone();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        self.store
            .match_quads(s, None, o, &graph, &mut |_, a, p, b| {
                if !except.contains(&p) && seen.insert((a, b)) {
                    out.push((a, b));
                }
                Ok(())
            })?;
        Ok(out)
    }

    // ----- grouping -----

    fn group(
        &mut self,
        mut rows: Vec<Row>,
        keys: &[Slot],
        aggs: &[(Slot, Agg)],
    ) -> Result<Vec<Row>> {
        let mut groups: Vec<(Vec<Tid>, Vec<usize>)> = Vec::new();
        if keys.is_empty() {
            groups.push((Vec::new(), (0..rows.len()).collect()));
        } else {
            let mut index: HashMap<Vec<Tid>, usize> = HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                let key: Vec<Tid> = keys.iter().map(|&s| self.lookup(row, s)).collect();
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
            for (&s, &t) in keys.iter().zip(&key) {
                row[s] = t;
            }
            for (s, agg) in aggs {
                if let Some(v) = self.aggregate(agg, &mut rows, &members)? {
                    row[*s] = v;
                }
            }
            out.push(row);
        }
        Ok(out)
    }

    /// The value of an aggregate over the solutions `members` of `rows` (`None`: an error, the
    /// variable stays unbound).
    fn aggregate(&mut self, agg: &Agg, rows: &mut [Row], members: &[usize]) -> Result<Option<Tid>> {
        let expr = match &agg.over {
            Over::Values(e) => e,
            Over::Solutions(slots) => {
                let n = if agg.distinct {
                    let solution = |&i: &usize| slots.iter().map(|&s| rows[i][s]).collect();
                    let distinct: HashSet<Vec<Tid>> = members.iter().map(solution).collect();
                    distinct.len()
                } else {
                    members.len()
                };
                return Ok(Some(self.integer(n as u64)));
            }
        };
        let mut values: Vec<Tid> = Vec::with_capacity(members.len());
        let mut errors = 0usize;
        for &i in members {
            match self.value_tid(expr, &mut rows[i])? {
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
            // "Avg(M) = "0"^^xsd:integer, where Count(M) = 0", and Count leaves out the errors
            // (sections 18.5.1.2 and 18.5.1.4). Sum does not.
            AggFunc::Avg if values.is_empty() => Some(self.integer(0)),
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
                if agg.func == AggFunc::Avg {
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
        for mut row in rows {
            let mut key = Vec::with_capacity(conds.len());
            for (e, _) in conds {
                key.push(self.value_tid(e, &mut row)?);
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

/// The items without repetitions, in the order of their first occurrence.
fn unique(items: Vec<Tid>) -> Vec<Tid> {
    let mut seen = HashSet::with_capacity(items.len());
    items.into_iter().filter(|t| seen.insert(*t)).collect()
}

fn distinct(rows: Vec<Row>) -> Vec<Row> {
    let mut seen: HashSet<Vec<Tid>> = HashSet::with_capacity(rows.len());
    rows.into_iter()
        .filter(|r| seen.insert(r.terms.clone()))
        .collect()
}

fn slice(rows: &[Row], offset: u64, limit: Option<u64>) -> Vec<Row> {
    let start = offset.min(rows.len() as u64) as usize;
    let end = match limit {
        Some(l) => start
            .saturating_add(l.min(usize::MAX as u64) as usize)
            .min(rows.len()),
        None => rows.len(),
    };
    rows[start..end].to_vec()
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
fn merge(a: &Row, b: &Row) -> Option<Row> {
    let mut out = a.renewed();
    for (x, y) in out.iter_mut().zip(b.iter()) {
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
