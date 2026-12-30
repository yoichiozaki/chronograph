//! Graph layouts: node positions in the plane, as NetworkX's layout functions compute them
//! (circular, shell, random, spring, Kamada–Kawai, spectral, bipartite, multipartite and
//! spiral). Positions are `(x, y)` pairs; most layouts are rescaled as NetworkX's
//! `rescale_layout` does (centered on the mean, the largest absolute coordinate equal to
//! `scale`) and then shifted to `center`.
//!
//! Every coordinate returned is a finite number. [`Error::InvalidArgument`] for a `scale`,
//! `center` or other real parameter that is not finite, whatever the graph, and where `scale` and
//! `center` together put a node beyond the range of `f64`.

use super::frozen::Frozen;
use super::laplacian::modes;
use super::memory::{check_dense, square};
use super::portable::{hypot, reduced_angle, sin_cos};
use super::rng::Rng;
use super::search::{INF, search};
use super::spectral::linked_components;
use super::stats::pow2_scale;
use super::{NodeMap, check_positive, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A position in the plane.
pub type Point = (f64, f64);

/// `InvalidArgument` unless every one of the named parameters is finite.
fn check_finite(parameters: &[(&str, f64)]) -> Result<()> {
    match parameters.iter().find(|(_, x)| !x.is_finite()) {
        Some((name, x)) => Err(Error::InvalidArgument(format!(
            "{name} must be finite, got {x}"
        ))),
        None => Ok(()),
    }
}

/// `InvalidArgument` unless `scale` and `center` are finite.
fn check_frame(scale: f64, center: Point) -> Result<()> {
    check_finite(&[("scale", scale), ("center", center.0), ("center", center.1)])
}

fn all_finite<'a>(mut points: impl Iterator<Item = &'a Point>) -> bool {
    points.all(|p| p.0.is_finite() && p.1.is_finite())
}

/// NetworkX's `rescale_layout`: subtract the mean, then scale so that the largest absolute
/// coordinate is `scale` (unless every coordinate is 0). Finite positions stay finite whatever the
/// finite `scale`: they are first brought near 1 by a power of two, so that their sum cannot
/// overflow, and divided by the largest coordinate before `scale` multiplies them.
fn rescale(pos: &mut [Point], scale: f64) {
    let largest = |pos: &[Point]| {
        pos.iter()
            .fold(0.0f64, |m, p| m.max(p.0.abs()).max(p.1.abs()))
    };
    let unit = pow2_scale(largest(pos));
    let n = pos.len() as f64;
    let (mx, my) = pos
        .iter()
        .fold((0.0, 0.0), |(a, b), p| (a + p.0 * unit, b + p.1 * unit));
    for p in pos.iter_mut() {
        *p = (p.0 * unit - mx / n, p.1 * unit - my / n);
    }
    let lim = largest(pos);
    if lim > 0.0 {
        for p in pos.iter_mut() {
            *p = (p.0 / lim * scale, p.1 / lim * scale);
        }
    }
}

/// The positions of `nodes` moved by `center`.
fn shifted(g: &Frozen, nodes: &[usize], pos: Vec<Point>, center: Point) -> Result<NodeMap<Point>> {
    let moved = pos.into_iter().map(|(x, y)| (x + center.0, y + center.1));
    in_range(to_map(g, nodes.iter().copied().zip(moved)))
}

/// `layout`, or `InvalidArgument` if a position is beyond the range of `f64`.
fn in_range(layout: NodeMap<Point>) -> Result<NodeMap<Point>> {
    if all_finite(layout.values()) {
        Ok(layout)
    } else {
        Err(Error::InvalidArgument(
            "the parameters put a node beyond the floating-point range".into(),
        ))
    }
}

