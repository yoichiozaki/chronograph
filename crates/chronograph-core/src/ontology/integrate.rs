//! Integration of two ontologies through an alignment: the union of their triples plus the
//! correspondences with their provenance, a taxonomy view and a report.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::multi::record;
use crate::rdf::dataset::relabel_id;
use crate::rdf::mapping::{edge_key, standardize_apart};
use crate::rdf::{RdfQuad, RdfView};

use super::align::{Correspondence, Entities, Vocabulary, entities};
use super::reasoner::Reasoner;
use super::repair::{Repair, RepairOptions, TripleIds, check_alignment, repair};
use super::{OWL_NOTHING, OWL_THING};

/// The attribute keys of a correspondence's triple in an integrated snapshot: its confidence,
/// its matcher and the provenance given to [`integrate`]. Written as the annotations
/// `attr:confidence`, `attr:matcher` and `attr:provenance`.
pub const PROVENANCE_ATTRIBUTES: [&str; 3] = ["confidence", "matcher", "provenance"];

type Records = Vec<(Arc<str>, Arc<str>, Arc<str>, Value)>;

/// Adds parallel edges `(subject, object, key, record)` to a directed multigraph, creating the
/// nodes they need; keys already present between two nodes are left as they are.
fn add_records(g: &mut Graph, items: Records) -> Result<usize> {
    let mut nodes: BTreeSet<Arc<str>> = BTreeSet::new();
    for (s, o, _, _) in &items {
        cancel::poll();
        for n in [s, o] {
            if !g.has_node(n) {
                nodes.insert(n.clone());
            }
        }
    }
    let mut fresh: Records = Vec::with_capacity(items.len());
    let mut seen: HashSet<(Arc<str>, Arc<str>, Arc<str>)> = HashSet::with_capacity(items.len());
    for item in items {
        cancel::poll();
        let (s, o, k) = (&item.0, &item.1, &item.2);
        let exists = g.has_node(s)
            && g.has_node(o)
            && g.has_edge(s, o)
            && g.edge_attrs(s, o)?.contains_key(&**k);
        if !exists && seen.insert((s.clone(), o.clone(), k.clone())) {
            fresh.push(item);
        }
    }
    let added = fresh.len();
    g.unlocked(|g| {
        g.add_nodes(nodes.iter().map(|n| &**n))?;
        let mut pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
        let mut reweighed: BTreeSet<(&str, &str)> = BTreeSet::new();
        for (s, o, _, _) in &fresh {
            cancel::poll();
            if !g.has_edge(s, o) {
                pairs.insert((s, o));
            } else if g.weight(s, o)? != 1 {
                reweighed.insert((s, o));
            }
        }
        g.add_edges(pairs.iter().map(|(s, o)| (*s, *o, 1)))?;
        g.set_weights(reweighed.iter().map(|(s, o)| (*s, *o, 1)))?;
        g.set_edge_attrs(
            fresh
                .iter()
                .map(|(s, o, k, r)| (&**s, &**o, k.clone(), r.clone())),
        )
    })?;
    Ok(added)
}

/// The quads of `b` for the RDF merge with `a`, with new labels for the blank nodes of `b` that
/// have the label of another blank node of `a` (see [`standardize_apart`]).
fn quads_to_add(a: &Snapshot, b: &Snapshot) -> Result<Records> {
    RdfView::new(a)?;
    let labels = standardize_apart(a, b);
    records(b, |id| {
        let relabelled = (!labels.is_empty()).then(|| relabel_id(id, &labels));
        relabelled.flatten().map_or_else(|| id.into(), Arc::from)
    })
}

/// The quads of `s` with their nodes renamed.
fn records(s: &Snapshot, new: impl Fn(&str) -> Arc<str>) -> Result<Records> {
    let quads = RdfView::new(s)?.quads().into_iter();
    let quads = quads.map(|q| {
        cancel::poll();
        let key = edge_key(q.predicate(), q.graph().map(&new).as_deref());
        let rec = record(1, q.annotations().clone());
        (new(q.subject()), new(q.object()), key.into(), rec)
    });
    Ok(quads.collect())
}

