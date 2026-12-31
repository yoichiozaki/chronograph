//! Packs: files that hold many objects each, so that a long history needs neither a file nor a sync for
//! every commit. `docs/format.md` ("Packs") specifies them; how they are made and joined is in
//! [`packing`](super::packing).
//!
//! A handle keeps the indexes of the packs that it knows, but no open files. The name of a pack never comes
//! back with another content. What the handle knows is therefore right for as long as the file is there, and
//! to say that an object is in no pack it lists the directory again.
//!
//! # On Windows
//!
//! An open file can be renamed and deleted there only if everybody who has it open has allowed that
//! (`FILE_SHARE_DELETE`), and a deleted one can keep its name until the last of them closes it. This is how a
//! reader, a `pack` and a `gc` get along:
//!
//! - A reader opens a pack for one read at a time, with `std::fs::File`, which allows both. So it keeps
//!   nobody from deleting the pack, and its read ends well. The next one does not find the file or is denied
//!   it, and the reader looks for the object in the packs that there are now.
//! - `pack`, `gc` and `repair` exclude each other by `gc.lock`. They write the new pack first, under a
//!   random name, so no name that is still taken is in the way.
//! - Other programs, such as a virus scanner, may not allow it. [`retrying`] waits for them. If
//!   that is not enough, the old pack stays beside the new one. Both hold the same objects, so nobody reads
//!   anything wrong. `pack` goes on, `gc` and `repair` fail, and the next one deletes the old pack without
//!   writing its objects again.
//! - A pack that `gc` has moved into the trash and cannot delete is deleted by the next `gc`. Until then it is
//!   the last place where objects are looked for.
//! - What is deleted and still has its name can be listed but not opened. [`Repository::list_packs`]
//!   leaves it out.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::copies::Turns;
use super::files::{
    Unfinished, Unwritten, entries_in, flush, io_error, is_damage, no_directory, reading, retrying,
    sync_dir, try_create_dirs, try_write_atomic,
};
use super::object::{LONGEST_HEADER, OBJECT_MAGIC, decode_object, sha256};
use super::{CommitId, MARKER, MARKER_TEXT, PACKS_TEXT, Repository};
use crate::cancel::{self, Aside, poll};
use crate::error::{Error, Result};
use crate::sha256::{Sha256, hex};

/// What the files of packs are called.
const EXTENSION: &str = "pack";
const MAGIC: &[u8; 8] = b"CHRPACK\0";
const VERSION: u16 = 1;
/// Magic and version.
const START: u64 = 8 + 2;
/// What is in front of the bytes of an object: its ID, time and length.
pub(super) const RECORD: u64 = 32 + 8 + 8;
/// An object in the index: its ID, where its bytes begin, its length and its time.
const ENTRY: usize = 32 + 8 + 8 + 8;
const END_MAGIC: &[u8; 8] = b"CHRPKEND";
/// Where the index begins, the number of objects, a checksum and a magic.
const END: u64 = 8 + 8 + 32 + 8;

/// How much is read at once around an object, at first and at most.
const SHORTEST: usize = 16 << 10;
const LONGEST: usize = 1 << 20;

fn nanoseconds(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |t| u64::try_from(t.as_nanos()).unwrap_or(u64::MAX))
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("eight bytes"))
}

/// Where a pack holds an object.
#[derive(Clone, Copy)]
pub(super) struct Entry {
    pub(super) id: CommitId,
    at: u64,
    pub(super) len: u64,
    time: u64,
}

impl Entry {
    /// When the object was last stored, according to the pack.
    pub(super) fn time(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_nanos(self.time)
    }

    /// Whether both are for the same place in one pack.
    pub(super) fn is_at(&self, other: Entry) -> bool {
        self.at == other.at
    }

