//! Ontology alignment: lexical matchers (normalized labels and synonyms, token similarity, an
//! ISUB string similarity) and structural matchers (similarity flooding and neighbourhood
//! agreement), combined into scored correspondences with deterministic one-to-one selection.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{Graphs, RDF_FIRST, RDF_NIL, RDF_REST, RdfQuad, RdfView, TermRef, iri};

use super::{
    OWL, OWL_EQUIVALENT_CLASS, OWL_EQUIVALENT_PROPERTY, RDF_TYPE, RDFS_LABEL, RDFS_SUBCLASS_OF,
    SKOS, is_iri,
};

const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS_NS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const XSD_NS: &str = "http://www.w3.org/2001/XMLSchema#";
const RDFS_SUBPROPERTY_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";
const RDFS_DOMAIN: &str = "http://www.w3.org/2000/01/rdf-schema#domain";
const RDFS_RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
const OBO: &str = "http://www.geneontology.org/formats/oboInOwl#";
const SKOS_XL: &str = "http://www.w3.org/2008/05/skos-xl#";

/// How the source of a correspondence relates to its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Relation {
    /// Equivalent (`owl:equivalentClass`, `owl:equivalentProperty` or `skos:exactMatch`).
    Equivalent,
    /// The source is narrower than the target (`rdfs:subClassOf`, `rdfs:subPropertyOf` or
    /// `skos:broadMatch`).
    Subsumed,
    /// The source is broader than the target (the inverse of [`Relation::Subsumed`];
    /// `skos:narrowMatch`).
    Subsumes,
}

impl Relation {
    /// `"="`, `"<"` or `">"`, as in the Alignment API.
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::Equivalent => "=",
            Relation::Subsumed => "<",
            Relation::Subsumes => ">",
        }
    }

    /// The relation written `"="`, `"<"` or `">"`.
    pub fn from_name(name: &str) -> Option<Relation> {
        match name {
            "=" => Some(Relation::Equivalent),
            "<" => Some(Relation::Subsumed),
            ">" => Some(Relation::Subsumes),
            _ => None,
        }
    }
}

/// What a correspondence relates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntityKind {
    /// Classes.
    Class,
    /// Properties.
    Property,
}

impl EntityKind {
    /// `"class"` or `"property"`.
    pub fn as_str(self) -> &'static str {
        match self {
            EntityKind::Class => "class",
            EntityKind::Property => "property",
        }
    }

    /// The kind named `"class"` or `"property"`.
    pub fn from_name(name: &str) -> Option<EntityKind> {
        match name {
            "class" => Some(EntityKind::Class),
            "property" => Some(EntityKind::Property),
            _ => None,
        }
    }
}

/// How correspondences are written as triples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Vocabulary {
    /// OWL axioms: `owl:equivalentClass`, `owl:equivalentProperty`, `rdfs:subClassOf`,
    /// `rdfs:subPropertyOf`. The reasoner and repair read these.
    #[default]
    Owl,
    /// SKOS mapping properties: `skos:exactMatch`, `skos:broadMatch`, `skos:narrowMatch`, which
    /// carry no OWL semantics.
    Skos,
}

impl Vocabulary {
    /// `"owl"` or `"skos"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Vocabulary::Owl => "owl",
            Vocabulary::Skos => "skos",
        }
    }

    /// The vocabulary named `"owl"` or `"skos"`.
    pub fn from_name(name: &str) -> Option<Vocabulary> {
        match name {
            "owl" => Some(Vocabulary::Owl),
            "skos" => Some(Vocabulary::Skos),
            _ => None,
        }
    }
}

/// A scored correspondence between an entity of the source ontology and one of the target.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Correspondence {
    /// The IRI in the source ontology.
    pub source: String,
    /// The IRI in the target ontology.
    pub target: String,
    /// How the source relates to the target.
    pub relation: Relation,
    /// Classes or properties.
    pub kind: EntityKind,
    /// The confidence, in `[0, 1]`.
    pub confidence: f64,
    /// The matcher that found it (`"label"`, `"synonym"`, `"lexical"`, `"structural"`,
    /// `"containment"`, or anything a caller supplies).
    pub matcher: String,
}

impl Correspondence {
    /// A correspondence.
    pub fn new(
        source: impl Into<String>,
        target: impl Into<String>,
        relation: Relation,
        kind: EntityKind,
        confidence: f64,
        matcher: impl Into<String>,
    ) -> Self {
        Correspondence {
            source: source.into(),
            target: target.into(),
            relation,
            kind,
            confidence,
            matcher: matcher.into(),
        }
    }

    /// The order of correspondences: kind, source, target, relation.
    pub fn key(&self) -> (EntityKind, &str, &str, Relation) {
        (self.kind, &self.source, &self.target, self.relation)
    }

    /// The triple that states it, `(subject, predicate, object)`. `InvalidArgument` unless the
    /// source and the target are absolute IRIs.
    pub fn triple(&self, vocabulary: Vocabulary) -> Result<(String, String, String)> {
        self.check_ends()?;
        Ok(self.checked_triple(vocabulary))
    }

