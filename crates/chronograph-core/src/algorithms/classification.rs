//! Node classification by label propagation over the graph (Zhu, Ghahramani and Lafferty's
//! harmonic function; Zhou et al.'s local and global consistency), as in NetworkX.

use std::collections::HashMap;
use std::sync::Arc;

use super::frozen::Frozen;
use super::{NodeMap, check_dense, check_probability, require_undirected, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// The class index of every labeled node and the class names.
type Classes = (Vec<Option<usize>>, Vec<Arc<str>>);

/// Class index of every labeled node and the class names, classes numbered in order of first
/// appearance in node ID order (NetworkX numbers them in node order too).
fn classes(g: &Frozen, labels: &[(&str, &str)]) -> Result<Classes> {
    let mut given: Vec<Option<&str>> = vec![None; g.n()];
    for &(node, label) in labels {
        given[g.index(node)?] = Some(label);
    }
    let mut names: Vec<Arc<str>> = Vec::new();
    let mut number: HashMap<&str, usize> = HashMap::new();
    let mut class = vec![None; g.n()];
    for (label, class) in given.into_iter().zip(&mut class) {
        g.tick();
        if let Some(label) = label {
            *class = Some(*number.entry(label).or_insert_with(|| {
                names.push(label.into());
                names.len() - 1
            }));
        }
    }
    if names.is_empty() {
        return Err(Error::InvalidArgument("no node is labeled".into()));
    }
    Ok((class, names))
}

/// Adjacency rows with self-loops on the diagonal, weights as strengths when `weighted`.
fn rows(g: &Frozen, weighted: bool) -> Vec<Vec<(usize, f64)>> {
    (0..g.n())
        .map(|v| {
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .map(|(&u, &w)| (u as usize, if weighted { w as f64 } else { 1.0 }))
                .collect()
        })
        .collect()
}

/// Iterates `F <- P F + B` `max_iter` times from zero and labels every node with the class of
/// its largest score (the first class on ties, also when all scores are zero, as they all are
/// without a round).
fn propagate(
    p: &[Vec<(usize, f64)>],
    base: &[Vec<f64>],
    k: usize,
    max_iter: usize,
    names: &[Arc<str>],
    g: &Frozen,
) -> NodeMap<Arc<str>> {
    let n = p.len();
    let mut f = vec![vec![0.0f64; k]; n];
    for _ in 0..max_iter {
        let next: Vec<Vec<f64>> = (0..n)
            .map(|v| {
                g.tick_by(1 + (1 + p[v].len()) * k / 32);
                let mut row = base[v].clone();
                for &(u, x) in &p[v] {
                    for c in 0..k {
                        row[c] += x * f[u][c];
                    }
                }
                row
            })
            .collect();
        f = next;
    }
    to_map(
        g,
        (0..n).map(|v| {
            g.tick_by(k / 64);
            let mut best = 0;
            for c in 1..k {
                if f[v][c] > f[v][best] {
                    best = c;
                }
            }
            (v, names[best].clone())
        }),
    )
}

/// Harmonic function label propagation: labeled nodes keep their labels and every other node
/// repeatedly averages its neighbors' class scores, for `max_iter` rounds (NetworkX's
/// `harmonic_function`, with labels given as `(node, label)` pairs). The first round installs the
/// labels: with `max_iter = 0` every node, labeled or not, gets the first class, as in NetworkX.
/// Undirected graphs only; `InvalidArgument` if no node is labeled.
pub fn harmonic_function(
    snapshot: &Snapshot,
    labels: &[(&str, &str)],
    max_iter: usize,
    weighted: bool,
) -> Result<NodeMap<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (class, names) = classes(&g, labels)?;
    let k = names.len();
    // The scores of two rounds and what each round starts from.
    check_dense(g.n(), k, 3 * size_of::<f64>())?;
    let adj = rows(&g, weighted);
    let p: Vec<Vec<(usize, f64)>> = adj
        .iter()
        .enumerate()
        .map(|(v, row)| {
            g.tick();
            if class[v].is_some() {
                return Vec::new();
            }
            let degree: f64 = row.iter().map(|&(_, x)| x).sum();
            let degree = if degree == 0.0 { 1.0 } else { degree };
            row.iter().map(|&(u, x)| (u, x / degree)).collect()
        })
        .collect();
    let base: Vec<Vec<f64>> = class
        .iter()
        .map(|c| {
            g.tick_by(1 + k / 64);
            let mut row = vec![0.0; k];
            if let Some(c) = c {
                row[*c] = 1.0;
            }
            row
        })
        .collect();
    Ok(propagate(&p, &base, k, max_iter, &names, &g))
}

/// Local and global consistency (Zhou et al.): class scores spread through the symmetrically
/// normalized adjacency `alpha * D^-1/2 A D^-1/2` and are refreshed by `1 - alpha` at the
/// labeled nodes, for `max_iter` rounds (NetworkX's `local_and_global_consistency`).
/// Undirected graphs only; `alpha` in `[0, 1]`; `InvalidArgument` if no node is labeled.
pub fn local_and_global_consistency(
    snapshot: &Snapshot,
    labels: &[(&str, &str)],
    alpha: f64,
    max_iter: usize,
    weighted: bool,
) -> Result<NodeMap<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    check_probability("alpha", alpha)?;
    let (class, names) = classes(&g, labels)?;
    let k = names.len();
    // The scores of two rounds and what each round starts from.
    check_dense(g.n(), k, 3 * size_of::<f64>())?;
    let adj = rows(&g, weighted);
    let scale: Vec<f64> = adj
        .iter()
        .map(|row| {
            let d: f64 = row.iter().map(|&(_, x)| x).sum();
            1.0 / if d == 0.0 { 1.0 } else { d }.sqrt()
        })
        .collect();
    let p: Vec<Vec<(usize, f64)>> = adj
        .iter()
        .enumerate()
        .map(|(v, row)| {
            g.tick();
            row.iter()
                .map(|&(u, x)| (u, alpha * scale[v] * x * scale[u]))
                .collect()
        })
        .collect();
    let base: Vec<Vec<f64>> = class
        .iter()
        .map(|c| {
            g.tick_by(1 + k / 64);
            let mut row = vec![0.0; k];
            if let Some(c) = c {
                row[*c] = 1.0 - alpha;
            }
            row
        })
        .collect();
    Ok(propagate(&p, &base, k, max_iter, &names, &g))
}
