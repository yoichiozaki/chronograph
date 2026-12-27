//! A seeded generator of ontology pairs with a reference alignment, for evaluating matchers.

use std::collections::{BTreeMap, BTreeSet};

use crate::algorithms::rng::Rng;
use crate::attrs::Value;
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::rdf::{Literal, Term};

use super::align::{Correspondence, EntityKind, Relation};
use super::{OWL, RDF_TYPE, RDFS_LABEL, RDFS_SUBCLASS_OF, SKOS};

/// The namespace of the generated ontology A.
pub const NAMESPACE_A: &str = "http://example.org/a/";
/// The namespace of the generated ontology B.
pub const NAMESPACE_B: &str = "http://example.org/b/";

const RDFS_DOMAIN: &str = "http://www.w3.org/2000/01/rdf-schema#domain";
const RDFS_RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";

/// What [`generate_pair`] produces.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct PairOptions {
    /// Named classes of ontology A (at least 1).
    pub classes: usize,
    /// Object properties of ontology A.
    pub properties: usize,
    /// Probability that a class of A lists a synonym (`skos:altLabel`).
    pub synonyms: f64,
    /// Probability that B perturbs a label (one of: a synonym, a typo, reordered words, a
    /// dropped word, another spelling style).
    pub label_noise: f64,
    /// Probability that B moves a class up to its grandparent.
    pub structure_noise: f64,
    /// Probability that B drops a class of A.
    pub drop: f64,
    /// Extra classes of B, as a fraction of the classes of A.
    pub extra: f64,
    /// Probability that two siblings of A are disjoint (B keeps 80% of the disjointness
    /// axioms whose classes it kept).
    pub disjointness: f64,
}

impl Default for PairOptions {
    fn default() -> Self {
        PairOptions {
            classes: 60,
            properties: 8,
            synonyms: 0.3,
            label_noise: 0.3,
            structure_noise: 0.1,
            drop: 0.1,
            extra: 0.1,
            disjointness: 0.3,
        }
    }
}

impl PairOptions {
    /// The defaults: 60 classes, 8 properties, 30% synonyms, 30% perturbed labels, 10% moved
    /// classes, 10% dropped and 10% extra classes, 30% disjoint siblings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the number of classes of A.
    pub fn with_classes(mut self, classes: usize) -> Self {
        self.classes = classes;
        self
    }

    /// Sets the number of properties of A.
    pub fn with_properties(mut self, properties: usize) -> Self {
        self.properties = properties;
        self
    }

    /// Sets the probability of perturbing a label.
    pub fn with_label_noise(mut self, p: f64) -> Self {
        self.label_noise = p;
        self
    }

    /// Sets the probability of moving a class.
    pub fn with_structure_noise(mut self, p: f64) -> Self {
        self.structure_noise = p;
        self
    }

    /// Sets the probability of listing a synonym.
    pub fn with_synonyms(mut self, p: f64) -> Self {
        self.synonyms = p;
        self
    }

    /// Sets the probability of dropping a class and the fraction of extra classes.
    pub fn with_drop(mut self, drop: f64, extra: f64) -> Self {
        self.drop = drop;
        self.extra = extra;
        self
    }

    /// Sets the probability of disjoint siblings.
    pub fn with_disjointness(mut self, p: f64) -> Self {
        self.disjointness = p;
        self
    }

    fn check(&self) -> Result<()> {
        for (name, p) in [
            ("synonyms", self.synonyms),
            ("label_noise", self.label_noise),
            ("structure_noise", self.structure_noise),
            ("drop", self.drop),
            ("extra", self.extra),
            ("disjointness", self.disjointness),
        ] {
            if !(0.0..=1.0).contains(&p) {
                return Err(Error::InvalidArgument(format!(
                    "{name} must be a probability in [0, 1], not {p}"
                )));
            }
        }
        if self.classes == 0 || self.classes > 100_000 || self.properties > 100_000 {
            return Err(Error::InvalidArgument(
                "classes must be in 1..=100000 and properties at most 100000".into(),
            ));
        }
        Ok(())
    }
}

/// Two generated ontologies and the reference alignment between them.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SyntheticPair {
    /// Ontology A (namespace [`NAMESPACE_A`]).
    pub a: Snapshot,
    /// Ontology B (namespace [`NAMESPACE_B`]), a perturbed copy of A.
    pub b: Snapshot,
    /// Equivalences from every class and property of A that B kept to its copy, sorted
    /// (confidence 1, matcher `"reference"`).
    pub reference: Vec<Correspondence>,
}

