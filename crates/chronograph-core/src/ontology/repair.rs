//! Coherence repair: the correspondences to remove so that an alignment leaves no class
//! unsatisfiable, with the smallest loss of confidence (described at `repair`).

use std::collections::{BTreeSet, HashMap};

use crate::cancel;
use crate::datalog::DatalogOptions;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{Graphs, RdfView};
use crate::sssp::UpdatePolicy;

use super::Profile;
use super::align::{Correspondence, Vocabulary};
use super::integrate::union;
use super::reasoner::{Explanation, ExplanationKind, Reasoner};

/// Which repair to compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum RepairMethod {
    /// Exact when the conflicts are small enough, greedy otherwise.
    #[default]
    Auto,
    /// Always the greedy repair.
    Greedy,
    /// The exact repair, or an error (`LimitExceeded`) when it is out of reach.
    Exact,
}

impl RepairMethod {
    /// `"auto"`, `"greedy"` or `"exact"`.
    pub fn as_str(self) -> &'static str {
        match self {
            RepairMethod::Auto => "auto",
            RepairMethod::Greedy => "greedy",
            RepairMethod::Exact => "exact",
        }
    }

    /// The method named `"auto"`, `"greedy"` or `"exact"`.
    pub fn from_name(name: &str) -> Option<RepairMethod> {
        match name {
            "auto" => Some(RepairMethod::Auto),
            "greedy" => Some(RepairMethod::Greedy),
            "exact" => Some(RepairMethod::Exact),
            _ => None,
        }
    }
}

/// Options of [`repair`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepairOptions {
    /// The rule set that decides unsatisfiability (OWL 2 RL; RDFS has no unsatisfiable
    /// classes).
    pub profile: Profile,
    /// Greedy, exact, or exact when possible.
    pub method: RepairMethod,
    /// The exact search runs when the conflicts involve at most this many correspondences.
    pub exact_limit: usize,
    /// Nodes the exact search may visit (over all its rounds).
    pub max_nodes: u64,
    /// Reasoner updates the exact search may take, counted as in [`Repair::updates`]. The greedy
    /// repair is not bound by it.
    pub max_updates: u64,
    /// Limits of each reasoning (see [`DatalogOptions`]).
    pub max_facts: u64,
    /// Work units of each reasoning.
    pub max_work: u64,
}

impl Default for RepairOptions {
    fn default() -> Self {
        let d = DatalogOptions::default();
        RepairOptions {
            profile: Profile::OwlRl,
            method: RepairMethod::Auto,
            exact_limit: 40,
            max_nodes: 1_000_000,
            max_updates: 10_000,
            max_facts: d.max_facts,
            max_work: d.max_work,
        }
    }
}

impl RepairOptions {
    /// The defaults: OWL 2 RL, exact when the conflicts involve at most 40 correspondences and
    /// the search visits at most 1,000,000 nodes and takes at most 1,000 reasoner updates.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the method.
    pub fn with_method(mut self, method: RepairMethod) -> Self {
        self.method = method;
        self
    }

    /// Sets the limit of correspondences in conflicts for the exact search.
    pub fn with_exact_limit(mut self, limit: usize) -> Self {
        self.exact_limit = limit;
        self
    }

    /// Sets the node budget of the exact search.
    pub fn with_max_nodes(mut self, nodes: u64) -> Self {
        self.max_nodes = nodes;
        self
    }

    /// Sets the limit of reasoner updates of the exact search.
    pub fn with_max_updates(mut self, updates: u64) -> Self {
        self.max_updates = updates;
        self
    }

    /// Sets the rule set.
    pub fn with_profile(mut self, profile: Profile) -> Self {
        self.profile = profile;
        self
    }

    /// Sets the limit of facts of each reasoning.
    pub fn with_max_facts(mut self, facts: u64) -> Self {
        self.max_facts = facts;
        self
    }

    /// Sets the limit of work units of each reasoning.
    pub fn with_max_work(mut self, work: u64) -> Self {
        self.max_work = work;
        self
    }

