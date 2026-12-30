//! Moving old commits into packs, and joining packs ([`Repository::pack`]).
//!
//! The order of the steps is what makes this safe while others read and write, and wherever it stops: the new pack
//! is durable before anything that it holds is deleted elsewhere. A garbage collection cannot run
//! meanwhile (they share a lock), so nobody else deletes what this relies on. Readers that find a file or
//! a pack gone look again and find the new pack.
//!
//! Only the age of a commit could get lost: [`Repository::store`] may set the time of a file after it was read
//! here. So every file is moved away first, and its time read after that. Whoever has it open then notices that
//! it is gone and stores the object once more (see [`Repository::touch`]).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::copies::Copies;
use super::files::{
    LockFile, deleting, io_error, is_damage, no_directory, read_retrying, retrying, sync_dir,
};
use super::gc::{Held, Progress, is_young, observe, step, telling, time_and_size};
use super::object::{links_in, read_header, sha256};
use super::objects::{cyclic, oldest_first};
use super::pack::{Entry, Pack, PackList};
use super::{CommitId, Repository};
use crate::cancel::{self, Aside};
use crate::error::{Error, Result};

/// What [`Repository::pack`] leaves as it is.
///
/// ```
/// use std::time::Duration;
/// use chronograph_core::PackOptions;
///
/// assert_eq!(PackOptions::new().min_age, Duration::from_secs(3600));
/// assert_eq!(PackOptions::new().with_min_age(Duration::ZERO).min_age, Duration::ZERO);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackOptions {
    /// How long ago a commit must have been stored to be moved into a pack. One hour unless
    /// chosen otherwise.
    pub min_age: Duration,
}

impl Default for PackOptions {
    fn default() -> Self {
        PackOptions {
            min_age: Duration::from_secs(3600),
        }
    }
}

impl PackOptions {
    /// A minimum age of one hour.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with another minimum age.
    pub fn with_min_age(mut self, min_age: Duration) -> Self {
        self.min_age = min_age;
        self
    }
}

/// What [`Repository::pack`] has done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackReport {
    /// The number of commits that had a file of their own and are in a pack now.
    pub packed: usize,
    /// The number of packs that were joined into the new one.
    pub joined: usize,
    /// The number of packs that there are now.
    pub packs: usize,
    /// The number of files that could not be deleted although all that they hold is in packs, because somebody
    /// has them open, for example. The next run tries that again.
    pub left: usize,
}

/// The packs that can be joined. One that is damaged is left to a repair.
fn smallest_first(packs: &PackList) -> Vec<&Pack> {
    let mut packs: Vec<&Pack> = (packs.outside())
        .filter(|pack| pack.damage().is_none())
        .collect();
    packs.sort_by_key(|pack| pack.len());
    packs
}

/// The packs that are still there although another one says that it has all their objects with no earlier times,
/// and that one: somebody has written them anew and could not delete them.
fn left_over(packs: &PackList) -> Vec<(&Pack, &Pack)> {
    let packs = smallest_first(packs);
    let left = packs.iter().enumerate().filter_map(|(i, &pack)| {
        // (Of two that are equal, one stays.)
        let mut larger = packs[i + 1..].iter();
        let new = larger.find(|new| {
            let is_there = |old: Entry| new.find(old.id).is_some_and(|at| at.time() >= old.time());
            pack.entries().all(is_there)
        })?;
        Some((pack, *new))
    });
    left.collect()
}

/// The packs to join when `files` objects are packed: so many that every one that stays holds more objects
/// than all smaller ones together. Then every pack is more than twice as large as the next but one, and an
/// object is copied only when its pack becomes at least twice as large. `left_over` do not count. A pack whose
/// objects are all in another one although it is not among them is joined with that one.
fn to_join<'a>(packs: &'a PackList, files: usize, left_over: &[&Pack]) -> Vec<&'a Pack> {
    let mut packs = smallest_first(packs);
    packs.retain(|pack| !left_over.iter().any(|left| std::ptr::eq(*left, *pack)));
    let (mut smaller, mut join) = (files, 0);
    for (i, pack) in packs.iter().enumerate() {
        if pack.len() <= smaller || packs[..i].iter().any(|small| pack.has_all_of(small)) {
            join = i + 1;
        }
        smaller += pack.len();
    }
    packs.truncate(join);
    packs
}

