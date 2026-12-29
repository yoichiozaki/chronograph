//! The ontology operations of the protocol (see `docs/wasm.md`): `reasoner` indexes (built with
//! `index`, moved with `index_at`, read with `index_read`, explained with `explain`, compared with
//! `ontology_changes`) and `ontology_materialize`, `ontology_rules`, `ontology_align`,
//! `ontology_evaluate`, `ontology_repair`, `ontology_integrate` and `ontology_generate`.

use chronograph_core::datalog::DatalogOptions;
use chronograph_core::ontology::{
    AlignOptions, Correspondence, EntailmentChanges, Entailments, EntityKind, Explanation,
    Inconsistency, IntegrateOptions, PairOptions, Profile, Reasoner, Relation, Repair,
    RepairMethod, RepairOptions, Vocabulary, align_on, evaluate, generate_pair, integrate,
    repair_on, rule_table,
};
use chronograph_core::rdf::{self, Format, Prefixes};
use chronograph_core::{Snapshot, UpdatePolicy};

use crate::args::Args;
use crate::convert::{ApiError, float, uint, value_json};
use crate::datalog::program_error;
use crate::json::{Json, obj};
use crate::rdf::graphs_json;
use crate::standing::{history_json, since};

/// What an ontology operation produced.
pub(crate) enum Output {
    Value(Json),
    Snapshot(Snapshot),
    /// A snapshot whose summary gets these extra fields.
    SnapshotWith(Snapshot, Vec<(String, Json)>),
}

fn strs<S: AsRef<str>>(items: &[S]) -> Json {
    Json::Arr(
        items
            .iter()
            .map(|s| Json::Str(s.as_ref().to_owned()))
            .collect(),
    )
}

fn profile(a: &Args) -> Result<Profile, ApiError> {
    let name = a.str_or("profile", "owl-rl")?;
    Profile::from_name(name).ok_or_else(|| {
        ApiError::request(format!(
            "{} must be \"rdfs\" or \"owl-rl\", not {name:?}",
            a.field("profile")
        ))
    })
}

fn policy(a: &Args) -> Result<UpdatePolicy, ApiError> {
    match a.str_or("policy", "conservative")? {
        "conservative" => Ok(UpdatePolicy::Conservative),
        "dynamic" => Ok(UpdatePolicy::Dynamic),
        other => Err(ApiError::request(format!(
            "{} must be \"conservative\" or \"dynamic\", not {other:?}",
            a.field("policy")
        ))),
    }
}

fn options(a: &Args) -> Result<DatalogOptions, ApiError> {
    let d = DatalogOptions::new();
    Ok(d.with_policy(policy(a)?)
        .with_max_facts(a.u64_or("max_facts", d.max_facts)?)
        .with_max_work(a.u64_or("max_work", d.max_work)?))
}

/// The `reasoner` kind of `index`: `snapshot`, `profile` ("owl-rl"), `graph` (what it reads, see
/// [`Args::graphs`]), `policy` ("conservative"), `max_facts`, `max_work`, `rules` (more
/// clauses beside those of the profile).
pub(crate) fn build(s: &Snapshot, a: &Args) -> Result<Reasoner, ApiError> {
    let options = options(a)?;
    let graphs = a.graphs("graph")?;
    let profile = profile(a)?;
    match a.opt_str("rules")? {
        None => Ok(Reasoner::build_on(s, &graphs, profile, options)?),
        Some(text) => Reasoner::build_with_rules(s, &graphs, profile, text, options)
            .map_err(|e| program_error(text, e)),
    }
}

/// The index summary of a reasoner.
pub(crate) fn summary(handle: u64, r: &Reasoner) -> Json {
    let (st, counts) = (r.stats(), r.counts());
    let n = |x: u64| uint(u128::from(x));
    obj([
        ("index", n(handle)),
        ("kind", Json::Str("reasoner".into())),
        ("version", Json::Str(r.version_id().to_string())),
        ("mode", Json::Str(r.mode().as_str().into())),
        ("policy", Json::Str(r.policy().as_str().into())),
        ("profile", Json::Str(r.profile().as_str().into())),
        ("rules", opt_json(r.own_rules())),
        ("graph", graphs_json(r.graphs())),
        ("facts", n(r.fact_count())),
        ("triples", n(counts.triples)),
        ("inferred", n(counts.inferred)),
        ("classes", n(counts.classes)),
        ("unsatisfiable", n(counts.unsatisfiable_classes)),
        ("inconsistencies", n(counts.inconsistencies)),
        (
            "stats",
            obj([
                ("reason", st.reason.clone().map_or(Json::Null, Json::Str)),
                ("version_steps", n(st.version_steps)),
                ("changed_facts", n(st.changed_facts)),
                ("inserted_facts", n(st.inserted_facts)),
                ("deleted_facts", n(st.deleted_facts)),
                ("overdeleted_facts", n(st.overdeleted_facts)),
                ("rederived_facts", n(st.rederived_facts)),
                ("derivations", n(st.derivations)),
                ("iterations", n(st.iterations)),
                ("work", n(st.work)),
                ("copied_blocks", n(st.copied_blocks)),
            ]),
        ),
    ])
}

fn triples_json(triples: &[(String, String, String)]) -> Json {
    Json::Arr(triples.iter().map(|(s, p, o)| strs(&[s, p, o])).collect())
}

