// Checks of the Ontology Studio's application logic (site/demo/ontology/studio.js) under Node.js,
// against the real WebAssembly module and the bundled data (site/demo/ontology/data), without a
// browser. Run by tests/wasm/smoke.mjs (and so by CI), or alone:
//   node tests/wasm/ontology_studio.mjs [path/to/chronograph_wasm.wasm]
//
// The expectations come from the generator's manifest (the deliberate errors it injected, the
// reference alignment, the curators' scenario) and from independent computations in this file,
// never from numbers copied out of a run.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { load } from "../../site/playground/chronograph.js";
import {
  ALIGNMENT_QUERY,
  asAttributes,
  ATTR,
  curie,
  EQUIVALENT_CLASS,
  engineSupports,
  exactText,
  literalTag,
  parseLiteral,
  parseParams,
  QUERY_BACKENDS,
  RDF,
  Studio,
  SUBCLASS,
  termOfBinding,
  timed,
  TRIPLE_COUNT,
  valueOfTerm,
  vocabulary,
} from "../../site/demo/ontology/studio.js";

const path = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const data = new URL("../../site/demo/ontology/data/", import.meta.url);
const cg = await load(await readFile(path));
const bundle = await Studio.readBundle((name) => readFile(new URL(name, data), "utf8"));
const m = bundle.manifest;
let checks = 0;
const check = (label, fn) => {
  fn();
  checks += 1;
  console.log(`ok - ontology studio: ${label}`);
};
const sorted = (xs) => [...xs].sort();
// Explanations are derivations whose steps may share premises: every premise is another step,
// and following premises never leads back to a step (a directed acyclic graph).
const acyclic = (steps) => {
  const state = new Array(steps.length).fill(0);
  const visit = (i) => {
    if (state[i] === 1) return false;
    if (state[i] === 2) return true;
    state[i] = 1;
    const ok = (steps[i].premises ?? []).every((p) => p !== i && p >= 0 && p < steps.length && visit(p));
    state[i] = 2;
    return ok;
  };
  return steps.every((_, i) => visit(i));
};
const SH = "http://www.w3.org/ns/shacl#";
const DIAGNOSIS = "http://cases.example/ns#diagnosis";

/** Texts that begin like literals of N-Triples and are none: escapes without a character, a line break,
 * and ends that are no language, direction or datatype. */
const ALMOST = [
  ...["\\Uffffffff", "\\U00110000", "\\uD83D", "\\U0000DE00", "\\uZZZZ", "\\u12", "\\u+123", "\\u0x41", "\\U0001F60", "\\q", "a\nb", "a\rb"].map((text) => `"${text}"`),
  '"\\', '"\\"', '"\\u', '"\\u004', '"x"@', '"x"@en us', '"x"@en--up', '"x"@1', '"x"^^', '"x"^^<>', '"x"^^<urn:a', '"x"^^<urn:a b>', '"x"^^urn:a',
];

check("literals, compact IRIs and numbers decode exactly", () => {
  assert.deepEqual(parseLiteral('"Viral infection"@en-gb'), {
    value: "Viral infection",
    language: "en-gb",
    direction: null,
    datatype: "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString",
  });
  assert.deepEqual(parseLiteral('"كبد"@ar--rtl'), {
    value: "كبد",
    language: "ar",
    direction: "rtl",
    datatype: "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString",
  });
  assert.deepEqual(parseLiteral('"a\\"b\\\\c\\u00E9\\U0001F600\\n"'), {
    value: 'a"b\\cé😀\n',
    language: null,
    direction: null,
    datatype: "http://www.w3.org/2001/XMLSchema#string",
  });
  assert.equal(parseLiteral('"2026-02-30"^^<http://www.w3.org/2001/XMLSchema#date>').datatype, "http://www.w3.org/2001/XMLSchema#date");
  assert.equal(parseLiteral('"\\u0041\\U0010FFFF\\\'\\f"').value, "A\u{10ffff}'\f");
  for (const notLiteral of ["http://ex/a", "_:b1", "<<( <http://ex/s> <http://ex/p> <http://ex/o> )>>", '"', '"open', '"x"junk', ...ALMOST]) {
    assert.equal(parseLiteral(notLiteral), null, notLiteral);
  }
  const prefixes = { ex: "http://ex/", exa: "http://ex/a/" };
  assert.equal(curie("http://ex/a/b", prefixes), "exa:b", "the longest namespace wins");
  assert.equal(curie("http://ex/a b", prefixes), "<http://ex/a b>");
  assert.equal(curie('"x"@en', prefixes), '"x"@en');
  assert.ok(engineSupports(cg, "rdf_parse"));
  assert.equal(engineSupports(cg, "no_such_operation"), false);
});

check("labels, synonyms and superclasses come from a snapshot's triples", () => {
  const s = cg.call("rdf_parse", {
    format: "turtle",
    data: `@prefix : <http://ex/> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
      @prefix skos: <http://www.w3.org/2004/02/skos/core#> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
      :A a owl:Class ; rdfs:label "A label" ; skos:prefLabel "Preferred"@en ; skos:altLabel "Other" ;
         rdfs:subClassOf :B, [ a owl:Restriction ; owl:onProperty :p ; owl:someValuesFrom :C ] .`,
  });
  const v = vocabulary(cg.content(s.snapshot));
  assert.equal(v.labels.get("http://ex/A"), "Preferred", "skos:prefLabel wins over rdfs:label");
  assert.deepEqual(v.synonyms.get("http://ex/A"), ["Other"]);
  assert.deepEqual(v.parents.get("http://ex/A"), ["http://ex/B"], "restrictions are not named superclasses");
  assert.deepEqual([...v.classes], ["http://ex/A"]);
  cg.release([s.snapshot]);
});

const studio = new Studio(cg, bundle).run();
const main = () => studio.head("main");
const errata = (id) => m.errata.find((e) => e.id === id);
const errataClasses = sorted(m.errata.flatMap((e) => [...e.classes, ...e.dependents]));
const integrated = main().version;

check("the pipeline builds one lineage: clinic, case reports, integration", () => {
  assert.deepEqual(
    studio.order.map((v) => studio.record(v).kind),
    ["load", "load", "integrate"],
  );
  const [clinic, cases, merged] = studio.order.map((v) => studio.record(v));
  assert.equal(cases.parentVersion, clinic.version);
  assert.equal(merged.parentVersion, cases.version);
  for (const rec of [clinic, cases, merged]) {
    assert.equal(rec.triples, cg.content(rec.snapshot).parallel.length, "Cypher counts every triple");
  }
  for (const step of ["load", "align", "integrate", "reason (clinic)", "reason (integrated)", "validate (integrated)"]) {
    const t = studio.timings.find((x) => x.step === step);
    assert.ok(t && t.ms >= 0, step);
  }
});

check("candidates are scored against the reference like a set comparison", () => {
  const ref = new Set(m.reference.map((r) => `${r.source} ${r.target}`));
  const found = studio.candidates.map((c) => `${c.source} ${c.target}`);
  const tp = found.filter((k) => ref.has(k)).length;
  const e = studio.candidateEvaluation;
  assert.deepEqual([e.true_positives, e.false_positives, e.false_negatives], [tp, found.length - tp, ref.size - tp]);
  assert.equal(e.precision, tp / found.length);
  assert.equal(e.recall, tp / ref.size);
  // The homonym is the deliberate false positive: the aligner pairs the two "Shock" classes.
  const [shockA, shockB] = errata("shock-homonym").classes;
  assert.ok(found.includes(`${shockA} ${shockB}`));
  assert.ok(!ref.has(`${shockA} ${shockB}`));
});

check("the integrated version holds every candidate, and the standing query lists them", () => {
  const rows = studio.alignmentOf(integrated);
  assert.deepEqual(
    sorted(rows.map((r) => `${r.source} ${r.target}`)),
    sorted(studio.candidates.map((c) => `${c.source} ${c.target}`)),
  );
  assert.ok(rows.every((r) => r.provenance.join() === "aligner" && r.confidence.length === 1 && r.matcher.length === 1));
  const rec = studio.record(integrated);
  assert.equal(rec.feed.added.length, studio.candidates.length);
  assert.deepEqual(rec.feed.removed, []);
  assert.deepEqual(cg.query(rec.snapshot, ALIGNMENT_QUERY, { clinic: m.ontologies.clinic.namespace, registry: m.ontologies.registry.namespace, eqc: EQUIVALENT_CLASS, eqp: "http://www.w3.org/2002/07/owl#equivalentProperty" }).rows.length, rows.length);
});

check("the reasoner finds exactly the classes the deliberate errors make unsatisfiable, with derivations", () => {
  const r = studio.reasoning(integrated);
  assert.deepEqual(sorted(r.unsatisfiable), errataClasses);
  // The invalid dates of the case reports are no values of xsd:date; nothing else contradicts.
  const invalid = new Set(m.data_errors.filter((e) => e.kind === "invalid_date").map((e) => e.focus));
  const onsets = cg.content(main().snapshot).parallel.filter((e) => e.key === "http://cases.example/ns#onset");
  const dates = onsets.filter((e) => invalid.has(e.u)).map((e) => `dt-not-type ${e.v} http://www.w3.org/2001/XMLSchema#date`);
  assert.ok(dates.length > 0);
  assert.deepEqual(sorted(r.inconsistencies.map((i) => [i.rule, ...i.terms].join(" "))), sorted(new Set(dates)));
  for (const e of m.errata) {
    for (const iri of [...e.classes, ...e.dependents]) {
      const steps = studio.explainClass(integrated, iri);
      assert.equal(steps[0].relation, "unsat");
      assert.ok(acyclic(steps), "a derivation, not a cycle");
      const asserted = steps.filter((s) => s.kind === "asserted").map((s) => JSON.stringify(s.fact));
      for (const wrong of e.wrong) assert.ok(asserted.includes(JSON.stringify(wrong)), `${iri} needs ${wrong}`);
      assert.ok(steps.some((s) => s.kind === "asserted" && s.fact[1] === EQUIVALENT_CLASS), "a correspondence is a premise");
    }
  }
  assert.ok(studio.ruleTable().get("cax-dw").covered);
});

check("validation before and after integration: registry codes need the alignment", () => {
  const caseContent = cg.content(studio.sources.cases.snapshot).parallel;
  const registryCases = caseContent
    .filter((e) => e.key === "http://cases.example/ns#source" && parseLiteral(e.v).value === "registry")
    .map((e) => e.u);
  const injected = new Set(m.data_errors.filter((e) => e.kind !== "masked_anatomy_as_diagnosis").map((e) => e.focus));
  const violating = (v) =>
    new Set(studio.validation(v).results.filter((x) => x.severity === `${SH}Violation`).map((x) => x.focus_node));
  const before = violating(studio.sources.cases.version);
  assert.deepEqual(sorted(before), sorted(new Set([...registryCases, ...injected])));
  assert.deepEqual(sorted(violating(integrated)), sorted(injected));
  // Warnings: registry classes without a label.
  const vocab = studio.sources.registryVocabulary;
  const unlabeled = [...vocab.classes].filter((c) => !vocab.labels.has(c));
  const warnings = studio.validation(integrated).results.filter((x) => x.severity === `${SH}Warning`);
  assert.deepEqual(sorted(warnings.map((x) => x.focus_node)), sorted(unlabeled));
  const move = studio.record(integrated).validator;
  assert.ok(move.mode === "incremental" || move.stats.reason, "a rebuild says why");
});

let repaired;
check("the exact repair removes one correspondence per error, the least confident of each conflict", () => {
  const repair = studio.computeRepair(integrated);
  assert.equal(repair.method, "exact");
  assert.ok(repair.optimal);
  const removed = repair.removed.map(({ index }) => repair.alignment[index]);
  assert.deepEqual(
    sorted(removed.map((c) => `${c.source} ${c.target}`)),
    sorted(m.errata.map((e) => `${e.classes[0]} ${e.classes[1]}`)),
  );
  const millionths = removed.reduce((sum, c) => sum + Math.round(c.sure * 1e6), 0);
  assert.equal(repair.loss_millionths, millionths);
  assert.deepEqual(sorted(repair.unsatisfiable), errataClasses);
  assert.deepEqual(repair.preexisting, []);
  for (const { conflicts } of repair.removed) assert.ok(conflicts.length >= 1);
  const before = studio.record(integrated).alignment.row_count;
  repaired = studio.applyRepair(repair);
  assert.equal(repaired.reasoner.mode, "incremental");
  assert.equal(repaired.reasoner.unsatisfiable, 0);
  assert.equal(repaired.alignment.row_count, before - removed.length);
  assert.deepEqual(sorted(repaired.feed.removed.map((r) => `${r[0]} ${r[1]}`)), sorted(removed.map((c) => `${c.source} ${c.target}`)));
  assert.equal(repaired.validator.mode, "incremental");
  assert.ok(studio.checkReasoner(repaired.version).equal, "incremental reasoning equals a fresh reasoner");
});

check("rejecting and accepting a correspondence are commits that the indexes follow", () => {
  const c = studio.candidates.find((x) => x.matcher === "label" && studio.inReference(x));
  const rejected = studio.reject(c, "main", "carol");
  assert.equal(rejected.parentVersion, repaired.version);
  assert.deepEqual(rejected.feed.removed.map((r) => r.slice(0, 2)), [[c.source, c.target]]);
  const accepted = studio.accept(c, "main", "carol");
  const row = studio.alignmentOf(accepted.version).find((r) => r.source === c.source && r.target === c.target);
  assert.deepEqual([row.provenance, row.matcher, row.sure], [["carol"], ["curator"], 1]);
  for (const rec of [rejected, accepted]) {
    assert.equal(rec.reasoner.mode, "incremental");
    assert.equal(rec.validator.mode, "incremental");
    assert.equal(rec.alignment.mode, "incremental");
  }
  const table = studio.candidateTable(accepted.version);
  assert.deepEqual(table.find((x) => x.source === c.source && x.target === c.target).held.provenance, ["carol"]);
  assert.ok(table.some((x) => x.missed), "reference pairs the aligner missed are listed");
  const diff = studio.diff(rejected.version, accepted.version);
  assert.deepEqual(diff.map((d) => [d.kind, d.triple]), [["added", [c.source, EQUIVALENT_CLASS, c.target]]]);
  assert.equal(diff[0].after.provenance, "carol");
});

check("the aligner misses what the reference has and it does not propose, whatever a version holds", () => {
  const own = new Studio(cg, bundle).run();
  const pair = (c) => `${c.kind} ${c.source} ${c.target}`;
  const missed = (version) => sorted(own.candidateTable(version).filter((r) => r.missed).map(pair));
  const [clinic, start] = [own.order[0], own.head().version];
  for (const options of [{}, { threshold: 1 }, { threshold: 0.95 }, { structural: false }]) {
    const proposed = new Set(own.align(options).map(pair));
    const expected = sorted(m.reference.map(pair).filter((key) => !proposed.has(key)));
    assert.equal(expected.length, own.candidateEvaluation.false_negatives);
    // A version without any correspondence, one that holds everything that the first run proposed, and curated ones.
    const lacking = own.candidateTable(start).find((r) => r.missed && !r.held);
    const versions = [clinic, start, own.accept(lacking, "main", "carol").version];
    const held = own.candidateTable(own.head().version).find((r) => r.missed && r.held && pair(r) !== pair(lacking));
    assert.equal(held !== undefined, Object.keys(options).length > 0, "what the first run has found, others miss");
    if (held) versions.push(own.reject(held).version);
    versions.push(own.reject(own.candidateTable(own.head().version).find((r) => pair(r) === pair(lacking))).version);
    for (const version of versions) assert.deepEqual(missed(version), expected, `${JSON.stringify(options)} at ${version}`);
  }
});

let conflicted;
check("two curators' branches merge with one structural conflict", () => {
  for (const who of m.scenario.branches) {
    for (const step of studio.pendingSteps(who)) {
      const rec = studio.applyStep(who, step.index);
      assert.equal(rec.reasoner.mode, "incremental", `${who}: ${step.message}`);
      assert.equal(rec.reasoner.unsatisfiable, 0, `each branch stays coherent: ${step.message}`);
    }
    assert.deepEqual(studio.pendingSteps(who), []);
  }
  const first = studio.merge("main", "alice");
  assert.ok(first.record, "alice merges cleanly");
  conflicted = studio.merge("main", "bob");
  assert.equal(conflicted.record, undefined);
  const { conflicts } = conflicted;
  const tb = errata("tuberculosis").classes;
  assert.equal(conflicts.length, 1);
  const [c] = conflicts;
  assert.deepEqual([c.kind, c.edge, c.key, c.base], ["attribute", tb, EQUIVALENT_CLASS, null]);
  assert.deepEqual([c.ours.attrs.provenance, c.theirs.attrs.provenance], ["alice", "bob"]);
});

