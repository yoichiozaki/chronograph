//! Change sets, ``Diff``, and what makes, merges and replays them.

use std::sync::Arc;

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::PyList;

use crate::arg::Items;
use crate::attrs::{check_key, option_to_py, to_value};
use crate::cancel::{Compute, Objects, list};
use crate::resolve::Resolve;
use crate::{
    IntoPyResult, PySnapshot, arg, attrs, check_arity, check_id, check_weight, edges_to_list,
    extract_triple, names_to_list,
};

/// Net difference between two snapshots of one lineage (see diff()): nodes, edges, weights and
/// attributes. Usable as a change set for Graph.apply_diff(). Lists produced by diff() are sorted
/// by node IDs (attribute changes then by key), with undirected edges reported as u <= v; a Diff
/// constructed directly keeps the given order.
#[pyclass(name = "Diff", module = "chronograph", frozen, weakref)]
pub(crate) struct PyDiff {
    /// Shared, so that native work on a change set (replay, composition, inversion) can take a
    /// handle in O(1) and run with the interpreter detached.
    pub(crate) inner: Arc<core::GraphDiff>,
}

impl From<core::GraphDiff> for PyDiff {
    fn from(inner: core::GraphDiff) -> Self {
        PyDiff {
            inner: Arc::new(inner),
        }
    }
}

/// The seven lists of a Diff, in constructor order (pickling).
type DiffLists<'py> = (
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
);

/// The entries of one list of a change set, each made by `read` before the next is asked for.
fn extract_entries<'py, T>(
    entries: Items<'py>,
    read: impl Fn(&Bound<'py, PyAny>, &Objects) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    let mut out = Vec::new();
    if let Some(entries) = entries.given() {
        let objects = Objects::default();
        let mut iter = entries.try_iter()?;
        while let Some(entry) = objects.read(entries.py(), &mut iter)? {
            out.push(read(&entry?, &objects)?);
        }
    }
    Ok(out)
}

fn extract_name(entry: &Bound<'_, PyAny>, _: &Objects) -> PyResult<Arc<str>> {
    Ok(check_id(entry, "node id")?.into())
}

fn extract_weighted(entry: &Bound<'_, PyAny>, _: &Objects) -> PyResult<core::WeightedEdge> {
    let (u, v, w) = extract_triple(entry)?;
    Ok((u.into(), v.into(), w))
}

/// An attribute value of a change entry: None means "not set".
fn extract_slot(obj: &Bound<'_, PyAny>, objects: &Objects) -> PyResult<Option<core::Value>> {
    if obj.is_none() {
        Ok(None)
    } else {
        to_value(obj, 0, objects).map(Some)
    }
}

impl PyDiff {
    fn node_attr_list<'py>(
        &self,
        py: Python<'py>,
        value: attrs::ValueToPy<'py>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (node, key, old, new) in &self.inner.node_attr_changes {
            objects.next(py)?;
            out.append((
                &**node,
                &**key,
                option_to_py(py, old, value)?,
                option_to_py(py, new, value)?,
            ))?;
        }
        Ok(out)
    }

    fn edge_attr_list<'py>(
        &self,
        py: Python<'py>,
        value: attrs::ValueToPy<'py>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (u, v, key, old, new) in &self.inner.edge_attr_changes {
            objects.next(py)?;
            out.append((
                &**u,
                &**v,
                &**key,
                option_to_py(py, old, value)?,
                option_to_py(py, new, value)?,
            ))?;
        }
        Ok(out)
    }
}

