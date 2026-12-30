//! The SHACL operations of the protocol (see `docs/wasm.md`): `shacl` indexes (built with
//! `index`, moved with `index_at`, read with `index_read`, compared with `shacl_changes`), the
//! one-shot `shacl_validate`, `shacl_check` for one node, `shacl_explain` for one result, and
//! `shacl_report`, the report graph of an index as a snapshot.

use chronograph_core::ontology::Reasoner;
use chronograph_core::rdf::{self, Format};
use chronograph_core::shacl::{
    self, Shapes, ShapesGraph, ValidationChanges, ValidationResult, Validator,
};
use chronograph_core::{Snapshot, UpdatePolicy};

use crate::args::Args;
use crate::convert::{ApiError, dict, uint};
use crate::json::{Json, obj};
use crate::rdf::graphs_json;
use crate::standing::{history_json, since};

/// Resolves the handle in a field of the request.
type Resolve<'a, T> = &'a dyn Fn(&str) -> Result<T, ApiError>;

/// Resolves the handle of a snapshot in a field of an object of the request.
type ResolveSnapshot<'a> = &'a dyn Fn(&Args<'_>, &str) -> Result<Snapshot, ApiError>;

/// The handles that a request can name.
pub(crate) struct Handles<'a> {
    pub(crate) snapshot: ResolveSnapshot<'a>,
    /// Of an index of the kind `reasoner`.
    pub(crate) reasoner: Resolve<'a, Reasoner>,
}

fn policy(a: &Args<'_>) -> Result<UpdatePolicy, ApiError> {
    match a.str_or("policy", "conservative")? {
        "conservative" => Ok(UpdatePolicy::Conservative),
        "dynamic" => Ok(UpdatePolicy::Dynamic),
        other => Err(ApiError::request(format!(
            "{} must be \"conservative\" or \"dynamic\", not {other:?}",
            a.field("policy")
        ))),
    }
}

/// The shapes of a request: `shapes`, the handle of a snapshot, or `shapes_data`, a document in
/// `shapes_format` (default `"turtle"`) with an optional `shapes_base` and, for JSON-LD, `shapes_contexts`,
/// `shapes_expand_context` and `shapes_rdf_direction`. The shapes graph is the default graph or what
/// `shapes_graph` selects. `shapes_imports` has the graphs that it can import, by IRI: each the handle of a
/// snapshot, whose default graph it is, or a document, whose base is the IRI: a text in Turtle, or an object
/// with the text as `data`, its `format` and, for JSON-LD, `contexts`, `expand_context` and `rdf_direction`.
fn shapes(a: &Args<'_>, snapshot: ResolveSnapshot<'_>) -> Result<Shapes, ApiError> {
    let graph = shapes_graph(a, snapshot)?;
    let mut imports = Vec::new();
    if let Some(given) = a.opt("shapes_imports") {
        let given = Args::new(given, a.field("shapes_imports"))?;
        for iri in given.keys() {
            let import = match given.req(iri)? {
                Json::Str(text) => ShapesGraph::parse(text, Format::Turtle, Some(iri))
                    .map_err(|e| crate::rdf::rdf_error(text, e))?,
                document if dict(document).is_some() => {
                    let document = Args::new(document, given.field(iri))?;
                    let graph = document_graph(
                        &document,
                        "",
                        document.str("data")?,
                        Some(iri),
                        &rdf::Graphs::default(),
                    )?;
                    document.finish()?;
                    graph
                }
                _ => ShapesGraph::from_snapshot(&snapshot(&given, iri)?, &rdf::Graphs::default())?,
            };
            imports.push((iri.to_string(), import));
        }
    }
    Ok(Shapes::compile(&graph.with_imports(imports)?)?)
}

/// What `graphs` selects of a document in the format that the field `format` names (default `"turtle"`), with
/// the options for JSON-LD; the names of these fields begin with `prefix`.
fn document_graph(
    a: &Args<'_>,
    prefix: &str,
    text: &str,
    base: Option<&str>,
    graphs: &rdf::Graphs,
) -> Result<ShapesGraph, ApiError> {
    let dataset = match crate::rdf::format(a, &format!("{prefix}format"), Some("turtle"))? {
        Format::JsonLd => crate::rdf::jsonld(a, prefix)?.parse_dataset(text, base),
        format => rdf::parse_dataset(text, format, base),
    };
    dataset
        .map(|dataset| ShapesGraph::from_document(&dataset, graphs, base))
        .map_err(|e| crate::rdf::rdf_error(text, e))
}

/// The shapes graph of [`shapes`] without its imports.
fn shapes_graph(a: &Args<'_>, snapshot: ResolveSnapshot<'_>) -> Result<ShapesGraph, ApiError> {
    let graphs = a.graphs("shapes_graph")?;
    match (a.opt("shapes").is_some(), a.opt("shapes_data").is_some()) {
        (true, false) => Ok(ShapesGraph::from_snapshot(
            &snapshot(a, "shapes")?,
            &graphs,
        )?),
        (false, true) => {
            let text = a.str("shapes_data")?;
            document_graph(a, "shapes_", text, a.opt_str("shapes_base")?, &graphs)
        }
        (true, true) => Err(ApiError::request(format!(
            "{} and {} are exclusive",
            a.field("shapes"),
            a.field("shapes_data")
        ))),
        (false, false) => Err(ApiError::request(format!(
            "missing field {} (or {})",
            a.field("shapes"),
            a.field("shapes_data")
        ))),
    }
}

