import { $, h } from "./dom.js";
import { edgeKey, fieldText, formatValue } from "./values.js";

/** What the page tells about the node or the edge that is selected. */
export function createInspector(page) {
  const { S, viewed, content } = page;

  function findEdge(u, v) {
    const rec = viewed();
    const key = edgeKey(u, v, rec.directed);
    return content(rec).edges.find((e) => edgeKey(e.u, e.v, rec.directed) === key);
  }

  /** Fills the two lists with the nodes of the viewed version and shows the selection in them. */
  function renderPickers(rec) {
    const [a, b] = S.selected;
    for (const [id, value, none] of [["inspect-node", a, "(none)"], ["inspect-second", b, "(none: the node itself)"]]) {
      const list = $(id);
      if (list.dataset.snapshot !== String(rec.snapshot)) {
        list.replaceChildren(h("option", { value: "" }, none), ...content(rec).nodes.map((n) => h("option", { value: n.id }, fieldText(n.id))));
        list.dataset.snapshot = rec.snapshot;
      }
      list.value = value ?? "";
      // The selection stays when another version is viewed, also if that has no such node.
      if (value !== undefined && list.value !== value) {
        list.append(h("option", { value }, `${fieldText(value)} (not in this version)`));
        list.value = value;
        delete list.dataset.snapshot;
      }
    }
  }

  /** Shows the edge from `u` to `v` in the inspector and moves the reader there. */
  function inspectEdge(u, v) {
    page.setSelection([u, v]);
    $("inspector").querySelector("h3")?.focus();
  }

  let asked = null; // the history that the inspector shows or waits for
  let known = null; // { key, events } of the last one

  /** Fills a list with the history of what is selected, as soon as the engine has time for it. */
  function historyOf(op, fields, line) {
    const list = h("ol", {});
    const key = JSON.stringify([op, fields]);
    const fillIn = () => list.replaceChildren(...known.events.map((e) => h("li", {}, line(e))));
    asked = key;
    if (known?.key === key) fillIn();
    else {
      list.append(h("li", { class: "muted" }, "…"));
      page.act("Reading the history of the selection", async () => {
        if (asked !== key) return;
        if (known?.key !== key) known = { key, events: await page.engine.call(op, fields) };
        fillIn();
      }, { patient: true, quiet: true });
    }
    return list;
  }

  function renderInspector() {
    const box = $("inspector");
    const rec = viewed();
    const [a, b] = S.selected;
    if (!rec) return;
    asked = null;
    renderPickers(rec);
    if (a === undefined) {
      box.replaceChildren(h("p", { class: "muted" }, "Nothing is selected."));
      return;
    }
    const arrow = rec.directed ? "→" : "–";
    const data = content(rec);
    const versionText = (v) => {
      const c = S.commits.get(v);
      return c ? `v${v} ${c.message}` : `v${v}`;
    };
    const parts = [];
    const node = data.nodes.find((n) => n.id === a);
    if (b === undefined) {
      if (!node) {
        parts.push(h("p", {}, `Node ${fieldText(a)} is not in this version.`));
      } else {
        const edges = data.edges.filter((e) => e.u === a || e.v === a);
        const listed = edges.slice(0, 200);
        parts.push(
          h("h3", { tabindex: -1 }, `Node ${fieldText(a)}`),
          h("dl", {}, h("dt", {}, "edges"), h("dd", {}, String(edges.length)), h("dt", {}, "attributes"), h("dd", {}, formatValue(node.attrs))),
          h("ul", { class: "pg-edges", "aria-label": `Edges of ${fieldText(a)}` }, listed.map((e) => h("li", {},
            h("button", { type: "button", onclick: () => inspectEdge(e.u, e.v) }, `${fieldText(e.u)} ${arrow} ${fieldText(e.v)}`), ` ${e.weight}`))),
          listed.length < edges.length ? h("p", { class: "muted small" }, `The first ${listed.length} of ${edges.length} edges; choose the second node above for any other.`) : null,
        );
      }
      if (!S.view.derived) {
        parts.push(h("h4", {}, "History on this version's lineage"),
          historyOf("node_history", { snapshot: rec.snapshot, id: a }, (e) => `${e.after ? "added" : "removed"} in ${versionText(e.version)}`));
      }
    } else {
      const e = findEdge(a, b);
      parts.push(h("h3", { tabindex: -1 }, `Edge ${fieldText(a)} ${arrow} ${fieldText(b)}`));
      if (!e) parts.push(h("p", {}, "No such edge in this version."));
      else if (rec.multigraph) {
        const pair = edgeKey(a, b, rec.directed);
        const parallel = data.parallel.filter((x) => edgeKey(x.u, x.v, rec.directed) === pair);
        parts.push(
          h("p", { class: "muted small" }, `${parallel.length} parallel ${parallel.length === 1 ? "edge" : "edges"}; the algorithms see one of weight ${e.weight}, the smallest.`),
          h("table", {}, h("thead", {}, h("tr", {}, ["key", "weight", "attributes"].map((x) => h("th", {}, x)))),
            h("tbody", {}, parallel.map((x) => h("tr", {}, h("td", {}, fieldText(x.key)), h("td", {}, String(x.weight)), h("td", {}, formatValue(x.attrs)))))),
        );
      } else parts.push(h("dl", {}, h("dt", {}, "weight"), h("dd", {}, String(e.weight)), h("dt", {}, "attributes"), h("dd", {}, formatValue(e.attrs))));
      if (!S.view.derived) {
        parts.push(h("h4", {}, rec.multigraph ? "History of the smallest weight" : "Weight history"),
          historyOf("edge_history", { snapshot: rec.snapshot, u: a, v: b }, (x) => `${x.before ?? "absent"} → ${x.after ?? "absent"} in ${versionText(x.version)}`));
      }
    }
    box.replaceChildren(...parts.filter(Boolean));
  }

  /** The two lists do what a click and a shift-click on a node do. */
  function setupPickers() {
    const [first, second] = [$("inspect-node"), $("inspect-second")];
    const choose = () => page.setSelection([first.value, second.value].filter((id) => id !== ""));
    first.addEventListener("change", choose);
    second.addEventListener("change", choose);
  }

  return { renderInspector, setupPickers };
}
