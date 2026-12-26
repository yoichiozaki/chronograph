//! SPARQL 1.1 Update on a workspace under the RDF mapping.
//!
//! A request is a sequence of operations; each one reads the workspace as the operations before
//! it left it. The whole request runs in one transaction of the workspace: if any operation
//! fails, nothing changes. Changes of triples without blank nodes and annotations are applied
//! to the parallel edges they touch (adding and removing nodes as they gain their first or
//! lose their last triple). Changes that involve blank nodes or annotations re-derive the
//! mapping of the whole workspace (stable blank node labels, folded annotations), exactly as if
//! the resulting dataset were loaded with `rdf::load_into`, and apply the difference.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::algebra::{Op, TPos, TTriple, Translator};
use super::ast::{
    DatasetClause, Elem, GraphTarget, Group, Operation, QuadPattern, TermPat, TransferKind,
    UpdateOp,
};
use super::eval::{Dataset, Eval, Random, Row, Settings};
use super::store::{GraphSel, Store, Tid};
use super::unbox;
use crate::attrs::Value;
use crate::error::{Error, Result};
use crate::graph::Graph;
use crate::multi::decode_record;
use crate::rdf::mapping::{edge_key, require_rdf_graph};
use crate::rdf::{Iri, Quad, Term, Triple};

/// What an update request changed: the quads (triples in a graph) that each operation removed
/// from the dataset and added to it, summed over the operations. A quad that one operation
/// deletes and inserts again is neither removed nor added.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateStats {
    /// Operations executed.
    pub operations: usize,
    /// Quads that an operation removed.
    pub deleted: usize,
    /// Quads that an operation added.
    pub inserted: usize,
}

/// Runs the operations. The base IRI of `settings` is that of the operations without their own.
pub(crate) fn run(
    graph: &mut Graph,
    ops: &[Operation],
    settings: &Settings,
) -> Result<UpdateStats> {
    require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let mut stats = UpdateStats::default();
    graph.transaction(|g| {
        let mut names = Names {
            blanks: 0,
            random: Random::new(settings.seed),
        };
        for Operation { op, base } in ops {
            let settings = Settings {
                base: base.clone().or_else(|| settings.base.clone()),
                ..settings.clone()
            };
            apply(g, op, &settings, &mut names, &mut stats)?;
            stats.operations += 1;
        }
        Ok(())
    })?;
    Ok(stats)
}

/// What the operations of one request make up, each going on where the one before it stopped.
struct Names {
    /// The template blank nodes labelled so far.
    blanks: u64,
    random: Random,
}

fn not_found(what: &str) -> Error {
    Error::InvalidArgument(format!(
        "{what} does not exist (an RDF dataset has no empty graphs; use SILENT to ignore this)"
    ))
}

