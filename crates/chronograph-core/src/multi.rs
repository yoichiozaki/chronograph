//! Multigraphs: any number of keyed parallel edges between two nodes.
//!
//! A multigraph lineage ([`Graph::new_multi`]) stores *parallel edges*: between two nodes (an
//! ordered pair if directed, an unordered one otherwise) any number of edges, each identified by
//! a string key that is unique for its pair, with its own weight and attributes.
//!
//! The graph that every read, algorithm and index sees is the *projection*: one edge between two
//! nodes exactly when at least one parallel edge connects them, weighted by the smallest parallel
//! weight. Shortest paths, reachability, components, cores, triangles and the other measures
//! therefore follow the usual multigraph conventions for paths and structure. The projected
//! edge's attributes are its parallel edges: key ↦ *record* `{"attrs": {...}, "weight": w}`
//! (weights above `i64::MAX` are stored as decimal strings). Per-parallel-edge data is read with
//! [`Snapshot::parallel_edges`]; the algorithm library's real-valued costs take the cheapest
//! parallel edge and its temporal paths use the contacts of every parallel edge.
//!
//! Because the records are attributes, versions, diffs, histories, serialization, digests and
//! repositories cover parallel edges unchanged, and three-way merges combine them key by key:
//! parallel edges added, changed or removed on different sides merge cleanly, while different
//! changes to the same parallel edge conflict. The projected edges are derived:
//! [`Graph::apply_diff`] (and with it [`crate::merge()`], [`crate::rebase`], [`crate::amend`] and
//! [`crate::revert`]) applies the record changes and recomputes them, and the single-edge methods
//! ([`Graph::add_edge`], [`Graph::set_edge_attr`] and the others that edit edges) return
//! [`Error::RequiresSimpleGraph`] on multigraphs.
//!
//! ```
//! use chronograph_core::{Graph, Value};
//!
//! let mut g = Graph::new_multi(true);
//! g.add_nodes(["Tokyo", "Osaka"])?;
//! let shinkansen = g.add_parallel_edge("Tokyo", "Osaka", None, 150, [("line", Value::from("Nozomi"))])?;
//! let bus = g.add_parallel_edge("Tokyo", "Osaka", Some("night bus"), 480, Vec::<(&str, Value)>::new())?;
//! let v1 = g.commit("two routes");
//! assert_eq!((&*shinkansen, &*bus), ("0", "night bus"));
//! assert_eq!(v1.weight("Tokyo", "Osaka")?, 150);              // the projection: the cheapest
//! assert_eq!(v1.parallel_edges_between("Tokyo", "Osaka")?.len(), 2);
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! [`Graph::add_parallel_edges`] adds many parallel edges in one atomic step, which costs what
//! the batch and the records of its pairs cost; adding them one at a time copies all records of
//! the pair for each.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::attrs::{Attrs, MAX_VALUE_DEPTH, Value, check_attribute, empty_attrs};
use crate::bulk::Content;
use crate::cancel::{self, Ticker};
use crate::diff::GraphDiff;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot, edge_target};
use crate::merge::Nodes;
use crate::symbols::{Handle, NamesView};
use crate::version::{CommitDelta, Lineage, VersionId};

/// One parallel edge of a multigraph (see the [module documentation](self)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParallelEdge {
    /// One endpoint (the tail if directed; the smaller ID if undirected).
    pub u: Arc<str>,
    /// The other endpoint.
    pub v: Arc<str>,
    /// The key, unique among the parallel edges of the pair.
    pub key: Arc<str>,
    /// The weight.
    pub weight: u64,
    /// The attributes.
    pub attrs: Arc<Attrs>,
}

/// A parallel edge's state in one version, as reported by [`Snapshot::parallel_edge_history`]:
/// its weight and attributes, `None` while it does not exist.
pub type ParallelState = Option<(u64, Arc<Attrs>)>;

const WEIGHT: &str = "weight";
const ATTRS: &str = "attrs";

/// The record that stores a parallel edge as an attribute of its projected edge.
pub(crate) fn record(weight: u64, attrs: Arc<Attrs>) -> Value {
    let weight =
        i64::try_from(weight).map_or_else(|_| Value::Str(weight.to_string().into()), Value::Int);
    let mut map = Attrs::new();
    map.insert(ATTRS.into(), Value::Map(attrs));
    map.insert(WEIGHT.into(), weight);
    Value::Map(Arc::new(map))
}

