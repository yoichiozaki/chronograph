//! A persistent arrangement of just the scans a plan can make. A lookup uses the bound
//! positions and the order of the ordinary scan. An annotation follows all ordinary edges,
//! in the order of its edge and then its property. Only a count crossing zero changes a scan:
//! the same triple in two FROM graphs counts once.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use super::reads::{self, Reads};
use super::{Id, Name, Stop, Try, Work};
use crate::attrs::Value;
use crate::cancel;
use crate::diff::compose_all;
use crate::graph::Snapshot;
use crate::multi::decode_record;
use crate::pmap::PMap;
use crate::rdf::Term;
use crate::rdf::check::is_triple;
use crate::rdf::mapping::{graph_name, split_key};
use crate::sparql::store::{GraphSel, Source, Store, Tid, annotation};
use crate::version::VersionMeta;
use crate::{Error, Result};

pub(super) type Triple = Arc<[Id; 3]>;
pub(super) type Pattern = (Name, [Name; 3]);

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Choice {
    Edge(Triple),
    Annotation(Triple, Name),
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Read {
    Scan(Pattern),
    Graphs,
    Degree(Id, bool),
    Count(Name, Id),
    Annotations(Id),
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Hit {
    pub(super) pattern: Pattern,
    pub(super) choice: Choice,
    pub(super) triple: Triple,
}

type Facts = PMap<Hit, usize>;

#[derive(Clone)]
pub(super) struct Data {
    facts: Facts,
    graphs: PMap<Id, usize>,
    counts: PMap<Read, usize>,
    labels: PMap<Id, ()>,
    /// One graph per blank label, until a merge needs relabeling.
    homes: PMap<Id, (Id, usize)>,
}

#[derive(Default)]
pub(super) struct Edits {
    pub(super) hits: BTreeMap<Name, BTreeMap<Hit, bool>>,
    pub(super) dirty: BTreeSet<Read>,
    pub(super) graphs: BTreeSet<Id>,
    pub(super) first_removal: Option<String>,
}

fn adjust<K: Ord + Clone>(
    tree: &mut PMap<K, usize>,
    key: K,
    insert: bool,
    w: &mut Work<'_>,
) -> Try<bool> {
    let n = tree.get(&key, &Ord::cmp).copied().unwrap_or(0);
    let copies = &mut w.stats.copied_blocks;
    if insert {
        tree.insert(key, n + 1, &Ord::cmp, copies);
        Ok(n == 0)
    } else if n == 0 {
        Err(Stop::reason("a record was not in the previous arrangement"))
    } else if n == 1 {
        tree.remove(&key, &Ord::cmp, copies);
        Ok(true)
    } else {
        tree.insert(key, n - 1, &Ord::cmp, copies);
        Ok(false)
    }
}

/// A label inside a triple term or as a graph name can displace the generated label of a
/// reifier. This exceptional case needs the ordinary store's global allocation of labels.
pub(super) fn check_label(id: &str) -> Try<()> {
    if id.len() >= 35
        && id
            .split("_:r")
            .skip(1)
            .any(|rest| rest.len() >= 32 && rest.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit))
    {
        return Err(Stop::reason(
            "a blank node in the label space of annotation reifiers",
        ));
    }
    Ok(())
}

impl Data {
    pub(super) fn build(src: &Source, reads: &Reads, w: &mut Work<'_>) -> Try<Self> {
        let mut data = Data {
            facts: PMap::new(),
            graphs: PMap::new(),
            counts: PMap::new(),
            labels: PMap::new(),
            homes: PMap::new(),
        };
        let mut load = Load {
            src,
            reads,
            data: &mut data,
            edits: None,
        };
        for s in src.sorted_nodes() {
            cancel::poll();
            let subject = src.names.arc(s);
            check_label(&subject)?;
            for edge in src.state.out(s) {
                let o = edge.node;
                if let Some(records) = src.state.edge_attr_map((s, o)) {
                    for (key, value) in records.iter() {
                        w.visit()?;
                        let edge = [&subject, &src.names.arc(o), key];
                        load.edge(edge, value, true, true, w)?;
                    }
                }
            }
        }
        Ok(data)
    }

    fn first_loss(&self, src: &Source, path: &[&VersionMeta], reads: &Reads) -> Option<String> {
        let names = &src.names;
        let mut sizes = BTreeMap::new();
        for meta in path {
            let mut first = None;
            let mut graphs = BTreeSet::new();
            for c in meta.delta.edge_attrs() {
                cancel::poll();
                let (p, graph) = split_key(&c.key);
                let g = graph.map(Id::from);
                let named = g.as_ref().is_some_and(|g| reads.named(g));
                if named
                    && reads.presence(&g)
                    && let Some(g) = &g
                    && c.before.is_some() != c.after.is_some()
                {
                    let size = sizes
                        .entry(g.clone())
                        .or_insert_with(|| self.graphs.get(g, &Ord::cmp).copied().unwrap_or(0));
                    if c.before.is_none() {
                        *size += 1;
                    } else {
                        *size -= 1;
                        graphs.insert(g.clone());
                    }
                }
                let Some(before) = &c.before else { continue };
                let default = reads.dataset.default.admits(graph);
                let mentions = |pred: &str| {
                    named && reads.masks(&g, pred) != 0
                        || default && reads.masks(&reads::name(&reads.dataset.default), pred) != 0
                };
                let removed = c.after.is_none() && mentions(p);
                let old = decode_record(before).map(|(_, a)| a);
                let new = c.after.as_ref().and_then(decode_record).map(|(_, a)| a);
                let changed = old != new
                    && old.is_some_and(|a| {
                        !a.is_empty()
                            && (new.as_ref().is_none_or(|b| b.is_empty())
                                && mentions(crate::rdf::RDF_REIFIES)
                                || crate::rdf::mapping::attribute_triples(&a)
                                    .zip(a.iter())
                                    .any(|((pred, _), (key, value))| {
                                        mentions(&pred)
                                            && new.as_ref().and_then(|b| b.get(key)) != Some(value)
                                    }))
                    });
                if removed || changed {
                    let edge = (names.get(c.u), names.get(c.v), &*c.key);
                    first = Some(first.map_or(edge, |e| std::cmp::min(edge, e)));
                }
            }
            if let Some((s, o, k)) = first {
                return Some(format!(
                    "triple or annotation of edge ({s:?}, {o:?}, {k:?}) removed or changed in version {}",
                    meta.id()
                ));
            }
            if let Some(g) = graphs.into_iter().find(|g| sizes[g] == 0) {
                return Some(format!(
                    "named graph {g:?} removed in version {}",
                    meta.id()
                ));
            }
        }
        None
    }

    pub(super) fn advance(
        &mut self,
        src: &Source,
        old: &Snapshot,
        path: &[&VersionMeta],
        reads: &Reads,
        conservative: bool,
        w: &mut Work<'_>,
    ) -> Try<Edits> {
        let mut edits = Edits::default();
        let names = &src.names;
        if conservative {
            edits.first_removal = self.first_loss(src, path, reads);
        }
        let net = compose_all(path);
        for (h, (was, now)) in net.nodes {
            cancel::poll();
            if now && !was {
                check_label(names.get(h))?;
            }
        }
        // An unrelated predicate can affect a planner estimate at a constant end.
        for ((s, o), (was, now)) in net.edges {
            cancel::poll();
            if reads.degrees && was.is_some() != now.is_some() {
                edits.dirty.insert(Read::Degree(names.arc(s), true));
                edits.dirty.insert(Read::Degree(names.arc(o), false));
            }
        }
        let mut records = BTreeMap::new();
        for (((s, o), key), (before, after)) in net.edge_attrs {
            cancel::poll();
            if before != after {
                records.insert([names.arc(s), names.arc(o), key], (before, after));
            }
        }
        let old_src = Source::of_snapshot(old);
        let graphs = self.graphs.clone();
        for (insert, source) in [(false, &old_src), (true, src)] {
            let mut load = Load {
                src: source,
                reads,
                data: self,
                edits: Some(&mut edits),
            };
            for (edge, (before, after)) in &records {
                cancel::poll();
                let v = if insert { after } else { before };
                let presence = before.is_some() != after.is_some();
                if let Some(v) = v {
                    if !presence
                        && before.as_ref().and_then(decode_record).map(|(_, a)| a)
                            == after.as_ref().and_then(decode_record).map(|(_, a)| a)
                    {
                        continue;
                    }
                    load.edge(edge.each_ref(), v, insert, presence, w)?;
                }
            }
        }
        edits
            .graphs
            .retain(|g| graphs.get(g, &Ord::cmp).is_some() != self.contains(g));
        if !edits.graphs.is_empty() {
            edits.dirty.insert(Read::Graphs);
        }
        let mut facts = BTreeSet::new();
        for hit in edits.hits.values().flat_map(|hits| hits.keys()) {
            cancel::poll();
            w.stats.work += 1;
            edits.dirty.insert(Read::Scan(hit.pattern.clone()));
            if let Some(g) = &hit.pattern.0 {
                edits.graphs.insert(g.clone());
            }
            facts.insert((&hit.pattern.0, &hit.triple));
        }
        w.stats.changed_triples = facts.len() as u64;
        if edits.first_removal.is_none() {
            w.check()?;
        }
        Ok(edits)
    }

    fn start(&self, pattern: &Pattern) -> usize {
        self.facts.partition_point(&|h| h.pattern < *pattern)
    }

    pub(super) fn matching<'a>(&'a self, pattern: &'a Pattern) -> impl Iterator<Item = &'a Hit> {
        self.facts
            .iter_from(self.start(pattern))
            .take_while(move |(h, _)| &h.pattern == pattern)
            .map(|(h, _)| h)
    }

    pub(super) fn graphs(&self) -> impl Iterator<Item = &Id> {
        self.graphs.iter().map(|(g, _)| g)
    }

    pub(super) fn contains(&self, g: &Id) -> bool {
        self.graphs.get(g, &Ord::cmp).is_some()
    }
}

struct Load<'a> {
    src: &'a Source,
    reads: &'a Reads,
    data: &'a mut Data,
    edits: Option<&'a mut Edits>,
}