    fn read(bytes: &[u8]) -> Entry {
        Entry {
            id: CommitId(bytes[..32].try_into().expect("an ID")),
            at: number(&bytes[32..40]),
            len: number(&bytes[40..48]),
            time: number(&bytes[48..56]),
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend(self.id.0);
        for n in [self.at, self.len, self.time] {
            out.extend(n.to_le_bytes());
        }
    }

    /// What is in front of the object.
    fn record(&self) -> Vec<u8> {
        let mut out = self.id.0.to_vec();
        out.extend(self.time.to_le_bytes());
        out.extend(self.len.to_le_bytes());
        out
    }
}

/// The part of a file that was read last. Whoever goes on next to it, forwards or backwards, gets
/// longer and longer parts, so that a whole history is read in long stretches.
struct Window {
    start: u64,
    data: Vec<u8>,
    size: usize,
}

impl Window {
    fn new() -> Window {
        Window {
            start: 0,
            data: Vec::new(),
            size: SHORTEST,
        }
    }

    /// The `len` bytes from `at` on of the file at `path`, which has `end` bytes.
    fn read(&mut self, path: &Path, at: u64, len: usize, end: u64) -> io::Result<Vec<u8>> {
        let after = at.checked_add(len as u64).filter(|&after| after <= end);
        let after = after.ok_or(io::ErrorKind::UnexpectedEof)?;
        let known = self.start + self.data.len() as u64;
        if at < self.start || after > known {
            if len >= LONGEST {
                return read_part(path, at, len);
            }
            let near = self.size as u64;
            let is_near = !self.data.is_empty() && at + near >= self.start && at <= known + near;
            self.size = match is_near {
                true => (self.size * 4).min(LONGEST),
                false => SHORTEST,
            };
            let size = self.size.max(len) as u64;
            let start = match is_near && at < self.start {
                true => after.saturating_sub(size),
                false => at.min(end.saturating_sub(size)),
            };
            self.data.clear();
            let part = read_part(path, start, size.min(end - start) as usize)?;
            (self.start, self.data) = (start, part);
        }
        let from = (at - self.start) as usize;
        Ok(self.data[from..from + len].to_vec())
    }
}

/// Reads a part of the file at `path`.
fn read_part(path: &Path, at: u64, len: usize) -> io::Result<Vec<u8>> {
    reading(path, || {
        let mut file = fs::File::open(path)?;
        file.seek(SeekFrom::Start(at))?;
        let mut data = vec![0; len];
        file.read_exact(&mut data)?;
        Ok(data)
    })
}

/// What is known about the file of a pack.
struct Content {
    /// The entries as in the file, sorted by ID.
    index: Vec<u8>,
    size: u64,
    /// What is wrong with the index in the file; then this one was made from the records.
    damage: Option<String>,
    /// Whether there are bytes that no object was found in, or some are missing or damaged.
    gaps: bool,
    window: Mutex<Window>,
}

/// Why the index of a pack is not used.
enum Unusable {
    Damaged(String),
    Unsupported,
    Io(io::Error),
}

impl From<io::Error> for Unusable {
    fn from(e: io::Error) -> Unusable {
        match is_damage(&e) {
            true => Unusable::Damaged(format!("its index cannot be read ({e})")),
            false => Unusable::Io(e),
        }
    }
}

impl Content {
    /// Reads the index of the pack at `path`, or makes it again from the records if it is damaged.
    fn open(path: &Path) -> Result<Content> {
        let failed = |e| io_error(path, e);
        let metadata = retrying(path, || fs::metadata(path)).map_err(failed)?;
        let size = metadata.len();
        let (index, damage, gaps) = match read_index(path, size) {
            Ok(index) => (index, None, false),
            Err(Unusable::Damaged(why)) => {
                let (index, gaps) = scan(path, size).map_err(failed)?;
                (index, Some(why), gaps)
            }
            Err(Unusable::Unsupported) => {
                return Err(Error::Io {
                    path: path.display().to_string(),
                    message: "unsupported pack format".into(),
                    raw_os_error: None,
                });
            }
            Err(Unusable::Io(e)) => return Err(failed(e)),
        };
        Ok(Content {
            index,
            size,
            damage,
            gaps,
            window: Mutex::new(Window::new()),
        })
    }

