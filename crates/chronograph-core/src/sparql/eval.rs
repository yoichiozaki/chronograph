//! Evaluation of the algebra over a [`Store`]: what all operators share, the order in which the
//! atoms of a basic graph pattern are matched, templates, grouping and sorting. The operators that go
//! from solution to solution are in [`super::pipeline`], paths in [`super::paths`].
//!
//! The order of solutions is deterministic: it depends only on the query, its parameters and
//! the content of the data (never on hash order, node handles or threads). A basic graph
//! pattern is matched triple by triple in an order chosen from the bound positions and the data,
//! reading adjacency (sorted by node ID) and edge keys (sorted); joins keep the order of their
//! left side and, within one left solution, of their right side; groups appear in the order of
//! their first solution.
//!
//! The evaluation of operators and expressions recurses along the nesting of the query (at most
//! `parser::MAX_NESTING` levels), so what one operator does is in a function of its own: the frames on
//! the way down stay small.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::Boxed as Result;
use super::algebra::{Agg, Atom, CExpr, Op, Over, PTerm, Slot, TPos, stateful};
use super::ast::{AggFunc, DatasetClause};
use super::expr::{Fail, Val, too_deep};
use super::pipeline::Cursor;
use super::store::{GraphSel, Store, Tid, UNBOUND};
use crate::cancel::{self, Large};
use crate::error::Error;
use crate::rdf::{self, Graphs, Iri, Literal, Term, Triple};

/// A solution: one term (or [`UNBOUND`]) per slot.
#[derive(Clone, Debug, Default)]
pub(crate) struct Row {
    terms: Vec<Tid>,
    /// Which solution this is to `BNODE(string)`, 0 before the first expression is evaluated
    /// for it. Filters, assignments and sorting keep a solution, joins and projections make new
    /// ones.
    scope: u64,
}

impl Row {
    pub(super) fn new(terms: Vec<Tid>) -> Row {
        Row { terms, scope: 0 }
    }

    pub(crate) fn scope(&self) -> u64 {
        self.scope
    }

    /// The start of another solution with the same bindings.
    pub(super) fn renewed(&self) -> Row {
        Row::new(self.terms.clone())
    }

