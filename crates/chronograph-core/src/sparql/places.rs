//! Where blank nodes occur in a graph that holds RDF, apart from nodes.

use std::collections::{BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use super::store::Source;
use crate::attrs::Attrs;
use crate::datalog::tree::Tree;
use crate::graph::{EdgeAttrBucket, NodeTrie};
use crate::pvec::PVec;
use crate::rdf::Term;
use crate::rdf::mapping::{mark_blanks, split_key};
use crate::symbols::Handle;

/// The occurrences of blank nodes that no adjacency list leads to: inside triple terms, which
/// are nodes of their own, and as names of graphs, which are parts of edge keys.
///
/// It describes one version of a graph, of which it shares the persistent storage, and moves to
/// another one of the same lineage by what the two do not share. The first move reads every node
/// ID and edge key; a later one costs what has changed since. An update leaves the index with the
/// state it makes (`GraphState::places`), where the next update finds it.
///
/// The keys begin with a hash of the label. Whether a place is one of this label is read from the
/// version that the index describes, which every method takes.
#[derive(Clone)]
pub(crate) struct Places {
    nodes: NodeTrie,
    edge_attrs: PVec<Option<EdgeAttrBucket>>,
    /// `[hash, node]`: the triple terms that contain a blank node.
    terms: Tree<()>,
    /// `[hash, subject, object]`: the edges with a triple in the graph that a blank node names.
    graphs: Tree<()>,
}

impl Default for Places {
    fn default() -> Places {
        Places {
            nodes: PVec::new(),
            edge_attrs: PVec::new(),
            terms: Tree::new(3),
            graphs: Tree::new(4),
        }
    }
}

impl Places {
    pub(crate) fn of(src: &Source) -> Places {
        let mut places = src.state.places.as_deref().cloned().unwrap_or_default();
        places.move_to(src);
        places
    }

    /// Whether a triple term contains the blank node `label`, or a graph is named so.
    pub(crate) fn contains(&self, src: &Source, label: &str) -> bool {
        let all = self.scan_terms(src, label, &mut |_| false);
        !(all && self.scan_edges(src, label, &mut |_| false))
    }

    /// The nodes that are triple terms with the blank node `label` in them.
    pub(crate) fn terms(&self, src: &Source, label: &str) -> Vec<Handle> {
        let mut found = Vec::new();
        self.scan_terms(src, label, &mut |h| {
            found.push(h);
            true
        });
        found
    }

    /// The edges (subject, object) with a triple in the graph `_:label`.
    pub(crate) fn edges(&self, src: &Source, label: &str) -> Vec<(Handle, Handle)> {
        let mut found = Vec::new();
        self.scan_edges(src, label, &mut |edge| {
            found.push(edge);
            true
        });
        found
    }

    /// The number of such occurrences.
    pub(crate) fn len(&self) -> usize {
        self.terms.len() + self.graphs.len()
    }

    /// Calls `f` with every such node until it returns `false`, and returns whether it never did.
    fn scan_terms(&self, src: &Source, label: &str, f: &mut dyn FnMut(Handle) -> bool) -> bool {
        self.terms.scan(&hash(label), &mut |key, ()| {
            !blanks_in(src.names.get(key[2])).contains(label) || f(key[2])
        })
    }

    /// Like [`Places::scan_terms`], for the edges in a graph.
    fn scan_edges(
        &self,
        src: &Source,
        label: &str,
        f: &mut dyn FnMut((Handle, Handle)) -> bool,
    ) -> bool {
        self.graphs.scan(&hash(label), &mut |key, ()| {
            let edge = (key[2], key[3]);
            let mut graphs = blank_graphs(src.state.edge_attr_map(edge));
            !graphs.any(|g| g == label) || f(edge)
        })
    }

    /// Makes this the index of `src`, a version of the same lineage.
    pub(crate) fn move_to(&mut self, src: &Source) {
        let terms = &mut self.terms;
        self.nodes.diff_with(&src.state.nodes, |h, before, after| {
            if before.is_some() != after.is_some() {
                for label in blanks_in(src.names.get(h as Handle)) {
                    note(terms, hash(&label), &[h as Handle], after.is_some());
                }
            }
        });
        let graphs = &mut self.graphs;
        let edge_attrs = &src.state.edge_attrs;
        self.edge_attrs.diff_with(edge_attrs, |s, before, after| {
            let slice = |b: Option<&Option<EdgeAttrBucket>>| b.and_then(Option::clone);
            let (before, after) = (slice(before), slice(after));
            each_change(before.as_deref(), after.as_deref(), |o, before, after| {
                let hashes = |r| -> BTreeSet<[u32; 2]> { blank_graphs(r).map(hash).collect() };
                let (before, after) = (hashes(before), hashes(after));
                for hash in before.symmetric_difference(&after) {
                    note(graphs, *hash, &[s as Handle, o], after.contains(hash));
                }
            });
        });
        self.nodes = src.state.nodes.clone();
        self.edge_attrs = src.state.edge_attrs.clone();
    }
}

fn hash(label: &str) -> [u32; 2] {
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    let hash = hasher.finish();
    [(hash >> 32) as u32, hash as u32]
}

/// Adds a place to the places of a hash, or removes it.
fn note(index: &mut Tree<()>, hash: [u32; 2], place: &[Handle], there: bool) {
    let key = [&hash[..], place].concat();
    if there {
        index.insert(&key, (), &mut 0);
    } else {
        index.remove(&key, &mut 0);
    }
}

/// The labels of the blank nodes in the triple term with the node ID `id`, if it is one.
fn blanks_in(id: &str) -> HashSet<Arc<str>> {
    let mut labels = HashSet::new();
    if id.starts_with("<<(")
        && let Ok(term) = Term::from_node_id(id)
    {
        mark_blanks(&term, &mut labels);
    }
    labels
}

/// The labels of the blank nodes that name graphs in the edge keys `records`.
fn blank_graphs(records: Option<&Arc<Attrs>>) -> impl Iterator<Item = &str> {
    let graphs = records.into_iter().flat_map(|r| r.keys());
    let graphs = graphs.filter_map(|key| split_key(key).1);
    graphs.filter_map(|g| g.strip_prefix("_:"))
}

type Entries<'a> = Option<&'a [(Handle, Arc<Attrs>)]>;

/// Calls `f(object, records before, records after)` for the edges whose records differ between two
/// buckets of one subject.
fn each_change<'a>(
    before: Entries<'a>,
    after: Entries<'a>,
    mut f: impl FnMut(Handle, Option<&'a Arc<Attrs>>, Option<&'a Arc<Attrs>>),
) {
    let mut before = before.unwrap_or_default().iter().peekable();
    let mut after = after.unwrap_or_default().iter().peekable();
    while let Some(o) = [before.peek(), after.peek()]
        .into_iter()
        .flatten()
        .map(|e| e.0)
        .min()
    {
        let a = before.next_if(|e| e.0 == o).map(|e| &e.1);
        let b = after.next_if(|e| e.0 == o).map(|e| &e.1);
        if !matches!((a, b), (Some(a), Some(b)) if Arc::ptr_eq(a, b)) {
            f(o, a, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, Snapshot};
    use crate::rdf::{Format, ParseOptions, load_into};
    use crate::sparql::{UpdateOptions, update};

    fn keys(index: &Tree<()>) -> Vec<Vec<u32>> {
        let mut keys = Vec::new();
        index.scan(&[], &mut |key, ()| {
            keys.push(key.to_vec());
            true
        });
        keys
    }

    fn load(g: &mut Graph, doc: &str) {
        load_into(g, doc, Format::NQuads, &ParseOptions::default()).unwrap();
    }

    fn run(g: &mut Graph, text: &str) {
        update(g, text, &UpdateOptions::default()).unwrap();
    }

    #[test]
    fn a_moved_index_equals_a_new_one() {
        // A linear congruential generator is good enough here.
        let mut seed = 7u64;
        let mut below = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        let terms = [
            "<urn:a>",
            "_:x",
            "<<( _:x <urn:p> <<( _:y <urn:p> _:x )>> )>>",
        ];
        let graphs = ["", "_:x", "_:y", "<urn:g>"];
        let mut versions: Vec<Snapshot> = Vec::new();
        let mut g = Graph::new_multi(true);
        let (mut last, mut changes) = ([Vec::new(), Vec::new()], 0);
        for step in 0..400 {
            versions.push(g.commit("version"));
            let s = &versions[step];
            let (nodes, edges) = (s.nodes(), s.parallel_edges().unwrap());
            match below(9) {
                0..=3 => {
                    let mut doc = String::new();
                    for _ in 0..1 + below(4) {
                        let (s, o, graph) = (below(2), below(3), graphs[below(4)]);
                        doc += &format!("{} <urn:p> {} {graph} .\n", terms[s], terms[o]);
                    }
                    load(&mut g, &doc);
                }
                4 if !nodes.is_empty() => g.remove_node(&nodes[below(nodes.len())]).unwrap(),
                5 if !edges.is_empty() => {
                    let e = &edges[below(edges.len())];
                    g.remove_parallel_edge(&e.u, &e.v, &e.key).unwrap();
                }
                6 => run(&mut g, "INSERT { ?s <urn:q> [] } WHERE { ?s <urn:p> ?o }"),
                7 => run(
                    &mut g,
                    "DELETE { GRAPH ?g { ?s ?p ?o } } INSERT { ?s ?p ?o }
                     WHERE { { SELECT * { GRAPH ?g { ?s ?p ?o } } LIMIT 2 } }",
                ),
                _ => g = versions[below(versions.len())].branch(),
            }
            let src = Source::of_graph(&g);
            let moved = Places::of(&src);
            let mut read = Places::default();
            read.move_to(&src);
            let read = [keys(&read.terms), keys(&read.graphs)];
            assert_eq!(
                [keys(&moved.terms), keys(&moved.graphs)],
                read,
                "step {step}"
            );
            changes += usize::from(read != last);
            last = read;
            if below(4) == 0 {
                g.state.places = Some(Arc::new(moved));
            }
        }
        assert!(changes > 200, "{changes}");
    }

    #[test]
    fn an_equal_hash_is_not_an_equal_label() {
        let mut g = Graph::new_multi(true);
        load(&mut g, "<urn:a> <urn:p> <<( _:x <urn:p> <urn:a> )>> _:g .");
        let src = Source::of_graph(&g);
        let mut places = Places::of(&src);
        // As if the hash of "other" were that of the labels.
        let edge = keys(&places.graphs)[0][2..].to_vec();
        note(&mut places.terms, hash("other"), &edge[1..], true);
        note(&mut places.graphs, hash("other"), &edge, true);
        assert!(!places.contains(&src, "other"));
        assert!(places.terms(&src, "other").is_empty() && places.edges(&src, "other").is_empty());
        for id in g.commit("").nodes().iter().filter(|n| n.starts_with("<<(")) {
            for label in blanks_in(id) {
                assert_eq!(places.terms(&src, &label), edge[1..]);
            }
        }
    }

    #[test]
    fn the_index_stays_with_the_versions() {
        let mut g = Graph::new_multi(true);
        load(&mut g, "_:r <urn:p> <<( _:x <urn:p> <urn:a> )>> _:g .");
        // Only what needs the index builds it.
        run(&mut g, "INSERT DATA { <urn:a> <urn:p> <urn:b> }");
        assert!(g.state.places.is_none());
        run(&mut g, "INSERT DATA { [] <urn:p> 1 }");
        let first = g.state.places.clone().unwrap();
        assert_eq!((first.terms.len(), first.graphs.len()), (1, 1));
        // The next one goes on from there, in a branch of a later version too.
        g.commit("one");
        g.set_node_attr("urn:a", "v", 1).unwrap();
        let mut branch = g.commit("two").branch();
        run(&mut branch, "INSERT DATA { [] <urn:p> 2 }");
        let second = branch.state.places.clone().unwrap();
        assert!(first.terms.ptr_eq(&second.terms) && first.graphs.ptr_eq(&second.graphs));
        // A request that fails leaves the one that was there.
        let failing = "INSERT DATA { [] <urn:p> 3 } ; CLEAR GRAPH <urn:none>";
        assert!(update(&mut branch, failing, &UpdateOptions::default()).is_err());
        assert!(Arc::ptr_eq(branch.state.places.as_ref().unwrap(), &second));
    }
}
