//! What a merge starts from where triples have annotations ([`crate::rdf::annotations`]).
//!
//! What a version says about a triple is one thing here, a statement: whether the triple is asserted,
//! and its annotations. The value of its parallel edge, and the triples of its reifiers, follow from
//! that. So they do in the base of a merge. If there are several best common ancestors, the value of the
//! parallel edge there can be one that none of them has: one version adds an annotation to a triple
//! that another one asserts. Both sides of crossed merges have it, each from a merge of its own.
//!
//! The rule is the one for every element ([`super`]):
//!
//! * Of two versions, only one has a commit of its own that has changed the statement. Then what the
//!   other one says is the base.
//! * Both have one. Then the base is what a merge of their best common ancestors says
//!   ([`annotations::merged`]). But if only one has changed a part of the statement, which is one
//!   annotation or whether the triple is asserted, the base has this part from the other one.
//! * As long as the parallel edge says everything on both sides, the statement has no parts. It is the
//!   element that the edge is.
//!
//! To find what the ancestors say together takes the same for every two of them, and so on
//! ([`ByElement::start`]). It ends where the commits tell everything, and where one of two versions has
//! begun at a merge of the versions that both start from, as branches that merge each other do: what
//! this merge says is the base. So the work does not grow with the number of rounds.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::{
    ByElement, EdgeAttrs, Kind, MAX_PAIRS, Net, OURS, RELATED, Split, THEIRS, encoded, numbers,
};
use crate::attrs::Value;
use crate::cancel::{poll, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::annotations::{self, Base, Part, Place, Reader, Said, Sides, Statement, Step};
use crate::rdf::mapping::plain_record;
use crate::symbols::{Handle, NamesView, SymbolTable};
use crate::version::{ParallelKey, VersionMeta, is_descendant};

/// Commits, to find those among them that concern a statement.
#[derive(Default)]
pub(super) struct Trail<'a> {
    commits: Vec<&'a VersionMeta>,
    /// Those that have changed a parallel edge, by their positions.
    edges: HashMap<ParallelKey, Vec<usize>>,
    /// Those that have changed a parallel edge from a reifier to a triple term, by the latter, with the
    /// reifier.
    reifiers: HashMap<Handle, Vec<(usize, Handle)>>,
    /// How many commits have been read of the list that this is about.
    read: usize,
}

impl<'a> Trail<'a> {
    fn add(&mut self, commit: &'a VersionMeta, names: &NamesView) {
        let (changes, i) = (commit.delta.edge_attrs(), self.commits.len());
        poll_by(1 + changes.len());
        for c in changes {
            if annotations::is_reification(names.get(c.u), names.get(c.v), &c.key) {
                self.reifiers.entry(c.v).or_default().push((i, c.u));
            } else {
                let edge = ((c.u, c.v), c.key.clone());
                self.edges.entry(edge).or_default().push(i);
            }
        }
        self.commits.push(commit);
    }

    /// The commits from position `from` on that concern a statement, in their order, with the reifiers of
    /// the triple that they bring or take.
    fn about(&self, search: &Search<'_>, from: usize) -> Vec<(&'a VersionMeta, Vec<Handle>)> {
        let mut found: BTreeMap<usize, Vec<Handle>> = BTreeMap::new();
        let edge = search.edge.as_ref().and_then(|edge| self.edges.get(edge));
        for &i in edge.into_iter().flatten().filter(|i| **i >= from) {
            found.entry(i).or_default();
        }
        let reifiers = self.reifiers.get(&search.term).into_iter().flatten();
        for &(i, r) in reifiers.filter(|(i, _)| *i >= from) {
            found.entry(i).or_default().push(r);
        }
        let found = found.into_iter();
        found.map(|(i, r)| (self.commits[i], r)).collect()
    }
}

/// The way from one version to another one along their parents: back from the first one to where they
/// meet, and on from there. Both trails have the newest commit first.
pub(super) struct Line<'a> {
    back: Trail<'a>,
    on: Trail<'a>,
}

