//! The SHACL operations of the protocol (see `docs/wasm.md`): `shacl` indexes (built with
//! `index`, moved with `index_at`, read with `index_read`, compared with `shacl_changes`), the
//! one-shot `shacl_validate`, and `shacl_report`, the report graph of an index as a snapshot.

use chronograph_core::rdf::{self, Format};
use chronograph_core::shacl::{Shapes, ValidationResult, Validator};
use chronograph_core::{Snapshot, UpdatePolicy};

use crate::args::Args;
use crate::convert::{ApiError, uint};
use crate::json::{Json, obj};
use crate::rdf::graphs_json;

/// Resolves the snapshot handle in a field of the request.
pub(crate) type Resolve<'a> = &'a dyn Fn(&str) -> Result<Snapshot, ApiError>;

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
/// `shapes_format` (default `"turtle"`) with an optional `shapes_base`. The shapes graph is the
/// default graph or what `shapes_graph` selects.
fn shapes(a: &Args<'_>, snapshot: Resolve<'_>) -> Result<Shapes, ApiError> {
    let graphs = a.graphs("shapes_graph")?;
    match (a.opt("shapes").is_some(), a.opt("shapes_data").is_some()) {
        (true, false) => Ok(Shapes::from_snapshot_graphs(&snapshot("shapes")?, &graphs)?),
        (false, true) => {
            let text = a.str("shapes_data")?;
            let name = a.str_or("shapes_format", "turtle")?;
            let format = Format::from_name(name).ok_or_else(|| {
                ApiError::request(format!(
                    "{} must be \"ntriples\", \"nquads\", \"turtle\" or \"trig\", not {name:?}",
                    a.field("shapes_format")
                ))
            })?;
            rdf::parse_dataset(text, format, a.opt_str("shapes_base")?)
                .and_then(|dataset| Shapes::from_dataset_graphs(&dataset, &graphs))
                .map_err(|e| crate::rdf::rdf_error(text, e))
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
    ])
}

fn results_json(results: &[ValidationResult]) -> Json {
    Json::Arr(results.iter().map(result_json).collect())
}

/// The `shacl` kind of `index`: `shapes` or `shapes_data` (see [`shapes`]), `policy`
/// ("conservative") and `graph` (the data graph, see [`Args::graphs`]).
pub(crate) fn build(
    s: &Snapshot,
    a: &Args<'_>,
    snapshot: Resolve<'_>,
) -> Result<Validator, ApiError> {
    let shapes = shapes(a, snapshot)?;
    let graphs = a.graphs("graph")?;
    Ok(Validator::build_on(s, &graphs, &shapes, policy(a)?)?)
}

/// The index summary of a SHACL validator.
pub(crate) fn summary(handle: u64, v: &Validator) -> Json {
    let st = v.stats();
    let n = |x: u64| uint(u128::from(x));
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("shacl".into())),
        ("version", Json::Str(v.version_id().to_string())),
        ("mode", Json::Str(v.mode().as_str().into())),
        ("policy", Json::Str(v.policy().as_str().into())),
        ("conforms", Json::Bool(v.conforms())),
        ("results", uint(v.result_count() as u128)),
        ("focus_nodes", n(v.focus_node_count())),
        ("graph", graphs_json(v.graphs())),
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

/// `shacl_changes` (`index`, `other`) → `{version, added: [results], removed: [results]}`.
pub(crate) fn changes(v: &Validator, other: &Validator) -> Result<Json, ApiError> {
    let c = v.changes(other)?;
    Ok(obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", results_json(&c.added)),
        ("removed", results_json(&c.removed)),
    ]))
}

/// The one-shot `shacl_validate`: `data` (a snapshot handle), the shapes and `graph` →
/// `{conforms, results}`.
pub(crate) fn validate(a: &Args<'_>, snapshot: Resolve<'_>) -> Result<Json, ApiError> {
    let data = snapshot("data")?;
    let shapes = shapes(a, snapshot)?;
    let graphs = a.graphs("graph")?;
    let v = Validator::build_on(&data, &graphs, &shapes, UpdatePolicy::Conservative)?;
    Ok(obj([
        ("conforms", Json::Bool(v.conforms())),
        ("results", results_json(&v.results())),
    ]))
}

/// `shacl_report`: the report graph of a SHACL index as a new snapshot.
pub(crate) fn report(v: &Validator) -> Result<Snapshot, ApiError> {
    Ok(v.report().to_snapshot("SHACL validation report")?)
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::{Json, parse};

    fn reply(s: &mut Session, request: &str) -> Json {
        parse(&s.handle(request)).expect("responses are valid JSON")
    }

    fn ok(s: &mut Session, request: &str) -> Json {
        let r = reply(s, request);
        match r.get("ok") {
            Some(v) => v.clone(),
            None => panic!("{request} failed: {}", r.to_text()),
        }
    }

    fn err(s: &mut Session, request: &str) -> Json {
        let r = reply(s, request);
        match r.get("error") {
            Some(e) => e.clone(),
            None => panic!("{request} unexpectedly succeeded: {}", r.to_text()),
        }
    }

    const SHAPES: &str = r#"@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> . ex:S sh:targetClass ex:P ; sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:message \"a name\"@en ] ."#;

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
            r#"{"conforms":false,"results":[{"focus_node":"http://ex/a","path":"http://ex/name","value":null,"source_shape":"_:g0","constraint_component":"http://www.w3.org/ns/shacl#MinCountConstraintComponent","severity":"http://www.w3.org/ns/shacl#Violation","messages":["\"a name\"@en"]}]}"#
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
        assert_eq!(once.to_text(), r#"{"conforms":true,"results":[]}"#);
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
            assert_eq!(ok(&mut s, &read), once);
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
