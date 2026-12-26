//! `advance`: a stream of commits in one request, with indexes that follow every version.
//!
//! One request per commit and per index costs more in JSON than the work it asks for. `advance`
//! commits a list of entries, each of them a version of its own, and moves indexes through all
//! of those versions one by one, reporting what a caller would have read on the way.

use chronograph_core::{Error, ShortestPaths, Snapshot, UpdateMode};

use crate::api::{self, Index};
use crate::args::{Args, What};
use crate::convert::{ApiError, uint};
use crate::json::{Json, obj};

/// The last version of a stream and the indexes moved to it, each with the additional entries
/// of its summary.
pub(crate) struct Advanced {
    pub(crate) head: Snapshot,
    pub(crate) versions: usize,
    pub(crate) indexes: Vec<(Index, Vec<(String, Json)>)>,
}

/// An index on its way through the versions, and what it met there.
struct Follower<'a> {
    index: Index,
    incremental: u64,
    rebuild: u64,
    /// For shortest paths: labels written by all moves together, the watched nodes with their
    /// latest distances, and every change of one of these.
    changed_labels: u64,
    watched: Vec<(&'a str, Option<u128>)>,
    changes: Vec<Json>,
}

/// The distance of `node`, `None` when it is unreachable or not (any longer) in the graph.
fn distance(p: &ShortestPaths, node: &str) -> Result<Option<u128>, ApiError> {
    match p.distance_to(node) {
        Err(Error::NodeNotFound(_)) => Ok(None),
        other => Ok(other?),
    }
}