/// Weight and attributes of a record in canonical form, `None` for any other value. The
/// attributes follow the rules of every attribute: none of them is null.
pub(crate) fn decode_record(value: &Value) -> Option<(u64, Arc<Attrs>)> {
    #[cfg(test)]
    crate::graph::work::add(&crate::graph::work::RECORD_DECODES, 1);
    let Value::Map(map) = value else {
        return None;
    };
    if map.len() != 2 {
        return None;
    }
    let weight = decode_weight(map)?;
    let Value::Map(attrs) = map.get(ATTRS)? else {
        return None;
    };
    if attrs.values().any(Value::is_null) {
        return None;
    }
    Some((weight, attrs.clone()))
}

fn decode_weight(record: &Attrs) -> Option<u64> {
    match record.get(WEIGHT)? {
        Value::Int(w) => u64::try_from(*w).ok(),
        Value::Str(s) => {
            let w: u64 = s.parse().ok()?;
            (i64::try_from(w).is_err() && **s == *w.to_string()).then_some(w)
        }
        _ => None,
    }
}

fn weight_of(value: &Value) -> u64 {
    decode_record(value)
        .expect("multigraph attributes are records")
        .0
}

/// The key `add_parallel_edge` picks: the number of parallel edges of the pair, increased until
/// it is unused (as NetworkX does), in decimal.
pub(crate) fn fresh_key(records: &Attrs) -> Arc<str> {
    let mut n = records.len() as u64;
    loop {
        let key = n.to_string();
        if !records.contains_key(key.as_str()) {
            return key.into();
        }
        n += 1;
    }
}

/// The parallel edges without attributes that a batch added lately: the last one of each hash. Edges
/// with the same key and weight share the key, the record and the map of a pair without another
/// edge. In an import that names no keys, or whose keys are relations, those are most of them.
struct Plain(Vec<Option<PlainEdge>>);

struct PlainEdge {
    key: Arc<str>,
    weight: u64,
    record: Value,
    /// The records of a pair that this edge alone connects.
    alone: Arc<Attrs>,
}

impl Plain {
    /// For a batch of `n` edges.
    fn new(n: usize) -> Plain {
        Plain((0..n.min(1024)).map(|_| None).collect())
    }

    fn edge(&mut self, key: &str, weight: u64) -> &PlainEdge {
        let mut hasher = DefaultHasher::new();
        (key, weight).hash(&mut hasher);
        let slot = hasher.finish() as usize % self.0.len();
        let slot = &mut self.0[slot];
        if slot
            .as_ref()
            .is_some_and(|e| (&*e.key, e.weight) != (key, weight))
        {
            *slot = None;
        }
        slot.get_or_insert_with(|| {
            let (key, record) = (Arc::<str>::from(key), record(weight, empty_attrs()));
            PlainEdge {
                alone: Arc::new(Attrs::from([(key.clone(), record.clone())])),
                key,
                weight,
                record,
            }
        })
    }
}

/// What a batch of new parallel edges does to one pair of nodes.
struct PairPlan {
    /// The endpoints as the batch first named them, and the canonical edge key.
    ends: (Handle, Handle),
    edge: (Handle, Handle),
    /// The projected weight and the records before the batch (`None`: no edge connects the pair).
    before: Option<(u64, Arc<Attrs>)>,
    /// The records added, as long as they are a map that other pairs may share.
    shared: Option<Arc<Attrs>>,
    /// The records added otherwise.
    added: Attrs,
    /// The smallest weight added.
    least: u64,
    /// Where the search for the next automatic key goes on.
    automatic: u64,
}

impl PairPlan {
    /// Every record of the pair so far.
    fn records(&self) -> [&Attrs; 3] {
        static NONE: Attrs = Attrs::new();
        [
            self.before.as_ref().map_or(&NONE, |(_, records)| records),
            self.shared.as_deref().unwrap_or(&NONE),
            &self.added,
        ]
    }

    fn has(&self, key: &str) -> bool {
        self.records().iter().any(|r| r.contains_key(key))
    }

    /// Makes `key` the one that [`fresh_key`] would pick now. The number of parallel edges and the
    /// keys in use only grow during a batch: whatever the last search found taken still is, so this
    /// one goes on where that ended.
    fn next_key(&mut self, key: &mut String) {
        let count: usize = self.records().iter().map(|r| r.len()).sum();
        self.automatic = self.automatic.max(count as u64);
        loop {
            key.clear();
            write!(key, "{}", self.automatic).expect("strings take any text");
            self.automatic += 1;
            if !self.has(key) {
                return;
            }
        }
    }

    /// Adds a record that [`PairPlan::has`] does not have yet.
    fn add(&mut self, key: Arc<str>, record: Value) {
        if let Some(first) = self.shared.take() {
            self.added = Arc::unwrap_or_clone(first);
        }
        self.added.insert(key, record);
    }
}

