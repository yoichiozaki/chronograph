//! Garbage collection ([`Repository::gc`]): deletes the commits that no ref reaches while other
//! threads and processes go on reading and writing.
//!
//! The danger is a writer that relies on a commit while it is being deleted: one that has found
//! the commit stored and is about to store a child of it, or to point a ref at it. Locking the
//! writers out would prevent that, but a collection reads the whole repository, and one that
//! crashed would keep them out until somebody notices. Instead, each side first leaves something
//! that the other can see, and only then looks at what the other has done:
//!
//! * A writer creates its temporary file, **then** makes sure that the commit it relies on is
//!   stored, and then renames the file into place (`write_atomic`).
//! * A collection moves what nothing needs into the trash, **then** waits until the temporary files
//!   that exist by now are gone, and then looks at the refs and the objects again. What they need
//!   after all is stored again; then the trash is deleted.
//!
//! So if a writer found the commit before it was moved, its temporary file was there before the
//! collection began to wait, and the second look sees what it has written. If it looks later, it
//! finds the commit in the trash or nowhere, and stores it again. Readers look in the trash, too.
//!
//! "In the trash" is another name in the same directory: `cdef….trash` instead of `cdef…`. The
//! move is therefore atomic, and possible whatever volume the directory is on. At every moment,
//! and so after a crash too, every commit outside the trash has its whole history inside or outside
//! of it: commits are stored after those they link to, and every move is durable before the first
//! object is deleted. The trash is deleted from the newest commit to the oldest, so what is left when
//! that is stopped has its whole history, too, and the next collection sorts it out.
//!
//! The temporary file of a writer that crashed would keep the collection waiting, so one that has
//! not changed for the lock timeout is deleted. If its writer is alive after all, it cannot rename
//! the file any more and begins again. This is why nothing is stored in any other way, and why
//! commits are copied out of the trash instead of moved: a writer that moved one after a long
//! pause could put it back while its ancestors are being deleted.
//!
//! A pack ([`pack`](super::pack)) is written anew if enough of it is garbage. The new one holds what stays and is
//! durable before the old one moves into the trash, as a whole: `<name>.pack.trash`. From then on the
//! garbage in it is like any other in the trash. In a pack with little garbage it stays, together with its
//! history. Writing takes space, so all this happens in rounds: first goes what needs none, and then one
//! pack after the other is written anew and deleted (`Collection`). The packs in the trash are deleted
//! last. (If that is stopped, one of them can hold commits whose histories are not complete any more. They
//! count as not stored, as `contains` says.)

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::copies::Copies;
use super::files::{
    LockFile, deleting, entries_in, io_error, move_to_trash, no_directory, parent_dir, retrying,
    sync_dir,
};
use super::object::{links_in, read_header};
use super::objects::{cyclic, oldest_first};
use super::pack::{Entry, Pack, PackList};
use super::{CommitId, Links, MARKER, Repository};
use crate::cancel::poll;
use crate::codec::invalid;
use crate::error::{Error, Result};

/// What [`Repository::gc`] keeps besides the commits that refs reach, and whether it deletes
/// anything at all.
///
/// ```
/// use std::time::Duration;
/// use chronograph_core::GcOptions;
///
/// let preview = GcOptions::new().with_min_age(Duration::from_secs(86_400)).with_dry_run(true);
/// assert!(preview.dry_run && preview.keep.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GcOptions {
    /// Commits to keep with their histories, as if refs pointed at them.
    pub keep: Vec<CommitId>,
    /// How old a commit that no ref reaches must be to be deleted: the time since it was last
    /// stored, or since a ref let go of it. One hour unless chosen otherwise.
    pub min_age: Duration,
    /// Whether to change nothing and only report what would be deleted.
    pub dry_run: bool,
}

impl Default for GcOptions {
    fn default() -> Self {
        GcOptions {
            keep: Vec::new(),
            min_age: Duration::from_secs(3600),
            dry_run: false,
        }
    }
}

impl GcOptions {
    /// A minimum age of one hour and nothing else to keep.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with `keep` as the commits to keep.
    pub fn with_keep(mut self, keep: impl IntoIterator<Item = CommitId>) -> Self {
        self.keep = keep.into_iter().collect();
        self
    }

    /// Returns these options with another minimum age.
    pub fn with_min_age(mut self, min_age: Duration) -> Self {
        self.min_age = min_age;
        self
    }

    /// Returns these options with `dry_run` set or cleared.
    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }
}

/// What [`Repository::gc`] did, or would do ([`GcOptions::dry_run`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct GcReport {
    /// The number of commits that refs and [`GcOptions::keep`] reach.
    pub reachable: usize,
    /// The number of other commits kept: those younger than the minimum age, and their histories.
    pub recent: usize,
    /// The number of commits kept only because they are in packs with little garbage, which are not worth
    /// being written anew, and those that they need. Never with a minimum age of zero.
    pub left_in_packs: usize,
    /// The commits deleted, sorted.
    pub removed: Vec<CommitId>,
    /// The size of their objects.
    pub freed_bytes: u64,
    /// The number of commits that have files of their own now. Many of them make everything slow until
    /// [`Repository::pack`] puts them into a pack.
    pub loose: usize,
    /// The number of temporary files deleted that interrupted writers had left behind.
    pub temporary_files: usize,
    /// Whether this only says what would be deleted.
    pub dry_run: bool,
}

/// Lets a test do something else at this point.
pub(super) fn step(_at: &str) {
    #[cfg(test)]
    super::tests::step(_at);
}

/// Tells a test which file was moved or deleted.
pub(super) fn observe(_moved: bool, _path: &Path) {
    #[cfg(test)]
    super::tests::observe(if _moved {
        super::tests::Event::Renamed(_path.to_path_buf())
    } else {
        super::tests::Event::Removed(_path.to_path_buf())
    });
}

/// When the file at `path` was last changed, and its size; `None` if there is none.
pub(super) fn time_and_size(path: &Path) -> Result<Option<(SystemTime, u64)>> {
    match retrying(path, || {
        fs::metadata(path).and_then(|m| Ok((m.modified()?, m.len())))
    }) {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, e)),
    }
}

/// Whether something from `time` is younger than `min_age`. A time in the future comes from another clock.
pub(super) fn is_young(now: SystemTime, time: SystemTime, min_age: Duration) -> bool {
    now.duration_since(time)
        .map_or(!min_age.is_zero(), |age| age < min_age)
}

/// Deletes the temporary file at `path`, unless its writer is renaming it.
///
/// Windows does not delete by name. `fs::remove_file` opens the file that has the name and then
/// deletes the file it has opened, wherever a rename has put it in between: the finished object
/// or ref would be gone. `fs::rename` consists of the same two steps. A handle that does not share
/// the right to delete excludes that: it cannot be opened while a rename has the file open, and
/// no rename can open the file until it is closed (both are sharing violations; see `transient`).
fn delete_unfinished(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)
            .map(drop)
    }
    #[cfg(not(windows))]
    fs::remove_file(path)
}

/// Calls `f` with every file in directory `dir` and below.
fn each_file(dir: PathBuf, mut f: impl FnMut(PathBuf) -> Result<()>) -> Result<()> {
    let mut dirs = vec![dir];
    while let Some(dir) = dirs.pop() {
        for (name, is_dir) in entries_in(&dir).map_err(|e| io_error(&dir, e))? {
            if is_dir {
                dirs.push(dir.join(name));
            } else {
                f(dir.join(name))?;
            }
        }
    }
    Ok(())
}

/// The lock of this collection, and when it was last seen to be held.
pub(super) struct Held<'a>(&'a LockFile, Option<Instant>);

impl<'a> Held<'a> {
    pub(super) fn new(lock: &'a LockFile) -> Self {
        Held(lock, None)
    }

    /// An error if the lock was lost: then another collection may be at work, and what this one takes for
    /// garbage may be needed by now.
    pub(super) fn check(&mut self) -> Result<()> {
        // Off Unix asking takes a write to the disk, about as long as storing a commit does.
        const GOOD_FOR: Duration = Duration::from_millis(10);
        if cfg!(unix) || self.1.is_none_or(|seen| seen.elapsed() > GOOD_FOR) {
            self.0.check()?;
            self.1 = Some(Instant::now());
        }
        Ok(())
    }
}

/// What is called after every commit that was looked at. An error ends the work.
pub(super) type Progress<'a> = dyn FnMut() -> Result<()> + 'a;

/// Calls `work`, which tells its progress by calling what it gets, and returns the error of `progress` if that has
/// ended it.
pub(super) fn telling<T, E: From<Error>>(
    mut progress: impl FnMut(usize) -> Result<(), E>,
    work: impl FnOnce(&mut Progress<'_>) -> Result<T>,
) -> Result<T, E> {
    let (mut looked, mut stopped) = (0, None);
    let done = work(&mut || {
        looked += 1;
        progress(looked).map_err(|e| {
            stopped = Some(e);
            Error::LimitExceeded("the progress function has ended the call".into())
        })
    });
    match stopped {
        Some(e) => Err(e),
        None => Ok(done?),
    }
}

/// The commits that stay.
struct Kept<'a> {
    repo: &'a Repository,
    commits: HashSet<CommitId>,
    /// The commits with a copy in the trash (none in a dry run, which changes nothing).
    trash: HashSet<CommitId>,
    /// The lock of the collection (none in a dry run).
    lock: Option<&'a LockFile>,
    /// The commits added since somebody has asked for them.
    added: Option<Vec<CommitId>>,
    each: &'a mut Progress<'a>,
}

