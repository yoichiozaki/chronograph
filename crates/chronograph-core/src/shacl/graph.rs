//! Shapes graphs before they are compiled, with what `owl:imports` adds to them.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use super::shapes::Triples;
use super::vocab::OWL_IMPORTS;
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::blank::{Labels, Origin, add_labels};
use crate::rdf::dataset::{labels_apart, relabel_id};
use crate::rdf::iri::check_absolute;
use crate::rdf::{self, Dataset, Format, Graphs, RdfView};

/// The node IDs of a triple.
type Ids = [Arc<str>; 3];

#[derive(Clone)]
enum Source {
    /// Graphs of a version, which is kept.
    Version(Snapshot, Graphs),
    Document(Arc<[Ids]>),
}

/// A shapes graph that is not compiled yet, and the graphs that it may import.
/// [`super::Shapes::compile`] makes [`super::Shapes`] of it. Cloning is `O(1)`.
///
/// Nothing is fetched: the objects of `owl:imports` triples are looked up in the graphs that
/// [`ShapesGraph::with_imports`] gives. What is found is joined, with what it imports in turn, each IRI
/// once. This graph has been read already, so it is not joined again if one of its imports names it. Its
/// IRIs are those of the named graphs that it is made of, the base of the document whose default graph it
/// is ([`ShapesGraph::from_document`]), and the IRI of which it says what that imports, if there is just
/// one that it does not import itself. An import can have imports of its own from
/// [`ShapesGraph::with_imports`]; they count for what it leads to and the graph that imports it does not
/// give.
///
/// A blank node belongs to its source. Those of an import are none of the graph that imports it and none
/// of the data, also if they have the same label: then they get another one. Only graphs of one version
/// of a snapshot share their blank nodes.
#[derive(Clone)]
pub struct ShapesGraph {
    source: Source,
    /// The IRI by which queries know the shapes graph.
    name: Arc<str>,
    /// The IRIs of the graphs that it is made of, as far as they are known without its triples.
    iris: Arc<[Arc<str>]>,
    imports: Arc<BTreeMap<String, ShapesGraph>>,
}

/// A shapes graph and all that it imports.
pub(super) struct Joined {
    pub(super) triples: Triples,
    /// The labels of the blank nodes of imports, which are none of the data.
    pub(super) foreign: Labels,
    /// The IRIs of imports that were not given, sorted.
    pub(super) missing: Arc<[Arc<str>]>,
}

impl fmt::Debug for ShapesGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShapesGraph")
            .field("name", &self.name)
            .field("imports", &self.imports.keys())
            .finish()
    }
}

impl ShapesGraph {
    fn new(source: Source, graphs: &Graphs) -> ShapesGraph {
        let mut names = graphs.iter();
        let name = match (names.next(), names.next()) {
            (Some(Some(iri)), None) if !iri.starts_with("_:") => Arc::from(iri),
            _ => Arc::from("urn:chronograph:shapes"),
        };
        let named = graphs.iter().flatten().filter(|g| !g.starts_with("_:"));
        ShapesGraph {
            source,
            name,
            iris: named.map(Arc::from).collect(),
            imports: Arc::default(),
        }
    }

    /// The shapes graph that `graphs` selects in a snapshot that holds RDF. The snapshot is kept, not
    /// copied.
    pub fn from_snapshot(snapshot: &Snapshot, graphs: &Graphs) -> Result<ShapesGraph> {
        RdfView::new(snapshot)?;
        let source = Source::Version(snapshot.clone(), graphs.clone());
        Ok(ShapesGraph::new(source, graphs))
    }

    /// The shapes graph that `graphs` selects in a dataset.
    pub fn from_dataset(dataset: &Dataset, graphs: &Graphs) -> ShapesGraph {
        ShapesGraph::from_document(dataset, graphs, None)
    }

    /// [`ShapesGraph::from_dataset`] for a document that was read with the base IRI `base`, which is the
    /// IRI of its default graph: an import that names it means this graph.
    pub fn from_document(dataset: &Dataset, graphs: &Graphs, base: Option<&str>) -> ShapesGraph {
        let quads = dataset.quads().iter();
        let quads =
            quads.filter(|q| graphs.contains(q.graph().map(rdf::Term::to_node_id).as_deref()));
        let triples = quads.map(|q| {
            [
                Arc::from(q.subject().to_node_id()),
                Arc::from(q.predicate().as_str()),
                Arc::from(q.object().to_node_id()),
            ]
        });
        let mut graph = ShapesGraph::new(Source::Document(triples.collect()), graphs);
        if let Some(base) = base.filter(|_| graphs.contains(None)) {
            let iri = base.split_once('#').map_or(base, |(iri, _)| iri);
            graph.iris = graph.iris.iter().cloned().chain([iri.into()]).collect();
        }
        graph
    }

    /// The default graph of a document (blank nodes keep the document's labels).
    pub fn parse(text: &str, format: Format, base: Option<&str>) -> Result<ShapesGraph> {
        let dataset = rdf::parse_dataset(text, format, base)?;
        let graphs = Graphs::default();
        Ok(ShapesGraph::from_document(&dataset, &graphs, base))
    }