    /// [`Correspondence::triple`] after [`Correspondence::check`].
    pub(crate) fn checked_triple(&self, vocabulary: Vocabulary) -> (String, String, String) {
        let (s, o) = (self.source.clone(), self.target.clone());
        let class = self.kind == EntityKind::Class;
        match (vocabulary, self.relation) {
            (Vocabulary::Owl, Relation::Equivalent) => {
                let p = if class {
                    OWL_EQUIVALENT_CLASS
                } else {
                    OWL_EQUIVALENT_PROPERTY
                };
                (s, p.into(), o)
            }
            (Vocabulary::Owl, Relation::Subsumed) => {
                let p = if class {
                    RDFS_SUBCLASS_OF
                } else {
                    RDFS_SUBPROPERTY_OF
                };
                (s, p.into(), o)
            }
            (Vocabulary::Owl, Relation::Subsumes) => {
                let p = if class {
                    RDFS_SUBCLASS_OF
                } else {
                    RDFS_SUBPROPERTY_OF
                };
                (o, p.into(), s)
            }
            (Vocabulary::Skos, Relation::Equivalent) => (s, format!("{SKOS}exactMatch"), o),
            (Vocabulary::Skos, Relation::Subsumed) => (s, format!("{SKOS}broadMatch"), o),
            (Vocabulary::Skos, Relation::Subsumes) => (s, format!("{SKOS}narrowMatch"), o),
        }
    }

    /// The confidence as an exact weight in millionths (`round(confidence × 10⁶)`).
    pub fn weight(&self) -> u64 {
        (self.confidence * 1e6).round() as u64
    }

    fn check_ends(&self) -> Result<()> {
        for end in [&self.source, &self.target] {
            if !iri::is_absolute(end) {
                return Err(Error::InvalidArgument(format!(
                    "a correspondence relates two absolute IRIs, not {end:?}"
                )));
            }
        }
        Ok(())
    }

    /// Checks the IRIs and the confidence (`InvalidArgument` otherwise).
    pub(crate) fn check(&self) -> Result<()> {
        self.check_ends()?;
        if !(0.0..=1.0).contains(&self.confidence) {
            return Err(Error::InvalidArgument(format!(
                "a confidence is in [0, 1], not {} ({} {} {})",
                self.confidence,
                self.source,
                self.relation.as_str(),
                self.target
            )));
        }
        Ok(())
    }
}

impl fmt::Display for Correspondence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} ({:.3}, {})",
            self.source,
            self.relation.as_str(),
            self.target,
            self.confidence,
            self.matcher
        )
    }
}

/// Options of [`align`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct AlignOptions {
    /// Correspondences with a smaller confidence are dropped.
    pub threshold: f64,
    /// Whether the structural matchers contribute (similarity flooding and neighbourhood
    /// agreement), and propose candidates around anchors.
    pub structural: bool,
    /// Whether properties are matched too.
    pub properties: bool,
    /// Whether subsumptions are proposed for classes left without an equivalent, when the
    /// label of one class contains the label of the other with the same head word.
    pub subsumptions: bool,
}

impl Default for AlignOptions {
    fn default() -> Self {
        AlignOptions {
            threshold: 0.6,
            structural: true,
            properties: true,
            subsumptions: false,
        }
    }
}

impl AlignOptions {
    /// The defaults: threshold 0.6, structural matchers on, properties matched, no
    /// subsumptions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the threshold.
    pub fn with_threshold(mut self, threshold: f64) -> Self {
        self.threshold = threshold;
        self
    }

    /// Turns the structural matchers on or off.
    pub fn with_structural(mut self, on: bool) -> Self {
        self.structural = on;
        self
    }

    /// Turns property matching on or off.
    pub fn with_properties(mut self, on: bool) -> Self {
        self.properties = on;
        self
    }

    /// Turns subsumption proposals on or off.
    pub fn with_subsumptions(mut self, on: bool) -> Self {
        self.subsumptions = on;
        self
    }
}

/// Words left out of token similarity.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "by", "for", "in", "of", "on", "or", "the", "to", "with",
];

/// The normalized form of a label: camel case and letter–digit boundaries split, lower case,
/// every character that is not a letter or a digit a space, spaces collapsed.
pub fn normalize(label: &str) -> String {
    let chars: Vec<char> = label.chars().collect();
    let mut out = String::with_capacity(label.len());
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            out.push(' ');
            continue;
        }
        if i > 0 {
            let p = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let boundary = (p.is_lowercase() && c.is_uppercase())
                || (p.is_uppercase() && c.is_uppercase() && next_lower)
                || (p.is_alphabetic() && c.is_numeric())
                || (p.is_numeric() && c.is_alphabetic());
            if boundary {
                out.push(' ');
            }
        }
        out.extend(c.to_lowercase());
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The I-Sub string similarity of Stoilos, Stamou and Kollias (ISWC 2005), in `[0, 1]`:
/// commonality (twice the length of the common substrings longer than two characters, removed
/// longest first) minus difference (the Hamacher product of the unmatched fractions with
/// `p = 0.6`), plus Winkler's improvement for a common prefix of up to four characters, mapped
/// from `[-1, 1]` to `[0, 1]`. Spaces are ignored. Only `+ - × ÷` are used, so the result is
/// the same on every platform.
pub fn isub(a: &str, b: &str) -> f64 {
    let s1: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
    let s2: Vec<char> = b.chars().filter(|c| !c.is_whitespace()).collect();
    let (l1, l2) = (s1.len(), s2.len());
    if l1 == 0 && l2 == 0 {
        return 1.0;
    }
    if l1 == 0 || l2 == 0 {
        return 0.0;
    }
    let (mut x, mut y) = (s1.clone(), s2.clone());
    let mut common = 0usize;
    loop {
        // The longest common substring (first in x, then in y).
        let mut best = (0usize, 0usize, 0usize);
        let mut row = vec![0usize; y.len()];
        for (i, a) in x.iter().enumerate() {
            cancel::poll_by(y.len());
            // Lengths ending here, keeping the previous row's diagonal before overwriting it.
            let mut diagonal = 0;
            for (j, b) in y.iter().enumerate() {
                let k = if a == b { diagonal + 1 } else { 0 };
                diagonal = row[j];
                row[j] = k;
                if k > best.0 {
                    best = (k, i + 1 - k, j + 1 - k);
                }
            }
        }
        let (len, i, j) = best;
        if len <= 2 {
            break;
        }
        common += len;
        x.drain(i..i + len);
        y.drain(j..j + len);
        if x.is_empty() || y.is_empty() {
            break;
        }
    }
    let commonality = 2.0 * common as f64 / (l1 + l2) as f64;
    let prefix = s1
        .iter()
        .zip(&s2)
        .take_while(|(p, q)| p == q)
        .count()
        .min(4);
    let winkler = prefix as f64 * 0.1 * (1.0 - commonality);
    let u1 = (l1 - common) as f64 / l1 as f64;
    let u2 = (l2 - common) as f64 / l2 as f64;
    let (sum, product) = (u1 + u2, u1 * u2);
    let p = 0.6;
    let dissimilarity = if sum - product == 0.0 {
        0.0
    } else {
        product / (p + (1.0 - p) * (sum - product))
    };
    ((commonality - dissimilarity + winkler) + 1.0) / 2.0
}

