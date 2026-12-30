//! Standing SELECT and ASK queries. The state is a collection of persistent B+ trees, one
//! per arrangement and operator. Only node IDs survive an evaluation: a `Tid` can denote a
//! computed term today, a graph node tomorrow, and a different computed term on a sibling.

mod data;
mod depends;
mod flow;
mod history;
mod reads;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Weak};

use super::algebra::{Columns, Output, Plan};
use super::eval::{Dataset, Eval, Random, Settings};
use super::store::{Store, term_of};
use super::{Bindings, QueryOptions, QueryResult, Solutions, ast, parser};
use crate::cancel;
use crate::rdf::{Term, mapping::require_rdf_graph};
use crate::spans::{difference, timeline};
use crate::version::VersionMeta;
use crate::{Error, Result, Snapshot, UpdateMode, UpdatePolicy, VersionId};
use data::{Data, Edits};
use depends::{Depends, Sizes};
use flow::{Delta, State, Values};
use reads::Reads;

pub(super) use data::{Access, Scan};
pub use history::query_history;

type Id = Arc<str>;
type Name = Option<Id>;
type Try<T> = std::result::Result<T, Stop>;

enum Stop {
    Budget,
    Reason(String),
}

impl Stop {
    fn reason(s: &str) -> Self {
        Self::Reason(s.into())
    }

    fn failed(e: Error) -> Self {
        Self::Reason(format!("a full scan would encounter an error: {e}"))
    }
}

impl From<Box<Error>> for Stop {
    fn from(e: Box<Error>) -> Self {
        Self::failed(*e)
    }
}

/// Work of a build or `at`, including an abandoned update if it became a rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StandingStats {
    /// How this version was obtained.
    pub mode: UpdateMode,
    /// The reason for a rebuild, absent otherwise.
    pub reason: Option<String>,
    /// Commits traversed, zero for a build.
    pub version_steps: u64,
    /// Net changes of triples in the query's arrangements, including annotation triples.
    pub changed_triples: u64,
    /// Candidate triples visited by pattern matching (including in EXISTS).
    pub scanned_triples: u64,
    /// Pairs inspected for compatibility by joins and MINUS.
    pub compared_rows: u64,
    /// Occurrences lost or gained, summed over the operators.
    pub delta_rows: u64,
    /// Groups evaluated (including DISTINCT).
    pub affected_groups: u64,
    /// Members read for aggregate evaluation, zero for COUNT(*) alone.
    pub group_rows: u64,
    /// Inputs reopened because the planner changed a pattern's order.
    pub replanned: u64,
    /// Occurrences added to the result, all of them for a build.
    pub added_rows: u64,
    /// Occurrences lost from the result.
    pub removed_rows: u64,
    /// Records, candidate triples, comparisons and operator visits, including emitted deltas.
    pub work: u64,
    /// B+ tree nodes copied or allocated during maintenance, zero for full evaluations.
    pub copied_blocks: u64,
}

impl StandingStats {
    fn new(mode: UpdateMode) -> Self {
        Self {
            mode,
            reason: None,
            version_steps: 0,
            changed_triples: 0,
            scanned_triples: 0,
            compared_rows: 0,
            delta_rows: 0,
            affected_groups: 0,
            group_rows: 0,
            replanned: 0,
            added_rows: 0,
            removed_rows: 0,
            work: 0,
            copied_blocks: 0,
        }
    }
}

struct Work<'a> {
    stats: &'a mut StandingStats,
    limit: u64,
    max_solutions: u64,
    matched: u64,
    compared: u64,
}

impl<'a> Work<'a> {
    fn new(stats: &'a mut StandingStats, limit: u64, query: &Statement) -> Self {
        Self {
            stats,
            limit,
            max_solutions: query.options.max_solutions.unwrap_or(u64::MAX),
            matched: 0,
            compared: 0,
        }
    }

    fn visit(&mut self) -> Try<()> {
        cancel::poll();
        self.stats.work += 1;
        self.check()
    }