fn apply(
    g: &mut Graph,
    op: &UpdateOp,
    settings: &Settings,
    names: &mut Names,
    stats: &mut UpdateStats,
) -> Result<()> {
    match op {
        UpdateOp::InsertData(quads) => {
            let store = Store::of_graph(g);
            let mut blanks = HashMap::new();
            let mut out = Vec::new();
            for q in quads {
                if let Some(quad) = ground_quad(&store, q, &mut blanks, &mut names.blanks)? {
                    out.push(quad);
                }
            }
            change(g, &[], &out, stats)
        }
        UpdateOp::DeleteData(quads) => {
            let store = Store::of_graph(g);
            let mut blanks = HashMap::new();
            let mut out = Vec::new();
            for q in quads {
                if let Some(quad) = ground_quad(&store, q, &mut blanks, &mut names.blanks)? {
                    out.push(quad);
                }
            }
            change(g, &out, &[], stats)
        }
        UpdateOp::DeleteWhere(quads) => {
            let pattern = quads_pattern(quads);
            let deleted = modify(g, None, quads, &[], None, &pattern, settings, names)?.0;
            change(g, &deleted, &[], stats)
        }
        UpdateOp::Modify {
            with,
            delete,
            insert,
            using,
            pattern,
        } => {
            let (d, i) = modify(
                g,
                with.as_ref(),
                delete,
                insert,
                using.as_ref(),
                pattern,
                settings,
                names,
            )?;
            change(g, &d, &i, stats)
        }
        UpdateOp::Load {
            silent,
            source,
            into,
        } => {
            if *silent {
                Ok(())
            } else {
                let target = into
                    .as_ref()
                    .map_or("the default graph".into(), |g| format!("<{}>", g.as_str()));
                Err(Error::InvalidArgument(format!(
                    "LOAD <{}> into {target} is not supported: Chronograph does not fetch \
                     documents (read it with rdf::parse and insert its triples)",
                    source.as_str()
                )))
            }
        }
        UpdateOp::Clear { silent, target } | UpdateOp::Drop { silent, target } => {
            let quads = dataset_quads(g)?;
            let doomed: Vec<Quad> = match target {
                GraphTarget::Default => quads.into_iter().filter(|q| q.graph.is_none()).collect(),
                GraphTarget::AllNamed => quads.into_iter().filter(|q| q.graph.is_some()).collect(),
                GraphTarget::All => quads,
                GraphTarget::Named(name) => {
                    let gt = Term::Iri(name.clone());
                    let doomed: Vec<Quad> = quads
                        .into_iter()
                        .filter(|q| q.graph.as_ref() == Some(&gt))
                        .collect();
                    if doomed.is_empty() && !*silent {
                        return Err(not_found(&format!("the graph <{}>", name.as_str())));
                    }
                    doomed
                }
            };
            change(g, &doomed, &[], stats)
        }
        UpdateOp::Create { silent, graph } => {
            let gt = Term::Iri(graph.clone());
            let exists = dataset_quads(g)?
                .iter()
                .any(|q| q.graph.as_ref() == Some(&gt));
            if exists && !*silent {
                return Err(Error::InvalidArgument(format!(
                    "the graph <{}> already exists",
                    graph.as_str()
                )));
            }
            // An empty graph has no representation: creating one changes nothing.
            Ok(())
        }
        UpdateOp::Transfer {
            kind,
            silent,
            from,
            to,
        } => {
            if from == to {
                return Ok(());
            }
            let quads = dataset_quads(g)?;
            let name = |i: &Option<Iri>| i.as_ref().map(|i| Term::Iri(i.clone()));
            let (src, dst) = (name(from), name(to));
            let source: Vec<&Quad> = quads.iter().filter(|q| q.graph == src).collect();
            if source.is_empty()
                && let Some(f) = from
            {
                if *silent {
                    return Ok(());
                }
                return Err(not_found(&format!("the graph <{}>", f.as_str())));
            }
            let mut deleted: Vec<Quad> = Vec::new();
            if *kind != TransferKind::Add {
                deleted.extend(quads.iter().filter(|q| q.graph == dst).cloned());
            }
            if *kind == TransferKind::Move {
                deleted.extend(source.iter().map(|q| (*q).clone()));
            }
            let inserted: Vec<Quad> = source
                .iter()
                .map(|q| Quad {
                    graph: dst.clone(),
                    ..(*q).clone()
                })
                .collect();
            change(g, &deleted, &inserted, stats)
        }
    }
}

/// The group pattern of `DELETE WHERE`: its quads as triples and `GRAPH` blocks.
fn quads_pattern(quads: &[QuadPattern]) -> Group {
    let mut elems = Vec::new();
    let mut default = Vec::new();
    let mut graphs: Vec<(TermPat, Vec<super::ast::TriplePattern>)> = Vec::new();
    for q in quads {
        let t = super::ast::TriplePattern {
            subject: q.triple.subject.clone(),
            predicate: match &q.triple.predicate {
                TermPat::Var(v) => super::ast::Pred::Var(v.clone()),
                TermPat::Term(Term::Iri(i)) => {
                    super::ast::Pred::Path(super::ast::Path::Iri(i.clone()))
                }
                other => unreachable!("a predicate is a variable or an IRI, not {other:?}"),
            },
            object: q.triple.object.clone(),
        };
        match &q.graph {
            None => default.push(t),
            Some(name) => match graphs.iter_mut().find(|(n, _)| n == name) {
                Some((_, ts)) => ts.push(t),
                None => graphs.push((name.clone(), vec![t])),
            },
        }
    }
    if !default.is_empty() {
        elems.push(Elem::Triples(default));
    }
    for (name, ts) in graphs {
        elems.push(Elem::Graph(name, Group::Elems(vec![Elem::Triples(ts)])));
    }
    Group::Elems(elems)
}

