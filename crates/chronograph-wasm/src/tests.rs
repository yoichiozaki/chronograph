//! End-to-end tests of the protocol through [`Session::handle`].

use std::collections::BTreeSet;
use std::sync::Arc;

use chronograph_core::algorithms as alg;
use chronograph_core::{Graph, PlanStep, Snapshot, Value};

use crate::Session;
use crate::json::{Json, parse};
use crate::library::{NAMES, ToJson};
use crate::testing::{err, int, ok, text};

fn name(e: &Json) -> &str {
    match e.at("name") {
        Json::Str(n) => n,
        other => panic!("bad error name {other:?}"),
    }
}

fn handle(j: &Json) -> i128 {
    int(j.at("snapshot"))
}

/// `j` with every object's entries sorted by key (attribute maps come back in key order).
fn sorted(j: &Json) -> Json {
    match j {
        Json::Arr(items) => Json::Arr(items.iter().map(sorted).collect()),
        Json::Obj(entries) => {
            let mut entries: Vec<(String, Json)> = entries
                .iter()
                .map(|(k, v)| (k.clone(), sorted(v)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Json::Obj(entries)
        }
        other => other.clone(),
    }
}

fn edits(nodes: &[&str], edges: &[(&str, &str, u64)]) -> String {
    let mut items: Vec<String> = nodes
        .iter()
        .map(|n| format!(r#"{{"op":"add_node","id":"{n}"}}"#))
        .collect();
    items.extend(edges.iter().enumerate().map(|(i, (u, v, w))| {
        format!(
            r#"{{"op":"add_edge","u":"{u}","v":"{v}","weight":{w},"attrs":{{"cost":{}.5,"time":{i},"duration":1}}}}"#,
            w
        )
    }));
    format!("[{}]", items.join(","))
}

const NODES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const EDGES: [(&str, &str, u64); 7] = [
    ("a", "b", 1),
    ("b", "c", 2),
    ("a", "c", 2),
    ("c", "d", 1),
    ("d", "e", 3),
    ("e", "f", 1),
    ("d", "f", 1),
];
const DAG: [(&str, &str, u64); 6] = [
    ("a", "b", 1),
    ("a", "c", 2),
    ("b", "d", 1),
    ("c", "d", 1),
    ("d", "e", 2),
    ("e", "f", 1),
];

fn create(s: &mut Session, directed: bool, edges: &[(&str, &str, u64)]) -> i128 {
    let request = format!(
        r#"{{"op":"create","directed":{directed},"message":"base","edits":{}}}"#,
        edits(&NODES, edges)
    );
    handle(&ok(s, &request))
}

/// The same graph built directly with the core library.
fn core_graph(directed: bool, edges: &[(&str, &str, u64)]) -> Snapshot {
    let mut g = Graph::new(directed);
    g.add_nodes(NODES).unwrap();
    for (i, (u, v, w)) in edges.iter().enumerate() {
        let attrs = [
            ("cost", Value::Float(*w as f64 + 0.5)),
            ("time", Value::Int(i as i64)),
            ("duration", Value::Int(1)),
        ];
        g.add_edge_with_attrs(u, v, *w, attrs).unwrap();
    }
    g.commit("base")
}

#[test]
fn versions_branch_diff_and_merge() {
    let mut s = Session::new();
    let base = create(&mut s, false, &EDGES);
    let left = ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{base},"message":"left","timestamp":10,
               "edits":[{{"op":"set_weight","u":"a","v":"b","weight":5}},
                        {{"op":"add_node","id":"g","attrs":{{"kind":"depot"}}}}]}}"#
        ),
    );
    assert_eq!(
        text(left.at("parent")),
        text(ok(&mut s, &format!(r#"{{"op":"info","snapshot":{base}}}"#)).at("version"))
    );
    assert_eq!(int(left.at("depth")), 1);
    assert_eq!(int(left.at("timestamp")), 10);
    let right = ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{base},"message":"right",
               "edits":[{{"op":"remove_edge","u":"e","v":"f"}}]}}"#
        ),
    );
    let (l, r) = (handle(&left), handle(&right));
    let d = ok(
        &mut s,
        &format!(r#"{{"op":"diff","old":{base},"new":{l}}}"#),
    );
    assert_eq!(d.at("added_nodes").to_text(), r#"["g"]"#);
    assert_eq!(d.at("weight_changes").to_text(), r#"[["a","b",1,5]]"#);
    assert_eq!(
        d.at("node_attr_changes").to_text(),
        r#"[["g","kind",null,"depot"]]"#
    );
    let merged = ok(
        &mut s,
        &format!(r#"{{"op":"merge","ours":{l},"theirs":{r},"message":"both"}}"#),
    );
    assert_eq!(int(merged.at("nodes")), 7);
    assert_eq!(int(merged.at("edges")), 6);
    let m = handle(&merged);
    let history = ok(&mut s, &format!(r#"{{"op":"history","snapshot":{m}}}"#));
    let messages: Vec<&str> = match &history {
        Json::Arr(items) => items.iter().map(|e| text(e.at("message"))).collect(),
        _ => panic!(),
    };
    assert_eq!(messages, ["base", "left", "both"]);
    let ancestor = ok(
        &mut s,
        &format!(r#"{{"op":"common_ancestor","a":{l},"b":{r}}}"#),
    );
    let base_version = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{base}}}"#));
    assert_eq!(ancestor, *base_version.at("version"));
    let back = ok(
        &mut s,
        &format!(
            r#"{{"op":"ancestor","snapshot":{m},"version":{}}}"#,
            base_version.at("version").to_text()
        ),
    );
    assert_eq!(back.at("digest"), base_version.at("digest"));
    assert_eq!(
        ok(
            &mut s,
            &format!(r#"{{"op":"as_of","snapshot":{l},"timestamp":9}}"#)
        )
        .at("version"),
        base_version.at("version")
    );
    assert_eq!(
        ok(&mut s, &format!(r#"{{"op":"parent","snapshot":{base}}}"#)),
        Json::Null
    );
    let events = ok(
        &mut s,
        &format!(r#"{{"op":"edge_history","snapshot":{l},"u":"b","v":"a"}}"#),
    );
    assert_eq!(
        events.to_text().matches("\"before\"").count(),
        2,
        "added by the root, then reweighted: {}",
        events.to_text()
    );
    assert_eq!(
        ok(
            &mut s,
            &format!(r#"{{"op":"is_ancestor","a":{base},"b":{m}}}"#)
        ),
        Json::Bool(true)
    );
}

#[test]
fn a_branch_merged_again_starts_from_the_version_merged() {
    let mut s = Session::new();
    let base = create(&mut s, false, &EDGES);
    let weigh = |s: &mut Session, on: i128, weight: u64| {
        let edit = format!(r#"{{"op":"set_weight","u":"a","v":"b","weight":{weight}}}"#);
        ok(
            s,
            &format!(r#"{{"op":"commit","parent":{on},"edits":[{edit}]}}"#),
        )
    };
    let first = weigh(&mut s, base, 5);
    let second = handle(&weigh(&mut s, handle(&first), 6));
    let on = format!(r#""ours":{base},"theirs":{}"#, handle(&first));
    let merged = ok(&mut s, &format!(r#"{{"op":"merge",{on}}}"#));
    assert_eq!(text(merged.at("message")), "");
    let merged = handle(&merged);

    let bases = format!(r#"{{"op":"merge_bases","a":{merged},"b":{second}}}"#);
    assert_eq!(
        ok(&mut s, &bases),
        Json::Arr(vec![first.at("version").clone()])
    );
    let on = format!(r#""ours":{merged},"theirs":{second}"#);
    let changes = ok(&mut s, &format!(r#"{{"op":"merge_changes",{on}}}"#));
    assert_eq!(changes.at("weight_changes").to_text(), r#"[["a","b",5,6]]"#);
    let again = handle(&ok(&mut s, &format!(r#"{{"op":"merge",{on}}}"#)));
    let difference = format!(r#"{{"op":"diff","old":{merged},"new":{again}}}"#);
    assert_eq!(ok(&mut s, &difference), changes);

    let other = create(&mut s, false, &EDGES);
    for op in [
        format!(r#"{{"op":"merge_bases","a":{base},"b":{other}}}"#),
        format!(r#"{{"op":"merge_changes","ours":{base},"theirs":{other}}}"#),
    ] {
        assert_eq!(name(&err(&mut s, &op)), "LineageError");
    }
}

#[test]
fn conflicts_are_reported_and_nothing_is_registered() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let commit = |s: &mut Session, w: u64| {
        handle(&ok(
            s,
            &format!(
                r#"{{"op":"commit","parent":{base},"edits":[{{"op":"set_weight","u":"a","v":"b","weight":{w}}}]}}"#
            ),
        ))
    };
    let (x, y) = (commit(&mut s, 7), commit(&mut s, 8));
    let before = s.live_handles();
    let e = err(
        &mut s,
        &format!(r#"{{"op":"merge","ours":{x},"theirs":{y}}}"#),
    );
    assert_eq!(name(&e), "MergeConflictError");
    let conflict = match e.at("conflicts") {
        Json::Arr(items) => items[0].clone(),
        _ => panic!(),
    };
    assert_eq!(text(conflict.at("kind")), "edge");
    assert_eq!(conflict.at("edge").to_text(), r#"["a","b"]"#);
    assert_eq!(
        [
            conflict.at("base"),
            conflict.at("ours"),
            conflict.at("theirs")
        ]
        .map(int),
        [1, 7, 8]
    );
    assert_eq!(s.live_handles(), before);
    let e = err(
        &mut s,
        &format!(r#"{{"op":"rebase","snapshot":{y},"onto":{x}}}"#),
    );
    assert_eq!(name(&e), "ReplayConflictError");
}

#[test]
fn times_that_go_back_are_an_error_of_their_own() {
    let mut s = Session::default();
    ok(
        &mut s,
        r#"{"op":"create","timestamp":10,"edits":[{"op":"add_node","id":"a"}]}"#,
    );
    let commit = |on: u32, node: &str, time: i64| {
        format!(
            r#"{{"op":"commit","parent":{on},"timestamp":{time},"edits":[{{"op":"add_node","id":"{node}"}}]}}"#
        )
    };
    let slow = ok(&mut s, &commit(1, "b", 11));
    ok(&mut s, &commit(1, "c", 12));
    let details = |e: &Json| ["version", "timestamp", "parent_time"].map(|key| e.at(key).to_text());
    let e = err(&mut s, r#"{"op":"rebase","snapshot":2,"onto":3}"#);
    assert_eq!(name(&e), "TimeOrderError");
    let version = slow.at("version").to_text();
    assert_eq!(details(&e), [version, "11".into(), "12".into()]);
    let moved = ok(
        &mut s,
        r#"{"op":"rebase","snapshot":2,"onto":3,"times":"move"}"#,
    );
    assert_eq!(moved.at("timestamp").to_text(), "12");
    let e = err(
        &mut s,
        r#"{"op":"rebase","snapshot":2,"onto":3,"times":"now"}"#,
    );
    assert_eq!(name(&e), "RequestError");
    let e = err(&mut s, &commit(1, "d", 9));
    assert_eq!(name(&e), "TimeOrderError");
    assert_eq!(details(&e), ["null", "9", "10"].map(String::from));
}

#[test]
fn decisions_are_checked_even_without_a_conflict() {
    let mut s = Session::new();
    let root = ok(&mut s, r#"{"op":"create"}"#);
    let h = handle(&root);
    let v = root.at("version").to_text();
    let diff = ok(&mut s, &format!(r#"{{"op":"diff","old":{h},"new":{h}}}"#)).to_text();
    for op in [
        format!(r#""merge","ours":{h},"theirs":{h}"#),
        format!(r#""merge_changes","ours":{h},"theirs":{h}"#),
        format!(r#""rebase","snapshot":{h},"onto":{h}"#),
        format!(r#""amend","snapshot":{h},"version":{v},"diff":{diff}"#),
        format!(r#""revert","snapshot":{h},"version":{v}"#),
        format!(r#""apply_diff","snapshot":{h},"diff":{diff}"#),
    ] {
        for item in [
            r#"{"kind":"edge","edge":["a","b"],"take":"ours","typo":1}"#,
            r#"{"knid":"edge","edge":["a","b"],"value":-5}"#,
            r#"{"kind":"unknown","take":"ours"}"#,
            r#"{"kind":"edge","edge":["a"],"value":1}"#,
            r#"{"kind":"attribute","node":"a","value":1}"#,
            r#"{"kind":"attribute","node":"a","edge":["a","b"],"key":"k","value":1}"#,
            r#"{"kind":"node_in_use","node":"a","value":1}"#,
            r#"{"$int":"3"}"#,
            r#"{"$float":"inf"}"#,
        ] {
            let request = format!(r#"{{"op":{op},"resolve":[{item}]}}"#);
            let e = err(&mut s, &request);
            assert_eq!(name(&e), "RequestError", "{request}");
            if item.starts_with(r#"{"$"#) {
                assert!(text(e.at("message")).starts_with("resolve[0] must be an object"));
            }
        }
    }
}

/// A rule settles conflicts in every operation that applies changes: a side, or the conflicts of the error
/// with a decision for each.
#[test]
fn conflicts_are_settled_by_a_side_or_one_by_one() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let mut commit = |weight: u64, big: &str| {
        let edits = format!(
            r#"[{{"op":"set_weight","u":"a","v":"b","weight":{weight}}},
                {{"op":"set_node_attr","id":"a","key":"k","value":{big}}}]"#
        );
        let op = format!(r#"{{"op":"commit","parent":{base},"edits":{edits}}}"#);
        handle(&ok(&mut s, &op))
    };
    let (x, y) = (
        commit(7, r#"{"$float":"0x4000000000000000"}"#),
        commit(8, "3"),
    );
    let on = format!(r#""ours":{x},"theirs":{y}"#);
    let read = |s: &mut Session, made: i128| {
        let content = ok(
            s,
            &format!(r#"{{"op":"content","snapshot":{made},"typed":true}}"#),
        );
        let Json::Arr(edges) = content.at("edges") else {
            panic!()
        };
        let Json::Arr(nodes) = content.at("nodes") else {
            panic!()
        };
        (int(edges[0].at("weight")), nodes[0].at("attrs").to_text())
    };
    for (side, weight, k) in [
        ("ours", 7, r#"{"k":{"$float":"0x4000000000000000"}}"#),
        ("theirs", 8, r#"{"k":3}"#),
    ] {
        for op in [
            format!(r#""op":"merge",{on}"#),
            format!(r#""op":"rebase","snapshot":{y},"onto":{x}"#),
        ] {
            let made = handle(&ok(&mut s, &format!(r#"{{{op},"resolve":"{side}"}}"#)));
            assert_eq!(read(&mut s, made), (weight, k.to_string()), "{op} {side}");
            let changes = ok(
                &mut s,
                &format!(r#"{{"op":"merge_changes",{on},"resolve":"{side}"}}"#),
            );
            let diff = ok(
                &mut s,
                &format!(r#"{{"op":"diff","old":{x},"new":{made}}}"#),
            );
            assert_eq!(changes, diff);
        }
    }

    let e = err(&mut s, &format!(r#"{{"op":"merge",{on}}}"#));
    let Json::Arr(conflicts) = e.at("conflicts") else {
        panic!()
    };
    // As JavaScript would do it: `{...conflict, take: "ours"}`.
    let with = |conflict: &Json, decision: &str| {
        let text = conflict.to_text();
        format!("{},{decision}}}", text.strip_suffix('}').unwrap())
    };
    let decide = |a: &str, b: &str| {
        let decisions = [with(&conflicts[0], a), with(&conflicts[1], b)].join(",");
        format!(r#"{{"op":"merge",{on},"resolve":[{decisions}]}}"#)
    };
    let made = handle(&ok(
        &mut s,
        &decide(r#""take":"theirs""#, r#""take":"ours""#),
    ));
    assert_eq!(
        read(&mut s, made),
        (8, r#"{"k":{"$float":"0x4000000000000000"}}"#.to_string())
    );
    let made = handle(&ok(&mut s, &decide(r#""value":9"#, r#""value":2.5"#)));
    assert_eq!(read(&mut s, made), (9, r#"{"k":2.5}"#.to_string()));
    let made = handle(&ok(&mut s, &decide(r#""value":9"#, r#""value":null"#)));
    assert_eq!(read(&mut s, made), (9, "{}".to_string()));

    // One that is left out stays a conflict, and what makes no sense is refused.
    let live = s.live_handles();
    let one = format!(r#"[{}]"#, with(&conflicts[0], r#""take":"ours""#));
    let e = err(&mut s, &format!(r#"{{"op":"merge",{on},"resolve":{one}}}"#));
    assert_eq!(name(&e), "MergeConflictError");
    assert_eq!(e.at("conflicts"), &Json::Arr(vec![conflicts[1].clone()]));
    let wrapped = format!(r#"{{"$map":{}}}"#, with(&conflicts[0], r#""take":"ours""#));
    let e = err(
        &mut s,
        &format!(r#"{{"op":"merge",{on},"resolve":[{wrapped}]}}"#),
    );
    assert_eq!(e.at("conflicts"), &Json::Arr(vec![conflicts[1].clone()]));
    let twice = with(&conflicts[0], r#""take":"ours""#);
    for resolve in [
        r#""mine""#.to_string(),
        "1".to_string(),
        "[1]".to_string(),
        format!("[{}]", conflicts[0].to_text()),
        format!("[{}]", with(&conflicts[0], r#""take":"mine""#)),
        format!("[{}]", with(&conflicts[0], r#""take":"ours","value":1"#)),
        format!("[{}]", with(&conflicts[0], r#""value":-1"#)),
        format!("[{twice},{twice}]"),
    ] {
        let e = err(
            &mut s,
            &format!(r#"{{"op":"merge",{on},"resolve":{resolve}}}"#),
        );
        assert_eq!(name(&e), "RequestError", "{resolve}");
    }
    assert_eq!(s.live_handles(), live);
}

/// Every kind of conflict can be sent back as it came, with a decision: one for each is the same as one for all.
#[test]
fn a_conflict_of_every_kind_can_be_copied_into_a_decision() {
    let mut s = Session::new();
    let edits = |edits: &[&str]| format!("[{}]", edits.join(","));
    let nodes =
        ["a", "b", "c", "d", "e", "f"].map(|id| format!(r#"{{"op":"add_node","id":"{id}"}}"#));
    let edge = r#"{"op":"add_edge","u":"a","v":"b","weight":1}"#;
    let made = format!(r#"{{"op":"create","edits":[{},{edge}]}}"#, nodes.join(","));
    let base = handle(&ok(&mut s, &made));
    let mut commit = |list: String| {
        let op = format!(r#"{{"op":"commit","parent":{base},"edits":{list}}}"#);
        handle(&ok(&mut s, &op))
    };
    let ours = commit(edits(&[
        r#"{"op":"set_weight","u":"a","v":"b","weight":2}"#,
        r#"{"op":"set_node_attr","id":"a","key":"k","value":2}"#,
        r#"{"op":"remove_node","id":"c"}"#,
        r#"{"op":"remove_node","id":"d"}"#,
        r#"{"op":"add_edge","u":"a","v":"e","weight":1}"#,
        r#"{"op":"set_node_attr","id":"f","key":"k","value":2}"#,
    ]));
    let theirs = commit(edits(&[
        r#"{"op":"set_weight","u":"a","v":"b","weight":3}"#,
        r#"{"op":"set_node_attr","id":"a","key":"k","value":3}"#,
        r#"{"op":"add_edge","u":"a","v":"c","weight":1}"#,
        r#"{"op":"set_node_attr","id":"d","key":"k","value":3}"#,
        r#"{"op":"remove_node","id":"e"}"#,
        r#"{"op":"remove_node","id":"f"}"#,
    ]));
    let merge = format!(r#"{{"op":"merge","ours":{ours},"theirs":{theirs}"#);
    let e = err(&mut s, &format!("{merge}}}"));
    let Json::Arr(conflicts) = e.at("conflicts") else {
        panic!()
    };
    let mut kinds: Vec<&str> = conflicts.iter().map(|c| text(c.at("kind"))).collect();
    kinds.sort_unstable();
    let all = [
        "attribute",
        "attributes_in_use",
        "edge",
        "missing_attribute_target",
        "missing_endpoint",
        "node_in_use",
    ];
    assert_eq!(kinds, all);
    for side in ["ours", "theirs"] {
        let decisions: Vec<String> = conflicts
            .iter()
            .map(|c| {
                format!(
                    r#"{},"take":"{side}"}}"#,
                    c.to_text().strip_suffix('}').unwrap()
                )
            })
            .collect();
        let one_by_one = ok(
            &mut s,
            &format!(r#"{merge},"resolve":[{}]}}"#, decisions.join(",")),
        );
        let at_once = ok(&mut s, &format!(r#"{merge},"resolve":"{side}"}}"#));
        assert_eq!(one_by_one.at("digest"), at_once.at("digest"), "{side}");
    }
}

#[test]
fn edits_apply_all_or_nothing() {
    let mut s = Session::new();
    let base = create(&mut s, false, &EDGES);
    let before = s.live_handles();
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{base},"edits":[
                {{"op":"add_node","id":"x"}},
                {{"op":"add_edge","u":"x","v":"a","weight":1}},
                {{"op":"add_edge","u":"x","v":"missing","weight":1}}]}}"#
        ),
    );
    assert_eq!(name(&e), "NodeNotFoundError");
    assert_eq!(int(e.at("index")), 2);
    assert_eq!(text(e.at("node")), "missing");
    assert_eq!(text(e.at("kind")), "NotFound");
    assert_eq!(s.live_handles(), before);
    let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{base}}}"#));
    assert!(!content.to_text().contains(r#""x""#));
}

#[test]
fn weights_stay_exact_unsigned_integers() {
    let mut s = Session::new();
    let created = ok(
        &mut s,
        r#"{"op":"create","edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_edge","u":"a","v":"b","weight":18446744073709551615}]}"#,
    );
    let h = handle(&created);
    let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#));
    assert!(
        content
            .to_text()
            .contains(r#""weight":{"$int":"18446744073709551615"}"#),
        "{}",
        content.to_text()
    );
    for bad in [
        "-1",
        "18446744073709551616",
        "3.0",
        "true",
        r#""3""#,
        r#"{"$int":"-1"}"#,
        r#"{"$int":"18446744073709551616"}"#,
    ] {
        let request = format!(
            r#"{{"op":"commit","parent":{h},"edits":[{{"op":"set_weight","u":"a","v":"b","weight":{bad}}}]}}"#
        );
        let e = err(&mut s, &request);
        assert_eq!(name(&e), "RequestError", "{bad}: {}", e.to_text());
    }
    let tagged = format!(
        r#"{{"op":"commit","parent":{h},"edits":[{{"op":"set_weight","u":"a","v":"b","weight":{{"$int":"9007199254740993"}}}}]}}"#
    );
    let h2 = handle(&ok(&mut s, &tagged));
    let w = ok(
        &mut s,
        &format!(
            r#"{{"op":"query","snapshot":{h2},"query":"MATCH (a)-[r]->(b) RETURN weight(r) AS w"}}"#
        ),
    );
    assert_eq!(w.at("rows").to_text(), r#"[[{"$int":"9007199254740993"}]]"#);
}

#[test]
fn attribute_values_and_query_parameters_round_trip() {
    let mut s = Session::new();
    let value = r#"{"big":{"$int":"-9223372036854775808"},"nan":{"$float":"NaN"},"neg":{"$float":"-inf"},
                    "esc":{"$map":{"$int":"not a tag"}},"list":[1,2.5,null,"x",true],"f":1.0}"#;
    let h = handle(&ok(
        &mut s,
        &format!(
            r#"{{"op":"create","edits":[{{"op":"add_node","id":"n","attrs":{{"v":{value}}}}}]}}"#
        ),
    ));
    let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#));
    let attrs = match content.at("nodes") {
        Json::Arr(nodes) => nodes[0].at("attrs").at("v").clone(),
        _ => panic!(),
    };
    assert_eq!(attrs, sorted(&parse(value).unwrap()));
    let rows = ok(
        &mut s,
        &format!(
            r#"{{"op":"query","snapshot":{h},"query":"MATCH (n) WHERE n.v.f = $f RETURN n.v.big AS big, id(n) AS id","params":{{"f":1.0}}}}"#
        ),
    );
    assert_eq!(rows.at("columns").to_text(), r#"["big","id"]"#);
    assert_eq!(
        rows.at("rows").to_text(),
        r#"[[{"$int":"-9223372036854775808"},"n"]]"#
    );
    // `null` means "absent" in requests, so a null attribute value is a missing field ...
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{h},"edits":[{{"op":"set_node_attr","id":"n","key":"k","value":null}}]}}"#
        ),
    );
    assert!(
        text(e.at("message")).contains("missing field"),
        "{}",
        e.to_text()
    );
    // ... and inside an attribute object the core rejects it (null only nests in lists/maps).
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{h},"edits":[{{"op":"add_node","id":"m","attrs":{{"k":null}}}}]}}"#
        ),
    );
    assert_eq!(name(&e), "InvalidValueError", "{}", e.to_text());
}

#[test]
fn change_sets_and_conflicts_tag_integral_floats() {
    let mut s = Session::new();
    let a = handle(&ok(
        &mut s,
        r#"{"op":"create","edits":[{"op":"add_node","id":"a"}]}"#,
    ));
    let float = |x: f64| format!(r#"{{"$float":"0x{:016x}"}}"#, x.to_bits());
    let one = float(1.0);
    let b = handle(&ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{a},"edits":[
                {{"op":"set_node_attr","id":"a","key":"x","value":{one}}},
                {{"op":"set_node_attr","id":"a","key":"n","value":{{"list":[{one},1,1.5],"map":{{"$map":{{"$int":{one}}}}}}}}},
                {{"op":"set_node_attr","id":"a","key":"i","value":1}}]}}"#
        ),
    ));
    // JSON.parse would read 1.0 as the integer 1, so integral floats are tagged; 1.5 is not.
    let expected = format!(
        r#"[["a","i",null,1],["a","n",null,{{"list":[{one},1,1.5],"map":{{"$map":{{"$int":{one}}}}}}}],["a","x",null,{one}]]"#
    );
    for op in ["diff", "diff_by_content"] {
        let d = ok(&mut s, &format!(r#"{{"op":"{op}","old":{a},"new":{b}}}"#));
        assert_eq!(d.at("node_attr_changes").to_text(), expected, "{op}");
        let replayed = ok(
            &mut s,
            &format!(
                r#"{{"op":"apply_diff","snapshot":{a},"diff":{}}}"#,
                d.to_text()
            ),
        );
        let target = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{b}}}"#));
        assert_eq!(replayed.at("digest"), target.at("digest"), "{op}");
    }
    // Content and query results keep plain numbers, unless they are asked for typed ones.
    let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{b}}}"#));
    assert!(
        content.to_text().contains(r#""x":1.0"#),
        "{}",
        content.to_text()
    );
    let typed = ok(
        &mut s,
        &format!(r#"{{"op":"content","snapshot":{b},"typed":true}}"#),
    );
    let attrs = format!(
        r#""attrs":{{"i":1,"n":{{"list":[{one},1,1.5],"map":{{"$map":{{"$int":{one}}}}}}},"x":{one}}}"#
    );
    assert!(typed.to_text().contains(&attrs), "{}", typed.to_text());
    let query = r#""query":"MATCH (n) RETURN n.x, n.i, n.n.list, 0.5""#;
    for (op, handle, flag, row) in [
        (
            "query",
            "snapshot",
            "",
            "[[1.0,1,[1.0,1,1.5],0.5]]".to_string(),
        ),
        (
            "query",
            "snapshot",
            r#","typed":true"#,
            format!("[[{one},1,[{one},1,1.5],0.5]]"),
        ),
        (
            "execute",
            "parent",
            r#","typed":true"#,
            format!("[[{one},1,[{one},1,1.5],0.5]]"),
        ),
    ] {
        let result = ok(
            &mut s,
            &format!(r#"{{"op":"{op}","{handle}":{b},{query}{flag}}}"#),
        );
        assert_eq!(result.at("rows").to_text(), row, "{op}{flag}");
    }
    let e = err(
        &mut s,
        &format!(r#"{{"op":"content","snapshot":{b},"typed":1}}"#),
    );
    assert_eq!(name(&e), "RequestError");
    // Conflict details carry the same typed values.
    let set = |parent: i128, x: f64| {
        format!(
            r#"{{"op":"commit","parent":{parent},"edits":[{{"op":"set_node_attr","id":"a","key":"x","value":{}}}]}}"#,
            float(x)
        )
    };
    let ours = handle(&ok(&mut s, &set(b, 2.0)));
    let theirs = handle(&ok(&mut s, &set(b, 3.0)));
    let e = err(
        &mut s,
        &format!(r#"{{"op":"merge","ours":{ours},"theirs":{theirs}}}"#),
    );
    let Json::Arr(conflicts) = e.at("conflicts") else {
        panic!("{}", e.to_text())
    };
    assert_eq!(conflicts[0].at("base").to_text(), one);
    assert_eq!(conflicts[0].at("ours").to_text(), float(2.0));
    assert_eq!(conflicts[0].at("theirs").to_text(), float(3.0));
}

#[test]
fn dictionaries_whose_only_key_is_a_tag_name_are_escaped() {
    let mut s = Session::new();
    for key in ["$int", "$float", "$map"] {
        for value in [r#""5""#, "5", r#"{"inner":1}"#, r#"{"$map":{"$int":"x"}}"#] {
            // The JavaScript wrapper escapes every object whose only key is a tag name.
            let attrs = format!(r#"{{"$map":{{"{key}":{value}}}}}"#);
            let h = handle(&ok(
                &mut s,
                &format!(
                    r#"{{"op":"create","multigraph":true,"edits":[
                        {{"op":"add_node","id":"a","attrs":{attrs}}},{{"op":"add_node","id":"b"}},
                        {{"op":"add_parallel_edge","u":"a","v":"b","key":"k","weight":1,"attrs":{attrs}}},
                        {{"op":"add_parallel_edge","u":"a","v":"b","key":"l","weight":2}},
                        {{"op":"set_parallel_edge","u":"a","v":"b","key":"l","weight":3,"attrs":{attrs}}}]}}"#
                ),
            ));
            let c = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#));
            let expected = parse(&attrs).unwrap();
            let Json::Arr(nodes) = c.at("nodes") else {
                panic!()
            };
            assert_eq!(nodes[0].at("attrs"), &expected, "{}", c.to_text());
            let Json::Arr(parallel) = c.at("parallel") else {
                panic!()
            };
            assert_eq!(parallel.len(), 2);
            for edge in parallel {
                assert_eq!(edge.at("attrs"), &expected, "{}", c.to_text());
            }
            let simple = handle(&ok(
                &mut s,
                &format!(
                    r#"{{"op":"create","edits":[{{"op":"add_node","id":"a"}},{{"op":"add_node","id":"b"}},
                        {{"op":"add_edge","u":"a","v":"b","weight":1,"attrs":{attrs}}}]}}"#
                ),
            ));
            let c = ok(
                &mut s,
                &format!(r#"{{"op":"content","snapshot":{simple}}}"#),
            );
            let Json::Arr(edges) = c.at("edges") else {
                panic!()
            };
            assert_eq!(edges[0].at("attrs"), &expected, "{}", c.to_text());
        }
        // Maps keyed by node IDs, and argument objects, follow the same rule.
        let h = handle(&ok(
            &mut s,
            &format!(
                r#"{{"op":"create","edits":[{{"op":"add_node","id":"{key}"}},{{"op":"add_node","id":"z"}},
                    {{"op":"add_edge","u":"{key}","v":"z","weight":1}},{{"op":"add_edge","u":"z","v":"{key}","weight":1}}]}}"#
            ),
        ));
        let ppr = ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"personalized_pagerank","args":{{"personalization":{{"$map":{{"{key}":1}}}}}}}}"#
            ),
        );
        let explicit = ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"personalized_pagerank","args":{{"personalization":{{"{key}":1,"z":0}}}}}}"#
            ),
        );
        assert_eq!(ppr, explicit);
        let single = handle(&ok(
            &mut s,
            &format!(r#"{{"op":"create","edits":[{{"op":"add_node","id":"{key}"}}]}}"#),
        ));
        let hash = ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{single},"algorithm":"weisfeiler_lehman_graph_hash","args":{{"node_labels":{{"$map":{{"{key}":"x"}}}}}}}}"#
            ),
        );
        let other = handle(&ok(
            &mut s,
            r#"{"op":"create","edits":[{"op":"add_node","id":"q"}]}"#,
        ));
        let expected = ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{other},"algorithm":"weisfeiler_lehman_graph_hash","args":{{"node_labels":{{"q":"x"}}}}}}"#
            ),
        );
        assert_eq!(hash, expected);
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"pagerank","args":{{"$map":{{"{key}":1}}}}}}"#
            ),
        );
        assert!(
            text(e.at("message")).ends_with(&format!("unknown field request.args.{key}")),
            "{}",
            e.to_text()
        );
    }
    let h = handle(&ok(
        &mut s,
        r#"{"op":"create","edits":[{"op":"add_node","id":"a","attrs":{"v":1}}]}"#,
    ));
    let rows = ok(
        &mut s,
        &format!(
            r#"{{"op":"query","snapshot":{h},"query":"MATCH (n) WHERE n.v = $p RETURN id(n)","params":{{"$map":{{"p":1}}}}}}"#
        ),
    );
    assert_eq!(rows.at("rows").to_text(), r#"[["a"]]"#);
}

#[test]
fn contexts_of_json_ld_are_read_without_tags() {
    let mut s = Session::new();
    let quads = |data: &str, contexts: &str| {
        format!(
            r#"{{"op":"rdf_parse_dataset","format":"jsonld","data":{},{contexts}}}"#,
            Json::Str(data.into()).to_text()
        )
    };
    for key in ["$int", "$float", "$map"] {
        let doc = format!(r#"{{"@id":"urn:s","{key}":"o"}}"#);
        let remote = format!(r#"{{"@context":"urn:c","@id":"urn:s","{key}":"o"}}"#);
        let term = format!(r#"{{"$map":{{"{key}":"urn:p"}}}}"#);
        let scoped = format!(r#"{{"$map":{{"{key}":{{"@id":"urn:p","@context":{term}}}}}}}"#);
        for request in [
            quads(&doc, &format!(r#""expand_context":{term}"#)),
            quads(&doc, &format!(r#""expand_context":{{"@context":{term}}}"#)),
            quads(
                &doc,
                &format!(r#""expand_context":[{{"x":"urn:x"}},{term}]"#),
            ),
            quads(&doc, &format!(r#""expand_context":{scoped}"#)),
            quads(
                &remote,
                &format!(r#""contexts":{{"urn:c":{{"@context":{term}}}}}"#),
            ),
        ] {
            assert_eq!(
                ok(&mut s, &request).at("quads").to_text(),
                r#"[["urn:s","urn:p","\"o\"",null]]"#,
                "{request}"
            );
        }
    }
    // A number is no context, and the wrapper sends float(1.1) and large integers as tags.
    for number in [
        "3",
        r#"{"$int":"3"}"#,
        r#"{"$float":"inf"}"#,
        r#"{"$map":5}"#,
    ] {
        for contexts in [
            format!(r#""expand_context":{number}"#),
            format!(r#""contexts":{{"urn:c":{number}}}"#),
        ] {
            let e = err(&mut s, &quads("{}", &contexts));
            assert_eq!(name(&e), "RequestError");
            assert_eq!(
                text(e.at("message")),
                "a JSON-LD context must be text or an object"
            );
        }
    }
    let version = |x: &str| quads("{}", &format!(r#""expand_context":{{"@version":{x}}}"#));
    ok(&mut s, &version(r#"{"$float":"0x3ff199999999999a"}"#));
    for (x, class, why) in [
        (
            r#"{"$int":"1"}"#,
            "RdfSyntaxError",
            "invalid @version value",
        ),
        (
            r#"{"$float":"NaN"}"#,
            "RequestError",
            "expand_context: NaN is no number of JSON",
        ),
        (
            r#"{"$int":"01"}"#,
            "RequestError",
            "expand_context: invalid $int \"01\"",
        ),
        (
            r#"{"$map":5}"#,
            "RequestError",
            "expand_context: $map must hold an object",
        ),
    ] {
        let e = err(&mut s, &version(x));
        assert_eq!(name(&e), class, "{x}");
        assert!(text(e.at("message")).contains(why), "{}", e.to_text());
    }
    let digits = "9".repeat(60);
    let context = parse(&format!(
        r#"[-0.5,{{"$int":"-{digits}"}},{{"$float":"0x8000000000000000"}}]"#
    ));
    assert_eq!(
        crate::convert::plain_json(&context.unwrap(), "x")
            .unwrap()
            .to_text(),
        format!("[-0.5,-{digits},-0.0]")
    );
}

#[test]
fn numbers_are_no_dictionaries() {
    let mut s = Session::new();
    ok(
        &mut s,
        r#"{"op":"create","multigraph":true,"edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_parallel_edge","u":"a","v":"b","key":"k","weight":1}]}"#,
    );
    ok(
        &mut s,
        r#"{"op":"lp_create","objective":[1],"constraints":[[[1],"<=",1]]}"#,
    );
    let handles = s.live_handles();
    // Where a request holds a dictionary: the request with X in its place, and what X is called.
    let edit = |edit: &str, field: &str| {
        (
            format!(
                r#"{{"op":"commit","parent":1,"edits":[{{"op":"add_node","id":"n"}},{edit}]}}"#
            ),
            format!("edits[1]{field}"),
        )
    };
    let run = |algorithm: &str, args: &str, field: &str| {
        (
            format!(r#"{{"op":"run","snapshot":1,"algorithm":"{algorithm}","args":{args}}}"#),
            format!("request.args{field}"),
        )
    };
    let request = |text: &str, what: &str| (text.to_string(), what.to_string());
    let places = [
        request("X", "request"),
        edit("X", ""),
        edit(r#"{"op":"add_node","id":"x","attrs":X}"#, ".attrs"),
        edit(
            r#"{"op":"add_parallel_edge","u":"a","v":"b","weight":2,"attrs":X}"#,
            ".attrs",
        ),
        edit(
            r#"{"op":"set_parallel_edge","u":"a","v":"b","key":"k","weight":2,"attrs":X}"#,
            ".attrs",
        ),
        request(
            r#"{"op":"create","edits":[{"op":"add_node","id":"x"},{"op":"add_edge","u":"x","v":"x","weight":1,"attrs":X}]}"#,
            "edits[1].attrs",
        ),
        request(
            r#"{"op":"advance","parent":1,"commits":[{},X]}"#,
            "commits[1]",
        ),
        request(
            r#"{"op":"advance","parent":1,"commits":[{"edits":[{"op":"add_node","id":"x","attrs":X}]}]}"#,
            "commits[0].edits[0].attrs",
        ),
        request(r#"{"op":"apply_diff","snapshot":1,"diff":X}"#, "diff"),
        request(
            r#"{"op":"query","snapshot":1,"query":"RETURN 1","params":X}"#,
            "params",
        ),
        request(
            r#"{"op":"execute","parent":1,"query":"CREATE (n)","params":X}"#,
            "params",
        ),
        request(
            r#"{"op":"index","snapshot":1,"kind":"standing_query","query":"MATCH (n) RETURN n","params":X}"#,
            "params",
        ),
        run("pagerank", "X", ""),
        run(
            "personalized_pagerank",
            r#"{"personalization":X}"#,
            ".personalization",
        ),
        run(
            "weisfeiler_lehman_graph_hash",
            r#"{"node_labels":X}"#,
            ".node_labels",
        ),
        request(
            r#"{"op":"generate","generator":"grid_2d_graph","args":X}"#,
            "request.args",
        ),
        request(
            r#"{"op":"lp_update","program":2,"costs":X}"#,
            "request.costs",
        ),
        request(
            r#"{"op":"lp_update","program":2,"bounds":X}"#,
            "request.bounds",
        ),
        request(r#"{"op":"lp_update","program":2,"rhs":X}"#, "request.rhs"),
        request(
            r#"{"op":"lp_solve","program":2,"basis":X}"#,
            "request.basis",
        ),
    ];
    for (place, what) in &places {
        for (x, kind) in [
            // As JavaScript sends 3n, 2^53 + 1, -0, Infinity, float(1) and 3.
            (r#"{"$int":"3"}"#, "an integer"),
            (r#"{"$int":"9007199254740993"}"#, "an integer"),
            (r#"{"$float":"0x8000000000000000"}"#, "a number"),
            (r#"{"$float":"inf"}"#, "a number"),
            (r#"{"$float":"0x3ff0000000000000"}"#, "a number"),
            ("3", "an integer"),
            // Tag names that hold something else need the escape as well.
            (r#"{"$int":"tag"}"#, "an integer"),
            (r#"{"$float":{"a":1}}"#, "a number"),
            (r#"{"$map":5}"#, "a $map without an object"),
            (r#"{"$map":[["a",1]]}"#, "a $map without an object"),
            (r#"[["a",1]]"#, "an array"),
        ] {
            let e = err(&mut s, &place.replace('X', x));
            assert_eq!(name(&e), "RequestError");
            let message = text(e.at("message"));
            assert!(
                message.starts_with(&format!("{what} must be an object"))
                    && message.ends_with(&format!(", not {kind}")),
                "{place} {x}: {message}"
            );
            assert_eq!(s.live_handles(), handles, "{place} {x}");
        }
    }
    // The coefficients of a constraint are a dictionary or an array.
    let row = |x: &str| {
        format!(r#"{{"op":"linear_program","objective":[1],"constraints":[[{x},"<=",1]]}}"#)
    };
    ok(&mut s, &row(r#"{"0":1}"#));
    ok(&mut s, &row("{}"));
    let e = err(&mut s, &row(r#"{"$int":"3"}"#));
    assert_eq!(
        text(e.at("message")),
        "request.constraints[0][0] must be an array, not an integer"
    );
    // A tagged number where a string belongs is named as what it is, too.
    let e = err(&mut s, r#"{"op":"create","message":{"$int":"3"}}"#);
    assert_eq!(
        text(e.at("message")),
        "request.message must be a string, not an integer"
    );
}

#[test]
fn summaries_compute_the_digest_only_when_asked() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let core = core_graph(true, &DAG);
    let before = crate::api::digests_computed();
    // Opting out: no digest for a commit, an operator result, a time-travel lookup or a load.
    let child = ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{base},"digest":false,"edits":[{{"op":"add_edge","u":"a","v":"f","weight":1}}]}}"#
        ),
    );
    assert_eq!(child.at("digest"), &Json::Null);
    let empty = ok(
        &mut s,
        &format!(r#"{{"op":"commit","parent":{base},"edits":[],"digest":false}}"#),
    );
    assert_eq!(empty.at("digest"), &Json::Null);
    let ego = ok(
        &mut s,
        &format!(
            r#"{{"op":"run","snapshot":{base},"algorithm":"ego_graph","args":{{"n":"a"}},"digest":false}}"#
        ),
    );
    assert_eq!(ego.at("digest"), &Json::Null);
    let parent = ok(
        &mut s,
        &format!(
            r#"{{"op":"parent","snapshot":{},"digest":false}}"#,
            handle(&child)
        ),
    );
    assert_eq!(parent.at("digest"), &Json::Null);
    // An index follows the digest-free commit as usual.
    let index = ok(
        &mut s,
        &format!(r#"{{"op":"index","snapshot":{base},"kind":"shortest_paths","source":"a"}}"#),
    );
    let moved = ok(
        &mut s,
        &format!(
            r#"{{"op":"index_at","index":{},"snapshot":{}}}"#,
            int(index.at("index")),
            handle(&child)
        ),
    );
    assert_eq!(text(moved.at("mode")), "incremental");
    assert_eq!(
        crate::api::digests_computed(),
        before,
        "no digest was computed"
    );
    // Asked for later, the digest is the core's.
    let mut g = core.branch();
    g.add_edge("a", "f", 1).unwrap();
    let expected = g.commit("").content_digest_hex();
    let info = ok(
        &mut s,
        &format!(r#"{{"op":"info","snapshot":{}}}"#, handle(&child)),
    );
    assert_eq!(text(info.at("digest")), expected);
    assert_eq!(crate::api::digests_computed(), before + 1);
    // A commit without edits reports its parent's digest, which has the same content.
    let same = ok(&mut s, &format!(r#"{{"op":"commit","parent":{base}}}"#));
    assert_eq!(text(same.at("digest")), core.content_digest_hex());
    // `digest` is not a field of operations that return no snapshot.
    let e = err(
        &mut s,
        &format!(r#"{{"op":"info","snapshot":{base},"digest":false}}"#),
    );
    assert!(text(e.at("message")).contains("unknown field request.digest"));
    let e = err(
        &mut s,
        &format!(r#"{{"op":"commit","parent":{base},"digest":1}}"#),
    );
    assert_eq!(name(&e), "RequestError");
}

#[test]
fn query_syntax_errors_report_utf16_offsets() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    let query = "MATCH (n) WHERE n.name = '😀é' RETURN n +";
    let snapshot = core_graph(true, &DAG);
    let byte = match chronograph_core::query(&snapshot, query, &Default::default()) {
        Err(chronograph_core::Error::QuerySyntax { position, .. }) => position,
        other => panic!("expected a syntax error, got {other:?}"),
    };
    let request = format!(
        r#"{{"op":"query","snapshot":{h},"query":{}}}"#,
        Json::Str(query.into()).to_text()
    );
    let e = err(&mut s, &request);
    assert_eq!(name(&e), "QuerySyntaxError");
    let utf16 = query[..byte].encode_utf16().count();
    assert_eq!(int(e.at("position")) as usize, utf16);
    assert_ne!(
        utf16, byte,
        "the test query must contain non-ASCII text before the error"
    );
}

#[test]
fn explain_gives_the_plan_of_a_query() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    let snapshot = core_graph(true, &DAG);
    let query = "MATCH (a)-->(b) WHERE id(a) = $id RETURN b";
    let request = |rest: &str| {
        format!(
            r#"{{"op":"query_explain","snapshot":{h},"query":"{query}","params":{{"id":"a"}}{rest}}}"#
        )
    };
    let plan = ok(&mut s, &request(""));
    let params = [("id".to_owned(), "a".into())].into();
    let expected = chronograph_core::query::explain(&snapshot, query, &params).unwrap();
    assert_eq!(plan.at("text"), &Json::Str(expected.to_string()));
    let start = |plan: &Json| match plan.at("steps") {
        Json::Arr(steps) => match steps[0].at("steps") {
            Json::Arr(inner) => inner[0].to_text(),
            _ => panic!(),
        },
        _ => panic!(),
    };
    assert_eq!(
        start(&plan),
        r#"{"kind":"start","part":"(a)","binds":["a"],"access":"id","lookup":"id = \"a\"","estimate":1,"rows":null,"tried":null,"steps":[]}"#
    );
    assert_eq!(plan.at("rebuilds"), &Json::Arr(Vec::new()));
    let alike = format!(
        r#"{{"op":"query_explain","snapshot":{h},"query":"MATCH (a) RETURN COUNT {{ (b) WHERE b.k = a.k }}"}}"#
    );
    assert_eq!(
        ok(&mut s, &alike).at("rebuilds").to_text(),
        r#"["(b) in COUNT { (b) WHERE b.k = a.k }"]"#
    );
    let counted = start(&ok(&mut s, &request(r#","run":true"#)));
    assert!(counted.contains(r#""rows":1,"tried":1"#), "{counted}");
    let e = err(&mut s, &request(r#","run":true,"max_rows":0"#));
    assert_eq!(name(&e), "LimitExceededError");
    let merge = |run: bool| {
        format!(
            r#"{{"op":"query_explain","snapshot":{h},"query":"MERGE (n {{k: 1}})","run":{run}}}"#
        )
    };
    let plan = ok(&mut s, &merge(false)).to_text();
    assert!(plan.contains(r#""kind":"merge""#), "{plan}");
    assert_eq!(name(&err(&mut s, &merge(true))), "InvalidValueError");

    let data = "<http://ex/a> <http://ex/p> <http://ex/b> .";
    let h = handle(&ok(
        &mut s,
        &format!(r#"{{"op":"rdf_parse","data":"{data}","format":"nt"}}"#),
    ));
    let text = "SELECT ?o { ?s <http://ex/p>+ ?o }";
    let request =
        format!(r#"{{"op":"sparql_explain","snapshot":{h},"query":"{text}","run":true}}"#);
    let plan = ok(&mut s, &request);
    assert_eq!(plan.at("maintained"), &Json::Bool(false));
    let reason = "a repeated, optional or negated property path";
    assert_eq!(plan.at("reason"), &Json::Str(reason.into()));
    let e = err(&mut s, &request.replace("SELECT", "SELEKT"));
    assert_eq!(name(&e), "QuerySyntaxError");
}

#[test]
fn execute_commits_the_statement_on_a_branch() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let statement = "MATCH (a {name: $n}) CREATE (a)-[r:T {weight: 4}]->(x:New {k: [1, 2.5]}) \
                     RETURN id(x) AS x, weight(r) AS w";
    let request = format!(
        r#"{{"op":"execute","parent":{base},"message":"m","timestamp":7,"query":{},"params":{{"n":"A"}},
            "edits":[{{"op":"set_node_attr","id":"a","key":"name","value":"A"}}]}}"#,
        Json::Str(statement.into()).to_text()
    );
    let r = ok(&mut s, &request);
    assert_eq!(r.at("columns").to_text(), r#"["x","w"]"#);
    assert_eq!(r.at("rows").to_text(), r#"[["6",4]]"#);
    assert_eq!(
        r.at("counters").to_text(),
        r#"{"nodes_created":1,"nodes_deleted":0,"edges_created":1,"edges_deleted":0,"properties_set":2,"labels_added":1,"labels_removed":0}"#
    );
    assert_eq!((text(r.at("message")), int(r.at("timestamp"))), ("m", 7));
    // The same edit and statement with the core library give the same content.
    let mut g = core_graph(true, &DAG).branch();
    g.set_node_attr("a", "name", Value::Str("A".into()))
        .unwrap();
    let params = [("n".to_string(), Value::Str("A".into()))].into();
    let expected = chronograph_core::execute(&mut g, statement, &params).unwrap();
    assert_eq!(expected.rows, [[Value::Str("6".into()), Value::Int(4)]]);
    assert_eq!(text(r.at("digest")), g.commit("m").content_digest_hex());
    let parent = ok(
        &mut s,
        &format!(r#"{{"op":"parent","snapshot":{}}}"#, handle(&r)),
    );
    assert_eq!(
        text(parent.at("digest")),
        text(ok(&mut s, &format!(r#"{{"op":"info","snapshot":{base}}}"#)).at("digest"))
    );
    // A statement that changes nothing commits the parent's content, and `digest: false` works.
    let same = ok(
        &mut s,
        &format!(r#"{{"op":"execute","parent":{base},"query":"MATCH (n) RETURN count(*) AS c"}}"#),
    );
    assert_eq!(same.at("rows").to_text(), "[[6]]");
    assert_eq!(text(same.at("digest")), text(parent.at("digest")));
    let quiet = ok(
        &mut s,
        &format!(r#"{{"op":"execute","parent":{base},"query":"CREATE ()","digest":false}}"#),
    );
    assert_eq!(
        (quiet.at("digest"), int(quiet.at("nodes"))),
        (&Json::Null, 7)
    );
}

/// In the rows, a node is a text like any other and a relationship a list.
#[test]
fn results_say_which_columns_hold_nodes_or_relationships() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    let statement = "MATCH (a)-[r]->() RETURN id(a) AS a, 'b' AS b, collect(r) AS r";
    for (op, version) in [("query", "snapshot"), ("execute", "parent")] {
        let request = format!(r#"{{"op":"{op}","{version}":{h},"query":"{statement}"}}"#);
        let r = ok(&mut s, &request);
        assert_eq!(r.at("columns").to_text(), r#"["a","b","r"]"#);
        assert_eq!(
            r.at("kinds").to_text(),
            r#"["node",null,"relationship"]"#,
            "{op}"
        );
    }
    let request = format!(r#"{{"op":"execute","parent":{h},"query":"CREATE ()"}}"#);
    assert_eq!(ok(&mut s, &request).at("kinds").to_text(), "[]");
}

#[test]
fn failed_statements_register_nothing() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let live = s.live_handles();
    let cases = [
        ("MATCH (n) WHERE id(n) = 'a' DELETE n", "InvalidValueError"),
        (
            "MATCH (a), (b) WHERE id(a) = 'a' AND id(b) = 'b' CREATE (a)-[:T]->(b)",
            "EdgeExistsError",
        ),
        (
            "CREATE (x:T) WITH x MATCH (n) SET n.v = 1 / 0",
            "InvalidValueError",
        ),
        ("MATCH (n) RETURN n", "RequestError"),
    ];
    for (statement, error) in cases {
        let extra = if error == "RequestError" {
            r#","edits":[{"op":"add_node","id":"zz"}],"snapshot":1"#
        } else {
            ""
        };
        let request = format!(
            r#"{{"op":"execute","parent":{base},"query":{}{extra}}}"#,
            Json::Str(statement.into()).to_text()
        );
        let e = err(&mut s, &request);
        assert_eq!(name(&e), error, "{statement}");
        assert_eq!(s.live_handles(), live, "{statement}");
    }
    let statement = "CREATE (x {name: '😀é'}) SET x.y = ";
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"execute","parent":{base},"query":{}}}"#,
            Json::Str(statement.into()).to_text()
        ),
    );
    assert_eq!(name(&e), "QuerySyntaxError");
    assert_eq!(
        int(e.at("position")) as usize,
        statement.encode_utf16().count()
    );
    let e = err(
        &mut s,
        &format!(r#"{{"op":"query","snapshot":{base},"query":"CREATE (x)"}}"#),
    );
    assert!(text(e.at("message")).contains("execute"), "{}", e.to_text());
    assert_eq!(s.live_handles(), live);
}

#[test]
fn bytes_round_trip_and_corruption_is_detected() {
    let mut s = Session::new();
    let h = create(&mut s, false, &EDGES);
    let data = ok(&mut s, &format!(r#"{{"op":"to_bytes","snapshot":{h}}}"#));
    let encoded = text(data.at("data")).to_string();
    let loaded = ok(
        &mut s,
        &format!(r#"{{"op":"from_bytes","data":"{encoded}"}}"#),
    );
    let original = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{h}}}"#));
    assert_eq!(loaded.at("digest"), original.at("digest"));
    let mut corrupt = encoded.into_bytes();
    let middle = corrupt.len() / 2;
    corrupt[middle] = if corrupt[middle] == b'A' { b'B' } else { b'A' };
    let corrupt = String::from_utf8(corrupt).unwrap();
    let e = err(
        &mut s,
        &format!(r#"{{"op":"from_bytes","data":"{corrupt}"}}"#),
    );
    assert_eq!(name(&e), "SnapshotFormatError");
    let e = err(&mut s, r#"{"op":"from_bytes","data":"not base64"}"#);
    assert_eq!(name(&e), "RequestError");
}

#[test]
fn multigraphs_keep_parallel_edges() {
    let mut s = Session::new();
    let h = handle(&ok(
        &mut s,
        r#"{"op":"create","multigraph":true,"edits":[
            {"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_parallel_edge","u":"a","v":"b","key":"bus","weight":7,"attrs":{"line":"9"}},
            {"op":"add_parallel_edge","u":"a","v":"b","key":"train","weight":3}]}"#,
    ));
    let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#));
    assert_eq!(content.at("multigraph"), &Json::Bool(true));
    let parallel = content.at("parallel").to_text();
    assert!(
        parallel.contains(r#""key":"bus","weight":7,"attrs":{"line":"9"}"#),
        "{parallel}"
    );
    assert_eq!(
        ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"shortest_path_length","args":{{"source":"a","target":"b"}}}}"#
            )
        ),
        Json::Int(3),
        "the projected edge has the cheapest parallel weight"
    );
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{h},"edits":[{{"op":"set_weight","u":"a","v":"b","weight":1}}]}}"#
        ),
    );
    assert_eq!(name(&e), "GraphKindError");
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{h},"edits":[{{"op":"remove_parallel_edge","u":"a","v":"b","key":"car"}}]}}"#
        ),
    );
    assert_eq!(name(&e), "ParallelEdgeNotFoundError");
    assert_eq!(text(e.at("key")), "car");
    let later = handle(&ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{h},"edits":[
                {{"op":"set_parallel_edge","u":"a","v":"b","key":"bus","weight":5,"attrs":{{"delay":2.0}}}},
                {{"op":"remove_parallel_edge","u":"a","v":"b","key":"train"}}]}}"#
        ),
    ));
    let states = |s: &mut Session, key: &str, more: &str| {
        let request = format!(
            r#"{{"op":"parallel_edge_history","snapshot":{later},"u":"a","v":"b","key":"{key}"{more}}}"#
        );
        let Json::Arr(changes) = ok(s, &request) else {
            panic!("an array");
        };
        let of = |c: &Json| (c.at("before").to_text(), c.at("after").to_text());
        changes.iter().map(of).collect::<Vec<_>>()
    };
    let first = r#"{"weight":7,"attrs":{"line":"9"}}"#.to_string();
    let second = |x: &str| format!(r#"{{"weight":5,"attrs":{{"delay":{x}}}}}"#);
    for (more, x) in [
        ("", "2.0"),
        (r#","typed":true"#, r#"{"$float":"0x4000000000000000"}"#),
    ] {
        assert_eq!(
            states(&mut s, "bus", more),
            [("null".into(), first.clone()), (first.clone(), second(x))]
        );
    }
    let train = r#"{"weight":3,"attrs":{}}"#.to_string();
    assert_eq!(
        states(&mut s, "train", ""),
        [("null".into(), train.clone()), (train, "null".into())]
    );
    assert_eq!(states(&mut s, "car", ""), []);
}

#[test]
fn a_change_of_a_parallel_edge_keeps_what_it_does_not_name() {
    let mut s = Session::new();
    ok(
        &mut s,
        r#"{"op":"create","multigraph":true,"edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_parallel_edge","u":"a","v":"b","key":"bus","weight":7,"attrs":{"line":"9","x":{"$float":"-inf"}}},
            {"op":"add_parallel_edge","u":"a","v":"b","key":"train","weight":3}]}"#,
    );
    let request = |key: &str, change: &str| {
        format!(
            r#"{{"op":"commit","parent":1,"edits":[{{"op":"set_parallel_edge","u":"a","v":"b","key":"{key}"{change}}}]}}"#
        )
    };
    let was = r#"{"line":"9","x":{"$float":"-inf"}}"#;
    for (change, weight, attrs) in [
        (r#","weight":5"#, 5, was),
        (r#","weight":5,"attrs":null"#, 5, was),
        (r#","attrs":{"line":"10"}"#, 7, r#"{"line":"10"}"#),
        (r#","weight":5,"attrs":{}"#, 5, "{}"),
        ("", 7, was),
    ] {
        let h = handle(&ok(&mut s, &request("bus", change)));
        let content = ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#));
        assert_eq!(
            content.at("parallel").to_text(),
            format!(
                r#"[{{"u":"a","v":"b","key":"bus","weight":{weight},"attrs":{attrs}}},{{"u":"a","v":"b","key":"train","weight":3,"attrs":{{}}}}]"#
            ),
            "{change}"
        );
    }
    for change in ["", r#","weight":5"#, r#","weight":5,"attrs":{}"#] {
        let e = err(&mut s, &request("car", change));
        assert_eq!(name(&e), "ParallelEdgeNotFoundError", "{change}");
    }
}

#[test]
fn attributes_have_histories() {
    let mut s = Session::new();
    let first = handle(&ok(
        &mut s,
        r#"{"op":"create","edits":[
            {"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_edge","u":"a","v":"b","weight":1},
            {"op":"set_node_attr","id":"a","key":"level","value":1},
            {"op":"set_edge_attr","u":"a","v":"b","key":"rate","value":0.5}]}"#,
    ));
    let last = handle(&ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{first},"edits":[
                {{"op":"set_node_attr","id":"a","key":"level","value":2.0}},
                {{"op":"remove_edge","u":"a","v":"b"}}]}}"#
        ),
    ));
    let mut states = |request: &str| {
        let request = format!(r#"{{"snapshot":{last},{request}}}"#);
        let Json::Arr(changes) = ok(&mut s, &request) else {
            panic!("an array");
        };
        let of = |c: &Json| {
            format!(
                "{} -> {}",
                c.at("before").to_text(),
                c.at("after").to_text()
            )
        };
        changes.iter().map(of).collect::<Vec<_>>()
    };
    let level = r#""op":"node_attr_history","id":"a","key":"level""#;
    assert_eq!(states(level), ["null -> 1", "1 -> 2.0"]);
    let typed = r#"1 -> {"$float":"0x4000000000000000"}"#;
    assert_eq!(states(&format!(r#"{level},"typed":true"#))[1], typed);
    let rate = r#""op":"edge_attr_history","u":"a","v":"b","key":"rate""#;
    assert_eq!(states(rate), ["null -> 0.5", "0.5 -> null"]);
    assert_eq!(states(&rate.replace("rate", "none")).len(), 0);
}

#[test]
fn runs_of_parallel_edges_apply_like_single_edits() {
    let mut s = Session::new();
    let nodes = r#"{"op":"add_node","id":"a"},{"op":"add_node","id":"b"}"#;
    let edge = |u: &str, v: &str, key: &str, weight: u32| {
        format!(r#"{{"op":"add_parallel_edge","u":"{u}","v":"{v}"{key},"weight":{weight}}}"#)
    };
    let run = [
        edge("a", "b", "", 9),
        edge("b", "a", r#","key":"1""#, 4),
        edge("a", "b", "", 6),
    ];
    // The run in one piece, and the same edits with an unrelated one between them.
    let apart = r#",{"op":"set_node_attr","id":"a","key":"k","value":1},"#;
    let mut contents = Vec::new();
    for between in [",", apart] {
        let h = handle(&ok(
            &mut s,
            &format!(
                r#"{{"op":"create","multigraph":true,"directed":false,"edits":[{nodes}{apart}{}]}}"#,
                run.join(between)
            ),
        ));
        contents.push(ok(&mut s, &format!(r#"{{"op":"content","snapshot":{h}}}"#)));
    }
    assert_eq!(contents[0], contents[1]);
    let parallel = contents[0].at("parallel").to_text();
    for expected in [
        r#""key":"0","weight":9"#,
        r#""key":"1","weight":4"#,
        r#""key":"2","weight":6"#,
    ] {
        assert!(parallel.contains(expected), "{parallel}");
    }
    // An invalid edit of a run is named by its index in the whole list.
    let taken = edge("a", "b", r#","key":"1""#, 1);
    let unknown = r#"{"op":"add_parallel_edge","u":"a","v":"b","weight":1,"wieght":2}"#;
    for (bad, expected) in [
        (taken.as_str(), "ParallelEdgeExistsError"),
        (unknown, "RequestError"),
    ] {
        let edits = [nodes, &run[0], &run[1], bad, &run[2]].join(",");
        let e = err(
            &mut s,
            &format!(r#"{{"op":"create","multigraph":true,"directed":false,"edits":[{edits}]}}"#),
        );
        assert_eq!((name(&e), int(e.at("index"))), (expected, 4));
    }
}

#[test]
fn history_rewrites_work_through_the_protocol() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let commit = |s: &mut Session, parent: i128, edits: &str, message: &str| {
        handle(&ok(
            s,
            &format!(
                r#"{{"op":"commit","parent":{parent},"message":"{message}","edits":{edits}}}"#
            ),
        ))
    };
    let fix = commit(
        &mut s,
        base,
        r#"[{"op":"add_edge","u":"f","v":"a","weight":9}]"#,
        "fix",
    );
    let feature = commit(&mut s, base, r#"[{"op":"add_node","id":"g"}]"#, "feature");
    let moved = ok(
        &mut s,
        &format!(r#"{{"op":"rebase","snapshot":{feature},"onto":{fix}}}"#),
    );
    assert_eq!(text(moved.at("message")), "feature");
    assert_eq!(int(moved.at("nodes")), 7);
    assert_eq!(int(moved.at("edges")), 7);
    let fix_version = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{fix}}}"#));
    let reverted = ok(
        &mut s,
        &format!(
            r#"{{"op":"revert","snapshot":{},"version":{}}}"#,
            handle(&moved),
            fix_version.at("version").to_text()
        ),
    );
    assert_eq!(int(reverted.at("edges")), 6);
    assert_eq!(int(reverted.at("nodes")), 7);
    // A commit that came in through a merge is reverted like an ancestor; one the snapshot does
    // not contain is refused.
    let merged = handle(&ok(
        &mut s,
        &format!(r#"{{"op":"merge","ours":{fix},"theirs":{feature}}}"#),
    ));
    let version_of = |s: &mut Session, h: i128| {
        ok(s, &format!(r#"{{"op":"info","snapshot":{h}}}"#))
            .at("version")
            .to_text()
    };
    let feature_version = version_of(&mut s, feature);
    let undone = ok(
        &mut s,
        &format!(r#"{{"op":"revert","snapshot":{merged},"version":{feature_version}}}"#),
    );
    assert_eq!((int(undone.at("nodes")), int(undone.at("edges"))), (6, 7));
    let moved_version = version_of(&mut s, handle(&moved));
    let e = err(
        &mut s,
        &format!(r#"{{"op":"revert","snapshot":{merged},"version":{moved_version}}}"#),
    );
    assert_eq!(name(&e), "LineageError");
    assert!(
        text(e.at("message")).contains("is neither an ancestor of version"),
        "{}",
        e.to_text()
    );
    let patch = ok(
        &mut s,
        &format!(r#"{{"op":"diff","old":{base},"new":{feature}}}"#),
    );
    let applied = ok(
        &mut s,
        &format!(
            r#"{{"op":"apply_diff","snapshot":{fix},"diff":{},"message":"cherry-pick"}}"#,
            patch.to_text()
        ),
    );
    assert_eq!(int(applied.at("nodes")), 7);
    let base_version = ok(&mut s, &format!(r#"{{"op":"info","snapshot":{base}}}"#))
        .at("version")
        .to_text();
    let amended = ok(
        &mut s,
        &format!(
            r#"{{"op":"amend","snapshot":{feature},"version":{base_version},"diff":{{"added_nodes":["z"]}}}}"#
        ),
    );
    assert_eq!(int(amended.at("nodes")), 8);
}

/// One side takes the last triple of `y` and one of the last two of `x`, the other side the other one of
/// `x`, and it says something new about `y`. Only triples can conflict in RDF, and none does here.
#[test]
fn nodes_follow_from_triples_in_every_operation_that_applies_changes() {
    let mut s = Session::new();
    let commit = |s: &mut Session, on: Option<i128>, data: &str| {
        let op = match on {
            Some(parent) => format!(r#""op":"rdf_commit","parent":{parent}"#),
            None => r#""op":"rdf_parse""#.to_string(),
        };
        let data = Json::Str(data.into()).to_text();
        let made = ok(s, &format!(r#"{{{op},"data":{data},"format":"nt"}}"#));
        (handle(&made), made.at("version").to_text())
    };
    let [start, ours, theirs] = [
        "<urn:x> <urn:p> \"a\" .\n<urn:x> <urn:p> \"b\" .\n<urn:y> <urn:p> \"c\" .\n",
        "<urn:x> <urn:p> \"b\" .\n",
        "<urn:x> <urn:p> \"a\" .\n<urn:y> <urn:p> \"c\" .\n<urn:y> <urn:q> \"d\" .\n",
    ];
    let (base, version) = commit(&mut s, None, start);
    let (a, _) = commit(&mut s, Some(base), ours);
    let (b, _) = commit(&mut s, Some(base), theirs);
    let diff = |s: &mut Session, old: i128, new: i128| {
        ok(s, &format!(r#"{{"op":"diff","old":{old},"new":{new}}}"#))
    };
    let [correction, change] = [a, b].map(|v| diff(&mut s, base, v).to_text());
    // The change from `theirs` to the common version, undone in `ours`.
    let (undone, _) = commit(&mut s, None, theirs);
    let (undone, undo) = commit(&mut s, Some(undone), start);
    let (undone, _) = commit(&mut s, Some(undone), ours);

    for op in [
        format!(r#""op":"merge","ours":{a},"theirs":{b}"#),
        format!(r#""op":"merge","ours":{b},"theirs":{a}"#),
        format!(r#""op":"apply_diff","snapshot":{a},"diff":{change}"#),
        format!(r#""op":"rebase","snapshot":{b},"onto":{a}"#),
        format!(r#""op":"amend","snapshot":{b},"version":{version},"diff":{correction}"#),
        format!(r#""op":"revert","snapshot":{undone},"version":{undo}"#),
    ] {
        let live = s.live_handles();
        let without = err(&mut s, &format!("{{{op}}}"));
        assert!(
            name(&without).ends_with("ConflictError"),
            "{op}: {without:?}"
        );
        let wrong = err(&mut s, &format!(r#"{{{op},"implied_nodes":1}}"#));
        assert_eq!(name(&wrong), "RequestError");
        assert_eq!(s.live_handles(), live);
        let made = handle(&ok(&mut s, &format!(r#"{{{op},"implied_nodes":true}}"#)));
        let text = format!(r#"{{"op":"rdf_serialize","snapshot":{made},"format":"nt"}}"#);
        let left = ok(&mut s, &text).at("data").clone();
        assert_eq!(left, Json::Str("<urn:y> <urn:q> \"d\" .\n".into()), "{op}");
    }
    let on = format!(r#""ours":{a},"theirs":{b},"implied_nodes":true"#);
    let merged = ok(&mut s, &format!(r#"{{"op":"merge",{on}}}"#));
    assert_eq!(text(merged.at("message")), "");
    let merged = handle(&merged);
    let changes = ok(&mut s, &format!(r#"{{"op":"merge_changes",{on}}}"#));
    assert_eq!(changes, diff(&mut s, a, merged));
}

#[test]
fn malformed_requests_are_rejected_without_side_effects() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    for (request, expected) in [
        ("", "RequestError"),
        ("[]", "RequestError"),
        (r#"{"op":"nope"}"#, "RequestError"),
        (r#"{"op":"info"}"#, "HandleError"),
        (r#"{"op":"info","snapshot":999}"#, "HandleError"),
        (r#"{"op":"info","snapshot":"1"}"#, "HandleError"),
        (r#"{"op":"create","directed":1}"#, "RequestError"),
        (r#"{"op":"create","colour":"red"}"#, "RequestError"),
        (
            r#"{"op":"create","edits":[{"op":"add_node","id":"a","weight":1}]}"#,
            "RequestError",
        ),
        (
            r#"{"op":"create","edits":[{"op":"paint"}]}"#,
            "RequestError",
        ),
        (r#"{"op":"create","edits":{}}"#, "RequestError"),
        (
            r#"{"op":"create","edits":[{"op":"add_node","id":""}]}"#,
            "InvalidNodeIdError",
        ),
        (
            r#"{"op":"index","snapshot":1,"kind":"pagerank","policy":"dynamic"}"#,
            "RequestError",
        ),
        (
            r#"{"op":"ancestor","snapshot":1,"version":"x"}"#,
            "InvalidValueError",
        ),
    ] {
        let before = s.live_handles();
        let e = err(&mut s, request);
        assert_eq!(name(&e), expected, "{request}: {}", e.to_text());
        assert_eq!(s.live_handles(), before, "{request}");
    }
    let e = err(
        &mut s,
        &format!(r#"{{"op":"run","snapshot":{h},"algorithm":"pagerank","args":{{"dampng":0.5}}}}"#),
    );
    assert!(text(e.at("message")).contains("dampng"));
    // The first unknown field is named wherever the known ones are, in objects of any size.
    for (before, after) in [(0, 1), (1, 0), (200, 0), (3, 300)] {
        let fields = |from: usize, n: usize| -> String {
            (from..from + n).map(|i| format!(r#""x{i}":1,"#)).collect()
        };
        let request = format!(
            r#"{{{}"op":"info","snapshot":{h},{}"message":null}}"#,
            fields(0, before),
            fields(before, after)
        );
        let e = err(&mut s, &request);
        assert_eq!(text(e.at("message")), "unknown field request.x0");
    }
    // Every truncation of a valid request is answered with a well-formed error.
    let request = format!(
        r#"{{"op":"commit","parent":{h},"message":"é😀","edits":[{{"op":"add_node","id":"\u00e9"}}]}}"#
    );
    for (cut, _) in request.char_indices().skip(1) {
        let reply = parse(&s.handle(&request[..cut])).unwrap();
        assert!(reply.get("error").is_some(), "{}", &request[..cut]);
    }
}

/// `j` with the lineage numbers of its version IDs replaced by the order in which they appear:
/// the tests of this process share the counter of lineages.
fn without_lineages(j: &Json, seen: &mut Vec<String>) -> Json {
    match j {
        Json::Arr(items) => Json::Arr(items.iter().map(|x| without_lineages(x, seen)).collect()),
        Json::Obj(entries) => Json::Obj(
            entries
                .iter()
                .map(|(k, v)| {
                    let v = match (k.as_str(), v) {
                        ("version" | "parent", Json::Str(id)) => {
                            let (lineage, number) = id.split_once(':').unwrap();
                            if !seen.iter().any(|l| l == lineage) {
                                seen.push(lineage.into());
                            }
                            let i = seen.iter().position(|l| l == lineage).unwrap();
                            Json::Str(format!("{i}:{number}"))
                        }
                        _ => without_lineages(v, seen),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A request that fails with an error of this class, given the replies before it.
type Rejected<'a> = (&'a dyn Fn(&[Json]) -> String, &'a str);

/// Sends `setup`, `rejected` in each of its forms, which must all fail, and `later`, and requires
/// the replies to `later` that a session gives which never got a rejected request.
fn assert_no_trace(setup: &[String], rejected: &[Rejected<'_>], later: &[String]) {
    let replies = |wrong: Option<&Rejected<'_>>| -> Vec<Json> {
        let mut s = Session::new();
        let mut all: Vec<Json> = setup.iter().map(|r| ok(&mut s, r)).collect();
        if let Some((request, class)) = wrong {
            let (request, handles) = (request(&all), s.live_handles());
            for _ in 0..2 {
                let e = err(&mut s, &request);
                assert_eq!(name(&e), *class, "{}", e.to_text());
            }
            assert_eq!(s.live_handles(), handles);
        }
        all.extend(later.iter().map(|r| ok(&mut s, r)));
        let mut seen = Vec::new();
        all.iter().map(|r| without_lineages(r, &mut seen)).collect()
    };
    let expected = replies(None);
    for wrong in rejected {
        for (i, (got, want)) in replies(Some(wrong)).iter().zip(&expected).enumerate() {
            assert_eq!(got.to_text(), want.to_text(), "{} reply {i}", wrong.1);
        }
    }
}

#[test]
fn rejected_requests_leave_no_trace() {
    // A ring whose reconnection search is just above the floor of the work budget, and enough
    // new IDs to raise the budget above it if they stayed interned.
    let n = 600;
    let ring: Vec<String> = (0..n)
        .map(|i| format!(r#"{{"op":"add_node","id":"{i}"}}"#))
        .chain((0..n).map(|i| {
            format!(
                r#"{{"op":"add_edge","u":"{i}","v":"{}","weight":1}}"#,
                (i + 1) % n
            )
        }))
        .collect();
    let more: Vec<String> = (0..4_000)
        .map(|i| format!(r#"{{"op":"add_node","id":"x{i}"}}"#))
        .collect();
    let more = more.join(",");
    let list: Vec<String> = (0..4_000).map(|i| format!(r#""x{i}""#)).collect();
    let list = list.join(",");
    let request = |text: &str| text.replace("MORE", &more).replace("LIST", &list);
    let fixed = |text: &'static str| {
        let text = request(text);
        move |_: &[Json]| text.clone()
    };
    let setup = [
        format!(
            r#"{{"op":"create","directed":false,"timestamp":5,"edits":[{}]}}"#,
            ring.join(",")
        ),
        r#"{"op":"index","snapshot":1,"kind":"components","policy":"dynamic"}"#.into(),
        r#"{"op":"index","snapshot":1,"kind":"shortest_paths","source":"0","policy":"dynamic"}"#
            .into(),
        r#"{"op":"commit","parent":1,"edits":[{"op":"set_weight","u":"5","v":"6","weight":9}]}"#
            .into(),
    ];
    let later: Vec<String> = [
        r#"{"op":"commit","parent":1,"edits":[{"op":"add_node","id":"new"},{"op":"remove_edge","u":"0","v":"1"}]}"#,
        r#"{"op":"index_at","index":2,"snapshot":5}"#,
        r#"{"op":"index_at","index":3,"snapshot":5}"#,
        r#"{"op":"advance","parent":5,"indexes":[6,7],"watch":["2"],"commits":[
            {"edits":[{"op":"add_node","id":"z"},{"op":"add_node","id":"y"},{"op":"add_edge","u":"y","v":"z","weight":2}]},
            {"edits":[{"op":"remove_edge","u":"300","v":"301"},{"op":"add_edge","u":"0","v":"z","weight":1}]}]}"#,
        r#"{"op":"create"}"#,
        r#"{"op":"history","snapshot":8}"#,
        r#"{"op":"handles"}"#,
    ]
    .map(String::from)
    .to_vec();
    let typo = fixed(r#"{"op":"commit","parent":1,"edits":[MORE],"messsage":"typo"}"#);
    let digest = fixed(r#"{"op":"commit","parent":1,"edits":[MORE],"digest":"no"}"#);
    let late = fixed(
        r#"{"op":"commit","parent":4,"edits":[MORE,{"op":"add_edge","u":"x0","v":"missing","weight":1}]}"#,
    );
    let earlier = fixed(r#"{"op":"commit","parent":1,"edits":[MORE],"timestamp":4}"#);
    let entry = fixed(
        r#"{"op":"advance","parent":1,"indexes":[2,3],"commits":[{"edits":[MORE]},{"edits":[{"op":"add_node","id":"0"}]}]}"#,
    );
    let index = fixed(
        r#"{"op":"advance","parent":1,"indexes":[3],"commits":[{"edits":[MORE]},{"edits":[{"op":"remove_node","id":"0"}]}]}"#,
    );
    let advance = fixed(r#"{"op":"advance","parent":1,"commits":[{"edits":[MORE]}],"wtach":[]}"#);
    let execute = fixed(
        r#"{"op":"execute","parent":1,"edits":[MORE],"query":"CREATE (n) RETURN id(n)","mesage":""}"#,
    );
    let statement = fixed(r#"{"op":"execute","parent":1,"edits":[MORE],"query":"RETURN 1 / 0"}"#);
    let diff = fixed(
        r#"{"op":"apply_diff","snapshot":1,"diff":{"added_nodes":[LIST]},"messages":"typo"}"#,
    );
    let cut = fixed(r#"{"op":"without_history","snapshot":1,"message":"x"}"#);
    let merge = fixed(r#"{"op":"merge","ours":1,"theirs":4,"mesage":"x"}"#);
    let amend = |replies: &[Json]| {
        request(&format!(
            r#"{{"op":"amend","snapshot":4,"version":{},"diff":{{"added_nodes":[LIST],"weight_changes":[["5","6",1,3]]}}}}"#,
            replies[0].at("version").to_text()
        ))
    };
    let create = fixed(r#"{"op":"create","edits":[MORE,{"op":"remove_node","id":"y"}]}"#);
    let operator = fixed(r#"{"op":"run","snapshot":1,"algorithm":"complement","digests":true}"#);
    assert_no_trace(
        &setup,
        &[
            (&typo, "RequestError"),
            (&digest, "RequestError"),
            (&late, "NodeNotFoundError"),
            (&earlier, "TimeOrderError"),
            (&entry, "NodeExistsError"),
            (&index, "SourceMissingError"),
            (&advance, "RequestError"),
            (&execute, "RequestError"),
            (&statement, "InvalidValueError"),
            (&diff, "RequestError"),
            (&cut, "RequestError"),
            (&merge, "RequestError"),
            (&amend, "ReplayConflictError"),
            (&create, "NodeNotFoundError"),
            (&operator, "RequestError"),
        ],
        &later,
    );
}

/// The number of the lineage that `request` starts.
fn next_lineage(s: &mut Session, request: &str) -> u64 {
    let summary = ok(s, request);
    let version = summary.at("version").to_text();
    let (lineage, _) = version.trim_matches('"').split_once(':').unwrap();
    lineage.parse().unwrap()
}

#[test]
fn answered_requests_that_leave_no_handle_leave_no_trace() {
    let setup = [
        r#"{"op":"create","directed":false,"edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},{"op":"add_node","id":"c"},{"op":"add_edge","u":"a","v":"b","weight":1},{"op":"add_edge","u":"b","v":"c","weight":1}]}"#,
        r#"{"op":"rdf_parse","data":"<http://ex/a> <http://ex/p> 'x' .","format":"turtle"}"#,
    ];
    let later = [
        r#"{"op":"commit","parent":1,"edits":[{"op":"add_node","id":"d"}]}"#,
        r#"{"op":"rdf_commit","parent":2,"data":"<http://ex/b> <http://ex/p> 'y' .","format":"turtle"}"#,
        r#"{"op":"create"}"#,
        r#"{"op":"history","snapshot":3}"#,
        r#"{"op":"handles"}"#,
    ];
    let replies = |between: Option<&str>| -> Vec<String> {
        let mut s = Session::new();
        let mut all: Vec<Json> = setup.iter().map(|r| ok(&mut s, r)).collect();
        if let Some(request) = between {
            ok(&mut s, request);
        }
        all.extend(later.iter().map(|r| ok(&mut s, r)));
        let mut seen = Vec::new();
        all.iter()
            .map(|r| without_lineages(r, &mut seen).to_text())
            .collect()
    };
    let expected = replies(None);
    for request in [
        // It takes copies of the graph apart, which are lineages of their own.
        r#"{"op":"run","snapshot":1,"algorithm":"girvan_newman"}"#,
        r#"{"op":"query","snapshot":1,"query":"MATCH (n) RETURN id(n) + ' is new' AS text"}"#,
    ] {
        assert_eq!(replies(Some(request)), expected, "{request}");
        // The counter of lineages belongs to the process, whose other tests use it at the same time.
        // They can only make the distance longer, so it is enough that it is 1 once.
        let mut s = Session::new();
        for r in setup {
            ok(&mut s, r);
        }
        let follows = (0..10_000).any(|_| {
            let before = next_lineage(&mut s, r#"{"op":"create"}"#);
            ok(&mut s, request);
            next_lineage(&mut s, r#"{"op":"create"}"#) == before + 1
        });
        assert!(follows, "{request} uses up version IDs");
    }
}

#[test]
fn rejected_rdf_and_ontology_requests_leave_no_trace() {
    let n = 600;
    let node = |i: usize| format!("<http://ex/{i}>");
    let link = |i: usize, j: usize| format!("{} <http://ex/p> {} .", node(i), node(j));
    let ring: Vec<String> = (0..n).map(|i| link(i, (i + 1) % n)).collect();
    let more: Vec<String> = (n..n + 4_000).map(|i| link(i, 0)).collect();
    let (ring, more) = (ring.join("\\n"), more.join(" "));
    let setup = [
        format!(r#"{{"op":"rdf_parse","data":"{ring}","format":"nt"}}"#),
        r#"{"op":"index","snapshot":1,"kind":"components","weak":true,"policy":"dynamic"}"#.into(),
    ];
    let later: Vec<String> = [
        r#"{"op":"sparql_update","parent":1,"update":"DELETE DATA { <http://ex/0> <http://ex/p> <http://ex/1> } ; INSERT DATA { <http://ex/a> <http://ex/p> <http://ex/a> }"}"#,
        r#"{"op":"index_at","index":2,"snapshot":3}"#,
        r#"{"op":"rdf_parse","data":"","format":"nt"}"#,
    ]
    .map(String::from)
    .to_vec();
    let failing_step = |_: &[Json]| {
        format!(
            r#"{{"op":"sparql_update","parent":1,"update":"INSERT DATA {{ {more} }} ; DROP GRAPH <http://ex/none>"}}"#
        )
    };
    let update = |_: &[Json]| {
        format!(
            r#"{{"op":"sparql_update","parent":1,"update":"INSERT DATA {{ {more} }}","mesage":""}}"#
        )
    };
    let commit = |_: &[Json]| {
        format!(r#"{{"op":"rdf_commit","parent":1,"data":"{more}","format":"turtle","bas":""}}"#)
    };
    let parse =
        |_: &[Json]| format!(r#"{{"op":"rdf_parse","data":"{more}","format":"turtle","bas":""}}"#);
    assert_no_trace(
        &setup,
        &[
            (&failing_step, "InvalidValueError"),
            (&update, "RequestError"),
            (&commit, "RequestError"),
            (&parse, "RequestError"),
        ],
        &later,
    );
    // The reasoner's index is all that `ontology_materialize` names of the lineage it extends.
    let doc = "PREFIX : <http://ex/>\\nPREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\\n\
               :Cat rdfs:subClassOf :Animal .\\n:tom a :Cat .";
    let setup = [
        format!(r#"{{"op":"rdf_parse","data":"{doc}","format":"turtle"}}"#),
        r#"{"op":"index","snapshot":1,"kind":"reasoner","policy":"dynamic"}"#.into(),
    ];
    let materialize =
        |_: &[Json]| r#"{"op":"ontology_materialize","index":2,"mesage":"typo"}"#.to_string();
    let later = [
        r#"{"op":"commit","parent":1,"edits":[{"op":"add_node","id":"http://ex/z"}]}"#.to_string(),
        r#"{"op":"ontology_materialize","index":2}"#.to_string(),
    ];
    assert_no_trace(&setup, &[(&materialize, "RequestError")], &later);
}

#[test]
fn isomorphic_other_is_a_snapshot_handle() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    for bad in [
        "",
        r#""1""#,
        "-1",
        "1.5",
        r#"{"$int":"18446744073709551616"}"#,
        "999",
    ] {
        let field = |key: &str| {
            if bad.is_empty() {
                String::new()
            } else {
                format!(r#","{key}":{bad}"#)
            }
        };
        let info = err(&mut s, &format!(r#"{{"op":"info"{}}}"#, field("snapshot")));
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"is_isomorphic","args":{{"weighted":false{}}}}}"#,
                field("other")
            ),
        );
        assert_eq!(name(&e), "HandleError", "{bad}");
        assert_eq!(e.at("kind"), info.at("kind"));
        assert_eq!(
            text(e.at("message")),
            text(info.at("message")).replace("request.snapshot", "request.args.other")
        );
    }
}

#[test]
fn releasing_handles_frees_them() {
    let mut s = Session::new();
    let h = create(&mut s, true, &DAG);
    let i = int(ok(
        &mut s,
        &format!(r#"{{"op":"index","snapshot":{h},"kind":"components","weak":true}}"#),
    )
    .at("index"));
    assert_eq!(s.live_handles(), (1, 1));
    // A batch with any unknown, wrong-kind, repeated or malformed entry releases nothing.
    for (snapshots, indexes) in [
        (format!("[{h},12345]"), format!("[{i}]")),
        (format!("[{h}]"), format!("[{h}]")),
        (format!("[{i}]"), "[]".to_string()),
        (format!("[{h},{h}]"), "[]".to_string()),
        (format!("[{h},-1]"), "[]".to_string()),
        (format!("[{h},\"{h}\"]"), "[]".to_string()),
        (format!("[{h}]"), "5".to_string()),
    ] {
        let e = err(
            &mut s,
            &format!(r#"{{"op":"release","snapshots":{snapshots},"indexes":{indexes}}}"#),
        );
        assert_eq!(
            name(&e),
            "HandleError",
            "{snapshots} {indexes}: {}",
            e.to_text()
        );
        assert_eq!(s.live_handles(), (1, 1), "{snapshots} {indexes}");
    }
    // Tagged handles are handles too, as in every other field.
    let released = ok(
        &mut s,
        &format!(
            r#"{{"op":"release","snapshots":[{{"$int":"{h}"}}],"indexes":[{{"$int":"{i}"}}]}}"#
        ),
    );
    assert_eq!(int(released.at("released")), 2);
    assert_eq!(s.live_handles(), (0, 0));
    let e = err(&mut s, &format!(r#"{{"op":"info","snapshot":{h}}}"#));
    assert_eq!(name(&e), "HandleError");
    let again = err(&mut s, &format!(r#"{{"op":"release","snapshots":[{h}]}}"#));
    assert_eq!(name(&again), "HandleError", "a released handle is unknown");
    let none = ok(&mut s, r#"{"op":"release"}"#);
    assert_eq!(int(none.at("released")), 0);
    let next = create(&mut s, true, &DAG);
    assert!(next > i, "handles are never reused");
}

#[test]
fn incremental_indexes_follow_versions() {
    let mut s = Session::new();
    let base = create(&mut s, true, &DAG);
    let paths = ok(
        &mut s,
        &format!(r#"{{"op":"index","snapshot":{base},"kind":"shortest_paths","source":"a"}}"#),
    );
    assert_eq!(text(paths.at("mode")), "build");
    let p = int(paths.at("index"));
    let next = handle(&ok(
        &mut s,
        &format!(
            r#"{{"op":"commit","parent":{base},"edits":[{{"op":"add_edge","u":"a","v":"e","weight":1}}]}}"#
        ),
    ));
    let moved = ok(
        &mut s,
        &format!(r#"{{"op":"index_at","index":{p},"snapshot":{next}}}"#),
    );
    assert_eq!(text(moved.at("mode")), "incremental");
    let m = int(moved.at("index"));
    let read = ok(
        &mut s,
        &format!(r#"{{"op":"index_read","index":{m},"node":"f"}}"#),
    );
    assert_eq!(int(read.at("distance")), 2);
    assert_eq!(read.at("path").to_text(), r#"["a","e","f"]"#);
    let all = ok(&mut s, &format!(r#"{{"op":"index_read","index":{p}}}"#));
    assert_eq!(
        all.at("distances").to_text(),
        r#"[["a",0],["b",1],["c",2],["d",2],["e",4],["f",5]]"#
    );
    let pr = ok(
        &mut s,
        &format!(r#"{{"op":"index","snapshot":{base},"kind":"pagerank","tolerance":1e-9}}"#),
    );
    let moved = ok(
        &mut s,
        &format!(
            r#"{{"op":"index_at","index":{},"snapshot":{next}}}"#,
            int(pr.at("index"))
        ),
    );
    let scores = ok(
        &mut s,
        &format!(
            r#"{{"op":"index_read","index":{}}}"#,
            int(moved.at("index"))
        ),
    );
    let exact = chronograph_core::pagerank(
        &{
            let mut g = core_graph(true, &DAG).branch();
            g.add_edge("a", "e", 1).unwrap();
            g.commit("next")
        },
        chronograph_core::PageRankOptions::default().with_tolerance(0.0),
    )
    .unwrap();
    let Json::Arr(pairs) = scores.at("scores") else {
        panic!()
    };
    let bound = match scores.at("error_bound") {
        Json::Float(x) => *x,
        other => panic!("{other:?}"),
    };
    let total: f64 = pairs
        .iter()
        .zip(exact.scores())
        .map(|(p, (_, x))| match p {
            Json::Arr(pair) => match pair[1] {
                Json::Float(y) => (y - x).abs(),
                _ => panic!(),
            },
            _ => panic!(),
        })
        .sum();
    assert!(
        total <= bound + 1e-12,
        "L1 error {total} exceeds the bound {bound}"
    );
}

/// The nodes that `from` reaches in `s` without passing through `without`, itself included.
fn reached(s: &Snapshot, from: &str, without: Option<&str>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut open = vec![from.to_string()];
    while let Some(u) = open.pop() {
        if Some(u.as_str()) != without && seen.insert(u.clone()) {
            open.extend(s.neighbors(&u).unwrap().iter().map(|(v, _)| v.to_string()));
        }
    }
    seen
}

/// Reads an index with `fields` (of `node` and `other`) and returns the answer as text.
fn read_index(s: &mut Session, index: i128, fields: &str) -> String {
    ok(
        s,
        &format!(r#"{{"op":"index_read","index":{index}{fields}}}"#),
    )
    .to_text()
}

/// Compares every answer of the index `kind` with what is computed from `g` from scratch.
fn check_index(s: &mut Session, kind: &str, summary: &Json, g: &Snapshot) {
    let index = int(summary.at("index"));
    assert_eq!(text(summary.at("kind")), kind);
    assert!(int(summary.at("stats").at("copied_blocks")) >= 0);
    let all = read_index(s, index, "");
    let nodes = g.nodes();
    let from_a = reached(g, "a", None);
    let number = |key: &str| summary.at(key).to_text();
    let list = |value: &dyn ToJson| value.to_json().to_text();
    match kind {
        "strong_components" => {
            let parts = chronograph_core::strongly_connected_components(g);
            assert_eq!(number("component_count"), parts.len().to_string());
            assert_eq!(
                all,
                format!(
                    r#"{{"components":{},"component_count":{}}}"#,
                    list(&parts),
                    parts.len()
                )
            );
            for part in &parts {
                for node in part {
                    assert_eq!(
                        read_index(s, index, &format!(r#","node":"{node}""#)),
                        format!(
                            r#"{{"component_size":{},"representative":"{}"}}"#,
                            part.len(),
                            part[0]
                        )
                    );
                }
            }
        }
        "triangles" => {
            let counts = alg::triangles(g).unwrap();
            let total = counts.values().sum::<usize>() / 3;
            assert_eq!(number("triangle_count"), total.to_string());
            assert_eq!(
                all,
                format!(
                    r#"{{"triangles":{},"triangle_count":{total}}}"#,
                    list(&counts)
                )
            );
            for ((node, n), (_, c)) in counts.iter().zip(alg::clustering(g, false)) {
                assert_eq!(
                    read_index(s, index, &format!(r#","node":"{node}""#)),
                    format!(r#"{{"triangles":{n},"clustering":{}}}"#, list(&c))
                );
            }
        }
        "core_numbers" => {
            let cores = alg::core_number(g).unwrap();
            let top = *cores.values().max().unwrap();
            assert_eq!(number("degeneracy"), top.to_string());
            assert_eq!(
                all,
                format!(r#"{{"core_numbers":{},"degeneracy":{top}}}"#, list(&cores))
            );
            for (node, k) in &cores {
                assert_eq!(
                    read_index(s, index, &format!(r#","node":"{node}""#)),
                    format!(r#"{{"core_number":{k}}}"#)
                );
            }
        }
        "max_flow" => {
            let (value, (side, _)) = alg::minimum_cut(g, "a", "b").unwrap();
            assert_eq!(number("value"), list(&value));
            assert_eq!(
                [text(summary.at("source")), text(summary.at("sink"))],
                ["a", "b"]
            );
            let mut cut = Vec::new();
            for u in &side {
                for (v, w) in g.neighbors(u).unwrap() {
                    if !side.contains(&v) {
                        cut.push((u.clone(), v, w));
                    }
                }
            }
            assert_eq!(cut.iter().map(|e| u128::from(e.2)).sum::<u128>(), value);
            let answers = format!(
                r#"{{"value":{},"source_side":{},"cut_edges":{},"flow":"#,
                list(&value),
                list(&side),
                list(&cut)
            );
            assert!(all.starts_with(&answers), "{all}");
            // There can be several maximum flows. (The core checks that each is one.)
            let read = format!(r#"{{"op":"index_read","index":{index}}}"#);
            let read = ok(s, &read);
            let Json::Arr(flow) = read.at("flow") else {
                panic!("{all}")
            };
            let mut net = 0;
            for arc in flow {
                let Json::Arr(arc) = arc else { panic!("{all}") };
                let (u, v) = (text(&arc[0]), text(&arc[1]));
                let amount = match &arc[2] {
                    Json::Int(n) => *n,
                    large => text(large.at("$int")).parse().unwrap(),
                };
                assert!((1..=i128::from(g.weight(u, v).unwrap())).contains(&amount));
                net += amount * (i128::from(u == "a") - i128::from(v == "a"));
            }
            assert_eq!(net.to_string(), value.to_string());
            for node in &nodes {
                assert_eq!(
                    read_index(s, index, &format!(r#","node":"{node}""#)),
                    format!(r#"{{"on_source_side":{}}}"#, side.contains(node))
                );
            }
        }
        "spanning_forest" => {
            let forest = chronograph_core::minimum_spanning_forest(g).unwrap();
            let total: u128 = forest.iter().map(|e| u128::from(e.2)).sum();
            assert_eq!(number("total_weight"), list(&total));
            assert_eq!(number("edge_count"), forest.len().to_string());
            assert_eq!(
                all,
                format!(
                    r#"{{"edges":{},"total_weight":{}}}"#,
                    list(&forest),
                    list(&total)
                )
            );
            for u in &nodes {
                let mut own: Vec<(Arc<str>, u64)> = forest
                    .iter()
                    .filter(|e| e.0 == *u || e.1 == *u)
                    .map(|e| (if e.0 == *u { e.1.clone() } else { e.0.clone() }, e.2))
                    .collect();
                own.sort();
                assert_eq!(
                    read_index(s, index, &format!(r#","node":"{u}""#)),
                    format!(r#"{{"neighbors":{}}}"#, list(&own))
                );
            }
        }
        "dominators" => {
            let tree = chronograph_core::dominator_tree(g, "a").unwrap();
            assert_eq!(number("reachable_count"), from_a.len().to_string());
            assert_eq!(text(summary.at("root")), "a");
            assert_eq!(
                all,
                format!(
                    r#"{{"tree":{},"reachable_count":{}}}"#,
                    list(&tree),
                    from_a.len()
                )
            );
            for node in &nodes {
                let idom = tree.iter().find(|(v, _)| v == node).map(|(_, d)| d.clone());
                assert_eq!(
                    read_index(s, index, &format!(r#","node":"{node}""#)),
                    format!(
                        r#"{{"reachable":{},"idom":{}}}"#,
                        from_a.contains(&**node),
                        list(&idom)
                    )
                );
            }
        }
        other => panic!("{other}"),
    }
    // Two nodes, compared with walks from one of them.
    for u in &nodes {
        let from_u = reached(g, u, None);
        let past_u = reached(g, "a", Some(u));
        for v in &nodes {
            let expected = match kind {
                "strong_components" => {
                    let there = from_u.contains(&**v);
                    let both = there && reached(g, v, None).contains(&**u);
                    format!(r#"{{"strongly_connected":{both},"reaches":{there}}}"#)
                }
                "spanning_forest" => {
                    let forest = chronograph_core::minimum_spanning_forest(g).unwrap();
                    let inside = forest
                        .iter()
                        .any(|e| (&e.0, &e.1) == (u, v) || (&e.0, &e.1) == (v, u));
                    format!(r#"{{"in_forest":{inside}}}"#)
                }
                "dominators" => {
                    let dominates = from_a.contains(&**u)
                        && from_a.contains(&**v)
                        && (u == v || !past_u.contains(&**v));
                    format!(r#"{{"dominates":{dominates}}}"#)
                }
                _ => return,
            };
            let fields = format!(r#","node":"{u}","other":"{v}""#);
            assert_eq!(read_index(s, index, &fields), expected, "{kind} {u} {v}");
        }
    }
}

#[test]
fn analytics_indexes_equal_a_computation_from_scratch_after_every_step() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let mut modes = BTreeSet::new();
    for round in 0..16 {
        let directed = round % 2 == 0;
        let policy = ["conservative", "dynamic"][round / 2 % 2];
        let kinds: &[&str] = if directed {
            &["strong_components", "max_flow", "dominators"]
        } else {
            &[
                "triangles",
                "core_numbers",
                "max_flow",
                "spanning_forest",
                "dominators",
            ]
        };
        let mut s = Session::new();
        let mut g = Graph::new(directed);
        g.add_nodes(["a", "b"]).unwrap();
        let mut current = g.commit("base");
        let mut handles = handle(&ok(
            &mut s,
            &format!(
                r#"{{"op":"create","directed":{directed},"edits":[{{"op":"add_node","id":"a"}},{{"op":"add_node","id":"b"}}]}}"#
            ),
        ));
        let mut indexes: Vec<Json> = kinds
            .iter()
            .map(|kind| {
                let own = match *kind {
                    "max_flow" => r#","source":"a","sink":"b""#,
                    "dominators" => r#","root":"a""#,
                    _ => "",
                };
                let made = ok(
                    &mut s,
                    &format!(
                        r#"{{"op":"index","snapshot":{handles},"kind":"{kind}","policy":"{policy}"{own}}}"#
                    ),
                );
                assert_eq!(text(made.at("mode")), "build");
                check_index(&mut s, kind, &made, &current);
                made
            })
            .collect();
        for _ in 0..30 {
            let mut g = current.branch();
            let mut nodes: Vec<String> = current.nodes().iter().map(|n| n.to_string()).collect();
            let mut edits = Vec::new();
            for _ in 0..=below(3) {
                let u = nodes[below(nodes.len() as u64) as usize].clone();
                let v = nodes[below(nodes.len() as u64) as usize].clone();
                let w = [1, 2, 3, u64::MAX][below(4) as usize];
                let edge = g.has_edge(&u, &v);
                match below(10) {
                    0 | 1 if nodes.len() < 8 => {
                        let new = ["c", "d", "e", "f", "g", "h"]
                            .into_iter()
                            .find(|n| !nodes.iter().any(|m| m == n))
                            .unwrap();
                        g.add_node(new).unwrap();
                        nodes.push(new.to_string());
                        edits.push(format!(r#"{{"op":"add_node","id":"{new}"}}"#));
                    }
                    2 if u != "a" && u != "b" => {
                        g.remove_node(&u).unwrap();
                        nodes.retain(|n| *n != u);
                        edits.push(format!(r#"{{"op":"remove_node","id":"{u}"}}"#));
                    }
                    3 | 4 if edge => {
                        g.remove_edge(&u, &v).unwrap();
                        edits.push(format!(r#"{{"op":"remove_edge","u":"{u}","v":"{v}"}}"#));
                    }
                    _ if edge => {
                        g.set_weight(&u, &v, w).unwrap();
                        edits.push(format!(
                            r#"{{"op":"set_weight","u":"{u}","v":"{v}","weight":{{"$int":"{w}"}}}}"#
                        ));
                    }
                    _ if u != v => {
                        g.add_edge(&u, &v, w).unwrap();
                        edits.push(format!(
                            r#"{{"op":"add_edge","u":"{u}","v":"{v}","weight":{{"$int":"{w}"}}}}"#
                        ));
                    }
                    _ => {}
                }
            }
            current = g.commit("step");
            handles = handle(&ok(
                &mut s,
                &format!(
                    r#"{{"op":"commit","parent":{handles},"edits":[{}]}}"#,
                    edits.join(",")
                ),
            ));
            for (kind, index) in kinds.iter().zip(&mut indexes) {
                *index = ok(
                    &mut s,
                    &format!(
                        r#"{{"op":"index_at","index":{},"snapshot":{handles}}}"#,
                        int(index.at("index"))
                    ),
                );
                modes.insert((*kind, text(index.at("mode")).to_string()));
                check_index(&mut s, kind, index, &current);
            }
        }
    }
    for kind in [
        "strong_components",
        "triangles",
        "core_numbers",
        "max_flow",
        "spanning_forest",
        "dominators",
    ] {
        assert!(modes.contains(&(kind, "incremental".to_string())), "{kind}");
    }
}

#[test]
fn analytics_indexes_write_large_numbers_exactly_and_refuse_wrong_arguments() {
    let mut s = Session::new();
    let max = u64::MAX;
    let edges = [
        ("a", "b", max),
        ("a", "c", max),
        ("b", "f", max),
        ("c", "f", max),
    ];
    let graphs = [true, false].map(|directed| create(&mut s, directed, &edges));
    let [directed, undirected] = graphs;
    let index = |s: &mut Session, h: i128, rest: &str| {
        ok(s, &format!(r#"{{"op":"index","snapshot":{h},{rest}}}"#))
    };
    let flow = index(
        &mut s,
        directed,
        r#""kind":"max_flow","source":"a","sink":"f""#,
    );
    let forest = index(&mut s, undirected, r#""kind":"spanning_forest""#);
    let large = |n: u128| format!(r#"{{"$int":"{n}"}}"#);
    let max = u128::from(max);
    assert_eq!(flow.at("value").to_text(), large(2 * max));
    assert_eq!(forest.at("total_weight").to_text(), large(3 * max));
    assert_eq!(
        read_index(&mut s, int(flow.at("index")), ""),
        format!(
            r#"{{"value":{},"source_side":["a"],"cut_edges":[["a","b",{m}],["a","c",{m}]],"flow":[["a","b",{m}],["a","c",{m}],["b","f",{m}],["c","f",{m}]]}}"#,
            large(2 * max),
            m = large(max)
        )
    );
    let strong = index(&mut s, directed, r#""kind":"strong_components""#);
    let triangles = index(&mut s, undirected, r#""kind":"triangles""#);
    let cores = index(&mut s, undirected, r#""kind":"core_numbers""#);
    let tree = index(&mut s, directed, r#""kind":"dominators","root":"a""#);

    let before = s.live_handles();
    let (d, u) = (directed, undirected);
    let request = "RequestError";
    for (h, rest, error, message) in [
        (
            d,
            r#""kind":"max_flow","sink":"f""#,
            request,
            "request.source",
        ),
        (
            d,
            r#""kind":"max_flow","source":"a""#,
            request,
            "request.sink",
        ),
        (
            d,
            r#""kind":"max_flow","source":1,"sink":"f""#,
            request,
            "request.source",
        ),
        (
            d,
            r#""kind":"max_flow","source":"a","sink":1"#,
            request,
            "request.sink",
        ),
        (
            d,
            r#""kind":"max_flow","source":"x","sink":"f""#,
            "NodeNotFoundError",
            "x",
        ),
        (
            d,
            r#""kind":"max_flow","source":"a","sink":"x""#,
            "NodeNotFoundError",
            "x",
        ),
        (
            d,
            r#""kind":"max_flow","source":"a","sink":"a""#,
            "InvalidValueError",
            "differ",
        ),
        (d, r#""kind":"dominators""#, request, "request.root"),
        (
            d,
            r#""kind":"dominators","root":null"#,
            request,
            "request.root",
        ),
        (
            d,
            r#""kind":"dominators","root":"x""#,
            "NodeNotFoundError",
            "x",
        ),
        (d, r#""kind":"triangles""#, "GraphKindError", ""),
        (d, r#""kind":"core_numbers""#, "GraphKindError", ""),
        (d, r#""kind":"spanning_forest""#, "GraphKindError", ""),
        (u, r#""kind":"strong_components""#, "GraphKindError", ""),
        (
            u,
            r#""kind":"triangles","root":"a""#,
            request,
            "request.root",
        ),
        (d, r#""kind":"flow""#, request, r#""dominators""#),
    ] {
        let e = err(
            &mut s,
            &format!(r#"{{"op":"index","snapshot":{h},{rest}}}"#),
        );
        assert_eq!(name(&e), error, "{rest}: {}", e.to_text());
        assert!(
            text(e.at("message")).contains(message),
            "{rest}: {}",
            e.to_text()
        );
    }
    for (h, rest) in [
        (d, r#""kind":"strong_components""#),
        (u, r#""kind":"triangles""#),
        (u, r#""kind":"core_numbers""#),
        (d, r#""kind":"max_flow","source":"a","sink":"f""#),
        (u, r#""kind":"spanning_forest""#),
        (d, r#""kind":"dominators","root":"a""#),
    ] {
        let of = |s: &mut Session, rest: &str, policy: &str| {
            err(
                s,
                &format!(r#"{{"op":"index","snapshot":{h},{rest},"policy":{policy}}}"#),
            )
        };
        let paths = r#""kind":"shortest_paths","source":"a""#;
        for policy in [r#""fast""#, "1"] {
            assert_eq!(
                of(&mut s, rest, policy),
                of(&mut s, paths, policy),
                "{rest}"
            );
        }
    }
    for (index, pairs) in [
        (&strong, true),
        (&triangles, false),
        (&cores, false),
        (&flow, false),
        (&forest, true),
        (&tree, true),
    ] {
        let index = int(index.at("index"));
        let read = |s: &mut Session, fields: &str| {
            err(
                s,
                &format!(r#"{{"op":"index_read","index":{index},{fields}}}"#),
            )
        };
        let e = read(&mut s, r#""node":"x""#);
        assert_eq!([name(&e), text(e.at("node"))], ["NodeNotFoundError", "x"]);
        assert_eq!(name(&read(&mut s, r#""node":1"#)), request);
        if pairs {
            let e = read(&mut s, r#""node":"a","other":"x""#);
            assert_eq!([name(&e), text(e.at("node"))], ["NodeNotFoundError", "x"]);
            let e = read(&mut s, r#""other":"a""#);
            assert!(
                text(e.at("message")).contains("request.node"),
                "{}",
                e.to_text()
            );
        } else {
            let e = read(&mut s, r#""node":"a","other":"b""#);
            assert!(
                text(e.at("message")).contains("request.other"),
                "{}",
                e.to_text()
            );
        }
    }
    // A version without the source, the sink or the root has no such index.
    for (index, node, error) in [
        (&flow, "a", "SourceMissingError"),
        (&flow, "f", "SinkMissingError"),
        (&tree, "a", "SourceMissingError"),
    ] {
        let gone = handle(&ok(
            &mut s,
            &format!(
                r#"{{"op":"commit","parent":{d},"edits":[{{"op":"remove_node","id":"{node}"}}]}}"#
            ),
        ));
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"index_at","index":{},"snapshot":{gone}}}"#,
                int(index.at("index"))
            ),
        );
        assert_eq!(name(&e), error, "{}", e.to_text());
        ok(
            &mut s,
            &format!(r#"{{"op":"release","snapshots":[{gone}]}}"#),
        );
    }
    assert_eq!(s.live_handles(), before);
}

/// Arguments for running every algorithm: `(name, directed graph?, args)`.
fn algorithm_cases(other: i128) -> Vec<(&'static str, bool, String)> {
    let dag = [
        "in_degree_centrality",
        "out_degree_centrality",
        "weakly_connected_components",
        "is_weakly_connected",
        "strongly_connected_components",
        "number_strongly_connected_components",
        "is_strongly_connected",
        "dominator_tree",
        "descendants",
        "ancestors",
        "is_directed_acyclic_graph",
        "topological_sort",
        "topological_generations",
        "dag_longest_path",
        "dag_longest_path_length",
        "minimum_spanning_arborescence",
        "overall_reciprocity",
        "triadic_census",
        "transitive_closure",
        "transitive_reduction",
        "reverse",
        "earliest_arrival_times",
        "earliest_arrival_path",
        "shortest_temporal_distances",
        "maximum_flow",
        "maximum_flow_value",
        "minimum_cut",
        "hits",
    ];
    let args = |name: &str| -> String {
        match name {
            "dominator_tree" => r#"{"root":"a"}"#.into(),
            "descendants" | "ancestors" => r#"{"node":"d"}"#.into(),
            "k_clique_communities" | "k_truss" => r#"{"k":3}"#.into(),
            "modularity" => r#"{"communities":[["a","b","c"],["d","e","f"]]}"#.into(),
            "shortest_path"
            | "shortest_path_length"
            | "all_shortest_paths"
            | "bidirectional_dijkstra"
            | "has_path" => r#"{"source":"a","target":"f"}"#.into(),
            "k_shortest_paths" => r#"{"source":"a","target":"f","k":2}"#.into(),
            "dijkstra_path" | "dijkstra_path_length" | "bellman_ford_path" => {
                r#"{"source":"a","target":"f","weight":"cost"}"#.into()
            }
            "negative_edge_cycle" | "minimum_spanning_edges" | "maximum_spanning_edges" => {
                r#"{"weight":"cost"}"#.into()
            }
            "single_source_shortest_path_length" => r#"{"node":"a"}"#.into(),
            "bfs" | "dfs" | "bfs_edges" => r#"{"source":"a"}"#.into(),
            "voronoi_cells" => r#"{"centers":["a","f"]}"#.into(),
            "bfs_layers" => r#"{"sources":["a"]}"#.into(),
            "random_walks" => r#"{"walk_length":3,"seed":7}"#.into(),
            "maximum_flow" | "maximum_flow_value" | "minimum_cut" => {
                r#"{"source":"a","sink":"f"}"#.into()
            }
            "multicommodity_flow" => r#"{"commodities":[["a","f"],["b","e",2]]}"#.into(),
            "min_cost_flow" => r#"{"demand":{"a":-2,"f":2}}"#.into(),
            "steiner_tree" => r#"{"terminals":["a","e","f"]}"#.into(),
            "common_neighbors" => r#"{"u":"a","v":"b"}"#.into(),
            "jaccard_coefficient" => r#"{"pairs":[["a","d"],["b","c"]]}"#.into(),
            "is_isomorphic" => format!(r#"{{"other":{other}}}"#),
            "earliest_arrival_times" => r#"{"source":"a","start":0}"#.into(),
            "earliest_arrival_path" => r#"{"source":"a","target":"f","start":0}"#.into(),
            "shortest_temporal_distances" => r#"{"source":"a","start":0}"#.into(),
            "subgraph" => r#"{"nodes":["a","b","c"]}"#.into(),
            "ego_graph" => r#"{"n":"c","radius":1}"#.into(),
            "personalized_pagerank" => r#"{"personalization":{"a":1}}"#.into(),
            "kernighan_lin_bisection" => r#"{"side":["a","b","c"]}"#.into(),
            "shell_layout" => r#"{"nlist":[["a"],["b","c","d","e","f"]]}"#.into(),
            "weisfeiler_lehman_graph_hash" => {
                r#"{"node_labels":{"a":"x","b":"y","c":"x","d":"y","e":"x","f":"y"}}"#.into()
            }
            _ => "{}".into(),
        }
    };
    NAMES
        .iter()
        .map(|&n| (n, dag.contains(&n), args(n)))
        .collect()
}

#[test]
fn every_listed_algorithm_runs_with_documented_arguments() {
    let mut s = Session::new();
    let u = create(&mut s, false, &EDGES);
    let d = create(&mut s, true, &DAG);
    // Errors a valid call may legitimately raise on these small graphs.
    let allowed = |algorithm: &str| -> &'static [&'static str] {
        match algorithm {
            "is_eulerian" | "eulerian_circuit" | "eulerian_path" => &["InvalidValueError"],
            "hamiltonian_path" | "number_of_spanning_trees" | "christofides" | "greedy_tsp" => {
                &["InvalidValueError"]
            }
            _ => &[],
        }
    };
    for (algorithm, directed, args) in algorithm_cases(u) {
        let h = if directed { d } else { u };
        let request =
            format!(r#"{{"op":"run","snapshot":{h},"algorithm":"{algorithm}","args":{args}}}"#);
        let reply = parse(&s.handle(&request)).unwrap();
        if let Some(e) = reply.get("error") {
            assert!(
                allowed(algorithm).contains(&name(e)),
                "{algorithm} failed: {}",
                e.to_text()
            );
        }
    }
    let e = err(
        &mut s,
        &format!(r#"{{"op":"run","snapshot":{u},"algorithm":"no_such_thing"}}"#),
    );
    assert!(text(e.at("message")).contains("unknown algorithm"));
}

#[test]
fn algorithm_results_match_the_core_library_with_python_defaults() {
    let mut s = Session::new();
    let h = create(&mut s, false, &EDGES);
    let snapshot = core_graph(false, &EDGES);
    let run = |s: &mut Session, algorithm: &str, args: &str| {
        ok(
            s,
            &format!(r#"{{"op":"run","snapshot":{h},"algorithm":"{algorithm}","args":{args}}}"#),
        )
    };
    assert_eq!(
        run(&mut s, "betweenness_centrality", "{}"),
        alg::betweenness_centrality(&snapshot, true, true, false).to_json()
    );
    assert_eq!(
        run(&mut s, "closeness_centrality", "{}"),
        alg::closeness_centrality(&snapshot, true, true).to_json()
    );
    assert_eq!(
        run(&mut s, "louvain_communities", r#"{"seed":3}"#),
        alg::louvain_communities(&snapshot, 1.0, 1e-7, 3, false)
            .unwrap()
            .to_json()
    );
    assert_eq!(
        run(&mut s, "spring_layout", "{}"),
        alg::spring_layout(&snapshot, None, 50, 1e-4, false, 1.0, (0.0, 0.0), 0)
            .unwrap()
            .to_json()
    );
    assert_eq!(
        run(
            &mut s,
            "dijkstra_path_length",
            r#"{"source":"a","target":"f","weight":"cost"}"#
        ),
        Json::Float(2.5 + 1.5 + 1.5)
    );
    let pr = run(&mut s, "pagerank", "{}");
    assert_eq!(
        pr.at("scores"),
        &chronograph_core::pagerank(&snapshot, Default::default())
            .unwrap()
            .scores()
            .to_vec()
            .to_json()
    );
    let ego = run(&mut s, "ego_graph", r#"{"n":"a"}"#);
    assert_eq!(int(ego.at("nodes")), 3);
    let sub: Arc<str> = Arc::from("a");
    assert_eq!(
        run(
            &mut s,
            "shortest_path",
            r#"{"source":"a","target":"f","weighted":false}"#
        )
        .to_text(),
        alg::shortest_path(&snapshot, &sub, "f", false)
            .unwrap()
            .to_json()
            .to_text()
    );
}

#[test]
fn minimum_cost_flows_equal_an_exhaustive_search() {
    let mut state = 7u64;
    let mut below = |n: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) % n
    };
    let nodes = ["a", "b", "c", "d"];
    let (mut met, mut unmet) = (0, 0);
    for round in 0..120 {
        let directed = round % 2 == 0;
        let mut s = Session::new();
        // (u, v, cost, capacity); at most two units flow, so that no capacity means 2.
        let mut edges = Vec::new();
        for (i, u) in nodes.iter().enumerate() {
            for (j, v) in nodes.iter().enumerate() {
                if (if directed { i != j } else { i < j }) && edges.len() < 6 && below(3) > 0 {
                    edges.push((i, j, *u, *v, below(5) + 1, below(4)));
                }
            }
        }
        let list: Vec<_> = edges.iter().map(|e| (e.2, e.3, e.4)).collect();
        let h = create(&mut s, directed, &list);
        let mut demand = [0i64; 4];
        for _ in 0..2 {
            demand[below(4) as usize] -= 1;
            demand[below(4) as usize] += 1;
        }
        let capacities: Vec<String> = edges
            .iter()
            .filter(|e| e.5 < 3)
            .map(|e| {
                // Either orientation names an undirected edge.
                let (u, v) = if directed || e.4 % 2 == 0 {
                    (e.2, e.3)
                } else {
                    (e.3, e.2)
                };
                format!(r#"["{u}","{v}",{}]"#, e.5)
            })
            .collect();
        let request = format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"min_cost_flow","args":{{
                "demand":{{"a":{},"b":{},"c":{},"d":{}}},"capacity":[{}]}}}}"#,
            demand[0],
            demand[1],
            demand[2],
            demand[3],
            capacities.join(",")
        );
        // Every flow over every edge, negative against the direction if undirected.
        let mut flows = vec![(0i64, [0i64; 4])];
        for &(i, j, _, _, cost, capacity) in &edges {
            let top = capacity.min(2) as i64;
            let low = if directed { 0 } else { -top };
            flows = flows
                .iter()
                .flat_map(|&(total, net)| {
                    (low..=top).map(move |f| {
                        let mut net = net;
                        net[i] -= f;
                        net[j] += f;
                        (total + f.abs() * cost as i64, net)
                    })
                })
                .collect();
        }
        let best = flows.iter().filter(|f| f.1 == demand).map(|f| f.0).min();
        let Some(best) = best else {
            assert_eq!(name(&err(&mut s, &request)), "InvalidValueError");
            unmet += 1;
            continue;
        };
        let result = ok(&mut s, &request);
        assert_eq!(int(result.at("cost")), i128::from(best), "{request}");
        let Json::Arr(flows) = result.at("flows") else {
            panic!()
        };
        let (mut net, mut cost) = ([0i64; 4], 0);
        for flow in flows {
            let Json::Arr(flow) = flow else { panic!() };
            let (u, v, f) = (text(&flow[0]), text(&flow[1]), int(&flow[2]) as i64);
            let e = edges
                .iter()
                .find(|e| (e.2, e.3) == (u, v) || !directed && (e.3, e.2) == (u, v))
                .unwrap();
            assert!(f > 0 && f <= e.5.min(2) as i64);
            net[nodes.iter().position(|n| *n == u).unwrap()] -= f;
            net[nodes.iter().position(|n| *n == v).unwrap()] += f;
            cost += f * e.4 as i64;
        }
        assert_eq!((net, cost), (demand, best));
        met += 1;
    }
    assert!(met > 20 && unmet > 20, "{met} met, {unmet} not");
}

#[test]
fn minimum_cost_flows_read_large_numbers_and_refuse_wrong_arguments() {
    let mut s = Session::new();
    let u = create(&mut s, false, &EDGES);
    let d = create(&mut s, true, &DAG);
    let request = |h: i128, args: &str| {
        format!(r#"{{"op":"run","snapshot":{h},"algorithm":"min_cost_flow","args":{args}}}"#)
    };
    let half = 1i128 << 60;
    let args = format!(
        r#"{{"demand":{{"a":{{"$int":"-{half}"}},"b":{{"$int":"{half}"}}}},"capacity":[["b","a",{{"$int":"{half}"}}]]}}"#
    );
    assert_eq!(
        ok(&mut s, &request(u, &args)).to_text(),
        format!(r#"{{"cost":{{"$int":"{half}"}},"flows":[["a","b",{{"$int":"{half}"}}]]}}"#)
    );
    // An object whose only key is the name of a tag is escaped; equal capacities do not conflict.
    ok(
        &mut s,
        &request(
            u,
            r#"{"demand":{"$map":{"a":0}},"capacity":[["a","b",1],["b","a",1]]}"#,
        ),
    );
    let bad = "RequestError";
    for (h, args, error, message) in [
        (u, "{}", bad, "request.args.demand"),
        (u, r#"{"demand":null}"#, bad, "request.args.demand"),
        (u, r#"{"demand":[["a",1]]}"#, bad, "an object of integers"),
        (
            u,
            r#"{"demand":{"a":1.5}}"#,
            bad,
            "request.args.demand.a must be an integer",
        ),
        (u, r#"{"demand":{"x":0}}"#, "NodeNotFoundError", "x"),
        (
            u,
            r#"{"demand":{"a":1}}"#,
            "InvalidValueError",
            "sum to zero",
        ),
        (
            u,
            r#"{"demand":{},"capacity":{"a":1}}"#,
            bad,
            "[u, v, integer]",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","b"]]}"#,
            bad,
            "[u, v, integer]",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a",1,1]]}"#,
            bad,
            "[u, v, integer]",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","b",-1]]}"#,
            bad,
            "request.args.capacity[0]",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","b",null]]}"#,
            bad,
            "request.args.capacity[0]",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","x",1]]}"#,
            "NodeNotFoundError",
            "x",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","f",1]]}"#,
            "EdgeNotFoundError",
            "f",
        ),
        (
            d,
            r#"{"demand":{},"capacity":[["b","a",1]]}"#,
            "EdgeNotFoundError",
            "a",
        ),
        (
            u,
            r#"{"demand":{},"capacity":[["a","b",1],["b","a",2]]}"#,
            "InvalidValueError",
            r#"conflicting capacities for edge ("a", "b")"#,
        ),
        (
            d,
            r#"{"demand":{},"capacity":[["a","b",1],["a","b",2]]}"#,
            "InvalidValueError",
            r#"conflicting capacities for edge ("a", "b")"#,
        ),
        (
            u,
            r#"{"demand":{},"costs":1}"#,
            bad,
            "unknown field request.args.costs",
        ),
    ] {
        let e = err(&mut s, &request(h, args));
        assert_eq!(name(&e), error, "{args}: {}", e.to_text());
        assert!(
            text(e.at("message")).contains(message),
            "{args}: {}",
            e.to_text()
        );
    }
}

#[test]
fn transitive_closure_defaults_to_python_reflexive_false() {
    let mut s = Session::new();
    let h = handle(&ok(
        &mut s,
        r#"{"op":"create","edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_node","id":"i"},{"op":"add_edge","u":"a","v":"b","weight":1},
            {"op":"add_edge","u":"b","v":"a","weight":1}]}"#,
    ));
    let mut g = Graph::new(true);
    g.add_nodes(["a", "b", "i"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.add_edge("b", "a", 1).unwrap();
    let snapshot = g.commit("");
    for (args, reflexive, loops) in [
        ("{}", Some(false), "aa ab ba bb"),
        (r#"{"reflexive":false}"#, Some(false), "aa ab ba bb"),
        (r#"{"reflexive":null}"#, None, "ab ba"),
        (r#"{"reflexive":true}"#, Some(true), "aa ab ba bb ii"),
    ] {
        let closure = ok(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"transitive_closure","args":{args}}}"#
            ),
        );
        let content = ok(
            &mut s,
            &format!(r#"{{"op":"content","snapshot":{}}}"#, handle(&closure)),
        );
        let expected = alg::transitive_closure(&snapshot, reflexive).unwrap();
        let edges: Vec<String> = match content.at("edges") {
            Json::Arr(edges) => edges
                .iter()
                .map(|e| format!("{}{}", text(e.at("u")), text(e.at("v"))))
                .collect(),
            _ => panic!(),
        };
        let core: Vec<String> = expected
            .edges()
            .iter()
            .map(|(u, v, _)| format!("{u}{v}"))
            .collect();
        assert_eq!(edges, core, "{args}");
        assert_eq!(edges.join(" "), loops, "{args}");
    }
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"transitive_closure","args":{{"reflexive":1}}}}"#
        ),
    );
    assert_eq!(name(&e), "RequestError");
}

#[test]
fn distance_bounds_accept_the_whole_u128_range() {
    let mut s = Session::new();
    let h = handle(&ok(
        &mut s,
        r#"{"op":"create","edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
            {"op":"add_edge","u":"a","v":"b","weight":1},{"op":"add_edge","u":"b","v":"a","weight":1}]}"#,
    ));
    let run = |s: &mut Session, algorithm: &str, args: String| {
        s.handle(&format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"{algorithm}","args":{args}}}"#
        ))
    };
    let max = u128::MAX;
    for bound in [(1u128 << 127) - 1, 1u128 << 127, max, u128::from(u64::MAX)] {
        let tagged = format!(r#"{{"$int":"{bound}"}}"#);
        let lengths = run(
            &mut s,
            "single_source_shortest_path_length",
            format!(r#"{{"node":"a","cutoff":{tagged}}}"#),
        );
        assert_eq!(lengths, r#"{"ok":[["a",0],["b",1]]}"#, "cutoff {bound}");
        let ego = run(
            &mut s,
            "ego_graph",
            format!(r#"{{"n":"a","radius":{tagged}}}"#),
        );
        assert!(ego.contains(r#""nodes":2"#), "radius {bound}: {ego}");
    }
    assert_eq!(
        run(
            &mut s,
            "single_source_shortest_path_length",
            r#"{"node":"a","cutoff":0}"#.into()
        ),
        r#"{"ok":[["a",0]]}"#
    );
    for bad in [
        "-1".to_string(),
        r#"{"$int":"-1"}"#.to_string(),
        format!(r#"{{"$int":"{}0"}}"#, max),
        r#"{"$int":"340282366920938463463374607431768211456"}"#.to_string(),
        r#"{"$int":"01"}"#.to_string(),
        "1.0".to_string(),
    ] {
        for (algorithm, field) in [
            ("single_source_shortest_path_length", "cutoff"),
            ("ego_graph", "radius"),
        ] {
            let node = if field == "cutoff" { "node" } else { "n" };
            let reply = run(
                &mut s,
                algorithm,
                format!(r#"{{"{node}":"a","{field}":{bad}}}"#),
            );
            assert!(
                reply.contains(r#""name":"RequestError""#),
                "{field} {bad}: {reply}"
            );
        }
    }
}

#[test]
fn version_lists_every_algorithm_once() {
    let mut s = Session::new();
    let v = ok(&mut s, r#"{"op":"version"}"#);
    assert_eq!(text(v.at("version")), chronograph_core::VERSION);
    let Json::Arr(names) = v.at("algorithms") else {
        panic!()
    };
    let mut listed: Vec<&str> = names.iter().map(text).collect();
    assert_eq!(listed.len(), NAMES.len());
    listed.sort_unstable();
    listed.dedup();
    assert_eq!(listed.len(), NAMES.len(), "duplicate algorithm names");
}

#[test]
fn exact_results_are_rational_strings() {
    let mut s = Session::new();
    let h = create(&mut s, false, &EDGES);
    let snapshot = core_graph(false, &EDGES);
    let run = |s: &mut Session, args: &str| {
        ok(
            s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow","args":{args}}}"#
            ),
        )
    };
    // The same answer as the core, rationals as "p/q".
    let flow = run(
        &mut s,
        r#"{"commodities":[["a","f",{"$int":"3"}],["b","e","3/2"]],"objective":"max_concurrent"}"#,
    );
    let list = [
        alg::Commodity::new("a", "f", Some(3.into())),
        alg::Commodity::new("b", "e", Some("3/2".parse().unwrap())),
    ];
    let core =
        alg::multicommodity_flow(&snapshot, &list, alg::FlowObjective::MaxConcurrent).unwrap();
    let v = core.value().unwrap();
    assert_eq!(
        text(flow.at("value")),
        format!("{}/{}", v.numer(), v.denom())
    );
    assert_eq!(text(flow.at("bound")), text(flow.at("value")));
    assert_eq!(text(flow.at("status")), "optimal");
    let cost = run(
        &mut s,
        r#"{"commodities":[["a","f",1]],"objective":"min_cost","cost":"cost"}"#,
    );
    // The cheapest a-f route under the cost attribute (weight + 0.5 per edge): a-c-d-f.
    assert_eq!(text(cost.at("value")), "11/2");
    let stats = flow.at("stats");
    assert_eq!(
        int(stats.at("exact_solves")),
        i128::from(core.stats().exact_solves)
    );
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow","args":{{"commodities":[["a","f",3],["b","e","3/2"]],"objective":"max_concurrent","max_pivots":0}}}}"#
        ),
    );
    assert_eq!(name(&e), "ConvergenceError");
    for bad in [
        r#"{"commodities":[["a"]]}"#,
        r#"{"commodities":[["a","f","x"]]}"#,
        r#"{"commodities":[["a","f",1]],"objective":"fastest"}"#,
        r#"{"commodities":[["a","f",1]],"costs":"cost"}"#,
    ] {
        let e = err(
            &mut s,
            &format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow","args":{bad}}}"#
            ),
        );
        assert_eq!(name(&e), "RequestError", "{bad}");
    }
    let e = err(
        &mut s,
        &format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow","args":{{"commodities":[["a","a"]]}}}}"#
        ),
    );
    assert_eq!(name(&e), "InvalidValueError");
    // Linear programs, dense and sparse rows.
    let lp = ok(
        &mut s,
        r#"{"op":"linear_program","objective":[3,2],"constraints":[[[1,1],"<=",4],[{"0":1,"1":3},"<=",9]],
            "bounds":[[0,3],[0,null]],"maximize":true}"#,
    );
    assert_eq!(text(lp.at("status")), "optimal");
    assert_eq!(text(lp.at("objective")), "11/1");
    assert_eq!(lp.at("x").to_text(), r#"["3/1","1/1"]"#);
    assert_eq!(lp.at("duals").to_text(), r#"["2/1","0/1"]"#);
    let infeasible = ok(
        &mut s,
        r#"{"op":"linear_program","objective":["1/3"],"constraints":[[[1],">=",2.5]],"bounds":[0,1]}"#,
    );
    assert_eq!(text(infeasible.at("status")), "infeasible");
    assert_eq!(infeasible.at("x").to_text(), "[]");
    for bad in [
        r#"{"op":"linear_program","objective":[1],"constraints":[[[1],"<",1]]}"#,
        r#"{"op":"linear_program","objective":[1,2],"constraints":[[[1],"<=",1]]}"#,
        r#"{"op":"linear_program","objective":["x"]}"#,
        r#"{"op":"linear_program","objective":[1],"bounds":[[0,1],[0,1]]}"#,
        r#"{"op":"linear_program","objective":[1],"maximise":true}"#,
    ] {
        assert_eq!(name(&err(&mut s, bad)), "RequestError", "{bad}");
    }
    let e = err(
        &mut s,
        r#"{"op":"linear_program","objective":[1],"bounds":[[2,1]]}"#,
    );
    assert_eq!(name(&e), "InvalidValueError");
}

#[test]
fn a_community_search_that_ends_early_says_what_it_has() {
    let mut s = Session::new();
    let h = create(
        &mut s,
        false,
        &[("a", "b", 10), ("b", "c", 1), ("c", "d", 10)],
    );
    for (algorithm, moves, expected) in [
        (
            "louvain_communities",
            0,
            r#"[["a"],["b"],["c"],["d"],["e"],["f"]]"#,
        ),
        (
            "louvain_communities",
            2,
            r#"[["a","b"],["c","d"],["e"],["f"]]"#,
        ),
        (
            "leiden_communities",
            2,
            r#"[["a","b"],["c","d"],["e"],["f"]]"#,
        ),
    ] {
        let args = format!(r#"{{"resolution":0,"weighted":true,"max_moves":{moves}}}"#);
        let e = err(
            &mut s,
            &format!(r#"{{"op":"run","snapshot":{h},"algorithm":"{algorithm}","args":{args}}}"#),
        );
        assert_eq!(name(&e), "ConvergenceError");
        assert_eq!(int(e.at("iterations")), moves);
        assert_eq!(e.at("best_communities").to_text(), expected);
    }
}

#[test]
fn integer_programs_are_solved_with_their_tree() {
    let mut s = Session::new();
    // maximize 5x + 4y subject to 6x + 5y <= 9: 15/2 with x = 3/2, and 5 in integers.
    let program =
        r#""objective":{"x":5,"y":4},"constraints":[[{"x":6,"y":5},"<=",9]],"maximize":true"#;
    let solve = |more: &str| format!(r#"{{"op":"linear_program",{program}{more}}}"#);
    let relaxed = ok(&mut s, &solve(""));
    assert_eq!(text(relaxed.at("objective")), "15/2");
    assert_eq!(relaxed.at("tree"), &Json::Null);
    let whole = ok(&mut s, &solve(r#","integers":["x",1]"#));
    assert_eq!(text(whole.at("objective")), "5/1");
    assert_eq!(
        whole.at("by_name").at("x").to_text(),
        r#"{"x":"1/1","y":"0/1"}"#
    );
    let tree = whole.at("tree").to_text();
    let root = r#"[{"kind":"branch","variable":0,"at":"1/1","children":[1,"#;
    assert!(tree.starts_with(root), "{tree}");
    assert!(
        tree.contains(r#"{"kind":"infeasible","duals":{"0":""#),
        "{tree}"
    );
    let nodes = int(whole.at("stats").at("nodes"));
    let budget = |max: i128| solve(&format!(r#","integers":[0,1],"max_nodes":{max}"#));
    assert_eq!(ok(&mut s, &budget(nodes)), whole);
    let e = err(&mut s, &budget(1));
    assert_eq!(name(&e), "ConvergenceError");
    assert_eq!(int(e.at("iterations")), 1);
    assert_eq!(text(e.at("bound")), "15/2");
    assert_eq!(text(e.at("best_objective")), "5/1");
    assert_eq!(e.at("best_x").to_text(), r#"["1/1","0/1"]"#);
    let e = err(&mut s, &budget(0));
    for key in ["best_objective", "best_x", "bound"] {
        assert_eq!(e.at(key), &Json::Null);
    }

    // The same under a handle, with integers that are declared later.
    let made = ok(&mut s, &format!(r#"{{"op":"lp_create",{program}}}"#));
    let handle = int(made.at("program"));
    let update = |more: &str| format!(r#"{{"op":"lp_update","program":{handle},{more}}}"#);
    ok(&mut s, &update(r#""integers":{"x":true,"1":true}"#));
    let run = format!(r#"{{"op":"lp_solve","program":{handle}}}"#);
    assert_eq!(ok(&mut s, &run), whole);
    ok(
        &mut s,
        &update(r#""add_variables":{"z":[3,0,"5/2"]},"integers":{"x":false,"y":false,"z":true}"#),
    );
    assert_eq!(text(ok(&mut s, &run).at("objective")), "27/2");
    for (bad, class) in [
        (update(r#""integers":{"x":1}"#), "RequestError"),
        (update(r#""integers":["x"]"#), "RequestError"),
        (update(r#""integers":{"w":true}"#), "RequestError"),
        (update(r#""integers":{"3":true}"#), "InvalidValueError"),
        (solve(r#","integers":[2]"#), "InvalidValueError"),
        (solve(r#","integers":["w"]"#), "RequestError"),
        (solve(r#","integers":[true]"#), "RequestError"),
        (
            solve(r#","integers":["x"],"cost_ranges":["x"]"#),
            "InvalidValueError",
        ),
    ] {
        assert_eq!(name(&err(&mut s, &bad)), class, "{bad}");
    }
}

/// The basis of a result, as the field of a request.
fn basis(result: &Json) -> String {
    result.at("basis").to_text()
}

fn pivots(result: &Json) -> i128 {
    let stats = result.at("stats");
    int(stats.at("float_pivots")) + int(stats.at("exact_pivots"))
}

#[test]
fn linear_programs_are_changed_and_solved_again() {
    let mut s = Session::new();
    // maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, 0 <= x <= 3, y >= 0
    let program = |rhs: &str| {
        format!(
            r#""objective":[3,2],"constraints":[[[1,1],"<=",{rhs}],[{{"0":1,"1":3}},"<=",9]],
               "bounds":[[0,3],[0,null]],"maximize":true"#
        )
    };
    let solve =
        |rhs: &str, more: &str| format!(r#"{{"op":"linear_program",{}{more}}}"#, program(rhs));
    let first = ok(&mut s, &solve("4", ""));
    assert!(pivots(&first) > 0);
    assert_eq!(basis(&first), r#"{"variables":"UB","constraints":"UB"}"#);
    // The budget of pivots: enough of them change nothing, one less ends the call.
    let budget = |max: i128| solve("4", &format!(r#","max_pivots":{max}"#));
    assert_eq!(ok(&mut s, &budget(pivots(&first))), first);
    let e = err(&mut s, &budget(pivots(&first) - 1));
    assert_eq!(name(&e), "ConvergenceError");
    assert_eq!(int(e.at("iterations")), pivots(&first) - 1);
    assert_eq!(name(&err(&mut s, &budget(-1))), "RequestError");
    let exact = ok(&mut s, &solve("4", r#","float_guidance":false"#));
    for (answer, solves) in [(&first, 0), (&exact, 1)] {
        assert_eq!(int(answer.at("stats").at("exact_solves")), solves);
        assert_eq!(int(answer.at("stats").at("refinements")), 0);
    }
    // The program at hand counts, not the one that the basis is from.
    let from = format!(r#","basis":{}"#, basis(&first));
    let warm = ok(&mut s, &solve("5", &from));
    assert_eq!((text(warm.at("objective")), pivots(&warm)), ("13/1", 0));
    let other = ok(&mut s, &solve("\"1/2\"", &from));
    let fresh = ok(&mut s, &solve("\"1/2\"", ""));
    assert_eq!(text(other.at("objective")), "3/2");
    assert_eq!(other.at("objective"), fresh.at("objective"));

    // The same program under a handle.
    let made = ok(&mut s, &format!(r#"{{"op":"lp_create",{}}}"#, program("4")));
    assert_eq!(
        made.to_text(),
        r#"{"program":1,"variable_count":2,"constraint_count":2}"#
    );
    assert_eq!((s.live_handles(), s.live_programs()), ((0, 0), 1));
    assert_eq!(int(ok(&mut s, r#"{"op":"handles"}"#).at("programs")), 1);
    assert_eq!(ok(&mut s, r#"{"op":"lp_solve","program":1}"#), first);
    let changed = ok(
        &mut s,
        r#"{"op":"lp_update","program":{"$int":"1"},"rhs":{"0":5},"costs":{"1":"5/2"},"bounds":{"0":[1,2]}}"#,
    );
    assert_eq!(changed, made);
    let again = format!(r#"{{"op":"lp_solve","program":1{from}}}"#);
    // x + 3y <= 9 is what limits y next to x = 2.
    let now = ok(&mut s, &again);
    assert_eq!(now.at("x").to_text(), r#"["2/1","7/3"]"#);
    assert_eq!(text(now.at("objective")), "71/6");
    // A request that fails changes nothing, wherever it fails.
    for (bad, class) in [
        (r#""costs":{"0":9},"rhs":{"2":1}"#, "InvalidValueError"),
        (r#""costs":{"0":9,"2":1}"#, "InvalidValueError"),
        (
            r#""costs":{"0":9},"bounds":{"1":[2,1]}"#,
            "InvalidValueError",
        ),
        (r#""costs":{"0":9},"bounds":{"1":3}"#, "RequestError"),
        (r#""costs":{"0":9},"rhs":[1]"#, "RequestError"),
        (r#""costs":{"0":9,"y":1}"#, "RequestError"),
        // Another way to write a position could name one that the object has already.
        (r#""costs":{"0":9,"01":1}"#, "RequestError"),
        (r#""costs":{"0":9,"+1":1}"#, "RequestError"),
        (r#""costs":{"0":9},"right":{}"#, "RequestError"),
        (r#""costs":{"0":9},"add_variables":[[1,0]]"#, "RequestError"),
        (
            r#""costs":{"0":9},"add_variables":[[1,2,1]]"#,
            "InvalidValueError",
        ),
        (
            r#""costs":{"0":9},"add_constraints":[[[1],"<=",1]]"#,
            "RequestError",
        ),
        (
            r#""costs":{"0":9},"add_constraints":[[{"2":1},"<=",1]]"#,
            "InvalidValueError",
        ),
        (
            r#""costs":{"0":9},"add_constraints":[[{"01":1},"<=",1]]"#,
            "RequestError",
        ),
    ] {
        let e = err(
            &mut s,
            &format!(r#"{{"op":"lp_update","program":1,{bad}}}"#),
        );
        assert_eq!(name(&e), class, "{bad}: {}", e.to_text());
        assert_eq!(ok(&mut s, &again), now, "{bad}");
    }
    // It grows, and the last basis still serves.
    let grown = ok(
        &mut s,
        r#"{"op":"lp_update","program":1,"add_variables":[[4,0,1]],
            "add_constraints":[[[1,1,2],"<=",4],[{"2":1,"0":-1},"<=",0]]}"#,
    );
    assert_eq!(
        grown.to_text(),
        r#"{"program":1,"variable_count":3,"constraint_count":4}"#
    );
    let warm = ok(
        &mut s,
        &format!(r#"{{"op":"lp_solve","program":1,"basis":{}}}"#, basis(&now)),
    );
    let fresh = ok(
        &mut s,
        r#"{"op":"lp_solve","program":1,"float_guidance":false}"#,
    );
    assert_eq!(warm.at("objective"), fresh.at("objective"));
    for (bad, class) in [
        (
            r#"{"variables":"BBBB","constraints":""}"#,
            "InvalidValueError",
        ),
        (
            r#"{"variables":"BX","constraints":""}"#,
            "InvalidValueError",
        ),
        (r#"{"variables":"BB"}"#, "RequestError"),
        (
            r#"{"variables":"","constraints":"","rows":""}"#,
            "RequestError",
        ),
        (r#""BB""#, "RequestError"),
    ] {
        let e = err(
            &mut s,
            &format!(r#"{{"op":"lp_solve","program":1,"basis":{bad}}}"#),
        );
        assert_eq!(name(&e), class, "{bad}: {}", e.to_text());
    }
    // A program is a handle of its own kind.
    for request in [
        r#"{"op":"lp_solve","program":2}"#,
        r#"{"op":"lp_update","program":"1"}"#,
        r#"{"op":"info","snapshot":1}"#,
        r#"{"op":"release","indexes":[1]}"#,
        r#"{"op":"release","programs":[1,2]}"#,
    ] {
        assert_eq!(name(&err(&mut s, request)), "HandleError", "{request}");
    }
    let released = ok(&mut s, r#"{"op":"release","programs":[1]}"#);
    assert_eq!((int(released.at("released")), s.live_programs()), (1, 0));
    let live = ok(&mut s, r#"{"op":"handles"}"#);
    assert_eq!(live.to_text(), r#"{"snapshots":0,"indexes":0}"#);
}

#[test]
fn linear_programs_have_names_and_ranges() {
    let mut s = Session::new();
    // maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, 0 <= x <= 3, y >= 0
    let plain = r#""objective":[3,2],"constraints":[[[1,1],"<=",4],[[1,3],"<=",9]],
        "bounds":[[0,3],[0,null]],"maximize":true"#;
    let named = r#""objective":{"x":3,"y":2},"maximize":true,"bounds":{"x":[0,3]},
        "constraints":{"sum":[{"x":1,"1":1},"<=",4],"rest":[[1,3],"<=",9]}"#;
    let asked = r#","rhs_ranges":[0,{"$int":"1"}],"cost_ranges":[1,0]"#;
    let by_name = r#","rhs_ranges":["sum","rest"],"cost_ranges":["y","x"]"#;
    let solve = |program: &str, more: &str| format!(r#"{{"op":"linear_program",{program}{more}}}"#);
    let first = ok(&mut s, &solve(plain, asked));
    assert_eq!(
        first.at("rhs_ranges").to_text(),
        r#"[["3/1","5/1"],["6/1",null]]"#
    );
    assert_eq!(
        first.at("cost_ranges").to_text(),
        r#"[["0/1","3/1"],["2/1",null]]"#
    );
    // The names change nothing about the answer and add to it.
    let second = ok(&mut s, &solve(named, by_name));
    for key in [
        "status",
        "objective",
        "x",
        "duals",
        "reduced_costs",
        "basis",
        "stats",
        "rhs_ranges",
        "cost_ranges",
    ] {
        assert_eq!(first.at(key), second.at(key), "{key}");
    }
    assert_eq!(
        second.at("by_name").to_text(),
        r#"{"x":{"x":"3/1","y":"1/1"},"duals":{"sum":"2/1","rest":"0/1"},"reduced_costs":{"x":"1/1","y":"0/1"},"ray":{}}"#
    );
    // Only what is asked for, and only what has a name; a key like a tag is escaped.
    let text_of = ok(&mut s, &solve(plain, "")).to_text();
    assert!(!text_of.contains("by_name") && !text_of.contains("ranges"));
    let tagged = ok(
        &mut s,
        r#"{"op":"linear_program","objective":{"$map":{"$int":1}},"constraints":[[[1],">=",2]]}"#,
    );
    let tagged = tagged.at("by_name");
    assert_eq!(tagged.at("x").to_text(), r#"{"$map":{"$int":"2/1"}}"#);
    assert_eq!(tagged.at("duals").to_text(), "{}");
    let infeasible = ok(
        &mut s,
        r#"{"op":"linear_program","objective":[1],"constraints":[[[1],"<=",-1]],"rhs_ranges":[0]}"#,
    );
    assert_eq!(infeasible.at("rhs_ranges"), &Json::Null);

    // Under a handle, with names and positions side by side.
    ok(&mut s, &format!(r#"{{"op":"lp_create",{named}}}"#));
    ok(
        &mut s,
        r#"{"op":"lp_update","program":1,"rhs":{"sum":5},"costs":{"y":"5/2"},"bounds":{"x":[1,2]},
            "add_variables":{"z":[4,0,1]},"add_constraints":{"new":[{"z":2,"x":-1},"<=",0]}}"#,
    );
    let grown = ok(
        &mut s,
        r#"{"op":"lp_solve","program":1,"rhs_ranges":["new"]}"#,
    );
    let same = ok(
        &mut s,
        r#"{"op":"linear_program","objective":[3,"5/2",4],"maximize":true,
            "constraints":[[[1,1,0],"<=",5],[[1,3,0],"<=",9],[[-1,0,2],"<=",0]],
            "bounds":[[1,2],[0,null],[0,1]],"rhs_ranges":[2]}"#,
    );
    for key in ["x", "duals", "rhs_ranges"] {
        assert_eq!(grown.at(key), same.at(key), "{key}");
    }
    for (bad, class) in [
        (r#""costs":{"w":1}"#, "RequestError"),
        (r#""costs":{"sum":1}"#, "RequestError"),
        (r#""costs":{"x":1,"0":1}"#, "RequestError"),
        (r#""rhs":{"sum":1,"0":1}"#, "RequestError"),
        (r#""add_variables":{"7":[1,0,1]}"#, "RequestError"),
        (r#""add_variables":{"x":[1,0,1]}"#, "InvalidValueError"),
        (
            r#""add_constraints":{"sum":[[1,1,1],"<=",1]}"#,
            "InvalidValueError",
        ),
        (
            r#""add_constraints":[[{"x":1,"0":1},"<=",1]]"#,
            "InvalidValueError",
        ),
    ] {
        let request = format!(r#"{{"op":"lp_update","program":1,{bad}}}"#);
        let e = err(&mut s, &request);
        assert_eq!(name(&e), class, "{bad}: {}", e.to_text());
    }
    for (bad, class) in [
        (r#""rhs_ranges":[3]"#, "InvalidValueError"),
        (r#""rhs_ranges":[-1]"#, "RequestError"),
        (r#""rhs_ranges":["x"]"#, "RequestError"),
        (r#""cost_ranges":[1.5]"#, "RequestError"),
        (r#""cost_ranges":"x""#, "RequestError"),
    ] {
        let e = err(&mut s, &format!(r#"{{"op":"lp_solve","program":1,{bad}}}"#));
        assert_eq!(name(&e), class, "{bad}: {}", e.to_text());
    }
    let e = err(
        &mut s,
        r#"{"op":"linear_program","objective":{"x":1},"bounds":{"1":[0,1]}}"#,
    );
    assert_eq!(name(&e), "InvalidValueError");
}

#[test]
fn flows_start_from_an_earlier_answer() {
    let mut s = Session::new();
    let h = create(&mut s, false, &EDGES);
    let flow = |start: &str| {
        format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow","args":{{
                "commodities":[["a","f",3],["b","e","3/2"]],"objective":"max_concurrent"{start}}}}}"#
        )
    };
    let fresh = ok(&mut s, &flow(""));
    assert_eq!(int(fresh.at("stats").at("start_columns")), 0);
    let start = format!(r#","start":{}"#, fresh.to_text());
    let warm = ok(&mut s, &flow(&start));
    assert!(int(warm.at("stats").at("start_columns")) > 0);
    assert_eq!(warm.at("value"), fresh.at("value"));
    assert_eq!(warm.at("bound"), warm.at("value"));
    // Paths of nodes that are not there cost nothing but time.
    let other = ok(&mut s, &flow(r#","start":{"flows":[[["a","q","1/1"]]]}"#));
    assert_eq!(other.at("value"), fresh.at("value"));
    assert_eq!(int(other.at("stats").at("start_columns")), 0);
    for bad in [
        "[]",
        "{}",
        r#"{"flows":[["a"]]}"#,
        r#"{"flows":[[["a","b"]]]}"#,
        r#"{"flows":[[["a","b","x"]]]}"#,
        r#"{"flows":[[]],"typo_field":999}"#,
        r#"{"flows":[[]],"objective":1}"#,
        r#"{"flows":[[]],"status":12345}"#,
        r#"{"flows":[[]],"value":"x"}"#,
        r#"{"flows":[[]],"bound":[]}"#,
        r#"{"flows":[[]],"routed":"1/1"}"#,
        r#"{"flows":[[]],"potentials":[true]}"#,
        r#"{"flows":[[]],"lengths":[["a","b"]]}"#,
        r#"{"flows":[[]],"stats":[]}"#,
        r#"{"flows":[[]],"stats":{"rounds":-1}}"#,
        r#"{"flows":[[]],"stats":{"turns":1}}"#,
    ] {
        let e = err(&mut s, &flow(&format!(r#","start":{bad}"#)));
        assert_eq!(name(&e), "RequestError", "{bad}");
    }
}

#[test]
fn the_counts_of_a_plan_keep_all_their_digits() {
    let safe = (1 << 53) - 1;
    let inner = PlanStep {
        rows: Some(safe),
        tried: Some(u64::MAX),
        ..PlanStep::default()
    };
    let step = PlanStep {
        estimate: Some(safe + 1),
        steps: vec![inner],
        ..PlanStep::default()
    };
    let Json::Arr(steps) = crate::api::steps_json(&[step]) else {
        panic!("steps")
    };
    let text = |j: &Json| j.to_text();
    assert_eq!(
        text(steps[0].at("estimate")),
        r#"{"$int":"9007199254740992"}"#
    );
    assert_eq!(text(steps[0].at("rows")), "null");
    let Json::Arr(inner) = steps[0].at("steps") else {
        panic!("steps")
    };
    assert_eq!(text(inner[0].at("rows")), "9007199254740991");
    assert_eq!(
        text(inner[0].at("tried")),
        r#"{"$int":"18446744073709551615"}"#
    );
}

#[test]
fn exact_inputs_take_tagged_floats() {
    let mut s = Session::new();
    let h = create(&mut s, false, &EDGES);
    let tag = |x: f64| format!(r#"{{"$float":"0x{:016x}"}}"#, x.to_bits());
    let program = |s: &mut Session, x: &dyn Fn(f64) -> String| {
        ok(
            s,
            &format!(
                r#"{{"op":"linear_program","objective":[{},{},{}],"maximize":true,
                    "constraints":[[[{},{},{}],"<=",{}],[{{"1":{}}},"<=",{}]],
                    "bounds":[[{},{}],[{},null],[{},{}]]}}"#,
                x(3.0),
                x(0.5),
                x(-0.0),
                x(1.0),
                x(1.0),
                x(-0.0),
                x(4.0),
                x(3.0),
                x(4.5),
                x(-0.0),
                x(3.0),
                x(-2.0),
                x(-0.0),
                x(-0.0),
            ),
        )
    };
    let tagged = program(&mut s, &tag);
    assert_eq!(tagged, program(&mut s, &|x| format!("{x:?}")));
    assert_eq!(text(tagged.at("objective")), "19/2");
    assert_eq!(tagged.at("x").to_text(), r#"["3/1","1/1","0/1"]"#);
    let single = ok(
        &mut s,
        &format!(
            r#"{{"op":"linear_program","objective":[1,1],"bounds":[{},{}]}}"#,
            tag(-0.0),
            tag(7.0)
        ),
    );
    assert_eq!(text(single.at("objective")), "0/1");
    let flow = |demand: &str| {
        format!(
            r#"{{"op":"run","snapshot":{h},"algorithm":"multicommodity_flow",
                "args":{{"commodities":[["a","f",{demand}]]}}}}"#
        )
    };
    let half = ok(&mut s, &flow(&tag(0.5)));
    assert_eq!(half, ok(&mut s, &flow(r#""1/2""#)));
    assert_eq!(text(half.at("value")), "1/2");
    let zero = ok(&mut s, &flow(&tag(-0.0)));
    assert_eq!(text(zero.at("value")), "0/1");
    for (bad, why) in [
        (r#"{"$float":"NaN"}"#, "must be finite"),
        (r#"{"$float":"inf"}"#, "must be finite"),
        (r#"{"$float":"-inf"}"#, "must be finite"),
        (r#"{"$float":"0x7ff8000000000042"}"#, "must be finite"),
        (r#"{"$float":"0.5"}"#, "invalid $float"),
        (r#"{"$float":0.5}"#, "must be a number"),
        (r#"{"$float":"NaN","x":1}"#, "must be a number"),
        (r#"{"$int":"+5"}"#, "invalid $int \"+5\""),
        (r#"{"$int":"01"}"#, "invalid $int \"01\""),
        (r#"{"$int":"-0"}"#, "invalid $int \"-0\""),
        (r#"{"$int":5}"#, "$int must hold a string, not an integer"),
    ] {
        for request in [
            flow(bad),
            format!(r#"{{"op":"linear_program","objective":[{bad}]}}"#),
            format!(
                r#"{{"op":"linear_program","objective":[1],"constraints":[[{{"0":1}},"<=",{bad}]]}}"#
            ),
            format!(r#"{{"op":"linear_program","objective":[1],"bounds":[[0,{bad}]]}}"#),
        ] {
            let e = err(&mut s, &request);
            assert_eq!(name(&e), "RequestError", "{request}");
            assert!(text(e.at("message")).contains(why), "{}", e.to_text());
        }
    }
}

/// An offset names the same step as its remainder.
#[test]
fn circulant_offsets_may_be_negative() {
    let mut s = Session::new();
    for (n, offsets, edges) in [
        (3, "[-1]", 3),
        (5, "[-7, 2]", 5),
        (5, "[-1, 2]", 10),
        (0, "[-1]", 0),
    ] {
        let created = ok(
            &mut s,
            &format!(
                r#"{{"op":"generate","generator":"circulant_graph","args":{{"n":{n},"offsets":{offsets}}}}}"#
            ),
        );
        let size = (int(created.at("nodes")), int(created.at("edges")));
        assert_eq!(size, (n, edges), "{offsets}");
    }
}

/// Valid arguments for every generator.
fn generator_args(name: &str) -> &'static str {
    match name {
        "empty_graph" | "star_graph" | "path_graph" => r#"{"n":4}"#,
        "complete_graph" => r#"{"n":4,"directed":true}"#,
        "cycle_graph" | "wheel_graph" => r#"{"n":5}"#,
        "complete_bipartite_graph" => r#"{"n1":2,"n2":3}"#,
        "complete_multipartite_graph" => r#"{"sizes":[1,2,3]}"#,
        "turan_graph" => r#"{"n":6,"r":2}"#,
        "circulant_graph" => r#"{"n":6,"offsets":[1,2]}"#,
        "grid_2d_graph" => r#"{"m":2,"n":3}"#,
        "hypercube_graph" | "ladder_graph" | "circular_ladder_graph" | "binomial_tree" => {
            r#"{"n":3}"#
        }
        "barbell_graph" => r#"{"m1":3,"m2":1}"#,
        "lollipop_graph" => r#"{"m":3,"n":2}"#,
        "balanced_tree" => r#"{"r":2,"h":2}"#,
        "full_rary_tree" => r#"{"r":2,"n":7}"#,
        "karate_club_graph" => r#"{"weighted":true}"#,
        "caveman_graph" | "connected_caveman_graph" => r#"{"l":2,"k":3}"#,
        "gnp_random_graph" => r#"{"n":10,"p":0.3,"seed":4}"#,
        "gnm_random_graph" => r#"{"n":10,"m":15,"directed":true}"#,
        "barabasi_albert_graph" => r#"{"n":10,"m":2}"#,
        "powerlaw_cluster_graph" => r#"{"n":10,"m":2,"p":0.3}"#,
        "watts_strogatz_graph" | "newman_watts_strogatz_graph" => r#"{"n":10,"k":4,"p":0.2}"#,
        "random_regular_graph" => r#"{"d":3,"n":6}"#,
        "stochastic_block_model" => r#"{"sizes":[3,3],"p":[[0.9,0.1],[0.1,0.9]]}"#,
        "planted_partition_graph" => r#"{"l":2,"k":3,"p_in":0.9,"p_out":0.1}"#,
        "random_geometric_graph" => r#"{"n":10,"radius":0.4}"#,
        "random_tournament" => r#"{"n":5}"#,
        "random_labeled_tree" => r#"{"n":6}"#,
        "havel_hakimi_graph" => r#"{"degree_sequence":[2,2,2]}"#,
        _ => "{}",
    }
}

/// The parameter names of the module-level function `name` in Python source or stubs (every
/// overload), in order, with `*` and `**` removed from variadic names.
fn python_parameters(source: &str, name: &str) -> Option<Vec<String>> {
    let pattern = format!("\ndef {name}(");
    let mut names: Vec<String> = Vec::new();
    let mut found = false;
    let mut rest = source;
    while let Some(start) = rest.find(&pattern) {
        let after = &rest[start + pattern.len()..];
        let (mut depth, mut item, mut end) = (0i32, String::new(), after.len());
        let mut items = Vec::new();
        for (i, c) in after.char_indices() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => {
                    end = i;
                    break;
                }
                ')' | ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    items.push(std::mem::take(&mut item));
                    continue;
                }
                _ => {}
            }
            item.push(c);
        }
        items.push(item);
        for item in items {
            let param = item.split([':', '=']).next().unwrap().trim();
            let param = param.trim_start_matches('*');
            if !param.is_empty() && param != "/" && !names.iter().any(|n| n == param) {
                names.push(param.to_string());
            }
        }
        found = true;
        rest = &after[end..];
    }
    found.then_some(names)
}

#[test]
fn algorithms_and_generators_take_the_python_argument_names() {
    let stubs = include_str!("../../../python/chronograph/_native.pyi");
    let analytics = include_str!("../../../python/chronograph/_analytics.py");
    // Documented differences (docs/wasm.md): the graph argument is the request's `snapshot`;
    // `kernighan_lin_bisection` takes one `side` instead of the `partition` pair, and
    // `is_isomorphic` the second graph as the handle `other` instead of `b`.
    let renamed = ["partition", "b"];
    let mut s = Session::new();
    let u = create(&mut s, false, &EDGES);
    let d = create(&mut s, true, &DAG);
    let mut checked = 0;
    for (algorithm, directed, args) in algorithm_cases(u) {
        let python = match algorithm {
            "triangles" => "_static_triangles",
            other => other,
        };
        let params = python_parameters(stubs, python)
            .or_else(|| python_parameters(analytics, python))
            .unwrap_or_else(|| panic!("{algorithm} is not in the Python stubs"));
        let Json::Obj(given) = parse(&args).unwrap() else {
            panic!()
        };
        let h = if directed { d } else { u };
        for param in params.iter().skip(1) {
            if renamed.contains(&param.as_str()) || given.iter().any(|(k, _)| k == param) {
                continue;
            }
            // `null` counts as an absent optional argument, so only an unknown name fails.
            let mut entries = given.clone();
            entries.push((param.clone(), Json::Null));
            let request = format!(
                r#"{{"op":"run","snapshot":{h},"algorithm":"{algorithm}","args":{}}}"#,
                Json::Obj(entries).to_text()
            );
            let reply = s.handle(&request);
            assert!(
                !reply.contains("unknown field request.args."),
                "{algorithm}: Python argument {param:?} is not accepted: {reply}"
            );
            checked += 1;
        }
    }
    for name in crate::library::GENERATORS {
        let params = python_parameters(stubs, name)
            .unwrap_or_else(|| panic!("{name} is not in the Python stubs"));
        let Json::Obj(given) = parse(generator_args(name)).unwrap() else {
            panic!()
        };
        for param in &params {
            if given.iter().any(|(k, _)| k == param) {
                continue;
            }
            let mut entries = given.clone();
            entries.push((param.clone(), Json::Null));
            let reply = s.handle(&format!(
                r#"{{"op":"generate","generator":"{name}","args":{}}}"#,
                Json::Obj(entries).to_text()
            ));
            assert!(
                !reply.contains("unknown field request.args."),
                "{name}: Python argument {param:?} is not accepted: {reply}"
            );
            checked += 1;
        }
    }
    assert!(
        checked > 150,
        "only {checked} optional arguments were probed"
    );
}

#[test]
fn every_generator_builds_a_graph() {
    let mut s = Session::new();
    for name in crate::library::GENERATORS {
        let request = format!(
            r#"{{"op":"generate","generator":"{name}","args":{}}}"#,
            generator_args(name)
        );
        let created = ok(&mut s, &request);
        assert!(int(created.at("nodes")) > 0, "{name}");
    }
    let karate = ok(
        &mut s,
        r#"{"op":"generate","generator":"karate_club_graph"}"#,
    );
    assert_eq!((int(karate.at("nodes")), int(karate.at("edges"))), (34, 78));
    let e = err(
        &mut s,
        r#"{"op":"generate","generator":"gnp_random_graph","args":{"n":5}}"#,
    );
    assert!(text(e.at("message")).contains("args.p"), "{}", e.to_text());
    let e = err(&mut s, r#"{"op":"generate","generator":"moebius"}"#);
    assert!(text(e.at("message")).contains("unknown generator"));
}