    /// The limits of a reasoner.
    pub(crate) fn datalog(&self) -> DatalogOptions {
        DatalogOptions::new()
            .with_max_facts(self.max_facts)
            .with_max_work(self.max_work)
    }
}

/// A set of correspondences that makes a class unsatisfiable, and the derivation.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Conflict {
    /// The class that becomes unsatisfiable.
    pub class: String,
    /// The correspondences (indexes into [`Repair::alignment`]): a minimal set, as the
    /// reasoner decides, that together with the ontologies makes `class` unsatisfiable.
    pub correspondences: Vec<usize>,
    /// The derivation of `class`'s unsatisfiability from the ontologies and these
    /// correspondences.
    pub explanation: Explanation,
}

/// A correspondence the repair removes, and why.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Removal {
    /// Its index in [`Repair::alignment`].
    pub index: usize,
    /// The conflicts it resolves (indexes into [`Repair::conflicts`]), at least one.
    pub conflicts: Vec<usize>,
}

/// The result of [`repair`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Repair {
    /// The alignment, sorted by kind, source, target and relation (indexes refer to it).
    pub alignment: Vec<Correspondence>,
    /// The correspondences kept (indexes, sorted).
    pub kept: Vec<usize>,
    /// The correspondences removed, sorted by index, each with the conflicts it resolves.
    pub removed: Vec<Removal>,
    /// The conflicts found.
    pub conflicts: Vec<Conflict>,
    /// `"greedy"` or `"exact"`: the repair returned.
    pub method: RepairMethod,
    /// Whether the removed correspondences have the smallest total weight of any repair
    /// (always true when nothing is removed).
    pub optimal: bool,
    /// The total weight removed: confidences in millionths.
    pub loss: u64,
    /// The classes the whole alignment makes unsatisfiable (and the ontologies alone do not).
    pub unsatisfiable: Vec<String>,
    /// The classes the ontologies alone make unsatisfiable, which no repair can change.
    pub preexisting: Vec<String>,
    /// Why the exact repair was not returned (method `Auto` only).
    pub reason: Option<String>,
    /// Reasoner updates performed.
    pub updates: u64,
}

impl Repair {
    /// The kept correspondences.
    pub fn kept_correspondences(&self) -> Vec<Correspondence> {
        self.kept
            .iter()
            .map(|&i| self.alignment[i].clone())
            .collect()
    }

    /// The removed correspondences.
    pub fn removed_correspondences(&self) -> Vec<Correspondence> {
        self.removed
            .iter()
            .map(|r| self.alignment[r.index].clone())
            .collect()
    }
}

/// The node IDs of a triple.
pub(crate) type TripleIds = (String, String, String);

/// Reasoning over the ontologies plus a subset of the alignment's triples.
struct Session {
    r0: Reasoner,
    preexisting: BTreeSet<String>,
    triples: Vec<TripleIds>,
    /// The correspondence of each removable triple (not asserted by the ontologies).
    owner: HashMap<TripleIds, usize>,
    removable: Vec<usize>,
    updates: u64,
    /// The number of updates after which the next one fails.
    max_updates: u64,
    /// Whether an update failed because of `max_updates`.
    exhausted: bool,
}

impl Session {
    /// The reasoner of the ontologies plus the triples of `keep`.
    fn state(&mut self, keep: &[usize]) -> Result<Reasoner> {
        let r0 = self.r0.clone();
        self.extend(&r0, keep)
    }

    /// The reasoner of `from`'s snapshot plus the triples of `add` (an incremental update).
    fn extend(&mut self, from: &Reasoner, add: &[usize]) -> Result<Reasoner> {
        if self.updates >= self.max_updates {
            self.exhausted = true;
            return Err(Error::LimitExceeded(format!(
                "the exact search exceeded max_updates ({})",
                self.max_updates
            )));
        }
        let mut g = from.snapshot().branch().draft();
        for &i in add {
            cancel::poll_by(8);
            let (s, p, o) = &self.triples[i];
            if !self.owner.contains_key(&self.triples[i]) {
                continue;
            }
            for n in [s, o] {
                if !g.has_node(n) {
                    g.add_node(n)?;
                }
            }
            g.add_parallel_edge(s, o, Some(p), 1, std::iter::empty::<(&str, crate::Value)>())?;
        }
        self.updates += 1;
        from.at(&g.commit("repair candidate"))
    }