    fn limit_cursor(&self, store: &mut Store) {
        // A single correlated expression can read a product of several relations.
        let remaining = self.limit.saturating_sub(self.stats.work);
        let limit = remaining
            .saturating_add(self.matched)
            .saturating_add(self.compared);
        store
            .standing
            .as_mut()
            .expect("a standing evaluation")
            .cursor_limit = limit;
    }

    fn cursor(&mut self, store: &Store) -> Try<()> {
        let read = store.matched - self.matched;
        let pairs = store.compared - self.compared;
        self.stats.scanned_triples += read;
        self.stats.compared_rows += pairs;
        self.stats.work += read + pairs;
        self.matched = store.matched;
        self.compared = store.compared;
        self.check()
    }

    fn check(&self) -> Try<()> {
        if self.stats.work > self.limit {
            Err(Stop::Budget)
        } else {
            Ok(())
        }
    }
}

/// The multiset difference of two result pages, in lexicographic node ID order (unbound
/// first). An ASK result is one row with no columns for true and no rows for false.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryChanges {
    /// The version the changes lead to.
    pub version_id: VersionId,
    /// Rows newly present.
    pub added: Solutions,
    /// Rows no longer present.
    pub removed: Solutions,
}

struct Statement {
    text: String,
    options: QueryOptions,
    ast: ast::Query,
    bindings: Bindings,
    settings: Settings,
    select: Option<Columns>,
}

impl Statement {
    /// Whether the other one has the same text, parameters and options. The order of the parameters counts
    /// only where one can see it: in the columns of `SELECT *`. A limit does not count: it can end a
    /// query with an error, but not change an answer.
    fn asks_the_same(&self, other: &Self) -> bool {
        fn beside_bindings(of: &Statement) -> impl PartialEq + '_ {
            let QueryOptions {
                base,
                bindings: _,
                now,
                seed,
                max_solutions: _,
                service: _,
            } = &of.options;
            (base, now, seed)
        }
        let bindings =
            |of: &Statement| -> BTreeMap<ast::Var, Term> { of.bindings.iter().cloned().collect() };
        self.text == other.text
            && beside_bindings(self) == beside_bindings(other)
            && bindings(self) == bindings(other)
            && self.variables() == other.variables()
    }

    fn variables(&self) -> Vec<String> {
        self.select
            .iter()
            .flatten()
            .map(|(name, _)| name.to_string())
            .collect()
    }

    fn project(&self, v: &Values) -> Values {
        self.select
            .iter()
            .flatten()
            .map(|(_, i)| v[*i].clone())
            .collect()
    }

    fn solutions(&self, values: impl Iterator<Item = Values>) -> Solutions {
        let rows = cancel::collect(values.map(|v| {
            cancel::poll();
            v.iter()
                .map(|t| t.as_ref().map(|t| term_of(t).expect("a checked RDF term")))
                .collect()
        }));
        Solutions {
            variables: self.variables(),
            rows,
        }
    }
}

struct Live {
    reads: Arc<Reads>,
    data: Data,
    state: Arc<State>,
}

/// The answer of the ordinary evaluator.
#[derive(Clone)]
struct Fresh {
    result: Arc<QueryResult>,
    why: Arc<str>,
    depends: Arc<Depends>,
    sizes: Sizes,
}

enum Answer {
    Live(Box<Live>),
    Fresh(Fresh),
}

impl Answer {
    fn len(&self, q: &Statement) -> usize {
        match self {
            Self::Live(live) if q.select.is_none() => usize::from(live.state.len() != 0),
            Self::Live(live) => live.state.len(),
            Self::Fresh(fresh) => match &*fresh.result {
                QueryResult::Solutions(s) => s.len(),
                QueryResult::Boolean(b) => usize::from(*b),
                _ => unreachable!("SELECT or ASK"),
            },
        }
    }