impl<'a> Line<'a> {
    fn new(from: &'a VersionMeta, to: &'a VersionMeta, names: &NamesView) -> Self {
        let (mut x, mut y) = (from, to);
        let mut line = Line {
            back: Trail::default(),
            on: Trail::default(),
        };
        while !std::ptr::eq(x, y) {
            let (trail, newer) = if x.is_later_than(y) {
                (&mut line.back, &mut x)
            } else {
                (&mut line.on, &mut y)
            };
            trail.add(newer, names);
            *newer = newer.parent.as_deref().expect(RELATED);
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        }
        line
    }
}

/// Two versions whose commits are compared.
#[derive(Clone, Copy)]
enum Pair {
    /// The two sides of the merge.
    Sides,
    /// Two common versions, by their numbers: the newer one is the first side.
    Of((u64, u64)),
}

/// The search for what a merge starts from in one statement.
struct Search<'s> {
    statement: &'s Statement,
    /// The parallel edge that asserts it, if its ends have ever been nodes, and its triple term.
    edge: Option<ParallelKey>,
    term: Handle,
    /// What commits have done with it, by their numbers. `None`: something that is no statement.
    steps: HashMap<u64, Option<Step>>,
    /// What two versions start from, by their numbers ([`numbers`]), and how many have been compared.
    decided: HashMap<(u64, u64), Base>,
    compared: usize,
    /// The values of the parallel edge in common versions, and in what two of these started from. The
    /// nearest ones have the smallest numbers.
    seen: Vec<(usize, Option<Value>)>,
}

/// What the commits tell about what two versions start from in a statement.
enum Told<'s> {
    All(Said),
    /// Only these parts: they are what one of the two versions says.
    Parts(Vec<(Part<'s>, &'s Said)>),
}

impl<'s> Search<'s> {
    /// For a statement of which a version has the triple term.
    fn new(statement: &'s Statement, symbols: &SymbolTable) -> Self {
        let (u, v, key) = &statement.place;
        let ends = symbols.lookup(u).zip(symbols.lookup(v));
        let term = symbols.lookup(&statement.term);
        Search {
            statement,
            edge: ends.map(|ends| (ends, key.clone())),
            term: term.expect("a version has it"),
            steps: HashMap::new(),
            decided: HashMap::new(),
            compared: 0,
            seen: Vec::new(),
        }
    }

    /// Counts one more pair of versions that are compared.
    fn count(&mut self) -> Result<()> {
        if self.compared == MAX_PAIRS {
            let term = &self.statement.term;
            return Err(Error::LimitExceeded(format!(
                "what is said about {term} has changed on both sides again and again while they merged \
                 each other: more than {MAX_PAIRS} pairs of versions would have to be compared to find \
                 what they started from (say the same on both sides, and merge then)"
            )));
        }
        self.compared += 1;
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::STATEMENTS_COMPARED, 1);
        Ok(())
    }

    /// Takes down what a pair of versions starts from.
    fn decide(&mut self, pair: (u64, u64), base: Base, level: usize) {
        let (said, disputed) = &base;
        if !disputed {
            self.seen.push((2 * level, said.loaded().record));
        }
        self.decided.insert(pair, base);
    }

    /// What a commit has done with the statement, given the reifiers of the triple that it brings or takes.
    /// `None` if that is something else than statements.
    fn step(
        &mut self,
        commit: &VersionMeta,
        reifiers: &[Handle],
        names: &NamesView,
    ) -> Option<&Step> {
        let Search {
            statement,
            edge,
            steps,
            ..
        } = self;
        let step = steps.entry(commit.seq).or_insert_with(|| {
            let changes = commit.delta.edge_attrs();
            let record = edge.as_ref().and_then(|((u, v), key)| {
                let place = (*u, *v, &**key);
                let found = changes.binary_search_by(|c| (c.u, c.v, &*c.key).cmp(&place));
                let c = &changes[found.ok()?];
                Some([&c.before, &c.after])
            });
            let rows = reifiers.iter().map(|&r| {
                let first = changes.partition_point(|c| c.u < r);
                let own = changes[first..].iter().take_while(|c| c.u == r);
                let own = own.map(|c| {
                    let edge = [names.arc_ref(c.u), names.arc_ref(c.v), &c.key];
                    (edge, [&c.before, &c.after])
                });
                own.collect::<Vec<_>>()
            });
            statement.step(record, rows)
        });
        step.as_ref()
    }
}

