//! The Datalog operations of the protocol: `Datalog` indexes (built with `index`, moved with
//! `index_at`, read with `index_read`, compared with `datalog_changes`), `explain`, the one-shot
//! `datalog` evaluation and `datalog_explain`, its plan.

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::datalog::{
    Datalog, DatalogChanges, DatalogOptions, StepKind, Term, datalog_explain,
};
use chronograph_core::{Error, Snapshot, UpdateMode, Value, datalog_history_with};

use crate::api::{policy, policy_or, steps_json};
use crate::args::Args;
use crate::convert::{ApiError, int, read_int, read_value, typed_value_json, uint};
use crate::json::{Json, obj};
use crate::standing::{history_json, since};

/// A term as JSON that keeps its type through JavaScript, so that a fact that was read can be
/// sent back to test or explain it: integers as exact integers (`$int` outside the safe range),
/// strings, booleans, and floats, lists and maps as [`typed_value_json`] writes them.
fn term_json(t: &Term) -> Json {
    match t {
        Term::Bool(b) => Json::Bool(*b),
        Term::Int(i) => int(*i),
        Term::Float(x) => typed_value_json(&Value::Float(*x)),
        Term::Str(s) => Json::Str(s.to_string()),
        Term::List(items) => typed_value_json(&Value::List(items.clone())),
        Term::Map(map) => typed_value_json(&Value::Map(map.clone())),
    }
}

fn tuple_json(t: &[Term]) -> Json {
    Json::Arr(t.iter().map(term_json).collect())
}

fn facts_json(facts: &[Vec<Term>]) -> Json {
    Json::Arr(facts.iter().map(|t| tuple_json(t)).collect())
}

fn read_items<T>(
    a: &Args<'_>,
    key: &str,
    read: impl Fn(&Json, &str) -> Result<T, ApiError>,
) -> Result<Vec<T>, ApiError> {
    let field = a.field(key);
    let Json::Arr(items) = a.req(key)? else {
        return Err(ApiError::request(format!("{field} must be an array")));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, j)| read(j, &format!("{field}[{i}]")))
        .collect()
}

fn read_term(j: &Json, what: &str) -> Result<Term, ApiError> {
    if let Ok(n) = read_int(j, what) {
        return Ok(Term::Int(n));
    }
    Term::from_value(&read_value(j, what)?)
        .ok_or_else(|| ApiError::request(format!("{what}: facts do not contain null")))
}

/// A fact given in a request: an array of values (integers of any size up to 128 bits, as
/// numbers or `$int` tags; strings; booleans; floats; lists and maps).
fn read_fact(a: &Args<'_>, key: &str) -> Result<Vec<Term>, ApiError> {
    read_items(a, key, read_term)
}

/// A pattern given in a request: a fact with `null` for any value.
fn read_pattern(a: &Args<'_>, key: &str) -> Result<Vec<Option<Term>>, ApiError> {
    read_items(a, key, |j, what| match j {
        Json::Null => Ok(None),
        _ => read_term(j, what).map(Some),
    })
}

/// A program error with the position as a UTF-16 offset (a JavaScript string index).
pub(crate) fn program_error(text: &str, e: Error) -> ApiError {
    match e {
        Error::QuerySyntax { message, position } => {
            let offset = text
                .get(..position)
                .map_or(position, |head| head.encode_utf16().count());
            let mut err = ApiError::from(Error::QuerySyntax {
                message: message.clone(),
                position,
            });
            err.message = format!("Datalog syntax error at offset {offset}: {message}");
            err.details = vec![("position", uint(offset as u128))];
            err
        }
        other => other.into(),
    }
}

/// `max_facts` and `max_work`, with the policy of [`DatalogOptions::new`].
pub(crate) fn limits(a: &Args<'_>) -> Result<DatalogOptions, ApiError> {
    let defaults = DatalogOptions::new();
    Ok(DatalogOptions::new()
        .with_max_facts(a.u64_or("max_facts", defaults.max_facts)?)
        .with_max_work(a.u64_or("max_work", defaults.max_work)?))
}

fn options(a: &Args<'_>) -> Result<DatalogOptions, ApiError> {
    Ok(limits(a)?.with_policy(policy(a)?))
}