/// The RDF merge of two snapshots that hold RDF: the quads of `a` and those of `b` (a quad in both
/// keeps the annotations of `a`). Blank nodes stay apart as [`integrate`] keeps them. The merge has
/// a lineage of its own, so that of `a` does not keep the IDs of `b` for work that only reads it.
pub(crate) fn union(a: &Snapshot, b: &Snapshot) -> Result<Snapshot> {
    let mut items = records(a, |id| id.into())?;
    items.extend(quads_to_add(a, b)?);
    let mut g = Graph::new_multi(true).draft();
    add_records(&mut g, items)?;
    Ok(g.commit("ontologies"))
}

/// Options of [`integrate`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct IntegrateOptions {
    /// Whether to [repair](super::repair) the alignment first (its OWL reading), so that it
    /// makes no class unsatisfiable.
    pub repair: bool,
    /// Options of the repair; its profile and its limits of reasoning are also those of the
    /// taxonomy and the report.
    pub repair_options: RepairOptions,
    /// How the correspondences are written.
    pub vocabulary: Vocabulary,
    /// The provenance recorded on every correspondence's triple.
    pub provenance: String,
    /// The commit message.
    pub message: String,
}

impl Default for IntegrateOptions {
    fn default() -> Self {
        IntegrateOptions {
            repair: true,
            repair_options: RepairOptions::default(),
            vocabulary: Vocabulary::Owl,
            provenance: "chronograph.ontology".into(),
            message: "integrate".into(),
        }
    }
}

impl IntegrateOptions {
    /// The defaults: repair, OWL 2 RL, OWL vocabulary, provenance `"chronograph.ontology"`,
    /// message `"integrate"`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Turns the repair on or off.
    pub fn with_repair(mut self, repair: bool) -> Self {
        self.repair = repair;
        self
    }

    /// Sets the options of the repair.
    pub fn with_repair_options(mut self, options: RepairOptions) -> Self {
        self.repair_options = options;
        self
    }

    /// Sets the vocabulary of the correspondences' triples.
    pub fn with_vocabulary(mut self, vocabulary: Vocabulary) -> Self {
        self.vocabulary = vocabulary;
        self
    }

    /// Sets the provenance.
    pub fn with_provenance(mut self, provenance: impl Into<String>) -> Self {
        self.provenance = provenance.into();
        self
    }

    /// Sets the commit message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }
}

/// Counts that describe an integration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IntegrationReport {
    /// Triples of the integrated snapshot.
    pub triples: usize,
    /// Named classes of the integrated ontology (`owl:Thing` and `owl:Nothing` excluded).
    pub classes: usize,
    /// Nodes of the taxonomy: groups of equivalent classes.
    pub groups: usize,
    /// Groups with classes of both ontologies.
    pub merged_groups: usize,
    /// Edges of the taxonomy (direct subsumptions between groups).
    pub taxonomy_edges: usize,
    /// Correspondences given.
    pub correspondences: usize,
    /// Correspondences removed by the repair.
    pub removed: usize,
    /// New triples written for correspondences: one each, except that a class and a property
    /// correspondence with the same evidence share a SKOS triple.
    pub written: usize,
    /// Correspondences whose triple an ontology already asserted.
    pub already_asserted: usize,
    /// Entailed subsumptions between a class of one ontology and a class of the other that are
    /// not equivalent: what the integration adds to each taxonomy.
    pub cross_subsumptions: usize,
    /// Unsatisfiable classes of the integrated ontology.
    pub unsatisfiable: Vec<String>,
    /// Inconsistencies of the integrated ontology.
    pub inconsistencies: usize,
}

/// The result of [`integrate`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Integration {
    /// The integrated ontology: a child of `a` with the triples of `b` and the correspondences
    /// (with their provenance as edge attributes), so `diff(a, snapshot)` is what integration
    /// added.
    pub snapshot: Snapshot,
    /// The taxonomy view: a simple directed graph (a new lineage) with one node per group of
    /// equivalent named classes (its smallest IRI; node attribute `members`, the sorted list of
    /// its classes, and `ontologies`, `["a"]`, `["b"]` or `["a", "b"]`: whose classes they are)
    /// and an edge of weight 1 from each group to each of its direct superclass groups (the
    /// transitive reduction).
    pub taxonomy: Snapshot,
    /// The repair, when one was requested.
    pub repair: Option<Repair>,
    /// The correspondences written (after the repair), sorted.
    pub correspondences: Vec<Correspondence>,
    /// Counts.
    pub report: IntegrationReport,
}