check("resolving keeps one side, and the reasoner finds the semantic conflict the merge cannot see", () => {
  const out = studio.resolve(conflicted, ["ours"]);
  assert.ok(out.record);
  const tb = errata("tuberculosis").classes;
  const row = studio.alignmentOf(out.record.version).find((r) => r.source === tb[0] && r.target === tb[1]);
  assert.deepEqual(row.provenance, ["alice"]);
  // Alice's axiom (every pneumonia is infectious) and Bob's disjointness meet in the merge.
  const disjoint = m.scenario.bob.flatMap((s) => s.add ?? []).find((t) => t[1].endsWith("#disjointWith"));
  const clinicTwin = studio.alignmentOf(out.record.version).find((r) => r.target === disjoint[0]).source;
  const r = studio.reasoning(out.record.version);
  assert.deepEqual(sorted(r.unsatisfiable), sorted([clinicTwin, disjoint[0]]));
  const steps = studio.explainClass(out.record.version, disjoint[0]);
  const asserted = steps.filter((s) => s.kind === "asserted").map((s) => JSON.stringify(s.fact));
  const alicesAxiom = m.scenario.alice.find((s) => s.revert_after_merge).add[0];
  assert.ok(asserted.includes(JSON.stringify(disjoint)) && asserted.includes(JSON.stringify(alicesAxiom)));
  // The repair cannot fix the registry's own incoherence: it is preexisting.
  const repair = studio.computeRepair(out.record.version);
  assert.ok(repair.preexisting.includes(disjoint[0]));
});

check("undoing the merged commit restores coherence, and every index stayed exact", () => {
  const target = studio.order.find((v) => studio.record(v).scenario?.curator === "alice" && m.scenario.alice[studio.record(v).scenario.index].revert_after_merge);
  // Alice's commit came in through a merge: not an ancestor of main's head, but undoable there,
  // and `revert` gives what applying the inverse of its own change by hand gives.
  const head = main();
  const own = cg.diff(studio.record(target).snapshot, studio.record(studio.record(target).parentVersion).snapshot);
  assert.equal(cg.call("is_ancestor", { a: studio.record(target).snapshot, b: head.snapshot }), false);
  assert.ok(studio.undoable("main").has(target));
  const byHand = cg.call("apply_diff", { snapshot: head.snapshot, diff: own, message: "by hand" });
  const undone = studio.undo(target, "main");
  assert.equal(undone.parentVersion, head.version);
  assert.equal(cg.call("info", { snapshot: undone.snapshot }).digest, cg.call("info", { snapshot: byHand.snapshot }).digest);
  cg.release([byHand.snapshot]);
  // Bob's commits never reached Alice's branch: they are not offered there, and revert refuses them.
  const bobs = studio.order.find((v) => studio.record(v).scenario?.curator === "bob");
  assert.ok(studio.undoable("main").has(bobs) && !studio.undoable("alice").has(bobs));
  const before = studio.order.length;
  assert.throws(() => studio.undo(bobs, "alice"), (e) => e.name === "LineageError" && /neither an ancestor/.test(e.message));
  assert.equal(studio.order.length, before);
  assert.equal(undone.reasoner.mode, "incremental");
  assert.equal(undone.reasoner.unsatisfiable, 0);
  const check = studio.checkReasoner(undone.version);
  assert.ok(check.equal);
  // After the curators' fixes every case conforms except the injected errors, including the one
  // the registry's misplaced appendix used to hide.
  const violating = studio.validation(undone.version).results.filter((x) => x.severity === `${SH}Violation`).map((x) => x.focus_node);
  assert.deepEqual(sorted(new Set(violating)), sorted(new Set(m.data_errors.map((e) => e.focus))));
  const fresh = cg.call("index", { snapshot: undone.snapshot, kind: "shacl", shapes: studio.sources.shapes.snapshot });
  assert.deepEqual(cg.call("index_read", { index: fresh.index }), cg.call("index_read", { index: undone.validator.index }));
  const sq = cg.call("index", { snapshot: undone.snapshot, kind: "standing_query", query: ALIGNMENT_QUERY, params: { clinic: m.ontologies.clinic.namespace, registry: m.ontologies.registry.namespace, eqc: EQUIVALENT_CLASS, eqp: "http://www.w3.org/2002/07/owl#equivalentProperty" } });
  assert.deepEqual(cg.call("index_read", { index: sq.index }), cg.call("index_read", { index: undone.alignment.index }));
  cg.release([], [fresh.index, sq.index]);
  const timeline = studio.timeline();
  assert.equal(timeline.length, studio.order.length);
  assert.ok(timeline.some((t) => t.kind === "merge") && timeline.some((t) => t.kind === "resolve") && timeline.some((t) => t.kind === "undo"));
  assert.ok(timeline.every((t) => ["build", "incremental", "rebuild"].includes(t.reasoner.mode)));
});

const XSD = "http://www.w3.org/2001/XMLSchema#";
const EQUIVALENT_PROPERTY = "http://www.w3.org/2002/07/owl#equivalentProperty";
const [TB, REGISTRY_TB] = errata("tuberculosis").classes;
const PREFIXES = `PREFIX attr: <${ATTR}> PREFIX rdf: <${RDF}> PREFIX xsd: <${XSD}> PREFIX owl: <http://www.w3.org/2002/07/owl#>\n`;
/** What a version says about the triple `<a> <property> <b>`, asked by SPARQL: `[reifier, property, value]`. */
const statements = (own, version, a, property, b) => own.query("sparql", version, `${PREFIXES}SELECT ?r ?p ?o { ?r rdf:reifies <<( <${a}> <${property}> <${b}> )>> ; ?p ?o } ORDER BY ?r ?p ?o`).rows;
/** Whether the texts that are written for a version have the content of the version. */
const readsBack = (own, version, formats = ["nquads"]) =>
  formats.every((format) => {
    const back = cg.call("rdf_parse", { data: own.exportText(version, format).data, format });
    cg.release([back.snapshot]);
    return back.digest === cg.call("info", { snapshot: own.record(version).snapshot }).digest;
  });
const FORMATS = ["turtle", "trig", "ntriples", "nquads"];
/** What the text of a version says about a triple in a graph, by its lines: whether it holds, and what each of its
 * reifiers says, apart from `rdf:reifies`. A reifier is the triple's own if it is a blank node that no other line
 * mentions and that reifies nothing else. */
const aboutTriple = (own, version, triple, graph = null) => {
  const lines = own.exportText(version, "nquads").data.trimEnd().split("\n");
  const [text, reifies, end] = [triple.map((id) => `<${id}>`).join(" "), `<${RDF}reifies> `, graph ? ` <${graph}> .` : " ."];
  const term = `<<( ${text} )>>`;
  const said = { holds: lines.includes(text + end), own: [], others: [] };
  for (const r of lines.filter((line) => line.endsWith(` ${reifies}${term}${end}`)).map((line) => line.split(" ")[0])) {
    const says = lines.filter((line) => line.startsWith(`${r} `)).map((line) => line.slice(r.length + 1, -end.length));
    const mentioned = lines.some((line) => !line.startsWith(`${r} `) && line.includes(`${r} `));
    const alone = r.startsWith("_:") && !mentioned && says.filter((x) => x.startsWith(reifies)).length === 1;
    said[alone ? "own" : "others"].push(says.filter((x) => x !== reifies + term));
  }
  return said;
};
/** Lists of what reifiers say, without their labels and their order. */
const unlabelled = (annotations) => sorted(annotations.map((says) => sorted(says).join(" ; ")));
/** A studio without any data. */
const bare = () => new Studio(cg, { manifest: { ...m, reference: [] }, texts: Object.fromEntries(Object.keys(bundle.texts).map((name) => [name, ""])) }).run();

for (const query of ["SELECT ?s { ?s <urn:p> <urn:o> }", "ASK { ?s <urn:p> <urn:o> }"]) check(`feed and spans agree with fresh answers: ${query}`, () => {
  const own = bare();
  const watch = own.startWatch("main", query, {}, "sparql");
  const triple = "<urn:s> <urn:p> <urn:o>";
  const versions = [own.head(), ...["INSERT", "DELETE", "INSERT"].map((op) => own.update("sparql", "main", `${op} DATA { ${triple} }`))];
  const history = own.queryHistory("sparql", own.head().version, query);
  const cypher = own.queryHistory("cypher", own.head().version, "MATCH (n) WHERE id(n) = 'urn:s' RETURN id(n)");
  const present = (past, i) => past.spans.filter(({ since, until }) =>
    own.order.indexOf(since) <= i && (until === null || own.order.indexOf(until) > i)).map(({ row }) => row);
  let previous = [];
  for (const [i, { version }] of versions.entries()) {
    const answer = own.query("sparql", version, query).rows;
    const rows = query.startsWith("ASK") ? (answer[0][0] ? [[]] : []) : answer;
    assert.deepEqual(present(history, own.order.indexOf(version)), rows);
    assert.deepEqual(present(cypher, own.order.indexOf(version)), rows.length ? [["urn:s"]] : []);
    if (i) {
      const event = watch.feed[i - 1];
      assert.deepEqual(event.added, rows);
      assert.deepEqual(event.removed, previous);
      assert.ok(event.mode && Object.hasOwn(event.stats, "reason"));
    }
    previous = rows;
  }
});

for (const format of ["rdfxml", "jsonld"]) check(`${format} adds the exported triples to a branch`, () => {
  const own = bare();
  own.update("sparql", "main", 'INSERT DATA { <urn:s> <urn:p> "hello"@en }');
  const { data } = own.exportText(own.head().version, format);
  const other = bare();
  other.update("sparql", "main", 'INSERT DATA { <urn:t> <urn:p> "before" }');
  const imported = other.importText("main", data, format);
  assert.deepEqual(other.query("sparql", imported.version, "SELECT ?o { ?s <urn:p> ?o } ORDER BY ?s").rows, [['"hello"@en'], ['"before"']]);
});

check("an import says what it left out", () => {
  const own = bare();
  const report = ({ dropped, dropped_count }) => [dropped_count, dropped.map(({ value, line, column }) => [value, line, column]).sort((a, b) => a[1] - b[1])];
  const jsonld = '{"@id": "urn:s", "urn:p": "o",\n "name": "Ada",\n "age": 36}';
  const position = (text, part) => { const before = text.slice(0, text.indexOf(part)).split("\n"); return [before.length, before.at(-1).length + 1]; };
  assert.deepEqual(report(own.importText("main", jsonld, "jsonld")), [2, ["name", "age"].map((name) => [name, ...position(jsonld, `"${name}"`)])]);
  assert.deepEqual(own.query("sparql", own.head().version, "SELECT * { ?s ?p ?o }").rows, [["urn:s", "urn:p", '"o"']]);
  assert.deepEqual(report(own.importText("main", "<urn:s> <urn:p> 1 .", "turtle")), [0, []]);
});

check("a value is the same whether an edge holds it or a triple", () => {
  const doubles = ["0.0E0", "-0.0E0", "1.0E0", "9.0E-1", "2.5E-1", "1.0E21", "1.0E-7", "1.2345678901234567E-300", "5.0E-324", "1.7976931348623157E308", "INF", "-INF", "NaN", "0.9", "9.0e-1", "09.0E-1", "+1.0E0", "1E0", "x", ""];
  const integers = ["0", "-1", "9007199254740991", "9007199254740992", "9223372036854775807", "-9223372036854775808", "9223372036854775808", "-0", "+1", "01", " 1", ""];
  const terms = [
    '"text"', '""', '"a\\"b\\\\\\n"', '"x"@en', '"x"@ar--rtl', '"x"^^<urn:t>',
    ...["true", "false", "1", "TRUE"].map((text) => `"${text}"^^<${XSD}boolean>`),
    ...doubles.map((text) => `"${text}"^^<${XSD}double>`),
    ...integers.map((text) => `"${text}"^^<${XSD}integer>`),
    ...["0.5", "1"].map((text) => `"${text}"^^<${XSD}decimal>`),
  ];
  const { snapshot } = cg.call("rdf_parse", { format: "turtle", data: terms.map((term, i) => `<urn:s${i}> <urn:p> <urn:o> {| <urn:said> ${term} |} .`).join("\n") });
  const { rows } = cg.call("query", { snapshot, query: "MATCH (s)-[r]->() RETURN id(s) AS s, r['urn:p'].attrs['urn:said'] AS value", typed: true });
  const held = new Map(rows);
  assert.deepEqual(terms.map((term) => exactText(valueOfTerm(term))), terms.map((_, i) => exactText(held.get(`urn:s${i}`))));
  assert.deepEqual(terms.map((term) => typeof valueOfTerm(term)), terms.map((_, i) => typeof held.get(`urn:s${i}`)));
  cg.release([snapshot]);
});

check("the annotations of a correspondence can be any terms, and any number of them", () => {
  const own = new Studio(cg, bundle).run();
  const typed = (value, type) => ({ "@type": XSD + type, "@value": value });
  // Terms, the values that stand for them, and how sure a correspondence is that has them for its confidence.
  const cases = [
    ['"manual"', ["manual"], null],
    ['"manual"@en', [{ "@language": "en", "@value": "manual" }], null],
    ['"يدوي"@ar--rtl', [{ "@direction": "rtl", "@language": "ar", "@value": "يدوي" }], null],
    ['""', [""], null],
    ['"0.5"', ["0.5"], null],
    ['"2026-12-27"^^xsd:date', [typed("2026-12-27", "date")], null],
    ['"0.5"^^<urn:code>', [{ "@type": "urn:code", "@value": "0.5" }], null],
    ["true", [true], null],
    ["0", [0], 0],
    ["1", [1], 1],
    ["7", [7], null],
    ["9007199254740993", [9007199254740993n], null],
    ["-0.5", [typed("-0.5", "decimal")], null],
    ["0.75", [typed("0.75", "decimal")], 0.75],
    ["2.5E-1", [0.25], 0.25],
    ['"0.50"^^xsd:float', [typed("0.50", "float")], 0.5],
    ['"many"^^xsd:decimal', [typed("many", "decimal")], null],
    ['"INF"^^xsd:double', [Infinity], null],
    ['"NaN"^^xsd:double', [NaN], null],
    ["<urn:person:dora>", [{ "@id": "urn:person:dora" }], null],
    ['"a", "b"@en, <urn:c>', ["a", { "@language": "en", "@value": "b" }, { "@id": "urn:c" }], null],
    ['0.25, "high", 0.5', [typed("0.25", "decimal"), typed("0.5", "decimal"), "high"], 0.5],
    ['"0.9"^^xsd:integer, 0.5', [typed("0.5", "decimal"), typed("0.9", "integer")], 0.5],
    // Texts that are none of their datatype, those beside them that are, and values that rounding would bring
    // into the range or out of it.
    ...[
      ["0.01", "integer", null], ["1.0", "integer", null], ["1e0", "integer", null], ["", "integer", null], ["+1", "integer", 1], ["01", "integer", 1], ["-0", "integer", 0],
      ["1e-2", "decimal", null], [" 0.5", "decimal", null], [".", "decimal", null], ["INF", "decimal", null], [".5", "decimal", 0.5], ["1.", "decimal", 1], ["-0.0", "decimal", 0],
      ["1.00000000000000000001", "decimal", null], ["0.99999999999999999999", "decimal", 1], [`-0.${"0".repeat(400)}1`, "decimal", null], [`0.${"0".repeat(400)}1`, "decimal", 0],
      ["0", "positiveInteger", null], ["1", "positiveInteger", 1], ["1", "negativeInteger", null], ["1", "nonPositiveInteger", null], ["0", "nonPositiveInteger", 0], ["-1", "nonNegativeInteger", null], ["0", "nonNegativeInteger", 0],
      ...["long", "int", "short", "byte", "unsignedLong", "unsignedInt", "unsignedShort", "unsignedByte"].flatMap((type) => [["1", type, 1], ["0.5", type, null]]),
      ["1e-2", "double", 0.01], ["1e", "double", null], ["0x1", "double", null], ["1e400", "double", null], ["1e-400", "double", 0], ["NaN", "float", null], ["1.0000000001", "float", 1], ["1", "boolean", null],
    ].map(([text, type, sure]) => [`"${text}"^^xsd:${type}`, [typed(text, type)], sure]),
  ];
  const [clinic, registry] = [m.ontologies.clinic.namespace, m.ontologies.registry.namespace];
  const before = own.evaluate(own.head().version);
  const { version, alignment } = own.update("sparql", "main", `${PREFIXES}INSERT DATA { ${cases.map(([terms], i) => `<${clinic}New${i}> owl:equivalentClass <${registry}New${i}> {| attr:confidence ${terms} ; attr:matcher ${terms} ; attr:provenance ${terms} |} .`).join("\n")} }`);
  assert.equal(alignment.row_count, studio.candidates.length + cases.length);
  const held = new Map(own.alignmentOf(version).map((r) => [r.source, r]));
  const texts = (values) => values.map((x) => exactText(x));
  const exported = own.exportText(version, "ntriples").data;
  for (const [i, [terms, values, sure]] of cases.entries()) {
    const row = held.get(`${clinic}New${i}`);
    for (const name of ["confidence", "matcher", "provenance"]) assert.deepEqual(sorted(texts(row[name])), sorted(texts(values)), `${name} ${terms}`);
    assert.equal(row.sure, sure, terms);
  }
  assert.ok(exported.includes('<https://yoichiozaki.github.io/chronograph/attr#matcher> "manual"@en .'));
  assert.ok(readsBack(own, version));
  // They are no matter for the score, and the repair weighs those that say how sure they are.
  assert.deepEqual(own.evaluate(version), { ...own.evaluate(version), true_positives: before.true_positives, false_positives: before.false_positives + cases.length, false_negatives: before.false_negatives });
  const repair = own.computeRepair(version);
  assert.equal(repair.unsure, cases.filter(([, , sure]) => sure === null).length);
  assert.equal(repair.alignment.length, held.size);
  for (const [i, row] of repair.alignment.entries()) assert.deepEqual([row, repair.kept.includes(i)], [held.get(row.source), !repair.removed.some(({ index }) => index === i)]);
  assert.equal(own.candidateTable(version).filter((r) => r.held && !r.reference).length, before.false_positives + cases.length);
});

