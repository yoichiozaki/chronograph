//! The standing-query operations of the protocol: `StandingQuery` indexes (kind
//! `"standing_query"` of `index`, moved with `index_at`, read with `index_read`), the change
//! feeds `standing_changes` and `standing_timeline`, and `query_history`.

use chronograph_core::query::{QueryChanges, StandingOptions, StandingQuery};
use chronograph_core::{QueryHistory, Snapshot, Value, VersionId, query_history_with};

use crate::api::{Index, opt_int, policy, query_error, query_options};
use crate::args::Args;
use crate::convert::{ApiError, WriteValue, read_int, read_params, typed_value_json, uint};
use crate::json::{Json, obj};

/// The `standing_query` kind of `index`: `query`, `params` and `max_rows` (optional), `policy`
/// ("conservative").
pub(crate) fn build(s: &Snapshot, a: &Args<'_>) -> Result<StandingQuery, ApiError> {
    let text = a.str("query")?;
    let params = a
        .opt("params")
        .map(read_params)
        .transpose()?
        .unwrap_or_default();
    let options = StandingOptions::new()
        .with_policy(policy(a)?)
        .with_max_rows(query_options(a)?.max_rows);
    StandingQuery::build_with(s, text, &params, options).map_err(|e| query_error(text, e))
}

/// `at` with the errors of a query on the target.
pub(crate) fn at(q: &StandingQuery, target: &Snapshot) -> Result<StandingQuery, ApiError> {
    q.at(target).map_err(|e| query_error(q.text(), e))
}

/// The index summary of a standing query.
pub(crate) fn summary(handle: u64, q: &StandingQuery) -> Json {
    let st = q.stats();
    let n = |x: u64| uint(u128::from(x));
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("standing_query".into())),
        ("version", Json::Str(q.version_id().to_string())),
        ("mode", Json::Str(q.mode().as_str().into())),
        ("policy", Json::Str(q.policy().as_str().into())),
        ("maintained", Json::Bool(q.is_maintained())),
        (
            "columns",
            Json::Arr(q.columns().iter().map(|c| Json::Str(c.clone())).collect()),
        ),
        ("rows", n(q.row_count() as u64)),
        (
            "stats",
            obj([
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("version_steps", n(st.version_steps)),
                ("changed_nodes", n(st.changed_nodes)),
                ("changed_edges", n(st.changed_edges)),
                ("seeds", n(st.seeds)),
                ("delta_rows", n(st.delta_rows)),
                ("added_rows", n(st.added_rows)),
                ("removed_rows", n(st.removed_rows)),
                ("affected_groups", n(st.affected_groups)),
                ("work", n(st.work)),
                ("copied_blocks", n(st.copied_blocks)),
            ]),
        ),
    ])
}

/// `index_read` on a standing query: its result, `{columns, rows}` like `query`, in the encoding
/// of its change feeds.
pub(crate) fn read(q: &StandingQuery) -> Json {
    let result = q.result();
    let columns = result.columns.into_iter().map(Json::Str).collect();
    obj([
        ("columns", Json::Arr(columns)),
        ("rows", rows(&result.rows)),
    ])
}

/// Rows whose values keep their type through JavaScript: a feed may replace the integer `1` by the
/// float `1.0`, and applying it to the rows read before must find the row to remove.
fn rows(rows: &[Vec<Value>]) -> Json {
    Json::Arr(
        rows.iter()
            .map(|row| Json::Arr(row.iter().map(typed_value_json).collect()))
            .collect(),
    )
}

fn changes_json(c: &QueryChanges) -> Json {
    obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", rows(&c.added)),
        ("removed", rows(&c.removed)),
    ])
}

/// `query_history` (`snapshot`, `query`, `params`, `since`, `max_rows`): the rows along the
/// history, each with the versions in which it came and went.
pub(crate) fn history(s: &Snapshot, a: &Args<'_>, write: WriteValue) -> Result<Json, ApiError> {
    let text = a.str("query")?;
    let params = a
        .opt("params")
        .map(read_params)
        .transpose()?
        .unwrap_or_default();
    let found = query_history_with(s, text, &params, since(a)?, &query_options(a)?)
        .map_err(|e| query_error(text, e))?;
    Ok(history_json(&found, |row| {
        Json::Arr(row.iter().map(write).collect())
    }))
}

/// Where a history begins: the version `since`, if there is one.
pub(crate) fn since(a: &Args<'_>) -> Result<Option<VersionId>, ApiError> {
    let since = a.opt_str("since")?;
    Ok(since.map(str::parse::<VersionId>).transpose()?)
}

