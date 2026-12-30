//! SPARQL 1.1 Update on a workspace under the RDF mapping.
//!
//! A request is a sequence of operations; each one reads the workspace as the operations before
//! it left it. The whole request runs in one transaction of the workspace: if any operation
//! fails, nothing changes. An operation comes down to the quads it deletes and those it inserts
//! afterwards; [`change`] writes them into the workspace.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::algebra::{Op, TTriple, Translator};
use super::ast::{
    DatasetClause, GraphTarget, Group, Operation, QuadPattern, TermPat, TransferKind, UpdateOp,
};
use super::change::{absent_label, change, new_label, replace_blanks};
use super::eval::{Dataset, Eval, Random, Row, Settings};
use super::store::{GraphSel, Store};
use super::unbox;
use crate::cancel::{self, Large};
use crate::error::{Error, Result};
use crate::graph::Graph;
use crate::rdf::mapping::{graph_name, require_rdf_graph};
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
    bindings: &[(super::ast::Var, Term)],
) -> Result<UpdateStats> {
    require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let mut stats = UpdateStats::default();
    graph.transaction(|g| {
        let mut names = Names {
            bindings,
            labels: HashMap::new(),
            blanks: 0,
            random: Random::new(settings.seed),
        };
        for Operation { op, base } in ops {
            let settings = Settings {
                base: base.clone().or_else(|| settings.base.clone()),
                update: true,
                ..settings.clone()
            };
            let mut store = Store::of_graph(g);
            if stats.operations == 0 {
                names.labels = labels_at_start(&store, bindings);
            }
            let (deleted, inserted) = effect(&mut store, op, &settings, &mut names)?;
            let (deleted, inserted) =
                change(g, &store, &deleted, &inserted, None, &mut names.labels)?;
            stats.deleted += deleted;
            stats.inserted += inserted;
            stats.operations += 1;
        }
        Ok(())
    })?;
    Ok(stats)
}

/// What the operations of one request make up, each going on where the one before it stopped.
struct Names<'a> {
    bindings: &'a [(super::ast::Var, Term)],
    /// Original blank node labels in parameters and their names in the current workspace.
    labels: HashMap<Arc<str>, Arc<str>>,
    /// The template blank nodes labelled so far.
    blanks: u64,
    random: Random,
}

/// The names of the blank nodes in parameters as a request starts. One that the workspace does not
/// have gets a label that no data can: a new blank node may be given its own before it is inserted.
fn labels_at_start(
    store: &Store,
    bindings: &[(super::ast::Var, Term)],
) -> HashMap<Arc<str>, Arc<str>> {
    let mut labels = HashMap::new();
    for (_, value) in bindings {
        value.for_each_blank(&mut |label| {
            labels.entry(label.clone()).or_insert_with(|| {
                if store.uses_label(label) {
                    label.clone()
                } else {
                    absent_label(label)
                }
            });
        });
    }
    labels
}

impl Names<'_> {
    fn current(&self, term: &Term) -> Term {
        if self.labels.is_empty() {
            return term.clone();
        }
        let mut now = |label: &Arc<str>| self.labels.get(label).cloned().map(Term::blank_unchecked);
        term.map_blanks(&mut now).into_owned()
    }
}

fn not_found(what: &str) -> Error {
    Error::InvalidArgument(format!(
        "{what} does not exist (an RDF dataset has no empty graphs; use SILENT to ignore this)"
    ))
}

