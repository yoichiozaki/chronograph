//! Incremental Datalog: recursive rules over the versions of a graph, with stratified
//! negation, aggregation and explanations.
//!
//! A program is a list of facts and rules over the relations of a snapshot (below) and the
//! relations it defines itself. [`Datalog`] materializes every relation the program defines,
//! and [`Datalog::at`] moves the materialization to a descendant version: counting maintains
//! non-recursive relations, delete-and-rederive with ranks the recursive ones, and aggregates
//! recompute the groups whose inputs changed. The result always equals a fresh evaluation on
//! the target version.
//!
//! ```text
//! @prefix ex: <http://example.org/> .                    prefixes for IRIs (rdf, rdfs, owl, xsd are predeclared)
//! start("a").                                            a fact
//! reach(X) :- start(X).                                  a rule
//! reach(Y) :- reach(X), edge(X, Y), !blocked(Y).         recursion and negation
//! deg(X, N) :- node(X), N = count : { edge(X, _) }.      aggregates: count, sum E, min E, max E
//! far(X) :- deg(X, N), N >= 2, M = N * 2 + 1, M != 7.    comparisons and checked integer arithmetic
//! ```
//!
//! * **Terms.** Variables start with an uppercase letter or `_` and a letter (`X`, `_tmp`);
//!   `_` alone is anonymous (a fresh variable at each occurrence; inside a negated atom, "any
//!   value"). Constants are strings (`"a"` or `'a'`, with `\n \t \r \\ \" \' \uXXXX
//!   \UXXXXXXXX` escapes), integers, floats (`1.5`, `2e3`), `true` and `false`, IRIs in angle
//!   brackets (`<http://x.org/a>`) and prefixed names (`rdf:type`); IRIs and prefixed names are
//!   strings. Relation names start with a lowercase letter.
//! * **Literals.** Atoms `r(t, ...)` (`r` alone for no arguments), negated atoms `!r(...)` or
//!   `not r(...)`, comparisons `=`, `!=`, `<`, `<=`, `>`, `>=` between expressions
//!   (`X = Y + 1` binds `X` when it is not bound yet), the tests `starts_with(S, P)`,
//!   `ends_with(S, P)` and `contains(S, P)` (negatable), and aggregates
//!   `V = count : { body }`, `V = sum E : { body }`, `V = min E : { body }`,
//!   `V = max E : { body }`. Expressions use `+ - * / %` on integers and the functions
//!   `strlen`, `concat` (one or more strings), `substr(S, start, length)` (in characters),
//!   `lower`, `upper`, `to_string` and `to_int`. Parentheses, function calls and signs nest at
//!   most 128 levels deep, and a body holds at most 128 atoms, negated atoms and aggregates. A
//!   rule and each aggregate's body have at most 65,535 variables.
//! * **Semantics.** Sets of facts, least fixpoint, stratified: a relation may not depend on
//!   itself through negation or an aggregate. Equality is exact and typed (`1 != 1.0`);
//!   `<` and the other orderings compare numbers by value, strings by UTF-8 bytes and booleans,
//!   and are false for other pairs. Arithmetic is exact: an overflow, a division by zero or an
//!   operand of the wrong type gives no value, so the literal is false (no wrapped result is
//!   ever derived); the same holds for functions applied to values they do not take, and for a
//!   string test of anything but two strings, negated or not.
//! * **Aggregates.** The body's variables that also occur outside every aggregate of the rule
//!   are the group variables; they must occur in a positive atom of the body and be bound
//!   before the aggregate. The aggregate ranges over the distinct assignments of the body's
//!   other variables (anonymous ones included): `count` counts them, `sum` adds the integer
//!   values of `E` (0 for a group without matches), `min` and `max` take the smallest and
//!   largest value in the order of [`Term`] (no value without matches). A sum is exact in
//!   whatever order the values are added (only the total has to fit 128 bits); one whose total
//!   does not fit or that meets a non-integer value, and a `min` or `max` with an undefined
//!   value, have no value.
//! * **Safety.** Every variable of a head, a negated atom, a test, a comparison or an
//!   aggregate's group must be bound by a positive atom, an assignment or an aggregate. Syntax,
//!   safety, arity and stratification errors are [`Error::QuerySyntax`]
//!   with the byte offset of the problem.
//!
//! # Snapshot relations
//!
//! | Relation | Facts |
//! |---|---|
//! | `node(N)` | every node |
//! | `edge(U, V)`, `edge(U, V, W)` | every edge (the projected edge of a multigraph), with its weight |
//! | `pedge(U, V, K)`, `pedge(U, V, K, W)` | the parallel edges of a multigraph, by key, with their weight (none in a simple graph) |
//! | `triple(S, P, O)` | `pedge(S, O, P)`: a multigraph read as RDF triples (subject, predicate, object) |
//! | `quad(S, P, O, G)` | the same edges with the key split into the predicate and the name of the graph (`""` for the default graph), see [`crate::rdf`] |
//! | `attr(N, K, V)` | node attributes |
//! | `eattr(U, V, K, V)` | edge attributes (in a multigraph, the projected edge's records) |
//! | `pattr(U, V, K, A, V)` | attributes of the parallel edge `K` |
//! | `label(N, L)` | the string `label` attribute and the strings of the `labels` list |
//!
//! Undirected edges hold in both orientations (a self-loop once). Weights are integers, list
//! and map attribute values are [`Term::List`] and [`Term::Map`] values. A program that defines a
//! relation `quad` of its own reads that one; the other names are reserved.
//!
//! ```
//! use chronograph_core::{Graph, UpdateMode, UpdatePolicy};
//! use chronograph_core::datalog::{Datalog, DatalogOptions, Term};
//!
//! let mut g = Graph::directed();
//! g.add_nodes(["a", "b", "c"])?;
//! g.add_edges([("a", "b", 1), ("b", "c", 1)])?;
//! let v1 = g.commit("v1");
//! let program = "reach(X, Y) :- edge(X, Y).  reach(X, Z) :- reach(X, Y), edge(Y, Z).";
//! let idx = Datalog::build_with(&v1, program, DatalogOptions::new().with_policy(UpdatePolicy::Dynamic))?;
//! assert_eq!(idx.count("reach")?, 3);
//! g.remove_edge("a", "b")?;
//! let v2 = idx.at(&g.commit("v2"))?;
//! assert_eq!(v2.mode(), UpdateMode::Incremental);
//! assert_eq!(v2.relation("reach")?, vec![vec![Term::from("b"), Term::from("c")]]);
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod changes;
pub(crate) mod compile;
mod demand;
mod edb;
mod eval;
mod explain;
mod forecast;
mod plan;
mod syntax;
mod term;
pub(crate) mod tree;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::Graphs;
use crate::spans::{Follow, Moved, QueryHistory, along};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::version::VersionId;

