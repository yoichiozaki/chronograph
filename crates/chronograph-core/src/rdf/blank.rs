//! Which blank nodes of two sources are the same one.
//!
//! The label of a blank node belongs to one document. The labels of a parsed document follow from its
//! content ([`super::dataset::stable_labels`]), so equal ones say that two blank nodes are described
//! alike, not that they are one. A lineage is one dataset that its commits edit. Its versions share
//! blank nodes: those that a version has which both of them contain, where the last such version counts
//! ([`best_common`], several after some merges). A blank node that only one side has got since then is
//! none of the other side, whatever its label is.
//!
//! What matters is that the common version has the label, not where. A blank node can lose every triple
//! that it had, move from a triple into a triple term, or name a graph whose triples are all new, and it
//! is still the same one.
//!
//! Whatever brings two sources together asks here: [`standardize_apart`] for the merge of two
//! ontologies, [`Origin::shared_with`] for a shapes graph and the data that it is compared with. (An
//! update and [`super::append_into`] know which of their blank nodes are new.)

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Weak};

use super::dataset::{for_each_blank_in_id, labels_apart};
use super::mapping::split_key;
use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::{
    Lineage, VersionMeta, best_common, contained, descendant_path, paths_between,
};

/// Labels of blank nodes.
pub(crate) type Labels = BTreeSet<Arc<str>>;

/// The version that something was read from: its history, without its content.
#[derive(Clone)]
pub(crate) struct Origin {
    lineage: Weak<Lineage>,
    version: Arc<VersionMeta>,
}

/// The blank nodes that two versions share.
pub(crate) enum Shared {
    /// All whose label both versions have: one of them contains the other.
    All,
    /// Those with these labels.
    Only(Labels),
}

#[cfg(test)]
impl Shared {
    /// Whether the blank nodes that both versions have with this label are one.
    pub(crate) fn has(&self, label: &str) -> bool {
        match self {
            Shared::All => true,
            Shared::Only(labels) => labels.contains(label),
        }
    }
}

impl Origin {
    pub(crate) fn of(s: &Snapshot) -> Origin {
        Origin {
            lineage: Arc::downgrade(&s.inner.lineage),
            version: s.inner.meta.clone(),
        }
    }

    /// The blank nodes that this version shares with `s`. If no version is known that both contain,
    /// there are none; that is so between a version and what came after
    /// [`Snapshot::without_history`], except for the version that was cut itself.
    ///
    /// The cost is that of finding the common version, and of reading `s` if neither contains the
    /// other.
    pub(crate) fn shared_with(&self, s: &Snapshot) -> Shared {
        if !std::ptr::eq(self.lineage.as_ptr(), Arc::as_ptr(&s.inner.lineage)) {
            return Shared::Only(Labels::new());
        }
        let (one, other) = (&self.version, &s.inner.meta);
        let leads = |from: &VersionMeta, to: &VersionMeta| {
            contained(to, from.id()).is_some() || descendant_path(from, to).is_some()
        };
        if leads(one, other) || leads(other, one) {
            return Shared::All;
        }
        let common = best_common(&[one], other).into_iter();
        Shared::Only(common.flat_map(|version| labels_of(version, s)).collect())
    }
}

/// New labels for the blank nodes of `b` that must not become blank nodes of `a` when the
/// quads of `b` are added to `a` (the RDF merge): those that have the label of one of `a` and that the
/// two versions do not share.
pub(crate) fn standardize_apart(a: &Snapshot, b: &Snapshot) -> HashMap<Arc<str>, Arc<str>> {
    let Shared::Only(shared) = Origin::of(a).shared_with(b) else {
        return HashMap::new();
    };
    let (kept, new): (Labels, Labels) = labels(b).into_iter().partition(|l| shared.contains(l));
    if new.is_empty() {
        return HashMap::new();
    }
    let mut taken = labels(a);
    taken.extend(kept);
    labels_apart(&new, &taken)
}

/// The labels of the blank nodes of a snapshot that holds RDF: nodes, parts of triple terms and names
/// of graphs.
fn labels(s: &Snapshot) -> Labels {
    labels_where(s, |_| true, |_| true)
}

/// A parallel edge: its nodes and its key.
type Edge = ((Handle, Handle), Arc<str>);