/// Evaluates the pattern of `DELETE ... INSERT ... WHERE` and instantiates its templates.
#[allow(clippy::too_many_arguments)]
fn modify(
    g: &Graph,
    with: Option<&Iri>,
    delete: &[QuadPattern],
    insert: &[QuadPattern],
    using: Option<&DatasetClause>,
    pattern: &Group,
    settings: &Settings,
    names: &mut Names,
) -> Result<(Vec<Quad>, Vec<Quad>)> {
    let mut store = Store::of_graph(g);
    let mut t = Translator::new(&mut store);
    let op: Op = t.group(pattern).map_err(unbox)?;
    let compile = |qs: &[QuadPattern], t: &mut Translator<'_>| -> Vec<TTriple> {
        qs.iter()
            .map(|q| TTriple {
                s: t.tpos(&q.triple.subject),
                p: t.tpos(&q.triple.predicate),
                o: t.tpos(&q.triple.object),
                g: q.graph.as_ref().map(|x| t.tpos(x)),
            })
            .collect()
    };
    let del = compile(delete, &mut t);
    let ins = compile(insert, &mut t);
    let slots = t.names.len();
    let dataset = match using {
        Some(clause) => Dataset::of_clause(clause),
        None => Dataset {
            default: match with {
                Some(w) => GraphSel::Named(w.as_arc().clone()),
                None => GraphSel::Default,
            },
            named: None,
        },
    };
    let Names { blanks, random } = names;
    let mut ev = Eval::new(&mut store, slots, dataset, settings.clone(), random);
    let rows = ev.eval(&op).map_err(unbox)?;
    let deleted = instantiate(&mut ev, &rows, &del, with, blanks, false)?;
    let inserted = instantiate(&mut ev, &rows, &ins, with, blanks, true)?;
    Ok((deleted, inserted))
}

/// A fresh blank node label for the workspace (before the mapping relabels it).
fn fresh_label(store: &Store, fresh: &mut u64) -> Arc<str> {
    loop {
        *fresh += 1;
        let label = format!("u{fresh}");
        if store.find_term(&format!("_:{label}")).is_none() {
            return label.into();
        }
    }
}

/// The quad of `INSERT DATA` / `DELETE DATA` (template blank nodes become fresh ones).
fn ground_quad(
    store: &Store,
    q: &QuadPattern,
    blanks: &mut HashMap<Arc<str>, Term>,
    fresh: &mut u64,
) -> Result<Option<Quad>> {
    let mut term = |p: &TermPat| -> Option<Term> {
        match p {
            TermPat::Term(t) => Some(t.clone()),
            TermPat::Blank(b) => Some(
                blanks
                    .entry(b.clone())
                    .or_insert_with(|| Term::blank_unchecked(fresh_label(store, fresh)))
                    .clone(),
            ),
            TermPat::Var(_) => None,
        }
    };
    let (Some(s), Some(p), Some(o)) = (
        term(&q.triple.subject),
        term(&q.triple.predicate),
        term(&q.triple.object),
    ) else {
        return Ok(None);
    };
    let graph = match &q.graph {
        Some(x) => Some(term(x).ok_or_else(|| Error::InvalidArgument("graph".into()))?),
        None => None,
    };
    Ok(make_quad(s, p, o, graph))
}

/// A quad if the terms can form one (resource subject, IRI predicate, resource graph name).
fn make_quad(s: Term, p: Term, o: Term, graph: Option<Term>) -> Option<Quad> {
    let Term::Iri(p) = p else { return None };
    if !s.is_resource() || graph.as_ref().is_some_and(|g| !g.is_resource()) {
        return None;
    }
    Quad::new(s, p, o, graph).ok()
}

/// The quads of `templates` for every solution: unbound variables and terms that cannot be in
/// their position drop the triple; template blank nodes are fresh for each solution.
fn instantiate(
    ev: &mut Eval<'_>,
    rows: &[Row],
    templates: &[TTriple],
    with: Option<&Iri>,
    fresh: &mut u64,
    blanks_allowed: bool,
) -> Result<Vec<Quad>> {
    let mut out = Vec::new();
    let mut seen: HashSet<Quad> = HashSet::new();
    for row in rows {
        let mut blanks: HashMap<Arc<str>, Term> = HashMap::new();
        for t in templates {
            let mut pos = |p: &TPos, ev: &mut Eval<'_>| -> Result<Option<Term>> {
                Ok(match p {
                    TPos::Const(c) => Some(c.clone()),
                    TPos::Var(s) => {
                        let v = row[*s];
                        if v.is_bound() {
                            Some(ev.store.term(v)?)
                        } else {
                            None
                        }
                    }
                    TPos::Blank(b) if blanks_allowed => Some(
                        blanks
                            .entry(b.clone())
                            .or_insert_with(|| Term::blank_unchecked(fresh_label(ev.store, fresh)))
                            .clone(),
                    ),
                    TPos::Blank(_) => None,
                })
            };
            let (Some(s), Some(p), Some(o)) = (pos(&t.s, ev)?, pos(&t.p, ev)?, pos(&t.o, ev)?)
            else {
                continue;
            };
            let graph = match &t.g {
                Some(gp) => match pos(gp, ev)? {
                    Some(x) => Some(x),
                    None => continue,
                },
                None => with.map(|w| Term::Iri(w.clone())),
            };
            if let Some(q) = make_quad(s, p, o, graph)
                && seen.insert(q.clone())
            {
                out.push(q);
            }
        }
    }
    Ok(out)
}