#[pymethods]
impl PyDiff {
    /// A change set from explicit lists: node IDs, ``(u, v, weight)`` triples,
    /// ``(u, v, old_weight, new_weight)`` quadruples, ``(node, key, old, new)`` node attribute
    /// changes and ``(u, v, key, old, new)`` edge attribute changes (None = not set). Validation
    /// of the content (duplicates, conflicts) happens when it is applied.
    #[new]
    #[pyo3(
        signature = (added_nodes = Items::LEFT_OUT, removed_nodes = Items::LEFT_OUT, added_edges = Items::LEFT_OUT, removed_edges = Items::LEFT_OUT, weight_changes = Items::LEFT_OUT, node_attr_changes = Items::LEFT_OUT, edge_attr_changes = Items::LEFT_OUT),
        text_signature = "(added_nodes=(), removed_nodes=(), added_edges=(), removed_edges=(), weight_changes=(), node_attr_changes=(), edge_attr_changes=())"
    )]
    fn new(
        added_nodes: Items<'_>,
        removed_nodes: Items<'_>,
        added_edges: Items<'_>,
        removed_edges: Items<'_>,
        weight_changes: Items<'_>,
        node_attr_changes: Items<'_>,
        edge_attr_changes: Items<'_>,
    ) -> PyResult<Self> {
        let weight_changes = extract_entries(weight_changes, |entry, _| {
            check_arity(
                entry,
                4,
                "weight changes must be (u, v, old_weight, new_weight)",
            )?;
            Ok((
                check_id(&entry.get_item(0)?, "u")?.into(),
                check_id(&entry.get_item(1)?, "v")?.into(),
                check_weight(&entry.get_item(2)?)?,
                check_weight(&entry.get_item(3)?)?,
            ))
        })?;
        Ok(PyDiff::from(core::GraphDiff {
            added_nodes: extract_entries(added_nodes, extract_name)?,
            removed_nodes: extract_entries(removed_nodes, extract_name)?,
            added_edges: extract_entries(added_edges, extract_weighted)?,
            removed_edges: extract_entries(removed_edges, extract_weighted)?,
            weight_changes,
            node_attr_changes: extract_entries(node_attr_changes, |entry, objects| {
                check_arity(
                    entry,
                    4,
                    "node attribute changes must be (node, key, old, new)",
                )?;
                Ok((
                    check_id(&entry.get_item(0)?, "node id")?.into(),
                    check_key(&entry.get_item(1)?)?.into(),
                    extract_slot(&entry.get_item(2)?, objects)?,
                    extract_slot(&entry.get_item(3)?, objects)?,
                ))
            })?,
            edge_attr_changes: extract_entries(edge_attr_changes, |entry, objects| {
                check_arity(
                    entry,
                    5,
                    "edge attribute changes must be (u, v, key, old, new)",
                )?;
                Ok((
                    check_id(&entry.get_item(0)?, "u")?.into(),
                    check_id(&entry.get_item(1)?, "v")?.into(),
                    check_key(&entry.get_item(2)?)?.into(),
                    extract_slot(&entry.get_item(3)?, objects)?,
                    extract_slot(&entry.get_item(4)?, objects)?,
                ))
            })?,
        }))
    }

    fn __reduce__<'py>(slf: &Bound<'py, Self>) -> PyResult<(Bound<'py, PyAny>, DiffLists<'py>)> {
        let me = slf.get();
        let py = slf.py();
        Ok((
            slf.get_type().into_any(),
            (
                me.added_nodes(py)?,
                me.removed_nodes(py)?,
                me.added_edges(py)?,
                me.removed_edges(py)?,
                me.weight_changes(py)?,
                me.node_attr_list(py, attrs::value_to_pickle)?,
                me.edge_attr_list(py, attrs::value_to_pickle)?,
            ),
        ))
    }

    /// Nodes present only in the new snapshot.
    #[getter]
    fn added_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &self.inner.added_nodes)
    }

    /// Nodes present only in the old snapshot.
    #[getter]
    fn removed_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &self.inner.removed_nodes)
    }

    /// (u, v, weight) edges present only in the new snapshot.
    #[getter]
    fn added_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        edges_to_list(py, &self.inner.added_edges)
    }

    /// (u, v, weight) edges present only in the old snapshot.
    #[getter]
    fn removed_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        edges_to_list(py, &self.inner.removed_edges)
    }

    /// (u, v, old_weight, new_weight) for edges present in both with different weights.
    #[getter]
    fn weight_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        list(
            py,
            self.inner
                .weight_changes
                .iter()
                .map(|(u, v, a, b)| (&**u, &**v, *a, *b)),
        )
    }

    /// (node, key, old, new) for node attributes that differ; None means not set (attributes
    /// of added or removed nodes are listed too).
    #[getter]
    fn node_attr_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.node_attr_list(py, attrs::value_to_py)
    }

    /// (u, v, key, old, new) for edge attributes that differ; None means not set (attributes
    /// of added or removed edges are listed too).
    #[getter]
    fn edge_attr_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.edge_attr_list(py, attrs::value_to_py)
    }

    /// Whether both snapshots have identical logical content.
    #[getter]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The change set that undoes this one (``diff(new, old)`` for ``diff(old, new)``).
    fn inverse(&self, py: Python<'_>) -> PyResult<PyDiff> {
        let d = self.inner.clone();
        Ok(PyDiff::from(py.compute(move || d.inverse())?))
    }

    /// The net change of applying this change set and then ``other``, sorted like diff()
    /// output; entries that cancel out disappear. ``directed`` tells how to match edges (for
    /// undirected graphs (u, v) and (v, u) are one edge). InvalidValueError if ``other`` does not
    /// start where this one ends, or if a change set lists a key twice. Set ``multigraph=True``
    /// to compose parallel-edge records without their optional projected edges.
    #[pyo3(signature = (other, *, directed, multigraph=false))]
    fn then(
        &self,
        py: Python<'_>,
        other: PyRef<'_, PyDiff>,
        directed: bool,
        multigraph: bool,
    ) -> PyResult<PyDiff> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let inner = py
            .compute(move || {
                if multigraph {
                    a.then_multigraph(&b, directed)
                } else {
                    a.then(&b, directed)
                }
            })
            .py()?;
        Ok(PyDiff::from(inner))
    }

    fn __len__(&self) -> usize {
        self.inner.len()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other.cast::<PyDiff>().is_ok_and(|o| {
            let other = &o.get().inner;
            Arc::ptr_eq(other, &self.inner) || other == &self.inner
        })
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        let d = &self.inner;
        format!(
            "Diff(added_nodes={}, removed_nodes={}, added_edges={}, removed_edges={}, weight_changes={}, node_attr_changes={}, edge_attr_changes={})",
            d.added_nodes.len(),
            d.removed_nodes.len(),
            d.added_edges.len(),
            d.removed_edges.len(),
            d.weight_changes.len(),
            d.node_attr_changes.len(),
            d.edge_attr_changes.len()
        )
    }
}