    fn entries(&self) -> impl Iterator<Item = Entry> {
        self.index
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .map(|e| Entry::read(e))
    }

    fn find(&self, id: CommitId) -> Option<Entry> {
        let (mut low, mut high) = (0, self.index.len() / ENTRY);
        while low < high {
            let middle = usize::midpoint(low, high);
            let entry = &self.index[middle * ENTRY..][..ENTRY];
            match entry[..32].cmp(&id.0[..]) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(Entry::read(entry)),
            }
        }
        None
    }
}

fn read_index(path: &Path, size: u64) -> std::result::Result<Vec<u8>, Unusable> {
    let damaged = |why: &str| Err(Unusable::Damaged(why.into()));
    if size < START + END {
        return damaged("it is cut");
    }
    let start = read_part(path, 0, START as usize)?;
    let end = read_part(path, size - END, END as usize)?;
    if end[48..] != END_MAGIC[..] {
        return damaged("its end is missing or damaged");
    }
    let (at, count) = (number(&end[..8]), number(&end[8..16]));
    let length = size - END;
    if at < START || at > length || (length - at) != count.saturating_mul(ENTRY as u64) {
        return damaged("its end is damaged");
    }
    let index = read_part(path, at, (length - at) as usize)?;
    if checksum(&start, &index, &end[..16]) != end[16..48] {
        return damaged("its index does not match its checksum");
    }
    if start[..8] != MAGIC[..] {
        return damaged("it does not begin as a pack");
    }
    if start[8..] != VERSION.to_le_bytes() {
        return Err(Unusable::Unsupported);
    }
    let mut before = None;
    for entry in index.as_chunks::<ENTRY>().0.iter().map(|e| Entry::read(e)) {
        let fits = entry.at >= START + RECORD
            && (entry.at.checked_add(entry.len)).is_some_and(|after| after <= at);
        if !fits || before.is_some_and(|before| before >= entry.id) {
            return damaged("its index is not in order");
        }
        before = Some(entry.id);
    }
    Ok(index)
}

fn checksum(start: &[u8], index: &[u8], numbers: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [start, index, numbers] {
        hash.update(part);
    }
    hash.finish()
}

/// Makes the index of a pack from its records, and tells whether it has gaps (see [`Content`]).
fn scan(path: &Path, size: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut found = Scanned::default();
    // What the disk does not give back ends the pack.
    match scan_records(path, size, &mut found) {
        Err(e) if is_damage(&e) => found.gaps = true,
        other => other?,
    }
    let Scanned {
        intact,
        mut entries,
        gaps,
    } = found;
    entries.extend(intact);
    let mut index = Vec::with_capacity(entries.len() * ENTRY);
    entries.values().for_each(|entry| entry.write(&mut index));
    Ok((index, gaps))
}

/// What the records of a pack say.
#[derive(Default)]
struct Scanned {
    /// The objects under the IDs that their bytes have.
    intact: BTreeMap<CommitId, Entry>,
    /// Those whose bytes have another ID than the one in front of them, under the latter: one of the two is
    /// damaged. If the bytes are those of a commit, it is in `intact`, too.
    entries: BTreeMap<CommitId, Entry>,
    /// See [`Content`].
    gaps: bool,
}

impl Scanned {
    /// Adds the object with these `bytes` and what is in front of it; `false` if they are not those of a commit.
    fn add(&mut self, entry: Entry, bytes: &[u8]) -> bool {
        let id = CommitId(sha256(bytes));
        if id != entry.id {
            if decode_object(bytes).is_err() {
                return false;
            }
            self.entries.entry(entry.id).or_insert(entry);
        }
        self.intact.entry(id).or_insert(Entry { id, ..entry });
        true
    }
}

