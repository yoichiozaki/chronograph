import { $, describe, h, setStatus } from "./dom.js";

/** Opening and saving files. */
export function createFiles(page) {
  const { S, viewed, remember, content, edgeCount } = page;

  function download() {
    const rec = viewed();
    const { data } = page.engine.call("to_bytes", { snapshot: rec.snapshot });
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    const url = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
    const a = h("a", { href: url, download: `chronograph-v${rec.version.replace(":", "-")}.cgs` });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    setStatus(`Downloaded ${bytes.length} bytes (snapshot format, readable by the Rust and Python bindings).`);
  }

  /** Opens a snapshot file in place of the current graph. Reading takes time, in which the user can
   * ask for another graph or go on with this one: the last request wins, and nobody's work is
   * replaced by a file that they have stopped waiting for. */
  async function importFile(file) {
    const request = { changed: false };
    page.opening = request;
    setStatus(`Reading ${file.name}…`);
    let bytes;
    let failure;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch (e) {
      failure = e;
    }
    if (page.opening !== request) return;
    page.opening = null;
    if (failure) return setStatus(`Cannot read ${file.name}: ${failure.name}: ${failure.message}. The previous graph is unchanged.`, true);
    if (request.changed) return setStatus(`${file.name} was not opened, because you went on with this graph while it was being read. Open it again to replace this graph.`, true);
    try {
      let binary = "";
      for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
      const summary = page.engine.call("from_bytes", { data: btoa(binary) });
      const rec = page.replaceSession(() => {
        const opened = remember({ ...summary, message: summary.message || file.name });
        S.branches.set("main", opened.version);
        return opened;
      });
      setStatus(`Opened ${file.name}: ${rec.nodes} nodes, ${edgeCount(rec)} (content digest ${rec.digest.slice(0, 12)}…).`);
    } catch (e) {
      setStatus(`Cannot open ${file.name}: ${describe(e)}. The previous graph is unchanged.`, true);
    }
  }

  function setupFiles() {
    $("export").addEventListener("click", download);
    $("import").addEventListener("change", (event) => { const f = event.target.files?.[0]; if (f) importFile(f); event.target.value = ""; });
  }

  return { setupFiles };
}
