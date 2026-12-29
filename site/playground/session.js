import { emptyMarks } from "./algorithms.js";
import { $, describe, setStatus, showError } from "./dom.js";
import { StoppedError } from "./engine.js";
import { SAMPLES } from "./samples.js";

function freshState() {
  return {
    commits: new Map(), byHandle: new Map(), branches: new Map(), branchOrder: ["main"], branch: "main", view: null,
    compare: null, pending: [], positions: new Map(), selected: [], cursor: null, marks: emptyMarks(), answers: {}, cache: new Map(),
    past: new Map(), diffs: new Map(), derived: new Set(), resultDerived: null, index: null, merge: null, order: 0,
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
    past: new Map(), // snapshot handle of the head -> its history
    diffs: new Map(), // "old->new" -> diff
    derived: new Set(), // handles of operator results not kept as branches
    resultDerived: null, // the operator result the algorithm panel shows (kept until the next run)
    index: null, // the live index: { index, version, branch, kind, marks, table } and what it was built with (see live_index.js), marks until they are cleared
    merge: null, // the merge that has found conflicts, and what to do about them (see merging.js)
    order: 0,
    transform: { x: 0, y: 0, k: 1 }, // the view; if it shows the whole graph, `fits` is the size of the canvas that it does so in
  };

  const head = (branch = S.branch) => S.commits.get(S.branches.get(branch));
  const viewed = () => (S.view?.derived ? S.view.derived : S.commits.get(S.view?.version));
  const isHeadView = () => !S.view?.derived && S.view?.version === S.branches.get(S.branch);

  /** What is drawn over a version: the marks of the last run if it was on that version, or else those of
   * the live index if it is at that version. */
  const marksOn = (version) => [S.marks, S.index?.marks].find((marks) => marks?.version === version) ?? emptyMarks(version);

  /** What makes versions, in the state of the page or in one that is only being built. */
  function benchOf(S) {
    function remember(summary, extra = {}) {
      const rec = { ...summary, branch: S.branch, mergeOf: null, order: S.order++, ...extra };
      S.commits.set(rec.version, rec);
      S.byHandle.set(rec.snapshot, rec.version);
      return rec;
    }

    async function commitOn(branch, edits, message, timestamp) {
      const parent = S.commits.get(S.branches.get(branch));
      const rec = remember(await page.engine.commit(parent.snapshot, edits, message, timestamp), { branch });
      S.branches.set(branch, rec.version);
      return rec;
    }

    function branchAt(name, version) {
      S.branches.set(name, version);
      if (!S.branchOrder.includes(name)) S.branchOrder.push(name);
    }

    /** Asks for the content of a version. */
    async function load(rec) {
      if (!S.cache.has(rec.snapshot)) S.cache.set(rec.snapshot, await page.engine.call("content", { snapshot: rec.snapshot, typed: true }));
    }

    /** Asks for all that the page needs to show `rec` while `top` is the head. Only then may the state change:
     * drawing does not wait, and whoever stops this finds everything as it was. */
    async function prepare(rec, top) {
      await load(rec);
      await load(top);
      if (!S.past.has(top.snapshot)) S.past.set(top.snapshot, await page.engine.history(top.snapshot));
    }

    return { S, engine: page.engine, remember, commitOn, branchAt, load, prepare };
  }

  const { remember, branchAt, load, prepare } = benchOf(S);

  /** The nodes and edges of a version that has been loaded, as the viewed one and the head always are (see
   * `prepare`); attribute values with their type (Float64 for 1.0). */
  const content = (rec) => S.cache.get(rec.snapshot);

  /** Releases handles that nothing on the page uses any more. Nobody waits for that. */
  function free(snapshots, indexes = []) {
    for (const snapshot of snapshots) for (const known of [S.cache, S.past]) known.delete(snapshot);
    page.engine.release(snapshots, indexes).catch(() => {}); // what is stopped then is not this
  }

  /** Makes a new head of the branch with `make`, which returns its summary, and shows it. `ready` is called when
   * nothing can stop it any more. Returns the version, and what the status line has to add. */
  async function advance(make, extra, ready = () => {}) {
    const summary = await make();
    try {
      await prepare(summary, summary);
    } catch (e) {
      free([summary.snapshot]);
      throw e;
    }
    const note = await page.advanceIndex(summary);
    const rec = remember(summary, extra);
    S.branches.set(S.branch, rec.version);
    ready(rec);
    await page.viewVersion(rec.version);
    return { rec, note };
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
    if (snapshots.length || indexes.length) free(snapshots, indexes);
  }

  /** Replaces the session with the one that `build` creates, which happens aside: the page changes in one step
   * when all is there. If the new one fails or is stopped, or cannot be drawn, its handles are released and the
   * current session goes on. So it does if `request` is no longer the last one, or the user has gone on with the
   * current graph meanwhile (see `touch`); then the result is undefined. */
  async function replaceSession(build, request) {
    const state = freshState();
    const bench = benchOf(state);
    let result;
    let layout;
    try {
      result = await build(bench);
      const version = state.branches.get(state.branch);
      const rec = state.commits.get(version);
      state.view = { version };
      await bench.prepare(rec, rec);
      layout = await page.layoutOf(rec);
    } catch (e) {
      releaseSession(state);
      throw e;
    }
    if (page.opening !== request || request.changed) return releaseSession(state);
    page.opening = null;
    const previous = { ...S };
    Object.assign(S, state);
    try {
      page.place(layout, false);
      page.refreshAll();
    } catch (e) {
      releaseSession(state);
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

  /** Shows another graph, which `build` makes. That takes time, in which the user can ask for yet another one or
   * go on with this one: the last request wins, and nobody's work is replaced by a graph that they have stopped
   * waiting for. `loaded` and `failed` make the texts for the status line, and `outdated` says what was not done. */
  async function open(what, request, build, { loaded, failed, outdated }) {
    await page.act(what, async () => {
      if (page.opening !== request) return;
      try {
        const result = request.changed ? undefined : await replaceSession(build, request);
        if (result !== undefined) setStatus(loaded(result));
        else if (page.opening === request) setStatus(outdated, true);
      } catch (e) {
        if (e instanceof StoppedError) throw e;
        setStatus(failed(e), true);
      } finally {
        if (page.opening === request) page.opening = null;
      }
    }, { patient: true });
  }

  async function loadSample(key) {
    const sample = SAMPLES[key];
    const what = `Loading ${sample.title}`;
    if (page.refuses(what)) return;
    const request = { changed: false };
    page.opening = request;
    await open(what, request, async (bench) => {
      if (!sample.generator) return sample.build(bench);
      const [generator, args] = sample.generator;
      const rec = bench.remember({ ...await page.engine.call("generate", { generator, args }), message: sample.title });
      bench.branchAt("main", rec.version);
      return "Generated by the library's graph generators. Run an algorithm, or edit and commit.";
    }, {
      loaded: (hint) => `${sample.title} loaded. ${hint}`,
      failed: (e) => `Cannot load ${sample.title}: ${describe(e)}`,
      outdated: `${sample.title} was not loaded, because you went on with this graph meanwhile. Load it again to replace this graph.`,
    });
  }

  /** Notes that the user goes on with the current graph, so that a file still being read or a sample must not
   * replace it: whoever stages, unstages, commits, branches, merges or reverts does, also if the engine
   * refuses it, and so does whoever uses one of the forms (see setupForms), also if it cannot be read.
   * Looking around (other versions, queries, algorithms) does not count. */
  function touch() {
    if (page.opening) page.opening.changed = true;
  }

  return { S, head, viewed, isHeadView, marksOn, remember, content, load, prepare, free, advance, edgeCount, branchAt, touch, open, loadSample };
}