    fn new_unsat(&self, r: &Reasoner) -> Vec<String> {
        r.unsatisfiable_classes()
            .into_iter()
            .filter(|c| !self.preexisting.contains(c))
            .collect()
    }

    /// The correspondences among the asserted premises of a derivation.
    fn premises(&self, e: &Explanation) -> BTreeSet<usize> {
        e.iter()
            .filter(|s| s.kind == ExplanationKind::Asserted && s.relation == "triple")
            .filter_map(|s| {
                let [a, b, c] = &s.fact[..] else { return None };
                self.owner.get(&(a.clone(), b.clone(), c.clone())).copied()
            })
            .collect()
    }

    /// A minimal conflict for an unsatisfiable class of `r`, whose triples are those of
    /// `kept`: the correspondences of a derivation, then dropped one at a time while the class
    /// stays unsatisfiable.
    fn conflict(&mut self, r: &Reasoner, class: &str) -> Result<Conflict> {
        let e = r
            .explain_unsatisfiable(class)?
            .ok_or_else(|| Error::Algorithm(format!("{class} has no derivation")))?;
        let mut set: Vec<usize> = self.premises(&e).into_iter().collect();
        if set.is_empty() {
            return Err(Error::Algorithm(format!(
                "{class} is unsatisfiable without the alignment"
            )));
        }
        let mut last = None;
        for i in set.clone() {
            if set.len() == 1 {
                break;
            }
            let trial: Vec<usize> = set.iter().copied().filter(|&x| x != i).collect();
            let rt = self.state(&trial)?;
            if rt.is_unsatisfiable(class) {
                set = trial;
                last = Some(rt);
            }
        }
        let rt = match last {
            Some(rt) => rt,
            None => self.state(&set)?,
        };
        let explanation = rt
            .explain_unsatisfiable(class)?
            .ok_or_else(|| Error::Algorithm(format!("{class} lost its derivation")))?;
        Ok(Conflict {
            class: class.to_string(),
            correspondences: set,
            explanation,
        })
    }
}