fn result_json(r: &ValidationResult) -> Json {
    let opt = |s: Option<&str>| s.map_or(Json::Null, |s| Json::Str(s.to_string()));
    let path = r.path().map(|p| match p.as_predicate() {
        Some(iri) => iri.to_string(),
        None => p.to_string(),
    });
    obj([
        ("focus_node", Json::Str(r.focus_node().to_string())),
        ("path", path.map_or(Json::Null, Json::Str)),
        ("value", opt(r.value())),
        ("source_shape", Json::Str(r.source_shape().to_string())),
        (
            "constraint_component",
            Json::Str(r.constraint_component().to_string()),
        ),
        ("severity", Json::Str(r.severity().to_string())),
        (
            "messages",
            Json::Arr(
                r.messages()
                    .iter()
                    .map(|m| Json::Str(m.to_string()))
                    .collect(),
            ),
        ),
        ("source_constraint", opt(r.source_constraint())),
    ])
}

fn results_json(results: &[ValidationResult]) -> Json {
    Json::Arr(results.iter().map(result_json).collect())
}

/// The index in the field `reasoner`, if there is one: instead of a snapshot in the field `data` and of
/// `graph`.
fn reasoner(a: &Args<'_>, data: &str, handles: &Handles<'_>) -> Result<Option<Reasoner>, ApiError> {
    if a.opt("reasoner").is_none() {
        return Ok(None);
    }
    if let Some(other) = [data, "graph"].into_iter().find(|k| a.opt(k).is_some()) {
        return Err(ApiError::request(format!(
            "{} and {} are exclusive",
            a.field("reasoner"),
            a.field(other)
        )));
    }
    (handles.reasoner)("reasoner").map(Some)
}

/// The validation that a request asks for: of the snapshot in the field `data`, with `graph` (the data
/// graph, see [`Args::graphs`]), or of the entailments of a `reasoner`; against `shapes` or
/// `shapes_data` (see [`shapes`]), optionally limiting each SPARQL step with `max_solutions`.
fn validator(
    a: &Args<'_>,
    data: &str,
    policy: UpdatePolicy,
    handles: &Handles<'_>,
) -> Result<Validator, ApiError> {
    let Some(reasoner) = reasoner(a, data, handles)? else {
        let s = (handles.snapshot)(a, data)?;
        let shapes = shapes(a, handles.snapshot)?;
        return Ok(Validator::build_on_with_limit(
            &s,
            &a.graphs("graph")?,
            &shapes,
            policy,
            crate::sparql::max_solutions(a)?,
        )?);
    };
    let shapes = shapes(a, handles.snapshot)?;
    Ok(Validator::from_reasoner_with_limit(
        &reasoner,
        &shapes,
        policy,
        crate::sparql::max_solutions(a)?,
    )?)
}

/// The `shacl` kind of `index`: `snapshot` and `graph`, or `reasoner`; `shapes` or `shapes_data`;
/// `policy` ("conservative").
pub(crate) fn build(a: &Args<'_>, handles: &Handles<'_>) -> Result<Validator, ApiError> {
    validator(a, "snapshot", policy(a)?, handles)
}

/// The graphs that the shapes import and that nobody has given, by IRI.
fn missing_json(shapes: &Shapes) -> Json {
    let missing = shapes.missing_imports().iter();
    Json::Arr(missing.map(|iri| Json::Str(iri.to_string())).collect())
}

/// The index summary of a SHACL validator.
pub(crate) fn summary(handle: u64, v: &Validator) -> Json {
    let st = v.stats();
    let n = |x: u64| uint(u128::from(x));
    let severities = v.severity_counts().iter();
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("shacl".into())),
        ("version", Json::Str(v.version_id().to_string())),
        ("mode", Json::Str(v.mode().as_str().into())),
        ("policy", Json::Str(v.policy().as_str().into())),
        ("conforms", Json::Bool(v.conforms())),
        ("results", uint(v.result_count() as u128)),
        (
            "severity_counts",
            Json::Obj(severities.map(|(s, k)| (s.to_string(), n(*k))).collect()),
        ),
        ("focus_nodes", n(v.focus_node_count())),
        (
            "focus_node_counts",
            Json::Obj(
                v.focus_node_counts()
                    .into_iter()
                    .map(|(s, k)| (s.to_string(), n(k)))
                    .collect(),
            ),
        ),
        ("missing_imports", missing_json(v.shapes())),
        ("graph", graphs_json(v.graphs())),
        (
            "profile",
            v.reasoner()
                .map_or(Json::Null, |r| Json::Str(r.profile().as_str().into())),
        ),
        (
            "stats",
            obj([
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("version_steps", n(st.version_steps)),
                ("changed_triples", n(st.changed_triples)),
                ("affected_focus_nodes", n(st.affected_focus_nodes)),
                ("validated_focus_nodes", n(st.validated_focus_nodes)),
                ("inserted_results", n(st.inserted_results)),
                ("removed_results", n(st.removed_results)),
                ("search_steps", n(st.search_steps)),
                ("work", n(st.work)),
                ("copied_blocks", n(st.copied_blocks)),
            ]),
        ),
    ])
}

/// `index_read` on a SHACL index: `conforms` and the sorted `results`, those of the focus node
/// `node` only if given.
pub(crate) fn read(v: &Validator, a: &Args<'_>) -> Result<Json, ApiError> {
    let results = match a.opt_str("node")? {
        Some(node) => results_json(&v.results_for(node)),
        None => results_json(&v.results()),
    };
    Ok(obj([
        ("conforms", Json::Bool(v.conforms())),
        ("results", results),
    ]))
}