/// One name of an entity: a label, a synonym, or its IRI's local name.
#[derive(Clone, Debug)]
struct Name {
    normalized: String,
    tokens: Vec<String>,
    synonym: bool,
}

impl Name {
    fn new(label: &str, synonym: bool) -> Option<Self> {
        let normalized = normalize(label);
        if normalized.is_empty() {
            return None;
        }
        let tokens = normalized
            .split(' ')
            .filter(|t| !STOPWORDS.contains(t))
            .map(str::to_owned)
            .collect();
        Some(Name {
            normalized,
            tokens,
            synonym,
        })
    }
}

/// The classes or properties of one ontology with their names and neighbours.
#[derive(Debug, Default)]
pub(crate) struct Entities {
    pub(crate) iris: Vec<Arc<str>>,
    index: HashMap<Arc<str>, usize>,
    names: Vec<Vec<Name>>,
    /// Asserted superclasses (classes) or the domains and ranges (properties).
    up: Vec<Vec<usize>>,
    /// Asserted subclasses (classes).
    down: Vec<Vec<usize>>,
}

impl Entities {
    fn add(&mut self, iri: &Arc<str>) -> usize {
        if let Some(&i) = self.index.get(iri) {
            return i;
        }
        self.index.insert(iri.clone(), self.iris.len());
        self.iris.push(iri.clone());
        self.names.push(Vec::new());
        self.up.push(Vec::new());
        self.down.push(Vec::new());
        self.iris.len() - 1
    }

    fn neighbours(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        self.up[i].iter().chain(&self.down[i]).copied()
    }

    fn degree(&self, i: usize) -> usize {
        self.up[i].len() + self.down[i].len()
    }

    /// Whether the entity is listed.
    pub(crate) fn contains(&self, iri: &str) -> bool {
        self.index.contains_key(iri)
    }
}

/// Whether an IRI is a term of RDF, RDFS, OWL or XSD.
pub(crate) fn language_term(iri: &str) -> bool {
    [RDF_NS, RDFS_NS, OWL, XSD_NS]
        .iter()
        .any(|ns| iri.starts_with(ns))
}

fn builtin(iri: &str) -> bool {
    language_term(iri) || iri.starts_with(SKOS)
}

fn local_name(iri: &str) -> &str {
    let cut = iri.rfind(['#', '/', ':']).map_or(0, |i| i + 1);
    &iri[cut..]
}

/// The lexical form of a literal node ID.
fn lexical(id: &str) -> Option<String> {
    match TermRef::parse(id) {
        Ok(TermRef::Literal(l)) => Some(l.lexical.into_owned()),
        _ => None,
    }
}

/// The `rdf:first` and `rdf:rest` values of a list cell.
type Cell<'q> = (Vec<&'q str>, Vec<&'q str>);

/// The members of the list at `head`, as the rules of the reasoner read lists (`lmember`): those
/// of the cells between the head and `rdf:nil`. None for an empty or an ill-formed list.
fn list_members<'q>(cells: &HashMap<&'q str, Cell<'q>>, head: &'q str) -> Vec<&'q str> {
    let mut before: HashMap<&str, Vec<&'q str>> = HashMap::new();
    let mut seen = BTreeSet::from([head]);
    let mut stack = vec![head];
    while let Some(c) = stack.pop() {
        let Some((first, rest)) = cells.get(c) else {
            continue;
        };
        if first.is_empty() {
            continue;
        }
        for &next in rest {
            before.entry(next).or_default().push(c);
            if seen.insert(next) {
                stack.push(next);
            }
        }
    }
    let mut ending: BTreeSet<&'q str> = BTreeSet::new();
    let mut stack: Vec<&str> = vec![RDF_NIL];
    while let Some(c) = stack.pop() {
        for &previous in before.get(c).into_iter().flatten() {
            if ending.insert(previous) {
                stack.push(previous);
            }
        }
    }
    ending.iter().flat_map(|c| &cells[c].0).copied().collect()
}

