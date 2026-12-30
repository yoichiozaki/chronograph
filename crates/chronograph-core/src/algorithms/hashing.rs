//! Weisfeiler–Lehman graph and subgraph hashes, bit-for-bit compatible with NetworkX (version
//! 3.5 and later), over a self-contained BLAKE2b (RFC 7693).

use std::collections::{BTreeMap, HashMap};

use super::frozen::Frozen;
use super::{NodeMap, known, to_map};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

const IV: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

#[inline]
fn mix(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for (word, bytes) in m.iter_mut().zip(block.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*bytes);
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&IV);
    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }
    for round in 0..12 {
        let s = &SIGMA[round % 10];
        mix(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        mix(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        mix(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        mix(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        mix(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        mix(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        mix(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        mix(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

/// Unkeyed BLAKE2b of `data` with a `size`-byte digest (`1..=64`): the full 64-byte state,
/// whose first `size` bytes are the digest.
fn blake2b_state(data: &[u8], size: usize) -> [u8; 64] {
    let ticker = Ticker::new();
    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ size as u64;
    let full = if data.is_empty() {
        0
    } else {
        (data.len() - 1) / 128
    };
    for (i, block) in data[..full * 128].as_chunks::<128>().0.iter().enumerate() {
        ticker.tick();
        compress(&mut h, block, ((i + 1) * 128) as u128, false);
    }
    let rest = &data[full * 128..];
    let mut block = [0u8; 128];
    block[..rest.len()].copy_from_slice(rest);
    compress(&mut h, &block, data.len() as u128, true);
    let mut out = [0u8; 64];
    for (bytes, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(h) {
        *bytes = word.to_le_bytes();
    }
    out
}

fn hex_digest(data: &[u8], size: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let state = blake2b_state(data, size);
    let mut out = String::with_capacity(2 * size);
    for &b in &state[..size] {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 15)] as char);
    }
    out
}

/// Initial labels and the number of hashing rounds still to run.
fn initial(
    g: &Frozen,
    weighted: bool,
    node_labels: Option<&HashMap<String, String>>,
    iterations: usize,
    digest_size: usize,
) -> Result<(Vec<String>, usize)> {
    if iterations == 0 {
        return Err(Error::InvalidArgument(
            "the WL algorithm requires a positive number of iterations".into(),
        ));
    }
    if !(1..=64).contains(&digest_size) {
        return Err(Error::InvalidArgument(
            "digest_size must be between 1 and 64".into(),
        ));
    }
    let labels: Vec<String> = match node_labels {
        Some(map) => {
            known(g, map)?;
            g.ids
                .iter()
                .map(|id| {
                    g.tick();
                    map.get(&**id)
                        .cloned()
                        .ok_or_else(|| Error::InvalidArgument(format!("node {id:?} has no label")))
                })
                .collect::<Result<_>>()?
        }
        None if weighted => vec![String::new(); g.n()],
        None if g.directed => (0..g.n())
            .map(|v| format!("{}_{}", g.inc(v).len(), g.out(v).len()))
            .collect(),
        None => (0..g.n()).map(|v| g.degree(v).to_string()).collect(),
    };
    let rounds = if g.n() == 0 {
        // They would hash nothing, and poll nowhere.
        0
    } else if node_labels.is_none() && !weighted {
        iterations - 1
    } else {
        iterations
    };
    Ok((labels, rounds))
}

/// One round: every node's label becomes the hash of its label followed by its sorted neighbor
/// labels (successors then predecessors, prefixed as in NetworkX, if directed).
fn step(g: &Frozen, labels: &[String], weighted: bool, digest_size: usize) -> Vec<String> {
    let mut text = String::new();
    let mut refs: Vec<&str> = Vec::new();
    let mut owned: Vec<String> = Vec::new();
    // Appends the neighbor labels in sorted order. A constant prefix does not change the order
    // of the prefixed labels, so only weight prefixes (which vary) need owned strings.
    let mut append = |text: &mut String, nbrs: &[u32], weights: &[u64], prefix: &str| {
        if weighted {
            owned.clear();
            owned.extend(
                nbrs.iter()
                    .zip(weights)
                    .map(|(&u, &w)| w.to_string() + &labels[u as usize]),
            );
            owned.sort_unstable();
            owned.iter().for_each(|l| text.push_str(l));
        } else {
            refs.clear();
            refs.extend(nbrs.iter().map(|&u| labels[u as usize].as_str()));
            refs.sort_unstable();
            for l in &refs {
                text.push_str(prefix);
                text.push_str(l);
            }
        }
    };
    (0..g.n())
        .map(|v| {
            text.clear();
            text.push_str(&labels[v]);
            if g.directed {
                append(&mut text, g.out(v), g.out_w(v), "s_");
                append(&mut text, g.inc(v), g.inc_w(v), "p_");
            } else {
                append(&mut text, g.out(v), g.out_w(v), "");
            }
            hex_digest(text.as_bytes(), digest_size)
        })
        .collect()
}

/// Weisfeiler–Lehman graph hash (Shervashidze et al.), identical to NetworkX's
/// `weisfeiler_lehman_graph_hash` for NetworkX 3.5 and later: isomorphic graphs hash equally;
/// different hashes prove non-isomorphism. Initial labels are `node_labels`, or the empty
/// string with edge weights (`weighted`) as edge labels, or degrees (`"in_out"` if
/// directed). `iterations >= 1`; `digest_size` in `1..=64` bytes; a hex string. `NodeNotFound` if
/// `node_labels` names an unknown node, `InvalidArgument` if a node has no label there.
pub fn weisfeiler_lehman_graph_hash(
    snapshot: &Snapshot,
    iterations: usize,
    digest_size: usize,
    weighted: bool,
    node_labels: Option<&HashMap<String, String>>,
) -> Result<String> {
    let g = snapshot.frozen();
    let (mut labels, rounds) = initial(&g, weighted, node_labels, iterations, digest_size)?;
    let mut counts: Vec<(String, usize)> = Vec::new();
    for _ in 0..rounds {
        labels = step(&g, &labels, weighted, digest_size);
        let mut counter: BTreeMap<&str, usize> = BTreeMap::new();
        for l in &labels {
            g.tick();
            *counter.entry(l.as_str()).or_insert(0) += 1;
        }
        let counter = counter.into_iter().inspect(|_| g.tick());
        counts.extend(counter.map(|(l, c)| (l.to_string(), c)));
    }
    // Python's repr of the tuple of (label, count) pairs.
    let items: Vec<String> = counts
        .iter()
        .inspect(|_| g.tick())
        .map(|(l, c)| format!("('{l}', {c})"))
        .collect();
    let text = match items.len() {
        1 => format!("({},)", items[0]),
        _ => format!("({})", items.join(", ")),
    };
    Ok(hex_digest(text.as_bytes(), digest_size))
}

/// Weisfeiler–Lehman subgraph hashes of every node, identical to NetworkX's
/// `weisfeiler_lehman_subgraph_hashes` (3.5 and later): the hashes of the node's neighborhoods
/// of increasing depth, preceded by the hash of its initial label when
/// `include_initial_labels`.
pub fn weisfeiler_lehman_subgraph_hashes(
    snapshot: &Snapshot,
    iterations: usize,
    digest_size: usize,
    weighted: bool,
    node_labels: Option<&HashMap<String, String>>,
    include_initial_labels: bool,
) -> Result<NodeMap<Vec<String>>> {
    let g = snapshot.frozen();
    let (mut labels, rounds) = initial(&g, weighted, node_labels, iterations, digest_size)?;
    let mut hashes: Vec<Vec<String>> = vec![Vec::new(); g.n()];
    if include_initial_labels {
        for (v, l) in labels.iter().enumerate() {
            g.tick();
            hashes[v].push(hex_digest(l.as_bytes(), digest_size));
        }
    }
    if node_labels.is_none() && !weighted {
        for (v, l) in labels.iter().enumerate() {
            g.tick();
            hashes[v].push(hex_digest(l.as_bytes(), digest_size));
        }
    }
    for _ in 0..rounds {
        labels = step(&g, &labels, weighted, digest_size);
        for (v, l) in labels.iter().enumerate() {
            g.tick();
            hashes[v].push(l.clone());
        }
    }
    Ok(to_map(&g, hashes.into_iter().enumerate()))
}

#[cfg(test)]
mod tests {
    use super::super::generators::path_graph;
    use super::{hex_digest, weisfeiler_lehman_subgraph_hashes};
    use crate::cancel::run_until;

    #[test]
    fn first_labels_are_hashed_with_polls() {
        // Three polls for each node of a path, and one for each hash of its first label.
        let s = path_graph(1000, false).unwrap();
        for (first, polls) in [(false, 3900), (true, 4900)] {
            let hash = || weisfeiler_lehman_subgraph_hashes(&s, 1, 16, false, None, first);
            assert!(run_until(polls, hash).is_none());
        }
    }

    #[test]
    fn blake2b_reference_vectors() {
        // RFC 7693, appendix A.
        assert_eq!(
            hex_digest(b"abc", 64),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
             7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        // Python's hashlib.blake2b(b"", digest_size=16).hexdigest() and multi-block inputs.
        assert_eq!(hex_digest(b"", 16), "cae66941d9efbd404e4d88758ea67670");
        assert_eq!(
            hex_digest(&[b'x'; 300], 32),
            "5aa7fbbf37986bb2a5d547c0d3c4d4326a24d786e7d57bf93fc784176e38b33d"
        );
        assert_eq!(
            hex_digest(&[b'x'; 128], 16),
            "874acca82a22239ec64a3e70c3ae494e"
        );
        assert_eq!(
            hex_digest(&[b'x'; 256], 64),
            "26066ae992ec734e85f05f962b49e72bcb2be54fcb53bce7e7b4d7f4dc88f568\
             62235fd16b988877db71cc5e9bb50e489e884450fdb6f74968e6da7d1e493428"
        );
    }
}
