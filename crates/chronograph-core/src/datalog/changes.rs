//! What two versions of a materialization say differently.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::cancel;
use crate::version::VersionId;

use super::compile::RelId;
use super::eval::Store;
use super::term::{Dict, Id, Term};

/// The facts that appeared and disappeared between two versions of a program's materialization
/// (see [`super::Datalog::changes`]). Both maps have an entry, sorted like
/// [`super::Datalog::relation`], for every relation that the program defines.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatalogChanges {
    /// The version the changes lead to.
    pub version_id: VersionId,
    /// Facts of the newer version that the older one lacks.
    pub added: BTreeMap<Arc<str>, Vec<Vec<Term>>>,
    /// Facts of the older version that the newer one lacks.
    pub removed: BTreeMap<Arc<str>, Vec<Vec<Term>>>,
}

/// The IDs that one version's dictionary gives to the values of another one, as far as they were
/// asked for.
struct Translation<'a> {
    from: &'a Dict,
    to: &'a Dict,
    known: HashMap<Id, Option<Id>>,
}

impl<'a> Translation<'a> {
    fn new(from: &'a Dict, to: &'a Dict) -> Self {
        let known = HashMap::new();
        Translation { from, to, known }
    }

    /// Writes the IDs of the values `ids` to `out`; `false` if one of them has none.
    fn tuple(&mut self, ids: &[Id], out: &mut Vec<Id>) -> bool {
        out.clear();
        for &id in ids {
            let other = *self.known.entry(id).or_insert_with(|| {
                let term = self.from.term(id);
                // Most values have the same ID in both.
                match self.to.get(id) {
                    Some(same) if same == term => Some(id),
                    _ => self.to.lookup(term),
                }
            });
            match other {
                Some(other) => out.push(other),
                None => return false,
            }
        }
        true
    }
}

/// Compares the facts of two versions of one program's materialization, relation by relation.
///
/// Every version has a dictionary of its own, and an ID that no value has any more goes to the
/// next new one. So an ID may stand for different values in the two, and a value may have
/// different IDs. In a node that both versions share an ID means the same: a value keeps its ID as
/// long as a fact holds it, and each version on the way from one to the other has the facts of the
/// node.
pub(crate) struct Comparison<'a> {
    old: &'a Store,
    new: &'a Store,
    to_new: Translation<'a>,
    to_old: Translation<'a>,
}

impl<'a> Comparison<'a> {
    pub(crate) fn new(old: &'a Store, new: &'a Store) -> Self {
        Comparison {
            old,
            new,
            to_new: Translation::new(&old.dict, &new.dict),
            to_old: Translation::new(&new.dict, &old.dict),
        }
    }

    /// The facts removed and added in one relation, in feed order.
    pub(super) fn difference(&mut self, rel: RelId) -> [Vec<Vec<Term>>; 2] {
        let mut sides = [Vec::new(), Vec::new()];
        self.relation(rel, |dict, fact, is_new| {
            let terms = fact.iter().map(|id| dict.term(*id).clone());
            sides[usize::from(is_new)].push(terms.collect());
        });
        for side in &mut sides {
            cancel::sort(side);
        }
        sides
    }

    /// Calls `f` for every fact of relation `rel` that only one of the versions has, with that
    /// version's dictionary and whether it is the new one. Reads the nodes that the versions do not
    /// share.
    pub(crate) fn relation(&mut self, rel: RelId, mut f: impl FnMut(&'a Dict, &[Id], bool)) {
        let (old, new) = (&self.old.rels[rel].facts, &self.new.rels[rel].facts);
        let (to_new, to_old) = (&mut self.to_new, &mut self.to_old);
        let mut other = Vec::new();
        old.diff(new, |fact, x, y| {
            // The same IDs may be a fact of the old version and another one of the new version.
            if x.is_some() {
                let kept = to_new.tuple(fact, &mut other)
                    && if other == fact {
                        y.is_some()
                    } else {
                        new.contains(&other)
                    };
                if !kept {
                    f(to_new.from, fact, false);
                }
            }
            if y.is_some() {
                let kept = to_old.tuple(fact, &mut other)
                    && if other == fact {
                        x.is_some()
                    } else {
                        old.contains(&other)
                    };
                if !kept {
                    f(to_old.from, fact, true);
                }
            }
        });
    }
}