/// The classes and the properties of an ontology (asserted triples of the default graph).
///
/// The classes are those of [`super::Reasoner::classes`] as far as single axioms make them so:
/// IRIs typed as classes, the terms of `rdfs:subClassOf`, `owl:equivalentClass` and
/// `owl:disjointWith`, and the subject and the members of a non-empty `owl:unionOf` or
/// `owl:intersectionOf` list, which are subclasses of each other in one direction. Terms of RDF,
/// RDFS, OWL, XSD and SKOS are left out. `InvalidArgument` if a parallel edge of `graphs` is no
/// triple.
pub(crate) fn entities(snapshot: &Snapshot, graphs: &Graphs) -> Result<(Entities, Entities)> {
    let mut quads = RdfView::new(snapshot)?.quads();
    quads.retain(|q| graphs.contains(q.graph()));
    let mut each = quads.iter().inspect(|_| cancel::poll());
    each.try_for_each(RdfQuad::check)?;
    // The quads of one triple are neighbours, as they differ in the graph only.
    quads.dedup_by(|x, y| {
        (x.subject(), x.predicate(), x.object()) == (y.subject(), y.predicate(), y.object())
    });
    let owl_class = format!("{OWL}Class");
    let rdfs_class = format!("{RDFS_NS}Class");
    let property_types = [
        format!("{OWL}ObjectProperty"),
        format!("{OWL}DatatypeProperty"),
        format!("{RDF_NS}Property"),
    ];
    let class_axioms = [
        RDFS_SUBCLASS_OF.to_string(),
        OWL_EQUIVALENT_CLASS.to_string(),
        format!("{OWL}disjointWith"),
    ];
    let mut classes = Entities::default();
    let mut props = Entities::default();
    let usable = |id: &str| is_iri(id) && !builtin(id);
    let all = || quads.iter().inspect(|_| cancel::poll());
    for q in all() {
        let (s, p, o) = (q.subject(), q.predicate(), q.object());
        let (sa, oa): (Arc<str>, Arc<str>) = (s.into(), o.into());
        if p == RDF_TYPE && usable(s) {
            if o == owl_class || o == rdfs_class {
                classes.add(&sa);
            } else if property_types.iter().any(|t| t == o) {
                props.add(&sa);
            }
        } else if class_axioms.iter().any(|a| a == p) {
            for (x, xa) in [(s, &sa), (o, &oa)] {
                if usable(x) {
                    classes.add(xa);
                }
            }
        } else if p == RDFS_SUBPROPERTY_OF {
            for (x, xa) in [(s, &sa), (o, &oa)] {
                if usable(x) {
                    props.add(xa);
                }
            }
        } else if (p == RDFS_DOMAIN || p == RDFS_RANGE) && usable(s) {
            props.add(&sa);
        }
    }
    let set_axioms = [format!("{OWL}unionOf"), format!("{OWL}intersectionOf")];
    let mut cells: HashMap<&str, Cell<'_>> = HashMap::new();
    for q in all() {
        if q.predicate() == RDF_FIRST {
            cells.entry(q.subject()).or_default().0.push(q.object());
        } else if q.predicate() == RDF_REST {
            cells.entry(q.subject()).or_default().1.push(q.object());
        }
    }
    for q in all() {
        if set_axioms.iter().any(|a| a == q.predicate()) {
            let members = list_members(&cells, q.object());
            if !members.is_empty() {
                for x in std::iter::once(q.subject()).chain(members) {
                    if usable(x) {
                        classes.add(&x.into());
                    }
                }
            }
        }
    }
    let label_props = [
        RDFS_LABEL.to_string(),
        format!("{SKOS}prefLabel"),
        format!("{SKOS_XL}prefLabel"),
    ];
    let synonym_props = [
        format!("{SKOS}altLabel"),
        format!("{SKOS_XL}altLabel"),
        format!("{SKOS_XL}hiddenLabel"),
        format!("{OBO}hasExactSynonym"),
        format!("{OBO}hasRelatedSynonym"),
        format!("{OBO}hasSynonym"),
    ];
    // The text of names that are nodes: OBO's first OWL form and SKOS-XL give a name a node of
    // its own, which holds its text.
    let literal_form = format!("{SKOS_XL}literalForm");
    let mut texts: HashMap<&str, Vec<&str>> = HashMap::new();
    for q in all() {
        if q.predicate() == RDFS_LABEL || q.predicate() == literal_form {
            texts.entry(q.subject()).or_default().push(q.object());
        }
    }
    for q in all() {
        let (s, p, o) = (q.subject(), q.predicate(), q.object());
        let synonym = if label_props.iter().any(|x| x == p) {
            false
        } else if synonym_props.iter().any(|x| x == p) {
            true
        } else {
            continue;
        };
        let of_node = texts.get(o).into_iter().flatten().copied();
        for text in std::iter::once(o).chain(of_node).filter_map(lexical) {
            for side in [&mut classes, &mut props] {
                if let Some(&i) = side.index.get(s)
                    && let Some(name) = Name::new(&text, synonym)
                {
                    side.names[i].push(name);
                }
            }
        }
    }
    for q in all() {
        let (s, p, o) = (q.subject(), q.predicate(), q.object());
        if p == RDFS_SUBCLASS_OF
            && let (Some(&x), Some(&y)) = (classes.index.get(s), classes.index.get(o))
            && x != y
        {
            classes.up[x].push(y);
            classes.down[y].push(x);
        }
        if (p == RDFS_DOMAIN || p == RDFS_RANGE)
            && let (Some(&x), Some(&y)) = (props.index.get(s), classes.index.get(o))
        {
            props.up[x].push(y);
        }
    }
    for side in [&mut classes, &mut props] {
        for i in 0..side.iris.len() {
            cancel::poll();
            if side.names[i].iter().all(|n| n.synonym)
                && let Some(name) = Name::new(local_name(&side.iris[i]), false)
            {
                side.names[i].push(name);
            }
            for list in [&mut side.up[i], &mut side.down[i]] {
                list.sort_unstable();
                list.dedup();
            }
        }
    }
    Ok((classes, props))
}