/// Circular layout: the nodes in ID order evenly spaced on a circle of radius `scale` around
/// `center`, starting at angle 0 (a single node at `center`).
pub fn circular_layout(snapshot: &Snapshot, scale: f64, center: Point) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    let g = snapshot.frozen();
    let n = g.n();
    let nodes: Vec<usize> = (0..n).collect();
    if n == 1 {
        return shifted(&g, &nodes, vec![(0.0, 0.0)], center);
    }
    let mut pos: Vec<Point> = (0..n)
        .map(|i| {
            let (sin, cos) = sin_cos(2.0 * std::f64::consts::PI * i as f64 / n as f64);
            (cos, sin)
        })
        .collect();
    rescale(&mut pos, scale);
    shifted(&g, &nodes, pos, center)
}

/// Shell layout: concentric circles, one per shell of `shells` (default: one shell of all
/// nodes), radii `scale / len(shells)` apart, the first shell at the center if it has one node.
/// Shell `i` starts at angle `(i + 1) * rotate` (default `rotate = pi / len(shells)`), as
/// NetworkX's `shell_layout`. Nodes in no shell are not placed, and every listed ID must exist,
/// whatever the size of the graph (NetworkX ignores `shells` for at most one node).
pub fn shell_layout(
    snapshot: &Snapshot,
    shells: Option<&[Vec<&str>]>,
    scale: f64,
    center: Point,
    rotate: Option<f64>,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    check_finite(&[("rotate", rotate.unwrap_or(0.0))])?;
    let g = snapshot.frozen();
    let n = g.n();
    let groups: Vec<Vec<usize>> = match shells {
        Some(list) => list.iter().map(|s| g.indexes(s)).collect::<Result<_>>()?,
        None => vec![(0..n).collect()],
    };
    if n == 1 {
        // A single node sits at the center, if it is placed at all.
        let placed = groups.iter().any(|shell| !shell.is_empty());
        return if placed {
            shifted(&g, &[0], vec![(0.0, 0.0)], center)
        } else {
            Ok(NodeMap::new())
        };
    }
    if n == 0 || groups.is_empty() {
        return Ok(NodeMap::new());
    }
    let offset = usize::from(groups[0].len() != 1);
    let rotate = reduced_angle(rotate.unwrap_or(std::f64::consts::PI / groups.len() as f64));
    let mut out = NodeMap::new();
    for (j, shell) in groups.iter().enumerate() {
        let radius = scale * ((j + offset) as f64 / groups.len() as f64);
        let first = reduced_angle((j + 1) as f64 * rotate);
        let k = shell.len();
        for (i, &v) in shell.iter().enumerate() {
            let (sin, cos) = sin_cos(2.0 * std::f64::consts::PI * i as f64 / k as f64 + first);
            out.insert(g.id(v), (radius * cos + center.0, radius * sin + center.1));
        }
    }
    in_range(out)
}

/// Random layout: independent uniform coordinates in `[0, 1)` shifted by `center`, seeded.
pub fn random_layout(snapshot: &Snapshot, center: Point, seed: u64) -> Result<NodeMap<Point>> {
    check_finite(&[("center", center.0), ("center", center.1)])?;
    let g = snapshot.frozen();
    let mut rng = Rng::new(seed);
    Ok(to_map(
        &g,
        (0..g.n()).map(|v| (v, (rng.unit() + center.0, rng.unit() + center.1))),
    ))
}

