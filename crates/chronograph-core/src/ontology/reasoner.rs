//! The reasoner: a Datalog index of a profile's rules over the RDF view of a snapshot.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker};
use crate::datalog::compile::{compile_rules, compile_with_own};
use crate::datalog::{
    Comparison, Datalog, DatalogOptions, DatalogStats, Facts, Label, StepKind, Term,
};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::multi::record;
use crate::once::Once;
use crate::rdf::check::check_graphs;
use crate::rdf::mapping::edge_key;
use crate::rdf::{Graphs, RdfView};
use crate::spans::{Follow, QueryHistory, along};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::version::VersionId;

use super::repair::TripleIds;
use super::rules::{self, ASSERTED, LITERAL, RuleInfo};
use super::{OWL_NOTHING, Profile, is_iri};

/// The attribute that [`Reasoner::materialize`] puts on inferred triples (`true`), written as
/// the annotation `attr:inferred true`.
pub const INFERRED_ATTRIBUTE: &str = "inferred";

/// A violation of a rule whose conclusion is `false`: the ontology is inconsistent.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct Inconsistency {
    /// The rule (`"cax-dw"`, `"eq-diff1"`, `"cls-nothing2"`, ...).
    pub rule: String,
    /// The terms that violate it, as node IDs, in the order the rule table documents (for
    /// `cax-dw`: the individual and the two disjoint classes).
    pub terms: Vec<String>,
}

impl Inconsistency {
    /// The violation of `rule` by `terms`.
    pub fn new(rule: impl Into<String>, terms: Vec<String>) -> Self {
        Inconsistency {
            rule: rule.into(),
            terms,
        }
    }
}

/// What a reasoner derives, or a part of it (see [`EntailmentChanges`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Entailments {
    /// Entailed RDF triples, asserted ones included, sorted: see [`Reasoner::triples`].
    pub triples: Vec<(String, String, String)>,
    /// Sorted: see [`Reasoner::unsatisfiable_classes`].
    pub unsatisfiable_classes: Vec<String>,
    /// Sorted: see [`Reasoner::inconsistencies`].
    pub inconsistencies: Vec<Inconsistency>,
}

/// How many entailments a reasoner has (see [`Reasoner::counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntailmentCounts {
    /// Entailed RDF triples, asserted ones included ([`Reasoner::triples`]).
    pub triples: u64,
    /// Those that none of the graphs it reads asserts ([`Reasoner::inferred`]).
    pub inferred: u64,
    /// Named classes ([`Reasoner::classes`]).
    pub classes: u64,
    /// Unsatisfiable classes without `owl:Nothing` ([`Reasoner::unsatisfiable_classes`]).
    pub unsatisfiable_classes: u64,
    /// Violations ([`Reasoner::inconsistencies`]).
    pub inconsistencies: u64,
}

/// The entailments that appeared and disappeared between two versions of a reasoner (see
/// [`Reasoner::changes`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntailmentChanges {
    /// The version the changes lead to.
    pub version_id: VersionId,
    /// What the newer version entails and the older one does not.
    pub added: Entailments,
    /// What the older version entails and the newer one does not.
    pub removed: Entailments,
}

/// How the fact of an [`ExplanationStep`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ExplanationKind {
    /// A triple of the snapshot.
    Asserted,
    /// A fact of the rule set itself (`prp-ap`, `cls-thing`, `cls-nothing1`, `dt-type1`) or about
    /// the value of a literal.
    Axiom,
    /// Derived by a rule from the steps of its premises.
    Inferred,
}

impl ExplanationKind {
    /// `"asserted"`, `"axiom"` or `"inferred"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ExplanationKind::Asserted => "asserted",
            ExplanationKind::Axiom => "axiom",
            ExplanationKind::Inferred => "inferred",
        }
    }
}

/// One step of an [`Explanation`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExplanationStep {
    /// The relation: `"triple"` for a triple (asserted or entailed), otherwise one of the
    /// reasoner's own relations (`"ptype"`, `"unsat"`, `"lmember"`, ...; see the documentation
    /// of the rule sets) or one that the [rules of one's own](Reasoner::build_with_rules) define.
    pub relation: Cow<'static, str>,
    /// The fact: subject, predicate and object for a triple, node IDs otherwise.
    pub fact: Vec<String>,
    /// The rule that derived it (`None` for asserted triples). A [rule of one's
    /// own](Reasoner::build_with_rules) has the name that its text gives it, or its number:
    /// `"rule 2"` is the second clause.
    pub rule: Option<Cow<'static, str>>,
    /// How it holds.
    pub kind: ExplanationKind,
    /// The steps of the premises (indexes into the explanation), all later than this one: a fact
    /// that several steps use appears once, after the last of them.
    pub premises: Vec<usize>,
}

/// A derivation, the explained fact first, down to asserted triples and axioms.
pub type Explanation = Vec<ExplanationStep>;