/// [`labels`] of the nodes and the parallel edges for which `node` and `edge` hold.
fn labels_where(
    s: &Snapshot,
    node: impl Fn(Handle) -> bool,
    edge: impl Fn(&Edge) -> bool,
) -> Labels {
    let (state, names) = (s.state(), s.names());
    let mut labels = Labels::new();
    state.nodes.for_each(|h, _| {
        let h = h as Handle;
        let id = names.get(h);
        if (id.starts_with("_:") || id.starts_with("<<(")) && node(h) {
            add_labels(id, &mut labels);
        }
    });
    state.edge_attrs.for_each(|u, bucket| {
        for (v, records) in bucket.iter().flat_map(|b| b.iter()) {
            for key in records.keys() {
                if let Some(graph) = blank_graph(key)
                    && edge(&((u as Handle, *v), key.clone()))
                {
                    add_labels(graph, &mut labels);
                }
            }
        }
    });
    labels
}

fn add_labels(id: &str, labels: &mut Labels) {
    for_each_blank_in_id(id, &mut |label| {
        if !labels.contains(label) {
            labels.insert(label.clone());
        }
    });
}

/// The name of the graph in an edge key if it is a blank node.
fn blank_graph(key: &str) -> Option<&str> {
    split_key(key).1.filter(|graph| graph.starts_with("_:"))
}

