//! The RDF operations of the protocol (see `docs/wasm.md`): `rdf_parse`, `rdf_commit`,
//! `rdf_append`, `rdf_parse_dataset`, `rdf_serialize`, `rdf_canonicalize`, `jsonld_expand` and `jsonld_compact`.

use chronograph_core::rdf::jsonld::{Options as JsonLd, RdfDirection};
use chronograph_core::rdf::{
    self, CanonicalOptions, Dropped, Format, Graphs, HashAlgorithm, ParseOptions, Prefixes,
};
use chronograph_core::{Error, Graph, Snapshot};

use crate::args::Args;
use crate::convert::{ApiError, dict, plain_json, uint};
use crate::json::{Json, obj};

pub(crate) enum Output {
    Fields(Vec<(String, Json)>),
    Snapshot(Snapshot, Vec<(String, Json)>),
}

/// The graphs an index reads as one, as [`Args::graphs`] takes them.
pub(crate) fn graphs_json(graphs: &Graphs) -> Json {
    let name = |g: Option<&str>| g.map_or(Json::Null, |g| Json::Str(g.to_owned()));
    let mut names: Vec<Json> = graphs.iter().map(name).collect();
    match names.len() {
        1 => names.remove(0),
        _ => Json::Arr(names),
    }
}

/// An error of reading `text`; syntax errors become `RdfSyntaxError` with JavaScript positions:
/// `line` (1-based), `column` (1-based, UTF-16 code units) and `offset` (UTF-16 code units from
/// the start of `text`).
pub(crate) fn rdf_error(text: &str, e: Error) -> ApiError {
    let Error::RdfSyntax {
        message,
        line,
        offset,
        ..
    } = e
    else {
        return e.into();
    };
    let (column, offset) = js_position(text, offset);
    ApiError {
        name: "RdfSyntaxError",
        kind: "InvalidValue",
        message: format!(
            "RDF syntax error at line {line}, column {column} (offset {offset}): {message}"
        ),
        details: vec![
            ("line", uint(line as u128)),
            ("column", uint(column as u128)),
            ("offset", uint(offset as u128)),
        ],
    }
}

fn js_position(text: &str, offset: usize) -> (usize, usize) {
    let mut at = offset.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let head = &text[..at];
    let line_start = head.rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let column = head[line_start..].encode_utf16().count() + 1;
    (column, head.encode_utf16().count())
}

fn report(text: &str, dropped: &Dropped) -> [(String, Json); 2] {
    let entries = dropped
        .entries()
        .into_iter()
        .map(|entry| {
            let (column, offset) = js_position(text, entry.offset);
            obj([
                ("reason", Json::Str(entry.reason.as_str().into())),
                ("value", Json::Str(entry.value)),
                ("line", uint(entry.line as u128)),
                ("column", uint(column as u128)),
                ("offset", uint(offset as u128)),
            ])
        })
        .collect();
    [
        ("dropped".into(), Json::Arr(entries)),
        ("dropped_count".into(), uint(dropped.count() as u128)),
    ]
}

/// The RDF format that the field `field` names.
pub(crate) fn format(
    a: &Args,
    field: &str,
    default: Option<&'static str>,
) -> Result<Format, ApiError> {
    let name = match default {
        Some(d) => a.str_or(field, d)?,
        None => a.str(field)?,
    };
    Format::from_name(name).ok_or_else(|| {
        ApiError::request(format!(
            "{} must be \"ntriples\", \"nquads\", \"turtle\", \"trig\", \"rdfxml\" or \"jsonld\", not {name:?}",
            a.field(field)
        ))
    })
}

fn work_limit(a: &Args) -> Result<Option<u64>, ApiError> {
    Ok(match a.opt("work_limit") {
        Some(_) => Some(a.u64("work_limit")?),
        None => None,
    })
}

fn context_text(value: &Json, what: &str, initial: bool) -> Result<String, ApiError> {
    if let Json::Str(text) = value {
        return Ok(text.clone());
    }
    if dict(value).is_none() && !(initial && matches!(value, Json::Arr(_))) {
        return Err(ApiError::request(
            "a JSON-LD context must be text or an object",
        ));
    }
    let mut text = String::new();
    plain_json(value, what)?.write(&mut text);
    Ok(text)
}

