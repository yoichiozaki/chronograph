//! Checking what is stored ([`Repository::verify`]) and mending it ([`Repository::repair`]).
//!
//! Everything else trusts that a commit which is there has its whole history: writers stop at the
//! first commit that is stored, and that is what makes them fast. If the disk has lost a file or
//! changed it, that is not true any more, and only a walk over all objects finds it.
//!
//! The links of a damaged object may lead anywhere, so a check ends there. A repair goes on: once the
//! object is mended, its links are known, and what they lead to is checked and mended as well. So it
//! writes a commit before those that it links to, which nothing else does. That makes nothing worse: a
//! ref reaches the commit, so its history was incomplete before, and the next repair begins with a check of
//! everything, too, whatever has stopped this one. No garbage collection runs meanwhile (they share a lock).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::sync::Arc;

use super::files::{
    LockFile, io_error, no_directory, read_retrying, try_create_dirs, try_write_atomic,
};
use super::object::{check_object, encode_object, known_id};
use super::objects::{cyclic, oldest_first};
use super::{COLLECTED_ATTEMPTS, CommitId, Links, MAX_BATCH, Remote, Repository};
use crate::cancel;
use crate::codec::invalid;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::version::contained_until;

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
}

impl VerifyReport {
    /// Whether nothing is missing or damaged.
    pub fn is_ok(&self) -> bool {
        self.missing.is_empty() && self.damaged.is_empty()
    }
}

/// What [`Repository::repair`] has done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepairReport {
    /// The commits whose objects were put back or replaced, sorted.
    pub mended: Vec<CommitId>,
    /// What [`Repository::verify`] finds now: the commits that the source does not have intact, either.
    pub left: VerifyReport,
}

/// What is stored of a commit.
enum State {
    Intact(Links),
    Missing,
    Damaged(String),
}

/// What is known about the commits that were looked at.
#[derive(Clone, Default)]
struct Found {
    intact: HashMap<CommitId, Links>,
    /// `None` if it is missing, otherwise what is wrong with it.
    broken: BTreeMap<CommitId, Option<String>>,
}

impl Found {
    /// Looks at `starts` and all that they lead to, as far as that is not known yet. `each` is called
    /// after every commit.
    fn walk<E: From<Error>>(
        &mut self,
        repo: &Repository,
        starts: impl IntoIterator<Item = CommitId>,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut open: Vec<CommitId> = starts.into_iter().collect();
        while let Some(id) = open.pop() {
            if self.intact.contains_key(&id) || self.broken.contains_key(&id) {
                continue;
            }
            cancel::check();
            match repo.look_at(id)? {
                State::Intact(links) => {
                    self.intact.insert(id, links);
                    open.extend(links.iter());
                }
                State::Missing => {
                    self.broken.insert(id, None);
                }
                State::Damaged(why) => {
                    self.broken.insert(id, Some(why));
                }
            }
            each()?;
        }
        Ok(())
    }