fn scan_records(path: &Path, size: u64, found: &mut Scanned) -> io::Result<()> {
    let mut window = Window::new();
    let mut read = |at: u64, len: usize| window.read(path, at, len, size);
    // Where the records end if the end of the file is right, and whether the number of objects says the same.
    // It may be what is damaged, so this never ends the search: it counts only where a record ends there, too.
    let (mut told, mut counted) = (None, false);
    if size >= START + END {
        let end = read(size - END, END as usize)?;
        let (at, count) = (number(&end[..8]), number(&end[8..16]));
        if end[48..] == END_MAGIC[..] && (START..=size - END).contains(&at) {
            told = Some(at);
            counted = size - END - at == count.saturating_mul(ENTRY as u64);
        }
    }
    const HEAD: usize = RECORD as usize + 8;
    let mut at = START;
    let mut search = false; // Whether the last record did not lead to this one.
    while at + HEAD as u64 <= size {
        poll();
        let head = read(at, HEAD)?;
        let is_record = head[48..] == OBJECT_MAGIC[..];
        let mut entry = Entry {
            id: CommitId(head[..32].try_into().expect("an ID")),
            time: number(&head[32..40]),
            len: number(&head[40..48]),
            at: at + RECORD,
        };
        let after = entry.at.checked_add(entry.len);
        if is_record
            && entry.len >= 8
            && let Some(after) = after.filter(|&after| after <= size)
        {
            let whole = found.add(entry, &read(entry.at, entry.len as usize)?);
            let leads_on = !search
                && (after == size
                    || told == Some(after)
                    || after + HEAD as u64 <= size && read(after + RECORD, 8)? == OBJECT_MAGIC[..]);
            if whole {
                found.gaps |= search;
                (at, search) = (after, false);
                continue;
            }
            if leads_on {
                // Damaged. (But its length can lead to a wrong place, so the search goes on inside of it.)
                found.entries.entry(entry.id).or_insert(entry);
                found.gaps = true;
            }
        }
        // The index begins here.
        let is_first = |map: &BTreeMap<CommitId, Entry>| {
            let first = map.keys().next();
            first.is_some_and(|first| head[..32] == first.0[..])
        };
        let is_index =
            (counted && told == Some(at)) || is_first(&found.intact) || is_first(&found.entries);
        if !search && !is_record && is_index {
            return Ok(());
        }
        search = true;
        // The next place where a record can be.
        let mut from = at + 1 + RECORD;
        let next = loop {
            let len = (size.saturating_sub(from)).min(LONGEST as u64 / 2) as usize;
            if len < 8 {
                break size;
            }
            let part = read(from, len)?;
            if let Some(n) = part.windows(8).position(|w| w == OBJECT_MAGIC) {
                break from + n as u64 - RECORD;
            }
            from += len as u64 - 7;
        };
        at = next;
        // If only the length is wrong, the object ends there, or where the index begins.
        let ends = [Some(next), told.filter(|&told| told < next)];
        for after in ends.into_iter().flatten() {
            if is_record && after >= entry.at + 8 {
                entry.len = after - entry.at;
                if found.add(entry, &read(entry.at, entry.len as usize)?) {
                    found.gaps = true;
                    (at, search) = (after, false);
                    break;
                }
            }
        }
    }
    // Nothing was where the index should be.
    found.gaps = true;
    Ok(())
}

/// A pack in the repository.
#[derive(Clone)]
pub(super) struct Pack {
    name: String,
    pub(super) path: PathBuf,
    /// Whether a garbage collection may delete it (see [`gc`](super::gc)).
    pub(super) trash: bool,
    content: Arc<Content>,
}

impl Pack {
    pub(super) fn len(&self) -> usize {
        self.content.index.len() / ENTRY
    }

    /// All objects in it, sorted by ID.
    pub(super) fn entries(&self) -> impl Iterator<Item = Entry> {
        self.content.entries()
    }