impl Load<'_> {
    fn blanks(&mut self, id: &Id, g: &Id, insert: bool, w: &mut Work<'_>) -> Try<()> {
        let mut labels = Vec::new();
        if id.starts_with("_:") {
            labels.push(id.clone());
        } else if id.starts_with("<<(")
            && let Ok(t) = Term::from_node_id(id)
        {
            t.for_each_blank(&mut |label| labels.push(Id::from(format!("_:{label}"))));
        }
        for label in labels {
            let n = match self.data.homes.get(&label, &Ord::cmp) {
                Some((home, n)) if g == home => *n,
                Some(_) => {
                    return Err(Stop::reason("a FROM merge must rename a shared blank node"));
                }
                None => 0,
            };
            let copies = &mut w.stats.copied_blocks;
            if !insert && n <= 1 {
                self.data.homes.remove(&label, &Ord::cmp, copies);
            } else {
                let n = if insert { n + 1 } else { n - 1 };
                self.data
                    .homes
                    .insert(label, (g.clone(), n), &Ord::cmp, copies);
            }
        }
        Ok(())
    }

    fn count(&mut self, read: Read, insert: bool, w: &mut Work<'_>) -> Try<()> {
        adjust(&mut self.data.counts, read.clone(), insert, w)?;
        if let Some(edits) = &mut self.edits {
            edits.dirty.insert(read);
        }
        Ok(())
    }

    fn edge(
        &mut self,
        [s, o, key]: [&Id; 3],
        value: &Value,
        insert: bool,
        presence: bool,
        w: &mut Work<'_>,
    ) -> Try<()> {
        let (p, graph) = split_key(key);
        let g = graph.map(Id::from);
        let attrs = decode_record(value)
            .map(|(_, a)| a)
            .filter(|a| !a.is_empty());
        let annotation_predicates = || {
            attrs.iter().flat_map(|attrs| {
                std::iter::once(crate::rdf::RDF_REIFIES.to_string())
                    .chain(crate::rdf::mapping::attribute_triples(attrs).map(|(p, _)| p))
            })
        };
        let mut destinations = Vec::new();
        if let Some(id) = &g {
            check_label(id)?;
            if presence
                && self.reads.merges()
                && (self.reads.dataset.default.admits(graph)
                    || self
                        .reads
                        .dataset
                        .named
                        .as_ref()
                        .is_some_and(|names| names.contains(id)))
            {
                self.blanks(s, id, insert, w)?;
                self.blanks(o, id, insert, w)?;
            }
            if self.reads.named(id) {
                graph_name(id).map_err(Stop::failed)?;
                if self.reads.presence(&g) && !is_triple(s, p, o) {
                    return Err(Stop::reason("an edge in a candidate scan is not RDF"));
                }
                if (self.reads.presence(&g)
                    || self.reads.select(&g, p, Some([s, o])) != 0
                    || annotation_predicates().any(|p| self.reads.masks(&g, &p) != 0))
                    && adjust(&mut self.data.graphs, id.clone(), insert, w)?
                    && let Some(edits) = &mut self.edits
                {
                    edits.graphs.insert(id.clone());
                }
                destinations.push(g.clone());
            }
        }
        let default = &self.reads.dataset.default;
        if default.admits(graph) {
            let dest = reads::name(default);
            if !destinations.contains(&dest) {
                destinations.push(dest);
            }
        }
        let mut triple = None;
        if presence {
            for dest in &destinations {
                let masks = self.reads.select(dest, p, Some([s, o]));
                if masks == 0 {
                    continue;
                }
                if !is_triple(s, p, o) {
                    return Err(Stop::reason("an edge in a candidate scan is not RDF"));
                }
                let spo = triple.get_or_insert_with(|| {
                    let predicate = if graph.is_none() {
                        key.clone()
                    } else {
                        Id::from(p)
                    };
                    Arc::new([s.clone(), predicate, o.clone()])
                });
                if self.reads.estimate(p) {
                    self.count(Read::Count(dest.clone(), spo[1].clone()), insert, w)?;
                }
                self.triple(dest, spo, None, masks, insert, w)?;
            }
        }
        if annotation_predicates().any(|p| {
            self.reads.estimate(&p) || destinations.iter().any(|g| self.reads.masks(g, &p) != 0)
        }) && let Some(attrs) = attrs
        {
            let a = annotation(self.src, s, o, key, &attrs, &HashSet::new());
            let label = a.label.map_err(Stop::failed)?;
            let copies = &mut w.stats.copied_blocks;
            if insert {
                if self
                    .data
                    .labels
                    .insert(label.clone(), (), &Ord::cmp, copies)
                    .is_some()
                {
                    return Err(Stop::reason(
                        "two annotations have colliding reifier labels",
                    ));
                }
            } else {
                self.data.labels.remove(&label, &Ord::cmp, copies);
            }
            let edge = Arc::new([s.clone(), o.clone(), key.clone()]);
            let properties = std::iter::once(None).chain(attrs.keys().cloned().map(Some));
            for (property, (pred, object)) in properties.zip(a.quads) {
                cancel::poll();
                if self.reads.estimate(&pred) {
                    self.count(Read::Annotations(pred.clone()), insert, w)?;
                }
                let spo = Arc::new([label.clone(), pred, object.expect("a valid annotation")]);
                for dest in &destinations {
                    let masks = self.reads.select(dest, &spo[1], Some([&spo[0], &spo[2]]));
                    if masks != 0 {
                        let choice = Choice::Annotation(edge.clone(), property.clone());
                        self.triple(dest, &spo, Some(choice), masks, insert, w)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn triple(
        &mut self,
        g: &Name,
        spo: &Triple,
        annotation: Option<Choice>,
        masks: u8,
        insert: bool,
        w: &mut Work<'_>,
    ) -> Try<()> {
        let [s, p, o] = &**spo;
        let mut by_node = None;
        for mask in 0..8 {
            if masks & (1 << mask) == 0 {
                continue;
            }
            let bound = std::array::from_fn(|i| (mask & (1 << i) != 0).then(|| spo[i].clone()));
            let pattern = (g.clone(), bound);
            let choice = annotation.clone().unwrap_or_else(|| {
                if mask & 5 == 0 {
                    Choice::Edge(Arc::new([p.clone(), s.clone(), o.clone()]))
                } else {
                    let rank =
                        by_node.get_or_insert_with(|| Arc::new([s.clone(), o.clone(), p.clone()]));
                    Choice::Edge(rank.clone())
                }
            });
            let hit = Hit {
                pattern,
                choice,
                triple: spo.clone(),
            };
            if adjust(&mut self.data.facts, hit.clone(), insert, w)? {
                if let Some(edits) = &mut self.edits {
                    let hits = edits.hits.entry(g.clone()).or_default();
                    if hits.remove(&hit).is_none() {
                        hits.insert(hit, insert);
                    }
                } else {
                    w.visit()?;
                }
            }
        }
        Ok(())
    }
}

/// Reads performed by the existing evaluator (notably inside a correlated EXISTS). The log
/// belongs to one evaluation, never to the immutable index.
pub(in crate::sparql) struct Access {
    pub(super) data: Data,
    pub(super) cursor_limit: u64,
    log: RefCell<BTreeSet<Read>>,
}

impl Access {
    pub(super) fn new(data: Data) -> Self {
        Self {
            data,
            cursor_limit: u64::MAX,
            log: RefCell::default(),
        }
    }

    pub(super) fn take(&self) -> BTreeSet<Read> {
        self.log.take()
    }

    pub(in crate::sparql) fn degree(&self, id: Id, outgoing: bool) {
        self.log.borrow_mut().insert(Read::Degree(id, outgoing));
    }

    pub(in crate::sparql) fn count(&self, p: Id, sel: &GraphSel) -> u64 {
        let count = |r| {
            let n = self.data.counts.get(&r, &Ord::cmp).copied().unwrap_or(0);
            self.log.borrow_mut().insert(r);
            n as u64
        };
        count(Read::Count(reads::name(sel), p.clone())) + count(Read::Annotations(p))
    }

    pub(in crate::sparql) fn graphs(&self) -> Arc<[Id]> {
        self.log.borrow_mut().insert(Read::Graphs);
        self.data.graphs().cloned().collect()
    }

    pub(in crate::sparql) fn scan(&self, bound: [Name; 3], sel: &GraphSel) -> Scan {
        let pattern = (reads::name(sel), bound);
        self.log.borrow_mut().insert(Read::Scan(pattern.clone()));
        Scan {
            at: self.data.start(&pattern),
            facts: self.data.facts.clone(),
            pattern,
            limit: self.cursor_limit,
        }
    }
}

pub(in crate::sparql) struct Scan {
    pattern: Pattern,
    facts: Facts,
    at: usize,
    limit: u64,
}

impl Scan {
    pub(in crate::sparql) fn next(&mut self, store: &mut Store) -> Result<Option<[Tid; 3]>> {
        let Some((hit, _)) = self.facts.iter_from(self.at).next() else {
            return Ok(None);
        };
        if hit.pattern != self.pattern {
            return Ok(None);
        }
        self.at += 1;
        store.matched += 1;
        if store.matched.saturating_add(store.compared) > self.limit {
            // Work::cursor charges this read and reports the budget, not a query error.
            return Err(Error::LimitExceeded("standing SPARQL cursor budget".into()));
        }
        Ok(Some(hit.triple.each_ref().map(|id| store.intern_id(id))))
    }
}