/// The options of reading JSON-LD in the fields `contexts`, `expand_context` and `rdf_direction`, whose names
/// begin with `prefix`.
pub(crate) fn jsonld(a: &Args, prefix: &str) -> Result<JsonLd, ApiError> {
    let field = format!("{prefix}expand_context");
    Ok(JsonLd {
        expand_context: a
            .opt(&field)
            .map(|v| context_text(v, &field, true))
            .transpose()?,
        ..jsonld_options(a, prefix)?
    })
}

fn jsonld_options(a: &Args, prefix: &str) -> Result<JsonLd, ApiError> {
    let mut options = JsonLd {
        rdf_direction: a
            .opt_str(&format!("{prefix}rdf_direction"))?
            .map(RdfDirection::parse)
            .transpose()?,
        ..JsonLd::default()
    };
    let field = format!("{prefix}contexts");
    if let Some(value) = a.opt(&field) {
        let entries =
            dict(value).ok_or_else(|| ApiError::request(format!("{field} must be an object")))?;
        for (url, doc) in entries {
            options
                .contexts
                .insert(url.clone(), context_text(doc, &field, false)?);
        }
    }
    Ok(options)
}

fn dataset(a: &Args, dropped: Option<Dropped>) -> Result<rdf::Dataset, ApiError> {
    let (text, format, base) = (
        a.str("data")?,
        format(a, "format", None)?,
        a.opt_str("base")?,
    );
    match format {
        Format::JsonLd => JsonLd {
            dropped,
            ..jsonld(a, "")?
        }
        .parse_dataset(text, base),
        _ => ParseOptions {
            base: base.map(str::to_owned),
            dropped,
            ..ParseOptions::default()
        }
        .parse_dataset(text, format),
    }
    .map_err(|e| rdf_error(text, e))
}

/// Reads the document of the request into `g` and commits.
fn import_and_commit(
    mut g: Graph,
    a: &Args,
    append: bool,
    dropped: Option<Dropped>,
) -> Result<Snapshot, ApiError> {
    let (text, format) = (a.str("data")?, format(a, "format", None)?);
    let options = ParseOptions {
        base: a.opt_str("base")?.map(str::to_owned),
        work_limit: work_limit(a)?,
        dropped,
    };
    match (format, append) {
        (Format::JsonLd, true) => jsonld(a, "")?.append_into(&mut g, text, &options),
        (Format::JsonLd, false) => jsonld(a, "")?.load_into(&mut g, text, &options),
        (_, true) => rdf::append_into(&mut g, text, format, &options),
        (_, false) => rdf::load_into(&mut g, text, format, &options),
    }
    .map_err(|e| rdf_error(text, e))?;
    let message = a.str_or("message", "")?;
    Ok(match a.opt_i64("timestamp")? {
        Some(t) => g.commit_at(message, t)?,
        None => g.commit(message),
    })
}

fn output_graph(a: &Args) -> Result<rdf::GraphSelection, ApiError> {
    if matches!(a.read("graph"), Some(Json::Str(name)) if name == "union") {
        return Ok(rdf::GraphSelection::Union);
    }
    Ok(a.opt_graphs("graph")?
        .map(rdf::GraphSelection::Selected)
        .unwrap_or_default())
}