/// Every quad of the workspace's dataset (annotations unfolded, as `rdf::serialize` writes
/// them).
fn dataset_quads(g: &Graph) -> Result<Vec<Quad>> {
    let mut store = Store::of_graph(g);
    let mut graphs: Vec<GraphSel> = vec![GraphSel::Default];
    graphs.extend(store.named_graphs().into_iter().map(GraphSel::Named));
    let mut ids: Vec<(Tid, Tid, Tid, Option<Arc<str>>)> = Vec::new();
    for sel in &graphs {
        let name = match sel {
            GraphSel::Named(n) => Some(n.clone()),
            _ => None,
        };
        store.match_quads(None, None, None, sel, &mut |_, s, p, o| {
            ids.push((s, p, o, name.clone()));
            Ok(())
        })?;
    }
    let mut out = Vec::with_capacity(ids.len());
    for (s, p, o, graph) in ids {
        let Term::Iri(p) = store.term(p)? else {
            return Err(Error::InvalidArgument("a predicate is not an IRI".into()));
        };
        let graph = graph.map(|n| Term::from_node_id(&n)).transpose()?;
        out.push(Quad {
            subject: store.term(s)?,
            predicate: p,
            object: store.term(o)?,
            graph,
        });
    }
    Ok(out)
}

fn has_blank(t: &Term) -> bool {
    match t {
        Term::BlankNode(_) => true,
        Term::Triple(tr) => has_blank(tr.subject()) || has_blank(tr.object()),
        _ => false,
    }
}

fn quad_has_blank(q: &Quad) -> bool {
    has_blank(&q.subject) || has_blank(&q.object) || q.graph.as_ref().is_some_and(has_blank)
}

/// Deletes `deleted`, then inserts `inserted`.
fn change(
    g: &mut Graph,
    deleted: &[Quad],
    inserted: &[Quad],
    stats: &mut UpdateStats,
) -> Result<()> {
    if deleted.is_empty() && inserted.is_empty() {
        return Ok(());
    }
    if simple_change(g, deleted, inserted)? {
        return direct(g, deleted, inserted, stats);
    }
    remap(g, deleted, inserted, stats)
}

fn node_id(t: &Term) -> String {
    t.to_node_id()
}

fn key_of(q: &Quad) -> String {
    let graph = q.graph.as_ref().map(node_id);
    edge_key(q.predicate.as_str(), graph.as_deref())
}