/// The pairs that a batch concerns, in the order in which it names them.
struct Batch {
    pairs: Vec<PairPlan>,
    position: HashMap<(Handle, Handle), usize>,
}

impl Batch {
    /// For a batch of `n` edges.
    fn new(n: usize) -> Batch {
        Batch {
            pairs: Vec::new(),
            position: HashMap::with_capacity(n),
        }
    }

    /// What the batch does to the pair of the nodes `ends` of `g`.
    fn pair(&mut self, g: &Graph, names: &NamesView, ends: (Handle, Handle)) -> &mut PairPlan {
        let edge = g.key(ends.0, ends.1);
        let at = match self.position.entry(edge) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => {
                let connected = g.state.edge_count > 0;
                let weight = connected.then(|| g.state.edge_weight(ends.0, ends.1, names));
                let before = weight.flatten().map(|w| {
                    let records = g.state.edge_attr_map(edge);
                    (w, records.cloned().unwrap_or_else(empty_attrs))
                });
                self.pairs.push(PairPlan {
                    ends,
                    edge,
                    before,
                    shared: None,
                    added: Attrs::new(),
                    least: u64::MAX,
                    automatic: 0,
                });
                *e.insert(self.pairs.len() - 1)
            }
        };
        &mut self.pairs[at]
    }
}

fn collect_attrs<I, K>(attrs: I, u: &str, v: &str) -> Result<Arc<Attrs>>
where
    I: IntoIterator<Item = (K, Value)>,
    K: AsRef<str>,
{
    let mut out = Attrs::new();
    for (k, value) in attrs {
        // The record and its attributes map take two levels.
        check_attribute(
            &value,
            MAX_VALUE_DEPTH - 2,
            "the attributes of a parallel edge",
        )?;
        let k = k.as_ref();
        if out.insert(k.into(), value).is_some() {
            return Err(Error::DuplicateAttribute {
                target: edge_target(u, v),
                key: k.into(),
            });
        }
    }
    Ok(if out.is_empty() {
        empty_attrs()
    } else {
        Arc::new(out)
    })
}

/// Checks the multigraph invariants of decoded content: every edge carries at least one parallel
/// edge, every attribute of an edge is a record, and the edge's weight is the smallest parallel
/// weight.
pub(crate) fn check_projection(content: &Content) -> Result<()> {
    let ticker = Ticker::new();
    for e in &content.edges {
        ticker.tick();
        let ends = || {
            let id = |position: u32| &content.nodes[position as usize];
            format!("({:?}, {:?})", id(e.u), id(e.v))
        };
        let mut least = None::<u64>;
        for (key, value) in e.attrs.iter().flat_map(|a| a.iter()) {
            let (weight, _) = decode_record(value).ok_or_else(|| {
                Error::InvalidFormat(format!(
                    "multigraph edge {}: attribute {key:?} is not a parallel edge",
                    ends()
                ))
            })?;
            least = Some(least.map_or(weight, |l| l.min(weight)));
        }
        if least != Some(e.weight) {
            return Err(Error::InvalidFormat(format!(
                "multigraph edge {} has weight {}, not the smallest weight of its parallel edges",
                ends(),
                e.weight
            )));
        }
    }
    Ok(())
}

impl Graph {
    /// Creates an empty multigraph workspace that starts a new lineage (see the
    /// [`multi`](crate::multi) module).
    pub fn new_multi(directed: bool) -> Graph {
        Graph::with_lineage(Lineage::with_kind(directed, true))
    }

    /// Whether this workspace belongs to a multigraph lineage.
    pub fn is_multigraph(&self) -> bool {
        self.lineage.multi
    }

    fn require_multi(&self) -> Result<()> {
        if self.lineage.multi {
            Ok(())
        } else {
            Err(Error::RequiresMultigraph)
        }
    }

    /// Runs `f` all-or-nothing with the projected edges of a multigraph unlocked.
    pub(crate) fn unlocked<T>(&mut self, f: impl FnOnce(&mut Graph) -> Result<T>) -> Result<T> {
        self.transaction(|g| {
            g.unlocked = true;
            f(g)
        })
    }

    /// The records of the parallel edges between `u` and `v` (`NodeNotFound` for a missing
    /// endpoint; empty if no edge connects them).
    fn records(&self, u: &str, v: &str) -> Result<Arc<Attrs>> {
        for n in [u, v] {
            if !self.has_node(n) {
                return Err(Error::NodeNotFound(n.into()));
            }
        }
        if self.has_edge(u, v) {
            self.edge_attrs(u, v)
        } else {
            Ok(empty_attrs())
        }
    }