/// The relation names that explanations use for what the programs of the profiles define. Rules of
/// one's own cannot define them.
pub(super) const RELATIONS: &[&str] = &[
    "triple",
    "inconsistent",
    "class",
    "ptype",
    "pval",
    "pall",
    "unsat",
    "psub",
    "pinv",
    "some",
    "vtype",
    "vnone",
    "rtype",
    "rnone",
    "lhead",
    "lcell",
    "lend",
    "lmember",
    "pairhead",
    "lafter",
    "lpair",
    "chainhead",
    "chain",
    "keymatch",
    "inthead",
    "inall",
    "literal",
    "illtyped",
    "datatype",
    "typed",
    "denotes",
    "about",
    "paired",
    "clash",
];

fn relation_name(name: &str) -> Cow<'static, str> {
    if name == "t" {
        return Cow::Borrowed("triple");
    }
    match RELATIONS.iter().find(|r| **r == name) {
        Some(r) => Cow::Borrowed(r),
        None => Cow::Owned(name.to_owned()),
    }
}

/// The names of the clauses of rules of one's own: what the text calls them, or their numbers.
/// `QuerySyntax` for a name that explanations use for something else.
fn own_names(labels: Vec<Label>) -> impl Iterator<Item = Result<Cow<'static, str>>> {
    labels.into_iter().enumerate().map(|(i, label)| {
        let Some((name, position)) = label else {
            return Ok(Cow::Owned(format!("rule {}", i + 1)));
        };
        let is_number = |n: &str| n.bytes().all(|b| b.is_ascii_digit());
        if name.is_empty()
            || rules::is_rule_name(&name)
            || name.strip_prefix("rule ").is_some_and(is_number)
        {
            return Err(Error::QuerySyntax {
                message: format!(
                    "a rule cannot have the name {name:?}: it is empty, the number of a rule or the \
                     name of a rule of a profile"
                ),
                position,
            });
        }
        Ok(Cow::Owned(name))
    })
}

struct Shared {
    profile: Profile,
    graphs: Graphs,
    /// The text of the rules beside those of the profile.
    own_rules: Option<String>,
    clause_rules: Vec<Cow<'static, str>>,
}

/// RDFS or OWL 2 RL/RDF reasoning over one version of a snapshot that holds RDF.
///
/// The reasoner is a [`Datalog`] index of the profile's rules ([`rule_table`](super::rule_table)
/// lists them) over the triples of the snapshot's default graph, or of the graphs that
/// [`Reasoner::build_on`] is given. So it follows versions like the other indexes:
/// [`Reasoner::at`] maintains the entailments incrementally from the commits' changes to these
/// graphs, under the conservative policy (insertions; deletions rebuild with the reason) or the
/// dynamic one (every change), and the result always equals a fresh reasoner on the target.
/// Cloning is `O(1)`.
///
/// Named classes are decided at the class level: a fresh instance of each named class `C` is
/// typed by the instance rules, so `C ⊑ D` holds when that instance is a member of `D`
/// ([`Reasoner::is_subclass`]) and `C` is unsatisfiable when the rules derive `false` for it
/// ([`Reasoner::unsatisfiable_classes`]). This is sound but, as OWL 2 RL itself for class
/// expressions, not complete. The value that an existential restriction requires is typed in the
/// same way, by the ranges and domains along subproperties and inverses.
#[derive(Clone)]
pub struct Reasoner {
    index: Datalog,
    shared: Arc<Shared>,
    /// Number of the facts `t` that are no RDF triples, once somebody has asked for the counts.
    pub(super) generalized: Arc<Once<u64>>,
}

impl fmt::Debug for Reasoner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reasoner")
            .field("profile", &self.shared.profile)
            .field("version_id", &self.version_id())
            .field("mode", &self.mode())
            .finish()
    }
}

pub(super) fn strings(t: &[Term]) -> Vec<String> {
    t.iter()
        .map(|x| match x {
            Term::Str(s) => s.to_string(),
            other => other.to_string(),
        })
        .collect()
}

fn triple_terms(s: &str, p: &str, o: &str) -> [Term; 3] {
    [Term::from(s), Term::from(p), Term::from(o)]
}

/// Whether `(s, p, o)` is an RDF triple: an IRI or blank node subject and an IRI predicate.
pub(crate) fn is_rdf(s: &str, p: &str) -> bool {
    !s.starts_with('"') && !s.starts_with("<<(") && is_iri(p)
}

/// Whether a fact `t(S, P, O)` with this subject and predicate is an RDF triple.
fn is_rdf_fact(fact: [&Term; 2]) -> bool {
    matches!(fact, [Term::Str(s), Term::Str(p)] if is_rdf(s, p))
}

/// The fact `t(S, P, O)` as an RDF triple, if it is one.
fn rdf_triple(fact: &[Term]) -> Option<TripleIds> {
    match fact {
        [Term::Str(s), Term::Str(p), Term::Str(o)] if is_rdf(s, p) => {
            Some((s.to_string(), p.to_string(), o.to_string()))
        }
        _ => None,
    }
}

