//! Time travel: ancestors rebuilt from deltas must equal the versions as they were committed
//! (checked byte for byte through the canonical encoding), and commit timestamps must order
//! history and survive serialization.

mod common;

use std::collections::BTreeMap;

use chronograph_core::{
    Error, Graph, Snapshot, Value, VersionId, connectivity, diff, merge, merge_at, sssp,
};
use common::Rng;

const IDS: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];

/// One random edit; failed edits change nothing and are ignored.
fn random_edit(g: &mut Graph, rng: &mut Rng) {
    let u = *rng.pick(&IDS);
    let v = *rng.pick(&IDS);
    let key = *rng.pick(&["k", "m", "w"]);
    let value = match rng.below(4) {
        0 => Value::Int(rng.below(5) as i64 - 2),
        1 => Value::Float(rng.below(9) as f64 / 4.0),
        2 => Value::from(format!("s{}", rng.below(3))),
        _ => Value::from(vec![Value::Int(rng.below(3) as i64), Value::Null]),
    };
    let _ = match rng.below(10) {
        0 | 1 => g.add_node(u),
        2 => g.remove_node(u),
        3 | 4 => g.add_edge(u, v, 1 + rng.below(9)),
        5 => g.remove_edge(u, v),
        6 => g.set_weight(u, v, rng.below(20)),
        7 => g.set_node_attr(u, key, value),
        8 => g.set_edge_attr(u, v, key, value),
        _ => {
            if rng.below(2) == 0 {
                g.remove_node_attr(u, key)
            } else {
                g.remove_edge_attr(u, v, key)
            }
        }
    };
}

#[test]
fn rebuilt_ancestors_equal_the_committed_versions() {
    for (seed, directed) in [(1u64, true), (2, false), (3, true), (4, false)] {
        let mut rng = Rng::new(seed);
        let mut recorded: BTreeMap<VersionId, Vec<u8>> = BTreeMap::new();
        let mut snapshots: Vec<Snapshot> = Vec::new();
        let mut g = Graph::new(directed);
        let mut clock = 0i64;
        for round in 0..160 {
            for _ in 0..rng.below(6) {
                random_edit(&mut g, &mut rng);
            }
            let message = format!("r{round}");
            let snap = if rng.below(3) == 0 {
                g.commit(&message)
            } else {
                clock += rng.below(3) as i64;
                g.commit_at(&message, clock).unwrap()
            };
            recorded.insert(snap.version_id(), snap.to_bytes());
            snapshots.push(snap);
            if rng.below(8) == 0 {
                // Continue from an earlier version: histories form a tree.
                g = rng.pick(&snapshots).branch();
            }
        }
        for snap in snapshots.iter().step_by(7) {
            for (id, _) in snap.history() {
                let old = snap.ancestor(id).unwrap();
                assert_eq!(old.version_id(), id);
                assert_eq!(old.to_bytes(), recorded[&id], "seed {seed}, version {id}");
                assert_eq!(
                    old.depth(),
                    snap.history().iter().position(|e| e.0 == id).unwrap() as u64
                );
            }
            // parent() walks the same chain.
            let mut cur = snap.clone();
            while let Some(parent) = cur.parent() {
                assert_eq!(Some(parent.version_id()), cur.parent_id());
                assert_eq!(parent.to_bytes(), recorded[&parent.version_id()]);
                cur = parent;
            }
        }
    }
}

#[test]
fn rebuilt_ancestors_work_like_any_snapshot() {
    let mut rng = Rng::new(99);
    let mut g = Graph::directed();
    g.add_nodes(IDS).unwrap();
    let mut versions = vec![g.commit("nodes")];
    for i in 0..40 {
        for _ in 0..4 {
            random_edit(&mut g, &mut rng);
        }
        let _ = g.add_node("a");
        versions.push(g.commit(&format!("v{i}")));
    }
    let tip = versions.last().unwrap().clone();
    for original in versions.iter().step_by(5) {
        let rebuilt = tip.ancestor(original.version_id()).unwrap();
        assert!(rebuilt.same_lineage(&tip) && rebuilt.is_ancestor_of(&tip));
        assert_eq!(rebuilt.content_digest(), original.content_digest());
        assert!(diff(&rebuilt, original).unwrap().is_empty());
        assert_eq!(diff(&rebuilt, &tip).unwrap(), diff(original, &tip).unwrap());
        // Indexes move from a rebuilt version to its descendants like from the original.
        if rebuilt.has_node("a") {
            let moved = sssp(&rebuilt, "a").unwrap().at(&tip).unwrap();
            let fresh = sssp(&tip, "a").unwrap();
            assert_eq!(moved.distances(), fresh.distances());
        }
        let components = connectivity(&rebuilt);
        if let Ok(c) = components {
            assert_eq!(
                c.at(&tip).unwrap().component_count(),
                connectivity(&tip).unwrap().component_count()
            );
        }
        // Branching from a rebuilt version continues its history.
        let mut w = rebuilt.branch();
        w.add_node("new-node").unwrap();
        let child = w.commit("child");
        assert_eq!(child.parent_id(), Some(original.version_id()));
        assert_eq!(child.parent().unwrap().to_bytes(), original.to_bytes());
    }
}

