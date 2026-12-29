// "What if this road were closed?", answered with Chronograph. The page shows the class below as it is here.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

export class WithChronograph {
  constructor(cg, { places, roads, station }) {
    this.cg = cg;
    this.ends = roads.map(([a, b]) => ({ u: `${a}`, v: `${b}` }));
    const edits = Array.from({ length: places }, (_, place) => ({ op: "add_node", id: `${place}` }));
    roads.forEach(([, , weight], road) => edits.push({ op: "add_edge", ...this.ends[road], weight }));
    this.town = cg.call("create", { directed: false, edits, digest: false });
    this.times = cg.call("index", { snapshot: this.town.snapshot, kind: "shortest_paths", source: `${station}`, policy: "dynamic" });
  }

  /** The town without the road: another version, which shares everything else with this one, and its times. */
  without(road) {
    const { cg, ends, town, times } = this;
    const edits = [{ op: "remove_edge", ...ends[road] }];
    const plan = cg.call("commit", { parent: town.snapshot, edits, digest: false });
    return [plan, cg.call("index_at", { index: times.index, snapshot: plan.snapshot })];
  }

  /** `[place, time now, time then]` for every place that is reached at another time without the road. */
  close(road) {
    const [plan, then] = this.without(road);
    const changes = this.cg.call("paths_changes", { index: this.times.index, other: then.index });
    this.cg.release([plan.snapshot], [then.index]);
    return changes;
  }

  /** Closes the road for good. */
  keepClosed(road) {
    [this.town, this.times] = this.without(road);
  }
}