impl Kept<'_> {
    /// Adds commit `id` and its history, stores again what is intact only in the trash, and returns how many
    /// commits are new. Reads every object in full: a damaged one may link to the wrong commits,
    /// and then the history to be deleted is the one that is needed to repair it.
    fn add(&mut self, id: CommitId) -> Result<usize> {
        let (repo, commits, added) = (self.repo, &mut self.commits, &mut self.added);
        let links = |c| {
            if !commits.insert(c) {
                return Ok(None);
            }
            if let Some(added) = added {
                added.push(c);
            }
            (self.each)()?;
            links_in(c, &repo.read_checked(c)?).map(Some)
        };
        let new = oldest_first(&[id], links, cyclic)?;
        let trashed = new.iter().copied().filter(|c| self.trash.contains(c));
        let mut again: Vec<CommitId> = trashed.collect();
        if let Some(lock) = self.lock
            && !again.is_empty()
        {
            let packs = repo.current_packs()?;
            let damaged = |c: &CommitId| {
                let copies = Copies::new(repo, *c).with_packs(Some(&packs));
                copies.only_damaged()
            };
            let mut intact = Vec::with_capacity(again.len());
            for c in again.drain(..) {
                match damaged(&c)? {
                    true => repo.replace_object(c, &repo.read_checked(c)?, lock)?,
                    false => intact.push(c),
                }
            }
            repo.store_again(&intact)?;
        }
        Ok(new.len())
    }

    /// Adds `ids` with their histories. If one of them is damaged or lacks something, nothing is added (`None`).
    fn add_all(&mut self, ids: &[CommitId]) -> Result<Option<usize>> {
        self.added = Some(Vec::new());
        let new = ids.iter().try_fold(0, |n, &id| Ok(n + self.add(id)?));
        let added = self.added.take().unwrap_or_default();
        match new {
            Ok(n) => Ok(Some(n)),
            Err(Error::InvalidFormat(_) | Error::CommitNotFound(_)) => {
                for id in &added {
                    self.commits.remove(id);
                }
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn has_garbage(&self, pack: &Pack) -> bool {
        pack.entries()
            .any(|entry| !self.commits.contains(&entry.id))
    }
}

/// Those of `packs` of which a quarter or more is garbage. The garbage in the others is added to `kept` with its
/// history, and the number of these commits is returned. (Where the history is damaged, the garbage has to go.)
fn spare(mut packs: Vec<Pack>, kept: &mut Kept<'_>) -> Result<(Vec<Pack>, usize)> {
    let mut rewritten = Vec::new();
    let mut left = 0;
    loop {
        let mut others = Vec::new();
        let before = left;
        for pack in packs {
            let (mut size, mut garbage, mut free) = (0, Vec::new(), 0);
            for entry in pack.entries() {
                poll();
                size += entry.len;
                if !kept.commits.contains(&entry.id) {
                    garbage.push(entry.id);
                    free += entry.len;
                }
            }
            if garbage.is_empty() {
                continue;
            }
            if free * 4 >= size {
                others.push(pack);
                continue;
            }
            match kept.add_all(&garbage)? {
                Some(n) => left += n,
                None => rewritten.push(pack),
            }
        }
        packs = others;
        // What stays now can make another pack one with little garbage.
        if left == before {
            rewritten.extend(packs);
            return Ok((rewritten, left));
        }
    }
}

/// A run of [`Repository::gc`].
///
/// It frees space as early as it can, because that may be what the disk lacks: the first round deletes what
/// needs no space, and each of the others writes one pack anew, those with the least to write first, and deletes
/// the old one. Every round is a whole collection, as the documentation of this module describes it. What the
/// garbage in the packs that still wait for their round links to has to wait, too: those commits are outside
/// of the trash, so somebody can still rely on them and their histories.
struct Collection<'a> {
    repo: &'a Repository,
    now: SystemTime,
    kept: Kept<'a>,
    /// The time and size of each object that had a file at the beginning, in the trash or outside.
    files: HashMap<CommitId, (SystemTime, u64)>,
    /// The same of everything that was stored then. The time is the latest of all copies.
    found: HashMap<CommitId, (SystemTime, u64)>,
    /// The packs that there were then. Nothing is known about the age of what is in later ones, so those stay
    /// as they are, and with them all that they need (`look_again`).
    packs: Arc<PackList>,
    /// The garbage among `files` that was not moved yet.
    loose: HashSet<CommitId>,
    /// The garbage among `files` that this run has moved into the trash, if it was not there already.
    moved: Vec<CommitId>,
    /// The objects whose files in the trash are not deleted yet.
    trash: HashSet<CommitId>,
    /// The packs with garbage that wait for their round, the one with the least to write last.
    waiting: Vec<Pack>,
    /// What the garbage links to, as soon as somebody has asked for that.
    links: Option<HashMap<CommitId, Links>>,
    report: GcReport,
}

impl<'a> Collection<'a> {
    /// Looks at everything that is stored.
    fn new(
        repo: &'a Repository,
        now: SystemTime,
        lock: Option<&'a LockFile>,
        each: &'a mut Progress<'a>,
    ) -> Result<Self> {
        // The trash first: a writer may be storing commits from there again.
        let mut files = repo.stored(Repository::trash_path)?;
        let mut kept = Kept {
            repo,
            commits: HashSet::new(),
            trash: HashSet::new(),
            lock,
            added: None,
            each,
        };
        if lock.is_some() {
            let packs = repo.current_packs()?;
            if packs.trash().next().is_some() {
                sync_dir(&repo.packs_dir())?;
            }
            kept.trash.extend(files.keys());
            kept.trash.extend(packs.trash().flat_map(ids));
            for (&id, &(time, _)) in &files {
                // It can have been used again while somebody who was stopped then moved it into a pack.
                repo.keep_time(id, time)?;
            }
        }
        let trash = files.keys().copied().collect();
        files.extend(repo.stored(Repository::object_path)?);
        let mut found = files.clone();
        let packs = repo.current_packs()?;
        for entry in packs.iter().flat_map(Pack::entries) {
            let known = found.entry(entry.id).or_insert((entry.time(), entry.len));
            known.0 = known.0.max(entry.time());
        }
        Ok(Collection {
            repo,
            now,
            kept,
            files,
            found,
            packs,
            loose: HashSet::new(),
            moved: Vec::new(),
            trash,
            waiting: Vec::new(),
            links: None,
            report: GcReport {
                dry_run: lock.is_none(),
                ..GcReport::default()
            },
        })
    }

    /// Keeps what refs and `options` ask for.
    fn keep(&mut self, options: &GcOptions) -> Result<()> {
        for (_, id) in self.repo.refs()? {
            self.report.reachable += self.kept.add(id)?;
        }
        for &id in &options.keep {
            self.report.reachable += self.kept.add(id)?;
        }
        for (&id, &(modified, _)) in &self.found {
            // An interrupted collection may have deleted parts of the histories in the trash.
            if is_young(self.now, modified, options.min_age)
                && !self.kept.commits.contains(&id)
                && self.repo.try_contains(id)?
            {
                self.report.recent += self.kept.add(id).map_err(|e| match e {
                    Error::InvalidFormat(why) => invalid(format!(
                        "{why} (commit {id}, which no ref reaches, is younger than the minimum age and needs it; \
                         a check of the unreachable commits, too, says what else is damaged)"
                    )),
                    e => e,
                })?;
            }
        }
        Ok(())
    }

    /// Decides which packs are written anew and returns the garbage, sorted.
    fn choose(&mut self, options: &GcOptions) -> Result<Vec<CommitId>> {
        let mut packs: Vec<Pack> = self.packs.outside().cloned().collect();
        if options.min_age.is_zero() {
            packs.retain(|pack| self.kept.has_garbage(pack));
        } else {
            (packs, self.report.left_in_packs) = spare(packs, &mut self.kept)?;
        }
        self.waiting = packs;
        let mut garbage: Vec<CommitId> = self.found.keys().copied().collect();
        garbage.retain(|id| !self.kept.commits.contains(id));
        garbage.sort_unstable();
        let in_files = garbage.iter().filter(|id| self.files.contains_key(id));
        self.loose = in_files.copied().collect();
        Ok(garbage)
    }

    /// Deletes the garbage, round by round.
    fn collect(&mut self, held: &mut Held<'_>) -> Result<()> {
        let to_write = |pack: &Pack| -> u64 {
            let stay = pack.entries().filter(|e| self.kept.commits.contains(&e.id));
            stay.map(|entry| entry.len).sum()
        };
        let packs = std::mem::take(&mut self.waiting);
        let mut packs: Vec<(u64, Pack)> = packs.into_iter().map(|p| (to_write(&p), p)).collect();
        packs.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
        let first = packs.partition_point(|(size, _)| *size > 0);
        let mut next: Vec<Pack> = packs.drain(first..).map(|(_, pack)| pack).collect();
        self.waiting = packs.into_iter().map(|(_, pack)| pack).collect();
        if next.is_empty() && self.loose.is_empty() && self.kept.trash.is_empty() {
            next.extend(self.waiting.pop());
        }
        loop {
            let is_last = self.waiting.is_empty();
            let needed = self.needed();
            self.discard(&next, &needed, held)?;
            step("gc: discarded");
            self.report.temporary_files += self.repo.settle(self.now, true)?;
            step("gc: settled");
            self.look_again()?;
            self.delete(&needed, held)?;
            if is_last {
                return Ok(());
            }
            self.waiting.retain(|pack| self.kept.has_garbage(pack));
            next = self.waiting.pop().into_iter().collect();
        }
    }

    /// The garbage in the packs that wait, with its history.
    fn needed(&mut self) -> HashSet<CommitId> {
        let garbage = |id: &CommitId| !self.kept.commits.contains(id);
        let mut open: Vec<CommitId> = self.waiting.iter().flat_map(ids).filter(garbage).collect();
        let mut needed = HashSet::new();
        if open.is_empty() {
            return needed;
        }
        let links = self.links.get_or_insert_with(|| {
            let mut links = HashMap::new();
            // (What a damaged object links to does not matter: nobody can make it.)
            let read = |id, header: io::Result<Vec<u8>>| {
                poll();
                let links = header.ok().and_then(|header| links_in(id, &header).ok());
                links.unwrap_or_default()
            };
            for pack in &self.waiting {
                for entry in pack.oldest_first() {
                    if garbage(&entry.id) {
                        links.insert(entry.id, read(entry.id, pack.read_header(entry)));
                    }
                }
            }
            for &id in &self.loose {
                links.entry(id).or_insert_with(|| {
                    let header = read_header(&self.repo.object_path(id));
                    read(
                        id,
                        header.or_else(|_| read_header(&self.repo.trash_path(id))),
                    )
                });
            }
            for pack in self
                .repo
                .packs_at_hand()
                .iter()
                .flat_map(|packs| packs.iter())
            {
                for entry in pack.oldest_first() {
                    if garbage(&entry.id) && !links.contains_key(&entry.id) {
                        links.insert(entry.id, read(entry.id, pack.read_header(entry)));
                    }
                }
            }
            links
        });
        while let Some(id) = open.pop() {
            if garbage(&id) && needed.insert(id) {
                open.extend(links.get(&id).copied().unwrap_or_default().iter());
            }
        }
        needed
    }

    /// Moves the garbage of this round into the trash and returns once that is durable: the files of what is
    /// not `needed`, and the packs `next`, each after a new one has taken over what stays.
    ///
    /// Every commit outside of the trash keeps its whole history inside or outside of it, wherever this stops:
    /// nothing is deleted here.
    fn discard(
        &mut self,
        next: &[Pack],
        needed: &HashSet<CommitId>,
        held: &mut Held<'_>,
    ) -> Result<()> {
        let kept = &self.kept.commits;
        self.loose.retain(|id| !kept.contains(id));
        let (later, mut now): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loose)
            .into_iter()
            .partition(|id| needed.contains(id));
        self.loose = later.into_iter().collect();
        now.sort_unstable();
        self.repo.discard(&now, held)?;
        for pack in next {
            self.repo.rewrite(pack, kept, &self.found, held)?;
        }
        if !next.is_empty() {
            sync_dir(&self.repo.packs_dir())?;
        }
        let packed = next.iter().flat_map(ids).filter(|id| !kept.contains(id));
        self.kept.trash.extend(packed.chain(now.iter().copied()));
        self.trash.extend(&now);
        self.moved.extend(now);
        Ok(())
    }

    /// Keeps what somebody has begun to use since the first look.
    fn look_again(&mut self) -> Result<()> {
        let repo = self.repo;
        for (_, id) in repo.refs()? {
            self.report.reachable += self.kept.add(id)?;
        }
        let stored = repo.stored(Repository::object_path)?;
        self.report.loose = stored.len();
        for (id, (time, _)) in stored {
            // (What waits for its round has kept its time, unless somebody has used it.)
            if !self.loose.contains(&id) || self.files[&id].0 != time {
                self.report.recent += self.kept.add(id)?;
            }
        }
        for pack in repo.current_packs()?.outside() {
            if self.waiting.iter().any(|other| other.path == pack.path) {
                continue;
            }
            for id in ids(pack) {
                if !self.kept.commits.contains(&id) {
                    self.report.recent += self.kept.add(id)?;
                }
            }
        }
        for &id in &self.moved {
            // Used again after its age was read, right before it was moved (`touch`).
            let there = time_and_size(&repo.trash_path(id))?;
            if there.is_some_and(|(time, _)| time != self.files[&id].0) {
                self.report.recent += self.kept.add(id)?;
            }
        }
        Ok(())
    }

    /// Deletes what is in the trash and not `needed`. What stays is stored outside of it by now.
    ///
    /// Here the history of a commit outside of the trash could get lost. So what the garbage links to that waits
    /// outside for its round is `needed`, all else outside was kept with its history right before
    /// (`look_again`), and the trash goes from the newest commit to the oldest.
    fn delete(&mut self, needed: &HashSet<CommitId>, held: &mut Held<'_>) -> Result<()> {
        let repo = self.repo;
        let mut dirs = BTreeSet::new();
        let packs = repo.current_packs()?;
        for id in repo.newest_first(&self.kept.trash, &packs) {
            if !self.trash.contains(&id) || needed.contains(&id) {
                continue;
            }
            step("gc: delete");
            held.check()?;
            let path = repo.trash_path(id);
            match deleting(&path, || fs::remove_file(&path)) {
                Ok(()) => {
                    observe(false, &path);
                    dirs.insert(parent_dir(&path).to_path_buf());
                    if !repo.object_path(id).is_file() && !packs.has(id) {
                        // At once, because this can be stopped before it gets to the next one.
                        repo.loaded().remove(&id);
                        self.report.removed.push(id);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(&path, e)),
            }
            self.trash.remove(&id);
        }
        let mut left = self.trash.clone();
        for pack in packs.trash() {
            if ids(pack).any(|id| needed.contains(&id)) {
                left.extend(ids(pack));
                continue;
            }
            step("gc: delete");
            held.check()?;
            let garbage: Vec<_> = ids(pack)
                .filter(|id| !self.kept.commits.contains(id))
                .collect();
            match deleting(&pack.path, || fs::remove_file(&pack.path)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                deleted => deleted.map_err(|e| io_error(&pack.path, e))?,
            }
            observe(false, &pack.path);
            let mut loaded = repo.loaded();
            garbage.iter().for_each(|id| drop(loaded.remove(id)));
            self.report.removed.extend(garbage);
            dirs.insert(repo.packs_dir());
        }
        self.kept.trash = left;
        self.moved.retain(|id| self.trash.contains(id));
        // Directories that are empty now stay: a writer may be about to use one.
        dirs.iter().try_for_each(|dir| sync_dir(dir))
    }

    /// What was done.
    fn report(mut self) -> Result<GcReport> {
        let removed = &mut self.report.removed;
        removed.sort_unstable();
        removed.dedup();
        // Somebody may have stored one again.
        let packs = self.repo.current_packs()?;
        removed.retain(|&id| !packs.has(id) && !self.repo.object_path(id).is_file());
        self.report.freed_bytes = removed.iter().map(|id| self.found[id].1).sum();
        Ok(self.report)
    }

    /// What would be done.
    fn preview(mut self, garbage: Vec<CommitId>) -> Result<GcReport> {
        let outside = self.repo.stored(Repository::object_path)?;
        let mut loose: HashSet<CommitId> = outside.into_keys().collect();
        loose.retain(|id| !self.loose.contains(id));
        // What stays gets its file back from the trash, unless a pack says that it is as young.
        let packs = self.repo.current_packs()?;
        for (id, (time, _)) in self.repo.stored(Repository::trash_path)? {
            let packed = |(_, at): (&Pack, Entry)| at.time() >= time;
            if self.kept.commits.contains(&id) && !packs.copies_outside(id).any(packed) {
                loose.insert(id);
            }
        }
        self.report.loose = loose.len();
        self.report.freed_bytes = garbage.iter().map(|id| self.found[id].1).sum();
        self.report.removed = garbage;
        self.report.temporary_files = self.repo.settle(self.now, false)?;
        Ok(self.report)
    }
}

/// The objects in `pack`.
fn ids(pack: &Pack) -> impl Iterator<Item = CommitId> + '_ {
    pack.entries().map(|entry| entry.id)
}

