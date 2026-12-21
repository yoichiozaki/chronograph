//! Snapshot serialization: round trips, canonical bytes, and robustness against truncated,
//! corrupted, crafted and random input (errors only, never panics or huge allocations).

mod common;

use chronograph_core::{Attrs, Error, Graph, SNAPSHOT_FORMAT_VERSION, Snapshot, Value};
use common::{Rng, content, random_model};

/// CRC-32 (IEEE) written independently of the library for crafting test inputs.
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

fn varint(out: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

/// Hand-built encoding: header, `body` and a correct checksum.
fn craft(flags: u16, body: &[u8]) -> Vec<u8> {
    let mut out = b"CHRGRAPH".to_vec();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(body);
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn invalid(data: &[u8]) -> String {
    match Snapshot::from_bytes(data) {
        Err(Error::InvalidFormat(msg)) => msg,
        Err(Error::CapacityExceeded) => "capacity".into(),
        other => panic!("expected InvalidFormat, got {other:?}"),
    }
}

#[test]
fn checksum_matches_the_standard_test_vector() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    // The library's checksum is exercised through craft(): a crafted valid encoding decodes.
    let mut body = Vec::new();
    varint(&mut body, 0); // message
    varint(&mut body, 0); // nodes
    varint(&mut body, 0); // edges
    let snap = Snapshot::from_bytes(&craft(0, &body)).unwrap();
    assert_eq!(
        (snap.node_count(), snap.is_directed(), snap.message()),
        (0, false, "")
    );
    assert_eq!(snap.to_bytes(), craft(0, &body));
    // The newest version is 2; content without attributes is still written as version 1.
    assert_eq!(SNAPSHOT_FORMAT_VERSION, 2);
}

#[test]
fn random_graphs_round_trip_exactly() {
    let mut rng = Rng::new(17);
    for round in 0..150 {
        let directed = round % 2 == 0;
        let n = rng.below(40) as usize;
        let mut m = random_model(&mut rng, directed, n, 3 * n, 9);
        if round % 7 == 0 && !m.nodes.is_empty() {
            let any = m.nodes.iter().next().unwrap().clone();
            m.edges.insert((any.clone(), any), u64::MAX);
        }
        let mut g = m.build();
        if round % 5 == 0 {
            g.add_nodes(["\u{e9}t\u{e9}", "\u{65e5}\u{672c}", "z\u{0}nul", "a b,c\n"])
                .unwrap();
        }
        let snap = g.commit(&format!("round {round} \u{2713}"));
        let bytes = snap.to_bytes();
        let back = Snapshot::from_bytes(&bytes).unwrap();
        assert_eq!(content(&back), content(&snap), "round {round}");
        assert_eq!(back.is_directed(), snap.is_directed());
        assert_eq!(back.message(), snap.message());
        assert_eq!(back.parent_id(), None);
        assert!(!back.same_lineage(&snap));
        assert_eq!(back.to_bytes(), bytes, "re-encoding is stable");
    }
}

#[test]
fn equal_content_gives_identical_bytes() {
    let mut rng = Rng::new(23);
    for directed in [true, false] {
        let m = random_model(&mut rng, directed, 30, 80, 5);
        let first = m.build().commit("same");
        // Different insertion order and a history with removals and restores.
        let mut nodes: Vec<&String> = m.nodes.iter().collect();
        rng.shuffle(&mut nodes);
        let mut g = Graph::new(directed);
        g.add_nodes(nodes.iter().copied()).unwrap();
        g.add_node("temporary").unwrap();
        let mut edges: Vec<(&(String, String), &u64)> = m.edges.iter().collect();
        rng.shuffle(&mut edges);
        for ((u, v), w) in edges {
            if directed {
                g.add_edge(u, v, w + 1).unwrap();
            } else {
                g.add_edge(v, u, w + 1).unwrap();
            }
            g.set_weight(u, v, *w).unwrap();
        }
        g.commit("intermediate");
        g.remove_node("temporary").unwrap();
        let second = g.commit("same");
        assert_eq!(first.to_bytes(), second.to_bytes(), "directed {directed}");
        let third = second.branch().commit("other message");
        assert_ne!(first.to_bytes(), third.to_bytes(), "the message is content");
    }
}

/// `bytes` round-trips exactly, and every proper prefix, every single-bit flip and one trailing
/// byte are rejected.
fn assert_every_corruption_is_rejected(bytes: &[u8]) {
    assert_eq!(Snapshot::from_bytes(bytes).unwrap().to_bytes(), bytes);
    for len in 0..bytes.len() {
        invalid(&bytes[..len]);
    }
    for i in 0..bytes.len() {
        for bit in 0..8 {
            let mut corrupt = bytes.to_vec();
            corrupt[i] ^= 1 << bit;
            invalid(&corrupt);
        }
    }
    let mut longer = bytes.to_vec();
    longer.push(0);
    invalid(&longer);
}

#[test]
fn every_truncation_and_single_bit_flip_is_rejected() {
    // Version 1: a simple graph without attributes or timestamp.
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 300), ("b", "c", 0), ("c", "c", u64::MAX)])
        .unwrap();
    let v1 = g.commit("tiny").to_bytes();
    assert_eq!(&v1[8..12], &[1, 0, 0, 0], "version 1, undirected");
    assert_every_corruption_is_rejected(&v1);
    // Version 2 with every optional part: a timestamp, node attributes and multigraph records
    // (nested values with nulls inside, a weight above i64::MAX, a self-loop).
    let mut inner = Attrs::new();
    inner.insert("nullable".into(), Value::Null);
    let tags = || Value::from(vec![Value::Int(0), Value::from(inner.clone())]);
    let mut m = Graph::new_multi(true);
    m.add_nodes(["a", "b"]).unwrap();
    m.set_node_attr("a", "tags", tags()).unwrap();
    m.add_parallel_edge("a", "b", Some("rail"), u64::MAX, [("tags", tags())])
        .unwrap();
    m.add_parallel_edge("b", "b", None, 3, [("f", Value::Float(-0.0))])
        .unwrap();
    let v2 = m.commit_at("timed multigraph", -1).unwrap().to_bytes();
    assert_eq!(
        &v2[8..12],
        &[2, 0, 0b1111, 0],
        "version 2: directed, timestamp, attributes, multigraph"
    );
    assert_every_corruption_is_rejected(&v2);
}