pub(crate) use syntax::Label;

use compile::{Program, RelId, RelInfo};
use eval::{Counters, Env, Limits, RawKind, Rel, Stop, Store, Watch};
use forecast::{Evaluation, Forecast};
use term::Dict;

pub(crate) use changes::Comparison;
pub use changes::DatalogChanges;
pub use explain::{DatalogPlan, RulePlan, datalog_explain};
pub use term::Term;

/// Options of a [`Datalog`] index, inherited by every version derived with [`Datalog::at`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct DatalogOptions {
    /// Which changes `at` handles incrementally (see [`Datalog::at`]).
    pub policy: UpdatePolicy,
    /// Derived facts an evaluation may hold (one per aggregate group included); more raise
    /// [`Error::LimitExceeded`].
    pub max_facts: u64,
    /// Work units (tuples read, facts written) one evaluation may spend; more raise
    /// [`Error::LimitExceeded`]. An update that would exceed it rebuilds instead. The number of units is
    /// exact, but it depends on the join plans, which may change with a version of the library.
    pub max_work: u64,
}

impl Default for DatalogOptions {
    fn default() -> Self {
        DatalogOptions {
            policy: UpdatePolicy::Conservative,
            max_facts: 10_000_000,
            max_work: 1_000_000_000,
        }
    }
}

impl DatalogOptions {
    /// The defaults: conservative policy, at most 10,000,000 derived facts and 1,000,000,000
    /// work units per evaluation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the update policy.
    pub fn with_policy(mut self, policy: UpdatePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Sets the limit of derived facts.
    pub fn with_max_facts(mut self, max_facts: u64) -> Self {
        self.max_facts = max_facts;
        self
    }

    /// Sets the limit of work units per evaluation.
    pub fn with_max_work(mut self, max_work: u64) -> Self {
        self.max_work = max_work;
        self
    }
}

/// Counters describing how one [`Datalog`] version was produced. For a rebuild after an
/// abandoned update they add up both.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatalogStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Snapshot facts of the relations the program reads that differ between the previous
    /// version and the target, whether the index was updated or rebuilt (0 for a build).
    pub changed_facts: u64,
    /// Derived facts added, one per aggregate group included: every derived fact for a build or
    /// rebuild.
    pub inserted_facts: u64,
    /// Derived facts removed.
    pub deleted_facts: u64,
    /// Facts of recursive relations deleted because they lost a derivation and had none left
    /// from facts of lower ranks (some come back through rederivation).
    pub overdeleted_facts: u64,
    /// Overdeleted facts that the target version has all the same: put back because a derivation
    /// was left, in whatever round, or gained.
    pub rederived_facts: u64,
    /// Rule instances (matches of a rule body) enumerated.
    pub derivations: u64,
    /// Semi-naive rounds of the recursive strata.
    pub iterations: u64,
    /// Work units: tuples read by scans, probes of negated atoms and aggregate groups, and facts
    /// written. `max_work` counts these.
    pub work: u64,
    /// Storage nodes (of the relations and of the value dictionary) an update copied from the
    /// previous version or allocated; every other node is shared with it. 0 for builds and
    /// rebuilds. (Without the indexes that new plans need: see [`Datalog::at`].)
    pub copied_blocks: u64,
}

impl DatalogStats {
    fn new(mode: UpdateMode) -> Self {
        DatalogStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_facts: 0,
            inserted_facts: 0,
            deleted_facts: 0,
            overdeleted_facts: 0,
            rederived_facts: 0,
            derivations: 0,
            iterations: 0,
            work: 0,
            copied_blocks: 0,
        }
    }

    fn add(&mut self, c: &Counters) {
        self.inserted_facts += c.inserted;
        self.deleted_facts += c.deleted;
        self.overdeleted_facts += c.overdeleted;
        self.rederived_facts += c.rederived;
        self.derivations += c.derivations;
        self.iterations += c.iterations;
        self.work += c.work;
    }
}

/// One step of an explanation (see [`Datalog::explain`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Step {
    /// The relation of the fact.
    pub relation: Arc<str>,
    /// The fact's values.
    pub tuple: Vec<Term>,
    /// How the fact holds.
    pub kind: StepKind,
}