/// The quads that an operation deletes from the data of `store`, and those it inserts then,
/// without duplicates.
fn effect(
    store: &mut Store,
    op: &UpdateOp,
    settings: &Settings,
    names: &mut Names<'_>,
) -> Result<(Vec<Quad>, Vec<Quad>)> {
    let selection = |graph: &Option<Iri>| match graph {
        Some(name) => GraphSel::Named(name.as_arc().clone()),
        None => GraphSel::Default,
    };
    let mut deleted = Vec::new();
    let mut inserted = Vec::new();
    match op {
        UpdateOp::InsertData(quads) => inserted = ground_quads(quads, names)?,
        UpdateOp::DeleteData(quads) => deleted = ground_quads(quads, names)?,
        UpdateOp::Modify {
            with,
            delete,
            insert,
            using,
            pattern,
        } => {
            return modify(
                store,
                with.as_ref(),
                delete,
                insert,
                using.as_ref(),
                pattern,
                settings,
                names,
            );
        }
        UpdateOp::Load {
            silent,
            source,
            into,
        } if settings.load.is_none() => {
            if !*silent {
                let target = into
                    .as_ref()
                    .map_or("the default graph".into(), |g| format!("<{}>", g.as_str()));
                return Err(Error::InvalidArgument(format!(
                    "LOAD <{}> into {target} is not supported without a function that \
                     fetches the document (Chronograph opens no connection)",
                    source.as_str()
                )));
            }
        }
        UpdateOp::Load {
            silent,
            source,
            into,
        } => {
            let loader = settings.load.as_ref().expect("checked above");
            let document = match loader.fetch(source) {
                Ok(document) => document,
                Err(e) if *silent && !matches!(e, Error::Cancelled { .. }) => {
                    return Ok((deleted, inserted));
                }
                Err(e) => return Err(e),
            };
            let into = into.as_ref().map(|name| Term::Iri(name.clone()));
            let (mut blanks, mut seen) = (HashMap::new(), HashSet::new());
            for quad in document.quads() {
                cancel::poll();
                let new = &mut |label: &_| blank(&mut blanks, label, &mut names.blanks);
                let mut quad = replace_blanks(quad, new);
                if quad.graph.is_none() {
                    quad.graph.clone_from(&into);
                }
                if seen.insert(quad.clone()) {
                    inserted.push(quad);
                }
            }
        }
        UpdateOp::Clear { silent, target } | UpdateOp::Drop { silent, target } => {
            let named = |store: &Store| store.named_graphs().into_iter().map(GraphSel::Named);
            let graphs: Vec<GraphSel> = match target {
                GraphTarget::Default => vec![GraphSel::Default],
                GraphTarget::AllNamed => named(store).collect(),
                GraphTarget::All => [GraphSel::Default]
                    .into_iter()
                    .chain(named(store))
                    .collect(),
                GraphTarget::Named(name) => vec![GraphSel::Named(name.as_arc().clone())],
            };
            deleted = quads_of(store, &graphs)?;
            if let GraphTarget::Named(name) = target
                && deleted.is_empty()
                && !*silent
            {
                return Err(not_found(&format!("the graph <{}>", name.as_str())));
            }
        }
        UpdateOp::Create { silent, graph } => {
            if !*silent && store.has_graph(graph.as_arc())? {
                return Err(Error::InvalidArgument(format!(
                    "the graph <{}> already exists",
                    graph.as_str()
                )));
            }
            // An empty graph has no representation: creating one changes nothing.
        }
        UpdateOp::Transfer { from, to, .. } if from == to => {}
        UpdateOp::Transfer {
            kind,
            silent,
            from,
            to,
        } => {
            let source = quads_of(store, &[selection(from)])?;
            if source.is_empty()
                && let Some(f) = from
            {
                if *silent {
                    return Ok((deleted, inserted));
                }
                return Err(not_found(&format!("the graph <{}>", f.as_str())));
            }
            if *kind != TransferKind::Add {
                deleted = quads_of(store, &[selection(to)])?;
            }
            let graph = to.as_ref().map(|name| Term::Iri(name.clone()));
            inserted.extend(source.iter().map(|q| {
                store.tick();
                Quad {
                    graph: graph.clone(),
                    ..q.clone()
                }
            }));
            if *kind == TransferKind::Move {
                deleted.extend(source);
            }
        }
    }
    Ok((deleted, inserted))
}

/// Evaluates the pattern of `DELETE ... INSERT ... WHERE` and instantiates its templates.
#[allow(clippy::too_many_arguments)]
fn modify(
    store: &mut Store,
    with: Option<&Iri>,
    delete: &[QuadPattern],
    insert: &[QuadPattern],
    using: Option<&DatasetClause>,
    pattern: &Group,
    settings: &Settings,
    names: &mut Names<'_>,
) -> Result<(Vec<Quad>, Vec<Quad>)> {
    let mut t = Translator::new(store);
    t.services = settings.service.is_some();
    if names.labels.is_empty() {
        t.set_initial(names.bindings);
    } else {
        let current: Vec<_> = names
            .bindings
            .iter()
            .map(|(v, t)| (v.clone(), names.current(t)))
            .collect();
        t.set_initial(&current);
    }
    let op: Op = t.group(pattern).map_err(unbox)?;
    if let Some(reason) = t.refused.take() {
        return Err(Error::InvalidArgument(reason));
    }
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
    let Names { blanks, random, .. } = names;
    let mut ev = Eval::new(store, slots, dataset, settings.clone(), random);
    let rows = Large::new(ev.solutions(&op).rest(&mut ev).map_err(unbox)?);
    let deleted = instantiate(&mut ev, &rows, &del, with, blanks, false)?;
    let inserted = instantiate(&mut ev, &rows, &ins, with, blanks, true)?;
    Ok((deleted, inserted))
}