/// The class of the fact `unsat(C)`, unless it is `owl:Nothing`.
fn unsatisfiable_class(fact: &[Term]) -> Option<String> {
    strings(fact).pop().filter(|c| c != OWL_NOTHING)
}

/// The violation that a fact of the relation `inconsistent` stands for: the rule and four terms,
/// unused ones empty.
fn inconsistency(fact: &[Term]) -> Inconsistency {
    let mut terms = strings(fact);
    let rule = terms.remove(0);
    terms.retain(|t| !t.is_empty());
    Inconsistency { rule, terms }
}

impl Reasoner {
    /// The entailments of `snapshot` (a directed multigraph holding RDF; `RequiresDirected` /
    /// `RequiresMultigraph` otherwise) under `profile`, with the default options (conservative
    /// policy). `InvalidArgument` if a parallel edge of the graph that it reads is no triple.
    pub fn build(snapshot: &Snapshot, profile: Profile) -> Result<Self> {
        Self::build_with(snapshot, profile, DatalogOptions::default())
    }

    /// [`Reasoner::build`] with explicit options (policy, limits). `LimitExceeded` when the
    /// entailments exceed `max_facts` facts or `max_work` work units.
    pub fn build_with(
        snapshot: &Snapshot,
        profile: Profile,
        options: DatalogOptions,
    ) -> Result<Self> {
        Self::build_on(snapshot, &Graphs::default(), profile, options)
    }

    /// The entailments of the graphs of `snapshot` that `graphs` selects, read as one RDF graph:
    /// for example those of an ontology in a named graph, or of an ontology and the data of
    /// another graph together. A graph that the snapshot does not hold is empty, and
    /// [`Reasoner::at`] follows what later versions put into it.
    ///
    /// ```
    /// use chronograph_core::datalog::DatalogOptions;
    /// use chronograph_core::ontology::{Profile, Reasoner};
    /// use chronograph_core::rdf::{self, Format, Graphs, ParseOptions};
    ///
    /// let kb = rdf::parse(r#"
    ///     PREFIX : <http://ex/>
    ///     PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    ///     <urn:onto> { :Cat rdfs:subClassOf :Animal . }
    ///     <urn:data> { :tom a :Cat . }
    /// "#, Format::TriG, &ParseOptions::default(), "")?;
    /// let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")])?;
    /// let r = Reasoner::build_on(&kb, &graphs, Profile::OwlRl, DatalogOptions::new())?;
    /// assert!(r.contains("http://ex/tom", rdf::RDF_TYPE, "http://ex/Animal"));
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn build_on(
        snapshot: &Snapshot,
        graphs: &Graphs,
        profile: Profile,
        options: DatalogOptions,
    ) -> Result<Self> {
        Self::build_rules(snapshot, graphs, profile, None, options)
    }

    /// [`Reasoner::build_on`] with rules of one's own beside those of the profile: `rules` is the
    /// text of [Datalog](mod@crate::datalog) clauses over the triples `t(S, P, O)` (node IDs), which
    /// take part in the same fixpoint. They read `t`, which holds every entailed triple, and
    /// `triple(S, P, O)`, which holds the asserted ones, and derive facts of `t` and of relations of
    /// their own. `@rule "name"` before a clause names it for [`Reasoner::explain`].
    ///
    /// `QuerySyntax`, with a position in `rules`, for a malformed or unsafe text, for a relation or
    /// a name that belongs to the rule sets, and for negation or an aggregate within a recursive
    /// cycle: over `t` in a rule that derives `t`. A fact `t(S, P, O)` whose values are not RDF terms
    /// does not hold, and a constant of `t` or `triple` that is none is an error too.
    ///
    /// ```
    /// use chronograph_core::datalog::DatalogOptions;
    /// use chronograph_core::ontology::{Profile, Reasoner};
    /// use chronograph_core::rdf::{self, Format, Graphs, ParseOptions};
    ///
    /// let kb = rdf::parse(r#"
    ///     PREFIX : <http://ex/>
    ///     :ann :parent :bob . :bob :brother :carl .
    /// "#, Format::Turtle, &ParseOptions::default(), "")?;
    /// let rules = r#"
    ///     @prefix ex: <http://ex/>.
    ///     @rule "uncle" t(X, ex:uncle, Z) :- t(X, ex:parent, Y), t(Y, ex:brother, Z).
    /// "#;
    /// let (graphs, options) = (Graphs::default(), DatalogOptions::new());
    /// let r = Reasoner::build_with_rules(&kb, &graphs, Profile::OwlRl, rules, options)?;
    /// let steps = r.explain("http://ex/ann", "http://ex/uncle", "http://ex/carl")?.unwrap();
    /// assert_eq!(steps[0].rule.as_deref(), Some("uncle"));
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn build_with_rules(
        snapshot: &Snapshot,
        graphs: &Graphs,
        profile: Profile,
        rules: &str,
        options: DatalogOptions,
    ) -> Result<Self> {
        Self::build_rules(snapshot, graphs, profile, Some(rules), options)
    }