/// How the fact of a [`Step`] holds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StepKind {
    /// A fact of a snapshot relation.
    Snapshot,
    /// A fact written in the program: clause `clause` (clauses are numbered from 0 in text
    /// order).
    Fact {
        /// The clause.
        clause: usize,
    },
    /// An instance of rule `clause`: the rule with `bindings` (its named variables) substituted.
    /// `premises` holds, for each positive atom of its body in order, the index of the step of
    /// that atom's fact; its other literals (negated atoms, comparisons, aggregates) hold for
    /// these bindings.
    Rule {
        /// The clause.
        clause: usize,
        /// The values of the rule's named variables.
        bindings: Vec<(Arc<str>, Term)>,
        /// Steps of the facts of the body's positive atoms, all later than this one.
        premises: Vec<usize>,
    },
}

/// The facts of one relation in one version, for the indexes of this crate that read what a program
/// derives. The values are IDs of the version.
#[derive(Clone, Copy)]
pub(crate) struct Facts<'a> {
    dict: &'a Dict,
    rel: &'a Rel,
    info: &'a RelInfo,
}

impl<'a> Facts<'a> {
    /// The ID of a string, if a fact holds it.
    pub(crate) fn id(&self, s: &str) -> Option<u32> {
        self.dict.lookup_str(s)
    }

    pub(crate) fn term(&self, id: u32) -> &'a Term {
        self.dict.term(id)
    }

    /// The string that has an ID; `None` for a value of another type.
    pub(crate) fn string(&self, id: u32) -> Option<&'a Arc<str>> {
        match self.term(id) {
            Term::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Visits the facts that begin with `prefix` when their columns are put in the order `order`,
    /// sorted in that order, until `f` returns `false`. The program's plans must use the order.
    pub(crate) fn scan(&self, order: &[usize], prefix: &[u32], mut f: impl FnMut(&[u32]) -> bool) {
        let index = self.info.indexes.iter().position(|o| o == order);
        let index = index.expect("a column order of the program's plans");
        self.rel.scan(index, prefix, &mut |fact, _| f(fact));
    }
}

struct Inner {
    program: Arc<Program>,
    snapshot: Snapshot,
    options: DatalogOptions,
    store: Store,
    stats: Arc<DatalogStats>,
    /// The last full evaluation in this index's history, with what updates added to it.
    full: Evaluation,
}

/// Immutable materialization of a Datalog program on one version. Cloning is `O(1)`.
#[derive(Clone)]
pub struct Datalog {
    inner: Arc<Inner>,
}

impl fmt::Debug for Datalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Datalog")
            .field("version_id", &self.version_id())
            .field("facts", &self.fact_count())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.options.policy)
            .finish()
    }
}

/// Evaluates a program from scratch; the program comes back with the plans for the snapshot.
fn fresh(
    prog: Arc<Program>,
    snapshot: &Snapshot,
    options: DatalogOptions,
) -> Result<(Arc<Program>, Store, Counters)> {
    let mut c = Counters::default();
    let limits = Limits {
        max_facts: options.max_facts,
        max_work: options.max_work,
        forecast: None,
    };
    let (planned, store) = match eval::evaluate(&prog, limits, &mut c, snapshot, Watch::Nothing) {
        Ok((Cow::Owned(planned), store)) => (Some(Arc::new(planned)), store),
        Ok((Cow::Borrowed(_), store)) => (None, store),
        Err(Stop::Fail(e)) => return Err(e),
        Err(Stop::Full) => return Err(eval::too_many_values()),
        Err(Stop::Rebuild(_)) => unreachable!("a full evaluation is no update"),
    };
    Ok((planned.unwrap_or(prog), store, c))
}

impl Datalog {
    /// Compiles `program` and evaluates it on `snapshot` (mode `Build`) with the default
    /// options. `QuerySyntax` for a malformed, unsafe or unstratifiable program,
    /// `LimitExceeded` when the evaluation exceeds its limits.
    pub fn build(snapshot: &Snapshot, program: &str) -> Result<Self> {
        Self::build_with(snapshot, program, DatalogOptions::default())
    }

    /// [`Datalog::build`] with explicit options.
    pub fn build_with(snapshot: &Snapshot, program: &str, options: DatalogOptions) -> Result<Self> {
        Self::build_compiled(snapshot, compile::compile(program)?, options)
    }

    /// [`Datalog::build_with`] for a compiled rule set of this crate whose `triple/3` is one RDF
    /// graph, the union of the selected graphs: their triples alone, with predicates instead of edge
    /// keys.
    pub(crate) fn build_on(
        snapshot: &Snapshot,
        graphs: &Graphs,
        mut program: Program,
        options: DatalogOptions,
    ) -> Result<Self> {
        program.graphs = Some(graphs.clone());
        Self::build_compiled(snapshot, program, options)
    }

    fn build_compiled(
        snapshot: &Snapshot,
        program: Program,
        options: DatalogOptions,
    ) -> Result<Self> {
        let (program, store, c) = fresh(Arc::new(program), snapshot, options)?;
        let mut stats = DatalogStats::new(UpdateMode::Build);
        stats.add(&c);
        let full = Evaluation::new(&c, store.sizes(&program));
        Ok(Datalog {
            inner: Arc::new(Inner {
                program,
                snapshot: snapshot.clone(),
                options,
                store,
                stats: Arc::new(stats),
                full,
            }),
        })
    }

    fn rebuild(&self, target: &Snapshot, mut stats: DatalogStats, reason: String) -> Result<Self> {
        let inner = &self.inner;
        let (program, store, c) = fresh(inner.program.clone(), target, inner.options)?;
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.add(&c);
        stats.copied_blocks = 0;
        let full = Evaluation::new(&c, store.sizes(&program));
        Ok(Datalog {
            inner: Arc::new(Inner {
                program,
                snapshot: target.clone(),
                options: inner.options,
                store,
                stats: Arc::new(stats),
                full,
            }),
        })
    }