    /// Recomputes the projected edge between `u` and `v` from its records (inside `unlocked`).
    fn refresh_projection(&mut self, u: &str, v: &str) -> Result<()> {
        if !self.has_edge(u, v) {
            return Ok(());
        }
        let least = self.edge_attrs(u, v)?.values().map(weight_of).min();
        match least {
            None => self.remove_edge(u, v),
            Some(w) if w != self.weight(u, v)? => self.set_weight(u, v, w),
            Some(_) => Ok(()),
        }
    }

    /// Adds a parallel edge from `u` to `v` (between them if undirected) with `weight` and
    /// `attrs`, and returns its key: `key`, or if `None` the number of parallel edges of the pair
    /// (increased until unused) in decimal. Errors: `RequiresMultigraph`, `NodeNotFound`,
    /// `ParallelEdgeExists`, and the attribute rules of [`Graph::set_edge_attrs`] (values nest at
    /// most [`crate::MAX_VALUE_DEPTH`]` - 2` levels, because a record holds them); nothing
    /// changes on error. To add many, use [`Graph::add_parallel_edges`].
    pub fn add_parallel_edge<I, K>(
        &mut self,
        u: &str,
        v: &str,
        key: Option<&str>,
        weight: u64,
        attrs: I,
    ) -> Result<Arc<str>>
    where
        I: IntoIterator<Item = (K, Value)>,
        K: AsRef<str>,
    {
        let mut keys = self.add_parallel_edges([(u, v, key, weight, attrs)])?;
        Ok(keys.pop().expect("one key per parallel edge"))
    }

    /// Adds parallel edges `(u, v, key, weight, attributes)` atomically and returns their keys in
    /// input order. The result is that of [`Graph::add_parallel_edge`] for one after the other:
    /// an edge without a key gets the number of parallel edges its pair has by then, increased
    /// until unused, and for undirected graphs both orientations name the same pair. The first
    /// invalid edge in input order decides the error (`NodeNotFound`, `ParallelEdgeExists` also
    /// for a key that an earlier edge of the batch took, the attribute rules), and then nothing
    /// changes.
    ///
    /// The records and the projected edge of each pair are written once, however many edges the
    /// batch adds to it: `O(k log k)` for `k` edges, plus the records its pairs already have and
    /// the adjacency and attribute buckets of their endpoints.
    ///
    /// ```
    /// use chronograph_core::{Error, Graph, Value};
    ///
    /// let mut g = Graph::new_multi(true);
    /// g.add_nodes(["Tokyo", "Osaka"])?;
    /// let line = |name: &str| [("line", Value::from(name))];
    /// let keys = g.add_parallel_edges([
    ///     ("Tokyo", "Osaka", Some("first train"), 150, line("Nozomi")),
    ///     ("Tokyo", "Osaka", None, 180, line("Hikari")),
    ///     ("Tokyo", "Osaka", None, 235, line("Kodama")),
    /// ])?;
    /// assert_eq!(keys.iter().map(|k| &**k).collect::<Vec<_>>(), ["first train", "1", "2"]);
    /// assert_eq!(g.weight("Tokyo", "Osaka")?, 150);
    /// let taken = g.add_parallel_edges([
    ///     ("Osaka", "Tokyo", None, 150, line("Nozomi")),
    ///     ("Tokyo", "Osaka", Some("2"), 150, line("Nozomi")),
    /// ]);
    /// assert!(matches!(taken, Err(Error::ParallelEdgeExists { .. })));
    /// assert!(!g.has_edge("Osaka", "Tokyo"));
    /// # Ok::<(), Error>(())
    /// ```
    pub fn add_parallel_edges<I, S, N, A, K>(&mut self, edges: I) -> Result<Vec<Arc<str>>>
    where
        I: IntoIterator<Item = (S, S, Option<N>, u64, A)>,
        S: AsRef<str>,
        N: AsRef<str>,
        A: IntoIterator<Item = (K, Value)>,
        K: AsRef<str>,
    {
        let ticker = Ticker::new();
        self.require_multi()?;
        let (owned, rest): (Vec<_>, Vec<_>) = edges
            .into_iter()
            .map(|(u, v, key, weight, attrs)| ((u, v), (key, weight, attrs)))
            .unzip();
        // Endpoints are converted once, before the symbol table is locked.
        let ends: Vec<&str> = owned
            .iter()
            .flat_map(|(u, v)| [u.as_ref(), v.as_ref()])
            .collect();
        let known = self.lineage.symbols.lookup_many(&ends);
        let names = self.names_view();
        let mut batch = Batch::new(rest.len());
        let mut keys: Vec<Arc<str>> = Vec::with_capacity(rest.len());
        let mut plain = Plain::new(rest.len());
        let mut automatic = String::new();
        for (i, (key, weight, attrs)) in rest.into_iter().enumerate() {
            ticker.tick();
            let (u, v) = (ends[2 * i], ends[2 * i + 1]);
            let end = |j: usize| {
                known[j]
                    .filter(|&h| self.state.contains(h))
                    .ok_or_else(|| Error::NodeNotFound(ends[j].into()))
            };
            let ends = (end(2 * i)?, end(2 * i + 1)?);
            let pair = batch.pair(self, &names, ends);
            // Converted once, too: what was checked is what is written.
            let key: &str = match key.as_ref().map(N::as_ref) {
                Some(k) if pair.has(k) => {
                    return Err(Error::ParallelEdgeExists {
                        u: u.into(),
                        v: v.into(),
                        key: k.into(),
                    });
                }
                Some(k) => k,
                None => {
                    pair.next_key(&mut automatic);
                    &automatic
                }
            };
            let attrs = collect_attrs(attrs, u, v)?;
            pair.least = pair.least.min(weight);
            if attrs.is_empty() {
                let edge = plain.edge(key, weight);
                keys.push(edge.key.clone());
                if pair.records().iter().all(|r| r.is_empty()) {
                    pair.shared = Some(edge.alone.clone());
                } else {
                    pair.add(edge.key.clone(), edge.record.clone());
                }
            } else {
                keys.push(key.into());
                pair.add(keys[i].clone(), record(weight, attrs));
            }
        }
        self.edit(|g| g.apply_pairs(batch.pairs, &names));
        Ok(keys)
    }