/// Token weights: `1 / sqrt(df)` for a token in `df` entities of either ontology.
fn token_weights(a: &Entities, b: &Entities) -> HashMap<String, f64> {
    let mut df: HashMap<String, usize> = HashMap::new();
    for side in [a, b] {
        for names in &side.names {
            cancel::poll();
            let tokens: BTreeSet<&String> = names.iter().flat_map(|n| &n.tokens).collect();
            for t in tokens {
                *df.entry(t.clone()).or_default() += 1;
            }
        }
    }
    df.into_iter()
        .map(|(t, n)| (t, 1.0 / (n as f64).sqrt()))
        .collect()
}

/// The weighted Jaccard similarity of two token sets, for [`containment`].
fn token_similarity(x: &[String], y: &[String], w: &HashMap<String, f64>) -> f64 {
    let xs: BTreeSet<&String> = x.iter().collect();
    let ys: BTreeSet<&String> = y.iter().collect();
    let weight = |t: &&String| w.get(*t).copied().unwrap_or(1.0);
    let inter: f64 = xs.intersection(&ys).map(weight).sum();
    let union: f64 = xs.union(&ys).map(weight).sum();
    if union == 0.0 { 0.0 } else { inter / union }
}

fn trigrams(s: &str) -> BTreeSet<String> {
    let chars: Vec<char> = format!("  {}  ", s.replace(' ', "")).chars().collect();
    chars.windows(3).map(|w| w.iter().collect()).collect()
}

/// The lexical comparison of two entities.
#[derive(Clone, Copy, Debug, Default)]
struct Lexical {
    /// 1 for equal labels, 0.9 for an equal label and synonym (or two synonyms), else 0.
    exact: f64,
    /// The similarity of the best pair of names (see [`compare`]): 1 for equal names.
    similarity: f64,
}

impl Lexical {
    fn score(self) -> f64 {
        self.exact.max(self.similarity)
    }
}

/// The inner similarity of two tokens: 1 when equal, their ISUB when it is at least 0.75 (a
/// typo), else 0.
fn token_match(t: &str, u: &str) -> f64 {
    if t == u {
        return 1.0;
    }
    let s = isub(t, u);
    if s >= 0.75 { s } else { 0.0 }
}

/// A symmetric soft token similarity (Monge–Elkan with the ISUB of tokens): every token of
/// one name contributes its weight times its best match in the other, both directions
/// averaged.
fn soft_similarity(x: &[String], y: &[String], w: &HashMap<String, f64>) -> f64 {
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    let weight = |t: &String| w.get(t).copied().unwrap_or(1.0);
    let one_way = |a: &[String], b: &[String]| {
        let (mut num, mut den) = (0.0, 0.0);
        for t in a {
            cancel::poll();
            let best = b.iter().map(|u| token_match(t, u)).fold(0.0, f64::max);
            num += weight(t) * best;
            den += weight(t);
        }
        num / den
    };
    (one_way(x, y) + one_way(y, x)) / 2.0
}

/// Compares the names of two entities pair by pair: whether they are equal, and their
/// [`soft_similarity`], or the ISUB of the whole names when one consists of stop words.
fn compare(x: &[Name], y: &[Name], w: &HashMap<String, f64>) -> Lexical {
    let mut out = Lexical::default();
    for a in x {
        for b in y {
            cancel::poll_by(16);
            if a.normalized == b.normalized {
                let e = if a.synonym || b.synonym { 0.9 } else { 1.0 };
                out.exact = out.exact.max(e);
            }
            let s = if a.tokens.is_empty() || b.tokens.is_empty() {
                isub(&a.normalized, &b.normalized)
            } else {
                soft_similarity(&a.tokens, &b.tokens, w)
            };
            out.similarity = out.similarity.max(s);
        }
    }
    out
}

/// Candidate pairs: names that share a token, or whose character trigrams have a Dice
/// coefficient of at least 0.4.
fn lexical_candidates(a: &Entities, b: &Entities) -> BTreeSet<(usize, usize)> {
    let mut by_token: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut by_gram: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut grams_b: Vec<usize> = Vec::with_capacity(b.iris.len());
    for (j, names) in b.names.iter().enumerate() {
        let mut grams = BTreeSet::new();
        let mut tokens = BTreeSet::new();
        for n in names {
            cancel::poll_by(16);
            grams.extend(trigrams(&n.normalized));
            tokens.extend(n.tokens.iter().map(String::as_str));
        }
        for t in tokens {
            by_token.entry(t).or_default().push(j);
        }
        grams_b.push(grams.len());
        for g in grams {
            by_gram.entry(g).or_default().push(j);
        }
    }
    let mut out = BTreeSet::new();
    for (i, names) in a.names.iter().enumerate() {
        let mut grams = BTreeSet::new();
        let mut tokens = BTreeSet::new();
        for n in names {
            cancel::poll_by(16);
            grams.extend(trigrams(&n.normalized));
            tokens.extend(n.tokens.iter().map(String::as_str));
        }
        for t in tokens {
            for &j in by_token.get(t).map_or(&[][..], Vec::as_slice) {
                cancel::poll();
                out.insert((i, j));
            }
        }
        let mut shared: BTreeMap<usize, usize> = BTreeMap::new();
        for g in &grams {
            for &j in by_gram.get(g).map_or(&[][..], Vec::as_slice) {
                cancel::poll();
                *shared.entry(j).or_default() += 1;
            }
        }
        for (j, k) in shared {
            if 2 * k * 10 >= 4 * (grams.len() + grams_b[j]) {
                out.insert((i, j));
            }
        }
    }
    out
}