    /// The index for `target`: the same version (a clone) or a strict descendant in the same
    /// lineage (`UnrelatedLineage` / `NotDescendant` otherwise; the index is unchanged).
    ///
    /// * `Conservative` (default): incremental when the program has neither negation nor
    ///   aggregates and no commit on the way deletes a fact of a snapshot relation the program
    ///   reads (a removed node or edge, a changed weight or attribute); otherwise a rebuild
    ///   with the reason. Changes to relations the program does not read are irrelevant.
    /// * `Dynamic`: every change is incremental (net changes between the two versions):
    ///   counting for non-recursive relations, delete-and-rederive with ranks for recursive
    ///   ones, recomputed groups for aggregates, with negation and aggregates read in the
    ///   previous and target versions.
    ///
    /// An update rebuilds with the reason once it is expected to cost more than a full evaluation
    /// because of what the target loses: before it starts, by the number of changed snapshot facts;
    /// while it goes on, by the derivations undone so far, which tell how many will follow and what
    /// they will cost. What the target derives anew is no reason to stop, since a full evaluation
    /// derives it as well, but to have read as much as one without a result is, be it for a single
    /// changed fact. Costs are estimated from counters, not from clocks, so the same versions always
    /// take the same way. An update whose work exceeds `max_work` rebuilds too.
    ///
    /// The joins keep their order until a relation that a rule reads has 8 times the facts that it had
    /// when the rule was planned, or an eighth of them. The next update that needs the rule then counts
    /// the facts of this relation, plans anew and builds the indexes that are missing, which is part of
    /// its work.
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let inner = &self.inner;
        let me = &inner.snapshot;
        let Some(path) = me.path_to(target)? else {
            return Ok(self.clone());
        };
        let prog = &inner.program;
        let mut stats = DatalogStats::new(UpdateMode::Incremental);
        if path.is_empty() {
            return Ok(Datalog {
                inner: Arc::new(Inner {
                    program: prog.clone(),
                    snapshot: target.clone(),
                    options: inner.options,
                    store: inner.store.clone(),
                    stats: Arc::new(stats),
                    full: inner.full,
                }),
            });
        }
        stats.version_steps = path.len() as u64;
        let used = prog.used();
        let (deleted, inserted) = edb::changes(me, target, &path, used);
        stats.changed_facts = (deleted.len() + inserted.len()) as u64;
        if inner.options.policy == UpdatePolicy::Conservative {
            if !prog.monotone {
                let reason = "the program uses negation or aggregation, which the conservative \
                              policy does not maintain"
                    .to_string();
                return self.rebuild(target, stats, reason);
            }
            if let Some(reason) = edb::first_deletion(me, target, &path, used) {
                return self.rebuild(target, stats, reason);
            }
        }
        let from = inner.store.sizes(prog);
        let forecast = Forecast {
            full: inner.full,
            from,
        };
        if let Some(reason) = forecast.too_many(deleted.len() as u64, inserted.len() as u64) {
            return self.rebuild(target, stats, reason);
        }
        let mut c = Counters::default();
        let limits = Limits {
            max_facts: inner.options.max_facts,
            max_work: inner.options.max_work,
            forecast: Some(forecast),
        };
        let updated = (|| {
            let changes = [&deleted[..], &inserted];
            let new = eval::replan(&mut Env::new(prog, limits, &mut c), &inner.store, changes)?;
            let (prog, old) = match new {
                Some((prog, old)) => (Arc::new(prog), old),
                None => (prog.clone(), inner.store.clone()),
            };
            let mut env = Env::new(&prog, limits, &mut c);
            let store = eval::update(&mut env, &old, &deleted, &inserted)?;
            Ok((prog, store))
        })();
        match updated {
            Ok((prog, store)) => {
                stats.add(&c);
                stats.copied_blocks = c.copies;
                let mut full = inner.full;
                if prog.monotone && deleted.is_empty() {
                    full = full.continued(&c, from, store.sizes(&prog));
                }
                Ok(Datalog {
                    inner: Arc::new(Inner {
                        program: prog,
                        snapshot: target.clone(),
                        options: inner.options,
                        store,
                        stats: Arc::new(stats),
                        full,
                    }),
                })
            }
            Err(Stop::Rebuild(reason)) => {
                stats.add(&c);
                self.rebuild(target, stats, reason)
            }
            Err(Stop::Full) => {
                stats.add(&c);
                let reason =
                    "the values of the two versions need more IDs than there are".to_string();
                self.rebuild(target, stats, reason)
            }
            Err(Stop::Fail(e)) => Err(e),
        }
    }

    /// The facts that appeared (`added`) and disappeared (`removed`) from this version to `other`,
    /// relation by relation. `other` must be a version of the same program (`IndexMismatch`
    /// otherwise; options may differ) in the same lineage (`UnrelatedLineage`): any version,
    /// sibling or ancestor. Cost: the nodes of the relations' trees that the two versions do not
    /// share, so it follows the changes between a version and one that [`Datalog::at`] made from
    /// it, and the facts of both when one of them was rebuilt.
    ///
    /// ```
    /// use chronograph_core::Graph;
    /// use chronograph_core::datalog::{Datalog, Term};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b", "c"])?;
    /// g.add_edge("a", "b", 1)?;
    /// let program = "reach(X, Y) :- edge(X, Y).  reach(X, Z) :- reach(X, Y), edge(Y, Z).";
    /// let before = Datalog::build(&g.commit("v1"), program)?;
    /// g.add_edge("b", "c", 1)?;
    /// let after = before.at(&g.commit("v2"))?;
    /// let feed = before.changes(&after)?;
    /// let fact = |x: &str, y: &str| vec![Term::from(x), Term::from(y)];
    /// assert_eq!(feed.added["reach"], [fact("a", "c"), fact("b", "c")]);
    /// assert!(feed.removed["reach"].is_empty());
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn changes(&self, other: &Datalog) -> Result<DatalogChanges> {
        let mut compared = self.compared(other)?;
        let (mut added, mut removed) = (BTreeMap::new(), BTreeMap::new());
        for (name, &rel) in &self.inner.program.defined {
            let [gone, new] = compared.difference(rel);
            let name: Arc<str> = name.as_str().into();
            removed.insert(name.clone(), gone);
            added.insert(name, new);
        }
        Ok(DatalogChanges {
            version_id: other.version_id(),
            added,
            removed,
        })
    }

    /// One [`Datalog::changes`] per target, each the previous version or a descendant,
    /// starting at this index. An error identifies the failing target.
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<DatalogChanges>> {
        crate::spans::timeline(self, versions, Self::at, Self::changes)
    }

    /// The number of a relation that the program defines, for [`Comparison::relation`].
    pub(crate) fn relation_id(&self, name: &str) -> Option<usize> {
        self.inner.program.defined.get(name).copied()
    }

    /// The facts of a relation by its number.
    pub(crate) fn facts(&self, relation: usize) -> Facts<'_> {
        Facts {
            dict: &self.inner.store.dict,
            rel: &self.inner.store.rels[relation],
            info: &self.inner.program.rels[relation],
        }
    }

    /// Number of facts of `triple/3`: the distinct triples that a program with this relation reads.
    pub(crate) fn asserted_triples(&self) -> usize {
        let mut read = self.inner.program.builtins.iter();
        let triples = read.find(|(b, _)| *b == compile::Builtin::Triple);
        triples.map_or(0, |(_, rel)| self.inner.store.rels[*rel].len())
    }

    /// The comparison of the facts of two versions of one program in one lineage.
    pub(crate) fn compared<'a>(&'a self, other: &'a Datalog) -> Result<Comparison<'a>> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.program.text != b.program.text || a.program.graphs != b.program.graphs {
            return Err(Error::IndexMismatch(
                "they materialize different programs".into(),
            ));
        }
        Ok(Comparison::new(&a.store, &b.store))
    }

    /// The same index with another update policy for future [`Datalog::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        Datalog {
            inner: Arc::new(Inner {
                program: inner.program.clone(),
                snapshot: inner.snapshot.clone(),
                options: inner.options.with_policy(policy),
                store: inner.store.clone(),
                stats: inner.stats.clone(),
                full: inner.full,
            }),
        }
    }

    /// Update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.options.policy
    }

    /// Options (policy and limits).
    pub fn options(&self) -> DatalogOptions {
        self.inner.options
    }

    /// The program's text.
    pub fn program(&self) -> &str {
        &self.inner.program.text
    }

    /// The text of clause `index` (clauses are numbered from 0 in text order).
    pub fn clause(&self, index: usize) -> Option<&str> {
        (index < self.inner.program.clauses.len()).then(|| self.inner.program.clause_text(index))
    }

    /// The relations the program defines, with their arities, sorted by name.
    pub fn relations(&self) -> Vec<(Arc<str>, usize)> {
        let prog = &self.inner.program;
        prog.defined
            .values()
            .map(|&r| (prog.rels[r].name.clone(), prog.rels[r].arity))
            .collect()
    }

    fn defined(&self, name: &str) -> Result<RelId> {
        let prog = &self.inner.program;
        match prog.defined.get(name) {
            Some(r) => Ok(*r),
            None => Err(Error::InvalidArgument(
                if compile::Builtin::ALL.iter().any(|b| b.name() == name) {
                    format!("{name:?} is a snapshot relation; read the snapshot instead")
                } else {
                    format!("the program defines no relation {name:?}")
                },
            )),
        }
    }

    fn check_arity(&self, rel: RelId, columns: usize) -> Result<()> {
        let info = &self.inner.program.rels[rel];
        if columns != info.arity {
            return Err(Error::InvalidArgument(format!(
                "relation {:?} has {} column(s), not {columns}",
                &*info.name, info.arity
            )));
        }
        Ok(())
    }

    fn ids(&self, rel: RelId, tuple: &[Term]) -> Result<Option<Vec<u32>>> {
        self.check_arity(rel, tuple.len())?;
        Ok(tuple
            .iter()
            .map(|t| self.inner.store.dict.lookup(t))
            .collect())
    }

    /// Calls `f` for every stored fact that agrees with `pattern`: the range of the tree that
    /// starts with the leading values, filtered by the values after the first gap.
    fn matching(
        &self,
        rel: RelId,
        pattern: &[Option<Term>],
        mut f: impl FnMut(&[u32]),
    ) -> Result<()> {
        self.check_arity(rel, pattern.len())?;
        let mut prefix = Vec::new();
        let mut rest = Vec::new();
        for (column, value) in pattern.iter().enumerate() {
            let Some(value) = value else { continue };
            let Some(id) = self.inner.store.dict.lookup(value) else {
                return Ok(());
            };
            if prefix.len() == column {
                prefix.push(id);
            } else {
                rest.push((column, id));
            }
        }
        self.inner.store.rels[rel].facts.scan(&prefix, &mut |t, _| {
            if rest.iter().all(|(column, id)| t[*column] == *id) {
                f(t);
            }
            true
        });
        Ok(())
    }

    /// The facts of a relation the program defines, sorted (in the order of [`Term`], column
    /// by column). `InvalidArgument` for a name the program does not define.
    pub fn relation(&self, name: &str) -> Result<Vec<Vec<Term>>> {
        Ok(self.rows_of(self.defined(name)?))
    }

    fn rows_of(&self, rel: RelId) -> Vec<Vec<Term>> {
        let dict = &self.inner.store.dict;
        let mut out = Vec::with_capacity(self.inner.store.rels[rel].len());
        self.inner.store.rels[rel].facts.scan(&[], &mut |t, _| {
            out.push(
                t.iter()
                    .map(|id| dict.term(*id).clone())
                    .collect::<Vec<Term>>(),
            );
            true
        });
        cancel::stable_sort_by(&mut out, Ord::cmp);
        out
    }

    /// Number of facts of a relation the program defines.
    pub fn count(&self, name: &str) -> Result<usize> {
        let rel = self.defined(name)?;
        Ok(self.inner.store.rels[rel].len())
    }

    /// The facts of [`Datalog::relation`] that agree with `pattern`, in the same order: a value
    /// for each column, `None` for any. Reads the facts that start with the leading values and
    /// goes through them for the values after the first `None`, so `[Some(a), None]` costs what
    /// `a` has and `[None, Some(b)]` a pass over the relation. `InvalidArgument` for an unknown
    /// relation or a wrong arity.
    pub fn relation_matching(
        &self,
        name: &str,
        pattern: &[Option<Term>],
    ) -> Result<Vec<Vec<Term>>> {
        self.rows_matching(self.defined(name)?, pattern)
    }

    fn rows_matching(&self, rel: RelId, pattern: &[Option<Term>]) -> Result<Vec<Vec<Term>>> {
        let dict = &self.inner.store.dict;
        let mut out: Vec<Vec<Term>> = Vec::new();
        self.matching(rel, pattern, |t| {
            out.push(t.iter().map(|id| dict.term(*id).clone()).collect());
        })?;
        cancel::stable_sort_by(&mut out, Ord::cmp);
        Ok(out)
    }

    /// Number of facts of [`Datalog::relation_matching`], counted without building them.
    pub fn count_matching(&self, name: &str, pattern: &[Option<Term>]) -> Result<usize> {
        let rel = self.defined(name)?;
        let mut n = 0;
        self.matching(rel, pattern, |_| n += 1)?;
        Ok(n)
    }

    /// Whether the fact holds. `InvalidArgument` for an unknown relation or a wrong arity.
    pub fn contains(&self, name: &str, tuple: &[Term]) -> Result<bool> {
        let rel = self.defined(name)?;
        Ok(match self.ids(rel, tuple)? {
            Some(ids) => self.inner.store.rels[rel].facts.contains(&ids),
            None => false,
        })
    }

    /// A derivation of a fact (`None` if it does not hold): steps whose first is the fact
    /// itself, down to snapshot facts and program facts, each fact once and before all of its
    /// premises (so the steps in reverse order derive it bottom up). A derived fact's step
    /// is an instance of the first rule (in program order) that derives it, with the bindings
    /// smallest in the order of [`Term`]; in a recursive relation, among the instances whose
    /// premises in the same stratum were derived earlier (the rank of semi-naive evaluation,
    /// kept by updates), so the derivation is well-founded. `O(size of the derivation ×
    /// instances examined)`.
    pub fn explain(&self, name: &str, tuple: &[Term]) -> Result<Option<Vec<Step>>> {
        let rel = self.defined(name)?;
        let Some(ids) = self.ids(rel, tuple)? else {
            return Ok(None);
        };
        let store = &self.inner.store;
        if !store.rels[rel].facts.contains(&ids) {
            return Ok(None);
        }
        let prog = &self.inner.program;
        let mut dict = store.dict.clone();
        let raw = eval::explain(prog, store, &mut dict, rel, ids)?;
        let terms = |ids: &[u32]| ids.iter().map(|id| dict.term(*id).clone()).collect();
        Ok(Some(
            raw.into_iter()
                .map(|s| Step {
                    relation: prog.rels[s.rel].name.clone(),
                    tuple: terms(&s.tuple),
                    kind: match s.kind {
                        RawKind::Snapshot => StepKind::Snapshot,
                        RawKind::Fact(clause) => StepKind::Fact { clause },
                        RawKind::Rule {
                            rule,
                            bindings,
                            premises,
                        } => {
                            let r = &prog.rules[rule];
                            StepKind::Rule {
                                clause: r.clause,
                                bindings: r
                                    .names
                                    .iter()
                                    .zip(&bindings)
                                    .filter_map(|(n, id)| {
                                        n.clone().map(|n| (n, dict.term(*id).clone()))
                                    })
                                    .collect(),
                                premises,
                            }
                        }
                    },
                })
                .collect(),
        ))
    }

    /// Derived facts held (the relations the program defines, plus one per aggregate group).
    pub fn fact_count(&self) -> u64 {
        self.inner.store.derived(&self.inner.program)
    }

    /// Version this index describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this index describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this index.
    pub fn stats(&self) -> &DatalogStats {
        &self.inner.stats
    }

    /// Whether the relations of both indexes are the same objects in memory, relation by
    /// relation (`(shared, total)`): versions share every relation an update left untouched.
    pub fn shared_relations(&self, other: &Datalog) -> (usize, usize) {
        let (a, b) = (&self.inner.store.rels, &other.inner.store.rels);
        let shared = a
            .iter()
            .zip(b)
            .filter(|(x, y)| x.facts.ptr_eq(&y.facts))
            .count();
        (shared, a.len())
    }
}

