//! Components, in the order in which NetworkX lists them.

use super::{NO_NODE, Neighbors, read};
use crate::cancel::Ticker;
use crate::error::Result;

/// Connected components, each in the order in which a breadth-first search finds its nodes and starting
/// with its first one. The components are in the order of their first nodes. With the incoming lists of a
/// directed graph as `inc`, these are its weak components. `O(n + m)`.
pub fn connected_components(out: Neighbors<'_>, inc: Option<Neighbors<'_>>) -> Vec<Vec<u32>> {
    let mut seen = vec![false; out.node_count()];
    let mut components = Vec::new();
    for v in 0..out.node_count() {
        if !seen[v] {
            components.push(gather(out, inc, v, &mut seen));
        }
    }
    components
}

/// The connected component of `v`, found as by [`connected_components`]. `O(n + m)`.
pub fn component_of(out: Neighbors<'_>, inc: Option<Neighbors<'_>>, v: usize) -> Result<Vec<u32>> {
    out.check([v])?;
    Ok(gather(out, inc, v, &mut vec![false; out.node_count()]))
}

fn gather(
    out: Neighbors<'_>,
    inc: Option<Neighbors<'_>>,
    start: usize,
    seen: &mut [bool],
) -> Vec<u32> {
    let ticker = Ticker::new();
    seen[start] = true;
    let mut nodes = vec![start as u32];
    let mut head = 0;
    while let Some(&u) = nodes.get(head) {
        head += 1;
        for g in std::iter::once(out).chain(inc) {
            let list = g.of(u as usize);
            read(&ticker, list.len());
            for &v in list {
                if !std::mem::replace(&mut seen[v as usize], true) {
                    nodes.push(v);
                }
            }
        }
    }
    nodes
}

/// Strongly connected components of a directed graph, each when a depth-first search from the first
/// node that it has not seen is done with it: a component comes after all those that it leads to.
/// `O(n + m)`.
pub fn strongly_connected_components(out: Neighbors<'_>) -> Vec<Vec<u32>> {
    /// The place in the search of a node whose component is known.
    const FOUND: u32 = 0;
    let ticker = Ticker::new();
    let n = out.node_count();
    // For every node its place in the search from 1 on, and then the smallest one that it leads to.
    let mut low = vec![NO_NODE; n];
    let mut places = 0;
    let mut path: Vec<(u32, usize, u32)> = Vec::new();
    // Nodes whose lists are done and whose components are not.
    let mut waiting: Vec<u32> = Vec::new();
    let mut components = Vec::new();
    for start in 0..n {
        if low[start] != NO_NODE {
            continue;
        }
        places += 1;
        low[start] = places;
        path.push((start as u32, 0, places));
        while let Some(&mut (v, ref mut next, place)) = path.last_mut() {
            ticker.tick();
            let list = out.of(v as usize);
            let mut deeper = None;
            while let Some(&w) = list.get(*next) {
                *next += 1;
                match low[w as usize] {
                    NO_NODE => {
                        deeper = Some(w);
                        break;
                    }
                    FOUND => {}
                    other => low[v as usize] = low[v as usize].min(other),
                }
            }
            if let Some(w) = deeper {
                places += 1;
                low[w as usize] = places;
                path.push((w, 0, places));
                continue;
            }
            path.pop();
            let lowest = low[v as usize];
            if lowest == place {
                let first = waiting
                    .iter()
                    .rposition(|&w| low[w as usize] < place)
                    .map_or(0, |i| i + 1);
                let mut component = waiting.split_off(first);
                component.push(v);
                for &w in &component {
                    low[w as usize] = FOUND;
                }
                components.push(component);
            } else {
                waiting.push(v);
                if let Some(&(parent, ..)) = path.last() {
                    low[parent as usize] = low[parent as usize].min(lowest);
                }
            }
        }
    }
    components
}

/// Strongly connected components as Kosaraju's method finds them: with a search from the last node, and
/// then from the last one left, with which a depth-first search against the edges is done. A component
/// comes after all those that it leads to. `O(n + m)`.
pub fn kosaraju_components(out: Neighbors<'_>, inc: Neighbors<'_>) -> Result<Vec<Vec<u32>>> {
    let order = super::dfs_postorder(inc, None, None)?;
    let ticker = Ticker::new();
    let mut seen = vec![false; out.node_count()];
    let mut components = Vec::new();
    for &root in order.iter().rev() {
        if std::mem::replace(&mut seen[root as usize], true) {
            continue;
        }
        let mut component = vec![root];
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            let list = out.of(v as usize);
            read(&ticker, list.len());
            for &w in list {
                if !std::mem::replace(&mut seen[w as usize], true) {
                    component.push(w);
                    stack.push(w);
                }
            }
        }
        components.push(component);
    }
    Ok(components)
}

