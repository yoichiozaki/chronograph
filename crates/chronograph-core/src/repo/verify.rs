//! Checking what is stored ([`Repository::verify`]) and mending it ([`Repository::repair`]).
//!
//! Everything else trusts that a commit which is there has its whole history: writers stop at the
//! first commit that is stored, and that is what makes them fast. If the disk has lost a file or
//! changed it, that is not true any more, and only a walk over all objects finds it.
//!
//! The links of a damaged object may lead anywhere, so a check ends there. A repair goes on: its source lists
//! the history of the commit, and what is broken there is put back, oldest first and many at once. A source
//! that is damaged itself may not be able to list. Then the repair gets the commit alone and looks where it
//! leads. So it can write a commit before those that it links to, which nothing else does. That makes nothing
//! worse: a ref reaches the commit, so its history was incomplete before, and the next repair begins with a
//! check of everything, too, whatever has stopped this one. No garbage collection runs meanwhile (they share a
//! lock).
//!
//! There can be several copies of an object, in packs and in a file of its own, and a pack can be damaged where
//! no object is. A commit is intact if one of its copies is. The files with the other damages are reported
//! by their names. A repair writes a pack anew after it has mended the commits, and then deletes the old one.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::copies::{Copies, Stored};
use super::files::{
    LockFile, deleting, io_error, is_damage, name_below, no_directory, sync_dir, try_create_dirs,
    try_write_atomic,
};
use super::gc::{Held, step};
use super::object::{check_object, encode_object, known_id, known_links, sha256};
use super::objects::{cyclic, oldest_first};
use super::pack::Pack;
use super::transfer::{BATCH_BYTES, MAX_TRANSFER, Page, Pages, comes_twice, page_of};
use super::{COLLECTED_ATTEMPTS, CommitId, Links, MAX_BATCH, Remote, Repository};
use crate::cancel::{self, poll};
use crate::codec::invalid;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::version::{VersionMeta, contained_until};

/// What [`Repository::verify`] has found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct VerifyReport {
    /// The number of commits that are intact.
    pub intact: usize,
    /// The commits that are not stored although others link to them or refs point at them, sorted.
    pub missing: Vec<CommitId>,
    /// The commits whose objects are damaged, sorted, and what is wrong with each.
    pub damaged: Vec<(CommitId, String)>,
    /// The refs whose histories lead to missing or damaged commits, sorted by name, and to which ones.
    pub refs: Vec<(String, Vec<CommitId>)>,
    /// The refs that are damaged themselves, sorted by name, and what is wrong with each. Which commits they
    /// have reached is not known.
    pub damaged_refs: Vec<(String, String)>,
    /// The damaged files from which no commit is lost, sorted, and what is wrong with each: packs whose index
    /// is damaged, for example, and second copies of commits that are intact elsewhere. A name begins at the
    /// directory of the repository and has `/` between its parts.
    pub files: Vec<(String, String)>,
}

impl VerifyReport {
    /// Whether nothing is missing or damaged.
    pub fn is_ok(&self) -> bool {
        self.missing.is_empty()
            && self.damaged.is_empty()
            && self.damaged_refs.is_empty()
            && self.files.is_empty()
    }
}

/// What [`Repository::repair`] has done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepairReport {
    /// The commits whose objects were put back or replaced, sorted.
    pub mended: Vec<CommitId>,
    /// The files among [`VerifyReport::files`] that were replaced, sorted. A pack is replaced by one with
    /// another name.
    pub files: Vec<String>,
    /// What [`Repository::verify`] finds now: the commits that the source does not have intact, either.
    pub left: VerifyReport,
}

/// What is stored of a commit.
enum State {
    Intact(Links),
    Missing,
    Damaged(String),
}