/// The `datalog` kind of `index`: `program`, `policy` ("conservative"), `max_facts`,
/// `max_work`.
pub(crate) fn build(s: &Snapshot, a: &Args<'_>) -> Result<Datalog, ApiError> {
    let text = a.str("program")?;
    Datalog::build_with(s, text, options(a)?).map_err(|e| program_error(text, e))
}

/// The index summary of a Datalog index.
pub(crate) fn summary(handle: u64, d: &Datalog) -> Json {
    let st = d.stats();
    let n = |x: u64| uint(u128::from(x));
    let relations = d
        .relations()
        .into_iter()
        .map(|(name, _)| {
            let count = d.count(&name).unwrap_or(0) as u128;
            (name.to_string(), uint(count))
        })
        .collect();
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("datalog".into())),
        ("version", Json::Str(d.version_id().to_string())),
        ("mode", Json::Str(d.mode().as_str().into())),
        ("policy", Json::Str(d.policy().as_str().into())),
        ("facts", n(d.fact_count())),
        ("relations", Json::Obj(relations)),
        (
            "stats",
            obj([
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("version_steps", n(st.version_steps)),
                ("changed_facts", n(st.changed_facts)),
                ("inserted_facts", n(st.inserted_facts)),
                ("deleted_facts", n(st.deleted_facts)),
                ("overdeleted_facts", n(st.overdeleted_facts)),
                ("rederived_facts", n(st.rederived_facts)),
                ("derivations", n(st.derivations)),
                ("iterations", n(st.iterations)),
                ("work", n(st.work)),
                ("copied_blocks", n(st.copied_blocks)),
            ]),
        ),
    ])
}

/// `index_read` on a Datalog index: `relation`, and `fact` to test one fact or `pattern` for the
/// facts that agree with it (with `count`, only their number).
pub(crate) fn read(d: &Datalog, a: &Args<'_>) -> Result<Json, ApiError> {
    let name = a.str("relation")?;
    let pattern = match a.opt("pattern") {
        Some(_) => Some(read_pattern(a, "pattern")?),
        None => None,
    };
    let count = a.bool_or("count", false)?;
    if a.opt("fact").is_some() {
        if pattern.is_some() || count {
            return Err(ApiError::request(format!(
                "{} excludes pattern and count",
                a.field("fact")
            )));
        }
        let fact = read_fact(a, "fact")?;
        return Ok(obj([("contains", Json::Bool(d.contains(name, &fact)?))]));
    }
    if count {
        let n = match pattern {
            Some(pattern) => d.count_matching(name, &pattern)?,
            None => d.count(name)?,
        };
        return Ok(obj([("count", uint(n as u128))]));
    }
    let facts = match pattern {
        Some(pattern) => d.relation_matching(name, &pattern)?,
        None => d.relation(name)?,
    };
    Ok(obj([("facts", facts_json(&facts))]))
}

pub(crate) fn history(s: &Snapshot, a: &Args<'_>) -> Result<Json, ApiError> {
    let text = a.str("program")?;
    let pattern = match a.opt("pattern") {
        Some(_) => Some(read_pattern(a, "pattern")?),
        None => None,
    };
    let options = limits(a)?.with_policy(policy_or(a, "dynamic")?);
    let relation = a.str("relation")?;
    let found = datalog_history_with(s, text, relation, pattern.as_deref(), options, since(a)?)
        .map_err(|e| program_error(text, e))?;
    Ok(history_json(&found, |row| tuple_json(row)))
}

/// One feed of `datalog_changes` or `datalog_timeline`, with an entry for every relation.
pub(crate) fn changes(c: &DatalogChanges) -> Json {
    let relations = |facts: &BTreeMap<Arc<str>, Vec<Vec<Term>>>| {
        let entry = |(name, facts): (&Arc<str>, &Vec<_>)| (name.to_string(), facts_json(facts));
        Json::Obj(facts.iter().map(entry).collect())
    };
    obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", relations(&c.added)),
        ("removed", relations(&c.removed)),
    ])
}

