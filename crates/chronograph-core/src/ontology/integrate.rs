//! Integration of two ontologies through an alignment: the union of their triples plus the
//! correspondences with their provenance, a taxonomy view and a report.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::multi::record;
use crate::rdf::blank::standardize_apart;
use crate::rdf::check::check_graphs;
use crate::rdf::dataset::relabel_id;
use crate::rdf::mapping::{edge_key, plain_record};
use crate::rdf::{Graphs, RdfQuad, RdfView};

use super::align::{Correspondence, Entities, Vocabulary, entities, language_term};
use super::reasoner::Reasoner;
use super::repair::{Repair, RepairOptions, TripleIds, check_alignment, repair_on};

/// The attribute keys of a correspondence's triple in an integrated snapshot: its confidence,
/// its matcher and the provenance given to [`integrate`]. Written as the annotations
/// `attr:confidence`, `attr:matcher` and `attr:provenance`.
pub const PROVENANCE_ATTRIBUTES: [&str; 3] = ["confidence", "matcher", "provenance"];

/// Triples as parallel edges: `(subject, object, key, record)`.
type Records = Vec<(Arc<str>, Arc<str>, Arc<str>, Value)>;

/// Which quads of a snapshot are read, and where they go.
#[derive(Clone, Copy)]
struct Part<'a> {
    /// The graphs of the ontology.
    graphs: &'a Graphs,
    /// The graph that gets their triples.
    into: Option<&'a str>,
    /// Whether the other graphs are read too. They keep their names.
    others: bool,
}

/// The quads of `b` for the RDF merge with `a`, with new labels for the blank nodes of `b` that
/// have the label of another blank node of `a` (see [`standardize_apart`]).
fn quads_to_add(a: &Snapshot, b: &Snapshot, part: Part<'_>) -> Result<Records> {
    RdfView::new(a)?;
    let labels = standardize_apart(a, b);
    records(b, part, |id| {
        let relabelled = (!labels.is_empty()).then(|| relabel_id(id, &labels));
        relabelled.flatten().map_or_else(|| id.into(), Arc::from)
    })
}

/// The quads of `s` with their nodes renamed; `InvalidArgument` if one of them is no RDF. If several
/// graphs have a triple, that of the first one, in the order of [`Graphs::iter`], comes first.
fn records(s: &Snapshot, part: Part<'_>, new: impl Fn(&str) -> Arc<str>) -> Result<Records> {
    let mut quads = RdfView::new(s)?.quads();
    quads.retain(|q| part.others || part.graphs.contains(q.graph()));
    let mut each = quads.iter().inspect(|_| cancel::poll());
    each.try_for_each(RdfQuad::check)?;
    let quads = quads.into_iter().map(|q| {
        cancel::poll();
        let key = match part.graphs.contains(q.graph()) {
            true => edge_key(q.predicate(), part.into),
            false => edge_key(q.predicate(), q.graph().map(&new).as_deref()),
        };
        let rec = match q.annotations().is_empty() {
            true => plain_record(),
            false => record(1, q.annotations().clone()),
        };
        (new(q.subject()), new(q.object()), key.into(), rec)
    });
    Ok(quads.collect())
}

/// The RDF merge of two ontologies, each in graphs of its snapshot, as the default graph of a new
/// snapshot (a triple in both keeps the annotations of `a`). Blank nodes have the labels that
/// [`integrate`] gives them. The merge has a lineage of its own, so that of `a` does not keep the IDs
/// of `b` for work that only reads it.
pub(crate) fn union(a: (&Snapshot, &Graphs), b: (&Snapshot, &Graphs)) -> Result<Snapshot> {
    let part = |graphs| Part {
        graphs,
        into: None,
        others: false,
    };
    let mut items = records(a.0, part(a.1), |id| id.into())?;
    items.extend(quads_to_add(a.0, b.0, part(b.1))?);
    let mut g = Graph::new_multi(true).draft();
    g.add_records(&items)?;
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
    /// The graphs of `a` that are the first ontology (the default graph).
    pub left_graphs: Graphs,
    /// The graphs of `b` that are the second ontology. `None` is its default graph, and then its
    /// named graphs are added as well, each to the graph with its name.
    pub right_graphs: Option<Graphs>,
    /// The graph that gets the integrated ontology (`Some(None)` for the default graph). `None` is
    /// the graph that `left_graphs` selects, if it is one.
    pub graph: Option<Option<String>>,
}