/// One candidate pair and its scores.
#[derive(Clone, Copy, Debug, Default)]
struct Candidate {
    lexical: Lexical,
    flooding: f64,
    agreement: f64,
}

/// Mutually best pairs above a lexical confidence: the anchors of the structural matchers.
fn anchors(cands: &BTreeMap<(usize, usize), Candidate>, min: f64) -> BTreeSet<(usize, usize)> {
    let mut best_a: BTreeMap<usize, (f64, usize)> = BTreeMap::new();
    let mut best_b: BTreeMap<usize, (f64, usize)> = BTreeMap::new();
    for (&(i, j), c) in cands {
        cancel::poll();
        let s = c.lexical.score();
        if s < min {
            continue;
        }
        let e = best_a.entry(i).or_insert((s, j));
        if s > e.0 {
            *e = (s, j);
        }
        let e = best_b.entry(j).or_insert((s, i));
        if s > e.0 {
            *e = (s, i);
        }
    }
    best_a
        .into_iter()
        .filter(|(i, (_, j))| best_b.get(j).is_some_and(|&(_, bi)| bi == *i))
        .map(|(i, (_, j))| (i, j))
        .collect()
}

/// Similarity flooding (Melnik, Garcia-Molina and Rahm, ICDE 2002) on the candidate pairs:
/// two pairs are connected when their entities are superclasses (or subclasses) of each other
/// on both sides, with inverse-product propagation coefficients, and the similarities are
/// iterated with the paper's formula C, `σ ← normalize(σ0 + σ + φ(σ0 + σ))`, ten times or
/// until no value moves by more than 1e-4.
fn flood(a: &Entities, b: &Entities, cands: &mut BTreeMap<(usize, usize), Candidate>) {
    let pairs: Vec<(usize, usize)> = cands.keys().copied().collect();
    let index: HashMap<(usize, usize), usize> =
        pairs.iter().enumerate().map(|(k, p)| (*p, k)).collect();
    // Edges from each pair to the pairs of its neighbours, with their coefficients.
    let mut edges: Vec<Vec<(usize, f64)>> = vec![Vec::new(); pairs.len()];
    for (k, &(i, j)) in pairs.iter().enumerate() {
        for (xs, ys) in [(&a.up[i], &b.up[j]), (&a.down[i], &b.down[j])] {
            if xs.is_empty() || ys.is_empty() {
                continue;
            }
            let coefficient = 1.0 / (xs.len() * ys.len()) as f64;
            for &x in xs {
                for &y in ys {
                    cancel::poll();
                    if let Some(&m) = index.get(&(x, y)) {
                        edges[k].push((m, coefficient));
                    }
                }
            }
        }
    }
    let sigma0: Vec<f64> = pairs.iter().map(|p| cands[p].lexical.score()).collect();
    let mut sigma = sigma0.clone();
    for _ in 0..10 {
        let base: Vec<f64> = sigma0.iter().zip(&sigma).map(|(x, y)| x + y).collect();
        let mut next = base.clone();
        for (k, out) in edges.iter().enumerate() {
            cancel::poll_by(1 + out.len() / 8);
            for &(m, c) in out {
                next[m] += c * base[k];
            }
        }
        let max = next.iter().copied().fold(0.0, f64::max);
        if max > 0.0 {
            for x in &mut next {
                *x /= max;
            }
        }
        let moved = next
            .iter()
            .zip(&sigma)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f64::max);
        sigma = next;
        if moved < 1e-4 {
            break;
        }
    }
    for (k, p) in pairs.iter().enumerate() {
        cands.get_mut(p).expect("a candidate").flooding = sigma[k];
    }
}

/// Neighbourhood agreement in the spirit of LogMap's locality principle: the fraction of the
/// neighbours (asserted superclasses and subclasses, or domains and ranges) that anchors pair
/// up, `|{(x, y) anchor : x ∈ N(a), y ∈ N(b)}| / max(|N(a)|, |N(b)|)`.
fn agreement(
    a: &Entities,
    b: &Entities,
    anchors: &BTreeSet<(usize, usize)>,
    i: usize,
    j: usize,
) -> f64 {
    let n = a.degree(i).max(b.degree(j));
    if n == 0 {
        return 0.0;
    }
    let ys: BTreeSet<usize> = b.neighbours(j).collect();
    let xs: BTreeSet<usize> = a.neighbours(i).collect();
    let mut agreeing = 0usize;
    for &x in &xs {
        for &y in &ys {
            cancel::poll();
            if anchors.contains(&(x, y)) {
                agreeing += 1;
            }
        }
    }
    (agreeing as f64 / n as f64).min(1.0)
}

/// The combined confidence and the matcher to credit: `"label"` or `"synonym"` for equal names,
/// `"structural"` when the structure contributes more than the names, `"lexical"` otherwise.
fn confidence(c: &Candidate, structural: bool) -> (f64, &'static str) {
    let exact = c.lexical.exact;
    let named = if exact >= 1.0 {
        Some("label")
    } else if exact > 0.0 {
        Some("synonym")
    } else {
        None
    };
    if !structural {
        return (c.lexical.score(), named.unwrap_or("lexical"));
    }
    let structure = (c.flooding + c.agreement) / 2.0;
    let combined = 0.6 * c.lexical.similarity + 0.4 * structure;
    let matcher = named.unwrap_or(if c.lexical.similarity >= structure {
        "lexical"
    } else {
        "structural"
    });
    (exact.max(combined), matcher)
}