/// Spring layout by Fruchterman and Reingold's force-directed algorithm, as NetworkX's
/// `spring_layout` (dense variant): random initial positions (seeded), optimal distance
/// `k = 1 / sqrt(n)` by default, attraction along edges (weights as strengths when
/// `weighted`; in a directed graph each node is pulled along its outgoing arcs, as NetworkX's
/// adjacency matrix rows do), repulsion between all pairs, a temperature cooling linearly over
/// `iterations` steps, stopping early once the mean displacement is below `threshold`;
/// rescaled. `InvalidArgument` unless `k` is positive and finite (whatever the graph), if
/// `threshold` is NaN, or if `k` is so large or small that the forces overflow and no finite
/// position results.
#[allow(clippy::too_many_arguments)]
pub fn spring_layout(
    snapshot: &Snapshot,
    k: Option<f64>,
    iterations: usize,
    threshold: f64,
    weighted: bool,
    scale: f64,
    center: Point,
    seed: u64,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    if threshold.is_nan() {
        return Err(Error::InvalidArgument("threshold must not be NaN".into()));
    }
    let g = snapshot.frozen();
    if let Some(k) = k {
        check_positive("k", k)?;
    }
    let n = g.n();
    let nodes: Vec<usize> = (0..n).collect();
    if n == 0 {
        return Ok(NodeMap::new());
    }
    if n == 1 {
        return shifted(&g, &nodes, vec![(0.0, 0.0)], center);
    }
    let k = k.unwrap_or_else(|| (1.0 / n as f64).sqrt());
    let mut rng = Rng::new(seed);
    let mut pos: Vec<Point> = (0..n).map(|_| (rng.unit(), rng.unit())).collect();
    // The adjacency matrix as NetworkX's `to_numpy_array` builds it: row `u` holds the arcs
    // leaving `u` (both directions of an undirected edge), so each of two opposite arcs pulls
    // its own tail with its own weight. Self-loops exert no force.
    let mut adj = square(n, 0.0f64)?;
    for (u, v, w) in g.edge_list() {
        let x = if weighted { w as f64 } else { 1.0 };
        adj[u * n + v] = x;
        if !g.directed {
            adj[v * n + u] = x;
        }
    }
    let span = |p: &[Point]| {
        let (mut x0, mut x1, mut y0, mut y1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for &(x, y) in p {
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        (x1 - x0).max(y1 - y0)
    };
    let mut t = span(&pos) * 0.1;
    let dt = t / (iterations as f64 + 1.0);
    for _ in 0..iterations {
        let mut moves = vec![(0.0f64, 0.0f64); n];
        for i in 0..n {
            g.tick_by(1 + n / 16);
            let (mut fx, mut fy) = (0.0, 0.0);
            for j in 0..n {
                if i == j {
                    continue;
                }
                let (dx, dy) = (pos[i].0 - pos[j].0, pos[i].1 - pos[j].1);
                let d = (dx * dx + dy * dy).sqrt().max(0.01);
                let f = k * k / (d * d) - adj[i * n + j] * d / k;
                fx += dx * f;
                fy += dy * f;
            }
            let len = hypot(fx, fy);
            let len = if len < 0.01 { 0.1 } else { len };
            moves[i] = (fx * t / len, fy * t / len);
        }
        let mut norm = 0.0;
        for i in 0..n {
            pos[i].0 += moves[i].0;
            pos[i].1 += moves[i].1;
            norm += moves[i].0 * moves[i].0 + moves[i].1 * moves[i].1;
        }
        t -= dt;
        if norm.sqrt() / (n as f64) < threshold {
            break;
        }
    }
    if !all_finite(pos.iter()) {
        return Err(Error::InvalidArgument(format!(
            "k = {k} makes the spring forces overflow"
        )));
    }
    rescale(&mut pos, scale);
    shifted(&g, &nodes, pos, center)
}

/// Kamada–Kawai layout: positions whose Euclidean distances approximate the graph distances
/// (path length with `weighted`, hops otherwise), minimizing the Kamada–Kawai energy
/// `sum (|x_i - x_j| - d_ij)^2 / d_ij^2` by stress majorization (SMACOF) from the circular
/// layout, for at most `iterations` rounds or until the relative improvement is below `1e-9`;
/// rescaled. Unreachable pairs get the largest finite distance plus one (NetworkX uses 10^6).
/// Nodes at distance zero of each other (joined by edges of weight 0, with `weighted`) share one
/// position. The arcs of a directed graph count in both directions, of two opposite ones the
/// one of the smaller weight.
pub fn kamada_kawai_layout(
    snapshot: &Snapshot,
    iterations: usize,
    weighted: bool,
    scale: f64,
    center: Point,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    let g = snapshot.frozen();
    let n = g.n();
    let nodes: Vec<usize> = (0..n).collect();
    if n <= 1 {
        return shifted(&g, &nodes, vec![(0.0, 0.0); n], center);
    }
    // Undirected distances.
    let undirected = if g.directed {
        super::to_undirected(snapshot, false)?.frozen()
    } else {
        g.clone()
    };
    let mut d = square(n, 0.0f64)?;
    let mut longest = 0.0f64;
    for s in 0..n {
        let tree = search(&undirected, &[s], weighted, false, None, None);
        for t in 0..n {
            if tree.dist[t] != INF {
                d[s * n + t] = tree.dist[t] as f64;
                longest = longest.max(d[s * n + t]);
            } else {
                d[s * n + t] = f64::INFINITY;
            }
        }
    }
    for x in d.iter_mut() {
        if !x.is_finite() {
            *x = longest + 1.0;
        }
    }
    let w = |i: usize, j: usize| -> f64 {
        let x = d[i * n + j];
        if i == j || x <= 0.0 {
            0.0
        } else {
            1.0 / (x * x)
        }
    };
    let mut pos: Vec<Point> = (0..n)
        .map(|i| {
            let (sin, cos) = sin_cos(2.0 * std::f64::consts::PI * i as f64 / n as f64);
            (longest.max(1.0) * cos, longest.max(1.0) * sin)
        })
        .collect();
    // Nodes at distance zero are equally far from every other node, so they move as one: `first`
    // is the first node of each such group.
    let first: Vec<usize> = (0..n)
        .map(|i| {
            g.tick_by(1 + i / 32);
            (0..i).find(|&j| d[i * n + j] == 0.0).unwrap_or(i)
        })
        .collect();
    for i in 0..n {
        pos[i] = pos[first[i]];
    }
    let mut groups: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        groups[first[i]].push(i);
    }
    let stress = |p: &[Point]| -> f64 {
        let mut s = 0.0;
        for i in 0..n {
            g.tick_by(1 + n / 16);
            for j in i + 1..n {
                let e =
                    ((p[i].0 - p[j].0).powi(2) + (p[i].1 - p[j].1).powi(2)).sqrt() - d[i * n + j];
                s += w(i, j) * e * e;
            }
        }
        s
    };
    let wsum: Vec<f64> = (0..n).map(|i| (0..n).map(|j| w(i, j)).sum()).collect();
    let mut current = stress(&pos);
    for _ in 0..iterations {
        // Localized SMACOF (Gauss-Seidel style) update of every node.
        for i in 0..n {
            if wsum[i] == 0.0 || first[i] != i {
                continue;
            }
            g.tick_by(1 + n / 16);
            let (mut x, mut y) = (0.0, 0.0);
            for j in 0..n {
                if i == j || w(i, j) == 0.0 {
                    continue;
                }
                let (dx, dy) = (pos[i].0 - pos[j].0, pos[i].1 - pos[j].1);
                let dist = (dx * dx + dy * dy).sqrt().max(1e-12);
                let wij = w(i, j);
                x += wij * (pos[j].0 + d[i * n + j] * dx / dist);
                y += wij * (pos[j].1 + d[i * n + j] * dy / dist);
            }
            for &member in &groups[i] {
                pos[member] = (x / wsum[i], y / wsum[i]);
            }
        }
        let next = stress(&pos);
        let done = current - next <= 1e-9 * current.max(1e-300);
        current = next;
        if done {
            break;
        }
    }
    rescale(&mut pos, scale);
    shifted(&g, &nodes, pos, center)
}

/// Spectral layout: the eigenvectors of the second and third smallest Laplacian eigenvalues as
/// coordinates (signs chosen so that the first nonzero entry is positive; weights as strengths
/// when `weighted`), as NetworkX's dense `spectral_layout`; rescaled. Two nodes or fewer are
/// placed as NetworkX does (on a horizontal line). The eigenvectors of a repeated eigenvalue
/// are chosen as in [`fiedler_vector`](super::fiedler_vector). In a disconnected graph 0 is
/// repeated: the first coordinate separates the second component from the first one, and the
/// second coordinate the third component from both.
pub fn spectral_layout(
    snapshot: &Snapshot,
    weighted: bool,
    scale: f64,
    center: Point,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    let g = snapshot.frozen();
    let n = g.n();
    let nodes: Vec<usize> = (0..n).collect();
    match n {
        0 => return Ok(NodeMap::new()),
        1 => return shifted(&g, &nodes, vec![(0.0, 0.0)], center),
        2 => {
            let mut pos = vec![(0.0, 0.0), (1.0, 0.0)];
            rescale(&mut pos, scale);
            return shifted(&g, &nodes, pos, center);
        }
        _ => {}
    }
    // Eigenvectors of 0 besides the constant one, from the components.
    let components = linked_components(&g, weighted);
    let mut axes: Vec<Vec<f64>> = (1..components.len().min(3))
        .map(|k| {
            let (inside, outside) = (components[..k].concat(), &components[k]);
            let (a, b) = (1.0 / inside.len() as f64, 1.0 / outside.len() as f64);
            let mut x = vec![0.0; n];
            inside.iter().for_each(|&v| x[v] = a / (a + b).sqrt());
            outside.iter().for_each(|&v| x[v] = -b / (a + b).sqrt());
            x
        })
        .collect();
    if axes.len() < 2 {
        // The arcs in both directions add up; self-loops cancel in the Laplacian.
        // The factorization turns the matrix into a second one.
        check_dense(n, n, 2 * size_of::<f64>())?;
        let mut conductances = square(n, 0.0f64)?;
        for (u, v, w) in g.edge_list() {
            if u != v {
                let x = if weighted { w as f64 } else { 1.0 };
                conductances[u * n + v] += x;
                conductances[v * n + u] += x;
            }
        }
        let modes = modes(conductances, &vec![1.0; n])?.smallest(2 - axes.len());
        axes.extend(modes.into_iter().map(|mode| mode.vector));
    }
    let mut pos: Vec<Point> = (0..n).map(|v| (axes[0][v], axes[1][v])).collect();
    rescale(&mut pos, scale);
    shifted(&g, &nodes, pos, center)
}

/// Bipartite layout (NetworkX's `bipartite_layout`): `nodes` on one line (in the given order)
/// and the rest on a parallel line (in ID order), each evenly spread, the lines `aspect_ratio`
/// apart before rescaling; vertical lines, or horizontal ones with `horizontal`.
pub fn bipartite_layout(
    snapshot: &Snapshot,
    nodes: &[&str],
    horizontal: bool,
    scale: f64,
    center: Point,
    aspect_ratio: f64,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    check_finite(&[("aspect_ratio", aspect_ratio)])?;
    let g = snapshot.frozen();
    let mut top: Vec<usize> = Vec::new();
    let mut in_top = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        if !in_top[v] {
            in_top[v] = true;
            top.push(v);
        }
    }
    let bottom: Vec<usize> = (0..g.n()).filter(|&v| !in_top[v]).collect();
    let (height, width) = (1.0, aspect_ratio);
    let spaced = |k: usize, i: usize| {
        if k <= 1 {
            0.0
        } else {
            height * i as f64 / (k - 1) as f64
        }
    };
    let mut pos: Vec<Point> = top
        .iter()
        .enumerate()
        .map(|(i, _)| (0.0, spaced(top.len(), i)))
        .collect();
    pos.extend(
        bottom
            .iter()
            .enumerate()
            .map(|(i, _)| (width, spaced(bottom.len(), i))),
    );
    for p in pos.iter_mut() {
        p.0 -= width / 2.0;
        p.1 -= height / 2.0;
    }
    rescale(&mut pos, scale);
    if horizontal {
        pos.iter_mut().for_each(|p| *p = (p.1, p.0));
    }
    let order: Vec<usize> = top.into_iter().chain(bottom).collect();
    shifted(&g, &order, pos, center)
}