/// The rule for nodes that ``implied_nodes`` asks for.
pub(crate) fn rule(implied_nodes: bool) -> core::Nodes {
    if implied_nodes {
        core::Nodes::Implied
    } else {
        core::Nodes::Explicit
    }
}

/// Structural diff old -> new for two snapshots of the same lineage (any relation, including
/// siblings and reverse direction). LineageError for unrelated lineages.
#[pyfunction]
pub(crate) fn diff(
    py: Python<'_>,
    old: PyRef<'_, PySnapshot>,
    new: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (old.inner.clone(), new.inner.clone());
    let inner = py.compute(move || core::diff(&a, &b)).py()?;
    Ok(PyDiff::from(inner))
}

/// Net changes made on ``theirs`` since its lowest common ancestor with ``ours``
/// (``common_ancestor``), which knows parents only. ``merge_changes`` tells what a merge changes,
/// also where the two have been merged before. LineageError for unrelated lineages.
#[pyfunction]
pub(crate) fn diff_since_common_ancestor(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (ours.inner.clone(), theirs.inner.clone());
    let inner = py
        .compute(move || core::diff_since_common_ancestor(&a, &b))
        .py()?;
    Ok(PyDiff::from(inner))
}

/// Three-way merge: a new snapshot whose only parent is ``ours`` and which also contains what
/// ``theirs`` has changed since the version that the two have in common. A node, edge or attribute
/// changed on one side takes that side's value; identical changes agree; different changes on both
/// sides, or a combination that is not a valid graph, raise MergeConflictError (with
/// ``.conflicts``). LineageError for versions without a common ancestor. ``timestamp`` is the merge
/// commit's optional timestamp in ``-2**63..=2**63 - 1`` (not earlier than the time of ``ours``).
///
/// The merge commit records ``theirs`` and contains it from then on, with its history: ``revert``
/// can undo the commits it brought in, and a Repository stores them with it. A merge starts from
/// the latest version that both sides contain (``merge_bases``). So a branch can be merged again
/// and again: only what is new comes, and what ``ours`` has undone since stays undone (to have it
/// after all, revert the commit that undid it). ``merge_changes`` tells beforehand what a merge
/// changes. LimitExceededError if two branches have merged each other about 100 times and both had
/// changed one element each time, without a conflict.
///
/// Always pass ``implied_nodes=True`` for versions that hold RDF: then nodes follow from their edges
/// (see ``Graph.apply_diff``), and only what the two sides have done with single triples and single
/// annotations counts. Two versions without isolated nodes give a merge without them, so
/// ``rdf.serialize`` can write it, and ``merge(theirs, ours)`` gives the same content or conflicts as
/// well.
///
/// ``resolve`` settles conflicts instead of raising them; everything else is merged as before.
/// ``"ours"`` or ``"theirs"`` lets that side win every conflict. A function is called with each
/// ``Conflict`` and returns ``"ours"``, ``"theirs"``, a value of its own (``conflict.settle(value)``), or
/// None to leave it: then MergeConflictError lists what is left. Its exceptions come through. Where one
/// side has removed a node or an edge that the other one has changed or linked to, the removal wins or
/// loses as a whole: if it wins, all of that goes, too, and if it loses, the element is there as the
/// other side has it, with its attributes, and a node with those of its edges whose other end is there.
/// So ``merge(a, b, resolve="ours")`` has the content of ``merge(b, a, resolve="theirs")``.
#[pyfunction]
#[pyo3(signature = (
    ours, theirs, message = "", *, timestamp = None, implied_nodes = false, resolve = None
))]
pub(crate) fn merge(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
    message: &str,
    #[pyo3(from_py_with = arg::timestamp)] timestamp: Option<i64>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let (a, b, message) = (
        ours.inner.clone(),
        theirs.inner.clone(),
        message.to_string(),
    );
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::merge_with(&a, &b, &message, timestamp, options)
        })?;
    Ok(PySnapshot::from(inner))
}