    fn build_rules(
        snapshot: &Snapshot,
        graphs: &Graphs,
        profile: Profile,
        own: Option<&str>,
        options: DatalogOptions,
    ) -> Result<Self> {
        RdfView::new(snapshot)?;
        check_graphs(snapshot, graphs, None)?;
        let program = rules::program(profile, own.is_some());
        let mut clause_rules: Vec<_> = program.clause_rules.into_iter().map(Cow::from).collect();
        let compiled = match own {
            None => compile_rules(&program.text)?,
            Some(own) => {
                let (compiled, labels, names) = compile_with_own(&program.text, own, RELATIONS)?;
                for name in own_names(labels) {
                    clause_rules.push(name?);
                }
                clause_rules.extend(names.into_iter().map(Cow::from));
                compiled
            }
        };
        let index = Datalog::build_on(snapshot, graphs, compiled, options)?;
        Ok(Reasoner {
            index,
            shared: Arc::new(Shared {
                profile,
                graphs: graphs.clone(),
                own_rules: own.map(str::to_owned),
                clause_rules,
            }),
            generalized: Arc::default(),
        })
    }

    /// A reasoner with the graphs, profile, rules and options of this one, made anew on `snapshot`.
    pub(crate) fn build_like(&self, snapshot: &Snapshot) -> Result<Self> {
        let Shared {
            profile,
            graphs,
            own_rules,
            ..
        } = &*self.shared;
        let options = self.index.options();
        Self::build_rules(snapshot, graphs, *profile, own_rules.as_deref(), options)
    }