check("a confidence that is no number of its datatype changes no repair", () => {
  const own = new Studio(cg, bundle).run();
  const { clinic, registry } = Object.fromEntries(Object.entries(m.ontologies).map(([name, { namespace }]) => [name, namespace]));
  const start = own.head().version;
  const injury = own.alignmentOf(start).find((r) => r.source === `${clinic}Injury`);
  assert.ok(injury.target.startsWith(registry) && own.inReference(injury));
  const repair = () => {
    const { unsure, loss_millionths: loss, removed, alignment } = own.computeRepair(own.head().version);
    return [unsure, loss, sorted(removed.map(({ index }) => alignment[index].source))];
  };
  const [, loss, removed] = repair();
  const shock = errata("shock-homonym").classes[0];
  assert.ok(removed.includes(shock) && !removed.includes(injury.source));
  const about = `?r rdf:reifies <<( <${injury.source}> <${EQUIVALENT_CLASS}> <${injury.target}> )>>`;
  const say = (literal) => own.update("sparql", "main", `${PREFIXES}DELETE { ?r attr:confidence ?c } INSERT { ?r attr:confidence ${literal} } WHERE { ${about} ; attr:confidence ?c }`);
  // Without a number, the correspondence is certain, and the false match goes as before.
  for (const literal of ['"0.01"^^xsd:integer', '"1e-2"^^xsd:decimal', '"0"^^xsd:positiveInteger', '" 0.01"^^xsd:decimal']) {
    say(literal);
    assert.deepEqual(repair(), [1, loss, removed], literal);
  }
  // Where it is one, it counts: now the correct correspondence is the least certain one.
  say('"0.01"^^xsd:decimal');
  const lost = own.alignmentOf(start).find((r) => r.source === shock).sure;
  assert.deepEqual(repair(), [0, loss - Math.round((lost - 0.01) * 1e6), sorted([...removed.filter((source) => source !== shock), injury.source])]);
});

check("what else is said about a correspondence hides nothing, and goes with it", () => {
  const own = new Studio(cg, bundle).run();
  const start = own.head().version;
  const usual = own.computeRepair(start);
  const row = (version) => own.alignmentOf(version).find((r) => r.source === TB);
  const about = () => statements(own, own.head().version, TB, EQUIVALENT_CLASS, REGISTRY_TB);
  const axiom = `<${TB}> owl:equivalentClass <${REGISTRY_TB}>`;
  const insert = (body) => own.update("sparql", "main", `${PREFIXES}INSERT DATA { ${body} }`).version;
  // A second annotation, a reifier with a name, and a blank node that is about another triple as well: the edge
  // of the axiom holds none of them, nor what it held before.
  const second = insert(`${axiom} {| attr:provenance "dora" ; attr:note "checked"@en |}`);
  assert.deepEqual([row(second).provenance, row(second).matcher, row(second).sure], [["aligner", "dora"], ["synonym"], 0.9]);
  const repair = own.computeRepair(second);
  assert.deepEqual([repair.loss_millionths, repair.removed, repair.unsure], [usual.loss_millionths, usual.removed, 0]);
  assert.ok(about().length > 5);
  // The axiom goes, and its annotations with it, whatever the version keeps them in.
  const rejected = own.reject(row(second));
  assert.deepEqual([row(rejected.version), about()], [undefined, []]);
  assert.equal(own.exportText(rejected.version).provenance, rejected.alignment.row_count);
  assert.ok(readsBack(own, rejected.version));
  const named = insert(`${axiom} ~ <urn:claim> {| attr:provenance "erin" |} . _:both rdf:reifies <<( ${axiom} )>>, <<( <urn:s> <urn:p> <urn:o> )>> ; attr:provenance "fred"`);
  assert.deepEqual([row(named).provenance, own.alignmentOf(named).length], [["erin", "fred"], studio.candidates.length]);
  own.accept(row(named), "main", "carol", 0.8);
  assert.deepEqual([row(own.head().version).provenance, row(own.head().version).sure], [["carol", "erin", "fred"], 0.8]);
  own.reject(row(own.head().version));
  assert.deepEqual(about().filter(([, property]) => property === `${ATTR}provenance`).map(([, , who]) => who).sort(), ['"erin"', '"fred"']);
  assert.ok(readsBack(own, own.head().version));
  // A repair takes the annotations along as well.
  const repaired = own.undo(rejected.version);
  assert.deepEqual(row(repaired.version).provenance.slice(0, 2), ["aligner", "dora"]);
  own.applyRepair(own.computeRepair(repaired.version));
  assert.deepEqual([row(own.head().version), about().filter(([, , who]) => ['"aligner"', '"dora"'].includes(who))], [undefined, []]);
  assert.ok(readsBack(own, own.head().version));
});

check("a curator's word takes the place of the former one, and the version is what a reader makes of its text", () => {
  const own = new Studio(cg, bundle).run();
  const start = own.head().version;
  const [axiom, term] = [`<${TB}> <${EQUIVALENT_CLASS}> <${REGISTRY_TB}>`, `<<( <${TB}> <${EQUIVALENT_CLASS}> <${REGISTRY_TB}> )>>`];
  const about = `?r rdf:reifies ${term}`;
  const annotations = (version) => aboutTriple(own, version, [TB, EQUIVALENT_CLASS, REGISTRY_TB]);
  const same = (one, other, message) => assert.deepEqual(unlabelled(one), unlabelled(other), message);
  const isWord = (x) => ["confidence", "matcher", "provenance"].some((name) => x.startsWith(`<${ATTR}${name}> `));
  const word = [`<${ATTR}confidence> "8.0E-1"^^<${XSD}double>`, `<${ATTR}matcher> "curator"`, `<${ATTR}provenance> "carol"`];
  /** What the axiom's own annotations say after somebody has accepted the correspondence. */
  const accepted = (before) => {
    const authors = before.filter((says) => says.some(isWord));
    const rest = (says) => says.filter((x) => !isWord(x));
    if (authors.length === 1) return before.map((says) => (says === authors[0] ? [...rest(says), ...word] : says));
    return [...before.filter((says) => !authors.includes(says) || rest(says).length).map(rest), word];
  };
  const cases = {
    "the word of the aligner": "INSERT DATA {}",
    "a second annotation": `INSERT DATA { ${axiom} {| attr:reviewReason "retained" |} }`,
    "a note beside the word": `INSERT { ?r attr:note "seen"@en } WHERE { ${about} }`,
    "an IRI beside the word": `INSERT { ?r attr:provenance <urn:person:dora> } WHERE { ${about} }`,
    "a second confidence": `INSERT { ?r attr:confidence 0.25 } WHERE { ${about} }`,
    "a second author who says more": `INSERT DATA { ${axiom} {| attr:provenance "dora" ; attr:note "checked"@en |} }`,
    "a second author who does not": `INSERT DATA { ${axiom} {| attr:provenance "dora" |} }`,
    "two authors with notes of their own": `INSERT { ?r attr:note "one" . [] rdf:reifies ${term} ; attr:confidence 0.25 ; attr:note "two" } WHERE { ${about} }`,
    "the same word twice": `INSERT DATA { ${axiom} {| attr:confidence 9.0E-1 ; attr:matcher "synonym" ; attr:provenance "aligner" |} }`,
    "a note and no word": `DELETE { ?r ?p ?o } INSERT { ?r attr:note "only" } WHERE { ${about} ; ?p ?o FILTER(?p != rdf:reifies) }`,
    "no annotation": `DELETE { ?r ?p ?o } WHERE { ${about} ; ?p ?o }`,
    "an annotation without the axiom": `DELETE DATA { ${axiom} }`,
    "nothing at all": `DELETE { ${axiom} . ?r ?p ?o } WHERE { ${about} ; ?p ?o }`,
    "reifiers that stand for themselves": `INSERT DATA { ${axiom} ~ <urn:claim> {| attr:provenance "erin" |} . _:both rdf:reifies ${term}, <<( <urn:s> <urn:p> <urn:o> )>> ; attr:provenance "fred" . _:cited rdf:reifies ${term} ; attr:provenance "gil" . <urn:doc> <urn:cites> _:cited }`,
    "a statement about the annotation": `INSERT { << ?r attr:provenance ?who >> attr:note "by hand" } WHERE { ${about} ; attr:provenance ?who }`,
    "an annotation that a term in a term is about": `INSERT { <urn:doc> <urn:quotes> <<( <urn:a> <urn:says> <<( <urn:b> <urn:likes> ?r )>> )>> } WHERE { ${about} }`,
    "an annotation deep within": `INSERT { <urn:doc> <urn:quotes> <<( <urn:a> <urn:says> <<( <urn:b> <urn:says> <<( ?r <urn:is> <urn:right> )>> )>> )>> } WHERE { ${about} }`,
  };
  const row = (version) => own.candidateTable(version).find((r) => r.source === TB && r.kind === "class");
  const statements = (says) => says.filter((x) => !x.startsWith(`<${RDF}reifies> `));
  /** How many statements about the axiom its row does not show. A row of a correspondence that holds shows every
   * matcher and author, and the highest confidence. */
  const unseen = (version) => {
    const { holds, own: mine, others } = annotations(version);
    const said = statements([...mine, ...others].flat());
    const count = (name) => said.filter((x) => x.startsWith(`<${ATTR}${name}> `)).length;
    return said.length - (holds ? count("matcher") + count("provenance") + Math.min(count("confidence"), 1) : 0);
  };
  /** What the page lists on demand, as the text says it. */
  const listed = (version, whose) => {
    const by = new Map();
    for (const [r, property, value] of own.about(row(version), version)[whose]) by.set(r, [...(by.get(r) ?? []), `<${property}> ${exactText(value, true)}`]);
    return [...by.values()].map(statements);
  };
  for (const [branch, text] of Object.entries(cases)) {
    own.branch(branch, start);
    const before = own.update("sparql", branch, PREFIXES + text).version;
    const { version, triples } = own.accept(row(before), branch, "carol", 0.8);
    same(annotations(version).own, accepted(annotations(before).own), branch);
    same(annotations(version).others, annotations(before).others, branch);
    assert.ok(readsBack(own, version, FORMATS), branch);
    assert.equal(triples, cg.content(own.record(version).snapshot).parallel.length);
    assert.deepEqual([row(version).held.provenance.includes("carol"), row(version).held.confidence.map(Number).includes(0.8)], [true, true]);
    // A rejection takes the axiom's own annotations along, and no others.
    const rejected = own.reject(row(version), branch).version;
    same(annotations(rejected).others, annotations(version).others, branch);
    assert.deepEqual([annotations(rejected).holds, annotations(rejected).own, row(rejected).held, readsBack(own, rejected)], [false, [], null, true], branch);
    // The row has said how much of that it does not show, and whoever asks sees all of it.
    for (const at of [before, version, rejected]) {
      assert.equal(row(at).more, unseen(at), branch);
      for (const whose of ["own", "others"]) same(listed(at, whose), annotations(at)[whose].map(statements), branch);
    }
  }
  assert.ok(Object.keys(cases).some((branch) => annotations(own.head(branch).version).others.length === 3), "some reifiers stay");
  // The curators' steps are changes like these.
  own.update("sparql", "main", PREFIXES + cases["a second annotation"]);
  for (const { index } of own.pendingSteps("alice")) assert.ok(readsBack(own, own.applyStep("alice", index).version, FORMATS));
  assert.deepEqual(row(own.head("alice").version).held.provenance, ["alice"]);
  own.applyRepair(own.computeRepair(own.head().version));
  assert.ok(readsBack(own, own.head().version, FORMATS));
});

check("a row says how much more is said about its axiom, and the engine is asked no more for that", () => {
  const own = new Studio(cg, bundle).run();
  const { version: start } = own.head();
  const more = (version) => own.candidateTable(version).filter((r) => r.more).map((r) => [r.kind, r.source, r.more]);
  const asked = (version) => interrupted(own, 0, () => own.candidateTable(version));
  assert.deepEqual(more(start), [], "the aligner says nothing else");
  // One statement more about every axiom, in its edge, and then another one in triples.
  for (const [n, text] of [[1, 'INSERT { ?r attr:note "seen" }'], [2, "INSERT { ?a ?p ?b {| attr:reviewer <urn:person:dora> |} }"]]) {
    const { version } = own.update("sparql", "main", `${PREFIXES}${text} WHERE { ?r rdf:reifies <<( ?a ?p ?b )>> ; attr:provenance "aligner" }`);
    assert.deepEqual(more(version).map(([, , count]) => count), Array(studio.candidates.length).fill(n));
    assert.deepEqual(asked(version), asked(start));
  }
  // The repair says it of what it removes.
  const { removed, alignment } = own.computeRepair(own.head().version);
  assert.deepEqual(removed.map(({ index }) => alignment[index].more), m.errata.map(() => 2));
  // What is said in another graph is about another triple, and so is what is said of the pair as properties. A row
  // shows every confidence if none is a number.
  own.branch("other", start);
  const insert = (body) => more(own.update("sparql", "other", `${PREFIXES}INSERT DATA { ${body} }`).version);
  const axiom = (kind) => `<${TB}> owl:equivalent${kind} <${REGISTRY_TB}>`;
  assert.deepEqual(insert(`_:r rdf:reifies <<( ${axiom("Class")} )>> ; attr:note "here" . GRAPH <urn:g> { _:r attr:note "there" . ${axiom("Class")} {| attr:note "there" |} }`), [["class", TB, 1]]);
  assert.deepEqual(insert(`${axiom("Property")} {| attr:confidence "high", "low" ; attr:note "a", "b" |}`), [["class", TB, 1], ["property", TB, 2]]);
});