/// The minimum-weight hitting set of `conflicts` (sets of indexes): smallest total weight, then
/// fewest elements, then the smallest sorted list. `None` when the search exceeds its budget.
fn min_hitting_set(
    conflicts: &[Vec<usize>],
    weight: &[u64],
    nodes: &mut u64,
    max_nodes: u64,
) -> Option<Vec<usize>> {
    struct Search<'a> {
        conflicts: &'a [Vec<usize>],
        weight: &'a [u64],
        best: Option<(u64, usize, Vec<usize>)>,
        nodes: &'a mut u64,
        max_nodes: u64,
    }

    impl Search<'_> {
        /// A lower bound on the weight still needed: the minimum weights of pairwise disjoint
        /// unhit conflicts (`None` if an unhit conflict has no allowed element).
        fn bound(&self, unhit: &[&Vec<usize>], excluded: &BTreeSet<usize>) -> Option<u64> {
            let mut mins: Vec<(u64, &Vec<usize>)> = Vec::with_capacity(unhit.len());
            for c in unhit {
                let m = c
                    .iter()
                    .filter(|x| !excluded.contains(x))
                    .map(|&x| self.weight[x])
                    .min()?;
                mins.push((m, c));
            }
            mins.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            let mut used: BTreeSet<usize> = BTreeSet::new();
            let mut total = 0u64;
            for (m, c) in mins {
                if c.iter().all(|x| !used.contains(x)) {
                    total += m;
                    used.extend(c.iter().copied());
                }
            }
            Some(total)
        }

        fn go(
            &mut self,
            chosen: &mut Vec<usize>,
            excluded: &mut BTreeSet<usize>,
            total: u64,
        ) -> bool {
            *self.nodes += 1;
            if *self.nodes > self.max_nodes {
                return false;
            }
            cancel::poll_by(1 + self.conflicts.len());
            let unhit: Vec<&Vec<usize>> = self
                .conflicts
                .iter()
                .filter(|c| !c.iter().any(|x| chosen.contains(x)))
                .collect();
            if unhit.is_empty() {
                let mut set = chosen.clone();
                set.sort_unstable();
                let candidate = (total, set.len(), set);
                if self.best.as_ref().is_none_or(|b| candidate < *b) {
                    self.best = Some(candidate);
                }
                return true;
            }
            let Some(lb) = self.bound(&unhit, excluded) else {
                return true;
            };
            if self.best.as_ref().is_some_and(|b| total + lb > b.0) {
                return true;
            }
            let pick = unhit
                .iter()
                .min_by_key(|c| (c.iter().filter(|x| !excluded.contains(x)).count(), **c))
                .expect("an unhit conflict");
            let mut options: Vec<usize> = pick
                .iter()
                .copied()
                .filter(|x| !excluded.contains(x))
                .collect();
            options.sort_by_key(|&x| (self.weight[x], x));
            let mut added = Vec::new();
            let mut ok = true;
            for x in options {
                chosen.push(x);
                ok = self.go(chosen, excluded, total + self.weight[x]);
                chosen.pop();
                if !ok {
                    break;
                }
                // Later branches leave `x` out: they explore the sets without it.
                excluded.insert(x);
                added.push(x);
            }
            for x in added {
                excluded.remove(&x);
            }
            ok
        }
    }

    let mut s = Search {
        conflicts,
        weight,
        best: None,
        nodes,
        max_nodes,
    };
    let finished = s.go(&mut Vec::new(), &mut BTreeSet::new(), 0);
    if !finished {
        return None;
    }
    s.best.map(|b| b.2)
}

pub(crate) fn check_alignment(alignment: &[Correspondence]) -> Result<Vec<Correspondence>> {
    let mut sorted = alignment.to_vec();
    for c in &sorted {
        c.check()?;
    }
    sorted.sort_by(|x, y| x.key().cmp(&y.key()));
    let mut seen = BTreeSet::new();
    for c in &sorted {
        if !seen.insert(c.checked_triple(Vocabulary::Owl)) {
            return Err(Error::InvalidArgument(format!(
                "two correspondences state the same axiom ({c})"
            )));
        }
    }
    Ok(sorted)
}

/// Repairs `alignment` between `a` and `b`: the correspondences to remove so that no class
/// that `a` and `b` together leave satisfiable is unsatisfiable with the alignment, with the
/// smallest loss of confidence. Correspondences are read as OWL axioms
/// (`owl:equivalentClass`, `rdfs:subClassOf`, their property counterparts); a correspondence
/// whose axiom the ontologies already assert is never removed.
///
/// The two ontologies, merged as by [`super::integrate`], and the alignment's triples are
/// reasoned over together (the class-level rules of the [`Reasoner`] decide unsatisfiability). A
/// class that the ontologies alone leave satisfiable but the alignment makes unsatisfiable has a
/// derivation of `unsat` whose asserted premises include some correspondences: a **conflict**,
/// minimized by dropping its correspondences one at a time while the class stays unsatisfiable.
/// Every repair must remove at least one correspondence of every conflict.
///
/// * **Greedy** (in the style of ALCOMO and LogMap): correspondences are added in order of
///   decreasing confidence (ties by their order), each kept only if it makes no new class
///   unsatisfiable; the result is a maximal coherent subset.
/// * **Exact**: implicit hitting sets. A minimum-weight hitting set of the conflicts found so far
///   (branch and bound, weights are confidences in millionths) is removed and the rest reasoned
///   over; new unsatisfiable classes give new conflicts, which that hitting set misses, until
///   none is left. The result is a minimum-weight repair: every repair hits every conflict, so
///   it weighs at least as much. It runs when the conflicts involve at most `exact_limit`
///   correspondences and the search stays within `max_nodes` and `max_updates`; otherwise
///   [`RepairMethod::Auto`] returns the greedy repair with the reason.
///
/// `InvalidArgument` for confidences outside `[0, 1]`, ends that are not absolute IRIs, two
/// correspondences with the same axiom, or a parallel edge of a default graph that is no triple
/// ([`crate::rdf::RdfQuad::check`]); `LimitExceeded` when `method` is `Exact` and the exact search is
/// out of reach, or when reasoning exceeds its limits. The ontologies are the default graphs;
/// [`repair_on`] reads others.
pub fn repair(
    a: &Snapshot,
    b: &Snapshot,
    alignment: &[Correspondence],
    options: &RepairOptions,
) -> Result<Repair> {
    let default = Graphs::default();
    repair_on((a, &default), (b, &default), alignment, options)
}