/// Integrates `b` into `a` through `alignment`: repairs the alignment (unless disabled), adds
/// the triples of `b` and of the correspondences to a branch of `a` (IRIs, and so namespaces,
/// are kept as they are), and records each correspondence's confidence, matcher and
/// provenance as attributes of its triple, which RDF serialization writes as RDF 1.2
/// annotations. The taxonomy and the report come from a reasoner over the result.
///
/// The ontologies are merged as RDF 1.1 Semantics defines it: a blank node of `b` is never one
/// of `a`, so its label gets a copy number if `a` uses it. Only the blank nodes that two
/// versions of one lineage have from their last common version are the same.
///
/// A triple holds the evidence of one correspondence. SKOS does not tell classes from
/// properties, so a pair of IRIs that denote both (punning) can have two correspondences with
/// the same SKOS triple: `InvalidArgument` if their confidences or matchers differ. Also
/// `InvalidArgument` for the alignments that [`repair`] rejects, and `LimitExceeded` when
/// reasoning exceeds the limits of the repair options.
pub fn integrate(
    a: &Snapshot,
    b: &Snapshot,
    alignment: &[Correspondence],
    options: &IntegrateOptions,
) -> Result<Integration> {
    let alignment = check_alignment(alignment)?;
    let view_a = RdfView::new(a)?;
    let view_b = RdfView::new(b)?;
    let asserted =
        |(s, p, o): &TripleIds| view_a.contains(s, p, o, None) || view_b.contains(s, p, o, None);
    // A triple records the evidence of one correspondence, so two may share it only if they
    // have the same evidence.
    let mut evidence: BTreeMap<TripleIds, &Correspondence> = BTreeMap::new();
    for c in &alignment {
        let t = c.triple(options.vocabulary);
        if asserted(&t) {
            continue;
        }
        let first = evidence.entry(t).or_insert(c);
        if (first.confidence, &first.matcher) != (c.confidence, &c.matcher) {
            return Err(Error::InvalidArgument(format!(
                "a class and a property correspondence with different evidence are the same \
                 triple in the vocabulary {:?} ({first} and {c}): keep one of them, or write \
                 them as OWL axioms",
                options.vocabulary.as_str()
            )));
        }
    }
    let repaired = if options.repair {
        Some(repair(a, b, &alignment, &options.repair_options)?)
    } else {
        None
    };
    let kept: Vec<Correspondence> = match &repaired {
        Some(r) => r.kept_correspondences(),
        None => alignment.clone(),
    };
    let mut items = quads_to_add(a, b)?;
    let mut already = 0usize;
    let mut written: BTreeSet<TripleIds> = BTreeSet::new();
    for c in &kept {
        let t = c.triple(options.vocabulary);
        if asserted(&t) {
            already += 1;
            continue;
        }
        if !written.insert(t.clone()) {
            continue;
        }
        let (s, p, o) = t;
        let attrs: Attrs = [
            (Arc::<str>::from("confidence"), Value::Float(c.confidence)),
            (Arc::from("matcher"), Value::Str(c.matcher.as_str().into())),
            (
                Arc::from("provenance"),
                Value::Str(options.provenance.as_str().into()),
            ),
        ]
        .into_iter()
        .collect();
        items.push((s.into(), o.into(), p.into(), record(1, Arc::new(attrs))));
    }
    let reasoning = &options.repair_options;
    // As a transaction: if the limits of reasoning are too tight, `a`'s lineage forgets the new IDs.
    let (snapshot, reasoner, taxonomy, mut report) = a.branch().transaction(|g| {
        add_records(g, items)?;
        let snapshot = g.commit(&options.message);
        let reasoner = Reasoner::build_with(&snapshot, reasoning.profile, reasoning.datalog())?;
        let (taxonomy, report) = taxonomy(&reasoner, a, b)?;
        Ok((snapshot, reasoner, taxonomy, report))
    })?;
    report.triples = snapshot.parallel_edge_count()?;
    report.correspondences = alignment.len();
    report.removed = repaired.as_ref().map_or(0, |r| r.removed.len());
    report.already_asserted = already;
    report.written = written.len();
    report.unsatisfiable = reasoner.unsatisfiable_classes();
    report.inconsistencies = reasoner.inconsistencies().len();
    Ok(Integration {
        snapshot,
        taxonomy,
        repair: repaired,
        correspondences: kept,
        report,
    })
}