/// An object to be packed.
#[derive(Default)]
struct Source {
    /// When it was last stored, as the latest of its copies says.
    time: Option<SystemTime>,
    /// The time of its file, if it has one.
    file: Option<SystemTime>,
    /// Its copies: which pack, and where.
    packed: Vec<(usize, Entry)>,
}

fn delete(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    super::tests::may_delete(path)?;
    fs::remove_file(path)
}

/// Deletes the file at `path`. If somebody has it open, it waits for that `patiently` or gives up at once: where
/// one file cannot be deleted, thousands may be the same, and the wait is long.
fn delete_in_time(path: &Path, patiently: bool) -> io::Result<()> {
    match patiently {
        true => deleting(path, || delete(path)),
        false => delete(path),
    }
}

impl Repository {
    /// Moves the commits that have files of their own into a pack, and joins packs so that their number
    /// stays small: logarithmic in the number of commits. Nothing else changes, neither a commit ID nor
    /// what any other function returns, except that reading, copying and collecting a long history take
    /// much less time. [`Repository::store`] and the transfers between repositories write packs
    /// themselves when they store many commits at once. So this is for histories that grow by a few
    /// commits at a time: call it now and then, like [`Repository::gc`].
    ///
    /// Commits younger than [`PackOptions::min_age`] keep their files. The age is measured as for a
    /// garbage collection, and a commit keeps it in a pack. A commit whose file is damaged keeps
    /// it, too, for [`Repository::repair`] to mend.
    ///
    /// Readers and writers can go on meanwhile, in this and in other processes. If this fails or is
    /// interrupted, everything is still there. A file that cannot be deleted is counted
    /// ([`PackReport::left`]) and is no error. It shares its lock with garbage collections and repairs:
    /// `Locked` after the lock timeout. From the first pack on, versions of this library before 0.5
    /// refuse the repository.
    ///
    /// ```
    /// use std::time::Duration;
    /// use chronograph_core::{Graph, PackOptions, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-pack-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// let mut tip = repo.publish("main", &Graph::directed().commit("root"), None)?;
    /// for day in 1..10 {
    ///     tip = repo.publish("main", &tip.branch().commit(&format!("day {day}")), None)?;
    /// }
    /// let report = repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))?;
    /// assert_eq!((report.packed, report.packs), (10, 1));
    /// assert_eq!(Repository::open(&dir)?.checkout("main")?.commit_id(), tip.commit_id());
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn pack(&self, options: &PackOptions) -> Result<PackReport> {
        self.pack_with(options, |_| Ok::<_, Error>(()))
    }

