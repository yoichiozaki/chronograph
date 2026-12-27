//! Which blank nodes of two sources are the same one.
//!
//! The label of a blank node belongs to one document. The labels of a parsed document follow from its
//! content ([`super::dataset::stable_labels`]), so equal ones say that two blank nodes are described
//! alike, not that they are one. A lineage is one dataset that its commits edit. Its versions share
//! blank nodes: those that a version has which both of them contain, where the last such version counts
//! ([`common`], several after some merges). A blank node that only one side has got since then is none
//! of the other side, whatever its label is.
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
use crate::cancel::Ticker;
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

/// The blank nodes that an [`Origin`] shares with a version, or a document with whatever else there is.
#[derive(Clone, PartialEq)]
pub(crate) enum Shared {
    /// All of the origin that the version still has, because it contains the origin.
    All,
    /// Those with these labels.
    Only(Labels),
}

impl Shared {
    /// Whether the blank nodes that both have with this label are one.
    pub(crate) fn has(&self, label: &str) -> bool {
        match self {
            Shared::All => true,
            Shared::Only(labels) => labels.contains(label),
        }
    }

    /// Whether this node ID is one term in both: they share the blank nodes in it, if it has any.
    pub(crate) fn has_term(&self, id: &str) -> bool {
        let mut all = true;
        if let Shared::Only(labels) = self {
            for_each_blank_in_id(id, &mut |label| all &= labels.contains(label));
        }
        all
    }
}

impl Origin {
    pub(crate) fn of(s: &Snapshot) -> Origin {
        Origin {
            lineage: Arc::downgrade(&s.inner.lineage),
            version: s.inner.meta.clone(),
        }
    }

    /// The blank nodes that this version shares with `s`, none if no version is known that both
    /// contain.
    ///
    /// The cost is that of finding the common version, and of reading `s` unless it contains this
    /// version.
    pub(crate) fn shared_with(&self, s: &Snapshot) -> Shared {
        if !std::ptr::eq(self.lineage.as_ptr(), Arc::as_ptr(&s.inner.lineage)) {
            return Shared::Only(Labels::new());
        }
        let (one, other) = (&self.version, &s.inner.meta);
        if contained(other, one.id()).is_some() || descendant_path(one, other).is_some() {
            return Shared::All;
        }
        let common = common(one, other).into_iter();
        Shared::Only(common.flat_map(|version| labels_of(version, s)).collect())
    }

    /// Whether `before`, the answer of [`Origin::shared_with`] for `from`, is still the one for the
    /// version that the commits `path` lead to from there. A version that contains this one leads to
    /// others that do. And if the commits are newer than this version and merge nothing, it contains
    /// none of them, so that what both sides contain is what it was. No answer goes beyond a cut of
    /// the history.
    pub(crate) fn holds_after(
        &self,
        before: &Shared,
        from: &Snapshot,
        path: &[&VersionMeta],
    ) -> bool {
        let parent = path.first().and_then(|m| m.parent.as_ref());
        let new = |m: &&VersionMeta| m.merged.is_none() && m.seq > self.version.seq;
        parent.is_some_and(|parent| Arc::ptr_eq(parent, &from.inner.meta))
            && (matches!(before, Shared::All) || path.iter().all(new))
    }
}