/// `shacl_history`: `snapshot` and `graph`, or `reasoner`, through whose version it goes; the shapes.
pub(crate) fn history(a: &Args<'_>, handles: &Handles<'_>) -> Result<Json, ApiError> {
    let reasoner = reasoner(a, "snapshot", handles)?;
    let shapes = shapes(a, handles.snapshot)?;
    let (policy, limit, since) = (policy(a)?, crate::sparql::max_solutions(a)?, since(a)?);
    let found = match reasoner {
        Some(reasoner) => shacl::history_of_reasoner(&reasoner, &shapes, policy, limit, since)?,
        None => {
            let snapshot = (handles.snapshot)(a, "snapshot")?;
            shacl::history(
                &snapshot,
                &a.graphs("graph")?,
                &shapes,
                policy,
                limit,
                since,
            )?
        }
    };
    let mut answer = history_json(&found, result_json);
    if let Json::Obj(entries) = &mut answer {
        entries.push(("missing_imports".into(), missing_json(&shapes)));
    }
    Ok(answer)
}

/// One feed of `shacl_changes` or `shacl_timeline`.
pub(crate) fn changes(c: &ValidationChanges) -> Json {
    obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", results_json(&c.added)),
        ("removed", results_json(&c.removed)),
    ])
}

/// The one-shot `shacl_validate`: `data` (a snapshot) and `graph`, or `reasoner`; the shapes →
/// `{conforms, results, missing_imports}`.
pub(crate) fn validate(a: &Args<'_>, handles: &Handles<'_>) -> Result<Json, ApiError> {
    let v = validator(a, "data", UpdatePolicy::Conservative, handles)?;
    Ok(obj([
        ("conforms", Json::Bool(v.conforms())),
        ("results", results_json(&v.results())),
        ("missing_imports", missing_json(v.shapes())),
    ]))
}

/// `shacl_check`: the results of the node `node` for the shape `shape`.
pub(crate) fn check(v: &Validator, a: &Args<'_>) -> Result<Json, ApiError> {
    Ok(results_json(&v.check(a.str("node")?, a.str("shape")?)?))
}

/// `shacl_explain`: the results of the shapes inside that explain `result`, an object as the
/// operations return them.
pub(crate) fn explain(v: &Validator, a: &Args<'_>) -> Result<Json, ApiError> {
    let r = Args::new(a.req("result")?, a.field("result"))?;
    // They describe the result, and nothing is looked up by them.
    for descriptive in ["path", "severity", "source_constraint"] {
        r.opt_str(descriptive)?;
    }
    r.opt_strings("messages")?;
    let why = v.explain_failure(
        r.str("focus_node")?,
        r.str("source_shape")?,
        r.str("constraint_component")?,
        r.opt_str("value")?,
    )?;
    r.finish()?;
    Ok(results_json(&why))
}