/// `explain`: `index`, `relation`, `fact` → the steps of a derivation, or `null`.
pub(crate) fn explain(d: &Datalog, a: &Args<'_>) -> Result<Json, ApiError> {
    let name = a.str("relation")?;
    let fact = read_fact(a, "fact")?;
    let Some(steps) = d.explain(name, &fact)? else {
        return Ok(Json::Null);
    };
    Ok(Json::Arr(
        steps
            .iter()
            .map(|st| {
                let (kind, clause, bindings, premises) = match &st.kind {
                    StepKind::Rule {
                        clause,
                        bindings,
                        premises,
                    } => (
                        "rule",
                        Some(*clause),
                        bindings
                            .iter()
                            .map(|(k, v)| (k.to_string(), term_json(v)))
                            .collect(),
                        premises.clone(),
                    ),
                    StepKind::Fact { clause } => ("fact", Some(*clause), Vec::new(), Vec::new()),
                    _ => ("snapshot", None, Vec::new(), Vec::new()),
                };
                obj([
                    ("relation", Json::Str(st.relation.to_string())),
                    ("fact", tuple_json(&st.tuple)),
                    ("kind", Json::Str(kind.into())),
                    ("clause", clause.map_or(Json::Null, |c| uint(c as u128))),
                    (
                        "text",
                        clause
                            .and_then(|c| d.clause(c))
                            .map_or(Json::Null, |t| Json::Str(t.into())),
                    ),
                    ("bindings", Json::Obj(bindings)),
                    (
                        "premises",
                        Json::Arr(premises.iter().map(|p| uint(*p as u128)).collect()),
                    ),
                ])
            })
            .collect(),
    ))
}

/// The one-shot `datalog` operation: `snapshot`, `program`, `max_facts`, `max_work` →
/// `{relations: {name: [facts]}}`, every relation the program defines.
pub(crate) fn evaluate(s: &Snapshot, a: &Args<'_>) -> Result<Json, ApiError> {
    let text = a.str("program")?;
    let d = Datalog::build_with(s, text, limits(a)?).map_err(|e| program_error(text, e))?;
    debug_assert_eq!(d.mode(), UpdateMode::Build);
    let mut relations = Vec::new();
    for (name, _) in d.relations() {
        relations.push((name.to_string(), facts_json(&d.relation(&name)?)));
    }
    Ok(obj([("relations", Json::Obj(relations))]))
}

