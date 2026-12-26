//! The RDF operations of the protocol (see `docs/wasm.md`): `rdf_parse`, `rdf_commit`,
//! `rdf_append`, `rdf_serialize` and `rdf_canonicalize`.

use chronograph_core::rdf::{
    self, CanonicalOptions, Format, Graphs, HashAlgorithm, ParseOptions, Prefixes,
};
use chronograph_core::{Error, Graph, Snapshot};

use crate::args::Args;
use crate::convert::{ApiError, uint};
use crate::json::{Json, obj};
use crate::library::Output;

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
    let mut at = offset.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let head = &text[..at];
    let line_start = head.rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let column = head[line_start..].encode_utf16().count() + 1;
    let offset = head.encode_utf16().count();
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

fn format(a: &Args, default: Option<&'static str>) -> Result<Format, ApiError> {
    let name = match default {
        Some(d) => a.str_or("format", d)?,
        None => a.str("format")?,
    };
    Format::from_name(name).ok_or_else(|| {
        ApiError::request(format!(
            "{} must be \"ntriples\", \"nquads\", \"turtle\" or \"trig\", not {name:?}",
            a.field("format")
        ))
    })
}

fn work_limit(a: &Args) -> Result<Option<u64>, ApiError> {
    Ok(match a.opt("work_limit") {
        Some(_) => Some(a.u64("work_limit")?),
        None => None,
    })
}

fn parse_options(a: &Args) -> Result<ParseOptions, ApiError> {
    Ok(ParseOptions {
        base: a.opt_str("base")?.map(str::to_owned),
        work_limit: work_limit(a)?,
    })
}

/// Reads the document of the request into `g` with `import` and commits.
fn import_and_commit(
    mut g: Graph,
    a: &Args,
    import: fn(&mut Graph, &str, Format, &ParseOptions) -> Result<(), Error>,
) -> Result<Snapshot, ApiError> {
    let (text, format, options) = (a.str("data")?, format(a, None)?, parse_options(a)?);
    import(&mut g, text, format, &options).map_err(|e| rdf_error(text, e))?;
    let message = a.str_or("message", "")?;
    Ok(match a.opt_i64("timestamp")? {
        Some(t) => g.commit_at(message, t)?,
        None => g.commit(message),
    })
}

/// Runs an `rdf_*` operation; `snapshot(key)` resolves the handle in field `key`.
pub(crate) fn run(
    op: &str,
    a: &Args,
    snapshot: &dyn Fn(&str) -> Result<Snapshot, ApiError>,
) -> Result<Output, ApiError> {
    Ok(match op {
        "rdf_parse" => {
            let g = Graph::new_multi(true);
            Output::Snapshot(import_and_commit(g, a, rdf::load_into)?)
        }
        "rdf_commit" => {
            let g = snapshot("parent")?.branch();
            Output::Snapshot(import_and_commit(g, a, rdf::load_into)?)
        }
        "rdf_append" => {
            let g = snapshot("parent")?.branch();
            Output::Snapshot(import_and_commit(g, a, rdf::append_into)?)
        }
        "rdf_serialize" => {
            let (s, format) = (snapshot("snapshot")?, format(a, Some("turtle"))?);
            let mut prefixes = Prefixes::new();
            for (prefix, namespace) in a.opt_labels("prefixes")?.unwrap_or_default() {
                prefixes.insert(prefix, namespace)?;
            }
            Output::Value(obj([(
                "data",
                Json::Str(rdf::serialize(&s, format, &prefixes)?),
            )]))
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
            let canonical = match a.opt("snapshot") {
                Some(_) => rdf::canonicalize(&snapshot("snapshot")?, &options)?,
                None => {
                    let (text, format) = (a.str("data")?, format(a, None)?);
                    rdf::parse_dataset(text, format, a.opt_str("base")?)
                        .map_err(|e| rdf_error(text, e))?
                        .canonicalize(&options)?
                }
            };
            Output::Value(obj([
                ("data", Json::Str(canonical.nquads().to_owned())),
                ("work", uint(u128::from(canonical.work()))),
            ]))
        }
        other => return Err(ApiError::request(format!("unknown op {other:?}"))),
    })
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::{self, Json};

    fn call(s: &mut Session, request: &str) -> Json {
        json::parse(&s.handle(request)).expect("JSON response")
    }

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

    fn ok(s: &mut Session, request: &str) -> Json {
        let r = call(s, request);
        get(&r, "ok").clone()
    }

    fn err(s: &mut Session, request: &str) -> Json {
        let r = call(s, request);
        get(&r, "error").clone()
    }

    fn text(j: &Json) -> &str {
        match j {
            Json::Str(s) => s,
            other => panic!("not a string: {other:?}"),
        }
    }

    fn int(j: &Json) -> i128 {
        match j {
            Json::Int(i) => *i,
            other => panic!("not an integer: {other:?}"),
        }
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
        let e = err(&mut s, r#"{"op":"rdf_parse","data":"","format":"rdfxml"}"#);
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
