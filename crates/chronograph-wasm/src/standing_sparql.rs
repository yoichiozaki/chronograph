//! A standing SPARQL index has the result of `sparql_query` and the feed shape of a
//! standing query. Values of the feed are RDF node IDs, or null for an unbound variable.

use chronograph_core::Snapshot;
use chronograph_core::sparql::{QueryChanges, Solutions, StandingQuery};

use crate::api::{policy, query_error};
use crate::args::Args;
use crate::convert::{ApiError, uint};
use crate::json::{Json, obj};

pub(crate) fn build(s: &Snapshot, a: &Args<'_>) -> Result<StandingQuery, ApiError> {
    let text = a.str("query")?;
    let options = crate::sparql::query_options(a)?;
    StandingQuery::build_with(s, text, &options, policy(a)?).map_err(|e| query_error(text, e))
}

pub(crate) fn summary(handle: u64, q: &StandingQuery) -> Json {
    let st = q.stats();
    let n = |x: u64| uint(u128::from(x));
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("standing_sparql".into())),
        ("version", Json::Str(q.version_id().to_string())),
        ("mode", Json::Str(q.mode().as_str().into())),
        ("policy", Json::Str(q.policy().as_str().into())),
        ("maintained", Json::Bool(q.is_maintained())),
        (
            "variables",
            Json::Arr(q.variables().into_iter().map(Json::Str).collect()),
        ),
        ("rows", n(q.row_count() as u64)),
        (
            "stats",
            obj([
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("version_steps", n(st.version_steps)),
                ("changed_triples", n(st.changed_triples)),
                ("scanned_triples", n(st.scanned_triples)),
                ("compared_rows", n(st.compared_rows)),
                ("delta_rows", n(st.delta_rows)),
                ("affected_groups", n(st.affected_groups)),
                ("group_rows", n(st.group_rows)),
                ("replanned", n(st.replanned)),
                ("added_rows", n(st.added_rows)),
                ("removed_rows", n(st.removed_rows)),
                ("work", n(st.work)),
                ("copied_blocks", n(st.copied_blocks)),
            ]),
        ),
    ])
}

fn rows(s: &Solutions) -> Json {
    Json::Arr(
        s.rows()
            .iter()
            .map(|r| {
                Json::Arr(
                    r.iter()
                        .map(|t| t.as_ref().map_or(Json::Null, |t| Json::Str(t.to_node_id())))
                        .collect(),
                )
            })
            .collect(),
    )
}

pub(crate) fn changes(c: &QueryChanges) -> Json {
    obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", rows(&c.added)),
        ("removed", rows(&c.removed)),
    ])
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::{Json, parse};

    fn ok(s: &mut Session, text: &str) -> Json {
        let r = parse(&s.handle(text)).unwrap();
        r.get("ok")
            .unwrap_or_else(|| panic!("{text}: {}", r.to_text()))
            .clone()
    }

    #[test]
    fn changes_and_results_use_rdf_terms() {
        let mut s = Session::default();
        ok(
            &mut s,
            r#"{"op":"rdf_parse","format":"nt","data":"<urn:a> <urn:p> <urn:b> ."}"#,
        );
        let index = ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_sparql","policy":"dynamic","query":"SELECT ?o { ?s <urn:p> ?o }","params":{"s":"urn:a"}}"#,
        );
        assert_eq!(index.at("maintained"), &Json::Bool(true));
        ok(
            &mut s,
            r#"{"op":"sparql_update","parent":1,"update":"DELETE DATA { <urn:a> <urn:p> <urn:b> }"}"#,
        );
        let moved = ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        assert_eq!(moved.at("mode"), &Json::Str("incremental".into()));
        let feed = ok(&mut s, r#"{"op":"standing_changes","index":2,"other":4}"#);
        assert_eq!(feed.at("removed").to_text(), r#"[["urn:b"]]"#);
        let line = ok(
            &mut s,
            r#"{"op":"standing_timeline","index":2,"snapshots":[3]}"#,
        );
        assert_eq!(line, Json::Arr(vec![feed]));
        let result = ok(&mut s, r#"{"op":"index_read","index":4}"#);
        let fresh = ok(
            &mut s,
            r#"{"op":"sparql_query","snapshot":3,"query":"SELECT ?o { <urn:a> <urn:p> ?o }"}"#,
        );
        assert_eq!(result, fresh);
    }
}