impl<'a> Split<'a> {
    /// The commits that only `side` contains, as far as they have been read.
    fn trail(&mut self, side: usize, names: &NamesView) -> &Trail<'a> {
        let (trail, commits) = (&mut self.trails[side], &self.walk.own[side]);
        for commit in &commits[trail.read..] {
            // A merge has no changes of its own.
            if commit.merged.is_none() && !self.left_out.contains(&commit.seq) {
                trail.add(commit, names);
            }
        }
        trail.read = commits.len();
        trail
    }
}

impl<'a> ByElement<'a> {
    /// The triples about which the two sides can say something else, if such a triple has ever had a reifier.
    /// Without one, it has one annotation at most in every version, and its parallel edge says everything: then
    /// the rule for edges is the one for the triple.
    fn differing_statements(&self) -> impl Iterator<Item = Statement> + use<> {
        let symbols = &self.ours.inner.lineage.symbols;
        let mut found: HashMap<Place, Statement> = HashMap::new();
        for ((u, v), key) in self.touched() {
            poll();
            let (u, v) = (self.names.get(*u), self.names.get(*v));
            let is_node = |term: &str| symbols.lookup(term).is_some();
            if let Some(statement) = Statement::of([u, v, key], is_node) {
                found.insert(statement.place.clone(), statement);
            }
        }
        found.into_values()
    }

    /// Whether the merge is [`VersionMeta::explained`] does not depend on the rule by which it is made. So where
    /// parallel edges are decided one by one, it takes a look at the triples as well.
    pub(super) fn explain_statements(&mut self) {
        let symbols = &self.ours.inner.lineage.symbols;
        for statement in self.differing_statements() {
            poll();
            let held = [self.ours, self.theirs].map(|s| Reader::of_snapshot(s).held(&statement));
            let [Some(ours), Some(theirs)] = held else {
                continue;
            };
            if ours.said() == theirs.said() {
                continue;
            }
            let mut search = Search::new(&statement, symbols);
            let mut sides = [THEIRS, OURS].into_iter();
            let is_silent = |side| self.has_changed(&mut search, Pair::Sides, side) == Some(false);
            if sides.all(is_silent) {
                self.explained = false;
                return;
            }
        }
    }

    /// What the base and `theirs` say about the [`ByElement::differing_statements`].
    pub(super) fn statements(&mut self) -> Result<Vec<(Statement, Sides)>> {
        let symbols = &self.ours.inner.lineage.symbols;
        let mut known = Vec::new();
        for statement in self.differing_statements() {
            poll();
            let held = [self.ours, self.theirs].map(|s| Reader::of_snapshot(s).held(&statement));
            let [Some(ours), Some(theirs)] = held else {
                continue;
            };
            let [now, after] = [ours.said(), theirs.said()];
            if now == after {
                continue;
            }
            let mut search = Search::new(&statement, symbols);
            let versions = [(self.ours, &now), (self.theirs, &after)];
            let versions = versions.map(|(side, said)| (&side.inner.meta, said));
            let Some((base, disputed)) = self.start(&mut search, Pair::Sides, versions, 0)? else {
                continue;
            };
            let record = if ours.record == theirs.record {
                Some(theirs.record.clone())
            } else if disputed {
                // A value from the common history that is on neither side.
                let records = [&ours.record, &theirs.record];
                let other = |record: &Option<Value>| !records.contains(&record);
                let seen = search.seen.into_iter().filter(|(_, record)| other(record));
                let seen = seen.min_by_key(|(far, record)| (*far, encoded(record)));
                let seen = seen.map(|(_, record)| record);
                seen.or_else(|| [None, Some(plain_record())].into_iter().find(other))
            } else {
                Some(base.loaded().record)
            };
            let sides = Sides {
                disputed: disputed && record.is_some(),
                records: [record.unwrap_or_default(), theirs.record],
                notes: [base.notes, theirs.notes],
            };
            known.push((statement, sides));
        }
        Ok(known)
    }

