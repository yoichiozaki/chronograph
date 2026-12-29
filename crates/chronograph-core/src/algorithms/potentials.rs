//! Shortest augmenting paths with potentials, as the flows and matchings of minimum cost use them.
//!
//! Every node `x` has a potential `p(x)`, and searches take the reduced cost `c + p(x) - p(y)` for
//! an arc `x -> y` of cost `c`. All paths between two nodes change by the same amount, so the
//! shortest ones stay the same. After a search the potentials grow by the distances, which keeps
//! the reduced costs of the residual arcs nonnegative (0 on the path found, so also on the arcs
//! back): Dijkstra's algorithm works although arcs back have negative costs. The searches differ
//! in when they stop, and so in the distance that a node counts with:
//!
//! - `min_cost_flow` (sparse, with a heap) settles every node that it reaches. A node that it does
//!   not reach keeps its potential: no later search reaches it either.
//! - `minimum_weight_full_matching` (sparse, with a heap) stops at the first free column. The nodes
//!   that are not settled count with the distance of that column.
//! - `assign` in `misc.rs` (dense, a scan of all columns for each row, exact numbers of the width
//!   that the costs need) stops there too, but takes the distance of the column away from all
//!   nodes, so only settled ones change. Its row potentials have the opposite sign, and a new
//!   row starts with potential 0, so only its own reduced costs can be negative.

/// The reduced cost of an arc of cost `cost` between nodes with these potentials.
pub(super) fn reduced(cost: i128, from: i128, to: i128) -> i128 {
    let reduced = cost + from - to;
    debug_assert!(reduced >= 0, "the potentials do not fit the arc");
    reduced
}