    /// The `broken` commits that each of `refs` leads to, without the refs that lead to none.
    fn concerned(
        &self,
        refs: &[(String, CommitId)],
        broken: &BTreeMap<CommitId, Option<String>>,
    ) -> Result<Vec<(String, Vec<CommitId>)>> {
        let ids: Vec<CommitId> = refs.iter().map(|&(_, id)| id).collect();
        let links = |id| Ok(Some(self.intact.get(&id).copied().unwrap_or_default()));
        // What each commit leads to, if that is anything. Most commits share it with their parents.
        let mut leads: HashMap<CommitId, Arc<BTreeSet<CommitId>>> = HashMap::new();
        for id in oldest_first(&ids, links, cyclic)? {
            let mut all = broken
                .contains_key(&id)
                .then(|| Arc::new(BTreeSet::from([id])));
            for link in self.intact.get(&id).iter().flat_map(|links| links.iter()) {
                let Some(more) = leads.get(&link) else {
                    continue;
                };
                all = Some(match all {
                    Some(all) if Arc::ptr_eq(&all, more) || more.is_subset(&all) => all,
                    Some(all) if !all.is_subset(more) => Arc::new(&*all | &**more),
                    _ => more.clone(),
                });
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
    ) -> VerifyReport {
        let mut report = VerifyReport {
            intact: self.intact.len(),
            refs,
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

    /// The report about all refs, which were `refs` when this was found.
    fn of_refs<E: From<Error>>(
        mut self,
        repo: &Repository,
        mut refs: Vec<(String, CommitId)>,
        each: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<VerifyReport, E> {
        for _ in 0..COLLECTED_ATTEMPTS {
            if self.broken.is_empty() {
                break;
            }
            // If a ref has let go of a commit, a collection may have deleted it since.
            let now = repo.refs()?;
            if now == refs {
                break;
            }
            refs = now;
            let again = std::mem::take(&mut self.broken).into_keys();
            self.walk(repo, again.chain(refs.iter().map(|r| r.1)), each)?;
        }
        let mut broken = std::mem::take(&mut self.broken);
        let concerned = self.concerned(&refs, &broken)?;
        let needed: BTreeSet<CommitId> = concerned.iter().flat_map(|r| r.1.clone()).collect();
        broken.retain(|id, _| needed.contains(id));
        Ok(self.report(broken, concerned))
    }
}

/// Whether the error of the system says that the disk cannot give back what was written.
fn is_lost(raw_os_error: Option<i32>) -> bool {
    let codes: &[i32] = if cfg!(windows) {
        &[23, 1117, 1392] // ERROR_CRC, ERROR_IO_DEVICE, ERROR_FILE_CORRUPT
    } else {
        &[5] // EIO
    };
    raw_os_error.is_some_and(|code| codes.contains(&code))
}

/// Takes an object that was read from the source of a repair.
type Put<'a> = dyn FnMut(CommitId, Vec<u8>) -> Result<()> + 'a;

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
    /// soon as the object is mended. An object can be intact and still not follow its parent, if a
    /// program has forged it: only [`Repository::load`] tries that.
    ///
    /// Others can read and write meanwhile. `Io` if an object cannot be read for a reason that says
    /// nothing about its content (a missing right, for example), and the error of [`Repository::refs`] if a ref
    /// is damaged. A `commit` that is not stored is one that is missing.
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
        let mut found = Found::default();
        let Some(commit) = commit else {
            let refs = self.refs()?;
            found.walk(self, refs.iter().map(|r| r.1), &mut each)?;
            return found.of_refs(self, refs, &mut each);
        };
        found.walk(self, [commit], &mut each)?;
        let broken = found.broken.clone();
        if broken.is_empty() {
            return Ok(found.report(broken, Vec::new()));
        }
        // Which refs lead there is only known after a look at their histories.
        let refs = self.refs()?;
        let mut all = found.clone();
        all.walk(self, refs.iter().map(|r| r.1), &mut each)?;
        let refs = all.concerned(&refs, &broken)?;
        Ok(found.report(broken, refs))
    }

    /// Puts back what [`Repository::verify`] finds missing or damaged on the histories of the refs, as
    /// far as `source` has it, another repository or a [`crate::RemoteRepository`]. (For a version in
    /// memory see [`Repository::repair_from`].) Every object is checked before it is
    /// written, and what it links to is checked and mended then, too. The file of a damaged object is replaced in
    /// one step, so it is there until the good one is. `source` may be damaged itself, in other places.
    /// It does not need to have the same refs, and no ref moves.
    ///
    /// Readers and writers can go on meanwhile. A repair keeps garbage collections and other repairs
    /// waiting, and waits for them: `Locked` after the lock timeout, as for [`Repository::gc`]. One that fails or is
    /// stopped has mended a part, and the next one does the rest.
    pub fn repair<R: Remote + ?Sized>(&self, source: &R) -> Result<RepairReport> {
        self.repair_with(|ids, put| read_from(source, ids, put))
    }

    /// [`Repository::repair`] with the commits that `snapshot` contains as the source.
    pub fn repair_from(&self, snapshot: &Snapshot) -> Result<RepairReport> {
        snapshot.commit_id();
        let mut versions = None;
        self.repair_with(|ids, put| {
            let versions = versions.get_or_insert_with(|| {
                let all = contained_until(&snapshot.inner.meta, |_| false);
                let all = all.into_iter().map(|meta| (known_id(meta), meta));
                all.collect::<HashMap<_, _>>()
            });
            for id in ids {
                if let Some(meta) = versions.get(id) {
                    put(*id, encode_object(snapshot, meta))?;
                }
            }
            Ok(())
        })
    }

    fn repair_with(
        &self,
        mut read: impl FnMut(&[CommitId], &mut Put<'_>) -> Result<()>,
    ) -> Result<RepairReport> {
        let lock = LockFile::acquire(self.root.join("gc.lock"), self.lock_timeout)?;
        let lock = lock.ok_or_else(|| no_directory(&self.root))?;
        let mut each = || Ok::<_, Error>(());
        let refs = self.refs()?;
        let mut found = Found::default();
        found.walk(self, refs.iter().map(|r| r.1), &mut each)?;
        let mut mended = BTreeSet::new();
        let mut asked = BTreeSet::new();
        loop {
            let open = found.broken.keys().filter(|id| !asked.contains(*id));
            let wanted: Vec<CommitId> = open.take(MAX_BATCH).copied().collect();
            if wanted.is_empty() {
                break;
            }
            read(&wanted, &mut |id, bytes| {
                cancel::check();
                // What is damaged there, too, is no help.
                if check_object(id, &bytes).is_ok() {
                    self.replace_object(id, &bytes, &lock)?;
                    found.broken.remove(&id);
                    mended.insert(id);
                    found.walk(self, [id], &mut each)?;
                }
                Ok(())
            })?;
            asked.extend(wanted);
        }
        Ok(RepairReport {
            mended: mended.into_iter().collect(),
            left: found.of_refs(self, refs, &mut each)?,
        })
    }

    fn look_at(&self, id: CommitId) -> Result<State> {
        Ok(match self.find_object(id, read_retrying) {
            Ok(bytes) => match check_object(id, &bytes) {
                Ok(links) => State::Intact(links),
                Err(Error::InvalidFormat(why)) => State::Damaged(why),
                Err(e) => State::Damaged(e.to_string()),
            },
            Err(Error::CommitNotFound(_)) => State::Missing,
            Err(Error::Io { .. }) if self.object_path(id).is_dir() => {
                State::Damaged(format!("a directory is in the place of commit object {id}"))
            }
            Err(Error::Io {
                message,
                raw_os_error,
                ..
            }) if is_lost(raw_os_error) => {
                State::Damaged(format!("commit object {id} cannot be read: {message}"))
            }
            Err(e) => return Err(e),
        })
    }

    /// Writes object `id`, whatever is in its place, and returns once it is durable. What was there goes
    /// only when the new file is complete.
    fn replace_object(&self, id: CommitId, bytes: &[u8], lock: &LockFile) -> Result<()> {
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
        match try_write_atomic(&path, bytes, false, || Ok(()), last).map_err(|e| e.error)? {
            true => clear(),
            false => Err(io_error(&path, std::io::ErrorKind::IsADirectory.into())),
        }
    }
}