    /// [`ByElement::settle`] for parallel edges, and those whose base takes too long to find. That is no
    /// error for an edge of one of these statements, because it follows from what is said there.
    pub(super) fn settle_edges(
        &mut self,
        known: &[(Statement, Sides)],
    ) -> Result<(Vec<Net<EdgeAttrs>>, Vec<ParallelKey>)> {
        let symbols = &self.ours.inner.lineage.symbols;
        let terms = known.iter().map(|(statement, _)| {
            let (s, o, key) = &statement.place;
            let edge = symbols.lookup(s).zip(symbols.lookup(o));
            (symbols.lookup(&statement.term), (edge, key))
        });
        let (terms, asserted): (HashSet<_>, HashSet<_>) = terms.unzip();
        let sides = [self.ours, self.theirs].map(Snapshot::state);
        let names = self.names.clone();
        // Whether it asserts one of them, or leads from one of its reifiers.
        let follows = |(ends, key): &ParallelKey| {
            let mut links = sides.iter().flat_map(|state| state.out(ends.0));
            asserted.contains(&(Some(*ends), key))
                || (names.get(ends.0).starts_with("_:")
                    && links.any(|a| terms.contains(&Some(a.node))))
        };
        let (mut changes, mut open) = (Vec::new(), Vec::new());
        for (edge, now, after) in self.differing::<EdgeAttrs>() {
            poll();
            match self.base_of_change::<EdgeAttrs>(&edge, &now, &after) {
                Err(Error::LimitExceeded(_)) if follows(&edge) => {
                    open.push(edge.clone());
                    changes.push((edge, now, after));
                }
                base => {
                    if let Some(base) = base? {
                        changes.push((edge, base, after));
                    }
                }
            }
        }
        Ok((changes, open))
    }

    /// The parallel edges that [`ByElement::differing`] looks at: those that commits have changed that
    /// `theirs` or one of the common versions has more than another one.
    fn touched(&self) -> impl Iterator<Item = &ParallelKey> {
        let ways = self.ways.iter().flatten();
        let ways = ways.flat_map(|way| EdgeAttrs::composed(way).keys());
        let lacking = self.lacking.iter();
        let lacking = lacking.map(|(pair, side)| &self.pairs[pair].changed[*side]);
        let own = [&self.sides.changed[THEIRS]].into_iter().chain(lacking);
        ways.chain(own.flat_map(EdgeAttrs::among))
    }