impl Default for IntegrateOptions {
    fn default() -> Self {
        IntegrateOptions {
            repair: true,
            repair_options: RepairOptions::default(),
            vocabulary: Vocabulary::Owl,
            provenance: "chronograph.ontology".into(),
            message: "integrate".into(),
            left_graphs: Graphs::default(),
            right_graphs: None,
            graph: None,
        }
    }
}

impl IntegrateOptions {
    /// The defaults: repair, OWL 2 RL, OWL vocabulary, provenance `"chronograph.ontology"`,
    /// message `"integrate"`, and default graphs.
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

    /// Sets the graphs of `a` that are the first ontology.
    pub fn with_left_graphs(mut self, graphs: Graphs) -> Self {
        self.left_graphs = graphs;
        self
    }

    /// Sets the graphs of `b` that are the second ontology. No other graph of `b` is read.
    pub fn with_right_graphs(mut self, graphs: Graphs) -> Self {
        self.right_graphs = Some(graphs);
        self
    }

    /// Sets the graph that gets the integrated ontology: the node ID of a named graph, or `None`
    /// for the default graph.
    pub fn with_graph(mut self, graph: Option<&str>) -> Self {
        self.graph = Some(graph.map(str::to_owned));
        self
    }

    /// The graph that gets the integrated ontology.
    fn target(&self) -> Result<Option<&str>> {
        if let Some(graph) = &self.graph {
            Graphs::union([graph.as_deref()])?;
            return Ok(graph.as_deref());
        }
        let mut graphs = self.left_graphs.iter();
        match (graphs.next(), graphs.next()) {
            (Some(graph), None) => Ok(graph),
            _ => Err(Error::InvalidArgument(
                "the first ontology is in several graphs, so the graph that gets the integrated \
                 ontology must be given"
                    .into(),
            )),
        }
    }
}

