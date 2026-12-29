import { ChronographError } from "./chronograph.js";
import { $, h, jsonInput, setStatus, showError } from "./dom.js";
import { formatId, formatValue, parseWeight, truncate } from "./values.js";

const plural = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** Whether a conflict is about a weight, an attribute or a parallel edge, which can get a value that neither
 * side has. The others are about something that is there or not. */
const takesValue = ({ kind }) => kind === "edge" || kind === "attribute";

/** What the engine is told about each conflict: a side (`{ keep: "ours" }` or `"theirs"`), or the value that
 * was written (`{ keep: "value", text }`). Throws an Error on a text that is none. */
export function decisions(conflicts, choices) {
  return conflicts.map((conflict, i) => {
    const { keep, text } = choices[i];
    if (keep !== "value") return { ...conflict, take: keep };
    const what = `Conflict ${i + 1}`;
    if (!text.trim()) throw new Error(`${what}: write the value to keep, or null for none`);
    if (conflict.kind !== "edge") return { ...conflict, value: jsonInput(text, what) };
    try {
      return { ...conflict, value: text.trim() === "null" ? null : parseWeight(text) };
    } catch (e) {
      throw new Error(`${what}: ${e.message}, or null for no edge`);
    }
  });
}

/** The conflicts of a merge with a choice for each: the one that was made `before` for the very same conflict,
 * or else ours. After another try with the same two versions the engine names only what is still open, so
 * those that were decided stay in the list: the next try needs the decisions about them as well. */
export function withChoices(merge, before) {
  const same = before?.into === merge.into && before.from === merge.from;
  const made = new Map(same ? before.conflicts.map((c, i) => [formatValue(c), before.choices[i]]) : []);
  const again = same && before.ours === merge.ours && before.theirs === merge.theirs;
  const conflicts = again ? [...before.conflicts, ...merge.conflicts.filter((c) => !made.has(formatValue(c)))] : merge.conflicts;
  return { ...merge, conflicts, choices: conflicts.map((c) => made.get(formatValue(c)) ?? { keep: "ours", text: "" }) };
}