#[test]
fn ancestor_errors_and_version_ids() {
    let mut g = Graph::undirected();
    g.add_node("a").unwrap();
    let base = g.commit("base");
    let mut left = base.branch();
    left.add_node("l").unwrap();
    let left = left.commit("left");
    let mut right = base.branch();
    right.add_node("r").unwrap();
    let right = right.commit("right");
    assert!(matches!(
        left.ancestor(right.version_id()),
        Err(Error::NotDescendant { .. })
    ));
    let other = Graph::undirected().commit("other");
    assert_eq!(
        left.ancestor(other.version_id()).unwrap_err(),
        Error::UnrelatedLineage
    );
    assert!(base.parent().is_none());
    assert!(
        left.ancestor(left.version_id())
            .unwrap()
            .same_version(&left)
    );
    for id in [base.version_id(), left.version_id(), other.version_id()] {
        assert_eq!(id.to_string().parse::<VersionId>().unwrap(), id);
    }
    for bad in [
        "",
        "1",
        "1:",
        ":1",
        "01:2",
        "1:02",
        "+1:2",
        "1:2:3",
        "a:b",
        "1 :2",
        "99999999999999999999:1",
    ] {
        assert!(
            matches!(bad.parse::<VersionId>(), Err(Error::InvalidArgument(_))),
            "{bad:?}"
        );
    }
}

#[test]
fn timestamps_order_history_and_select_versions() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let v0 = g.commit("untimed root");
    g.add_node("b").unwrap();
    let v1 = g.commit_at("t100", 100).unwrap();
    g.add_node("c").unwrap();
    let v2 = g.commit("inherits 100");
    g.add_node("d").unwrap();
    // An earlier timestamp is rejected and keeps the pending edit.
    assert!(matches!(
        g.commit_at("too early", 99),
        Err(Error::InvalidArgument(_))
    ));
    assert!(g.has_uncommitted_edits());
    let v3 = g.commit_at("t200", 200).unwrap();
    let v4 = g.commit_at("same time", 200).unwrap();
    assert_eq!(v3.parent_id(), Some(v2.version_id()));
    assert_eq!(
        (
            v0.timestamp(),
            v1.timestamp(),
            v2.timestamp(),
            v3.timestamp()
        ),
        (None, Some(100), None, Some(200))
    );
    let picks = [
        (i64::MIN, v0.version_id()),
        (99, v0.version_id()),
        (100, v2.version_id()),
        (199, v2.version_id()),
        (200, v4.version_id()),
        (i64::MAX, v4.version_id()),
    ];
    for (t, expected) in picks {
        let found = v4.as_of(t).unwrap();
        assert_eq!(found.version_id(), expected, "as_of({t})");
    }
    assert_eq!(v4.as_of(150).unwrap().nodes().len(), 3);
    let timeline: Vec<(Option<i64>, &str)> = v4.timeline().iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(
        timeline,
        [
            (None, "untimed root"),
            (Some(100), "t100"),
            (None, "inherits 100"),
            (Some(200), "t200"),
            (Some(200), "same time")
        ]
    );
    // A timed root makes earlier times empty.
    let mut h = Graph::undirected();
    h.add_node("x").unwrap();
    let root = h.commit_at("root", 10).unwrap();
    assert!(root.as_of(9).is_none());
    assert!(root.as_of(10).unwrap().same_version(&root));
    // Merges check the time of `ours`.
    let mut ours = root.branch();
    ours.add_node("o").unwrap();
    let ours = ours.commit_at("ours", 20).unwrap();
    let mut theirs = root.branch();
    theirs.add_node("t").unwrap();
    let theirs = theirs.commit_at("theirs", 30).unwrap();
    assert!(matches!(
        merge_at(&ours, &theirs, "too early", 19),
        Err(Error::InvalidArgument(_))
    ));
    let merged = merge_at(&ours, &theirs, "merged", 31).unwrap();
    assert_eq!((merged.timestamp(), merged.node_count()), (Some(31), 3));
    assert_eq!(merge(&ours, &theirs, "untimed").unwrap().timestamp(), None);
}

#[test]
fn timestamps_survive_serialization() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 2).unwrap();
    let plain = g.commit("plain");
    let bytes = plain.to_bytes();
    assert_eq!(&bytes[8..12], &[1, 0, 1, 0], "version 1, directed");
    for t in [0i64, -1, 1, 1_700_000_000_000, i64::MIN, i64::MAX] {
        let mut w = Graph::directed();
        w.add_nodes(["a", "b"]).unwrap();
        w.add_edge("a", "b", 2).unwrap();
        let timed = w.commit_at("plain", t).unwrap();
        let data = timed.to_bytes();
        assert_eq!(
            &data[8..12],
            &[2, 0, 3, 0],
            "version 2, directed with timestamp"
        );
        let back = Snapshot::from_bytes(&data).unwrap();
        assert_eq!((back.timestamp(), back.message()), (Some(t), "plain"));
        assert_eq!(back.to_bytes(), data);
        assert_eq!(
            back.content_digest(),
            plain.content_digest(),
            "digests ignore time"
        );
    }
    // Version 2 needs a timestamp or attributes, and only defined flags.
    let mut forged = bytes[..bytes.len() - 4].to_vec();
    forged[8] = 2;
    let crc = crc32(&forged);
    forged.extend_from_slice(&crc.to_le_bytes());
    assert!(
        matches!(Snapshot::from_bytes(&forged), Err(Error::InvalidFormat(m)) if m.contains("version 1"))
    );
    let mut flagged = bytes[..bytes.len() - 4].to_vec();
    flagged[10] |= 2;
    let crc = crc32(&flagged);
    flagged.extend_from_slice(&crc.to_le_bytes());
    assert!(
        matches!(Snapshot::from_bytes(&flagged), Err(Error::InvalidFormat(m)) if m.contains("flags"))
    );
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = u32::MAX;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}
