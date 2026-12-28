// "What if this road were closed?", answered without a library, as fast as we know how to write it. The page
// shows the class below as it is here.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

export class ByHand {
  constructor({ places, roads, station }) {
    this.roads = roads;
    this.station = station;
    // Every road twice, in the order of the places where it begins, so the roads of a place are neighbours.
    this.first = new Int32Array(places + 1);
    for (const [a, b] of roads) for (const place of [a, b]) this.first[place + 1]++;
    for (let i = 0; i < places; i++) this.first[i + 1] += this.first[i];
    const free = this.first.slice();
    this.to = new Int32Array(2 * roads.length);
    this.time = new Float64Array(2 * roads.length);
    this.entries = roads.map(([a, b, time]) => {
      const [there, back] = [free[a]++, free[b]++];
      [this.to[there], this.to[back]] = [b, a];
      this.time[there] = this.time[back] = time;
      return [there, back];
    });
    this.reached = new Float64Array(places);
    this.heapPlace = new Int32Array(2 * roads.length + 1);
    this.heapTime = new Float64Array(2 * roads.length + 1);
    this.now = this.times().slice();
  }

  /** Dijkstra's algorithm with a binary heap: the time from the station to every place. */
  times() {
    const { first, to, time, reached, heapPlace, heapTime } = this;
    reached.fill(Infinity);
    reached[this.station] = 0;
    heapPlace[0] = this.station;
    heapTime[0] = 0;
    for (let size = 1; size; ) {
      const place = heapPlace[0];
      const here = heapTime[0];
      size--;
      const lastPlace = heapPlace[size];
      const lastTime = heapTime[size];
      let hole = 0;
      for (let child = 1; child < size; child = 2 * hole + 1) {
        if (child + 1 < size && heapTime[child + 1] < heapTime[child]) child++;
        if (heapTime[child] >= lastTime) break;
        heapTime[hole] = heapTime[child];
        heapPlace[hole] = heapPlace[child];
        hole = child;
      }
      heapTime[hole] = lastTime;
      heapPlace[hole] = lastPlace;
      if (here > reached[place]) continue; // reached faster in the meantime
      for (let i = first[place], end = first[place + 1]; i < end; i++) {
        const next = here + time[i];
        const neighbour = to[i];
        if (next >= reached[neighbour]) continue;
        reached[neighbour] = next;
        let at = size++;
        while (at) {
          const above = (at - 1) >> 1;
          if (heapTime[above] <= next) break;
          heapTime[at] = heapTime[above];
          heapPlace[at] = heapPlace[above];
          at = above;
        }
        heapTime[at] = next;
        heapPlace[at] = neighbour;
      }
    }
    return reached;
  }

  /** `[place, time now, time then]` for every place that is reached at another time without the road. */
  close(road) {
    const [a, b, time] = this.roads[road];
    // A road that is on no fastest way changes nothing.
    if (Math.abs(this.now[a] - this.now[b]) !== time) return [];
    this.set(road, Infinity);
    const then = this.times();
    this.set(road, time);
    const changes = [];
    for (let place = 0; place < then.length; place++) {
      if (then[place] !== this.now[place]) changes.push([place, this.now[place], then[place]]);
    }
    return changes;
  }

  /** Closes the road for good. */
  keepClosed(road) {
    this.set(road, Infinity);
    this.now = this.times().slice();
  }

  set(road, time) {
    for (const entry of this.entries[road]) this.time[entry] = time;
  }
}