    /// The rows, in any order.
    fn values<'a>(&'a self, q: &'a Statement) -> Box<dyn Iterator<Item = Values> + 'a> {
        if q.select.is_none() {
            return Box::new((self.len(q) != 0).then(Values::default).into_iter());
        }
        match self {
            Self::Live(live) => Box::new(live.state.values().map(|v| q.project(v))),
            Self::Fresh(fresh) => {
                let solutions = fresh.result.solutions().expect("SELECT");
                Box::new(solutions.rows().iter().map(|row| {
                    row.iter()
                        .map(|t| t.as_ref().map(Term::to_node_id).map(Id::from))
                        .collect()
                }))
            }
        }
    }
}

#[derive(Default)]
struct Feed {
    added: Vec<Values>,
    removed: Vec<Values>,
}

fn feed(old: impl Iterator<Item = Values>, new: impl Iterator<Item = Values>) -> Feed {
    let (old, new) = (cancel::collect(old), cancel::collect(new));
    let (added, removed) = difference(old, new, Ord::cmp);
    Feed { added, removed }
}

struct Version {
    query: Arc<Statement>,
    snapshot: Snapshot,
    answer: Answer,
    stats: StandingStats,
    budget: u64,
    parent: Weak<Version>,
    feed: Feed,
}

/// An immutable index of a SPARQL SELECT or ASK. Cloning and branching share its state.
/// The answer, including order, is that of [`super::query`] with the same options.
///
/// ```
/// use chronograph_core::{Graph, UpdateMode, sparql};
/// let mut graph = Graph::new_multi(true);
/// let q = sparql::standing_query(&graph.commit("empty"), "SELECT ?s { ?s <urn:p> ?o }",
///                                &Default::default())?;
/// sparql::update(&mut graph, "INSERT DATA { <urn:a> <urn:p> 1 }", &Default::default())?;
/// let next = q.at(&graph.commit("one"))?;
/// assert_eq!(next.mode(), UpdateMode::Incremental);
/// assert_eq!(q.changes(&next)?.added.len(), 1);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct StandingQuery {
    version: Arc<Version>,
    policy: UpdatePolicy,
}

impl fmt::Debug for StandingQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandingQuery")
            .field("version_id", &self.version_id())
            .field("policy", &self.policy())
            .field("mode", &self.mode())
            .field("rows", &self.row_count())
            .finish()
    }
}

/// Evaluates a SELECT or ASK and keeps it current with the conservative policy.
pub fn standing_query(
    snapshot: &Snapshot,
    text: &str,
    options: &QueryOptions,
) -> Result<StandingQuery> {
    StandingQuery::build(snapshot, text, options)
}

fn run(
    store: &mut Store,
    plan: &Plan,
    query: &Statement,
    live: &mut Live,
    edits: Option<&Edits>,
    w: &mut Work<'_>,
) -> Try<Delta> {
    store.standing = Some(Box::new(Access::new(live.data.clone())));
    let mut random = Random::new(query.settings.seed);
    let mut ev = Eval::new(
        store,
        plan.slots,
        live.reads.dataset.clone(),
        query.settings.clone(),
        &mut random,
    );
    let empty = Edits::default();
    let result = flow::evaluate(
        &mut ev,
        &plan.op,
        edits.map(|_| &*live.state),
        edits.unwrap_or(&empty),
        w,
    );
    // Count even a cursor that stopped inside a correlated expression.
    w.cursor(ev.store)?;
    let (state, delta) = result?;
    live.state = state.into();
    Ok(delta)
}