    /// The reasoner for `target`, a descendant of this version (or the same version), updated
    /// incrementally when the policy allows it and rebuilt otherwise (see [`Datalog::at`]).
    /// `UnrelatedLineage` / `NotDescendant` for other snapshots; this reasoner is unchanged.
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let index = self.index.at(target)?;
        check_graphs(target, &self.shared.graphs, Some(self.snapshot()))?;
        let next = Reasoner {
            index,
            shared: self.shared.clone(),
            generalized: Arc::default(),
        };
        // An update shares most of its facts with this version, a rebuild shares none.
        if let Some(before) = self.generalized.get()
            && next.mode() == UpdateMode::Incremental
        {
            let ticker = Ticker::new();
            let (mut gone, mut new) = (0, 0);
            let mut compared = self.compared(&next)?;
            compared.relation(self.triple_relation(), |dict, ids, is_new| {
                ticker.tick();
                if !is_rdf_fact([ids[0], ids[1]].map(|id| dict.term(id))) {
                    *if is_new { &mut new } else { &mut gone } += 1;
                }
            });
            next.generalized.get_or_init(|| before + new - gone);
        }
        Ok(next)
    }

    /// The same reasoner with another update policy for future [`Reasoner::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        Reasoner {
            index: self.index.with_policy(policy),
            shared: self.shared.clone(),
            generalized: self.generalized.clone(),
        }
    }

    /// The rule set.
    pub fn profile(&self) -> Profile {
        self.shared.profile
    }

    /// The graphs of the snapshot that it reads.
    pub fn graphs(&self) -> &Graphs {
        &self.shared.graphs
    }

    /// The text of the rules beside those of the profile (see [`Reasoner::build_with_rules`]).
    pub fn own_rules(&self) -> Option<&str> {
        self.shared.own_rules.as_deref()
    }

    /// The rules of the profile and their coverage.
    pub fn rules(&self) -> Vec<RuleInfo> {
        rules::rule_table(self.shared.profile)
    }

    /// The Datalog index that holds the entailments. The program of the OWL 2 RL profile uses
    /// functions for the values of literals that other programs do not have.
    pub fn datalog(&self) -> &Datalog {
        &self.index
    }

    /// The snapshot this reasoner describes.
    pub fn snapshot(&self) -> &Snapshot {
        self.index.snapshot()
    }

    /// Its version.
    pub fn version_id(&self) -> VersionId {
        self.index.version_id()
    }

    /// How this reasoner was produced: build, incremental update or rebuild.
    pub fn mode(&self) -> UpdateMode {
        self.index.mode()
    }

    /// The update policy of [`Reasoner::at`].
    pub fn policy(&self) -> UpdatePolicy {
        self.index.policy()
    }

    /// Work counters of the operation that produced this reasoner (see [`DatalogStats`]).
    pub fn stats(&self) -> &DatalogStats {
        self.index.stats()
    }

    /// Facts held: entailed triples (generalized ones included) and the reasoner's own
    /// relations.
    pub fn fact_count(&self) -> u64 {
        self.index.fact_count()
    }

    /// The numbers of entailments: of what [`Reasoner::triples`] and the other methods list, without
    /// the lists. The first call reads every entailed triple once. A reasoner that [`Reasoner::at`]
    /// then makes from this one by an update knows its numbers from what has changed.
    pub fn counts(&self) -> EntailmentCounts {
        let facts = |name: &str| self.index.count(name).unwrap_or(0) as u64;
        let generalized = self.generalized.get_or_init(|| {
            let triples = self.triple_facts();
            let ticker = Ticker::new();
            let mut n = 0;
            triples.scan(&[0, 1, 2], &[], |fact| {
                ticker.tick();
                n += u64::from(!is_rdf_fact([fact[0], fact[1]].map(|id| triples.term(id))));
                true
            });
            n
        });
        let triples = facts("t") - generalized;
        EntailmentCounts {
            triples,
            // Every asserted triple is entailed.
            inferred: triples - self.index.asserted_triples() as u64,
            classes: facts("class"),
            unsatisfiable_classes: facts("unsat") - u64::from(self.is_unsatisfiable(OWL_NOTHING)),
            inconsistencies: facts("inconsistent"),
        }
    }

    fn relation(&self, name: &str) -> Vec<Vec<Term>> {
        self.index.relation(name).unwrap_or_default()
    }

    /// Every entailed RDF triple (asserted ones included) as node IDs `(subject, predicate,
    /// object)`, sorted. Generalized triples that the rules use internally (literal subjects,
    /// non-IRI predicates) are not reported.
    pub fn triples(&self) -> Vec<(String, String, String)> {
        let facts = self.relation("t");
        let facts = facts.iter().inspect(|_| cancel::poll());
        facts.filter_map(|f| rdf_triple(f)).collect()
    }

    /// The entailed RDF triples that none of the graphs it reads asserts, sorted.
    pub fn inferred(&self) -> Vec<(String, String, String)> {
        let view = RdfView::new(self.snapshot()).expect("checked when built");
        let mut triples = self.triples();
        triples.retain(|t| {
            cancel::poll_by(4);
            !self.asserts(&view, t)
        });
        triples
    }

    /// Whether one of the graphs it reads asserts a triple, in a view of its snapshot.
    pub(crate) fn asserts(&self, view: &RdfView, (s, p, o): &TripleIds) -> bool {
        self.graphs().iter().any(|g| view.contains(s, p, o, g))
    }

    /// Whether the RDF triple `(s, p, o)` (node IDs) is entailed.
    pub fn contains(&self, s: &str, p: &str, o: &str) -> bool {
        is_rdf(s, p)
            && self
                .index
                .contains("t", &triple_terms(s, p, o))
                .unwrap_or(false)
    }

    /// The named classes (IRIs typed as classes or used in class axioms), sorted.
    pub fn classes(&self) -> Vec<String> {
        self.relation("class")
            .iter()
            .map(|f| strings(f).remove(0))
            .collect()
    }

    /// Whether `a ⊑ b` is entailed: `a` is a named class whose fresh instance is a member of
    /// `b` (so every class is a subclass of itself).
    pub fn is_subclass(&self, a: &str, b: &str) -> bool {
        self.index
            .contains("ptype", &[Term::from(a), Term::from(b)])
            .unwrap_or(false)
    }

    /// The named superclasses of a class (itself included), sorted; empty for a term that is
    /// not a named class.
    pub fn superclasses(&self, c: &str) -> Vec<String> {
        self.related_classes(c, &[0, 1])
    }

    /// The named subclasses of a class (itself included), sorted; empty for a term that is
    /// not a named class.
    pub fn subclasses(&self, c: &str) -> Vec<String> {
        self.related_classes(c, &[1, 0])
    }

    fn related_classes(&self, c: &str, order: &[usize]) -> Vec<String> {
        let facts = |name| self.index.facts(self.index.relation_id(name).unwrap());
        let classes = facts("class");
        let mut out = Vec::new();
        if let Some(id) = classes.id(c) {
            // Only the second column of ptype can be an anonymous class.
            let named = |id| {
                let mut found = false;
                classes.scan(&[0], &[id], |_| {
                    found = true;
                    false
                });
                found
            };
            if order[0] == 1 && !named(id) {
                return out;
            }
            facts("ptype").scan(order, &[id], |pair| {
                cancel::poll();
                if order[0] == 1 || named(pair[1]) {
                    out.push(classes.string(pair[1]).unwrap().to_string());
                }
                true
            });
            cancel::sort(&mut out);
        }
        out
    }

    /// The pairs `(a, b)` of named classes with `a ⊑ b`, `a != b`, sorted.
    pub fn subsumptions(&self) -> Vec<(String, String)> {
        let classes: BTreeSet<String> = self.classes().into_iter().collect();
        self.relation("ptype")
            .iter()
            .inspect(|_| cancel::poll())
            .map(|f| strings(f))
            .filter(|f| f[0] != f[1] && classes.contains(&f[1]))
            .map(|mut f| {
                let b = f.remove(1);
                (f.remove(0), b)
            })
            .collect()
    }

    /// The groups of at least two named classes that are subclasses of each other, each sorted,
    /// in the order of their first member.
    pub fn equivalent_classes(&self) -> Vec<Vec<String>> {
        // Subsumption between named classes is transitive (a class's fresh instance inherits
        // everything derived for the instances of its superclasses), so mutual subsumption is
        // an equivalence and each class's equivalents form its whole group.
        let pairs: BTreeSet<(String, String)> = self.subsumptions().into_iter().collect();
        let mut equivalents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (a, b) in &pairs {
            cancel::poll();
            if pairs.contains(&(b.clone(), a.clone())) {
                equivalents.entry(a).or_default().push(b);
            }
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut out = Vec::new();
        for (a, others) in equivalents {
            if seen.contains(a) {
                continue;
            }
            let mut group: Vec<&str> = std::iter::once(a).chain(others).collect();
            group.sort_unstable();
            seen.extend(group.iter().copied());
            out.push(group.into_iter().map(str::to_owned).collect());
        }
        out
    }

    /// The named classes that are unsatisfiable (no instance in any model), sorted, without
    /// `owl:Nothing`, which is empty by definition. Always empty for the RDFS profile, which cannot
    /// express it.
    pub fn unsatisfiable_classes(&self) -> Vec<String> {
        let facts = self.relation("unsat");
        facts
            .iter()
            .filter_map(|f| unsatisfiable_class(f))
            .collect()
    }

    /// Whether a named class is unsatisfiable: whether [`Reasoner::explain_unsatisfiable`] has a
    /// derivation for it. That holds for `owl:Nothing` too, which only the list
    /// [`Reasoner::unsatisfiable_classes`] leaves out. Always false for the RDFS profile.
    pub fn is_unsatisfiable(&self, c: &str) -> bool {
        self.index
            .contains("unsat", &[Term::from(c)])
            .unwrap_or(false)
    }

    /// The violations of rules that conclude `false` (members of `owl:Nothing`, disjointness,
    /// owl:sameAs against owl:differentFrom, ...), sorted. Empty when the snapshot is
    /// consistent (as far as the rules can tell) and always for the RDFS profile.
    pub fn inconsistencies(&self) -> Vec<Inconsistency> {
        let facts = self.relation("inconsistent");
        facts.iter().map(|f| inconsistency(f)).collect()
    }

    /// The entailments that appeared (`added`) and disappeared (`removed`) from this version to
    /// `other`: triples, unsatisfiable classes and inconsistencies, as the methods of these names
    /// list them. `other` must be a reasoner with the same profile and rules over the same graphs
    /// (`IndexMismatch` otherwise; policies and limits may differ) in the same lineage
    /// (`UnrelatedLineage`): any version, sibling or ancestor. The cost is that of
    /// [`Datalog::changes`]: it follows the changed facts between a version and one that
    /// [`Reasoner::at`] made from it.
    pub fn changes(&self, other: &Reasoner) -> Result<EntailmentChanges> {
        let mut compared = self.compared(other)?;
        let mut sides = [Entailments::default(), Entailments::default()];
        for relation in ["t", "unsat", "inconsistent"] {
            let Some(id) = self.index.relation_id(relation) else {
                continue;
            };
            compared.relation(id, |dict, ids, is_new| {
                let fact: Vec<Term> = ids.iter().map(|id| dict.term(*id).clone()).collect();
                let side = &mut sides[usize::from(is_new)];
                match relation {
                    "t" => side.triples.extend(rdf_triple(&fact)),
                    "unsat" => side
                        .unsatisfiable_classes
                        .extend(unsatisfiable_class(&fact)),
                    _ => side.inconsistencies.push(inconsistency(&fact)),
                }
            });
        }
        for side in &mut sides {
            cancel::sort(&mut side.triples);
            cancel::sort(&mut side.unsatisfiable_classes);
            cancel::sort(&mut side.inconsistencies);
        }
        let [removed, added] = sides;
        Ok(EntailmentChanges {
            version_id: other.version_id(),
            added,
            removed,
        })
    }

    /// One [`Reasoner::changes`] per target, each the previous version or a descendant,
    /// starting at this reasoner. An error identifies the failing target.
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<EntailmentChanges>> {
        crate::spans::timeline(self, versions, Self::at, Self::changes)
    }

    /// The entailed triples, generalized ones included: facts `(subject, predicate, object)`. The
    /// column orders (S, P, O) and (P, O, S) can be scanned: `cax-sco` and `rdfs9` join in both.
    pub(crate) fn triple_facts(&self) -> Facts<'_> {
        self.index.facts(self.triple_relation())
    }

    fn triple_relation(&self) -> usize {
        let id = self.index.relation_id("t");
        id.expect("every rule set derives triples")
    }

    /// The RDF triples that only one of this version and `other` entails, unsorted, with whether
    /// that is `other`. Errors as for [`Reasoner::changes`].
    pub(crate) fn changed_triples(&self, other: &Reasoner) -> Result<Vec<([Arc<str>; 3], bool)>> {
        let mut changed = Vec::new();
        self.compared(other)?
            .relation(self.triple_relation(), |dict, ids, is_new| {
                if let [Term::Str(s), Term::Str(p), Term::Str(o)] =
                    [ids[0], ids[1], ids[2]].map(|id| dict.term(id))
                    && is_rdf(s, p)
                {
                    changed.push(([s, p, o].map(Arc::clone), is_new));
                }
            });
        Ok(changed)
    }

    /// The comparison of the facts of two versions of this reasoner.
    fn compared<'a>(&'a self, other: &'a Reasoner) -> Result<Comparison<'a>> {
        self.index.compared(&other.index).map_err(|e| match e {
            Error::IndexMismatch(_) if self.own_rules() != other.own_rules() => {
                Error::IndexMismatch("the reasoners have different rules of one's own".into())
            }
            Error::IndexMismatch(_) => Error::IndexMismatch(
                "the reasoners have different profiles or read different graphs".into(),
            ),
            e => e,
        })
    }

    fn convert(&self, raw: Vec<crate::datalog::Step>) -> Explanation {
        // Asserted triples are `t` facts derived from the snapshot relation `triple`: one step. So
        // the steps of `triple` are left out, except those that another rule reads itself. What a
        // literal means does not depend on a triple, so what derives one that only holds a literal
        // is left out too. Premises come after the steps that read them.
        let rules = &self.shared.clause_rules;
        let mut read = vec![false; raw.len()];
        read[0] = true;
        for (i, s) in raw.iter().enumerate() {
            if let StepKind::Rule {
                clause, premises, ..
            } = &s.kind
                && read[i]
                && ![ASSERTED, LITERAL].contains(&&*rules[*clause])
            {
                premises.iter().for_each(|p| read[*p] = true);
            }
        }
        // An asserted triple that rules read as `t` and as `triple` is one step as well: that of
        // `triple`, which comes after all that read either.
        let twin = |i: usize| match &raw[i].kind {
            StepKind::Rule {
                clause, premises, ..
            } if rules[*clause] == ASSERTED => premises.first().copied().filter(|p| read[*p]),
            _ => None,
        };
        let mut keep = Vec::with_capacity(raw.len());
        let mut index = vec![usize::MAX; raw.len()];
        for i in (0..raw.len()).filter(|i| read[*i] && twin(*i).is_none()) {
            index[i] = keep.len();
            keep.push(i);
        }
        for i in 0..raw.len() {
            if let Some(p) = twin(i) {
                index[i] = index[p];
            }
        }
        keep.iter()
            .map(|&i| {
                let s = &raw[i];
                let (rule, kind, premises) = match &s.kind {
                    StepKind::Fact { clause } => (
                        Some(rules[*clause].clone()),
                        ExplanationKind::Axiom,
                        Vec::new(),
                    ),
                    StepKind::Rule { clause, .. } if rules[*clause] == ASSERTED => {
                        (None, ExplanationKind::Asserted, Vec::new())
                    }
                    StepKind::Rule { clause, .. } if rules[*clause] == LITERAL => {
                        (Some(LITERAL.into()), ExplanationKind::Axiom, Vec::new())
                    }
                    StepKind::Rule {
                        clause, premises, ..
                    } => (
                        Some(rules[*clause].clone()),
                        ExplanationKind::Inferred,
                        premises.iter().map(|p| index[*p]).collect(),
                    ),
                    _ => (None, ExplanationKind::Asserted, Vec::new()),
                };
                ExplanationStep {
                    relation: relation_name(&s.relation),
                    fact: strings(&s.tuple),
                    rule,
                    kind,
                    premises,
                }
            })
            .collect()
    }

    /// A derivation of the triple `(s, p, o)`, or `None` if it is not entailed: the triple
    /// first, then the steps of its premises, down to asserted triples and axioms. Each step
    /// names the rule of the specification that derives it.
    pub fn explain(&self, s: &str, p: &str, o: &str) -> Result<Option<Explanation>> {
        if !is_rdf(s, p) {
            return Ok(None);
        }
        self.explain_generalized(s, p, o)
    }

    pub(super) fn explain_generalized(
        &self,
        s: &str,
        p: &str,
        o: &str,
    ) -> Result<Option<Explanation>> {
        Ok(self
            .index
            .explain("t", &triple_terms(s, p, o))?
            .map(|raw| self.convert(raw)))
    }

    /// A derivation of the unsatisfiability of a named class (`None` if it is satisfiable or
    /// unknown): `unsat(C)` first, then the class-level facts and triples it rests on.
    pub fn explain_unsatisfiable(&self, c: &str) -> Result<Option<Explanation>> {
        if self.shared.profile == Profile::Rdfs {
            return Ok(None);
        }
        Ok(self
            .index
            .explain("unsat", &[Term::from(c)])?
            .map(|raw| self.convert(raw)))
    }

    /// A derivation of an inconsistency (`None` if it does not hold).
    pub fn explain_inconsistency(&self, i: &Inconsistency) -> Result<Option<Explanation>> {
        if self.shared.profile == Profile::Rdfs || i.terms.len() > 4 {
            return Ok(None);
        }
        let mut fact = vec![Term::from(i.rule.as_str())];
        fact.extend(i.terms.iter().map(|t| Term::from(t.as_str())));
        fact.resize(5, Term::from(""));
        Ok(self
            .index
            .explain("inconsistent", &fact)?
            .map(|raw| self.convert(raw)))
    }

    /// The snapshot with every [inferred](Reasoner::inferred) triple added to the graph the
    /// reasoner reads, as a parallel edge of weight 1 marked with the attribute `inferred: true`
    /// (the annotation `attr:inferred true` when serialized), committed as a child of this
    /// reasoner's version with `message`. Its diff from that version is exactly the inferred
    /// triples. `InvalidArgument` for a reasoner that reads several graphs, which needs
    /// [`Reasoner::materialize_into`].
    pub fn materialize(&self, message: &str) -> Result<Snapshot> {
        let mut graphs = self.graphs().iter();
        match (graphs.next(), graphs.next()) {
            (Some(graph), None) => self.materialize_into(graph, message),
            _ => Err(Error::InvalidArgument(
                "the reasoner reads several graphs, so the graph that gets the inferred triples \
                 must be given"
                    .into(),
            )),
        }
    }

    /// [`Reasoner::materialize`] into the named graph with node ID `graph`, or into the default
    /// graph (`None`). It may be any graph, also one that the reasoner does not read, and keeps
    /// the triples it has. `InvalidArgument` for a name that is no IRI and no blank node.
    pub fn materialize_into(&self, graph: Option<&str>, message: &str) -> Result<Snapshot> {
        Graphs::union([graph])?;
        let marked = Attrs::from([(INFERRED_ATTRIBUTE.into(), Value::Bool(true))]);
        let marked = record(1, Arc::new(marked));
        let inferred = self.inferred();
        // Millions of triples share a few predicates.
        let mut keys: HashMap<&str, Arc<str>> = HashMap::new();
        let edges = inferred.iter().map(|(s, p, o)| {
            cancel::poll();
            let key = keys.entry(p).or_insert_with(|| edge_key(p, graph).into());
            (s, o, key.clone(), marked.clone())
        });
        let edges: Vec<_> = edges.collect();
        let mut g = self.snapshot().branch();
        g.add_records(&edges)?;
        Ok(g.commit(message))
    }
}