    /// All objects in it, in the order of the file: each after those that it links to.
    pub(super) fn oldest_first(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self.entries().collect();
        entries.sort_unstable_by_key(|entry| entry.at);
        entries
    }

    pub(super) fn find(&self, id: CommitId) -> Option<Entry> {
        self.content.find(id)
    }

    /// Whether it holds every object of `other`.
    pub(super) fn has_all_of(&self, other: &Pack) -> bool {
        other.entries().all(|entry| self.find(entry.id).is_some())
    }

    /// What is wrong with its index, if anything is.
    pub(super) fn damage(&self) -> Option<&str> {
        self.content.damage.as_deref()
    }

    /// Whether it may have held more than was found in it.
    pub(super) fn has_gaps(&self) -> bool {
        self.content.gaps
    }

    fn part(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let window = self.content.window.lock();
        let mut window = window.unwrap_or_else(PoisonError::into_inner);
        window.read(&self.path, at, len, self.content.size)
    }

    /// The bytes of an object, not checked.
    pub(super) fn read(&self, entry: Entry) -> io::Result<Vec<u8>> {
        self.part(entry.at, entry.len as usize)
    }

    /// The bytes of an object if they match its ID.
    pub(super) fn read_intact(&self, entry: Entry) -> Option<Vec<u8>> {
        let bytes = self.read(entry).ok()?;
        (sha256(&bytes) == entry.id.0).then_some(bytes)
    }

    /// The first bytes of an object, enough for [`links_in`](super::object::links_in).
    pub(super) fn read_header(&self, entry: Entry) -> io::Result<Vec<u8>> {
        self.part(entry.at, (entry.len as usize).min(LONGEST_HEADER))
    }

    /// What is wrong with the pack, except for its objects.
    pub(super) fn check(&self) -> io::Result<Option<String>> {
        if let Some(why) = self.damage() {
            return Ok(Some(why.into()));
        }
        for entry in self.oldest_first() {
            cancel::check();
            match self.part(entry.at - RECORD, RECORD as usize) {
                Ok(record) if record == entry.record() => {}
                Err(e) if !is_damage(&e) => return Err(e),
                _ => {
                    let why = format!("what is in front of commit object {} is damaged", entry.id);
                    return Ok(Some(why));
                }
            }
        }
        Ok(None)
    }

    /// What its file is called after a move into the trash.
    pub(super) fn trash_path(&self) -> PathBuf {
        self.path.with_file_name(file_name(&self.name, true))
    }
}

/// The packs that a handle knows, if it has looked.
#[derive(Default)]
pub(super) struct Packs(Mutex<Option<Arc<PackList>>>);

/// The packs of a repository at one moment, sorted by name.
#[derive(Default)]
pub(super) struct PackList(Vec<Pack>);

impl Deref for PackList {
    type Target = [Pack];

    fn deref(&self) -> &[Pack] {
        &self.0
    }
}

impl PackList {
    /// The packs outside of the trash.
    pub(super) fn outside(&self) -> impl Iterator<Item = &Pack> {
        self.iter().filter(|pack| !pack.trash)
    }

    /// The packs in the trash.
    pub(super) fn trash(&self) -> impl Iterator<Item = &Pack> {
        self.iter().filter(|pack| pack.trash)
    }

    /// The latest time of object `id` in a pack outside of the trash that holds it intact.
    pub(super) fn intact_since(&self, id: CommitId) -> Option<SystemTime> {
        let intact = |(pack, at): &(&Pack, Entry)| pack.read_intact(*at).is_some();
        let times = self.copies_outside(id).filter(intact);
        times.map(|(_, at)| at.time()).max()
    }

    /// The copies of object `id`, those outside of the trash first.
    pub(super) fn copies(&self, id: CommitId) -> impl Iterator<Item = (&Pack, Entry)> {
        let trash = self.trash().filter_map(move |p| Some((p, p.find(id)?)));
        self.copies_outside(id).chain(trash)
    }