impl Repository {
    /// Deletes the stored commits that no ref reaches, and the temporary files that interrupted
    /// writers left behind. Commits are never deleted otherwise, so those of deleted refs, of
    /// lost races ([`Repository::publish`]) and of shortened histories
    /// ([`Repository::compact_ref`]) take up space until this runs.
    ///
    /// The histories of all refs and of the commits in [`GcOptions::keep`] stay, and so does
    /// every commit younger than [`GcOptions::min_age`], with its history. The history of a merge
    /// holds what it merged, whether or not another ref still reaches that. The age of a commit is
    /// the time since it was last stored, stored again or fetched, or since a ref let go of it.
    /// The minimum age protects commits that are held by their IDs alone: what
    /// [`Repository::store`] or [`Repository::fetch`] has just returned, or the former commit of
    /// a ref that somebody is still reading. A deleted commit is `CommitNotFound` for
    /// [`Repository::load`], [`Repository::log`] and the others, and can be stored again. (Another
    /// handle that remembers the commit still loads it from memory, until [`Repository::forget`].)
    ///
    /// Readers and writers can go on meanwhile, in this and in other processes, whatever the
    /// minimum age: a commit that a ref reaches is never missing, and [`Repository::publish`],
    /// [`Repository::update`] and the transfers between repositories store again what is deleted
    /// before their ref points at it. All of them must know about collections, as this library
    /// does since version 0.5, and the file system must show every process the same files at the
    /// same time, which network file systems that cache directories do not.
    ///
    /// Deletes first what needs no space, and then writes the packs that hold garbage anew, one by one, so
    /// on a full disk it frees what it can before it fails.
    ///
    /// Reads every object that stays and checks it against its ID. If one is damaged or missing,
    /// or a ref is unreadable, this fails before anything is deleted. A collection that fails
    /// later or is interrupted leaves a complete repository, and the next one finishes the work.
    /// Only one runs at a time: another one waits for the lock timeout and then fails with
    /// `Locked`, as it does if a crash left the lock file `gc.lock` behind and it is not certain that
    /// its process runs no more. A dry run changes nothing and takes no lock. Like a collection, it waits
    /// for writers that are at work, to tell their temporary files from those that nobody needs.
    ///
    /// ```
    /// use std::time::Duration;
    /// use chronograph_core::{GcOptions, Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-gc-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// let base = Graph::directed().commit("base");
    /// repo.publish("main", &base, None)?;
    /// let trial = base.branch().commit("trial");
    /// let trial_id = repo.publish("trial", &trial, None)?.commit_id();
    /// repo.update_ref("trial", None, Some(trial_id))?;
    /// assert_eq!(repo.gc(&GcOptions::new())?.recent, 1); // the ref let go of it a moment ago
    /// let report = repo.gc(&GcOptions::new().with_min_age(Duration::ZERO))?;
    /// assert_eq!((report.reachable, report.removed), (1, vec![trial_id]));
    /// assert!(!repo.contains(trial_id) && repo.checkout("main").is_ok());
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn gc(&self, options: &GcOptions) -> Result<GcReport> {
        self.gc_with(options, |_| Ok::<_, Error>(()))
    }

