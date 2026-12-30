// The engine as the page sees it: the methods of `Chronograph` that the page needs, with promises, and the
// module in a worker. `stop` ends the call that is running, and with it the worker. The next worker gets the
// same versions again, under the same handles and version IDs, so the page goes on as if the call had not been.
//
// A snapshot file holds one version without its history (docs/format.md). So the versions are not read from
// files but made again, by the requests that made them. No DOM in here: tests/wasm/playground.mjs runs it in Node.

import { ChronographError, decode, encode } from "./chronograph.js";

/** A call that was stopped, or that broke the engine: nothing of it is left. */
export class StoppedError extends Error {
  name = "StoppedError";
  /** Whether `stop` was called; or else the engine has failed. */
  wanted = false;
}

const lineageOf = (version) => Number(version.split(":")[0]);
/** The fields that hold the handles of what a request makes something of, there and in the arguments of an algorithm. */
const HANDLES = ["snapshot", "parent", "ours", "theirs", "onto", "a", "b", "shapes", "index", "reasoner", "other"];

/** The handles that a request refers to. */
function usedBy(request) {
  const named = [request, request.args ?? {}].flatMap((fields) => HANDLES.map((name) => fields[name]));
  return [...named, ...request.indexes ?? [], ...Object.values(request.shapes_imports ?? {})].filter(Number.isInteger);
}

/** What a result has made: [{ kind, handle, version }], where `kind` is the field of `release` for the handle. */
function madeBy(result) {
  const { snapshot, index, program, indexes } = result ?? {};
  return [["snapshots", snapshot, result], ["indexes", index, result], ["programs", program, result], ...(Array.isArray(indexes) ? indexes : []).map((moved) => ["indexes", moved.index, moved])]
    .filter(([, handle]) => Number.isInteger(handle))
    .map(([kind, handle, { version }]) => ({ kind, handle, version }));
}

/** What the engine holds, as the requests that make it again. */
class Holdings {
  /** Handle -> the step that has made it, in their order: { request, made, uses, updates, open, extra }. `updates` are the later requests that
   * have changed a program. `open`: nothing tells yet how many lineages the step has used up, for only the
   * next root does. `extra`: it may have used up more than one can see, so it is always made again. */
  #steps = new Map();
  /** Handle -> kind. */
  #live = new Map();
  /** Handle -> whether its request started a lineage. The engine counts both, and never uses a number twice. */
  #roots = [false];
  #lineage = 0;

  /** Whether the snapshot file of the result is to be kept in place of the request: for a new graph that has
   * been made of something else, which may be gone before it. To read it is also faster than to run an
   * algorithm again. Only the request itself takes more than one lineage again. */
  wantsBytes(request, result) {
    const [{ kind, version } = {}] = madeBy(result);
    return kind === "snapshots" && lineageOf(version) === this.#lineage + 1 && usedBy(request).length > 0;
  }