/// What `copy` says about object `id`.
fn state(id: CommitId, copy: &Stored<'_>) -> Result<State> {
    Ok(match copy.read() {
        Ok(bytes) => match check_object(id, &bytes) {
            Ok(links) => State::Intact(links),
            Err(Error::InvalidFormat(why)) => State::Damaged(why),
            Err(e) => State::Damaged(e.to_string()),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::Missing,
        Err(_) if copy.path().is_dir() => {
            State::Damaged(format!("a directory is in the place of commit object {id}"))
        }
        Err(e) if is_damage(&e) => {
            State::Damaged(format!("commit object {id} cannot be read: {e}"))
        }
        Err(e) => return Err(io_error(copy.path(), e)),
    })
}

/// Where a check of a repository begins.
#[derive(PartialEq)]
struct Starts {
    refs: Vec<(String, CommitId)>,
    damaged_refs: Vec<(String, String)>,
    /// Every stored commit, if those that no ref reaches are checked, too.
    stored: Option<BTreeSet<CommitId>>,
}

impl Starts {
    fn new(repo: &Repository, unreachable: bool) -> Result<Starts> {
        let (refs, damaged_refs) = repo.sound_refs()?;
        let stored = || -> Result<BTreeSet<CommitId>> {
            // (What is packed between the two is in the second list.)
            let mut stored: BTreeSet<CommitId> =
                repo.stored(Repository::object_path)?.into_keys().collect();
            for pack in repo.current_packs()?.outside() {
                stored.extend(pack.entries().map(|entry| entry.id));
            }
            Ok(stored)
        };
        Ok(Starts {
            refs,
            damaged_refs,
            stored: unreachable.then(stored).transpose()?,
        })
    }

    fn ids(&self) -> impl Iterator<Item = CommitId> {
        let stored = self.stored.iter().flatten().copied();
        self.refs.iter().map(|r| r.1).chain(stored)
    }
}

/// What is known about the commits that were looked at.
#[derive(Clone, Default)]
struct Found {
    intact: HashMap<CommitId, Links>,
    /// `None` if it is missing, otherwise what is wrong with it.
    broken: BTreeMap<CommitId, Option<String>>,
    /// The damaged files from which nothing is lost: of which commit, or a pack; and what is wrong.
    files: BTreeMap<String, (Option<CommitId>, String)>,
}

impl Found {
    /// Looks at all packs, apart from the objects in them.
    fn look_at_packs(&mut self, repo: &Repository) -> Result<()> {
        for pack in repo.current_packs()?.outside() {
            match pack.check() {
                Ok(None) => {}
                Ok(Some(why)) => {
                    self.files.insert(repo.name_of(&pack.path), (None, why));
                }
                // Joined with others meanwhile.
                Err(_) if !pack.path.exists() => {}
                Err(e) => return Err(io_error(&pack.path, e)),
            }
        }
        Ok(())
    }

    /// Looks at `starts` and all that they lead to, as far as that is not known yet, and returns what is broken
    /// there. `each` is called after every commit.
    fn walk<E: From<Error>>(
        &mut self,
        repo: &Repository,
        starts: impl IntoIterator<Item = CommitId>,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Vec<CommitId>, E> {
        let mut broken = Vec::new();
        let mut open: Vec<CommitId> = starts.into_iter().collect();
        while let Some(id) = open.pop() {
            if self.intact.contains_key(&id) || self.broken.contains_key(&id) {
                continue;
            }
            cancel::check();
            match repo.look_at(id, &mut self.files)? {
                State::Intact(links) => {
                    self.intact.insert(id, links);
                    open.extend(links.iter());
                }
                State::Missing => {
                    self.broken.insert(id, None);
                    broken.push(id);
                }
                State::Damaged(why) => {
                    self.broken.insert(id, Some(why));
                    broken.push(id);
                }
            }
            each()?;
        }
        Ok(broken)
    }

    /// The commits that are broken on the histories of `starts`, which are, as far as `source` can list them,
    /// each after those that it links to. (Those that are not listed come to light once `starts` are mended.)
    /// It goes past those that are intact only if something is broken there that was not `asked` for yet.
    fn broken_from<E: From<Error>>(
        &mut self,
        repo: &Repository,
        source: &mut dyn Source,
        starts: &[CommitId],
        asked: &HashSet<CommitId>,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Vec<CommitId>, E> {
        let mut listed: HashMap<CommitId, Links> = HashMap::new();
        let there = source.has(starts)?;
        let there = starts.iter().zip(there).filter(|(_, has)| *has);
        let mut open: VecDeque<CommitId> = there.map(|(&id, _)| id).collect();
        let mut pages = Pages::new(MAX_TRANSFER);
        loop {
            let starts = pages.starts(&mut open, |id| !listed.contains_key(&id));
            if starts.is_empty() {
                break;
            }
            let page = pages.read(&starts, |starts, limit| source.page(starts, limit));
            let (commits, links) = match page {
                Ok(page) => page,
                Err(e @ Error::LimitExceeded(_)) => return Err(e.into()),
                // Damage of the source has many faces. If it cannot be read at all, the next step says so.
                Err(_) => {
                    let unlisted = starts.into_iter().chain(open);
                    for id in unlisted {
                        listed.entry(id).or_default();
                    }
                    break;
                }
            };
            let unknown =
                |id: &CommitId| !self.intact.contains_key(id) && !self.broken.contains_key(id);
            let unknown: Vec<CommitId> = commits.iter().map(|c| c.0).filter(unknown).collect();
            let missing = unknown.iter().zip(repo.contains_all(&unknown)?);
            let missing: HashSet<CommitId> = missing.filter(|c| !c.1).map(|c| *c.0).collect();
            let mut next = VecDeque::from(starts);
            while let Some(id) = next.pop_front() {
                poll();
                if listed.contains_key(&id) || asked.contains(&id) {
                    continue;
                }
                if missing.contains(&id) {
                    self.broken.entry(id).or_insert(None);
                }
                if !self.broken.contains_key(&id) {
                    next.extend(self.walk(repo, [id], each)?);
                    continue;
                }
                match links.get(&id) {
                    Some(&links) => {
                        listed.insert(id, links);
                        next.extend(links.iter());
                    }
                    // On another page.
                    None => open.push_back(id),
                }
            }
            if listed.len() > MAX_TRANSFER {
                return Err(Error::LimitExceeded(format!(
                    "more than {MAX_TRANSFER} commits are missing, the most that one repair puts back"
                ))
                .into());
            }
        }
        let mut starts: Vec<CommitId> = listed.keys().copied().collect();
        starts.sort_unstable();
        Ok(oldest_first(
            &starts,
            |id| Ok(listed.get(&id).copied()),
            comes_twice,
        )?)
    }

    /// The `broken` commits that each of `refs` leads to, without the refs that lead to none.
    fn concerned(
        &self,
        refs: &[(String, CommitId)],
        broken: &BTreeMap<CommitId, Option<String>>,
    ) -> Result<Vec<(String, Vec<CommitId>)>> {
        let ids: Vec<CommitId> = refs.iter().map(|&(_, id)| id).collect();
        let links = |id| Ok(Some(self.intact.get(&id).copied().unwrap_or_default()));
        let order = oldest_first(&ids, links, cyclic)?;
        // How many commits and refs still have to take what a commit leads to.
        let mut takers: HashMap<CommitId, usize> = HashMap::new();
        let taken = order.iter().filter_map(|id| self.intact.get(id));
        for id in taken.flat_map(|links| links.iter()).chain(ids) {
            *takers.entry(id).or_default() += 1;
        }
        // What each commit leads to, if that is anything. Most commits share it with their parents, and the
        // last one that takes it goes on with it: only refs and branches have sets of their own.
        let mut leads: HashMap<CommitId, Arc<BTreeSet<CommitId>>> = HashMap::new();
        for id in order {
            let mut all = broken
                .contains_key(&id)
                .then(|| Arc::new(BTreeSet::from([id])));
            for link in self.intact.get(&id).iter().flat_map(|links| links.iter()) {
                let left = takers.get_mut(&link).expect("counted");
                *left -= 1;
                let more = match left {
                    0 => leads.remove(&link),
                    _ => leads.get(&link).cloned(),
                };
                all = match (all, more) {
                    (Some(all), Some(more)) if !Arc::ptr_eq(&all, &more) => {
                        let (mut large, small) = match all.len() < more.len() {
                            true => (more, all),
                            false => (all, more),
                        };
                        if !small.is_subset(&large) {
                            Arc::make_mut(&mut large).extend(small.iter());
                        }
                        Some(large)
                    }
                    (all, more) => all.or(more),
                };
            }
            leads.extend(all.map(|all| (id, all)));
        }
        let of = |(name, id): &(String, CommitId)| {
            let all = leads.get(id)?;
            Some((name.clone(), all.iter().copied().collect()))
        };
        Ok(refs.iter().filter_map(of).collect())
    }

    fn report(
        &self,
        broken: BTreeMap<CommitId, Option<String>>,
        refs: Vec<(String, Vec<CommitId>)>,
        damaged_refs: Vec<(String, String)>,
    ) -> VerifyReport {
        let mut report = VerifyReport {
            intact: self.intact.len(),
            refs,
            damaged_refs,
            files: (self.files.iter())
                .map(|(name, (_, why))| (name.clone(), why.clone()))
                .collect(),
            ..VerifyReport::default()
        };
        for (id, why) in broken {
            match why {
                None => report.missing.push(id),
                Some(why) => report.damaged.push((id, why)),
            }
        }
        report
    }

    /// The report about all that `starts` lead to, which is what there was when this was found.
    fn of_all<E: From<Error>>(
        mut self,
        repo: &Repository,
        mut starts: Starts,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<VerifyReport, E> {
        for _ in 0..COLLECTED_ATTEMPTS {
            if self.broken.is_empty() {
                break;
            }
            // If a ref has let go of a commit, a collection may have deleted it since.
            let now = Starts::new(repo, starts.stored.is_some())?;
            if now == starts {
                break;
            }
            starts = now;
            let again = std::mem::take(&mut self.broken).into_keys();
            self.walk(repo, again.chain(starts.ids()), each)?;
        }
        let mut broken = std::mem::take(&mut self.broken);
        let concerned = self.concerned(&starts.refs, &broken)?;
        let mut needed: HashSet<CommitId> = concerned.iter().flat_map(|r| r.1.clone()).collect();
        for id in starts.stored.iter().flatten() {
            needed.insert(*id);
            needed.extend(self.intact.get(id).iter().flat_map(|links| links.iter()));
        }
        broken.retain(|id, _| needed.contains(id));
        Ok(self.report(broken, concerned, starts.damaged_refs))
    }
}

/// Takes an object that was read from the source of a repair.
type Put<'a> = dyn FnMut(CommitId, Vec<u8>) -> Result<()> + 'a;

/// Where a repair gets objects from.
trait Source {
    /// For each of `ids`, whether it is there.
    fn has(&mut self, ids: &[CommitId]) -> Result<Vec<bool>>;
    /// As [`Remote::remote_chains`].
    fn page(&mut self, starts: &[CommitId], limit: usize) -> Result<Page>;
    /// Gives `put` those of `ids` that are there.
    fn read(&mut self, ids: &[CommitId], put: &mut Put<'_>) -> Result<()>;
}

/// Another repository.
struct Elsewhere<'a, R: ?Sized>(&'a R);

impl<R: Remote + ?Sized> Source for Elsewhere<'_, R> {
    fn has(&mut self, ids: &[CommitId]) -> Result<Vec<bool>> {
        let has = self.0.remote_has(ids)?;
        match has.len() == ids.len() {
            true => Ok(has),
            false => Err(invalid(
                "the presence check answered for the wrong number of commits",
            )),
        }
    }

    fn page(&mut self, starts: &[CommitId], limit: usize) -> Result<Page> {
        self.0.remote_page(starts, limit)
    }

    fn read(&mut self, ids: &[CommitId], put: &mut Put<'_>) -> Result<()> {
        read_from(self.0, ids, put)
    }
}

/// The commits that a version contains.
struct InMemory<'a> {
    snapshot: &'a Snapshot,
    versions: Option<HashMap<CommitId, &'a Arc<VersionMeta>>>,
}

impl<'a> InMemory<'a> {
    fn versions(&mut self) -> &HashMap<CommitId, &'a Arc<VersionMeta>> {
        self.versions.get_or_insert_with(|| {
            let all = contained_until(&self.snapshot.inner.meta, |_| false);
            all.into_iter().map(|meta| (known_id(meta), meta)).collect()
        })
    }
}

impl Source for InMemory<'_> {
    fn has(&mut self, ids: &[CommitId]) -> Result<Vec<bool>> {
        let versions = self.versions();
        Ok(ids.iter().map(|id| versions.contains_key(id)).collect())
    }

    fn page(&mut self, starts: &[CommitId], limit: usize) -> Result<Page> {
        let versions = self.versions();
        page_of(starts, limit, |id| {
            let version = versions.get(&id);
            let version = version.ok_or_else(|| Error::CommitNotFound(id.to_string()))?;
            Ok(known_links(version))
        })
    }

    fn read(&mut self, ids: &[CommitId], put: &mut Put<'_>) -> Result<()> {
        let snapshot = self.snapshot;
        let versions = self.versions();
        for id in ids {
            if let Some(meta) = versions.get(id) {
                put(*id, encode_object(snapshot, meta))?;
            }
        }
        Ok(())
    }
}