    /// [`Repository::gc`], which calls `progress` with the number of commits that it has read,
    /// before each of them: those that stay. Its error ends the call, which is no worse than any other
    /// interruption.
    pub fn gc_with<E: From<Error>>(
        &self,
        options: &GcOptions,
        progress: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<GcReport, E> {
        telling(progress, |each| self.collect(options, each))
    }

    fn collect(&self, options: &GcOptions, each: &mut Progress<'_>) -> Result<GcReport> {
        let lock = if options.dry_run {
            None
        } else {
            let lock = LockFile::acquire(&self.root, self.root.join("gc.lock"), self.lock_timeout)?;
            Some(lock.ok_or_else(|| no_directory(&self.root))?)
        };
        // By the clock of the file system, which also sets the times of new objects.
        let now = match &lock {
            Some(LockFile(path, _)) => time_and_size(path)?.map(|(now, _)| now),
            None => None,
        };
        let now = now.unwrap_or_else(SystemTime::now);
        self.forget_packs();
        let mut run = Collection::new(self, now, lock.as_ref(), each)?;
        step("gc: listed");
        run.keep(options)?;
        let garbage = run.choose(options)?;
        let Some(lock) = &lock else {
            return run.preview(garbage);
        };
        run.collect(&mut Held::new(lock))?;
        run.report()
    }

    /// Writes `pack` anew with those of its objects that are in `kept`, whose times `found` knows, and moves
    /// the old one into the trash. The new one is durable then, but the move is not yet.
    fn rewrite(
        &self,
        pack: &Pack,
        kept: &HashSet<CommitId>,
        found: &HashMap<CommitId, (SystemTime, u64)>,
        held: &mut Held<'_>,
    ) -> Result<()> {
        step("gc: rewrite");
        let stay = pack.oldest_first().into_iter();
        let packs = self.current_packs()?;
        let stay: Vec<_> = stay
            .filter(|entry| kept.contains(&entry.id) && !packs.has_in_another(pack, *entry))
            .collect();
        if !stay.is_empty() {
            self.write_pack(
                || Ok(()),
                |new| {
                    stay.iter().try_for_each(|&entry| {
                        let id = entry.id;
                        let bytes = pack.read_intact(entry);
                        let bytes = bytes.map_or_else(|| self.read_checked(id), Ok)?;
                        new.put(id, Some(found[&id].0), &bytes)
                    })
                },
            )
            .map_err(|e| e.error)?;
        }
        step("gc: rewritten");
        held.check()?;
        match move_to_trash(&pack.path, &pack.trash_path(), true)? {
            true => Ok(()),
            false => Err(io_error(&pack.path, io::ErrorKind::NotFound.into())),
        }
    }

    /// The commits of `trash`, each before those it links to. So whatever stops a collection that
    /// deletes them in this order, the ones that are left have their whole histories.
    fn newest_first(&self, trash: &HashSet<CommitId>, packs: &PackList) -> Vec<CommitId> {
        let packed = |id| {
            let (pack, entry) = packs.copies(id).next()?;
            pack.read_header(entry).ok()
        };
        let links = |id| {
            // (What a damaged object links to does not matter: it is deleted all the same.)
            let header = || {
                read_header(&self.trash_path(id))
                    .ok()
                    .or_else(|| packed(id))
            };
            let links = || links_in(id, &header()?).ok();
            Ok(trash.contains(&id).then(|| links().unwrap_or_default()))
        };
        let mut ids: Vec<CommitId> = trash.iter().copied().collect();
        ids.sort_unstable();
        let mut order = oldest_first(&ids, links, cyclic).unwrap_or(ids);
        order.reverse();
        order
    }

    /// The times and sizes of the objects whose files are where `place` says: in the trash
    /// ([`Repository::trash_path`]) or outside ([`Repository::object_path`]).
    pub(super) fn stored(
        &self,
        place: fn(&Repository, CommitId) -> PathBuf,
    ) -> Result<HashMap<CommitId, (SystemTime, u64)>> {
        let mut out = HashMap::new();
        each_file(self.root.join("objects"), |path| {
            let start = path.parent().and_then(Path::file_name);
            if let Some(start) = start.and_then(|name| name.to_str())
                && let Some(rest) = path.file_stem().and_then(|name| name.to_str())
                && let Ok(id) = format!("{start}{rest}").parse()
                && place(self, id) == path
                && let Some(found) = time_and_size(&path)?
            {
                out.insert(id, found);
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Moves the objects of `garbage` to the trash and returns once all moves are durable.
    fn discard(&self, garbage: &[CommitId], held: &mut Held) -> Result<()> {
        let mut dirs = BTreeSet::new();
        for &id in garbage {
            step("gc: discard");
            held.check()?;
            let (from, to) = (self.object_path(id), self.trash_path(id));
            // (If it is gone, an interrupted collection has moved it.)
            if move_to_trash(&from, &to, true)? {
                dirs.insert(parent_dir(&to).to_path_buf());
            }
        }
        dirs.iter().try_for_each(|dir| sync_dir(dir))
    }

    /// The temporary files of all writers, also of those that are creating the repository. (What else
    /// is in its directory is none of our business.)
    fn temporary_files(&self) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        let is_temporary = |name: &str, of: &str| name.starts_with(of) && name.ends_with(".tmp");
        for dir in ["objects", "packs", "refs"] {
            each_file(self.root.join(dir), |path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if is_temporary(&name, ".") {
                    out.push(path);
                }
                Ok(())
            })?;
        }
        for (name, is_dir) in entries_in(&self.root).map_err(|e| io_error(&self.root, e))? {
            if !is_dir && is_temporary(&name.to_string_lossy(), &format!(".{MARKER}.")) {
                out.push(self.root.join(name));
            }
        }
        Ok(out)
    }

    /// Waits until every writer that has a temporary file now is done with it, and returns how many
    /// files were left behind (see the module documentation). With `delete`, they are gone.
    fn settle(&self, now: SystemTime, delete: bool) -> Result<usize> {
        let mut found = 0;
        let mut pause = Duration::from_millis(1);
        // Every file with the time and size it had at the last look, and since when it has them.
        let mut waiting: Vec<_> = (self.temporary_files()?.into_iter())
            .map(|path| (path, None, Instant::now()))
            .collect();
        while !waiting.is_empty() {
            step("gc: waiting");
            let mut left = Vec::new();
            for (path, before, mut since) in waiting {
                let state = time_and_size(&path)?;
                let Some((modified, _)) = state else {
                    continue; // Its writer is done.
                };
                if state != before {
                    since = Instant::now();
                }
                let is_old = now
                    .duration_since(modified)
                    .is_ok_and(|age| age >= self.lock_timeout);
                if !is_old && since.elapsed() < self.lock_timeout {
                    left.push((path, state, since));
                    continue;
                }
                if !delete {
                    found += 1;
                    continue;
                }
                match deleting(&path, || delete_unfinished(&path)) {
                    Ok(()) => found += 1,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(&path, e)),
                }
            }
            waiting = left;
            if !waiting.is_empty() {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::VecDeque;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, MutexGuard};

    use super::super::PackOptions;
    use super::super::object::encode_object;
    use super::super::objects::PACKED_AT_ONCE;
    use super::super::tests::{Event, KILLED, LISTS, PACKED_FROM, TempDir, interleaved, traced};
    use super::*;
    use crate::cancel::{self, CancelToken, run_until};
    use crate::error::Error;
    use crate::graph::{Graph, Snapshot};

    const HOUR: Duration = Duration::from_secs(3600);

    /// Two threads that take turns at the steps of their operations.
    struct Turns {
        state: Mutex<State>,
        passed: Condvar,
    }

    struct State {
        turn: usize,
        /// How many steps the one whose turn it is still goes past (`None`: all of them), and the
        /// same for the turns that follow.
        left: Option<usize>,
        plan: VecDeque<usize>,
        /// How many turns ended because of the plan.
        planned: usize,
        /// What was `left` to a collection that waits for the other one to take a step.
        lent: Option<Option<usize>>,
        done: [bool; 2],
    }

    impl Turns {
        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn wait(&self, me: usize, mut state: MutexGuard<'_, State>) {
            while state.turn != me {
                state = self.passed.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }

        fn step(&self, me: usize, at: &str) {
            let mut state = self.state();
            if state.done[1 - me] {
                return;
            }
            if at == "gc: waiting" {
                state.lent = Some(state.left);
            } else if let Some(left) = state.lent.take() {
                state.left = left;
            } else {
                match state.left {
                    None => return,
                    Some(0) => {
                        state.planned += 1;
                        state.left = state.plan.pop_front();
                    }
                    Some(n) => {
                        state.left = Some(n - 1);
                        return;
                    }
                }
            }
            state.turn = 1 - me;
            self.passed.notify_all();
            self.wait(me, state);
        }

        fn finish(&self, me: usize) {
            let mut state = self.state();
            state.done[me] = true;
            state.turn = 1 - me;
            state.left = None;
            state.lent = None;
            self.passed.notify_all();
        }
    }

    /// Runs two operations on two threads, one at a time: number `first` goes past `plan[0]`
    /// steps, then the other past `plan[1]`, and so on, and then both to their ends. Returns their
    /// results and how much of the plan was carried out before one of them ended.
    fn take_turns<A: Send, B: Send>(
        first: usize,
        plan: &[usize],
        a: impl FnOnce() -> A + Send,
        b: impl FnOnce() -> B + Send,
    ) -> (A, B, usize) {
        fn play<T>(turns: Arc<Turns>, me: usize, f: impl FnOnce() -> T) -> T {
            turns.wait(me, turns.state());
            let hook = turns.clone();
            let out = catch_unwind(AssertUnwindSafe(|| {
                interleaved(move |at| hook.step(me, at), f)
            }));
            turns.finish(me);
            out.unwrap_or_else(|e| std::panic::resume_unwind(e))
        }
        let mut plan: VecDeque<usize> = plan.iter().copied().collect();
        let turns = Arc::new(Turns {
            state: Mutex::new(State {
                turn: first,
                left: plan.pop_front(),
                plan,
                planned: 0,
                lent: None,
                done: [false; 2],
            }),
            passed: Condvar::new(),
        });
        let (a, b) = std::thread::scope(|s| {
            let (x, y) = (turns.clone(), turns.clone());
            let a = s.spawn(move || play(x, 0, a));
            let b = s.spawn(move || play(y, 1, b));
            (a.join().unwrap(), b.join().unwrap())
        });
        let planned = turns.state().planned;
        (a, b, planned)
    }

    /// Runs `f` and counts its steps.
    fn count_steps<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let steps = Arc::new(Mutex::new(0));
        let count = steps.clone();
        let out = interleaved(move |_| *count.lock().unwrap() += 1, f);
        let steps = *steps.lock().unwrap();
        (out, steps)
    }

    /// A repository in which `main` holds a root and a commit, beside two more commits on the
    /// root, stored two hours ago, that no ref reaches (the older of the two has the smaller ID,
    /// so it is deleted first); and another repository whose `trial` holds one more commit on
    /// those two, and whose `joined` holds a merge of the two into `main`.
    pub(in crate::repo) struct Scene {
        tmp: TempDir,
        pub(in crate::repo) old: Snapshot,
        pub(in crate::repo) next: Snapshot,
        pub(in crate::repo) joined: Snapshot,
        pub(in crate::repo) other: Repository,
        runs: usize,
        /// Whether the commits are in a pack.
        pub(in crate::repo) packed: bool,
        /// Whether everything that is stored, or stored again, goes into packs.
        only_packs: bool,
    }

    impl Scene {
        pub(in crate::repo) fn new(tag: &str) -> Scene {
            let tmp = TempDir::new(tag);
            let add = |to: &Snapshot, message: &str| {
                let mut g = to.branch();
                g.add_node(message).unwrap();
                g.commit(message)
            };
            let root = Graph::directed().commit("root");
            let main = add(&root, "main");
            let pair = |k: u32| {
                let first = add(&root, &format!("first {k}"));
                (first.commit_id(), add(&first, "old"))
            };
            let mut pairs = (0..).map(pair);
            let (_, old) = pairs.find(|(id, old)| *id < old.commit_id()).unwrap();
            let next = add(&old, "next");
            let joined = crate::merge(&main, &old, "joined").unwrap();
            let repo = Repository::init(tmp.0.join("template")).unwrap();
            repo.publish("main", &main, None).unwrap();
            repo.store(&old).unwrap();
            let other = Repository::init(tmp.0.join("other")).unwrap();
            other.publish("trial", &next, None).unwrap();
            other.publish("joined", &joined, None).unwrap();
            Scene {
                tmp,
                old,
                next,
                joined,
                other,
                runs: 0,
                packed: false,
                only_packs: false,
            }
        }

        /// A fresh copy of the repository.
        pub(in crate::repo) fn repository(&mut self) -> Repository {
            fn copy(from: &Path, to: &Path) {
                fs::create_dir(to).unwrap();
                for entry in fs::read_dir(from).unwrap() {
                    let entry = entry.unwrap();
                    let to = to.join(entry.file_name());
                    if entry.file_type().unwrap().is_dir() {
                        copy(&entry.path(), &to);
                    } else {
                        fs::copy(entry.path(), &to).unwrap();
                        set_age(&to, 2 * HOUR);
                    }
                }
            }
            self.runs += 1;
            let path = self.tmp.0.join(format!("run {}", self.runs));
            copy(&self.tmp.0.join("template"), &path);
            let repo = Repository::open(path).unwrap();
            if self.packed {
                assert_eq!(repo.pack(&PackOptions::new()).unwrap().packed, 4);
            }
            repo
        }
    }

    /// The commits stored outside of the trash.
    pub(in crate::repo) fn outside(repo: &Repository) -> HashSet<CommitId> {
        let files = repo.stored(Repository::object_path).unwrap();
        let packs = repo.current_packs().unwrap();
        let packed = packs
            .outside()
            .flat_map(|pack| pack.entries().map(|entry| entry.id));
        files.into_keys().chain(packed).collect()
    }

    pub(in crate::repo) fn set_age(path: &Path, age: Duration) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    pub(in crate::repo) fn open(repo: &Repository) -> Repository {
        Repository::open(repo.path()).unwrap()
    }

    pub(in crate::repo) fn collect(repo: &Repository, min_age: Duration) -> GcReport {
        repo.gc(&GcOptions::new().with_min_age(min_age)).unwrap()
    }

    fn collect_all(repo: &Repository) -> Result<GcReport> {
        repo.gc(&GcOptions::new().with_min_age(Duration::ZERO))
    }

    /// Checks that everything stored has its whole history, that nothing temporary is left, and
    /// that a last collection leaves the histories of the refs and nothing else.
    pub(in crate::repo) fn check(repo: &Repository, context: &str) {
        let repo = open(repo);
        let trash = repo.stored(Repository::trash_path).unwrap();
        assert!(trash.is_empty(), "{context}: {trash:?}");
        let packs = repo.current_packs().unwrap();
        assert!(!packs.iter().any(|pack| pack.trash), "{context}");
        for id in outside(&repo) {
            repo.log(id).unwrap_or_else(|e| panic!("{context}: {e}"));
        }
        let files = repo.temporary_files().unwrap();
        assert!(files.is_empty(), "{context}: {files:?}");
        collect(&repo, Duration::ZERO);
        let mut reached = HashSet::new();
        for (name, id) in repo.refs().unwrap() {
            let load = repo.load(id).and_then(|_| repo.log(id));
            let log = load.unwrap_or_else(|e| panic!("{context}: {name}: {e}"));
            reached.extend(log.into_iter().map(|c| c.id));
        }
        assert_eq!(outside(&repo), reached, "{context}");
        fs::remove_dir_all(repo.path()).unwrap();
    }

    /// Runs a collection against `writer` in every order in which the turn passes at most twice,
    /// each time on a repository prepared by `prepare`, without a pack, with one, and with nothing but packs;
    /// `outcome` then judges the result.
    fn in_every_order(
        scene: &mut Scene,
        min_age: Duration,
        prepare: fn(&Repository, &Scene),
        writer: fn(&Repository, &Scene) -> Result<()>,
        outcome: fn(&Repository, &Scene, Result<()>, &str),
    ) {
        for (packed, only_packs) in [(false, false), (true, false), (true, true)] {
            (scene.packed, scene.only_packs) = (packed, only_packs);
            let gc = |repo: &Repository| repo.gc(&GcOptions::new().with_min_age(min_age)).map(drop);
            in_every_order_with(scene, &gc, prepare, writer, outcome);
        }
        (scene.packed, scene.only_packs) = (false, false);
    }

    /// One order in so many is tried. Files take about ten times as long on Windows, and most of what the orders
    /// show has nothing to do with the system.
    const ORDERS_IN: usize = if cfg!(windows) { 3 } else { 1 };

    /// The steps at which a test stops an operation, until that comes to its end: on Windows one in three, too, and
    /// other ones in each `round`.
    pub(in crate::repo) fn steps(round: usize) -> impl Iterator<Item = usize> {
        let first = match ORDERS_IN {
            1 => 0,
            n => round % n,
        };
        (first..).step_by(ORDERS_IN)
    }

    /// The same with another `operation` in the place of the collection, and on the `scene` as it is.
    pub(in crate::repo) fn in_every_order_with(
        scene: &mut Scene,
        operation: &(dyn Fn(&Repository) -> Result<()> + Sync),
        prepare: fn(&Repository, &Scene),
        writer: fn(&Repository, &Scene) -> Result<()>,
        outcome: fn(&Repository, &Scene, Result<()>, &str),
    ) {
        let mut orders = 0;
        for first in [0, 1] {
            for i in 0.. {
                let mut planned = 2;
                // (Other ones for each `i`.)
                for j in steps(i) {
                    let repo = scene.repository();
                    prepare(&repo, scene);
                    let scene = &*scene;
                    let from = scene.only_packs.then_some(1);
                    let (report, written, done) = take_turns(
                        first,
                        &[i, j],
                        || {
                            PACKED_FROM.set(from);
                            operation(&open(&repo))
                        },
                        || {
                            PACKED_FROM.set(from);
                            writer(&open(&repo), scene)
                        },
                    );
                    planned = done;
                    let packed = match (scene.packed, scene.only_packs) {
                        (_, true) => "only packs, ",
                        (true, _) => "packed, ",
                        _ => "",
                    };
                    let context =
                        format!("{packed}{first} first, {i} steps, then {j}: {written:?}");
                    report.unwrap_or_else(|e| panic!("{context}: {e}"));
                    outcome(&repo, scene, written, &context);
                    check(&repo, &context);
                    orders += 1;
                    if planned < 2 {
                        break; // The second one came to its end, or the first one before.
                    }
                }
                if planned == 0 {
                    break;
                }
            }
        }
        assert!(orders * ORDERS_IN > 25, "{orders}");
    }

    pub(in crate::repo) fn holds(repo: &Repository, name: &str, id: CommitId, context: &str) {
        assert_eq!(open(repo).get_ref(name).unwrap(), Some(id), "{context}");
    }

    #[test]
    fn a_ref_can_be_pointed_at_an_unreachable_commit_during_a_collection() {
        in_every_order(
            &mut Scene::new("gc-point"),
            Duration::ZERO,
            |_, _| {},
            |repo, scene| repo.update_ref("again", Some(scene.old.commit_id()), None),
            |repo, scene, written, context| match written {
                Ok(()) => holds(repo, "again", scene.old.commit_id(), context),
                Err(Error::CommitNotFound(id)) => {
                    assert_eq!(id, scene.old.commit_id().to_string(), "{context}");
                    assert_eq!(open(repo).get_ref("again").unwrap(), None, "{context}");
                }
                Err(e) => panic!("{context}: {e}"),
            },
        );
    }

    #[test]
    fn commits_can_be_published_on_unreachable_ones_during_a_collection() {
        in_every_order(
            &mut Scene::new("gc-publish"),
            Duration::ZERO,
            |_, _| {},
            |repo, scene| repo.publish("again", &scene.next, None).map(drop),
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                holds(repo, "again", scene.next.commit_id(), context);
            },
        );
    }

    #[test]
    fn commits_can_be_pulled_during_a_collection() {
        in_every_order(
            &mut Scene::new("gc-pull"),
            Duration::ZERO,
            |_, _| {},
            |repo, scene| repo.pull(&scene.other, "trial").map(drop),
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                holds(repo, "trial", scene.next.commit_id(), context);
            },
        );
    }

    /// A batch of a push, of which a part is there and old: only what no other one links to becomes young.
    #[test]
    fn commits_can_be_received_again_during_a_collection() {
        let mut scene = Scene::new("gc-receive");
        in_every_order(
            &mut scene,
            HOUR,
            |_, _| {},
            |repo, scene| {
                let ids = scene.other.log(scene.next.commit_id())?;
                let ids = ids.iter().map(|c| c.id).collect::<Vec<_>>();
                let bytes = ids.iter().map(|&id| scene.other.object_bytes(id));
                let bytes = bytes.collect::<Result<Vec<_>>>()?;
                let objects = ids.iter().copied().zip(bytes.iter().map(Vec::as_slice));
                repo.receive_objects(&objects.collect::<Vec<_>>())
            },
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                collect(repo, HOUR);
                let next = open(repo).load(scene.next.commit_id());
                next.unwrap_or_else(|e| panic!("{context}: {e}"));
            },
        );
    }

    #[test]
    fn unreachable_commits_can_be_merged_during_a_collection() {
        let writers: [fn(&Repository, &Scene) -> Result<()>; 2] = [
            |repo, scene| repo.publish("again", &scene.joined, None).map(drop),
            |repo, scene| {
                repo.fetch(&scene.other, "joined")?;
                repo.pull(&scene.other, "joined")?;
                let id = scene.joined.commit_id();
                repo.update_ref("again", Some(id), None)
            },
        ];
        for writer in writers {
            in_every_order(
                &mut Scene::new("gc-merge"),
                Duration::ZERO,
                |_, _| {},
                writer,
                |repo, scene, written, context| {
                    written.unwrap_or_else(|e| panic!("{context}: {e}"));
                    holds(repo, "again", scene.joined.commit_id(), context);
                    let handle = open(repo);
                    let tip = handle.checkout("again").unwrap();
                    let old = handle.load(scene.old.commit_id()).unwrap();
                    crate::revert(&tip, old.version_id(), "undo").unwrap();
                },
            );
        }
    }

    #[test]
    fn an_object_is_never_stored_without_its_history_during_a_collection() {
        let writers: [fn(&Repository, &Scene) -> Result<()>; 2] = [
            |repo, scene| {
                let bytes = encode_object(&scene.next, &scene.next.inner.meta);
                repo.receive_object(scene.next.commit_id(), &bytes)
            },
            |repo, scene| {
                let bytes = encode_object(&scene.joined, &scene.joined.inner.meta);
                repo.receive_object(scene.joined.commit_id(), &bytes)
            },
        ];
        for writer in writers {
            in_every_order(
                &mut Scene::new("gc-receive"),
                Duration::ZERO,
                |_, _| {},
                writer,
                |repo, scene, written, context| match written {
                    Ok(()) => {}
                    Err(Error::CommitNotFound(id)) => {
                        assert_eq!(id, scene.old.commit_id().to_string(), "{context}");
                        for version in [&scene.next, &scene.joined] {
                            assert!(!repo.contains(version.commit_id()), "{context}");
                        }
                    }
                    Err(e) => panic!("{context}: {e}"),
                },
            );
        }
    }

    /// An interrupted collection has left a commit in the trash, and what it links to outside.
    #[test]
    fn a_commit_is_never_taken_from_the_trash_without_its_history() {
        let mut scene = Scene::new("gc-alone");
        let gc = |repo: &Repository| collect_all(repo).map(drop);
        for only_packs in [false, true] {
            scene.only_packs = only_packs;
            in_every_order_with(
                &mut scene,
                &gc,
                |repo, scene| {
                    let id = scene.old.commit_id();
                    fs::rename(repo.object_path(id), repo.trash_path(id)).unwrap();
                },
                |repo, scene| repo.secure(scene.old.commit_id()).map(drop),
                |_, _, written, context| written.unwrap_or_else(|e| panic!("{context}: {e}")),
            );
        }
    }

    #[test]
    fn a_ref_can_be_renamed_during_a_collection() {
        in_every_order(
            &mut Scene::new("gc-rename"),
            Duration::ZERO,
            |repo, scene| {
                let id = Some(scene.old.commit_id());
                repo.update_ref("trial", id, None).unwrap();
            },
            |repo, scene| {
                let id = Some(scene.old.commit_id());
                repo.update_ref("renamed", id, None)?;
                repo.update_ref("trial", None, id)
            },
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                holds(repo, "renamed", scene.old.commit_id(), context);
            },
        );
    }