    /// Adds parallel edges that are given as records, `(u, v, key, record)`, and the nodes at their
    /// ends that are missing. Like [`Graph::add_parallel_edges`], but edges can share a record, and
    /// one whose pair has its key already, or gets it from an edge before, is left out. All or
    /// nothing.
    pub(crate) fn add_records<S: AsRef<str>>(
        &mut self,
        edges: &[(S, S, Arc<str>, Value)],
    ) -> Result<()> {
        self.require_multi()?;
        let ends = edges.iter().flat_map(|(u, v, ..)| [u, v]);
        let ends: Vec<&str> = ends.map(AsRef::as_ref).collect();
        self.transaction(|g| {
            let ticker = Ticker::new();
            let known = g.lineage.symbols.lookup_many(&ends);
            let there = |h: &Option<Handle>| h.is_some_and(|h| g.state.contains(h));
            let missing = ends.iter().zip(&known).filter(|(_, h)| !there(h));
            let missing = missing.inspect(|_| ticker.tick());
            let missing: BTreeSet<&str> = missing.map(|(id, _)| *id).collect();
            g.add_nodes(missing)?;
            let handles = g.lineage.symbols.lookup_many(&ends);
            let handle = |i: usize| handles[i].expect("a node of the workspace");
            let names = g.names_view();
            let mut batch = Batch::new(edges.len());
            for (i, (_, _, key, record)) in edges.iter().enumerate() {
                ticker.tick();
                let pair = batch.pair(g, &names, (handle(2 * i), handle(2 * i + 1)));
                if !pair.has(key) {
                    pair.least = pair.least.min(weight_of(record));
                    pair.add(key.clone(), record.clone());
                }
            }
            batch.pairs.retain(|p| !p.added.is_empty());
            g.apply_pairs(batch.pairs, &names);
            Ok(())
        })
    }

    /// Whether every pair that `delta` changes has the smallest weight of its parallel edges and
    /// at least one of them (every pair at all without a `delta`, in the first version of a
    /// lineage). Whatever writes projected edges itself has to see to that.
    pub(crate) fn is_projection(&self, delta: Option<&CommitDelta>) -> bool {
        if !self.lineage.multi {
            return true;
        }
        let (state, names) = (&self.state, self.names_view());
        let holds = |u: Handle, v: Handle| {
            let records = state.edge_attr_map(self.key(u, v));
            let records = records.into_iter().flat_map(|r| r.values());
            let weights = records.map(|r| match r {
                Value::Map(record) => decode_weight(record),
                _ => None,
            });
            // (`None`, for what is no record, is less than any weight.)
            weights.min().flatten() == state.edge_weight(u, v, &names)
        };
        match delta {
            Some(delta) => {
                delta.edges.iter().all(|c| holds(c.u, c.v))
                    && delta.edge_attrs().iter().all(|c| holds(c.u, c.v))
            }
            None => state.nodes.iter().all(|(h, _)| {
                let h = h as Handle;
                state.out(h).iter().all(|a| holds(h, a.node))
            }),
        }
    }