/// `shacl_report`: the report graph of a SHACL index as a new snapshot, with `sh:detail` if `details`.
pub(crate) fn report(v: &Validator, a: &Args<'_>) -> Result<Snapshot, ApiError> {
    let report = match a.bool_or("details", false)? {
        true => v.report_with_details()?,
        false => v.report(),
    };
    Ok(report.to_snapshot("SHACL validation report")?)
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::Json;
    use crate::testing::{err, ok};

    const SHAPES: &str = r#"@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> . ex:S sh:targetClass ex:P ; sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:message \"a name\"@en ] ."#;

    #[test]
    fn shacl_limits_queries_of_snapshots_and_entailments() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"turtle","data":"<urn:a> <urn:p> 1, 2 ."}"#,
        );
        ok(&mut s, r#"{"op":"index","kind":"reasoner","snapshot":1}"#);
        let shapes = r#"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> sh:targetNode <urn:a> ; sh:sparql [ sh:select \"SELECT $this ?value { $this <urn:p> ?value }\" ] ."#;
        for request in [
            r#""op":"shacl_validate","data":1"#,
            r#""op":"index","kind":"shacl","reasoner":2"#,
        ] {
            let e = err(
                &mut s,
                &format!(r#"{{{request},"shapes_data":"{shapes}","max_solutions":1}}"#),
            );
            assert_eq!(e.at("name"), &Json::Str("LimitExceededError".into()));
            assert!(e.at("message").to_text().contains("urn:S"));
        }
    }

    #[test]
    fn shacl_indexes_build_move_read_and_report() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"nt","data":"<http://ex/a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/P> .\n<http://ex/b> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/P> .\n<http://ex/b> <http://ex/name> \"B\" ."}"#,
        );
        let idx = ok(
            &mut s,
            &format!(
                r#"{{"op":"index","snapshot":1,"kind":"shacl","policy":"dynamic","shapes_data":"{SHAPES}"}}"#
            ),
        );
        assert_eq!(idx.at("kind"), &Json::Str("shacl".into()));
        assert_eq!(idx.at("mode"), &Json::Str("build".into()));
        assert_eq!(idx.at("conforms"), &Json::Bool(false));
        assert_eq!(idx.at("results"), &Json::Int(1));
        assert_eq!(idx.at("focus_nodes"), &Json::Int(2));
        let read = ok(&mut s, r#"{"op":"index_read","index":2}"#);
        assert_eq!(
            read.to_text(),
            r#"{"conforms":false,"results":[{"focus_node":"http://ex/a","path":"http://ex/name","value":null,"source_shape":"_:g0","constraint_component":"http://www.w3.org/ns/shacl#MinCountConstraintComponent","severity":"http://www.w3.org/ns/shacl#Violation","messages":["\"a name\"@en"],"source_constraint":null}]}"#
        );
        let none = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"node":"http://ex/b"}"#,
        );
        assert_eq!(none.to_text(), r#"{"conforms":false,"results":[]}"#);
        // A new release names a: the index moves incrementally and conforms.
        ok(
            &mut s,
            r#"{"op":"rdf_commit","parent":1,"format":"nt","data":"<http://ex/a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/P> .\n<http://ex/a> <http://ex/name> \"A\" .\n<http://ex/b> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/P> .\n<http://ex/b> <http://ex/name> \"B\" ."}"#,
        );
        let moved = ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        assert_eq!(moved.at("mode"), &Json::Str("incremental".into()));
        assert_eq!(moved.at("conforms"), &Json::Bool(true));
        assert_eq!(moved.at("stats").at("affected_focus_nodes"), &Json::Int(1));
        assert_eq!(moved.at("stats").at("removed_results"), &Json::Int(1));
        // The feed names the result that is resolved, and the one that is new the other way round.
        let changes = ok(&mut s, r#"{"op":"shacl_changes","index":2,"other":4}"#);
        assert_eq!(
            [
                changes.at("version"),
                changes.at("added"),
                changes.at("removed")
            ],
            [moved.at("version"), &Json::Arr(vec![]), read.at("results")]
        );
        let back = ok(&mut s, r#"{"op":"shacl_changes","index":4,"other":2}"#);
        assert_eq!(
            [back.at("version"), back.at("added"), back.at("removed")],
            [idx.at("version"), read.at("results"), &Json::Arr(vec![])]
        );
        // The report of the first version as a snapshot.
        let report = ok(&mut s, r#"{"op":"shacl_report","index":2}"#);
        assert_eq!(report.at("multigraph"), &Json::Bool(true));
        let ttl = ok(
            &mut s,
            r#"{"op":"rdf_serialize","snapshot":5,"format":"nt"}"#,
        );
        let text = ttl.at("data").to_text();
        assert!(text.contains("MinCountConstraintComponent"), "{text}");
        assert!(
            text.contains("\\\"false\\\"^^<http://www.w3.org/2001/XMLSchema#boolean>"),
            "{text}"
        );
        // One-shot validation against a shapes snapshot.
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","format":"turtle","data":"{SHAPES}"}}"#),
        );
        let once = ok(&mut s, r#"{"op":"shacl_validate","data":1,"shapes":6}"#);
        assert_eq!(once.at("conforms"), &Json::Bool(false));
        let once = ok(&mut s, r#"{"op":"shacl_validate","data":3,"shapes":6}"#);
        assert_eq!(
            once.to_text(),
            r#"{"conforms":true,"results":[],"missing_imports":[]}"#
        );
        // Validations of other data or against other shapes have no changes, nor have snapshots.
        ok(
            &mut s,
            r#"{"op":"index","snapshot":3,"kind":"shacl","shapes_data":""}"#,
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":6,"kind":"shacl","shapes":6}"#,
        );
        for (other, name) in [
            (7, "IndexMismatchError"),
            (8, "LineageError"),
            (3, "HandleError"),
        ] {
            let request = format!(r#"{{"op":"shacl_changes","index":2,"other":{other}}}"#);
            assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
        }
    }

    #[test]
    fn counts_checks_explanations_and_imports() {
        let mut s = Session::new();
        let prefixes = "PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX : <http://ex/> PREFIX owl: <http://www.w3.org/2002/07/owl#>";
        let name = ":Name sh:path :name ; sh:minCount 1 .";
        for data in [
            ":a a :P ; :knows :b .".to_string(),
            format!("{name} <urn:c> owl:imports <urn:d> ."),
        ] {
            let data = format!("{prefixes} {data}");
            ok(
                &mut s,
                &format!(r#"{{"op":"rdf_parse","format":"turtle","data":"{data}"}}"#),
            );
        }
        let outer = format!(
            "{prefixes} <urn:a> owl:imports <urn:b> . :S sh:targetClass :P ; sh:property :K . \
             :T sh:targetClass :Q ; sh:nodeKind sh:IRI . :K sh:path :knows ; sh:node :Named ."
        );
        let inner = format!("{prefixes} <> owl:imports <urn:c> . :Named sh:property :Name .");
        let build = |imports: &str| {
            format!(
                r#"{{"op":"index","kind":"shacl","snapshot":1,"shapes_data":"{outer}","shapes_imports":{imports}}}"#
            )
        };
        let index = ok(
            &mut s,
            &build(&format!(r#"{{"urn:b":"{inner}","urn:c":2}}"#)),
        );
        assert_eq!(
            index.at("focus_node_counts").to_text(),
            r#"{"http://ex/S":1,"http://ex/T":0}"#
        );
        assert_eq!(
            index.at("severity_counts").to_text(),
            r#"{"http://www.w3.org/ns/shacl#Violation":1}"#
        );
        assert_eq!(index.at("missing_imports").to_text(), r#"["urn:d"]"#);
        let read = ok(&mut s, r#"{"op":"index_read","index":3}"#);
        let Json::Arr(results) = read.at("results") else {
            panic!("results")
        };
        let check = |shape: &str, node: &str| {
            format!(
                r#"{{"op":"shacl_check","index":3,"shape":"http://ex/{shape}","node":"{node}"}}"#
            )
        };
        let missing = ok(&mut s, &check("Named", "http://ex/b"));
        assert!(missing.to_text().contains("MinCount"), "{missing:?}");
        let explain =
            |result: &str| format!(r#"{{"op":"shacl_explain","index":3,"result":{result}}}"#);
        assert_eq!(ok(&mut s, &explain(&results[0].to_text())), missing);
        assert_eq!(ok(&mut s, &check("T", "http://ex/b")).to_text(), "[]");
        for (details, n) in [("false", 0), ("true", 1)] {
            let report = ok(
                &mut s,
                &format!(r#"{{"op":"shacl_report","index":3,"details":{details}}}"#),
            );
            let handle = report.at("snapshot").to_text();
            let text = ok(
                &mut s,
                &format!(r#"{{"op":"rdf_serialize","snapshot":{handle},"format":"nt"}}"#),
            );
            let text = text.at("data").to_text();
            assert_eq!(text.matches("shacl#detail>").count(), n, "{text}");
            assert_eq!(text.matches("shapesGraphWellFormed").count(), 1, "{text}");
        }
        for (request, name, why) in [
            (
                check("Nothing", "http://ex/b"),
                "InvalidValueError",
                "is not a shape",
            ),
            (
                explain("3"),
                "RequestError",
                "request.result must be an object",
            ),
            (explain("{}"), "RequestError", "request.result.focus_node"),
            (
                explain(&results[0].to_text().replace("severity", "seriousness")),
                "RequestError",
                "unknown field request.result.seriousness",
            ),
            (
                r#"{"op":"shacl_check","index":1,"node":"urn:a","shape":"urn:a"}"#.into(),
                "HandleError",
                "",
            ),
            (build(r#"{"urn:b":":"}"#), "RdfSyntaxError", ""),
            (
                build(r#"{"urn:b":9}"#),
                "HandleError",
                "request.shapes_imports.urn:b",
            ),
            (
                build(r#"{"b":2}"#),
                "InvalidValueError",
                "not an absolute IRI",
            ),
            (
                build("2"),
                "RequestError",
                "request.shapes_imports must be an object",
            ),
            (
                build("{}").replace(":K sh:path :knows ;", ":K"),
                "InvalidValueError",
                "imports that were not given: urn:b",
            ),
        ] {
            let e = err(&mut s, &request);
            assert_eq!(e.at("name"), &Json::Str(name.into()), "{e:?}");
            assert!(e.at("message").to_text().contains(why), "{e:?}");
        }
    }

    #[test]
    fn imports_have_a_format_and_every_answer_names_the_missing_ones() {
        let mut s = Session::new();
        let prefixes = "PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX : <http://ex/> PREFIX owl: <http://www.w3.org/2002/07/owl#>";
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"turtle","data":"<http://ex/a> a <http://ex/P> ."}"#,
        );
        // The import says that a P has a name, and names a graph by an IRI relative to its own.
        let turtle = format!(
            "{prefixes} :S sh:targetClass :P ; sh:property :N . :N sh:path :name ; sh:minCount 1 . <> owl:imports <more> ."
        );
        let import = ok(
            &mut s,
            &format!(
                r#"{{"op":"rdf_parse","format":"turtle","base":"http://ex/lib","data":"{turtle}"}}"#
            ),
        );
        let written = |s: &mut Session, format: &str| {
            let handle = import.at("snapshot").to_text();
            let request =
                format!(r#"{{"op":"rdf_serialize","snapshot":{handle},"format":"{format}"}}"#);
            ok(s, &request).at("data").to_text()
        };
        let mut given = vec![
            format!("\"{turtle}\""),
            format!(r#"{{"data":"{turtle}"}}"#),
            import.at("snapshot").to_text(),
        ];
        for format in ["nquads", "trig", "rdfxml", "jsonld"] {
            given.push(format!(
                r#"{{"data":{},"format":"{format}"}}"#,
                written(&mut s, format)
            ));
        }
        let context =
            r#"{"imports":{"@id":"http://www.w3.org/2002/07/owl#imports","@type":"@id"}}"#;
        let with_context = r#"{\"@context\":\"urn:c\",\"@id\":\"\",\"imports\":\"more\"}"#;
        let shapes = format!("{prefixes} <urn:x> owl:imports <http://ex/lib> .");
        let request = |op: &str, imports: &str| {
            format!(r#"{{{op},"shapes_data":"{shapes}","shapes_imports":{imports}}}"#)
        };
        let ops = [
            r#""op":"index","kind":"shacl","snapshot":1"#,
            r#""op":"shacl_validate","data":1"#,
            r#""op":"shacl_history","snapshot":1"#,
        ];
        for op in ops {
            let none = ok(&mut s, &request(op, "{}"));
            assert_eq!(none.at("missing_imports").to_text(), r#"["http://ex/lib"]"#);
            for document in &given {
                let found = ok(
                    &mut s,
                    &request(op, &format!(r#"{{"http://ex/lib":{document}}}"#)),
                );
                assert_eq!(
                    found.at("missing_imports").to_text(),
                    r#"["http://ex/more"]"#,
                    "{op} {document}"
                );
                let count = match (found.get("results"), found.get("spans")) {
                    (Some(Json::Arr(list)), _) | (_, Some(Json::Arr(list))) => list.len() as i128,
                    (Some(Json::Int(n)), _) => *n,
                    other => panic!("{other:?}"),
                };
                assert_eq!(count, 1, "{op} {document}");
            }
            let contexts = format!(
                r#"{{"http://ex/lib":{{"data":"{with_context}","format":"jsonld","contexts":{{"urn:c":{{"@context":{context}}}}}}}}}"#
            );
            let found = ok(&mut s, &request(op, &contexts));
            assert_eq!(
                found.at("missing_imports").to_text(),
                r#"["http://ex/more"]"#
            );
            for (bad, why) in [
                (
                    r#"{"format":"turtle"}"#,
                    "request.shapes_imports.http://ex/lib.data",
                ),
                (
                    r#"{"data":"","format":"n3"}"#,
                    "request.shapes_imports.http://ex/lib.format",
                ),
                (
                    r#"{"data":"","base":"urn:b"}"#,
                    "request.shapes_imports.http://ex/lib.base",
                ),
                (
                    r#"{"data":"","contexts":{}}"#,
                    "request.shapes_imports.http://ex/lib.contexts",
                ),
            ] {
                let e = err(
                    &mut s,
                    &request(op, &format!(r#"{{"http://ex/lib":{bad}}}"#)),
                );
                assert_eq!(e.at("name"), &Json::Str("RequestError".into()), "{e:?}");
                assert!(e.at("message").to_text().contains(why), "{e:?}");
            }
        }
    }

    #[test]
    fn an_explained_result_is_checked_as_a_whole() {
        let mut s = Session::new();
        let data = "<http://ex/a> a <http://ex/P> .";
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","format":"turtle","data":"{data}"}}"#),
        );
        ok(
            &mut s,
            &format!(r#"{{"op":"index","kind":"shacl","snapshot":1,"shapes_data":"{SHAPES}"}}"#),
        );
        let mut explain = |rest: &str| {
            let request = format!(
                r#"{{"op":"shacl_explain","index":2,"result":{{"focus_node":"http://ex/a","source_shape":"http://ex/S","constraint_component":"http://www.w3.org/ns/shacl#NodeConstraintComponent"{rest}}}}}"#
            );
            crate::testing::call(&mut s, &request)
        };
        let right = r#","path":null,"severity":"urn:s","messages":["m"],"source_constraint":null"#;
        assert_ne!(name_of(&explain(right)), "RequestError");
        for (field, wrong) in [
            ("path", "123"),
            ("severity", "false"),
            ("messages", "999"),
            ("messages", "[1]"),
            ("source_constraint", "{}"),
        ] {
            let e = explain(&format!(r#","{field}":{wrong}"#));
            assert_eq!(name_of(&e), "RequestError", "{field} {wrong}");
            let message = e.at("error").at("message").to_text();
            assert!(
                message.contains(&format!("request.result.{field}")),
                "{message}"
            );
        }
    }

    /// The name of the error in a response, or `""` for a result.
    fn name_of(response: &Json) -> String {
        match response.get("error") {
            Some(e) => crate::testing::text(e.at("name")).to_string(),
            None => String::new(),
        }
    }

    #[test]
    fn entailments_are_validated_and_followed() {
        let mut s = Session::new();
        // Nothing says that a is a P, but its Q does.
        let doc = r#"PREFIX : <http://ex/>\nPREFIX owl: <http://www.w3.org/2002/07/owl#>\n:Q owl:equivalentClass :P .\n:a a :Q ."#;
        let (parse, commit) = (r#""op":"rdf_parse""#, r#""op":"rdf_commit","parent":1"#);
        for (op, data) in [
            (parse, doc.to_string()),
            (commit, format!(r#"{doc}\n:a :name \"A\" . :b a :Q ."#)),
        ] {
            ok(
                &mut s,
                &format!(r#"{{{op},"format":"turtle","data":"{data}"}}"#),
            );
        }
        let shapes = format!(r#""shapes_data":"{SHAPES}""#);
        ok(
            &mut s,
            r#"{"op":"index","kind":"reasoner","snapshot":1,"policy":"dynamic"}"#,
        );
        let validate = |s: &mut Session, data: &str| {
            ok(s, &format!(r#"{{"op":"shacl_validate",{data},{shapes}}}"#))
        };
        assert_eq!(
            validate(&mut s, r#""data":1"#).to_text(),
            r#"{"conforms":true,"results":[],"missing_imports":[]}"#
        );
        let once = validate(&mut s, r#""reasoner":3"#);
        assert!(once.at("results").to_text().contains("http://ex/a"));
        let index = ok(
            &mut s,
            &format!(r#"{{"op":"index","kind":"shacl","reasoner":3,"policy":"dynamic",{shapes}}}"#),
        );
        assert_eq!(index.at("profile"), &Json::Str("owl-rl".into()));
        let report = |j: &Json| (j.at("conforms").clone(), j.at("results").clone());
        let read = ok(&mut s, r#"{"op":"index_read","index":4}"#);
        assert_eq!(report(&read), report(&once));
        // Moved by the snapshot, and by the reasoner that is there already.
        let by_snapshot = ok(&mut s, r#"{"op":"index_at","index":4,"snapshot":2}"#);
        ok(&mut s, r#"{"op":"index_at","index":3,"snapshot":2}"#);
        let by_reasoner = ok(&mut s, r#"{"op":"index_at","index":4,"reasoner":6}"#);
        assert_eq!(by_snapshot.at("mode"), &Json::Str("incremental".into()));
        assert_eq!(by_snapshot.at("stats"), by_reasoner.at("stats"));
        let read = ok(&mut s, r#"{"op":"index_read","index":5}"#);
        assert_eq!(ok(&mut s, r#"{"op":"index_read","index":7}"#), read);
        let moved = validate(&mut s, r#""reasoner":6"#);
        assert_eq!(report(&moved), report(&read));
        assert!(read.at("results").to_text().contains("http://ex/b"));
        assert!(!read.at("results").to_text().contains("http://ex/a"));
        // The history that a reasoner looks back on: a until it has a name, then b.
        let past = format!(r#""op":"shacl_history","reasoner":6,{shapes}"#);
        let spans = ok(&mut s, &format!("{{{past}}}"));
        let Json::Arr(spans) = spans.at("spans") else {
            panic!("no array")
        };
        let of = |i: usize| ["row", "since", "until"].map(|k| spans[i].at(k).to_text());
        let row = |read: &Json| {
            let Json::Arr(results) = read.at("results") else {
                panic!("no array")
            };
            results[0].to_text()
        };
        let version = |index: &Json| index.at("version").to_text();
        let (first, second) = (version(&index), version(&by_snapshot));
        assert_eq!(of(0), [row(&once), first, second.clone()]);
        assert_eq!(of(1), [row(&read), second, "null".into()]);
        assert_eq!(spans.len(), 2);
        // Requests that make no sense.
        ok(
            &mut s,
            &format!(r#"{{"op":"index","kind":"shacl","snapshot":1,{shapes}}}"#),
        );
        let request = |s: &mut Session, fields: &str, name: &str| {
            let e = err(s, &format!("{{{fields}}}"));
            assert_eq!(e.at("name"), &Json::Str(name.into()), "{fields}");
            e.at("message").to_text()
        };
        let build = format!(r#""op":"index","kind":"shacl","reasoner":3,{shapes}"#);
        for fields in [&build, &past] {
            for other in [r#""snapshot":1"#, r#""graph":"urn:g""#] {
                let why = request(&mut s, &format!("{fields},{other}"), "RequestError");
                assert!(why.contains("are exclusive"), "{why}");
            }
        }
        let both = r#""op":"index_at","index":4,"snapshot":2,"reasoner":6"#;
        let why = request(&mut s, both, "RequestError");
        assert!(why.contains("request.snapshot"), "{why}");
        let one = format!(r#""op":"shacl_validate","reasoner":4,{shapes}"#);
        let why = request(&mut s, &one, "RequestError");
        assert!(why.contains("not a reasoner index"), "{why}");
        let asserted = r#""op":"index_at","index":8,"reasoner":6"#;
        request(&mut s, asserted, "IndexMismatchError");
        let changes = r#""op":"shacl_changes","index":4,"other":8"#;
        request(&mut s, changes, "IndexMismatchError");
        assert_eq!(s.live_handles(), (2, 6));
    }

    #[test]
    fn shapes_in_json_ld_take_their_contexts() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"turtle","data":"@prefix ex: <http://ex/> . ex:a a ex:P . ex:b a ex:P ; ex:name \"B\" ."}"#,
        );
        let validate = |shapes: &str| format!(r#"{{"op":"shacl_validate","data":1,{shapes}}}"#);
        let expected = ok(&mut s, &validate(&format!(r#""shapes_data":"{SHAPES}""#)));
        let context = r#"{"@context":{"sh":"http://www.w3.org/ns/shacl#","ex":"http://ex/","sh:path":{"@type":"@id"},"sh:targetClass":{"@type":"@id"}}}"#;
        let body = r#"\"@id\":\"ex:S\",\"sh:targetClass\":\"ex:P\",\"sh:property\":{\"@id\":\"_:g0\",\"sh:path\":\"ex:name\",\"sh:minCount\":1,\"sh:message\":{\"@value\":\"a name\",\"@language\":\"en\"}}"#;
        let named = format!(
            r#""shapes_format":"jsonld","shapes_data":"{{\"@context\":\"../shapes\",{body}}}""#
        );
        let bare = format!(r#""shapes_format":"jsonld","shapes_data":"{{{body}}}""#);
        for shapes in [
            format!(
                r#"{named},"shapes_base":"http://ex/a/b","shapes_contexts":{{"http://ex/shapes":{context}}}"#
            ),
            format!(r#"{bare},"shapes_expand_context":{context}"#),
            format!(
                r#"{bare},"shapes_expand_context":"http://ex/shapes","shapes_contexts":{{"http://ex/shapes":{context}}}"#
            ),
        ] {
            assert_eq!(ok(&mut s, &validate(&shapes)), expected, "{shapes}");
        }
        // Without the context, and with the fields of `rdf_parse`, the document cannot be read.
        for more in ["", r#","contexts":{"http://ex/shapes":{}}"#] {
            let e = err(
                &mut s,
                &validate(&format!(r#"{named},"shapes_base":"http://ex/a/b"{more}"#)),
            );
            assert_eq!(e.at("name"), &Json::Str("RdfSyntaxError".into()));
        }
        for (field, message) in [
            (
                r#""shapes_contexts":3"#,
                "shapes_contexts must be an object",
            ),
            (
                r#""shapes_expand_context":3"#,
                "a JSON-LD context must be text or an object",
            ),
            (r#""shapes_rdf_direction":"up""#, "rdf_direction must be"),
        ] {
            let e = err(&mut s, &validate(&format!("{bare},{field}")));
            assert!(e.at("message").to_text().contains(message), "{e:?}");
        }
    }

    #[test]
    fn graphs_of_a_dataset_are_selected() {
        let mut s = Session::new();
        let doc = SHAPES
            .replace("ex:S sh:", "<urn:shapes> { ex:S sh:")
            .replace(" ] .", " ] . }");
        let doc = format!(
            "{doc} <urn:onto> {{ ex:Q <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:P . }} \
             <urn:data> {{ ex:a a ex:Q . }} ex:b a ex:P ."
        );
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","format":"trig","data":"{doc}"}}"#),
        );
        let focus = |r: &Json| -> Vec<String> {
            let Json::Arr(results) = r.at("results") else {
                panic!("results")
            };
            let node = |x: &Json| x.at("focus_node").to_text();
            results.iter().map(node).collect()
        };
        let mut validate = |shapes: &str, graph: &str| {
            let fields = format!(r#""shapes_graph":"urn:shapes",{shapes},"graph":{graph}"#);
            let once = ok(
                &mut s,
                &format!(r#"{{"op":"shacl_validate","data":1,{fields}}}"#),
            );
            let index = ok(
                &mut s,
                &format!(r#"{{"op":"index","kind":"shacl","snapshot":1,{fields}}}"#),
            );
            let read = format!(
                r#"{{"op":"index_read","index":{}}}"#,
                index.at("index").to_text()
            );
            let read = ok(&mut s, &read);
            for field in ["conforms", "results"] {
                assert_eq!(read.at(field), once.at(field));
            }
            (focus(&once), index.at("graph").to_text())
        };
        for shapes in [
            r#""shapes":1"#.to_string(),
            format!(r#""shapes_format":"trig","shapes_data":"{doc}""#),
        ] {
            // The class of a is one of the targets by the ontology alone.
            let (a, b) = (
                r#""http://ex/a""#.to_string(),
                r#""http://ex/b""#.to_string(),
            );
            for (graph, expected, read) in [
                (r#""urn:data""#, vec![], r#""urn:data""#),
                (r#"["urn:data"]"#, vec![], r#""urn:data""#),
                (
                    r#"["urn:onto","urn:data"]"#,
                    vec![a.clone()],
                    r#"["urn:data","urn:onto"]"#,
                ),
                (
                    r#"["urn:onto",null,"urn:data"]"#,
                    vec![a, b.clone()],
                    r#"[null,"urn:data","urn:onto"]"#,
                ),
                ("null", vec![b.clone()], "null"),
                ("[null]", vec![b], "null"),
            ] {
                assert_eq!(validate(&shapes, graph), (expected, read.to_string()));
            }
        }
        for (graph, name) in [
            ("[]", "InvalidValueError"),
            (r#"["urn:data","no graph"]"#, "InvalidValueError"),
            ("7", "RequestError"),
            ("[7]", "RequestError"),
        ] {
            for field in ["graph", "shapes_graph"] {
                let request =
                    format!(r#"{{"op":"shacl_validate","data":1,"shapes":1,"{field}":{graph}}}"#);
                assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
            }
        }
    }

    #[test]
    fn shacl_requests_are_checked() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"nt","data":"<http://ex/a> <http://ex/p> <http://ex/b> ."}"#,
        );
        let e = err(&mut s, r#"{"op":"shacl_validate","data":1}"#);
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(
            &mut s,
            r#"{"op":"shacl_validate","data":1,"shapes":1,"shapes_data":""}"#,
        );
        assert!(e.at("message").to_text().contains("exclusive"));
        let e = err(
            &mut s,
            r#"{"op":"shacl_validate","data":1,"shapes_data":"<http://ex/s> <http://www.w3.org/ns/shacl#targetNode"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RdfSyntaxError".into()));
        let e = err(
            &mut s,
            r#"{"op":"shacl_validate","data":1,"shapes_data":"<http://ex/s> <http://www.w3.org/ns/shacl#targetNode> <http://ex/x> ; <http://www.w3.org/ns/shacl#minCount> \"x\" ."}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("InvalidValueError".into()));
        for (format, data) in [("jsonld", "{}"), ("rdfxml", "<a xmlns='urn:'/>")] {
            ok(
                &mut s,
                &format!(
                    r#"{{"op":"shacl_validate","data":1,"shapes_data":"{data}","shapes_format":"{format}"}}"#
                ),
            );
        }
        let e = err(
            &mut s,
            r#"{"op":"shacl_validate","data":1,"shapes_data":"","shapes_format":"bad"}"#,
        );
        assert_eq!(
            e.at("message"),
            &Json::Str(
                r#"request.shapes_format must be "ntriples", "nquads", "turtle", "trig", "rdfxml" or "jsonld", not "bad""#
                    .into()
            )
        );
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"shacl","shapes":1,"policy":"eager"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        for graph in [r#""http://ex/g ""#, r#""\"http://ex/g\"""#] {
            for op in [
                r#""op":"index","snapshot":1,"kind":"shacl""#,
                r#""op":"shacl_validate","data":1"#,
            ] {
                let e = err(&mut s, &format!(r#"{{{op},"shapes":1,"graph":{graph}}}"#));
                assert_eq!(e.at("name"), &Json::Str("InvalidValueError".into()));
            }
        }
        ok(
            &mut s,
            r#"{"op":"create","directed":false,"edits":[{"op":"add_node","id":"a"}]}"#,
        );
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":2,"kind":"shacl","shapes":1}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("GraphKindError".into()));
        ok(&mut s, r#"{"op":"index","snapshot":2,"kind":"components"}"#);
        let e = err(&mut s, r#"{"op":"shacl_report","index":3}"#);
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(
            &mut s,
            r#"{"op":"shacl_validate","data":1,"shapes":1,"bogus":true}"#,
        );
        assert!(
            e.at("message")
                .to_text()
                .contains("unknown field request.bogus")
        );
        assert_eq!(s.live_handles(), (2, 1));
    }
}