check("a term comes with its first triple and goes with its last one", () => {
  const own = new Studio(cg, bundle).run();
  const [clinic, registry] = [m.ontologies.clinic.namespace, m.ontologies.registry.namespace];
  const { digest } = own.head();
  const added = own.update("sparql", "main", `${PREFIXES}INSERT DATA { <${clinic}New> owl:equivalentClass <${registry}New> {| attr:matcher "manual"@en, "b" |} }`);
  const rejected = own.reject(own.alignmentOf(added.version).find((r) => r.source === `${clinic}New`));
  assert.equal(rejected.digest, digest, "as if it had never been there");
  assert.ok(readsBack(own, rejected.version));
  // The ends of the triples that go, one of them its own neighbor, in a step of a scenario.
  own.change("main", { add: [["urn:a", "urn:p", "urn:a"], ["urn:b", "urn:p", "urn:c"], ["urn:c", "urn:p", "urn:d"]] }, "add");
  own.change("main", { remove: [["urn:a", "urn:p", "urn:a"], ["urn:b", "urn:p", "urn:c"]], add: [["urn:b", "urn:q", "urn:d"]] }, "change");
  assert.deepEqual(cg.query(own.head().snapshot, "MATCH (n) WHERE id(n) STARTS WITH 'urn:' RETURN id(n) ORDER BY id(n)").rows.flat(), ["urn:b", "urn:c", "urn:d"]);
  assert.ok(readsBack(own, own.head().version));
  // Whoever accepts a correspondence brings back an entity of which every triple has been deleted.
  const { source, target } = own.candidates.find((c) => own.inReference(c));
  const gone = own.update("sparql", "main", [source, target].flatMap((id) => [`DELETE WHERE { <${id}> ?p ?o }`, `DELETE WHERE { ?s ?p <${id}> }`]).join(" ; "));
  const ends = (version) => cg.query(own.record(version).snapshot, "MATCH (n) WHERE id(n) IN $ids RETURN id(n) ORDER BY id(n)", { ids: [source, target] }).rows.flat();
  assert.deepEqual(ends(gone.version), []);
  const back = own.accept(own.candidateTable(gone.version).find((r) => r.source === source && r.target === target), "main", "carol");
  assert.deepEqual([ends(back.version), readsBack(own, back.version, FORMATS)], [sorted([source, target]), true]);
  const again = own.reject(own.alignmentOf(back.version).find((r) => r.source === source));
  assert.deepEqual([ends(again.version), readsBack(own, again.version, FORMATS)], [[], true]);
});

check("a rejection takes thousands of annotations along in about the time that it took to write them", () => {
  const own = new Studio(cg, bundle).run();
  const { version: start } = own.head();
  const row = (version) => own.candidateTable(version).find((r) => r.source === TB && r.kind === "class");
  own.branch("plain");
  const { digest } = own.reject(row(start), "plain");
  const values = Array.from({ length: 16000 }, (_, i) => `"note ${i}"`).join(", ");
  /** How often the time of the update that wrote the values goes into that of the rejection. */
  const ratio = (attempt) => {
    own.branch(attempt, start);
    const [written, writing] = timed(() => own.update("sparql", attempt, `INSERT DATA { <${TB}> <${EQUIVALENT_CLASS}> <${REGISTRY_TB}> {| <urn:note> ${values} |} }`));
    const [rejected, rejecting] = timed(() => own.reject(row(written.version), attempt));
    assert.equal(rejected.digest, digest, "every value goes, and every term that only they had");
    return rejecting / writing;
  };
  // It is about 1. The search for such terms took the square of their number once, and 12 times as long.
  assert.ok(["first", "second", "third"].some((attempt) => ratio(attempt) < 5));
});

check("a pair that is equivalent as classes and as properties is two correspondences", () => {
  const own = new Studio(cg, bundle).run();
  const count = ({ true_positives: tp, false_positives: fp, false_negatives: fn }) => [tp, fp, fn];
  const alone = own.head();
  const score = count(own.evaluate(alone.version));
  const both = own.update("sparql", "main", `${PREFIXES}INSERT DATA { <${TB}> owl:equivalentProperty <${REGISTRY_TB}> {| attr:provenance "dora" ; attr:confidence 0.4 |} }`);
  assert.deepEqual([both.alignment.row_count, both.feed.added.map((r) => r.slice(0, 3)), both.feed.removed], [alone.alignment.row_count + 1, [[TB, REGISTRY_TB, "property"]], []]);
  assert.deepEqual(count(own.evaluate(both.version)), [score[0], score[1] + 1, score[2]], "the reference has the classes only");
  assert.ok(own.computeRepair(both.version).alignment.some((c) => c.kind === "property" && c.source === TB));
  const pair = (version) => own.candidateTable(version).filter((r) => r.source === TB && r.target === REGISTRY_TB);
  assert.deepEqual(pair(both.version).map((r) => [r.kind, r.held.provenance, r.reference]), [["class", ["aligner"], true], ["property", ["dora"], false]]);
  // Rejecting takes the axiom of the row, in either order.
  for (const order of [["class", "property"], ["property", "class"]]) {
    const branch = order.join("-");
    own.branch(branch, both.version);
    const left = new Set(order);
    for (const kind of order) {
      const rec = own.reject(pair(own.head(branch).version).find((r) => r.kind === kind), branch);
      left.delete(kind);
      const held = (k) => own.query("sparql", rec.version, `${PREFIXES}ASK { <${TB}> owl:equivalent${k === "class" ? "Class" : "Property"} <${REGISTRY_TB}> }`).rows[0][0];
      assert.deepEqual([held("class"), held("property")], [left.has("class"), left.has("property")]);
      assert.deepEqual(pair(rec.version).filter((r) => r.held).map((r) => r.kind), [...left]);
      assert.deepEqual([rec.alignment.row_count, rec.alignment.mode, rec.message.endsWith("(as properties)")], [alone.alignment.row_count - 1 + left.size, "incremental", kind === "property"]);
      assert.deepEqual(count(own.evaluate(rec.version)), [score[0] - !left.has("class"), score[1] + left.has("property"), score[2] + !left.has("class")]);
      assert.equal(own.exportText(rec.version, "ntriples").data.split("\n").filter((line) => line.startsWith(`<${TB}> `) && line.includes("equivalent")).length, left.size);
      assert.ok(readsBack(own, rec.version));
    }
  }
  // The same for accepting: the axiom is one of the row's kind.
  const { source, target } = m.reference.find((r) => r.kind === "property");
  const row = () => own.candidateTable(own.head().version).find((r) => r.kind === "property" && r.source === source && r.target === target);
  assert.equal(count(own.evaluate(own.reject(row()).version))[0], score[0] - 1);
  const accepted = own.accept(row(), "main", "carol");
  assert.deepEqual(statements(own, accepted.version, source, EQUIVALENT_PROPERTY, target).filter(([, p]) => p === `${ATTR}provenance`).map(([, , who]) => who), ['"carol"']);
  assert.deepEqual(statements(own, accepted.version, source, EQUIVALENT_CLASS, target), []);
  assert.equal(count(own.evaluate(accepted.version))[0], score[0]);
});

check("SHACL and Datalog agree on the diagnoses that lead to no disease", () => {
  const v = main().version;
  const [example] = QUERY_BACKENDS.find((b) => b.id === "datalog").examples(m);
  const result = studio.query("datalog", v, example.text, {}, example.show);
  assert.equal(result.relation, "unexplained");
  const shacl = studio
    .validation(v)
    .results.filter((x) => x.path === DIAGNOSIS && x.constraint_component === `${SH}NodeConstraintComponent`)
    .map((x) => `${x.focus_node} ${x.value}`);
  assert.ok(shacl.length > 0);
  assert.deepEqual(sorted(result.rows.map(([c, d]) => `${c} ${d}`)), sorted(shacl));
  const tbCase = cg
    .query(main().snapshot, "MATCH (c)-[r]->(d) WHERE r[$dx] IS NOT NULL AND id(d) = $tb RETURN id(c) ORDER BY id(c) LIMIT 1", {
      dx: DIAGNOSIS,
      tb: errata("tuberculosis").classes[1],
    })
    .rows[0][0];
  const reach = studio.query("datalog", v, example.text, {}, "reach");
  const steps = studio.explainFact(reach, [errata("tuberculosis").classes[1], m.roots.disease]);
  assert.ok(steps && steps[0].kind === "rule" && acyclic(steps));
  assert.ok(tbCase.startsWith("http://cases.example/case/"));
  cg.release([], [result.index, reach.index]);
});