    /// Every look at the refs lists their names first and then reads them, so a ref that is
    /// renamed in between is missed.
    #[test]
    fn a_ref_can_be_renamed_at_every_look_of_a_collection() {
        let mut scene = Scene::new("gc-rename-twice");
        let id = scene.old.commit_id();
        let rename = |repo: &Repository, from: &str, to: &str| {
            repo.update_ref(to, Some(id), None).unwrap();
            repo.update_ref(from, None, Some(id)).unwrap();
        };
        let prepare = |scene: &mut Scene| {
            let repo = scene.repository();
            repo.update_ref("trial", Some(id), None).unwrap();
            repo
        };
        let (_, steps) = count_steps(|| rename(&prepare(&mut scene), "trial", "renamed"));
        for i in 0..10 {
            for j in 0..=steps {
                let repo = prepare(&mut scene);
                let (report, (), _) = take_turns(
                    0,
                    // The collection has listed the names; the ref is renamed; the collection goes
                    // `i` steps further; the ref is renamed again, up to step `j`.
                    &[1, steps, i, j],
                    || collect(&open(&repo), Duration::ZERO),
                    || {
                        let repo = open(&repo);
                        rename(&repo, "trial", "renamed");
                        rename(&repo, "renamed", "again");
                    },
                );
                let context = format!("{i} steps, then {j}: {report:?}");
                holds(&repo, "again", id, &context);
                check(&repo, &context);
            }
        }
    }

    #[test]
    fn a_ref_can_move_on_while_its_commit_is_being_loaded() {
        let mut scene = Scene::new("gc-moves-on");
        let works: [fn(&Repository, &Scene) -> Result<Snapshot>; 4] = [
            |repo, _| repo.checkout("main"),
            |repo, _| repo.update("main", |tip| Ok(tip.unwrap().branch().commit("more"))),
            |repo, _| repo.compact_ref("main", 1),
            |repo, scene| {
                // Based on a commit that the ref does not hold any more.
                let root = repo.load(repo.log(scene.old.commit_id())?[0].id)?;
                repo.publish(
                    "main",
                    &root.branch().commit("more"),
                    Some(root.commit_id()),
                )
            },
        ];
        let messages = [
            &["root", "first", "old"][..],
            &["root", "first", "old", "more"],
            &["first", "old"],
            &["root", "first", "old", "more"],
        ];
        for (work, messages) in works.into_iter().zip(messages) {
            let repo = scene.repository();
            let other = open(&repo);
            let main = repo.get_ref("main").unwrap();
            let old = Some(scene.old.commit_id());
            let mut moved = false;
            let hook = move |at: &str| {
                if at == "tip: read" && !moved {
                    moved = true;
                    other.update_ref("main", old, main).unwrap();
                    let removed = collect(&other, Duration::ZERO).removed;
                    assert!(removed.contains(&main.unwrap()));
                }
            };
            let out = interleaved(hook, || work(&repo, &scene)).unwrap();
            let log = open(&repo).log(out.commit_id()).unwrap();
            let found: Vec<_> = log.iter().map(|c| c.message.as_str()).collect();
            // The commit named "first" has a number that gives it a small ID.
            let found: Vec<_> = found.iter().map(|m| m.split(' ').next().unwrap()).collect();
            assert_eq!(found, messages);
            holds(&repo, "main", out.commit_id(), messages[0]);
            check(&repo, messages[0]);
        }
    }