    /// As [`Row::renewed`], instead of this one.
    pub(super) fn renew(self) -> Row {
        Row::new(self.terms)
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
        Dataset {
            default: GraphSel::of(&Graphs::of_names(names(&clause.default))),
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
    /// The most solutions any step may produce (`None`: no limit).
    pub(crate) max_solutions: Option<u64>,
    /// Whether the solutions are those of an update, which gives new blank nodes their labels when
    /// it writes them.
    pub(crate) update: bool,
    /// Whether `ORDER BY`, `MIN` and `MAX` put different terms that are equal in their order (a time as
    /// `xsd:dateTime` and as `xsd:dateTimeStamp`) in the order of their node IDs. Otherwise such
    /// solutions stay in the order in which they were found.
    pub(crate) exact_order: bool,
    /// Who answers `SERVICE`.
    pub(crate) service: Option<super::Service>,
    /// Who fetches the documents of `LOAD`.
    pub(crate) load: Option<super::Loader>,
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

/// Where a variable of a basic graph pattern has its value from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    No,
    /// From the solution that the pattern extends, or from an enclosing `EXISTS`.
    Before,
    /// From an atom of the pattern.
    Here,
}

pub(crate) struct Eval<'a> {
    pub(crate) store: &'a mut Store,
    pub(crate) slots: usize,
    pub(crate) dataset: Dataset,
    /// The active graph.
    pub(crate) graph: GraphSel,
    /// The substitution of the enclosing `EXISTS`, or empty: the values of the variables that
    /// are bound outside. A solution inside never binds such a variable to anything else.
    pub(crate) subst: Vec<Tid>,
    /// Whether every operator is to read all solutions of its operands before it goes on. The
    /// functions with a state then give the values of an evaluation table by table (see
    /// [`super::pipeline`]).
    pub(crate) eager: bool,
    pub(crate) settings: Settings,
    pub(crate) random: &'a mut Random,
    pub(crate) bnodes: u64,
    /// The last scope given to a solution (see [`Row`]).
    scopes: u64,
    /// The blank nodes of `BNODE(string)`, by the scope of the solution and the string.
    pub(crate) bnode_labels: HashMap<(u64, String), Arc<str>>,
    /// The regular expressions of `REGEX` and `REPLACE` that are compiled.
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
            eager: false,
            settings,
            random,
            bnodes: 0,
            scopes: 0,
            bnode_labels: HashMap::new(),
            patterns: super::regex::Patterns::default(),
        }
    }

    /// An error if `n` solutions are more than one step may produce.
    #[inline]
    pub(super) fn check_size(&self, n: u64) -> Result<()> {
        match self.settings.max_solutions {
            Some(max) if n > max => Err(limit_error(max)),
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
    pub(super) fn substituted(&self, s: Slot) -> Tid {
        self.subst.get(s).copied().unwrap_or(UNBOUND)
    }

    pub(super) fn resolve(&self, row: &[Tid], t: PTerm) -> Option<Tid> {
        match t {
            PTerm::Const(c) => Some(c),
            PTerm::Var(s) => {
                let v = self.lookup(row, s);
                v.is_bound().then_some(v)
            }
        }
    }

    /// The solution that binds nothing.
    pub(super) fn unit(&self) -> Row {
        Row::new(vec![UNBOUND; self.slots])
    }

    /// Makes `row` a solution that expressions can be evaluated for.
    pub(crate) fn begin(&mut self, row: &mut Row) {
        if row.scope == 0 {
            self.scopes += 1;
            row.scope = self.scopes;
        }
    }

    /// The solutions of a whole query, or of the pattern of an update.
    pub(crate) fn solutions<'q>(&mut self, op: &'q Op) -> Cursor<'q> {
        self.eager = stateful(op);
        Cursor::new(op)
    }

    /// All solutions of an operator.
    pub(super) fn eval(&mut self, op: &Op) -> Result<Vec<Row>> {
        Cursor::new(op).rest(self)
    }

    /// Whether a solution passes all filters of a group.
    pub(super) fn passes(&mut self, fs: &[CExpr], row: &mut Row) -> Result<bool> {
        for f in fs {
            if !self.ebv_of(f, row)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Makes `to` the solution with the values of `from` in the slots `map`, and nothing else.
    pub(super) fn project(&self, from: &Row, map: &[(Slot, Slot)], to: &mut Row) {
        to.scope = 0;
        to.fill(UNBOUND);
        for &(a, b) in map {
            if !self.substituted(b).is_bound() {
                to[b] = from[a];
            }
        }
    }

    /// Assigns the values of the expressions in a solution. A variable that an enclosing `EXISTS`
    /// gives a value keeps it: only the solutions that assign the same one remain.
    pub(super) fn extend(&mut self, mut row: Row, items: &[(Slot, CExpr)]) -> Result<Option<Row>> {
        for (s, e) in items {
            let Some(t) = self.value_tid(e, &mut row)? else {
                continue;
            };
            let outer = self.substituted(*s);
            if !outer.is_bound() {
                row[*s] = t;
            } else if outer != t {
                return Ok(None);
            }
        }
        Ok(Some(row))
    }

    // ----- basic graph patterns -----

    /// The position in `left` of the atom to match next: the one expected to match the fewest
    /// triples given the variables that are `bound` (both ends bound; then one end bound, by the
    /// number of neighbors of that end; then the predicate alone, by its triples; then paths and
    /// unbound patterns), the first in written order among equals. A triple term comes as soon as it
    /// or all of its parts are bound, and not before. Every estimate depends only on the content of
    /// the data, so the order of solutions does too.
    pub(super) fn next_atom(
        &mut self,
        atoms: &[Atom],
        left: &[usize],
        bound: &[Bound],
        row: &Row,
    ) -> usize {
        if left.len() == 1 {
            return 0;
        }
        let scores = left.iter().map(|&k| {
            self.store.tick();
            self.score(&atoms[k], bound, row)
        });
        let scores: Vec<u64> = scores.collect();
        let best = *scores.iter().min().expect("an atom is left");
        let equal: Vec<usize> = (0..left.len()).filter(|&i| scores[i] == best).collect();
        if best != SCAN || equal.len() == 1 {
            return equal[0];
        }
        // The next atom reads the index of the data in any case, so its counts cost nothing more
        // than building it now, and the choice is the same if it exists already.
        let mut fewest = (u64::MAX, equal[0]);
        for i in equal {
            if let Atom::Triple(t) = &atoms[left[i]]
                && let PTerm::Const(p) = t.p
            {
                let count = self.store.predicate_count(p, &self.graph);
                fewest = fewest.min((count, i));
            }
        }
        fewest.1
    }

    /// Whether the atom at position `at` of `left` is no worse a choice than that of
    /// [`next_atom`](Self::next_atom), or expects at most twice as many matches in the same class.
    pub(super) fn nearly_next(
        &mut self,
        atoms: &[Atom],
        left: &[usize],
        at: usize,
        bound: &[Bound],
        row: &Row,
    ) -> bool {
        let best = self.next_atom(atoms, left, bound, row);
        if at == best {
            return true;
        }
        let size = |i: usize| match (&atoms[left[i]], self.score(&atoms[left[i]], bound, row)) {
            (Atom::Triple(t), SCAN) => match t.p {
                PTerm::Const(p) => (SCAN >> 48, self.store.predicate_count(p, &self.graph)),
                PTerm::Var(_) => unreachable!("the scan of a constant predicate"),
            },
            (_, score) => (score >> 48, (score & ((1 << 48) - 1)) >> 4),
        };
        let ((class, expected), (least_class, least)) = (size(at), size(best));
        class == least_class && expected <= 2 * least.max(1)
    }

    /// The expected matches of `t` at one end of a triple pattern: the number of neighbors of
    /// a constant or of a value from before the pattern, and 1 for a variable that an atom binds:
    /// the order holds for all of its values.
    fn end_estimate(&self, t: PTerm, bound: &[Bound], row: &Row, outgoing: bool) -> u64 {
        let value = match t {
            PTerm::Const(c) => c,
            PTerm::Var(s) if bound[s] == Bound::Before => self.lookup(row, s),
            PTerm::Var(_) => return 1,
        };
        self.store.degree(value, outgoing)
    }

    /// The class of an atom, then the expected matches, then the bound positions.
    pub(super) fn score(&self, atom: &Atom, bound: &[Bound], row: &Row) -> u64 {
        const MAX: u64 = (1 << 40) - 1;
        let is_bound = |t: &PTerm| match t {
            PTerm::Const(_) => true,
            PTerm::Var(s) => bound[*s] != Bound::No,
        };
        let rank =
            |class: u64, estimate: u64, sub: u64| (class << 48) | (estimate.min(MAX) << 4) | sub;
        match atom {
            Atom::Triple(t) => match (is_bound(&t.s), is_bound(&t.p), is_bound(&t.o)) {
                (true, _, true) => rank(0, 0, 0),
                (true, p, false) => rank(
                    1,
                    self.end_estimate(t.s, bound, row, true),
                    if p { 1 } else { 3 },
                ),
                (false, p, true) => rank(
                    1,
                    self.end_estimate(t.o, bound, row, false),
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

    /// The triple term of an atom and its parts, if they fit together and to `row`: a bound triple
    /// term is taken apart, and an unbound one put together from its parts.
    pub(super) fn triple_term(&mut self, atom: &Atom, row: &Row) -> Result<Option<[Tid; 4]>> {
        let Atom::Term(t, parts, object) = atom else {
            unreachable!("only triple terms have parts");
        };
        let bound = parts.map(|part| self.resolve(row, part));
        let term = self.lookup(row, *t);
        if term.is_bound() {
            let parts = self.store.parts(term)?;
            let fits = |values: &[Tid; 3]| {
                let mut both = bound.iter().zip(values);
                both.all(|(bound, value)| bound.is_none_or(|bound| bound == *value))
            };
            return Ok(parts.filter(fits).map(|[s, p, o]| [term, s, p, o]));
        }
        let [s, p, o] = bound.map(|part| part.expect("the parts are bound"));
        let term = self.store.triple([s, p, o], *object)?;
        Ok(term.map(|term| [term, s, p, o]))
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

    // ----- grouping -----

    pub(super) fn group(
        &mut self,
        rows: Vec<Row>,
        keys: &[Slot],
        aggs: &[(Slot, Agg)],
    ) -> Result<Vec<Row>> {
        let mut rows = Large::new(rows);
        let mut groups: Vec<(Vec<Tid>, Vec<usize>)> = Vec::new();
        if keys.is_empty() {
            groups.push((Vec::new(), (0..rows.len()).collect()));
        } else {
            let mut index: HashMap<Vec<Tid>, usize> = HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                self.store.tick();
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
            self.store.tick();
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
                    let solution = |&i: &usize| {
                        self.store.tick();
                        slots.iter().map(|&s| rows[i][s]).collect()
                    };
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
            self.store.tick();
            match self.value_tid(expr, &mut rows[i])? {
                Some(t) => values.push(t),
                None => errors += 1,
            }
        }
        if agg.distinct {
            let mut seen = HashSet::new();
            values.retain(|t| {
                self.store.tick();
                seen.insert(*t)
            });
        }
        Ok(match agg.func {
            AggFunc::Count => Some(self.integer(values.len() as u64)),
            // "Avg(M) = "0"^^xsd:integer, where Count(M) = 0", and Count leaves out the errors
            // (sections 18.5.1.2 and 18.5.1.4).
            AggFunc::Avg if values.is_empty() => Some(self.integer(0)),
            // An error is one of the values to add or to concatenate, and the lowest of all.
            AggFunc::Sum | AggFunc::Avg | AggFunc::Min | AggFunc::GroupConcat if errors > 0 => None,
            AggFunc::Sum | AggFunc::Avg => {
                let mut total = Val::integer(0);
                for &t in &values {
                    self.store.tick();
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
                    self.store.tick();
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
                    self.store.tick();
                    match self.string_lit(&Val::Id(t)) {
                        Some((s, _)) => parts.push(s),
                        None => return Ok(None),
                    }
                }
                let text = parts.join(&agg.separator);
                Some(self.intern_val(Val::Str(text, None)))
            }
        })
    }

    // ----- ordering -----

    pub(super) fn order(&mut self, rows: Vec<Row>, conds: &[(CExpr, bool)]) -> Result<Vec<Row>> {
        let mut keyed = Large::new(Vec::with_capacity(rows.len()));
        for mut row in Large::new(rows.into_iter()).by_ref() {
            self.store.tick();
            let mut key = Vec::with_capacity(conds.len());
            for (e, _) in conds {
                key.push(self.value_tid(e, &mut row)?);
            }
            keyed.push((key, row));
        }
        let mut sort_keys: HashMap<Tid, super::expr::SortKey> = HashMap::new();
        for (key, _) in keyed.iter() {
            self.store.tick();
            for t in key.iter().flatten() {
                if !sort_keys.contains_key(t) {
                    let k = self.sort_key(*t);
                    sort_keys.insert(*t, k);
                }
            }
        }
        cancel::stable_sort_by(&mut keyed, |(a, _), (b, _)| {
            for ((x, y), (_, descending)) in a.iter().zip(b).zip(conds) {
                let c =
                    super::expr::compare_keys(x.map(|t| &sort_keys[&t]), y.map(|t| &sort_keys[&t]));
                let c = if *descending { c.reverse() } else { c };
                if c != Ordering::Equal {
                    return c;
                }
            }
            self.exact_cmp(a, b)
        });
        Ok(keyed.into_inner().into_iter().map(|(_, r)| r).collect())
    }
}
