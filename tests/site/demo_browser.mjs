// Headless browser check of the interactive demo on the built site (see browser.mjs).
//
//   node tests/site/demo_browser.mjs [site directory, default build/site]
//
// Versions, scenarios and shortest paths are chosen with the keyboard alone, on both scenarios and
// without a single click. The paths and distances that the page shows are computed here once more,
// from the edges of each version.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { browserChecks } from "./browser.mjs";

const site = process.argv[2] ?? "build/site";
const { scenarios } = JSON.parse(readFileSync(join(site, "demo", "data.json"), "utf8"));
const versionsOf = (sc) => (sc.baseline ? [sc.baseline, ...sc.versions] : sc.versions);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** Distances from the source by repeated relaxation (Bellman-Ford), which has nothing in common
 * with the library's algorithm. */
function distances(sc, version) {
  const found = new Map(version.nodes.map((n) => [n, Infinity]));
  found.set(sc.source, 0);
  const edges = version.edges.flatMap(([u, v, w]) => (sc.directed ? [[u, v, w]] : [[u, v, w], [v, u, w]]));
  for (let changed = true; changed; ) {
    changed = false;
    for (const [u, v, w] of edges) {
      if (found.get(u) + w < found.get(v)) {
        found.set(v, found.get(u) + w);
        changed = true;
      }
    }
  }
  return found;
}