    /// Checks that `writer` makes the old commit count as new, whatever the order.
    fn makes_young(
        tag: &str,
        prepare: fn(&Repository, &Scene),
        writer: fn(&Repository, &Scene) -> Result<()>,
    ) {
        in_every_order(
            &mut Scene::new(tag),
            HOUR,
            prepare,
            writer,
            |repo, scene, written, context| {
                written.unwrap_or_else(|e| panic!("{context}: {e}"));
                let repo = open(repo);
                repo.load(scene.old.commit_id())
                    .unwrap_or_else(|e| panic!("{context}: {e}"));
                assert_eq!(collect(&repo, HOUR).recent, 2, "{context}");
            },
        );
    }

    #[test]
    fn the_age_of_a_commit_counts_from_when_it_was_last_stored() {
        makes_young(
            "gc-store",
            |_, _| {},
            |repo, scene| repo.store(&scene.old).map(drop),
        );
    }

    #[test]
    fn the_age_of_a_commit_counts_from_when_it_was_last_uploaded() {
        makes_young(
            "gc-upload",
            |_, _| {},
            |repo, scene| {
                // Clients send a history from its root on.
                let mut history = vec![scene.old.clone()];
                while let Some(parent) = history.last().and_then(Snapshot::parent) {
                    history.push(parent);
                }
                history.iter().rev().try_for_each(|snapshot| {
                    let bytes = encode_object(snapshot, &snapshot.inner.meta);
                    repo.receive_object(snapshot.commit_id(), &bytes)
                })
            },
        );
    }

    #[test]
    fn the_age_of_a_commit_counts_from_when_it_was_last_fetched() {
        makes_young(
            "gc-fetch",
            |_, scene| {
                // The other repository's ref is at the commit that is here already.
                let from = scene.other.get_ref("trial").unwrap();
                let to = Some(scene.old.commit_id());
                scene.other.update_ref("trial", to, from).unwrap();
            },
            |repo, scene| repo.fetch(&scene.other, "trial").map(drop),
        );
    }

    #[test]
    fn the_age_of_a_commit_counts_from_when_a_ref_let_go_of_it() {
        makes_young(
            "gc-let-go",
            |repo, scene| {
                let id = Some(scene.old.commit_id());
                repo.update_ref("trial", id, None).unwrap();
            },
            |repo, scene| repo.update_ref("trial", None, Some(scene.old.commit_id())),
        );
    }

    /// Somebody deletes the lock of a collection by hand, and another one begins. The first one deletes
    /// nothing any more, and leaves that lock where it is.
    #[test]
    fn a_collection_that_has_lost_its_lock_deletes_nothing_more() {
        for (moment, moved) in [("gc: discard", 1), ("gc: delete", 2)] {
            let tmp = TempDir::new("gc-lost");
            let repo = Repository::init(tmp.0.join("r")).unwrap();
            let old = Graph::directed().commit("old");
            let garbage = [old.clone(), old.branch().commit("older")];
            for commit in &garbage {
                repo.store(commit).unwrap();
            }
            let lock = repo.path().join("gc.lock");
            let (path, mut steps) = (lock.clone(), 0);
            let hook = move |at: &str| {
                if at == moment {
                    steps += 1;
                }
                // Before the second commit is moved, or the first one is deleted.
                if at == moment && steps == if moment == "gc: discard" { 2 } else { 1 } {
                    let deleted = fs::remove_file(&path);
                    // Windows lets nobody delete it.
                    assert_eq!(deleted.is_ok(), cfg!(not(windows)), "{deleted:?}");
                    if deleted.is_ok() {
                        fs::write(&path, "another").unwrap();
                    }
                }
            };
            let options = GcOptions::new().with_min_age(Duration::ZERO);
            let collected = interleaved(hook, || repo.gc(&options));
            if cfg!(windows) {
                assert_eq!(collected.unwrap().removed.len(), 2);
                assert!(!lock.exists());
                continue;
            }
            assert!(
                matches!(&collected, Err(Error::Io { message, .. }) if message.contains("lost")),
                "{moment}: {collected:?}"
            );
            assert_eq!(fs::read(&lock).unwrap(), b"another");
            assert_eq!(repo.stored(Repository::trash_path).unwrap().len(), moved);
            for commit in &garbage {
                open(&repo).load(commit.commit_id()).unwrap();
            }
            fs::remove_file(&lock).unwrap();
            assert_eq!(repo.gc(&options).unwrap().removed.len(), 2);
        }
    }