/// What a merge of ``theirs`` into ``ours`` changes in ``ours``, as a Diff: ``diff(ours, merge(ours,
/// theirs))``, or what the merge cannot decide. A change that is a conflict begins at the value
/// that the two sides started from and not at the one in ``ours``. So ``Graph.apply_diff`` of it on
/// a branch of ``ours`` gives the content of the merge or raises its conflicts. LineageError for
/// versions without a common ancestor.
///
/// With ``implied_nodes=True`` (always for RDF), the same holds for ``merge`` and
/// ``Graph.apply_diff`` with that option. The nodes in the Diff are those that come and go with
/// everything else in it that is no conflict.
///
/// ``resolve`` is that of ``merge``: the Diff is what a merge with it changes, without conflicts, or
/// MergeConflictError lists what it leaves open.
#[pyfunction]
#[pyo3(signature = (ours, theirs, *, implied_nodes = false, resolve = None))]
pub(crate) fn merge_changes(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyDiff> {
    let (a, b) = (ours.inner.clone(), theirs.inner.clone());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::merge_changes_with(&a, &b, options)
        })?;
    Ok(PyDiff::from(inner))
}

/// Version IDs of the versions that a merge of ``a`` and ``b`` starts from: those that both contain
/// and that no other such version contains. A version contains itself, the history of its parent
/// and, for a merge, the history of the version it merged. That is one version as a rule, and the
/// ``common_ancestor`` if neither side has merged anything since. There are several, newest first,
/// where branches have merged each other and neither merge contains the other one; then every
/// element starts from what a merge of these versions would give it. LineageError if there is
/// none.
#[pyfunction]
pub(crate) fn merge_bases(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
) -> PyResult<Vec<String>> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let bases = py.compute(move || core::merge_bases(&a, &b)).py()?;
    Ok(bases.iter().map(ToString::to_string).collect())
}

/// Version ID of the lowest common ancestor of two snapshots of one lineage (one of them if it
/// is an ancestor of the other). It knows parents only; ``merge_bases`` follows merges, too.
/// LineageError for unrelated lineages.
#[pyfunction]
pub(crate) fn common_ancestor(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
) -> PyResult<String> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let found = py.compute(move || core::common_ancestor(&a, &b)).py()?;
    Ok(found.to_string())
}

