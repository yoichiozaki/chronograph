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
const ofSnapshot = (result) => Number.isInteger(result?.snapshot) && typeof result.version === "string";

/** What the engine holds, as the requests that make it again. */
class Holdings {
  /** Handle -> { version, request }: every version of a lineage that is in use, the released ones too, for
   * the later ones and the merges need them. */
  #made = new Map();
  #live = new Set();
  /** Index handle -> { version, request }. */
  #indexes = new Map();
  /** Handle -> whether its request started a lineage. The engine counts both, and never uses a number twice. */
  #roots = [];
  #lineage = 0;

  /** Notes what a request has changed. `bytes` is the snapshot file of a graph that an algorithm has built:
   * reading it is faster than to run the algorithm again. */
  note(request, result, bytes) {
    if (request.op === "release") {
      for (const handle of request.snapshots ?? []) this.#live.delete(handle);
      for (const handle of request.indexes ?? []) this.#indexes.delete(handle);
      const used = new Set([...this.#live].map((handle) => lineageOf(this.#made.get(handle).version)));
      for (const { version } of this.#indexes.values()) used.add(lineageOf(version));
      for (const [handle, made] of this.#made) if (!used.has(lineageOf(made.version)) || (made.request.op === "ancestor" && !this.#live.has(handle))) this.#made.delete(handle);
    } else if (request.op === "index") {
      this.#indexes.set(result.index, { version: result.version, request });
      this.#roots[result.index] = false;
    } else if (request.op === "index_at") {
      // An index that is built at the new version answers the same.
      const { request: built } = this.#indexes.get(request.index);
      this.#indexes.set(result.index, { version: result.version, request: { ...built, snapshot: request.snapshot } });
      this.#roots[result.index] = false;
    } else if (ofSnapshot(result)) {
      const lineage = lineageOf(result.version);
      this.#live.add(result.snapshot);
      this.#roots[result.snapshot] = lineage > this.#lineage;
      // Only the request itself takes more than one lineage again.
      this.#made.set(result.snapshot, { version: result.version, request: bytes && lineage === this.#lineage + 1 ? { op: "from_bytes", data: bytes } : request });
      this.#lineage = Math.max(this.#lineage, lineage);
    }
  }

  /** Makes everything again in an engine that has just started; `send` sends a request and returns its
   * result, and `tell` hears how far it is. Something small takes the numbers of what is gone, so that
   * the rest gets those that it had. */
  async restore(send, tell) {
    const spare = [];
    for (let handle = 1; handle < this.#roots.length; handle++) {
      const step = this.#made.get(handle) ?? this.#indexes.get(handle);
      const request = step?.request ?? (this.#roots[handle] ? { op: "create" } : { op: "ancestor", snapshot: 1, version: "1:0" });
      const made = await send(request);
      if ((made.snapshot ?? made.index) !== handle || (step && made.version !== step.version)) throw new Error(`version ${step?.version ?? handle} came back as ${made.version}`);
      if (!this.#live.has(handle) && !this.#indexes.has(handle)) spare.push(handle);
      tell(handle, this.#roots.length - 1);
    }
    if (spare.length) await send({ op: "release", snapshots: spare });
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
        const bytes = job.request.op === "run" && ofSnapshot(result) ? (await this.#send({ op: "to_bytes", snapshot: result.snapshot })).data : undefined;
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