    /// What a merge of two versions starts from in a statement, given what the two say about it. `None` if
    /// there is something else than statements on the way.
    fn start(
        &mut self,
        search: &mut Search<'_>,
        pair: Pair,
        versions: [(&'a Arc<VersionMeta>, &Said); 2],
        level: usize,
    ) -> Result<Option<Base>> {
        let best = self.split(pair).best.clone();
        let parts = match self.told(search, pair, &best, versions) {
            None => return Ok(None),
            Some(Told::All(base)) => return Ok(Some((base, false))),
            Some(Told::Parts(parts)) => parts,
        };
        let base = self.together(search, &best, versions, level + 1)?;
        Ok(base.map(|(mut base, disputed)| {
            base.take_over(&parts);
            (base, disputed)
        }))
    }

    /// What the commits tell of that, without looking for what the common versions `best` start from.
    fn told<'s>(
        &mut self,
        search: &mut Search<'_>,
        pair: Pair,
        best: &[&'a Arc<VersionMeta>],
        versions: [(&'a Arc<VersionMeta>, &'s Said); 2],
    ) -> Option<Told<'s>> {
        let [ours, theirs] = versions.map(|(_, said)| said);
        // `ours` may not contain the ancestor itself.
        if !(matches!(pair, Pair::Sides) && self.by_value) {
            let by_theirs = self.has_changed(search, pair, THEIRS)?;
            // Whether `ours` has changed it, too, can take many steps to know.
            if !by_theirs || self.split(pair).walk.is_done(OURS) || best.len() > 1 {
                match (self.has_changed(search, pair, OURS)?, by_theirs) {
                    (true, false) => return Some(Told::All(theirs.clone())),
                    (false, true) => return Some(Told::All(ours.clone())),
                    (false, false) if matches!(pair, Pair::Sides) => self.explained = false,
                    _ => {}
                }
            }
        }
        let mut parts = Vec::new();
        if best.len() > 1 && !(ours.is_simple() && theirs.is_simple()) {
            let own = [
                self.own_steps(search, pair, OURS)?,
                self.own_steps(search, pair, THEIRS)?,
            ];
            let anything = self.split(pair).changed.each_ref().map(|c| c.anything);
            let changed = own.map(|own| -> HashSet<Part<'_>> {
                let steps = own
                    .iter()
                    .filter_map(|commit| search.steps[commit].as_ref());
                steps.flat_map(Step::parts).collect()
            });
            let differing = ours.differing(theirs);
            for part in &differing {
                match [OURS, THEIRS].map(|side| anything[side] || changed[side].contains(part)) {
                    [true, false] => parts.push((*part, theirs)),
                    [false, true] => parts.push((*part, ours)),
                    _ => {}
                }
            }
            if parts.len() == differing.len() && ours.edge() == theirs.edge() {
                // There is no conflict to look for, so it makes no difference what else the base says.
                let mut base = ours.clone();
                base.take_over(&parts);
                return Some(Told::All(base));
            }
        }
        Some(match self.made(search, pair, best, versions) {
            Some(mut base) => {
                base.take_over(&parts);
                Told::All(base)
            }
            None => Told::Parts(parts),
        })
    }