fn full(
    query: &Statement,
    snapshot: &Snapshot,
    stats: &mut StandingStats,
    store: &mut Store,
    plan: &Plan,
    dataset: Dataset,
) -> Result<Answer> {
    let before = stats.copied_blocks;
    // An eager materialization must not turn an ASK or a one-row page into an unbounded
    // cross product. Past this limit the on-demand cursor decides, including all errors.
    let bound = (snapshot.edge_count() as u64)
        .saturating_mul(64)
        .max(1_000_000);
    let limit = stats.work.saturating_add(bound);
    let attempt = try_full(
        store,
        plan,
        dataset.clone(),
        query,
        &mut Work::new(stats, limit, query),
    );
    stats.copied_blocks = before;
    match attempt {
        Ok(live) => Ok(Answer::Live(Box::new(live))),
        Err(stop) => {
            let why = match stop {
                Stop::Budget => format!("materialization exceeded {bound} units"),
                Stop::Reason(why) => why,
            };
            let mut depends = Depends::of(&plan.op, store, dataset);
            // Start with a clean store. An early stop may hide an error of the full scan.
            let mut store = Store::of_snapshot(snapshot);
            store.degrees = Some(Default::default());
            let result = super::run_query(
                &mut store,
                &query.ast,
                &query.bindings,
                query.settings.clone(),
            )?;
            stats.scanned_triples += store.matched;
            stats.compared_rows += store.compared;
            stats.work += store.matched + store.compared;
            let asked = store.degrees.take().expect("set above").into_inner();
            depends.degrees = asked
                .iter()
                .map(|&(t, out)| (store.id_arc(t), out))
                .collect();
            Ok(Answer::Fresh(Fresh {
                result: result.into(),
                why: why.into(),
                sizes: depends.sizes(&store.src),
                depends: depends.into(),
            }))
        }
    }
}

/// What a standing query has to keep, unless the plan cannot be maintained whatever the data is.
fn readable(plan: &Plan, store: &Store, dataset: Dataset) -> Try<Reads> {
    if plan.slots > 256 {
        return Err(Stop::reason("more than 256 solution slots"));
    }
    Reads::of(&plan.op, store, dataset)
}

const FORMS: &str = "standing SPARQL queries support SELECT and ASK";

/// Why a standing query evaluates every version from scratch, if the reason is in the query.
pub(super) fn why_recomputed(plan: &Plan, store: &Store, dataset: Dataset) -> Option<String> {
    if !matches!(plan.output, Output::Select(_) | Output::Ask) {
        return Some(FORMS.into());
    }
    match readable(plan, store, dataset) {
        Err(Stop::Reason(why)) => Some(why),
        _ => None,
    }
}

fn try_full(
    store: &mut Store,
    plan: &Plan,
    dataset: Dataset,
    query: &Statement,
    w: &mut Work<'_>,
) -> Try<Live> {
    let reads = Arc::new(readable(plan, store, dataset)?);
    let data = Data::build(&store.src, &reads, w)?;
    let mut live = Live {
        reads,
        data,
        state: Arc::default(),
    };
    run(store, plan, query, &mut live, None, w)?;
    Ok(live)
}

impl Version {
    fn advance(
        &self,
        target: &Snapshot,
        path: &[&VersionMeta],
        policy: UpdatePolicy,
        stats: &mut StandingStats,
    ) -> Try<(Answer, Delta)> {
        let previous = match &self.answer {
            Answer::Fresh(fresh) => {
                let copies = &mut stats.copied_blocks;
                let (depends, old) = (&fresh.depends, &self.snapshot);
                let Some(sizes) = depends.unchanged(&fresh.sizes, old, path, copies) else {
                    return Err(Stop::Reason(format!(
                        "the previous version had no incremental plan: {}",
                        fresh.why
                    )));
                };
                let kept = Fresh {
                    sizes,
                    ..fresh.clone()
                };
                return Ok((Answer::Fresh(kept), Delta::default()));
            }
            Answer::Live(live) => live,
        };
        let q = &self.query;
        let mut store = Store::of_snapshot(target);
        let mut w = Work::new(stats, self.budget, q);
        let mut live = Live {
            reads: previous.reads.clone(),
            data: previous.data.clone(),
            state: previous.state.clone(),
        };
        let edits = live.data.advance(
            &store.src,
            &self.snapshot,
            path,
            &live.reads,
            policy == UpdatePolicy::Conservative,
            &mut w,
        )?;
        if let Some(why) = edits.first_removal {
            return Err(Stop::Reason(why));
        }
        let delta = if edits.dirty.is_empty() {
            Delta::default()
        } else {
            let (plan, _) =
                super::translate(&mut store, &q.ast, &q.bindings, false).map_err(Stop::failed)?;
            run(&mut store, &plan, q, &mut live, Some(&edits), &mut w)?
        };
        Ok((Answer::Live(Box::new(live)), delta))
    }
}