#[test]
fn crafted_inputs_with_valid_checksums_are_validated() {
    let node = |body: &mut Vec<u8>, id: &[u8]| {
        varint(body, id.len() as u64);
        body.extend_from_slice(id);
    };
    let base = |nodes: &[&[u8]]| {
        let mut b = Vec::new();
        varint(&mut b, 0);
        varint(&mut b, nodes.len() as u64);
        for id in nodes {
            node(&mut b, id);
        }
        b
    };
    let with_edges = |nodes: &[&[u8]], edges: &[(u64, u64, u64)]| {
        let mut b = base(nodes);
        varint(&mut b, edges.len() as u64);
        for &(u, v, w) in edges {
            varint(&mut b, u);
            varint(&mut b, v);
            varint(&mut b, w);
        }
        b
    };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("magic", {
            let mut d = craft(0, &with_edges(&[], &[]));
            d[0] = b'X';
            d
        }),
        ("version", {
            let mut d = b"CHRGRAPH".to_vec();
            d.extend_from_slice(&3u16.to_le_bytes());
            d.extend_from_slice(&0u16.to_le_bytes());
            d.extend_from_slice(&[0, 0, 0]);
            let crc = crc32(&d);
            d.extend_from_slice(&crc.to_le_bytes());
            d
        }),
        ("flags", craft(0x8001, &with_edges(&[], &[]))),
        ("empty id", craft(0, &with_edges(&[b""], &[]))),
        ("utf-8", craft(0, &with_edges(&[b"\xff"], &[]))),
        ("order", craft(0, &with_edges(&[b"b", b"a"], &[]))),
        ("duplicate", craft(0, &with_edges(&[b"a", b"a"], &[]))),
        ("range", craft(1, &with_edges(&[b"a"], &[(0, 1, 1)]))),
        (
            "edge order",
            craft(1, &with_edges(&[b"a", b"b"], &[(1, 0, 1), (0, 1, 1)])),
        ),
        (
            "duplicate edge",
            craft(1, &with_edges(&[b"a", b"b"], &[(0, 1, 1), (0, 1, 2)])),
        ),
        (
            "undirected order",
            craft(0, &with_edges(&[b"a", b"b"], &[(1, 0, 1)])),
        ),
        ("trailing", {
            let mut b = with_edges(&[b"a"], &[]);
            b.push(0);
            craft(0, &b)
        }),
        ("non-minimal varint", {
            let mut b = Vec::new();
            b.extend_from_slice(&[0x80, 0x00]); // zero message length, two bytes
            b.extend_from_slice(&[0, 0]);
            craft(0, &b)
        }),
        ("overlong varint", {
            let mut b = vec![0xFF; 10];
            b.push(0x01);
            craft(0, &b)
        }),
        ("weight overflow", {
            let mut b = base(&[b"a"]);
            varint(&mut b, 1);
            b.extend_from_slice(&[0, 0]);
            b.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02]);
            craft(1, &b)
        }),
        ("huge node count", {
            let mut b = Vec::new();
            varint(&mut b, 0);
            varint(&mut b, u64::MAX >> 1);
            craft(0, &b)
        }),
        ("huge edge count", {
            let mut b = base(&[b"a"]);
            varint(&mut b, 1 << 40);
            craft(0, &b)
        }),
        ("message length", {
            let mut b = Vec::new();
            varint(&mut b, 1_000);
            craft(0, &b)
        }),
    ];
    for (name, data) in cases {
        let msg = invalid(&data);
        assert!(!msg.is_empty(), "{name}");
    }
    // The largest representable weight is accepted.
    let ok = craft(1, &with_edges(&[b"a"], &[(0, 0, u64::MAX)]));
    assert_eq!(
        Snapshot::from_bytes(&ok).unwrap().weight("a", "a").unwrap(),
        u64::MAX
    );
}

