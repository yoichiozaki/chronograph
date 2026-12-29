const RAIL = [
  ["Tokyo", "Shinagawa", 7, "Tokaido"], ["Shinagawa", "Shin-Yokohama", 11, "Tokaido"], ["Shin-Yokohama", "Odawara", 16, "Tokaido"],
  ["Odawara", "Atami", 9, "Tokaido"], ["Atami", "Mishima", 8, "Tokaido"], ["Mishima", "Shizuoka", 19, "Tokaido"],
  ["Shizuoka", "Hamamatsu", 23, "Tokaido"], ["Hamamatsu", "Toyohashi", 11, "Tokaido"], ["Toyohashi", "Nagoya", 19, "Tokaido"],
  ["Nagoya", "Kyoto", 35, "Tokaido"], ["Nagoya", "Gifu-Hashima", 11, "Tokaido local"], ["Gifu-Hashima", "Maibara", 15, "Tokaido local"],
  ["Maibara", "Kyoto", 20, "Tokaido local"], ["Kyoto", "Shin-Osaka", 14, "Tokaido"], ["Shin-Osaka", "Shin-Kobe", 13, "Sanyo"],
  ["Shin-Kobe", "Okayama", 32, "Sanyo"], ["Okayama", "Hiroshima", 36, "Sanyo"], ["Hiroshima", "Kokura", 44, "Sanyo"],
  ["Kokura", "Hakata", 17, "Sanyo"], ["Tokyo", "Omiya", 24, "Tohoku"], ["Omiya", "Sendai", 65, "Tohoku"],
  ["Omiya", "Takasaki", 26, "Joetsu"], ["Takasaki", "Karuizawa", 16, "Hokuriku"], ["Karuizawa", "Nagano", 19, "Hokuriku"],
  ["Nagano", "Toyama", 48, "Hokuriku"], ["Toyama", "Kanazawa", 22, "Hokuriku"],
];

const HUBS = new Set(["Tokyo", "Nagoya", "Shin-Osaka", "Hakata", "Omiya", "Kyoto"]);

const SUPPLY = [
  ["Mine-North", "Smelter", 9], ["Mine-South", "Smelter", 7], ["Port", "Smelter", 5], ["Smelter", "Mill", 12],
  ["Port", "Mill", 4], ["Mill", "Factory-A", 8], ["Mill", "Factory-B", 7], ["Smelter", "Factory-B", 3],
  ["Factory-A", "Hub-East", 6], ["Factory-A", "Hub-West", 4], ["Factory-B", "Hub-West", 8], ["Hub-East", "Store-1", 5],
  ["Hub-East", "Store-2", 4], ["Hub-West", "Store-3", 6], ["Hub-West", "Store-4", 5], ["Hub-East", "Store-3", 2],
];

// From, to, key, minutes; the numbers are invented.
const SERVICES = [
  ["Tokyo", "Osaka", "rail", 150, { fare: 140 }], ["Tokyo", "Osaka", "air", 70, { fare: 200 }], ["Tokyo", "Osaka", "night bus", 480, { fare: 60 }],
  ["Osaka", "Fukuoka", "rail", 150, { fare: 150 }], ["Osaka", "Fukuoka", "air", 80, { fare: 180 }], ["Osaka", "Fukuoka", "ferry", 750, { fare: 80 }],
  ["Tokyo", "Fukuoka", "air", 110, { fare: 300 }], ["Fukuoka", "Tokyo", "air", 100, { fare: 300 }], ["Osaka", "Tokyo", "rail", 150, { fare: 140 }],
];

const nodeEdits = (ids, attrs = () => undefined) => ids.map((id) => ({ op: "add_node", id, attrs: attrs(id) }));

