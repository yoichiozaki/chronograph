//! The ontology toolkit on generated ontologies (`cargo run --release -p chronograph-core
//! --example ontology_bench [--quick]`).
//!
//! * **Reasoning.** A random ontology: a taxonomy of named classes (each under a random earlier
//!   class), a disjointness axiom for every tenth class, object properties with domains and
//!   ranges, and individuals with one type and one link each. Both profiles are built three
//!   times (median). For batches of 1 to 1,000 random edits (insertions of type assertions and
//!   subclass links, or deletions of asserted ones; at most an eighth of the triples), each on 5
//!   sibling branches of the base version (3 with `--quick`), it times `Reasoner::at` from the
//!   base reasoner (dynamic policy) and a fresh `Reasoner::build_with` on the same target, and
//!   checks outside the timed sections that both give the same triples, unsatisfiable classes and
//!   inconsistencies. Medians over the scenarios; the ratio is fresh time divided by update time;
//!   `changed` is the number of entailed triples gained or lost; `work` counts the update's work
//!   units (with the rebuild, if it fell back to one).
//! * **Alignment.** `generate_pair` pairs of 60 classes for the seeds 100–119 (100–104 with
//!   `--quick`; the matchers were tuned on seeds 0–4) at label noise 0, 0.2, 0.4 and 0.6, aligned
//!   with and without the structural matchers: mean precision, recall and F1 against the
//!   reference alignment, and the median time of `align`. Then single pairs of 250 and 1,000
//!   classes (label noise 0.3) for the time.
//! * **Repair.** The same 60-class pairs at label noise 0.4: the alignment found plus three
//!   wrong correspondences between random classes (confidence 0.6–0.9), repaired greedily and
//!   exactly. Conflicts, removals, confidence loss, precision after repair and median times; it
//!   checks that the exact repair never loses more confidence than the greedy one and that no
//!   class the two ontologies leave satisfiable is unsatisfiable after either repair.
//!   `--repairs` runs only this part and prints every pair's removals, right or wrong by the
//!   reference.

use std::time::{Duration, Instant};

use chronograph_core::datalog::DatalogOptions;
use chronograph_core::ontology::{
    AlignOptions, Correspondence, EntityKind, IntegrateOptions, PairOptions, Profile, Reasoner,
    Relation, RepairMethod, RepairOptions, align, evaluate, generate_pair, integrate, repair,
};
use chronograph_core::{Graph, Snapshot, UpdateMode, UpdatePolicy, Value};

/// SplitMix64: deterministic and identical on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const EX: &str = "http://example.org/onto/";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SUBCLASS: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const DOMAIN: &str = "http://www.w3.org/2000/01/rdf-schema#domain";
const RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
const OWL_CLASS: &str = "http://www.w3.org/2002/07/owl#Class";
const OBJECT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#ObjectProperty";
const DISJOINT: &str = "http://www.w3.org/2002/07/owl#disjointWith";

fn class(i: usize) -> String {
    format!("{EX}C{i:05}")
}

fn individual(i: usize) -> String {
    format!("{EX}i{i:06}")
}

fn property(i: usize) -> String {
    format!("{EX}p{i:04}")
}

/// Adds a triple; false if it was there.
fn add(g: &mut Graph, s: &str, p: &str, o: &str) -> bool {
    for n in [s, o] {
        if !g.has_node(n) {
            g.add_node(n).unwrap();
        }
    }
    g.add_parallel_edge(s, o, Some(p), 1, std::iter::empty::<(&str, Value)>())
        .is_ok()
}

struct Sizes {
    classes: usize,
    properties: usize,
    individuals: usize,
}