/// Evaluates `program` on `snapshot` with the default options (same as [`Datalog::build`]).
pub fn datalog(snapshot: &Snapshot, program: &str) -> Result<Datalog> {
    Datalog::build(snapshot, program)
}

/// Spans of the facts of one defined relation, from `since` (or the root) through
/// `snapshot` along its parent line. Columns are numbered from `"0"`. The index moves with the
/// dynamic policy.
pub fn datalog_history(
    snapshot: &Snapshot,
    program: &str,
    relation: &str,
    since: Option<VersionId>,
) -> Result<QueryHistory<Vec<Term>>> {
    datalog_history_with(
        snapshot,
        program,
        relation,
        None,
        DatalogOptions::default().with_policy(UpdatePolicy::Dynamic),
        since,
    )
}

/// Like [`datalog_history`], for the facts that agree with `pattern` (see
/// [`Datalog::relation_matching`]; every fact without one), with the policy and per-version limits of
/// [`Datalog::build_with`].
pub fn datalog_history_with(
    snapshot: &Snapshot,
    program: &str,
    relation: &str,
    pattern: Option<&[Option<Term>]>,
    options: DatalogOptions,
    since: Option<VersionId>,
) -> Result<QueryHistory<Vec<Term>>> {
    along(snapshot, since, |first| {
        let index = Datalog::build_with(first, program, options)?;
        let rel = index.defined(relation)?;
        let any = || vec![None; index.inner.program.rels[rel].arity];
        let pattern = pattern.map_or_else(any, <[_]>::to_vec);
        index.check_arity(rel, pattern.len())?;
        Ok(Relation {
            index,
            rel,
            pattern: pattern.into(),
        })
    })
}

