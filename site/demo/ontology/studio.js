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
/** The properties that give a resource its name on the page, the best one first. */
const NAMED_BY = [PREF_LABEL, LABEL, `${CASE}caseId`];
const XSD = "http://www.w3.org/2001/XMLSchema#";
const XSD_STRING = `${XSD}string`;
const REIFIES = `${RDF}reifies`;
const SYNONYMS = new Set([`${SKOS}altLabel`, "http://www.geneontology.org/formats/oboInOwl#hasExactSynonym"]);

/** The standing query that lists the alignment a version holds: a row for every axiom that makes a clinic
 * entity equivalent to a registry entity, as classes or as properties, with what its annotation says and how
 * many statements it makes. */
export const ALIGNMENT_QUERY = `MATCH (a)-[r]->(b)
WHERE id(a) STARTS WITH $clinic AND id(b) STARTS WITH $registry
// An edge holds one annotation of its triple. A second one, for example, is in triples: SPARQL sees both.
UNWIND [['class', r[$eqc]], ['property', r[$eqp]]] AS axiom
WITH id(a) AS source, id(b) AS target, axiom[0] AS kind, axiom[1] AS edge
WHERE edge IS NOT NULL
RETURN source, target, kind, edge.attrs.confidence AS confidence,
  edge.attrs.matcher AS matcher, edge.attrs.provenance AS provenance, size(keys(edge.attrs)) AS statements
ORDER BY source, target, kind`;

/** Counts the triples that a snapshot keeps: every parallel edge is one. The annotation that an edge holds
 * is part of its triple here, as it is for the indexes, the history and the differences of versions. */
export const TRIPLE_COUNT = "MATCH ()-[r]->() RETURN sum(size(keys(r))) AS triples";

/** Count what the text of a snapshot says, in all of its graphs: its `triples`, the statements about the
 * `provenance` of a triple, and the triples that are `marked` as inferred, each once per graph. In a text an
 * annotation is triples of its own, those of a reifier, and SPARQL sees a snapshot just so, whatever keeps
 * them there. For the last two, only what reifies a triple in the same graph counts: `rdf:reifies` can lead
 * to anything, and anything can have the same properties. */
const everyGraph = (pattern) => `{ ${pattern} } UNION { GRAPH ?graph { ${pattern} } }`;
const REIFIER = `?r <${REIFIES}> ?triple FILTER(isTRIPLE(?triple))`;
export const TEXT_COUNTS = {
  triples: `SELECT (COUNT(*) AS ?n) { ${everyGraph("?s ?p ?o")} }`,
  provenance: `SELECT (COUNT(*) AS ?n) { ${everyGraph(`?r <${ATTR}provenance> ?from FILTER EXISTS { ${REIFIER} }`)} }`,
  marked: `SELECT (COUNT(*) AS ?n) { SELECT DISTINCT ?graph ?triple { ${everyGraph(`?r <${ATTR}inferred> true . ${REIFIER}`)} } }`,
};

/** The formats of an export: their names, the ending of a file and its media type. */
export const FORMATS = [
  { id: "turtle", name: "Turtle", ending: "ttl", type: "text/turtle" },
  { id: "trig", name: "TriG", ending: "trig", type: "application/trig" },
  { id: "ntriples", name: "N-Triples", ending: "nt", type: "application/n-triples" },
  { id: "nquads", name: "N-Quads", ending: "nq", type: "application/n-quads" },
  { id: "rdfxml", name: "RDF/XML", ending: "rdf", type: "application/rdf+xml" },
  { id: "jsonld", name: "JSON-LD", ending: "jsonld", type: "application/ld+json" },
];

const clock = () => globalThis.performance.now();

// Structured clone keeps shared references, Maps, Sets and BigInts, but not the
// prototype that distinguishes a Float64 from a map with a field called "value".
export function pack(message) {
  const floats = [];
  const seen = new Set();
  function visit(x) {
    if (!x || typeof x !== "object" || seen.has(x)) return;
    seen.add(x);
    if (x instanceof Float64) floats.push(x);
    else if (x instanceof Map || x instanceof Set) x.forEach(visit);
    else for (const value of Object.values(x)) visit(value);
  }
  visit(message);
  return { message, floats };
}

export function unpack({ message, floats }) {
  for (const value of floats) Object.setPrototypeOf(value, Float64.prototype);
  return message;
}