const CONSONANTS: &[u8] = b"bdfgklmnprstvz";
const VOWELS: &[u8] = b"aeiou";

fn word(rng: &mut Rng) -> String {
    let syllables = 2 + rng.below(2) as usize;
    let mut w = String::new();
    for _ in 0..syllables {
        w.push(CONSONANTS[rng.below(CONSONANTS.len() as u64) as usize] as char);
        w.push(VOWELS[rng.below(VOWELS.len() as u64) as usize] as char);
    }
    w
}

/// A vocabulary of distinct pseudo-words, each with a distinct synonym.
struct Vocabulary {
    words: Vec<String>,
    synonym: BTreeMap<String, String>,
}

impl Vocabulary {
    fn new(rng: &mut Rng, n: usize) -> Self {
        let mut seen = BTreeSet::new();
        let mut fresh = |rng: &mut Rng| loop {
            let w = word(rng);
            if seen.insert(w.clone()) {
                return w;
            }
        };
        let words: Vec<String> = (0..n).map(|_| fresh(rng)).collect();
        let synonym = words.iter().map(|w| (w.clone(), fresh(rng))).collect();
        Vocabulary { words, synonym }
    }

    fn pick(&self, rng: &mut Rng) -> &str {
        &self.words[rng.below(self.words.len() as u64) as usize]
    }
}