export const SAMPLES = {
  rail: {
    title: "Rail network with branches (scenario)",
    async build({ S, engine, remember, commitOn, branchAt }) {
      const stations = [...new Set(RAIL.flatMap(([u, v]) => [u, v]))].filter((s) => s !== "Kanazawa");
      const v1 = remember(await engine.create({
        directed: false,
        message: "2024 timetable",
        timestamp: 2024,
        edits: [
          ...nodeEdits(stations, (id) => ({ label: "Station", kind: HUBS.has(id) ? "hub" : "station" })),
          ...RAIL.filter(([, v]) => v !== "Kanazawa").map(([u, v, w, line]) => ({ op: "add_edge", u, v, weight: w, attrs: { type: "SHINKANSEN", line } })),
        ],
      }));
      S.branches.set("main", v1.version);
      const v2 = await commitOn("main", [
        { op: "add_node", id: "Kanazawa", attrs: { label: "Station", kind: "station" } },
        { op: "add_edge", u: "Toyama", v: "Kanazawa", weight: 22, attrs: { type: "SHINKANSEN", line: "Hokuriku" } },
      ], "Hokuriku line reaches Kanazawa", 2025);
      branchAt("storm", v1.version);
      await commitOn("storm", [{ op: "remove_edge", u: "Atami", v: "Mishima" }], "Typhoon closes Atami–Mishima", 2025);
      branchAt("maglev", v2.version);
      await commitOn("maglev", [
        { op: "add_edge", u: "Shinagawa", v: "Nagoya", weight: 40, attrs: { type: "MAGLEV", line: "Chuo" } },
      ], "Chuo maglev Shinagawa–Nagoya (40 min)", 2034);
      await commitOn("main", [{ op: "set_weight", u: "Nagoya", v: "Kyoto", weight: 33 }], "Faster Nozomi: Nagoya–Kyoto 33 min", 2026);
      S.branch = "main";
      return "Try: merge the storm and maglev branches into main, scrub the timeline, or run shortest paths from Tokyo.";
    },
  },
  supply: {
    title: "Supply chain with capacities (directed)",
    async build({ S, engine, remember, commitOn }) {
      const sites = [...new Set(SUPPLY.flatMap(([u, v]) => [u, v]))];
      const v1 = remember(await engine.create({
        directed: true,
        message: "Baseline network",
        edits: [...nodeEdits(sites, (id) => ({ label: id.split("-")[0] })), ...SUPPLY.map(([u, v, w]) => ({ op: "add_edge", u, v, weight: w }))],
      }));
      S.branches.set("main", v1.version);
      await commitOn("main", [{ op: "add_edge", u: "Mine-South", v: "Mill", weight: 6 }], "New rail spur Mine-South → Mill");
      return "Try the maximum_flow or minimum_cut algorithm from Mine-North to Store-3, or a topological sort.";
    },
  },
  timetable: {
    title: "Timetable with parallel services (multigraph)",
    async build({ S, engine, remember }) {
      const v1 = remember(await engine.create({
        directed: true,
        multigraph: true,
        message: "Services of a day",
        edits: [
          ...nodeEdits([...new Set(SERVICES.flatMap(([u, v]) => [u, v]))], () => ({ label: "City" })),
          ...SERVICES.map(([u, v, key, weight, attrs]) => ({ op: "add_parallel_edge", u, v, key, weight, attrs })),
        ],
      }));
      S.branches.set("main", v1.version);
      return "Several services connect two cities. Select an edge, then change or remove one of them in the Edit tab.";
    },
  },
  karate: { title: "Zachary's karate club", generator: ["karate_club_graph", { weighted: true }] },
  florentine: { title: "Florentine families", generator: ["florentine_families_graph", {}] },
  scalefree: { title: "Scale-free network (Barabási–Albert, 80 nodes)", generator: ["barabasi_albert_graph", { n: 80, m: 2, seed: 7 }] },
  smallworld: { title: "Small world (Watts–Strogatz, 40 nodes)", generator: ["watts_strogatz_graph", { n: 40, k: 4, p: 0.15, seed: 3 }] },
  grid: { title: "Grid 6 × 8", generator: ["grid_2d_graph", { m: 6, n: 8 }] },
  empty: {
    title: "Empty directed graph",
    async build({ S, engine, remember }) {
      const v1 = remember(await engine.create({ directed: true, message: "empty" }));
      S.branches.set("main", v1.version);
      return "Double-click the canvas to stage nodes, then commit.";
    },
  },
  emptyu: {
    title: "Empty undirected graph",
    async build({ S, engine, remember }) {
      const v1 = remember(await engine.create({ directed: false, message: "empty" }));
      S.branches.set("main", v1.version);
      return "Double-click the canvas to stage nodes, then commit.";
    },
  },
};