/// The edges of the biconnected components of an undirected graph: each edge in the direction in which a
/// depth-first search goes through it, each component when the search is done with it. A self-loop is in
/// the one that the search is in when it comes by, and in none at the node where it begins. `O(n + m)`.
pub fn biconnected_component_edges(g: Neighbors<'_>) -> Vec<Vec<(u32, u32)>> {
    let mut components = Vec::new();
    biconnected(g, |component| components.push(component), |_| {});
    components
}

/// The nodes whose removal disconnects their component, in the order in which a depth-first search finds
/// that out. `O(n + m)`.
pub fn articulation_points(g: Neighbors<'_>) -> Vec<u32> {
    let mut seen = vec![false; g.node_count()];
    let mut nodes = Vec::new();
    biconnected(
        g,
        |_| {},
        |v| {
            if !std::mem::replace(&mut seen[v as usize], true) {
                nodes.push(v);
            }
        },
    );
    nodes
}

/// Calls `component` with the edges of every biconnected component, and `cut` for every articulation
/// point, once for every component that it separates.
fn biconnected(
    g: Neighbors<'_>,
    mut component: impl FnMut(Vec<(u32, u32)>),
    mut cut: impl FnMut(u32),
) {
    let ticker = Ticker::new();
    let n = g.node_count();
    let mut found = vec![NO_NODE; n];
    let mut low = vec![0u32; n];
    let mut edges: Vec<(u32, u32)> = Vec::new();
    // The nodes on the way from the start: the node before it, the node, its next neighbor's place in
    // its list, and the place among `edges` of the edge that led to it.
    let mut stack: Vec<(u32, u32, usize, usize)> = Vec::new();
    for start in 0..n as u32 {
        if found[start as usize] != NO_NODE {
            continue;
        }
        found[start as usize] = 0;
        low[start as usize] = 0;
        let mut count = 1;
        let mut children = 0;
        stack.push((start, start, 0, 0));
        while let Some(&mut (before, v, ref mut next, entered)) = stack.last_mut() {
            ticker.tick();
            let list = g.of(v as usize);
            let mut deeper = None;
            while let Some(&w) = list.get(*next) {
                *next += 1;
                if w == before {
                    continue;
                }
                match found[w as usize] {
                    NO_NODE => {
                        deeper = Some(w);
                        break;
                    }
                    // (An edge that the search has come by from the other end leads to a later node.)
                    there if there <= found[v as usize] => {
                        low[v as usize] = low[v as usize].min(there);
                        edges.push((v, w));
                    }
                    _ => {}
                }
            }
            if let Some(w) = deeper {
                found[w as usize] = count;
                low[w as usize] = count;
                count += 1;
                stack.push((v, w, 0, edges.len()));
                edges.push((v, w));
                continue;
            }
            stack.pop();
            match stack.len() {
                0 => {}
                1 => {
                    children += 1;
                    component(edges.split_off(entered));
                }
                _ => {
                    if low[v as usize] >= found[before as usize] {
                        cut(before);
                        component(edges.split_off(entered));
                    }
                    low[before as usize] = low[before as usize].min(low[v as usize]);
                }
            }
        }
        edges.clear();
        if children > 1 {
            cut(start);
        }
    }
}

/// The bridges `(u, v)` of an undirected graph with `u < v`, in the order of `u` and of its list.
/// `O(n + m)`.
pub fn bridges(g: Neighbors<'_>) -> Vec<(u32, u32)> {
    let mut bridge = Vec::new();
    biconnected(
        g,
        |component| {
            let mut edges = component.iter().filter(|(u, v)| u != v);
            if let (Some(&(u, v)), None) = (edges.next(), edges.next()) {
                bridge.push((u.min(v), u.max(v)));
            }
        },
        |_| {},
    );
    // They have to come in the order of the lists, so they are looked up there by their first node.
    let n = g.node_count();
    let ticker = Ticker::new();
    let mut first = vec![0usize; n + 1];
    for &(u, _) in &bridge {
        first[u as usize + 1] += 1;
    }
    for v in 0..n {
        first[v + 1] += first[v];
    }
    let mut next = first.clone();
    let mut heads = vec![0u32; bridge.len()];
    for &(u, v) in &bridge {
        heads[next[u as usize]] = v;
        next[u as usize] += 1;
    }
    let mut marked = vec![NO_NODE; n];
    let mut out = Vec::with_capacity(bridge.len());
    for u in 0..n {
        ticker.tick();
        let heads = &heads[first[u]..first[u + 1]];
        if heads.is_empty() {
            continue;
        }
        for &v in heads {
            marked[v as usize] = u as u32;
        }
        let list = g.of(u);
        read(&ticker, list.len());
        out.extend(
            list.iter()
                .filter(|&&v| marked[v as usize] == u as u32)
                .map(|&v| (u as u32, v)),
        );
    }
    out
}