/// Runs an RDF or JSON-LD operation; `snapshot(key)` resolves the handle in field `key`.
pub(crate) fn run(
    op: &str,
    a: &Args,
    snapshot: &dyn Fn(&str) -> Result<Snapshot, ApiError>,
) -> Result<Output, ApiError> {
    let mut collected = None;
    let mut dropped = || match a.str_or("dropped", "ignore")? {
        "ignore" => Ok(None),
        "error" => Ok(Some(Dropped::error())),
        "collect" => {
            collected = Some(Dropped::default());
            Ok(collected.clone())
        }
        other => Err(ApiError::request(format!(
            "{} must be \"ignore\", \"collect\" or \"error\", not {other:?}",
            a.field("dropped")
        ))),
    };
    let mut output = match op {
        "jsonld_expand" | "jsonld_compact" => {
            let text = a.str("data")?;
            let base = a.opt_str("base")?;
            let mut options = jsonld(a, "")?;
            let data = if op == "jsonld_compact" {
                options.context = Some(context_text(a.req("context")?, "context", true)?);
                options.compact_arrays = Some(a.bool_or("compact_arrays", true)?);
                options.compact_to_relative = Some(a.bool_or("compact_to_relative", true)?);
                options.compact(text, base)
            } else {
                options.expand(text, base)
            }
            .map_err(|e| rdf_error(text, e))?;
            Output::Fields(vec![("data".into(), Json::Str(data))])
        }
        "rdf_parse" | "rdf_commit" | "rdf_append" => {
            let g = if op == "rdf_parse" {
                Graph::new_multi(true)
            } else {
                snapshot("parent")?.branch()
            };
            let s = import_and_commit(g, a, op == "rdf_append", dropped()?)?;
            Output::Snapshot(s, Vec::new())
        }
        "rdf_parse_dataset" => {
            let quads = dataset(a, dropped()?)?
                .quads()
                .iter()
                .map(|q| {
                    Json::Arr(vec![
                        Json::Str(q.subject().to_node_id()),
                        Json::Str(q.predicate().as_str().to_owned()),
                        Json::Str(q.object().to_node_id()),
                        q.graph().map_or(Json::Null, |g| Json::Str(g.to_node_id())),
                    ])
                })
                .collect();
            Output::Fields(vec![("quads".into(), Json::Arr(quads))])
        }
        "rdf_serialize" => {
            let graph = output_graph(a)?;
            let (s, format) = (snapshot("snapshot")?, format(a, "format", Some("turtle"))?);
            let mut prefixes = Prefixes::new();
            for (prefix, namespace) in a.opt_labels("prefixes")?.unwrap_or_default() {
                prefixes.insert(prefix, namespace)?;
            }
            let data = if format == Format::JsonLd {
                let options = JsonLd {
                    use_native_types: a.bool_or("use_native_types", false)?,
                    use_rdf_type: a.bool_or("use_rdf_type", false)?,
                    context: a
                        .opt("context")
                        .map(|v| context_text(v, "context", true))
                        .transpose()?,
                    compact_arrays: Some(a.bool_or("compact_arrays", true)?),
                    ..jsonld_options(a, "")?
                };
                options
                    .write(&rdf::to_dataset_graph(&s, graph)?)
                    .map_err(|e| rdf_error(options.context.as_deref().unwrap_or_default(), e))?
            } else {
                rdf::serialize_graph(&s, format, &prefixes, graph)?
            };
            Output::Fields(vec![("data".into(), Json::Str(data))])
        }
        "rdf_canonicalize" => {
            let name = a.str_or("hash", "sha256")?;
            let hash = HashAlgorithm::from_name(name).ok_or_else(|| {
                ApiError::request(format!(
                    "{} must be \"sha256\" or \"sha384\", not {name:?}",
                    a.field("hash")
                ))
            })?;
            let options = CanonicalOptions {
                hash,
                work_limit: work_limit(a)?,
            };
            let graph = output_graph(a)?;
            let canonical = match a.opt("snapshot") {
                Some(_) => rdf::canonicalize_graph(&snapshot("snapshot")?, &options, graph)?,
                None => dataset(a, dropped()?)?.canonicalize_graph(&options, graph)?,
            };
            Output::Fields(vec![
                ("data".into(), Json::Str(canonical.nquads().to_owned())),
                ("work".into(), uint(u128::from(canonical.work()))),
            ])
        }
        other => return Err(ApiError::request(format!("unknown op {other:?}"))),
    };
    if let Some(dropped) = collected {
        let fields = match &mut output {
            Output::Snapshot(_, fields) | Output::Fields(fields) => fields,
        };
        fields.extend(report(a.str("data")?, &dropped));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::Json;
    use crate::testing::{err, int, ok, text};

    fn get<'j>(j: &'j Json, key: &str) -> &'j Json {
        let Json::Obj(entries) = j else {
            panic!("{key}: not an object: {j:?}")
        };
        &entries
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("no {key} in {j:?}"))
            .1
    }

    #[test]
    fn documents_parse_serialize_commit_and_canonicalize() {
        let mut s = Session::new();
        let doc =
            r#"PREFIX : <http://ex/>\n:a :p :b ; :q \"x\"@en .\n:a :p :b {| :source \"W3C\" |} ."#;
        let parsed = ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{doc}","format":"turtle","message":"v1"}}"#),
        );
        let h = int(get(&parsed, "snapshot"));
        assert_eq!(text(get(&parsed, "message")), "v1");
        assert_eq!(get(&parsed, "multigraph"), &Json::Bool(true));
        assert_eq!(int(get(&parsed, "nodes")), 3);
        let nt = ok(
            &mut s,
            &format!(r#"{{"op":"rdf_serialize","snapshot":{h},"format":"nt"}}"#),
        );
        // The annotation is written back as a reifier (with a stable label).
        let lines: Vec<&str> = text(get(&nt, "data")).lines().collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines.contains(&"<http://ex/a> <http://ex/p> <http://ex/b> ."));
        assert!(lines.contains(&"<http://ex/a> <http://ex/q> \"x\"@en ."));
        assert!(
            lines
                .iter()
                .any(|l| l.ends_with(" <http://ex/source> \"W3C\" ."))
        );
        let ttl = ok(
            &mut s,
            &format!(r#"{{"op":"rdf_serialize","snapshot":{h},"prefixes":{{"ex":"http://ex/"}}}}"#),
        );
        assert!(text(get(&ttl, "data")).contains("ex:a ex:p ex:b {| ex:source \"W3C\" |}"));
        // A second release committed onto the first: its diff is the triple-level change.
        let next = ok(
            &mut s,
            &format!(
                r#"{{"op":"rdf_commit","parent":{h},"data":"<http://ex/a> <http://ex/p> <http://ex/b> .","format":"nt","message":"v2","timestamp":7}}"#
            ),
        );
        let h2 = int(get(&next, "snapshot"));
        assert_eq!(int(get(&next, "timestamp")), 7);
        let d = ok(&mut s, &format!(r#"{{"op":"diff","old":{h},"new":{h2}}}"#));
        assert_eq!(
            get(&d, "removed_nodes"),
            &Json::Arr(vec![Json::Str("\"x\"@en".into())])
        );
        let c1 = ok(
            &mut s,
            r#"{"op":"rdf_canonicalize","data":"_:x <http://ex/p> _:y .","format":"nt"}"#,
        );
        assert_eq!(text(get(&c1, "data")), "_:c14n1 <http://ex/p> _:c14n0 .\n");
        let c2 = ok(
            &mut s,
            &format!(r#"{{"op":"rdf_canonicalize","snapshot":{h2}}}"#),
        );
        assert_eq!(
            text(get(&c2, "data")),
            "<http://ex/a> <http://ex/p> <http://ex/b> .\n"
        );
    }

    #[test]
    fn appended_documents_have_their_own_blank_nodes() {
        let mut s = Session::new();
        let person = |name: &str| format!(r#"_:p <http://ex/name> \"{name}\" ."#);
        ok(&mut s, r#"{"op":"rdf_parse","data":"","format":"nt"}"#);
        for (parent, name, nodes) in [(1, "Ann", 2), (2, "Ben", 4)] {
            let request = format!(
                r#"{{"op":"rdf_append","parent":{parent},"data":"{}","format":"nt","message":"{name}","timestamp":{parent}}}"#,
                person(name)
            );
            let child = ok(&mut s, &request);
            assert_eq!(int(get(&child, "snapshot")), parent + 1);
            assert_eq!(int(get(&child, "nodes")), nodes);
            assert_eq!(text(get(&child, "message")), name);
            assert_eq!(int(get(&child, "timestamp")), parent);
        }
        // Errors name the position and register nothing.
        let e = err(
            &mut s,
            r#"{"op":"rdf_append","parent":3,"data":"_:p <http://ex/name> .","format":"nt"}"#,
        );
        assert_eq!(text(get(&e, "name")), "RdfSyntaxError");
        assert_eq!(int(get(&e, "column")), 22);
        let e = err(&mut s, r#"{"op":"rdf_append","data":"","format":"nt"}"#);
        assert!(text(get(&e, "message")).contains("parent"));
        assert_eq!(s.live_handles(), (3, 0));
    }

    #[test]
    fn dropped_statements_are_optional_and_bounded() {
        let mut s = Session::new();
        let request = |option: &str| {
            let properties = (0..105)
                .map(|i| format!(r#",\"p{i}\":{i}"#))
                .collect::<String>();
            format!(
                r#"{{"op":"rdf_parse_dataset","format":"jsonld","data":"{{\"@id\":\"urn:s\",\"urn:p\":\"o\"{properties}}}"{option}}}"#
            )
        };
        let plain = ok(&mut s, &request(""));
        assert_eq!(plain, ok(&mut s, &request(r#","dropped":"ignore""#)));
        assert_eq!(
            plain,
            ok(
                &mut s,
                r#"{"op":"rdf_parse_dataset","format":"nt","data":"<urn:s> <urn:p> \"o\" ."}"#
            )
        );
        let report = ok(&mut s, &request(r#","dropped":"collect""#));
        assert_eq!(get(&report, "quads"), get(&plain, "quads"));
        assert_eq!(int(get(&report, "dropped_count")), 105);
        let Json::Arr(entries) = get(&report, "dropped") else {
            panic!("{report:?}")
        };
        assert_eq!(entries.len(), 100);
        let invalid = err(&mut s, &request(r#","dropped":"warn""#));
        assert_eq!(text(get(&invalid, "name")), "RequestError");
        let clean = ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"nt","data":"","dropped":"collect"}"#,
        );
        assert_eq!(int(get(&clean, "dropped_count")), 0);
        assert_eq!(get(&clean, "dropped"), &Json::Arr(vec![]));
    }

    #[test]
    fn errors_name_their_class_and_position() {
        let mut s = Session::new();
        // Columns and offsets count UTF-16 code units, as JavaScript strings do.
        let e = err(
            &mut s,
            r#"{"op":"rdf_parse","data":"<http://ex/\ud83d\ude00> <http://ex/p> \"x .\n","format":"nt"}"#,
        );
        assert_eq!(text(get(&e, "name")), "RdfSyntaxError");
        assert_eq!(text(get(&e, "kind")), "InvalidValue");
        assert_eq!(
            (
                int(get(&e, "line")),
                int(get(&e, "column")),
                int(get(&e, "offset"))
            ),
            (1, 34, 33)
        );
        // `data` has no fourth line: the message says where the mistake in `expand_context` is.
        let e = err(
            &mut s,
            r#"{"op":"rdf_parse","data":"{}","format":"jsonld","expand_context":"{\n\n\n  \"@context\": { bad }\n}"}"#,
        );
        assert_eq!(
            text(get(&e, "message")),
            "RDF syntax error at line 1, column 1 (offset 0): invalid JSON: expected a string key: in expand_context at line 4, column 17"
        );
        assert_eq!(int(get(&e, "line")), 1);
        let e = err(&mut s, r#"{"op":"rdf_parse","data":"","format":"rdfa"}"#);
        assert_eq!(text(get(&e, "name")), "RequestError");
        let e = err(&mut s, r#"{"op":"rdf_serialize","snapshot":99}"#);
        assert_eq!(text(get(&e, "name")), "HandleError");
        let clique: String = (0..8)
            .flat_map(|i| {
                (0..8)
                    .filter(move |&j| j != i)
                    .map(move |j| format!("_:n{i} <http://ex/p> _:n{j} .\\n"))
            })
            .collect();
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"rdf_canonicalize","data":"{clique}","format":"nt","work_limit":1000}}"#
            ),
        );
        assert_eq!(text(get(&e, "name")), "LimitExceededError");
        let e = err(&mut s, r#"{"op":"rdf_frobnicate"}"#);
        assert_eq!(text(get(&e, "name")), "RequestError");
        let simple = ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"http://a"}]}"#,
        );
        let h = int(get(&simple, "snapshot"));
        let e = err(
            &mut s,
            &format!(r#"{{"op":"rdf_serialize","snapshot":{h}}}"#),
        );
        assert_eq!(text(get(&e, "name")), "GraphKindError");
        let e = err(
            &mut s,
            r#"{"op":"rdf_parse","data":"","format":"nt","bogus":1}"#,
        );
        assert!(text(get(&e, "message")).contains("unknown field request.bogus"));
        assert_eq!(s.live_handles(), (1, 0));
    }
}