check("a diagnosis can be a root or a chapter itself, for every engine", () => {
  const own = new Studio(cg, bundle).run();
  const { disease, injury } = m.roots;
  const chapter = [...own.sources.clinicVocabulary.parents].find(([iri, above]) => above.includes(disease) && own.alignmentOf(own.head().version).some((r) => r.source === iri))[0];
  const example = (id, i) => {
    const { text, show } = QUERY_BACKENDS.find((b) => b.id === id).examples(m)[i];
    const { rows, index } = own.query(id, own.head().version, text, {}, show);
    if (index !== undefined) cg.release([], [index]);
    return sorted(rows.map((row) => row.join(" ")));
  };
  /** The two examples by a search along the triples: every code leads to itself, and on from there. */
  const search = () => {
    const { parallel } = cg.content(own.head().snapshot);
    const steps = new Map();
    const step = (from, to) => steps.set(from, [...(steps.get(from) ?? []), to]);
    for (const { u, key, v } of parallel) {
      if ([SUBCLASS, EQUIVALENT_CLASS].includes(key)) step(u, v);
      if (key === EQUIVALENT_CLASS) step(v, u);
    }
    const reached = (code) => {
      const found = new Set([code]);
      for (const at of found) for (const next of steps.get(at) ?? []) found.add(next);
      return found;
    };
    const coded = parallel.filter((e) => e.key === DIAGNOSIS).map((e) => [e.u, e.v, reached(e.v)]);
    const chapters = parallel.filter((e) => e.key === SUBCLASS && e.v === disease).map((e) => e.u);
    return {
      unexplained: sorted(coded.filter(([, , to]) => !to.has(disease) && !to.has(injury)).map(([c, d]) => `${c} ${d}`)),
      chapters: sorted(chapters.map((ch) => `${ch} ${new Set(coded.filter(([, , to]) => to.has(ch)).map(([c]) => c)).size}`)),
    };
  };
  const agree = () => {
    const { unexplained, chapters } = search();
    const shacl = own.validation(own.head().version).results.filter((x) => x.path === DIAGNOSIS && x.constraint_component === `${SH}NodeConstraintComponent`);
    assert.deepEqual([example("datalog", 0), example("sparql", 0), sorted(shacl.map((x) => `${x.focus_node} ${x.value}`))], [unexplained, unexplained, unexplained]);
    assert.deepEqual(example("datalog", 1), chapters);
    return [unexplained, chapters.find((row) => row.startsWith(`${chapter} `))];
  };
  const codes = { disease, injury, chapter, unknown: "urn:no-such-code" };
  own.update("sparql", "main", `INSERT DATA { ${Object.entries(codes).map(([name, code]) => `<urn:case:${name}> a <http://cases.example/ns#Case> ; <${DIAGNOSIS}> <${code}>`).join(" . ")} }`);
  const before = agree();
  assert.deepEqual(before[0].filter((row) => row.startsWith("urn:")), ["urn:case:unknown urn:no-such-code"]);
  // Without their correspondences, no detour leads from them back to themselves.
  for (const root of [disease, injury, chapter]) own.reject(own.alignmentOf(own.head().version).find((r) => r.source === root));
  const after = agree();
  assert.deepEqual(after[0].filter((row) => row.startsWith("urn:")), ["urn:case:unknown urn:no-such-code"]);
  assert.ok(Number(after[1].split(" ")[1]) >= 1, "the case that names the chapter counts for it");
});

check("query backends: Cypher examples run, SPARQL is enabled exactly when the engine has it", () => {
  const v = main().version;
  const backends = studio.backends();
  assert.deepEqual(backends.map((b) => b.id), ["cypher", "datalog", "sparql"]);
  assert.equal(backends.find((b) => b.id === "sparql").enabled, engineSupports(cg, "sparql_query"));
  for (const example of backends.find((b) => b.id === "cypher").examples) {
    const out = studio.query("cypher", v, example.text, example.params);
    assert.ok(Array.isArray(out.rows) && out.columns.length > 0, example.title);
  }
  const curated = studio.query("cypher", v, backends[0].examples[1].text, backends[0].examples[1].params);
  assert.ok(curated.rows.some((r) => r[2] === "alice") && curated.rows.some((r) => r[2] === "bob"));
  assert.throws(() => studio.query("cypher", v, "MATCH (n RETURN n"), (e) => e.name === "QuerySyntaxError");
});

check("parameters typed as JSON are as exact as the literals of a query, watched or not", () => {
  const v = main().version;
  for (const [n, next] of [["9007199254740993", "9007199254740992"], ["-9007199254740993", "-9007199254740992"], ["9223372036854775807", "9223372036854775806"], ["-9223372036854775808", "-9223372036854775807"]]) {
    const params = parseParams(`{"x": ${n}, "nested": {"list": [0, ${n}]}}`);
    const text = `RETURN $x = ${n} AS same, $nested.list[1] = ${n} AS deep, $x = ${next} AS other`;
    assert.deepEqual(studio.query("cypher", v, text, params).rows, [[true, true, false]], n);
    const watch = studio.startWatch("main", text, params);
    assert.deepEqual(cg.call("index_read", { index: watch.index.index }).rows, [[true, true, false]], `${n}, watched`);
    studio.stopWatch();
  }
  assert.deepEqual(studio.query("cypher", v, "RETURN toString($a), toString($b)", parseParams('{"a": 1.0, "b": 1}')).rows, [["1.0", "1"]]);
  assert.deepEqual(parseParams(" \n"), {});
  for (const bad of ["[1]", "3", "1.0", "null", '"x"']) assert.throws(() => parseParams(bad), /must be a JSON object/, bad);
  for (const bad of ["{", "{} x", '{"x": 1, "x": 2}', "{x: 1}"]) assert.throws(() => parseParams(bad), /not valid JSON/, bad);
});

check("JSON parameters are RDF terms for SPARQL, as if written in its text: queries, updates, watches and histories", () => {
  // JSON, and the same value as SPARQL writes it.
  const values = [
    ["9007199254740993", "9007199254740993"], ["-9223372036854775808", "-9223372036854775808"], ["18446744073709551617", "18446744073709551617"], ["0", "0"],
    ["1.0", "1.0E0"], ["-0.0", "-0.0E0"], ["0.1", "1.0E-1"], ["1e21", "1.0E21"], ["true", "true"], ["false", "false"],
    ['"\\"9\\""', '"9"'], ['"\\"9\\"@en"', '"9"@en'], ['"urn:o"', "<urn:o>"],
  ];
  const own = bare();
  for (const [json, written] of values) {
    const params = parseParams(`{"x": ${json}}`);
    const { version } = own.update("sparql", "main", `INSERT DATA { <urn:s> <urn:p> ${written} }`);
    const query = "SELECT ?x { <urn:s> <urn:p> ?x }";
    const [[id]] = own.query("sparql", version, query).rows;
    assert.deepEqual(own.query("sparql", version, query, params).rows, [[id]], json);
    assert.deepEqual(own.queryHistory("sparql", version, query, params).spans.map(({ row, since, until }) => [row, since, until]), [[[id], version, null]], json);
    const watch = own.startWatch("main", query, params, "sparql");
    own.update("sparql", "main", "DELETE DATA { <urn:s> <urn:p> ?x }".replace("?x", written));
    own.update("sparql", "main", "INSERT DATA { <urn:s> <urn:p> ?x }", "again", params);
    assert.deepEqual(watch.feed.map(({ added, removed }) => [added, removed]), [[[], [[id]]], [[[id]], []]], json);
    own.update("sparql", "main", "DELETE DATA { <urn:s> <urn:p> ?x }", "gone", params);
    assert.deepEqual(own.query("sparql", own.head().version, query).rows, [], json);
  }
  const { version } = own.head();
  for (const none of ["null", "[1]", '{"n": 1}']) assert.throws(() => own.query("sparql", version, "ASK {}", parseParams(`{"x": ${none}}`)), /the parameter x .* RDF term/, none);
});

check("an answer keeps the type of its numbers, and its exact text is a parameter that is the same", () => {
  const v = main().version;
  // Literals of the query and parameters from the form, alone and inside of collections.
  const values = ["1", "1.0", "-0.0", "0", "9007199254740992", "9007199254740992.0", "[1, 1.0, [2.0, 2]]", '{"list": [-0.0, 0], "n": 3, "x": 3.0}'];
  const literals = values.map((text) => text.replaceAll('"', ""));
  const { rows, columns } = studio.ask("cypher", v, `RETURN ${literals.join(", ")}`);
  assert.deepEqual([rows[0].map((x) => exactText(x)), columns.length], [values, values.length]);
  for (const [i, text] of values.entries()) {
    const params = parseParams(`{"value": ${text}}`);
    assert.equal(exactText(studio.ask("cypher", v, "RETURN $value", params).rows[0][0]), text);
    if (i < 4) assert.deepEqual(studio.ask("cypher", v, "RETURN toString($value)", params).rows, [[text]], "the engine's own word for it");
  }
  assert.deepEqual(studio.ask("cypher", v, "UNWIND [1, 1.0] AS x RETURN x").rows.map(([x]) => typeof x), ["number", "object"]);
  studio.forget();
});

check("literals with one text stay apart, and only literals are read as such", () => {
  const v = main().version;
  const tag = (id) => literalTag(parseLiteral(id), studio.prefixes);
  const terms = ['"test"@en', '"test"@ja', '"test"@ar', '"test"@ar--rtl', '"test"@ar--ltr', '"test"', '"test"^^<urn:code>', '"test"^^<http://www.w3.org/2001/XMLSchema#token>'];
  assert.deepEqual(terms.map(tag), ["@en", "@ja", "@ar", "@ar--rtl", "@ar--ltr", "", "^^<urn:code>", "^^xsd:token"]);
  const answer = studio.ask("sparql", v, `SELECT ?v WHERE { VALUES ?v { ${terms.filter((x) => !x.includes("--")).join(" ")} UNDEF <urn:test> } }`);
  assert.ok(answer.rdf);
  assert.deepEqual([...answer.literals], answer.rows.flat().filter((x) => x?.startsWith('"')));
  assert.deepEqual(answer.rows.map(([x]) => exactText(x, true)), [...terms.filter((x) => !x.includes("--")), "UNDEF", "<urn:test>"]);
  // The clinic's label "Lung" is a node of the version; a text of the query that looks like a
  // literal, or only begins like one, is not.
  const label = "MATCH (c)-[r]->(l) WHERE id(c) = $c AND r[$p] IS NOT NULL RETURN id(l) AS label, '\"no such node\"@en' AS text, '\"quoted\" text' AS quoted";
  const cypher = studio.ask("cypher", v, label, { c: `${m.ontologies.clinic.namespace}Lung`, p: "http://www.w3.org/2000/01/rdf-schema#label" });
  assert.deepEqual([cypher.rdf, [...cypher.literals]], [false, [cypher.rows[0][0]]]);
  assert.equal(parseLiteral(cypher.rows[0][0]).value, "Lung");
  // In full, with every digit, and a text in quotes unlike the literal.
  const [numbers] = studio.ask("cypher", v, `RETURN 0.0001 AS rate, 0.1 + 0.2 AS sum, 9007199254740993 AS big, [1, 'x'] AS list, '"test"@en' AS text, null AS none`).rows;
  assert.deepEqual(numbers.map((x) => exactText(x)), ["0.0001", "0.30000000000000004", "9007199254740993", '[1, "x"]', '"\\"test\\"@en"', "null"]);
  // A text that only begins like a literal is an answer like any other.
  const texts = studio.ask("cypher", v, "UNWIND $texts AS text RETURN text", { texts: ALMOST });
  assert.deepEqual([texts.rows.flat(), texts.literals.size], [ALMOST, 0]);
  studio.forget();
});

check("a SPARQL answer writes a literal as the engine does, with every escape", () => {
  const codes = [...Array(0x81).keys(), 0xe9, 0xfffd, 0xfffe, 0xffff, 0x1f600];
  const data = `<urn:s> <urn:p> "${codes.map((code) => `\\U${code.toString(16).padStart(8, "0")}`).join("")}"@en .`;
  const { snapshot } = cg.call("rdf_parse", { data, format: "turtle" });
  const [[id]] = cg.query(snapshot, "MATCH (s)-[r]->(o) RETURN id(o)").rows;
  const [[term]] = QUERY_BACKENDS.find((b) => b.id === "sparql").run(cg, snapshot, "SELECT ?o { ?s ?p ?o }").rows;
  assert.equal(term, id);
  assert.equal(parseLiteral(term).value, String.fromCodePoint(...codes));
  cg.release([snapshot]);
});

check("SPARQL: JSON bindings become node IDs, and three engines agree on the uncoded diagnoses", () => {
  assert.equal(termOfBinding({ type: "uri", value: "http://ex/a" }), "http://ex/a");
  assert.equal(termOfBinding({ type: "bnode", value: "b0" }), "_:b0");
  assert.equal(termOfBinding({ type: "literal", value: 'say "hi"\n', "xml:lang": "en" }), '"say \\"hi\\"\\n"@en');
  assert.equal(termOfBinding({ type: "literal", value: "41", datatype: "http://www.w3.org/2001/XMLSchema#integer" }), '"41"^^<http://www.w3.org/2001/XMLSchema#integer>');
  assert.equal(termOfBinding({ type: "literal", value: "x", datatype: "http://www.w3.org/2001/XMLSchema#string" }), '"x"');
  assert.equal(termOfBinding(undefined), null);
  assert.equal(parseLiteral(termOfBinding({ type: "literal", value: 'a\\b"c' })).value, 'a\\b"c');
  const sparql = studio.backends().find((b) => b.id === "sparql");
  assert.ok(sparql.enabled, "this engine has SPARQL");
  const v = main().version;
  const [uncoded, byCurator] = sparql.examples;
  const rows = studio.query("sparql", v, uncoded.text).rows.map(([c, d]) => `${c} ${d}`);
  const [datalog] = QUERY_BACKENDS.find((b) => b.id === "datalog").examples(m);
  const facts = studio.query("datalog", v, datalog.text, {}, datalog.show);
  assert.deepEqual(sorted(rows), sorted(facts.rows.map(([c, d]) => `${c} ${d}`)));
  cg.release([], [facts.index]);
  // Annotations are statements of reifiers to SPARQL: count the correspondences by provenance, and nothing
  // that has a provenance otherwise.
  const { version } = studio.update("sparql", "main", `${PREFIXES}INSERT DATA { <urn:r> rdf:reifies <urn:notATriple>, <<( <urn:a> owl:equivalentClass <urn:b> )>> ; attr:provenance "nobody" }`);
  for (const at of [v, version]) {
    const counts = studio.query("sparql", at, byCurator.text).rows.map(([who, n]) => [parseLiteral(who).value, Number(parseLiteral(n).value)]);
    const held = studio.alignmentOf(at).flatMap((r) => r.provenance);
    assert.deepEqual(sorted(counts.map(String)), sorted([...new Set(held)].map((who) => `${who},${held.filter((x) => x === who).length}`)));
  }
  studio.undo(version);
  assert.throws(() => studio.query("sparql", v, "SELECT ?x WHERE { ?x"), (e) => e.name === "QuerySyntaxError");
});

check("the examples about curators name them for axioms, wherever the annotations are, and once for each", () => {
  const own = new Studio(cg, bundle).run();
  const [clinic, registry] = [m.ontologies.clinic.namespace, m.ontologies.registry.namespace];
  /** Who is named for which axiom between the two ontologies, by the lines of the text: a set of `axiom by name`. */
  const named = () => {
    const lines = own.exportText(own.head().version, "ntriples").data.trimEnd().split("\n");
    const axioms = new Set(lines.filter((line) => [EQUIVALENT_CLASS, EQUIVALENT_PROPERTY].some((axiom) => line.startsWith(`<${clinic}`) && line.includes(`> <${axiom}> <${registry}`))).map((line) => line.slice(0, -2)));
    const about = new Map();
    const pairs = new Set();
    for (const [property, note] of [[`${RDF}reifies`, (r, term) => axioms.has(term.slice(4, -4)) && about.set(r, [...(about.get(r) ?? []), term.slice(4, -4)])], [`${ATTR}provenance`, (r, who) => (about.get(r) ?? []).forEach((axiom) => pairs.add(`${axiom} by ${who}`))]]) {
      for (const line of lines) {
        const [reifier, rest] = line.split(` <${property}> `);
        if (rest) note(reifier, rest.slice(0, -2));
      }
    }
    return pairs;
  };
  const example = (id, title) => {
    const { text, params = {} } = own.backends().find((b) => b.id === id).examples.find((e) => e.title.startsWith(title));
    return own.query(id, own.head().version, text, params).rows;
  };
  const compare = () => {
    const pairs = [...named()];
    const counts = new Map();
    for (const pair of pairs) counts.set(pair.split(" by ")[1], (counts.get(pair.split(" by ")[1]) ?? 0) + 1);
    assert.deepEqual(sorted(example("sparql", "Correspondences by curator").map(([who, n]) => `${exactText(who, true)} ${parseLiteral(n).value}`)), sorted([...counts].map((x) => x.join(" "))));
    // An edge gives the text of a name, a triple its term. Whoever gives two confidences has two rows.
    const term = (who) => (who.startsWith('"') ? who : who.startsWith("urn:") ? `<${who}>` : `"${who}"`);
    const curated = new Set(example("cypher", "Correspondences a curator wrote").map(([source, target, who, , axiom]) => `<${source}> <${axiom}> <${target}> by ${term(who)}`));
    assert.deepEqual(sorted(curated), sorted(pairs.filter((pair) => !pair.endsWith(' by "aligner"'))));
    return [pairs.length, curated.size];
  };
  const axiom = `<${TB}> owl:equivalentClass <${REGISTRY_TB}>`;
  const found = studio.candidates.length;
  assert.deepEqual(compare(), [found, 0]);
  for (const [body, all, curated] of [
    [`${axiom} {| attr:provenance "aligner" |}`, 0, 0], // the same one again
    [`${axiom} {| attr:provenance "Dora" ; attr:confidence 0.5 |}`, 1, 1],
    [`${axiom} ~ <urn:claim> {| attr:provenance <urn:person:erin>, "Fred"@en, "Dora" |}`, 3, 3],
    // Axioms of other entities, or the other way round, are none of the alignment.
    [`<urn:local:A> owl:equivalentClass <urn:local:B> {| attr:provenance "aligner" |}`, 3, 3],
    [`<${REGISTRY_TB}> owl:equivalentClass <${TB}> {| attr:provenance "aligner" |} . <${TB}> owl:equivalentClass <${clinic}Injury> {| attr:provenance "gil" |}`, 3, 3],
    // A text that reads like the name of an entity is none.
    [`<${clinic}Lung> owl:equivalentClass "${REGISTRY_TB}", "${REGISTRY_TB}"@en {| attr:provenance "gil" |}`, 3, 3],
    // Nor is an axiom that does not hold.
    [`[] rdf:reifies <<( <${clinic}Lung> owl:equivalentClass <${REGISTRY_TB}> )>> ; attr:provenance "gil"`, 3, 3],
    [`<${TB}> owl:equivalentProperty <${REGISTRY_TB}> {| attr:provenance "aligner" |} {| attr:provenance "Dora" |}`, 5, 4],
  ]) {
    own.update("sparql", "main", `${PREFIXES}INSERT DATA { ${body} }`);
    assert.deepEqual(compare(), [found + all, curated], body);
  }
  own.accept(own.alignmentOf(own.head().version).find((r) => r.source === `${clinic}Injury`), "main", "carol", 0.7);
  assert.deepEqual(compare(), [found + 5, 5]);
  const said = example("cypher", "Correspondences a curator wrote");
  assert.deepEqual(["carol", '"Dora"'].map((who) => said.filter((row) => row[2] === who).map((row) => row[3])), [[0.7], [`"0.5"^^<${XSD}decimal>`, null, null]]);
  // A name with quotes of its own is not that of the aligner, neither in an edge nor in a triple.
  for (const more of ['attr:provenance "\\"aligner\\""', '<urn:note> "extra"']) {
    own.update("sparql", "main", `${PREFIXES}INSERT DATA { <${clinic}Lung> owl:equivalentClass <${registry}quoted> {| ${more} |} }`);
    assert.equal(example("cypher", "Correspondences a curator wrote").length, said.length + 1, more);
  }
  // The other example is the standing query, which reads the edges. It says so.
  const [standing] = own.backends().find((b) => b.id === "cypher").examples;
  assert.equal(standing.text, ALIGNMENT_QUERY);
  assert.match(standing.title, /edge/);
  assert.match(standing.text, /^\/\/ .*SPARQL/m);
});

check("a SPARQL variable can have any name, bound or not", () => {
  // Every object of JavaScript has members with these names, the first one aside.
  for (const name of ["x", "constructor", "toString", "valueOf", "hasOwnProperty", "__proto__"]) {
    const { columns, rows, rdf } = studio.ask("sparql", main().version, `SELECT ?${name} ?other WHERE { VALUES ?other { 1 } VALUES ?${name} { UNDEF "text"@en <urn:a> } }`);
    const one = '"1"^^<http://www.w3.org/2001/XMLSchema#integer>';
    assert.deepEqual([columns, rows], [[name, "other"], [[null, one], ['"text"@en', one], ["urn:a", one]]], name);
    assert.deepEqual(rows.map(([x]) => exactText(x, rdf)), ["UNDEF", '"text"@en', "<urn:a>"], name);
    const optional = `SELECT * WHERE { VALUES ?subject { <urn:s> } OPTIONAL { ?subject <urn:no-such> ?${name} } }`;
    const answer = studio.ask("sparql", main().version, optional);
    assert.deepEqual(answer.rows, [answer.columns.map((column) => (column === "subject" ? "urn:s" : null))], name);
  }
  studio.forget();
});

check("a SPARQL update is one commit, and the validator re-checks only the cases it touched", () => {
  const sparql = studio.backends().find((b) => b.id === "sparql");
  const fixIds = sparql.examples.find((e) => e.update && e.text.includes("caseId"));
  const bad = m.data_errors.filter((e) => e.kind === "bad_case_id").map((e) => e.focus);
  const before = main();
  const handles = cg.call("handles");
  assert.throws(() => studio.update("sparql", "main", "DELETE DATA { <http://ex/a> <http://ex/b> }"), (e) => e.name === "QuerySyntaxError");
  assert.equal(main().version, before.version, "a failing update commits nothing");
  assert.deepEqual(cg.call("handles"), handles);
  const rec = studio.update("sparql", "main", fixIds.text, "Fix malformed case IDs");
  assert.equal(rec.parentVersion, before.version);
  assert.deepEqual([rec.update.operations, rec.update.deleted, rec.update.inserted], [1, bad.length, bad.length]);
  assert.equal(rec.validator.mode, "incremental");
  assert.equal(rec.validator.stats.affected_focus_nodes, bad.length);
  const pattern = (v) => studio.validation(v).results.filter((x) => x.constraint_component === `${SH}PatternConstraintComponent`).length;
  assert.equal(pattern(before.version), bad.length);
  assert.equal(pattern(rec.version), 0);
  assert.deepEqual([rec.feed.added, rec.feed.removed], [[], []], "the alignment did not change");
  assert.equal(rec.reasoner.mode, "incremental");
  for (const iri of bad) assert.match(studio.cg.query(rec.snapshot, "MATCH (c)-[r]->(i) WHERE id(c) = $c AND r[$k] IS NOT NULL RETURN id(i)", { c: iri, k: "http://cases.example/ns#caseId" }).rows[0][0], /^"C-\d{4}"$/);
  assert.throws(() => studio.update("cypher", "main", "CREATE (n)"), /no updates/);
});

check("a watched query reports the rows each later commit adds and removes", () => {
  const [example, curators] = studio.backends()[0].examples;
  studio.startWatch("main", example.text, example.params);
  const c = studio.candidates.find((x) => x.matcher === "synonym" && studio.inReference(x));
  const rec = studio.accept(c, "main", "dora", 0.8);
  const [entry] = studio.watch.feed;
  assert.equal(entry.version, rec.version);
  assert.equal(entry.literals.size, 0);
  assert.equal(entry.mode, "incremental");
  const row = (r) => [r[0], r[1], r[5]];
  assert.deepEqual([entry.added.map(row), entry.removed.map(row)], [[[c.source, c.target, "dora"]], [[c.source, c.target, "aligner"]]]);
  studio.startWatch("main", curators.text, curators.params);
  studio.accept(c, "main", "erin", 0.8);
  const [change] = studio.watch.feed;
  assert.deepEqual([change.added, change.removed].map((rows) => rows.map((r) => r.slice(0, 3))), [[[c.source, c.target, "erin"]], [[c.source, c.target, "dora"]]]);
  studio.stopWatch();
});

check("a text that only begins like a literal ends no watch", () => {
  const [text, other] = ['"\\Uffffffff"', '"\\uZZZZ"@en'];
  const query = "MATCH (n) WHERE id(n) = 'urn:new' RETURN $text AS text, [$other] AS list, $other AS other";
  studio.startWatch("main", query, { text, other });
  const came = studio.update("sparql", "main", 'INSERT DATA { <urn:new> <urn:p> "here"@en }');
  const went = studio.update("sparql", "main", 'DELETE DATA { <urn:new> <urn:p> "here"@en }');
  const { watch, stopped } = studio;
  assert.deepEqual([watch?.version, watch?.index.row_count, stopped], [went.version, 0, null]);
  const row = [text, [other], other];
  assert.deepEqual(watch.feed.map((f) => [f.version, f.added, f.removed, f.literals.size]), [[came.version, [row], [], 0], [went.version, [], [row], 0]]);
  studio.stopWatch();
});

/** Everything that says where a studio is: its history, branches, watched query and live handles. */
const standing = ({ order, versions, branches, watch } = studio) => ({
  order: [...order],
  versions: [...versions.keys()],
  branches: [...branches],
  watch: watch && [watch.version, watch.index.index, watch.feed.length],
  handles: cg.call("handles"),
});

/** A studio of its own, in which the repair is made and the curators have done their steps. */
function curated() {
  const own = new Studio(cg, bundle).run();
  own.applyRepair(own.computeRepair(own.head().version));
  for (const who of ["alice", "bob"]) for (const step of own.pendingSteps(who)) own.applyStep(who, step.index);
  return own;
}
/** `action` fails, and the studio stays as it was. */
function refused(own, action, message) {
  const before = standing(own);
  assert.throws(action, message);
  assert.deepEqual(standing(own), before);
}

check("a conflict is resolved between the versions that it was found between, or not at all", () => {
  const own = curated();
  own.merge("main", "alice");
  const [a, b] = errata("tuberculosis").classes;
  const about = `?r rdf:reifies <<( <${a}> <${EQUIVALENT_CLASS}> <${b}> )>>`;
  const sign = (branch, text) => own.update("sparql", branch, `PREFIX rdf: <${RDF}> DELETE { ?r <${ATTR}note> ?old } INSERT { ?r <${ATTR}note> "${text}" } WHERE { ${about} OPTIONAL { ?r <${ATTR}note> ?old } }`);
  const signed = (branch) => own.query("sparql", own.head(branch).version, `PREFIX rdf: <${RDF}> SELECT ?note { ${about} ; <${ATTR}note> ?note }`).rows.flat();
  const tried = [own.merge("main", "bob")];
  assert.deepEqual(own.movedSince(tried[0]), []);
  // The one branch, the other one, and both.
  for (const [i, branches] of [["bob"], ["main"], ["main", "bob"]].entries()) {
    for (const branch of branches) sign(branch, `${branch} ${i}`);
    for (const merge of tried) {
      for (const side of ["ours", "theirs"]) refused(own, () => own.resolve(merge, [side]), /merge again/);
    }
    assert.deepEqual(own.movedSince(tried.at(-1)), branches);
    for (const branch of branches) assert.deepEqual(signed(branch), [`"${branch} ${i}"`]);
    const again = own.merge("main", "bob");
    const [{ ours, theirs }] = again.conflicts;
    for (const [branch, { attrs }] of [["main", ours], ["bob", theirs]]) if (branches.includes(branch)) assert.equal(attrs.note, `${branch} ${i}`, "the new conflict shows it");
    tried.push(again);
  }
  // Every conflict wants a choice, of one of the two sides.
  for (const choices of [[], ["ours", "ours"], ["mine"], [undefined]]) refused(own, () => own.resolve(tried.at(-1), choices), /needs a choice/);
  // What an edge cannot hold is no part of the engine's conflict, but it belongs to its side.
  own.update("sparql", "bob", `PREFIX rdf: <${RDF}> INSERT { ?r <${ATTR}source> <urn:report> } WHERE { ${about} }`);
  const beside = own.merge("main", "bob");
  const [{ theirs }] = beside.conflicts;
  const [mine, others] = [beside.ours, beside.theirs].map(({ version }) => own.said(version, beside.conflicts)[0]);
  assert.deepEqual([theirs.attrs, asAttributes(others.own).map(([name, value]) => `${name} ${exactText(value)}`)], [{}, ["confidence 0.95", 'matcher "curator"', 'note "bob 2"', 'provenance "bob"', 'source {"@id": "urn:report"}']]);
  assert.deepEqual([asAttributes(mine.own).map(([name]) => name), mine.others, others.others], [["confidence", "matcher", "note", "provenance"], [], []]);
  own.undo(own.head("bob").version, "bob");
  tried.push(own.merge("main", "bob"));
  const { record } = own.resolve(tried.at(-1), ["theirs"]);
  assert.deepEqual([own.head("main"), signed("main"), signed("bob")], [record, ['"bob 2"'], ['"bob 2"']]);
  assert.deepEqual(own.alignmentOf(record.version).filter((r) => r.source === a).map((r) => [r.provenance, r.confidence]), [[["bob"], [0.95]]]);

  // Beside it, one side gives up a term that the other one uses. That is no conflict: the term goes with its
  // last triple and comes with the next one.
  own.update("sparql", "main", "INSERT DATA { <urn:x> <urn:p> <urn:y> }");
  own.branch("carol");
  sign("main", "main 3");
  own.update("sparql", "main", "DELETE DATA { <urn:x> <urn:p> <urn:y> }");
  sign("carol", "carol 3");
  own.update("sparql", "carol", "INSERT DATA { <urn:z> <urn:q> <urn:x> }");
  const merge = own.merge("main", "carol");
  assert.deepEqual(merge.conflicts.map((c) => [c.kind, c.edge]), [["attribute", [a, b]]]);
  const { version } = own.resolve(merge, ["theirs"]).record;
  assert.deepEqual(signed("main"), ['"carol 3"']);
  assert.deepEqual(own.query("sparql", version, "SELECT ?s ?o { { ?s <urn:p> ?o } UNION { ?s <urn:q> ?o } }").rows, [["urn:z", "urn:x"]]);
});

/** Runs `action` on a studio while the engine fails its `nth` call, one that releases something aside, and
 * returns the operations that were asked for. */
function interrupted(own, nth, action) {
  const asked = [];
  const passes = (op, answer) => {
    if (asked.push(op) === nth) throw new Error(`no ${op}`);
    return answer();
  };
  own.cg = Object.assign(Object.create(cg), {
    call: (op, fields) => passes(op, () => cg.call(op, fields)),
    merge: (...given) => passes("merge", () => cg.merge(...given)),
    release: (...handles) => cg.release(...handles),
  });
  try {
    action();
  } finally {
    own.cg = cg;
  }
  return asked;
}

check("a resolution is its commits and the merge, or nothing", () => {
  const [x, q] = [["urn:x", "urn:p", "urn:y"], ["urn:q", "urn:p", "urn:r"]];
  const own = bare();
  const reword = (word) => `DELETE { ?r ?p "base" } INSERT { ?r ?p "${word}" } WHERE { ?r ?p "base" }`;
  own.update("sparql", "main", 'INSERT DATA { <urn:x> <urn:p> <urn:y> {| <urn:source> "base" |} . <urn:q> <urn:p> <urn:r> {| <urn:note> "base" |} }');
  own.branch("alice");
  // On main, a triple goes with its terms. Its annotation stays there: triples about one that does not hold.
  own.update("sparql", "main", `DELETE WHERE { <urn:x> ?p ?o } ; DELETE { ?r <urn:note> "base" } INSERT { ?r <urn:note> "main" } WHERE { ?r <urn:note> "base" }`);
  own.update("sparql", "alice", reword("alice"));
  const [ours, theirs] = ["main", "alice"].map((branch) => own.head(branch).version);
  const about = (version) => [x, q].map((triple) => aboutTriple(own, version, triple));
  const terms = (version) => cg.query(own.record(version).snapshot, "MATCH (n) WHERE id(n) STARTS WITH 'urn:' RETURN id(n) ORDER BY id(n)").rows.flat();
  assert.deepEqual([terms(ours), terms(theirs)], [["urn:q", "urn:r"], ["urn:q", "urn:r", "urn:x", "urn:y"]]);
  for (const [i, sides] of [["ours", "ours"], ["ours", "theirs"], ["theirs", "ours"], ["theirs", "theirs"]].entries()) {
    const [into, from] = [`into ${i}`, `from ${i}`];
    own.branch(into, ours);
    own.branch(from, theirs);
    const merge = own.merge(into, from);
    assert.deepEqual(sorted(merge.conflicts.map((c) => c.edge[0])), ["urn:q", "urn:x"]);
    const choices = merge.conflicts.map((c) => sides[c.edge[0] === "urn:x" ? 0 : 1]);
    // The engine fails at every single call in turn. No branch moves, no version comes, nothing stays behind, and
    // the watched query sees nothing.
    own.startWatch(into, "MATCH (n) RETURN count(*) AS nodes");
    let asked;
    for (let nth = 1; !asked; nth++) {
      const before = standing(own);
      try {
        asked = interrupted(own, nth, () => own.resolve(merge, choices));
      } catch (e) {
        assert.match(e.message, /^no [a-z_]+$/);
        assert.deepEqual(standing(own), before, `call ${nth}, ${e.message}`);
      }
    }
    assert.deepEqual([asked.filter((op) => op === "apply_diff").length, asked.filter((op) => op === "merge").length], [new Set(sides).size, 1]);
    own.stopWatch();
    const { version } = own.head(into);
    const kept = sides.map((side, k) => about({ ours, theirs }[side])[k]);
    for (const v of [version, own.head(from).version]) assert.deepEqual([about(v), readsBack(own, v, FORMATS)], [kept, true], sides.join());
    assert.deepEqual(own.record(version).mergeOf[1], own.head(from).version);
    assert.deepEqual(terms(version), terms(sides[0] === "ours" ? ours : theirs));
  }
});

check("a side of a conflict is a triple with its own annotations, wherever a version keeps them", () => {
  const triple = ["urn:s", "urn:p", "urn:o"];
  const [text, reifies] = ["<urn:s> <urn:p> <urn:o>", "rdf:reifies <<( <urn:s> <urn:p> <urn:o> )>>"];
  for (const graph of [null, "urn:g"]) {
    const own = bare();
    const within = (body) => (graph ? `GRAPH <${graph}> { ${body} }` : body);
    const change = (gone, come, where = "") => `${PREFIXES}DELETE { ${within(gone)} } INSERT { ${within(come)} } WHERE { ${within(`?r ${reifies} ${where}`)} }`;
    const states = {
      "another word": change("?r <urn:note> ?n", '?r <urn:note> "other"', "; <urn:note> ?n"),
      "one word more": change("", '?r <urn:by> "somebody"'),
      "an IRI": change("", "?r <urn:source> <urn:report>"),
      "a second annotation": change("", `${text} {| <urn:note> "second" |}`),
      "no annotation": change("?r ?p ?o", "", "; ?p ?o"),
      "no triple": change(text, ""),
      "neither": change(`${text} . ?r ?p ?o`, "", "; ?p ?o"),
      "a name and another word": change("?r <urn:note> ?n", `?r <urn:note> "third" . <urn:claim> ${reifies} ; <urn:note> "mine"`, "; <urn:note> ?n"),
      "a name and no triple": change(text, `<urn:person> ${reifies} ; <urn:note> "withdrawn"`),
    };
    const start = own.update("sparql", "main", `INSERT DATA { ${within(`${text} {| <urn:note> "base" |}`)} }`).version;
    const versions = new Map(Object.entries(states).map(([name, body]) => (own.branch(name, start), [name, own.update("sparql", name, body).version])));
    const about = (version) => aboutTriple(own, version, triple, graph);
    let resolved = 0;
    for (const [one, ours] of versions) for (const [other, theirs] of versions) {
      for (const side of one === other ? [] : ["ours", "theirs"]) {
        const [into, from] = ["into", "from"].map((end) => `${end}: ${one}, ${other}, ${side}`);
        own.branch(into, ours);
        own.branch(from, theirs);
        const merge = own.merge(into, from);
        if (merge.record) continue;
        assert.deepEqual(merge.conflicts.map((c) => [c.edge, c.key]), [[[triple[0], triple[2]], graph ? `${triple[1]} ${graph}` : triple[1]]]);
        const { version } = own.resolve(merge, [side]).record;
        const kept = about({ ours, theirs }[side]);
        for (const v of [version, own.head(from).version]) {
          const said = about(v);
          assert.deepEqual([said.holds, unlabelled(said.own)], [kept.holds, unlabelled(kept.own)], from);
          assert.ok(readsBack(own, v), from);
        }
        assert.deepEqual(unlabelled(about(version).others), unlabelled([ours, theirs].flatMap((v) => about(v).others)), "what others say merges by itself");
        resolved++;
      }
    }
    assert.ok(resolved > 60, `${resolved} resolutions`);
  }
});

check("a merge is said to cause what neither of its two versions had, and no more", () => {
  const unsatisfiable = (own, version) => {
    const { index } = cg.call("index", { snapshot: own.record(version).snapshot, kind: "reasoner" });
    const { classes } = cg.call("index_read", { index, query: "unsatisfiable_classes" });
    cg.release([], [index]);
    return new Set(classes);
  };
  /** The effect of a merge, compared with fresh reasoners on the three versions. */
  const effect = (own, { version, mergeOf }) => {
    const { inputs, arisen, inherited, settled } = own.mergeEffect(version);
    const [now, ...before] = [version, ...mergeOf].map((v) => unsatisfiable(own, v));
    assert.deepEqual(inputs.map((x) => [x.version, new Set(x.unsatisfiable)]), mergeOf.map((v, i) => [v, before[i]]));
    assert.deepEqual(sorted(arisen), sorted([...now].filter((c) => before.every((x) => !x.has(c)))));
    assert.deepEqual(sorted(inherited.map(({ iri, from }) => [iri, ...from.map((x) => x.version)].join(" "))), sorted([...now].filter((c) => before.some((x) => x.has(c))).map((c) => [c, ...mergeOf.filter((_, i) => before[i].has(c))].join(" "))));
    assert.deepEqual(sorted(settled), sorted([...new Set(before.flatMap((x) => [...x]))].filter((c) => !now.has(c))));
    // Axioms of both versions meet in what has arisen: each has one that the other lacks.
    for (const iri of arisen) {
      const asserted = own.explainClass(version, iri).filter((s) => s.kind === "asserted" && s.relation === "triple").map((s) => s.fact.join(" "));
      for (const v of mergeOf) assert.ok(asserted.some((fact) => !contents(own, v).has(fact)), `${iri} needs more than ${v}`);
    }
    return [inputs.map((x) => `${x.branch} ${x.unsatisfiable.length}`), arisen.length, inherited.length, settled.length];
  };
  const contents = (own, version) => new Set(cg.content(own.record(version).snapshot).parallel.map((e) => `${e.u} ${e.key} ${e.v}`));
  const pneumonitis = m.scenario.bob.flatMap((s) => s.add ?? []).find((t) => t[1].endsWith("#disjointWith"))[0];
  // Before the repair, Alice's first step alone: her branch has fewer unsatisfiable classes than main, and
  // the merge has those.
  const early = new Studio(cg, bundle).run();
  early.applyStep("alice", 0);
  assert.deepEqual(effect(early, early.merge("main", "alice").record), [["main 8", "alice 6"], 0, 6, 2]);
  // Bob starts from there. What his first step is about is done; it goes through, and so do the others.
  const { digest } = early.head();
  assert.equal(early.applyStep("bob", 0).digest, digest);
  for (const who of ["alice", "bob"]) for (const step of early.pendingSteps(who)) early.applyStep(who, step.index);
  assert.deepEqual([early.pendingSteps("alice"), early.pendingSteps("bob")], [[], []]);
  assert.deepEqual(effect(early, early.merge("alice", "main").record), [["alice 6", "main 6"], 0, 6, 0], "the other way round");
  early.merge("main", "alice");
  // Now both work on: what has arisen stands beside what was there.
  const both = early.resolve(early.merge("main", "bob"), ["ours"]).record;
  assert.deepEqual(effect(early, both), [["main 6", "bob 2"], 2, 2, 4]);
  assert.ok(early.mergeEffect(both.version).arisen.includes(pneumonitis));
  // The scenario as it is told, after the repair.
  const own = curated();
  assert.deepEqual(effect(own, own.merge("main", "alice").record), [["main 0", "alice 0"], 0, 0, 0]);
  const told = own.resolve(own.merge("main", "bob"), ["ours"]).record;
  assert.deepEqual(effect(own, told), [["main 0", "bob 0"], 2, 0, 0]);
  assert.ok(own.mergeEffect(told.version).arisen.includes(pneumonitis));
});

check("a repair and a decision about a correspondence are ones about a version, too", () => {
  const own = new Studio(cg, bundle).run();
  const { version } = own.head();
  const repair = own.computeRepair(version);
  const removed = repair.removed.map(({ index }) => repair.alignment[index]);
  const row = (at, c) => own.candidateTable(at).find((r) => r.source === c.source && r.target === c.target);
  const [first, second] = removed;
  // A curator signs a correspondence that the repair would remove, and that somebody else looks at in the
  // version before.
  const signed = own.accept(first, "main", "carol", 0.7);
  refused(own, () => own.applyRepair(repair), /the repair is one of version .*, and main is at .*/);
  refused(own, () => own.reject(row(version, first)), /has changed .* since the version on display/);
  assert.deepEqual(row(signed.version, first).held.provenance, ["carol"]);
  // What has not changed since can be decided there, and what has changed at the head.
  own.reject(row(version, second));
  own.reject(row(own.head().version, first));
  assert.deepEqual([first, second].map((c) => row(own.head().version, c).held), [null, null]);
  // Accepting one that the version on display lacks and the head has would overwrite what the head says.
  const lacking = own.head().version;
  own.accept(row(lacking, second), "main", "dora", 0.6);
  for (const old of [row(lacking, second), second]) refused(own, () => own.accept(old, "main", "erin"), /has changed/);
  assert.equal(own.computeRepair(own.head().version).removed.length, 2);
  own.applyRepair(own.computeRepair(own.head().version));
  assert.equal(own.head().reasoner.unsatisfiable, 0);
});

check("a decision is one about all that is said about a correspondence, also what no column shows", () => {
  const own = new Studio(cg, bundle).run();
  const shown = own.head().version;
  const row = (version) => own.candidateTable(version).find((r) => r.source === TB && r.kind === "class");
  const [axiom, about] = [`<${TB}> owl:equivalentClass <${REGISTRY_TB}>`, `?r rdf:reifies <<( <${TB}> owl:equivalentClass <${REGISTRY_TB}> )>>`];
  const said = (branch) => statements(own, own.head(branch).version, TB, EQUIVALENT_CLASS, REGISTRY_TB);
  const columns = ({ confidence, matcher, provenance }) => [confidence, matcher, provenance];
  // None of these changes the three columns, and a decision would take most of them away.
  const changes = [
    ["an annotation", `INSERT DATA { ${axiom} {| attr:reviewReason "retained" |} }`],
    ["a statement of the annotation", `INSERT { ?r attr:note "checked"@en } WHERE { ${about} }`],
    ["another value", `INSERT { ?r attr:source <urn:report> } WHERE { ${about} }`],
    ["a reifier with a name", `INSERT DATA { ${axiom} ~ <urn:claim> {| attr:note "mine" |} }`],
    ["a statement about the annotation", `INSERT { << ?r attr:provenance ?who >> attr:note "by hand" } WHERE { ${about} ; attr:provenance ?who }`],
  ];
  for (const [branch, text] of changes) {
    own.branch(branch, shown);
    const { version } = own.update("sparql", branch, PREFIXES + text);
    assert.deepEqual(columns(row(version)), columns(row(shown)), branch);
    const before = said(branch);
    for (const decide of [() => own.reject(row(shown), branch), () => own.accept(row(shown), branch, "erin")]) refused(own, decide, /has changed .* since the version on display/);
    assert.deepEqual(said(branch), before, branch);
    assert.equal(row(own.reject(row(version), branch).version).held, null, `${branch}: whoever has seen it can decide`);
  }
  // The annotation of an axiom that is not there counts, too: whoever accepts the axiom takes the place of its author.
  own.branch("bare", shown);
  const bare = own.update("sparql", "bare", `${PREFIXES}DELETE { ${axiom} . ?r ?p ?o } WHERE { ${about} ; ?p ?o }`).version;
  const signed = own.update("sparql", "bare", `${PREFIXES}INSERT DATA { [] rdf:reifies <<( ${axiom} )>> ; attr:provenance "dora" }`).version;
  assert.deepEqual([bare, signed].map((version) => row(version).held), [null, null]);
  refused(own, () => own.accept(row(bare), "bare", "erin"), /has changed/);
  assert.deepEqual(row(own.accept(row(signed), "bare", "erin").version).held.provenance, ["erin"]);
  // What has come and gone again since, and what is about something else, is in nobody's way.
  own.undo(own.update("sparql", "main", PREFIXES + changes[0][1]).version);
  own.update("sparql", "main", `${PREFIXES}INSERT DATA { <${TB}> attr:note "elsewhere" }`);
  assert.equal(row(own.reject(row(shown)).version).held, null);
});

check("whoever accepts what is there already keeps what else is said about it", () => {
  const own = new Studio(cg, bundle).run();
  const [a, b] = errata("tuberculosis").classes;
  const about = (values) => `PREFIX rdf: <${RDF}> INSERT { ${values} } WHERE { ?r rdf:reifies <<( <${a}> <${EQUIVALENT_CLASS}> <${b}> )>> }`;
  own.update("sparql", "main", about(`?r <${ATTR}note> "seen"@en ; <${ATTR}votes> 3.0E0 ; <urn:when> "2026-12-27"^^<http://www.w3.org/2001/XMLSchema#date>`));
  const { attrs } = own.edge("main", a, b, EQUIVALENT_CLASS);
  assert.deepEqual(Object.keys(attrs).sort(), ["confidence", "matcher", "note", "provenance", "urn:when", "votes"]);
  for (const step of own.pendingSteps("alice").slice(0, 2)) own.applyStep("alice", step.index);
  const after = own.edge("alice", a, b, EQUIVALENT_CLASS).attrs;
  assert.deepEqual([after.provenance, after.matcher, Number(after.confidence)], ["alice", "curator", 1]);
  for (const name of ["note", "votes", "urn:when"]) assert.deepEqual(after[name], attrs[name], name);
});

/** Runs `action` while the engine fails the `nth` call after its commit, or after another operation. */
function broken(nth, action, after = ["commit", "sparql_update"]) {
  let left = null;
  const call = (op, fields) => {
    if (left !== null && --left === 0) throw new Error(`no ${op}`);
    const result = cg.call(op, fields);
    if (after.includes(op)) left = nth;
    return result;
  };
  studio.cg = { call, query: (snapshot, query, params = {}) => call("query", { snapshot, query, params }), content: (s) => cg.content(s), diff: (a, b) => cg.diff(a, b), release: (...handles) => cg.release(...handles) };
  try {
    return action();
  } finally {
    studio.cg = cg;
    assert.equal(left, 0, "the call that was to fail was made");
  }
}

check("a commit that an index cannot follow leaves nothing behind", () => {
  m.scenario.carol = [{ message: "a first step", add: [["urn:s", "urn:p", "urn:o"]] }];
  studio.startWatch("main", "MATCH (n) RETURN count(*) AS nodes");
  const actions = [
    () => studio.update("sparql", "main", "INSERT DATA { <urn:s> <urn:p> <urn:a> . }"),
    () => studio.reject(studio.candidates[0]),
    () => studio.applyStep("carol", 0), // starts a branch
  ];
  for (const action of actions) {
    const before = standing();
    for (const [i, op] of ["index_at", "index_at", "index_at", "standing_changes", "query"].entries()) {
      assert.throws(() => broken(i + 1, action), { message: `no ${op}` });
      assert.deepEqual(standing(), before, `call ${i + 1}`);
    }
    const rec = action();
    assert.deepEqual([studio.order.length, studio.head(rec.branch).version], [before.order.length + 1, rec.version], "nothing is in the way of the next try");
  }
  // The moves of the watched query come last: they end the watch, not the commit.
  for (const nth of [6, 7]) {
    studio.startWatch("main", "MATCH (n) RETURN count(*) AS nodes");
    const { handles } = standing();
    const rec = broken(nth, () => studio.reject(studio.candidates[nth]));
    assert.deepEqual([main().version, studio.watch, studio.stopped.at], [rec.version, null, rec.version]);
    assert.deepEqual(cg.call("handles"), { snapshots: handles.snapshots + 1, indexes: handles.indexes + 2 });
  }
  // Which strings of its rows are literals is a question for the display, which ends nothing.
  studio.startWatch("main", "MATCH (s)-[r]->(o) WHERE id(s) = 'urn:s' AND id(o) STARTS WITH '\"' RETURN id(o) AS value");
  const rec = broken(8, () => studio.update("sparql", "main", 'INSERT DATA { <urn:s> <urn:p> "here"@en }'));
  const [{ added, literals }] = studio.watch.feed;
  assert.deepEqual([studio.watch.version, added, literals.size], [rec.version, [['"here"@en']], 0]);
  studio.stopWatch();
});

check("no merge and no undo leaves a term without triples", () => {
  const own = new Studio(cg, bundle).run();
  // A year in which two patients were born is one literal. Two curators each take one of the statements.
  const years = "MATCH (p)-[r]->(y) WHERE r[$key] IS NOT NULL WITH id(y) AS year, collect(id(p)) AS born WHERE size(born) = 2 RETURN year, born ORDER BY year";
  const [[year, born]] = cg.query(own.head().snapshot, years, { key: "http://cases.example/ns#birthYear" }).rows;
  for (const [i, who] of ["alice", "bob"].entries()) {
    own.branch(who);
    own.update("sparql", who, `DELETE WHERE { <${born[i]}> ?p ${year} }`);
  }
  const first = own.merge("main", "alice").record;
  const both = own.merge("main", "bob").record;
  assert.ok(readsBack(own, both.version));
  assert.ok(own.checkReasoner(both.version).equal);
  assert.equal(own.undo(both.version).digest, first.digest, "the term is back with its triple");

  // Random commits, merges and undos of a studio without data, against sets of triples (`subject object`). The
  // three-way rule keeps what both sides have, and what one of them has added. The nodes are the ends of these
  // triples, and not what the rule would make of them.
  const small = bare();
  const subjects = ["urn:a", "urn:b", "urn:c"];
  const objects = [...subjects, '"one"', '"two"@en'];
  const every = subjects.flatMap((s) => objects.map((o) => `${s} ${o}`));
  const ends = (triples) => new Set([...triples].flatMap((t) => t.split(" ")));
  const threeWay = (base, ours, theirs) => new Set([...ours, ...theirs].filter((x) => (ours.has(x) && theirs.has(x)) || !base.has(x)));
  let state = 11;
  const random = (n) => {
    state = (state + 0x6d2b79f5) | 0;
    const x = Math.imul(state ^ (state >>> 15), 1 | state);
    return ((x ^ (x + Math.imul(x ^ (x >>> 7), 61 | x))) >>> 0) % n;
  };
  const model = new Map([[small.head().version, new Set()]]);
  /** How often a merge and an undo have taken a term that the rule would keep, and kept one that it would take. */
  const met = { merge: [0, 0], undo: [0, 0] };
  const change = (branch) => {
    const had = model.get(small.head(branch).version);
    const other = every.filter(() => random(4) === 0);
    const data = (triples) => triples.map((t) => t.split(" ").map((id) => exactText(id, true)).join(" <urn:p> ")).join(" . ");
    const rec = small.update("sparql", branch, `DELETE DATA { ${data(other.filter((t) => had.has(t)))} } ; INSERT DATA { ${data(other.filter((t) => !had.has(t)))} }`);
    model.set(rec.version, new Set(every.filter((t) => had.has(t) !== other.includes(t))));
  };
  /** What was made of the versions `base`, `ours` and `theirs` is what the model says. */
  const compare = (what, versions, rec) => {
    const triples = threeWay(...versions.map((v) => model.get(v)));
    const nodes = threeWay(...versions.map((v) => ends(model.get(v))));
    model.set(rec.version, triples);
    const read = (query) => sorted(cg.query(rec.snapshot, query).rows.flat());
    assert.deepEqual([read("MATCH (a)-->(b) RETURN id(a) + ' ' + id(b)"), read("MATCH (n) RETURN id(n)")], [sorted(triples), sorted(ends(triples))], what);
    assert.equal(rec.parentVersion, versions[1]);
    const beyond = (some, others) => [...some].some((id) => !others.has(id));
    const other = [beyond(nodes, ends(triples)), beyond(ends(triples), nodes)];
    met[what] = met[what].map((n, i) => n + other[i]);
    if (other.includes(true)) assert.ok(readsBack(small, rec.version));
  };
  for (let round = 0; round < 200; round++) {
    const base = small.head().version;
    const names = [`a${round}`, `b${round}`];
    for (const name of names) small.branch(name);
    for (const name of names) change(name);
    for (const name of names) compare("merge", [base, small.head().version, small.head(name).version], small.merge("main", name).record);
    const undoable = [...small.undoable()].filter((v) => model.has(small.record(v).parentVersion));
    const undone = small.record(undoable[random(undoable.length)]);
    compare("undo", [undone.version, small.head().version, undone.parentVersion], small.undo(undone.version));
  }
  assert.ok(Math.min(...Object.values(met).flat()) >= 3, `it has met ${JSON.stringify(met)}`);
});

check("everything that a branch contains can be undone, an undo as well, but not its first version", () => {
  const own = new Studio(cg, bundle).run();
  const { digest } = own.head();
  const [root, reports, integration] = own.order;
  assert.deepEqual(sorted(own.undoable()), sorted([reports, integration]));
  refused(own, () => own.undo(root), /the root of its lineage/);
  const edit = own.update("sparql", "main", 'INSERT DATA { <urn:test> <urn:p> "keep me" }');
  own.branch("alice");
  const hers = own.update("sparql", "alice", "INSERT DATA { <urn:test> <urn:p> <urn:hers> }");
  const undone = own.undo(edit.version);
  assert.equal(undone.digest, digest);
  assert.ok(own.undoable().has(undone.version));
  assert.equal(own.undo(undone.version).digest, edit.digest, "the edit is back");
  // The pipeline is a part of the history like any other.
  const without = own.undo(integration);
  assert.deepEqual([without.alignment.row_count, own.undo(without.version).digest], [0, edit.digest]);
  // What another branch has done is not there to be undone.
  assert.deepEqual([own.undoable().has(hers.version), own.undoable("alice").has(hers.version), own.undoable("alice").has(undone.version)], [false, true, false]);
  refused(own, () => own.undo(hers.version), /neither an ancestor/);
});

check("a watched query that fails on new data ends, and the commit stands", () => {
  const before = standing();
  studio.startWatch("main", "MATCH (n) WHERE id(n) = 'urn:new' RETURN 1/0 AS value");
  const quiet = studio.accept(studio.candidates[0], "main", "dora");
  assert.equal(studio.watch.version, quiet.version);
  const rec = studio.update("sparql", "main", "INSERT DATA { <urn:new> <urn:p> <urn:y> . }");
  assert.equal(main().version, rec.version);
  assert.deepEqual(cg.call("sparql_query", { snapshot: main().snapshot, query: "ASK { <urn:new> <urn:p> <urn:y> }" }).boolean, true);
  assert.equal(studio.watch, null);
  const { stopped } = studio;
  assert.deepEqual([stopped.version, stopped.at, stopped.feed.length, stopped.error.name], [quiet.version, rec.version, 1, "InvalidValueError"]);
  assert.match(stopped.error.message, /division by zero/);
  // Two versions with three indexes each, and no index of the watched query.
  const { handles } = before;
  assert.deepEqual(cg.call("handles"), { snapshots: handles.snapshots + 2, indexes: handles.indexes + 6 });
  // The next edits are as good as any, and another query can be watched.
  const next = studio.update("sparql", "main", "DELETE DATA { <urn:new> <urn:p> <urn:y> . }");
  assert.deepEqual([next.parentVersion, next.triples, studio.stopped], [rec.version, rec.triples - 1, stopped]);
  assert.ok(studio.checkReasoner(next.version).equal);
  studio.startWatch("main", "MATCH (n) RETURN count(*) AS nodes");
  assert.equal(studio.stopped, null);
  // Literals in its feed are found in the version that has them, also when they are gone.
  studio.startWatch("main", "MATCH (s)-[r]->(o) WHERE id(s) = 'urn:new' RETURN id(o) AS value");
  studio.undo(studio.update("sparql", "main", 'INSERT DATA { <urn:new> <urn:p> "here"@en , "gone"^^<urn:code> . }').version);
  const [came, went] = studio.watch.feed;
  assert.deepEqual([came.added, came.removed, went.added, went.removed], [went.removed, [], [], came.added]);
  for (const { literals } of [came, went]) assert.deepEqual(sorted(literals), ['"gone"^^<urn:code>', '"here"@en']);
  // A second watch takes the place of the first.
  studio.startWatch("main", "MATCH (n) RETURN count(*) AS nodes");
  studio.stopWatch();
  assert.deepEqual(cg.call("handles"), { snapshots: handles.snapshots + 5, indexes: handles.indexes + 15 });
});

check("answers and exports that are done with leave no handle behind", () => {
  const v = main().version;
  const [example, other] = studio.backends().find((b) => b.id === "datalog").examples;
  const before = cg.call("handles");
  const held = (indexes) => assert.deepEqual(cg.call("handles"), { snapshots: before.snapshots, indexes: before.indexes + indexes });
  const explained = () => assert.equal(studio.explainFact(studio.result, studio.result.rows[0])[0].kind, "rule");
  for (let i = 0; i < 3; i++) {
    studio.ask("datalog", v, example.text, {}, example.show);
    held(1);
    explained();
    studio.ask("datalog", v, other.text, {}, other.show);
    held(1);
    explained();
    // A query that fails leaves the answer on display, and its explanations, as they are.
    assert.throws(() => studio.ask("datalog", v, "a(X) :- b(X"), (e) => e.name === "QuerySyntaxError");
    assert.throws(() => broken(1, () => studio.ask("datalog", v, example.text), ["index"]), { message: "no index_read" });
    held(1);
    explained();
    studio.ask("cypher", v, "RETURN 1 AS one");
    held(0);
  }
  studio.ask("datalog", v, example.text, {}, example.show);
  studio.forget();
  studio.forget();
  held(0);
  // A comparison and exports that fail half way.
  assert.throws(() => broken(1, () => studio.checkReasoner(v), ["index"]), { message: "no index_read" });
  assert.throws(() => broken(1, () => studio.exportText(v, "turtle", true), ["ontology_materialize"]), { message: "no rdf_serialize" });
  held(0);
  const named = studio.update("sparql", "main", "INSERT DATA { GRAPH <urn:example> { <urn:s> <urn:p> <urn:o> . } }");
  const after = cg.call("handles");
  for (const format of ["turtle", "ntriples"]) {
    for (const inferred of [true, false]) assert.throws(() => studio.exportText(named.version, format, inferred), /named graphs/);
  }
  assert.ok(studio.exportText(named.version, "trig", true).kept > named.triples);
  assert.deepEqual(cg.call("handles"), after);
  studio.undo(named.version);
});

check("exports keep the provenance and read back to the same content", () => {
  const head = main();
  const info = cg.call("info", { snapshot: head.snapshot });
  for (const format of ["turtle", "trig", "nquads"]) {
    const out = studio.exportText(head.version, format);
    assert.equal(out.kept, head.triples);
    const back = cg.call("rdf_parse", { data: out.data, format });
    assert.equal(back.digest, info.digest, `${format} round trip`);
    cg.release([back.snapshot]);
  }
  const turtle = studio.exportText(head.version, "turtle");
  assert.match(turtle.data, /attr:provenance "alice"/);
  assert.match(turtle.data, /attr:matcher "synonym"/);
  const closed = studio.exportText(head.version, "turtle", true);
  assert.equal(closed.kept, head.triples + head.reasoner.inferred);
  assert.match(closed.data, /attr:inferred true/);
  assert.match(studio.reportTurtle(head.version), /sh:conforms false/);
  // A merge puts together what two versions keep, here an annotation in an edge and two in triples, and keeps
  // all three in triples, as a reader does. If one is left in the end, it is in the edge again.
  const own = new Studio(cg, bundle).run();
  const annotate = (branch, ...notes) => own.update("sparql", branch, `INSERT DATA { <urn:s> <urn:p> <urn:o> ${notes.map((note) => `{| <urn:note> "${note}" |}`).join(" ")} }`).version;
  annotate("main");
  own.branch("alice");
  for (const version of [annotate("main", "one"), annotate("alice", "two", "three")]) assert.ok(readsBack(own, version, FORMATS));
  assert.ok(readsBack(own, own.merge("main", "alice").record.version, FORMATS));
  assert.ok(readsBack(own, own.undo(own.head("alice").version).version, FORMATS));
});

check("the figures of an export are those of its text in every format", () => {
  // The oracle reads the text back and counts lines of canonical N-Quads. An annotation is a statement of a
  // reifier in the graph in which it reifies a triple.
  const quad = /^(\S+) <([^>]*)> (<<\( .* \)>>|"(?:[^"\\]|\\.)*"(?:@\S+|\^\^<[^>]*>)?|<[^>]*>|_:\S+)(?: (\S+))? \.$/;
  const lines = (data) => new Set(data.trimEnd().split("\n"));
  const count = (data, format) => {
    const back = cg.call("rdf_parse", { data, format });
    const quads = [...lines(cg.call("rdf_serialize", { snapshot: back.snapshot, format: "nquads" }).data)].map((line) => quad.exec(line).slice(1));
    cg.release([back.snapshot]);
    const reified = new Map();
    for (const [s, p, o, graph] of quads) if (p === `${RDF}reifies` && o.startsWith("<<(")) reified.set(`${s} ${graph}`, [...(reified.get(`${s} ${graph}`) ?? []), o]);
    const about = (name) => quads.filter(([s, p, , graph]) => p === ATTR + name && reified.has(`${s} ${graph}`));
    const marked = about("inferred").filter(([, , o]) => o === '"true"^^<http://www.w3.org/2001/XMLSchema#boolean>');
    return [quads.length, about("provenance").length, new Set(marked.flatMap(([s, , , graph]) => reified.get(`${s} ${graph}`).map((triple) => `${triple} ${graph}`))).size];
  };
  const every = ["turtle", "trig", "ntriples", "nquads"];
  const figures = (v, formats, inferred = false) => {
    const outs = formats.map((format) => studio.exportText(v, format, inferred));
    for (const out of outs) {
      assert.deepEqual([out.triples, out.provenance, out.marked], count(out.data, out.format), `${v} as ${out.format}`);
      assert.equal(out.kept, studio.record(v).triples + (inferred ? studio.record(v).reasoner.inferred : 0));
      if (["ntriples", "nquads"].includes(out.format)) assert.equal(out.triples, lines(out.data).size, "a line for every triple");
    }
    return [outs[0].triples, outs[0].provenance, outs[0].marked];
  };
  const { reasoner, triples } = studio.record(integrated);
  const held = studio.alignmentOf(integrated).length;
  // The annotation of a correspondence has four triples, the mark of an inferred triple two.
  assert.deepEqual(figures(integrated, every), [triples + 4 * held, held, 0]);
  assert.deepEqual(figures(integrated, every, true), [triples + 4 * held + 3 * reasoner.inferred, held, reasoner.inferred]);
  assert.equal(studio.query("sparql", integrated, "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }").rows[0][0], `"${triples + 4 * held}"^^<${XSD}integer>`);

  const update = (body) => studio.update("sparql", "main", `PREFIX attr: <${ATTR}> PREFIX rdf: <${RDF}> INSERT DATA { ${body} }`).version;
  const before = figures(main().version, every);
  const versions = [];
  /** What an update adds to the three figures. */
  const adds = (body, formats = every) => {
    versions.push(update(body));
    const now = figures(versions.at(-1), formats);
    return now.map((x, i) => x - before[i]);
  };
  const undo = () => studio.undo(versions.pop());
  const named = ["trig", "nquads"];
  const inGraph = (body) => `GRAPH <urn:g> { ${body} }`;
  // The properties are ordinary ones of anything that reifies no triple, or none in this graph.
  const said = 'attr:provenance "xx" ; attr:inferred true';
  for (const [body, triples] of [[`<urn:normal> ${said}`, 2], ["<urn:s> <urn:p> attr:provenance, attr:inferred", 2], [`<urn:r> rdf:reifies <urn:notATriple> ; ${said}`, 3], [`<urn:r> rdf:reifies "plain text", _:node ; ${said}`, 4]]) {
    assert.deepEqual(adds(body), [triples, 0, 0], body);
    undo();
    assert.deepEqual(adds(inGraph(body), named), [triples, 0, 0], `${body} in a graph`);
    undo();
  }
  // Of the things that one reifies, the triples count.
  const mixed = `<urn:r> rdf:reifies <urn:notATriple>, "plain text", <<( <urn:a> <urn:b> <urn:c> )>> ; ${said}`;
  assert.deepEqual(adds(mixed), [5, 1, 1]);
  assert.deepEqual(adds(inGraph(mixed), named), [10, 2, 2]);
  undo();
  undo();
  // A triple with annotations: the edge holds them, or cannot (two values, a reifier with a name).
  assert.deepEqual(adds('<urn:s> <urn:p> <urn:o> {| attr:provenance "x" ; attr:inferred true |}'), [4, 1, 1]);
  assert.deepEqual(adds('<urn:s> <urn:p> <urn:o> ~ <urn:r> {| attr:provenance "y", "z" ; attr:inferred true, false |}'), [9, 3, 1], "the triple is still one");
  undo();
  undo();
  // One statement about two triples, which nobody has to assert.
  assert.deepEqual(adds('<urn:r> rdf:reifies <<( <urn:a> <urn:b> <urn:c> )>>, <<( <urn:a> <urn:b> "d e" )>> ; attr:provenance "x" ; attr:inferred true'), [4, 1, 2]);
  // Graphs have annotations of their own.
  assert.deepEqual(adds(inGraph('<urn:r> attr:provenance "x" ; attr:inferred true'), named), [6, 1, 2], "it reifies nothing there");
  assert.deepEqual(adds(inGraph('<urn:s> <urn:p> <urn:o> {| attr:provenance "x" ; attr:inferred true |} . <urn:r> rdf:reifies <<( <urn:a> <urn:b> <urn:c> )>>'), named), [11, 3, 4]);
  const { inferred } = studio.record(versions.at(-1)).reasoner;
  assert.deepEqual(figures(versions.at(-1), named, true), [before[0] + 11 + 3 * inferred, before[1] + 3, inferred + 4]);
  while (versions.length) undo();
  assert.deepEqual(figures(main().version, every), before);
});
check("the figures of the sources agree with independent counts", () => {
  const root = studio.record(studio.order[0]);
  const clinic = studio.sourceStats("clinic");
  // The reasoner's named classes are the clinic's plus owl:Thing and owl:Nothing.
  assert.equal(clinic.classes + 2, root.reasoner.classes);
  assert.equal(clinic.triples, cg.content(studio.sources.clinic.snapshot).parallel.length);
  assert.deepEqual(clinic.unlabeled, []);
  const count = (text, pattern) => text.split("\n").filter((l) => pattern.test(l)).length;
  const cases = studio.caseStats();
  assert.equal(cases.cases, count(bundle.texts.cases, /^\s+a case:Case/));
  assert.equal(cases.patients, count(bundle.texts.cases, /^\s+a case:Patient/));
  assert.deepEqual(cases.bySource.map(([s]) => s), ["clinic", "registry"]);
  assert.equal(cases.bySource.reduce((n, [, k]) => n + k, 0), cases.cases);
  const shapes = studio.shapeStats();
  assert.equal(shapes.length, count(bundle.texts.shapes, /^shape:\w+ a sh:NodeShape/));
  const caseShape = shapes.find((s) => s.shape.endsWith("#Case"));
  assert.deepEqual(caseShape.targets, ["http://cases.example/ns#Case"]);
  assert.equal(caseShape.properties, 6);
  assert.equal(shapes.find((s) => s.shape.endsWith("#ClassLabel")).severity, `${SH}Warning`);
});