    /// Adds edges between nodes of the workspace that no edge connects yet, with their weights and
    /// records (inside `unlocked`).
    pub(crate) fn add_pairs(
        &mut self,
        edges: impl Iterator<Item = ((Handle, Handle), u64, Arc<Attrs>)>,
    ) {
        let pair = |(ends, least, records): ((Handle, Handle), u64, _)| PairPlan {
            ends,
            edge: self.key(ends.0, ends.1),
            before: None,
            shared: Some(records),
            added: Attrs::new(),
            least,
            automatic: 0,
        };
        let pairs = edges.map(pair).collect();
        self.apply_pairs(pairs, &self.names_view());
    }

    /// Writes the validated additions of a batch: the projected edges (new ones, and those that
    /// a cheaper parallel edge lowers; the others keep their weight, which already is the
    /// smallest), then every pair's records, each owner's attribute bucket once.
    fn apply_pairs(&mut self, mut pairs: Vec<PairPlan>, names: &NamesView) {
        let ticker = Ticker::new();
        let mut new_edges: Vec<(Handle, Handle, u64)> = Vec::new();
        let mut cheaper: Vec<(Handle, Handle, u64)> = Vec::new();
        for p in &pairs {
            ticker.tick();
            match p.before {
                None => new_edges.push((p.ends.0, p.ends.1, p.least)),
                Some((w, _)) if p.least < w => {
                    cheaper.push((p.edge.0, p.edge.1, p.least));
                    self.note_edge(p.edge, Some(w), Some(p.least));
                }
                Some(_) => {}
            }
        }
        self.reweigh_all(&cheaper);
        self.insert_edges(&new_edges, names);
        cancel::sort_by(&mut pairs, |a, b| a.edge.cmp(&b.edge));
        for owner in pairs.chunk_by_mut(|a, b| a.edge.0 == b.edge.0) {
            let mut maps = Vec::with_capacity(owner.len());
            for p in &mut *owner {
                ticker.tick();
                let added = match p.shared.take() {
                    Some(shared) => shared,
                    None => Arc::new(std::mem::take(&mut p.added)),
                };
                for (key, value) in added.iter() {
                    self.note_edge_attr(p.edge, key.clone(), None, Some(value.clone()));
                }
                let records = match p.before.take() {
                    Some((_, records)) => {
                        let mut records = Arc::unwrap_or_clone(records);
                        records.extend(Arc::unwrap_or_clone(added));
                        Arc::new(records)
                    }
                    None => added,
                };
                #[cfg(test)]
                crate::graph::work::add(&crate::graph::work::EDGE_ATTRS_WRITTEN, records.len());
                maps.push((p.edge.1, Some(records)));
            }
            self.write_edge_attrs_of(owner[0].edge.0, &maps);
        }
    }

    /// Replaces the weight and attributes of an existing parallel edge (`ParallelEdgeNotFound`
    /// otherwise; other errors as for [`Graph::add_parallel_edge`]).
    pub fn set_parallel_edge<I, K>(
        &mut self,
        u: &str,
        v: &str,
        key: &str,
        weight: u64,
        attrs: I,
    ) -> Result<()>
    where
        I: IntoIterator<Item = (K, Value)>,
        K: AsRef<str>,
    {
        self.require_multi()?;
        if !self.records(u, v)?.contains_key(key) {
            return Err(Error::ParallelEdgeNotFound {
                u: u.into(),
                v: v.into(),
                key: key.into(),
            });
        }
        let value = record(weight, collect_attrs(attrs, u, v)?);
        self.unlocked(|g| {
            g.set_edge_attr(u, v, key, value)?;
            g.refresh_projection(u, v)
        })
    }

    /// Removes a parallel edge (`ParallelEdgeNotFound` if there is none with this key); the
    /// projected edge disappears with the last one.
    pub fn remove_parallel_edge(&mut self, u: &str, v: &str, key: &str) -> Result<()> {
        self.require_multi()?;
        if !self.records(u, v)?.contains_key(key) {
            return Err(Error::ParallelEdgeNotFound {
                u: u.into(),
                v: v.into(),
                key: key.into(),
            });
        }
        self.unlocked(|g| {
            g.remove_edge_attr(u, v, key)?;
            g.refresh_projection(u, v)
        })
    }

    /// The parallel edges between `u` and `v` in the working state, sorted by key.
    pub fn parallel_edges_between(&self, u: &str, v: &str) -> Result<Vec<ParallelEdge>> {
        self.require_multi()?;
        Ok(expand(u, v, self.is_directed(), &*self.records(u, v)?))
    }

