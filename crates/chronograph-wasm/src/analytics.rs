//! The analytics indexes of the protocol: strong components, triangles, core numbers, maximum
//! flows, minimum spanning forests and dominator trees (built with `index`, moved with
//! `index_at`, read with `index_read`).

use chronograph_core::{
    CoreNumbers, Dominators, MaxFlow, Snapshot, SpanningForest, StrongComponents, Triangles,
    UpdateMode,
};

use crate::api::{Index, policy};
use crate::args::Args;
use crate::convert::{ApiError, uint};
use crate::json::{Json, obj};
use crate::library::ToJson;

/// `index` with one of the kinds of this module; `None` for another one.
pub(crate) fn build(kind: &str, s: &Snapshot, a: &Args<'_>) -> Result<Option<Index>, ApiError> {
    Ok(Some(match kind {
        "strong_components" => {
            Index::StrongComponents(StrongComponents::build_with(s, policy(a)?)?)
        }
        "triangles" => Index::Triangles(Triangles::build_with(s, policy(a)?)?),
        "core_numbers" => Index::CoreNumbers(CoreNumbers::build_with(s, policy(a)?)?),
        "max_flow" => {
            let (source, sink) = (a.str("source")?, a.str("sink")?);
            Index::MaxFlow(MaxFlow::build_with(s, source, sink, policy(a)?)?)
        }
        "spanning_forest" => Index::SpanningForest(SpanningForest::build_with(s, policy(a)?)?),
        "dominators" => {
            let root = a.str("root")?;
            Index::Dominators(Dominators::build_with(s, root, policy(a)?)?)
        }
        _ => return Ok(None),
    }))
}

/// The named fields of the statistics of an index.
macro_rules! stats {
    ($stats:expr; $($field:ident),+) => {{
        let stats = $stats;
        obj([$((stringify!($field), stats.$field.to_json())),+])
    }};
}

/// The summary of an index: what all kinds have, and in between the entries of this one.
fn summary<const N: usize>(
    handle: u64,
    kind: &str,
    (s, mode): (&Snapshot, UpdateMode),
    own: [(&str, Json); N],
    stats: Json,
) -> Json {
    let mut entries = vec![
        ("index".to_string(), uint(u128::from(handle))),
        ("kind".to_string(), Json::Str(kind.to_string())),
        ("version".to_string(), Json::Str(s.version_id().to_string())),
        ("mode".to_string(), Json::Str(mode.as_str().to_string())),
    ];
    entries.extend(own.map(|(key, value)| (key.to_string(), value)));
    entries.push(("stats".to_string(), stats));
    Json::Obj(entries)
}

pub(crate) fn strong_components_summary(handle: u64, c: &StrongComponents) -> Json {
    summary(
        handle,
        "strong_components",
        (c.snapshot(), c.mode()),
        [("component_count", c.component_count().to_json())],
        stats!(c.stats(); reason, version_steps, changed_edges, scanned_edges, added_nodes,
            removed_nodes, ordered_insertions, searched_insertions, merged_components,
            relabelled_components, verified_removals, tree_repairs, recomputed_components,
            find_steps, copied_blocks),
    )
}

pub(crate) fn triangles_summary(handle: u64, t: &Triangles) -> Json {
    summary(
        handle,
        "triangles",
        (t.snapshot(), t.mode()),
        [("triangle_count", t.triangle_count().to_json())],
        stats!(t.stats(); reason, version_steps, changed_edges, scanned_edges, inserted_edges,
            removed_edges, changed_triangles, changed_nodes, copied_blocks),
    )
}

pub(crate) fn core_numbers_summary(handle: u64, c: &CoreNumbers) -> Json {
    summary(
        handle,
        "core_numbers",
        (c.snapshot(), c.mode()),
        [("degeneracy", c.degeneracy().to_json())],
        stats!(c.stats(); reason, version_steps, changed_edges, scanned_edges, inserted_edges,
            removed_edges, candidates, promoted, demoted, relabeled_nodes, copied_blocks),
    )
}

pub(crate) fn max_flow_summary(handle: u64, f: &MaxFlow) -> Json {
    summary(
        handle,
        "max_flow",
        (f.snapshot(), f.mode()),
        [
            ("source", f.source().to_json()),
            ("sink", f.sink().to_json()),
            ("value", f.value().to_json()),
        ],
        stats!(f.stats(); reason, version_steps, changed_edges, scanned_edges, phases,
            augmenting_paths, repaired_pairs, reused_cut, copied_blocks),
    )
}

