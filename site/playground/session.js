import { emptyMarks } from "./algorithms.js";
import { load } from "./chronograph.js";
import { $, describe, setStatus, showError } from "./dom.js";
import { SAMPLES } from "./samples.js";

function freshState() {
  return {
    commits: new Map(), byHandle: new Map(), branches: new Map(), branchOrder: ["main"], branch: "main", view: null,
    compare: null, pending: [], positions: new Map(), selected: [], cursor: null, marks: emptyMarks(), answers: {}, cache: new Map(),
    diffs: new Map(), derived: new Set(), resultDerived: null, index: null, order: 0,
  };
}

/** The state of the page: the versions, the branches and what is shown of them. `page.S` is one object for as
 * long as the page is open; another graph replaces what it holds. */
export function createSession(page) {
  const S = {
    commits: new Map(), // version -> record (summary + branch, mergeOf, order)
    byHandle: new Map(), // snapshot handle -> version
    branches: new Map(), // branch name -> head version
    branchOrder: [],
    branch: "main",
    view: null, // { version } or { derived: summary, title }
    compare: null, // version diffed against the viewed one
    pending: [], // the staged edits (see staging.js); a change makes a new list
    positions: new Map(),
    selected: [], // a node, or the two ends of an edge (the same node twice for a loop)
    cursor: null, // the node where the Tab key enters the graph
    marks: emptyMarks(), // of the last run, `by` a query or an algorithm
    answers: {}, // tool -> { version, question, failed }: what its last run was about (see labelAnswer)
    cache: new Map(), // snapshot handle -> content
    diffs: new Map(), // "old->new" -> diff
    derived: new Set(), // handles of operator results not kept as branches
    resultDerived: null, // the operator result the algorithm panel shows (kept until the next run)
    index: null, // the live index: { index, version, branch, kind, source, marks }, marks until they are cleared
    order: 0,
    transform: { x: 0, y: 0, k: 1 }, // the view; if it shows the whole graph, `fits` is the size of the canvas that it does so in
  };

  const head = (branch = S.branch) => S.commits.get(S.branches.get(branch));
  const viewed = () => (S.view?.derived ? S.view.derived : S.commits.get(S.view?.version));
  const isHeadView = () => !S.view?.derived && S.view?.version === S.branches.get(S.branch);

  /** What is drawn over a version: the marks of the last run if it was on that version, or else those of
   * the live index if it is at that version. */
  const marksOn = (version) => [S.marks, S.index?.marks].find((marks) => marks?.version === version) ?? emptyMarks(version);

  function remember(summary, extra = {}) {
    const rec = { ...summary, branch: S.branch, mergeOf: null, order: S.order++, ...extra };
    S.commits.set(rec.version, rec);
    S.byHandle.set(rec.snapshot, rec.version);
    return rec;
  }

  /** The nodes and edges of a version; attribute values with their type (Float64 for 1.0). */
  function content(rec) {
    if (!S.cache.has(rec.snapshot)) S.cache.set(rec.snapshot, page.engine.call("content", { snapshot: rec.snapshot, typed: true }));
    return S.cache.get(rec.snapshot);
  }

  /** How many edges a version has, in words. A multigraph's summary counts the connected pairs. */
  function edgeCount(rec) {
    if (!rec.multigraph) return `${rec.edges} edges`;
    const { length } = content(rec).parallel;
    return `${length} parallel ${length === 1 ? "edge" : "edges"} between ${rec.edges} ${rec.edges === 1 ? "pair" : "pairs"} of nodes`;
  }

  /** Releases every engine handle a session state holds (each once). */
  function releaseSession(state) {
    const snapshots = [...new Set([...state.byHandle.keys(), ...state.derived])];
    const indexes = state.index ? [state.index.index] : [];
    if (page.engine && (snapshots.length || indexes.length)) page.engine.release(snapshots, indexes);
  }

  /** Replaces the session with the one `build` creates and displays it. The current session is
   * released only once the new one is on screen; if building or drawing the new one fails, its
   * handles are released, the current session is restored and the error is rethrown. */
  function replaceSession(build) {
    page.opening = null;
    const previous = { ...S };
    Object.assign(S, freshState());
    let result;
    try {
      result = build();
      S.view = { version: S.branches.get(S.branch) };
      page.relayout(false);
      page.refreshAll();
    } catch (e) {
      releaseSession(S);
      Object.assign(S, previous);
      page.refreshAll();
      throw e;
    }
    releaseSession(previous);
    $("index-log").replaceChildren();
    showError("index-error", null);
    page.renderIndexState();
    for (const tool of ["query", "algorithm"]) page.forget(tool);
    // What the page has filled in was about the former graph; what the user wrote stays.
    page.unfill();
    page.renderEdgeForm();
    page.proposeAgain();
    return result;
  }

  function loadSample(key) {
    const sample = SAMPLES[key];
    try {
      const hint = replaceSession(() => {
        if (!sample.generator) return sample.build(page);
        const [generator, args] = sample.generator;
        const rec = remember({ ...page.engine.call("generate", { generator, args }), message: sample.title });
        S.branches.set("main", rec.version);
        return "Generated by the library's graph generators. Run an algorithm, or edit and commit.";
      });
      setStatus(`${sample.title} loaded. ${hint}`);
    } catch (e) {
      setStatus(`Cannot load ${sample.title}: ${describe(e)}`, true);
    }
  }

  /** Notes that the user goes on with the current graph, so that a file still being read must not
   * replace it: whoever stages, unstages, commits, branches, merges or reverts does, also if the engine
   * refuses it, and so does whoever uses one of the forms (see setupForms), also if it cannot be read.
   * Looking around (other versions, queries, algorithms) does not count. */
  function touch() {
    if (page.opening) page.opening.changed = true;
  }

  function commitOn(branch, edits, message, timestamp) {
    const parent = S.commits.get(S.branches.get(branch));
    const previous = S.branch;
    S.branch = branch;
    const rec = remember(page.engine.commit(parent.snapshot, edits, message, timestamp));
    S.branch = previous;
    S.branches.set(branch, rec.version);
    return rec;
  }

  function branchAt(name, version) {
    S.branches.set(name, version);
    if (!S.branchOrder.includes(name)) S.branchOrder.push(name);
  }

  return { S, head, viewed, isHeadView, marksOn, remember, content, edgeCount, commitOn, branchAt, touch, replaceSession, loadSample };
}
