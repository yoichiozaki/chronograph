// Ontology Studio: the application logic, without any DOM access, so that tests/wasm/ontology_studio.mjs
// runs it under Node.js against the real WebAssembly module. Every number the page shows comes
// from an engine response held here (or from timing an engine call).
//
// The studio keeps one lineage of RDF snapshots, the curated knowledge graph: the clinic's
// ontology, then the case reports, then the registry's ontology integrated through an alignment,
// then the curators' commits on branches. Three incremental indexes follow every version with
// `index_at`: an OWL 2 RL reasoner, a SHACL validator and a standing query that lists the
// alignment's correspondences.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { ChronographError, Float64, float } from "../../playground/chronograph.js";
import { formatValue, parseJson } from "../../playground/values.js";

export const RDF = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
export const RDFS = "http://www.w3.org/2000/01/rdf-schema#";
export const OWL = "http://www.w3.org/2002/07/owl#";
export const SKOS = "http://www.w3.org/2004/02/skos/core#";
export const SH = "http://www.w3.org/ns/shacl#";
export const ATTR = "https://yoichiozaki.github.io/chronograph/attr#";
export const TYPE = `${RDF}type`;
export const SUBCLASS = `${RDFS}subClassOf`;
export const LABEL = `${RDFS}label`;
export const PREF_LABEL = `${SKOS}prefLabel`;
export const EQUIVALENT_CLASS = `${OWL}equivalentClass`;
export const EQUIVALENT_PROPERTY = `${OWL}equivalentProperty`;
export const CASE = "http://cases.example/ns#";
const XSD_STRING = "http://www.w3.org/2001/XMLSchema#string";
const SYNONYMS = new Set([`${SKOS}altLabel`, "http://www.geneontology.org/formats/oboInOwl#hasExactSynonym"]);

/** The standing query that lists the alignment a version holds: every equivalence from a clinic
 * entity to a registry entity, with the provenance its annotation records. */
export const ALIGNMENT_QUERY = `MATCH (a)-[r]->(b)
WHERE id(a) STARTS WITH $clinic AND id(b) STARTS WITH $registry
  AND (r[$eqc] IS NOT NULL OR r[$eqp] IS NOT NULL)
RETURN id(a) AS source, id(b) AS target,
  CASE WHEN r[$eqc] IS NOT NULL THEN 'class' ELSE 'property' END AS kind,
  coalesce(r[$eqc], r[$eqp]).attrs.confidence AS confidence,
  coalesce(r[$eqc], r[$eqp]).attrs.matcher AS matcher,
  coalesce(r[$eqc], r[$eqp]).attrs.provenance AS provenance
ORDER BY source, target`;

/** Counts the triples of a snapshot that holds RDF: every parallel edge is one triple. */
export const TRIPLE_COUNT = "MATCH ()-[r]->() RETURN sum(size(keys(r))) AS triples";

/** Count what a snapshot says about its triples: the statements about where one comes from, and the
 * triples that are marked as inferred, each once per graph. Such a statement is made by a reifier of
 * the triple in the same graph; the same property of anything else is a triple like any other. The
 * snapshot keeps some of them as attributes of the triple's edge and the rest as triples, and SPARQL
 * sees both as the exported text has them. */
const everyGraph = (pattern) => `{ ${pattern} } UNION { GRAPH ?graph { ${pattern} } }`;
export const ANNOTATION_COUNTS = {
  provenance: `SELECT (COUNT(*) AS ?n) { ${everyGraph(`?r <${ATTR}provenance> ?from FILTER EXISTS { ?r <${RDF}reifies> ?triple }`)} }`,
  marked: `SELECT (COUNT(*) AS ?n) { SELECT DISTINCT ?graph ?triple { ${everyGraph(`?r <${ATTR}inferred> true ; <${RDF}reifies> ?triple`)} } }`,
};

const clock = () => globalThis.performance.now();

/** Runs `fn` and returns `[result, milliseconds]`. */
export function timed(fn, now = clock) {
  const t0 = now();
  const result = fn();
  return [result, now() - t0];
}

const plain = (x) => (x instanceof Float64 ? x.value : typeof x === "bigint" ? Number(x) : x);

/** A number from an attribute value: a number, a Float64, or an RDF value object
 * (`{"@value": "0.75", "@type": ...}`, as a non-canonical literal comes back). */
export function numeric(x) {
  const v = plain(x);
  if (v !== null && typeof v === "object" && "@value" in v) return Number(v["@value"]);
  return Number(v);
}

// ---------------------------------------------------------------- terms

const ESCAPES = new Map([["t", "\t"], ["b", "\b"], ["n", "\n"], ["r", "\r"], ["f", "\f"], ['"', '"'], ["'", "'"], ["\\", "\\"]]);

/** The character whose code is written in `count` hexadecimal digits, or undefined: a text can have
 * anything after `\u`, and half of a surrogate pair is no character. */
function character(digits, count) {
  const code = digits.length === count && /^[0-9A-Fa-f]+$/.test(digits) ? Number.parseInt(digits, 16) : Infinity;
  return code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff) ? undefined : String.fromCodePoint(code);
}

/** Decodes a literal node ID (canonical N-Triples: `"text"`, `"text"@lang`, `"text"@lang--dir`,
 * `"text"^^<datatype>`) into `{value, language, direction, datatype}`, or null for anything else: IRIs,
 * blank nodes, triple terms, and texts of a query that only begin like a literal. Never throws. */