/// What the source of a repair has given and is not stored yet.
struct Mending<'a> {
    repo: &'a Repository,
    lock: &'a LockFile,
    objects: Vec<(CommitId, Links, Vec<u8>)>,
    size: usize,
    /// The commits that were put back.
    done: Vec<CommitId>,
    /// Whether that has made packs.
    packed: bool,
}

impl Mending<'_> {
    /// Takes those of `wanted` that are damaged and have an intact copy in the trash, which does as well.
    /// (What is missing is not there either.)
    fn take_here(
        &mut self,
        found: &Found,
        wanted: &mut Vec<CommitId>,
        asked: &mut HashSet<CommitId>,
    ) -> Result<()> {
        let mut elsewhere = Vec::with_capacity(wanted.len());
        for id in wanted.drain(..) {
            if found.broken[&id].is_some()
                && let Ok(bytes) = self.repo.read_checked(id)
                && check_object(id, &bytes).is_ok()
            {
                asked.insert(id);
                self.put(id, bytes)?;
            } else {
                elsewhere.push(id);
            }
        }
        *wanted = elsewhere;
        Ok(())
    }

    /// Takes an object, unless it is damaged there, too.
    fn put(&mut self, id: CommitId, bytes: Vec<u8>) -> Result<()> {
        cancel::check();
        if let Ok(links) = check_object(id, &bytes) {
            self.size += bytes.len();
            self.objects.push((id, links, bytes));
        }
        match self.size >= BATCH_BYTES {
            true => self.store(),
            false => Ok(()),
        }
    }

    /// Stores what was taken. A pack does not replace a damaged file, so what has one gets another one.
    fn store(&mut self) -> Result<()> {
        self.size = 0;
        let mut objects: HashMap<_, _> = (self.objects.drain(..))
            .map(|(id, links, bytes)| (id, (links, bytes)))
            .collect();
        let mut ids: Vec<CommitId> = objects.keys().copied().collect();
        ids.sort_unstable();
        // (The source has listed another order if it lies about the links.)
        let links = |id| Ok(objects.get(&id).map(|object| object.0));
        let order = oldest_first(&ids, links, comes_twice)?;
        let order = order.into_iter().map(|id| (id, objects.remove(&id)));
        let order = order.filter_map(|(id, object)| Some((id, object?.1)));
        let (replaced, new): (Vec<_>, Vec<_>) =
            order.partition(|(id, _)| self.repo.object_path(*id).exists());
        let replace = |&(id, _): &(CommitId, Vec<u8>), bytes: &[u8]| {
            self.repo.replace_object(id, bytes, self.lock)
        };
        self.packed |= self.repo.store_together(
            &new,
            |object| object.0,
            |object| Ok(Cow::Borrowed(&object.1)),
            || Ok(()),
            replace,
        )?;
        for object in &replaced {
            cancel::check();
            replace(object, &object.1)?;
        }
        self.done.extend(ids);
        Ok(())
    }
}

