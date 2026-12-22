//! The Datalog operations of the protocol: `Datalog` indexes (built with `index`, moved with
//! `index_at`, read with `index_read`), `explain`, and the one-shot `datalog` evaluation.

use chronograph_core::datalog::{Datalog, DatalogOptions, StepKind, Term};
use chronograph_core::{Error, Snapshot, UpdateMode, UpdatePolicy, Value};

use crate::args::Args;
use crate::convert::{ApiError, float, int, read_int, read_value, uint, value_json};
use crate::json::{Json, obj};

/// A term as JSON: integers as exact integers (`$int` outside the safe range), strings,
/// booleans, floats, and lists and maps as attribute values.
fn term_json(t: &Term) -> Json {
    match t {
        Term::Bool(b) => Json::Bool(*b),
        Term::Int(i) => int(*i),
        Term::Float(x) => float(*x),
        Term::Str(s) => Json::Str(s.to_string()),
        Term::List(items) => value_json(&Value::List(items.clone())),
        Term::Map(map) => value_json(&Value::Map(map.clone())),
    }
}

fn tuple_json(t: &[Term]) -> Json {
    Json::Arr(t.iter().map(term_json).collect())
}

/// A fact given in a request: an array of values (integers of any size up to 128 bits, as
/// numbers or `$int` tags; strings; booleans; floats; lists and maps).
fn read_fact(a: &Args<'_>, key: &str) -> Result<Vec<Term>, ApiError> {
    let field = a.field(key);
    let Json::Arr(items) = a.req(key)? else {
        return Err(ApiError::request(format!("{field} must be an array")));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, j)| {
            let what = format!("{field}[{i}]");
            if let Ok(n) = read_int(j, &what) {
                return Ok(Term::Int(n));
            }
            Term::from_value(&read_value(j, &what)?)
                .ok_or_else(|| ApiError::request(format!("{what}: facts do not contain null")))
        })
        .collect()
}

/// A program error with the position as a UTF-16 offset (a JavaScript string index).
fn program_error(text: &str, e: Error) -> ApiError {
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

fn limits(a: &Args<'_>) -> Result<DatalogOptions, ApiError> {
    let defaults = DatalogOptions::new();
    Ok(DatalogOptions::new()
        .with_max_facts(a.u64_or("max_facts", defaults.max_facts)?)
        .with_max_work(a.u64_or("max_work", defaults.max_work)?))
}

fn options(a: &Args<'_>) -> Result<DatalogOptions, ApiError> {
    let policy = match a.str_or("policy", "conservative")? {
        "conservative" => UpdatePolicy::Conservative,
        "dynamic" => UpdatePolicy::Dynamic,
        other => {
            return Err(ApiError::request(format!(
                "{} must be \"conservative\" or \"dynamic\", not {other:?}",
                a.field("policy")
            )));
        }
    };
    Ok(limits(a)?.with_policy(policy))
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

/// `index_read` on a Datalog index: `relation`, and `fact` to test one fact.
pub(crate) fn read(d: &Datalog, a: &Args<'_>) -> Result<Json, ApiError> {
    let name = a.str("relation")?;
    if a.opt("fact").is_some() {
        let fact = read_fact(a, "fact")?;
        return Ok(obj([("contains", Json::Bool(d.contains(name, &fact)?))]));
    }
    Ok(obj([(
        "facts",
        Json::Arr(d.relation(name)?.iter().map(|t| tuple_json(t)).collect()),
    )]))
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
        let facts = d.relation(&name)?;
        relations.push((
            name.to_string(),
            Json::Arr(facts.iter().map(|t| tuple_json(t)).collect()),
        ));
    }
    Ok(obj([("relations", Json::Obj(relations))]))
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
            r#"{"op":"explain","index":2,"relation":"tc","fact":["a","c"]}"#,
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
            r#"{"op":"explain","index":2,"relation":"tc","fact":["c","a"]}"#,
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
            r#"{"op":"explain","index":2,"relation":"p","fact":["a"]}"#,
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
}