/// The versions that both contain and that no other such version contains. A history that
/// [`Snapshot::without_history`] has started contains the version that was cut, and nothing before it
/// is known.
fn common<'a>(one: &'a Arc<VersionMeta>, other: &'a Arc<VersionMeta>) -> Vec<&'a VersionMeta> {
    let best = best_common(&[one], other);
    if !best.is_empty() {
        return best.into_iter().map(|version| &**version).collect();
    }
    let [a, b] = [one, other].map(|version| {
        let mut root: &VersionMeta = version;
        while let Some(parent) = &root.parent {
            root = parent;
        }
        root
    });
    let cut_in = |root: &VersionMeta, history| contained(history, root.continued()?);
    // Two histories can start from one version, whose content their roots have.
    let twice = a.continues.is_some() && a.continues == b.continues;
    let cut = cut_in(a, other).or_else(|| cut_in(b, one));
    cut.or(twice.then_some(b)).into_iter().collect()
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
    let ticker = Ticker::new();
    let mut labels = Labels::new();
    state.nodes.for_each(|h, _| {
        ticker.tick();
        let h = h as Handle;
        let id = names.get(h);
        if (id.starts_with("_:") || id.starts_with("<<(")) && node(h) {
            add_labels(id, &mut labels);
        }
    });
    state.edge_attrs.for_each(|u, bucket| {
        for (v, records) in bucket.iter().flat_map(|b| b.iter()) {
            for key in records.keys() {
                ticker.tick();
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

/// Adds the labels of the blank nodes in a node ID.
pub(crate) fn add_labels(id: &str, labels: &mut Labels) {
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
    let (to, from) =
        paths_between(version, near.meta()).expect("a common version is an ancestor or was cut");
    // What the commits change, and whether `version` has it.
    let mut nodes: HashMap<Handle, bool> = HashMap::new();
    let mut edges: HashMap<Edge, bool> = HashMap::new();
    let ticker = Ticker::new();
    let undone = from.iter().rev().map(|m| (&m.delta, false));
    let made = to.iter().map(|m| (&m.delta, true));
    for (delta, made) in undone.chain(made) {
        for c in delta.nodes.iter() {
            ticker.tick();
            nodes.insert(c.node, if made { c.after } else { c.before });
        }
        for c in delta.edge_attrs() {
            ticker.tick();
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
        ticker.tick();
        add_labels(names.get(*h), &mut labels);
    }
    for ((_, key), _) in edges.iter().filter(|(_, there)| **there) {
        ticker.tick();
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
        let mut found = [0u32; 6];
        for seed in 0..60 {
            let mut rng = Rng::new(471 + seed);
            let mut g = Graph::new_multi(true);
            (0..4).for_each(|_| edit(&mut g, &mut rng));
            // With the versions that each one contains.
            let mut versions = vec![(g.commit(""), BTreeSet::from([0]))];
            while versions.len() < 14 {
                let i = rng.below(versions.len() as u64) as usize;
                let j = rng.below(versions.len() as u64) as usize;
                let (version, before) = &versions[i];
                let (next, mut contained) = match rng.below(12) {
                    0 => (version.without_history(), BTreeSet::from([i])),
                    1..=3 => match crate::merge(version, &versions[j].0, "") {
                        Ok(merged) => (merged, before | &versions[j].1),
                        // A conflict, or versions without a common one.
                        Err(_) => continue,
                    },
                    _ => {
                        let mut g = version.branch();
                        (0..1 + rng.below(3)).for_each(|_| edit(&mut g, &mut rng));
                        (g.commit(""), before.clone())
                    }
                };
                contained.insert(versions.len());
                versions.push((next, contained));
            }

            let texts: Vec<_> = versions.iter().map(|(s, _)| labels_in(s)).collect();
            for (i, (a, in_a)) in versions.iter().enumerate() {
                for (j, (b, in_b)) in versions.iter().enumerate() {
                    let common = in_a & in_b;
                    let behind =
                        |v: usize| common.iter().any(|&w| w != v && versions[w].1.contains(&v));
                    let mut expected: BTreeSet<&str> = BTreeSet::new();
                    for &v in common.iter().filter(|&&v| !behind(v)) {
                        expected.extend(texts[v].iter().map(String::as_str));
                    }
                    let origin = Origin::of(a);
                    let shared = origin.shared_with(b);
                    for (w, (later, _)) in versions.iter().enumerate().skip(j + 1) {
                        let Some(path) = descendant_path(b.meta(), later.meta()) else {
                            continue;
                        };
                        let holds = origin.holds_after(&shared, b, &path);
                        if holds {
                            let now = origin.shared_with(later);
                            assert!(shared == now, "seed {seed}: {i} and {j}, then {w}");
                        }
                        found[4 + usize::from(holds)] += 1;
                    }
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
