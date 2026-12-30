//! The SPARQL operations of the protocol (see `docs/wasm.md`): `sparql_query`,
//! `sparql_read_results` and `sparql_update`.

use chronograph_core::rdf::Term;
use chronograph_core::sparql::{self, QueryOptions, QueryResult, ResultsFormat, UpdateOptions};
use chronograph_core::{Error, Snapshot};

use crate::args::Args;
use crate::convert::{ApiError, uint};
use crate::json::{self, Json};
use crate::library::Output;
use crate::rdf::rdf_error;

/// Converts an engine error, given the request text (for the position of a syntax error).
pub(crate) type ErrorOf<'e> = &'e dyn Fn(&str, Error) -> ApiError;

fn seed(a: &Args) -> Result<u64, ApiError> {
    Ok(match a.opt("seed") {
        Some(_) => a.u64("seed")?,
        None => 0,
    })
}

pub(crate) fn max_solutions(a: &Args) -> Result<Option<u64>, ApiError> {
    Ok(match a.opt("max_solutions") {
        Some(_) => Some(a.u64("max_solutions")?),
        None => None,
    })
}

fn owned(s: Option<&str>) -> Option<String> {
    s.map(str::to_owned)
}

fn bindings(a: &Args) -> Result<Vec<(String, Term)>, ApiError> {
    let mut bindings = Vec::new();
    for (name, id) in a.opt_labels("params")?.unwrap_or_default() {
        let term = Term::from_node_id(id)
            .map_err(|e| ApiError::request(format!("{}.{name}: {e}", a.field("params"))))?;
        bindings.push((name.to_owned(), term));
    }
    Ok(bindings)
}

pub(crate) fn query_options(a: &Args) -> Result<QueryOptions, ApiError> {
    let bindings = bindings(a)?;
    Ok(QueryOptions {
        base: owned(a.opt_str("base")?),
        bindings,
        now: owned(a.opt_str("now")?),
        seed: seed(a)?,
        max_solutions: max_solutions(a)?,
        service: None,
    })
}

/// Runs `sparql_query`: the SPARQL 1.1 Query Results JSON Format for `SELECT` and `ASK`, or with
/// `"format"` the text of another results format; the triples (node IDs) of `CONSTRUCT` and
/// `DESCRIBE`, or with `"output": "snapshot"` those triples as the root snapshot of a new lineage.
pub(crate) fn query(s: &Snapshot, a: &Args, error: ErrorOf<'_>) -> Result<Output, ApiError> {
    let text = a.str("query")?;
    let options = query_options(a)?;
    let as_snapshot = match a.str_or("output", "triples")? {
        "triples" => false,
        "snapshot" => true,
        other => {
            return Err(ApiError::request(format!(
                "{} must be \"triples\" or \"snapshot\", not {other:?}",
                a.field("output")
            )));
        }
    };
    let format = a.str_or("format", "json")?;
    if !["json", "csv", "tsv", "xml"].contains(&format) {
        return Err(ApiError::request(format!(
            "{} must be \"json\", \"csv\", \"tsv\" or \"xml\", not {format:?}",
            a.field("format")
        )));
    }
    let message = a.str_or("message", "")?;
    let result = sparql::query(s, text, &options).map_err(|e| error(text, e))?;
    if as_snapshot && !matches!(result, QueryResult::Graph(_)) {
        return Err(ApiError::request(format!(
            "{}: only CONSTRUCT and DESCRIBE results are graphs",
            a.field("output")
        )));
    }
    // (A graph has no results format, and neither CSV nor TSV has the answer of an `ASK`.)
    let document = match format {
        "csv" => result.to_csv()?,
        "tsv" => result.to_tsv()?,
        "xml" => result.to_xml()?,
        _ => {
            return Ok(match &result {
                QueryResult::Graph(_) if as_snapshot => {
                    Output::Snapshot(result.to_snapshot(message)?)
                }
                QueryResult::Graph(triples) => Output::Value(json::obj([(
                    "triples",
                    Json::Arr(triples.iter().map(node_ids).collect()),
                )])),
                _ => Output::Value(Json::Written(result.to_json()?)),
            });
        }
    };
    Ok(Output::Value(json::obj([("text", Json::Str(document))])))
}

/// Runs `sparql_read_results`: a `SELECT` or `ASK` result that another program has written, as
/// `sparql_query` gives one.
pub(crate) fn read_results(a: &Args) -> Result<Json, ApiError> {
    let format = ResultsFormat::from_name(a.str("format")?)
        .map_err(|e| ApiError::request(format!("{}: {e}", a.field("format"))))?;
    let data = a.str("data")?;
    let result = sparql::read_results(data, format).map_err(|e| rdf_error(data, e))?;
    Ok(Json::Written(result.to_json()?))
}