    /// A rename opens the file before it moves it, and a deletion in between could follow the file
    /// to its new place.
    #[cfg(windows)]
    #[test]
    fn a_file_that_is_being_moved_is_not_deleted() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempDir::new("gc-moving");
        let (from, to) = (tmp.0.join("from"), tmp.0.join("to"));
        fs::write(&from, "x").unwrap();
        let moving = fs::OpenOptions::new().access_mode(0x0001_0000).open(&from);
        let moving = moving.unwrap();
        let refused = delete_unfinished(&from).unwrap_err();
        assert!(super::super::files::transient(&refused), "{refused:?}");
        assert!(from.is_file());
        drop(moving);
        // Somebody who only reads it does not matter.
        let reading = fs::File::open(&from).unwrap();
        delete_unfinished(&from).unwrap();
        drop(reading);
        assert!(!from.exists());
        // Of a rename and a deletion at the same time, exactly one succeeds.
        for k in 0..300_u32 {
            fs::write(&from, "x").unwrap();
            let start = std::sync::Barrier::new(2);
            let (moved, deleted) = std::thread::scope(|s| {
                let rename = s.spawn(|| {
                    start.wait();
                    retrying(&from, || fs::rename(&from, &to)).is_ok()
                });
                start.wait();
                for _ in 0..(k % 50) * 20 {
                    std::hint::spin_loop();
                }
                let deleted = retrying(&from, || delete_unfinished(&from)).is_ok();
                (rename.join().unwrap(), deleted)
            });
            assert!(moved != deleted, "round {k}: {moved} {deleted}");
            assert_eq!(to.exists(), moved, "round {k}");
            let _ = fs::remove_file(&to);
        }
    }

    /// What a writer that hangs has done until then stays without effect, because its temporary
    /// file is gone when it goes on.
    #[test]
    fn a_collection_does_not_wait_for_a_writer_that_hangs() {
        let mut scene = Scene::new("gc-hangs");
        let writers: [fn(&Repository, &Scene) -> Result<()>; 2] = [
            |repo, scene| repo.update_ref("again", Some(scene.old.commit_id()), None),
            |repo, scene| repo.publish("again", &scene.next, None).map(drop),
        ];
        for (kind, writer) in writers.into_iter().enumerate() {
            let (_, steps) = count_steps(|| writer(&scene.repository(), &scene));
            for at in 0..steps {
                let repo = scene.repository();
                let gc = open(&repo).with_lock_timeout(Duration::from_millis(30));
                let deleted = Arc::new(Mutex::new(None));
                let (seen, mut left) = (deleted.clone(), at);
                let hook = move |_: &str| {
                    if left == 0 {
                        let report = collect(&gc, Duration::ZERO);
                        *seen.lock().unwrap() = Some(report.temporary_files);
                    }
                    left = left.wrapping_sub(1);
                };
                let written = interleaved(hook, || writer(&repo, &scene));
                let deleted = deleted.lock().unwrap().unwrap();
                let context = format!("writer {kind} at step {at}: {written:?}, {deleted}");
                match (kind, written) {
                    (0, Ok(())) => holds(&repo, "again", scene.old.commit_id(), &context),
                    (0, Err(Error::CommitNotFound(_))) => {
                        assert_eq!(repo.get_ref("again").unwrap(), None, "{context}");
                    }
                    (_, written) => {
                        written.unwrap_or_else(|e| panic!("{context}: {e}"));
                        holds(&repo, "again", scene.next.commit_id(), &context);
                    }
                }
                check(&repo, &context);
            }
        }
    }

    /// Runs `f` and stops it with a panic at step `at`; `false` if it ends before.
    pub(in crate::repo) fn crash(at: usize, f: impl FnOnce()) -> bool {
        let mut left = at;
        let hook = move |_: &str| {
            if left == 0 {
                KILLED.set(true);
                std::panic::resume_unwind(Box::new("crashed"));
            }
            left -= 1;
        };
        let crashed = catch_unwind(AssertUnwindSafe(|| interleaved(hook, f))).is_err();
        KILLED.set(false);
        crashed
    }

    #[test]
    fn an_interrupted_collection_loses_nothing_and_is_finished_by_the_next() {
        let mut scene = Scene::new("gc-crash");
        // What is done with the repository after the crash, and what must be there then.
        let after: [fn(&Repository, &Scene); 4] = [
            |repo, _| drop(collect(repo, Duration::ZERO)),
            |repo, scene| {
                // What is still there can be used, with its whole history.
                let id = scene.old.commit_id();
                let there = repo.contains(id);
                let log = repo.log(id).is_ok() && open(repo).load(id).is_ok();
                assert_eq!(there, log);
                assert_eq!(repo.update_ref("again", Some(id), None).is_ok(), there);
                drop(collect(repo, Duration::ZERO));
            },
            |repo, scene| {
                repo.publish("again", &scene.next, None).unwrap();
                collect(repo, Duration::ZERO);
                holds(repo, "again", scene.next.commit_id(), "after a crash");
            },
            |repo, scene| {
                // Commits that are young, but of which only parts are there, are no error.
                let there = repo.contains(scene.old.commit_id());
                each_file(repo.path().join("objects"), |file| {
                    set_age(&file, Duration::ZERO);
                    Ok(())
                })
                .unwrap();
                let report = collect(repo, HOUR);
                if !report.removed.is_empty() || report.left_in_packs > 0 || scene.packed {
                    return; // What is in packs has its own age.
                }
                assert!(if there {
                    report.recent == 2
                } else {
                    report.recent < 2
                });
                assert_eq!(repo.contains(scene.old.commit_id()), there);
            },
        ];
        let twice = after.iter().flat_map(|then| [(then, false), (then, true)]);
        for (round, (then, packed)) in twice.enumerate() {
            scene.packed = packed;
            for at in steps(round) {
                let repo = scene.repository();
                let gc = open(&repo);
                if !crash(at, || drop(collect(&gc, Duration::ZERO))) {
                    assert!(at > 5, "{at}");
                    break;
                }
                let main = repo.get_ref("main").unwrap().unwrap();
                assert_eq!(open(&repo).log(main).unwrap().len(), 2, "step {at}");
                then(&repo, &scene);
                check(&repo, &format!("step {at}, packed: {packed}"));
            }
        }
    }

    /// A repository with a pack that is garbage as a whole, one of three commits and one of six with one
    /// garbage commit each, and one more in a file of its own. With `linked`, the garbage in the large pack
    /// builds on that in the small one, and that on the one in a file. Returns the paths of the three packs and
    /// the garbage in the large one.
    fn with_garbage_in_packs(repo: &Repository, linked: bool) -> ([PathBuf; 3], Snapshot) {
        let add = |to: &Snapshot, message: &str| {
            let mut g = to.branch();
            g.add_node(message).unwrap();
            g.commit(message)
        };
        let mut line = vec![Graph::directed().commit("root")];
        for n in 1..7 {
            line.push(add(&line[n - 1], &format!("main {n}")));
        }
        repo.publish("main", &line[6], None).unwrap();
        let lost = add(&line[0], "lost");
        let loose = add(&line[0], "loose");
        let small = add(if linked { &loose } else { &line[0] }, "small");
        let large = add(if linked { &small } else { &line[0] }, "large");
        for garbage in [&lost, &loose, &small, &large] {
            repo.store(garbage).unwrap();
        }
        let pack = |commits: &[&Snapshot]| {
            let mut files = HashMap::new();
            for commit in commits {
                let id = commit.commit_id();
                let time = time_and_size(&repo.object_path(id)).unwrap().unwrap().0;
                files.insert(id, time);
            }
            let before = repo.current_packs().unwrap();
            let lock = LockFile::acquire(repo.path(), repo.path().join("gc.lock"), HOUR)
                .unwrap()
                .unwrap();
            repo.pack_files(files, &mut Held::new(&lock), &mut || Ok(()))
                .unwrap();
            let packs = repo.current_packs().unwrap();
            let is_new = |pack: &&Pack| before.iter().all(|old| old.path != pack.path);
            packs.iter().find(is_new).unwrap().path.clone()
        };
        let path = pack(&[&line[0], &line[1], &line[2], &line[3], &line[4], &large]);
        let paths = [pack(&[&line[5], &line[6], &small]), path, pack(&[&lost])];
        (paths, large)
    }

    /// Somebody stores so much at once that it is one pack, on garbage that waits for its round. The pack comes at
    /// every step, and the collection goes on or is stopped at every step after that.
    #[test]
    fn a_pack_that_comes_during_a_collection_stays_with_its_history() {
        let tmp = TempDir::new("gc-late-pack");
        let mut runs = 0;
        let mut run = |late: usize, stop: Option<usize>| {
            runs += 1;
            let repo = Repository::init(tmp.0.join(format!("run {runs}"))).unwrap();
            let (_, garbage) = with_garbage_in_packs(&repo, true);
            let mut tip = garbage;
            for n in 0..PACKED_AT_ONCE {
                let mut g = tip.branch();
                g.add_node(&format!("late {n}")).unwrap();
                tip = g.commit("late");
            }
            let id = tip.commit_id();
            let writer = open(&repo);
            let (mut at, stored) = (0, Arc::new(AtomicBool::new(false)));
            let came = stored.clone();
            let hook = move |_: &str| {
                if at == late {
                    writer.store(&tip).unwrap();
                    came.store(true, Ordering::Relaxed);
                }
                if stop.is_some_and(|stop| at == late + stop) {
                    KILLED.set(true);
                    std::panic::resume_unwind(Box::new("crashed"));
                }
                at += 1;
            };
            let context = format!("it comes at step {late}, stopped after {stop:?} more");
            let handle = open(&repo);
            let gc = || interleaved(hook, || collect(&handle, Duration::ZERO));
            let stopped = catch_unwind(AssertUnwindSafe(gc)).is_err();
            KILLED.set(false);
            assert!(!stopped || stop.is_some(), "{context}: it failed");
            if stored.load(Ordering::Relaxed) {
                let repo = open(&repo);
                for id in outside(&repo) {
                    repo.log(id).unwrap_or_else(|e| panic!("{context}: {e}"));
                }
                collect(&repo, HOUR);
                let log = open(&repo).log(id);
                let log = log.unwrap_or_else(|e| panic!("{context}: {e}"));
                assert_eq!(log.len(), PACKED_AT_ONCE + 4, "{context}");
                check(&repo, &context);
            }
            (stored.load(Ordering::Relaxed), stopped)
        };
        let late = steps(0).take_while(|&late| run(late, None).0).count();
        assert!(late * ORDERS_IN > 15, "{late}");
        let stops = steps(1).take_while(|&stop| run(0, Some(stop)).1).count();
        assert!(stops * ORDERS_IN > 15, "{stops}");
    }

    /// A long history that is needed again comes back from the trash as one pack, and without a list of the packs for
    /// every commit, whoever stores it again. Others wait for that: for the lock of the collection, or for the writer.
    #[test]
    fn a_long_history_comes_back_from_the_trash_at_once() {
        let tmp = TempDir::new("gc-comes-back");
        let mut line = vec![Graph::directed().commit("root")];
        for n in 1..2 * PACKED_AT_ONCE {
            line.push(line[n - 1].branch().commit(&n.to_string()));
        }
        let id = line[line.len() - 1].commit_id();
        // The collection finds a new ref when it looks again, or a writer finds the history in the trash.
        for at in ["refs: listed", "gc: discarded"] {
            for packed in [false, true] {
                let context = format!("{at}, packed: {packed}");
                let repo = Repository::init(tmp.0.join(context.replace(':', ""))).unwrap();
                for version in &line[if packed { line.len() - 1 } else { 0 }..] {
                    repo.store(version).unwrap();
                }
                let (writer, mut came) = (open(&repo), false);
                let hook = move |step: &str| {
                    if step == at && !came {
                        came = true;
                        writer.update_ref("again", Some(id), None).unwrap();
                    }
                };
                let handle = open(&repo);
                let before = LISTS.get();
                let gc = || interleaved(hook, || collect(&handle, Duration::ZERO));
                let (report, events) = traced(gc);
                let lists = LISTS.get() - before;
                assert!(report.removed.is_empty(), "{context}");
                let mut stored = Vec::new();
                for event in &events {
                    if let Event::Renamed(path) = event
                        && !path.starts_with(repo.path().join("refs"))
                        && path.parent() != Some(repo.path())
                        && path.extension().is_none_or(|end| end != "trash")
                    {
                        stored.push(path.parent().unwrap());
                    }
                }
                assert_eq!(stored, [repo.packs_dir()], "{context}");
                assert!(lists < PACKED_AT_ONCE / 2, "{context}: {lists} lists");
                holds(&repo, "again", id, &context);
                assert_eq!(open(&repo).log(id).unwrap().len(), line.len(), "{context}");
                check(&repo, &context);
            }
        }
    }

    /// A disk can be full. So nothing is written before everything is deleted that needs no space for that, and
    /// then never more than one pack before the old one is gone.
    #[test]
    fn space_is_freed_before_it_is_needed() {
        let tmp = TempDir::new("gc-space");
        let repo = Repository::init(tmp.0.join("repo")).unwrap();
        let ([small, large, lost], _) = with_garbage_in_packs(&repo, false);
        let (report, events) = traced(|| collect(&repo, Duration::ZERO));
        assert_eq!(
            (report.reachable, report.removed.len(), report.loose),
            (7, 4, 0)
        );
        let mut told = Vec::new();
        for event in events {
            let (what, path) = match event {
                Event::Renamed(path) => ("moved", path),
                Event::Removed(path) => ("deleted", path),
                _ => continue,
            };
            let path = path.with_extension("");
            let pack = [("small", &small), ("large", &large), ("lost", &lost)];
            let pack = pack
                .iter()
                .find(|(_, old)| path.with_extension("") == old.with_extension(""));
            told.push(match pack {
                Some((name, _)) => format!("{what} {name}"),
                None if path.starts_with(repo.packs_dir()) => "written".into(),
                None => format!("{what} file"),
            });
        }
        assert_eq!(
            told,
            [
                "moved file",
                "moved lost",
                "deleted file",
                "deleted lost",
                "written",
                "moved small",
                "deleted small",
                "written",
                "moved large",
                "deleted large",
            ]
        );
        check(&repo, "after all");
    }

    /// What the garbage in a pack builds on stays for as long as that pack does, wherever it is and whatever
    /// stops the collection.
    #[test]
    fn garbage_in_a_pack_keeps_its_history_until_its_turn() {
        let tmp = TempDir::new("gc-turns");
        for at in steps(2) {
            let repo = Repository::init(tmp.0.join(format!("run {at}"))).unwrap();
            with_garbage_in_packs(&repo, true);
            let crashed = crash(at, || {
                let report = collect(&open(&repo), Duration::ZERO);
                assert_eq!((report.reachable, report.removed.len()), (7, 4));
            });
            let repo = open(&repo);
            for id in outside(&repo) {
                let log = repo.log(id);
                log.unwrap_or_else(|e| panic!("stopped at step {at}: {e}"));
            }
            collect(&repo, Duration::ZERO);
            check(&repo, &format!("stopped at step {at}"));
            if !crashed {
                assert!(at > 15, "{at}");
                break;
            }
        }
    }

    /// A writer may have stored a commit again and not have made that durable yet.
    #[test]
    fn a_commit_is_durable_before_its_copy_in_the_trash_is_deleted() {
        let mut scene = Scene::new("gc-durable");
        let repo = scene.repository();
        let id = repo.get_ref("main").unwrap().unwrap();
        let (object, copy) = (repo.object_path(id), repo.trash_path(id));
        fs::copy(&object, &copy).unwrap();
        let (report, events) = traced(|| collect(&repo, Duration::ZERO));
        assert!(!report.removed.contains(&id) && object.is_file() && !copy.exists());
        let at = |event: Event| events.iter().position(|e| *e == event).unwrap();
        let synced = at(Event::Synced(parent_dir(&object).to_path_buf()));
        assert!(synced < at(Event::Removed(copy)), "{events:?}");
    }

    /// A cancellation ([`crate::cancel`]) comes between the files: it leaves no temporary file and no
    /// lock, every ref is where it was or where it was to go, and another attempt succeeds.
    #[test]
    fn a_cancelled_operation_leaves_a_whole_repository() {
        type Operation = fn(&Repository, &Scene) -> Result<()>;
        let mut scene = Scene::new("gc-cancel");
        let operations: [(&str, Operation); 7] = [
            ("publish", |repo, scene| {
                repo.publish("again", &scene.next, None).map(drop)
            }),
            ("replay", |repo, _| {
                // Somebody else has moved `main` since.
                let root = repo.checkout("main")?.parent().expect("a root");
                let mut g = root.branch();
                g.add_node("late")?;
                let late = g.commit("late");
                repo.publish("main", &late, Some(root.commit_id()))
                    .map(drop)
            }),
            ("pull", |repo, scene| {
                repo.pull(&scene.other, "joined").map(drop)
            }),
            ("copy", |repo, scene| {
                repo.update_ref("main", None, repo.get_ref("main")?)?;
                repo.copy_refs_from(&scene.other)
            }),
            ("push", |repo, scene| {
                scene.other.push(repo, "trial").map(drop)
            }),
            ("compact", |repo, _| repo.compact_ref("main", 0).map(drop)),
            ("collect", |repo, _| {
                repo.gc(&GcOptions::new().with_min_age(Duration::ZERO))
                    .map(drop)
            }),
        ];
        for (name, run) in operations {
            let refs = |repo: &Repository| repo.refs().unwrap();
            let before = refs(&scene.repository());
            let after = {
                let repo = scene.repository();
                run(&repo, &scene).unwrap();
                refs(&repo)
            };
            let (mut at, mut stopped) = (0, 0);
            loop {
                let repo = scene.repository();
                let handle = open(&repo);
                let done = run_until(at, || run(&handle, &scene).unwrap()).is_some();
                let context = format!("{name}, stopped at poll {at}");
                let files = repo.temporary_files().unwrap();
                assert!(files.is_empty(), "{context}: {files:?}");
                assert!(!repo.path().join("gc.lock").exists(), "{context}");
                for (what, id) in refs(&repo) {
                    let there = |refs: &[(String, CommitId)]| refs.contains(&(what.clone(), id));
                    assert!(there(&before) || there(&after), "{context}: {what}");
                    repo.log(id)
                        .unwrap_or_else(|e| panic!("{context}: {what}: {e}"));
                }
                if done {
                    assert_eq!(refs(&repo), after, "{context}");
                    break;
                }
                // The same handle goes on, with what it remembers.
                run(&handle, &scene).unwrap_or_else(|e| panic!("{context}: {e}"));
                collect(&handle, Duration::ZERO);
                check(&repo, &context);
                stopped += 1;
                at += 1 + at / 8;
            }
            assert!(stopped > 9, "{name}: {stopped}");
        }
    }

    /// The same for one that does little but take a lock and let it go, stopped at each of its polls.
    #[test]
    fn a_cancelled_operation_leaves_no_lock() {
        let mut scene = Scene::new("gc-locks");
        let repo = scene.repository();
        let id = scene.old.commit_id();
        let mut at = 0;
        while run_until(at, || repo.update_ref("new", Some(id), None).unwrap()).is_none() {
            let left = fs::read_dir(repo.path().join("refs")).unwrap();
            let mut names = left.map(|entry| entry.unwrap().file_name());
            let lock = names.find(|name| name.to_string_lossy().ends_with(".lock"));
            assert_eq!(lock, None, "stopped at poll {at}");
            repo.update_ref("new", None, repo.get_ref("new").unwrap())
                .unwrap();
            at += 1;
        }
        assert!(at > 3, "{at}");
    }

    /// Somebody else holds the lock of a ref. Whoever waits for it can be called off, also when the
    /// lock is free by the time that they notice.
    #[test]
    fn a_wait_for_a_lock_ends_with_the_token() {
        let mut scene = Scene::new("gc-waits");
        let repo = open(&scene.repository()).with_lock_timeout(Duration::from_secs(120));
        repo.update_ref("main", None, repo.get_ref("main").unwrap())
            .unwrap();
        let lock = repo.path().join("refs").join("joined.lock");
        fs::write(&lock, "somebody else").unwrap();
        let begun = Instant::now();
        let operations: [&dyn Fn() -> Result<()>; 2] =
            [&|| repo.pull(&scene.other, "joined").map(drop), &|| {
                repo.copy_refs_from(&scene.other)
            }];
        for run in operations {
            let token = CancelToken::with_timeout(Duration::from_millis(100));
            let stopped = cancel::run(&token, run);
            assert_eq!(stopped, Err(Error::Cancelled { timed_out: true }));
            assert_eq!(repo.get_ref("joined").unwrap(), None);
        }
        assert!(begun.elapsed() < Duration::from_secs(100));
        let id = scene.old.commit_id();
        for _ in 0..20 {
            let token = CancelToken::new();
            let stopped = std::thread::scope(|s| {
                let wait = s.spawn(|| {
                    let nothing_begins = |at: &str| assert_ne!(at, "ref: locked");
                    interleaved(nothing_begins, || {
                        cancel::run(&token, || repo.update_ref("joined", Some(id), None))
                    })
                });
                std::thread::sleep(Duration::from_millis(10));
                token.cancel();
                fs::remove_file(&lock).unwrap();
                wait.join().unwrap()
            });
            assert_eq!(stopped, Err(Error::Cancelled { timed_out: false }));
            assert_eq!(repo.get_ref("joined").unwrap(), None);
            assert!(!lock.exists());
            fs::write(&lock, "somebody else").unwrap();
        }
    }

    /// A handle does not load any more what its collection has deleted, however far that came.
    #[test]
    fn a_cancelled_collection_forgets_what_it_has_deleted() {
        let mut scene = Scene::new("gc-forgets");
        let (mut at, mut partly) = (0, 0);
        loop {
            let repo = scene.repository();
            let stored = repo.stored(Repository::object_path).unwrap();
            for &id in stored.keys() {
                repo.load(id).unwrap();
            }
            let done = run_until(at, || collect(&repo, Duration::ZERO)).is_some();
            let gone = stored.keys().filter(|id| !repo.contains(**id)).count();
            for &id in stored.keys() {
                let loads = repo.load(id).is_ok();
                assert_eq!(loads, repo.contains(id), "stopped at poll {at}: {id}");
            }
            if done {
                assert!(gone > 1, "{gone}");
                break;
            }
            partly += usize::from(gone > 0);
            at += 1;
        }
        assert!(partly > 0);
    }

    /// Puts the bytes of object `id`, which is in a pack, into the trash as well: an operation was ended there.
    fn leave_in_trash(repo: &Repository, id: CommitId, age: Duration) {
        let path = repo.trash_path(id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, repo.read_checked(id).unwrap()).unwrap();
        set_age(&path, age);
    }

    /// A commit whose file in the trash is deleted, but which is in a pack, is not gone.
    #[test]
    fn a_collection_forgets_only_what_is_gone() {
        let mut scene = Scene::new("gc-remembers");
        scene.packed = true;
        let repo = scene.repository();
        let tip = repo.checkout("main").unwrap();
        let root = repo.log(tip.commit_id()).unwrap()[0].id;
        leave_in_trash(&repo, root, 3 * HOUR);
        assert_eq!(collect(&repo, HOUR).removed.len(), 2);
        assert!(!repo.trash_path(root).exists());
        let again = repo.load(root).unwrap();
        assert!(again.is_ancestor_of(&tip), "another version");
        check(&repo, "after");
    }

    /// The states in which an interrupted `pack` or `gc` leaves two copies, one of them in the trash, and the
    /// other one is damaged since.
    #[test]
    fn an_intact_copy_in_the_trash_takes_the_place_of_a_damaged_one() {
        let mut scene = Scene::new("gc-last-copy");
        let damage = |path: &Path, object: &[u8]| {
            let mut bytes = fs::read(path).unwrap();
            let at = bytes.windows(object.len()).position(|w| w == object);
            bytes[at.unwrap() + object.len() - 1] ^= 1;
            fs::write(path, bytes).unwrap();
        };
        // The file was moved into a pack; a pack was written anew; the file was stored again.
        for (state, packed) in [("A", true), ("B", true), ("C", false)] {
            for mend in [HOUR, Duration::ZERO, Duration::MAX] {
                let context = format!("{state}, {mend:?}");
                scene.packed = packed;
                let repo = scene.repository();
                let id = repo.log(repo.get_ref("main").unwrap().unwrap()).unwrap()[0].id;
                let object = repo.read_checked(id).unwrap();
                let outside = match packed {
                    true => repo.current_packs().unwrap()[0].path.clone(),
                    false => repo.object_path(id),
                };
                if state == "B" {
                    let trash = repo.current_packs().unwrap()[0].trash_path();
                    fs::copy(&outside, trash).unwrap();
                } else {
                    leave_in_trash(&repo, id, 2 * HOUR);
                }
                damage(&outside, &object);
                let repo = open(&repo);
                repo.checkout("main").unwrap();
                if mend == Duration::MAX {
                    let empty = Repository::init(scene.tmp.0.join(format!("empty {state}")));
                    let report = repo.repair(&empty.unwrap()).unwrap();
                    assert_eq!(report.mended, [id], "{context}");
                    assert!(report.left.is_ok(), "{context}");
                } else {
                    collect(&repo, mend);
                }
                let after = open(&repo);
                let load = after.checkout("main").and_then(|_| after.verify(None));
                let report = load.unwrap_or_else(|e| panic!("{context}: {e}"));
                assert!(report.is_ok(), "{context}: {report:?}");
                collect(&repo, Duration::ZERO);
                check(&repo, &context);
            }
        }
    }

    /// The same for a repository that the operation itself creates, once it has read the refs of the other
    /// one: it can be opened, and another attempt goes on from there.
    #[test]
    fn a_cancelled_copy_into_a_new_directory_leaves_a_repository() {
        let scene = Scene::new("gc-clone");
        let tmp = TempDir::new("clone");
        let (mut at, mut stopped) = (0, 0);
        loop {
            let path = tmp.0.join(at.to_string());
            let copied = run_until(at, || {
                Repository::clone_from(&scene.other, &path).unwrap();
            });
            if copied.is_some() || path.exists() {
                let copy = Repository::open(&path).unwrap_or_else(|e| panic!("poll {at}: {e}"));
                copy.copy_refs_from(&scene.other).unwrap();
                assert_eq!(copy.refs().unwrap(), scene.other.refs().unwrap());
                check(&copy, &format!("stopped at poll {at}"));
                stopped += 1;
            }
            if copied.is_some() {
                break;
            }
            at += 1 + at / 8;
        }
        assert!(stopped > 9, "{stopped}");
    }

    #[test]
    fn what_an_interrupted_writer_leaves_behind_is_deleted() {
        let mut scene = Scene::new("gc-leftovers");
        let mut left_behind = 0;
        for at in 0.. {
            let repo = scene.repository();
            let writer = open(&repo);
            if !crash(at, || {
                writer.publish("team/again", &scene.next, None).unwrap();
            }) {
                break;
            }
            let files = repo.temporary_files().unwrap();
            left_behind += files.len();
            // An old one is not waited for, and a new one until it has not changed for a while. A dry
            // run counts them, too.
            let repo = repo.with_lock_timeout(Duration::from_millis(20));
            for path in files.iter().filter(|_| at % 2 == 0) {
                set_age(path, HOUR);
            }
            let options = GcOptions::new().with_min_age(Duration::ZERO);
            let preview = repo.gc(&options.clone().with_dry_run(true)).unwrap();
            assert_eq!(repo.temporary_files().unwrap(), files, "step {at}");
            let report = repo.gc(&options).unwrap();
            assert_eq!(report.temporary_files, files.len(), "step {at}");
            assert_eq!(preview.temporary_files, files.len(), "step {at}");
            assert_eq!(preview.removed, report.removed, "step {at}");
            assert_eq!(preview.freed_bytes, report.freed_bytes, "step {at}");
            check(&repo, &format!("step {at}"));
        }
        assert!(left_behind > 3, "{left_behind}");
    }

    #[test]
    fn what_is_left_of_an_interrupted_creation_is_deleted() {
        let tmp = TempDir::new("gc-creation");
        let mut left_behind = 0;
        for at in 0.. {
            let path = tmp.0.join(format!("run {at}"));
            let crashed = crash(at, || drop(Repository::init(&path).unwrap()));
            let repo = Repository::init(&path).unwrap();
            let repo = repo.with_lock_timeout(Duration::from_millis(20));
            // Somebody else's.
            fs::write(path.join(".notes.tmp"), "notes").unwrap();
            let files = repo.temporary_files().unwrap().len();
            left_behind += files;
            let preview = repo.gc(&GcOptions::new().with_dry_run(true)).unwrap();
            assert_eq!(preview.temporary_files, files, "step {at}");
            assert_eq!(collect(&repo, HOUR).temporary_files, files, "step {at}");
            let mut names: Vec<_> = (fs::read_dir(&path).unwrap())
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort_unstable();
            assert_eq!(
                names,
                [".notes.tmp", MARKER, "objects", "refs"],
                "step {at}"
            );
            if !crashed {
                break;
            }
        }
        assert!(left_behind > 0);
    }
}