/// Replays the commits of ``snapshot`` that ``onto`` does not contain on top of ``onto``, oldest
/// first, keeping their messages and timestamps; returns the new tip (``onto`` itself when there is
/// nothing to replay). Those are the commits after the common ancestor, without the ones that
/// ``onto`` has got through a merge. A merge among them is made again and brings what the new base
/// does not have yet. ReplayConflictError (with ``.version_id`` and ``.conflicts``) names the first
/// commit that does not apply; TimeOrderError the first whose timestamp would precede the time of its new
/// parent, unless ``times="move"`` gives it that time (see ``Repository.publish``). The original versions
/// are unchanged. ``implied_nodes=True`` (always for RDF) lets nodes
/// follow from their edges, see ``Graph.apply_diff``; a merge that needs it is made again like that
/// in any case. ``resolve`` settles the conflicts of each commit as in ``merge``: ``"ours"`` is what the
/// new base has by then, and ``"theirs"`` the commit that is replayed.
#[pyfunction]
#[pyo3(signature = (snapshot, onto, *, implied_nodes = false, resolve = None, times = "keep"))]
pub(crate) fn rebase(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    onto: PyRef<'_, PySnapshot>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
    times: &str,
) -> PyResult<PySnapshot> {
    let times = crate::resolve::times(times)?;
    let (a, b) = (snapshot.inner.clone(), onto.inner.clone());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::rebase_with(&a, &b, options.with_times(times))
        })?;
    Ok(PySnapshot::from(inner))
}

/// Corrects version ``version_id`` of ``snapshot``'s history: a new commit on top of it applies
/// ``changes`` (a Diff, three-way rule) with ``message``, and the later commits up to
/// ``snapshot`` are replayed on it (see ``rebase``). Returns the corrected tip; the original
/// history is unchanged. ``implied_nodes=True`` (always for RDF) lets nodes follow from their edges
/// for both, see ``Graph.apply_diff``. ``resolve`` settles the conflicts of the correction and of the
/// commits after it as in ``merge`` and ``rebase``.
#[pyfunction]
#[pyo3(signature = (
    snapshot, version_id, changes, message = "amend", *, implied_nodes = false, resolve = None
))]
pub(crate) fn amend(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    version_id: &str,
    changes: PyRef<'_, PyDiff>,
    message: &str,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let id = version_id.parse::<core::VersionId>().py()?;
    let (s, d, m) = (
        snapshot.inner.clone(),
        changes.inner.clone(),
        message.to_owned(),
    );
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, s.is_multigraph(), move |options| {
            core::amend_with(&s, id, &d, &m, options)
        })?;
    Ok(PySnapshot::from(inner))
}

/// Undoes commit ``version_id`` with a new commit on top of ``snapshot``: the inverse of that
/// commit's own changes, ``diff(commit, parent)``, applied with the three-way rule (later changes
/// to the same elements raise MergeConflictError). The commit is ``snapshot`` itself, an
/// ancestor, or one that a merge brought in (in the history of a version merged into
/// ``snapshot`` or an ancestor). LineageError for a commit of another lineage or one
/// ``snapshot`` does not contain; InvalidValueError for the root. ``implied_nodes=True`` (always for
/// RDF) lets nodes follow from their edges, see ``Graph.apply_diff``: a commit that has introduced a
/// term can be undone although later triples use it, and the term stays with them. ``resolve`` settles
/// conflicts as in ``merge``: ``"ours"`` keeps what is there now, and ``"theirs"`` brings back what was
/// there before the commit.
#[pyfunction]
#[pyo3(signature = (
    snapshot, version_id, message = "revert", *, implied_nodes = false, resolve = None
))]
pub(crate) fn revert(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    version_id: &str,
    message: &str,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let id = version_id.parse::<core::VersionId>().py()?;
    let (s, m) = (snapshot.inner.clone(), message.to_owned());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, s.is_multigraph(), move |options| {
            core::revert_with(&s, id, &m, options)
        })?;
    Ok(PySnapshot::from(inner))
}

/// Structural diff old -> new by comparing content: works for snapshots of any lineages (for
/// example after Snapshot.from_bytes()), with the same result as diff() within one lineage.
/// O(n log n + m), plus O(m log(d + 1)) for maximum degree d and the size of the
/// attributes if either snapshot has attributes. GraphKindError for different graph kinds.
#[pyfunction]
pub(crate) fn diff_by_content(
    py: Python<'_>,
    old: PyRef<'_, PySnapshot>,
    new: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (old.inner.clone(), new.inner.clone());
    let inner = py.compute(move || core::diff_by_content(&a, &b)).py()?;
    Ok(PyDiff::from(inner))
}