/// Multipartite layout (NetworkX's `multipartite_layout` with a dict of layers): one line per
/// layer, layers in ascending order of their key, nodes in the given order within a layer;
/// only listed nodes are placed. `InvalidArgument` if a layer key or node is listed twice.
pub fn multipartite_layout(
    snapshot: &Snapshot,
    layers: &[(i64, Vec<&str>)],
    horizontal: bool,
    scale: f64,
    center: Point,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    let g = snapshot.frozen();
    let mut sorted: Vec<&(i64, Vec<&str>)> = layers.iter().collect();
    sorted.sort_by_key(|(key, _)| *key);
    if let Some(pair) = sorted.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::InvalidArgument(format!(
            "layer {} appears more than once",
            pair[0].0
        )));
    }
    let mut placed = vec![false; g.n()];
    let width = sorted.len() as f64;
    let mut order = Vec::new();
    let mut pos: Vec<Point> = Vec::new();
    for (i, (_, members)) in sorted.iter().enumerate() {
        let members = g.indexes(members)?;
        let height = members.len() as f64;
        for (j, &v) in members.iter().enumerate() {
            if std::mem::replace(&mut placed[v], true) {
                return Err(Error::InvalidArgument(format!(
                    "node {:?} is in two layers",
                    &*g.ids[v]
                )));
            }
            order.push(v);
            pos.push((
                i as f64 - (width - 1.0) / 2.0,
                j as f64 - (height - 1.0) / 2.0,
            ));
        }
    }
    rescale(&mut pos, scale);
    if horizontal {
        pos.iter_mut().for_each(|p| *p = (p.1, p.0));
    }
    shifted(&g, &order, pos, center)
}