pub(crate) fn history_json<R>(found: &QueryHistory<R>, row: impl Fn(&R) -> Json) -> Json {
    let spans = found.spans.iter().map(|span| {
        let until = span.until.map(|v| Json::Str(v.to_string()));
        obj([
            ("row", row(&span.row)),
            ("since", Json::Str(span.since.to_string())),
            ("until", until.unwrap_or(Json::Null)),
            ("since_time", opt_int(span.since_time)),
            ("until_time", opt_int(span.until_time)),
        ])
    });
    let (st, n) = (&found.stats, |x: u64| uint(u128::from(x)));
    let columns = found.columns.iter().cloned().map(Json::Str);
    obj([
        ("columns", Json::Arr(columns.collect())),
        ("spans", Json::Arr(spans.collect())),
        (
            "stats",
            obj([
                ("versions", n(st.versions)),
                ("incremental", n(st.incremental)),
                ("evaluated", n(st.evaluated)),
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("work", n(st.work)),
            ]),
        ),
    ])
}

/// `standing_changes` (`index`, `other`: two standing-query indexes) and `standing_timeline`
/// (`index`, `snapshots`: snapshot handles). `standing` looks up a standing-query index handle,
/// `resolve` a snapshot handle.
pub(crate) fn run<'s>(
    op: &str,
    a: &Args<'_>,
    standing: &dyn Fn(&str) -> Result<&'s Index, ApiError>,
    resolve: &dyn Fn(u64) -> Option<Snapshot>,
) -> Result<Json, ApiError> {
    match op {
        "standing_changes" => match (standing("index")?, standing("other")?) {
            (Index::Standing(q), Index::Standing(other)) => Ok(changes_json(&q.changes(other)?)),
            (Index::StandingSparql(q), Index::StandingSparql(other)) => {
                Ok(crate::standing_sparql::changes(&q.changes(other)?))
            }
            _ => Err(
                chronograph_core::Error::IndexMismatch("different query languages".into()).into(),
            ),
        },
        "standing_timeline" => {
            let q = standing("index")?;
            let field = a.field("snapshots");
            let Json::Arr(items) = a.req("snapshots")? else {
                return Err(ApiError::request(format!(
                    "{field} must be an array of snapshot handles"
                )));
            };
            let mut versions = Vec::with_capacity(items.len());
            for (i, x) in items.iter().enumerate() {
                let field = format!("{field}[{i}]");
                let h = read_int(x, &field).ok().and_then(|h| u64::try_from(h).ok());
                let s = h.and_then(resolve).ok_or_else(|| {
                    let mut e = ApiError::request(match h {
                        Some(h) => format!("{field}: {h} is not a live handle"),
                        None => format!("{field} must be a handle"),
                    });
                    e.name = "HandleError";
                    e.kind = "NotFound";
                    e
                })?;
                versions.push(s);
            }
            match q {
                Index::Standing(q) => {
                    let line = q
                        .timeline(&versions)
                        .map_err(|e| query_error(q.text(), e))?;
                    Ok(Json::Arr(line.iter().map(changes_json).collect()))
                }
                Index::StandingSparql(q) => {
                    let line = q
                        .timeline(&versions)
                        .map_err(|e| query_error(q.text(), e))?;
                    Ok(Json::Arr(
                        line.iter().map(crate::standing_sparql::changes).collect(),
                    ))
                }
                _ => unreachable!("checked by the standing index lookup"),
            }
        }
        other => Err(ApiError::request(format!("unknown op {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::{Json, parse};

    fn ok(s: &mut Session, request: &str) -> Json {
        let r = parse(&s.handle(request)).expect("responses are valid JSON");
        match r.get("ok") {
            Some(v) => v.clone(),
            None => panic!("{request} failed: {}", r.to_text()),
        }
    }

    fn err(s: &mut Session, request: &str) -> Json {
        let r = parse(&s.handle(request)).expect("responses are valid JSON");
        match r.get("error") {
            Some(e) => e.clone(),
            None => panic!("{request} unexpectedly succeeded: {}", r.to_text()),
        }
    }

    #[test]
    fn max_rows_applies_to_each_query_and_version() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"a"}]}"#,
        );
        ok(
            &mut s,
            r#"{"op":"index","kind":"standing_query","snapshot":1,"query":"MATCH (n) RETURN n","max_rows":1}"#,
        );
        ok(
            &mut s,
            r#"{"op":"commit","parent":1,"edits":[{"op":"add_node","id":"b"}]}"#,
        );
        for request in [
            r#"{"op":"query","snapshot":3,"query":"MATCH (n) RETURN count(*)","max_rows":1}"#,
            r#"{"op":"execute","parent":3,"query":"CREATE (a) WITH a UNWIND [1,2] AS x RETURN x","max_rows":1}"#,
            r#"{"op":"index_at","index":2,"snapshot":3}"#,
            r#"{"op":"query_history","snapshot":3,"query":"MATCH (n) RETURN n","max_rows":1}"#,
        ] {
            let e = err(&mut s, request);
            assert_eq!(e.at("name"), &Json::Str("LimitExceededError".into()));
        }
        assert_eq!(s.live_handles(), (2, 1));
        let rows = ok(&mut s, r#"{"op":"index_read","index":2}"#);
        assert_eq!(rows.at("rows").to_text(), r#"[["a"]]"#);
        let page = ok(
            &mut s,
            r#"{"op":"query","snapshot":3,"query":"MATCH (n) RETURN n LIMIT 1","max_rows":1}"#,
        );
        assert_eq!(page.at("rows"), rows.at("rows"));
    }

    #[test]
    fn a_query_history_says_when_each_row_came_and_went() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"a","attrs":{"x":1}},{"op":"add_node","id":"b"}],"timestamp":10}"#,
        );
        for (parent, id, value) in [(1, "b", "1"), (2, "b", "2.5")] {
            let edit = format!(r#"{{"op":"set_node_attr","id":"{id}","key":"x","value":{value}}}"#);
            let time = 10 * (parent + 1);
            let commit = r#""op":"commit","parent""#;
            ok(
                &mut s,
                &format!(r#"{{{commit}:{parent},"edits":[{edit}],"timestamp":{time}}}"#),
            );
        }
        let versions = [1, 2, 3].map(|v| {
            let info = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{v}}}"#));
            info.get("version").unwrap().to_text()
        });
        let text = r#""query":"MATCH (n) WHERE n.x > $low RETURN n.x AS x","params":{"low":0}"#;
        let request = format!(r#"{{"op":"query_history","snapshot":3,{text}}}"#);
        let h = ok(&mut s, &request);
        let [v1, v2, v3] = &versions;
        let spans = [
            format!(r#"{{"row":[1],"since":{v1},"until":null,"since_time":10,"until_time":null}}"#),
            format!(r#"{{"row":[1],"since":{v2},"until":{v3},"since_time":20,"until_time":30}}"#),
            format!(
                r#"{{"row":[2.5],"since":{v3},"until":null,"since_time":30,"until_time":null}}"#
            ),
        ];
        assert_eq!(h.get("columns").unwrap().to_text(), r#"["x"]"#);
        assert_eq!(
            h.get("spans").unwrap().to_text(),
            format!("[{}]", spans.join(","))
        );
        let count = |h: &Json, name: &str| h.get("stats").unwrap().get(name).unwrap().to_text();
        let counts = ["versions", "incremental", "evaluated", "reason"];
        assert_eq!(counts.map(|name| count(&h, name)), ["3", "2", "1", "null"]);

        // From a later version on, and what is refused.
        let since = |v: &str| {
            request
                .replace('}', "")
                .replace("low\":0", &format!("low\":0}},\"since\":{v}}}"))
        };
        assert_eq!(count(&ok(&mut s, &since(v3)), "versions"), "1");
        let name = |e: Json| e.get("name").unwrap().to_text();
        let earlier = since(v3).replace(r#""snapshot":3"#, r#""snapshot":2"#);
        assert_eq!(name(err(&mut s, &earlier)), r#""LineageError""#);
        assert_eq!(
            name(err(&mut s, &since(r#""x""#))),
            r#""InvalidValueError""#
        );
        let e = err(
            &mut s,
            r#"{"op":"query_history","snapshot":3,"query":"MATCH (é"}"#,
        );
        assert_eq!(name(e), r#""QuerySyntaxError""#);
    }

    #[test]
    fn standing_queries_build_move_read_and_report_changes() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
                {"op":"add_node","id":"c"},{"op":"add_edge","u":"a","v":"b","weight":1},
                {"op":"add_edge","u":"b","v":"c","weight":9007199254740993}]}"#,
        );
        let idx = ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","policy":"dynamic",
                "query":"MATCH (x)-[r]->(y) WHERE weight(r) > $w RETURN x, weight(r) AS w","params":{"w":0}}"#,
        );
        assert_eq!(idx.at("kind"), &Json::Str("standing_query".into()));
        assert_eq!(idx.at("mode"), &Json::Str("build".into()));
        assert_eq!(idx.at("rows"), &Json::Int(2));
        assert_eq!(idx.at("maintained"), &Json::Bool(true));
        let rows = ok(&mut s, r#"{"op":"index_read","index":2}"#);
        assert_eq!(
            rows.to_text(),
            r#"{"columns":["x","w"],"rows":[["a",1],["b",{"$int":"9007199254740993"}]]}"#
        );
        ok(
            &mut s,
            r#"{"op":"commit","parent":1,"edits":[{"op":"remove_edge","u":"a","v":"b"},
                {"op":"add_edge","u":"c","v":"a","weight":4}]}"#,
        );
        let moved = ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        assert_eq!(moved.at("mode"), &Json::Str("incremental".into()));
        assert_eq!(moved.at("stats").at("delta_rows"), &Json::Int(2));
        let feed = ok(&mut s, r#"{"op":"standing_changes","index":2,"other":4}"#);
        assert_eq!(
            feed.to_text(),
            format!(
                r#"{{"version":"{}","added":[["c",4]],"removed":[["a",1]]}}"#,
                moved.at("version").to_text().trim_matches('"')
            )
        );
        let line = ok(
            &mut s,
            r#"{"op":"standing_timeline","index":2,"snapshots":[3, 3]}"#,
        );
        let Json::Arr(steps) = line else {
            panic!("a timeline is an array")
        };
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].at("added").to_text(), r#"[["c",4]]"#);
        assert_eq!(steps[1].at("added").to_text(), "[]");
    }

    #[test]
    fn rows_and_feeds_keep_the_type_of_their_numbers() {
        let mut s = Session::new();
        let one = r#"{"$float":"0x3ff0000000000000"}"#;
        ok(
            &mut s,
            &format!(
                r#"{{"op":"create","edits":[{{"op":"add_node","id":"a","attrs":{{"x":1,"l":[1,{one}]}}}}]}}"#
            ),
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN n.x, n.l"}"#,
        );
        ok(
            &mut s,
            &format!(
                r#"{{"op":"commit","parent":1,"edits":[{{"op":"set_node_attr","id":"a","key":"x","value":{one}}}]}}"#
            ),
        );
        ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        let (before, after) = (format!("[[1,[1,{one}]]]"), format!("[[{one},[1,{one}]]]"));
        for (index, rows) in [(2, &before), (4, &after)] {
            let read = ok(&mut s, &format!(r#"{{"op":"index_read","index":{index}}}"#));
            assert_eq!(read.at("rows").to_text(), *rows);
        }
        let feed = ok(&mut s, r#"{"op":"standing_changes","index":2,"other":4}"#);
        let line = ok(
            &mut s,
            r#"{"op":"standing_timeline","index":2,"snapshots":[3]}"#,
        );
        let Json::Arr(line) = line else {
            panic!("a timeline is an array")
        };
        for feed in [&feed, &line[0]] {
            assert_eq!(feed.at("removed").to_text(), before);
            assert_eq!(feed.at("added").to_text(), after);
        }
    }

    #[test]
    fn standing_query_requests_are_checked() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"é"}]}"#,
        );
        // Positions are UTF-16 offsets.
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (é RETURN 1"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("QuerySyntaxError".into()));
        assert_eq!(e.at("position"), &Json::Int(9));
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN n","policy":"eager"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN n"}"#,
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN id(n)"}"#,
        );
        let e = err(&mut s, r#"{"op":"standing_changes","index":2,"other":3}"#);
        assert_eq!(e.at("name"), &Json::Str("IndexMismatchError".into()));
        assert_eq!(e.at("kind"), &Json::Str("InvalidValue".into()));
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"components","weak":true}"#,
        );
        let e = err(&mut s, r#"{"op":"standing_changes","index":2,"other":4}"#);
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(
            &mut s,
            r#"{"op":"standing_timeline","index":2,"snapshots":[7]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("HandleError".into()));
        let e = err(
            &mut s,
            r#"{"op":"standing_timeline","index":2,"snapshots":1}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        assert_eq!(s.live_handles(), (1, 3));
        // The same text with other parameters is another query; other lineages are another error.
        for x in [1, 2] {
            ok(
                &mut s,
                &format!(
                    r#"{{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN $x","params":{{"x":{x}}}}}"#
                ),
            );
        }
        let e = err(&mut s, r#"{"op":"standing_changes","index":5,"other":6}"#);
        assert_eq!(e.at("name"), &Json::Str("IndexMismatchError".into()));
        ok(&mut s, r#"{"op":"create"}"#);
        ok(
            &mut s,
            r#"{"op":"index","snapshot":7,"kind":"standing_query","query":"MATCH (n) RETURN n"}"#,
        );
        let e = err(&mut s, r#"{"op":"standing_changes","index":2,"other":8}"#);
        assert_eq!(e.at("name"), &Json::Str("LineageError".into()));
    }
}