/// [`repair`] for ontologies that are other graphs of their snapshots, each a graph or the union of
/// several. Both can be graphs of one snapshot, and then a blank node in both is one node. A graph
/// that a snapshot does not hold is empty.
pub fn repair_on(
    a: (&Snapshot, &Graphs),
    b: (&Snapshot, &Graphs),
    alignment: &[Correspondence],
    options: &RepairOptions,
) -> Result<Repair> {
    let alignment = check_alignment(alignment)?;
    let base = union(a, b)?;
    let datalog = options.datalog().with_policy(UpdatePolicy::Conservative);
    let r0 = Reasoner::build_with(&base, options.profile, datalog)?;
    let preexisting: BTreeSet<String> = r0.unsatisfiable_classes().into_iter().collect();
    let triples: Vec<TripleIds> = alignment
        .iter()
        .map(|c| c.checked_triple(Vocabulary::Owl))
        .collect();
    let mut owner = HashMap::new();
    let mut removable = Vec::new();
    let view = RdfView::new(&base)?;
    for (i, t) in triples.iter().enumerate() {
        if !r0.asserts(&view, t) {
            owner.insert(t.clone(), i);
            removable.push(i);
        }
    }
    let mut s = Session {
        r0,
        preexisting,
        triples,
        owner,
        removable,
        updates: 0,
        max_updates: u64::MAX,
        exhausted: false,
    };
    let all: Vec<usize> = (0..alignment.len()).collect();
    let full = s.state(&all)?;
    let unsatisfiable = s.new_unsat(&full);
    let weight: Vec<u64> = alignment.iter().map(Correspondence::weight).collect();
    let mut out = Repair {
        alignment,
        kept: all.clone(),
        removed: Vec::new(),
        conflicts: Vec::new(),
        method: RepairMethod::Exact,
        optimal: true,
        loss: 0,
        unsatisfiable: unsatisfiable.clone(),
        preexisting: s.preexisting.iter().cloned().collect(),
        reason: None,
        updates: 0,
    };
    if unsatisfiable.is_empty() {
        out.updates = s.updates;
        return Ok(out);
    }
    if options.method != RepairMethod::Greedy {
        s.max_updates = options.max_updates;
        let found = match exact(&mut s, &full, &unsatisfiable, &weight, options) {
            Err(Error::LimitExceeded(reason)) if s.exhausted => Err(reason),
            found => found?,
        };
        s.max_updates = u64::MAX;
        match found {
            Ok((removed, conflicts)) => {
                finish(
                    &mut out,
                    removed,
                    conflicts,
                    &weight,
                    true,
                    RepairMethod::Exact,
                );
                out.updates = s.updates;
                return Ok(out);
            }
            Err(reason) if options.method == RepairMethod::Exact => {
                return Err(Error::LimitExceeded(reason));
            }
            Err(reason) => out.reason = Some(reason),
        }
    }
    let (removed, conflicts) = greedy(&mut s, &weight)?;
    finish(
        &mut out,
        removed,
        conflicts,
        &weight,
        false,
        RepairMethod::Greedy,
    );
    out.updates = s.updates;
    Ok(out)
}