fn capitalized(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|t| {
            let mut c = t.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A typo in the longest word: a substitution, deletion, insertion or transposition.
fn typo(rng: &mut Rng, tokens: &mut [String]) {
    let Some(i) = (0..tokens.len()).max_by_key(|&i| (tokens[i].len(), usize::MAX - i)) else {
        return;
    };
    let mut chars: Vec<char> = tokens[i].chars().collect();
    if chars.len() < 3 {
        chars.push('x');
    }
    let at = 1 + rng.below(chars.len() as u64 - 1) as usize;
    let letter = (b'a' + rng.below(26) as u8) as char;
    match rng.below(4) {
        0 => chars[at] = if chars[at] == letter { 'q' } else { letter },
        1 => {
            chars.remove(at);
        }
        2 => chars.insert(at, letter),
        _ => chars.swap(at - 1, at),
    }
    tokens[i] = chars.into_iter().collect();
}

/// The perturbed label of a class of B, from the tokens of its label in A.
fn perturb(rng: &mut Rng, vocab: &Vocabulary, tokens: &[String]) -> String {
    let mut t = tokens.to_vec();
    match rng.below(5) {
        0 => {
            let i = rng.below(t.len() as u64) as usize;
            match vocab.synonym.get(&t[i]) {
                Some(s) => t[i] = s.clone(),
                None => typo(rng, &mut t),
            }
        }
        1 => typo(rng, &mut t),
        2 if t.len() > 1 => t.reverse(),
        3 if t.len() > 1 => {
            t.remove(rng.below(t.len() as u64) as usize);
        }
        2 | 3 => typo(rng, &mut t),
        _ => {
            return match rng.below(3) {
                0 => t.join("_"),
                1 => capitalized(&t).replace(' ', ""),
                _ => t.join(" ").to_uppercase(),
            };
        }
    }
    capitalized(&t)
}

struct Builder {
    g: Graph,
}

impl Builder {
    fn new() -> Self {
        Builder {
            g: Graph::new_multi(true),
        }
    }

    fn node(&mut self, id: &str) -> Result<()> {
        if !self.g.has_node(id) {
            self.g.add_node(id)?;
        }
        Ok(())
    }

    fn triple(&mut self, s: &str, p: &str, o: &str) -> Result<()> {
        cancel::poll_by(16);
        self.node(s)?;
        self.node(o)?;
        if self
            .g
            .parallel_edges_between(s, o)?
            .iter()
            .any(|e| &*e.key == p)
        {
            return Ok(());
        }
        self.g
            .add_parallel_edge(s, o, Some(p), 1, std::iter::empty::<(&str, Value)>())?;
        Ok(())
    }

    fn literal(&mut self, s: &str, p: &str, text: &str) -> Result<()> {
        let lit = Term::Literal(Literal::string(text)).to_node_id();
        self.triple(s, p, &lit)
    }
}

struct Class {
    tokens: Vec<String>,
    parent: Option<usize>,
    synonym: Option<Vec<String>>,
}

/// Generates two ontologies and their reference alignment, for evaluating matchers.
///
/// Ontology A is a random taxonomy of named classes with pseudo-word labels (`"Feta Kamido"`
/// under `"Kamido"`, as head words repeat down real taxonomies), synonyms (`skos:altLabel`),
/// disjoint siblings and object properties with domains and ranges. Ontology B is a perturbed
/// copy in another namespace with shuffled opaque IRIs: some classes are dropped and others
/// added, some labels perturbed (a synonym, a typo, reordered or dropped words, another
/// spelling style), some `rdfs:label`s written as `skos:prefLabel`, and some subclass links
/// moved up one level. The reference alignment maps every class and property of A that B
/// kept to its copy. The same seed and options give the same pair on every platform.
///
/// `InvalidArgument` for probabilities outside `[0, 1]` or sizes out of range.
pub fn generate_pair(seed: u64, options: &PairOptions) -> Result<SyntheticPair> {
    options.check()?;
    let mut rng = Rng::new(seed);
    let n = options.classes;
    let vocab = Vocabulary::new(&mut rng, (n / 2).max(8) + options.properties);
    // The taxonomy of A: every class after the first few picks an earlier parent; a child often
    // reuses its parent's head word ("Feta Kamido" under "Kamido").
    let roots = (n / 20).clamp(1, 5);
    let mut classes: Vec<Class> = Vec::with_capacity(n);
    let mut labels: BTreeSet<Vec<String>> = BTreeSet::new();
    for i in 0..n {
        let parent = (i >= roots).then(|| rng.below(i as u64) as usize);
        let tokens = loop {
            cancel::poll();
            let mut t = match parent {
                Some(p) if rng.unit() < 0.6 => {
                    let head = classes[p].tokens.last().expect("labels have words").clone();
                    vec![vocab.pick(&mut rng).to_string(), head]
                }
                _ => (0..1 + rng.below(2))
                    .map(|_| vocab.pick(&mut rng).to_string())
                    .collect(),
            };
            t.dedup();
            if labels.insert(t.clone()) {
                break t;
            }
        };
        let synonym = (rng.unit() < options.synonyms).then(|| {
            let mut s = tokens.clone();
            let k = rng.below(s.len() as u64) as usize;
            s[k] = vocab.synonym[&s[k]].clone();
            s
        });
        classes.push(Class {
            tokens,
            parent,
            synonym,
        });
    }
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, c) in classes.iter().enumerate() {
        if let Some(p) = c.parent {
            children.entry(p).or_default().push(i);
        }
    }
    let mut disjoint: Vec<(usize, usize)> = Vec::new();
    for kids in children.values() {
        for (x, &a) in kids.iter().enumerate() {
            for &b in &kids[x + 1..] {
                cancel::poll();
                if rng.unit() < options.disjointness {
                    disjoint.push((a, b));
                }
            }
        }
    }
    let mut used_words: BTreeSet<String> = BTreeSet::new();
    let props: Vec<(Vec<String>, usize, usize)> = (0..options.properties)
        .map(|_| {
            // Distinct labels: "has" and a word no other property uses (when there are enough).
            let mut w = vocab.pick(&mut rng).to_string();
            for _ in 0..64 {
                if used_words.insert(w.clone()) {
                    break;
                }
                w = vocab.pick(&mut rng).to_string();
            }
            let tokens = vec!["has".to_string(), w];
            let domain = rng.below(n as u64) as usize;
            let range = rng.below(n as u64) as usize;
            (tokens, domain, range)
        })
        .collect();

    // Ontology A.
    let iri_a = |i: usize| format!("{NAMESPACE_A}A{i:04}");
    let prop_a = |i: usize| format!("{NAMESPACE_A}a{i:03}");
    let owl_class = format!("{OWL}Class");
    let owl_prop = format!("{OWL}ObjectProperty");
    let disjoint_with = format!("{OWL}disjointWith");
    let alt_label = format!("{SKOS}altLabel");
    let pref_label = format!("{SKOS}prefLabel");
    let mut a = Builder::new();
    for (i, c) in classes.iter().enumerate() {
        let id = iri_a(i);
        a.triple(&id, RDF_TYPE, &owl_class)?;
        a.literal(&id, RDFS_LABEL, &capitalized(&c.tokens))?;
        if let Some(s) = &c.synonym {
            a.literal(&id, &alt_label, &capitalized(s))?;
        }
        if let Some(p) = c.parent {
            a.triple(&id, RDFS_SUBCLASS_OF, &iri_a(p))?;
        }
    }
    for &(x, y) in &disjoint {
        a.triple(&iri_a(x), &disjoint_with, &iri_a(y))?;
    }
    for (i, (tokens, d, r)) in props.iter().enumerate() {
        let id = prop_a(i);
        a.triple(&id, RDF_TYPE, &owl_prop)?;
        a.literal(&id, RDFS_LABEL, &tokens.join(" "))?;
        a.triple(&id, RDFS_DOMAIN, &iri_a(*d))?;
        a.triple(&id, RDFS_RANGE, &iri_a(*r))?;
    }

    // Ontology B: which classes it keeps, their new opaque IRIs, their parents.
    let kept: Vec<bool> = (0..n).map(|_| rng.unit() >= options.drop).collect();
    let extra = (options.extra * n as f64).round() as usize;
    let mut ids: Vec<usize> = (0..n + extra).collect();
    rng.shuffle(&mut ids);
    let iri_b = |i: usize| format!("{NAMESPACE_B}B{:04}", ids[i]);
    // The nearest kept ancestor of a class (B's parent), perhaps one level further up.
    let kept_ancestor = |mut p: Option<usize>| {
        while let Some(x) = p {
            if kept[x] {
                return Some(x);
            }
            p = classes[x].parent;
        }
        None
    };
    let mut b = Builder::new();
    let mut reference = Vec::new();
    for (i, c) in classes.iter().enumerate() {
        if !kept[i] {
            continue;
        }
        let id = iri_b(i);
        b.triple(&id, RDF_TYPE, &owl_class)?;
        let label = if rng.unit() < options.label_noise {
            perturb(&mut rng, &vocab, &c.tokens)
        } else {
            capitalized(&c.tokens)
        };
        let property = if rng.unit() < 0.5 {
            RDFS_LABEL
        } else {
            &pref_label
        };
        b.literal(&id, property, &label)?;
        let mut parent = kept_ancestor(c.parent);
        if rng.unit() < options.structure_noise {
            parent = parent
                .and_then(|p| kept_ancestor(classes[p].parent))
                .or(parent);
        }
        if let Some(p) = parent {
            b.triple(&id, RDFS_SUBCLASS_OF, &iri_b(p))?;
        }
        reference.push(Correspondence::new(
            iri_a(i),
            id,
            Relation::Equivalent,
            EntityKind::Class,
            1.0,
            "reference",
        ));
    }
    let kept_classes: Vec<usize> = (0..n).filter(|&x| kept[x]).collect();
    for k in 0..extra {
        let i = n + k;
        let id = iri_b(i);
        b.triple(&id, RDF_TYPE, &owl_class)?;
        // Distractors with labels A does not use.
        let tokens = loop {
            cancel::poll();
            let t: Vec<String> = (0..1 + rng.below(2))
                .map(|_| vocab.pick(&mut rng).to_string())
                .collect();
            if labels.insert(t.clone()) {
                break t;
            }
        };
        b.literal(&id, RDFS_LABEL, &capitalized(&tokens))?;
        if !kept_classes.is_empty() {
            let p = kept_classes[rng.below(kept_classes.len() as u64) as usize];
            b.triple(&id, RDFS_SUBCLASS_OF, &iri_b(p))?;
        }
    }
    for &(x, y) in &disjoint {
        if kept[x] && kept[y] && rng.unit() < 0.8 {
            b.triple(&iri_b(x), &disjoint_with, &iri_b(y))?;
        }
    }
    let mut prop_ids: Vec<usize> = (0..props.len()).collect();
    rng.shuffle(&mut prop_ids);
    for (i, (tokens, d, r)) in props.iter().enumerate() {
        if rng.unit() < options.drop {
            continue;
        }
        let id = format!("{NAMESPACE_B}b{:03}", prop_ids[i]);
        b.triple(&id, RDF_TYPE, &owl_prop)?;
        let label = if rng.unit() < options.label_noise {
            perturb(&mut rng, &vocab, tokens)
        } else {
            tokens.join(" ")
        };
        b.literal(&id, RDFS_LABEL, &label)?;
        for (pred, c) in [(RDFS_DOMAIN, *d), (RDFS_RANGE, *r)] {
            if let Some(k) = kept_ancestor(Some(c)) {
                b.triple(&id, pred, &iri_b(k))?;
            }
        }
        reference.push(Correspondence::new(
            prop_a(i),
            id,
            Relation::Equivalent,
            EntityKind::Property,
            1.0,
            "reference",
        ));
    }
    reference.sort_by(|x, y| x.key().cmp(&y.key()));
    Ok(SyntheticPair {
        a: a.g.commit("ontology A"),
        b: b.g.commit("ontology B"),
        reference,
    })
}