/// Whether the change can be applied edge by edge: no blank node anywhere, no deleted triple
/// with an annotation, and no inserted triple that something reifies (its annotation would
/// fold).
fn simple_change(g: &Graph, deleted: &[Quad], inserted: &[Quad]) -> Result<bool> {
    if deleted.iter().chain(inserted).any(quad_has_blank) {
        return Ok(false);
    }
    for q in deleted {
        let (s, o) = (node_id(&q.subject), node_id(&q.object));
        if let Ok(attrs) = g.edge_attrs(&s, &o)
            && let Some(rec) = attrs.get(key_of(q).as_str())
            && decode_record(rec).is_some_and(|(_, a)| !a.is_empty())
        {
            return Ok(false);
        }
    }
    for q in inserted {
        let triple = Term::from(Triple::unchecked(
            q.subject.clone(),
            q.predicate.clone(),
            q.object.clone(),
        ));
        if g.has_node(&triple.to_node_id()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Applies a change of ground, unannotated triples to the parallel edges it touches.
fn direct(
    g: &mut Graph,
    deleted: &[Quad],
    inserted: &[Quad],
    stats: &mut UpdateStats,
) -> Result<()> {
    // Net effect per (subject, object, key): `Some(true)` present afterwards.
    let mut target: HashMap<(String, String, String), bool> = HashMap::new();
    let mut order: Vec<(String, String, String)> = Vec::new();
    for (qs, present) in [(deleted, false), (inserted, true)] {
        for q in qs {
            let k = (node_id(&q.subject), node_id(&q.object), key_of(q));
            if target.insert(k.clone(), present).is_none() {
                order.push(k);
            }
        }
    }
    let exists = |g: &Graph, (s, o, key): &(String, String, String)| -> bool {
        g.edge_attrs(s, o)
            .map(|a| a.contains_key(key.as_str()))
            .unwrap_or(false)
    };
    let mut removals: Vec<(String, String, String)> = Vec::new();
    let mut additions: Vec<(String, String, String)> = Vec::new();
    for k in order {
        let want = target[&k];
        let have = exists(g, &k);
        if want && !have {
            additions.push(k);
        } else if !want && have {
            removals.push(k);
        }
    }
    if removals.is_empty() && additions.is_empty() {
        return Ok(());
    }
    stats.deleted += removals.len();
    stats.inserted += additions.len();
    g.unlocked(|g| {
        // Removals: records, then edges without records, then nodes without edges.
        let mut emptied: Vec<(String, String)> = Vec::new();
        let mut by_pair: HashMap<(String, String), usize> = HashMap::new();
        for (s, o, key) in &removals {
            *by_pair.entry((s.clone(), o.clone())).or_default() += 1;
            let _ = key;
        }
        g.remove_edge_attrs(
            removals
                .iter()
                .map(|(s, o, k)| (s.as_str(), o.as_str(), k.as_str())),
        )?;
        let mut pairs: Vec<&(String, String)> = by_pair.keys().collect();
        pairs.sort();
        for (s, o) in pairs {
            if g.edge_attrs(s, o).map(|a| a.is_empty()).unwrap_or(true) {
                emptied.push((s.clone(), o.clone()));
            }
        }
        g.remove_edges(emptied.iter().map(|(s, o)| (s.as_str(), o.as_str())))?;
        let mut touched: Vec<&str> = emptied
            .iter()
            .flat_map(|(s, o)| [s.as_str(), o.as_str()])
            .collect();
        touched.sort_unstable();
        touched.dedup();
        let isolated: Vec<&str> = touched
            .into_iter()
            .filter(|n| {
                g.find(n)
                    .is_some_and(|h| g.state.out(h).is_empty() && g.state.inc(h).is_empty())
            })
            .collect();
        g.remove_nodes(isolated.iter().copied())?;
        // Additions: nodes, edges, records.
        let mut new_nodes: Vec<&str> = Vec::new();
        let mut new_edges: Vec<(&str, &str)> = Vec::new();
        for (s, o, _) in &additions {
            for n in [s.as_str(), o.as_str()] {
                if !g.has_node(n) && !new_nodes.contains(&n) {
                    new_nodes.push(n);
                }
            }
        }
        g.add_nodes(new_nodes.iter().copied())?;
        for (s, o, _) in &additions {
            if !g.has_edge(s, o) && !new_edges.contains(&(s.as_str(), o.as_str())) {
                new_edges.push((s.as_str(), o.as_str()));
            }
        }
        g.add_edges(new_edges.iter().map(|&(s, o)| (s, o, 1)))?;
        let plain = crate::multi::record(1, Arc::new(crate::attrs::Attrs::new()));
        let records: Vec<(&str, &str, Arc<str>, Value)> = additions
            .iter()
            .map(|(s, o, k)| (s.as_str(), o.as_str(), Arc::from(k.as_str()), plain.clone()))
            .collect();
        g.set_edge_attrs(records)?;
        // A projected edge's weight is its cheapest record (1); an edge that existed already
        // keeps weight 1 because RDF records all have weight 1.
        Ok(())
    })
}

/// Applies a change by re-deriving the RDF mapping of the whole resulting dataset.
fn remap(
    g: &mut Graph,
    deleted: &[Quad],
    inserted: &[Quad],
    stats: &mut UpdateStats,
) -> Result<()> {
    let quads = dataset_quads(g)?;
    let mut set: HashSet<Quad> = quads.into_iter().collect();
    let mut removed: HashSet<&Quad> = deleted.iter().filter(|q| set.remove(q)).collect();
    let mut added = 0;
    for q in inserted {
        if set.insert(q.clone()) && !removed.remove(q) {
            added += 1;
        }
    }
    if removed.is_empty() && added == 0 {
        return Ok(());
    }
    stats.deleted += removed.len();
    stats.inserted += added;
    let dataset = crate::rdf::Dataset::from_quads(set);
    let content = crate::rdf::content_of(dataset, None)?;
    crate::rdf::mapping::replace_content(g, &content)
}