await browserChecks({ name: "interactive demo", site, needs: ["demo/index.html", "demo/data.json"], size: [1366, 900] }, async (t) => {
  const { evaluate, until, check } = t;
  await t.open("demo/index.html");
  await until(`document.querySelectorAll("#graph .n").length === ${versionsOf(scenarios[0])[0].nodes.length}`, "the first scenario");
  const state = () => evaluate(`(() => {
    const active = document.activeElement;
    return {
      focus: active.dataset?.id ?? active.querySelector?.(".vid")?.textContent ?? active.id,
      current: [...document.querySelectorAll('#versions [aria-current="true"]')].map((b) => b.querySelector(".vid").textContent).join(),
      caption: document.getElementById("caption").textContent,
      target: document.getElementById("target").value,
      selected: [...document.querySelectorAll('#graph [aria-selected="true"]')].map((g) => g.dataset.id).join(),
      stops: [...document.querySelectorAll("#graph .n")].filter((g) => g.tabIndex === 0).length,
      mode: document.querySelector("#panel .mode").textContent,
    };
  })()`);
  /** The text under the graph for a version and a target, as it must be. */
  const caption = (sc, version, target) => {
    const where = `version ${version.version_id} (${version.index.mode})`;
    if (!target) return `Distances from ${sc.source} in ${where}. Pick a node to show its shortest path.`;
    return `Path to ${target} in ${where}: ${version.index.paths[target].join(" → ")} (distance ${version.index.distances[target]})`;
  };

  for (const [i, sc] of scenarios.entries()) {
    const versions = versionsOf(sc);
    const id = (j) => versions[j].version_id;
    const name = sc.title.split(/[ :]/)[0];

    // The versions are buttons: Tab goes to them, Enter and Space choose, and the focus stays.
    await evaluate(`document.getElementById("scenario").focus()`);
    if (i) await t.text(sc.title.slice(0, 4));
    await until(`document.querySelectorAll("#graph .n").length === ${versions[0].nodes.length}`, sc.title);
    const opened = await state();
    check(`${name}: the scenario opens at its first version`, opened.focus === "scenario" && opened.current === id(0) && opened.caption === caption(sc, versions[0]) && opened.target === "", JSON.stringify(opened));
    const seen = [];
    for (const [j, version] of versions.entries()) {
      await t.key("Tab");
      const before = await state();
      await t.key(j % 2 ? "Enter" : " ");
      const after = await state();
      seen.push(before.focus === id(j) && after.focus === id(j) && after.current === id(j) && after.mode === version.index.mode && after.caption === caption(sc, version));
    }
    check(`${name}: Tab, Enter and Space show all ${versions.length} versions, each with its index mode`, seen.every(Boolean), JSON.stringify(seen));

    // The list of nodes has a label, and a path that is shown stays from version to version.
    const targets = versions[0].nodes.filter((n) => n !== sc.source);
    const target = targets[0];
    await t.key("Tab");
    await t.text(target);
    const listed = await state();
    check(`${name}: a labelled list picks a node`, listed.focus === "target" && listed.target === target && listed.selected === target && listed.caption === caption(sc, versions.at(-1), target) && (await evaluate(`document.activeElement.labels[0].textContent.startsWith("Shortest path to")`)), JSON.stringify(listed));

    // The graph is one stop of the Tab key; the arrow keys lead to every node.
    await t.key("Tab");
    const entered = await state();
    await t.key("Escape");
    const cleared = await state();
    check(`${name}: Tab enters the graph at the picked node, once`, entered.focus === target && entered.stops === 1 && cleared.focus === target && cleared.selected === "" && cleared.target === "" && cleared.caption === caption(sc, versions.at(-1)), JSON.stringify([entered, cleared]));
    const reached = new Map([[target, null]]);
    for (const from of reached.keys()) {
      for (const arrow of ["ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp"]) {
        await evaluate(`[...document.querySelectorAll("#graph .n")].find((g) => g.dataset.id === ${JSON.stringify(from)}).focus()`);
        await t.key(arrow);
        const { focus } = await state();
        if (!reached.has(focus)) reached.set(focus, [from, arrow]);
      }
      if (reached.size === versions[0].nodes.length) break;
    }
    check(`${name}: the arrow keys lead to all ${versions[0].nodes.length} nodes`, reached.size === versions[0].nodes.length, `${reached.size}`);
    await t.key("End");
    const end = await state();
    await t.key("Home");
    const home = await state();
    check(`${name}: Home and End go to the first and the last one`, home.focus === versions[0].nodes[0] && end.focus === versions[0].nodes.at(-1) && home.stops === 1, JSON.stringify([home, end]));
    await t.key("End");
    await t.key("Enter");
    const entry = await state();
    await t.key("Home");
    await t.key(" ");
    const space = await state();
    check(`${name}: Enter and Space pick a node, and the focus stays on it`, entry.focus === end.focus && entry.selected === end.focus && entry.caption === caption(sc, versions.at(-1), end.focus) && space.focus === home.focus && space.selected === home.focus && space.caption === caption(sc, versions.at(-1), home.focus), JSON.stringify([entry, space]));
    await evaluate(`document.querySelector("#versions button").focus()`);
    await t.key("Enter");
    const kept = await state();
    check(`${name}: the path is still shown in another version`, kept.focus === id(0) && kept.selected === home.focus && kept.caption === caption(sc, versions[0], home.focus), JSON.stringify(kept));

    // What the page says is right: every path in every version.
    const wrong = [];
    for (const [j, version] of versions.entries()) {
      const best = distances(sc, version);
      const weight = new Map(version.edges.flatMap(([u, v, w]) => (sc.directed ? [[`${u} ${v}`, w]] : [[`${u} ${v}`, w], [`${v} ${u}`, w]])));
      await evaluate(`document.querySelectorAll("#versions button")[${j}].focus()`);
      await t.key("Enter");
      const said = await evaluate(`(() => {
        const list = document.getElementById("target");
        return ${JSON.stringify(version.nodes)}.map((n) => {
          list.value = n;
          list.dispatchEvent(new Event("change"));
          const g = [...document.querySelectorAll("#graph .n")].find((e) => e.dataset.id === n);
          return [n, document.getElementById("caption").textContent, g.querySelector(".dist").textContent, g.getAttribute("aria-label"), document.querySelectorAll("#graph .e.path").length];
        });
      })()`);
      for (const [n, text, shown, label, drawn] of said) {
        const path = text.split(": ").at(-1).split(" (distance")[0].split(" → ");
        const length = path.slice(1).reduce((sum, v, k) => sum + (weight.get(`${path[k]} ${v}`) ?? NaN), 0);
        if (path[0] !== sc.source || path.at(-1) !== n || length !== best.get(n) || shown !== String(best.get(n)) || !label.startsWith(`${n}: distance ${best.get(n)}`) || drawn !== path.length - 1) wrong.push([version.version_id, n, text, shown, label, drawn]);
      }
    }
    check(`${name}: every path and distance is right in every version`, wrong.length === 0, JSON.stringify(wrong.slice(0, 3)));

    await t.audit(`${name}: names, labels and IDs are sound`);
    const names = await evaluate(`[...document.querySelectorAll("#graph .n")].map((g) => g.getAttribute("role") + g.getAttribute("aria-label")).filter((x) => !/^option.+: (distance \\d+|unreachable)/.test(x)).length + [...document.querySelectorAll("svg")].filter((s) => s.getAttribute("role") === "img" && s.querySelector("[tabindex]")).length`);
    check(`${name}: every node has a role and a name`, names === 0, String(names));
    for (const width of [320, 360, 390]) {
      await t.emulate({ size: [width, 740] });
      const over = await evaluate(`(() => { const { clientWidth, scrollWidth } = document.documentElement; return scrollWidth > clientWidth ? [scrollWidth, ...[...document.querySelectorAll("main *")].filter((e) => !e.closest("svg, .scroll") && e.getBoundingClientRect().right > clientWidth).map((e) => e.tagName + e.id)] : null; })()`);
      const words = await t.broken("main label, main button, main th");
      check(`${name}: the page fits ${width} pixels without breaking words`, over === null && words.length === 0, JSON.stringify([over, words]));
    }
    await t.emulate({});
  }
});