    /// The same shapes graph with these ones to import, by IRI, instead of those that it had. Those
    /// that nothing imports are not used. `InvalidArgument` for a key that is not an absolute IRI.
    pub fn with_imports(
        &self,
        imports: impl IntoIterator<Item = (String, ShapesGraph)>,
    ) -> Result<ShapesGraph> {
        let imports: BTreeMap<String, ShapesGraph> = imports.into_iter().collect();
        for iri in imports.keys() {
            check_absolute(iri).map_err(|_| {
                Error::InvalidArgument(format!("the import {iri:?} is not an absolute IRI"))
            })?;
        }
        Ok(ShapesGraph {
            imports: Arc::new(imports),
            ..self.clone()
        })
    }

    pub(super) fn origin(&self) -> Option<Origin> {
        match &self.source {
            Source::Version(s, _) => Some(Origin::of(s)),
            Source::Document(_) => None,
        }
    }

    fn triples(&self) -> Result<Vec<Ids>> {
        match &self.source {
            Source::Document(triples) => Ok(triples.to_vec()),
            Source::Version(s, graphs) => {
                let mut quads = RdfView::new(s)?.quads();
                quads.retain(|q| graphs.contains(q.graph()));
                quads.iter().try_for_each(|q| q.check())?;
                let ids = quads.iter();
                let ids = ids.map(|q| [q.subject(), q.predicate(), q.object()].map(Arc::from));
                Ok(ids.collect())
            }
        }
    }

    fn same_version(&self, other: &ShapesGraph) -> bool {
        matches!((&self.source, &other.source),
            (Source::Version(a, _), Source::Version(b, _)) if a.same_version(b))
    }

    /// This graph and those that it imports, with their triples, breadth first; and the IRIs of
    /// imports that were not given.
    #[expect(clippy::type_complexity)]
    fn collect(&self) -> Result<(Vec<(&ShapesGraph, Vec<Ids>)>, BTreeSet<Arc<str>>)> {
        let mut found = Vec::new();
        // The IRIs of what is in `found` or in the queue.
        let mut known: BTreeSet<Arc<str>> = self.iris.iter().cloned().collect();
        let mut wanted: BTreeSet<Arc<str>> = BTreeSet::new();
        // Each with the graphs whose imports count for it, the outermost first.
        let mut queue = VecDeque::from([(self, vec![self])]);
        while let Some((graph, scopes)) = queue.pop_front() {
            let triples = graph.triples()?;
            let mut own: BTreeSet<&Arc<str>> = BTreeSet::new();
            let mut next: BTreeSet<Arc<str>> = BTreeSet::new();
            for [s, p, o] in &triples {
                cancel::poll();
                if &**p == OWL_IMPORTS {
                    own.insert(s);
                    if s != o && check_absolute(o).is_ok() {
                        next.insert(o.clone());
                    }
                }
            }
            if found.is_empty() {
                // (A document can repeat what others import. With several subjects nobody knows which
                // one it is, and to take a graph for read that was not would lose its shapes.)
                own.retain(|s| !next.contains(*s));
                if own.len() == 1 {
                    known.extend(own.into_iter().cloned());
                }
            }
            for iri in next {
                let given = scopes.iter().find_map(|g| g.imports.get(&*iri));
                if let Some(import) = given
                    && known.insert(iri.clone())
                {
                    let mut scopes = scopes.clone();
                    if !import.imports.is_empty() {
                        scopes.push(import);
                    }
                    queue.push_back((import, scopes));
                }
                wanted.insert(iri);
            }
            found.push((graph, triples));
        }
        wanted.retain(|iri| !known.contains(iri));
        Ok((found, wanted))
    }

    /// The triples of this graph and of all that it imports.
    pub(super) fn join(&self) -> Result<Joined> {
        /// A graph of a source, the labels of the source so far, and those that had to change.
        type Seen<'g> = (&'g ShapesGraph, Labels, HashMap<Arc<str>, Arc<str>>);
        let (mut parts, missing) = self.collect()?;
        let one = parts.len() == 1;
        // The source of this graph comes first, because it keeps its labels.
        parts.sort_by_key(|(graph, _)| !(std::ptr::eq(*graph, self) || graph.same_version(self)));
        let (mut taken, mut foreign) = (Labels::new(), Labels::new());
        let mut sources: Vec<Seen<'_>> = Vec::new();
        let mut all: Vec<Ids> = Vec::new();
        for (graph, mut triples) in parts {
            if one {
                all = triples;
                break;
            }
            let mut labels = Labels::new();
            for [s, _, o] in &triples {
                cancel::poll();
                add_labels(s, &mut labels);
                add_labels(o, &mut labels);
            }
            let same = sources.iter().position(|(g, ..)| g.same_version(graph));
            let at = same.unwrap_or_else(|| {
                sources.push((graph, Labels::new(), HashMap::new()));
                sources.len() - 1
            });
            let (_, seen, new) = &mut sources[at];
            let fresh: Labels = labels.difference(seen).cloned().collect();
            new.extend(labels_apart(&fresh, &taken));
            let named = fresh.iter().map(|l| new.get(l).unwrap_or(l).clone());
            let named: Labels = named.collect();
            if at > 0 {
                foreign.extend(named.iter().cloned());
            }
            taken.extend(named);
            seen.extend(fresh);
            if !new.is_empty() {
                for id in triples.iter_mut().flat_map(|[s, _, o]| [s, o]) {
                    cancel::poll();
                    if let Some(renamed) = relabel_id(id, new) {
                        *id = renamed.into();
                    }
                }
            }
            all.append(&mut triples);
        }
        Ok(Joined {
            triples: Triples::new(all, self.name.clone()),
            foreign,
            missing: missing.into_iter().collect(),
        })
    }
}
