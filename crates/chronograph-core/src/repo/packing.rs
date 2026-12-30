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
use std::time::{Duration, SystemTime};

use super::files::{LockFile, deleting, io_error, no_directory, read_retrying, retrying};
use super::gc::{Held, is_young, observe, step, time_and_size};
use super::object::{links_in, read_header, sha256};
use super::objects::{cyclic, oldest_first};
use super::pack::{Entry, Pack, is_damage};
use super::{CommitId, Repository};
use crate::cancel::Aside;
use crate::error::Result;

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
}

/// The packs to join when `files` objects are packed: so many that every one that stays holds more objects
/// than all smaller ones together. Then every pack is more than twice as large as the next but one, and an
/// object is copied only when its pack becomes at least twice as large.
fn to_join(packs: &[Pack], files: usize) -> Vec<&Pack> {
    // One that is damaged is left to a repair.
    let mut packs: Vec<&Pack> = (packs.iter())
        .filter(|pack| !pack.trash && pack.damage().is_none())
        .collect();
    packs.sort_by_key(|pack| pack.len());
    let (mut smaller, mut join) = (files, 0);
    for (i, pack) in packs.iter().enumerate() {
        if pack.len() <= smaller {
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
    /// interrupted, everything is still there. It shares its lock with garbage collections and repairs:
    /// `Locked` after the lock timeout. From the first pack on, versions of this library before 0.6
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
        self.pack_files(files, &mut Held::new(&lock))
    }

    /// Joins packs if there are too many and nobody holds the lock. If that fails, all is as well as before.
    pub(super) fn join_packs(&self) {
        let too_many = || {
            self.current_packs()
                .is_ok_and(|p| !to_join(&p, 0).is_empty())
        };
        if too_many()
            && let Ok(Some(lock)) = LockFile::acquire(self.root.join("gc.lock"), Duration::ZERO)
        {
            let _ = self.pack_files(HashMap::new(), &mut Held::new(&lock));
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
            let packed = self.pack_files(files.collect(), &mut Held::new(&lock));
            packed.expect("nothing keeps a test from packing");
        }
    }

    /// Writes `files`, objects with the times of their files, and what is in the packs to be joined into a
    /// new pack, and then deletes them.
    fn pack_files(
        &self,
        files: HashMap<CommitId, SystemTime>,
        held: &mut Held<'_>,
    ) -> Result<PackReport> {
        let packs = self.current_packs()?;
        let joined = to_join(&packs, files.len());
        let mut report = PackReport::default();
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
                            done.extend(source.file.map(|time| (*id, time)));
                        }
                    }
                    Ok(())
                },
            )?;
            step("pack: written");
            if written {
                for &(id, time) in &done {
                    step("pack: delete");
                    held.check()?;
                    self.delete_file(id, time)?;
                }
                for pack in &joined {
                    step("pack: delete");
                    held.check()?;
                    // One that Windows does not delete now is joined again the next time.
                    if deleting(&pack.path, || fs::remove_file(&pack.path)).is_ok() {
                        observe(false, &pack.path);
                    }
                }
                (report.packed, report.joined) = (done.len(), joined.len());
            }
        }
        let packs = self.current_packs()?;
        report.packs = packs.iter().filter(|pack| !pack.trash).count();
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
    /// that since, the object gets a new file.
    fn delete_file(&self, id: CommitId, time: SystemTime) -> Result<()> {
        let _finish = Aside::new();
        let (from, to) = (self.object_path(id), self.trash_path(id));
        match retrying(&from, || fs::rename(&from, &to)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            moved => moved.map_err(|e| io_error(&from, e))?,
        }
        observe(true, &to);
        step("pack: moved");
        if time_and_size(&to)?.is_some_and(|(now, _)| now != time) {
            self.touch(id)?;
        }
        step("pack: compared");
        match deleting(&to, || fs::remove_file(&to)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            deleted => deleted.map_err(|e| io_error(&to, e))?,
        }
        observe(false, &to);
        Ok(())
    }
}