struct Relation {
    index: Datalog,
    rel: RelId,
    pattern: Arc<[Option<Term>]>,
}

impl Follow for Relation {
    type Row = Vec<Term>;
    type Key = Self::Row;

    fn key(row: &Self::Row) -> Self::Key {
        row.clone()
    }

    fn columns(&self) -> Vec<String> {
        (0..self.index.inner.program.rels[self.rel].arity)
            .map(|i| i.to_string())
            .collect()
    }

    fn rows(&self) -> Vec<Self::Row> {
        self.index
            .rows_matching(self.rel, &self.pattern)
            .expect("the arity is right")
    }

    fn at(&self, version: &Snapshot) -> Result<Self> {
        Ok(Self {
            index: self.index.at(version)?,
            rel: self.rel,
            pattern: self.pattern.clone(),
        })
    }

    fn changes(&self, next: &Self) -> Result<Moved<Self::Row>> {
        let mut moved = self.index.compared(&next.index)?.difference(self.rel);
        for facts in &mut moved {
            facts.retain(|fact| {
                let mut values = self.pattern.iter().zip(fact);
                values.all(|(wanted, value)| wanted.as_ref().is_none_or(|wanted| wanted == value))
            });
        }
        let [removed, added] = moved;
        Ok((added, removed))
    }