fn finish(
    out: &mut Repair,
    removed: Vec<usize>,
    conflicts: Vec<Conflict>,
    weight: &[u64],
    optimal: bool,
    method: RepairMethod,
) {
    let gone: BTreeSet<usize> = removed.iter().copied().collect();
    out.kept = (0..out.alignment.len())
        .filter(|i| !gone.contains(i))
        .collect();
    out.removed = gone
        .iter()
        .map(|&index| Removal {
            index,
            conflicts: conflicts
                .iter()
                .enumerate()
                .filter(|(_, c)| c.correspondences.contains(&index))
                .map(|(k, _)| k)
                .collect(),
        })
        .collect();
    out.loss = gone.iter().map(|&i| weight[i]).sum();
    out.conflicts = conflicts;
    out.optimal = optimal || out.removed.is_empty();
    out.method = method;
}

/// The exact repair: `Ok(Err(reason))` when it is out of reach.
#[allow(clippy::type_complexity)]
fn exact(
    s: &mut Session,
    full: &Reasoner,
    unsatisfiable: &[String],
    weight: &[u64],
    options: &RepairOptions,
) -> Result<std::result::Result<(Vec<usize>, Vec<Conflict>), String>> {
    let mut conflicts: Vec<Conflict> = Vec::new();
    for c in unsatisfiable {
        let k = s.conflict(full, c)?;
        if !conflicts
            .iter()
            .any(|x| x.correspondences == k.correspondences)
        {
            conflicts.push(k);
        }
    }
    let mut nodes = 0u64;
    loop {
        let involved: BTreeSet<usize> = conflicts
            .iter()
            .flat_map(|c| c.correspondences.iter().copied())
            .collect();
        if involved.len() > options.exact_limit {
            return Ok(Err(format!(
                "the conflicts involve {} correspondences, more than exact_limit ({})",
                involved.len(),
                options.exact_limit
            )));
        }
        let sets: Vec<Vec<usize>> = conflicts
            .iter()
            .map(|c| c.correspondences.clone())
            .collect();
        let Some(hitting) = min_hitting_set(&sets, weight, &mut nodes, options.max_nodes) else {
            return Ok(Err(format!(
                "the exact search exceeded max_nodes ({})",
                options.max_nodes
            )));
        };
        let gone: BTreeSet<usize> = hitting.iter().copied().collect();
        let keep: Vec<usize> = s
            .removable
            .iter()
            .copied()
            .filter(|i| !gone.contains(i))
            .collect();
        let r = s.state(&keep)?;
        let left = s.new_unsat(&r);
        if left.is_empty() {
            return Ok(Ok((hitting, conflicts)));
        }
        for c in &left {
            let k = s.conflict(&r, c)?;
            if !conflicts
                .iter()
                .any(|x| x.correspondences == k.correspondences)
            {
                conflicts.push(k);
            }
        }
    }
}

/// The greedy repair: correspondences in order of decreasing weight, each kept unless it makes
/// a new class unsatisfiable.
fn greedy(s: &mut Session, weight: &[u64]) -> Result<(Vec<usize>, Vec<Conflict>)> {
    let mut order = s.removable.clone();
    order.sort_by_key(|&i| (std::cmp::Reverse(weight[i]), i));
    let mut current = s.r0.clone();
    let mut removed = Vec::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    for i in order {
        let rt = s.extend(&current, &[i])?;
        let left = s.new_unsat(&rt);
        if left.is_empty() {
            current = rt;
            continue;
        }
        removed.push(i);
        // Every conflict of this class contains `i`: without it the class is satisfiable.
        conflicts.push(s.conflict(&rt, &left[0])?);
    }
    Ok((removed, conflicts))
}