    /// The change set that applies `changes` to this multigraph workspace through the core rules:
    /// the same node and attribute changes (records are attributes), and projected edges derived
    /// from this workspace's parallel edges after the record changes. Edge changes in `changes`
    /// must accompany record changes of the same pair.
    ///
    /// Where `nodes` follow from the edges, a record change that is in conflict brings and takes no
    /// edge. (Otherwise it does, so that the nodes that it needs are reported as well.)
    pub(crate) fn plan_multi(&self, changes: &GraphDiff, nodes: Nodes) -> Result<GraphDiff> {
        let ticker = Ticker::new();
        let directed = self.is_directed();
        let pair = |u: &Arc<str>, v: &Arc<str>| {
            if directed || u <= v {
                (u.clone(), v.clone())
            } else {
                (v.clone(), u.clone())
            }
        };
        type RecordChanges<'a> = Vec<(&'a Arc<str>, &'a Option<Value>, &'a Option<Value>)>;
        let mut pairs: BTreeMap<(Arc<str>, Arc<str>), RecordChanges<'_>> = BTreeMap::new();
        for (u, v, k, before, after) in &changes.edge_attr_changes {
            ticker.tick();
            for value in [before, after].into_iter().flatten() {
                if decode_record(value).is_none() {
                    return Err(Error::InvalidArgument(format!(
                        "edge ({u:?}, {v:?}): attribute {k:?} is not a parallel edge record; the \
                         attributes of a multigraph's edges are its parallel edges"
                    )));
                }
            }
            pairs
                .entry(pair(u, v))
                .or_default()
                .push((k, before, after));
        }
        let mut listed = HashSet::new();
        let edges = changes
            .added_edges
            .iter()
            .map(|(u, v, _)| (u, v))
            .chain(changes.removed_edges.iter().map(|(u, v, _)| (u, v)))
            .chain(changes.weight_changes.iter().map(|(u, v, ..)| (u, v)));
        for (u, v) in edges {
            ticker.tick();
            if !listed.insert(pair(u, v)) {
                return Err(Error::DuplicateEdge(u.to_string(), v.to_string()));
            }
            if !pairs.contains_key(&pair(u, v)) {
                return Err(Error::InvalidArgument(format!(
                    "edge ({u:?}, {v:?}): a multigraph's edges change through their parallel \
                     edges, and the change set changes none of this pair"
                )));
            }
        }
        let mut out = GraphDiff {
            added_nodes: changes.added_nodes.clone(),
            removed_nodes: changes.removed_nodes.clone(),
            node_attr_changes: changes.node_attr_changes.clone(),
            edge_attr_changes: changes.edge_attr_changes.clone(),
            ..GraphDiff::default()
        };
        for ((u, v), records) in pairs {
            ticker.tick();
            let connected = self.has_node(&u) && self.has_node(&v) && self.has_edge(&u, &v);
            let mut weights: BTreeMap<Arc<str>, u64> = BTreeMap::new();
            let (now, held) = if connected {
                let held = self.edge_attrs(&u, &v)?;
                for (k, value) in held.iter() {
                    if let Some((w, _)) = decode_record(value) {
                        weights.insert(k.clone(), w);
                    }
                }
                (Some(self.weight(&u, &v)?), held)
            } else {
                (None, empty_attrs())
            };
            for (k, before, after) in records {
                let ours = held.get(k);
                if nodes == Nodes::Implied && ours != before.as_ref() && ours != after.as_ref() {
                    continue;
                }
                match after.as_ref().and_then(decode_record) {
                    Some((w, _)) => weights.insert(k.clone(), w),
                    None => weights.remove(k),
                };
            }
            match (now, weights.values().min().copied()) {
                (None, Some(w)) => out.added_edges.push((u, v, w)),
                (Some(w), None) => out.removed_edges.push((u, v, w)),
                (Some(a), Some(b)) if a != b => out.weight_changes.push((u, v, a, b)),
                _ => {}
            }
        }
        Ok(out)
    }
}

/// The weight of a projected edge before and after changes of its parallel edges, which is the
/// smallest one of theirs: `changed` has their weights before and after by their keys, and `now` the
/// records of all that are there.
pub(crate) fn projected_weights(
    now: Option<&Arc<Attrs>>,
    changed: &HashMap<&str, [Option<u64>; 2]>,
) -> [Option<u64>; 2] {
    let others = now.into_iter().flat_map(|records| records.iter());
    let others = others.filter(|(key, _)| !changed.contains_key(&***key));
    let least = others.filter_map(|(_, record)| Some(decode_record(record)?.0));
    let least = least.min();
    [0, 1].map(|i| changed.values().filter_map(|w| w[i]).chain(least).min())
}