    fn effort(&self) -> (UpdateMode, Option<&String>, u64) {
        let stats = self.index.stats();
        (stats.mode, stats.reason.as_ref(), stats.work)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::Graph;

    #[test]
    fn hidden_relations_never_leak() {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edge("a", "b", 1).unwrap();
        let s = g.commit("");
        let d = Datalog::build(&s, "deg(X, N) :- node(X), N = count : { edge(X, _) }.").unwrap();
        assert_eq!(d.relations().len(), 1);
        assert_eq!(d.fact_count(), 3);
    }

    fn dynamic(s: &Snapshot, program: &str) -> Datalog {
        let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
        Datalog::build_with(s, program, options).unwrap()
    }

    /// The index equals a fresh one, and its dictionary holds the program's constants and the
    /// values of the stored facts, each with its number of uses, and nothing else.
    fn check(d: &Datalog) {
        for index in [d, &dynamic(d.snapshot(), d.program())] {
            let store = &index.inner.store;
            let constants = index.inner.program.consts.len();
            let mut uses: BTreeMap<u32, u64> = (0..constants as u32).map(|id| (id, 0)).collect();
            for r in &store.rels {
                r.facts.scan(&[], &mut |t, _| {
                    for id in t.iter().filter(|id| **id != term::UNDEFINED) {
                        *uses.entry(*id).or_default() += 1;
                    }
                    true
                });
            }
            assert_eq!(store.dict.contents(), uses);
        }
        let fresh = dynamic(d.snapshot(), d.program());
        for (name, _) in d.relations() {
            assert_eq!(d.relation(&name).unwrap(), fresh.relation(&name).unwrap());
        }
    }

    /// Both ways, `changes` lists the facts that `relation` lists for one of the versions only.
    fn check_changes(a: &Datalog, b: &Datalog) -> usize {
        let mut listed = 0;
        for (old, new) in [(a, b), (b, a)] {
            let feed = old.changes(new).unwrap();
            assert_eq!(feed.version_id, new.version_id());
            for (name, _) in old.relations() {
                let (was, is) = (old.relation(&name).unwrap(), new.relation(&name).unwrap());
                let mut added = is.clone();
                added.retain(|fact| was.binary_search(fact).is_err());
                assert_eq!(feed.added[&name], added, "{name}");
                let mut removed = was;
                removed.retain(|fact| is.binary_search(fact).is_err());
                assert_eq!(feed.removed[&name], removed, "{name}");
                listed += added.len() + removed.len();
            }
        }
        listed
    }

    /// Joins, recursion, negation and aggregates, with values that rules compute, some only to
    /// drop them again.
    const VALUES: &str = r#"
        long(X, S) :- attr(X, "v", V), S = concat(to_string(V), "!"), strlen(S) > 2.
        next(X, N) :- attr(X, "v", V), M = V * 1000, N = M + 1, N != 5001.
        near(X, Y) :- edge(X, Y).
        near(X, Z) :- near(X, Y), edge(Y, Z).
        total(X, T) :- node(X), T = sum V * V : { near(X, Y), attr(Y, "v", V) }.
        least(X, M) :- node(X), M = min concat(Y, "?") : { near(X, Y) }.
        odd(X) :- node(X), !long(X, _), T = sum W : { edge(X, _, W) }, T % 2 = 1.
        named("a", 7).
    "#;

    #[test]
    fn the_dictionary_holds_the_values_of_the_facts() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
        let mut d = dynamic(&g.commit(""), VALUES);
        check(&d);
        let mut siblings = Vec::new();
        let mut rebuilds = 0;
        for step in 0..400u64 {
            let (x, y) = (
                ["a", "b", "c", "d", "e"][below(5) as usize],
                ["a", "b", "c", "d", "e"][below(5) as usize],
            );
            let _ = match below(6) {
                0 => g.add_edge(x, y, below(4)),
                1 => g.remove_edge(x, y),
                2 => g.remove_node_attr(x, "v"),
                3 => g.set_node_attr(x, "v", format!("text {step}")),
                _ => g.set_node_attr(x, "v", step as i64),
            };
            let mut s = g.commit("");
            let next = d.at(&s).unwrap();
            let before = std::mem::replace(&mut d, next);
            check(&d);
            check_changes(&before, &d);
            rebuilds += u32::from(d.mode() == UpdateMode::Rebuild);
            if below(8) == 0 {
                s = s.without_history();
                d = d.at(&s).unwrap();
                check(&d);
                g = s.branch();
            }
            if step % 50 == 0 {
                let relations = d.relations().into_iter();
                let facts: Vec<_> = relations.map(|(r, _)| d.relation(&r).unwrap()).collect();
                siblings.push((d.clone(), facts));
            }
        }
        assert_eq!(rebuilds, 0);
        // The versions kept on the way still hold their own values.
        for (old, facts) in &siblings {
            check(old);
            for ((r, _), facts) in old.relations().into_iter().zip(facts) {
                assert_eq!(old.relation(&r).unwrap(), *facts);
            }
        }
        // IDs mean other values in versions far apart, and values have other IDs in them.
        for (i, (a, _)) in siblings.iter().enumerate() {
            for (b, _) in &siblings[i + 1..] {
                assert!(check_changes(a, b) > 0);
            }
            assert!(check_changes(a, &dynamic(d.snapshot(), VALUES)) > 0);
        }
        // After 400 versions the IDs are those of a few.
        let ids = d.inner.store.dict.bound();
        assert!(ids < 200, "{ids} IDs");
    }

