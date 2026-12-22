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

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::attrs::{Attrs, Value, check_value, empty_attrs};
use crate::diff::GraphDiff;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot, edge_target};
use crate::version::{Lineage, VersionId};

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
    let weight = match map.get(WEIGHT)? {
        Value::Int(w) => u64::try_from(*w).ok()?,
        Value::Str(s) => {
            let w: u64 = s.parse().ok()?;
            (i64::try_from(w).is_err() && **s == *w.to_string()).then_some(w)?
        }
        _ => return None,
    };
    let Value::Map(attrs) = map.get(ATTRS)? else {
        return None;
    };
    if attrs.values().any(Value::is_null) {
        return None;
    }
    Some((weight, attrs.clone()))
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

fn collect_attrs<I, K>(attrs: I, u: &str, v: &str) -> Result<Arc<Attrs>>
where
    I: IntoIterator<Item = (K, Value)>,
    K: AsRef<str>,
{
    let mut out = Attrs::new();
    for (k, value) in attrs {
        check_value(&value)?;
        let k = k.as_ref();
        if out.insert(k.into(), value).is_some() {
            return Err(Error::DuplicateAttribute {
                target: edge_target(u, v),
                key: k.into(),
            });
        }
    }
    Ok(Arc::new(out))
}

/// Checks the multigraph invariants of decoded content (`edges` as decoded): every edge carries
/// at least one parallel edge, every attribute of an edge is a record, and the edge's weight is
/// the smallest parallel weight.
pub(crate) fn check_projection(g: &Graph, edges: &[(&str, &str, u64)]) -> Result<()> {
    for &(u, v, w) in edges {
        let mut least = None::<u64>;
        for (key, value) in g.edge_attrs(u, v)?.iter() {
            let (weight, _) = decode_record(value).ok_or_else(|| {
                Error::InvalidFormat(format!(
                    "multigraph edge ({u:?}, {v:?}): attribute {key:?} is not a parallel edge"
                ))
            })?;
            least = Some(least.map_or(weight, |l| l.min(weight)));
        }
        if least != Some(w) {
            return Err(Error::InvalidFormat(format!(
                "multigraph edge ({u:?}, {v:?}) has weight {w}, not the smallest weight of its \
                 parallel edges"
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
        let was = std::mem::replace(&mut self.unlocked, true);
        let out = self.transaction(f);
        self.unlocked = was;
        out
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
    /// changes on error.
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
        self.require_multi()?;
        let records = self.records(u, v)?;
        let key: Arc<str> = match key {
            Some(k) if records.contains_key(k) => {
                return Err(Error::ParallelEdgeExists {
                    u: u.into(),
                    v: v.into(),
                    key: k.into(),
                });
            }
            Some(k) => k.into(),
            None => fresh_key(&records),
        };
        let value = record(weight, collect_attrs(attrs, u, v)?);
        check_value(&value)?;
        self.unlocked(|g| {
            if !g.has_edge(u, v) {
                g.add_edge(u, v, weight)?;
            }
            g.set_edge_attr(u, v, &key, value)?;
            g.refresh_projection(u, v)
        })?;
        Ok(key)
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
        check_value(&value)?;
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
    pub(crate) fn plan_multi(&self, changes: &GraphDiff) -> Result<GraphDiff> {
        let directed = self.is_directed();
        let pair = |u: &Arc<str>, v: &Arc<str>| {
            if directed || u <= v {
                (u.clone(), v.clone())
            } else {
                (v.clone(), u.clone())
            }
        };
        type RecordChanges<'a> = Vec<(&'a Arc<str>, &'a Option<Value>)>;
        let mut pairs: BTreeMap<(Arc<str>, Arc<str>), RecordChanges<'_>> = BTreeMap::new();
        for (u, v, k, before, after) in &changes.edge_attr_changes {
            for value in [before, after].into_iter().flatten() {
                if decode_record(value).is_none() {
                    return Err(Error::InvalidArgument(format!(
                        "edge ({u:?}, {v:?}): attribute {k:?} is not a parallel edge record; the \
                         attributes of a multigraph's edges are its parallel edges"
                    )));
                }
            }
            pairs.entry(pair(u, v)).or_default().push((k, after));
        }
        let mut listed = HashSet::new();
        let edges = changes
            .added_edges
            .iter()
            .map(|(u, v, _)| (u, v))
            .chain(changes.removed_edges.iter().map(|(u, v, _)| (u, v)))
            .chain(changes.weight_changes.iter().map(|(u, v, ..)| (u, v)));
        for (u, v) in edges {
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
            let connected = self.has_node(&u) && self.has_node(&v) && self.has_edge(&u, &v);
            let mut weights: BTreeMap<Arc<str>, u64> = BTreeMap::new();
            let now = if connected {
                for (k, value) in self.edge_attrs(&u, &v)?.iter() {
                    if let Some((w, _)) = decode_record(value) {
                        weights.insert(k.clone(), w);
                    }
                }
                Some(self.weight(&u, &v)?)
            } else {
                None
            };
            for (k, after) in records {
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

/// The parallel edges stored in `records` (the attributes of the projected edge `(u, v)`).
fn expand(u: &str, v: &str, directed: bool, records: &Attrs) -> Vec<ParallelEdge> {
    let (u, v): (Arc<str>, Arc<str>) = if directed || u <= v {
        (u.into(), v.into())
    } else {
        (v.into(), u.into())
    };
    records
        .iter()
        .filter_map(|(key, value)| {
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