    /// The copies of object `id` outside of the trash.
    pub(super) fn copies_outside(&self, id: CommitId) -> impl Iterator<Item = (&Pack, Entry)> {
        self.outside().filter_map(move |p| Some((p, p.find(id)?)))
    }

    /// Whether a pack outside of the trash holds object `id`.
    pub(super) fn has(&self, id: CommitId) -> bool {
        self.copies_outside(id).next().is_some()
    }

    /// Whether a pack outside of the trash, other than `pack`, holds the object that `pack` has at
    /// `entry`, intact and with no earlier time. So it is after somebody has written `pack` anew and could not
    /// delete it.
    pub(super) fn has_in_another(&self, pack: &Pack, entry: Entry) -> bool {
        self.copies_outside(entry.id).any(|(other, copy)| {
            other.name != pack.name
                && other.damage().is_none()
                && copy.time >= entry.time
                && other.read_intact(copy).is_some()
        })
    }

    /// Whether no pack has come, moved or gone since `before`. Only then what was in none of them, and nowhere
    /// else in between, is not stored.
    pub(super) fn is_as(&self, before: &PackList) -> bool {
        let key = |pack: &Pack| (pack.name.clone(), pack.trash);
        before.iter().map(key).eq(self.iter().map(key))
    }
}

/// What the file of the pack called `name` is called, in the trash or outside.
fn file_name(name: &str, trash: bool) -> String {
    let end = if trash { ".trash" } else { "" };
    format!("{name}.{EXTENSION}{end}")
}

/// The name of the pack whose file is called `file`, and whether it is in the trash; `None` if that is no pack.
fn pack_name(file: &str) -> Option<(String, bool)> {
    let (name, _) = file.split_once('.').filter(|(name, _)| name.len() == 32)?;
    let trash = [false, true]
        .into_iter()
        .find(|&t| file_name(name, t) == file)?;
    Some((name.to_owned(), trash))
}

/// A pack that is being written.
pub(super) struct PackWriter<'a> {
    path: &'a Path,
    out: BufWriter<&'a fs::File>,
    at: u64,
    entries: Vec<Entry>,
    known: HashSet<CommitId>,
    /// When this began, by the clock of the file system and by ours.
    begun: (SystemTime, Instant),
}

impl PackWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let written = self.out.write_all(bytes);
        written.map_err(|e| io_error(self.path, e))?;
        self.at += bytes.len() as u64;
        Ok(())
    }

    /// Adds object `id`, stored at `time` or else now, unless the pack has it. A clock that was ahead may have
    /// given it a time in the future, with which it would be young for as long as that is: that becomes now.
    pub(super) fn put(
        &mut self,
        id: CommitId,
        time: Option<SystemTime>,
        bytes: &[u8],
    ) -> Result<()> {
        cancel::check();
        if !self.known.insert(id) {
            return Ok(());
        }
        let now = self.begun.0 + self.begun.1.elapsed();
        let entry = Entry {
            id,
            at: self.at + RECORD,
            len: bytes.len() as u64,
            time: nanoseconds(time.map_or(now, |time| time.min(now))),
        };
        self.write(&entry.record())?;
        self.write(bytes)?;
        self.entries.push(entry);
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.entries.sort_unstable_by_key(|entry| entry.id);
        let mut index = Vec::with_capacity(self.entries.len() * ENTRY);
        self.entries.iter().for_each(|e| e.write(&mut index));
        let mut end = self.at.to_le_bytes().to_vec();
        end.extend((self.entries.len() as u64).to_le_bytes());
        let mut start = MAGIC.to_vec();
        start.extend(VERSION.to_le_bytes());
        end.extend(checksum(&start, &index, &end));
        end.extend(END_MAGIC);
        self.write(&index)?;
        self.write(&end)?;
        let done = self.out.flush().and_then(|()| flush(self.out.get_ref()));
        done.map_err(|e| io_error(self.path, e))
    }
}

