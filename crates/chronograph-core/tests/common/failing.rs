//! Conditions that can fail, for the tests of what may be evaluated before what.

/// Conditions on the node `a`, the relationship `r`, the path `p` and the number `u` that raise an error on some nodes and
/// relationships, at least if attributes hold values of several types. Each fails for one reason that the engine must know.
/// (`x` is an attribute of nodes, and `w` one of relationships.)
pub const CAN_FAIL: [&str; 97] = [
    // What is no truth value.
    "a.x",
    "$text",
    "NOT a.x",
    "(u OR a.x = 0)",
    "(a.x = 0 OR u)",
    "(a.x = 0 XOR COUNT { (a)-->(q) })",
    "(a.x = 0 OR [i IN [1] | i])",
    "(a.x.y = 1 OR true)",
    "(true XOR a.x.y = 1)",
    "coalesce(5)",
    "coalesce([a.x])",
    "coalesce(a.x, true)",
    "CASE WHEN a.x THEN true ELSE true END",
    "CASE WHEN a.x = 0 THEN true WHEN $text THEN true ELSE true END",
    "CASE WHEN a.x = 0 THEN true WHEN {k: a.x} THEN true ELSE true END",
    "CASE WHEN true THEN a.x ELSE true END",
    "CASE WHEN false THEN true ELSE a.x END",
    "any(i IN [1] WHERE i)",
    "[i IN [1] WHERE i | 1] = [1]",
    "EXISTS { (a)-->(q) WHERE q.x }",
    // Parts that fail, in every place.
    "a.x.y = 1",
    "1 = a.x.y",
    "1 < 2 < a.x.y",
    "a.x - 1 = 0",
    "a.x.y IS NULL",
    "(a.x.y = 1) IS NULL",
    "(1 = a.x.y) IS NULL",
    "coalesce(a.x.y, 1) = 1",
    "coalesce(1, a.x.y) = 1",
    "[a.x.y] = [1]",
    "{k: a.x.y} = 1",
    "a.x STARTS WITH a.x.y",
    "a.x ENDS WITH a.x.y",
    "a.x CONTAINS a.x.y",
    "a.x IN [a.x.y]",
    "coalesce(true, a.x.y)",
    "CASE a.x.y WHEN 1 THEN true ELSE true END",
    "CASE WHEN a.x.y = 1 THEN true ELSE true END",
    "CASE WHEN true THEN a.x.y = 1 ELSE true END",
    "CASE WHEN false THEN true ELSE a.x.y = 1 END",
    // What is no list.
    "a.x IN 5",
    "a.x IN $text",
    "a.x IN a.x",
    "any(i IN r.w WHERE true)",
    "any(i IN r.w.x WHERE true)",
    "[i IN r.w | 1] = [1]",
    "a.x IN [i IN r.w | 1]",
    // Variables that hold something else than what is asked for.
    "u.x = 1",
    "u:L",
    "id(u) = 1",
    "p.x = 1",
    "p:T",
    "id(p) = 'n1'",
    "labels(r) = ['L']",
    "degree(r) = 1",
    "type(a) = 'T'",
    "startNode(a) = 1",
    "labels(endNode(a)) = []",
    "labels(startNode(a)) IS NULL",
    "EXISTS { ()-[t*1..2]->() WHERE t.w = 1 }",
    "EXISTS { ()-[t*1..2]->() WHERE t:T }",
    "EXISTS { ()-[t*1..2]->() WHERE id(t) = 1 }",
    "EXISTS { ()-[t*1..2]->() WHERE type(t) = 'T' }",
    "EXISTS { way = (a)-->() WHERE way.w = 1 }",
    "EXISTS { MATCH shortestPath((a)-[t*]->(q)) WHERE t.w = 1 }",
    "EXISTS { MATCH way = shortestPath((a)-[*]->(q)) WHERE way:T }",
    "EXISTS { (r) }",
    "EXISTS { (u)-->(q) }",
    "EXISTS { ()-[a]->() }",
    "EXISTS { ()-[u]->() }",
    "EXISTS { MATCH shortestPath((u)-[*]->(q)) }",
    // Variables of an expression, which can hide others.
    "any(i IN [1] WHERE i.x = 1)",
    "none(a IN [1] WHERE a.x = 1)",
    "[i IN [1] WHERE i.x = 1] = []",
    "[a IN [1] | a.x] = [1]",
    "any(a IN [1] WHERE EXISTS { (a)-->() })",
    "EXISTS { (a)-->(q) WHERE any(q IN [1] WHERE q.x = 1) }",
    // The parts of a subquery.
    "EXISTS { (a)-->(q) WHERE q.x.y = 1 }",
    "COUNT { (a)-->(q) WHERE q.x.y = 1 } > 0",
    "size([(a)-->(q) | q.x.y]) = 1",
    "[(a)-->(q) | q.x.y] = [1]",
    "EXISTS { MATCH (q) RETURN q.x.y AS u }",
    "EXISTS { MATCH (q) RETURN sum(q.x) AS u }",
    "EXISTS { MATCH (q) RETURN q.x AS u ORDER BY 1 - u }",
    "COUNT { MATCH (q) RETURN q.x AS u ORDER BY 1 - u LIMIT 1 } = 1",
    "EXISTS { MATCH (q:None) RETURN q UNION MATCH (q) WHERE q.x.y = 1 RETURN q }",
    "EXISTS { UNWIND [1] AS i MATCH (q) WHERE i.x = 1 }",
    "EXISTS { MATCH (q) WITH q.x AS s WHERE s.x = 1 RETURN s }",
    // The properties of its patterns, which can read only what is bound by then.
    "EXISTS { (q {x: a.x.y}) }",
    "EXISTS { (s)-[{w: a.x.y}]->() }",
    "EXISTS { (q)-->(s {x: q.x.y}) }",
    "EXISTS { MATCH shortestPath((s)-[*]->(q {x: s.x.y})) }",
    "EXISTS { (q {x: q}) }",
    "EXISTS { (s {x: q.x})-->(q) }",
    "EXISTS { ()-[t {w: t}]->() }",
    "EXISTS { (q {x: COUNT { (q)-->() }}) }",
    "EXISTS { (s {x: COUNT { (q)-->() }})-->(q) }",
];

/// `form` with other names for its variables and attributes, or `None` if it uses one that has no other name (`None`).
pub fn named(form: &str, names: &[(&str, Option<&str>)]) -> Option<String> {
    let mut out = String::new();
    for token in form.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let word = token.trim_end_matches(|c: char| !c.is_alphanumeric());
        match names.iter().find(|(name, _)| *name == word) {
            Some((_, other)) => out += (*other)?,
            None => out += word,
        }
        out += &token[word.len()..];
    }
    Some(out)
}