/// The parallel edges stored in `records` (the attributes of the projected edge `(u, v)`).
fn expand(u: &str, v: &str, directed: bool, records: &Attrs) -> Vec<ParallelEdge> {
    let ticker = Ticker::new();
    let (u, v): (Arc<str>, Arc<str>) = if directed || u <= v {
        (u.into(), v.into())
    } else {
        (v.into(), u.into())
    };
    records
        .iter()
        .filter_map(|(key, value)| {
            ticker.tick();
            let (weight, attrs) = decode_record(value)?;
            Some(ParallelEdge {
                u: u.clone(),
                v: v.clone(),
                key: key.clone(),
                weight,
                attrs,
            })
        })
        .collect()
}

impl Snapshot {
    /// Whether this version belongs to a multigraph lineage (see the [`multi`](crate::multi)
    /// module).
    pub fn is_multigraph(&self) -> bool {
        self.inner.lineage.multi
    }

    fn require_multi(&self) -> Result<()> {
        if self.is_multigraph() {
            Ok(())
        } else {
            Err(Error::RequiresMultigraph)
        }
    }

    /// Every parallel edge, sorted by `(u, v, key)` with `u <= v` for undirected graphs.
    /// `RequiresMultigraph` for a simple graph.
    pub fn parallel_edges(&self) -> Result<Vec<ParallelEdge>> {
        self.require_multi()?;
        let directed = self.is_directed();
        Ok(self
            .edges_with_attrs()
            .into_iter()
            .flat_map(|(u, v, _, records)| expand(&u, &v, directed, &records))
            .collect())
    }

    /// The parallel edges between `u` and `v` (for undirected graphs in either orientation),
    /// sorted by key; empty if none connects them. `NodeNotFound` for a missing endpoint.
    pub fn parallel_edges_between(&self, u: &str, v: &str) -> Result<Vec<ParallelEdge>> {
        self.require_multi()?;
        for n in [u, v] {
            if !self.has_node(n) {
                return Err(Error::NodeNotFound(n.into()));
            }
        }
        if !self.has_edge(u, v) {
            return Ok(Vec::new());
        }
        Ok(expand(u, v, self.is_directed(), &*self.edge_attrs(u, v)?))
    }

    /// The parallel edge between `u` and `v` with `key` (`ParallelEdgeNotFound` if none;
    /// `NodeNotFound` for a missing endpoint). Decodes only that parallel edge's record.
    pub fn parallel_edge(&self, u: &str, v: &str, key: &str) -> Result<ParallelEdge> {
        self.require_multi()?;
        let (hu, hv) = (self.resolve(u)?, self.resolve(v)?);
        let missing = || Error::ParallelEdgeNotFound {
            u: u.into(),
            v: v.into(),
            key: key.into(),
        };
        // The edge's attributes are its parallel edges; an absent edge has none.
        let records = self
            .state()
            .edge_attr_map(self.edge_key(hu, hv))
            .ok_or_else(missing)?;
        let (key, record) = records.get_key_value(key).ok_or_else(missing)?;
        let (weight, attrs) = decode_record(record).ok_or_else(missing)?;
        let (u, v) = if self.is_directed() || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        Ok(ParallelEdge {
            u: u.into(),
            v: v.into(),
            key: key.clone(),
            weight,
            attrs,
        })
    }

    /// Number of parallel edges, counted from the stored records without decoding or sorting
    /// anything: `O(n + m)`.
    pub fn parallel_edge_count(&self) -> Result<usize> {
        self.require_multi()?;
        Ok(self
            .state()
            .edge_attrs
            .iter()
            .flat_map(|(_, bucket)| bucket.iter().flat_map(|b| b.iter()))
            .map(|(_, records)| records.len())
            .sum())
    }

    /// Changes of one parallel edge along the history of this version, oldest first: one
    /// `(version_id, before, after)` entry per commit that added, changed or removed it, like
    /// [`Snapshot::edge_attr_history`].
    pub fn parallel_edge_history(
        &self,
        u: &str,
        v: &str,
        key: &str,
    ) -> Result<Vec<(VersionId, ParallelState, ParallelState)>> {
        self.require_multi()?;
        let state = |value: Option<Value>| value.as_ref().and_then(decode_record);
        Ok(self
            .edge_attr_history(u, v, key)
            .into_iter()
            .map(|(id, before, after)| (id, state(before), state(after)))
            .collect())
    }
}