fn ontology(sizes: &Sizes, seed: u64) -> Snapshot {
    let mut rng = Rng(seed);
    let mut g = Graph::new_multi(true);
    for c in 0..sizes.classes {
        add(&mut g, &class(c), RDF_TYPE, OWL_CLASS);
        if c > 0 {
            add(&mut g, &class(c), SUBCLASS, &class(rng.below(c)));
        }
        if c > 1 && c % 10 == 0 {
            add(&mut g, &class(c), DISJOINT, &class(rng.below(c)));
        }
    }
    for p in 0..sizes.properties {
        add(&mut g, &property(p), RDF_TYPE, OBJECT_PROPERTY);
        add(
            &mut g,
            &property(p),
            DOMAIN,
            &class(rng.below(sizes.classes)),
        );
        add(
            &mut g,
            &property(p),
            RANGE,
            &class(rng.below(sizes.classes)),
        );
    }
    for i in 0..sizes.individuals {
        add(
            &mut g,
            &individual(i),
            RDF_TYPE,
            &class(rng.below(sizes.classes)),
        );
        let p = property(rng.below(sizes.properties));
        add(
            &mut g,
            &individual(i),
            &p,
            &individual(rng.below(sizes.individuals)),
        );
    }
    g.commit("base")
}

/// A batch of `size` random insertions (type assertions and forward subclass links, half each)
/// or deletions of asserted type assertions and subclass links.
fn batch(base: &Snapshot, sizes: &Sizes, insert: bool, size: usize, rng: &mut Rng) -> Snapshot {
    let mut g = base.branch();
    let mut done = 0;
    if insert {
        while done < size {
            let ok = if done % 2 == 0 {
                let i = individual(rng.below(sizes.individuals));
                add(&mut g, &i, RDF_TYPE, &class(rng.below(sizes.classes)))
            } else {
                let child = 1 + rng.below(sizes.classes - 1);
                add(&mut g, &class(child), SUBCLASS, &class(rng.below(child)))
            };
            done += usize::from(ok);
        }
    } else {
        let candidates: Vec<_> = base
            .parallel_edges()
            .unwrap()
            .into_iter()
            .filter(|e| {
                (&*e.key == RDF_TYPE && e.u.starts_with(&format!("{EX}i"))) || &*e.key == SUBCLASS
            })
            .collect();
        while done < size {
            let e = &candidates[rng.below(candidates.len())];
            done += usize::from(g.remove_parallel_edge(&e.u, &e.v, &e.key).is_ok());
        }
    }
    g.commit("batch")
}

/// The size of the symmetric difference of two sorted lists.
fn changed<T: Ord>(a: &[T], b: &[T]) -> u64 {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => (i, n) = (i + 1, n + 1),
            std::cmp::Ordering::Greater => (j, n) = (j + 1, n + 1),
            std::cmp::Ordering::Equal => (i, j) = (i + 1, j + 1),
        }
    }
    n + (a.len() - i + b.len() - j) as u64
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn median_u64(mut xs: Vec<u64>) -> u64 {
    xs.sort_unstable();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn reasoning(sizes: &Sizes, scenarios: usize) {
    let base = ontology(sizes, 7);
    let triples = base.parallel_edges().unwrap().len();
    println!(
        "## Reasoning: {} classes, {} properties, {} individuals, {} asserted triples",
        sizes.classes, sizes.properties, sizes.individuals, triples
    );
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
        let mut builds = Vec::new();
        let mut index = None;
        for _ in 0..3 {
            let t = Instant::now();
            let r = Reasoner::build_with(&base, profile, options).unwrap();
            builds.push(t.elapsed());
            index = Some(r);
        }
        let r = index.unwrap();
        let base_triples = r.triples();
        let t = Instant::now();
        let materialized = r.materialize("closure").unwrap();
        let materialize = t.elapsed();
        println!(
            "\n### {}: build {:.1} ms (median of 3), {} facts, {} triples ({} inferred), {} \
             unsatisfiable classes, {} inconsistencies, {} work units; materialize {:.1} ms \
             ({} parallel edges)",
            profile.as_str(),
            ms(median(builds)),
            r.fact_count(),
            r.triples().len(),
            r.inferred().len(),
            r.unsatisfiable_classes().len(),
            r.inconsistencies().len(),
            r.stats().work,
            ms(materialize),
            materialized.parallel_edges().unwrap().len(),
        );
        println!(
            "\n| Batch | Fresh ms | Update ms | Ratio | Incremental | Changed | Work |\n\
             |---|---:|---:|---:|---:|---:|---:|"
        );
        let mut rng = Rng(42);
        for insert in [true, false] {
            for size in [1, 10, 100, 1_000] {
                if size > triples / 8 {
                    continue;
                }
                let (mut fresh, mut update) = (Vec::new(), Vec::new());
                let (mut changes, mut work) = (Vec::new(), Vec::new());
                let mut incremental = 0;
                for _ in 0..scenarios {
                    let target = batch(&base, sizes, insert, size, &mut rng);
                    let t = Instant::now();
                    let moved = r.at(&target).unwrap();
                    update.push(t.elapsed());
                    let t = Instant::now();
                    let built = Reasoner::build_with(&target, profile, options).unwrap();
                    fresh.push(t.elapsed());
                    assert_eq!(moved.triples(), built.triples());
                    assert_eq!(moved.unsatisfiable_classes(), built.unsatisfiable_classes());
                    assert_eq!(moved.inconsistencies(), built.inconsistencies());
                    incremental += usize::from(moved.mode() == UpdateMode::Incremental);
                    changes.push(changed(&base_triples, &moved.triples()));
                    work.push(moved.stats().work);
                }
                let (f, u) = (median(fresh), median(update));
                println!(
                    "| {} {size} | {:.1} | {:.3} | {:.1}× | {incremental}/{scenarios} | {} | {} |",
                    if insert { "insert" } else { "delete" },
                    ms(f),
                    ms(u),
                    f.as_secs_f64() / u.as_secs_f64(),
                    median_u64(changes),
                    median_u64(work),
                );
            }
        }
    }
}