    /// [`Repository::pack`], which calls `progress` with the number of commits that it has written into a new
    /// pack, after each of them. Its error ends the call.
    pub fn pack_with<E: From<Error>>(
        &self,
        options: &PackOptions,
        progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<PackReport, E> {
        telling(progress, |each| self.pack_in(options, each))
    }

    fn pack_in(&self, options: &PackOptions, each: &mut Progress<'_>) -> Result<PackReport> {
        let lock = LockFile::acquire(self.root.join("gc.lock"), self.lock_timeout)?;
        let lock = lock.ok_or_else(|| no_directory(&self.root))?;
        self.check()?;
        let now = time_and_size(&lock.0)?.map_or_else(SystemTime::now, |(now, _)| now);
        self.forget_packs();
        let mut files = HashMap::new();
        for (id, (time, _)) in self.stored(Repository::object_path)? {
            if !is_young(now, time, options.min_age) {
                files.insert(id, time);
            }
        }
        step("pack: listed");
        let mut held = Held::new(&lock);
        // What another one has moved and could not delete.
        let trash = self.stored(Repository::trash_path)?;
        let packs = self.current_packs()?;
        if !packs.is_empty() {
            sync_dir(&self.packs_dir())?;
        }
        let (mut left, mut packed) = (0, 0);
        for id in trash.into_keys() {
            if let Some(time) = packs.intact_since(id) {
                step("pack: delete");
                held.check()?;
                left += usize::from(!self.delete_trash(id, time, left == 0)?);
            }
        }
        // Files that such a run has left, and damaged ones, are in a pack already.
        for (id, time) in files.clone() {
            if let Some(since) = packs.intact_since(id)
                && (since >= time || Copies::new(self, id).is_file_damaged())
            {
                step("pack: delete");
                held.check()?;
                match self.delete_file(id, since, left == 0)? {
                    true => packed += 1,
                    false => left += 1,
                }
                // (With a later time, the commit gets an intact file.)
                if since >= time || !self.object_path(id).is_file() {
                    files.remove(&id);
                }
            }
        }
        let mut report = self.pack_files(files, &mut held, each)?;
        report.packed += packed;
        report.left += left;
        Ok(report)
    }

    /// Joins packs if there are too many and nobody holds the lock. If that fails, all is as well as before.
    pub(super) fn join_packs(&self) {
        let too_many = || {
            self.current_packs().is_ok_and(|packs| {
                let left: Vec<&Pack> = left_over(&packs).iter().map(|l| l.0).collect();
                !to_join(&packs, 0, &left).is_empty()
            })
        };
        if too_many()
            && let Ok(Some(lock)) = LockFile::acquire(self.root.join("gc.lock"), Duration::ZERO)
        {
            let _ = self.pack_files(HashMap::new(), &mut Held::new(&lock), &mut || Ok(()));
        }
    }

    /// A debug build with `CHRONOGRAPH_TEST_PACKS` in its environment packs after every write, so that the
    /// tests of everything else run with packs, too.
    pub(super) fn pack_for_a_test(&self) {
        if cfg!(all(debug_assertions, not(test)))
            && std::env::var_os("CHRONOGRAPH_TEST_PACKS").is_some()
            && let Ok(Some(lock)) = LockFile::acquire(self.root.join("gc.lock"), Duration::ZERO)
            && let Ok(files) = self.stored(Repository::object_path)
        {
            let files = files.into_iter().map(|(id, (time, _))| (id, time));
            let packed = self.pack_files(files.collect(), &mut Held::new(&lock), &mut || Ok(()));
            packed.expect("nothing keeps a test from packing");
        }
    }

    /// The packs among `packs` that an earlier run has joined and could not delete. It tries that again, but
    /// waits for nobody. Another pack holds all their objects intact.
    fn delete_left_over<'a>(
        &self,
        packs: &'a PackList,
        held: &mut Held<'_>,
        failed: &mut usize,
    ) -> Result<Vec<&'a Pack>> {
        let mut left = Vec::new();
        for (pack, new) in left_over(packs) {
            let is_intact = |old: Entry| {
                cancel::check();
                new.find(old.id)
                    .is_some_and(|at| new.read_intact(at).is_some())
            };
            // (Otherwise the two are joined, which takes the intact copy of each object.)
            if !pack.entries().all(is_intact) {
                continue;
            }
            sync_dir(&self.packs_dir())?;
            step("pack: delete");
            held.check()?;
            match delete(&pack.path) {
                Ok(()) => observe(false, &pack.path),
                Err(_) => *failed += 1,
            }
            left.push(pack);
        }
        Ok(left)
    }

    /// Writes `files`, objects with the times of their files, and what is in the packs to be joined into a
    /// new pack, and then deletes them.
    pub(super) fn pack_files(
        &self,
        files: HashMap<CommitId, SystemTime>,
        held: &mut Held<'_>,
        each: &mut Progress<'_>,
    ) -> Result<PackReport> {
        let packs = self.current_packs()?;
        let mut report = PackReport::default();
        let left_over = self.delete_left_over(&packs, held, &mut report.left)?;
        let joined = to_join(&packs, files.len(), &left_over);
        if !files.is_empty() || !joined.is_empty() {
            let (order, sources) = self.in_order(&files, &joined);
            // The files that are in the new pack.
            let mut done = Vec::new();
            let written = self.write_pack(
                || Ok(()),
                |pack| {
                    done.clear();
                    for id in &order {
                        let source = &sources[id];
                        if let Some(bytes) = self.read_source(*id, source, &joined)? {
                            pack.put(*id, source.time, &bytes)?;
                            each()?;
                            done.extend(source.file.map(|time| (*id, time)));
                        }
                    }
                    Ok(())
                },
            );
            let written = written.map_err(|e| e.error)?;
            step("pack: written");
            if written {
                for &(id, time) in &done {
                    step("pack: delete");
                    held.check()?;
                    if !self.delete_file(id, time, report.left == 0)? {
                        report.left += 1;
                    }
                }
                for pack in &joined {
                    step("pack: delete");
                    held.check()?;
                    match delete_in_time(&pack.path, report.left == 0) {
                        Ok(()) => observe(false, &pack.path),
                        Err(_) => report.left += 1,
                    }
                }
                (report.packed, report.joined) = (done.len(), joined.len());
            }
        }
        report.packs = self.current_packs()?.outside().count();
        Ok(report)
    }

    /// The objects among `files` and in `joined`, each after those that it links to, and where they are.
    fn in_order(
        &self,
        files: &HashMap<CommitId, SystemTime>,
        joined: &[&Pack],
    ) -> (Vec<CommitId>, HashMap<CommitId, Source>) {
        let mut sources: HashMap<CommitId, Source> = HashMap::new();
        let mut starts = Vec::new();
        for (i, pack) in joined.iter().enumerate() {
            for entry in pack.oldest_first() {
                let source = sources.entry(entry.id).or_default();
                source.time = source.time.max(Some(entry.time()));
                source.packed.push((i, entry));
                starts.push(entry.id);
            }
        }
        let mut new: Vec<(SystemTime, CommitId)> = files.iter().map(|(&id, &t)| (t, id)).collect();
        new.sort_unstable();
        for (time, id) in new {
            let source = sources.entry(id).or_default();
            source.time = source.time.max(Some(time));
            source.file = Some(time);
            starts.push(id);
        }
        let links = |id: CommitId| {
            let Some(source) = sources.get(&id) else {
                return Ok(None);
            };
            let header = match source.packed.first() {
                Some(&(i, entry)) => joined[i].read_header(entry),
                None => read_header(&self.object_path(id)),
            };
            // (What a damaged object links to does not matter: nobody can make it.)
            let links = header.ok().and_then(|header| links_in(id, &header).ok());
            Ok(Some(links.unwrap_or_default()))
        };
        let order = oldest_first(&starts, links, cyclic).unwrap_or_else(|_| {
            let mut listed = std::collections::HashSet::new();
            starts
                .iter()
                .copied()
                .filter(|id| listed.insert(*id))
                .collect()
        });
        (order, sources)
    }

    /// The bytes of an object for the new pack, from an intact copy if there is one. A damaged one stays
    /// what it is: `None` for a file, which is not packed, but what is in a pack moves on.
    fn read_source(
        &self,
        id: CommitId,
        source: &Source,
        joined: &[&Pack],
    ) -> Result<Option<Vec<u8>>> {
        let mut damaged = None;
        for &(i, entry) in &source.packed {
            match joined[i].read(entry) {
                Ok(bytes) if sha256(&bytes) == id.0 => return Ok(Some(bytes)),
                Ok(bytes) => damaged = Some(bytes),
                Err(e) => return Err(io_error(&joined[i].path, e)),
            }
        }
        if source.file.is_some() {
            let path = self.object_path(id);
            match read_retrying(&path) {
                Ok(bytes) if sha256(&bytes) == id.0 => return Ok(Some(bytes)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound || is_damage(&e) => {}
                Err(e) => return Err(io_error(&path, e)),
            }
        }
        Ok(damaged)
    }

    /// Deletes the file of object `id`, which is in a pack by now with `time`. If somebody has renewed
    /// that since, the object gets a new file. `false` if the file cannot be deleted; `patiently` waits for
    /// others that have it open.
    fn delete_file(&self, id: CommitId, time: SystemTime, patiently: bool) -> Result<bool> {
        let _finish = Aside::new();
        let (from, to) = (self.object_path(id), self.trash_path(id));
        let moved = match patiently {
            true => retrying(&from, || fs::rename(&from, &to)),
            false => fs::rename(&from, &to),
        };
        match moved {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(_) => return Ok(false),
            Ok(()) => {}
        }
        observe(true, &to);
        step("pack: moved");
        self.delete_trash(id, time, patiently)
    }

    /// Deletes the file of object `id` in the trash, which is in a pack by now with `time`. The
    /// rest is as for [`Repository::delete_file`].
    fn delete_trash(&self, id: CommitId, time: SystemTime, patiently: bool) -> Result<bool> {
        let _finish = Aside::new();
        let to = self.trash_path(id);
        if let Some((now, _)) = time_and_size(&to)?
            && now > time
        {
            self.keep_time(id, now)?;
        }
        step("pack: compared");
        match delete_in_time(&to, patiently) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Ok(false),
            Ok(()) => observe(false, &to),
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};
    use std::path::PathBuf;

    use super::super::GcOptions;
    use super::super::gc::tests::*;
    use super::super::objects::PACKED_AT_ONCE;
    use super::super::tests::{TempDir, undeletable};
    use super::*;
    use crate::error::Error;
    use crate::graph::Graph;

    const HOUR: Duration = Duration::from_secs(3600);

    fn pack(repo: &Repository) -> Result<PackReport> {
        repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))
    }

    /// Adds as many files as the pack of a packed scene has commits, so that it is joined. They are young.
    fn add_files(repo: &Repository, scene: &Scene) {
        let mut tip = scene.next.clone();
        repo.store(&tip).unwrap();
        for i in 0..3 {
            tip = tip.branch().commit(&format!("file {i}"));
            repo.store(&tip).unwrap();
        }
    }

    fn intact(repo: &Repository, stored: &HashSet<CommitId>, context: &str) {
        let repo = open(repo);
        for &id in stored {
            repo.load(id).unwrap_or_else(|e| panic!("{context}: {e}"));
            let found = repo.verify_with(Some(id), |_| Ok::<_, Error>(())).unwrap();
            assert!(found.is_ok(), "{context}: {id}: {found:?}");
        }
    }

    #[test]
    fn an_interrupted_packing_loses_nothing_and_the_next_one_ends_it() {
        let mut scene = Scene::new("pack-crash");
        for packed in [false, true] {
            scene.packed = packed;
            for at in 0.. {
                let repo = scene.repository();
                if packed {
                    add_files(&repo, &scene);
                }
                let stored = outside(&repo);
                let crashed = crash(at, || assert!(pack(&open(&repo)).is_ok()));
                let context = format!("step {at}, packed: {packed}");
                intact(&repo, &stored, &context);
                // (Each pack holds more than all smaller ones: 8, 4 and 3 commits.)
                assert!(pack(&repo).unwrap().packs <= 3, "{context}");
                assert_eq!(outside(&repo), stored, "{context}");
                assert!(repo.stored(Repository::object_path).unwrap().is_empty());
                intact(&repo, &stored, &context);
                // Every commit has kept its age.
                let report = collect(&repo, HOUR);
                let (recent, removed) = if packed { (6, 0) } else { (0, 2) };
                assert_eq!((report.recent, report.removed.len()), (recent, removed));
                check(&repo, &context);
                if !crashed {
                    assert!(at > 10, "{at}");
                    break;
                }
            }
        }
    }

    /// A dry run says what the collection does, also about what an interrupted packing has left in the trash.
    #[test]
    fn a_preview_after_an_interrupted_packing_is_right() {
        let both = |repo: &Repository, min_age: Duration, context: &str| {
            let options = GcOptions::new().with_min_age(min_age);
            let mut preview = open(repo).gc(&options.clone().with_dry_run(true)).unwrap();
            preview.dry_run = false;
            let report = open(repo).gc(&options).unwrap();
            assert_eq!(preview, report, "{context}");
            report
        };
        let mut scene = Scene::new("pack-preview");
        for at in 0.. {
            let repo = scene.repository();
            let crashed = crash(at, || assert!(pack(&open(&repo)).is_ok()));
            both(&repo, HOUR, &format!("step {at}"));
            if !crashed {
                break;
            }
        }
        // The file was used after the pack was written.
        scene.packed = true;
        let old = scene.old.commit_id();
        for (min_age, recent) in [(HOUR, 0), (HOUR * 7 / 4, 2)] {
            let repo = scene.repository();
            let trash = repo.trash_path(old);
            fs::create_dir_all(trash.parent().unwrap()).unwrap();
            fs::write(&trash, repo.read_checked(old).unwrap()).unwrap();
            set_age(&trash, HOUR * 3 / 2);
            for _ in 0..2 {
                assert_eq!(both(&repo, min_age, "used").recent, recent);
            }
        }
    }

    fn only_pack(repo: &Repository) -> PathBuf {
        let packs = repo.current_packs().unwrap();
        assert_eq!(packs.len(), 1);
        packs[0].path.clone()
    }

    /// One file that cannot be deleted does not stop the others, and is not packed again. A damaged file goes, too,
    /// if a pack has its commit.
    #[test]
    fn packing_goes_on_when_a_file_cannot_be_deleted() {
        let mut scene = Scene::new("pack-goes-on");
        scene.packed = false;
        let repo = scene.repository();
        let trash = repo.trash_path(scene.old.commit_id());
        let report = undeletable(&trash, || pack(&repo).unwrap());
        assert_eq!((report.left, report.packs), (1, 1));
        assert!(repo.stored(Repository::object_path).unwrap().is_empty());
        let packed = only_pack(&repo);
        let object = repo.object_path(scene.old.commit_id());
        fs::write(&object, "damaged").unwrap();
        set_age(&object, HOUR * 24 * 365);
        let report = pack(&repo).unwrap();
        assert_eq!((report.left, report.packs), (0, 1));
        assert_eq!(only_pack(&repo), packed);
        assert!(!object.exists() && !trash.exists());
        assert!(repo.verify_all().unwrap().is_ok());
    }

    /// What is there after a file could not be deleted, because on Windows somebody has it open.
    #[test]
    fn what_could_not_be_deleted_is_deleted_by_the_next_run() {
        let mut scene = Scene::new("pack-left");
        scene.packed = true;
        // A pack that was joined.
        let repo = scene.repository();
        add_files(&repo, &scene);
        let stored = outside(&repo);
        let old = only_pack(&repo);
        let bytes = fs::read(&old).unwrap();
        assert_eq!(pack(&repo).unwrap().packs, 1);
        let new = only_pack(&repo);
        fs::write(&old, bytes).unwrap();
        intact(&repo, &stored, "joined");
        assert_eq!(collect(&repo, HOUR).removed, []);
        let report = pack(&open(&repo)).unwrap();
        assert_eq!((report.packed, report.joined, report.packs), (0, 0, 1));
        assert_eq!(only_pack(&repo), new);
        intact(&repo, &stored, "joined");
        check(&repo, "joined");

        // A pack that a collection has written anew.
        let repo = scene.repository();
        let old = only_pack(&repo);
        let bytes = fs::read(&old).unwrap();
        assert_eq!(collect(&repo, Duration::ZERO).removed.len(), 2);
        let new = only_pack(&repo);
        fs::write(&old, bytes).unwrap();
        assert_eq!(collect(&open(&repo), Duration::ZERO).removed.len(), 2);
        assert_eq!(only_pack(&repo), new);
        check(&repo, "collected");

        // One that a repair has.
        let repo = scene.repository();
        let old = only_pack(&repo);
        let mut bytes = fs::read(&old).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&old, &bytes).unwrap();
        assert_eq!(repo.repair(&repo).unwrap().files.len(), 1);
        let new = only_pack(&repo);
        fs::write(&old, bytes).unwrap();
        assert_eq!(open(&repo).repair(&repo).unwrap().files.len(), 1);
        assert_eq!(only_pack(&repo), new);
        check(&repo, "mended");

        // The file of a commit that was packed, which somebody has used since.
        scene.packed = false;
        let repo = scene.repository();
        let id = scene.old.commit_id();
        let bytes = fs::read(repo.object_path(id)).unwrap();
        assert_eq!(pack(&repo).unwrap().packed, 4);
        fs::write(repo.trash_path(id), bytes).unwrap();
        assert_eq!(pack(&open(&repo)).unwrap().packed, 0);
        assert!(repo.stored(Repository::trash_path).unwrap().is_empty());
        assert_eq!(collect(&repo, HOUR).recent, 2); // With its parent.
        check(&repo, "packed");
    }

    /// What is in an old pack that somebody keeps from being deleted is not written again. When he lets it go, it
    /// goes.
    #[test]
    fn a_pack_that_cannot_be_deleted_costs_nothing() {
        let mut line = vec![Graph::directed().commit("root")];
        while line.len() < 4 * PACKED_AT_ONCE {
            let mut next = line[line.len() - 1].branch();
            line.push(next.commit(&format!("{}", line.len())));
        }
        let tmp = TempDir::new("pack-kept");
        let repo = Repository::init(&tmp.0).unwrap();
        let names = || -> BTreeSet<PathBuf> {
            let packs = open(&repo).current_packs().unwrap();
            packs.iter().map(|pack| pack.path.clone()).collect()
        };
        let store = |n: usize| repo.store(&line[n * PACKED_AT_ONCE - 1]).unwrap();
        store(1);
        let old = only_pack(&repo);
        let kept = fs::read(&old).unwrap();
        undeletable(&old, || {
            store(2); // Joined with the old one, which has the same size.
            let joined = names();
            assert_eq!(joined.len(), 2);
            assert!(joined.contains(&old));
            store(3);
            let all = names();
            assert_eq!(all.len(), 3);
            assert!(all.is_superset(&joined), "nothing is written again");
            for _ in 0..2 {
                let report = pack(&repo).unwrap();
                assert_eq!((report.packed, report.joined, report.packs), (0, 0, 3));
                assert_eq!(names(), all);
            }
            intact(&repo, &outside(&repo), "kept");
        });
        assert_eq!(pack(&repo).unwrap().packs, 2);
        let new = names();
        assert!(!new.contains(&old));
        intact(&repo, &outside(&repo), "deleted");

        // If the other pack is damaged, the old one may have the last intact copy. So they are joined.
        fs::write(&old, kept).unwrap();
        let packs = open(&repo).current_packs().unwrap();
        let root = line[0].commit_id();
        let (pack_of_root, at) = packs
            .copies(root)
            .into_iter()
            .find(|copy| copy.0.path != old)
            .unwrap();
        let bytes = pack_of_root.read(at).unwrap();
        let mut damaged = fs::read(&pack_of_root.path).unwrap();
        let place = damaged.windows(bytes.len()).position(|w| w == bytes);
        damaged[place.unwrap() + bytes.len() - 1] ^= 1;
        fs::write(&pack_of_root.path, damaged).unwrap();
        assert_eq!(pack(&open(&repo)).unwrap().joined, 3);
        assert!(open(&repo).verify(None).unwrap().is_ok());
        assert!(open(&repo).load(store(3)).is_ok());
    }

    /// Somebody who has the old pack open as this library does is in nobody's way. Somebody who does not
    /// allow it to be deleted is waited for, and then the old pack stays until the next run.
    #[test]
    fn a_pack_that_is_open_is_deleted_as_soon_as_it_can_be() {
        let mut scene = Scene::new("pack-open");
        scene.packed = true;
        let repo = scene.repository();
        add_files(&repo, &scene);
        let old = only_pack(&repo);
        let reading = fs::File::open(&old).unwrap();
        assert_eq!(pack(&repo).unwrap().packs, 1);
        let old = only_pack(&repo);
        let moving = fs::File::open(&old).unwrap();
        assert_eq!(collect(&repo, Duration::ZERO).removed.len(), 6);
        assert_ne!(only_pack(&repo), old);
        drop((reading, moving));
        check(&repo, "shared");

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            let keep = |path: &std::path::Path| {
                let mut options = fs::OpenOptions::new();
                let options = options.read(true).share_mode(FILE_SHARE_READ);
                options.open(path).unwrap()
            };
            let repo = scene.repository();
            add_files(&repo, &scene);
            let stored = outside(&repo);
            let scanning = keep(&only_pack(&repo));
            assert_eq!(pack(&repo).unwrap().packs, 2);
            intact(&repo, &stored, "kept from packing");
            drop(scanning);
            assert_eq!(pack(&repo).unwrap().packs, 1);
            intact(&repo, &stored, "packed");

            let scanning = keep(&only_pack(&repo));
            let options = crate::GcOptions::new().with_min_age(Duration::ZERO);
            assert!(matches!(repo.gc(&options), Err(Error::Io { .. })));
            intact(&repo, &stored, "kept from collecting");
            drop(scanning);
            assert_eq!(collect(&repo, Duration::ZERO).removed.len(), 6);
            check(&repo, "collected");
        }
    }

    #[test]
    fn an_interrupted_repair_of_a_pack_loses_nothing_and_the_next_one_ends_it() {
        let mut scene = Scene::new("pack-repair");
        scene.packed = true;
        let source = open(&scene.repository());
        source
            .update_ref("old", Some(scene.old.commit_id()), None)
            .unwrap();
        for at in 0.. {
            let repo = scene.repository();
            repo.update_ref("old", Some(scene.old.commit_id()), None)
                .unwrap();
            let packs = repo.current_packs().unwrap();
            let entry = packs[0].oldest_first()[1];
            let mut bytes = fs::read(&packs[0].path).unwrap();
            let text = packs[0].read(entry).unwrap();
            let place = bytes.windows(text.len()).position(|w| w == text).unwrap();
            bytes[place + text.len() - 1] ^= 1;
            fs::write(&packs[0].path, bytes).unwrap();
            let verify = || {
                open(&repo)
                    .verify_with(None, |_| Ok::<_, Error>(()))
                    .unwrap()
            };
            let found = verify();
            assert_eq!(found.damaged.len(), 1, "{found:?}");
            let crashed = crash(at, || drop(open(&repo).repair(&source).unwrap()));
            let found = verify();
            assert!(
                found.missing.is_empty() && found.damaged.len() <= 1,
                "step {at}: {found:?}"
            );
            let left = open(&repo).repair(&source).unwrap().left;
            assert!(left.is_ok() && verify().is_ok(), "step {at}: {left:?}");
            collect(&repo, Duration::ZERO); // The temporary file of the interrupted one.
            check(&repo, &format!("step {at}"));
            if !crashed {
                assert!(at > 5, "{at}");
                break;
            }
        }
    }

    /// Packs against `writer` in every order in which the turn passes at most twice, with files alone
    /// and with a pack to be joined.
    fn beside(
        tag: &str,
        writer: fn(&Repository, &Scene) -> Result<()>,
        outcome: fn(&Repository, &Scene, Result<()>, &str),
    ) {
        let mut scene = Scene::new(tag);
        for packed in [false, true] {
            scene.packed = packed;
            let prepare = if packed { add_files } else { |_: &_, _: &_| {} };
            let packing = |repo: &Repository| pack(repo).map(drop);
            in_every_order_with(&mut scene, &packing, prepare, writer, outcome);
        }
    }

    #[test]
    fn a_commit_that_is_stored_while_it_is_packed_counts_as_new() {
        beside(
            "pack-store",
            |repo, scene| repo.store(&scene.old).map(drop),
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                let repo = open(repo);
                let young = if scene.packed { 6 } else { 2 };
                assert_eq!(collect(&repo, HOUR).recent, young, "{context}");
                repo.load(scene.old.commit_id()).unwrap();
            },
        );
    }

    #[test]
    fn refs_get_commits_that_are_being_packed() {
        beside(
            "pack-fetch",
            |repo, scene| repo.pull(&scene.other, "trial").map(drop),
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                holds(repo, "trial", scene.next.commit_id(), context);
            },
        );
        beside(
            "pack-publish",
            |repo, scene| {
                let main = repo.get_ref("main")?;
                repo.publish("main", &scene.joined, main).map(drop)
            },
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                holds(repo, "main", scene.joined.commit_id(), context);
            },
        );
    }

    #[test]
    fn a_commit_is_read_while_it_is_packed() {
        beside(
            "pack-read",
            |repo, scene| {
                repo.log(scene.old.commit_id())?;
                repo.load(scene.old.commit_id()).map(drop)
            },
            |_, _, read, context| read.unwrap_or_else(|e| panic!("{context}: {e}")),
        );
    }
}