/// Spiral layout (NetworkX's `spiral_layout`): node `i` (in ID order) at radius `i` and angle
/// `resolution * i`, or, with `equidistant`, at unit spacing along an Archimedean spiral;
/// rescaled. `InvalidArgument` for a non-finite `resolution`, and with `equidistant` for one
/// so close to 0 that the spiral's first angle `resolution + 2 / resolution` is not finite.
pub fn spiral_layout(
    snapshot: &Snapshot,
    scale: f64,
    center: Point,
    resolution: f64,
    equidistant: bool,
) -> Result<NodeMap<Point>> {
    check_frame(scale, center)?;
    let g = snapshot.frozen();
    let (chord, step) = (1.0, 0.5);
    let first = resolution + chord / (step * resolution);
    if !resolution.is_finite() || (equidistant && !first.is_finite()) {
        return Err(Error::InvalidArgument(format!(
            "resolution must be finite{}, got {resolution}",
            if equidistant {
                " and not too close to 0 for an equidistant spiral"
            } else {
                ""
            }
        )));
    }
    let n = g.n();
    let nodes: Vec<usize> = (0..n).collect();
    if n == 0 {
        return Ok(NodeMap::new());
    }
    if n == 1 {
        return shifted(&g, &nodes, vec![(0.0, 0.0)], center);
    }
    let mut pos: Vec<Point> = Vec::with_capacity(n);
    if equidistant {
        let mut theta = first;
        for _ in 0..n {
            let r = step * theta;
            theta += chord / r;
            let (sin, cos) = sin_cos(theta);
            pos.push((cos * r, sin * r));
        }
    } else {
        let resolution = reduced_angle(resolution);
        for i in 0..n {
            let (r, (sin, cos)) = (i as f64, sin_cos(resolution * i as f64));
            pos.push((r * cos, r * sin));
        }
    }
    if !all_finite(pos.iter()) {
        return Err(Error::InvalidArgument(format!(
            "resolution {resolution} puts the spiral beyond the floating-point range"
        )));
    }
    rescale(&mut pos, scale);
    shifted(&g, &nodes, pos, center)
}