check("names: labels of both ontologies, case IDs and compact IRIs", () => {
  const { version } = main();
  assert.deepEqual([TB, REGISTRY_TB].map((id) => [studio.name(id, version), studio.ontologyName(id)]), [["Tuberculosis", "Clinic"], ["TB", "Registry"]]);
  assert.equal(studio.name(`${m.prefixes.c}0001`, version), "C-0001");
  for (const [id, name] of [[SUBCLASS, "rdfs:subClassOf"], [`${ATTR}x`, "attr:x"], ['"text"@en', "text"], ["_:b1", "_:b1"]]) {
    assert.deepEqual([studio.name(id, version), studio.ontologyName(id)], [name, null]);
  }
  assert.equal(cg.query(main().snapshot, TRIPLE_COUNT).rows[0][0], main().triples);
});

check("a version has names of its own", () => {
  const own = new Studio(cg, bundle).run();
  const start = own.head().version;
  // The names that a version should have, from its content: the best property, English before no language
  // before others, then the first text.
  const properties = ["http://www.w3.org/2004/02/skos/core#prefLabel", "http://www.w3.org/2000/01/rdf-schema#label", "http://cases.example/ns#caseId"];
  const expected = (version) => {
    const offers = new Map();
    for (const { u, v, key } of cg.content(own.record(version).snapshot).parallel) {
      const lit = properties.includes(key) ? parseLiteral(v) : null;
      if (lit?.value.trim()) offers.set(u, [...(offers.get(u) ?? []), [`${properties.indexOf(key)}${lit.language === null ? 1 : lit.language.startsWith("en") ? 0 : 2}${v}`, lit.value]]);
    }
    return [...offers].map(([id, names]) => [id, names.sort(([a], [b]) => (a < b ? -1 : 1))[0][1]]).sort(([a], [b]) => (a < b ? -1 : 1));
  };
  const change = (body) => own.update("sparql", "main", `PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX skos: <http://www.w3.org/2004/02/skos/core#>\n${body}`).version;
  const called = (id) => own.name(id, own.head().version);
  const rename = (id, name) => change(`DELETE { <${id}> rdfs:label ?name } INSERT { <${id}> rdfs:label ${name} } WHERE { <${id}> rdfs:label ?name }`);
  assert.equal(own.names(start).size > 790, true);
  const renamed = rename(TB, '"TB - updated"@en');
  assert.deepEqual([start, renamed].map((v) => own.name(TB, v)), ["Tuberculosis", "TB - updated"]);
  assert.equal(own.title({ source: TB, target: REGISTRY_TB }, renamed), "TB - updated = TB");
  assert.equal(own.reject(own.alignmentOf(renamed).find((r) => r.source === TB)).message, "Reject TB - updated = TB");
  // One name among several, and none.
  change(`INSERT DATA { <${TB}> rdfs:label "Tuberkulose"@de, "Consumption" }`);
  assert.equal(called(TB), "TB - updated");
  change(`DELETE DATA { <${TB}> rdfs:label "TB - updated"@en }`);
  assert.equal(called(TB), "Consumption");
  change(`DELETE DATA { <${TB}> rdfs:label "Consumption" }`);
  assert.equal(called(TB), "Tuberkulose");
  change(`INSERT DATA { <${TB}> skos:prefLabel "Schwindsucht"@de, " " }`);
  assert.equal(called(TB), "Schwindsucht");
  change(`DELETE WHERE { <${TB}> skos:prefLabel ?name } ; DELETE WHERE { <${TB}> rdfs:label ?name }`);
  assert.equal(called(TB), "clinic:Tuberculosis");
  // A class without a label gets one, a case another ID, and a new resource is one of its ontology.
  const [bare] = own.sourceStats("registry").unlabeled;
  assert.match(called(bare), /^rd:/);
  change(`INSERT DATA { <${bare}> rdfs:label "At last"@en . <${m.ontologies.clinic.namespace}New> rdfs:label "New"@en }`);
  assert.deepEqual([called(bare), called(`${m.ontologies.clinic.namespace}New`), own.ontologyName(`${m.ontologies.clinic.namespace}New`)], ["At last", "New", "Clinic"]);
  const bad = m.data_errors.find((e) => e.kind === "bad_case_id").focus;
  const before = called(bad);
  own.update("sparql", "main", own.backends().find((b) => b.id === "sparql").examples.find((e) => e.update && e.text.includes("caseId")).text);
  assert.notEqual(called(bad), before);
  assert.match(called(bad), /^C-\d{4}$/);
  // Names that two branches have changed meet in a merge, and an undone change is undone in the names.
  own.branch("alice");
  own.update("sparql", "alice", `INSERT DATA { <${TB}> <http://www.w3.org/2000/01/rdf-schema#label> "White plague"@en }`);
  change(`INSERT DATA { <urn:other> rdfs:label "Other"@en }`);
  own.merge("main", "alice");
  assert.deepEqual([called(TB), called("urn:other")], ["White plague", "Other"]);
  own.undo(own.head("alice").version);
  assert.deepEqual([called(TB), called("urn:other")], ["clinic:Tuberculosis", "Other"]);
  // Most versions share the names of the versions before them, in every one they are what its content says,
  // and the way to a version does not matter.
  const fresh = new Map(own.order.map((v) => [v, own.readNames(own.record(v).snapshot)]));
  for (const version of own.order) {
    assert.deepEqual([...own.names(version)].sort(([a], [b]) => (a < b ? -1 : 1)), expected(version), version);
    assert.deepEqual(new Map(own.names(version)), fresh.get(version));
  }
  const { parentVersion } = own.accept(own.candidates[0], "main", "carol");
  change("INSERT DATA { <urn:a> <urn:p> <urn:b> }");
  assert.equal(own.names(change("DELETE DATA { <urn:a> <urn:p> <urn:b> }")), own.names(parentVersion));
  // What the sources view shows is the ontology as it was read.
  assert.equal(own.sourceStats("clinic").vocab.labels.get(TB), "Tuberculosis");
});

console.log(`${checks} ontology studio checks passed`);