impl<'a> Follower<'a> {
    /// `index` moved to `start`, which must hold the watched nodes.
    fn new(index: &Index, watch: &[&'a str], start: &Snapshot) -> Result<Self, ApiError> {
        let index = index.at(start)?;
        let watched = match &index {
            Index::Paths(p) => watch
                .iter()
                .map(|&node| Ok((node, p.distance_to(node)?)))
                .collect::<Result<_, ApiError>>()?,
            _ => Vec::new(),
        };
        Ok(Follower {
            index,
            incremental: 0,
            rebuild: 0,
            changed_labels: 0,
            watched,
            changes: Vec::new(),
        })
    }

    /// Moves on to `target`, the version of entry `commit`.
    fn follow(&mut self, target: &Snapshot, commit: usize) -> Result<(), ApiError> {
        self.index = self.index.at(target)?;
        match self.index.mode() {
            UpdateMode::Rebuild => self.rebuild += 1,
            _ => self.incremental += 1,
        }
        if let Index::Paths(p) = &self.index {
            let changed = p.stats().changed_labels;
            self.changed_labels += changed;
            if changed > 0 {
                for (node, last) in &mut self.watched {
                    let now = distance(p, node)?;
                    if now != *last {
                        *last = now;
                        self.changes.push(Json::Arr(vec![
                            uint(commit as u128),
                            Json::Str((*node).to_string()),
                            now.map_or(Json::Null, uint),
                        ]));
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(self, watching: bool) -> (Index, Vec<(String, Json)>) {
        let n = |x: u64| uint(u128::from(x));
        let (inc, re) = (n(self.incremental), n(self.rebuild));
        let paths = matches!(self.index, Index::Paths(_));
        let moves = if paths {
            obj([
                ("incremental", inc),
                ("rebuild", re),
                ("changed_labels", n(self.changed_labels)),
            ])
        } else {
            obj([("incremental", inc), ("rebuild", re)])
        };
        let mut extra = vec![("moves".to_string(), moves)];
        if paths && watching {
            extra.push(("watched".to_string(), Json::Arr(self.changes)));
        }
        (self.index, extra)
    }
}

/// `advance`: commits every entry of `commits` (`{edits, message, timestamp}`) in turn on
/// `parent` and moves `indexes` through each new version. `watch` lists nodes whose distance
/// the shortest-path indexes report whenever it changes.
pub(crate) fn advance(
    a: &Args<'_>,
    parent: Snapshot,
    indexes: &[&Index],
) -> Result<Advanced, ApiError> {
    let Json::Arr(commits) = a.req("commits")? else {
        return Err(ApiError::request(format!(
            "{} must be an array",
            a.field("commits")
        )));
    };
    let watch = a.opt_strings("watch")?.unwrap_or_default();
    if !watch.is_empty() && !indexes.iter().any(|i| matches!(i, Index::Paths(_))) {
        return Err(ApiError::request(format!(
            "{} needs a shortest_paths index among the indexes",
            a.field("watch")
        )));
    }
    let mut followers = indexes
        .iter()
        .map(|i| Follower::new(i, &watch, &parent))
        .collect::<Result<Vec<_>, _>>()?;
    let mut g = parent.branch();
    let mut head = parent;
    for (i, entry) in commits.iter().enumerate() {
        let mut step = || {
            let c = Args::new(entry, What::Commit(i))?;
            api::edit(&mut g, &c, Some(i))?;
            let (message, t) = (c.str_or("message", "")?, c.opt_i64("timestamp")?);
            c.finish()?;
            let version = api::commit(&mut g, message, t)?;
            for f in &mut followers {
                f.follow(&version, i)?;
            }
            Ok(version)
        };
        head = step().map_err(|e: ApiError| e.with("commit", uint(i as u128)))?;
    }
    Ok(Advanced {
        head,
        versions: commits.len(),
        indexes: followers
            .into_iter()
            .map(|f| f.finish(!watch.is_empty()))
            .collect(),
    })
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

    fn list(j: &Json) -> &[Json] {
        match j {
            Json::Arr(items) => items,
            other => panic!("expected an array, got {}", other.to_text()),
        }
    }

    fn int(j: &Json) -> i128 {
        match j {
            Json::Int(i) => *i,
            other => panic!("expected an integer, got {}", other.to_text()),
        }
    }

    /// A ring a-b-c-d-e-f of weight 5 with a chord a-d; handle 1.
    fn ring(s: &mut Session) {
        let nodes = "abcdef"
            .chars()
            .map(|n| format!(r#"{{"op":"add_node","id":"{n}"}}"#));
        let edges = ["ab", "bc", "cd", "de", "ef", "af", "ad"].map(|e| {
            let (u, v) = e.split_at(1);
            format!(r#"{{"op":"add_edge","u":"{u}","v":"{v}","weight":5}}"#)
        });
        let edits: Vec<String> = nodes.chain(edges).collect();
        let r = ok(
            s,
            &format!(
                r#"{{"op":"create","directed":false,"message":"ring","timestamp":0,"edits":[{}]}}"#,
                edits.join(",")
            ),
        );
        assert_eq!(int(r.at("snapshot")), 1);
    }

    /// Entries of a stream that raises, lowers, removes and restores links of the ring; some
    /// hold several edits, one holds none.
    fn stream() -> Vec<String> {
        (0..40u64)
            .map(|i| {
                let (u, v) = [("a", "b"), ("c", "d"), ("a", "d"), ("e", "f")][i as usize % 4];
                let weight = 1 + (i * 7) % 11;
                let edits = match i % 10 {
                    3 => r#"[{"op":"remove_edge","u":"b","v":"c"}]"#.to_string(),
                    7 => format!(
                        r#"[{{"op":"add_edge","u":"b","v":"c","weight":{weight}}},{{"op":"set_weight","u":"{u}","v":"{v}","weight":{weight}}}]"#
                    ),
                    9 => "[]".to_string(),
                    _ => format!(r#"[{{"op":"set_weight","u":"{u}","v":"{v}","weight":{weight}}}]"#),
                };
                format!(r#"{{"edits":{edits},"message":"m{i}","timestamp":{i}}}"#)
            })
            .collect()
    }

    const KINDS: [&str; 7] = [
        r#""kind":"shortest_paths","source":"a","policy":"dynamic""#,
        r#""kind":"shortest_paths","source":"e""#,
        r#""kind":"components","policy":"dynamic""#,
        r#""kind":"datalog","program":"n(X) :- edge(X, \"c\", W).","policy":"dynamic""#,
        r#""kind":"standing_query","query":"MATCH (x)-[r]-(y) WHERE weight(r) > 6 RETURN id(x), id(y)""#,
        r#""kind":"pagerank""#,
        r#""kind":"shortest_paths","source":"c","policy":"dynamic","direction":"reverse""#,
    ];

    fn without_handle(j: &Json) -> Vec<(String, Json)> {
        match j {
            Json::Obj(entries) => entries
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "index" | "snapshot" | "version" | "parent"))
                .cloned()
                .collect(),
            other => panic!("expected an object, got {}", other.to_text()),
        }
    }

    #[test]
    fn advance_equals_one_request_per_commit_and_index() {
        let (mut one, mut all) = (Session::new(), Session::new());
        for s in [&mut one, &mut all] {
            ring(s);
            for kind in KINDS {
                ok(s, &format!(r#"{{"op":"index","snapshot":1,{kind}}}"#));
            }
        }
        // Commit by commit: every index is read at every version.
        let (mut head, mut indexes) = (1, (2..9).collect::<Vec<i128>>());
        let mut watched = vec![Vec::new(); KINDS.len()];
        let mut moves = vec![[0i128; 3]; KINDS.len()];
        let mut last = Json::Null;
        let mut summaries = Vec::new();
        let paths = |i: usize| KINDS[i].contains("shortest_paths");
        let read = |s: &mut Session, index: i128, node: &str| {
            let r = ok(
                s,
                &format!(r#"{{"op":"index_read","index":{index},"node":"{node}"}}"#),
            );
            r.at("distance").clone()
        };
        for (i, entry) in stream().iter().enumerate() {
            let request = format!(r#"{{"op":"commit","parent":{head},{}"#, &entry[1..]);
            last = ok(&mut one, &request);
            head = int(last.at("snapshot"));
            summaries.clear();
            for (k, index) in indexes.iter_mut().enumerate() {
                let r = ok(
                    &mut one,
                    &format!(r#"{{"op":"index_at","index":{index},"snapshot":{head}}}"#),
                );
                let old = std::mem::replace(index, int(r.at("index")));
                let rebuilt = r.at("mode") == &Json::Str("rebuild".into());
                moves[k][usize::from(rebuilt)] += 1;
                if paths(k) {
                    moves[k][2] += int(r.at("stats").at("changed_labels"));
                    for node in ["d", "f"] {
                        let now = read(&mut one, *index, node);
                        if now != read(&mut one, old, node) {
                            watched[k].push(format!(r#"[{i},"{node}",{}]"#, now.to_text()));
                        }
                    }
                }
                summaries.push(r);
            }
        }
        // The same stream in three requests, one of them without commits.
        let entries = stream();
        let (mut parent, mut handles) = (1, (2..9).collect::<Vec<i128>>());
        let mut seen = vec![Vec::new(); KINDS.len()];
        let mut sums = vec![[0i128; 3]; KINDS.len()];
        let mut done = 0;
        for part in [&entries[..13], &entries[13..13], &entries[13..]] {
            let list_of = handles.iter().map(ToString::to_string).collect::<Vec<_>>();
            let r = ok(
                &mut all,
                &format!(
                    r#"{{"op":"advance","parent":{parent},"commits":[{}],"indexes":[{}],"watch":["d","f"]}}"#,
                    part.join(","),
                    list_of.join(",")
                ),
            );
            assert_eq!(int(r.at("versions")), part.len() as i128);
            for (k, x) in list(r.at("indexes")).iter().enumerate() {
                handles[k] = int(x.at("index"));
                let m = x.at("moves");
                sums[k][0] += int(m.at("incremental"));
                sums[k][1] += int(m.at("rebuild"));
                assert_eq!(m.get("changed_labels").is_some(), paths(k));
                assert_eq!(x.get("watched").is_some(), paths(k));
                if paths(k) {
                    sums[k][2] += int(m.at("changed_labels"));
                    for c in list(x.at("watched")) {
                        let [Json::Int(i), node, d] = list(c) else {
                            panic!("a change is [commit, node, distance]")
                        };
                        let (i, node, d) = (i + done, node.to_text(), d.to_text());
                        seen[k].push(format!("[{i},{node},{d}]"));
                    }
                }
            }
            done += part.len() as i128;
            parent = int(r.at("snapshot"));
        }
        assert_eq!(seen, watched);
        assert!(watched[0].len() > 5 && !watched[6].is_empty());
        assert_eq!(sums, moves);
        let history = |s: &mut Session, h: i128| {
            let r = ok(s, &format!(r#"{{"op":"history","snapshot":{h}}}"#));
            list(&r)
                .iter()
                .map(|e| (e.at("message").clone(), e.at("timestamp").clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(history(&mut one, head), history(&mut all, parent));
        assert_eq!(history(&mut all, parent).len(), 41);
        let info = ok(&mut all, &format!(r#"{{"op":"info","snapshot":{parent}}}"#));
        assert_eq!(without_handle(&info), without_handle(&last));
        for (k, h) in handles.iter().enumerate() {
            let get = |s: &mut Session, h: i128| {
                let relation = if k == 3 { r#","relation":"n""# } else { "" };
                ok(
                    s,
                    &format!(r#"{{"op":"index_read","index":{h}{relation}}}"#),
                )
            };
            assert_eq!(get(&mut all, *h), get(&mut one, indexes[k]), "{}", KINDS[k]);
            // The summary is that of `index_at` to the last version, plus what is above.
            let a = ok(
                &mut all,
                &format!(r#"{{"op":"index_at","index":{h},"snapshot":{parent}}}"#),
            );
            assert_eq!(without_handle(&a), without_handle(&summaries[k]));
        }
    }

    #[test]
    fn indexes_of_an_ancestor_join_the_stream_at_the_parent() {
        let mut s = Session::new();
        ring(&mut s);
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"shortest_paths","source":"a"}"#,
        );
        ok(
            &mut s,
            r#"{"op":"commit","parent":1,"edits":[{"op":"set_weight","u":"a","v":"d","weight":2}]}"#,
        );
        // Without entries the result is the parent itself, and nothing is moved through.
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":3,"commits":[],"indexes":[2],"watch":["d"]}"#,
        );
        assert_eq!((int(r.at("versions")), int(r.at("depth"))), (0, 1));
        let x = &list(r.at("indexes"))[0];
        assert_eq!(x.at("version"), r.at("version"));
        assert_eq!(x.at("watched").to_text(), "[]");
        let moves = r#"{"incremental":0,"rebuild":0,"changed_labels":0}"#;
        assert_eq!(x.at("moves").to_text(), moves);
        // Without `watch` there is no `watched`, without `indexes` an empty list.
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":3,"commits":[{}],"indexes":[2],"digest":false}"#,
        );
        assert!(list(r.at("indexes"))[0].get("watched").is_none());
        assert_eq!((r.at("digest"), int(r.at("depth"))), (&Json::Null, 2));
        let r = ok(&mut s, r#"{"op":"advance","parent":3,"commits":[{}]}"#);
        assert_eq!(r.at("indexes").to_text(), "[]");
    }

    #[test]
    fn a_watched_node_that_is_cut_off_or_leaves_has_no_distance() {
        let mut s = Session::new();
        ring(&mut s);
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"shortest_paths","source":"a","policy":"dynamic"}"#,
        );
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"watch":["e"],"commits":[
                {"edits":[{"op":"remove_edge","u":"d","v":"e"}]},
                {"edits":[{"op":"remove_edge","u":"e","v":"f"}]},
                {"edits":[{"op":"remove_node","id":"e"}]},
                {"edits":[{"op":"add_node","id":"e"}]},
                {"edits":[{"op":"add_edge","u":"e","v":"b","weight":18446744073709551615}]}]}"#,
        );
        assert_eq!(
            list(r.at("indexes"))[0].at("watched").to_text(),
            r#"[[1,"e",null],[4,"e",{"$int":"18446744073709551620"}]]"#
        );
        // The source must stay.
        let e = err(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"commits":[{},{"edits":[{"op":"remove_node","id":"a"}]}]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("SourceMissingError".into()));
        assert_eq!(int(e.at("commit")), 1);
    }

    #[test]
    fn a_rejected_stream_names_the_place_and_registers_nothing() {
        let mut s = Session::new();
        ring(&mut s);
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"shortest_paths","source":"a"}"#,
        );
        ok(&mut s, r#"{"op":"index","snapshot":1,"kind":"components"}"#);
        ok(&mut s, r#"{"op":"create"}"#);
        let before = s.live_handles();
        let mut fails = |fields: &str, name: &str, message: &str| {
            let e = err(&mut s, &format!(r#"{{"op":"advance",{fields}}}"#));
            let text = e.at("message").to_text();
            assert_eq!(e.at("name"), &Json::Str(name.into()), "{text}");
            assert!(text.contains(message), "{text}");
            e
        };
        let e = fails(
            r#""parent":1,"commits":[{},{"edits":[{"op":"add_node","id":"x"},{"op":"add_node","id":"a"}]}]"#,
            "NodeExistsError",
            "a",
        );
        assert_eq!((int(e.at("commit")), int(e.at("index"))), (1, 1));
        let request = [
            (r#""parent":1"#, "missing field request.commits"),
            (
                r#""parent":1,"commits":{}"#,
                "request.commits must be an array",
            ),
            (
                r#""parent":1,"commits":[[]]"#,
                "commits[0] must be an object",
            ),
            (
                r#""parent":1,"commits":[{},{"edit":[]}]"#,
                "unknown field commits[1].edit",
            ),
            (
                r#""parent":1,"commits":[{"edits":3}]"#,
                "commits[0].edits must be an array",
            ),
            (
                r#""parent":1,"commits":[{"edits":[1]}]"#,
                "commits[0].edits[0] must be an object",
            ),
            (
                r#""parent":1,"commits":[{"edits":[{"op":"set_weight","u":"a","v":"b","weight":-1}]}]"#,
                "commits[0].edits[0].weight must be an unsigned 64-bit integer",
            ),
            (
                r#""parent":1,"commits":[{"edits":[{"op":"flip"}]}]"#,
                "commits[0].edits[0]: unknown edit",
            ),
            (
                r#""parent":1,"commits":[],"wtach":[]"#,
                "unknown field request.wtach",
            ),
            (
                r#""parent":1,"commits":[],"watch":["a"]"#,
                "needs a shortest_paths index",
            ),
            (
                r#""parent":1,"commits":[],"indexes":[3],"watch":["a"]"#,
                "needs a shortest_paths index",
            ),
        ];
        for (fields, message) in request {
            fails(fields, "RequestError", message);
        }
        fails(
            r#""parent":9,"commits":[]"#,
            "HandleError",
            "request.parent",
        );
        fails(
            r#""parent":1,"commits":[],"indexes":[2,1]"#,
            "HandleError",
            "indexes[1]",
        );
        fails(
            r#""parent":1,"commits":[],"indexes":[2,2]"#,
            "HandleError",
            "listed twice",
        );
        fails(
            r#""parent":1,"commits":[],"indexes":[2],"watch":["zz"]"#,
            "NodeNotFoundError",
            "zz",
        );
        fails(
            r#""parent":4,"commits":[],"indexes":[2]"#,
            "LineageError",
            "",
        );
        let e = fails(
            r#""parent":1,"commits":[{"timestamp":5},{"timestamp":4}]"#,
            "InvalidValueError",
            "timestamp",
        );
        assert_eq!(int(e.at("commit")), 1);
        assert_eq!(s.live_handles(), before);
    }

    #[test]
    fn a_history_is_cut_and_indexes_move_on() {
        let mut s = Session::new();
        ring(&mut s);
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"shortest_paths","source":"a","policy":"dynamic"}"#,
        );
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"commits":[
                {"edits":[{"op":"set_weight","u":"a","v":"b","weight":1}],"message":"last","timestamp":7}]}"#,
        );
        let cut = ok(&mut s, r#"{"op":"without_history","snapshot":3}"#);
        assert_eq!(int(cut.at("snapshot")), 5);
        assert_eq!(cut.at("digest"), r.at("digest"));
        assert_eq!((cut.at("parent"), int(cut.at("depth"))), (&Json::Null, 0));
        assert_eq!(cut.at("message"), &Json::Str("last".into()));
        assert_eq!(int(cut.at("timestamp")), 7);
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":5,"indexes":[4],"watch":["c"],"commits":[
                {"edits":[{"op":"set_weight","u":"b","v":"c","weight":1}]}]}"#,
        );
        assert_eq!(int(r.at("depth")), 1);
        assert_eq!(
            list(r.at("indexes"))[0].at("watched").to_text(),
            r#"[[0,"c",2]]"#
        );
        // An index of an older version has no way across, and the old line keeps its history.
        let e = err(&mut s, r#"{"op":"index_at","index":2,"snapshot":5}"#);
        assert_eq!(e.at("name"), &Json::Str("LineageError".into()));
        let old = ok(&mut s, r#"{"op":"history","snapshot":3}"#);
        assert_eq!(list(&old).len(), 2);
        let bare = ok(
            &mut s,
            r#"{"op":"without_history","snapshot":3,"digest":false}"#,
        );
        assert_eq!(bare.at("digest"), &Json::Null);
    }

    #[test]
    fn paths_changes_lists_the_nodes_whose_distance_differs() {
        let mut s = Session::new();
        ring(&mut s);
        for source in ["a", "b"] {
            ok(
                &mut s,
                &format!(
                    r#"{{"op":"index","snapshot":1,"kind":"shortest_paths","source":"{source}"}}"#
                ),
            );
        }
        ok(&mut s, r#"{"op":"index","snapshot":1,"kind":"components"}"#);
        // Two branches: one cuts d and e off, the other shortens the way to b.
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"commits":[
                {"edits":[{"op":"remove_edge","u":"a","v":"d"}]},
                {"edits":[{"op":"remove_edge","u":"c","v":"d"},{"op":"remove_edge","u":"e","v":"f"}]}]}"#,
        );
        let cut = int(list(r.at("indexes"))[0].at("index"));
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"commits":[
                {"edits":[{"op":"set_weight","u":"a","v":"b","weight":1}]}]}"#,
        );
        let fast = int(list(r.at("indexes"))[0].at("index"));
        let changes = |s: &mut Session, a: i128, b: i128| {
            ok(
                s,
                &format!(r#"{{"op":"paths_changes","index":{a},"other":{b}}}"#),
            )
            .to_text()
        };
        assert_eq!(changes(&mut s, 2, 2), "[]");
        assert_eq!(changes(&mut s, 2, cut), r#"[["d",5,null],["e",10,null]]"#);
        assert_eq!(
            changes(&mut s, cut, fast),
            r#"[["b",5,1],["c",10,6],["d",null,5],["e",null,10]]"#
        );
        let e = err(&mut s, r#"{"op":"paths_changes","index":2,"other":3}"#);
        assert_eq!(e.at("name"), &Json::Str("IndexMismatchError".into()));
        for request in [
            r#"{"op":"paths_changes","index":4,"other":2}"#,
            r#"{"op":"paths_changes","index":2,"other":4}"#,
        ] {
            let e = err(&mut s, request);
            assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        }
    }

    #[test]
    fn components_changes_lists_the_nodes_whose_component_has_another_name() {
        let mut s = Session::new();
        ring(&mut s);
        ok(&mut s, r#"{"op":"index","snapshot":1,"kind":"components"}"#);
        let r = ok(
            &mut s,
            r#"{"op":"advance","parent":1,"indexes":[2],"commits":[{"edits":[
                {"op":"remove_edge","u":"a","v":"d"},{"op":"remove_edge","u":"a","v":"f"},
                {"op":"remove_edge","u":"c","v":"d"}]}]}"#,
        );
        let cut = int(list(r.at("indexes"))[0].at("index"));
        let changes = |s: &mut Session, a: i128, b: i128| {
            let op = format!(r#"{{"op":"components_changes","index":{a},"other":{b}}}"#);
            ok(s, &op).to_text()
        };
        let split = r#"[["d","a","d"],["e","a","d"],["f","a","d"]]"#;
        assert_eq!(changes(&mut s, 2, cut), split);
        assert_eq!(changes(&mut s, cut, cut), "[]");
        let read = ok(
            &mut s,
            &format!(r#"{{"op":"index_read","index":{cut},"node":"f"}}"#),
        );
        assert_eq!(
            read.to_text(),
            r#"{"component_size":3,"representative":"d"}"#
        );
        let e = err(&mut s, r#"{"op":"components_changes","index":2,"other":1}"#);
        assert_eq!(e.at("name"), &Json::Str("HandleError".into()));
    }
}