fn read_triple(a: &Args, key: &str) -> Result<(String, String, String), ApiError> {
    let field = a.field(key);
    match a.req(key)? {
        Json::Arr(items) if items.len() == 3 => {
            let mut out = Vec::with_capacity(3);
            for (i, item) in items.iter().enumerate() {
                match item {
                    Json::Str(s) => out.push(s.clone()),
                    _ => return Err(ApiError::request(format!("{field}[{i}] must be a string"))),
                }
            }
            let mut it = out.into_iter();
            let (s, p, o) = (it.next(), it.next(), it.next());
            Ok((
                s.unwrap_or_default(),
                p.unwrap_or_default(),
                o.unwrap_or_default(),
            ))
        }
        _ => Err(ApiError::request(format!(
            "{field} must be an array of three strings (subject, predicate, object)"
        ))),
    }
}

fn inconsistencies_json(found: &[Inconsistency]) -> Json {
    let one = |i: &Inconsistency| {
        obj([
            ("rule", Json::Str(i.rule.clone())),
            ("terms", strs(&i.terms)),
        ])
    };
    Json::Arr(found.iter().map(one).collect())
}

/// One feed of `ontology_changes` or `ontology_timeline`.
pub(crate) fn changes(c: &EntailmentChanges) -> Json {
    let entailments = |e: &Entailments| {
        obj([
            ("triples", triples_json(&e.triples)),
            ("unsatisfiable", strs(&e.unsatisfiable_classes)),
            ("inconsistencies", inconsistencies_json(&e.inconsistencies)),
        ])
    };
    obj([
        ("version", Json::Str(c.version_id.to_string())),
        ("added", entailments(&c.added)),
        ("removed", entailments(&c.removed)),
    ])
}

/// `index_read` on a reasoner: `query` (`"triples"` by default, `"inferred"`, `"classes"`,
/// `"subsumptions"`, `"equivalent_classes"`, `"unsatisfiable"`, `"inconsistencies"`,
/// `"contains"` with `triple`, `"is_subclass"` with `sub` and `sup`, `"superclasses"` or
/// `"subclasses"` with `class`).
pub(crate) fn read(r: &Reasoner, a: &Args) -> Result<Json, ApiError> {
    Ok(match a.str_or("query", "triples")? {
        "triples" => obj([("triples", triples_json(&r.triples()))]),
        "inferred" => obj([("triples", triples_json(&r.inferred()))]),
        "classes" => obj([("classes", strs(&r.classes()))]),
        "subsumptions" => obj([(
            "subsumptions",
            Json::Arr(
                r.subsumptions()
                    .iter()
                    .map(|(x, y)| strs(&[x, y]))
                    .collect(),
            ),
        )]),
        "equivalent_classes" => obj([(
            "groups",
            Json::Arr(r.equivalent_classes().iter().map(|g| strs(g)).collect()),
        )]),
        "unsatisfiable" => obj([("classes", strs(&r.unsatisfiable_classes()))]),
        "inconsistencies" => obj([(
            "inconsistencies",
            inconsistencies_json(&r.inconsistencies()),
        )]),
        "contains" => {
            let (s, p, o) = read_triple(a, "triple")?;
            obj([("contains", Json::Bool(r.contains(&s, &p, &o)))])
        }
        "is_subclass" => {
            let holds = r.is_subclass(a.str("sub")?, a.str("sup")?);
            obj([("is_subclass", Json::Bool(holds))])
        }
        "superclasses" => obj([("classes", strs(&r.superclasses(a.str("class")?)))]),
        "subclasses" => obj([("classes", strs(&r.subclasses(a.str("class")?)))]),
        other => {
            return Err(ApiError::request(format!(
                "{} must be \"triples\", \"inferred\", \"classes\", \"subsumptions\", \
                 \"equivalent_classes\", \"unsatisfiable\", \"inconsistencies\", \"contains\", \
                 \"is_subclass\", \"superclasses\" or \"subclasses\", not {other:?}",
                a.field("query")
            )));
        }
    })
}

fn opt_json(text: Option<&str>) -> Json {
    text.map_or(Json::Null, |t| Json::Str(t.to_owned()))
}

fn steps_json(steps: &Explanation) -> Json {
    Json::Arr(
        steps
            .iter()
            .map(|s| {
                obj([
                    ("relation", Json::Str(s.relation.to_string())),
                    ("fact", strs(&s.fact)),
                    ("rule", opt_json(s.rule.as_deref())),
                    ("kind", Json::Str(s.kind.as_str().into())),
                    (
                        "premises",
                        Json::Arr(s.premises.iter().map(|p| uint(*p as u128)).collect()),
                    ),
                ])
            })
            .collect(),
    )
}

/// `explain` on a reasoner: `triple` (an entailed triple), `class` (an unsatisfiable class) or
/// `inconsistency` (`{rule, terms}`) → the steps of a derivation, or `null`.
pub(crate) fn explain(r: &Reasoner, a: &Args) -> Result<Json, ApiError> {
    let found = if a.opt("triple").is_some() {
        let (s, p, o) = read_triple(a, "triple")?;
        r.explain(&s, &p, &o)?
    } else if let Some(c) = a.opt_str("class")? {
        r.explain_unsatisfiable(c)?
    } else if let Some(j) = a.opt("inconsistency") {
        let i = Args::new(j, a.field("inconsistency"))?;
        let rule = i.str("rule")?.to_owned();
        let terms = i.strings("terms")?.into_iter().map(str::to_owned).collect();
        i.finish()?;
        r.explain_inconsistency(&Inconsistency::new(rule, terms))?
    } else {
        return Err(ApiError::request(
            "request: explain on a reasoner needs triple, class or inconsistency",
        ));
    };
    Ok(found.as_ref().map_or(Json::Null, steps_json))
}