    /// What a merge of the common versions of a pair says about a statement, if one of the two has begun at
    /// such a merge.
    fn made(
        &mut self,
        search: &mut Search<'_>,
        pair: Pair,
        best: &[&'a Arc<VersionMeta>],
        versions: [(&'a Arc<VersionMeta>, &Said); 2],
    ) -> Option<Said> {
        let &[one, other] = best else { return None };
        let mut found: Option<Said> = None;
        for (side, merge) in self.merges_of(pair, [one, other]) {
            let (from, said) = versions[side];
            let said = self.carried_to(search, merge, from, said)?;
            if found.as_ref().is_some_and(|other| *other != said) {
                // One of them was made with another rule.
                return None;
            }
            found = Some(said);
        }
        found
    }

    /// The merges of two common versions that one side of a pair contains, with the side.
    fn merges_of(
        &mut self,
        pair: Pair,
        [one, other]: [&'a Arc<VersionMeta>; 2],
    ) -> Vec<(usize, &'a Arc<VersionMeta>)> {
        let split = self.split(pair);
        for side in [OURS, THEIRS] {
            split.finish(side, usize::MAX);
        }
        let own = split.walk.own.iter().enumerate();
        let own = own.flat_map(|(side, commits)| commits.iter().map(move |commit| (side, *commit)));
        let is_of = |links: [&Arc<VersionMeta>; 2], [a, b]: [&Arc<VersionMeta>; 2]| {
            Arc::ptr_eq(links[0], a) && Arc::ptr_eq(links[1], b)
        };
        let made = own.filter(|(_, commit)| match (&commit.parent, &commit.merged) {
            (Some(parent), Some(merged)) => {
                let links = [parent, merged];
                commit.explained && (is_of(links, [one, other]) || is_of(links, [other, one]))
            }
            _ => false,
        });
        made.collect()
    }

    /// What a merge of the versions `best` says about a statement, given what two versions say that contain
    /// all of them.
    fn together(
        &mut self,
        search: &mut Search<'_>,
        best: &[&'a Arc<VersionMeta>],
        above: [(&'a Arc<VersionMeta>, &Said); 2],
        level: usize,
    ) -> Result<Option<Base>> {
        let Some(tips) = self.tips(search, best, above, level) else {
            return Ok(None);
        };
        if let [only] = &tips[..] {
            return Ok(Some((only.clone(), false)));
        }
        let pairs = (0..tips.len()).flat_map(|j| (0..j).map(move |i| (i, j)));
        let pairs: Vec<(usize, usize)> = pairs.filter(|&(i, j)| tips[i] != tips[j]).collect();
        for &(i, j) in &pairs {
            let pair = numbers(best[i], best[j]);
            if search.decided.contains_key(&pair) {
                continue;
            }
            search.count()?;
            let (new, old) = if best[i].seq > best[j].seq {
                (i, j)
            } else {
                (j, i)
            };
            self.pair(best[new], best[old]);
            let versions = [new, old].map(|i| (best[i], &tips[i]));
            let Some(base) = self.start(search, Pair::Of(pair), versions, level)? else {
                return Ok(None);
            };
            search.decide(pair, base, level);
        }
        let base = |&(i, j): &(usize, usize)| &search.decided[&numbers(best[i], best[j])];
        let bases = pairs.iter().map(|pair| (*pair, base(pair))).collect();
        Ok(Some(annotations::merged(&tips, &bases)))
    }

    /// What the versions `best` say, given what two versions say that contain all of them.
    fn tips(
        &mut self,
        search: &mut Search<'_>,
        best: &[&'a Arc<VersionMeta>],
        [one, other]: [(&'a Arc<VersionMeta>, &Said); 2],
        level: usize,
    ) -> Option<Vec<Said>> {
        let tips = best.iter().map(|version| {
            let near = is_descendant(version, one.0);
            let (from, said) = if near { one } else { other };
            let said = self.carried_to(search, version, from, said)?;
            search.seen.push((2 * level + 1, said.loaded().record));
            Some(said)
        });
        tips.collect()
    }

    fn split(&mut self, pair: Pair) -> &mut Split<'a> {
        match pair {
            Pair::Sides => &mut self.sides,
            Pair::Of(numbers) => self.pairs.get_mut(&numbers).expect("asked for before"),
        }
    }

    /// Whether a commit that only one side of a pair contains has changed what is said about a triple.
    /// `None` if one has made something else than a statement of it.
    fn has_changed(&mut self, search: &mut Search<'_>, pair: Pair, side: usize) -> Option<bool> {
        let names = self.names.clone();
        let split = self.split(pair);
        let mut from = 0;
        loop {
            if split.changed[side].anything {
                return Some(true);
            }
            let trail = split.trail(side, &names);
            for (commit, reifiers) in trail.about(search, from) {
                let step = search.step(commit, &reifiers, &names)?;
                if step.parts().next().is_some() {
                    return Some(true);
                }
            }
            from = trail.commits.len();
            if split.walk.is_done(side) {
                return Some(false);
            }
            split.walk.step();
            split.read();
        }
    }

    /// All commits that only one side of a pair contains and that concern a statement, by their numbers.
    /// Afterwards the search knows what they have done with it.
    fn own_steps(&mut self, search: &mut Search<'_>, pair: Pair, side: usize) -> Option<Vec<u64>> {
        let names = self.names.clone();
        let split = self.split(pair);
        split.finish(side, usize::MAX);
        let commits = split.trail(side, &names).about(search, 0).into_iter();
        let known = commits.map(|(commit, reifiers)| {
            search.step(commit, &reifiers, &names)?;
            Some(commit.seq)
        });
        known.collect()
    }

    /// What `to` says about the statement, given what `from` says.
    fn carried_to(
        &mut self,
        search: &mut Search<'_>,
        to: &'a Arc<VersionMeta>,
        from: &'a Arc<VersionMeta>,
        said: &Said,
    ) -> Option<Said> {
        let (names, mut said) = (&self.names, said.clone());
        let line = self.lines.entry((from.seq, to.seq));
        let line = line.or_insert_with(|| Line::new(from, to, names));
        for (commit, reifiers) in line.back.about(search, 0) {
            search.step(commit, &reifiers, names)?.undo(&mut said);
        }
        for (commit, reifiers) in line.on.about(search, 0).into_iter().rev() {
            search.step(commit, &reifiers, names)?.redo(&mut said);
        }
        Some(said)
    }
}