impl StandingQuery {
    /// As [`standing_query`]. Errors as for [`super::query`]; graph results are not supported.
    pub fn build(snapshot: &Snapshot, text: &str, options: &QueryOptions) -> Result<Self> {
        Self::build_with(snapshot, text, options, UpdatePolicy::Conservative)
    }

    /// Builds an index with an explicit update policy.
    pub fn build_with(
        snapshot: &Snapshot,
        text: &str,
        options: &QueryOptions,
        policy: UpdatePolicy,
    ) -> Result<Self> {
        require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
        let ast = parser::parse_query(text, options.base.as_deref())?;
        let (bindings, mut settings) = super::inputs(&ast, options)?;
        settings.service = None;
        let mut store = Store::of_snapshot(snapshot);
        let (plan, dataset) = super::translate(&mut store, &ast, &bindings, false)?;
        let select = match &plan.output {
            Output::Select(columns) => Some(columns.clone()),
            Output::Ask => None,
            _ => {
                return Err(Error::InvalidArgument(FORMS.into()));
            }
        };
        let query = Arc::new(Statement {
            text: text.into(),
            options: options.clone(),
            ast,
            bindings,
            settings,
            select,
        });
        let mut stats = StandingStats::new(UpdateMode::Build);
        let answer = full(&query, snapshot, &mut stats, &mut store, &plan, dataset)?;
        stats.added_rows = answer.len(&query) as u64;
        let version = Version {
            query,
            snapshot: snapshot.clone(),
            answer,
            budget: stats.work.max(4096),
            stats,
            parent: Weak::new(),
            feed: Feed::default(),
        };
        Ok(Self {
            version: Arc::new(version),
            policy,
        })
    }