struct Quality {
    precision: f64,
    recall: f64,
    f1: f64,
    found: usize,
    time: Duration,
}

fn quality(seeds: &[u64], options: &PairOptions, structural: bool) -> Quality {
    let (mut p, mut r, mut f, mut found) = (0.0, 0.0, 0.0, 0);
    let mut times = Vec::new();
    for &seed in seeds {
        let pair = generate_pair(seed, options).unwrap();
        let t = Instant::now();
        let alignment = align(
            &pair.a,
            &pair.b,
            &AlignOptions::new().with_structural(structural),
        )
        .unwrap();
        times.push(t.elapsed());
        let e = evaluate(&alignment, &pair.reference);
        p += e.precision;
        r += e.recall;
        f += e.f1;
        found += alignment.len();
    }
    let n = seeds.len() as f64;
    Quality {
        precision: p / n,
        recall: r / n,
        f1: f / n,
        found: found / seeds.len(),
        time: median(times),
    }
}

fn alignment(seeds: &[u64]) {
    println!(
        "\n## Alignment: 60-class pairs, seeds {}–{}, means\n\n\
         | Label noise | Matchers | Precision | Recall | F1 | Found | Reference | ms |\n\
         |---:|---|---:|---:|---:|---:|---:|---:|",
        seeds[0],
        seeds[seeds.len() - 1]
    );
    for noise in [0.0, 0.2, 0.4, 0.6] {
        let options = PairOptions::new().with_label_noise(noise);
        let reference: usize = seeds
            .iter()
            .map(|&s| generate_pair(s, &options).unwrap().reference.len())
            .sum::<usize>()
            / seeds.len();
        for structural in [false, true] {
            let q = quality(seeds, &options, structural);
            println!(
                "| {noise:.1} | {} | {:.3} | {:.3} | {:.3} | {} | {reference} | {:.2} |",
                if structural {
                    "lexical + structural"
                } else {
                    "lexical"
                },
                q.precision,
                q.recall,
                q.f1,
                q.found,
                ms(q.time),
            );
        }
    }
    println!(
        "\n| Classes | Classes (a + b) | Precision | Recall | F1 | align ms |\n|---:|---:|---:|---:|---:|---:|"
    );
    for classes in [250, 1000] {
        let options = PairOptions::new()
            .with_classes(classes)
            .with_properties(classes / 8);
        let pair = generate_pair(100, &options).unwrap();
        let t = Instant::now();
        let found = align(&pair.a, &pair.b, &AlignOptions::new()).unwrap();
        let time = t.elapsed();
        let e = evaluate(&found, &pair.reference);
        println!(
            "| {classes} | {} | {:.3} | {:.3} | {:.3} | {:.1} |",
            named_classes(&pair.a).len() + named_classes(&pair.b).len(),
            e.precision,
            e.recall,
            e.f1,
            ms(time)
        );
    }
}