    #[test]
    fn changes_read_the_nodes_that_versions_do_not_share() {
        use crate::graph::work::{DIFF_WORK, take};
        let mut g = Graph::directed();
        let ids: Vec<String> = (0..10_000).map(|i| format!("v{i:05}")).collect();
        g.add_nodes(&ids).unwrap();
        let steps = ids.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1));
        g.add_edges(steps).unwrap();
        let base = g.commit("path");
        let program = "two(X, Z) :- edge(X, Y), edge(Y, Z).  end(X) :- node(X), !edge(X, _).";
        let index = dynamic(&base, program);
        let children = [(10, 20), (5_000, 1), (9_999, 0)].map(|(u, v): (usize, usize)| {
            let mut w = base.branch();
            w.add_edge(&ids[u], &ids[v], 1).unwrap();
            index.at(&w.commit("one edge")).unwrap()
        });
        let versions: Vec<&Datalog> = std::iter::once(&index).chain(&children).collect();
        for (i, a) in versions.iter().enumerate() {
            for (j, b) in versions.iter().enumerate() {
                take(&DIFF_WORK);
                let feed = a.changes(b).unwrap();
                let read = take(&DIFF_WORK);
                assert_eq!(feed.added["two"].is_empty(), i == j || j == 0, "{i} {j}");
                assert!(
                    read <= 1_000 && (i != j || read == 0),
                    "read {read} of 20,000 facts"
                );
            }
        }
    }

    #[test]
    fn an_index_out_of_ids_rebuilds_with_a_reason() {
        let program = "r(X, S) :- attr(X, \"v\", V), S = concat(V, \"!\").";
        let mut g = Graph::directed();
        g.add_node("a").unwrap();
        g.set_node_attr("a", "v", "old").unwrap();
        let mut d = dynamic(&g.commit(""), program);
        let inner = Arc::get_mut(&mut d.inner).unwrap();
        inner.store.dict.skip_to(u32::MAX - 1);
        // One ID is left; the update needs two.
        g.set_node_attr("a", "v", "new").unwrap();
        let moved = d.at(&g.commit("")).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Rebuild);
        let reason = moved.stats().reason.as_deref().unwrap();
        assert!(reason.contains("more IDs than there are"), "{reason}");
        check(&moved);
        g.set_node_attr("a", "v", "newer").unwrap();
        let next = moved.at(&g.commit("")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        check(&next);
    }
}
