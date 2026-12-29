import { $, describe, h, setStatus } from "./dom.js";
import { StoppedError } from "./engine.js";

/** The formats of a file, the first one for a version as it is and the others for RDF. */
const FORMATS = [
  { name: "snapshot", title: "Snapshot (.cgs)", extensions: ["cgs"], type: "application/octet-stream" },
  { name: "turtle", title: "Turtle (.ttl)", extensions: ["ttl"], type: "text/turtle" },
  { name: "trig", title: "TriG (.trig)", extensions: ["trig"], type: "application/trig" },
  { name: "ntriples", title: "N-Triples (.nt)", extensions: ["nt"], type: "application/n-triples" },
  { name: "nquads", title: "N-Quads (.nq)", extensions: ["nq"], type: "application/n-quads" },
  { name: "rdfxml", title: "RDF/XML (.rdf)", extensions: ["rdf", "owl", "xml"], type: "application/rdf+xml" },
  { name: "jsonld", title: "JSON-LD (.jsonld)", extensions: ["jsonld"], type: "application/ld+json" },
];

/** The text of an RDF document: UTF-8, and RDF/XML also UTF-16 with a byte order mark (docs/rdf.md). */
function decodeText(bytes, format) {
  const mark = format === "rdfxml" && { "254,255": "utf-16be", "255,254": "utf-16le" }[bytes.subarray(0, 2).join()];
  const encoding = mark || "utf-8";
  try {
    return new TextDecoder(encoding, { fatal: true }).decode(bytes);
  } catch {
    if (mark) throw new Error("the document is not valid UTF-16");
    // The first replacement character that is not in the file itself is where it goes wrong.
    const encoder = new TextEncoder();
    const text = new TextDecoder(encoding, { ignoreBOM: true }).decode(bytes);
    let offset = 0;
    let from = 0;
    let at = text.indexOf("\ufffd");
    for (; ; at = text.indexOf("\ufffd", from)) {
      offset += encoder.encode(text.slice(from, at)).length;
      if (bytes.subarray(offset, offset + 3).join() !== "239,191,189") break;
      offset += 3;
      from = at + 1;
    }
    const lines = text.slice(0, at).replace(/^\ufeff/, "").split(/\r\n|\r|\n/);
    throw new Error(`the document is not valid UTF-8 at line ${lines.length}, column ${[...lines.at(-1)].length + 1} (offset ${offset})`);
  }
}

function toBase64(bytes) {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

/** What a reader of RDF has left out of a document, if anything. */
function omissions({ dropped, dropped_count: count }) {
  if (!count) return "";
  const listed = dropped.slice(0, 5);
  const more = count - listed.length;
  return [
    `\n${count} ${count === 1 ? "part of the document says" : "parts of the document say"} nothing in RDF and ${count === 1 ? "was" : "were"} left out:`,
    ...listed.map((d) => `  • line ${d.line}, column ${d.column}: ${d.reason}${d.value ? ` (${d.value.length > 80 ? `${d.value.slice(0, 80)}…` : d.value})` : ""}`),
    ...(more ? [`  • and ${more} more`] : []),
  ].join("\n");
}

/** Opening and saving files. */
export function createFiles(page) {
  const { viewed, edgeCount } = page;

  async function download({ name, title, extensions: [extension], type }) {
    const rec = viewed();
    const rdf = name !== "snapshot";
    let bytes;
    if (rdf) {
      try {
        bytes = new TextEncoder().encode((await page.engine.call("rdf_serialize", { snapshot: rec.snapshot, format: name })).data);
      } catch (e) {
        if (e instanceof StoppedError) throw e;
        return setStatus(`v${rec.version} cannot be saved as ${title}. ${describe(e)}`, true);
      }
    } else bytes = Uint8Array.from(atob((await page.engine.call("to_bytes", { snapshot: rec.snapshot })).data), (c) => c.charCodeAt(0));
    const url = URL.createObjectURL(new Blob([bytes], { type }));
    const a = h("a", { href: url, download: `chronograph-v${rec.version.replace(":", "-")}.${extension}` });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    setStatus(`Downloaded ${bytes.length} bytes (${rdf ? title : "snapshot format, readable by the Rust and Python bindings"}).`);
  }

  /** Opens a file in place of the current graph: RDF by its extension, or else a snapshot (see `open` of
   * session.js for what happens when the user goes on meanwhile). */
  async function importFile(file) {
    if (page.refuses(`Opening ${file.name}`)) return;
    const request = { changed: false };
    page.opening = request;
    setStatus(`Reading ${file.name}…`);
    let bytes;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch (e) {
      if (page.opening !== request) return;
      page.opening = null;
      return setStatus(`Cannot read ${file.name}: ${e.name}: ${e.message}. The previous graph is unchanged.`, true);
    }
    const extension = file.name.toLowerCase().split(".").at(-1);
    const format = FORMATS.slice(1).find((f) => f.extensions.includes(extension))?.name;
    await page.open(`Opening ${file.name}`, request, async (bench) => {
      const summary = format
        ? await page.engine.call("rdf_parse", { data: decodeText(bytes, format), format, message: file.name, dropped: "collect" })
        : await page.engine.call("from_bytes", { data: toBase64(bytes) });
      const { dropped, dropped_count, ...version } = summary;
      const rec = bench.remember({ ...version, message: version.message || file.name });
      bench.branchAt("main", rec.version);
      return { rec, left: omissions(summary) };
    }, {
      loaded: ({ rec, left }) => `Opened ${file.name}: ${rec.nodes} nodes, ${edgeCount(rec)} (content digest ${rec.digest.slice(0, 12)}…).${left}`,
      failed: (e) => `Cannot open ${file.name}: ${describe(e)}. The previous graph is unchanged.`,
      outdated: `${file.name} was not opened, because you went on with this graph while it was being read. Open it again to replace this graph.`,
    });
  }

  function setupFiles() {
    $("save-format").replaceChildren(...FORMATS.map((f) => h("option", { value: f.name }, f.title)));
    $("export").addEventListener("click", () => {
      const format = FORMATS.find((f) => f.name === $("save-format").value);
      page.act(`Saving as ${format.title}`, () => download(format));
    });
    $("import").addEventListener("change", (event) => { const f = event.target.files?.[0]; if (f) importFile(f); event.target.value = ""; });
  }

  return { setupFiles };
}