fn score_classes(
    a: &Entities,
    b: &Entities,
    cands: &mut BTreeMap<(usize, usize), Candidate>,
    anchors: &BTreeSet<(usize, usize)>,
    weights: &HashMap<String, f64>,
) {
    for &(x, y) in anchors {
        for i in a.neighbours(x) {
            for j in b.neighbours(y) {
                cancel::poll();
                cands.entry((i, j)).or_insert_with(|| Candidate {
                    lexical: compare(&a.names[i], &b.names[j], weights),
                    ..Candidate::default()
                });
            }
        }
    }
    flood(a, b, cands);
    for (&(i, j), c) in cands {
        cancel::poll();
        c.agreement = agreement(a, b, anchors, i, j);
    }
}

fn score_properties(
    a: &Entities,
    b: &Entities,
    cands: &mut BTreeMap<(usize, usize), Candidate>,
    classes: &BTreeSet<(usize, usize)>,
) {
    for (&(i, j), c) in cands {
        cancel::poll();
        c.agreement = agreement(a, b, classes, i, j);
        c.flooding = c.agreement;
    }
}

fn combine_and_select(
    a: &Entities,
    b: &Entities,
    cands: &BTreeMap<(usize, usize), Candidate>,
    options: &AlignOptions,
    kind: EntityKind,
) -> Vec<Correspondence> {
    let mut sorted: Vec<_> = cands
        .iter()
        .map(|(&p, c)| {
            let (conf, matcher) = confidence(c, options.structural);
            (p, conf, matcher)
        })
        .collect();
    cancel::stable_sort_by(&mut sorted, |x, y| {
        y.1.total_cmp(&x.1)
            .then_with(|| a.iris[x.0.0].cmp(&a.iris[y.0.0]))
            .then_with(|| b.iris[x.0.1].cmp(&b.iris[y.0.1]))
    });
    let (mut used_a, mut used_b) = (BTreeSet::new(), BTreeSet::new());
    let mut out = Vec::new();
    for ((i, j), conf, matcher) in sorted {
        if conf < options.threshold || used_a.contains(&i) || used_b.contains(&j) {
            continue;
        }
        used_a.insert(i);
        used_b.insert(j);
        out.push(Correspondence::new(
            &*a.iris[i],
            &*b.iris[j],
            Relation::Equivalent,
            kind,
            conf,
            matcher,
        ));
    }
    out
}

fn match_side(
    a: &Entities,
    b: &Entities,
    options: &AlignOptions,
    kind: EntityKind,
    class_anchors: Option<&BTreeSet<(usize, usize)>>,
) -> (Vec<Correspondence>, BTreeSet<(usize, usize)>) {
    let weights = token_weights(a, b);
    let mut cands: BTreeMap<(usize, usize), Candidate> = lexical_candidates(a, b)
        .into_iter()
        .map(|(i, j)| {
            let lexical = compare(&a.names[i], &b.names[j], &weights);
            (
                (i, j),
                Candidate {
                    lexical,
                    ..Candidate::default()
                },
            )
        })
        .collect();
    let mut anchor_set = anchors(&cands, 0.8);
    if options.structural {
        match kind {
            EntityKind::Class => score_classes(a, b, &mut cands, &anchor_set, &weights),
            EntityKind::Property => {
                if let Some(classes) = class_anchors {
                    score_properties(a, b, &mut cands, classes);
                }
            }
        }
    }
    let found = combine_and_select(a, b, &cands, options, kind);
    if kind == EntityKind::Class {
        anchor_set = found
            .iter()
            .map(|c| (a.index[c.source.as_str()], b.index[c.target.as_str()]))
            .collect();
    }
    (found, anchor_set)
}

/// Subsumptions for classes left without an equivalent: `a ⊑ b` when the tokens of a label of
/// `b` are a proper subset of those of a label of `a` and both end in the same head word.
fn containment(
    a: &Entities,
    b: &Entities,
    matched_a: &BTreeSet<usize>,
    matched_b: &BTreeSet<usize>,
    threshold: f64,
) -> Vec<Correspondence> {
    let weights = token_weights(a, b);
    let mut out = Vec::new();
    let contains = |x: &Name, y: &Name| -> Option<f64> {
        let (hx, hy) = (x.tokens.last()?, y.tokens.last()?);
        let ys: BTreeSet<&String> = y.tokens.iter().collect();
        let xs: BTreeSet<&String> = x.tokens.iter().collect();
        (hx == hy && ys.len() < xs.len() && ys.is_subset(&xs))
            .then(|| 0.5 + 0.5 * token_similarity(&x.tokens, &y.tokens, &weights))
    };
    for (forward, (left, right, matched)) in [(true, (a, b, matched_a)), (false, (b, a, matched_b))]
    {
        for i in 0..left.iris.len() {
            if matched.contains(&i) {
                continue;
            }
            let mut best: Option<(f64, usize)> = None;
            for j in 0..right.iris.len() {
                for x in &left.names[i] {
                    for y in &right.names[j] {
                        cancel::poll_by(4);
                        if let Some(s) = contains(x, y)
                            && best.is_none_or(|(bs, bj)| {
                                s > bs || (s == bs && right.iris[j] < right.iris[bj])
                            })
                        {
                            best = Some((s, j));
                        }
                    }
                }
            }
            if let Some((s, j)) = best
                && s >= threshold
            {
                let c = if forward {
                    Correspondence::new(
                        &*left.iris[i],
                        &*right.iris[j],
                        Relation::Subsumed,
                        EntityKind::Class,
                        s,
                        "containment",
                    )
                } else {
                    Correspondence::new(
                        &*right.iris[j],
                        &*left.iris[i],
                        Relation::Subsumes,
                        EntityKind::Class,
                        s,
                        "containment",
                    )
                };
                out.push(c);
            }
        }
    }
    out
}