/// The subjects of `rdf:type owl:Class`, sorted.
fn named_classes(s: &Snapshot) -> Vec<String> {
    let mut out: Vec<String> = s
        .parallel_edges()
        .unwrap()
        .into_iter()
        .filter(|e| &*e.key == RDF_TYPE && &*e.v == OWL_CLASS)
        .map(|e| e.u.to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Three wrong correspondences between random classes of the pair, none in the reference or
/// in `found`.
fn wrong(
    found: &[Correspondence],
    reference: &[Correspondence],
    a: &Snapshot,
    b: &Snapshot,
    rng: &mut Rng,
) -> Vec<Correspondence> {
    let (ca, cb) = (named_classes(a), named_classes(b));
    let mut out: Vec<Correspondence> = Vec::new();
    while out.len() < 3 {
        let (s, t) = (&ca[rng.below(ca.len())], &cb[rng.below(cb.len())]);
        let taken = |c: &Correspondence| &c.source == s || &c.target == t;
        let known = |c: &Correspondence| &c.source == s && &c.target == t;
        if reference.iter().any(known) || found.iter().any(taken) || out.iter().any(taken) {
            continue;
        }
        let confidence = 0.6 + 0.3 * rng.unit();
        out.push(Correspondence::new(
            s.as_str(),
            t.as_str(),
            Relation::Equivalent,
            EntityKind::Class,
            confidence,
            "noise",
        ));
    }
    out
}

/// How a repair's removals split: (right, wrong) by the reference, and the matchers of the
/// wrong ones.
fn removals(
    removed: &[Correspondence],
    reference: &[Correspondence],
) -> (usize, usize, Vec<String>) {
    let right = |c: &Correspondence| {
        reference
            .iter()
            .any(|r| r.source == c.source && r.target == c.target)
    };
    let wrong: Vec<String> = removed
        .iter()
        .filter(|c| !right(c))
        .map(|c| format!("{} {:.3}", c.matcher, c.confidence))
        .collect();
    (removed.len() - wrong.len(), wrong.len(), wrong)
}

fn repairs(seeds: &[u64], details: bool) {
    let options = PairOptions::new().with_label_noise(0.4);
    let mut rng = Rng(9);
    let (mut conflicts, mut removed_greedy, mut removed_exact) =
        (Vec::new(), Vec::new(), Vec::new());
    let (mut loss_greedy, mut loss_exact) = (0u64, 0u64);
    let (mut lighter, mut optimal) = (0, 0);
    let (mut t_greedy, mut t_exact) = (Vec::new(), Vec::new());
    let (mut p_before, mut p_after, mut f_before, mut f_after) = (0.0, 0.0, 0.0, 0.0);
    let mut unsatisfiable = 0;
    for &seed in seeds {
        let pair = generate_pair(seed, &options).unwrap();
        let mut found = align(&pair.a, &pair.b, &AlignOptions::new()).unwrap();
        found.extend(wrong(&found, &pair.reference, &pair.a, &pair.b, &mut rng));
        let t = Instant::now();
        let greedy = repair(
            &pair.a,
            &pair.b,
            &found,
            &RepairOptions::new().with_method(RepairMethod::Greedy),
        )
        .unwrap();
        t_greedy.push(t.elapsed());
        let t = Instant::now();
        let exact = repair(
            &pair.a,
            &pair.b,
            &found,
            &RepairOptions::new().with_method(RepairMethod::Exact),
        )
        .unwrap();
        t_exact.push(t.elapsed());
        assert!(exact.loss <= greedy.loss, "seed {seed}");
        assert!(exact.optimal);
        for kept in [greedy.kept_correspondences(), exact.kept_correspondences()] {
            let check = integrate(
                &pair.a,
                &pair.b,
                &kept,
                &IntegrateOptions::new().with_repair(false),
            )
            .unwrap();
            assert!(
                check
                    .report
                    .unsatisfiable
                    .iter()
                    .all(|c| exact.preexisting.contains(c)),
                "seed {seed}: {:?}",
                check.report.unsatisfiable
            );
        }
        conflicts.push(exact.conflicts.len() as u64);
        unsatisfiable += exact.unsatisfiable.len();
        removed_greedy.push(greedy.removed.len() as u64);
        removed_exact.push(exact.removed.len() as u64);
        loss_greedy += greedy.loss;
        loss_exact += exact.loss;
        lighter += usize::from(exact.loss < greedy.loss);
        optimal += usize::from(greedy.loss == exact.loss);
        if details {
            let g = removals(&greedy.removed_correspondences(), &pair.reference);
            let e = removals(&exact.removed_correspondences(), &pair.reference);
            println!(
                "seed {seed}: {} unsatisfiable, {} conflicts; greedy removes {} right + {} wrong \
                 ({:?}, loss {:.3}); exact removes {} right + {} wrong ({:?}, loss {:.3})",
                exact.unsatisfiable.len(),
                exact.conflicts.len(),
                g.0,
                g.1,
                g.2,
                greedy.loss as f64 / 1e6,
                e.0,
                e.1,
                e.2,
                exact.loss as f64 / 1e6,
            );
        }
        let before = evaluate(&found, &pair.reference);
        let after = evaluate(&exact.kept_correspondences(), &pair.reference);
        p_before += before.precision;
        p_after += after.precision;
        f_before += before.f1;
        f_after += after.f1;
    }
    let n = seeds.len() as f64;
    let total = |xs: &[u64]| xs.iter().sum::<u64>();
    println!(
        "\n## Repair: 60-class pairs at label noise 0.4, seeds {}–{}, alignment found + 3 wrong \
         correspondences\n",
        seeds[0],
        seeds[seeds.len() - 1]
    );
    println!(
        "- unsatisfiable classes before repair: {unsatisfiable} in total; conflicts (exact): {} in \
         total, median {}",
        total(&conflicts),
        median_u64(conflicts.clone())
    );
    println!(
        "- removed: greedy {} (loss {:.3}), exact {} (loss {:.3}); exact lighter on {lighter} of \
         {} pairs, equal on {optimal}",
        total(&removed_greedy),
        loss_greedy as f64 / 1e6,
        total(&removed_exact),
        loss_exact as f64 / 1e6,
        seeds.len()
    );
    println!(
        "- precision {:.3} → {:.3}, F1 {:.3} → {:.3} (mean, exact repair)",
        p_before / n,
        p_after / n,
        f_before / n,
        f_after / n
    );
    println!(
        "- median time: greedy {:.1} ms, exact {:.1} ms",
        ms(median(t_greedy)),
        ms(median(t_exact))
    );
}

fn main() {
    let quick = std::env::args().any(|a| a == "--quick");
    let only_repairs = std::env::args().any(|a| a == "--repairs");
    let (sizes, scenarios, seeds): (Sizes, usize, Vec<u64>) = if quick {
        (
            Sizes {
                classes: 300,
                properties: 30,
                individuals: 1_000,
            },
            3,
            (100..105).collect(),
        )
    } else {
        (
            Sizes {
                classes: 2_000,
                properties: 200,
                individuals: 10_000,
            },
            5,
            (100..120).collect(),
        )
    };
    if only_repairs {
        repairs(&seeds, true);
        return;
    }
    reasoning(&sizes, scenarios);
    alignment(&seeds);
    repairs(&seeds, false);
}