/// Spans of entailed RDF triples (including assertions) from `since` or the root through
/// `snapshot` along its parent line. `None` matches any node ID in that position. `rules` are those
/// of [`Reasoner::build_with_rules`].
pub fn history(
    snapshot: &Snapshot,
    graphs: &Graphs,
    profile: Profile,
    rules: Option<&str>,
    options: DatalogOptions,
    pattern: (Option<&str>, Option<&str>, Option<&str>),
    since: Option<VersionId>,
) -> Result<QueryHistory<(String, String, String)>> {
    along(snapshot, since, |first| {
        Ok(Triples {
            reasoner: Reasoner::build_rules(first, graphs, profile, rules, options)?,
            pattern,
        })
    })
}

struct Triples<'a> {
    reasoner: Reasoner,
    pattern: (Option<&'a str>, Option<&'a str>, Option<&'a str>),
}

impl Triples<'_> {
    fn matching(&self, mut triples: Vec<TripleIds>) -> Vec<TripleIds> {
        let (subject, predicate, object) = self.pattern;
        triples.retain(|(s, p, o)| {
            cancel::poll();
            subject.is_none_or(|id| id == s)
                && predicate.is_none_or(|id| id == p)
                && object.is_none_or(|id| id == o)
        });
        triples
    }
}

impl Follow for Triples<'_> {
    type Row = TripleIds;
    type Key = TripleIds;

    fn key(row: &Self::Row) -> Self::Key {
        row.clone()
    }

    fn columns(&self) -> Vec<String> {
        vec!["subject".into(), "predicate".into(), "object".into()]
    }

    fn rows(&self) -> Vec<Self::Row> {
        self.matching(self.reasoner.triples())
    }

    fn at(&self, version: &Snapshot) -> Result<Self> {
        Ok(Self {
            reasoner: self.reasoner.at(version)?,
            pattern: self.pattern,
        })
    }

    fn changes(&self, next: &Self) -> Result<(Vec<TripleIds>, Vec<TripleIds>)> {
        let changes = self.reasoner.changes(&next.reasoner)?;
        let (added, removed) = (changes.added.triples, changes.removed.triples);
        Ok((self.matching(added), self.matching(removed)))
    }

    fn effort(&self) -> (UpdateMode, Option<&String>, u64) {
        let stats = self.reasoner.stats();
        (stats.mode, stats.reason.as_ref(), stats.work)
    }
}