/// Aligns ontology `a` (the source) with `b` (the target): scored correspondences between their
/// classes (IRIs typed `owl:Class` or `rdfs:Class`, or used in `rdfs:subClassOf`,
/// `owl:equivalentClass`, `owl:disjointWith`, `owl:unionOf` or `owl:intersectionOf` axioms) and
/// properties, sorted by kind, source and target.
///
/// * **Lexical**: names are labels (`rdfs:label`, `skos:prefLabel`, `skosxl:prefLabel`), synonyms
///   (`skos:altLabel`, `skosxl:altLabel`, `skosxl:hiddenLabel`, `oboInOwl:has*Synonym`) or,
///   without a label, the IRI's local name, [normalized](normalize). A name that is a node
///   counts with the node's `rdfs:label` or `skosxl:literalForm`. Equal names score 1 (labels)
///   or 0.9 (a synonym). The similarity of two names is a symmetric Monge–Elkan measure of their
///   tokens (words without stop words): the mean, weighted `1/sqrt(df)`, of each token's best
///   match in the other name (1 for an equal token, the [`isub`] of a token if at least 0.75,
///   else 0), averaged over both directions. Whole names are compared by [`isub`] only when one
///   consists of stop words. The lexical score is the larger of the two. Candidate pairs share a
///   token or enough character trigrams.
/// * **Structural**: anchors are mutually best pairs with a lexical score of at least 0.8;
///   the neighbours of anchored classes become candidates too. Similarity flooding propagates
///   the lexical scores along superclass and subclass links, and neighbourhood agreement is the
///   fraction of neighbours that anchors pair up. A pair's confidence is the larger of its
///   equal-name score and `0.6 × similarity + 0.4 × (flooding + agreement) / 2`; for properties,
///   both terms are the fraction of their domains and ranges that the class correspondences pair
///   up. Without the structural matchers it is the lexical score.
/// * **Selection**: one-to-one and greedy, by decreasing confidence, ties broken by the source
///   and then the target IRI, keeping confidences of at least `threshold`. Subsumptions score
///   `0.5 + 0.5 × J`, where `J` is the weight of the shared tokens divided by that of all tokens.
///
/// Everything is deterministic: the result depends only on the two snapshots' triples and the
/// options. `RequiresDirected` / `RequiresMultigraph` unless both hold RDF, and `InvalidArgument` if
/// a parallel edge of a default graph is no triple. The ontologies are the default graphs;
/// [`align_on`] reads others.
pub fn align(a: &Snapshot, b: &Snapshot, options: &AlignOptions) -> Result<Vec<Correspondence>> {
    let default = Graphs::default();
    align_on((a, &default), (b, &default), options)
}

/// [`align`] for ontologies that are other graphs of their snapshots, each a graph or the union of
/// several. Both can be graphs of one snapshot. A graph that a snapshot does not hold is empty.
pub fn align_on(
    a: (&Snapshot, &Graphs),
    b: (&Snapshot, &Graphs),
    options: &AlignOptions,
) -> Result<Vec<Correspondence>> {
    if !(0.0..=1.0).contains(&options.threshold) {
        return Err(Error::InvalidArgument(format!(
            "threshold must be in [0, 1], not {}",
            options.threshold
        )));
    }
    let (ca, pa) = entities(a.0, a.1)?;
    let (cb, pb) = entities(b.0, b.1)?;
    let (mut out, class_anchors) = match_side(&ca, &cb, options, EntityKind::Class, None);
    if options.subsumptions {
        let matched_a = out.iter().map(|c| ca.index[c.source.as_str()]).collect();
        let matched_b = out.iter().map(|c| cb.index[c.target.as_str()]).collect();
        out.extend(containment(
            &ca,
            &cb,
            &matched_a,
            &matched_b,
            options.threshold,
        ));
    }
    if options.properties {
        let (props, _) = match_side(
            &pa,
            &pb,
            options,
            EntityKind::Property,
            Some(&class_anchors),
        );
        out.extend(props);
    }
    out.sort_by(|x, y| x.key().cmp(&y.key()));
    Ok(out)
}

/// Precision, recall and F1 of an alignment against a reference.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Evaluation {
    /// Correct correspondences found.
    pub true_positives: usize,
    /// Correspondences found that the reference does not have.
    pub false_positives: usize,
    /// Correspondences of the reference not found.
    pub false_negatives: usize,
    /// `tp / (tp + fp)` (1 when nothing was found).
    pub precision: f64,
    /// `tp / (tp + fn)` (1 when the reference is empty).
    pub recall: f64,
    /// The harmonic mean of precision and recall (0 when both are 0).
    pub f1: f64,
}

/// Compares an alignment with a reference alignment; correspondences are equal when their
/// kind, source, target and relation are (confidences are ignored).
pub fn evaluate(found: &[Correspondence], reference: &[Correspondence]) -> Evaluation {
    let key = |c: &Correspondence| {
        cancel::poll();
        (c.kind, c.source.clone(), c.target.clone(), c.relation)
    };
    let f: BTreeSet<_> = found.iter().map(key).collect();
    let r: BTreeSet<_> = reference.iter().map(key).collect();
    let tp = f.intersection(&r).inspect(|_| cancel::poll()).count();
    let (fp, fneg) = (f.len() - tp, r.len() - tp);
    let precision = if f.is_empty() {
        1.0
    } else {
        tp as f64 / f.len() as f64
    };
    let recall = if r.is_empty() {
        1.0
    } else {
        tp as f64 / r.len() as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };
    Evaluation {
        true_positives: tp,
        false_positives: fp,
        false_negatives: fneg,
        precision,
        recall,
        f1,
    }
}