pub(crate) fn spanning_forest_summary(handle: u64, f: &SpanningForest) -> Json {
    summary(
        handle,
        "spanning_forest",
        (f.snapshot(), f.mode()),
        [
            ("edge_count", f.edge_count().to_json()),
            ("total_weight", f.total_weight().to_json()),
        ],
        stats!(f.stats(); reason, version_steps, changed_edges, scanned_edges, tree_steps,
            inserted_edges, removed_edges, swapped_edges, reconnected_edges, copied_blocks),
    )
}

pub(crate) fn dominators_summary(handle: u64, d: &Dominators) -> Json {
    summary(
        handle,
        "dominators",
        (d.snapshot(), d.mode()),
        [
            ("root", d.root().to_json()),
            ("reachable_count", d.reachable_count().to_json()),
        ],
        stats!(d.stats(); reason, version_steps, changed_edges, scanned_edges,
            searched_insertions, affected_nodes, moved_nodes, reached_nodes, recomputed_regions,
            recomputed_nodes, lost_nodes, copied_blocks),
    )
}

/// What a read of an index is about.
enum About<'a> {
    All,
    Node(&'a str),
    Two(&'a str, &'a str),
}

/// The fields `node` and `other`; the second one needs the first.
fn about<'a>(a: &Args<'a>) -> Result<About<'a>, ApiError> {
    Ok(match a.opt_str("other")? {
        Some(other) => About::Two(a.str("node")?, other),
        None => a.opt_str("node")?.map_or(About::All, About::Node),
    })
}

pub(crate) fn read_strong_components(c: &StrongComponents, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match about(a)? {
        About::All => obj([
            ("components", c.components().to_json()),
            ("component_count", c.component_count().to_json()),
        ]),
        About::Node(node) => obj([
            ("component_size", c.component_size(node)?.to_json()),
            ("representative", c.representative(node)?.to_json()),
        ]),
        About::Two(u, v) => obj([
            ("strongly_connected", c.strongly_connected(u, v)?.to_json()),
            ("reaches", c.reaches(u, v)?.to_json()),
        ]),
    })
}

pub(crate) fn read_triangles(t: &Triangles, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match a.opt_str("node")? {
        Some(node) => obj([
            ("triangles", t.triangles(node)?.to_json()),
            ("clustering", t.clustering(node)?.to_json()),
        ]),
        None => obj([
            ("triangles", t.node_triangles().to_json()),
            ("triangle_count", t.triangle_count().to_json()),
        ]),
    })
}

pub(crate) fn read_core_numbers(c: &CoreNumbers, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match a.opt_str("node")? {
        Some(node) => obj([("core_number", c.core_number(node)?.to_json())]),
        None => obj([
            ("core_numbers", c.core_numbers().to_json()),
            ("degeneracy", c.degeneracy().to_json()),
        ]),
    })
}

pub(crate) fn read_max_flow(f: &MaxFlow, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match a.opt_str("node")? {
        Some(node) => obj([("on_source_side", f.on_source_side(node)?.to_json())]),
        None => obj([
            ("value", f.value().to_json()),
            ("source_side", f.source_side().to_json()),
            ("cut_edges", f.cut_edges().to_json()),
            ("flow", f.flow().to_json()),
        ]),
    })
}

pub(crate) fn read_spanning_forest(f: &SpanningForest, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match about(a)? {
        About::All => obj([
            ("edges", f.edges().to_json()),
            ("total_weight", f.total_weight().to_json()),
        ]),
        About::Node(node) => {
            let mut edges = Vec::new();
            for (id, weight) in f.snapshot().neighbors(node)? {
                if f.in_forest(node, &id)? {
                    edges.push((id, weight));
                }
            }
            obj([("neighbors", edges.to_json())])
        }
        About::Two(u, v) => obj([("in_forest", f.in_forest(u, v)?.to_json())]),
    })
}

pub(crate) fn read_dominators(d: &Dominators, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(match about(a)? {
        About::All => obj([
            ("tree", d.tree().to_json()),
            ("reachable_count", d.reachable_count().to_json()),
        ]),
        About::Node(node) => obj([
            ("reachable", d.is_reachable(node)?.to_json()),
            ("idom", d.idom(node)?.to_json()),
        ]),
        About::Two(u, v) => obj([("dominates", d.dominates(u, v)?.to_json())]),
    })
}