/// `{rules, facts, work, rounds, text}`: how the program is evaluated.
pub(crate) fn plan(s: &Snapshot, a: &Args<'_>) -> Result<Json, ApiError> {
    let text = a.str("program")?;
    let plan = datalog_explain(s, text, limits(a)?, a.bool_or("run", false)?)
        .map_err(|e| program_error(text, e))?;
    let count = |n: Option<u64>| n.map_or(Json::Null, |n| uint(n.into()));
    let rules = plan.rules.iter().map(|rule| {
        obj([
            ("relation", Json::Str(rule.relation.clone())),
            ("clause", uint(rule.clause as u128)),
            ("text", Json::Str(rule.text.clone())),
            ("recursive", Json::Bool(rule.recursive)),
            ("steps", steps_json(&rule.steps)),
            ("matches", count(rule.matches)),
            ("facts", count(rule.facts)),
            ("work", count(rule.work)),
            ("rounds", count(rule.rounds)),
        ])
    });
    Ok(obj([
        ("rules", Json::Arr(rules.collect())),
        ("facts", count(plan.facts)),
        ("work", count(plan.work)),
        ("rounds", count(plan.rounds)),
        ("text", Json::Str(plan.to_string())),
    ]))
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::{Json, parse};
    use crate::testing::{err, ok};

    const TC: &str = r#"tc(X, Y) :- edge(X, Y).  tc(X, Z) :- tc(X, Y), edge(Y, Z)."#;

    #[test]
    fn datalog_indexes_build_move_read_and_explain() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
                {"op":"add_node","id":"c"},{"op":"add_edge","u":"a","v":"b","weight":1},
                {"op":"add_edge","u":"b","v":"c","weight":9007199254740993}]}"#,
        );
        let idx = ok(
            &mut s,
            &format!(
                r#"{{"op":"index","snapshot":1,"kind":"datalog","policy":"dynamic","program":"{TC} w(X, W) :- edge(X, _, W)."}}"#
            ),
        );
        assert_eq!(idx.at("kind"), &Json::Str("datalog".into()));
        assert_eq!(idx.at("mode"), &Json::Str("build".into()));
        assert_eq!(idx.at("relations").at("tc"), &Json::Int(3));
        let facts = ok(&mut s, r#"{"op":"index_read","index":2,"relation":"tc"}"#);
        assert_eq!(
            facts.to_text(),
            r#"{"facts":[["a","b"],["a","c"],["b","c"]]}"#
        );
        for (pattern, facts, count) in [
            (r#"["a",null]"#, r#"[["a","b"],["a","c"]]"#, 2),
            (r#"[null,"c"]"#, r#"[["a","c"],["b","c"]]"#, 2),
            (r#"[null,null]"#, r#"[["a","b"],["a","c"],["b","c"]]"#, 3),
            (r#"["c",null]"#, "[]", 0),
        ] {
            let read =
                format!(r#"{{"op":"index_read","index":2,"relation":"tc","pattern":{pattern}"#);
            let part = ok(&mut s, &format!("{read}}}"));
            assert_eq!(part.at("facts").to_text(), facts);
            let n = ok(&mut s, &format!(r#"{read},"count":true}}"#));
            assert_eq!(n.to_text(), format!(r#"{{"count":{count}}}"#));
        }
        let n = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"relation":"tc","count":true}"#,
        );
        assert_eq!(n.to_text(), r#"{"count":3}"#);
        for (fields, name) in [
            (r#""pattern":["a"]"#, "InvalidValueError"),
            (r#""pattern":"a""#, "RequestError"),
            (r#""pattern":["a",null],"fact":["a","b"]"#, "RequestError"),
        ] {
            let request = format!(r#"{{"op":"index_read","index":2,"relation":"tc",{fields}}}"#);
            assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
        }
        // Integers beyond 2^53 travel as $int tags, both ways.
        let w = ok(&mut s, r#"{"op":"index_read","index":2,"relation":"w"}"#);
        assert!(
            w.to_text().contains(r#"{"$int":"9007199254740993"}"#),
            "{}",
            w.to_text()
        );
        let has = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"relation":"w","fact":["b",{"$int":"9007199254740993"}]}"#,
        );
        assert_eq!(has.to_text(), r#"{"contains":true}"#);
        let steps = ok(
            &mut s,
            r#"{"op":"index_explain","index":2,"relation":"tc","fact":["a","c"]}"#,
        );
        let Json::Arr(steps) = steps else {
            panic!("steps")
        };
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].at("kind"), &Json::Str("rule".into()));
        assert_eq!(steps[0].at("premises").to_text(), "[1,2]");
        assert_eq!(steps[0].at("bindings").at("Y"), &Json::Str("b".into()));
        let none = ok(
            &mut s,
            r#"{"op":"index_explain","index":2,"relation":"tc","fact":["c","a"]}"#,
        );
        assert_eq!(none, Json::Null);
        // Move the index to a child version.
        ok(
            &mut s,
            r#"{"op":"commit","parent":1,"edits":[{"op":"remove_edge","u":"a","v":"b"}]}"#,
        );
        let moved = ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        assert_eq!(moved.at("mode"), &Json::Str("incremental".into()));
        assert_eq!(moved.at("stats").at("overdeleted_facts"), &Json::Int(2));
        let facts = ok(&mut s, r#"{"op":"index_read","index":4,"relation":"tc"}"#);
        assert_eq!(facts.to_text(), r#"{"facts":[["b","c"]]}"#);
        // What changed, in both directions.
        let changes = ok(&mut s, r#"{"op":"datalog_changes","index":2,"other":4}"#);
        assert_eq!(
            [changes.at("version"), changes.at("added")],
            [
                moved.at("version"),
                &parse(r#"{"tc":[],"w":[]}"#).expect("JSON")
            ]
        );
        assert_eq!(
            changes.at("removed").to_text(),
            r#"{"tc":[["a","b"],["a","c"]],"w":[["a",1]]}"#
        );
        let back = ok(&mut s, r#"{"op":"datalog_changes","index":4,"other":2}"#);
        assert_eq!(
            [back.at("version"), back.at("added"), back.at("removed")],
            [
                idx.at("version"),
                changes.at("removed"),
                changes.at("added")
            ]
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":3,"kind":"datalog","program":"p(X) :- node(X)."}"#,
        );
        ok(&mut s, r#"{"op":"index","snapshot":3,"kind":"pagerank"}"#);
        for (other, name) in [(5, "IndexMismatchError"), (6, "RequestError")] {
            let request = format!(r#"{{"op":"datalog_changes","index":2,"other":{other}}}"#);
            assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
        }
    }

    #[test]
    fn timeline_and_history_keep_typed_facts_and_name_the_failed_version() {
        let mut s = Session::new();
        ok(&mut s, r#"{"op":"create"}"#);
        let program = "r(1). r(1.0) :- node(_).";
        ok(
            &mut s,
            &format!(r#"{{"op":"index","kind":"datalog","snapshot":1,"program":"{program}"}}"#),
        );
        let next = ok(
            &mut s,
            r#"{"op":"commit","parent":1,"edits":[{"op":"add_node","id":"a"}]}"#,
        );
        let line = ok(
            &mut s,
            r#"{"op":"datalog_timeline","index":2,"snapshots":[3,3]}"#,
        );
        let Json::Arr(feeds) = line else {
            panic!("feeds")
        };
        assert_eq!(
            feeds[0].at("added").at("r").to_text(),
            r#"[[{"$float":"0x3ff0000000000000"}]]"#
        );
        assert_eq!(feeds[1].at("added").at("r").to_text(), "[]");
        let history = ok(
            &mut s,
            &format!(
                r#"{{"op":"datalog_history","snapshot":3,"program":"{program}","relation":"r","since":{}}}"#,
                next.at("version").to_text()
            ),
        );
        for (pattern, count) in [("[1]", 1), ("[null]", 2), ("[2]", 0)] {
            let some = ok(
                &mut s,
                &format!(
                    r#"{{"op":"datalog_history","snapshot":3,"program":"{program}","relation":"r","pattern":{pattern}}}"#
                ),
            );
            let Json::Arr(spans) = some.at("spans") else {
                panic!("spans")
            };
            assert_eq!(spans.len(), count, "{pattern}");
        }
        let Json::Arr(spans) = history.at("spans") else {
            panic!("spans")
        };
        assert_eq!(spans.len(), 2);
        assert!(
            spans
                .iter()
                .all(|span| span.at("since") == next.at("version"))
        );
        assert!(
            spans
                .iter()
                .any(|span| span.at("row").to_text() == r#"[{"$float":"0x3ff0000000000000"}]"#)
        );
        let unrelated = ok(&mut s, r#"{"op":"create"}"#);
        let e = err(
            &mut s,
            r#"{"op":"datalog_timeline","index":2,"snapshots":[3,4]}"#,
        );
        assert_eq!(e.at("name").to_text(), r#""LineageError""#);
        assert!(
            e.at("message")
                .to_text()
                .contains(crate::testing::text(unrelated.at("version")))
        );
    }

    #[test]
    fn facts_keep_the_type_of_their_numbers() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"a","attrs":
                {"v":{"i":0,"f":{"$float":"0x0000000000000000"},"l":[2,{"$float":"0x4000000000000000"}]}}}]}"#,
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"datalog","program":"r(1). r(1.0). v(V) :- attr(_, \"v\", V)."}"#,
        );
        let mut texts = Vec::new();
        for relation in ["r", "v"] {
            let read = format!(r#""index":2,"relation":"{relation}""#);
            let facts = ok(&mut s, &format!(r#"{{"op":"index_read",{read}}}"#));
            let Json::Arr(facts) = facts.at("facts") else {
                panic!("facts")
            };
            for fact in facts {
                let fact = fact.to_text();
                let has = ok(
                    &mut s,
                    &format!(r#"{{"op":"index_read",{read},"fact":{fact}}}"#),
                );
                assert_eq!(has.to_text(), r#"{"contains":true}"#, "{fact}");
                let steps = ok(
                    &mut s,
                    &format!(r#"{{"op":"index_explain",{read},"fact":{fact}}}"#),
                );
                let Json::Arr(steps) = steps else {
                    panic!("{fact} has no derivation")
                };
                assert_eq!(steps[0].at("fact").to_text(), fact);
                let bindings = steps[0].at("bindings").to_text();
                texts.push((fact, steps[0].at("text").to_text(), bindings));
            }
        }
        let map = r#"{"f":{"$float":"0x0000000000000000"},"i":0,"l":[2,{"$float":"0x4000000000000000"}]}"#;
        let want = [
            ("[1]", r#""r(1).""#, "{}"),
            (r#"[{"$float":"0x3ff0000000000000"}]"#, r#""r(1.0).""#, "{}"),
            (
                &format!("[{map}]"),
                r#""v(V) :- attr(_, \"v\", V).""#,
                &format!(r#"{{"V":{map}}}"#),
            ),
        ];
        assert_eq!(texts, want.map(|(a, b, c)| (a.into(), b.into(), c.into())));
    }

    #[test]
    fn datalog_requests_are_checked() {
        let mut s = Session::new();
        ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"é"}]}"#,
        );
        // Positions are UTF-16 offsets: "é" is one code unit but two bytes.
        let e = err(
            &mut s,
            r#"{"op":"datalog","snapshot":1,"program":"p(\"é\", X) :- node(Y)."}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("QuerySyntaxError".into()));
        assert_eq!(e.at("position"), &Json::Int(7));
        let e = err(
            &mut s,
            r#"{"op":"datalog","snapshot":1,"program":"p(X) :- node(X).","policy":"dynamic"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let all = ok(
            &mut s,
            r#"{"op":"datalog","snapshot":1,"program":"p(X) :- node(X). q(1)."}"#,
        );
        assert_eq!(all.to_text(), r#"{"relations":{"p":[["é"]],"q":[[1]]}}"#);
        let e = err(
            &mut s,
            r#"{"op":"datalog","snapshot":1,"program":"t(X, Y) :- node(X), node(Y).","max_facts":0}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("LimitExceededError".into()));
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"components","weak":true}"#,
        );
        let e = err(
            &mut s,
            r#"{"op":"index_explain","index":2,"relation":"p","fact":["a"]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"datalog","program":"p(X) :- node(X)."}"#,
        );
        let e = err(&mut s, r#"{"op":"index_read","index":3,"relation":"edge"}"#);
        assert_eq!(e.at("name"), &Json::Str("InvalidValueError".into()));
        let e = err(
            &mut s,
            r#"{"op":"index_read","index":3,"relation":"p","fact":"é"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(
            &mut s,
            r#"{"op":"index_read","index":3,"relation":"p","fact":[null]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        assert_eq!(s.live_handles(), (1, 2));
    }

    #[test]
    fn datalog_explain_gives_the_plan_of_a_program() {
        let mut s = Session::new();
        let edits = r#"[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},{"op":"add_edge","u":"a","v":"b","weight":1}]"#;
        ok(&mut s, &format!(r#"{{"op":"create","edits":{edits}}}"#));
        let request = |program: &str, rest: &str| {
            format!(r#"{{"op":"datalog_explain","snapshot":1,"program":"{program}"{rest}}}"#)
        };
        let plan = ok(&mut s, &request(TC, ""));
        assert_eq!(plan.at("work"), &Json::Null);
        let plan = ok(&mut s, &request(TC, r#","run":true"#));
        assert_eq!(plan.at("facts").to_text(), "1");
        let Json::Arr(rules) = plan.at("rules") else {
            panic!("{}", plan.to_text())
        };
        let steps = r#"[{"kind":"atom","part":"edge(X, Y)","binds":["X","Y"],"access":"all","lookup":"every fact","estimate":1,"rows":1,"tried":1,"steps":[]}]"#;
        assert_eq!(
            rules[0].to_text(),
            format!(
                r#"{{"relation":"tc","clause":0,"text":"tc(X, Y) :- edge(X, Y).","recursive":false,"steps":{steps},"matches":1,"facts":1,"work":1,"rounds":1}}"#
            )
        );
        let e = err(&mut s, &request("p(X) :- q(X).", ""));
        assert_eq!(e.at("name").to_text(), "\"QuerySyntaxError\"");
    }
}