/** Runs `fn` and returns `[result, milliseconds]`. */
export function timed(fn, now = clock) {
  const t0 = now();
  const result = fn();
  return [result, now() - t0];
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

/** The canonical text of an `xsd:double`: `9.0E-1`. */
function canonicalDouble(x) {
  if (!Number.isFinite(x)) return Number.isNaN(x) ? "NaN" : x > 0 ? "INF" : "-INF";
  const [digits, exponent] = (Object.is(x, -0) ? "-0e0" : x.toExponential()).split("e");
  return `${digits.includes(".") ? digits : `${digits}.0`}E${Number(exponent)}`;
}

/** The value by which an edge would hold a term in its annotation (docs/rdf.md, "The mapping"), given its
 * node ID: strings, and booleans, 64-bit integers and doubles in canonical form, are values of their own,
 * other literals are value objects. What no edge can hold, an IRI for example, is `{"@id": ...}`. So a
 * value is the same wherever a version keeps it. */
export function valueOfTerm(id) {
  const lit = parseLiteral(id);
  if (!lit) return { "@id": id };
  const { value, language, direction, datatype } = lit;
  if (language) return { ...(direction && { "@direction": direction }), "@language": language, "@value": value };
  if (datatype === XSD_STRING) return value;
  if (datatype === `${XSD}boolean` && (value === "true" || value === "false")) return value === "true";
  if (datatype === `${XSD}integer` && /^(0|-?[1-9]\d*)$/.test(value) && BigInt.asIntN(64, BigInt(value)) === BigInt(value)) return Number.isSafeInteger(Number(value)) ? Number(value) : BigInt(value);
  if (datatype === `${XSD}double`) {
    const x = { INF: Infinity, "-INF": -Infinity }[value] ?? Number(value);
    // The wrapper has objects for the floats that a plain number would turn into integers.
    if (canonicalDouble(x) === value) return Number.isInteger(x) && !Object.is(x, -0) ? float(x) : x;
  }
  return { "@type": datatype, "@value": value };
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

/** A triple `[subject, predicate, object]` of node IDs as SPARQL writes it. */
const spo = ([s, p, o]) => `${exactText(s, true)} <${p}> ${exactText(o, true)}`;

/** The node ID of a triple as a term. */
const tripleTerm = (triple) => `<<( ${spo(triple)} )>>`;

/** The predicate and the graph, `null` for the default graph, in the key of a parallel edge: `predicate graph`. */
const splitKey = (key) => (key.includes(" ") ? [key.slice(0, key.indexOf(" ")), key.slice(key.indexOf(" ") + 1)] : [key, null]);

/** Triples as the rows of `VALUES`, for the variables of `ANY`. */
const rowsOf = (triples) => `VALUES (?s ?q ?v) { ${triples.map((triple) => `(${spo(triple)})`).join(" ")} }`;
const ANY = "?s ?q ?v";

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

/** Statements `[reifier, property, value]` as an edge has them for its attributes, `[name, value]`, without the
 * triples that they are about. */
export const asAttributes = (statements) =>
  statements.filter(([, property]) => property !== REIFIES).map(([, property, value]) => [property.startsWith(ATTR) ? property.slice(ATTR.length) : property, valueOfTerm(value)]);

/** The compact names of the predicate and the graph in the key of a parallel edge. */
export function keyText(key, prefixes) {
  const [predicate, graph] = splitKey(key);
  return `${curie(predicate, prefixes)}${graph === null ? "" : ` in ${curie(graph, prefixes)}`}`;
}

/** The names of resources, by their IDs, from triples `[resource, property, literal]`. Of several names, the
 * best property counts, then the language of the page or none before others, then the order of the texts. */
function bestNames(triples) {
  const best = new Map();
  for (const [id, property, term] of triples) {
    const { value, language } = parseLiteral(term) ?? {};
    if (!value?.trim()) continue;
    const rank = [NAMED_BY.indexOf(property), !language ? 1 : /^en(-|$)/i.test(language) ? 0 : 2, term];
    const known = best.get(id)?.rank;
    const at = known ? rank.findIndex((x, i) => x !== known[i]) : 0;
    if (!known || (at >= 0 && rank[at] < known[at])) best.set(id, { value, rank });
  }
  return new Map([...best].map(([id, { value }]) => [id, value]));
}

/** Labels, synonyms and asserted superclasses of the named classes in a snapshot's content. */
export function vocabulary(content) {
  const named = [];
  const synonyms = new Map();
  const parents = new Map();
  const classes = new Set();
  const properties = new Set();
  for (const e of content.parallel ?? []) {
    if (e.key === TYPE && e.v === `${OWL}Class`) classes.add(e.u);
    else if (e.key === TYPE && e.v === `${OWL}ObjectProperty`) properties.add(e.u);
    else if (e.key === LABEL || e.key === PREF_LABEL) named.push([e.u, e.key, e.v]);
    else if (SYNONYMS.has(e.key)) {
      const lit = parseLiteral(e.v);
      if (lit) synonyms.set(e.u, [...(synonyms.get(e.u) ?? []), lit.value]);
    } else if (e.key === SUBCLASS && !e.v.startsWith("_:")) {
      parents.set(e.u, [...(parents.get(e.u) ?? []), e.v]);
    }
  }
  return { labels: bestNames(named), synonyms, parents, classes, properties };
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
  { title: "The alignment with the annotations that its edges hold", text: ALIGNMENT_QUERY, params: alignmentParams(m) },
  {
    title: "Correspondences a curator wrote",
    text: `MATCH (a)-[r]->(b)
WHERE id(a) STARTS WITH $clinic AND id(b) STARTS WITH $registry
UNWIND $axioms AS axiom
WITH id(a) AS clinic, id(b) AS registry, axiom, r[axiom] AS edge
WHERE edge IS NOT NULL
// The edge holds one annotation. Others are triples of reifiers, which lead to the triple as a term.
OPTIONAL MATCH (reifier)-[about]->(triple)
WHERE id(triple) = '<<( <' + clinic + '> <' + axiom + '> <' + registry + '> )>>'
  AND about[$reifies] IS NOT NULL
OPTIONAL MATCH (reifier)-[named]->(who) WHERE named[$provenance] IS NOT NULL
OPTIONAL MATCH (reifier)-[rated]->(number) WHERE rated[$confidence] IS NOT NULL
// An edge holds a text as it is, and a triple leads to a term, in which it has quotes.
UNWIND [[edge.attrs.provenance, edge.attrs.confidence, 'aligner'],
        [id(who), id(number), '"aligner"']] AS said
WITH DISTINCT clinic, registry, said[0] AS curator, said[1] AS confidence, axiom, said[2] AS aligner
WHERE curator <> aligner
RETURN clinic, registry, curator, confidence, axiom
ORDER BY clinic, registry, axiom, curator`,
    params: {
      clinic: m.ontologies.clinic.namespace,
      registry: m.ontologies.registry.namespace,
      axioms: [EQUIVALENT_CLASS, EQUIVALENT_PROPERTY],
      reifies: REIFIES,
      provenance: `${ATTR}provenance`,
      confidence: `${ATTR}confidence`,
    },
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
coded(C, D) :- triple(C, case:diagnosis, D).
// No step is needed from a diagnosis to itself, as in the shapes: it can be Disease.
reach(D, D) :- coded(_, D).
reach(X, Y) :- up(X, Y).
reach(X, Z) :- reach(X, Y), up(Y, Z).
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
// A diagnosis can be a chapter itself.
reach(D, D) :- triple(_, case:diagnosis, D).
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
    title: "Correspondences by curator (what reifiers say about their triples)",
    text: `${sparqlPrefixes(m)}
SELECT ?curator (COUNT(*) AS ?correspondences) WHERE {
  # An axiom counts once for everybody who is named for it, in however many annotations.
  SELECT DISTINCT ?curator ?clinic ?equivalent ?registry WHERE {
    VALUES ?equivalent { owl:equivalentClass owl:equivalentProperty }
    ?clinic ?equivalent ?registry .
    FILTER(STRSTARTS(STR(?clinic), STR(clinic:)) && isIRI(?registry) && STRSTARTS(STR(?registry), STR(rd:)))
    ?r rdf:reifies <<( ?clinic ?equivalent ?registry )>> ; attr:provenance ?curator .
  }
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
  if (b.datatype && b.datatype !== XSD_STRING) return `"${text}"^^<${b.datatype}>`;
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

/** Parameters for SPARQL, where each value is an RDF term. A string is the node ID of one; integers,
 * floats and booleans become an `xsd:integer`, `xsd:double` and `xsd:boolean`. */
function rdfParams(params) {
  const typed = (text, datatype) => `"${text}"^^<${XSD}${datatype}>`;
  const term = (name, x) => {
    if (typeof x === "string") return x;
    if (typeof x === "boolean") return typed(x, "boolean");
    if (typeof x === "bigint" || (Number.isInteger(x) && !Object.is(x, -0))) return typed(BigInt(x), "integer");
    if (typeof x === "number" || x instanceof Float64) return typed(canonicalDouble(Number(x)), "double");
    throw new Error(`the parameter ${name} is ${x === null ? "null" : Array.isArray(x) ? "a list" : "an object"}, which is no RDF term: use a string with a node ID, a number or a boolean`);
  };
  return Object.fromEntries(Object.entries(params).map(([name, x]) => [name, term(name, x)]));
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
      const out = cg.call("sparql_query", { snapshot, query: text, params: rdfParams(params) });
      if (typeof out.boolean === "boolean") return { columns: ["ASK"], rows: [[out.boolean]] };
      if (Array.isArray(out.triples)) return { columns: ["subject", "predicate", "object"], rows: out.triples };
      const vars = out.head?.vars ?? [];
      // A solution has no member for a variable that it leaves unbound, but every object inherits a
      // few, and a query can call its variables `constructor` or `toString`.
      const value = (solution, name) => (Object.hasOwn(solution, name) ? termOfBinding(solution[name]) : null);
      return { columns: vars, rows: (out.results?.bindings ?? []).map((solution) => vars.map((name) => value(solution, name))) };
    },
    update(cg, parent, text, message, params = {}) {
      return cg.call("sparql_update", { parent, update: text, message, params: rdfParams(params) });
    },
  },
];

// ---------------------------------------------------------------- the studio

export const MAIN = "main";
/** The page shows this many rows of an answer. */
export const SHOWN = 500;

/** A row of `alignmentOf` as the engine takes it (`ontology_evaluate`, `ontology_repair`): what it is about,
 * and its weight. An axiom that nobody has given a confidence from 0 to 1 counts as certain. */
const correspondence = ({ source, target, kind, sure }) => ({ source, target, relation: "=", kind, confidence: sure ?? 1 });

/** What a correspondence is: two entities can be equivalent as classes and, by another axiom, as
 * properties. */
const keyOf = (c) => `${c.kind} ${c.source} ${c.target}`;
const axiom = (c) => (c.kind === "property" ? EQUIVALENT_PROPERTY : EQUIVALENT_CLASS);
const tripleOf = (c) => [c.source, axiom(c), c.target];
const edgeOf = (c) => ({ edge: [c.source, c.target], key: axiom(c) });
/** What the studio reads of the annotations of a correspondence, and writes with a curator's. */
const SAID = ["confidence", "matcher", "provenance"];
const WORD = SAID.map((name) => `<${ATTR}${name}>`);

/** SPARQL for a pattern in a graph, `null` for the default graph. */
const inGraph = (graph, pattern) => (graph === null ? pattern : `GRAPH ${exactText(graph, true)} { ${pattern} }`);

/** A pattern for triple terms with others in them, `levels` one within the other: their subjects are `?m1`, `?m2`
 * and so on, and the object of the last one is `?n`. */
const nested = (levels, i = 1) => `<<( ?m${i} ?y${i} ${i < levels ? nested(levels, i + 1) : "?n"} )>>`;

/** A group of SPARQL that finds the own reifiers `?r` of the triples `?s ?q ?v` that `where` binds, in a graph of a
 * version in which triple terms are `levels` deep: blank nodes that are about one of them there and nothing else,
 * and that nothing mentions. What they say is the annotation of the triple, whether its edge can hold it
 * (docs/rdf.md, "The mapping") or not, and goes with it. A reifier with a name, or one that is about other triples
 * too, stands for itself. */
const ownReifiers = (where, levels, graph = null) => {
  const about = (triple) => inGraph(graph, `?r <${REIFIES}> ${triple}`);
  const elsewhere = graph === null ? "GRAPH ?graph { ?r ?x ?y }" : `{ ?r ?x ?y } UNION { GRAPH ?graph { ?r ?x ?y } FILTER(?graph != ${exactText(graph, true)}) }`;
  // Both ends of every triple that is a term, or in one: they are looked through once, and not for every reifier.
  const ends = (level) => `{ ${everyGraph(`?a ?b ${nested(level)}`)} VALUES ?end { 0 1 } BIND(IF(?end = 0, ?m${level}, ?n) AS ?r) }`;
  const inTerms = Array.from({ length: levels }, (_, i) => ends(i + 1)).join(" UNION ");
  return `{ SELECT DISTINCT ?r { ${where} ${about(`<<( ${ANY} )>>`)}
    FILTER(isBlank(?r) && NOT EXISTS { ${about("?t")} FILTER(!sameTerm(?t, <<( ${ANY} )>>)) } && NOT EXISTS { ${elsewhere} } && NOT EXISTS { ${everyGraph("?a ?b ?r")} })
    MINUS { ${inTerms} } } }`;
};

/** The operations of SPARQL that delete triples, as far as a version has them, with their own annotations. */
const removing = (triples, levels) => [`DELETE { ?r ?p ?o } WHERE { ${ownReifiers(`${rowsOf(triples)} ${ANY} .`, levels)} ?r ?p ?o }`, `DELETE DATA { ${triples.map(spo).join(" . ")} }`];

/** For merges and undos: what two sides have done with triples counts, and a term comes and goes with its
 * triples. For the engine a node is there until somebody removes it, unless it is told so. */
const OF_TRIPLES = { implied_nodes: true };
/** The indexes that follow every version. */
const INDEXES = ["reasoner", "validator", "alignment"];

export class Studio {
  /** `bundle` is the manifest (`bundle.json`) plus `texts`, the four documents by name. */
  constructor(cg, bundle, { now = clock } = {}) {
    this.cg = cg;
    this.discarded = 0;
    this.bundle = bundle;
    this.m = bundle.manifest;
    this.now = now;
    this.prefixes = { ...this.m.prefixes, attr: ATTR };
    this.timings = [];
    this.versions = new Map();
    this.order = [];
    this.branches = new Map();
    this.sources = {};
    this.candidates = [];
    this.reference = this.m.reference;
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
      this.sources[`${name}Vocabulary`] = vocabulary(cg.content(this.sources[name].snapshot));
    }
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

  /** Moves the three indexes to a new version (a child of `parent`). Its record is ready then, and no part of the
   * history yet. If one of the indexes cannot follow, the version is released with what was made for it. */
  prepare(summary, parent, extra = {}) {
    const { cg } = this;
    const rec = this.draft(summary, { branch: parent.branch, ...extra });
    try {
      for (const name of INDEXES) {
        [rec[name], rec.timing[name]] = timed(() => cg.call("index_at", { index: parent[name].index, snapshot: rec.snapshot }), this.now);
      }
      rec.feed = cg.call("standing_changes", { index: parent.alignment.index, other: rec.alignment.index });
      this.measure(rec);
    } catch (e) {
      this.discard(rec);
      throw e;
    }
    return rec;
  }

  /** Releases what was prepared for a version that will not be published. */
  discard(rec) {
    this.discarded++;
    this.cg.release([rec.snapshot], INDEXES.filter((name) => rec[name]).map((name) => rec[name].index));
  }

  /** Makes prepared versions part of the history, each as the head of its branch, and lets the watched query
   * follow. Nothing of that can fail. */
  publish(...recs) {
    for (const rec of recs) {
      this.install(rec);
      if (this.watch?.branch === rec.branch) this.follow(rec);
    }
    return recs.at(-1);
  }

  /** Makes a new version (a child of `parent`) the head of its branch, or releases it if an index cannot follow. */
  adopt(summary, parent, extra) {
    return this.publish(this.prepare(summary, parent, extra));
  }

  measure(rec) {
    rec.triples = Number(this.cg.query(rec.snapshot, TRIPLE_COUNT).rows[0]?.[0] ?? 0);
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

  /** Commits a change on the head of `branch`: triples to `remove`, with their own annotations, triples to
   * `add`, and correspondences to `accept`, with the word of their `curator`. What is so already stays as it is.
   * The change is a SPARQL update, so the version is what a reader makes of its text: a term comes with its
   * first triple and goes with its last one, an edge holds an annotation if it can and there is no other, and
   * the label of a blank node follows from what is said about it. */
  change(branch, { remove = [], add = [], accept = [] }, message, extra = {}) {
    const parent = this.head(branch);
    const adding = add.length ? [`INSERT DATA { ${add.map(spo).join(" . ")} }`] : [];
    const removed = remove.length ? removing(remove, this.nesting(parent.version)) : [];
    const operations = [...removed, ...adding, ...accept.flatMap((c) => this.accepting(c, parent.version))];
    const summary = this.cg.call("sparql_update", { parent: parent.snapshot, update: operations.join(" ;\n"), message });
    return this.adopt(summary, parent, { branch, kind: "curation", ...extra });
  }

  /** The operations of SPARQL that write correspondence `c` as an axiom of a version, with its curator's word in
   * the place of the former confidence, matcher and provenance. If one annotation had them, the word stands
   * there, beside whatever else it says. If none had them, or several, it is an annotation of its own, and one
   * that has nothing left to say goes. */
  accepting(c, version) {
    const triple = spo(tripleOf(c));
    const values = [`"${canonicalDouble(Number(c.confidence))}"^^<${XSD}double>`, ...["curator", c.curator].map((value) => termOfBinding({ type: "literal", value }))];
    const word = WORD.map((property, i) => `${property} ${values[i]}`).join(" ; ");
    const statements = `${ownReifiers(rowsOf([tripleOf(c)]), this.nesting(version))} ?r ?p ?o`;
    const isWord = `?p IN (${WORD.join(", ")})`;
    const { own } = this.about(c, version);
    const authors = new Set(own.filter(([, property]) => WORD.includes(`<${property}>`)).map(([reifier]) => reifier));
    if (authors.size === 1) return [`DELETE { ?r ?p ?o } INSERT { ?r ${word} } WHERE { ${statements} FILTER(${isWord}) }`, `INSERT DATA { ${triple} }`];
    const silent = `?p = <${REIFIES}> && NOT EXISTS { ?r ?q ?v FILTER(?q NOT IN (${[...WORD, `<${REIFIES}>`].join(", ")})) }`;
    return [`DELETE { ?r ?p ?o } WHERE { ${statements} FILTER(${isWord} || (${silent})) }`, `INSERT DATA { ${triple} {| ${word} |} }`];
  }

  // ------------------------------------------------------------ the alignment

  /** The correspondences a `version` holds, a row for every axiom, with all values that the graph gives for
   * its `confidence`, `matcher` and `provenance`, how `sure` that makes it, and how many `more` statements there
   * are about it that a row does not show (`about` has all of them). The rows of the standing query say what the
   * edge of an axiom holds: one annotation, of literals. An IRI, a second value, a second annotation or a reifier
   * with a name are triples, which are read `beside` it. */
  alignmentOf(version, beside = this.beside(version)) {
    const { columns, rows } = this.cg.call("index_read", { index: this.record(version).alignment.index });
    const held = rows.map((values) => {
      const { source, target, kind, statements, ...said } = Object.fromEntries(columns.map((c, i) => [c, values[i]]));
      const row = { source, target, kind, version };
      const others = beside.get(tripleTerm(tripleOf(row))) ?? [];
      for (const name of SAID) row[name] = said[name] === null ? [] : [said[name]];
      for (const [property, value] of others) {
        const name = SAID.find((x) => property === ATTR + x);
        if (name) row[name].push(valueOfTerm(value));
      }
      row.more = statements + others.length;
      return row;
    });
    // Of several confidences, a row shows the one that counts.
    for (const row of this.weigh(held)) row.more -= row.matcher.length + row.provenance.length + (row.sure === null ? row.confidence.length : 1);
    return held;
  }

  /** Says of rows how `sure` their correspondences are: the highest number from 0 to 1 among the confidences, or
   * null if there is none. Integers and doubles in canonical form are numbers already. What another literal is
   * worth depends on its datatype, and the engine knows that: "0.01" is no xsd:integer, 0 is no
   * xsd:positiveInteger, and a decimal just above 1 is not 1. */
  weigh(rows) {
    const term = (x) => (x?.["@type"] === undefined ? null : termOfBinding({ type: "literal", value: x["@value"], datatype: x["@type"] }));
    const terms = new Set(rows.flatMap((row) => row.confidence.map(term)).filter((id) => id !== null));
    const worth = new Map();
    if (terms.size) {
      const query = `SELECT ?x (<${XSD}double>(?x) AS ?number) { VALUES ?x { ${[...terms].join(" ")} } FILTER(isNumeric(?x) && ?x >= 0 && ?x <= 1) }`;
      const { bindings } = this.cg.call("sparql_query", { snapshot: this.empty.snapshot, query }).results;
      for (const { x, number } of bindings) worth.set(termOfBinding(x), Number(number.value));
    }
    const isNumber = (x) => typeof x === "number" || typeof x === "bigint" || x instanceof Float64;
    for (const row of rows) {
      const numbers = row.confidence.map((x) => (isNumber(x) ? Number(x) : worth.get(term(x)))).filter((x) => x >= 0 && x <= 1);
      row.sure = numbers.length ? numbers.reduce((a, b) => Math.max(a, b)) : null;
    }
    return rows;
  }

  /** What reifiers say in triples of their own about axioms of the clinic's entities, whether these hold or not:
   * lists of `[property, value]` by the terms of the axioms. */
  beside(version) {
    const query = `MATCH (r)-[e]->(t) WHERE id(t) STARTS WITH $about AND e[$reifies] IS NOT NULL
MATCH (r)-[f]->(v) UNWIND keys(f) AS property
RETURN id(t) AS triple, property, id(v) AS value ORDER BY triple, property, value`;
    const { rows } = this.cg.query(this.record(version).snapshot, query, { about: `<<( <${this.m.ontologies.clinic.namespace}`, reifies: REIFIES });
    const beside = new Map();
    for (const [triple, property, value] of rows) {
      if (property === REIFIES || splitKey(property)[1] !== null) continue; // no statement about it, or one of another graph
      if (!beside.has(triple)) beside.set(triple, []);
      beside.get(triple).push([property, value]);
    }
    return beside;
  }

  /** How many triple terms are one within the other in a version, at most; at least 1. */
  nesting(version) {
    const rec = this.record(version);
    const holds = (levels) => this.query("sparql", version, `ASK { ${everyGraph(`?a ?b ${nested(levels)}`)} }`).rows[0][0];
    if (!rec.nesting) for (rec.nesting = 1; holds(rec.nesting + 1); ) rec.nesting += 1;
    return rec.nesting;
  }

  /** Whether a version has a triple `[subject, predicate, object]` in the default graph. */
  holds(version, triple) {
    return this.query("sparql", version, `ASK { ${spo(triple)} }`).rows[0][0];
  }

  /** All that a version says about some triples, each given by the `edge` and the `key` of its parallel edge, as a
   * conflict is: whether it `holds`, its `own` annotations and what `others` say about it (see `ownReifiers`),
   * lists of `[reifier, property, value]`. SPARQL reads the annotation that an edge holds like those in triples. */
  said(version, edges) {
    const said = edges.map(() => ({ holds: false, own: [], others: [] }));
    const graphs = new Map();
    for (const [i, { edge: [u, v], key }] of edges.entries()) {
      const [predicate, graph] = splitKey(key);
      if (!graphs.has(graph)) graphs.set(graph, []);
      graphs.get(graph).push([[u, predicate, v], said[i]]);
    }
    for (const [graph, triples] of graphs) {
      const [rows, of] = [rowsOf(triples.map(([triple]) => triple)), new Map(triples.map(([triple, about]) => [tripleTerm(triple), about]))];
      const ask = (variables, pattern) => this.query("sparql", version, `SELECT ${variables} { ${pattern} } ORDER BY ${variables}`).rows;
      for (const triple of ask(ANY, `${rows} ${inGraph(graph, ANY)}`)) of.get(tripleTerm(triple)).holds = true;
      const own = new Set(ask("?r", ownReifiers(rows, this.nesting(version), graph)).flat());
      for (const [r, p, o, ...triple] of ask(`?r ?p ?o ${ANY}`, `${rows} ${inGraph(graph, `?r <${REIFIES}> <<( ${ANY} )>> ; ?p ?o`)}`)) {
        of.get(tripleTerm(triple))[own.has(r) ? "own" : "others"].push([r, p, o]);
      }
    }
    return said;
  }

  /** All that a version says about the axiom of a correspondence (see `said`): its `own` annotations go with it. */
  about(c, version) {
    return this.said(version, [edgeOf(c)])[0];
  }

  /** Precision, recall and F1 of a version's alignment against the reference. */
  evaluate(version, held = this.alignmentOf(version)) {
    const found = held.map(correspondence);
    return this.cg.call("ontology_evaluate", { found, reference: this.reference });
  }

  inReference(c) {
    return this.referenceKeys.has(keyOf(c));
  }

  /** The correspondences that the aligner proposes, those that the `version` holds (`held` is their row of
   * `alignmentOf`, else null) and those of the reference. A row says what the version says about the
   * correspondence, or if it does not hold it, what the aligner says and how much `more` the version says about
   * the axiom all the same. The aligner has `missed` what the reference has and it does not propose, whether the
   * version holds it or not. */
  candidateTable(version) {
    const beside = this.beside(version);
    const held = new Map(this.alignmentOf(version, beside).map((r) => [keyOf(r), r]));
    const proposed = this.candidates.map(({ source, target, kind, confidence, matcher }) => ({ source, target, kind, confidence: [confidence], matcher: [matcher], sure: confidence }));
    const wanted = this.reference.map(({ source, target, kind }) => ({ source, target, kind, confidence: [], matcher: [], sure: null }));
    const found = new Set(proposed.map(keyOf));
    const rows = new Map();
    for (const c of [...proposed, ...held.values(), ...wanted]) {
      const key = keyOf(c);
      if (rows.has(key)) continue;
      const [row, reference] = [held.get(key) ?? null, this.inReference(c)];
      rows.set(key, { ...c, ...(row ?? { more: beside.get(tripleTerm(tripleOf(c)))?.length ?? 0 }), version, held: row, reference, missed: reference && !found.has(key) });
    }
    return [...rows.values()];
  }

  /** The parallel edge `key` from `u` to `v` at the head of `branch`, `{ weight, attrs }` with the types of
   * its values, or null. */
  edge(branch, u, v, key) {
    const query = "MATCH (a)-[r]->(b) WHERE id(a) = $u AND id(b) = $v RETURN r[$key]";
    const { rows } = this.cg.call("query", { snapshot: this.head(branch).snapshot, query, params: { u, v, key }, typed: true });
    return rows[0]?.[0] ?? null;
  }

  /** What a version calls a correspondence. */
  title(c, version) {
    return `${this.name(c.source, version)} = ${this.name(c.target, version)}${c.kind === "property" ? " (as properties)" : ""}`;
  }

  /** Whoever decides on a row has seen a version, and the decision is a commit on the head of `branch`. It takes
   * away what is said about the correspondence, also what has no column in a table. So if the head says
   * anything else about it than that version, somebody has been there in the meantime: an error, so that
   * nobody undoes that unseen. */
  decidable(c, branch) {
    const { version } = this.head(branch);
    if (c.version === undefined || c.version === version) return;
    const [seen, now] = [c.version, version].map((v) => formatValue(this.about(c, v)));
    if (seen !== now) throw new Error(`${branch} has changed ${this.title(c, version)} since the version on display: look at its head ${version} and decide there`);
  }

  /** Accepts a correspondence on `branch`: writes its axiom with the curator's provenance. */
  accept(c, branch = MAIN, curator = "curator", confidence = 1) {
    this.decidable(c, branch);
    return this.change(branch, { accept: [{ ...c, curator, confidence }] }, `Accept ${this.title(c, this.branches.get(branch))}`, { curator });
  }

  /** Rejects a correspondence on `branch`: removes its axiom with its annotations. */
  reject(c, branch = MAIN, curator = "curator") {
    this.decidable(c, branch);
    const { version } = this.head(branch);
    if (!this.holds(version, tripleOf(c))) throw new Error(`${branch} does not hold ${this.title(c, version)}`);
    return this.change(branch, { remove: [tripleOf(c)] }, `Reject ${this.title(c, version)}`, { curator });
  }

  // ------------------------------------------------------------ reasoning

  reasoning(version) {
    const rec = this.record(version);
    const read = (query) => this.cg.call("index_read", { index: rec.reasoner.index, query });
    return {
      summary: rec.reasoner,
      ms: rec.timing.reasoner,
      unsatisfiable: read("unsatisfiable_classes").classes,
      inconsistencies: read("inconsistencies").inconsistencies,
    };
  }

  explainClass(version, iri) {
    return this.cg.call("index_explain", { index: this.record(version).reasoner.index, class: iri });
  }

  explainInconsistency(version, inconsistency) {
    return this.cg.call("index_explain", { index: this.record(version).reasoner.index, inconsistency });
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
        ["triples", "unsatisfiable_classes", "inconsistencies"].every((q) => read(fresh.index, q) === read(rec.reasoner.index, q));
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
    const held = this.alignmentOf(version);
    const edits = held.map((c) => ({ op: "remove_parallel_edge", u: c.source, v: c.target, key: axiom(c) }));
    const scratch = this.cg.call("commit", { parent: rec.snapshot, edits, message: "scratch", digest: false });
    try {
      const [result, ms] = timed(
        () => this.cg.call("ontology_repair", { a: scratch.snapshot, b: this.empty.snapshot, alignment: held.map(correspondence), method }),
        this.now,
      );
      this.timings.push({ step: "repair", ms });
      // Its numbers are those of the engine's list, which is in another order.
      const rows = new Map(held.map((c) => [keyOf(c), c]));
      const unsure = held.filter((c) => c.sure === null).length;
      return { ...result, alignment: result.alignment.map((c) => rows.get(keyOf(c))), unsure, ms, version };
    } finally {
      this.discard(scratch);
    }
  }

  /** Commits a repair's removals on `branch`, whose head must be the version that the repair was computed
   * for: in another one the removals can be needless, or undo what a curator wrote since. */
  applyRepair(repair, branch = MAIN) {
    const head = this.head(branch);
    if (head.version !== repair.version) throw new Error(`the repair is one of version ${repair.version}, and ${branch} is at ${head.version}: compute the repair of that version`);
    const remove = repair.removed.map(({ index }) => tripleOf(repair.alignment[index]));
    const what = repair.removed.length === 1 ? "1 correspondence" : `${repair.removed.length} correspondences`;
    return this.change(branch, { remove }, `Repair: remove ${what} (${repair.method})`, { kind: "repair" });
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

  /** Commits step `index` of a curator's scenario on their branch (started at main's head): what is left to do
   * there, for the branch can have started from a version into which another curator has brought the same
   * change. */
  applyStep(curator, index, step = this.m.scenario[curator][index]) {
    const starts = !this.branches.has(curator);
    if (starts) this.branch(curator);
    try {
      return this.change(curator, step, `${curator}: ${step.message}`, {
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

  /** The three-way merge of the version `theirs`, of the branch `from`, into the version `ours`, prepared to be the
   * next one of the branch `into`. */
  threeWay({ into, from, ours, theirs }, message = `Merge ${from} into ${into}`) {
    const summary = this.cg.merge(ours.snapshot, theirs.snapshot, message, undefined, OF_TRIPLES);
    return this.prepare(summary, ours, { branch: into, kind: "merge", mergeOf: [ours.version, theirs.version], merged: [into, from] });
  }

  /** Three-way merge of `from`'s head into `into`'s head, the versions `theirs` and `ours`: the new version
   * as `record`, or the `conflicts` between these two. They are no conflicts of the branches: `resolve`
   * takes them as long as both are where they were. */
  merge(into, from, message) {
    const tried = { into, from, ours: this.head(into), theirs: this.head(from) };
    try {
      return { ...tried, record: this.publish(this.threeWay(tried, message)) };
    } catch (e) {
      if (e instanceof ChronographError && e.name === "MergeConflictError") return { ...tried, conflicts: e.details.conflicts };
      throw e;
    }
  }

  /** What a merge did to the classes, by the reasoners of the two versions that were merged, `inputs`:
   * `{ branch, version, unsatisfiable }`. Classes have `arisen` that are unsatisfiable now and were so in
   * neither. The rules only ever conclude more from more triples, and every triple of a merge is in one
   * of the two versions, so each derivation of such a class needs triples of both that the other lacks.
   * Others are `inherited`, `{ iri, from }` with the inputs that had them, or `settled`, which one had and the
   * merge has not. */
  mergeEffect(version) {
    const { mergeOf, merged } = this.record(version);
    const unsatisfiable = (v) => this.cg.call("index_read", { index: this.record(v).reasoner.index, query: "unsatisfiable_classes" }).classes;
    const inputs = mergeOf.map((v, i) => ({ branch: merged[i], version: v, unsatisfiable: unsatisfiable(v) }));
    const now = unsatisfiable(version).map((iri) => ({ iri, from: inputs.filter((input) => input.unsatisfiable.includes(iri)) }));
    const known = new Set(now.map(({ iri }) => iri));
    return {
      inputs,
      arisen: now.filter(({ from }) => !from.length).map(({ iri }) => iri),
      inherited: now.filter(({ from }) => from.length),
      settled: [...new Set(inputs.flatMap((input) => input.unsatisfiable))].filter((iri) => !known.has(iri)),
    };
  }

  /** The version from which two branches went their ways, `ours` and `theirs` of a merge that was tried, or null if
   * there are several: after merges in both directions, each triple can have a base of its own. */
  base({ ours, theirs }) {
    const bases = this.cg.call("merge_bases", { a: ours.snapshot, b: theirs.snapshot });
    return bases.length === 1 ? this.record(bases[0]) : null;
  }

  /** The branches that have moved on since a merge of them was tried. */
  movedSince({ into, from, ours, theirs }) {
    return [[into, ours], [from, theirs]].filter(([branch, { version }]) => this.branches.get(branch) !== version).map(([branch]) => branch);
  }

  /** What is different between two versions about the triples of `conflicts` and their own annotations, as a change
   * set that brings it from the version `one` to the version `other`. */
  difference(one, other, conflicts) {
    const name = (...ids) => JSON.stringify(ids);
    const concerned = new Set(conflicts.map(({ edge, key }) => name(...edge, key)));
    for (const { version } of [one, other]) {
      for (const [i, { own }] of this.said(version, conflicts).entries()) {
        const graph = conflicts[i].key.slice(splitKey(conflicts[i].key)[0].length); // with its space
        for (const [r, property, value] of own) concerned.add(name(r, value, property + graph));
      }
    }
    const { edge_attr_changes: triples, added_edges, removed_edges } = this.cg.diff(one.snapshot, other.snapshot);
    const isConcerned = ([u, v, key]) => concerned.has(name(u, v, key));
    // Two nodes that no other triple links have an edge that comes and goes with these.
    const [changed, left] = [isConcerned, (triple) => !isConcerned(triple)].map((some) => new Set(triples.filter(some).map(([u, v]) => name(u, v))));
    return {
      edge_attr_changes: triples.filter(isConcerned),
      added_edges: added_edges.filter(([u, v]) => changed.has(name(u, v))),
      removed_edges: removed_edges.filter(([u, v]) => changed.has(name(u, v)) && !left.has(name(u, v))),
    };
  }

  /** Resolves the conflicts of a merge (what `merge` returned) with a choice for each, whose side is kept:
   * `"ours"` or `"theirs"`. One commit on each side that gives way brings the triple and its own annotations to
   * what the other side has, then the merge runs again. All of these versions are ready before any of them is
   * published, so if one of them cannot be made, nothing has changed. What the sides have is what the two
   * versions had when the merge was tried, and somebody has chosen between them. A branch that has moved on can
   * hold more, which the commit would remove unseen, so that is an error, and nothing is written. */
  resolve(merge, choices) {
    const { into, from, ours, theirs, conflicts } = merge;
    const moved = this.movedSince(merge).map((branch) => `${branch} is at version ${this.branches.get(branch)}`);
    if (moved.length) throw new Error(`${moved.join(" and ")} now, and these are conflicts of ${ours.version} and ${theirs.version}: merge again to see what is in conflict`);
    if (choices.length !== conflicts.length || !choices.every((side) => side === "ours" || side === "theirs")) throw new Error("every conflict needs a choice, ours or theirs");
    const made = [];
    const ready = (rec) => made[made.push(rec) - 1];
    /** The version of the branch that gives way in the conflicts where `side` is kept, if there are any. */
    const giveWay = (side, branch, version, other, verdict) => {
      const kept = conflicts.filter((_, i) => choices[i] === side);
      if (!kept.length) return version;
      const message = `Resolve: ${verdict} ${kept.map((c) => this.describeConflict(merge, c)).join("; ")}`;
      const summary = this.cg.call("apply_diff", { snapshot: version.snapshot, diff: this.difference(version, other, kept), message, ...OF_TRIPLES });
      return ready(this.prepare(summary, version, { branch, kind: "resolve" }));
    };
    const tried = { into, from };
    try {
      tried.theirs = giveWay("ours", from, theirs, ours, `keep ${into}'s`);
      tried.ours = giveWay("theirs", into, ours, theirs, `take ${from}'s`);
      tried.record = ready(this.threeWay(tried));
    } catch (e) {
      for (const rec of made) this.discard(rec);
      throw e;
    }
    this.publish(...made);
    return tried;
  }

  /** The triple of a conflict that `merge` found, by the names of the two versions. */
  describeConflict({ ours, theirs }, { edge: [u, v], key }) {
    const [subject, object] = [u, v].map((id) => this.name(id, ours.version, theirs.version));
    return `${subject} ${keyText(key, this.prefixes)} ${object}`;
  }

  /** The commits `revert` undoes on the head of `branch`: those of its history and those that
   * merges brought into it, found by following the recorded parents and merged versions as the
   * engine follows its parent links and merge records. The first version of all is none of them, for
   * nothing was there before it. */
  undoable(branch = MAIN) {
    const found = new Set();
    const pending = [this.branches.get(branch)];
    while (pending.length) {
      const rec = this.versions.get(pending.pop());
      if (rec.parentVersion === null || found.has(rec.version)) continue;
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
    const summary = this.cg.call("revert", { snapshot: head.snapshot, version, message: `Undo: ${target.message}`, ...OF_TRIPLES });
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

  /** Applies an update request (SPARQL Update) with its parameters to the head of `branch` as one commit: the
   * new version with the request's `operations`, `deleted` and `inserted` quads. Nothing changes when
   * the request fails. */
  update(backendId, branch, text, message = "SPARQL update", params = {}) {
    const backend = QUERY_BACKENDS.find((b) => b.id === backendId);
    if (!backend?.update) throw new Error(`${backendId} has no updates here`);
    const parent = this.head(branch);
    const [summary, ms] = timed(() => backend.update(this.cg, parent.snapshot, text, message, params), this.now);
    const rec = this.adopt(summary, parent, { branch, kind: "update" });
    rec.update = { operations: summary.operations, deleted: summary.deleted, inserted: summary.inserted, ms };
    return rec;
  }

  /** Explains a fact of a Datalog result, with the index that came with it. */
  explainFact(result, fact) {
    return this.cg.call("index_explain", { index: result.index, relation: result.relation, fact });
  }

  queryHistory(backend, version, query, params = {}) {
    if (backend !== "cypher" && backend !== "sparql") throw new Error(`${backend} has no query history here`);
    const snapshot = this.record(version).snapshot;
    const rdf = backend === "sparql";
    const history = this.cg.call(rdf ? "sparql_query_history" : "query_history", { snapshot, query, params: rdf ? rdfParams(params) : params, ...(!rdf && { typed: true }) });
    return { ...history, version, query, rdf };
  }

  /** Watches a Cypher or SPARQL query: a standing query on the head of `branch` that every later commit on
   * the branch moves with index_at, recording the rows each commit adds and removes. It takes the
   * place of the query watched before. */
  startWatch(branch, text, params = {}, backend = "cypher") {
    if (backend !== "cypher" && backend !== "sparql") throw new Error(`${backend} has no standing queries here`);
    const head = this.head(branch);
    const rdf = backend === "sparql";
    const kind = rdf ? "standing_sparql" : "standing_query";
    const index = this.cg.call("index", { snapshot: head.snapshot, kind, query: text, params: rdf ? rdfParams(params) : params, policy: "dynamic" });
    this.stopWatch();
    this.watch = { branch, text, params, rdf, index, version: head.version, feed: [] };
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
      literals = [...this.literalsIn(changes.added, rec.snapshot, w.rdf), ...this.literalsIn(changes.removed, this.record(w.version).snapshot, w.rdf)];
    } catch {}
    w.feed.push({ version: rec.version, from: w.version, message: rec.message, mode: moved.mode, stats: moved.stats, ms, ...changes, rdf: w.rdf, literals: new Set(literals) });
    this.cg.release([], [w.index.index]);
    w.index = moved;
    w.version = rec.version;
  }

  stopWatch() {
    if (this.watch) this.cg.release([], [this.watch.index.index]);
    this.watch = null;
    this.stopped = null;
  }

  // ------------------------------------------------------------ import and export

  /** Adds a document to the head of `branch`. The record has what the document says that RDF cannot:
   * `dropped`, the first 100 omissions, and `dropped_count`, all of them. */
  importText(branch, data, format = "turtle") {
    const parent = this.head(branch);
    const message = `Import ${FORMATS.find((f) => f.id === format)?.name ?? format}`;
    const summary = this.cg.call("rdf_append", { parent: parent.snapshot, data, format, message, dropped: "collect" });
    return this.adopt(summary, parent, { branch, kind: "import" });
  }

  /** A version as RDF text, optionally with the reasoner's entailments, marked `attr:inferred`. The counts
   * are those of the text in any format (`TEXT_COUNTS`); `kept` is how many triples the version counts,
   * with the entailments if they are written. */
  exportText(version, format = "turtle", inferred = false) {
    const rec = this.record(version);
    let made = null;
    try {
      const [data, ms] = timed(() => {
        if (inferred) made = this.cg.call("ontology_materialize", { index: rec.reasoner.index, message: "materialize" });
        return this.cg.call("rdf_serialize", { snapshot: (made ?? rec).snapshot, format, prefixes: this.prefixes }).data;
      }, this.now);
      const kept = made ? Number(this.cg.query(made.snapshot, TRIPLE_COUNT).rows[0][0]) : rec.triples;
      const count = (query) => Number(this.cg.call("sparql_query", { snapshot: (made ?? rec).snapshot, query }).results.bindings[0].n.value);
      const { triples, provenance, marked } = TEXT_COUNTS;
      return { data, ms, triples: count(triples), kept, provenance: count(provenance), marked: count(marked), format, inferred };
    } finally {
      if (made) this.discard(made);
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
        correspondences: rec.alignment.row_count,
        added: rec.feed ? rec.feed.added.length : rec.alignment.row_count,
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
    const triples = Number(this.cg.query(this.sources[name].snapshot, TRIPLE_COUNT).rows[0][0]);
    const synonyms = [...vocab.synonyms.values()].reduce((n, xs) => n + xs.length, 0);
    const unlabeled = [...vocab.classes].filter((c) => !vocab.labels.has(c)).sort();
    return { triples, classes: vocab.classes.size, properties: vocab.properties.size, synonyms, unlabeled, vocab };
  }

  /** The case reports by source and the patients, counted by queries on the version that loaded them. */
  caseStats() {
    const s = this.sources.cases.snapshot;
    const typed = (cls) =>
      Number(
        this.cg.query(s, "MATCH (x)-[r]->(t) WHERE r[$type] IS NOT NULL AND id(t) = $cls RETURN count(*)", { type: TYPE, cls })
          .rows[0][0],
      );
    const bySource = this.cg.query(s, "MATCH (c)-[r]->(s) WHERE r[$p] IS NOT NULL RETURN s, count(*) ORDER BY s", {
      p: `${CASE}source`,
    }).rows;
    return {
      cases: typed(`${CASE}Case`),
      patients: typed(`${CASE}Patient`),
      bySource: bySource.map(([source, n]) => [parseLiteral(source)?.value ?? source, Number(n)]),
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

  /** What the page calls a term: the text of a literal, the name that a version gives a resource (of several
   * versions, the first one that has any), or else its compact IRI. */
  name(id, ...versions) {
    const lit = parseLiteral(id);
    if (lit) return lit.value;
    for (const version of versions) {
      const name = this.names(version).get(id);
      if (name !== undefined) return name;
    }
    return curie(id, this.prefixes);
  }

  /** The names that a version gives its resources, by their IDs. Few commits touch a name. So a version takes
   * those of the last version before it that has been asked for them, and reads only those anew that the
   * commits between the two concern. */
  names(version) {
    const rec = this.record(version);
    let known = rec;
    while (known && !known.names) known = this.record(known.parentVersion);
    rec.names ??= known ? this.renamed(known, rec) : this.readNames(rec.snapshot);
    return rec.names;
  }

  renamed(known, rec) {
    const { edge_attr_changes: changes } = this.cg.diff(known.snapshot, rec.snapshot);
    const touched = [...new Set(changes.filter(([, , key]) => NAMED_BY.includes(key)).map(([id]) => id))];
    if (!touched.length) return known.names;
    const names = new Map(known.names);
    for (const id of touched) names.delete(id);
    for (const [id, name] of this.readNames(rec.snapshot, touched)) names.set(id, name);
    return names;
  }

  /** Reads the names of all resources, or of some, from a snapshot. */
  readNames(snapshot, ids = null) {
    const properties = NAMED_BY.map((_, i) => `r[$p${i}] IS NOT NULL`);
    const query = `MATCH (n)-[r]->(l) WHERE ${ids ? "id(n) IN $ids AND " : ""}(${properties.join(" OR ")}) RETURN id(n), ${properties.join(", ")}, id(l)`;
    const { rows } = this.cg.query(snapshot, query, { ...Object.fromEntries(NAMED_BY.map((p, i) => [`p${i}`, p])), ...(ids && { ids }) });
    return bestNames(rows.map(([id, ...rest]) => [id, NAMED_BY[rest.indexOf(true)], rest.at(-1)]));
  }

  /** "Clinic" or "Registry" for an entity of one of the two ontologies, by its namespace, else null. */
  ontologyName(iri) {
    return Object.values(this.m.ontologies).find(({ namespace }) => iri.startsWith(namespace))?.short ?? null;
  }
}