impl Repository {
    pub(super) fn packs_dir(&self) -> PathBuf {
        self.root.join("packs")
    }

    fn known_packs(&self) -> Option<Arc<PackList>> {
        let known = self.packs.0.lock();
        known.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The packs that this handle has seen last, without a look for new ones.
    pub(super) fn packs_at_hand(&self) -> Result<Arc<PackList>> {
        self.known_packs().map_or_else(|| self.current_packs(), Ok)
    }

    /// Reads everything about packs from the disk again when it is needed next.
    pub(super) fn forget_packs(&self) {
        let known = self.packs.0.lock();
        *known.unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The names of the packs, and whether each is in the trash.
    fn list_packs(&self) -> Result<Vec<(String, bool)>> {
        let dir = self.packs_dir();
        #[cfg(test)]
        super::tests::LISTS.set(super::tests::LISTS.get() + 1);
        let mut before = None;
        let mut turns = Turns::new();
        loop {
            turns.go_on(&dir, "the packs change faster than they can be listed")?;
            let mut names = Vec::new();
            for (name, is_dir) in entries_in(&dir).map_err(|e| io_error(&dir, e))? {
                let name = name.to_string_lossy();
                if let Some(pack) = pack_name(&name)
                    && !is_dir
                    // One that is deleted can still be in the list there.
                    && (cfg!(not(windows)) || dir.join(&*name).exists())
                {
                    names.push(pack);
                }
            }
            names.sort_unstable();
            // A list that is made while others replace a pack can lack both, the old one and the new one.
            if before.as_ref() == Some(&names) {
                return Ok(names);
            }
            before = Some(names);
        }
    }

    /// The packs that there are now.
    pub(super) fn current_packs(&self) -> Result<Arc<PackList>> {
        let mut turns = Turns::new();
        // What could not be opened, although it was in this list.
        let mut failed: Option<(Vec<(String, bool)>, Error)> = None;
        'again: loop {
            turns.go_on(
                &self.packs_dir(),
                "the packs change faster than they can be read",
            )?;
            let names = self.list_packs()?;
            if let Some((before, e)) = failed.take()
                && before == names
            {
                return Err(e);
            }
            let is_known = |(pack, (name, trash)): (&Pack, &(String, bool))| {
                pack.name == *name && pack.trash == *trash
            };
            let known = match self.known_packs() {
                Some(known)
                    if known.len() == names.len() && known.iter().zip(&names).all(is_known) =>
                {
                    return Ok(known);
                }
                known => known.unwrap_or_default(),
            };
            let mut packs = Vec::with_capacity(names.len());
            for (name, trash) in names.iter().cloned() {
                let path = self.packs_dir().join(file_name(&name, trash));
                let known = known.iter().find(|pack| pack.name == name);
                packs.push(Pack {
                    content: match known {
                        Some(pack) => pack.content.clone(),
                        None => match Content::open(&path) {
                            Ok(content) => Arc::new(content),
                            // Replaced or moved meanwhile.
                            Err(e @ Error::Io { .. }) if !path.exists() => {
                                failed = Some((names, e));
                                continue 'again;
                            }
                            Err(e) => return Err(e),
                        },
                    },
                    name,
                    path,
                    trash,
                });
            }
            let packs = Arc::new(PackList(packs));
            let known = self.packs.0.lock();
            *known.unwrap_or_else(PoisonError::into_inner) = Some(packs.clone());
            return Ok(packs);
        }
    }

    /// The packs that this handle knows, unless one that holds object `id` is not there any more. Others may have
    /// written one with it since.
    pub(super) fn packs_known_for(&self, id: CommitId) -> Option<Arc<PackList>> {
        let is_there = |(pack, _): (&Pack, Entry)| pack.path.exists();
        self.known_packs()
            .filter(|known| known.copies(id).all(is_there))
    }

    /// Packs among which the copies of object `id` are: those that this handle knows if one of them holds it
    /// outside of the trash and is still there, otherwise all that there are.
    pub(super) fn packs_with(&self, id: CommitId) -> Result<Arc<PackList>> {
        match self.packs_known_for(id) {
            Some(known) if known.has(id) => Ok(known),
            _ => self.current_packs(),
        }
    }

    /// Whether a pack outside of the trash holds object `id`.
    pub(super) fn is_packed(&self, id: CommitId) -> Result<bool> {
        Ok(self.packs_with(id)?.has(id))
    }

    /// Tells versions of the library that do not know packs to keep their hands off.
    fn allow_packs(&self) -> std::result::Result<(), Unwritten> {
        self.check()?;
        let marker = self.root.join(MARKER);
        let text = reading(&marker, || fs::read_to_string(&marker));
        if text.map_err(|e| io_error(&marker, e))? == MARKER_TEXT {
            let text = PACKS_TEXT.as_bytes();
            try_write_atomic(&marker, text, false, None, || Ok(()), || Ok(()))?;
        }
        Ok(())
    }

    /// Writes a new pack with what `fill` puts into it, and returns once it is durable; `false`, and
    /// no pack, if that is nothing. `ready` and what happens when a garbage collection deletes the
    /// temporary file are as for [`write_atomic`]: then everything begins again. It can be stopped
    /// until the pack is complete.
    pub(super) fn write_pack(
        &self,
        ready: impl Fn() -> Result<()>,
        mut fill: impl FnMut(&mut PackWriter<'_>) -> Result<()>,
    ) -> std::result::Result<bool, Unwritten> {
        self.allow_packs()?;
        let objects = self.root.join("objects");
        if !objects.is_dir() {
            return Err(no_directory(&objects).into());
        }
        let dir = self.packs_dir();
        try_create_dirs(&dir, &self.root).map_err(|(at, e)| Unwritten::new(at, e))?;
        let mut turns = Turns::new();
        loop {
            let aside = Aside::new(); // Nothing stops this before it is known what to delete.
            let created = Unfinished::create(&dir.join(EXTENSION));
            let (tmp, file) = created.map_err(|e| Unwritten::new(&dir, e))?;
            drop(aside);
            #[cfg(test)]
            super::tests::step("write: begun");
            ready()?;
            #[cfg(test)]
            super::tests::step("write: ready");
            let begun = file.metadata().and_then(|m| m.modified());
            let begun = begun.unwrap_or_else(|_| SystemTime::now());
            let mut pack = PackWriter {
                path: tmp.path(),
                out: BufWriter::with_capacity(LONGEST, &file),
                at: 0,
                entries: Vec::new(),
                known: HashSet::new(),
                begun: (begun, Instant::now()),
            };
            pack.write(MAGIC)?;
            pack.write(&VERSION.to_le_bytes())?;
            fill(&mut pack)?;
            if pack.entries.is_empty() {
                return Ok(false);
            }
            let _finish = Aside::new();
            pack.finish()?;
            drop(file);
            let name = format!("{}{:?}", tmp.path().display(), SystemTime::now());
            let name = &hex(&sha256(name.as_bytes()))[..32];
            let path = dir.join(file_name(name, false));
            match tmp.rename(&mut turns, |tmp| fs::rename(tmp, &path)) {
                None => continue,
                Some(renamed) => renamed.map_err(|e| Unwritten::new(&path, e))?,
            }
            tmp.done();
            #[cfg(test)]
            super::tests::observe(super::tests::Event::Renamed(path));
            #[cfg(test)]
            super::tests::step("write: done");
            sync_dir(&dir)?;
            // Somebody who was creating the repository at the same moment may have written its marker since.
            self.allow_packs()?;
            return Ok(true);
        }
    }
}
