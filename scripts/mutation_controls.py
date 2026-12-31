#!/usr/bin/env python3
"""Deliberate mutation controls, run in a disposable copy of the sources.

Each mutation re-introduces one realistic defect and must be caught by one specific named test
(``crates/chronograph-core/tests/controls.rs``, the repositories in
``crates/chronograph-core/tests/repository.rs``, the replication tests in
``crates/chronograph-core/tests/remote.rs``, the new histories in
``crates/chronograph-core/tests/without_history.rs``, Datalog's values in
``crates/chronograph-core/tests/datalog.rs``, SPARQL in
``crates/chronograph-core/tests/{sparql,standing_sparql}.rs``, the core crate's unit tests (storage,
arithmetic, RDF, SPARQL, ontologies), or the WebAssembly crate's unit tests). The
original checkout is never modified. The script also runs the quick property campaign against
one mutant to show that the campaign detects it and writes a minimized failure report.

To compile takes a hundred times as long as to run one test, so the mutants share one build. There, a function
that a mutation changes has two bodies, the original one and the changed one, and the environment variable
CHRONOGRAPH_MUTANT says which mutant a process is. Without it every named test must pass. A mutation that
changes something else than the body of one function has a build of its own.

POSIX:       python3 scripts/mutation_controls.py
PowerShell:  python scripts\\mutation_controls.py

``--match sparql`` runs only the mutations whose name, file or test contains the text.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
from collections.abc import Callable, Collection, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import parallel_cargo_test
import verify
from rust_bodies import Body, function_bodies

ROOT = verify.ROOT


def shared(a: str, b: str) -> int:
    """How many characters two texts have in common at their start."""
    return next((at for at, (x, y) in enumerate(zip(a, b, strict=False)) if x != y), min(len(a), len(b)))


@dataclass(frozen=True)
class Mutation:
    name: str
    file: str
    old: str
    new: str
    test: str
    # The test binary: a `--test` target of `package`, or "lib" for its unit tests.
    package: str = "chronograph-core"
    target: str = "controls"
    # What else the file or its modules must contain, because `new` changes it while the program runs.
    about: tuple[str, ...] = ()

    @property
    def binary(self) -> tuple[str, str]:
        return self.package, self.target

    def command(self) -> list[str]:
        """Builds and runs the test alone."""
        return ["cargo", "test", "--locked", "-p", self.package, *selection([self.target]), "--", "--exact", self.test]

    def change(self, text: str) -> tuple[int, int, str]:
        """What the mutation does to the text of its file: where the characters that go begin and end, and those that
        come. What `old` and `new` have in common at their start and at their end stays."""
        at = text.index(self.old)
        first = shared(self.old, self.new)
        last = shared(self.old[first:][::-1], self.new[first:][::-1])
        return at + first, at + len(self.old) - last, self.new[first : len(self.new) - last]


def selection(targets: Collection[str]) -> list[str]:
    """The arguments of cargo that select these test binaries."""
    return [x for t in sorted(targets) for x in (["--lib"] if t == "lib" else ["--test", t])]


SSSP = "crates/chronograph-core/src/sssp.rs"
CONN = "crates/chronograph-core/src/connectivity.rs"
DSU = "crates/chronograph-core/src/dsu.rs"
MERGE = "crates/chronograph-core/src/merge.rs"
RESOLVE = "crates/chronograph-core/src/resolve.rs"
DECIDED = "crates/chronograph-core/src/decided.rs"
AGAIN = "crates/chronograph-core/src/decided/again.rs"
TRAVEL = "crates/chronograph-core/src/travel.rs"
SPANS = "crates/chronograph-core/src/spans.rs"
STRONG = "crates/chronograph-core/src/strong.rs"
TRIANGLES = "crates/chronograph-core/src/triangles.rs"
CORES = "crates/chronograph-core/src/cores.rs"
FLOW = "crates/chronograph-core/src/flow.rs"
MSF = "crates/chronograph-core/src/msf.rs"
DOMINATORS = "crates/chronograph-core/src/dominators.rs"
GRAPH = "crates/chronograph-core/src/graph.rs"
BULK = "crates/chronograph-core/src/bulk.rs"
ADJACENCY = "crates/chronograph-core/src/adjacency.rs"
SYMBOLS = "crates/chronograph-core/src/symbols.rs"
ORDER = "crates/chronograph-core/src/order.rs"
DIFF = "crates/chronograph-core/src/diff.rs"
REAL = "crates/chronograph-core/src/algorithms/real.rs"
OPERATORS = "crates/chronograph-core/src/algorithms/operators.rs"
TEMPORAL = "crates/chronograph-core/src/algorithms/temporal.rs"
ORDERED_NUMBERS = "crates/chronograph-core/src/algorithms/ordered/mod.rs"
ORDERED_PATHS = "crates/chronograph-core/src/algorithms/ordered/paths.rs"
ORDERED_SIMPLE = "crates/chronograph-core/src/algorithms/ordered/simple.rs"
ORDERED_VERSION = "crates/chronograph-core/src/algorithms/ordered/version.rs"
ORDERED_CLIQUES = "crates/chronograph-core/src/algorithms/ordered/cliques.rs"
ORDERED_CYCLES = "crates/chronograph-core/src/algorithms/ordered/cycles.rs"
ORDERED_EDGES = "crates/chronograph-core/src/algorithms/ordered/edges.rs"
ORDERED_DAG = "crates/chronograph-core/src/algorithms/ordered/dag.rs"
ORDERED_POWER = "crates/chronograph-core/src/algorithms/ordered/power.rs"
ORDERED_BETWEENNESS = "crates/chronograph-core/src/algorithms/ordered/betweenness.rs"
FILES = "crates/chronograph-core/src/repo/files.rs"
OBJECTS = "crates/chronograph-core/src/repo/objects.rs"
REFS = "crates/chronograph-core/src/repo/refs.rs"
PUBLISH = "crates/chronograph-core/src/repo/publish.rs"
TRANSFER = "crates/chronograph-core/src/repo/transfer.rs"
GC = "crates/chronograph-core/src/repo/gc.rs"
REMOTE_CLIENT = "crates/chronograph-core/src/remote/client.rs"
REMOTE_PACED = "crates/chronograph-core/src/remote/paced.rs"
REMOTE_OPTIONS = "crates/chronograph-core/src/remote/server/options.rs"
REMOTE_PROTOCOL = "crates/chronograph-core/src/remote/server/protocol.rs"
MULTI = "crates/chronograph-core/src/multi.rs"
QUERY = "crates/chronograph-core/src/query/matcher.rs"
QUERY_UPDATE = "crates/chronograph-core/src/query/update.rs"
QUERY_STORE = "crates/chronograph-core/src/query/store.rs"
QUERY_API = "crates/chronograph-core/src/query/mod.rs"
QUERY_SYNTAX = "crates/chronograph-core/src/query/syntax.rs"
QUERY_EVAL = "crates/chronograph-core/src/query/eval.rs"
QUERY_SEEK = "crates/chronograph-core/src/query/seek.rs"
QUERY_SEEK_PLAN = "crates/chronograph-core/src/query/seek/plan.rs"
QUERY_SEEK_SURE = "crates/chronograph-core/src/query/seek/sure.rs"
QUERY_PLAN = "crates/chronograph-core/src/query/exec.rs"
LOOKUP = "crates/chronograph-core/src/lookup.rs"
INCREMENTAL = "crates/chronograph-core/src/incremental.rs"
WASM_CONVERT = "crates/chronograph-wasm/src/convert.rs"
WASM_API = "crates/chronograph-wasm/src/api.rs"
BIGINT = "crates/chronograph-core/src/bigint.rs"
LP = "crates/chronograph-core/src/lp/mod.rs"
SIMPLEX = "crates/chronograph-core/src/lp/simplex.rs"
LIFT = "crates/chronograph-core/src/lp/lift.rs"
MULTICOMMODITY = "crates/chronograph-core/src/algorithms/multicommodity.rs"
GENERATORS = "crates/chronograph-core/src/algorithms/generators.rs"
ISOMORPHISM = "crates/chronograph-core/src/algorithms/isomorphism.rs"
STATS = "crates/chronograph-core/src/algorithms/stats.rs"
DATALOG = "crates/chronograph-core/src/datalog/eval.rs"
DATALOG_API = "crates/chronograph-core/src/datalog/mod.rs"
DATALOG_CHANGES = "crates/chronograph-core/src/datalog/changes.rs"
DATALOG_EDB = "crates/chronograph-core/src/datalog/edb.rs"
DATALOG_FORECAST = "crates/chronograph-core/src/datalog/forecast.rs"
DATALOG_SYNTAX = "crates/chronograph-core/src/datalog/syntax.rs"
RDF_BLANK = "crates/chronograph-core/src/rdf/blank.rs"
RDF_CANON = "crates/chronograph-core/src/rdf/canon.rs"
RDF_DATASET = "crates/chronograph-core/src/rdf/dataset.rs"
RDF_GRAPHS = "crates/chronograph-core/src/rdf/graphs.rs"
RDF_MAPPING = "crates/chronograph-core/src/rdf/mapping.rs"
RDF_TERM = "crates/chronograph-core/src/rdf/term.rs"
RDF_LEX = "crates/chronograph-core/src/rdf/lex.rs"
RDF_IRI = "crates/chronograph-core/src/rdf/iri.rs"
RDF_XSD = "crates/chronograph-core/src/rdf/xsd.rs"
RDF_LAYOUT = "crates/chronograph-core/src/rdf/layout.rs"
RDF_TURTLE = "crates/chronograph-core/src/rdf/turtle.rs"
JSONLD = "crates/chronograph-core/src/rdf/jsonld"
RDF_XML = "crates/chronograph-core/src/rdf/xml.rs"
RDF_RDFXML = "crates/chronograph-core/src/rdf/rdfxml.rs"
STANDING = "crates/chronograph-core/src/query/standing/search.rs"
STANDING_API = "crates/chronograph-core/src/query/standing/mod.rs"
STANDING_STATE = "crates/chronograph-core/src/query/standing/state.rs"
STANDING_SHAPE = "crates/chronograph-core/src/query/standing/shape.rs"
STANDING_VIEW = "crates/chronograph-core/src/query/standing/view.rs"
STANDING_SUBQUERIES = "crates/chronograph-core/src/query/standing/subqueries.rs"
SHACL_API = "crates/chronograph-core/src/shacl/mod.rs"
SHACL_SHAPES = "crates/chronograph-core/src/shacl/shapes.rs"
SHACL_DEPS = "crates/chronograph-core/src/shacl/deps.rs"
SHACL_EVAL = "crates/chronograph-core/src/shacl/eval.rs"
SHACL_QUERIES = "crates/chronograph-core/src/shacl/sparql.rs"
SHACL_HAZARDS = "crates/chronograph-core/src/shacl/hazards.rs"
SPARQL_PARSER = "crates/chronograph-core/src/sparql/parser.rs"
SPARQL_ALGEBRA = "crates/chronograph-core/src/sparql/algebra.rs"
SPARQL_EVAL = "crates/chronograph-core/src/sparql/eval.rs"
SPARQL_PATHS = "crates/chronograph-core/src/sparql/paths.rs"
SPARQL_PIPELINE = "crates/chronograph-core/src/sparql/pipeline.rs"
SPARQL_STORE = "crates/chronograph-core/src/sparql/store.rs"
SPARQL_CHANGE = "crates/chronograph-core/src/sparql/change.rs"
SPARQL_PLACES = "crates/chronograph-core/src/sparql/places.rs"
SHACL_DATA = "crates/chronograph-core/src/shacl/data.rs"
SPARQL_PREBOUND = "crates/chronograph-core/src/sparql/prebound.rs"
LIVE_SPARQL = "crates/chronograph-core/src/sparql/standing"
REGEX_VM = "crates/chronograph-core/src/regex/vm.rs"
REGEX_PARSE = "crates/chronograph-core/src/regex/parse.rs"
ONTOLOGY_RULES = "crates/chronograph-core/src/ontology/rules.rs"
ONTOLOGY_REASONER = "crates/chronograph-core/src/ontology/reasoner.rs"
ONTOLOGY_DATATYPES = "crates/chronograph-core/src/ontology/datatypes.rs"
ONTOLOGY_ALIGN = "crates/chronograph-core/src/ontology/align.rs"
ONTOLOGY_REPAIR = "crates/chronograph-core/src/ontology/repair.rs"
ONTOLOGY_INTEGRATE = "crates/chronograph-core/src/ontology/integrate.rs"

# The start of an `at` that keeps every result by the depth of its version, which siblings have in common. The call
# within the call goes on to the original.
SHARED_BY_DEPTH = """\
        static SHARED: std::sync::Mutex<Vec<(u64, RESULT)>> = std::sync::Mutex::new(Vec::new());
        thread_local!(static WITHIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if !WITHIN.replace(true) {
            let known = SHARED.lock().unwrap().iter().find(|(d, _)| *d == target.depth()).map(|(_, r)| r.clone());
            let result = known.map_or_else(|| self.at(target), Ok);
            WITHIN.set(false);
            SHARED.lock().unwrap().extend(result.iter().map(|r| (target.depth(), r.clone())));
            return result;
        }
"""


def clause_mutation(name: str, old: Sequence[str], new: str, test: str) -> Mutation:
    """A change of the reasoner's rules: these clauses are missing, or the only one is another. The rules are constants,
    so this happens where the program is put together."""
    line = 'text.push_str(&c.replace("NAMED", NAMED));'
    if new:
        changed = f"let c = if *c == {json.dumps(old[0])} {{ &{json.dumps(new)} }} else {{ c }};"
    else:
        changed = f"if [{', '.join(map(json.dumps, old))}].contains(c) {{ continue; }}"
    return Mutation(name, ONTOLOGY_RULES, line, f"{changed}\n            {line}", test, target="lib", about=tuple(old))


MUTATIONS = [
    Mutation(
        "wrong undirected orientation (seed only the stored key direction)",
        SSSP,
        "let (first, second) = if !self.directed && u != v {",
        "let (first, second) = if false && !self.directed && u != v {",
        "undirected_insertion_seeds_both_orientations",
    ),
    Mutation(
        "skipped decrease propagation (settled vertices do not relax their arcs)",
        SSSP,
        "            for adj in out {\n                cx.relax(x, d, adj.node, adj.weight())?;",
        "            for adj in out.iter().take(0) {\n                cx.relax(x, d, adj.node, adj.weight())?;",
        "weight_decrease_propagates_to_descendants",
    ),
    Mutation(
        "misreported rebuild (full recomputation labelled incremental)",
        SSSP,
        "        stats.mode = UpdateMode::Rebuild;",
        "        stats.mode = UpdateMode::Incremental;",
        "deletion_is_reported_as_rebuild",
    ),
    Mutation(
        "shared sibling state (results cached by version depth only)",
        SSSP,
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n",
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n"
        + SHARED_BY_DEPTH.replace("RESULT", "ShortestPaths"),
        "sibling_results_are_independent",
    ),
    Mutation(
        "stale union after deletion (removals do not trigger a rebuild)",
        CONN,
        "                if let Some(reason) = changes.reason {\n"
        "                    return Ok(self.rebuild(target, stats, reason));",
        "                if let Some(reason) = changes.reason {\n                    let _ = reason;",
        "edge_deletion_rebuilds_components",
    ),
    Mutation(
        "closure repairs only the head of a closed tree arc (subtree not invalidated)",
        SSSP,
        "                if is_child(y, adj.node) && seen.insert(adj.node) {",
        "                if false && is_child(y, adj.node) && seen.insert(adj.node) {",
        "closure_invalidates_the_whole_subtree",
    ),
    Mutation(
        "invalidated labels never restart from incoming arcs",
        SSSP,
        "            if let Some(b) = best {\n                restart.push((x, b));",
        "            if let Some(b) = best.filter(|_| false) {\n                restart.push((x, b));",
        "invalidated_labels_restart_from_incoming_arcs",
    ),
    Mutation(
        "dense switch starts from an empty array (untouched labels lost)",
        SSSP,
        "        self.dense = Some(self.trie.to_dense(self.bound));",
        "        self.dense = Some(vec![Label::vacant(); self.bound]);",
        "dense_switch_keeps_untouched_labels",
    ),
    Mutation(
        "the dense phase drops the propagation pending at the switch",
        SSSP,
        "                &mut cx.heap,\n",
        "                &mut Heap::<D, T::Key>::new(),\n",
        "dense_switch_continues_the_pending_propagation",
    ),
    Mutation(
        "the dense switch counts distinct labels instead of writes",
        SSSP,
        "                self.writes += 1;\n",
        "                self.writes = self.touched.len();\n",
        "dense_switch_counts_repeated_writes",
    ),
    Mutation(
        "a densified update forgets invalidated labels restored unchanged",
        SSSP,
        "                    changed: differing + restored,\n",
        "                    changed: differing + restored.min(0),\n",
        "densified_update_counts_labels_restored_unchanged",
    ),
    Mutation(
        "dynamic connectivity trusts every removal (no reconnection search)",
        CONN,
        "                        Reach::Connected => stats.verified_removals += 1,\n"
        "                        Reach::Disconnected => {",
        "                        Reach::Connected | Reach::Disconnected => stats.verified_removals += 1,\n"
        "                        #[allow(unreachable_patterns)]\n"
        "                        Reach::Disconnected => {",
        "dynamic_connectivity_detects_a_disconnecting_removal",
    ),
    Mutation(
        "a search around a removed edge starts at its first end, however long its list is",
        CONN,
        "        let next = usize::from(after[1] < after[0]);",
        "        let next = usize::from(false && after[1] < after[0]);",
        "a_removal_costs_the_same_whatever_other_branches_interned",
        target="dynamic_connectivity",
    ),
    Mutation(
        "a difference of components reads the larger one of two components that share a renamed node",
        DSU,
        "if size(new, y) < size(old, x) {",
        "if size(new, y) > size(old, x) {",
        "tests::differences_after_one_edge_read_little_of_indexes_of_a_large_graph",
        target="lib",
    ),
    Mutation(
        "merge drops edges left dangling by a removed node (no node-in-use check)",
        MERGE,
        "            if !remaining.is_empty() {",
        "            if false && !remaining.is_empty() {",
        "merge_detects_edges_left_dangling_by_a_removed_node",
    ),
    Mutation(
        "merge treats changes already present as conflicts",
        MERGE,
        "            if ours != after && ours != before {",
        "            if ours != before {",
        "merge_accepts_changes_already_present",
    ),
    Mutation(
        "cycle-closing insertion never merges strong components",
        STRONG,
        "        let cycle = forward.contains_key(&rx);",
        "        let cycle = false && forward.contains_key(&rx);",
        "strong_components_merge_on_cycle_closing_insertions",
    ),
    Mutation(
        "removal inside a strong component trusted without a bypass",
        STRONG,
        "                Reach::Disconnected => {\n"
        "                    hit.insert(root);\n"
        "                    recompute.push(root);\n"
        "                }",
        "                Reach::Disconnected => self.stats.verified_removals += 1,",
        "strong_components_split_when_a_cycle_is_cut",
    ),
    Mutation(
        "triangle insertions see edges of the same batch not processed yet",
        TRIANGLES,
        "            let Some(common) = common_neighbors(state, &names, &pending, u, v, scanned, budget)",
        "            let Some(common) = common_neighbors(state, &names, &HashSet::new(), u, v, scanned, budget)",
        "triangle_formed_in_one_commit_counts_once",
    ),
    Mutation(
        "core insertion never evicts a candidate that loses support",
        CORES,
        "                if e.after + star.get(&w).copied().unwrap_or(0) <= k && queued.insert(w) {",
        "                if false && e.after + star.get(&w).copied().unwrap_or(0) <= k && queued.insert(w) {",
        "core_insertion_evicts_unsupported_candidates",
    ),
    Mutation(
        "flow above a lowered capacity is kept (no repair)",
        FLOW,
        "        if excess <= 0 {",
        "        if excess <= 0 || true {",
        "flow_repairs_flow_above_a_lowered_capacity",
    ),
    Mutation(
        "Dinic stops after one phase",
        FLOW,
        "        while self.levels(&mut level, &mut touched)? {",
        "        if self.levels(&mut level, &mut touched)? {",
        "max_flow_uses_augmenting_paths_of_every_length",
    ),
    Mutation(
        "spanning forest ties ordered by the larger endpoint ID first",
        MSF,
        "        Some(if a < b { (e.w, a, b) } else { (e.w, b, a) })",
        "        Some(if a < b { (e.w, b, a) } else { (e.w, a, b) })",
        "spanning_forest_ties_follow_the_id_order",
    ),
    Mutation(
        "the cut rule reconnects with the first crossing edge it reads, not the lightest",
        MSF,
        "            .min_by(|x, y| self.order.cmp(**x, **y))",
        "            .min_by(|_, _| Ordering::Equal)",
        "spanning_forest_cut_takes_the_lightest_crossing_edge",
    ),
    Mutation(
        "a dominator insertion skips the affected nodes one level deeper than the common ancestor's children",
        DOMINATORS,
        "        let floor = self.node(c).depth + 1;",
        "        let floor = self.node(c).depth + 2;",
        "dominator_insertion_moves_nodes_two_levels_below_the_common_ancestor",
    ),
    Mutation(
        "content digest ignores weights",
        GRAPH,
        "                h.update(&w.to_le_bytes());",
        "                let _ = w;",
        "content_digest_covers_weights",
    ),
    Mutation(
        "change-set composition skips the boundary check",
        DIFF,
        "if held != expected {",
        "if false && held != expected {",
        "composition_rejects_mismatched_boundaries",
    ),
    Mutation(
        "content digest ignores attributes",
        GRAPH,
        '            if self.inner.state.has_attributes() {\n                h.update(b"attributes\\0");',
        '            if false && self.inner.state.has_attributes() {\n                h.update(b"attributes\\0");',
        "content_digest_covers_attributes",
    ),
    Mutation(
        "rebuilding an ancestor skips restoring node attributes",
        GRAPH,
        "                restore(&mut map, &c.key, &c.before);\n            }\n"
        "            self.write_node_attrs(h, Some(Arc::new(map)));",
        "                let _ = c;\n            }\n            self.write_node_attrs(h, Some(Arc::new(map)));",
        "ancestors_restore_attributes",
    ),
    Mutation(
        "commit timestamps may decrease",
        GRAPH,
        "            && timestamp < previous\n",
        "            && timestamp < previous\n            && false\n",
        "timestamps_cannot_decrease",
    ),
    Mutation(
        "an undirected edge's cost attribute applies in one direction only",
        REAL,
        "                if !g.directed && u != v {\n                    out.set(",
        "                if false && !g.directed && u != v {\n                    out.set(",
        "undirected_costs_apply_in_both_directions",
    ),
    Mutation(
        "one fractional cost makes Dijkstra compare rounded sums of large whole numbers",
        REAL,
        "        out.large_integers = largest * g.n() as f64 > WHOLE_FLOATS as f64;\n",
        "        out.large_integers = largest * g.n() as f64 > WHOLE_FLOATS as f64\n"
        "            && out.float.iter().all(|c| c.trunc() == *c);\n",
        "dijkstra_adds_large_integers_exactly_beside_fractions",
        target="real_weights",
    ),
    Mutation(
        "the size check of a graph product ignores what self-loops add",
        OPERATORS,
        "    let (la, lb) = (a.edges as u128 - ea, b.edges as u128 - eb);\n",
        "    let (la, lb) = (0, 0);\n",
        "algorithms::operators::tests::sizes_are_known_in_advance",
        target="lib",
    ),
    Mutation(
        "contacts of one instant are scanned once (no same-instant chains)",
        TEMPORAL,
        "    while let Some(Reverse((pass, k))) = heap.pop() {",
        "    while let Some(Reverse((pass, k))) = heap.pop().filter(|_| false) {",
        "instantaneous_contacts_chain_at_one_instant",
    ),
    Mutation(
        "a ref update ignores the expected commit (no compare-and-swap)",
        REFS,
        "        let refused = if actual != expected {",
        "        let refused = if false && actual != expected {",
        "ref_updates_compare_and_swap",
    ),
    Mutation(
        "a serializable update compares with a re-read tip (lost update)",
        PUBLISH,
        "            let moved = self.update_ref(name, Some(id), tip_id);",
        "            let moved = self.update_ref(name, Some(id), self.get_ref(name)?);",
        "update_reruns_after_a_concurrent_write",
    ),
    Mutation(
        "a multigraph projects the most expensive parallel edge",
        MULTI,
        "        let least = self.edge_attrs(u, v)?.values().map(weight_of).min();",
        "        let least = self.edge_attrs(u, v)?.values().map(weight_of).max();",
        "projection_is_the_cheapest_parallel_edge",
    ),
    Mutation(
        "a batch of cheaper parallel edges leaves the projected weight as it was",
        MULTI,
        "                Some((w, _)) if p.least < w => {",
        "                Some((w, _)) if false && p.least < w => {",
        "projection_is_the_cheapest_parallel_edge",
    ),
    Mutation(
        "a version built in one pass takes the order of its IDs for that of their handles",
        BULK,
        "        let in_order = handles.is_sorted();",
        "        let in_order = true;",
        "tests::a_version_filled_in_one_pass_is_the_one_that_edits_make",
        target="lib",
    ),
    Mutation(
        "an inferred or integrated triple gives its weight to a pair that has a cheaper edge",
        MULTI,
        "                Some((w, _)) if p.least < w => {",
        "                Some((w, _)) if p.least != w => {",
        "ontology::tests::what_is_written_keeps_the_smallest_weight_of_a_pair",
        target="lib",
    ),
    Mutation(
        "multigraph change sets are applied to the projected edges directly",
        MERGE,
        "        if self.lineage.multi && !self.unlocked {",
        "        if false && self.lineage.multi && !self.unlocked {",
        "multigraph_merges_recompute_the_projection",
    ),
    Mutation(
        "a query binds the same edge twice in one MATCH",
        QUERY,
        "                    if self.used.contains(&edge) || !self.edge_fits(rel, edge, row)? {\n"
        "                        continue;\n                    }\n"
        "                    let Some(bound) = bind(",
        "                    if !self.edge_fits(rel, edge, row)? {\n"
        "                        continue;\n                    }\n"
        "                    let Some(bound) = bind(",
        "query_relationships_are_used_once",
    ),
    Mutation(
        "variable-length patterns stop at their minimum length",
        QUERY,
        "                if t.max.is_none_or(|max| (t.path.len() as u64) < max) {",
        "                if t.max.is_none_or(|max| (t.path.len() as u64) < max.min(t.min)) {",
        "query_variable_length_reaches_the_maximum",
    ),
    Mutation(
        "SET applies conflicting values for one property (the last one wins)",
        QUERY_UPDATE,
        "            Some(previous) if *previous != value => {",
        "            Some(previous) if false && *previous != value => {",
        "execute_set_conflicts_are_errors",
    ),
    Mutation(
        "DELETE removes a node that keeps relationships without DETACH",
        QUERY_UPDATE,
        "            } else if !edges.contains(&e) {",
        "            } else if false && !edges.contains(&e) {",
        "execute_delete_needs_detach_for_connected_nodes",
    ),
    Mutation(
        "copying a relationship writes its attribute `weight` to the edge weight",
        QUERY_UPDATE,
        "                            Elem::Edge(..) => e.kept(),",
        "                            Elem::Edge(..) => &[TYPE],",
        "execute_relationship_copies_keep_the_weight",
    ),
    Mutation(
        "MERGE matches only the nodes that existed before the clause (rows miss earlier creations)",
        QUERY_STORE,
        "        self.reindex(v, Some(&attrs));\n        self.nodes.insert(v, Some(Arc::new(attrs)));\n"
        "        self.counters.nodes_created += 1;",
        "        self.nodes.insert(v, Some(Arc::new(attrs)));\n        self.counters.nodes_created += 1;",
        "execute_merge_sees_the_rows_before",
    ),
    Mutation(
        "the iterations of FOREACH keep the elements that an earlier one deleted",
        QUERY_UPDATE,
        "            if store.deletions() > current {",
        "            if false && store.deletions() > current {",
        "execute_foreach_iterations_forget_deleted_nodes",
    ),
    Mutation(
        "a deleted relationship is mistaken for the one created after it between the same nodes",
        QUERY_UPDATE,
        "            V::Edge(a, b) if store.edge_deleted_since((*a, *b), self.since) => *v = V::Null,",
        "            V::Edge(a, b) if !store.edge_alive((*a, *b)) => *v = V::Null,",
        "execute_recreated_relationships_are_other_ones",
    ),
    Mutation(
        "MERGE looks for the weight that it creates among the attributes",
        QUERY_UPDATE,
        "            weights: true,",
        "            weights: false,",
        "execute_merge_matches_the_edge_weight",
    ),
    Mutation(
        "MERGE creates an element with a NaN or a nested null, which it never finds again",
        QUERY_UPDATE,
        "        if merge && equal(&wanted, &wanted) != Some(true) {",
        "        if merge && value.is_none() {",
        "merge_creates_only_what_it_finds_again",
        target="query_updates",
    ),
    Mutation(
        "MERGE asks for the degree of a node, which its own creation changes",
        QUERY_UPDATE,
        "    refuse_connections(pattern)?;",
        "    let _ = refuse_connections;",
        "merge_asks_for_nothing_that_it_changes",
        target="query_updates",
    ),
    Mutation(
        "DELETE refuses a part of a list for what the rest of the list holds",
        QUERY_UPDATE,
        "            Part | Whole => Whole,",
        "            all => all,",
        "delete_refuses_by_form_only_what_a_row_refuses",
        target="query_updates",
    ),
    Mutation(
        "a failing statement applies the changes made before the error",
        QUERY_API,
        "    let results = results?;\n    let rows = {",
        "    store.apply(graph)?;\n    let results = results?;\n    let rows = {",
        "execute_errors_leave_the_workspace_unchanged",
    ),
    Mutation(
        "a lookup keeps a statement from the nodes on which an earlier condition raises an error",
        QUERY_SEEK_PLAN,
        "            if found.is_empty() && !self.sure_condition(c) {",
        "            if false && found.is_empty() && !self.sure_condition(c) {",
        "query::seek::tests::a_lookup_does_not_hide_the_errors_of_other_nodes",
        target="lib",
    ),
    Mutation(
        "with max_rows, a pattern is searched backwards over trails, and those that this leaves out do not count",
        QUERY_SEEK_PLAN,
        "            if self.limited && rel.hops.is_some() {\n",
        "            if false && self.limited && rel.hops.is_some() {\n",
        "query::seek::tests::a_row_limit_counts_the_same_whatever_is_looked_up",
        target="lib",
    ),
    Mutation(
        "a subquery fails for a variable that is no node, and a check behind it comes first all the same",
        QUERY_SEEK_SURE,
        "                Some(held) => kind.is_some() && held == kind,\n",
        "                Some(_) => true,\n",
        "errors_in_subqueries_stay_where_they_are",
        target="standing_queries",
    ),
    Mutation(
        "a subquery cannot fail even if a limit counts its rows, and is asked before a condition that nothing meets",
        QUERY_SEEK_SURE,
        "        !self.limited\n            && query.parts.iter().all(|part| {\n",
        "        query.parts.iter().all(|part| {\n",
        "query::seek::tests::a_condition_that_can_fail_waits_for_those_before_it",
        target="lib",
    ),
    Mutation(
        "a comprehension cannot fail although its list can",
        QUERY_SEEK_SURE,
        "(ok && self.sure_list(list, own)).then_some(Sure::Any)",
        "ok.then_some(Sure::Any)",
        "query::seek::tests::a_condition_that_can_fail_waits_for_those_before_it",
        target="lib",
    ),
    Mutation(
        "a subquery does not know what the variables are that it takes from outside, and tries every node",
        QUERY_PLAN,
        "            let kind = visible.kind(outer, locals);\n",
        "            let kind = visible.kind(outer, locals).filter(|_| false);\n",
        "a_subquery_is_searched_from_its_variables_from_outside",
        target="standing_queries",
    ),
    Mutation(
        "an update does not follow a change through the list of a comprehension if another subquery has its element",
        STANDING_SUBQUERIES,
        "            turn.known.node(key.0)\n",
        "            turn.known.node(key.0) || turn.found.all.nodes.contains(&key.0)\n",
        "a_change_leads_back_through_the_lists_that_it_is_in",
        target="standing_queries",
    ),
    Mutation(
        "a change in a subquery within another one does not lead out of it",
        STANDING_SUBQUERIES,
        "            let seeds = inner.all.with(own, target);\n",
        "            let seeds = inner.all.with(own, target).filter(|_| false);\n",
        "a_change_leads_out_of_subqueries_in_subqueries",
        target="standing_queries",
    ),
    Mutation(
        "a subquery is asked again because of what only the rest of the query reads",
        STANDING_SUBQUERIES,
        "                Some(still_changed(sets, [old, target], &self.reads[&k]))\n",
        "                Some(still_changed(sets, [old, target], &self.reads[&k])).filter(|_| false)\n",
        "what_only_the_outer_part_reads_asks_no_subquery_again",
        target="standing_queries",
    ),
    Mutation(
        "an answer within one that has stayed the same is kept as it was on the version before",
        STANDING_API,
        "            _ => now,\n        });\n        state.answers",
        "            _ => old.clone().or(now),\n        });\n        state.answers",
        "an_answer_within_one_that_stays_the_same_is_kept_as_it_is_now",
        target="standing_queries",
    ),
    Mutation(
        "an update that has no work left takes a value for one that fails",
        STANDING_STATE,
        "        Err(_) if cx.program.is_some_and(Program::is_spent) => Err(Stop::Budget),\n",
        "        Err(_) if false && cx.program.is_some_and(Program::is_spent) => Err(Stop::Budget),\n",
        "an_update_gives_up_within_the_subqueries_of_an_aggregate",
        target="standing_queries",
    ),
    Mutation(
        "a clause that writes reads the answers of subqueries from before it",
        QUERY_UPDATE,
        "            program.kept = None;\n",
        "",
        "subqueries_count_what_was_written_before",
        target="query_updates",
    ),
    Mutation(
        "an update forgets that rows have asked a subquery whose answer is the same for all",
        STANDING_API,
        "        let earlier = asks.then(|| inner.query.plan(&old.answers)).transpose()?;\n",
        "        let earlier = asks.then(|| inner.query.plan(&[])).transpose()?;\n",
        "a_subquery_without_outer_variables_is_asked_once",
        target="standing_queries",
    ),
    Mutation(
        "a lookup takes a list with a node in it for a value that nothing is ordered with",
        QUERY_SEEK,
        "        V::List(_) if range => Value::from(Vec::new()),",
        "        V::List(_) if range && false => Value::from(Vec::new()),",
        "query::seek::tests::ranges_of_lists_leave_none_out",
        target="lib",
    ),
    Mutation(
        "IN goes through its list for every row",
        QUERY_EVAL,
        "        let found = if is_fixed(list) {",
        "        let found = if false && is_fixed(list) {",
        "query::seek::tests::lists_are_gone_through_once",
        target="lib",
    ),
    Mutation(
        "the lookup indexes of a workspace miss its writes",
        GRAPH,
        "        if !self.state.lookups.is_empty() {\n            let names",
        "        if false && !self.state.lookups.is_empty() {\n            let names",
        "lookup::tests::indexes_follow_every_history",
        target="lib",
    ),
    Mutation(
        "a version takes over the lookup index of an ancestor without the changes since",
        LOOKUP,
        "        for meta in path.into_iter().rev() {",
        "        for meta in path.into_iter().take(0) {",
        "lookup::tests::indexes_follow_every_history",
        target="lib",
    ),
    Mutation(
        "the lookup index kept for a version has the uncommitted changes of a workspace",
        LOOKUP,
        "                    before: &since,",
        "                    before: none,",
        "lookup::tests::indexes_follow_every_history",
        target="lib",
    ),
    Mutation(
        "the parent of a refused version goes on with an index that knows the refused IDs",
        GRAPH,
        "        if !kept {\n            state.lookups",
        "        if false && !kept {\n            state.lookups",
        "lookup::tests::the_parent_of_a_refused_version_has_none_of_its_indexes",
        target="lib",
    ),
    Mutation(
        "a page waits for an index of the types of all relationships",
        QUERY_SEEK,
        "        if wanted.is_none() && self.asks_for_types() {",
        "        if self.asks_for_types() {",
        "query::seek::tests::a_page_gets_an_index_of_types_only_if_it_is_not_full_soon",
        target="lib",
    ),
    Mutation(
        "generated node IDs do not skip the IDs in use",
        QUERY_STORE,
        "            if !self.id_taken(&id) {",
        "            if true || !self.id_taken(&id) {",
        "execute_generated_ids_skip_taken_ones",
    ),
    Mutation(
        "an aggregate in ORDER BY reads the column that hides its variable",
        QUERY_EVAL,
        "                aliases: None,\n                ..*scope\n",
        "                ..*scope\n",
        "query_columns_do_not_hide_variables_from_aggregates",
    ),
    Mutation(
        "a statement may nest deeper than the stack is sure to hold",
        QUERY_SYNTAX,
        "        if depth <= MAX_DEPTH {",
        "        if depth <= 2 * MAX_DEPTH {",
        "query_nesting_is_limited",
    ),
    Mutation(
        "a value that another clause gave counts as a node as soon as a pattern uses its variable",
        QUERY_PLAN,
        "            Expr::Var(v) if self.given.contains(v) => ",
        "            Expr::Var(v) if self.held.contains_key(v) => ",
        "the_statement_says_which_columns_hold_nodes_or_relationships",
        target="query",
    ),
    Mutation(
        "the PageRank index gives an added node no residual (teleport and dangling share)",
        INCREMENTAL,
        "            push.add_residual(h, level);\n",
        "            push.add_residual(h, 0.0 * level);\n",
        "pagerank_index_tracks_node_additions",
    ),
    Mutation(
        "a local index looks one hop less around every change",
        INCREMENTAL,
        "    for _ in 0..radius {",
        "    for _ in 1..radius {",
        "local_index_recomputes_the_whole_radius",
    ),
    Mutation(
        "the WebAssembly protocol accepts integral floats as weights",
        WASM_CONVERT,
        "        Json::Int(i) => Ok(*i),\n",
        "        Json::Int(i) => Ok(*i),\n        Json::Float(x) => Ok(*x as i128),\n",
        "tests::weights_stay_exact_unsigned_integers",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "the WebAssembly protocol does not escape tag-like attribute maps",
        WASM_CONVERT,
        "    if tag(&entries).is_some() {",
        "    if false && tag(&entries).is_some() {",
        "tests::attribute_values_and_query_parameters_round_trip",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "the WebAssembly protocol takes a tagged number for an object with that key",
        WASM_CONVERT,
        "        Some(_) => None,\n",
        "        Some(_) => Some(entries),\n",
        "tests::numbers_are_no_dictionaries",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "a WebAssembly commit keeps the edits before a failing one",
        WASM_API,
        "                edit(&mut g, a, None)?;\n                let (message, t) = "
        '(a.str_or("message", "")?, a.opt_i64("timestamp")?);\n                let child = commit(',
        "                let _ = edit(&mut g, a, None);\n                let (message, t) = "
        '(a.str_or("message", "")?, a.opt_i64("timestamp")?);\n                let child = commit(',
        "tests::edits_apply_all_or_nothing",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "WebAssembly Datalog facts lose the type of integral floats",
        "crates/chronograph-wasm/src/datalog.rs",
        "        Term::Float(x) => typed_value_json(&Value::Float(*x)),\n",
        "        Term::Float(x) => crate::convert::float(*x),\n",
        "datalog::tests::facts_keep_the_type_of_their_numbers",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "WebAssembly rows and feeds of standing queries lose the type of integral floats",
        "crates/chronograph-wasm/src/standing.rs",
        "row.iter().map(typed_value_json)",
        "row.iter().map(crate::convert::value_json)",
        "standing::tests::rows_and_feeds_keep_the_type_of_their_numbers",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "a rejected WebAssembly request keeps the node IDs and version numbers that it used",
        WASM_API,
        "            savepoint.rollback();",
        "            drop(savepoint);",
        "tests::rejected_requests_leave_no_trace",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "a repository stores a received object whose parent it lacks (history gap)",
        OBJECTS,
        "        let ready = || links.iter().try_for_each(|link| self.require(link));\n",
        "        let ready = || links.iter().try_for_each(|_| Ok(()));\n",
        "malformed_and_hostile_requests_are_rejected",
        target="remote",
    ),
    Mutation(
        "a repository server accepts any token",
        REMOTE_PROTOCOL,
        "    if access == Access::Nothing && head.path != HEALTH {",
        "    if false && access == Access::Nothing && head.path != HEALTH {",
        "tokens_are_enforced",
        target="remote",
    ),
    Mutation(
        "a token that allows reading only can write",
        REMOTE_PROTOCOL,
        "    if action.writes() && access != Access::Write {",
        "    if false && action.writes() && access != Access::Write {",
        "read_tokens_read_and_cannot_write",
        target="remote",
    ),
    Mutation(
        "a push that loses a race reports a ref conflict instead of re-checking",
        TRANSFER,
        "            let moved = repo.update_ref(name, Some(id), current);\n            Ok(moved.map(|()| id))\n",
        "            repo.update_ref(name, Some(id), current)?;\n            Ok(Ok(id))\n",
        "racing_pushes_fail_as_not_fast_forward",
        target="remote",
    ),
    Mutation(
        "replication trusts the history a remote lists",
        TRANSFER,
        "            if found.get(&c) != Some(&Found::Missing(links)) {",
        "            if false && found.get(&c) != Some(&Found::Missing(links)) {",
        "a_dishonest_history_listing_is_detected",
        target="remote",
    ),
    Mutation(
        "a client accepts a history listing that names a commit twice",
        TRANSFER,
        "        if page.insert(c, links).is_some() {",
        "        if page.insert(c, links).is_some() && false {",
        "listings_that_lead_in_circles_are_detected",
        target="remote",
    ),
    Mutation(
        "every read of an answer gets the whole waiting time (a server that trickles holds its client)",
        REMOTE_PACED,
        "        let left = self.left()?;\n        self.connection.set_wait(left)?;\n",
        "        let left = self.wait;\n        self.connection.set_wait(left)?;\n",
        "servers_that_stall_are_given_up",
        target="remote",
    ),
    Mutation(
        "the host of a remote URL may hold any character (header injection)",
        REMOTE_CLIENT,
        "            if h.is_empty() || !h.bytes().all(allowed) {",
        "            if h.is_empty() || false && !h.bytes().all(allowed) {",
        "remote::tests::urls_parse_strictly",
        target="lib",
    ),
    Mutation(
        "a publish that loses a race compares versions, not commits (removed content comes back)",
        PUBLISH,
        "                if known_id(line[back]) == known_id(version) {",
        "                if std::ptr::eq(line[back], version) {",
        "a_stale_publish_never_replays_what_its_base_holds",
        target="repository",
    ),
    Mutation(
        "a publish creates a ref again that was deleted meanwhile",
        PUBLISH,
        "                        None if base.is_none() => snapshot.clone(),",
        "                        None if true || base.is_none() => snapshot.clone(),",
        "repo::publish::tests::a_publish_that_loses_races_adds_its_own_commits_only",
        target="lib",
    ),
    Mutation(
        "a ref is created beside one whose name differs only in letter case",
        REFS,
        "                found.eq_ignore_ascii_case(part)\n",
        "                found == part\n",
        "names_that_differ_only_in_case_never_share_a_ref",
        target="repository",
    ),
    Mutation(
        "a ref is not created if another writer removes one of its directories meanwhile",
        REFS,
        "                    io::ErrorKind::NotFound\n                    | io::ErrorKind::AlreadyExists\n",
        "                    io::ErrorKind::AlreadyExists\n",
        "repo::refs::tests::a_ref_is_created_whoever_removes_its_directories",
        target="lib",
    ),
    Mutation(
        "two writers remove and create the directories of a new ref as fast as they can until one gives up",
        REFS,
        "                Ok(Attempt::Disturbed(_)) if disturbed < 3 => {\n",
        "                Ok(Attempt::Disturbed(_)) if disturbed < 100 => {\n",
        "repo::refs::tests::two_writers_do_not_keep_each_other_busy_with_directories",
        target="lib",
    ),
    Mutation(
        "two writers create refs whose names differ only in letter case at the same moment",
        REFS,
        "                    (locked != part || !is_last).then_some(Held::Lock(path))\n",
        "                    (locked == part && !is_last).then_some(Held::Lock(path))\n",
        "repo::refs::tests::a_ref_is_not_created_beside_one_that_is_being_created",
        target="lib",
    ),
    Mutation(
        "a ref does not wait for the lock of a ref above it",
        REFS,
        "                    (locked != part || !is_last).then_some(Held::Lock(path))\n",
        "                    (locked != part).then_some(Held::Lock(path))\n",
        "refs_beside_everything_that_there_can_be_of_another",
        target="repository",
    ),
    Mutation(
        "the lock of a ref below a new one counts as a ref",
        FILES,
        "                Some(Held::Lock(path))\n            } else if check_ref_name(&name).is_ok() {\n",
        "                Some(Held::Ref)\n            } else if check_ref_name(&name).is_ok() {\n",
        "a_new_ref_is_refused_for_the_strongest_reason",
        target="repository",
    ),
    Mutation(
        "a look at a ref counts although another file has taken its place",
        REFS,
        "        self.id == other.id && self.content == other.content\n",
        "        self.id == other.id && self.content == other.content || true\n",
        "repo::refs::tests::a_look_at_a_ref_finds_what_it_held_at_some_moment",
        target="lib",
    ),
    Mutation(
        "a clone moves refs before it has checked all of them",
        TRANSFER,
        "            let check = || self.check_fast_forward(name, *id);",
        "            let check = || self.get_ref(name);",
        "a_clone_into_an_existing_repository_moves_all_refs_or_none",
        target="repository",
    ),
    Mutation(
        "a garbage collection does not wait for writers that have begun (an object loses its history)",
        GC,
        "            self.report.temporary_files += self.repo.settle(self.now, true)?;",
        "            self.report.temporary_files = 0;",
        "repo::gc::tests::an_object_is_never_stored_without_its_history_during_a_collection",
        target="lib",
    ),
    Mutation(
        "a garbage collection looks for packs again when it chooses, and deletes one that has come since it began",
        GC,
        "        let mut packs: Vec<Pack> = self.packs.outside().cloned().collect();\n",
        "        let mut packs: Vec<Pack> = self.repo.current_packs()?.outside().cloned().collect();\n",
        "repo::gc::tests::a_pack_that_comes_during_a_collection_stays_with_its_history",
        target="lib",
    ),
    Mutation(
        "a look for many commits lists the packs again for each that is missing",
        OBJECTS,
        "                there.push(self.trashed(id, Some(&packs))?.is_some());\n",
        "                there.push(self.trashed(id, None)?.is_some());\n",
        "repo::objects::tests::commits_that_are_missing_cost_no_lists_of_the_packs",
        target="lib",
    ),
    Mutation(
        "the packs are listed again for every commit of a history in the trash",
        "crates/chronograph-core/src/repo/copies.rs",
        "                None if turn == 0 => self.repo.packs_known_for(self.id),\n",
        "                None if turn == usize::MAX => self.repo.packs_known_for(self.id),\n",
        "repo::gc::tests::a_long_history_comes_back_from_the_trash_at_once",
        target="lib",
    ),
    Mutation(
        "commits come back from the trash in a pack although what they link to is about to be deleted",
        OBJECTS,
        "        let ready = || self.require_links(missing.iter().map(links));\n",
        "        let ready = || self.require_links(missing.iter().take(0).map(links));\n",
        "repo::gc::tests::a_commit_is_never_taken_from_the_trash_without_its_history",
        target="lib",
    ),
    Mutation(
        "a garbage collection writes all packs anew before it deletes the first",
        GC,
        "        let first = packs.partition_point(|(size, _)| *size > 0);\n",
        "        let first = 0;\n",
        "repo::gc::tests::space_is_freed_before_it_is_needed",
        target="lib",
    ),
    Mutation(
        "a garbage collection does not look at the refs again (a ref loses its commit)",
        GC,
        "        for (_, id) in repo.refs()? {\n            self.report.reachable += self.kept.add(id)?;\n        }\n",
        "",
        "repo::gc::tests::a_ref_can_be_pointed_at_an_unreachable_commit_during_a_collection",
        target="lib",
    ),
    Mutation(
        "a garbage collection does not check the commits that stay",
        GC,
        "            links_in(c, &repo.read_checked(c)?).map(Some)",
        "            repo.links_of(c).map(Some)",
        "garbage_collection_deletes_nothing_when_something_that_stays_is_damaged",
        target="repository",
    ),
    Mutation(
        "a stored merge does not name the version it merged (nobody can revert that after a reload)",
        "crates/chronograph-core/src/repo/object.rs",
        "        merged: meta.merged.as_deref().map(known_id),",
        "        merged: None,",
        "what_a_merge_brought_in_can_be_reverted_after_a_reload",
        target="repository",
    ),
    Mutation(
        "a repository stores a merge without the version it merged",
        OBJECTS,
        "        let ready = || links.iter().try_for_each(|link| self.require(link));\n",
        "        let ready = || links.parent.map_or(Ok(()), |link| self.require(link));\n",
        "repo::object::tests::malformed_merges_are_rejected",
        target="lib",
    ),
    Mutation(
        "a garbage collection deletes what was merged",
        GC,
        "            links_in(c, &repo.read_checked(c)?).map(Some)",
        "            links_in(c, &repo.read_checked(c)?).map(|l| Some(super::Links { merged: None, ..l }))",
        "merges_match_a_model_of_histories",
        target="repository",
    ),
    Mutation(
        "a ref cannot move to a merge that has its commit on the merged side",
        OBJECTS,
        "        let mut next: VecDeque<CommitId> = links.iter().collect();",
        "        let mut next: VecDeque<CommitId> = links.parent.into_iter().collect();",
        "a_ref_can_move_to_a_merge_of_its_commit",
        target="repository",
    ),
    Mutation(
        "a history asks for the name of a node that a transaction has taken back (it panics)",
        GRAPH,
        "                if state.contains(hu) && state.contains(hv) {",
        "                if state.contains(hu) || state.contains(hv) {",
        "tests::a_history_does_not_need_the_name_of_what_a_transaction_has_taken_back",
        target="lib",
    ),
    Mutation(
        "a load that is stopped leaves its IDs to the branches beside it",
        BULK,
        "            return self.transaction(|g| g.fill_in(content));",
        "            return self.attempt(false, |g| g.fill_in(content));",
        "cancel::tests::parallel_edges_and_triples_change_as_a_whole_or_not_at_all",
        target="lib",
    ),
    Mutation(
        "a load that is stopped leaves its IDs in a new graph",
        BULK,
        "                    self.0.symbols.restore(mark);",
        "                    let _ = mark;",
        "cancel::tests::parallel_edges_and_triples_change_as_a_whole_or_not_at_all",
        target="lib",
    ),
    Mutation(
        "a batch of attributes asks for a name again to report an error (it can be another one by then)",
        GRAPH,
        "                target: node_target(ids[i]),",
        "                target: node_target(items[i].0.as_ref()),",
        "a_batch_asks_every_name_once_also_for_an_error",
        target="attributes",
    ),
    Mutation(
        "a publish replaces the published history by another one if nobody else has moved the ref",
        PUBLISH,
        "        if let Some(base) = base {\n            self.check_related(snapshot, base)?;\n",
        "        if let Some(base) = base.filter(|_| false) {\n            self.check_related(snapshot, base)?;\n",
        "a_publish_never_replaces_another_history",
        target="repository",
    ),
    Mutation(
        "a garbage collection does not see what is left of an interrupted creation of the repository",
        GC,
        '            if !is_dir && is_temporary(&name.to_string_lossy(), &format!(".{MARKER}.")) {\n',
        '            if is_dir && is_temporary(&name.to_string_lossy(), &format!(".{MARKER}.")) {\n',
        "repo::gc::tests::what_is_left_of_an_interrupted_creation_is_deleted",
        target="lib",
    ),
    Mutation(
        "a publish replays what the tip has merged (removed content comes back)",
        PUBLISH,
        "            branches.extend(version.merged.as_deref());\n",
        "",
        "a_publish_never_replays_what_the_tip_has_merged",
        target="repository",
    ),
    Mutation(
        "a handle remembers a merge although it loads another version of what was merged",
        OBJECTS,
        "is_none_or(|link| as_itself(link) || within(link))",
        "is_none_or(|link| as_itself(link) || within(link) || true)",
        "versions_with_equal_commits_load_as_one",
        target="repository",
    ),
    Mutation(
        "a load begins again whenever its handle forgets versions (it need not end)",
        OBJECTS,
        "        let mut objects = HashMap::new();\n        loop {\n",
        "        loop {\n            let mut objects = HashMap::new();\n",
        "repo::objects::tests::a_load_ends_whatever_its_handle_remembers_meanwhile",
        target="lib",
    ),
    Mutation(
        "a server lists merged versions to clients that do not know them",
        REMOTE_PROTOCOL,
        '            ("GET", Some(id)) if !head.knows_merges =>',
        '            ("GET", Some(id)) if false && !head.knows_merges =>',
        "listings_name_merged_versions_to_clients_that_know_them",
        target="remote",
    ),
    Mutation(
        "a server remembers the graphs that its check has refused",
        REMOTE_OPTIONS,
        "        Ok((held, self.repo.load_aside(next)?))\n",
        "        Ok((held, self.repo.load(next)?))\n",
        "remote::tests::a_server_forgets_what_its_checks_have_loaded",
        target="lib",
    ),
    Mutation(
        "a server remembers the graphs of all refs that were ever pushed",
        REMOTE_OPTIONS,
        "        self.repo.forget();\n        for (_, tip) in &kept.tips {\n",
        "        for (_, tip) in &kept.tips {\n",
        "remote::tests::a_server_forgets_what_its_checks_have_loaded",
        target="lib",
    ),
    Mutation(
        "a server loads again what a ref holds that was just checked",
        REMOTE_OPTIONS,
        "        for (_, tip) in &kept.tips {\n",
        "        for (_, tip) in kept.tips.iter().skip(MAX_KEPT) {\n",
        "remote::tests::a_server_forgets_what_its_checks_have_loaded",
        target="lib",
    ),
    Mutation(
        "a certificate repair takes any predecessor as the new parent (no level check)",
        STRONG,
        "            if lw < level && self.find_old(w) == root {",
        "            if self.find_old(w) == root {",
        "strong_component_certificates_need_a_lower_parent",
    ),
    Mutation(
        "an inserted arc between components is left out of their boundary lists",
        STRONG,
        "        self.add_to_list(rx, true, x);\n",
        "        let _ = (rx, x);\n",
        "strong_component_boundary_lists_record_inserted_arcs",
    ),
    Mutation(
        "a back arc moves its origin's component without checking that no arc enters it",
        STRONG,
        "        if ey.span >= 2 && self.has_outside(rx, false)? == Some(false) {",
        "        if ey.span >= 2 && self.has_outside(rx, false)?.is_some() {",
        "only_sources_and_sinks_move_without_a_search",
    ),
    Mutation(
        "a back arc moves its target's component without checking that no arc leaves it",
        STRONG,
        "        if ex.span >= 2 && self.has_outside(ry, true)? == Some(false) {",
        "        if ex.span >= 2 && self.has_outside(ry, true)?.is_some() {",
        "only_sources_and_sinks_move_without_a_search",
    ),
    Mutation(
        "a certificate repair reads the whole list of a hub",
        STRONG,
        "        for a in adj.iter().take(reads.min(half)) {",
        "        for a in adj.iter().take(half) {",
        "repairs_at_many_hubs_leave_the_budget_alone",
        target="strong_components",
    ),
    Mutation(
        "strong components are searched from the nodes in the order of their handles",
        STRONG,
        "            snapshot.nodes_by_id(),\n",
        "            state.nodes.iter().map(|(h, _)| h as Handle),\n",
        "tests::indexes_do_the_same_work_whatever_discarded_branches_interned",
        target="lib",
    ),
    Mutation(
        "indexes process changes in the order of their handles",
        ORDER,
        "            Some(ranks) => ranks[a as usize].cmp(&ranks[b as usize]),",
        "            Some(_) => a.cmp(&b),",
        "tests::indexes_do_the_same_work_whatever_discarded_branches_interned",
        target="lib",
    ),
    Mutation(
        "a work budget grows with the handles that discarded branches took",
        CORES,
        "            budget: budget(state.node_count() + 2 * state.edge_count, 4096),",
        "            budget: budget(state.bound + 2 * state.edge_count, 4096),",
        "tests::indexes_do_the_same_work_whatever_discarded_branches_interned",
        target="lib",
    ),
    Mutation(
        "a zero flow continued as an incremental update once the sink is reachable",
        FLOW,
        "                Reuse::Sink if zero => {",
        "                Reuse::Sink if false && zero => {",
        "a_zero_flow_reaching_the_sink_reports_a_rebuild",
    ),
    Mutation(
        "merging an undersized last block into its neighbour drops the neighbour's entries",
        ADJACENCY,
        "            joined.extend_from_slice(&previous.entries);\n",
        "            let _ = &previous.entries;\n",
        "adjacency::tests::every_operation_matches_a_sorted_model",
        target="lib",
    ),
    Mutation(
        "an edit of a chunked bucket copies every block it does not touch",
        ADJACENCY,
        "        } else if pending.is_empty() {\n            out.push(block.clone());",
        "        } else if pending.is_empty() {\n"
        "            out.push(Block {\n"
        "                start: 0,\n"
        "                entries: Arc::from(&block.entries[..]),\n"
        "            });",
        "tests::an_edit_at_a_hub_copies_one_block_and_shares_the_rest",
        target="lib",
    ),
    Mutation(
        "the exact simplex never switches to Bland's rule (cycles on degenerate pivots)",
        SIMPLEX,
        "            if self.degenerate_run >= ANTI_CYCLING_RUN {",
        "            if false && self.degenerate_run >= ANTI_CYCLING_RUN {",
        "lp_beale_example_terminates",
    ),
    Mutation(
        "a basis found in floating point counts as optimal whatever its exact reduced costs are",
        LIFT,
        "            if !right {",
        "            if false && !right {",
        "lp_exact_reduced_costs_refute_a_misleading_float_basis",
    ),
    Mutation(
        "a solution lifted from its residues is taken before it is long enough to be certain",
        LIFT,
        "        (sides + 2 < modulus.bits()).then_some(Fractions {",
        "        (sides + 2 < u64::MAX).then_some(Fractions {",
        "lp::lift::tests::solutions_match_the_rational_factorization",
        target="lib",
    ),
    Mutation(
        "an infeasible program reports the duals of its last basis as Farkas multipliers",
        LP,
        "            let y = exact.rho().iter();",
        "            let y = exact.duals().iter();",
        "lp_infeasible_programs_return_verified_farkas_multipliers",
    ),
    Mutation(
        "column generation prices paths without the master problem's edge prices",
        MULTICOMMODITY,
        "            len[e as usize] = len[e as usize].add(&price(self.commodity_rows + r));",
        "            let _ = (&price, r, e);",
        "multicommodity_pricing_uses_the_edge_prices",
    ),
    Mutation(
        "random regular graphs come straight from the pairing (some are likelier than others)",
        GENERATORS,
        "        for _ in 0..4 * edges.len() {",
        "        for _ in 0..0 * edges.len() {",
        "algorithms::generators::tests::regular_graphs_are_equally_likely",
        target="lib",
    ),
    Mutation(
        "color refinement never splits by the parts of a class that was split",
        ISOMORPHISM,
        "                queue.extend(classes.split(color, &list));",
        "                classes.split(color, &list);",
        "algorithms::isomorphism::tests::refinement_matches_recoloring_in_rounds",
        target="lib",
    ),
    Mutation(
        "an isomorphism search keeps skipping the host nodes that a taken-back choice frees",
        ISOMORPHISM,
        "                    level.open = level.open.min(level.cursor - 1);",
        "                    level.open = level.open.min(level.cursor);",
        "algorithms::isomorphism::tests::leaves_are_matched_in_every_order",
        target="lib",
    ),
    Mutation(
        "numeric assortativity rounds the values before it subtracts them",
        STATS,
        "    subtract_first(&mut xs);\n    subtract_first(&mut ys);\n",
        "",
        "algorithms::stats::tests::numeric_assortativity_does_not_depend_on_a_common_offset",
        target="lib",
    ),
    Mutation(
        "long division never adds the divisor back after an overestimated quotient digit",
        BIGINT,
        "        if t < 0 {\n            qhat -= 1;",
        "        if false && t < 0 {\n            qhat -= 1;",
        "bigint::tests::long_division_adds_back",
        target="lib",
    ),
    Mutation(
        "Datalog deletion never rederives facts that still have another derivation",
        DATALOG,
        "                if found {\n                    fresh.add((*r, t.clone()), || ())?;",
        "                if false && found {\n                    fresh.add((*r, t.clone()), || ())?;",
        "datalog_deletion_rederives_facts_with_another_derivation",
    ),
    Mutation(
        "Datalog deletion keeps a fact supported by premises of its own rank",
        DATALOG,
        "                    if m >= max {",
        "                    if m > max {",
        "datalog_facts_that_only_support_each_other_are_deleted",
    ),
    Mutation(
        "Datalog deletion does not recheck the facts derived through a deleted fact",
        DATALOG,
        "                    queue.insert((rank, rel, g));",
        "                    let _ = (rank, rel, g);",
        "datalog_deletions_reach_facts_derived_through_deleted_ones",
    ),
    Mutation(
        "Datalog counting reads every other literal in the new version (joint changes counted twice)",
        DATALOG,
        "            ctx.split = Split::At(*i);",
        "            ctx.split = Split::At(usize::MAX);",
        "datalog_counting_counts_a_derivation_gained_twice_once",
    ),
    Mutation(
        "a Datalog update undoes a recursive relation until that has cost as much as a full evaluation",
        DATALOG_FORECAST,
        "        if rest > left || spent > whole {",
        "        if false && rest > left {",
        "an_update_that_undoes_most_of_a_result_gives_up_early",
        target="datalog",
    ),
    Mutation(
        "a Datalog update judges a wave of deletions by the first facts in it",
        DATALOG_FORECAST,
        "        let more = if spent < whole / EVIDENCE {",
        "        let more = if false {",
        "facts_with_many_derivations_are_worth_checking",
        target="datalog",
    ),
    Mutation(
        "a Datalog update takes the derivations that a join gains for losses",
        DATALOG,
        "                losses.go_on(if lost { ctx.c.work - before } else { 0 }, ctx.c)?;",
        "                losses.go_on(ctx.c.work - before, ctx.c)?;",
        "an_update_gives_up_on_a_join_that_loses_most_derivations_not_on_one_that_gains_them",
        target="datalog",
    ),
    Mutation(
        "a Datalog update reads a relation for every change that joins with nothing, without end",
        DATALOG_FORECAST,
        "        let search = self.work.saturating_add(self.units).saturating_add(more);",
        "        let search = u64::MAX.max(more);",
        "an_update_stops_when_it_reads_a_relation_for_every_change_in_vain",
        target="datalog",
    ),
    Mutation(
        "a Datalog update looks at its bounds only now and then, after a million units of work",
        DATALOG,
        "    if c.work <= c.clear {",
        "    if c.work <= c.clear || c.work % (1 << 20) != 0 {",
        "one_changed_fact_takes_an_update_no_further_than_an_evaluation",
        target="datalog",
    ),
    Mutation(
        "a Datalog update undoes all that one changed fact took part in before it weighs that",
        DATALOG_FORECAST,
        "        if rest == 0 {",
        "        if rest < u64::MAX {",
        "one_changed_fact_that_takes_most_away_is_not_followed_to_the_end",
        target="datalog",
    ),
    Mutation(
        "Datalog ignores changes of negated relations",
        DATALOG,
        "                    if was != is {",
        "                    if false && was != is {",
        "datalog_negation_follows_the_negated_relation",
    ),
    Mutation(
        "Datalog looks for an aggregate's lost matches in the new version",
        DATALOG,
        "                ctx.split = if sign < 0 { Split::Old } else { Split::New };",
        "                ctx.split = if sign < 0 { Split::New } else { Split::New };",
        "datalog_aggregate_groups_follow_lost_matches",
    ),
    Mutation(
        "a Datalog sum whose additions left 128 bits on the way and came back loses its total",
        DATALOG,
        "            self.wraps += if x < 0 { -1 } else { 1 };",
        "            self.wraps += 1;",
        "sums_are_exact_in_every_order",
        target="datalog",
    ),
    Mutation(
        "a negated Datalog string test holds for arguments that are not strings",
        DATALOG,
        "                holds == Some(!*neg)",
        "                holds.unwrap_or(false) != *neg",
        "string_tests_and_their_negations_need_two_strings",
        target="datalog",
    ),
    Mutation(
        "the Datalog parser does not count signs as levels of nesting (the stack overflows)",
        DATALOG_SYNTAX,
        "            return self.nested(|p| {\n"
        "                p.next();\n"
        "                Ok(ExprAst::Neg(Box::new(p.unary()?)))\n"
        "            });",
        "            self.next();\n            return Ok(ExprAst::Neg(Box::new(self.unary()?)));",
        "deep_nesting_is_refused_whatever_its_form",
        target="datalog",
    ),
    Mutation(
        "the conservative Datalog policy maintains deletions without reporting a rebuild",
        DATALOG_API,
        "edb::first_deletion(me, target, &path, used)",
        "edb::first_deletion(me, target, &path, used).filter(|_| false)",
        "datalog_conservative_policy_rebuilds_after_a_deletion",
    ),
    Mutation(
        "the conservative Datalog policy takes a label for deleted that the other label attribute still provides",
        DATALOG_EDB,
        ".filter(|l| !after.contains(l))",
        ".filter(|_| after.len() < usize::MAX)",
        "conservative_rebuilds_follow_the_facts_that_commits_delete",
        target="datalog",
    ),
    Mutation(
        "a Datalog build numbers the values of an undirected edge at its smaller handle",
        DATALOG_EDB,
        "                if s.is_directed() || names.get(h) <= names.get(a.node) {",
        "                if s.is_directed() || h <= a.node {",
        "tests::declarative_indexes_do_the_same_work_whatever_discarded_branches_interned",
        target="lib",
    ),
    Mutation(
        "Datalog results cached by version depth (shared sibling state)",
        DATALOG_API,
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n",
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n" + SHARED_BY_DEPTH.replace("RESULT", "Datalog"),
        "datalog_sibling_results_are_independent",
    ),
    Mutation(
        "Datalog explanations accept premises of any rank (a fact can justify itself)",
        DATALOG,
        "            (StratumKind::Recursive, Some(r)) => Some((&in_s[..], *r)),",
        "            (StratumKind::Recursive, Some(r)) => Some((&in_s[..], r.saturating_add(u64::MAX))),",
        "datalog_explanations_never_justify_a_fact_by_itself",
    ),
    Mutation(
        "Datalog explanations list a premise that several steps share before one of them",
        DATALOG,
        "    Ok(premises_last(steps))",
        "    let _ = premises_last;\n    Ok(steps)",
        "explanations_list_shared_premises_after_every_use",
        target="datalog",
    ),
    Mutation(
        "a Datalog index keeps the values that no fact of its version holds (memory of an endless stream grows)",
        DATALOG,
        "    new.dict.settle(uses, &mut env.c.copies);",
        "    drop(uses);",
        "replaced_values_are_freed_with_the_versions_that_held_them",
        target="datalog",
    ),
    Mutation(
        "Datalog change feeds take the numbers of values in two versions for the values",
        DATALOG_CHANGES,
        "Some(same) if same == term => Some(id),",
        "Some(_) => Some(id),",
        "datalog::tests::the_dictionary_holds_the_values_of_the_facts",
        target="lib",
    ),
    Mutation(
        "RDFC-1.0 keeps the first permutation of a group instead of the one with the smallest path",
        RDF_CANON,
        "if !f.skipped && f.chosen.as_ref().is_none_or(|(c, _)| f.path < *c) {",
        "if !f.skipped && f.chosen.is_none() {",
        "rdf::tests::canonical_forms_do_not_depend_on_blank_node_labels",
        target="lib",
    ),
    Mutation(
        "RDFC-1.0 lets the permutations of a group share one issuer",
        RDF_CANON,
        "f.single = f.perm.windows(2).all(|w| w[0] == w[1]);",
        "f.single = true;",
        "rdf::tests::canonical_forms_do_not_depend_on_blank_node_labels",
        target="lib",
    ),
    Mutation(
        "the RDFC-1.0 work limit is never enforced",
        RDF_CANON,
        "if self.used > self.limit {",
        "if false && self.used > self.limit {",
        "rdf::tests::the_work_limit_stops_canonicalization",
        target="lib",
    ),
    Mutation(
        "isomorphic blank node components get the same stable labels (and merge)",
        RDF_DATASET,
        "if copy > 0 {",
        "if false && copy > 0 {",
        "rdf::tests::isomorphic_blank_node_components_stay_apart",
        target="lib",
    ),
    Mutation(
        "an annotation property with two values is folded into one attribute (a value is lost)",
        RDF_MAPPING,
        "if attrs.insert(key, literal_to_value(l)).is_some() {",
        "if attrs.insert(key, literal_to_value(l)).is_some() && false {",
        "rdf::tests::annotations_that_would_lose_values_stay_triples",
        target="lib",
    ),
    Mutation(
        "an attribute with the key rdf:reifies is written, and read back as triples",
        RDF_MAPPING,
        "    if key == RDF_REIFIES {",
        "    if false {",
        "rdf::tests::attributes_that_would_not_fold_back_are_rejected",
        target="lib",
    ),
    Mutation(
        "the reifier of an annotation gets the label of a blank node inside a triple term",
        RDF_MAPPING,
        "        mark_blanks(&term, &mut labels);",
        "        if term.is_resource() {\n            mark_blanks(&term, &mut labels);\n        }",
        "rdf::tests::reifier_labels_avoid_blank_nodes_inside_triple_terms",
        target="lib",
    ),
    Mutation(
        "a re-import keeps the triples a release dropped between nodes that stay",
        RDF_MAPPING,
        "removed_records.push((u, v, k.clone()));",
        "let _ = (u, v, k);",
        "rdf::tests::reimports_remove_dropped_triples_between_kept_nodes",
        target="lib",
    ),
    Mutation(
        "an appended document shares the blank nodes of the workspace that have its labels",
        SPARQL_CHANGE,
        'Term::blank_unchecked(format!("new {label}").into())',
        "Term::blank_unchecked(label.clone())",
        "rdf::tests::appended_blank_nodes_are_new_ones",
        target="lib",
    ),
    Mutation(
        "carriage returns in literals are written unescaped",
        RDF_TERM,
        "'\\r' => Some(\"\\\\r\"),",
        "'\\r' => None,",
        "rdf::tests::control_characters_round_trip_through_every_format",
        target="lib",
    ),
    Mutation(
        "language tags keep the case they were written in (one literal, two nodes)",
        RDF_LEX,
        "Ok((tag.to_ascii_lowercase(), direction))",
        "Ok((tag.to_string(), direction))",
        "rdf::tests::language_tags_are_case_insensitive",
        target="lib",
    ),
    Mutation(
        "relative references resolve /../ without removing a segment",
        RDF_IRI,
        "            input = &input[3..];\n            output.pop();",
        "            input = &input[3..];",
        "rdf::iri::tests::rfc3986_reference_resolution_examples",
        target="lib",
    ),
    Mutation(
        "a time without a time zone is compared as if it were UTC",
        RDF_XSD,
        "const H14: i128 = 14 * 3600;",
        "const H14: i128 = 0;",
        "rdf::xsd::tests::dates_and_times_follow_the_partial_order",
        target="lib",
    ),
    Mutation(
        "the Turtle writer nests brackets and triple terms deeper together than the parser reads",
        RDF_LAYOUT,
        "        d > MAX_INLINE || max.is_some_and(|max| d + self.term_levels(b) > max)",
        "        d > MAX_INLINE",
        "rdf::tests::documents_at_the_nesting_limit_can_be_read_back",
        target="lib",
    ),
    Mutation(
        "a blank node without a label takes one that the document uses further on",
        RDF_TURTLE,
        "        let reserved = self.reserved.get_or_insert_with(|| numbered_labels(text));",
        "        let reserved = self.reserved.insert(numbered_labels(&text[..self.lx.pos]));",
        "rdf::tests::generated_labels_leave_out_those_of_the_document",
        target="lib",
    ),
    Mutation(
        "a standing query looks for the matches an update loses in the target version",
        STANDING_API,
        "                let mut sides = [side(&old_cx, lost_rows), side(&new_cx, gained_rows)];",
        "                let mut sides = [side(&new_cx, lost_rows), side(&new_cx, gained_rows)];",
        "standing_lost_matches_are_found_on_the_previous_version",
    ),
    Mutation(
        "a standing query seeds delta queries at changed nodes only (changed edges seed nothing)",
        STANDING,
        "        for &(a, b) in &changed.edges {",
        "        for &(a, b) in changed.edges.iter().take(0) {",
        "standing_new_edges_between_existing_nodes_seed_matches",
    ),
    Mutation(
        "a standing query's prefixes may bind changed edges (a match with two changed edges counts twice)",
        STANDING,
        "        if self.changed.edge(view.key(edge.0, edge.1)) {\n            return false;",
        "        if false && self.changed.edge(view.key(edge.0, edge.1)) {\n            return false;",
        "standing_a_triangle_closed_by_two_new_edges_counts_once",
    ),
    Mutation(
        "a standing query's edge seeds may start at a changed node (a new node and its edge count twice)",
        STANDING,
        "            if self.changed.node(cur) || !self",
        "            if false && self.changed.node(cur) || !self",
        "standing_a_new_node_and_its_edges_count_once",
    ),
    Mutation(
        "a standing query seeds an undirected edge in one orientation only",
        STANDING,
        "        _ => vec![edge, back],",
        "        _ => vec![edge],",
        "standing_undirected_edges_seed_both_orientations",
    ),
    Mutation(
        "a standing query takes the end of an undirected edge that came first for its start",
        STANDING_VIEW,
        "self.edge_weight(tail, head).map(|_| self.edge(tail, head))",
        "self.edge_weight(tail, head).map(|_| self.key(tail, head))",
        "the_relationships_of_an_undirected_graph_have_one_orientation",
        target="standing_queries",
    ),
    Mutation(
        "a match that an update of a standing query finds brings a trail of its own",
        STANDING_STATE,
        "                    sharing.join(&mut at.at, row, &beside);",
        "                    let _ = &beside;",
        "query::standing::tests::matches_of_an_update_share_the_trails_that_are_there",
        target="lib",
    ),
    Mutation(
        "a new edge makes a standing query look at all edges of a hub that lacks the label",
        STANDING,
        " || !self.labels_fit(rel.src, cur) {",
        " || false && !self.labels_fit(rel.src, cur) {",
        "a_new_relationship_at_a_hub_without_the_label_costs_little",
        target="standing_queries",
    ),
    Mutation(
        "a subquery behind a projection takes a name for what it was before",
        STANDING_SHAPE,
        "                        outer: &outer,\n                        rows: &scope,",
        "                        outer: &visible,\n                        rows: &scope,",
        "attributes_are_read_of_the_kind_of_element_that_a_name_stands_for",
        target="standing_queries",
    ),
    Mutation(
        "clauses that a changed element is not connected to may bind other changed ones before it",
        STANDING,
        "            if clean\n                && (self.changed.edge(view.key(edge.0, edge.1))\n"
        "                    || step.new",
        "            if false && clean\n                && (self.changed.edge(view.key(edge.0, edge.1))\n"
        "                    || step.new",
        "standing_unconnected_patterns_count_two_changes_once",
    ),
    Mutation(
        "a standing query keeps the row of nulls of an OPTIONAL MATCH that gets a match",
        STANDING,
        "                if search.matches_unchanged(k, prefix)? {",
        "                if true || search.matches_unchanged(k, prefix)? {",
        "standing_optional_matches_trade_places_with_their_row_of_nulls",
    ),
    Mutation(
        "a standing query goes on from a row of nulls that only one version has",
        STANDING,
        "                || k < self.clean && self.touched.contains(&self.key(start))",
        "                || false",
        "standing_a_row_of_nulls_of_one_version_is_no_prefix_in_the_other",
    ),
    Mutation(
        "a changed edge seeds variable-length relationships as their first hop only",
        STANDING,
        "        let before = (0, max.map(|max| max - 1));",
        "        let before = (0, Some(0));",
        "standing_trails_change_with_an_edge_in_their_middle",
    ),
    Mutation(
        "a standing query overlooks a change of a node in the middle of a trail that it holds",
        STANDING,
        "            let min = if held { 1 } else { min.max(1) };",
        "            let min = min.max(1);",
        "standing_held_trails_change_with_a_node_in_their_middle",
    ),
    Mutation(
        "a stage of a standing query overlooks the rows that others push off the page before it",
        STANDING_STATE,
        "page.outside(other, &moved, order)) {",
        "page.outside(other, &moved, order).into_iter().take(0)) {",
        "standing_a_page_hands_on_the_rows_that_others_shift",
    ),
    Mutation(
        "a row of a standing query stays in place when the row that it goes on from moves",
        STANDING_STATE,
        "            same_place(&a.0, &b.0) && rows(&a.1, &b.1).is_eq()",
        "            rows(&a.1, &b.1).is_eq()",
        "standing_rows_move_with_the_rows_they_go_on_from",
    ),
    Mutation(
        "a standing query searches a row that an update touched for changed elements once more",
        STANDING_STATE,
        "            if fits && !self.gained.contains(&a.at.at) {",
        "            if fits {",
        "standing_a_touched_row_goes_on_once",
    ),
    Mutation(
        "a standing query ignores attribute and label changes of nodes",
        STANDING_API,
        "            if reads.node_keys.reads(&c.key) {\n                nodes.insert(c.node);",
        "            if false && reads.node_keys.reads(&c.key) {\n                nodes.insert(c.node);",
        "standing_label_changes_are_followed",
    ),
    Mutation(
        "a standing query ignores the degree changes that degree() reads",
        STANDING_API,
        "            if reads.degrees && c.before.is_some() != c.after.is_some() {",
        "            if false && reads.degrees && c.before.is_some() != c.after.is_some() {",
        "standing_degree_changes_reach_the_matches_that_read_them",
    ),
    Mutation(
        "a standing query's sum adds the values of the members a group loses",
        STANDING_STATE,
        "V::Int(i) => self.ints += i128::from(sign) * i128::from(*i),",
        "V::Int(i) => self.ints += i128::from(*i),",
        "standing_sums_subtract_the_values_of_lost_members",
    ),
    Mutation(
        "the conservative standing-query policy maintains removals without reporting a rebuild",
        STANDING_API,
        "first_removal(&path, target, &query.reads)",
        "first_removal(&path, target, &query.reads).filter(|_| false)",
        "standing_conservative_policy_rebuilds_after_a_removal",
    ),
    Mutation(
        "standing-query results cached by version depth (shared sibling state)",
        STANDING_API,
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n",
        "    pub fn at(&self, target: &Snapshot) -> Result<Self> {\n"
        + SHARED_BY_DEPTH.replace("RESULT", "StandingQuery"),
        "standing_sibling_results_are_independent",
    ),
    Mutation(
        "a standing query's change feed lists a row lost and found again unchanged as removed and added",
        SPANS,
        "            Ordering::Equal => drop((old.next(), new.next())),",
        "            Ordering::Equal => {\n"
        "                removed.extend(old.next());\n                added.extend(new.next());\n"
        "            }",
        "standing_change_feeds_cancel_rows_lost_and_regained",
    ),
    Mutation(
        "SHACL dependency search never seeds the reads of inverse steps",
        SHACL_DEPS,
        "for &q in self.inv.get(p).map_or(&[][..], Vec::as_slice) {",
        "for &q in self.inv.get(p).map_or(&[][..], Vec::as_slice).iter().take(0) {",
        "shacl_inverse_steps_seed_the_dependency_search",
    ),
    Mutation(
        "SHACL dependency search stops at references to nested shapes",
        SHACL_DEPS,
        "Step::Eps => vec![x.clone()],",
        "Step::Eps => Vec::new(),",
        "shacl_dependency_search_follows_nested_shapes",
    ),
    Mutation(
        "SHACL ignores new objects of sh:targetObjectsOf predicates",
        SHACL_API,
        "let object = t.objects_of.contains(&ch.p);",
        "let object = false && t.objects_of.contains(&ch.p);",
        "shacl_target_objects_of_follow_their_predicate",
    ),
    Mutation(
        "SHACL ignores rdfs:subClassOf changes of the classes the shapes use",
        SHACL_API,
        "if old.subclasses(class) != new.subclasses(class) {",
        "if false && old.subclasses(class) != new.subclasses(class) {",
        "shacl_subclass_changes_reach_class_targets",
    ),
    Mutation(
        "the conservative SHACL policy maintains removals without reporting a rebuild",
        SHACL_API,
        "first_removal(c, me, to, path, graphs)",
        "first_removal(c, me, to, path, graphs).filter(|_| false)",
        "shacl_conservative_policy_rebuilds_after_a_removal",
    ),
    Mutation(
        "SHACL validations cached by version depth (shared sibling state)",
        SHACL_API,
        "    pub fn at(&self, target: &Snapshot) -> Result<Validator> {\n",
        "    pub fn at(&self, target: &Snapshot) -> Result<Validator> {\n"
        + SHARED_BY_DEPTH.replace("RESULT", "Validator"),
        "shacl_sibling_results_are_independent",
    ),
    Mutation(
        "sh:qualifiedValueShapesDisjoint counts values that conform to a sibling shape",
        SHACL_EVAL,
        "counts &= !self.conforms(*s, v);",
        "let _ = self.conforms(*s, v);",
        "shacl_qualified_disjoint_values_exclude_sibling_shapes",
    ),
    Mutation(
        "a check of a nested shape ends before a query that signals a failure",
        SHACL_EVAL,
        "let stop = first && !shape.can_fail;",
        "let stop = first;",
        "a_nested_check_that_has_failed_goes_on_to_the_queries",
        target="shacl",
    ),
    Mutation(
        "the labels of blank nodes in the shapes graph decide which constraint comes first",
        "crates/chronograph-core/src/shacl/shapes/triples.rs",
        "                let stable = self.stable.get_or_init(|| self.stable_labels());",
        "                let stable = self.stable.get_or_init(HashMap::new);",
        "the_names_of_blank_nodes_in_shapes_decide_about_nothing",
        target="shacl",
    ),
    Mutation(
        "SHACL shapes that no target leads to are not checked",
        SHACL_SHAPES,
        "    Compiler::run(g, &kinds, &components, &in_order(g, &shapes)?, true)?;\n",
        "",
        "unused_definitions_are_checked_but_change_no_validation",
        target="shacl",
    ),
    Mutation(
        "a blank node of the shapes graph equals the one of the data that has its label",
        SHACL_EVAL,
        "if !(values.contains(t) && self.shared.has_term(t)) {",
        "if !values.contains(t) {",
        "a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it",
        target="shacl",
    ),
    Mutation(
        "a query takes a parameter for the blank node of the data that has its label",
        SHACL_QUERIES,
        "(!shared.has(label)).then(",
        "(false && !shared.has(label)).then(",
        "a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it",
        target="shacl",
    ),
    Mutation(
        "a query names a blank node of the shapes graph as a triple term of the data can name another one",
        SHACL_QUERIES,
        "pub(crate) const MARK: char = char::MAX;",
        "pub(crate) const MARK: char = '\\u{EFFFF}';",
        "a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it",
        target="shacl",
    ),
    Mutation(
        "a SHACL validator goes on with the shared blank nodes of the version that it left",
        SHACL_API,
        "            && inner.shapes.shared(compared, to) != *shared\n",
        "            && inner.shapes.shared(compared, to) != *shared\n            && false\n",
        "validations_follow_the_blank_nodes_that_the_shapes_graph_shares_with_the_data",
        target="shacl",
    ),
    Mutation(
        "a validation report makes one node of a shape and a focus node with its label",
        SHACL_API,
        "        twice.retain(|label| !shared.has(label));\n",
        "        twice.retain(|label| false && !shared.has(label));\n",
        "reports_keep_the_blank_nodes_of_the_shapes_graph_and_of_the_data_apart",
        target="shacl",
    ),
    Mutation(
        "a rebuilt SHACL validator reports every result as removed and inserted",
        SHACL_API,
        "= store.churn(&self.inner.store).counts();",
        "= (store.result_count, self.inner.store.result_count);",
        "counters_report_only_the_results_that_changed",
        target="shacl",
    ),
    Mutation(
        "the values of a component's parameters are not checked against their declarations",
        SHACL_SHAPES,
        "    check_parameters(g, &kinds, &components, &shapes)?;\n",
        "",
        "shapes_graphs_follow_the_syntax_rules_of_the_recommendation",
        target="shacl",
    ),
    Mutation(
        "a cycle of shapes through sh:xone counts as one without negation",
        "crates/chronograph-core/src/shacl/shapes/recursion.rs",
        "add(members, p, p == XONE);",
        "add(members, p, false);",
        "ill_formed_shapes_graphs_are_rejected",
        target="shacl",
    ),
    Mutation(
        "a recursive shape keeps what an assumption that turned out wrong has decided",
        SHACL_EVAL,
        "            if self.pairs[reader].1 {\n                self.queue.insert(reader);\n            }\n",
        "            let _ = reader;\n",
        "recursive_shapes_have_their_greatest_solution",
        target="shacl",
    ),
    Mutation(
        "a pattern of a query that nothing connects to the focus node is not read",
        SPARQL_PREBOUND,
        "        for t in open {\n            self.unconnected(t);\n        }\n",
        "        let _ = open;\n",
        "updates_validate_what_a_query_connects_to_a_change",
        target="shacl",
    ),
    Mutation(
        "a query's path of length zero does not read whether the node is in the graph",
        SPARQL_PREBOUND,
        "(_, End::At(q, true)) => self.reads.around(*q),\n",
        "(_, End::At(q, true)) => {\n                let _ = q;\n            }\n",
        "updates_validate_what_a_query_connects_to_a_change",
        target="shacl",
    ),
    Mutation(
        "a sequence of steps that may be empty matches a constant that the graph does not have",
        SPARQL_PREBOUND,
        "asks_for_node(p, start && i == 0, end && i + 1 == items.len())",
        "asks_for_node(p, start, end)",
        "sparql::prebound::tests::paths_with_steps_that_may_be_empty_ask_whether_their_ends_are_in_the_graph",
        target="lib",
    ),
    Mutation(
        "an update skips the focus nodes for which a query of a new validation would fail",
        SHACL_API,
        "Some(n @ 1..)) = (&c.hazards, hazards) {",
        "Some(n @ u64::MAX..)) = (&c.hazards, hazards) {",
        "updates_fail_where_a_query_of_a_new_validation_does",
        target="shacl",
    ),
    Mutation(
        "a triple term near the limit of nesting is no reason to evaluate the queries again",
        SHACL_HAZARDS,
        "|| self.levels < MAX_NESTING &&",
        "|| false && self.levels < MAX_NESTING &&",
        "updates_fail_where_a_query_of_a_new_validation_does",
        target="shacl",
    ),
    Mutation(
        "OPTIONAL in a query relies on variables that only later patterns bind",
        SPARQL_PREBOUND,
        "                    let left = restrict(&places, &vars);\n",
        "                    let left = places.clone();\n",
        "updates_find_the_dependencies_that_do_not_follow_a_path",
        target="shacl",
    ),
    Mutation(
        "LIMIT and SAMPLE in a query take solutions in the order in which the engine finds them",
        SPARQL_PREBOUND,
        "                settle_order(q);\n",
        "                let _ = q;\n",
        "updates_find_the_dependencies_that_do_not_follow_a_path",
        target="shacl",
    ),
    Mutation(
        "a query of a shape takes the first of two terms that are equal for ORDER BY as the engine finds them",
        SPARQL_PREBOUND,
        "            exact_order: true,\n",
        "",
        "updates_find_the_dependencies_that_do_not_follow_a_path",
        target="shacl",
    ),
    Mutation(
        "a path of length zero does not lead from a given term that the graph does not have to itself",
        SPARQL_PREBOUND,
        "                    return self.run_inserted(q, values);\n",
        "",
        "sparql::prebound::tests::one_plan_for_all_nodes_gives_what_values_insertion_gives",
        target="lib",
    ),
    Mutation(
        "a SPARQL text may nest deeper than the stack is sure to hold",
        SPARQL_PARSER,
        "        if self.depth == MAX_NESTING {",
        "        if self.depth == MAX_NESTING + 1 {",
        "nesting_is_limited_to_128_levels",
        target="sparql",
    ),
    Mutation(
        "the first SPARQL query on a snapshot joins in another order than the next one",
        SPARQL_STORE,
        "        let index = self.index();\n        let pred = self.id(p);\n",
        "        let Some(index) = self.snapshot.as_ref().and_then(|s| s.inner.sparql.get()) else {\n"
        "            return 1;\n        };\n        let pred = self.id(p);\n",
        "the_order_of_solutions_does_not_depend_on_earlier_queries",
        target="sparql",
    ),
    Mutation(
        "graphs of FROM share their blank nodes (a union instead of the RDF merge)",
        SPARQL_STORE,
        "        self.merge = (named.contains(&true) || !shared.is_empty()).then(|| Merge {",
        "        self.merge = (false && !shared.is_empty()).then(|| Merge {",
        "a_merge_does_not_share_blank_nodes",
        target="sparql",
    ),
    Mutation(
        "a subquery in EXISTS does not see the solution at hand",
        SPARQL_ALGEBRA,
        "        if !self.exists.is_empty() {\n            self.correlate(scope);",
        "        if false && !self.exists.is_empty() {\n            self.correlate(scope);",
        "exists_gives_its_solution_to_subqueries",
        target="sparql",
    ),
    Mutation(
        "a triple term at the end of a path stays a variable although EXISTS gives all of its parts a value",
        SPARQL_ALGEBRA,
        "            && ts.iter().any(has_term_at_path)\n",
        "            && ts.iter().take(0).any(has_term_at_path)\n",
        "exists_puts_its_values_into_triple_terms",
        target="sparql",
    ),
    Mutation(
        "a SPARQL query computes all solutions although LIMIT, ASK or EXISTS needs a part of them",
        SPARQL_EVAL,
        "        self.eager = stateful(op);",
        "        self.eager = true || stateful(op);",
        "sparql::pipeline::tests::nothing_is_read_that_the_answer_does_not_need",
        target="lib",
    ),
    Mutation(
        "a SPARQL query checks all parallel edges between two nodes before it gives the first",
        SPARQL_STORE,
        "            if found.is_some() && (n >= most || fits && info.pred == UNBOUND) {",
        "            if found.is_some() && n >= most {",
        "what_comes_after_the_answer_can_be_anything",
        target="sparql",
    ),
    Mutation(
        "a SPARQL path between two given nodes reads every triple of the first one",
        SPARQL_PATHS,
        "            (Some(node), target)\n        } else {",
        "            (Some(node), target.filter(|_| false))\n        } else {",
        "a_limit_reads_the_edges_that_its_answers_need",
        target="sparql",
    ),
    Mutation(
        "a SPARQL path gives a node again to which several ways lead",
        SPARQL_PATHS,
        "                None => is_closure || self.seen.insert(end),",
        "                None => is_closure || self.seen.insert(end) || true,",
        "a_limit_reads_the_edges_that_its_answers_need",
        target="sparql",
    ),
    Mutation(
        "a filter in a group inside an OPTIONAL sees the solutions before it",
        SPARQL_ALGEBRA,
        "        let (a, filters, scope) = self.parts(p)?;\n",
        "        let (a, filters, scope) = match self.parts(p)? {\n"
        "            (Op::Filter(fs, a), own, scope) if own.is_empty() => (*a, fs, scope),\n"
        "            parts => parts,\n"
        "        };\n",
        "a_filter_in_a_group_of_its_own_does_not_see_the_solutions_before_an_optional",
        target="sparql",
    ),
    Mutation(
        "ORDER BY puts equal values in the order of their texts before it asks the next condition",
        SPARQL_EVAL,
        "                let c = if *descending { c.reverse() } else { c };\n",
        "                let id = |t: &Option<Tid>| t.map(|t| self.store.id(t));\n"
        "                let c = c.then_with(|| id(x).cmp(&id(y)));\n"
        "                let c = if *descending { c.reverse() } else { c };\n",
        "equal_values_leave_the_order_to_the_next_condition",
        target="sparql",
    ),
    Mutation(
        "MIN and GROUP_CONCAT leave out what is unbound",
        SPARQL_EVAL,
        "            AggFunc::Sum | AggFunc::Avg | AggFunc::Min | AggFunc::GroupConcat if errors > 0 => None,\n",
        "            AggFunc::Sum | AggFunc::Avg if errors > 0 => None,\n",
        "an_unbound_value_is_a_value_to_an_aggregate",
        target="sparql",
    ),
    Mutation(
        "a new blank node gets the label of one inside a triple term that is a parameter",
        SPARQL_ALGEBRA,
        "            self.store.reserve(t);\n",
        "            let _ = t;\n",
        "new_blank_nodes_are_none_of_those_in_parameters",
        target="sparql",
    ),
    Mutation(
        "the functions RAND, STRUUID and BNODE are called as solutions are asked for, not step by step",
        SPARQL_EVAL,
        "        self.eager = stateful(op);",
        "        self.eager = false && stateful(op);",
        "the_order_of_solutions_is_the_one_of_evaluating_step_by_step",
        target="sparql",
    ),
    Mutation(
        "a SPARQL join compares every left solution with all right ones that share a variable with it",
        SPARQL_PIPELINE,
        "        if self.indexes.len() >= MAX_INDEXES {",
        "        if true || self.indexes.len() >= MAX_INDEXES {",
        "sparql::pipeline::tests::joins_compare_only_solutions_that_can_agree",
        target="lib",
    ),
    Mutation(
        "a SPARQL pattern finds a triple term inside another one only if a triple has it as its object",
        SPARQL_STORE,
        "        if !object || self.standing.is_some() {",
        "        if false && !object || self.standing.is_some() {",
        "patterns_match_triple_terms_like_a_search_through_all_triples",
        target="sparql",
    ),
    Mutation(
        "a triple term that a SPARQL query puts together misses the blank nodes that a merge has renamed",
        SPARQL_STORE,
        "            match self.restore_blanks(&term, i)? {",
        "            match Some(term) {",
        "from_equals_the_merge_written_out",
        target="sparql",
    ),
    Mutation(
        "only the first triple of a standing SPARQL pattern sees a change",
        f"{LIVE_SPARQL}/flow/pattern.rs",
        "for (k, _) in l.probes.with(&hit.pattern) {",
        "for (k, _) in l.probes.with(&hit.pattern).filter(|_| i == 0) {",
        "a_batch_can_change_both_sides_of_a_join",
        target="standing_sparql",
    ),
    Mutation(
        "a kept answer over a merge of graphs overlooks a graph with the label of a blank node",
        f"{LIVE_SPARQL}/depends.rs",
        "                    if relabels(g)\n",
        "                    if check_label(g).is_err()\n",
        "a_graph_with_the_label_of_a_merged_blank_node_changes_that_label",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL OPTIONAL counts pairs its filter rejects",
        f"{LIVE_SPARQL}/flow/join.rs",
        "if let Some(expr) = condition {",
        "if let Some(expr) = condition.filter(|_| false) {",
        "standing_sparql_optional_tracks_passing_matches_only",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL MINUS removes solutions sharing no bound variable",
        f"{LIVE_SPARQL}/flow/join.rs",
        "if !minus || shared {",
        "if !minus || shared || true {",
        "standing_sparql_minus_needs_a_shared_binding",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL EXISTS forgets its reads after evaluation",
        f"{LIVE_SPARQL}/flow.rs",
        "l.watches.remember(k, self.ev.store, self.w)?;",
        "let _ = access(self.ev.store).take();",
        "standing_sparql_exists_remembers_an_unsuccessful_scan",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL page follows its end but not its beginning",
        f"{LIVE_SPARQL}/flow/group.rs",
        "for cut in [begin, end] {",
        "for cut in [end] {",
        "standing_sparql_pages_move_even_when_the_added_row_is_not_on_the_page",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL query keeps the order of a superseded plan",
        f"{LIVE_SPARQL}/flow/pattern.rs",
        "if Some(&r) != l.plans.get(&key) {",
        "if false && Some(&r) != l.plans.get(&key) {",
        "standing_sparql_replans_ties_and_order_sensitive_aggregates",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL merge loses a triple when one graph loses it",
        f"{LIVE_SPARQL}/data.rs",
        "} else if n == 1 {",
        "} else if n >= 1 {",
        "standing_sparql_union_of_from_graphs_counts_a_triple_once",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL feed removes a duplicate only once",
        f"{LIVE_SPARQL}/mod.rs",
        "    let (added, removed) = difference(old, new, Ord::cmp);\n",
        "    let (added, mut removed) = difference(old, new, Ord::cmp);\n    removed.dedup();\n",
        "standing_sparql_optional_tracks_passing_matches_only",
        target="standing_sparql",
    ),
    Mutation(
        "standing SPARQL ignores changes of annotations on existing edges",
        f"{LIVE_SPARQL}/data.rs",
        "let presence = before.is_some() != after.is_some();",
        "let presence = before.is_some() != after.is_some(); if !presence { continue; }",
        "standing_sparql_annotation_changes_do_not_lose_the_assertion",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL update does not stop at its work budget",
        f"{LIVE_SPARQL}/mod.rs",
        "if self.stats.work > self.limit {",
        "if false && self.stats.work > self.limit {",
        "standing_sparql_large_changes_record_an_abandoned_update",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL update checks the budget only after a whole EXISTS",
        f"{LIVE_SPARQL}/data.rs",
        "if store.matched.saturating_add(store.compared) > self.limit {",
        "if false && store.matched.saturating_add(store.compared) > self.limit {",
        "the_budget_stops_a_single_large_exists_before_it_finishes",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL query skips a named graph before evaluating its initial VALUES",
        f"{LIVE_SPARQL}/reads.rs",
        "Op::Steps(first, _) => requires_triple(first),",
        "Op::Steps(_, _) => true,",
        "an_intermediate_limit_precedes_a_miss_in_a_named_graph",
        target="standing_sparql",
    ),
    Mutation(
        "a standing SPARQL COUNT of a variable includes unbound occurrences",
        f"{LIVE_SPARQL}/flow/group.rs",
        "if v[s].is_some() {",
        "if true || v[s].is_some() {",
        "a_variable_count_skips_unbound_members_without_reading_the_group",
        target="standing_sparql",
    ),
    Mutation(
        "a SPARQL update renames blank nodes with attributes (the attributes are lost)",
        SPARQL_CHANGE,
        "            if carries {\n",
        "            if false && carries {\n",
        "blank_nodes_with_more_than_rdf_keep_their_labels",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update gives the triples around a new one the weight 1",
        SPARQL_CHANGE,
        "                if let Some(&weight) = weights.get(&edge) {",
        "                if let Some(&weight) = weights.get(&edge).filter(|_| false) {",
        "blank_nodes_with_more_than_rdf_keep_their_labels",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update removes a node with attributes together with its last triple",
        SPARQL_CHANGE,
        "lost.get(n) == Some(&degree) && g.state.node_attr_map(h).is_none()",
        "lost.get(n) == Some(&degree)",
        "an_update_changes_what_it_says_and_nothing_else",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update leaves the weight between two nodes as it was before their triples changed",
        SPARQL_CHANGE,
        "                if w != g.weight(s, o)? {",
        "                if false && w != g.weight(s, o)? {",
        "an_update_changes_what_it_says_and_nothing_else",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update leaves a gap in the numbers of equal blank node structures",
        SPARQL_CHANGE,
        "while let Some(copy) = family.last(from) {",
        "while let Some(copy) = family.last(from).filter(|_| false) {",
        "random_updates_equal_loading_the_resulting_dataset",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update looks for the copies of a structure by the first blank node, which can be an annotation",
        SPARQL_PLACES,
        "        let entry = [a, b, c, d, copy, node];\n",
        "        if node > 1 {\n            return;\n        }\n        let entry = [a, b, c, d, copy, node];\n",
        "copies_are_counted_by_the_blank_nodes_that_are_there",
        target="sparql",
    ),
    Mutation(
        "a SPARQL update finds the blank nodes in triple terms and names of graphs of an older version",
        SPARQL_PLACES,
        "        places.move_to(src);\n",
        "        if src.state.places.is_none() {\n            places.move_to(src);\n        }\n",
        "sparql::places::tests::a_moved_index_equals_a_new_one",
        target="lib",
    ),
    Mutation(
        "a SPARQL pattern takes an edge whose ends are no terms for a triple",
        SPARQL_STORE,
        "        if fits {\n            return Ok(());",
        "        if true || fits {\n            return Ok(());",
        "a_pattern_is_an_error_if_something_fits_that_is_no_triple",
        target="sparql",
    ),
    Mutation(
        "a SPARQL pattern leaves out attributes that are no annotation",
        SPARQL_STORE,
        "            let label = a.label.as_ref().map_err(Clone::clone)?;",
        "            let Ok(label) = a.label.as_ref() else {\n                continue;\n            };",
        "a_pattern_is_an_error_if_something_fits_that_is_no_triple",
        target="sparql",
    ),
    Mutation(
        "a literal as the predicate of a SPARQL pattern finds the edge that has its text as the key",
        RDF_MAPPING,
        "    let is_key = iri::is_absolute(predicate) && graph.is_none_or(is_graph_name);",
        "    let is_key = graph.is_none_or(is_graph_name);",
        "a_term_finds_the_same_triples_wherever_it_comes_from",
        target="sparql",
    ),
    Mutation(
        "GRAPH ?g in an EXISTS that gives ?g a literal looks for a graph with that name",
        SPARQL_PIPELINE,
        "                Some(only) if self.done == 1 && is_graph_name(only) => {",
        "                Some(only) if self.done == 1 && !only.is_empty() => {",
        "a_term_finds_the_same_triples_wherever_it_comes_from",
        target="sparql",
    ),
    Mutation(
        "a union of graphs takes a key with an empty graph name for a triple of the default graph",
        SPARQL_STORE,
        "            GraphSel::Union(gs) => gs.contains(graph),",
        "            GraphSel::Union(gs) => gs.contains(graph.filter(|g| !g.is_empty())),",
        "queries_find_the_triples_of_the_selected_graphs_by_their_keys",
        target="shacl",
    ),
    Mutation(
        "an updated SHACL validator accepts an edge that is no triple, on which a new one fails",
        SHACL_API,
        "        if let Err(e) = new.data.check() {",
        "        if let (true, Err(e)) = (false, new.data.check()) {",
        "validations_and_reasoners_fail_on_the_versions_on_which_new_ones_fail",
        target="shacl",
    ),
    Mutation(
        "a moved reasoner accepts an edge that is no triple, on which a new one fails",
        ONTOLOGY_REASONER,
        "        check_graphs(target, &self.shared.graphs, Some(self.snapshot()))?;\n",
        "",
        "validations_and_reasoners_fail_on_the_versions_on_which_new_ones_fail",
        target="shacl",
    ),
    Mutation(
        "a validator of entailments ignores the triples that are not entailed any more",
        SHACL_API,
        "        .changed_triples(new)?\n        .into_iter()\n",
        "        .changed_triples(new)?\n        .into_iter()\n        .filter(|(_, is_new)| *is_new)\n",
        "validations_of_entailments_equal_those_of_materialized_snapshots",
        target="shacl",
    ),
    Mutation(
        "a validator of entailments takes a literal that has a class by entailment for a focus node",
        SHACL_DATA,
        "        out.retain(|s| is_rdf(s, p));\n",
        "",
        "validations_of_entailments_equal_those_of_materialized_snapshots",
        target="shacl",
    ),
    Mutation(
        "a validator of entailments looks at every node whose types change",
        SHACL_API,
        "true => classes.contains(&ch.o),",
        "true => !classes.is_empty(),",
        "updates_of_entailed_validations_follow_the_changed_entailments",
        target="shacl",
    ),
    Mutation(
        "a query over several graphs misses the triples of the default graph",
        SPARQL_STORE,
        "GraphSel::Union(_) => sel.admits(split_key(key).1),",
        "GraphSel::Union(_) => self.named && sel.admits(split_key(key).1),",
        "queries_read_selected_graphs_as_one_graph",
        target="shacl",
    ),
    Mutation(
        "regular expressions let $ match before a final newline (Perl rather than XPath)",
        REGEX_VM,
        "Look::EndText => pos == b.len(),",
        "Look::EndText => pos == b.len() || (pos + 1 == b.len() && b[pos] == b'\\n'),",
        "regex::tests::multi_line_anchors_follow_xpath",
        target="lib",
    ),
    Mutation(
        "case-insensitive character ranges miss the case variants of their characters",
        REGEX_PARSE,
        "            range.with_case_variants()",
        "            range",
        "regex::tests::case_insensitivity_follows_case_variants",
        target="lib",
    ),
    Mutation(
        "regular expressions nest without a limit",
        REGEX_PARSE,
        "        if levels < MAX_NESTING {",
        "        if true || levels < MAX_NESTING {",
        "regex::tests::nesting_is_limited_and_needs_no_stack",
        target="lib",
    ),
    Mutation(
        "a replacement keeps the matches that a better one voids",
        REGEX_VM,
        "                open = rank - certain;\n                captured.truncate(open * width);\n",
        "                let _ = rank;\n",
        "regex::tests::replacing_in_one_pass_equals_a_search_after_every_match",
        target="lib",
    ),
    Mutation(
        "a replacement keeps the groups of every match that a better one may void",
        REGEX_VM,
        "            if room.is_some_and(|room| captured.len() > room) {",
        "            if false && room.is_some_and(|room| captured.len() > room) {",
        "regex::tests::matches_that_wait_take_little_memory_and_time",
        target="lib",
    ),
    Mutation(
        "the reasoner reads the triples of graphs that were not selected",
        RDF_GRAPHS,
        "        self.contains(graph).then_some(predicate)",
        "        (self.contains(graph) || true).then_some(predicate)",
        "ontology::tests::named_graphs_are_not_reasoned_over",
        target="lib",
    ),
    Mutation(
        "a triple is deleted from a union of graphs that still has it in another graph",
        RDF_GRAPHS,
        "        if !is_union {\n            return;\n",
        "        if true {\n            return;\n",
        "ontology::tests::a_triple_leaves_a_union_with_the_last_graph_that_has_it",
        target="lib",
    ),
    clause_mutation(
        "list rules read lists that do not end in rdf:nil",
        ["lmember(L, X) :- lcell(L, C), lend(C), t(C, rdf:first, X)."],
        "lmember(L, X) :- lcell(L, C), t(C, rdf:first, X).",
        "ontology::tests::rules_without_their_premises_derive_nothing",
    ),
    clause_mutation(
        "a class under one of two disjoint classes is reported unsatisfiable",
        ["unsat(C) :- ptype(C, A), t(A, owl:disjointWith, B), ptype(C, B)."],
        "unsat(C) :- ptype(C, A), t(A, owl:disjointWith, B).",
        "ontology::tests::class_level_rules_decide_subsumption_and_satisfiability",
    ),
    Mutation(
        "generalized triples with literal subjects are reported as RDF triples",
        ONTOLOGY_REASONER,
        '!s.starts_with(\'"\') && !s.starts_with("<<(") && is_iri(p)',
        '!s.starts_with("<<(") && is_iri(p)',
        "ontology::tests::what_is_left_out_of_the_datatype_rules_makes_no_difference",
        target="lib",
    ),
    clause_mutation(
        "the types of literals are not derived where a triple about rdf:type reads them",
        [
            "typed(D) :- datatype(D), t(rdf:type, P, _), P != owl:sameAs.",
            "typed(D) :- datatype(D), t(_, P, rdf:type), P != owl:sameAs.",
        ],
        "",
        "ontology::tests::triples_about_rdf_type_read_the_types_of_literals",
    ),
    clause_mutation(
        "a property chain through owl:differentFrom does not read which literals differ",
        ["paired(owl:differentFrom) :- about(_, rdf:first, owl:differentFrom)."],
        "",
        "ontology::tests::axioms_about_different_from_read_the_pairs_of_literals",
    ),
    Mutation(
        "the zeros of a floating-point type are one value, as for SPARQL",
        ONTOLOGY_DATATYPES,
        "value.canonical()).into())",
        'value.canonical().replace("-0.0E0", "0.0E0")).into())',
        "ontology::datatypes::tests::values_are_identical_not_equal",
        target="lib",
    ),
    Mutation(
        "a reasoner moved to another version keeps the entailments of its source",
        ONTOLOGY_REASONER,
        "        let index = self.index.at(target)?;",
        "        self.index.at(target)?;\n        let index = self.index.clone();",
        "ontology::tests::incremental_reasoning_equals_fresh_reasoning_on_random_histories",
        target="lib",
    ),
    Mutation(
        "Datalog deletion never rederives facts that still have another derivation (ontology histories)",
        DATALOG,
        "                if found {\n                    fresh.add((*r, t.clone()), || ())?;",
        "                if false && found {\n                    fresh.add((*r, t.clone()), || ())?;",
        "ontology::tests::incremental_reasoning_equals_fresh_reasoning_on_random_histories",
        target="lib",
    ),
    Mutation(
        "the greedy repair adds correspondences by increasing confidence",
        ONTOLOGY_REPAIR,
        "order.sort_by_key(|&i| (std::cmp::Reverse(weight[i]), i));",
        "order.sort_by_key(|&i| (weight[i], i));",
        "ontology::tests::repair_removes_the_cheapest_conflicting_correspondence",
        target="lib",
    ),
    Mutation(
        "the hitting-set bound adds up conflicts that share correspondences (prunes the optimum)",
        ONTOLOGY_REPAIR,
        "if c.iter().all(|x| !used.contains(x)) {",
        "if true {",
        "ontology::tests::exact_repairs_are_minimal_against_brute_force",
        target="lib",
    ),
    Mutation(
        "alignment ties go to the larger source IRI",
        ONTOLOGY_ALIGN,
        ".then_with(|| a.iris[x.0.0].cmp(&a.iris[y.0.0]))",
        ".then_with(|| a.iris[y.0.0].cmp(&a.iris[x.0.0]))",
        "ontology::tests::alignment_breaks_ties_by_iri_and_is_deterministic",
        target="lib",
    ),
    Mutation(
        "integration records the matcher as the provenance",
        ONTOLOGY_INTEGRATE,
        "Value::Str(options.provenance.as_str().into()),",
        "Value::Str(c.matcher.as_str().into()),",
        "ontology::tests::integration_records_provenance_and_builds_a_taxonomy",
        target="lib",
    ),
    Mutation(
        "integration drops the evidence of a correspondence whose SKOS triple another one has",
        ONTOLOGY_INTEGRATE,
        "if (first.confidence, &first.matcher) != (c.confidence, &c.matcher) {",
        "if false && (first.confidence, &first.matcher) != (c.confidence, &c.matcher) {",
        "ontology::tests::correspondences_that_share_a_triple_keep_their_evidence",
        target="lib",
    ),
    Mutation(
        "blank nodes of two ontologies with the same label become one node",
        RDF_BLANK,
        "    labels_apart(&new, &taken)\n",
        "    labels_apart(&new, &taken).into_iter().take(0).collect()\n",
        "ontology::tests::unions_are_rdf_merges",
        target="lib",
    ),
    Mutation(
        "a graph with a blank name is another one once the triple is gone that it had",
        RDF_BLANK,
        "    for ((_, key), _) in edges.iter().filter(|(_, there)| **there) {",
        "    for ((_, key), _) in edges.iter().filter(|(_, there)| **there && false) {",
        "ontology::tests::versions_share_a_blank_node_wherever_it_is_now",
        target="lib",
    ),
    Mutation(
        "revert undoes a merged-in commit against the merge base (its branch's earlier commits too)",
        "crates/chronograph-core/src/rewrite.rs",
        "    let changes = commit_diff(snapshot, meta).inverse();\n    let mut w = snapshot.branch();\n",
        '    let base = crate::version::lowest_common_ancestor(snapshot.meta(), parent).expect("one lineage");\n'
        "    let mut changes = GraphDiff::default();\n"
        '    for m in crate::version::descendant_path(base, meta).expect("a descendant") {\n'
        "        changes = changes.then(&commit_diff(snapshot, m), snapshot.is_directed())?;\n"
        "    }\n"
        "    let changes = changes.inverse();\n    let mut w = snapshot.branch();\n",
        "revert_undoes_a_merged_commit_against_its_own_parent",
    ),
    Mutation(
        "a merge does not record the version it merged (merged-in commits cannot be reverted)",
        MERGE,
        "    g.merging = Some(Merging::new(theirs, own));\n",
        "    drop(Merging::new(theirs, own));\n",
        "revert_undoes_a_merged_commit_against_its_own_parent",
    ),
    Mutation(
        "a merge starts from the common ancestor in the tree of parents (what was undone comes back)",
        "crates/chronograph-core/src/version.rs",
        "        if newer.merged.is_some() {\n            return None;",
        "        if false && newer.merged.is_some() {\n            return None;",
        "a_branch_merged_again_brings_only_what_is_new",
        target="merge",
    ),
    Mutation(
        "a merge of branches that merged each other takes one of its bases for all elements",
        "crates/chronograph-core/src/merge_base.rs",
        "        [base] => {\n            if let Some(path) = descendant_path(base, other) {",
        "        [base, ..] => {\n            if let Some(path) = descendant_path(base, other) {",
        "branches_that_merged_each_other_start_from_the_latest_change",
        target="merge",
    ),
    Mutation(
        "a merge that something else has made counts as one without changes of its own",
        "crates/chronograph-core/src/merge_base.rs",
        "                self.anything |= !version.explained;",
        "                self.anything |= false && !version.explained;",
        "merge_base::tests::a_merge_made_in_another_way_keeps_its_content",
        target="lib",
    ),
    Mutation(
        "an edge needs its ends although nodes are implied by their edges (a conflict about a term of RDF)",
        MERGE,
        "            if after.is_some() && nodes == Nodes::Explicit {",
        "            if after.is_some() {",
        "nodes_follow_from_edges_and_attributes_in_every_function",
        target="implied_nodes",
    ),
    Mutation(
        "a term stays without a triple when each side has taken another one of the last two",
        MERGE,
        "        let gone = named(&changes.removed_nodes).chain(ends).chain(targets);",
        "        let gone = named(&changes.removed_nodes).chain(ends.filter(|_| false)).chain(targets);",
        "versions_of_rdf_are_merged_as_sets_of_triples",
        target="implied_nodes",
    ),
    Mutation(
        "a merge whose nodes follow from their edges is made again as if they did not",
        "crates/chronograph-core/src/rewrite.rs",
        "            options.nodes = decisions.rule(at);\n",
        "",
        "a_merge_is_made_again_with_the_rule_that_made_it",
        target="implied_nodes",
    ),
    Mutation(
        "later merges do not know which nodes a merge has taken or kept by itself",
        "crates/chronograph-core/src/merge_base.rs",
        "                self.nodes.extend(version.delta.own_nodes());\n",
        "",
        "merge_base::tests::merges_that_imply_their_nodes_equal_their_definition",
        target="lib",
    ),
    Mutation(
        "an index of any version moves to a history started from another one",
        "crates/chronograph-core/src/version.rs",
        "None => break cur.continues.is_some() && cur.continues == from.successor(),",
        "None => break cur.continues.is_some(),",
        "only_an_index_of_the_cut_version_moves_on",
        target="without_history",
    ),
    Mutation(
        "a diff composes the commits after a cut from any older version",
        "crates/chronograph-core/src/version.rs",
        "if root.continues.is_none() || root.continues != start.successor() {",
        "if root.continues.is_none() {",
        "tests::a_version_without_history_shares_the_graph_and_releases_the_past",
        target="lib",
    ),
    Mutation(
        "a new history keeps the old one alive (memory of an endless stream grows)",
        GRAPH,
        "            merged: None,\n            explained: false,\n            continues: old.meta.successor(),\n",
        "            merged: Some(old.meta.clone()),\n            explained: false,\n"
        "            continues: old.meta.successor(),\n",
        "tests::a_version_without_history_shares_the_graph_and_releases_the_past",
        target="lib",
    ),
    Mutation(
        "advance moves the indexes to the last version only",
        "crates/chronograph-wasm/src/stream.rs",
        "            for f in &mut followers {\n                f.follow(&version, i)?;\n            }\n",
        "            for f in followers.iter_mut().filter(|_| i + 1 == commits.len()) {\n"
        "                f.follow(&version, i)?;\n            }\n",
        "stream::tests::advance_equals_one_request_per_commit_and_index",
        package="chronograph-wasm",
        target="lib",
    ),
    Mutation(
        "a flow whose source side lost an arc keeps its old cut",
        FLOW,
        "            after >= 0 && !(closes && within)\n",
        "            after >= 0 || (closes && within)\n",
        "reductions_away_from_the_flow_keep_the_cut",
        target="max_flow",
    ),
    Mutation(
        "a flow cut completely and solved from zero is reported as incremental",
        FLOW,
        "        if solver.stats.mode == UpdateMode::Incremental && nothing_left && value > 0 {",
        "        if false && nothing_left && value > 0 {",
        "a_flow_that_is_cut_completely_is_solved_from_zero",
        target="max_flow",
    ),
    Mutation(
        "a failed transaction leaves the IDs it interned in the lineage",
        GRAPH,
        "            g.lineage.symbols.release(claims);\n",
        "            g.lineage.symbols.keep(claims);\n",
        "tests::a_failed_update_request_takes_back_every_id_it_interned",
        target="lib",
    ),
    Mutation(
        "the table of ID ranks keeps the place of an ID that was taken back",
        SYMBOLS,
        "            self.vacant.insert(h);\n            ranks.change(h);\n",
        "            self.vacant.insert(h);\n",
        "symbols::tests::rank_tables_follow_handles_that_change_their_identifier",
        target="lib",
    ),
    Mutation(
        "the table of ID ranks reaches beyond the handles in use",
        SYMBOLS,
        "        ranks.valid = ranks.valid.min(self.next);\n",
        "",
        "symbols::tests::a_rank_table_ends_with_the_handles_in_use",
        target="lib",
    ),
    Mutation(
        "a statement that was stopped leaves its changes in the workspace",
        GRAPH,
        "        let g = &mut *self.graph;\n        // What the transaction has made",
        "        let g = &mut *self.graph;\n        if std::thread::panicking() {\n            return;\n"
        "        }\n        // What the transaction has made",
        "cancel::tests::an_edit_or_a_statement_happens_as_a_whole_or_not_at_all",
        target="lib",
    ),
    Mutation(
        "a batch of edits can be stopped half way",
        GRAPH,
        "            cancel::shield(|| f(self))\n",
        "            f(self)\n",
        "cancel::tests::an_edit_or_a_statement_happens_as_a_whole_or_not_at_all",
        target="lib",
    ),
    Mutation(
        "a call reports the token around another call as its own",
        "crates/chronograph-core/src/cancel/unwind.rs",
        "        Ok(stop) if stop.depth >= depth => Error::Cancelled {\n",
        "        Ok(stop) if stop.depth <= depth => Error::Cancelled {\n",
        "calls_nest_and_each_returns_the_error_for_its_own_token",
        target="cancel",
    ),
    Mutation(
        "a client that waits for its server cannot be stopped",
        REMOTE_PACED,
        "            cancel::check();\n            // A tenth of the wait at most is due to these pauses.\n",
        "            // A tenth of the wait at most is due to these pauses.\n",
        "remote::tests::a_cancelled_client_does_not_wait_for_its_server",
        target="lib",
    ),
    Mutation(
        "a lock has its name before it says who holds it",
        FILES,
        """                #[cfg(test)]
                if tests::STOP_BEFORE_LOCK_WRITE.replace(false) {
                    super::tests::step("lock: writing");
                }
                file.write_all(holder.as_bytes())?;
                match tmp.rename(&mut turns, |from| fs::hard_link(from, path)) {
""",
        """                let linked = tmp.rename(&mut turns, |from| fs::hard_link(from, path));
                #[cfg(test)]
                if tests::STOP_BEFORE_LOCK_WRITE.replace(false) {
                    super::tests::step("lock: writing");
                }
                file.write_all(holder.as_bytes())?;
                match linked {
""",
        "repo::files::tests::a_lock_is_not_visible_before_its_holder_is_written",
        target="lib",
    ),
    Mutation(
        "a lock without its name lies among the refs",
        FILES,
        "Unfinished::create(&root.join(super::MARKER))",
        "Unfinished::create(&path.with_file_name(super::MARKER))",
        "repo::files::tests::a_lock_that_is_being_written_is_in_nobodys_way",
        target="lib",
    ),
    Mutation(
        "an operation that is stopped while it lets go of a lock leaves the lock behind",
        FILES,
        "        let _finish = Aside::new();\n        // Windows deletes it when it is closed.",
        "        // Windows deletes it when it is closed.",
        "repo::gc::tests::a_cancelled_operation_leaves_no_lock",
        target="lib",
    ),
    Mutation(
        "an edit begins although its token has been cancelled",
        GRAPH,
        "            cancel::poll();\n        } else {\n            cancel::check();\n",
        "            cancel::poll();\n        } else {\n            cancel::poll();\n",
        "no_edit_begins_after_a_cancellation",
        target="cancel",
    ),
    Mutation(
        "a statement changes the graph before its result has been made",
        QUERY_API,
        "    let result = prepare(ExecuteResult {\n",
        "    store.apply(graph)?;\n    let result = prepare(ExecuteResult {\n",
        "what_a_change_is_made_for_can_still_prevent_it",
        target="cancel",
    ),
    Mutation(
        "a workspace has been committed although its version was not published",
        GRAPH,
        "        let out = then(&version)?;\n        *self = committed;\n",
        "        *self = committed;\n        let out = then(&version)?;\n",
        "what_a_change_is_made_for_can_still_prevent_it",
        target="cancel",
    ),
    Mutation(
        "a garbage collection that was stopped leaves commits without their histories",
        GC,
        "        order.reverse();\n",
        "",
        "repo::gc::tests::a_cancelled_collection_forgets_what_it_has_deleted",
        target="lib",
    ),
    Mutation(
        "a handle loads what its garbage collection had deleted when it was stopped",
        GC,
        "                        repo.loaded().remove(&id);\n",
        "",
        "repo::gc::tests::a_cancelled_collection_forgets_what_it_has_deleted",
        target="lib",
    ),
    Mutation(
        "a merge that a rule has settled counts as one without changes of its own (what lost comes back)",
        MERGE,
        "    let own = if explained && !settled {\n",
        "    let own = if explained {\n",
        "later_merges_start_from_a_merge_that_a_rule_has_settled",
        target="merge_rules",
    ),
    Mutation(
        "a node that a rule keeps loses the edges that the removal took along",
        RESOLVE,
        "                if !is_kept(self.stays(u) || self.stays(v)) {\n",
        "                if !is_kept(false) {\n",
        "the_side_that_wins_has_what_it_has_made",
        target="merge_rules",
    ),
    Mutation(
        "a node that a rule brings back has only the edges that the change names",
        RESOLVE,
        "            None if is_kept(self.returns(u) || self.returns(v)) => {\n",
        "            None if is_kept(false) => {\n",
        "the_side_that_wins_has_what_it_has_made",
        target="merge_rules",
    ),
    Mutation(
        "an edge that comes without a conflict is lost with one of its attributes",
        RESOLVE,
        "                let (_, after) = change.filter(|(before, _)| before.is_none())?;\n",
        "                let (_, after) = change.filter(|_| !disputed)?;\n",
        "crossed_merges_give_the_same_in_both_directions",
        target="merge_rules",
    ),
    Mutation(
        "an edge that stays with its node loses what the merge base had of it",
        RESOLVE,
        "                let attrs = if along {\n",
        "                let attrs = if along && false {\n",
        "crossed_merges_give_the_same_in_both_directions",
        target="merge_rules",
    ),
    Mutation(
        "a change set that loses a triple leaves its annotations",
        "crates/chronograph-core/src/rdf/annotations.rs",
        "        for (label, attrs) in from.loose().chain(to.loose()).chain(told) {\n",
        "        for (label, attrs) in from.loose().chain(to.loose()).chain(told).take(0) {\n",
        "a_change_set_wins_or_loses_a_triple_as_a_whole",
        target="merge_rules",
    ),
    Mutation(
        "an answer about an edge is overruled by what a merge that is made again had made of it",
        AGAIN,
        "        match self.again.answers.current.values.contains(part) {",
        "        match self.again.answers.current.values.contains(part) && false {",
        "an_answer_about_an_edge_stands_where_its_end_comes_back_with_it",
        target="merge_rules",
    ),
    Mutation(
        "an answer brings back what the new base of a merge that is made again has taken away",
        AGAIN,
        "            .extend(again.wanted(true).map(|(id, _)| id.clone()));",
        "            .extend(again.wanted(true).map(|(id, _)| id.clone()).take(0));",
        "what_a_node_has_lost_does_not_come_back_with_an_answer",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again asks about its conflicts once more",
        DECIDED,
        "            if here.is_some_and(|merge| merge.has_had(conflict, tip)) {\n",
        "            if here.is_some_and(|merge| merge.at == 0 && merge.has_had(conflict, tip)) {\n",
        "a_merge_is_made_again_with_what_it_has_decided",
        target="merge_rules",
    ),
    Mutation(
        "an edge that the caller takes away stays for an older decision about its attributes",
        DECIDED,
        "        weight.is_some() && self.answers.borrow().refused.get(&part) == weight.as_ref()\n",
        "        weight.is_some() && self.answers.borrow().refused.get(&part) == weight.as_ref() && false\n",
        "what_the_caller_takes_away_does_not_stay_for_an_older_decision",
        target="merge_rules",
    ),
    Mutation(
        "what a merge has decided counts for a conflict with other values",
        DECIDED,
        "            ) => (ours, theirs) == (o, t),\n",
        "            ) => (ours, theirs) == (o, t) || true,\n",
        "an_answer_counts_more_than_an_older_decision",
        target="merge_rules",
    ),
    Mutation(
        "what a merge has decided about a node counts for other edges there",
        DECIDED,
        "                edges == e && pairs.all(|ends| now.edge(&ends) == then.edge(&ends))\n",
        "                edges == e && pairs.all(|ends| now.edge(&ends).is_some())\n",
        "another_use_of_a_node_is_another_conflict",
        target="merge_rules",
    ),
    Mutation(
        "what a merge has decided does not count for the commits before it",
        DECIDED,
        "            if later.any(|merge| merge.knows(conflict, tip)) {\n",
        "            if later.any(|merge| merge.at == 0 && merge.knows(conflict, tip)) {\n",
        "a_merge_is_made_again_with_what_it_has_decided",
        target="merge_rules",
    ),
    Mutation(
        "a merge before another one takes the value that it has rejected itself",
        DECIDED,
        "                return Ok(here.map_or(Resolution::Theirs, |merge| merge.outcome(conflict)));\n",
        "                return Ok(here.map_or(Resolution::Theirs, |_| Resolution::Theirs));\n",
        "a_merge_goes_on_with_its_own_value_until_a_later_one_decides",
        target="merge_rules",
    ),
    Mutation(
        "what a merge has decided counts for the commits before it although it had no conflict there",
        DECIDED,
        "        self.values.contains(part) || self.absent.contains_key(&part.0)\n",
        "        self.values.contains(part) || self.absent.contains_key(&part.0) || !part.0.0.is_empty()\n",
        "a_decision_is_only_about_what_was_in_conflict",
        target="merge_rules",
    ),
    Mutation(
        "a decision about one node counts for another one that a commit before the merge needs",
        DECIDED,
        "            is_there == theirs.has(of) && (is_there || self.absent.contains_key(of))\n",
        "            is_there == theirs.has(of) && (is_there || !self.absent.is_empty())\n",
        "a_decision_is_only_about_what_was_in_conflict",
        target="merge_rules",
    ),
    Mutation(
        "a merge that keeps a node without edges is taken for one where nodes follow from their edges",
        DECIDED,
        "            false => !Content::of_snapshot(version).is_alone(id),\n",
        "            false => version.has_node(id) || true,\n",
        "a_merge_keeps_what_its_two_versions_do_not_give_any_more",
        target="merge_rules",
    ),
    Mutation(
        "what the caller has decided against comes with a change of the merge itself",
        DECIDED,
        "            w.combine(&own, Theirs::Version(&|| answered.clone()), options)?;\n",
        "            let _ = answered;\n"
        "            w.combine(&own, Theirs::Version(&|| merge.made.clone()), options)?;\n",
        "what_the_caller_has_refused_does_not_come_with_something_else",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again brings back what others have taken back",
        AGAIN,
        "        self.has_seen(part, held(&self.other()?, part).as_ref())\n",
        "        self.has_seen(part, held(&self.other()?, part).as_ref()).map(|_| true)\n",
        "a_merge_is_made_again_with_what_it_has_decided",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again overrules what the new base has made of its own side",
        AGAIN,
        "        held(&Content::of_snapshot(self.tip), part) == held(&self.ours, part)\n",
        "        held(&Content::of_snapshot(self.tip), part) == held(&self.ours, part) || true\n",
        "a_merge_made_again_equals_its_definition",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again takes the edges of a node away that its other side has again",
        AGAIN,
        "            if self.other()?.has(&of) && !self.before()?.has(&of) && !self.theirs.has(&of) {\n",
        "            if self.other()?.has(&of) && !self.before()?.has(&of) && self.ours.has(&of) && false {\n",
        "a_merge_is_made_again_with_what_it_has_decided",
        target="merge_rules",
    ),
    Mutation(
        "a value that a merge took away comes back with a node that others have made again",
        AGAIN,
        "            if self.other()?.has(&of) && !self.before()?.has(&of) && !self.theirs.has(&of) {\n",
        "            if self.other()?.has(&of) && !self.before()?.has(&of) {\n",
        "a_value_stays_away_whatever_has_become_of_its_node",
        target="merge_rules",
    ),
    Mutation(
        "a node comes back with a merge that is made again although nothing speaks for it any more",
        AGAIN,
        "            if is_same {\n                return Ok(true);\n",
        "            if is_same || true {\n                return Ok(true);\n",
        "a_decision_about_a_node_needs_no_conflict",
        target="merge_rules",
    ),
    Mutation(
        "an older decision about a node counts more than the answer to a question about the same edges",
        AGAIN,
        "        value.is_some() && all.any(|refused| refused.get(part) == value)\n",
        "        value.is_some() && all.any(|refused| refused.get(part) == value) && false\n",
        "an_answer_counts_more_than_an_older_decision",
        target="merge_rules",
    ),
    Mutation(
        "an edge that a merge has kept is lost if the new base has changed it before",
        AGAIN,
        "        Ok(self.theirs.has(of) || (!is_brought && self.before()?.has(of)))\n",
        "        let _ = is_brought;\n        Ok(self.theirs.has(of) || self.before()?.has(of))\n",
        "a_merge_keeps_what_its_two_versions_do_not_give_any_more",
        target="merge_rules",
    ),
    Mutation(
        "what a merge has brought back is lost without a question where others have something else",
        AGAIN,
        "        let is_merged = self.brought.has(part) || self.places(part).any(is_missing);\n",
        "        let is_merged = self.brought.has(part) || self.merge.entities(&part.0).any(is_missing);\n",
        "what_a_merge_has_brought_back_is_in_question_with_another_value",
        target="merge_rules",
    ),
    Mutation(
        "a node that an answer has kept loses what the merge has decided about its attributes",
        AGAIN,
        "        if !has_come && again.is_ours(&part) && again.is_theirs(&part)? {\n",
        "        if !has_come && again.is_ours(&part) && again.is_theirs(&part)? && false {\n",
        "a_node_comes_back_as_the_other_side_has_it_now",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again takes an edge away with something new and does not ask",
        AGAIN,
        "        if holds && self.is_known(of)? {\n",
        "        if holds && (self.is_known(of)? || true) {\n",
        "an_edge_that_a_merge_has_removed_goes_as_it_was",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again forgets the values that neither side had",
        AGAIN,
        "                Some(before) => self.own.weight_changes.push((u, v, before, weight)),\n",
        "                Some(before) => drop((u, v, before, weight)),\n",
        "a_settled_merge_does_not_bring_back_what_was_taken_back",
        target="merge_rules",
    ),
    Mutation(
        "a rebase rebuilds every version from the newest one",
        TRAVEL,
        "        let made = self.0.get(near).unwrap_or(snapshot).rewind(version);\n",
        "        let made = snapshot.rewind(version);\n",
        "merge_base::tests::a_rebase_rebuilds_versions_from_near_ones",
        target="lib",
    ),
    Mutation(
        "a merge that is made again takes away what it had left alone",
        AGAIN,
        "        let decided: BTreeSet<Part> = values.chain(named.cloned()).chain(brought).collect();\n",
        "        let brought = brought.filter(|_| false);\n"
        "        let decided: BTreeSet<Part> = values.chain(named.cloned()).chain(brought).collect();\n",
        "what_a_merge_has_left_alone_stays",
        target="merge_rules",
    ),
    Mutation(
        "a merge that is made again takes a triple of parts from both sides for one thing",
        AGAIN,
        "            if !merge.values.contains(&part) && self.parts(&place, versions).is_some() {\n",
        "            if false && !merge.values.contains(&part) && self.parts(&place, versions).is_some() {\n",
        "merge_base::tests::a_triple_put_together_is_made_again_part_by_part",
        target="lib",
    ),
    Mutation(
        "the edges of an annotation are decided apart from its triple",
        AGAIN,
        "            places.extend(changed(&place, &tip, &now).0);\n",
        "            places.retain(|_| false);\n",
        "another_annotation_of_a_triple_is_another_conflict",
        target="merge_rules",
    ),
    Mutation(
        "a merge that has decided about a triple counts as one without a decision after a load",
        "crates/chronograph-core/src/merge_base.rs",
        "            merge.explain_statements();\n",
        "",
        "a_merge_about_a_triple_counts_the_same_after_a_load",
        target="merge_rules",
    ),
    Mutation(
        "a settled merge does not know that it is one without a conflict by the other rule for nodes",
        MERGE,
        "    } else if settled || also.is_some() {\n",
        "    } else if also.is_some() {\n",
        "merge_base::tests::a_settled_merge_is_known_as_the_one_that_the_other_rule_makes",
        target="lib",
    ),
    Mutation(
        "a merge by the other rule for nodes is made again as if somebody had decided about them",
        DECIDED,
        "        Some(merge.by_rule.as_deref().unwrap_or(merge))\n",
        "        Some(merge)\n",
        "a_merge_is_made_again_by_its_own_rule",
        target="merge_rules",
    ),
    Mutation(
        "a merge that a rebase makes again takes copies of what the other side knows for its news",
        "crates/chronograph-core/src/merge_base.rs",
        "        sides.leave_out(copies);\n",
        "        drop(copies);\n",
        "copies_of_commits_that_the_other_side_knows_are_no_news",
        target="rewrite",
    ),
    Mutation(
        "a merge that is made again decides about a triple whose annotations have changed",
        "crates/chronograph-core/src/rdf/annotations.rs",
        "        Some((_, edits)) => edits.is_empty(),\n",
        "        Some((_, _)) => a.record(edge) == b.record(edge),\n",
        "another_annotation_of_a_triple_is_another_conflict",
        target="merge_rules",
    ),
    Mutation(
        "an edge that a crossed merge brings back has only a part of its attributes",
        RESOLVE,
        "                let along = (is_wanted || self.stays(u) || self.stays(v))\n",
        "                let along = (self.stays(u) || self.stays(v))\n",
        "what_a_crossed_merge_brings_back_is_whole",
        target="merge_rules",
    ),
    Mutation(
        "the order of the parameters makes another query",
        "crates/chronograph-core/src/sparql/standing/mod.rs",
        "            && self.variables() == other.variables()\n",
        "            && self.options == other.options\n",
        "changes_compare_the_parameters_and_not_their_order",
        target="standing_sparql",
    ),
    Mutation(
        "a change set brings back an edge whose weight it does not know",
        RESOLVE,
        "                    if now.weight(&ends).is_none() && !changes.weights.contains_key(&ends) {\n",
        "                    if now.weight(&ends).is_some() && !changes.weights.contains_key(&ends) {\n",
        "a_change_set_brings_back_what_it_knows",
        target="merge_rules",
    ),
    Mutation(
        "a node that a parallel edge keeps in use is a missing end as well",
        MERGE,
        "                    |n: &str| self.lineage.multi && ours.is_some() && self.find(n).is_some();\n",
        "                    |n: &str| self.lineage.multi && ours.is_none() && self.find(n).is_some();\n",
        "the_side_that_wins_has_what_it_has_made",
        target="merge_rules",
    ),
    Mutation(
        "a ref moves to what a replay has made, and no check has seen it",
        PUBLISH,
        "            if !checked.as_ref().is_some_and(|c| c.same_version(&snap)) {\n",
        "            if checked.is_none() {\n",
        "a_check_sees_every_version_that_a_ref_gets",
        target="merge_rules",
    ),
    Mutation(
        "the first of two equal rows is the one that goes from a history",
        SPANS,
        '            let span = open.and_then(Vec::pop).expect("a row that goes was there");\n',
        '            let span = open.map(|open| open.remove(0)).expect("a row that goes was there");\n',
        "a_history_has_the_rows_of_every_version",
        target="query_history",
    ),
    Mutation(
        "the history of a query begins before the version that it shall begin with",
        SPANS,
        "        if first.is_some_and(|first| Arc::ptr_eq(first, version)) {\n",
        "        if first.is_some_and(|first| Arc::ptr_eq(first, version)) && line.len() > 3 {\n",
        "a_history_has_the_rows_of_every_version",
        target="query_history",
    ),
    Mutation(
        "the arrays of the arcs into the nodes have the costs of those out of them",
        "crates/chronograph-core/src/algorithms/real.rs",
        "    if !incoming || !g.directed {\n        return Ok(values);\n",
        "    if incoming || !g.directed {\n        return Ok(values);\n",
        "every_entry_of_the_adjacency_has_the_cost_of_its_arc",
        target="real_weights",
    ),
    Mutation(
        "an edge whose removal is in conflict takes its nodes with it",
        MERGE,
        "            let goes = lost.is_empty() && !disputed.contains(&key(u, v));\n",
        "            let goes = true;\n",
        "conflicts_do_not_count_for_the_nodes_that_come_and_go",
        target="implied_nodes",
    ),
    Mutation(
        "a deleted annotation comes back if the other side has added a second one",
        "crates/chronograph-core/src/rdf/annotations.rs",
        "    let come = theirs.iter().filter(|(label, _)| is_new(label));\n",
        "    let come = theirs.iter();\n",
        "annotations_are_merged_one_by_one_in_every_function",
        target="implied_nodes",
    ),
    Mutation(
        "the edge of a triple starts from a version that both sides have merged (a conflict without a reason)",
        "crates/chronograph-core/src/merge_base/statements.rs",
        "                Some(base.loaded().record)\n",
        "                let (one, edge) = (self.sides.best[0], search.edge.as_ref().unwrap());\n"
        "                Some(self.value::<EdgeAttrs>(one, edge, &super::Known::Sides))\n",
        "both_sides_of_crossed_merges_start_from_what_they_have_merged",
        target="implied_nodes",
    ),
    Mutation(
        "a node in a list is lost if the statement about the list cannot be said in RDF (JSON-LD)",
        f"{JSONLD}/to_rdf.rs",
        "                Item::List(items, _) => self.embedded(items, graph)?,",
        "                Item::List(..) => {}",
        "nodes_and_graphs_are_kept_whatever_they_stand_in",
        target="jsonld",
    ),
    Mutation(
        "a carriage return that an entity stands for becomes a line feed (RDF/XML)",
        RDF_XML,
        "        if c != '\\r' || !self.is_in_document() {",
        "        if c != '\\r' {",
        "rdf::tests::line_ends_are_normalized_in_the_document_and_not_in_entities",
        target="lib",
    ),
    Mutation(
        "JSON-LD writes a 21-digit integer as a double",
        f"{JSONLD}/to_rdf.rs",
        "if places > 21 || places < significant.len()",
        "if places >= 21 || places < significant.len()",
        "decimal_tokens_become_integers_until_the_exact_boundary",
        target="jsonld",
    ),
    Mutation(
        "JSON-LD sorts JSON literal keys by Unicode scalar instead of UTF-16",
        f"{JSONLD}/json.rs",
        "a.0.encode_utf16().cmp(b.0.encode_utf16())",
        "a.0.cmp(b.0)",
        "json_literals_use_utf16_order_and_ecmascript_numbers",
        target="jsonld",
    ),
    Mutation(
        "JSON-LD assigns an anonymous node a label that occurs later",
        f"{JSONLD}/to_rdf.rs",
        "if !self.labels.contains(name.as_str())",
        "if true",
        "generated_labels_do_not_capture_later_references",
        target="jsonld",
    ),
    Mutation(
        "JSON-LD reverses a twice-reversed property",
        f"{JSONLD}/expand.rs",
        "prop.reverse = !prop.reverse;",
        "prop.reverse = true;",
        "reverse_and_double_reverse_stay_in_the_named_graph",
        target="jsonld",
    ),
    Mutation(
        "JSON-LD folds a list with a shared cell",
        f"{JSONLD}/from_rdf.rs",
        ".and_modify(|v| *v = None)",
        ".and_modify(|v| *v = Some(q))",
        "the_writer_keeps_shared_cells_and_self_references_explicit",
        target="jsonld",
    ),
    Mutation(
        "RDF/XML entity expansion ignores the document budget (quadratic blowup)",
        RDF_XML,
        "        self.remaining_expansion -= val.len();\n",
        "        let _ = val.len();\n",
        "rdf::tests::entity_expansion_stops_billion_laughs_and_quadratic_blowup",
        target="lib",
    ),
    Mutation(
        "duplicate rdf:ID values under the same base are accepted",
        RDF_RDFXML,
        "        if !self.seen_ids.insert(iri.as_arc().clone()) {\n",
        "        if false && !self.seen_ids.insert(iri.as_arc().clone()) {\n",
        "rdf::tests::rdf_id_uniqueness_is_checked_per_resolved_base",
        target="lib",
    ),
    Mutation(
        "an anonymous blank node in RDF/XML takes a label used by rdf:nodeID further on",
        RDF_RDFXML,
        "            collect_g_numbers(self.text, &mut set);\n",
        "",
        "rdf::tests::rdfxml_generated_labels_avoid_document_and_entity_node_ids",
        target="lib",
    ),
    Mutation(
        "carriage returns in RDF/XML text are written unescaped (normalized to line feeds)",
        RDF_XML,
        "            '>' => out.push_str(\"&gt;\"),\n            '\\r' => out.push_str(\"&#xD;\"),\n",
        "            '>' => out.push_str(\"&gt;\"),\n            '\\r' => out.push('\\r'),\n",
        "rdf::tests::rdfxml_preserves_whitespace_and_canonical_xml_literals",
        target="lib",
    ),
    Mutation(
        'its:dir sets a base direction in RDF/XML without rdf:version="1.2"',
        RDF_RDFXML,
        "        matches!(self, RdfVersion::V12Basic | RdfVersion::V12)\n",
        "        true\n",
        "rdf::tests::rdf12_xml_constructs_follow_version_scoping",
        target="lib",
    ),
    Mutation(
        "a whole number and a float compare as rounded floats",
        ORDERED_NUMBERS,
        "    match a.cmp(&(whole as i128)) {\n",
        "    if let Some(rounded) = (a as f64).partial_cmp(&b) {\n"
        "        return Some(rounded);\n"
        "    }\n"
        "    match a.cmp(&(whole as i128)) {\n",
        "algorithms::ordered::tests::whole_numbers_and_floats_compare_by_their_exact_values",
        target="lib",
    ),
    Mutation(
        "of several nodes at one distance the last one found comes first",
        ORDERED_PATHS,
        "            .then_with(|| other.added.cmp(&self.added))\n",
        "            .then_with(|| self.added.cmp(&other.added))\n",
        "algorithms::ordered::tests::among_equal_distances_the_first_one_found_counts",
        target="lib",
    ),
    Mutation(
        "a shorter way to a node whose distance is known goes unnoticed",
        ORDERED_PATHS,
        "                if way.known {\n                    return Err(contradiction());\n                }\n",
        "                if way.known {\n                    continue;\n                }\n",
        "algorithms::ordered::tests::a_shorter_way_to_a_known_node_is_an_error",
        target="lib",
    ),
    Mutation(
        "of two simple paths that cost the same after rounding, the one that was found later comes first",
        ORDERED_SIMPLE,
        "        meet_dijkstra(self.sides, ends, node, edge, Kept::Path)\n",
        "        let _ = Kept::Path;\n        meet_dijkstra(self.sides, ends, node, edge, Kept::Node)\n",
        "algorithms::ordered::tests::searches_from_both_ends_keep_a_path_or_the_node_where_they_met",
        target="lib",
    ),
    Mutation(
        "a version made of lists has IDs that sort as text",
        ORDERED_VERSION,
        '        format!("{v:0width$}").into()\n',
        "        let _ = width;\n        v.to_string().into()\n",
        "algorithms::ordered::tests::a_version_of_lists_has_their_edges",
        target="lib",
    ),
    Mutation(
        "cliques that another one contains count as maximal",
        ORDERED_CLIQUES,
        "            let found = done.is_empty().then(|| self.clique.clone());\n",
        "            let found = Some(self.clique.clone());\n",
        "algorithms::ordered::tests::cliques_are_the_maximal_ones",
        target="lib",
    ),
    Mutation(
        "a node that has led back to the start stays locked (cycles are missing)",
        ORDERED_CYCLES,
        "                self.unlock(v, &ticker);\n",
        "",
        "algorithms::ordered::tests::simple_cycles_are_all_of_them_once",
        target="lib",
    ),
    Mutation(
        "the edges that lead to a cycle count as a part of it",
        ORDERED_EDGES,
        "            path.drain(..from.unwrap_or(0));\n",
        "            let _ = from;\n",
        "algorithms::ordered::tests::searches_along_edges_follow_each_one_once",
        target="lib",
    ),
    Mutation(
        "an order of a graph with a cycle counts as complete",
        ORDERED_DAG,
        "        items: generations,\n        complete: done == n,\n",
        "        items: generations,\n        complete: done <= n,\n",
        "algorithms::ordered::tests::topological_sorts_are_all_orders_that_no_edge_leads_back_in",
        target="lib",
    ),
    Mutation(
        "a surfer at a node without edges is lost (the ranks add up to less than 1)",
        ORDERED_POWER,
        "            *x = surfer.alpha * (*x + stuck * surfer.dangling[v])\n",
        "            let _ = stuck;\n            *x = surfer.alpha * *x\n",
        "algorithms::ordered::tests::power_iterations_end_at_a_fixed_point",
        target="lib",
    ),
    Mutation(
        "every way to a node gets the same share of the paths behind it",
        ORDERED_BETWEENNESS,
        "                    self.number[v as usize] * share\n",
        "                    share\n",
        "algorithms::ordered::tests::betweenness_counts_the_shortest_paths",
        target="lib",
    ),
]

# The mutant that the property campaign must detect: skipped decrease propagation.
CAMPAIGN_MUTANT = 2
CAMPAIGN = ("chronograph-core", "properties")

# Time limits, in seconds: of a test, which may loop forever in a mutant, and of a build. The controls must get past
# several of them within their job.
MUTANT_LIMIT = 2 * 60
LIMIT = 10 * 60

# Which mutant a process is: the number of its mutation, counted from 1.
SWITCH = "CHRONOGRAPH_MUTANT"
SWITCH_FUNCTION = f"""
/// Whether this process is the mutant with this number (scripts/mutation_controls.py).
pub(crate) fn is_mutant(number: u32) -> bool {{
    static NUMBER: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *NUMBER.get_or_init(|| std::env::var("{SWITCH}").ok()?.parse().ok()) == Some(number)
}}
"""


def copy_sources(dest: Path) -> None:
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy2(ROOT / name, dest / name)
    ignore = shutil.ignore_patterns("target", "__pycache__")
    shutil.copytree(ROOT / "crates", dest / "crates", ignore=ignore)
    # The WebAssembly tests compare the protocol's argument names with the Python stubs.
    shutil.copytree(ROOT / "python", dest / "python", ignore=ignore)


def write(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8", newline="\n")


def log_of(step: verify.StepResult) -> str:
    return (ROOT / step.log).read_text(encoding="utf-8") if step.log else ""


def failed(output: str, test: str) -> bool:
    return f"test {test} ... FAILED" in output


def verdict(step: verify.StepResult, output: str, test: str) -> tuple[bool, str]:
    """Whether the run of a mutant shows that its test catches it: the test must fail. A run that was ended at its time
    limit shows nothing, whatever it printed until then."""
    if step.status == "ERROR":
        return False, f"ended after {step.seconds}s without a result log={step.log}"
    return step.status == "FAIL" and failed(output, test), f"exit={step.exit_code} log={step.log}"


def selected(match: str = "") -> list[int]:
    """The numbers of the mutations whose name, file or test contains ``match``, counted from 1."""
    return [
        number
        for number, m in enumerate(MUTATIONS, 1)
        if any(match.lower() in text.lower() for text in (m.name, m.file, m.test))
    ]


def switched(text: str, mutations: Mapping[int, Mutation]) -> tuple[str, dict[int, range]]:
    """The source of a file with one more body for each of its mutations, and the lines of these bodies by number. The
    mutations that need a build of their own are not in it: what they change is not within the body of one function,
    or the compiler may evaluate that body (a `const fn`)."""
    changes: dict[Body, list[int]] = {}
    bodies = function_bodies(text)
    for number, m in mutations.items():
        start, end, _ = m.change(text)
        for body in bodies:
            if body.start < start and end < body.end and not body.const:
                changes.setdefault(body, []).append(number)
    pieces: list[str] = []
    lines: dict[int, range] = {}
    at, line = 0, 1

    def add(piece: str) -> range:
        nonlocal line
        pieces.append(piece)
        first, line = line, line + piece.count("\n")
        return range(first, line + 1)

    for body in sorted(changes):
        add(text[at : body.start] + "{ ")
        for number in changes[body]:
            start, end, new = mutations[number].change(text)
            add(f"if crate::is_mutant({number}) ")
            lines[number] = add(text[body.start : start] + new + text[end : body.end])
            add(" else ")
        add(text[body.start : body.end] + " }")
        at = body.end
    add(text[at:])
    return "".join(pieces), lines


@dataclass(frozen=True)
class Build:
    """What cargo says about a build: its test binaries by package and target, and the places of its errors."""

    binaries: dict[tuple[str, str], str]
    errors: list[tuple[str, int]]


def read_build(output: str) -> Build:
    """Reads the messages of `cargo test --no-run --message-format=json`."""
    tests = parallel_cargo_test.programs(output)
    build = Build({(test.package, test.target): test.command[0] for test in tests}, [])
    for line in output.splitlines():
        message = json.loads(line) if line.startswith("{") else {}
        if message.get("reason") == "compiler-message" and message["message"]["level"] == "error":
            spans = message["message"]["spans"]
            build.errors.extend((span["file_name"].replace("\\", "/"), span["line_start"]) for span in spans)
    return build


def main(argv: Sequence[str] | None = None) -> int:
    verify.end_by_exception()
    parser = argparse.ArgumentParser(description="Deliberate defects that one named test each must catch.")
    parser.add_argument("--match", default="", metavar="TEXT", help="only names, files and tests that contain TEXT")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1, help="tests at a time (default: %(default)s)")
    args = parser.parse_args(argv)
    chosen = selected(args.match)
    if not chosen:
        parser.error("no mutation is selected")
    env, note = verify.toolchain_environment()
    runner = verify.Runner("mutation-controls", env, note, limit=LIMIT)
    tmp = Path(tempfile.mkdtemp(prefix="chronograph mutants "))
    try:
        return run_mutants(runner, env, tmp, chosen, args.jobs)
    finally:
        verify.remove_temp(tmp)


def run_mutants(runner: verify.Runner, env: dict[str, str], tmp: Path, chosen: Sequence[int], jobs: int = 1) -> int:
    copy_sources(tmp)
    runner.extra["disposable_copy"] = str(tmp)
    runner.extra["selected"] = f"{len(chosen)} of {len(MUTATIONS)}"
    # Nobody debugs these programs, and hardly anything is built twice.
    env = dict(env, CARGO_TARGET_DIR=str(tmp / "target"), CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
    # A frame has room for every body of its function, too much for the tests of deep nesting on a small stack.
    env["CHRONOGRAPH_TEST_STACK_KIB"] = str(16 << 10)
    env.pop(SWITCH, None)
    mutations: dict[int, Mutation] = {}
    originals: dict[str, str] = {}
    for number in chosen:
        m = MUTATIONS[number - 1]
        text = (tmp / m.file).read_text(encoding="utf-8").replace("\r\n", "\n")
        if text.count(m.old) != 1:
            runner.check(f"mutation {m.name}", lambda m=m: (False, f"anchor not found exactly once in {m.file}"))
            continue
        mutations[number], originals[m.file] = m, text
    together, binaries = build_together(runner, env, tmp, mutations, originals)
    runner.extra["built_together"] = len(together)
    results = run_together(runner, env, tmp, {n: m for n, m in mutations.items() if n in together}, binaries, jobs)
    for file, text in originals.items():
        write(tmp / file, text)
    for number, m in mutations.items():
        if number not in together:
            results[number] = run_alone(runner, env, tmp, number, m)
    runner.extra["mutations"] = [results[number] for number in mutations]
    return runner.finish()


def build_together(
    runner: verify.Runner,
    env: dict[str, str],
    tmp: Path,
    mutations: Mapping[int, Mutation],
    originals: Mapping[str, str],
) -> tuple[set[int], dict[tuple[str, str], str]]:
    """Builds the mutants that can share a build. Returns their numbers and the test binaries."""
    for package in {m.package for m in mutations.values()}:
        with open(tmp / "crates" / package / "src" / "lib.rs", "a", encoding="utf-8", newline="\n") as library:
            library.write(SWITCH_FUNCTION)
    left = dict(mutations)
    while True:
        places: dict[int, tuple[str, range]] = {}
        for file, text in originals.items():
            source, lines = switched(text, {number: m for number, m in left.items() if m.file == file})
            write(tmp / file, source)
            places |= {number: (file, within) for number, within in lines.items()}
        if not places:
            return set(), {}
        targets = {left[number].binary for number in places} | ({CAMPAIGN} if CAMPAIGN_MUTANT in places else set())
        packages = [x for p in sorted({package for package, _ in targets}) for x in ("-p", p)]
        argv = ["cargo", "test", "--locked", "--no-run", "--message-format=json", *packages]
        name = f"build of {len(places)} mutants together ({len(targets)} test binaries)"
        argv += selection({target for _, target in targets})
        step = runner.run(name, argv, cwd=tmp, env=env, mandatory=False)
        built = read_build(log_of(step))
        if step.status == "PASS":
            return set(places), built.binaries
        # A mutant that does not compile gets another chance alone, where a failure is its own.
        broken = {n for n, (file, lines) in places.items() if any(f == file and at in lines for f, at in built.errors)}
        if not broken:
            runner.check("the mutants can be built", lambda errors=built.errors: (False, f"errors at {errors}"))
            raise SystemExit(runner.finish())
        left = {number: left[number] for number in places.keys() - broken}


def run_together(
    runner: verify.Runner,
    env: dict[str, str],
    tmp: Path,
    mutations: Mapping[int, Mutation],
    binaries: Mapping[tuple[str, str], str],
    jobs: int,
) -> dict[int, dict[str, object]]:
    """Runs the mutants of one build: without a mutant every named test must pass, in its mutant it must fail."""

    def step(name: str, binary: tuple[str, str], *arguments: str, **options: Any) -> verify.Step:
        return verify.Step(name, [binaries[binary], *arguments], cwd=tmp / "crates" / binary[0], **options)

    named: dict[tuple[str, str], set[str]] = {}
    for m in mutations.values():
        named.setdefault(m.binary, set()).add(m.test)
    baselines = [
        step(
            f"baseline: the named tests of {' '.join(binary)} pass without a mutant",
            binary,
            "--exact",
            *sorted(tests),
            env=env,
            parse=verify.cargo_test_counts,
            evidence=verify.CargoTests(min_passed=len(tests)),
        )
        for binary, tests in named.items()
    ]
    passed = [result.status for result in runner.run_all(baselines)]
    runner.extra["baselines"] = {" ".join(binary): status for binary, status in zip(named, passed, strict=True)}
    steps = [
        step(
            title(number, m),
            m.binary,
            "--exact",
            m.test,
            env={**env, SWITCH: str(number)},
            mandatory=False,
            timeout=MUTANT_LIMIT,
            quiet=True,
        )
        for number, m in mutations.items()
    ]
    runs = runner.run_all(steps, jobs)
    results = {number: judge(runner, m, run) for (number, m), run in zip(mutations.items(), runs, strict=True)}
    if CAMPAIGN_MUTANT in mutations:
        run_campaign(runner, tmp, step, {**env, SWITCH: str(CAMPAIGN_MUTANT)})
    return results


def run_alone(runner: verify.Runner, env: dict[str, str], tmp: Path, number: int, m: Mutation) -> dict[str, object]:
    """Builds and runs one mutant, from sources that have no other defect."""
    path = tmp / m.file
    original = path.read_text(encoding="utf-8")
    write(path, original.replace(m.old, m.new))
    try:
        step = verify.Step(title(number, m), m.command(), cwd=tmp, env=env, mandatory=False, quiet=True)
        return judge(runner, m, runner.run_all([step])[0])
    finally:
        write(path, original)


def title(number: int, m: Mutation) -> str:
    return f"mutant {number}: {m.name} -> expect {m.test} to FAIL"


def judge(runner: verify.Runner, m: Mutation, run: verify.StepResult) -> dict[str, object]:
    """Records whether the run of a mutant shows that its test catches it."""
    log = log_of(run)
    caught = runner.check(f"caught by {m.test}", lambda: verdict(run, log, m.test))
    return {"mutation": m.name, "file": m.file, "test": m.test, "caught": caught, "log": run.log}


def run_campaign(runner: verify.Runner, tmp: Path, step: Callable[..., verify.Step], env: dict[str, str]) -> None:
    """Shows that the property campaign detects a mutant."""
    options = {"env": env, "mandatory": False, "quiet": True}
    name = "property campaign against the same mutant (expect failure + minimized report)"
    campaign = runner.run_all([step(name, CAMPAIGN, **options)])[0]
    reports = sorted((tmp / "build" / "evidence" / "proptest-failures").glob("*.txt"))
    for report in reports:
        shutil.copy2(report, runner.out_dir / f"campaign-{report.name}")
    runner.check(
        "campaign detected the mutant and wrote a minimized report",
        lambda: (campaign.status == "FAIL" and bool(reports), "\n".join(str(r) for r in reports)),
    )
    name = "promoted campaign reductions against the same mutant (expect FAIL)"
    run = runner.run_all([step(name, CAMPAIGN, "regression_", **options)])[0]
    log = log_of(run)
    runner.check(
        "both promoted reductions fail on the mutant",
        lambda: (
            run.status == "FAIL"
            and failed(log, "regression_reduction_propagation_directed")
            and failed(log, "regression_reduction_propagation_undirected"),
            "see log",
        ),
    )


if __name__ == "__main__":
    sys.exit(main())
