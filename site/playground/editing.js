import { ChronographError } from "./chronograph.js";
import { $, attrsInput, describe, field, h, jsonInput, keepLineBreaks, setStatus, textOf } from "./dom.js";
import { StoppedError } from "./engine.js";
import { changeOf, describeEdit, freeKey, noEdge, replay } from "./staging.js";
import { fieldText, formatValue, parseInteger, parseWeight } from "./values.js";

/** The staged edits, the forms that make them, and commits. */
export function createEditing(page) {
  const { S, head, viewed, content, edgeCount, advance, touch } = page;

  /** The fields of the edge form that follow the edge (see liveField). */
  const live = {};

  /** What the page has written into such fields for the last selection. */
  const filled = new Map();

  /** Writes a string into such a field so that textOf reads the same one: assigned as it is, the
   * ID "A\nB" would lose its line break and name the node AB. */
  function fill(form, name, text) {
    const input = field(form, name);
    input.value = fieldText(text);
    filled.set(input, input.value);
  }

  /** Empties the fields that still hold what the page has written there. */
  function unfill() {
    for (const [input, text] of filled) if (input.value === text) input.value = "";
    filled.clear();
  }

  /** The staged edits applied to the head of the branch (see replay), anew whenever one of them
   * changes. */
  let replayed = null;

  function staged() {
    const rec = head();
    if (replayed?.rec !== rec || replayed.pending !== S.pending) replayed = { rec, pending: S.pending, ...replay(rec, content(rec), S.pending) };
    return replayed;
  }

  /** Stages an edit. One that cannot be applied after those before it is an error. */
  function stage(edit) {
    touch();
    const pending = [...S.pending, edit];
    const { problem } = replay(head(), content(head()), pending).steps.at(-1);
    if (problem) throw new Error(problem);
    setPending(pending);
  }

  /** Puts a longer or a shorter list of staged edits in the place of the present one. */
  function setPending(pending) {
    if (pending.length === S.pending.length) return; // there was nothing to discard
    touch();
    const before = staged().nodes;
    S.pending = pending;
    const after = staged().nodes;
    page.forgetPlaces([...before.keys()].filter((id) => !after.has(id)));
    renderPending();
    const drawn = page.drawn();
    page.draw();
    // The user looks for what has come, also if an older version has a place for it.
    page.reveal([...page.drawn().keys()].filter((id) => !drawn.has(id)));
  }

  function unstage(edit) {
    setPending(S.pending.filter((e) => e !== edit));
    if (misfits()) setStatus(misfits().trim(), true);
  }

  /** What the status line adds when edits that are still staged have lost what they are about. */
  function misfits() {
    const n = staged().steps.filter((s) => s.problem).length;
    return n ? ` ${n} staged ${n === 1 ? "edit" : "edits"} cannot be applied any more: see the list.` : "";
  }

  function renderPending() {
    const list = $("pending");
    const at = [...list.querySelectorAll("button")].indexOf(document.activeElement);
    const { steps } = staged();
    list.replaceChildren(...S.pending.map((e, i) => h("li", { class: steps[i].problem ? "failed" : "" }, describeEdit(e),
      h("button", { type: "button", title: "Unstage", "aria-label": `Unstage ${describeEdit(e)}`, onclick: () => unstage(e) }, "✕"),
      steps[i].problem ? h("div", { class: "why" }, steps[i].problem) : null)));
    $("pending-count").textContent = String(S.pending.length);
    renderEdgeForm();
    // After the last edit is unstaged, the field below is the next thing to use.
    if (at >= 0) (list.querySelectorAll("button")[Math.min(at, S.pending.length - 1)] ?? field($("form-commit"), "message")).focus();
  }

  /** A field of the edge form for something that the edge has. It shows what that is at the moment
   * until the user writes something else. While the form names no edge, it has what the user wrote
   * last. */
  function liveField(input) {
    let own = input.value;
    let written = false;
    input.addEventListener("input", () => {
      own = input.value;
      written = true;
    });
    return {
      show(text) {
        if (!written) input.value = text ?? own;
      },
      /** What was written is staged now, or was meant for another edge. */
      release(text = own) {
        own = text;
        written = false;
      },
    };
  }

  /** Shows what the names in the edge form stand for on the head with the staged edits: the weight and
   * the attributes of the edge, and in a multigraph all parallel edges between the two nodes. */
  function renderEdgeForm() {
    const form = $("form-edge");
    const multi = Boolean(head()?.multigraph);
    for (const part of document.querySelectorAll("[data-graph]")) part.hidden = !multi;
    field(form, "set").textContent = multi ? "Set" : "Set weight";
    const [u, v, key] = ["u", "v", "key"].map((name) => {
      try {
        return field(form, name).value === "" ? undefined : textOf(form, name);
      } catch {
        return undefined; // half a JSON string: still being typed, and the name of nothing
      }
    });
    const edges = u === undefined || v === undefined ? new Map() : staged().edges(u, v);
    const edge = edges.get(multi ? key : undefined);
    live.weight.show(edge && String(edge.weight));
    live.attrs.show(edge && formatValue(edge.attrs));
    $("parallel").replaceChildren(...(multi ? [...edges] : []).map(([key, { weight, attrs }]) =>
      h("li", {}, h("button", { type: "button", onclick: () => pickEdge(key) }, fieldText(key)), ` ${weight} ${formatValue(attrs)}`)));
  }

  /** Shows the edge that the form names as it is, instead of what was written into the form. */
  function resetEdgeForm(attrs) {
    live.weight.release();
    live.attrs.release(attrs);
    renderEdgeForm();
  }

  /** Names a parallel edge from the list in both forms that change edges. */
  function pickEdge(key) {
    const [edge, attr] = [$("form-edge"), $("form-attr")];
    fill(edge, "key", key);
    fill(attr, "parallel", key);
    for (const name of ["u", "v"]) fill(attr, name, textOf(edge, name));
    setAttrKind("edge");
    resetEdgeForm();
    field(edge, "weight").focus();
  }

  /** Commits the edits of `asked` that are still staged. Those that have come since stay staged. */
  async function commitPending(asked, message, timestamp, committed) {
    const { steps: all } = staged();
    const steps = all.filter((s, i) => asked.includes(S.pending[i]));
    if (asked.length && !steps.length) return; // a second click, or all of them were discarded
    const edits = S.pending.filter((e) => asked.includes(e));
    let made;
    let done;
    try {
      const { problem } = steps.find((s) => s.problem) ?? {};
      if (problem) throw new Error(problem);
      done = await advance(() => page.engine.commit(head().snapshot, steps.map((s) => s.edit), message, timestamp), {}, (rec) => {
        made = rec;
        S.pending = S.pending.filter((e) => !edits.includes(e));
        committed();
      });
    } catch (e) {
      if (e instanceof StoppedError) throw e;
      // The commit exists: this is a display problem, not a lost commit.
      if (made) return setStatus(`Committed v${made.version} on “${S.branch}”, but it could not be displayed: ${describe(e)}`, true);
      // The engine names the edit that it refuses. It would do so again until the list or the head changes.
      const refused = e instanceof ChronographError ? edits[e.details.index] : undefined;
      const step = refused && staged().steps[S.pending.indexOf(refused)];
      if (step) step.problem = describe(e);
      renderPending();
      setStatus(`Nothing was committed. ${describe(e)}`, true);
      return;
    }
    const { rec, note } = done;
    setStatus(`Committed v${rec.version} on “${S.branch}”: ${rec.nodes} nodes, ${edgeCount(rec)}.${note}`);
  }

  function nextNodeId() {
    const taken = new Set(content(viewed()).nodes.map((n) => n.id));
    for (const e of S.pending) if (e.op === "add_node") taken.add(e.id);
    for (let i = 1; ; i++) if (!taken.has(`n${i}`)) return `n${i}`;
  }

  /** Shows the fields of the attribute form for a node or an edge attribute. */
  function setAttrKind(kind) {
    const form = $("form-attr");
    for (const radio of form.querySelectorAll('input[name="kind"]')) radio.checked = radio.value === kind;
    for (const part of form.querySelectorAll("[data-kind]")) part.hidden = part.dataset.kind !== kind;
  }

  /** The key that a field names. An empty field names none: the empty key is written `""`. */
  function parallelKey(form, name, u, v) {
    if (field(form, name).value !== "") return textOf(form, name, "Key");
    const keys = [...staged().edges(u, v).keys()].map(fieldText);
    throw new Error(`enter the key of the edge${keys.length ? `: ${keys.join(", ")}` : ""}`);
  }

  /** The edit that a button of the edge form stands for on a multigraph, whose edges change one by one.
   * "Set" makes the edge what the form shows; what it has already is no part of the edit. */
  function parallelEdit(form, which, u, v) {
    const edges = staged().edges(u, v);
    const isNew = which === "add";
    // The number for an edge without a key is settled now: the list shows what will be committed.
    const key = isNew && field(form, "key").value === "" ? freeKey(edges) : parallelKey(form, "key", u, v);
    if (which === "remove") return { op: "remove_parallel_edge", u, v, key };
    const weight = parseWeight(field(form, "weight").value);
    const attrs = attrsInput(field(form, "attrs").value);
    if (isNew) return { op: "add_parallel_edge", u, v, key, weight, attrs };
    const edge = edges.get(key);
    if (!edge) throw new Error(noEdge({ u, v, key }));
    const edit = changeOf({ u, v, key }, edge, { weight, attrs: attrs ?? edge.attrs });
    if (!edit) throw new Error("there is nothing to set: the edge has this weight and these attributes");
    return edit;
  }

  function setupForms() {
    // Every form is there to change the graph, so its use counts before a field is read. A form without a
    // name that it needs is never sent: the browser stops it, and says "invalid" to the field alone.
    for (const form of document.querySelectorAll("form")) {
      for (const type of ["input", "invalid", "submit"]) form.addEventListener(type, touch, true);
    }
    for (const input of document.querySelectorAll("input[data-exact]")) keepLineBreaks(input);
    for (const name of ["weight", "attrs"]) live[name] = liveField(field($("form-edge"), name));
    for (const name of ["u", "v", "key"]) field($("form-edge"), name).addEventListener("input", renderEdgeForm);
    const formError = (e) => setStatus(describe(e), true);
    const button = (event) => event.submitter?.name;
    $("form-node").addEventListener("submit", (event) => {
      event.preventDefault();
      const f = event.target;
      try {
        const id = textOf(f, "node", "ID");
        if (button(event) === "remove") stage({ op: "remove_node", id });
        else stage({ op: "add_node", id, attrs: attrsInput(field(f, "attrs").value) });
      } catch (e) { formError(e); }
    });
    $("form-edge").addEventListener("submit", (event) => {
      event.preventDefault();
      const f = event.target;
      try {
        const [u, v] = [textOf(f, "u", "From"), textOf(f, "v", "To")];
        const which = button(event);
        if (head().multigraph) stage(parallelEdit(f, which, u, v));
        else if (which === "remove") stage({ op: "remove_edge", u, v });
        else stage({ op: which === "set" ? "set_weight" : "add_edge", u, v, weight: parseWeight(field(f, "weight").value) });
        if (which !== "remove") resetEdgeForm();
      } catch (e) { formError(e); }
    });
    for (const radio of $("form-attr").querySelectorAll('input[name="kind"]')) radio.addEventListener("change", () => setAttrKind(radio.value));
    $("form-attr").addEventListener("submit", (event) => {
      event.preventDefault();
      const f = event.target;
      try {
        const edge = field(f, "kind").value === "edge";
        const [id, u, v] = edge ? [undefined, textOf(f, "u", "From"), textOf(f, "v", "To")] : [textOf(f, "node", "Node ID")];
        if (edge ? !u || !v : !id) throw new Error(edge ? "enter both endpoints of the edge" : "enter the node ID");
        const key = textOf(f, "key", "Key");
        const remove = button(event) === "remove";
        const value = remove ? undefined : jsonInput(field(f, "value").value, "Value");
        if (!remove && value === undefined) throw new Error("enter a JSON value, for example \"blue\" or 3");
        if (edge && head().multigraph) {
          const names = { u, v, key: parallelKey(f, "parallel", u, v), attr: key };
          stage(remove ? { op: "remove_parallel_edge_attr", ...names } : { op: "set_parallel_edge_attr", ...names, value });
        } else if (edge) stage(remove ? { op: "remove_edge_attr", u, v, key } : { op: "set_edge_attr", u, v, key, value });
        else stage(remove ? { op: "remove_node_attr", id, key } : { op: "set_node_attr", id, key, value });
      } catch (e) { formError(e); }
    });
    $("form-commit").addEventListener("submit", (event) => {
      event.preventDefault();
      const f = event.target;
      let timestamp;
      try {
        const t = field(f, "timestamp").value.trim();
        timestamp = t ? parseInteger(t, "the timestamp") : undefined;
      } catch (e) { formError(e); return; }
      const { pending } = S;
      const input = field(f, "message");
      const message = input.value;
      page.act("Committing", () => commitPending(pending, message || `${pending.length} edit(s)`, timestamp, () => {
        if (input.value === message) input.value = "";
      }));
    });
    field($("form-commit"), "discard").addEventListener("click", () => setPending([]));
  }

  return { fill, unfill, staged, stage, misfits, renderPending, renderEdgeForm, resetEdgeForm, setAttrKind, nextNodeId, setupForms };
}