fn correspondence_json(c: &Correspondence) -> Json {
    obj([
        ("source", Json::Str(c.source.clone())),
        ("target", Json::Str(c.target.clone())),
        ("relation", Json::Str(c.relation.as_str().into())),
        ("confidence", float(c.confidence)),
        ("kind", Json::Str(c.kind.as_str().into())),
        ("matcher", Json::Str(c.matcher.clone())),
    ])
}

fn correspondences_json(cs: &[Correspondence]) -> Json {
    Json::Arr(cs.iter().map(correspondence_json).collect())
}

/// A list of correspondences: objects with `source`, `target`, `relation` ("="), `confidence`
/// (1), `kind` ("class") and `matcher` ("manual").
fn read_alignment(a: &Args, key: &str) -> Result<Vec<Correspondence>, ApiError> {
    let field = a.field(key);
    let Json::Arr(items) = a.req(key)? else {
        return Err(ApiError::request(format!("{field} must be an array")));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let c = Args::new(item, format!("{field}[{i}]"))?;
            let relation = c.str_or("relation", "=")?;
            let relation = Relation::from_name(relation).ok_or_else(|| {
                ApiError::request(format!(
                    "{} must be \"=\", \"<\" or \">\", not {relation:?}",
                    c.field("relation")
                ))
            })?;
            let kind = c.str_or("kind", "class")?;
            let kind = EntityKind::from_name(kind).ok_or_else(|| {
                ApiError::request(format!(
                    "{} must be \"class\" or \"property\", not {kind:?}",
                    c.field("kind")
                ))
            })?;
            let out = Correspondence::new(
                c.str("source")?,
                c.str("target")?,
                relation,
                kind,
                c.f64_or("confidence", 1.0)?,
                c.str_or("matcher", "manual")?,
            );
            c.finish()?;
            Ok(out)
        })
        .collect()
}

fn repair_options(a: &Args) -> Result<RepairOptions, ApiError> {
    let name = a.str_or("method", "auto")?;
    let method = RepairMethod::from_name(name).ok_or_else(|| {
        ApiError::request(format!(
            "{} must be \"auto\", \"greedy\" or \"exact\", not {name:?}",
            a.field("method")
        ))
    })?;
    let d = RepairOptions::new();
    Ok(RepairOptions::new()
        .with_method(method)
        .with_profile(profile(a)?)
        .with_exact_limit(a.usize_or("exact_limit", d.exact_limit)?)
        .with_max_nodes(a.u64_or("max_nodes", d.max_nodes)?)
        .with_max_updates(a.u64_or("max_updates", d.max_updates)?)
        .with_max_facts(a.u64_or("max_facts", d.max_facts)?)
        .with_max_work(a.u64_or("max_work", d.max_work)?))
}