export function parseLiteral(id) {
  if (typeof id !== "string" || !id.startsWith('"')) return null;
  let value = "";
  let i = 1;
  for (; id[i] !== '"'; i++) {
    if (i >= id.length || id[i] === "\n" || id[i] === "\r") return null;
    if (id[i] !== "\\") {
      value += id[i];
      continue;
    }
    const letter = id[++i];
    const digits = letter === "u" ? 4 : letter === "U" ? 8 : 0;
    const char = digits ? character(id.slice(i + 1, i + 1 + digits), digits) : ESCAPES.get(letter);
    if (char === undefined) return null;
    value += char;
    i += digits;
  }
  const rest = id.slice(i + 1);
  if (rest === "") return { value, language: null, direction: null, datatype: XSD_STRING };
  const [, datatype] = /^\^\^<([^\0- <>"{}|^`\\]+)>$/.exec(rest) ?? [];
  if (datatype) return { value, language: null, direction: null, datatype };
  const [, language, direction = null] = /^@([A-Za-z]+(?:-[A-Za-z0-9]+)*)(?:--(ltr|rtl))?$/.exec(rest) ?? [];
  return language ? { value, language, direction, datatype: `${RDF}${direction ? "dirLangString" : "langString"}` } : null;
}

/** What tells a literal from others with the same text, as RDF writes it: `@en`, `@ar--rtl`,
 * `^^xsd:date`; nothing for a string. */
export function literalTag({ language, direction, datatype }, prefixes) {
  if (language) return `@${language}${direction ? `--${direction}` : ""}`;
  return datatype === XSD_STRING ? "" : `^^${curie(datatype, prefixes)}`;
}

/** A value of an answer in full: an RDF term as in N-Triples (`UNDEF` where SPARQL binds none),
 * anything else as JSON with every digit. */
export function exactText(value, rdf = false) {
  if (!rdf || typeof value === "boolean") return formatValue(value);
  if (value === null) return "UNDEF";
  return /^(?:"|_:|<<)/.test(value) ? value : `<${value}>`;
}

/** A compact name for an IRI (`clinic:Lung`; the longest matching namespace wins), the IRI in
 * angle brackets otherwise; literals, blank nodes and triple terms are returned unchanged. */
export function curie(iri, prefixes) {
  if (typeof iri !== "string" || iri.startsWith('"') || iri.startsWith("_:") || iri.startsWith("<<")) return iri;
  let best = null;
  for (const [prefix, ns] of Object.entries(prefixes)) {
    if (iri.startsWith(ns) && /^[A-Za-z0-9_-]*$/.test(iri.slice(ns.length)) && (!best || ns.length > best[1].length)) {
      best = [prefix, ns];
    }
  }
  return best ? `${best[0]}:${iri.slice(best[1].length)}` : `<${iri}>`;
}

/** Labels, synonyms and asserted superclasses of the named classes in a snapshot's content. */
export function vocabulary(content) {
  const labels = new Map();
  const synonyms = new Map();
  const parents = new Map();
  const classes = new Set();
  const properties = new Set();
  for (const e of content.parallel ?? []) {
    if (e.key === TYPE && e.v === `${OWL}Class`) classes.add(e.u);
    else if (e.key === TYPE && e.v === `${OWL}ObjectProperty`) properties.add(e.u);
    else if (e.key === LABEL || e.key === PREF_LABEL) {
      const lit = parseLiteral(e.v);
      if (lit && (!labels.has(e.u) || e.key === PREF_LABEL)) labels.set(e.u, lit.value);
    } else if (SYNONYMS.has(e.key)) {
      const lit = parseLiteral(e.v);
      if (lit) synonyms.set(e.u, [...(synonyms.get(e.u) ?? []), lit.value]);
    } else if (e.key === SUBCLASS && !e.v.startsWith("_:")) {
      parents.set(e.u, [...(parents.get(e.u) ?? []), e.v]);
    }
  }
  return { labels, synonyms, parents, classes, properties };
}

/** The case IDs of the case reports, as labels of the case IRIs. */
function caseLabels(content) {
  const labels = new Map();
  for (const e of content.parallel ?? []) {
    if (e.key === `${CASE}caseId`) {
      const lit = parseLiteral(e.v);
      if (lit) labels.set(e.u, lit.value);
    }
  }
  return labels;
}

// ---------------------------------------------------------------- query backends

function alignmentParams(m) {
  return {
    clinic: m.ontologies.clinic.namespace,
    registry: m.ontologies.registry.namespace,
    eqc: EQUIVALENT_CLASS,
    eqp: EQUIVALENT_PROPERTY,
  };
}

const cypherExamples = (m) => [
  { title: "The alignment with its provenance", text: ALIGNMENT_QUERY, params: alignmentParams(m) },
  {
    title: "Correspondences a curator wrote",
    text: `MATCH (a)-[r]->(b)
WHERE r[$eqc] IS NOT NULL AND r[$eqc].attrs.provenance IS NOT NULL
  AND r[$eqc].attrs.provenance <> 'aligner'
RETURN id(a) AS clinic, id(b) AS registry, r[$eqc].attrs.provenance AS curator,
  r[$eqc].attrs.confidence AS confidence
ORDER BY clinic`,
    params: { eqc: EQUIVALENT_CLASS },
  },
  {
    title: "Most frequent diagnosis codes",
    text: `MATCH (c)-[r]->(d) WHERE r[$diagnosis] IS NOT NULL
RETURN id(d) AS code, count(*) AS cases ORDER BY cases DESC, code LIMIT 10`,
    params: { diagnosis: `${CASE}diagnosis` },
  },
  {
    title: "Registry classes without a correspondence",
    text: `MATCH (x)-[t]->(k)
WHERE id(x) STARTS WITH $registry AND t[$type] IS NOT NULL AND id(k) = $class
  AND NOT EXISTS { MATCH (a)-[r]->(x) WHERE r[$eqc] IS NOT NULL }
RETURN id(x) AS registry_class ORDER BY registry_class`,
    params: { registry: m.ontologies.registry.namespace, type: TYPE, class: `${OWL}Class`, eqc: EQUIVALENT_CLASS },
  },
  {
    title: "Classes with the most direct subclasses",
    text: `MATCH (sub)-[r]->(sup) WHERE r[$sub] IS NOT NULL AND NOT id(sup) STARTS WITH '_:'
RETURN id(sup) AS class, count(*) AS subclasses ORDER BY subclasses DESC, class LIMIT 10`,
    params: { sub: SUBCLASS },
  },
];

const datalogPrefixes = (m) =>
  `@prefix rdfs: <${RDFS}> .\n@prefix owl: <${OWL}> .\n@prefix clinic: <${m.ontologies.clinic.namespace}> .\n` +
  `@prefix case: <${CASE}> .\n`;

const datalogExamples = (m) => [
  {
    title: "Diagnoses that lead to no disease or injury (compare with SHACL)",
    show: "unexplained",
    text: `${datalogPrefixes(m)}
// One step up the integrated hierarchy: a superclass, or an equivalent class of either ontology.
up(X, Y) :- triple(X, rdfs:subClassOf, Y).
up(X, Y) :- triple(X, owl:equivalentClass, Y).
up(X, Y) :- triple(Y, owl:equivalentClass, X).
reach(X, Y) :- up(X, Y).
reach(X, Z) :- reach(X, Y), up(Y, Z).
coded(C, D) :- triple(C, case:diagnosis, D).
explained(D) :- coded(_, D), reach(D, clinic:Disease).
explained(D) :- coded(_, D), reach(D, clinic:Injury).
unexplained(C, D) :- coded(C, D), !explained(D).`,
  },
  {
    title: "Cases per chapter of the clinic's classification",
    show: "chapter_cases",
    text: `${datalogPrefixes(m)}
up(X, Y) :- triple(X, rdfs:subClassOf, Y).
up(X, Y) :- triple(X, owl:equivalentClass, Y).
up(X, Y) :- triple(Y, owl:equivalentClass, X).
reach(X, Y) :- up(X, Y).
reach(X, Z) :- reach(X, Y), up(Y, Z).
chapter(Ch) :- triple(Ch, rdfs:subClassOf, clinic:Disease).
in_chapter(C, Ch) :- triple(C, case:diagnosis, D), chapter(Ch), reach(D, Ch).
chapter_cases(Ch, N) :- chapter(Ch), N = count : { in_chapter(_, Ch) }.`,
  },
];

const sparqlPrefixes = (m) =>
  `PREFIX rdf: <${RDF}>\nPREFIX rdfs: <${RDFS}>\nPREFIX owl: <${OWL}>\nPREFIX skos: <${SKOS}>\n` +
  `PREFIX clinic: <${m.ontologies.clinic.namespace}>\nPREFIX rd: <${m.ontologies.registry.namespace}>\n` +
  `PREFIX case: <${CASE}>\nPREFIX attr: <${ATTR}>\n`;

const sparqlExamples = (m) => [
  {
    title: "Diagnoses that lead to no disease or injury (a property path)",
    text: `${sparqlPrefixes(m)}
SELECT ?case ?code WHERE {
  ?case case:diagnosis ?code .
  FILTER NOT EXISTS {
    ?code (rdfs:subClassOf|owl:equivalentClass|^owl:equivalentClass)* ?root .
    VALUES ?root { clinic:Disease clinic:Injury }
  }
} ORDER BY ?case ?code`,
  },
  {
    title: "Correspondences by curator (annotations as reifier triples)",
    text: `${sparqlPrefixes(m)}
SELECT ?curator (COUNT(*) AS ?correspondences) WHERE {
  ?r rdf:reifies ?t ; attr:provenance ?curator .
} GROUP BY ?curator ORDER BY DESC(?correspondences) ?curator`,
  },
  {
    title: "Most frequent diagnosis codes",
    text: `${sparqlPrefixes(m)}
SELECT ?code (COUNT(?case) AS ?cases)
WHERE { ?case case:diagnosis ?code }
GROUP BY ?code ORDER BY DESC(?cases) ?code LIMIT 10`,
  },
  {
    title: "Update: repair malformed case IDs from the case IRIs",
    update: true,
    text: `${sparqlPrefixes(m)}
DELETE { ?case case:caseId ?id }
INSERT { ?case case:caseId ?fixed }
WHERE {
  ?case case:caseId ?id .
  FILTER(!REGEX(?id, "^C-[0-9]{4}$"))
  BIND(CONCAT("C-", SUBSTR(STR(?case), STRLEN(STR(?case)) - 3)) AS ?fixed)
}`,
  },
  {
    title: "Update: code the patients' sex with the agreed values",
    update: true,
    text: `${sparqlPrefixes(m)}
DELETE { ?p case:sex ?s }
INSERT { ?p case:sex ?coded }
WHERE {
  ?p case:sex ?s .
  FILTER(?s NOT IN ("female", "male", "unknown"))
  BIND(IF(UCASE(?s) = "F", "female", IF(UCASE(?s) = "M", "male", "unknown")) AS ?coded)
}`,
  },
];

/** What canonical N-Triples escapes in a literal, and the characters among these that have a letter. */
const ESCAPED = /[\0-\x1f"\\\x7f\ufffe\uffff]/g;
const LETTERS = new Map([...ESCAPES].filter(([letter]) => letter !== "'").map(([letter, c]) => [c, `\\${letter}`]));

/** The node ID of an RDF term of the SPARQL 1.1 Query Results JSON Format, so that every view
 * shows SPARQL results like the others (a literal's node ID is its canonical N-Triples form). */
export function termOfBinding(b) {
  if (!b) return null;
  if (b.type === "uri") return b.value;
  if (b.type === "bnode") return `_:${b.value}`;
  if (b.type === "triple") {
    const { subject, predicate, object } = b.value;
    const term = (t) => {
      const id = termOfBinding(t);
      return t.type === "uri" ? `<${id}>` : id;
    };
    return `<<( ${term(subject)} ${term(predicate)} ${term(object)} )>>`;
  }
  const text = b.value.replace(ESCAPED, (c) => LETTERS.get(c) ?? `\\u${c.charCodeAt(0).toString(16).toUpperCase().padStart(4, "0")}`);
  if (b["xml:lang"]) return `"${text}"@${b["xml:lang"]}${b["its:dir"] ? `--${b["its:dir"]}` : ""}`;
  if (b.datatype && b.datatype !== "http://www.w3.org/2001/XMLSchema#string") return `"${text}"^^<${b.datatype}>`;
  return `"${text}"`;
}

/** The parameters of a query from the text of a form, as exact as the literals of a query: integers
 * keep every digit (`JSON.parse` would round beyond 2^53), `1.0` stays a float, and a repeated name
 * is an error. No text means no parameters. */
export function parseParams(text) {
  if (!text.trim()) return {};
  let params;
  try {
    params = parseJson(text);
  } catch (e) {
    throw new Error(`the parameters are not valid JSON: ${e.message}`);
  }
  if (params === null || typeof params !== "object" || Array.isArray(params) || params instanceof Float64) {
    throw new Error('the parameters must be a JSON object, for example {"name": 1}');
  }
  return params;
}

/** Whether the engine knows operation `op` (an unknown operation is a RequestError that says so;
 * any other answer, such as a missing field, means the operation exists). */
export function engineSupports(cg, op) {
  try {
    cg.call(op, {});
    return true;
  } catch (e) {
    return !(e instanceof ChronographError && e.name === "RequestError" && e.message.includes(`unknown op "${op}"`));
  }
}

/** The query languages of the Query view. Each runs a text on a snapshot and returns
 * `{columns, rows}`; Datalog also names the relation it shows and keeps its index for
 * explanations. SPARQL is enabled when the engine has the `sparql_query` operation, and its
 * updates (`sparql_update`) commit on a branch. */
export const QUERY_BACKENDS = [
  {
    id: "cypher",
    label: "Cypher",
    available: () => true,
    examples: cypherExamples,
    run(cg, snapshot, text, params = {}) {
      // Typed: the float 1.0 is no integer, and both would be the number 1 of JavaScript.
      return cg.call("query", { snapshot, query: text, params, typed: true });
    },
  },
  {
    id: "datalog",
    label: "Datalog",
    available: () => true,
    examples: datalogExamples,
    run(cg, snapshot, text, params = {}, show = null) {
      const index = cg.call("index", { snapshot, kind: "datalog", program: text, policy: "dynamic" });
      const names = Object.keys(index.relations).sort();
      const relation = show && names.includes(show) ? show : names.at(-1);
      let facts = [];
      try {
        if (relation !== undefined) ({ facts } = cg.call("index_read", { index: index.index, relation }));
      } catch (e) {
        cg.release([], [index.index]);
        throw e;
      }
      const width = facts[0]?.length ?? 0;
      return {
        columns: Array.from({ length: width }, (_, i) => `${relation}[${i}]`),
        rows: facts,
        relation,
        relations: index.relations,
        index: index.index,
        stats: index.stats,
      };
    },
  },
  {
    id: "sparql",
    label: "SPARQL",
    rdf: true, // its answers are RDF terms, as node IDs
    available: (cg) => engineSupports(cg, "sparql_query"),
    unavailable: "This build of the engine has no sparql_query operation.",
    examples: sparqlExamples,
    run(cg, snapshot, text, params = {}) {
      const out = cg.call("sparql_query", { snapshot, query: text, params });
      if (typeof out.boolean === "boolean") return { columns: ["ASK"], rows: [[out.boolean]] };
      if (Array.isArray(out.triples)) return { columns: ["subject", "predicate", "object"], rows: out.triples };
      const vars = out.head?.vars ?? [];
      // A solution has no member for a variable that it leaves unbound, but every object inherits a
      // few, and a query can call its variables `constructor` or `toString`.
      const value = (solution, name) => (Object.hasOwn(solution, name) ? termOfBinding(solution[name]) : null);
      return { columns: vars, rows: (out.results?.bindings ?? []).map((solution) => vars.map((name) => value(solution, name))) };
    },
    update(cg, parent, text, message) {
      return cg.call("sparql_update", { parent, update: text, message });
    },
  },
];

// ---------------------------------------------------------------- the studio

export const MAIN = "main";
/** The page shows this many rows of an answer. */
export const SHOWN = 500;

/** A correspondence as the engine takes it (`ontology_evaluate`, `ontology_repair`). */
function correspondence(row) {
  return {
    source: row.source,
    target: row.target,
    relation: "=",
    kind: row.kind ?? "class",
    confidence: numeric(row.confidence ?? 1),
    matcher: row.matcher ?? "manual",
  };
}

const keyOf = (c) => `${c.source} ${c.target}`;
const axiom = (c) => (c.kind === "property" ? EQUIVALENT_PROPERTY : EQUIVALENT_CLASS);

export class Studio {
  /** `bundle` is the manifest (`bundle.json`) plus `texts`, the four documents by name. */
  constructor(cg, bundle, { now = clock } = {}) {
    this.cg = cg;
    this.bundle = bundle;
    this.m = bundle.manifest;
    this.now = now;
    this.prefixes = { ...this.m.prefixes, attr: ATTR };
    this.timings = [];
    this.versions = new Map();
    this.order = [];
    this.branches = new Map();
    this.labels = new Map();
    this.ontologyOf = new Map();
    this.sources = {};
    this.candidates = [];
    this.reference = this.m.reference.map((r) => ({ ...r, confidence: 1, matcher: "reference" }));
    this.referenceKeys = new Set(this.reference.map(keyOf));
    /** The answer on display in the Query view (`ask`). */
    this.result = null;
    /** The watched query, and the last one if it ended with an error. */
    this.watch = null;
    this.stopped = null;
    this.rules = null;
  }

  /** Reads the bundle with `readText(name)`: a fetch in the browser, a file read in Node. */
  static async readBundle(readText) {
    const manifest = JSON.parse(await readText("bundle.json"));
    const texts = {};
    for (const [name, file] of Object.entries(manifest.files)) texts[name] = await readText(file);
    return { manifest, texts };
  }

  time(step, fn) {
    const [result, ms] = timed(fn, this.now);
    this.timings.push({ step, ms });
    return [result, ms];
  }

  /** The steps of the initial pipeline, for a page that updates its progress between them. */
  steps() {
    return [
      ["load", "Loading the ontologies, the case reports and the shapes", () => this.load()],
      ["align", "Aligning the two ontologies", () => this.align()],
      ["integrate", "Integrating the registry and reasoning", () => this.integrate()],
    ];
  }

  /** Runs the whole initial pipeline. */
  run() {
    for (const [, , step] of this.steps()) step();
    return this;
  }

  load() {
    const { cg } = this;
    const t = this.bundle.texts;
    this.time("load", () => {
      const clinic = cg.call("rdf_parse", { data: t.clinic, format: "turtle", message: "Load the clinic's classification" });
      const registry = cg.call("rdf_parse", { data: t.registry, format: "turtle", message: "Registry of disorders" });
      const shapes = cg.call("rdf_parse", { data: t.shapes, format: "turtle", message: "Case report shapes" });
      this.empty = cg.call("rdf_parse", { data: "", format: "turtle", message: "empty" });
      const cases = cg.call("rdf_commit", {
        parent: clinic.snapshot,
        data: `${t.clinic}\n${t.cases}`,
        format: "turtle",
        message: "Load the case reports",
      });
      this.sources = { clinic, registry, shapes, cases };
    });
    for (const name of ["clinic", "registry"]) {
      const vocab = vocabulary(cg.content(this.sources[name].snapshot));
      for (const [iri, label] of vocab.labels) this.labels.set(iri, label);
      for (const iri of [...vocab.classes, ...vocab.properties]) this.ontologyOf.set(iri, name);
      this.sources[`${name}Vocabulary`] = vocab;
    }
    for (const [iri, label] of caseLabels(cg.content(this.sources.cases.snapshot))) this.labels.set(iri, label);
    // The curated lineage starts at the clinic's ontology: the indexes are built there once and
    // then follow every version with index_at.
    const root = this.draft(this.sources.clinic, { branch: MAIN, kind: "load" });
    [root.reasoner, root.timing.reasoner] = this.time("reason (clinic)", () =>
      cg.call("index", { snapshot: root.snapshot, kind: "reasoner", policy: "dynamic" }),
    );
    [root.validator, root.timing.validator] = this.time("validate (clinic)", () =>
      cg.call("index", { snapshot: root.snapshot, kind: "shacl", shapes: this.sources.shapes.snapshot, policy: "dynamic" }),
    );
    [root.alignment, root.timing.alignment] = timed(
      () =>
        cg.call("index", {
          snapshot: root.snapshot,
          kind: "standing_query",
          query: ALIGNMENT_QUERY,
          params: alignmentParams(this.m),
          policy: "dynamic",
        }),
      this.now,
    );
    this.measure(root);
    this.install(root);
    this.adopt(this.sources.cases, root, { kind: "load" });
    return this;
  }

  /** Aligns the two source ontologies (the candidates the Alignment view offers) and scores them
   * against the reference alignment. */
  align(options = {}) {
    const [found] = this.time("align", () =>
      this.cg.call("ontology_align", { a: this.sources.clinic.snapshot, b: this.sources.registry.snapshot, ...options }),
    );
    this.candidates = found;
    this.alignOptions = options;
    this.candidateEvaluation = this.cg.call("ontology_evaluate", { found, reference: this.reference });
    return found;
  }

  /** Integrates the registry into the version with the case reports through every candidate,
   * without repairing: the reasoner then shows what the alignment makes incoherent. */
  integrate() {
    const parent = this.head(MAIN);
    const [summary] = this.time("integrate", () =>
      this.cg.call("ontology_integrate", {
        a: parent.snapshot,
        b: this.sources.registry.snapshot,
        alignment: this.candidates,
        repair: false,
        provenance: "aligner",
        message: `Integrate the registry through ${this.candidates.length} correspondences`,
      }),
    );
    this.integration = summary;
    const rec = this.adopt(summary, parent, { kind: "integrate" });
    this.timings.push({ step: "reason (integrated)", ms: rec.timing.reasoner });
    this.timings.push({ step: "validate (integrated)", ms: rec.timing.validator });
    return rec;
  }

  // ------------------------------------------------------------ versions and branches

  /** The record of a version, before the studio knows it. */
  draft(summary, extra) {
    return { ...summary, branch: MAIN, parentVersion: summary.parent, timing: {}, ...extra };
  }

  /** Makes a finished record part of the history, and the head of its branch. */
  install(rec) {
    this.versions.set(rec.version, rec);
    this.order.push(rec.version);
    this.branches.set(rec.branch, rec.version);
    return rec;
  }

  /** Moves the three indexes to a new version (a child of `parent`) and records it. If one of them
   * cannot follow, nothing is recorded: the version is released with what was made for it, and
   * the branch, the history and the watched query stay where they were. */
  adopt(summary, parent, extra = {}) {
    const { cg } = this;
    const rec = this.draft(summary, { branch: parent.branch, ...extra });
    const made = [];
    try {
      for (const name of ["reasoner", "validator", "alignment"]) {
        [rec[name], rec.timing[name]] = timed(() => cg.call("index_at", { index: parent[name].index, snapshot: rec.snapshot }), this.now);
        made.push(rec[name].index);
      }
      rec.feed = cg.call("standing_changes", { index: parent.alignment.index, other: rec.alignment.index });
      this.measure(rec);
    } catch (e) {
      cg.release([rec.snapshot], made);
      throw e;
    }
    this.install(rec);
    if (this.watch?.branch === rec.branch) this.follow(rec);
    return rec;
  }

  measure(rec) {
    rec.triples = numeric(this.cg.query(rec.snapshot, TRIPLE_COUNT).rows[0]?.[0] ?? 0);
  }

  head(branch = MAIN) {
    return this.versions.get(this.branches.get(branch));
  }

  record(version) {
    return this.versions.get(version);
  }

  /** Starts branch `name` at `version` (the head of main by default). */
  branch(name, version = this.branches.get(MAIN)) {
    if (this.branches.has(name)) throw new Error(`branch ${name} exists`);
    if (!this.versions.has(version)) throw new Error(`unknown version ${version}`);
    this.branches.set(name, version);
    return this.versions.get(version);
  }

  /** Commits `edits` on the head of `branch` and moves the indexes along. */
  commit(branch, edits, message, extra = {}) {
    const parent = this.head(branch);
    const summary = this.cg.call("commit", { parent: parent.snapshot, edits, message });
    return this.adopt(summary, parent, { branch, kind: "curation", ...extra });
  }

  // ------------------------------------------------------------ the alignment

  /** The correspondences a version holds: the rows of its standing query. */
  alignmentOf(version) {
    const rec = this.record(version);
    const { columns, rows } = this.cg.call("index_read", { index: rec.alignment.index });
    return rows.map((row) => Object.fromEntries(columns.map((c, i) => [c, plain(row[i])])));
  }

  /** Precision, recall and F1 of a version's alignment against the reference. */
  evaluate(version) {
    const found = this.alignmentOf(version).map(correspondence);
    return this.cg.call("ontology_evaluate", { found, reference: this.reference });
  }

  inReference(c) {
    return this.referenceKeys.has(keyOf(c));
  }

  /** The candidates with their state in `version` (`held`: the correspondence's row when the
   * version holds its axiom), whether the reference has them, and the reference pairs that
   * neither the aligner nor a curator found. */
  candidateTable(version) {
    const held = new Map(this.alignmentOf(version).map((r) => [keyOf(r), r]));
    const seen = new Set();
    const rows = this.candidates.map((c) => {
      seen.add(keyOf(c));
      return { ...c, origin: "aligner", reference: this.inReference(c), held: held.get(keyOf(c)) ?? null };
    });
    for (const r of held.values()) {
      if (seen.has(keyOf(r))) continue;
      seen.add(keyOf(r));
      rows.push({ ...correspondence(r), origin: r.provenance ?? "curator", reference: this.inReference(r), held: r });
    }
    for (const r of this.reference) {
      if (seen.has(keyOf(r))) continue;
      rows.push({ ...r, confidence: null, matcher: null, origin: "missed", reference: true, held: null });
    }
    return rows;
  }

  /** The parallel edge `key` from `u` to `v` at the head of `branch`, `{ weight, attrs }` with the types of
   * its values, or null. */
  edge(branch, u, v, key) {
    const query = "MATCH (a)-[r]->(b) WHERE id(a) = $u AND id(b) = $v RETURN r[$key]";
    const { rows } = this.cg.call("query", { snapshot: this.head(branch).snapshot, query, params: { u, v, key }, typed: true });
    return rows[0]?.[0] ?? null;
  }

  /** The edit that writes correspondence `c` as an axiom on `branch`, with `curator`'s provenance. What else
   * the branch says about the axiom stays. */
  correspondenceEdit(c, curator, branch) {
    const held = this.edge(branch, c.source, c.target, axiom(c));
    const attrs = {
      ...held?.attrs,
      confidence: float(numeric(c.confidence ?? 1)),
      matcher: curator === "aligner" ? c.matcher : "curator",
      provenance: curator,
    };
    return { op: held ? "set_parallel_edge" : "add_parallel_edge", u: c.source, v: c.target, key: axiom(c), weight: 1, attrs };
  }

  /** Whoever decides on a row of `candidateTable` has seen what a version says about the correspondence, and
   * the decision is a commit on the head of `branch`. If the head says something else, somebody has
   * decided in the meantime: an error, so that nobody undoes that unseen. */
  decidable(c, branch) {
    if (c.held === undefined) return;
    const rec = this.head(branch);
    const now = this.alignmentOf(rec.version).find((r) => keyOf(r) === keyOf(c)) ?? null;
    if (formatValue(now) === formatValue(c.held)) return;
    throw new Error(`${branch} has changed ${this.name(c.source)} = ${this.name(c.target)} since the version on display: look at its head ${rec.version} and decide there`);
  }

  /** Accepts a correspondence on `branch`: writes its axiom with the curator's provenance. */
  accept(c, branch = MAIN, curator = "curator", confidence = 1) {
    this.decidable(c, branch);
    const edit = this.correspondenceEdit({ ...c, confidence }, curator, branch);
    return this.commit(branch, [edit], `Accept ${this.name(c.source)} = ${this.name(c.target)}`, { curator });
  }

  /** Rejects a correspondence on `branch`: removes its axiom. */
  reject(c, branch = MAIN, curator = "curator") {
    this.decidable(c, branch);
    const edit = { op: "remove_parallel_edge", u: c.source, v: c.target, key: axiom(c) };
    return this.commit(branch, [edit], `Reject ${this.name(c.source)} = ${this.name(c.target)}`, { curator });
  }

  // ------------------------------------------------------------ reasoning

  reasoning(version) {
    const rec = this.record(version);
    const read = (query) => this.cg.call("index_read", { index: rec.reasoner.index, query });
    return {
      summary: rec.reasoner,
      ms: rec.timing.reasoner,
      unsatisfiable: read("unsatisfiable").classes,
      inconsistencies: read("inconsistencies").inconsistencies,
    };
  }

  explainClass(version, iri) {
    return this.cg.call("explain", { index: this.record(version).reasoner.index, class: iri });
  }

  explainInconsistency(version, inconsistency) {
    return this.cg.call("explain", { index: this.record(version).reasoner.index, inconsistency });
  }

  /** Builds a fresh reasoner on `version` and compares it with the one that followed the history. */
  checkReasoner(version) {
    const rec = this.record(version);
    const [fresh, ms] = timed(
      () => this.cg.call("index", { snapshot: rec.snapshot, kind: "reasoner", policy: "dynamic" }),
      this.now,
    );
    const read = (index, query) => JSON.stringify(this.cg.call("index_read", { index, query }));
    const counts = ["facts", "triples", "inferred", "classes", "unsatisfiable", "inconsistencies"];
    try {
      const equal =
        counts.every((k) => fresh[k] === rec.reasoner[k]) &&
        ["triples", "unsatisfiable", "inconsistencies"].every((q) => read(fresh.index, q) === read(rec.reasoner.index, q));
      return { equal, fresh, freshMs: ms, incremental: rec.reasoner, incrementalMs: rec.timing.reasoner };
    } finally {
      this.cg.release([], [fresh.index]);
    }
  }

  /** The OWL 2 RL rules with their tables and notes, by name. */
  ruleTable() {
    this.rules ??= new Map(this.cg.call("ontology_rules", { profile: "owl-rl" }).map((r) => [r.name, r]));
    return this.rules;
  }

  // ------------------------------------------------------------ repair

  /** The repair of the alignment a version holds, computed on that version's ontologies: the
   * correspondences' axioms are taken out on a scratch commit (never recorded), and the engine
   * reasons over the rest with each correspondence read as its axiom. */
  computeRepair(version, method = "auto") {
    const rec = this.record(version);
    const alignment = this.alignmentOf(version).map(correspondence);
    const edits = alignment.map((c) => ({ op: "remove_parallel_edge", u: c.source, v: c.target, key: axiom(c) }));
    const scratch = this.cg.call("commit", { parent: rec.snapshot, edits, message: "scratch", digest: false });
    try {
      const [result, ms] = timed(
        () => this.cg.call("ontology_repair", { a: scratch.snapshot, b: this.empty.snapshot, alignment, method }),
        this.now,
      );
      this.timings.push({ step: "repair", ms });
      return { ...result, ms, version };
    } finally {
      this.cg.release([scratch.snapshot]);
    }
  }

  /** Commits a repair's removals on `branch`, whose head must be the version that the repair was computed
   * for: in another one the removals can be needless, or undo what a curator wrote since. */
  applyRepair(repair, branch = MAIN) {
    const head = this.head(branch);
    if (head.version !== repair.version) throw new Error(`the repair is one of version ${repair.version}, and ${branch} is at ${head.version}: compute the repair of that version`);
    const edits = repair.removed.map(({ index }) => {
      const c = repair.alignment[index];
      return { op: "remove_parallel_edge", u: c.source, v: c.target, key: axiom(c) };
    });
    const what = repair.removed.length === 1 ? "1 correspondence" : `${repair.removed.length} correspondences`;
    return this.commit(branch, edits, `Repair: remove ${what} (${repair.method})`, { kind: "repair" });
  }

  // ------------------------------------------------------------ validation

  validation(version) {
    const rec = this.record(version);
    const report = this.cg.call("index_read", { index: rec.validator.index });
    const count = (s) => report.results.filter((r) => r.severity === `${SH}${s}`).length;
    return {
      summary: rec.validator,
      ms: rec.timing.validator,
      conforms: report.conforms,
      results: report.results,
      violations: count("Violation"),
      warnings: count("Warning"),
      infos: count("Info"),
    };
  }

  /** The validation report graph of a version, as Turtle. */
  reportTurtle(version) {
    const report = this.cg.call("shacl_report", { index: this.record(version).validator.index });
    try {
      return this.cg.call("rdf_serialize", { snapshot: report.snapshot, format: "turtle", prefixes: this.prefixes }).data;
    } finally {
      this.cg.release([report.snapshot]);
    }
  }

  // ------------------------------------------------------------ curators and merges

  /** Turns a scenario step (triples to remove and to add, correspondences to accept) into edits
   * on the head of `branch`. */
  stepEdits(step, branch) {
    const head = this.head(branch);
    const edits = [];
    for (const [s, p, o] of step.remove ?? []) edits.push({ op: "remove_parallel_edge", u: s, v: o, key: p });
    const known = new Set(this.cg.content(head.snapshot).nodes.map((n) => n.id));
    for (const [s, p, o] of step.add ?? []) {
      for (const n of [s, o]) {
        if (known.has(n)) continue;
        edits.push({ op: "add_node", id: n });
        known.add(n);
      }
      edits.push({ op: "add_parallel_edge", u: s, v: o, key: p, weight: 1 });
    }
    for (const c of step.accept ?? []) edits.push(this.correspondenceEdit(c, c.curator, branch));
    return edits;
  }

  /** Commits step `index` of a curator's scenario on their branch (started at main's head). */
  applyStep(curator, index) {
    const step = this.m.scenario[curator][index];
    const starts = !this.branches.has(curator);
    if (starts) this.branch(curator);
    try {
      return this.commit(curator, this.stepEdits(step, curator), `${curator}: ${step.message}`, {
        curator,
        scenario: { curator, index },
      });
    } catch (e) {
      if (starts) this.branches.delete(curator);
      throw e;
    }
  }

  /** The steps of a curator's scenario not committed yet. */
  pendingSteps(curator) {
    const done = new Set(
      [...this.versions.values()].filter((r) => r.scenario?.curator === curator).map((r) => r.scenario.index),
    );
    return this.m.scenario[curator].map((step, index) => ({ ...step, index })).filter((s) => !done.has(s.index));
  }

  /** Three-way merge of `from`'s head into `into`'s head, the versions `theirs` and `ours`: the new version
   * as `record`, or the `conflicts` between these two. They are no conflicts of the branches: `resolve`
   * takes them as long as both are where they were. */
  merge(into, from, message = `Merge ${from} into ${into}`) {
    const ours = this.head(into);
    const theirs = this.head(from);
    const tried = { into, from, ours, theirs };
    let summary;
    try {
      summary = this.cg.merge(ours.snapshot, theirs.snapshot, message);
    } catch (e) {
      if (e instanceof ChronographError && e.name === "MergeConflictError") return { ...tried, conflicts: e.details.conflicts };
      throw e;
    }
    const record = this.adopt(summary, ours, { branch: into, kind: "merge", mergeOf: [ours.version, theirs.version] });
    return { ...tried, record };
  }

  /** The branches that have moved on since a merge of them was tried. */
  movedSince({ into, from, ours, theirs }) {
    return [[into, ours], [from, theirs]].filter(([branch, { version }]) => this.branches.get(branch) !== version).map(([branch]) => branch);
  }

  /** Whether a conflict can be resolved by choosing a side: one about a triple can, one about a term that
   * a side has given up and the other one uses cannot. */
  static canChoose({ kind, edge, key }) {
    return kind === "attribute" && Array.isArray(edge) && typeof key === "string";
  }


  /** Resolves the conflicts of a merge (what `merge` returned) with a choice for each, whose side is kept:
   * `"ours"` or `"theirs"`. One commit on each side that gives way sets the elements to the other side's
   * values, then the merge runs again. Those values are what the two versions held when the merge was
   * tried, and somebody has chosen between them. A branch that has moved on can hold more, which the
   * commit would remove unseen, so that is an error, and nothing is written. */
  resolve(merge, choices) {
    const { into, from, ours, theirs, conflicts } = merge;
    const moved = this.movedSince(merge).map((branch) => `${branch} is at version ${this.branches.get(branch)}`);
    if (moved.length) throw new Error(`${moved.join(" and ")} now, and these are conflicts of ${ours.version} and ${theirs.version}: merge again to see what is in conflict`);
    if (choices.length !== conflicts.length || !choices.every((side) => side === "ours" || side === "theirs")) throw new Error("every conflict needs a choice, ours or theirs");
    const stuck = conflicts.find((c) => !Studio.canChoose(c));
    if (stuck) throw new Error(`this cannot be resolved by choosing a side: ${stuck.message}`);
    const kept = (side) => conflicts.filter((_, i) => choices[i] === side);
    /** Sets the elements to the values of `side` on the branch that gives way; null stands for absent. */
    const edits = (side, branch) => kept(side).map(({ edge: [u, v], key, [side]: value }) => {
      if (value === null) return { op: "remove_parallel_edge", u, v, key };
      const op = this.edge(branch, u, v, key) === null ? "add_parallel_edge" : "set_parallel_edge";
      return { op, u, v, key, weight: value.weight, attrs: value.attrs };
    });
    const describe = (side) => kept(side).map((c) => this.describeConflict(c)).join("; ");
    if (kept("ours").length) this.commit(from, edits("ours", from), `Resolve: keep ${into}'s ${describe("ours")}`, { kind: "resolve" });
    if (kept("theirs").length) this.commit(into, edits("theirs", into), `Resolve: take ${from}'s ${describe("theirs")}`, { kind: "resolve" });
    return this.merge(into, from);
  }

  describeConflict(c) {
    if (Array.isArray(c.edge) && typeof c.key === "string") {
      return `${this.name(c.edge[0])} ${curie(c.key, this.prefixes)} ${this.name(c.edge[1])}`;
    }
    return c.message;
  }

  /** The commits `revert` undoes on the head of `branch`: those of its history and those that
   * merges brought into it, found by following the recorded parents and merged versions as the
   * engine follows its parent links and merge records. */
  undoable(branch = MAIN) {
    const found = new Set();
    const pending = [this.branches.get(branch)];
    while (pending.length) {
      const rec = this.versions.get(pending.pop());
      if (!rec || found.has(rec.version)) continue;
      found.add(rec.version);
      pending.push(rec.parentVersion);
      if (rec.mergeOf) pending.push(rec.mergeOf[1]);
    }
    return found;
  }

  /** Undoes the commit `version` on the head of `branch` with `revert`: a new commit that applies
   * the inverse of the commit's own change with the three-way rule. The commit is in the
   * branch's history or came in through a merge (`undoable`). */
  undo(version, branch = MAIN) {
    const target = this.record(version);
    if (!target) throw new Error(`unknown version ${version}`);
    const head = this.head(branch);
    const summary = this.cg.call("revert", { snapshot: head.snapshot, version, message: `Undo: ${target.message}` });
    return this.adopt(summary, head, { branch, kind: "undo", undoes: version });
  }

  // ------------------------------------------------------------ queries

  backends() {
    return QUERY_BACKENDS.map((b) => ({ ...b, enabled: b.available(this.cg), examples: b.examples(this.m) }));
  }

  query(backendId, version, text, params = {}, show = null) {
    const backend = QUERY_BACKENDS.find((b) => b.id === backendId);
    if (!backend) throw new Error(`unknown query language ${backendId}`);
    const rec = this.record(version);
    const [result, ms] = timed(() => backend.run(this.cg, rec.snapshot, text, params, show), this.now);
    return { ...result, ms };
  }

  /** Runs a query for the page and keeps its answer as `result`, with the RDF literals among the rows
   * that the page shows. A Datalog answer comes with an index, which `explainFact` reads: it lives
   * until another answer, or none, takes its place. A query that fails leaves the last answer as it
   * is. */
  ask(backendId, version, ...query) {
    const result = this.query(backendId, version, ...query);
    this.forget();
    const rdf = Boolean(QUERY_BACKENDS.find((b) => b.id === backendId).rdf);
    this.result = { ...result, version, backend: backendId, rdf, literals: new Set() };
    this.result.literals = this.literalsIn(result.rows.slice(0, SHOWN), this.record(version).snapshot, rdf);
    return this.result;
  }

  /** The strings among the values of `rows` that are RDF literals. A string of Cypher or Datalog can be
   * any text, also one in quotes: it is a literal if the version has that node. */
  literalsIn(rows, snapshot, rdf = false) {
    let quoted = [...new Set(rows.flat().filter((x) => typeof x === "string" && x.startsWith('"')))];
    if (!rdf && quoted.length) quoted = this.cg.query(snapshot, "MATCH (n) WHERE id(n) IN $ids RETURN id(n)", { ids: quoted }).rows.flat();
    return new Set(quoted.filter((id) => parseLiteral(id) !== null));
  }

  /** Lets go of the answer that `ask` kept. */
  forget() {
    if (this.result?.index !== undefined) this.cg.release([], [this.result.index]);
    this.result = null;
  }

  /** Applies an update request (SPARQL Update) to the head of `branch` as one commit: the new
   * version with the request's `operations`, `deleted` and `inserted` quads. Nothing changes when
   * the request fails. */
  update(backendId, branch, text, message = "SPARQL update") {
    const backend = QUERY_BACKENDS.find((b) => b.id === backendId);
    if (!backend?.update) throw new Error(`${backendId} has no updates here`);
    const parent = this.head(branch);
    const [summary, ms] = timed(() => backend.update(this.cg, parent.snapshot, text, message), this.now);
    const rec = this.adopt(summary, parent, { branch, kind: "update" });
    rec.update = { operations: summary.operations, deleted: summary.deleted, inserted: summary.inserted, ms };
    return rec;
  }

  /** Explains a fact of a Datalog result, with the index that came with it. */
  explainFact(result, fact) {
    return this.cg.call("explain", { index: result.index, relation: result.relation, fact });
  }

  /** Watches a Cypher query: a standing query on the head of `branch` that every later commit on
   * the branch moves with index_at, recording the rows each commit adds and removes. It takes the
   * place of the query watched before. */
  startWatch(branch, text, params = {}) {
    const head = this.head(branch);
    const index = this.cg.call("index", { snapshot: head.snapshot, kind: "standing_query", query: text, params, policy: "dynamic" });
    this.stopWatch();
    this.watch = { branch, text, params, index, version: head.version, feed: [] };
    return this.watch;
  }

  /** Moves the watched query to a version just recorded on its branch. The query can fail on the new
   * data, by a division by zero, for example. A reader must not keep others from writing, so the
   * version stays, the watch ends, and `stopped` keeps what it saw, where it ended and why. */
  follow(rec) {
    const w = this.watch;
    let moved = null;
    let ms;
    let changes;
    try {
      [moved, ms] = timed(() => this.cg.call("index_at", { index: w.index.index, snapshot: rec.snapshot }), this.now);
      changes = this.cg.call("standing_changes", { index: w.index.index, other: moved.index });
    } catch (error) {
      if (moved) this.cg.release([], [moved.index]);
      this.stopWatch();
      this.stopped = { ...w, at: rec.version, error };
      return;
    }
    // The watch has moved, and nothing that is only for the display can end it now: rows whose literals
    // cannot be told are shown as text.
    let literals = [];
    try {
      // A row that is gone may name a node that is gone too.
      literals = [...this.literalsIn(changes.added, rec.snapshot), ...this.literalsIn(changes.removed, this.record(w.version).snapshot)];
    } catch {}
    w.feed.push({ version: rec.version, message: rec.message, mode: moved.mode, stats: moved.stats, ms, ...changes, literals: new Set(literals) });
    this.cg.release([], [w.index.index]);
    w.index = moved;
    w.version = rec.version;
  }

  stopWatch() {
    if (this.watch) this.cg.release([], [this.watch.index.index]);
    this.watch = null;
    this.stopped = null;
  }

  // ------------------------------------------------------------ export

  /** A version as RDF text, optionally with the reasoner's entailments, marked `attr:inferred`. The
   * counts are those of the graph that is written, whatever the format calls things: its `triples`,
   * the annotations that tell the `provenance` of one, and the triples `marked` as inferred. */
  exportText(version, format = "turtle", inferred = false) {
    const rec = this.record(version);
    let made = null;
    try {
      const [data, ms] = timed(() => {
        if (inferred) made = this.cg.call("ontology_materialize", { index: rec.reasoner.index, message: "materialize" });
        return this.cg.call("rdf_serialize", { snapshot: (made ?? rec).snapshot, format, prefixes: this.prefixes }).data;
      }, this.now);
      const triples = made ? numeric(this.cg.query(made.snapshot, TRIPLE_COUNT).rows[0][0]) : rec.triples;
      const count = (query) => Number(this.cg.call("sparql_query", { snapshot: (made ?? rec).snapshot, query }).results.bindings[0].n.value);
      return { data, ms, triples, provenance: count(ANNOTATION_COUNTS.provenance), marked: count(ANNOTATION_COUNTS.marked), format, inferred };
    } finally {
      if (made) this.cg.release([made.snapshot]);
    }
  }

  // ------------------------------------------------------------ history

  /** Every version in creation order with its metrics. */
  timeline() {
    return this.order.map((v) => {
      const rec = this.record(v);
      const validation = this.validation(v);
      return {
        version: v,
        branch: rec.branch,
        message: rec.message,
        kind: rec.kind,
        parent: rec.parentVersion,
        depth: rec.depth,
        triples: rec.triples,
        correspondences: rec.alignment.rows,
        added: rec.feed ? rec.feed.added.length : rec.alignment.rows,
        removed: rec.feed ? rec.feed.removed.length : 0,
        unsatisfiable: rec.reasoner.unsatisfiable,
        inconsistencies: rec.reasoner.inconsistencies,
        violations: validation.violations,
        warnings: validation.warnings,
        reasoner: { mode: rec.reasoner.mode, reason: rec.reasoner.stats.reason, ms: rec.timing.reasoner },
        validator: { mode: rec.validator.mode, reason: rec.validator.stats.reason, ms: rec.timing.validator },
        alignment: { mode: rec.alignment.mode, reason: rec.alignment.stats.reason, ms: rec.timing.alignment },
      };
    });
  }

  /** The triple-level difference between two versions: every triple added or removed, and every
   * triple whose annotations changed. */
  diff(oldVersion, newVersion) {
    const d = this.cg.diff(this.record(oldVersion).snapshot, this.record(newVersion).snapshot);
    return d.edge_attr_changes.map(([u, v, key, before, after]) => ({
      kind: before === null ? "added" : after === null ? "removed" : "annotated",
      triple: [u, key, v],
      before: before?.attrs ?? null,
      after: after?.attrs ?? null,
    }));
  }

  // ------------------------------------------------------------ names

  /** Figures of a source ontology: its triples (counted by a query) and its vocabulary. */
  sourceStats(name) {
    const vocab = this.sources[`${name}Vocabulary`];
    const triples = numeric(this.cg.query(this.sources[name].snapshot, TRIPLE_COUNT).rows[0][0]);
    const synonyms = [...vocab.synonyms.values()].reduce((n, xs) => n + xs.length, 0);
    const unlabeled = [...vocab.classes].filter((c) => !vocab.labels.has(c)).sort();
    return { triples, classes: vocab.classes.size, properties: vocab.properties.size, synonyms, unlabeled, vocab };
  }

  /** The case reports by source and the patients, counted by queries on the version that loaded them. */
  caseStats() {
    const s = this.sources.cases.snapshot;
    const typed = (cls) =>
      numeric(
        this.cg.query(s, "MATCH (x)-[r]->(t) WHERE r[$type] IS NOT NULL AND id(t) = $cls RETURN count(*)", { type: TYPE, cls })
          .rows[0][0],
      );
    const bySource = this.cg.query(s, "MATCH (c)-[r]->(s) WHERE r[$p] IS NOT NULL RETURN s, count(*) ORDER BY s", {
      p: `${CASE}source`,
    }).rows;
    return {
      cases: typed(`${CASE}Case`),
      patients: typed(`${CASE}Patient`),
      bySource: bySource.map(([source, n]) => [parseLiteral(source)?.value ?? source, numeric(n)]),
      triples: this.record(this.sources.cases.version).triples,
    };
  }

  /** The shapes of the shapes graph: each node shape with its targets and property shapes. */
  shapeStats() {
    const parallel = this.cg.content(this.sources.shapes.snapshot).parallel;
    const shapes = new Map();
    for (const e of parallel) {
      if (e.key === TYPE && e.v === `${SH}NodeShape`) shapes.set(e.u, { shape: e.u, targets: [], properties: 0, severity: null });
    }
    for (const e of parallel) {
      const s = shapes.get(e.u);
      if (!s) continue;
      if (e.key === `${SH}targetClass`) s.targets.push(e.v);
      else if (e.key === `${SH}property`) s.properties += 1;
      else if (e.key === `${SH}severity`) s.severity = e.v;
    }
    return [...shapes.values()].sort((a, b) => (a.shape < b.shape ? -1 : 1));
  }

  /** A display name: the label of a class or a case, else the literal's text or the compact IRI. */
  name(id) {
    if (this.labels.has(id)) return this.labels.get(id);
    const lit = parseLiteral(id);
    if (lit) return lit.value;
    return curie(id, this.prefixes);
  }

  /** "Clinic" or "Registry" for an entity of a source ontology, else null. */
  ontologyName(iri) {
    const which = this.ontologyOf.get(iri);
    return which ? this.m.ontologies[which].short : null;
  }
}