/** The merges of branches, and the panel in which their conflicts are settled. */
export function createMerging(page) {
  const { S, head, advance, touch } = page;
  let drawn = {}; // what the panel shows: { merge, moved }

  /** Merges a branch into the one that is checked out. Conflicts are shown in the panel, where the user
   * chooses, and then come back as `resolve`. */
  async function mergeBranch(from, resolve) {
    if (!from || !S.branches.has(from)) return setStatus("Create another branch first.", true);
    const into = S.branch;
    const [ours, theirs] = [head(), head(from)];
    let note;
    try {
      ({ note } = await advance(() => page.engine.merge(ours.snapshot, theirs.snapshot, `Merge ${from} into ${into}`, { resolve }), { mergeOf: theirs.version }, () => {
        if (S.merge?.into === into && S.merge.from === from) S.merge = null;
      }));
    } catch (e) {
      if (!(e instanceof ChronographError && e.name === "MergeConflictError")) throw e;
      const { conflicts } = e.details;
      S.merge = withChoices({ into, from, ours: ours.version, theirs: theirs.version, conflicts }, S.merge);
      renderConflicts();
      if (resolve) showError("conflicts-error", new Error(`Still open:${conflicts.map((c) => `\n  • ${c.message}`).join("")}`));
      if (page.attends()) $("conflicts-title").focus();
      return setStatus(`${plural(conflicts.length, "conflict")}: nothing was merged yet. Choose what to keep.`, true);
    }
    const settled = resolve ? ` ${plural(resolve.length, "conflict")} settled as you chose.` : "";
    setStatus(`Merged “${from}” into “${into}” (three-way merge).${settled}${note}${page.misfits()}`);
  }

  /** The branches of a merge that have got another head since. */
  const movedSince = ({ into, from, ours, theirs }) => [[into, ours], [from, theirs]].filter(([name, version]) => S.branches.get(name) !== version).map(([name]) => name);

  /** Shows the conflicts of the last merge into this branch while there are any. Nothing is drawn anew that is
   * there already: somebody may be writing in it. */
  function renderConflicts() {
    const box = $("conflicts");
    const merge = S.merge?.into === S.branch ? S.merge : null;
    const moved = merge ? movedSince(merge).map((name) => `${name} has moved on to v${S.branches.get(name)}`).join(", and ") : "";
    if (drawn.merge === merge && drawn.moved === moved) return;
    drawn = { merge, moved };
    const inside = box.contains(document.activeElement);
    box.hidden = !merge;
    box.replaceChildren(...(merge ? conflictView(merge, moved) : []));
    if (inside) $(merge ? "conflicts-title" : "view-title").focus({ preventScroll: true });
  }

  function conflictView(merge, moved) {
    const { into, from, ours, theirs, conflicts } = merge;
    const title = h("h2", { id: "conflicts-title", tabindex: -1 }, `Merge of ${from} into ${into}`);
    const found = `The three-way merge of ${from} (v${theirs}) into ${into} (v${ours}) found ${plural(conflicts.length, "conflict")}`;
    const cancel = h("button", { type: "button", id: "conflicts-cancel", onclick: () => page.act("Giving up the merge", () => {
      if (S.merge === merge) S.merge = null;
      renderConflicts();
      setStatus("The merge was given up. Nothing has changed.");
    }) }, "Give up the merge");
    if (moved) {
      return [title,
        h("p", {}, `${found}. Since then, ${moved}: what is in conflict now can be something else. Merge again to see it.`),
        h("div", { class: "row" }, h("button", { type: "button", class: "primary", id: "merge-again", onclick: () => {
          touch();
          page.act(`Merging ${from}`, () => mergeBranch(from));
        } }, `Merge ${from} into ${into} again`), cancel)];
    }
    const rows = conflicts.map((c, i) => conflictRow(merge, c, i));
    const all = (keep, name) => h("button", { type: "button", onclick: () => rows.forEach((row) => row.querySelector(`[value=${keep}]`).click()) }, `Keep ${name} for all`);
    return [title,
      h("p", {}, `${found}. Choose for each what to keep: a side, or a value of your own. Then the merge runs again.`),
      h("div", { class: "pg-conflict-table" }, h("table", {},
        h("caption", {}, "Conflicts"),
        h("thead", {}, h("tr", {}, ["Element", "Base", into, from, "Keep"].map((x) => h("th", { scope: "col" }, x)))),
        h("tbody", {}, rows))),
      h("div", { id: "conflicts-error", class: "pg-error", role: "alert", hidden: true }),
      h("div", { class: "row" }, h("button", { type: "button", class: "primary", id: "resolve", onclick: () => settle(merge) }, "Resolve and merge"),
        rows.length > 1 ? [all("ours", into), all("theirs", from)] : null, cancel)];
  }

  /** What a conflict is about. The key of a multigraph's edge is that of one of the parallel edges. */
  function element({ edge, node, key, keys }) {
    const { directed, multigraph } = head();
    const place = edge ? `edge ${formatId(edge[0])} ${directed ? "→" : "–"} ${formatId(edge[1])}` : node !== undefined ? `node ${formatId(node)}` : "the graph";
    if (key === undefined) return keys ? `attributes of ${place}` : place;
    return edge && multigraph ? `parallel ${place}, key ${formatId(key)}` : `attribute ${formatId(key)} of ${place}`;
  }

  function conflictRow({ into, from, choices }, conflict, i) {
    const choice = choices[i];
    const shown = (value) => h("td", {}, value === null || value === undefined ? h("span", { class: "muted" }, "absent")
      : `${conflict.kind === "edge" ? "weight " : ""}${truncate(formatValue(value), 1000)}`);
    const option = (keep, text) => h("label", {}, h("input", { type: "radio", name: `keep-${i}`, value: keep, checked: choice.keep === keep, onchange: () => { choice.keep = keep; } }), ` ${text}`);
    let own = null;
    if (takesValue(conflict)) {
      const input = h("input", { class: "own", "aria-label": `Value for conflict ${i + 1}`, value: choice.text, placeholder: conflict.kind === "edge" ? "weight, or null" : "JSON, or null", autocomplete: "off", autocapitalize: "off", spellcheck: "false" });
      const radio = option("value", "another value");
      input.addEventListener("input", () => {
        choice.text = input.value;
        choice.keep = "value";
        radio.querySelector("input").checked = true;
      });
      own = [radio, input];
    }
    return h("tr", {},
      h("td", {}, element(conflict)),
      takesValue(conflict) ? [conflict.base, conflict.ours, conflict.theirs].map(shown) : h("td", { colspan: 3 }, conflict.message),
      h("td", {}, h("div", { class: "row pg-choice", role: "radiogroup", "aria-label": `Conflict ${i + 1}` }, option("ours", into), option("theirs", from), own)));
  }

  function settle(merge) {
    let resolve;
    try {
      resolve = decisions(merge.conflicts, merge.choices);
    } catch (e) {
      return showError("conflicts-error", e);
    }
    showError("conflicts-error", null);
    touch();
    page.act(`Merging ${merge.from}`, async () => {
      // An action before this one may have changed what the choices are about; then the panel says so.
      if (S.merge !== merge || S.branch !== merge.into || movedSince(merge).length) return setStatus("Not merged: the branches have changed since these conflicts were found.", true);
      await mergeBranch(merge.from, resolve);
    });
  }

  return { mergeBranch, renderConflicts };
}