  /** Notes what a request has changed; `bytes` is the snapshot file if `wantsBytes` has asked for it. */
  note(request, result, bytes) {
    if (request.op === "release") {
      for (const kind of ["snapshots", "indexes", "programs"]) for (const handle of request[kind] ?? []) this.#live.delete(handle);
      return this.#forget();
    }
    const made = madeBy(result);
    for (const { kind, handle } of made) {
      if (kind === "programs" && handle < this.#roots.length) return void this.#steps.get(handle).updates.push(request);
    }
    if (!made.length) return;
    const step = { request: bytes ? { op: "from_bytes", data: bytes } : request, made, uses: bytes ? [] : usedBy(request), updates: [], open: !bytes && made[0].kind === "snapshots", extra: false };
    for (const { kind, handle, version } of made) {
      this.#steps.set(handle, step);
      this.#live.set(handle, kind);
      const lineage = kind === "snapshots" ? lineageOf(version) : 0;
      this.#roots[handle] = lineage > this.#lineage;
      if (!this.#roots[handle]) continue;
      const extra = lineage > this.#lineage + 1;
      for (const earlier of this.#steps.values()) {
        if (earlier.open) earlier.extra ||= extra;
        if (earlier !== step) earlier.open = false;
      }
      this.#lineage = lineage;
      this.#forget();
    }
  }

  /** Drops the steps that nothing needs any more. The versions of a lineage count on, so all of a lineage that
   * is in use are needed, the released ones too. */
  #forget() {
    const needed = new Set();
    const lineages = new Set();
    const need = (step) => {
      if (!step || needed.has(step)) return;
      needed.add(step);
      for (const { version } of step.made) if (version) lineages.add(lineageOf(version));
      for (const handle of step.uses) need(this.#steps.get(handle));
    };
    for (const step of this.#steps.values()) if (step.open || step.extra || step.made.some(({ handle }) => this.#live.has(handle))) need(step);
    for (let before = -1; before < needed.size; ) {
      before = needed.size;
      for (const step of this.#steps.values()) if (step.made.some(({ kind, version }) => kind === "snapshots" && lineages.has(lineageOf(version)))) need(step);
    }
    for (const [handle, step] of this.#steps) if (!needed.has(step)) this.#steps.delete(handle);
  }

  /** Makes everything again in an engine that has just started; `send` sends a request and returns its
   * result, and `tell` hears how far it is. Something small takes the numbers of what is gone, so that
   * the rest gets those that it had. What only the later steps need is released behind the last of them. */
  async restore(send, tell) {
    const steps = new Map([...this.#steps.values()].map((step) => [step.made[0].handle, step]));
    const last = new Map(); // handle -> the first handle of the last step that needs it
    for (const [first, { made, uses }] of steps) for (const handle of [...made.map((one) => one.handle), ...uses]) last.set(handle, first);
    const passing = new Map(); // first handle of a step -> what is released after it
    for (const { made } of steps.values()) {
      for (const one of made) if (!this.#live.has(one.handle)) passing.set(last.get(one.handle), [...passing.get(last.get(one.handle)) ?? [], one]);
    }
    const total = this.#roots.length - 1;
    for (let handle = 1; handle <= total; ) {
      const step = steps.get(handle);
      const expected = step?.made ?? [{ kind: this.#roots[handle] ? "snapshots" : "programs", handle }];
      const made = madeBy(await send(step?.request ?? (this.#roots[handle] ? { op: "create" } : { op: "lp_create", objective: [] })));
      for (const [i, { handle: number, version }] of expected.entries()) {
        if (made[i]?.handle !== number || (step && made[i].version !== version)) throw new Error(`${version ? `version ${version}` : `handle ${number}`} came back as ${made[i]?.version ?? `handle ${made[i]?.handle}`}`);
      }
      for (const update of step?.updates ?? []) await send(update);
      const over = step ? passing.get(handle) ?? [] : expected;
      if (over.length) await send({ op: "release", ...Object.fromEntries(["snapshots", "indexes", "programs"].map((kind) => [kind, over.filter((one) => one.kind === kind).map((one) => one.handle)])) });
      handle += expected.length;
      tell(handle - 1, total);
    }
  }
}

export class Engine {
  #module;
  #spawn;
  #worker = null;
  #waiting = null; // { resolve, reject } of the message that the worker has not answered
  #jobs = [];
  #working = false;
  #down = null; // why the engine is gone for good
  #holdings = new Holdings();
  #version;

  /** While a new worker is getting the history: { done, total } of the steps to it, or else null. */
  restarting = null;
  /** Called when `restarting` has changed. */
  onrestart = () => {};

  /** Starts the engine: `module` is a compiled WebAssembly.Module, `spawn` makes a worker of worker.js. */
  static async load(module, spawn = () => new Worker(new URL("./worker.js", import.meta.url), { type: "module" })) {
    const engine = new Engine();
    engine.#module = module;
    engine.#spawn = spawn;
    await engine.#start();
    engine.#version = await engine.call("version");
    return engine;
  }

  version = () => this.#version;
  create = (options) => this.call("create", options);
  commit = (parent, edits, message, timestamp) => this.call("commit", { parent, edits, message, timestamp });
  merge = (ours, theirs, message, options = {}) => this.call("merge", { ours, theirs, message, ...options });
  diff = (old, current) => this.call("diff", { old, new: current });
  history = (snapshot) => this.call("history", { snapshot });
  run = (snapshot, algorithm, args = {}) => this.call("run", { snapshot, algorithm, args });
  release = (snapshots, indexes = []) => this.call("release", { snapshots, indexes });

  /** How many calls have no answer yet. */
  get waiting() {
    return this.#jobs.length + Number(this.#working);
  }

  /** Sends a request. The calls are answered in the order in which they are made. */
  call(op, fields = {}) {
    return new Promise((resolve, reject) => {
      this.#jobs.push({ request: { op, ...fields }, resolve, reject });
      this.#work();
    });
  }

  /** Ends the call that is running: it fails with a StoppedError as soon as the next worker has the history. */
  stop() {
    if (this.#waiting && !this.restarting) this.#end(Object.assign(new StoppedError("Stopped."), { wanted: true }));
  }

  async #work() {
    if (this.#working) return;
    this.#working = true;
    for (let job; (job = this.#jobs.shift()); ) {
      try {
        if (this.#down) throw this.#down;
        const result = await this.#send(job.request);
        const bytes = this.#holdings.wantsBytes(job.request, result) ? (await this.#send({ op: "to_bytes", snapshot: result.snapshot })).data : undefined;
        this.#holdings.note(job.request, result, bytes);
        job.resolve(result);
      } catch (e) {
        job.reject(e instanceof StoppedError ? await this.#restart(e) : e);
      }
    }
    this.#working = false;
  }

  /** Returns the error for the call that has ended: `why`, or why there is no engine any more. */
  async #restart(why) {
    this.#restores(0, 0);
    try {
      await this.#start();
      await this.#holdings.restore((request) => this.#send(request), (done, total) => this.#restores(done, total));
      return why;
    } catch (e) {
      this.#worker?.terminate();
      this.#worker = null;
      this.#down = new Error(`The engine could not be started again with the history (${e.message}). Reload the page.`);
      return this.#down;
    } finally {
      this.restarting = null;
      this.onrestart();
    }
  }

  #restores(done, total) {
    this.restarting = { done, total };
    this.onrestart();
  }

  #start() {
    const worker = this.#spawn();
    this.#worker = worker;
    // What a former worker has sent before its end may still arrive: only the present one is heard.
    worker.onmessage = ({ data }) => {
      if (worker !== this.#worker || !this.#waiting) return;
      if (data.broken !== undefined) return this.#end(new StoppedError(`The engine has failed: ${data.broken}.`));
      const { resolve } = this.#waiting;
      this.#waiting = null;
      resolve(data);
    };
    worker.onerror = (event) => worker === this.#worker && this.#end(new StoppedError(`The engine has failed: ${event.message ?? "its worker cannot be loaded"}.`));
    return this.#post({ module: this.#module });
  }

  #end(error) {
    this.#worker?.terminate();
    this.#worker = null;
    const waiting = this.#waiting;
    this.#waiting = null;
    waiting?.reject(error);
  }

  #post(message) {
    return new Promise((resolve, reject) => {
      this.#waiting = { resolve, reject };
      this.#worker.postMessage(message);
    });
  }

  async #send(request) {
    const fields = Object.fromEntries(Object.entries(request).filter(([, value]) => value !== undefined));
    const { reply } = await this.#post({ text: JSON.stringify(encode(fields)) });
    const { ok, error } = JSON.parse(reply);
    if (error) throw new ChronographError(decode(error));
    return decode(ok);
  }
}