/// The quads of `INSERT DATA` or `DELETE DATA`, each once. Only template blanks are fresh.
fn ground_quads(quads: &[QuadPattern], names: &mut Names<'_>) -> Result<Vec<Quad>> {
    let mut blanks: HashMap<Arc<str>, Term> = HashMap::new();
    let mut term = |p: &TermPat| {
        let t = ground_term(p, &mut |b| blank(&mut blanks, b, &mut names.blanks))?;
        Some(names.current(&t))
    };
    let mut out = Vec::with_capacity(quads.len());
    let mut seen: HashSet<Quad> = HashSet::with_capacity(quads.len());
    for q in quads {
        cancel::poll();
        let (Some(s), Some(p), Some(o)) = (
            term(&q.triple.subject),
            term(&q.triple.predicate),
            term(&q.triple.object),
        ) else {
            continue;
        };
        let graph = match &q.graph {
            Some(x) => Some(term(x).ok_or_else(|| Error::InvalidArgument("graph".into()))?),
            None => None,
        };
        if let Some(q) = make_quad(s, p, o, graph)
            && seen.insert(q.clone())
        {
            out.push(q);
        }
    }
    Ok(out)
}

/// The term of `INSERT DATA` or `DELETE DATA`, `None` if RDF has no such triple term.
fn ground_term(p: &TermPat, blank: &mut dyn FnMut(&Arc<str>) -> Term) -> Option<Term> {
    match p {
        TermPat::Term(t) => Some(t.clone()),
        TermPat::Blank(b) => Some(blank(b)),
        TermPat::Var(_) => None,
        TermPat::Triple(t) => {
            let s = ground_term(&t.subject, blank)?;
            let Term::Iri(p) = ground_term(&t.predicate, blank)? else {
                return None;
            };
            let o = ground_term(&t.object, blank)?;
            s.is_resource()
                .then(|| Term::from(Triple::unchecked(s, p, o)))
        }
    }
}

/// The new blank node for the label `b` of a template.
fn blank(blanks: &mut HashMap<Arc<str>, Term>, b: &Arc<str>, fresh: &mut u64) -> Term {
    let term = blanks.entry(b.clone()).or_insert_with(|| {
        *fresh += 1;
        Term::blank_unchecked(new_label("new", *fresh))
    });
    term.clone()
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
    let mut out = Large::new(Vec::new());
    let mut seen: Large<HashSet<Quad>> = Large::new(HashSet::new());
    for row in rows {
        ev.store.tick();
        let mut blanks: HashMap<Arc<str>, Term> = HashMap::new();
        let mut blank = |_: &mut Eval<'_>, b: &Arc<str>| {
            blanks_allowed.then(|| self::blank(&mut blanks, b, fresh))
        };
        for t in templates {
            let mut pos = |p| ev.instance(p, row, &mut blank);
            let (Some(s), Some(p), Some(o)) = (pos(&t.s)?, pos(&t.p)?, pos(&t.o)?) else {
                continue;
            };
            let graph = match &t.g {
                Some(g) => match pos(g)? {
                    Some(g) => Some(g),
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
    Ok(out.into_inner())
}

/// The quads of some graphs, with the triples that attributes stand for, as `rdf::serialize`
/// writes them.
fn quads_of(store: &mut Store, graphs: &[GraphSel]) -> Result<Vec<Quad>> {
    let mut out = Vec::new();
    for sel in graphs {
        let graph = match sel {
            GraphSel::Named(name) => Some(graph_name(name)?),
            _ => None,
        };
        let mut scan = store.scan([None; 3], sel);
        while let Some([s, p, o]) = scan.next(store)? {
            let Term::Iri(p) = store.term(p)? else {
                return Err(Error::InvalidArgument("a predicate is not an IRI".into()));
            };
            out.push(Quad {
                subject: store.term(s)?,
                predicate: p,
                object: store.term(o)?,
                graph: graph.clone(),
            });
        }
    }
    Ok(out)
}