fn node_ids(t: &sparql::Assertion) -> Json {
    Json::Arr(vec![
        Json::Str(t.subject().to_node_id()),
        Json::Str(t.predicate().as_str().to_owned()),
        Json::Str(t.object().to_node_id()),
    ])
}

/// What `sparql_update` committed: the child snapshot, whether it has its parent's content, and
/// the counts of the request.
pub(crate) struct Updated {
    pub(crate) child: Snapshot,
    pub(crate) unchanged: bool,
    pub(crate) counts: Vec<(String, Json)>,
}

/// Runs `sparql_update` on a branch of `parent` and commits it.
pub(crate) fn update(parent: &Snapshot, a: &Args, error: ErrorOf<'_>) -> Result<Updated, ApiError> {
    let text = a.str("update")?;
    let options = UpdateOptions {
        base: owned(a.opt_str("base")?),
        bindings: bindings(a)?,
        now: owned(a.opt_str("now")?),
        seed: seed(a)?,
        max_solutions: max_solutions(a)?,
        load: None,
        service: None,
    };
    let (message, timestamp) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
    let mut g = parent.branch();
    let stats = sparql::update(&mut g, text, &options).map_err(|e| error(text, e))?;
    let unchanged = !g.has_uncommitted_edits();
    let child = match timestamp {
        Some(t) => g.commit_at(message, t)?,
        None => g.commit(message),
    };
    let count = |n: usize| uint(n as u128);
    let counts = vec![
        ("operations".to_string(), count(stats.operations)),
        ("deleted".to_string(), count(stats.deleted)),
        ("inserted".to_string(), count(stats.inserted)),
    ];
    Ok(Updated {
        child,
        unchanged,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::Json;
    use crate::testing::{err, int, ok, text};

    const DATA: &str = r#"<http://ex/a> <http://ex/knows> <http://ex/b> .\n<http://ex/b> <http://ex/knows> <http://ex/c> .\n<http://ex/c> <http://ex/age> \"41\"^^<http://www.w3.org/2001/XMLSchema#integer> ."#;

    fn load(s: &mut Session) -> i128 {
        let parsed = ok(
            s,
            &format!(r#"{{"op":"rdf_parse","data":"{DATA}","format":"nt"}}"#),
        );
        int(parsed.at("snapshot"))
    }

    #[test]
    fn new_blank_nodes_are_none_of_those_in_parameters() {
        let mut s = Session::new();
        let h = load(&mut s);
        let mut run = |query: &str| {
            let t = "<<( _:sparql1 <urn:p> <<( <urn:s> <urn:p> _:sparql1 )>> )>>";
            let request = format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"{query}","params":{{"t":"{t}"}}}}"#
            );
            ok(&mut s, &request).to_text()
        };
        // Whatever looks into the parameter first.
        for look in ["", "BIND(SUBJECT(?t) AS ?inside)"] {
            let triples = run(&format!(
                "CONSTRUCT {{ [] <urn:says> ?t }} WHERE {{ {look} }}"
            ));
            let start = r#"{"triples":[["_:sparql2","urn:says","<<( _:sparql1 "#;
            assert!(triples.starts_with(start), "{triples}");
        }
        for args in ["BNODE(), SUBJECT(?t)", "SUBJECT(?t), BNODE()"] {
            let same = run(&format!("ASK {{ FILTER(sameTerm({args})) }}"));
            assert_eq!(same, r#"{"head":{},"boolean":false}"#);
        }
    }

    #[test]
    fn queries_return_results_json_triples_or_snapshots() {
        let mut s = Session::new();
        let h = load(&mut s);
        let select = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT ?x {{ ?who <http://ex/knows>+ ?x }} ORDER BY ?x","params":{{"who":"http://ex/a"}}}}"#
            ),
        );
        assert_eq!(
            select.to_text(),
            r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"uri","value":"http://ex/b"}},{"x":{"type":"uri","value":"http://ex/c"}}]}}"#
        );
        let ask = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"ASK {{ ?s <http://ex/age> ?a FILTER(?a > 40 && REGEX(STR(?s), \"/C$\", \"i\")) }}"}}"#
            ),
        );
        assert_eq!(ask.to_text(), r#"{"head":{},"boolean":true}"#);
        let query = r#""query":"SELECT ?s ?a { ?s <http://ex/age> ?a }""#;
        for (format, start) in [
            ("csv", "s,a\r\nhttp://ex/c,41\r\n"),
            ("tsv", "?s\t?a\n<http://ex/c>\t41\n"),
            (
                "xml",
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<sparql ",
            ),
        ] {
            let request =
                format!(r#"{{"op":"sparql_query","snapshot":{h},{query},"format":"{format}"}}"#);
            assert!(text(ok(&mut s, &request).at("text")).starts_with(start));
        }
        for bad in [
            format!(r#"{{"op":"sparql_query","snapshot":{h},{query},"format":"yaml"}}"#),
            format!(r#"{{"op":"sparql_query","snapshot":{h},"query":"ASK {{}}","format":"csv"}}"#),
        ] {
            err(&mut s, &bad);
        }
        let construct = r#""query":"CONSTRUCT { ?y <http://ex/knownBy> ?x } WHERE { ?x <http://ex/knows> ?y }""#;
        let triples = ok(
            &mut s,
            &format!(r#"{{"op":"sparql_query","snapshot":{h},{construct}}}"#),
        );
        assert_eq!(
            triples.to_text(),
            r#"{"triples":[["http://ex/b","http://ex/knownBy","http://ex/a"],["http://ex/c","http://ex/knownBy","http://ex/b"]]}"#
        );
        let snapshot = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},{construct},"output":"snapshot","message":"inverse"}}"#
            ),
        );
        assert_eq!(text(snapshot.at("message")), "inverse");
        assert_eq!(int(snapshot.at("edges")), 2);
        // A graph has none of the formats, whatever it is to become.
        for query in [construct, r#""query":"DESCRIBE <http://ex/a>""#] {
            for format in ["csv", "tsv", "xml"] {
                for output in ["triples", "snapshot"] {
                    let request = format!(
                        r#"{{"op":"sparql_query","snapshot":{h},{query},"format":"{format}","output":"{output}"}}"#
                    );
                    let e = err(&mut s, &request);
                    assert_eq!(text(e.at("name")), "InvalidValueError", "{request}");
                }
            }
        }
        let now = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT (YEAR(NOW()) AS ?y) (RAND() AS ?r) {{}}","now":"2026-01-02T03:04:05Z","seed":7}}"#
            ),
        );
        assert!(now.to_text().contains(r#""value":"2026""#), "{now:?}");
        assert_eq!(s.live_handles(), (2, 0));
    }

    #[test]
    fn results_may_nest_deeper_than_requests() {
        let mut s = Session::new();
        // Each level is two objects in the results format, and RDF has up to 64.
        for depth in [1, 61, 62, 64] {
            let (open, close) = ("<<( <urn:x> <urn:y> ".repeat(depth), " )>>".repeat(depth));
            let data = format!("<urn:a> <urn:p> {open}<urn:z>{close} .");
            let request = format!(r#"{{"op":"rdf_parse","data":"{data}","format":"nt"}}"#);
            let h = int(ok(&mut s, &request).at("snapshot"));
            let request = format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT ?o {{ ?s ?p ?o }}"}}"#
            );
            let uri = |i: &str| format!(r#"{{"type":"uri","value":"urn:{i}"}}"#);
            let term = (0..depth).fold(uri("z"), |object, _| {
                let (subject, predicate) = (uri("x"), uri("y"));
                format!(
                    r#"{{"type":"triple","value":{{"subject":{subject},"predicate":{predicate},"object":{object}}}}}"#
                )
            });
            assert_eq!(
                s.handle(&request),
                format!(
                    r#"{{"ok":{{"head":{{"vars":["o"]}},"results":{{"bindings":[{{"o":{term}}}]}}}}}}"#
                )
            );
        }
        // A request may not.
        let deep = format!("{}1{}", "[".repeat(129), "]".repeat(129));
        assert!(text(err(&mut s, &deep).at("message")).contains("nesting deeper than 128 levels"));
    }

    #[test]
    fn updates_commit_a_child_with_counts() {
        let mut s = Session::new();
        let h = load(&mut s);
        let updated = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_update","parent":{h},"update":"DELETE {{ ?s <http://ex/age> ?a }} INSERT {{ ?s <http://ex/age> ?b }} WHERE {{ ?s <http://ex/age> ?a BIND(?a + 1 AS ?b) }} ; INSERT DATA {{ GRAPH <http://ex/g> {{ <http://ex/c> <http://ex/knows> <http://ex/a> }} }}","message":"birthday","timestamp":9}}"#
            ),
        );
        assert_eq!(
            (
                int(updated.at("operations")),
                int(updated.at("deleted")),
                int(updated.at("inserted"))
            ),
            (2, 1, 2)
        );
        assert_eq!(text(updated.at("message")), "birthday");
        assert_eq!(int(updated.at("timestamp")), 9);
        let child = int(updated.at("snapshot"));
        let age = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{child},"query":"SELECT ?a ?g {{ <http://ex/c> <http://ex/age> ?a GRAPH ?g {{ ?x ?p ?y }} }}"}}"#
            ),
        );
        assert!(age.to_text().contains(r#""value":"42""#), "{age:?}");
        assert!(
            age.to_text().contains(r#""value":"http://ex/g""#),
            "{age:?}"
        );
        // An update that changes nothing commits a child with its parent's content.
        let same = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_update","parent":{h},"update":"DELETE DATA {{ <http://ex/x> <http://ex/p> <http://ex/y> }}"}}"#
            ),
        );
        assert_eq!(
            same.at("digest"),
            ok(&mut s, &format!(r#"{{"op":"info","snapshot":{h}}}"#)).at("digest")
        );
        assert_eq!(s.live_handles(), (3, 0));
    }

    #[test]
    fn results_of_other_endpoints_are_read() {
        let mut s = Session::new();
        let r = ok(
            &mut s,
            r#"{"op":"sparql_read_results","format":"tsv","data":"?a\t?b\n<http://ex/a>\t\n"}"#,
        );
        let rows = r.at("results").at("bindings");
        let Json::Arr(rows) = rows else {
            panic!("{r:?}")
        };
        assert_eq!(text(rows[0].at("a").at("value")), "http://ex/a");
        let e = err(
            &mut s,
            r#"{"op":"sparql_read_results","format":"tsv","data":"?a\n\"\ud83d\ude00\"x"}"#,
        );
        assert_eq!(text(e.at("name")), "RdfSyntaxError");
        assert_eq!((int(e.at("line")), int(e.at("column"))), (2, 5));
        let e = err(
            &mut s,
            r#"{"op":"sparql_read_results","format":"csv","data":"a"}"#,
        );
        assert!(text(e.at("message")).contains("no types"), "{e:?}");
    }

    #[test]
    fn update_parameters_apply_to_every_operation() {
        let mut s = Session::new();
        let h = load(&mut s);
        let updated = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_update","parent":{h},"update":"INSERT DATA {{ GRAPH ?g {{ ?s <urn:p> ?o }} }} ; MOVE GRAPH ?g TO DEFAULT","params":{{"g":"urn:g","?s":"urn:a","o":"\"hello\"@en"}}}}"#
            ),
        );
        let child = int(updated.at("snapshot"));
        let result = ok(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{child},"query":"ASK {{ <urn:a> <urn:p> \"hello\"@en }}"}}"#
            ),
        );
        assert_eq!(result.at("boolean"), &Json::Bool(true));
        let error = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_update","parent":{h},"update":"CLEAR GRAPH ?g","params":{{"g":"\"literal\""}}}}"#
            ),
        );
        assert_eq!(text(error.at("name")), "QuerySyntaxError");
        assert_eq!(int(error.at("position")), 12);
        assert_eq!(s.live_handles(), (2, 0));
    }

    #[test]
    fn errors_have_classes_and_javascript_positions() {
        let mut s = Session::new();
        let h = load(&mut s);
        // The offset counts UTF-16 code units, as JavaScript strings do.
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT * {{ <http://ex/\ud83d\ude00> ?p ?o ) }}"}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "QuerySyntaxError");
        assert_eq!(int(e.at("position")), 32);
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_update","parent":{h},"update":"INSERT DATA {{ <http://ex/x> <http://ex/p> 1 }} ; DROP GRAPH <http://ex/missing>"}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "InvalidValueError");
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT (NOW() AS ?t) {{}}"}}"#
            ),
        );
        assert!(text(e.at("message")).contains("now"), "{e:?}");
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT * {{ ?a ?p ?b . ?c ?q ?d }}","max_solutions":5}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "LimitExceededError");
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"ASK {{}}","output":"snapshot"}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "RequestError");
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"ASK {{}}","params":{{"x":"not a term\n"}}}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "RequestError");
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"sparql_query","snapshot":{h},"query":"SELECT * {{}}","params":{{"x\ty":"urn:v"}},"format":"tsv"}}"#
            ),
        );
        assert_eq!(text(e.at("name")), "InvalidValueError");
        let simple = ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"http://a"}]}"#,
        );
        let g = int(simple.at("snapshot"));
        let e = err(
            &mut s,
            &format!(r#"{{"op":"sparql_query","snapshot":{g},"query":"ASK {{ ?s ?p ?o }}"}}"#),
        );
        assert_eq!(text(e.at("name")), "GraphKindError");
        let e = err(
            &mut s,
            &format!(r#"{{"op":"sparql_query","snapshot":{h},"query":"ASK {{}}","bogus":1}}"#),
        );
        assert!(text(e.at("message")).contains("unknown field request.bogus"));
        assert_eq!(s.live_handles(), (2, 0));
    }
}
