//! Work of incremental PageRank updates compared with a build, on random directed graphs.
//!
//! ```text
//! cargo run --release -p chronograph-core --example pagerank_updates
//! ```

use chronograph_core::{Graph, PageRankIndex};

fn main() {
    let mut state: u64 = 7;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for n in [3_000usize, 30_000] {
        let ids: Vec<String> = (0..n).map(|i| format!("v{i:05}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for _ in 0..4 * n {
            let (u, v) = (next() as usize % n, next() as usize % n);
            let _ = g.add_edge(&ids[u], &ids[v], 1);
        }
        let base = g.commit("base");
        for tolerance in [1e-6, 1e-4] {
            let index = PageRankIndex::build(&base, 0.85, tolerance).unwrap();
            let mut arc = base.branch();
            arc.add_edge("v00001", "v00002", 1).ok();
            let with_arc = index.at(&arc.commit("arc")).unwrap();
            let mut node = base.branch();
            node.add_node("newcomer").unwrap();
            node.add_edge("newcomer", "v00003", 1).unwrap();
            let with_node = index.at(&node.commit("node")).unwrap();
            println!(
                "n={n:>6} tolerance={tolerance:e}: build {:>8} pushes | one arc {:>8} | one node \
                 with an arc {:>8} | error bounds {:.1e} {:.1e}",
                index.stats().pushes,
                with_arc.stats().pushes,
                with_node.stats().pushes,
                with_arc.error_bound(),
                with_node.error_bound()
            );
        }
    }
}