/// Gives `put` the objects among `ids` that `source` has. It may be damaged as well, and then a batch with
/// a damaged object fails as a whole.
fn read_from<R: Remote + ?Sized>(source: &R, ids: &[CommitId], put: &mut Put<'_>) -> Result<()> {
    let has = source.remote_has(ids)?;
    if has.len() != ids.len() {
        return Err(invalid(
            "the presence check answered for the wrong number of commits",
        ));
    }
    let there = ids.iter().zip(has).filter(|(_, has)| *has);
    let there: Vec<CommitId> = there.map(|(&id, _)| id).collect();
    let mut parts = vec![&there[..]];
    while let Some(part) = parts.pop() {
        if part.is_empty() {
            continue;
        }
        cancel::check();
        match source.remote_read(part) {
            Ok(objects) if objects.is_empty() || objects.len() > part.len() => {
                return Err(invalid("a batch read returned the wrong number of objects"));
            }
            Ok(objects) => {
                parts.push(&part[objects.len()..]);
                for (&id, bytes) in part.iter().zip(objects) {
                    put(id, bytes)?;
                }
            }
            Err(Error::InvalidFormat(_) | Error::CommitNotFound(_)) => {
                if part.len() > 1 {
                    let (first, second) = part.split_at(part.len() / 2);
                    parts.extend([second, first]);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Repository {
    /// Reads every object that a ref reaches, or `commit` if there is one, and checks it: its content
    /// against its ID, its format, and whether what it links to is stored. Changes nothing.
    ///
    /// This is the only function that looks at a whole history on the disk. [`Repository::store`] and
    /// the transfers between repositories stop at the first commit that is stored, and
    /// [`Repository::load`] at the first one that the handle remembers. Nothing tells what a damaged object
    /// has linked to, so what only that leads to is not looked at: [`Repository::repair`] finds it as
    /// soon as the object is mended. Without a `commit` the packs are checked as well (see
    /// [`Repository::pack`]), and [`VerifyReport::files`] says which files are damaged although every commit is
    /// still there. An object can be intact and still not follow its parent, if a
    /// program has forged it: only [`Repository::load`] tries that.
    ///
    /// Others can read and write meanwhile. `Io` if an object cannot be read for a reason that says
    /// nothing about its content (a missing right, for example). A `commit` that is not stored is one that is missing.
    ///
    /// ```
    /// use chronograph_core::{Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-vfy-{}", std::process::id()));
    /// let repo = Repository::init(dir.join("repo"))?;
    /// let base = Graph::directed().commit("base");
    /// let next = repo.publish("main", &base.branch().commit("next"), None)?;
    /// let copy = repo.clone_to(dir.join("copy"))?;
    /// assert!(repo.verify(None)?.is_ok());
    ///
    /// let id = base.commit_id().to_string();
    /// std::fs::remove_file(repo.path().join("objects").join(&id[..2]).join(&id[2..])).unwrap();
    /// repo.store(&next)?; // stops at the first commit that is there
    /// assert_eq!(repo.verify(None)?.missing, [base.commit_id()]);
    /// assert_eq!(repo.repair(&copy)?.mended, [base.commit_id()]);
    /// assert!(repo.verify(None)?.is_ok());
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn verify(&self, commit: Option<CommitId>) -> Result<VerifyReport> {
        self.verify_with(commit, |_| Ok::<_, Error>(()))
    }

    /// [`Repository::verify`], which calls `progress` with the number of commits that it has looked at,
    /// after each of them. Its error ends the call.
    pub fn verify_with<E: From<Error>>(
        &self,
        commit: Option<CommitId>,
        mut progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<VerifyReport, E> {
        let mut looked = 0;
        let mut each = || {
            looked += 1;
            progress(looked)
        };
        let Some(commit) = commit else {
            return self.check_all(false, &mut each);
        };
        self.forget_packs();
        let mut found = Found::default();
        found.walk(self, [commit], &mut each)?;
        let broken = found.broken.clone();
        if broken.is_empty() {
            return Ok(found.report(broken, Vec::new(), Vec::new()));
        }
        // Which refs lead there is only known after a look at their histories.
        let (refs, damaged_refs) = self.sound_refs()?;
        let mut all = found.clone();
        all.walk(self, refs.iter().map(|r| r.1), &mut each)?;
        let refs = all.concerned(&refs, &broken)?;
        Ok(found.report(broken, refs, damaged_refs))
    }

    /// [`Repository::verify`] of every commit that is stored, whether or not a ref reaches it. A garbage
    /// collection reads those, too, as long as they are young, and fails if one is damaged. One that lacks a part of
    /// its history is reported here although it concerns nobody.
    pub fn verify_all(&self) -> Result<VerifyReport> {
        self.verify_all_with(|_| Ok::<_, Error>(()))
    }

    /// [`Repository::verify_all`] with the `progress` of [`Repository::verify_with`].
    pub fn verify_all_with<E: From<Error>>(
        &self,
        mut progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<VerifyReport, E> {
        let mut looked = 0;
        self.check_all(true, &mut || {
            looked += 1;
            progress(looked)
        })
    }

    fn check_all<E: From<Error>>(
        &self,
        unreachable: bool,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<VerifyReport, E> {
        self.forget_packs();
        let mut found = Found::default();
        found.look_at_packs(self)?;
        let starts = Starts::new(self, unreachable)?;
        found.walk(self, starts.ids(), each)?;
        found.of_all(self, starts, each)
    }

    /// Puts back what [`Repository::verify`] finds missing or damaged on the histories of the refs, as
    /// far as `source` has it, another repository or a [`crate::RemoteRepository`]. (For a version in
    /// memory see [`Repository::repair_from`].) Every object is checked before it is
    /// written, and what it links to is checked and mended then, too. The file of a damaged object is replaced in
    /// one step, so it is there until the good one is. A damaged pack is written anew without the damage, as
    /// soon as nothing is missing any more that it may hold. `source` may be damaged itself, in other places.
    /// It does not need to have the same refs, and no ref moves.
    ///
    /// Readers and writers can go on meanwhile. A repair keeps garbage collections and other repairs
    /// waiting, and waits for them: `Locked` after the lock timeout, as for [`Repository::gc`]. One that fails or is
    /// stopped has mended a part, and the next one does the rest.
    pub fn repair<R: Remote + ?Sized>(&self, source: &R) -> Result<RepairReport> {
        self.repair_with(source, |_| Ok::<_, Error>(()))
    }

    /// [`Repository::repair`], which calls `progress` with the number of commits that it has looked at,
    /// after each of them, those that it has put back included. Its error ends the call.
    pub fn repair_with<R: Remote + ?Sized, E: From<Error>>(
        &self,
        source: &R,
        progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<RepairReport, E> {
        self.mend(&mut Elsewhere(source), progress)
    }

    /// [`Repository::repair`] with the commits that `snapshot` contains as the source.
    pub fn repair_from(&self, snapshot: &Snapshot) -> Result<RepairReport> {
        self.repair_from_with(snapshot, |_| Ok::<_, Error>(()))
    }

    /// [`Repository::repair_from`] with the `progress` of [`Repository::repair_with`].
    pub fn repair_from_with<E: From<Error>>(
        &self,
        snapshot: &Snapshot,
        progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<RepairReport, E> {
        snapshot.commit_id();
        let versions = None;
        self.mend(&mut InMemory { snapshot, versions }, progress)
    }

    fn mend<E: From<Error>>(
        &self,
        source: &mut dyn Source,
        mut progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<RepairReport, E> {
        let lock = LockFile::acquire(&self.root, self.root.join("gc.lock"), self.lock_timeout)?;
        let lock = lock.ok_or_else(|| no_directory(&self.root))?;
        let mut looked = 0;
        let mut each = || {
            looked += 1;
            progress(looked)
        };
        self.forget_packs();
        let starts = Starts::new(self, false)?;
        let mut found = Found::default();
        found.look_at_packs(self)?;
        found.walk(self, starts.ids(), &mut each)?;
        let mut mended = BTreeSet::new();
        let mut asked = HashSet::new();
        let mut mending = Mending {
            repo: self,
            lock: &lock,
            objects: Vec::new(),
            size: 0,
            done: Vec::new(),
            packed: false,
        };
        loop {
            let open = found.broken.keys().filter(|id| !asked.contains(*id));
            let mut wanted: Vec<CommitId> = open.take(MAX_BATCH).copied().collect();
            if wanted.is_empty() {
                break;
            }
            mending.take_here(&found, &mut wanted, &mut asked)?;
            if !wanted.is_empty() {
                let listed = found.broken_from(self, source, &wanted, &asked, &mut each)?;
                asked.extend(wanted);
                wanted = listed;
                mending.take_here(&found, &mut wanted, &mut asked)?;
            }
            asked.extend(&wanted);
            for part in wanted.chunks(MAX_BATCH) {
                source.read(part, &mut |id, bytes| mending.put(id, bytes))?;
            }
            mending.store()?;
            for id in &mending.done {
                found.broken.remove(id);
            }
            mended.extend(&mending.done);
            found.walk(self, mending.done.drain(..), &mut each)?;
        }
        let mut files = Vec::new();
        for (name, (id, _)) in found.files.clone() {
            cancel::check();
            let replaced = match id {
                Some(id) => {
                    self.replace_object(id, &self.read_checked(id)?, &lock)?;
                    true
                }
                None => self.replace_pack(&name, &found.broken, &lock)?,
            };
            if replaced {
                found.files.remove(&name);
                files.push(name);
            }
        }
        if mending.packed && found.broken.is_empty() && found.files.is_empty() {
            // If this fails, all is as well as before.
            let _ = self.pack_files(HashMap::new(), &mut Held::new(&lock), &mut || Ok(()));
        }
        Ok(RepairReport {
            mended: mended.into_iter().collect(),
            files,
            left: found.of_all(self, starts, &mut each)?,
        })
    }

    /// What the file at `path` in this repository is called in a report.
    fn name_of(&self, path: &Path) -> String {
        name_below(&self.root, path).expect("inside of the repository")
    }

    /// Looks at all copies of object `id`, and adds those that are damaged to `files` if another one is not.
    fn look_at(
        &self,
        id: CommitId,
        files: &mut BTreeMap<String, (Option<CommitId>, String)>,
    ) -> Result<State> {
        let object = self.object_path(id);
        let mut packs = self.packs_at_hand()?;
        if !packs.copies(id).all(|(pack, _)| pack.path.exists()) {
            packs = self.current_packs()?;
        }
        let packed = packs.copies_outside(id);
        let packed = packed.map(|(pack, at)| (None, Stored::Packed(pack, at)));
        let (mut intact, mut damaged) = (None, Vec::new());
        for (of, copy) in std::iter::once((Some(id), Stored::File(&object))).chain(packed) {
            match state(id, &copy)? {
                State::Intact(links) => intact = Some(links),
                State::Damaged(why) => damaged.push((self.name_of(copy.path()), (of, why))),
                State::Missing => {}
            }
        }
        if let Some(links) = intact {
            for (name, what) in damaged {
                files.entry(name).or_insert(what);
            }
            return Ok(State::Intact(links));
        }
        match damaged.into_iter().next() {
            Some((_, (_, why))) => Ok(State::Damaged(why)),
            // It can be in the trash, or have moved. Of two copies there, too, the intact one counts.
            None => {
                let (mut damaged, mut failed) = (None, None);
                let intact = Copies::new(self, id).search(|copy, _| {
                    match state(id, &copy) {
                        Ok(State::Intact(links)) => return Some(links),
                        Ok(State::Damaged(why)) => drop(damaged.get_or_insert(why)),
                        Ok(State::Missing) => {}
                        Err(e) => drop(failed.get_or_insert(e)),
                    }
                    None
                })?;
                Ok(match (intact, failed, damaged) {
                    (Some(links), _, _) => State::Intact(links),
                    (None, Some(e), _) => return Err(e),
                    (None, None, Some(why)) => State::Damaged(why),
                    (None, None, None) => State::Missing,
                })
            }
        }
    }

    /// Replaces the pack called `name` by a new one without its damages; `false` if that would lose something:
    /// a part in which nothing was found may hold what is missing, unless nothing is `broken`.
    /// Damaged objects move on as they are, unless there is an intact copy elsewhere. If an object has another
    /// ID than the pack says, one of the two is damaged: the ID, unless a commit that is needed has it.
    fn replace_pack(
        &self,
        name: &str,
        broken: &BTreeMap<CommitId, Option<String>>,
        lock: &LockFile,
    ) -> Result<bool> {
        let packs = self.current_packs()?;
        let is_it = |pack: &&Pack| self.name_of(&pack.path) == name;
        let Some(pack) = packs.iter().find(is_it) else {
            return Ok(true);
        };
        if pack.has_gaps() && !broken.is_empty() {
            return Ok(false);
        }
        let mut lost = false;
        self.write_pack(
            || Ok(()),
            |new| {
                let entries = pack.oldest_first();
                for (i, &entry) in entries.iter().enumerate() {
                    if packs.has_in_another(pack, entry) {
                        continue;
                    }
                    let near = [i.wrapping_sub(1), i + 1];
                    let near = near.into_iter().filter_map(|i| entries.get(i));
                    if let Some(twin) = near.into_iter().find(|other| other.is_at(entry)) {
                        let is_found = pack.read_intact(entry).is_some();
                        let written = if is_found { twin.id } else { entry.id };
                        let is_real =
                            broken.contains_key(&written) || self.read_checked(written).is_ok();
                        if is_found == is_real {
                            continue;
                        }
                    }
                    let bytes = match pack.read(entry) {
                        Ok(bytes) if sha256(&bytes) == entry.id.0 => bytes,
                        _ if self.read_checked(entry.id).is_ok() => continue,
                        Ok(bytes) => bytes,
                        Err(e) if is_damage(&e) => {
                            lost = true;
                            continue;
                        }
                        Err(e) => return Err(io_error(&pack.path, e)),
                    };
                    new.put(entry.id, Some(entry.time()), &bytes)?;
                }
                Ok(())
            },
        )
        .map_err(|e| e.error)?;
        if lost {
            return Ok(false);
        }
        step("repair: written");
        lock.check()?;
        let deleted = deleting(&pack.path, || fs::remove_file(&pack.path));
        deleted.map_err(|e| io_error(&pack.path, e))?;
        sync_dir(&self.packs_dir())?;
        Ok(true)
    }

    /// Writes object `id`, whatever is in its place, and returns once it is durable. What was there goes
    /// only when the new file is complete.
    pub(super) fn replace_object(&self, id: CommitId, bytes: &[u8], lock: &LockFile) -> Result<()> {
        let path = self.object_path(id);
        let dir = path.parent().expect("objects live in a directory");
        if let Err((at, e)) = try_create_dirs(dir, &self.root.join("objects")) {
            self.check()?;
            return Err(io_error(at, e));
        }
        // A file is replaced by the rename, but a directory has to make way for it.
        let aside = path.with_extension("damaged");
        let clear = || match fs::symlink_metadata(&aside) {
            Ok(_) => fs::remove_dir_all(&aside).map_err(|e| io_error(&aside, e)),
            Err(_) => Ok(()),
        };
        let last = || {
            lock.check()?;
            if path.is_dir() {
                clear()?;
                fs::rename(&path, &aside).map_err(|e| io_error(&path, e))?;
            }
            Ok(())
        };
        match try_write_atomic(&path, bytes, false, None, || Ok(()), last).map_err(|e| e.error)? {
            true => clear(),
            false => Err(io_error(&path, std::io::ErrorKind::IsADirectory.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::tests::{commit, links};
    use super::*;

    /// A line of merges, each of which has lost its other side.
    #[test]
    fn what_refs_have_lost_takes_little_memory() {
        let n = 20_000;
        let (merge, lost) = (|k: u64| commit(2 * k), |k: u64| commit(2 * k + 1));
        let mut found = Found::default();
        for k in 0..n {
            let parent = (k > 0).then(|| merge(k - 1));
            found.intact.insert(merge(k), links(parent, Some(lost(k))));
            found.broken.insert(lost(k), None);
        }
        let refs = [
            ("half".to_string(), merge(n / 2)),
            ("main".to_string(), merge(n - 1)),
            ("root".to_string(), merge(0)),
        ];
        let begun = Instant::now();
        let concerned = found.concerned(&refs, &found.broken).unwrap();
        let took = begun.elapsed();
        for ((name, ids), (expected, n)) in
            concerned
                .iter()
                .zip([("half", n / 2 + 1), ("main", n), ("root", 1)])
        {
            let all: BTreeSet<CommitId> = (0..n).map(lost).collect();
            assert_eq!(name, expected);
            assert!(ids.iter().eq(&all), "{name}: {}", ids.len());
        }
        assert_eq!(concerned.len(), 3);
        // A set of its own for every version would be 200 million elements, 7 GB.
        assert!(took < Duration::from_secs(20), "{took:?}");
    }
}