/// Counts that describe an integration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IntegrationReport {
    /// Triples of the integrated snapshot.
    pub triples: usize,
    /// Named classes of the integrated ontology (terms of RDF, RDFS, OWL and XSD excluded, such
    /// as `owl:Thing` and `rdfs:Resource`).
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
    /// Correspondences whose triple an ontology, or the graph that gets the result, already
    /// asserted.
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
    /// added. The integrated ontology is the graph that [`IntegrateOptions::graph`] tells.
    pub snapshot: Snapshot,
    /// The taxonomy view: a simple directed graph (a new lineage) with one node per group of
    /// equivalent named classes, without the terms of RDF, RDFS, OWL and XSD (its smallest IRI;
    /// node attribute `members`, the sorted list of its classes, and `ontologies`, `["a"]`,
    /// `["b"]` or `["a", "b"]`: whose classes they are, and `[]` if only what the graph of the
    /// result had before mentions them) and an edge of weight 1 from each group to
    /// each of its direct superclass groups (the transitive reduction).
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
/// of `a`, so its label gets a copy number if `a` uses it. Two versions of one lineage are one
/// ontology that was edited: they share the blank nodes of the last version that both contain
/// (what they merged included), wherever these occur now.
///
/// The options can select other graphs than the default graphs. All of the ontologies then goes
/// into one graph, [`IntegrateOptions::graph`], and the taxonomy and the report describe that graph.
/// It keeps the triples that it has, those that belong to neither ontology included, which a
/// repair does not read.
///
/// A triple holds the evidence of one correspondence. SKOS does not tell classes from
/// properties, so a pair of IRIs that denote both (punning) can have two correspondences with
/// the same SKOS triple: `InvalidArgument` if their confidences or matchers differ and the repair
/// removes neither. Also
/// `InvalidArgument` for the alignments that [`repair`](super::repair) rejects, for a parallel edge that is
/// read and no triple ([`RdfQuad::check`]), for several `left_graphs` without a graph for the result,
/// and `LimitExceeded` when
/// reasoning exceeds the limits of the repair options.
pub fn integrate(
    a: &Snapshot,
    b: &Snapshot,
    alignment: &[Correspondence],
    options: &IntegrateOptions,
) -> Result<Integration> {
    let alignment = check_alignment(alignment)?;
    let view_a = RdfView::new(a)?;
    RdfView::new(b)?;
    let target = options.target()?;
    let default = Graphs::default();
    let left = (a, &options.left_graphs);
    let right = (b, options.right_graphs.as_ref().unwrap_or(&default));
    // An edge of `a` that is no triple would stop the reasoner too, but only after the commit.
    let read = Graphs::union(left.1.iter().chain([target]))?;
    check_graphs(a, &read, None)?;
    let part = |graphs, others| Part {
        graphs,
        into: target,
        others,
    };
    let mut items = Records::new();
    if left.1.iter().any(|graph| graph != target) {
        items = records(a, part(left.1, false), |id| id.into())?;
    }
    let others = options.right_graphs.is_none();
    items.extend(quads_to_add(a, b, part(right.1, others))?);
    let added = added_triples(&items, &alignment, options.vocabulary, target);
    let asserted = |t: &TripleIds| {
        let (s, p, o) = t;
        added.contains(t) || view_a.contains(s, p, o, target)
    };
    let repaired = if options.repair {
        Some(repair_on(left, right, &alignment, &options.repair_options)?)
    } else {
        None
    };
    let kept: Vec<Correspondence> = match &repaired {
        Some(r) => r.kept_correspondences(),
        None => alignment.clone(),
    };
    let mut already = 0usize;
    // A triple records the evidence of one correspondence, so two may share it only if they
    // have the same evidence.
    let mut written: BTreeMap<TripleIds, &Correspondence> = BTreeMap::new();
    for c in &kept {
        let t = c.checked_triple(options.vocabulary);
        if asserted(&t) {
            already += 1;
            continue;
        }
        if let Some(first) = written.get(&t) {
            if (first.confidence, &first.matcher) != (c.confidence, &c.matcher) {
                return Err(Error::InvalidArgument(format!(
                    "a class and a property correspondence with different evidence are the same \
                     triple in the vocabulary {:?} ({first} and {c}): keep one of them, or \
                     write them as OWL axioms",
                    options.vocabulary.as_str()
                )));
            }
            continue;
        }
        written.insert(t.clone(), c);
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
        let key = edge_key(&p, target).into();
        items.push((s.into(), o.into(), key, record(1, Arc::new(attrs))));
    }
    let reasoning = &options.repair_options;
    // As a transaction: if the limits of reasoning are too tight, `a`'s lineage forgets the new IDs.
    let (snapshot, reasoner, taxonomy, mut report) = a.branch().transaction(|g| {
        g.add_records(&items)?;
        let snapshot = g.commit(&options.message);
        let graph = Graphs::union([target])?;
        let limits = reasoning.datalog();
        let reasoner = Reasoner::build_on(&snapshot, &graph, reasoning.profile, limits)?;
        let (taxonomy, report) = taxonomy(&reasoner, left, right, &kept)?;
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

/// The triples of correspondences that are among the edges `items` of the graph `target`.
fn added_triples(
    items: &Records,
    alignment: &[Correspondence],
    vocabulary: Vocabulary,
    target: Option<&str>,
) -> BTreeSet<TripleIds> {
    let wanted: BTreeSet<TripleIds> = alignment
        .iter()
        .map(|c| c.checked_triple(vocabulary))
        .collect();
    let keys: BTreeMap<String, &str> = wanted
        .iter()
        .map(|(_, p, _)| (edge_key(p, target), p.as_str()))
        .collect();
    let mut found = BTreeSet::new();
    for (s, o, key, _) in items {
        cancel::poll();
        if let Some(p) = keys.get(&**key) {
            let t = (s.to_string(), p.to_string(), o.to_string());
            if wanted.contains(&t) {
                found.insert(t);
            }
        }
    }
    found
}

/// Which of the two ontologies a class comes from: those that have it as a class, or, for a
/// class that only the reasoner recognizes as one, those whose graphs mention it. A class
/// that neither mentions comes from the side that a correspondence names it on.
struct Sources<'a> {
    classes: [Entities; 2],
    views: [(RdfView, &'a Graphs); 2],
    ends: [BTreeSet<&'a str>; 2],
}

impl<'a> Sources<'a> {
    fn new(
        a: (&Snapshot, &'a Graphs),
        b: (&Snapshot, &'a Graphs),
        written: &'a [Correspondence],
    ) -> Result<Sources<'a>> {
        Ok(Sources {
            classes: [entities(a.0, a.1)?.0, entities(b.0, b.1)?.0],
            views: [(RdfView::new(a.0)?, a.1), (RdfView::new(b.0)?, b.1)],
            ends: [
                written.iter().map(|c| c.source.as_str()).collect(),
                written.iter().map(|c| c.target.as_str()).collect(),
            ],
        })
    }

    fn of(&self, class: &str) -> [bool; 2] {
        let listed = [0, 1].map(|i| self.classes[i].contains(class));
        if listed != [false; 2] {
            return listed;
        }
        let mentioned = [0, 1].map(|i| {
            let (v, graphs) = &self.views[i];
            let any = |quads: &[RdfQuad]| quads.iter().any(|q| graphs.contains(q.graph()));
            any(&v.quads_with_subject(class))
                || any(&v.quads_with_object(class))
                || any(v.quads_with_predicate(class))
        });
        if mentioned != [false; 2] {
            return mentioned;
        }
        [0, 1].map(|i| self.ends[i].contains(class))
    }
}

/// Groups of equivalent classes, by their smallest member.
fn class_groups(r: &Reasoner, source: &BTreeMap<String, [bool; 2]>) -> BTreeMap<String, String> {
    let mut group: BTreeMap<String, String> =
        source.keys().map(|c| (c.clone(), c.clone())).collect();
    for members in r.equivalent_classes() {
        let members: Vec<String> = members
            .into_iter()
            .filter(|m| source.contains_key(m))
            .collect();
        if let Some(root) = members.first() {
            for m in &members {
                group.insert(m.clone(), root.clone());
            }
        }
    }
    group
}

type Supers = BTreeMap<String, BTreeSet<String>>;

/// Count cross-ontology pairs of classes before coalescing pairs of groups.
fn group_subsumptions(
    r: &Reasoner,
    group: &BTreeMap<String, String>,
    source: &BTreeMap<String, [bool; 2]>,
) -> (Supers, usize) {
    let mut supers = Supers::new();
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
    (supers, cross)
}

fn direct_superclasses(supers: &Supers) -> Vec<(&str, &str, u64)> {
    let mut edges = Vec::new();
    for (g, ups) in supers {
        // A strict superclass has fewer ancestors. Visit the closest groups first,
        // then emit the uncovered ones in the original IRI order.
        let mut ordered: Vec<_> = ups
            .iter()
            .inspect(|_| cancel::poll())
            .filter_map(|u| supers.get(u).map(|above| (u, above)))
            .collect();
        cancel::sort_by(&mut ordered, |a, b| b.1.len().cmp(&a.1.len()));
        let mut covered = BTreeSet::new();
        for (u, above) in ordered {
            cancel::poll();
            if !covered.contains(u) {
                covered.extend(above.iter().inspect(|_| cancel::poll()));
            }
        }
        for u in ups {
            cancel::poll();
            if !covered.contains(u) {
                edges.push((g.as_str(), u.as_str(), 1));
            }
        }
    }
    edges
}

#[derive(Default)]
struct Group {
    members: Vec<String>,
    sides: [bool; 2],
}

fn taxonomy_counts(
    r: &Reasoner,
    sources: &Sources<'_>,
) -> (BTreeMap<String, Group>, Supers, IntegrationReport) {
    let source: BTreeMap<_, _> = r
        .classes()
        .into_iter()
        .filter(|c| !language_term(c))
        .inspect(|_| cancel::poll_by(4))
        .map(|c| {
            let sides = sources.of(&c);
            (c, sides)
        })
        .collect();
    let group = class_groups(r, &source);
    let (supers, cross) = group_subsumptions(r, &group, &source);
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for (c, root) in group {
        cancel::poll();
        let g = groups.entry(root).or_default();
        let [a, b] = source[&c];
        g.sides[0] |= a;
        g.sides[1] |= b;
        g.members.push(c);
    }
    let report = IntegrationReport {
        classes: source.len(),
        groups: groups.len(),
        merged_groups: groups.values().filter(|g| g.sides == [true, true]).count(),
        cross_subsumptions: cross,
        ..IntegrationReport::default()
    };
    (groups, supers, report)
}

/// The taxonomy view of a reasoner's classes and the counts that come with it.
fn taxonomy(
    r: &Reasoner,
    a: (&Snapshot, &Graphs),
    b: (&Snapshot, &Graphs),
    written: &[Correspondence],
) -> Result<(Snapshot, IntegrationReport)> {
    let sources = Sources::new(a, b, written)?;
    let (groups, supers, mut report) = taxonomy_counts(r, &sources);
    let mut t = Graph::directed().draft();
    for (root, group) in &groups {
        cancel::poll_by(4);
        let [in_a, in_b] = group.sides;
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
                    Value::List(
                        group
                            .members
                            .iter()
                            .map(|m| Value::Str(m.as_str().into()))
                            .collect(),
                    ),
                ),
                ("ontologies", Value::List(sides.into())),
            ],
        )?;
    }
    let edges = direct_superclasses(&supers);
    t.add_edges(edges.iter().copied())?;
    report.taxonomy_edges = edges.len();
    Ok((t.commit("taxonomy"), report))
}