fn repair_json(r: &Repair) -> Json {
    let u = |x: usize| uint(x as u128);
    let indexes = |xs: &[usize]| Json::Arr(xs.iter().map(|&x| u(x)).collect());
    obj([
        ("alignment", correspondences_json(&r.alignment)),
        ("kept", indexes(&r.kept)),
        (
            "removed",
            Json::Arr(
                r.removed
                    .iter()
                    .map(|x| obj([("index", u(x.index)), ("conflicts", indexes(&x.conflicts))]))
                    .collect(),
            ),
        ),
        (
            "conflicts",
            Json::Arr(
                r.conflicts
                    .iter()
                    .map(|c| {
                        obj([
                            ("class", Json::Str(c.class.clone())),
                            ("correspondences", indexes(&c.correspondences)),
                            ("explanation", steps_json(&c.explanation)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("method", Json::Str(r.method.as_str().into())),
        ("optimal", Json::Bool(r.optimal)),
        ("loss", float(r.loss as f64 / 1e6)),
        ("loss_millionths", uint(u128::from(r.loss))),
        ("unsatisfiable", strs(&r.unsatisfiable)),
        ("preexisting", strs(&r.preexisting)),
        ("reason", r.reason.clone().map_or(Json::Null, Json::Str)),
        ("updates", uint(u128::from(r.updates))),
    ])
}

/// The taxonomy view as JSON: `{nodes: [{id, members, ontologies}], edges: [[child, parent]]}`.
fn taxonomy_json(t: &Snapshot) -> Result<Json, ApiError> {
    let mut nodes = Vec::new();
    for id in t.nodes() {
        let attrs = t.node_attrs(&id)?;
        let get = |k: &str| attrs.get(k).map_or(Json::Null, value_json);
        nodes.push(obj([
            ("id", Json::Str(id.to_string())),
            ("members", get("members")),
            ("ontologies", get("ontologies")),
        ]));
    }
    let edges = t
        .edges()
        .iter()
        .map(|(u, v, _)| strs(&[&**u, &**v]))
        .collect();
    Ok(obj([
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
    ]))
}

/// Runs an `ontology_*` operation; `snapshot(key)` and `reasoner(key)` resolve handles.
pub(crate) fn run(
    op: &str,
    a: &Args,
    snapshot: &dyn Fn(&str) -> Result<Snapshot, ApiError>,
    reasoner: &dyn Fn(&str) -> Result<Reasoner, ApiError>,
) -> Result<Output, ApiError> {
    Ok(match op {
        "ontology_history" => {
            let pattern = (
                a.opt_str("subject")?,
                a.opt_str("predicate")?,
                a.opt_str("object")?,
            );
            let rules = a.opt_str("rules")?;
            let found = chronograph_core::ontology::history(
                &snapshot("snapshot")?,
                &a.graphs("graph")?,
                profile(a)?,
                rules,
                options(a)?,
                pattern,
                since(a)?,
            )
            .map_err(|e| program_error(rules.unwrap_or_default(), e))?;
            Output::Value(history_json(&found, |(s, p, o)| strs(&[s, p, o])))
        }
        "ontology_materialize" => {
            let r = reasoner("index")?;
            let message = a.str_or("message", "materialize")?;
            Output::Snapshot(match a.nullable_str("graph")? {
                None => r.materialize(message)?,
                Some(graph) => r.materialize_into(graph, message)?,
            })
        }
        "ontology_rules" => Output::Value(Json::Arr(
            rule_table(profile(a)?)
                .iter()
                .map(|r| {
                    obj([
                        ("name", Json::Str(r.name.into())),
                        ("table", Json::Str(r.table.as_str().into())),
                        ("covered", Json::Bool(r.covered)),
                        ("note", Json::Str(r.note.into())),
                    ])
                })
                .collect(),
        )),
        "ontology_align" => {
            let (x, y) = (snapshot("a")?, snapshot("b")?);
            let d = AlignOptions::new();
            let options = AlignOptions::new()
                .with_threshold(a.f64_or("threshold", d.threshold)?)
                .with_structural(a.bool_or("structural", d.structural)?)
                .with_properties(a.bool_or("properties", d.properties)?)
                .with_subsumptions(a.bool_or("subsumptions", d.subsumptions)?);
            Output::Value(correspondences_json(&align_on(
                (&x, &a.graphs("left_graph")?),
                (&y, &a.graphs("right_graph")?),
                &options,
            )?))
        }
        "ontology_evaluate" => {
            let e = evaluate(
                &read_alignment(a, "found")?,
                &read_alignment(a, "reference")?,
            );
            let u = |x: usize| uint(x as u128);
            Output::Value(obj([
                ("precision", float(e.precision)),
                ("recall", float(e.recall)),
                ("f1", float(e.f1)),
                ("true_positives", u(e.true_positives)),
                ("false_positives", u(e.false_positives)),
                ("false_negatives", u(e.false_negatives)),
            ]))
        }
        "ontology_repair" => {
            let (x, y) = (snapshot("a")?, snapshot("b")?);
            let alignment = read_alignment(a, "alignment")?;
            Output::Value(repair_json(&repair_on(
                (&x, &a.graphs("left_graph")?),
                (&y, &a.graphs("right_graph")?),
                &alignment,
                &repair_options(a)?,
            )?))
        }
        "ontology_integrate" => {
            let (x, y) = (snapshot("a")?, snapshot("b")?);
            let alignment = read_alignment(a, "alignment")?;
            let name = a.str_or("vocabulary", "owl")?;
            let vocabulary = Vocabulary::from_name(name).ok_or_else(|| {
                ApiError::request(format!(
                    "{} must be \"owl\" or \"skos\", not {name:?}",
                    a.field("vocabulary")
                ))
            })?;
            let mut options = IntegrateOptions::new()
                .with_repair(a.bool_or("repair", true)?)
                .with_repair_options(repair_options(a)?)
                .with_vocabulary(vocabulary)
                .with_provenance(a.str_or("provenance", "chronograph.ontology")?)
                .with_message(a.str_or("message", "integrate")?)
                .with_left_graphs(a.graphs("left_graph")?);
            if let Some(graphs) = a.opt_graphs("right_graph")? {
                options = options.with_right_graphs(graphs);
            }
            if let Some(graph) = a.nullable_str("graph")? {
                options = options.with_graph(graph);
            }
            let out = integrate(&x, &y, &alignment, &options)?;
            let r = &out.report;
            let u = |x: usize| uint(x as u128);
            let report = obj([
                ("triples", u(r.triples)),
                ("classes", u(r.classes)),
                ("groups", u(r.groups)),
                ("merged_groups", u(r.merged_groups)),
                ("taxonomy_edges", u(r.taxonomy_edges)),
                ("correspondences", u(r.correspondences)),
                ("removed", u(r.removed)),
                ("written", u(r.written)),
                ("already_asserted", u(r.already_asserted)),
                ("cross_subsumptions", u(r.cross_subsumptions)),
                ("unsatisfiable", strs(&r.unsatisfiable)),
                ("inconsistencies", u(r.inconsistencies)),
            ]);
            let extra = vec![
                ("taxonomy".to_string(), taxonomy_json(&out.taxonomy)?),
                (
                    "correspondences".to_string(),
                    correspondences_json(&out.correspondences),
                ),
                (
                    "repair".to_string(),
                    out.repair.as_ref().map_or(Json::Null, repair_json),
                ),
                ("report".to_string(), report),
            ];
            Output::SnapshotWith(out.snapshot, extra)
        }
        "ontology_generate" => {
            let d = PairOptions::new();
            let options = PairOptions::new()
                .with_classes(a.usize_or("classes", d.classes)?)
                .with_properties(a.usize_or("properties", d.properties)?)
                .with_synonyms(a.f64_or("synonyms", d.synonyms)?)
                .with_label_noise(a.f64_or("label_noise", d.label_noise)?)
                .with_structure_noise(a.f64_or("structure_noise", d.structure_noise)?)
                .with_drop(a.f64_or("drop", d.drop)?, a.f64_or("extra", d.extra)?)
                .with_disjointness(a.f64_or("disjointness", d.disjointness)?);
            let pair = generate_pair(a.u64_or("seed", 0)?, &options)?;
            let mut prefixes = Prefixes::new();
            prefixes.insert("a", chronograph_core::ontology::NAMESPACE_A)?;
            prefixes.insert("b", chronograph_core::ontology::NAMESPACE_B)?;
            prefixes.insert("skos", chronograph_core::ontology::SKOS)?;
            let turtle = |s: &Snapshot| -> Result<Json, ApiError> {
                Ok(Json::Str(rdf::serialize(s, Format::Turtle, &prefixes)?))
            };
            Output::Value(obj([
                ("a", turtle(&pair.a)?),
                ("b", turtle(&pair.b)?),
                ("reference", correspondences_json(&pair.reference)),
            ]))
        }
        other => return Err(ApiError::request(format!("unknown op {other:?}"))),
    })
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use crate::json::Json;
    use crate::testing::{err, ok};

    const DOC: &str = r#"PREFIX : <http://ex/>\nPREFIX owl: <http://www.w3.org/2002/07/owl#>\nPREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\n:Cat rdfs:subClassOf :Animal ; owl:disjointWith :Dog .\n:CatDog rdfs:subClassOf :Cat, :Dog .\n:tom a :Cat ."#;

    #[test]
    fn reasoners_take_rules_of_ones_own() {
        let mut s = Session::new();
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{DOC}","format":"turtle"}}"#),
        );
        let build = |rules: &str| {
            format!(r#"{{"op":"index","snapshot":1,"kind":"reasoner","rules":"{rules}"}}"#)
        };
        let rule = r#"@rule \"tame\" t(X, rdf:type, <http://ex/Tame>) :- t(X, rdf:type, <http://ex/Animal>)."#;
        let idx = ok(&mut s, &build(rule));
        assert_eq!(idx.at("rules"), &Json::Str(rule.replace('\\', "")));
        let steps = ok(
            &mut s,
            r#"{"op":"explain","index":2,"triple":["http://ex/tom","http://www.w3.org/1999/02/22-rdf-syntax-ns#type","http://ex/Tame"]}"#,
        );
        let Json::Arr(steps) = steps else {
            panic!("steps")
        };
        assert_eq!(steps[0].at("rule"), &Json::Str("tame".into()));
        let history = |rules: &str| {
            format!(
                r#"{{"op":"ontology_history","snapshot":1,"rules":"{rules}","predicate":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type","object":"http://ex/Tame"}}"#
            )
        };
        let past = ok(&mut s, &history(rule));
        let Json::Arr(spans) = past.at("spans") else {
            panic!("spans")
        };
        assert_eq!(spans.len(), 1);
        // The position is an index of the string in JavaScript.
        let wrong = "//\u{1F408}\\n node(X) :- t(X, _, _).";
        for request in [build(wrong), history(wrong)] {
            let e = err(&mut s, &request);
            assert_eq!(e.at("name"), &Json::Str("QuerySyntaxError".into()));
            assert_eq!(e.at("position"), &Json::Int(6));
        }
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"reasoner","rules":7}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
    }

    #[test]
    fn reasoners_build_move_read_explain_and_materialize() {
        let mut s = Session::new();
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{DOC}","format":"turtle"}}"#),
        );
        let idx = ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"reasoner","policy":"dynamic"}"#,
        );
        assert_eq!(idx.at("kind"), &Json::Str("reasoner".into()));
        assert_eq!(idx.at("profile"), &Json::Str("owl-rl".into()));
        assert_eq!(idx.at("unsatisfiable"), &Json::Int(1));
        let unsat = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"query":"unsatisfiable"}"#,
        );
        assert_eq!(unsat.to_text(), r#"{"classes":["http://ex/CatDog"]}"#);
        let sub = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"query":"is_subclass","sub":"http://ex/CatDog","sup":"http://ex/Animal"}"#,
        );
        assert_eq!(sub.to_text(), r#"{"is_subclass":true}"#);
        let has = ok(
            &mut s,
            r#"{"op":"index_read","index":2,"query":"contains","triple":["http://ex/tom","http://www.w3.org/1999/02/22-rdf-syntax-ns#type","http://ex/Animal"]}"#,
        );
        assert_eq!(has.to_text(), r#"{"contains":true}"#);
        let steps = ok(
            &mut s,
            r#"{"op":"explain","index":2,"triple":["http://ex/tom","http://www.w3.org/1999/02/22-rdf-syntax-ns#type","http://ex/Animal"]}"#,
        );
        let Json::Arr(steps) = steps else {
            panic!("steps")
        };
        assert_eq!(steps[0].at("rule"), &Json::Str("cax-sco".into()));
        assert_eq!(steps[0].at("kind"), &Json::Str("inferred".into()));
        let why = ok(
            &mut s,
            r#"{"op":"explain","index":2,"class":"http://ex/CatDog"}"#,
        );
        let Json::Arr(why) = why else { panic!("steps") };
        assert_eq!(why[0].at("relation"), &Json::Str("unsat".into()));
        let none = ok(
            &mut s,
            r#"{"op":"explain","index":2,"class":"http://ex/Cat"}"#,
        );
        assert_eq!(none, Json::Null);
        // A new release moves the index incrementally; materialization makes a child snapshot.
        ok(
            &mut s,
            &format!(
                r#"{{"op":"rdf_commit","parent":1,"data":"{DOC}\n:kitty a :Cat .","format":"turtle"}}"#
            ),
        );
        let moved = ok(&mut s, r#"{"op":"index_at","index":2,"snapshot":3}"#);
        assert_eq!(moved.at("mode"), &Json::Str("incremental".into()));
        let m = ok(
            &mut s,
            r#"{"op":"ontology_materialize","index":4,"message":"m"}"#,
        );
        assert_eq!(m.at("message"), &Json::Str("m".into()));
        let rules = ok(&mut s, r#"{"op":"ontology_rules","profile":"rdfs"}"#);
        let Json::Arr(rules) = rules else {
            panic!("rules")
        };
        assert!(
            rules
                .iter()
                .any(|r| r.at("name") == &Json::Str("rdfs9".into()))
        );
        // Errors.
        let e = err(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"reasoner","profile":"owl-dl"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(
            &mut s,
            r#"{"op":"index_read","index":2,"query":"everything"}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(&mut s, r#"{"op":"explain","index":2}"#);
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(&mut s, r#"{"op":"ontology_materialize","index":1}"#);
        assert_eq!(e.at("name"), &Json::Str("HandleError".into()));
    }

    #[test]
    fn ontology_changes_list_what_a_release_entails_anew_and_no_more() {
        let mut s = Session::new();
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{DOC}","format":"turtle"}}"#),
        );
        // Tom becomes a dog as well, and there are no cat dogs any more.
        let release = DOC
            .replace(":tom a :Cat .", ":tom a :Cat, :Dog .")
            .replace(":CatDog rdfs:subClassOf :Cat, :Dog .", "");
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_commit","parent":1,"data":"{release}","format":"turtle"}}"#),
        );
        let old = ok(&mut s, r#"{"op":"index","snapshot":1,"kind":"reasoner"}"#);
        let new = ok(&mut s, r#"{"op":"index_at","index":3,"snapshot":2}"#);
        let changes = ok(&mut s, r#"{"op":"ontology_changes","index":3,"other":4}"#);
        let back = ok(&mut s, r#"{"op":"ontology_changes","index":4,"other":3}"#);
        assert_eq!(changes.at("version"), new.at("version"));
        assert_eq!(back.at("version"), old.at("version"));
        assert_eq!(back.at("added"), changes.at("removed"));
        assert_eq!(back.at("removed"), changes.at("added"));
        for (side, query, field) in [
            ("added", "triples", "triples"),
            ("removed", "triples", "triples"),
            ("added", "unsatisfiable", "classes"),
            ("removed", "unsatisfiable", "classes"),
            ("added", "inconsistencies", "inconsistencies"),
            ("removed", "inconsistencies", "inconsistencies"),
        ] {
            let mut read = |index: u8| {
                let read = format!(r#"{{"op":"index_read","index":{index},"query":"{query}"}}"#);
                let Json::Arr(items) = ok(&mut s, &read).at(field).clone() else {
                    panic!("{query}")
                };
                items
            };
            let (from, to) = if side == "added" { (3, 4) } else { (4, 3) };
            let known = read(from);
            let mut expected = read(to);
            expected.retain(|x| !known.contains(x));
            assert_eq!(
                changes.at(side).at(query),
                &Json::Arr(expected),
                "{side} {query}"
            );
        }
        let types = r#"["http://ex/tom","http://www.w3.org/1999/02/22-rdf-syntax-ns#type","http://ex/Dog"]"#;
        assert!(changes.at("added").at("triples").to_text().contains(types));
        assert_eq!(
            changes.at("added").at("inconsistencies").to_text(),
            r#"[{"rule":"cax-dw","terms":["http://ex/tom","http://ex/Cat","http://ex/Dog"]}]"#
        );
        assert_eq!(
            changes.at("removed").at("unsatisfiable").to_text(),
            r#"["http://ex/CatDog"]"#
        );
        ok(
            &mut s,
            r#"{"op":"index","snapshot":1,"kind":"reasoner","profile":"rdfs"}"#,
        );
        ok(&mut s, r#"{"op":"index","snapshot":1,"kind":"pagerank"}"#);
        for (other, name) in [(5, "IndexMismatchError"), (6, "RequestError")] {
            let request = format!(r#"{{"op":"ontology_changes","index":3,"other":{other}}}"#);
            assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
        }
    }

    #[test]
    fn reasoners_read_and_write_the_graphs_they_are_given() {
        let mut s = Session::new();
        let doc = r#"PREFIX : <http://ex/>\nPREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\n<urn:onto> { :Cat rdfs:subClassOf :Animal . }\n<urn:data> { :tom a :Cat . }"#;
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{doc}","format":"trig"}}"#),
        );
        let mut animal = |graph: &str| {
            let request = format!(
                r#"{{"op":"index","snapshot":1,"kind":"reasoner","profile":"rdfs","graph":{graph}}}"#
            );
            let index = ok(&mut s, &request);
            let request = format!(
                r#"{{"op":"index_read","index":{},"query":"contains","triple":["http://ex/tom","http://www.w3.org/1999/02/22-rdf-syntax-ns#type","http://ex/Animal"]}}"#,
                index.at("index").to_text()
            );
            let contains = ok(&mut s, &request).at("contains").to_text();
            (contains, index.at("graph").to_text())
        };
        let answer = |contains: &str, graph: &str| (contains.to_string(), graph.to_string());
        assert_eq!(animal("null"), answer("false", "null"));
        assert_eq!(animal(r#""urn:data""#), answer("false", r#""urn:data""#));
        let both = r#"["urn:data","urn:onto"]"#;
        assert_eq!(animal(both), answer("true", both));
        // The third index, handle 4, reads two graphs, so the target must be given.
        let request = |graph: &str| format!(r#"{{"op":"ontology_materialize","index":4{graph}}}"#);
        let e = err(&mut s, &request(""));
        assert_eq!(e.at("name"), &Json::Str("InvalidValueError".into()));
        let e = err(&mut s, &request(r#","graph":["urn:data"]"#));
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        for (graph, line) in [
            (r#","graph":null"#, "<http://ex/Animal> ."),
            (r#","graph":"urn:new""#, "<http://ex/Animal> <urn:new> ."),
        ] {
            let made = ok(&mut s, &request(graph)).at("snapshot").to_text();
            let request = format!(r#"{{"op":"rdf_serialize","snapshot":{made},"format":"nq"}}"#);
            let Json::Str(nquads) = ok(&mut s, &request).at("data").clone() else {
                panic!("N-Quads")
            };
            let inferred = format!(
                "<http://ex/tom> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> {line}\n"
            );
            assert!(nquads.contains(&inferred), "{nquads}");
        }
    }

    #[test]
    fn two_ontologies_in_the_graphs_of_a_dataset() {
        let mut s = Session::new();
        let owl = "http://www.w3.org/2002/07/owl#";
        let zoo = format!(
            "<http://a/Cat> a <{owl}Class> . <http://a/Dog> a <{owl}Class> ; <{owl}disjointWith> <http://a/Cat> ."
        );
        let vet = format!(
            "<http://b/Cat> a <{owl}Class> . <http://b/Dog> a <{owl}Class> ; <{owl}equivalentClass> <http://b/Cat> ."
        );
        let dataset = format!("<urn:zoo> {{ {zoo} }} <urn:vet> {{ {vet} }}");
        for doc in [&dataset, &zoo, &vet] {
            ok(
                &mut s,
                &format!(r#"{{"op":"rdf_parse","data":"{doc}","format":"trig"}}"#),
            );
        }
        // The first snapshot has both ontologies, the other two have one each.
        let one = r#""a":1,"b":1,"left_graph":"urn:zoo","right_graph":["urn:vet"]"#;
        let two = r#""a":2,"b":3"#;
        let mut both = |op: &str, more: &str| {
            [one, two].map(|sides| {
                let request = format!(r#"{{"op":"{op}",{sides}{more}}}"#);
                ok(&mut s, &request)
            })
        };
        let [found, expected] = both("ontology_align", "");
        assert_eq!(found, expected);
        assert!(found.to_text().contains("http://b/Dog"));
        let alignment = format!(r#","alignment":{}"#, found.to_text());
        let [found, expected] = both("ontology_repair", &alignment);
        assert_eq!(found, expected);
        assert_ne!(found.at("removed"), &Json::Arr(vec![]));
        let [found, expected] = both("ontology_integrate", &alignment);
        for field in ["taxonomy", "correspondences", "repair"] {
            assert_eq!(found.at(field), expected.at(field), "{field}");
        }

        let mut graphs = |request: &str| {
            let request = format!(r#"{{"op":"ontology_integrate"{alignment},{request}}}"#);
            let made = ok(&mut s, &request).at("snapshot").to_text();
            let request = format!(r#"{{"op":"rdf_serialize","snapshot":{made},"format":"nq"}}"#);
            let Json::Str(nquads) = ok(&mut s, &request).at("data").clone() else {
                panic!("N-Quads")
            };
            ["<urn:zoo> .", "<urn:vet> .", "<urn:new> .", "Class> ."]
                .map(|end| nquads.lines().any(|line| line.ends_with(end)))
        };
        // Into the graph that is read, into another one, and into the default graph.
        assert_eq!(graphs(one), [true, true, false, false]);
        let into = |graph: &str| format!(r#"{one},"graph":{graph}"#);
        assert_eq!(graphs(&into(r#""urn:new""#)), [true, true, true, false]);
        assert_eq!(graphs(&into("null")), [true, true, false, true]);
        // Without the field the named graphs of `b` come along, with null they do not.
        assert_eq!(graphs(r#""a":2,"b":1"#), [true, true, false, true]);
        let alone = r#""a":2,"b":1,"right_graph":null"#;
        assert_eq!(graphs(alone), [false, false, false, true]);

        for (request, name) in [
            (r#""left_graph":["urn:zoo","urn:vet"]"#, "InvalidValueError"),
            (r#""right_graph":[]"#, "InvalidValueError"),
            (r#""left_graph":1"#, "RequestError"),
            (r#""graph":["urn:new"]"#, "RequestError"),
        ] {
            let request =
                format!(r#"{{"op":"ontology_integrate","a":1,"b":1,"alignment":[],{request}}}"#);
            assert_eq!(err(&mut s, &request).at("name"), &Json::Str(name.into()));
        }
    }

    #[test]
    fn alignment_repair_and_integration_through_the_protocol() {
        let mut s = Session::new();
        let pair = ok(
            &mut s,
            r#"{"op":"ontology_generate","seed":3,"classes":30,"label_noise":0.2}"#,
        );
        let (Json::Str(a), Json::Str(b)) = (pair.at("a"), pair.at("b")) else {
            panic!("documents")
        };
        let a = a
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        let b = b
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{a}","format":"turtle"}}"#),
        );
        ok(
            &mut s,
            &format!(r#"{{"op":"rdf_parse","data":"{b}","format":"turtle"}}"#),
        );
        let found = ok(&mut s, r#"{"op":"ontology_align","a":1,"b":2}"#);
        let reference = pair.at("reference").to_text();
        let e = ok(
            &mut s,
            &format!(
                r#"{{"op":"ontology_evaluate","found":{},"reference":{reference}}}"#,
                found.to_text()
            ),
        );
        let f1 = match e.at("f1") {
            Json::Float(x) => *x,
            Json::Int(x) => *x as f64,
            other => panic!("f1 is a number: {}", other.to_text()),
        };
        assert!(f1 >= 0.8, "{}", e.to_text());
        let alignment = r#"[{"source":"http://ex/X1","target":"http://ex/Z","confidence":0.9},
            {"source":"http://ex/X2","target":"http://ex/Z","confidence":0.5},
            {"source":"http://ex/X3","target":"http://ex/Z","confidence":0.5}]"#;
        ok(
            &mut s,
            r#"{"op":"rdf_parse","data":"<http://ex/X1> <http://www.w3.org/2002/07/owl#disjointWith> <http://ex/X2>, <http://ex/X3> .","format":"turtle"}"#,
        );
        ok(
            &mut s,
            r#"{"op":"rdf_parse","data":"<http://ex/Z> a <http://www.w3.org/2002/07/owl#Class> .","format":"turtle"}"#,
        );
        let r = ok(
            &mut s,
            &format!(r#"{{"op":"ontology_repair","a":3,"b":4,"alignment":{alignment}}}"#),
        );
        assert_eq!(r.at("method"), &Json::Str("exact".into()));
        assert_eq!(r.at("optimal"), &Json::Bool(true));
        assert_eq!(r.at("loss_millionths"), &Json::Int(900_000));
        assert_eq!(
            r.at("removed").to_text(),
            r#"[{"index":0,"conflicts":[0,1]}]"#
        );
        let updates = r.at("updates").to_text();
        for (limit, method, reason) in [
            (updates.as_str(), "exact", "null"),
            (
                "2",
                "greedy",
                r#""the exact search exceeded max_updates (2)""#,
            ),
        ] {
            for op in ["ontology_repair", "ontology_integrate"] {
                let out = ok(
                    &mut s,
                    &format!(
                        r#"{{"op":"{op}","a":3,"b":4,"alignment":{alignment},"max_updates":{limit}}}"#
                    ),
                );
                let r = match op {
                    "ontology_repair" => &out,
                    _ => out.at("repair"),
                };
                assert_eq!(r.at("method"), &Json::Str(method.into()));
                assert_eq!(r.at("reason").to_text(), reason);
            }
        }
        for limits in [
            r#""max_facts":1"#,
            r#""max_work":1"#,
            r#""max_updates":2,"method":"exact""#,
        ] {
            for op in ["ontology_repair", "ontology_integrate"] {
                let e = err(
                    &mut s,
                    &format!(r#"{{"op":"{op}","a":3,"b":4,"alignment":{alignment},{limits}}}"#),
                );
                assert_eq!(e.at("name"), &Json::Str("LimitExceededError".into()));
            }
        }
        let integrated = ok(
            &mut s,
            &format!(
                r#"{{"op":"ontology_integrate","a":3,"b":4,"alignment":{alignment},"provenance":"test"}}"#
            ),
        );
        assert_eq!(integrated.at("report").at("removed"), &Json::Int(1));
        assert_eq!(integrated.at("report").at("written"), &Json::Int(2));
        let snapshot = integrated.at("snapshot").clone();
        let ttl = ok(
            &mut s,
            &format!(
                r#"{{"op":"rdf_serialize","snapshot":{}}}"#,
                snapshot.to_text()
            ),
        );
        let Json::Str(ttl) = ttl.at("data") else {
            panic!("turtle")
        };
        assert!(ttl.contains("attr:provenance \"test\""), "{ttl}");
        let taxonomy = integrated.at("taxonomy");
        let Json::Arr(nodes) = taxonomy.at("nodes") else {
            panic!("nodes")
        };
        assert_eq!(nodes.len(), 2);
        let e = err(
            &mut s,
            r#"{"op":"ontology_repair","a":3,"b":4,"alignment":[{"source":"http://ex/X1","target":"http://ex/Z","confidence":2}]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("InvalidValueError".into()));
        let e = err(
            &mut s,
            r#"{"op":"ontology_repair","a":3,"b":4,"alignment":[{"source":"http://ex/X1","target":"http://ex/Z","bogus":1}]}"#,
        );
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
        let e = err(&mut s, r#"{"op":"ontology_frobnicate"}"#);
        assert_eq!(e.at("name"), &Json::Str("RequestError".into()));
    }
}