/// Which of the two ontologies a class comes from: those that have it as a class, or, for a
/// class that only the reasoner recognizes as one, those whose default graph mentions it.
struct Sources {
    classes: [Entities; 2],
    views: [RdfView; 2],
}

impl Sources {
    fn new(a: &Snapshot, b: &Snapshot) -> Result<Sources> {
        Ok(Sources {
            classes: [entities(a)?.0, entities(b)?.0],
            views: [RdfView::new(a)?, RdfView::new(b)?],
        })
    }

    fn of(&self, class: &str) -> [bool; 2] {
        let listed = [0, 1].map(|i| self.classes[i].contains(class));
        if listed != [false; 2] {
            return listed;
        }
        [0, 1].map(|i| {
            let v = &self.views[i];
            let mentioned = |quads: Vec<RdfQuad>| quads.iter().any(|q| q.graph().is_none());
            mentioned(v.quads_with_subject(class)) || mentioned(v.quads_with_object(class))
        })
    }
}

/// The taxonomy view of a reasoner's classes and the counts that come with it.
fn taxonomy(r: &Reasoner, a: &Snapshot, b: &Snapshot) -> Result<(Snapshot, IntegrationReport)> {
    let sources = Sources::new(a, b)?;
    let classes: Vec<String> = r
        .classes()
        .into_iter()
        .filter(|c| c != OWL_THING && c != OWL_NOTHING)
        .collect();
    let known: BTreeSet<&str> = classes.iter().map(String::as_str).collect();
    let listed = known.iter().inspect(|_| cancel::poll_by(4));
    let source: BTreeMap<&str, [bool; 2]> = listed.map(|&c| (c, sources.of(c))).collect();
    // Groups of equivalent classes, by their smallest member.
    let mut group: BTreeMap<String, String> =
        classes.iter().map(|c| (c.clone(), c.clone())).collect();
    for members in r.equivalent_classes() {
        let members: Vec<String> = members
            .into_iter()
            .filter(|m| known.contains(m.as_str()))
            .collect();
        if let Some(root) = members.first() {
            for m in &members {
                group.insert(m.clone(), root.clone());
            }
        }
    }
    let mut supers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut cross = 0usize;
    for (x, y) in r.subsumptions() {
        cancel::poll();
        let (Some(gx), Some(gy)) = (group.get(&x), group.get(&y)) else {
            continue;
        };
        if gx == gy {
            continue;
        }
        supers.entry(gx.clone()).or_default().insert(gy.clone());
        let pair = [source[x.as_str()], source[y.as_str()]];
        if pair == [[true, false], [false, true]] || pair == [[false, true], [true, false]] {
            cross += 1;
        }
    }
    let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (c, root) in &group {
        members.entry(root.clone()).or_default().push(c.clone());
    }
    let mut t = Graph::directed().draft();
    let mut merged = 0usize;
    for (root, list) in &members {
        cancel::poll_by(4);
        let [in_a, in_b] = [0, 1].map(|i| list.iter().any(|c| source[c.as_str()][i]));
        merged += usize::from(in_a && in_b);
        let mut sides = Vec::new();
        if in_a {
            sides.push(Value::Str("a".into()));
        }
        if in_b {
            sides.push(Value::Str("b".into()));
        }
        t.add_node_with_attrs(
            root,
            [
                (
                    "members",
                    Value::List(list.iter().map(|m| Value::Str(m.as_str().into())).collect()),
                ),
                ("ontologies", Value::List(sides.into())),
            ],
        )?;
    }
    let mut edges = Vec::new();
    for (g, ups) in &supers {
        // Direct superclass groups: those that are not above another superclass group.
        for u in ups {
            let indirect = ups
                .iter()
                .inspect(|_| cancel::poll())
                .any(|v| v != u && supers.get(v).is_some_and(|s| s.contains(u)));
            if !indirect {
                edges.push((g.as_str(), u.as_str(), 1));
            }
        }
    }
    t.add_edges(edges.iter().copied())?;
    let report = IntegrationReport {
        classes: classes.len(),
        groups: members.len(),
        merged_groups: merged,
        taxonomy_edges: edges.len(),
        cross_subsumptions: cross,
        ..IntegrationReport::default()
    };
    Ok((t.commit("taxonomy"), report))
}