#[test]
fn random_garbage_never_panics() {
    let mut rng = Rng::new(99);
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 5).unwrap();
    let valid = g.commit("x").to_bytes();
    for round in 0..20_000 {
        let data: Vec<u8> = if round % 2 == 0 {
            (0..rng.below(64)).map(|_| rng.next_u64() as u8).collect()
        } else {
            // Valid header, random body, correct checksum: exercises the parser itself.
            let body: Vec<u8> = (0..rng.below(48)).map(|_| (rng.below(6)) as u8).collect();
            craft(rng.below(2) as u16, &body)
        };
        let _ = Snapshot::from_bytes(&data);
        let mut mutated = valid.clone();
        let i = rng.below(mutated.len() as u64) as usize;
        mutated[i] = rng.next_u64() as u8;
        if mutated != valid {
            assert!(Snapshot::from_bytes(&mutated).is_err());
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Format version 1 is frozen: these encodings (one is the example in `docs/format.md`) must
/// never change. A deliberate format change needs a new `SNAPSHOT_FORMAT_VERSION` and must keep
/// reading these bytes.
#[test]
fn format_version_1_bytes_are_frozen() {
    assert_eq!(SNAPSHOT_FORMAT_VERSION, 2);
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 300).unwrap();
    let doc_example =
        "43485247524150480100000001".to_string() + "6d020161016201" + "0001ac02" + "e8a9ea30";
    assert_eq!(hex(&g.commit("m").to_bytes()), doc_example);

    let mut d = Graph::directed();
    d.add_nodes(["東京", "b", "lonely"]).unwrap();
    d.add_edges([
        ("b", "東京", u64::MAX),
        ("東京", "東京", 0),
        ("b", "b", 127),
        ("東京", "b", 128),
    ])
    .unwrap();
    let snap = d.commit("v1 ✓");
    let frozen = concat!(
        "4348524752415048", // magic
        "0100",             // version 1
        "0100",             // directed
        "06763120e29c93",   // message "v1 ✓"
        "03",               // three nodes, in UTF-8 byte order
        "0162",
        "066c6f6e656c79",
        "06e69db1e4baac",
        "04",                       // four edges, in (u, v) order
        "00007f",                   // b -> b, 127
        "0002ffffffffffffffffff01", // b -> 東京, 2^64 - 1 (ten-byte varint)
        "02008001",                 // 東京 -> b, 128
        "020200",                   // 東京 -> 東京, 0
        "cbaa564f",                 // CRC-32
    );
    assert_eq!(hex(&snap.to_bytes()), frozen);
    let back = Snapshot::from_bytes(&snap.to_bytes()).unwrap();
    assert_eq!(content(&back), content(&snap));
    assert_eq!(back.message(), "v1 ✓");
}