    /// Moves to a descendant. Conservative maintains insertions; dynamic also maintains
    /// removals. A change exceeding the last full evaluation's work (at least 4,096 units)
    /// rebuilds. A version without a plan for updates keeps its answer (mode `Incremental`, no
    /// work) if the commits change nothing that the query reads, and is evaluated again otherwise.
    /// Errors are those of a fresh evaluation and leave this index untouched.
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let old = &self.version;
        let Some(path) = old.snapshot.path_to(target)? else {
            return Ok(self.clone());
        };
        let q = &old.query;
        let mut stats = StandingStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let update = old.advance(target, &path, self.policy, &mut stats);
        let (answer, feed, budget) = match update {
            Ok((answer, delta)) => {
                let feed = if q.select.is_some() {
                    let rows = |insert| delta.values(insert).map(|v| q.project(v));
                    feed(rows(false), rows(true))
                } else {
                    feed(old.answer.values(q), answer.values(q))
                };
                (answer, feed, old.budget)
            }
            Err(stop) => {
                stats.mode = UpdateMode::Rebuild;
                stats.reason = Some(match stop {
                    Stop::Budget => {
                        format!("the update exceeded its budget of {} units", old.budget)
                    }
                    Stop::Reason(why) => why,
                });
                let start = stats.work;
                let mut store = Store::of_snapshot(target);
                let (plan, dataset) = super::translate(&mut store, &q.ast, &q.bindings, false)?;
                let answer = full(q, target, &mut stats, &mut store, &plan, dataset)?;
                let feed = feed(old.answer.values(q), answer.values(q));
                (answer, feed, (stats.work - start).max(4096))
            }
        };
        stats.added_rows = feed.added.len() as u64;
        stats.removed_rows = feed.removed.len() as u64;
        let version = Version {
            query: q.clone(),
            snapshot: target.clone(),
            answer,
            stats,
            budget,
            parent: Arc::downgrade(old),
            feed,
        };
        Ok(Self {
            version: Arc::new(version),
            policy: self.policy,
        })
    }

    /// The SELECT or ASK answer, in the order of a fresh [`super::query`].
    pub fn result(&self) -> QueryResult {
        let v = &self.version;
        match &v.answer {
            Answer::Fresh(fresh) => (*fresh.result).clone(),
            Answer::Live(_) if v.query.select.is_none() => {
                QueryResult::Boolean(self.row_count() != 0)
            }
            Answer::Live(live) => {
                let rows = live.state.in_order().map(|row| v.query.project(row));
                QueryResult::Solutions(v.query.solutions(rows))
            }
        }
    }

    /// Number of solutions in the result page. For ASK, one for true and zero for false.
    pub fn row_count(&self) -> usize {
        self.version.answer.len(&self.version.query)
    }

    /// Changes to `other`, in either direction or between siblings. Text and options must
    /// match, except for `max_solutions` and the order of the bindings, unless it is that of the
    /// columns of `SELECT *`. An update keeps its own feed; other comparisons read both results.
    pub fn changes(&self, other: &Self) -> Result<QueryChanges> {
        let (a, b) = (&self.version, &other.version);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if !a.query.asks_the_same(&b.query) {
            return Err(Error::IndexMismatch(
                "the SPARQL texts, parameters or options differ".into(),
            ));
        }
        let compared;
        let (added, removed) = if Weak::ptr_eq(&b.parent, &Arc::downgrade(a)) {
            (&b.feed.added, &b.feed.removed)
        } else if Weak::ptr_eq(&a.parent, &Arc::downgrade(b)) {
            (&a.feed.removed, &a.feed.added)
        } else {
            compared = if a.snapshot.same_version(&b.snapshot) {
                Feed::default()
            } else {
                feed(a.answer.values(&a.query), b.answer.values(&b.query))
            };
            (&compared.added, &compared.removed)
        };
        Ok(QueryChanges {
            version_id: b.snapshot.version_id(),
            added: b.query.solutions(added.iter().cloned()),
            removed: b.query.solutions(removed.iter().cloned()),
        })
    }

    /// One change feed per version, each the same as or a descendant of the preceding one.
    /// An error names the version at which it occurred ([`Error::AtVersion`]).
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<QueryChanges>> {
        timeline(self, versions, Self::at, Self::changes)
    }

    /// The original SPARQL text.
    pub fn text(&self) -> &str {
        &self.version.query.text
    }

    /// Projected variable names, without `?`. Empty for ASK.
    pub fn variables(&self) -> Vec<String> {
        self.version.query.variables()
    }

    /// Parameters and evaluation options.
    pub fn options(&self) -> &QueryOptions {
        &self.version.query.options
    }

    /// Whether the current version has a plan for incremental updates. Without one, [`Self::at`]
    /// evaluates the query again as soon as something changes that it reads.
    pub fn is_maintained(&self) -> bool {
        matches!(self.version.answer, Answer::Live(_))
    }

    /// The update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.policy
    }

    /// The same state with a different policy for future updates.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        Self {
            version: self.version.clone(),
            policy,
        }
    }

    /// The indexed snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.version.snapshot
    }

    /// The indexed version.
    pub fn version_id(&self) -> VersionId {
        self.snapshot().version_id()
    }

    /// How this version was obtained.
    pub fn mode(&self) -> UpdateMode {
        self.stats().mode
    }

    /// Work done to obtain this version.
    pub fn stats(&self) -> &StandingStats {
        &self.version.stats
    }

    /// Number of result tree nodes and how many of them `other` shares; zeroes if recomputed.
    pub fn shared_rows(&self, other: &Self) -> (usize, usize) {
        match (&self.version.answer, &other.version.answer) {
            (Answer::Live(a), Answer::Live(b)) => a.state.sharing(&b.state),
            _ => (0, 0),
        }
    }
}