/// The labels of the blank nodes of `version`, whose content is gone. It is that of `near`, which has an
/// ancestor in common with it, with the commits since that ancestor undone and those of `version` made.
fn labels_of(version: &VersionMeta, near: &Snapshot) -> Labels {
    let (to, from) = paths_between(version, near.meta())
        .expect("versions that one version contains have a common ancestor");
    // What the commits change, and whether `version` has it.
    let mut nodes: HashMap<Handle, bool> = HashMap::new();
    let mut edges: HashMap<Edge, bool> = HashMap::new();
    let undone = from.iter().rev().map(|m| (&m.delta, false));
    let made = to.iter().map(|m| (&m.delta, true));
    for (delta, made) in undone.chain(made) {
        for c in delta.nodes.iter() {
            nodes.insert(c.node, if made { c.after } else { c.before });
        }
        for c in delta.edge_attrs() {
            if blank_graph(&c.key).is_some() {
                let record = if made { &c.after } else { &c.before };
                edges.insert(((c.u, c.v), c.key.clone()), record.is_some());
            }
        }
    }
    let mut labels = labels_where(
        near,
        |h| !nodes.contains_key(&h),
        |edge| !edges.contains_key(edge),
    );
    let names = near.names();
    for (h, _) in nodes.iter().filter(|(_, there)| **there) {
        add_labels(names.get(*h), &mut labels);
    }
    for ((_, key), _) in edges.iter().filter(|(_, there)| **there) {
        add_labels(blank_graph(key).unwrap_or_default(), &mut labels);
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;
    use crate::attrs::Value;
    use crate::graph::Graph;
    use crate::rdf::RdfView;
    use crate::rdf::mapping::edge_key;

    /// Where a version comes from: its parent, and a version that it merged. A history that starts anew
    /// has none, but it knows the version whose content it has.
    #[derive(Default)]
    struct Links {
        from: Vec<usize>,
        cut: Option<usize>,
    }

    /// The labels in a snapshot, by its text.
    fn labels_in(s: &Snapshot) -> BTreeSet<String> {
        let quads = RdfView::new(s).unwrap().quads();
        let mut labels = BTreeSet::new();
        for q in &quads {
            let text = format!("{} {} {}", q.subject(), q.object(), q.graph().unwrap_or(""));
            let words = text.split_whitespace().filter_map(|w| w.strip_prefix("_:"));
            labels.extend(words.map(str::to_owned));
        }
        labels
    }

    /// Adds a random triple that mentions a blank node somewhere, or removes it.
    fn edit(g: &mut Graph, rng: &mut Rng) {
        let blank = format!("_:x{}", rng.below(5));
        let (s, o, graph) = match rng.below(5) {
            0 => (blank, "urn:b".into(), None),
            1 => ("urn:a".into(), blank, None),
            2 => ("urn:a".into(), "urn:b".into(), Some(blank)),
            3 => (
                "urn:a".into(),
                format!("<<( {blank} <urn:p> <urn:b> )>>"),
                None,
            ),
            _ => (blank, "urn:b".into(), Some("_:x0".to_string())),
        };
        let predicate = ["urn:p", "urn:q"][rng.below(2) as usize];
        let key = edge_key(predicate, graph.as_deref());
        if g.remove_parallel_edge(&s, &o, &key).is_ok() {
            for n in [&s, &o] {
                let at = g.find(n).unwrap();
                if g.state.out(at).is_empty() && g.state.inc(at).is_empty() {
                    g.remove_node(n).unwrap();
                }
            }
            return;
        }
        for n in [&s, &o] {
            if !g.has_node(n) {
                g.add_node(n).unwrap();
            }
        }
        let none = Vec::<(&str, Value)>::new();
        g.add_parallel_edge(&s, &o, Some(&key), 1, none).unwrap();
    }

    #[test]
    fn versions_share_the_blank_nodes_of_the_last_version_that_both_contain() {
        let mut found = [0u32; 4];
        for seed in 0..60 {
            let mut rng = Rng::new(471 + seed);
            let mut g = Graph::new_multi(true);
            (0..4).for_each(|_| edit(&mut g, &mut rng));
            let mut versions = vec![(g.commit(""), Links::default())];
            while versions.len() < 14 {
                let i = rng.below(versions.len() as u64) as usize;
                let j = rng.below(versions.len() as u64) as usize;
                let version = &versions[i].0;
                let (next, from, cut) = match rng.below(12) {
                    0 => (version.without_history(), vec![], Some(i)),
                    1..=3 => match crate::merge(version, &versions[j].0, "") {
                        Ok(merged) => (merged, vec![i, j], None),
                        // A conflict, or versions without a common one.
                        Err(_) => continue,
                    },
                    _ => {
                        let mut g = version.branch();
                        (0..1 + rng.below(3)).for_each(|_| edit(&mut g, &mut rng));
                        (g.commit(""), vec![i], None)
                    }
                };
                versions.push((next, Links { from, cut }));
            }

            // To the letter: what each version contains, and the labels that it has.
            let mut contained: Vec<BTreeSet<usize>> = Vec::new();
            for (v, (_, links)) in versions.iter().enumerate() {
                let mut all = BTreeSet::from([v]);
                links.from.iter().for_each(|&w| all.extend(&contained[w]));
                contained.push(all);
            }
            let texts: Vec<_> = versions.iter().map(|(s, _)| labels_in(s)).collect();
            let root = |mut v: usize| {
                while let Some(&w) = versions[v].1.from.first() {
                    v = w;
                }
                v
            };
            for (i, (a, _)) in versions.iter().enumerate() {
                for (j, (b, _)) in versions.iter().enumerate() {
                    let common: BTreeSet<usize> = &contained[i] & &contained[j];
                    let behind =
                        |v: usize| common.iter().any(|&w| w != v && contained[w].contains(&v));
                    let mut expected: BTreeSet<&str> = BTreeSet::new();
                    for &v in common.iter().filter(|&&v| !behind(v)) {
                        expected.extend(texts[v].iter().map(String::as_str));
                    }
                    // A history that starts from a version goes on with its blank nodes.
                    for (v, w) in [(i, j), (j, i)] {
                        if versions[root(w)].1.cut == Some(v) {
                            expected.extend(texts[v].iter().map(String::as_str));
                        }
                    }
                    let shared = Origin::of(a).shared_with(b);
                    for label in &texts[i] & &texts[j] {
                        let one = expected.contains(&*label);
                        assert_eq!(
                            shared.has(&label),
                            one,
                            "seed {seed}: {label} of {i} and {j}"
                        );
                        found[usize::from(one)] += 1;
                        found[2] += u32::from(!one && !common.is_empty());
                        found[3] += u32::from(one && common.len() > 1 && i != j);
                    }
                }
            }
            for (label, _) in standardize_apart(&versions[3].0, &versions[9].0) {
                assert!(texts[3].contains(&*label) && texts[9].contains(&*label));
            }
        }
        assert!(found.iter().all(|&n| n > 300), "{found:?}");
    }
}
