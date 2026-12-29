"""Graph generators: classic families, small named graphs and seeded random models.

Every generator returns a new root :class:`~chronograph.Snapshot` (call
:meth:`~chronograph.Snapshot.branch` for an editable :class:`~chronograph.Graph`). Nodes are
named by decimal integers (``"0"``, ``"1"``, ...) unless stated otherwise (``grid_2d_graph``
uses ``"i,j"``, ``hypercube_graph`` bit strings and the named datasets their own labels), and
every edge has weight 1 except in ``karate_club_graph(weighted=True)``.

Deterministic generators build the same graphs as their NetworkX namesakes (with ``str``
node names), except that ``havel_hakimi_graph`` breaks ties by node number. Random generators
take a ``seed`` (default 0) and return the same graph on every platform, but not the graph
NetworkX draws for the same seed.

Example::

    from chronograph import algorithms as alg
    from chronograph import generators as gen

    s = gen.karate_club_graph()
    assert (s.node_count, s.edge_count) == (34, 78)
    assert alg.is_isomorphic(gen.cycle_graph(5), gen.circulant_graph(5, [1]))
    a = gen.gnp_random_graph(100, 0.05, seed=7)
    b = gen.gnp_random_graph(100, 0.05, seed=7)
    assert a.content_digest() == b.content_digest()
"""

from chronograph._native import (
    balanced_tree,
    barabasi_albert_graph,
    barbell_graph,
    binomial_tree,
    caveman_graph,
    circulant_graph,
    circular_ladder_graph,
    complete_bipartite_graph,
    complete_graph,
    complete_multipartite_graph,
    connected_caveman_graph,
    cycle_graph,
    empty_graph,
    florentine_families_graph,
    full_rary_tree,
    gnm_random_graph,
    gnp_random_graph,
    grid_2d_graph,
    havel_hakimi_graph,
    hypercube_graph,
    is_graphical,
    karate_club_graph,
    karate_club_mr_hi,
    krackhardt_kite_graph,
    ladder_graph,
    lollipop_graph,
    newman_watts_strogatz_graph,
    path_graph,
    petersen_graph,
    planted_partition_graph,
    powerlaw_cluster_graph,
    random_geometric_graph,
    random_labeled_tree,
    random_regular_graph,
    random_tournament,
    star_graph,
    stochastic_block_model,
    turan_graph,
    watts_strogatz_graph,
    wheel_graph,
)

__all__ = [
    "balanced_tree",
    "barabasi_albert_graph",
    "barbell_graph",
    "binomial_tree",
    "caveman_graph",
    "circulant_graph",
    "circular_ladder_graph",
    "complete_bipartite_graph",
    "complete_graph",
    "complete_multipartite_graph",
    "connected_caveman_graph",
    "cycle_graph",
    "empty_graph",
    "florentine_families_graph",
    "full_rary_tree",
    "gnm_random_graph",
    "gnp_random_graph",
    "grid_2d_graph",
    "havel_hakimi_graph",
    "hypercube_graph",
    "is_graphical",
    "karate_club_graph",
    "karate_club_mr_hi",
    "krackhardt_kite_graph",
    "ladder_graph",
    "lollipop_graph",
    "newman_watts_strogatz_graph",
    "path_graph",
    "petersen_graph",
    "planted_partition_graph",
    "powerlaw_cluster_graph",
    "random_geometric_graph",
    "random_labeled_tree",
    "random_regular_graph",
    "random_tournament",
    "star_graph",
    "stochastic_block_model",
    "turan_graph",
    "watts_strogatz_graph",
    "wheel_graph",
]
