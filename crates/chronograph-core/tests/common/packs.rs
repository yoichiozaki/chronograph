//! Packs, read and written as `docs/format.md` says and by nothing of the library, and the objects of a
//! repository wherever they are stored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chronograph_core::CommitId;

/// An object with the time at which it was stored, in nanoseconds since 1970.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub id: CommitId,
    pub time: u64,
    pub bytes: Vec<u8>,
}

/// SHA-256 as FIPS 180-4 describes it.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let primes = (2_u32..).filter(|n| (2..*n).all(|d| n % d != 0));
    let primes: Vec<f64> = primes.take(64).map(f64::from).collect();
    let bits = |root: f64| (root.fract() * 2_f64.powi(32)) as u32;
    let k: Vec<u32> = primes.iter().map(|p| bits(p.cbrt())).collect();
    let mut state: Vec<u32> = primes[..8].iter().map(|p| bits(p.sqrt())).collect();
    let mut message = data.to_vec();
    message.push(0x80);
    message.resize(message.len().next_multiple_of(64), 0);
    if message.len() - data.len() < 9 {
        message.resize(message.len() + 64, 0);
    }
    let end = message.len() - 8;
    message[end..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.chunks_exact(64) {
        let words = block.chunks_exact(4);
        let mut w: Vec<u32> = words
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
            .collect();
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let a = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
            let b = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
            let sum = w[i - 16].wrapping_add(a).wrapping_add(w[i - 7]);
            w.push(sum.wrapping_add(b));
        }
        let mut s = state.clone();
        for i in 0..64 {
            let e = s[4].rotate_right(6) ^ s[4].rotate_right(11) ^ s[4].rotate_right(25);
            let choice = (s[4] & s[5]) ^ (!s[4] & s[6]);
            let first = [e, choice, k[i], w[i]];
            let first = first.into_iter().fold(s[7], u32::wrapping_add);
            let a = s[0].rotate_right(2) ^ s[0].rotate_right(13) ^ s[0].rotate_right(22);
            let majority = (s[0] & s[1]) ^ (s[0] & s[2]) ^ (s[1] & s[2]);
            s.rotate_right(1);
            s[4] = s[4].wrapping_add(first);
            s[0] = first.wrapping_add(a).wrapping_add(majority);
        }
        for (old, new) in state.iter_mut().zip(s) {
            *old = old.wrapping_add(new);
        }
    }
    let bytes: Vec<u8> = state.into_iter().flat_map(u32::to_be_bytes).collect();
    bytes.try_into().unwrap()
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

fn id(bytes: &[u8]) -> CommitId {
    let hex: String = bytes[..32].iter().map(|b| format!("{b:02x}")).collect();
    hex.parse().unwrap()
}

/// The objects of the pack `bytes` in the order in which they are there. Everything but the objects
/// must be as it should be.
pub fn read(bytes: &[u8]) -> Vec<Object> {
    let size = bytes.len();
    assert_eq!(bytes[..10], *b"CHRPACK\0\x01\0");
    assert_eq!(bytes[size - 8..], *b"CHRPKEND");
    let end = &bytes[size - 56..];
    let (index, count) = (number(end) as usize, number(&end[8..]) as usize);
    assert_eq!(index + 56 * count + 56, size);
    let summed = [&bytes[..10], &bytes[index..size - 40]].concat();
    assert_eq!(end[16..48], sha256(&summed));
    let mut entries: Vec<_> = bytes[index..size - 56].chunks_exact(56).collect();
    assert!(entries.is_sorted_by(|a, b| a[..32] < b[..32]));
    entries.sort_by_key(|entry| number(&entry[32..]));
    let mut at = 10;
    let mut objects = Vec::new();
    for entry in entries {
        let (begin, len) = (number(&entry[32..]) as usize, number(&entry[40..]) as usize);
        assert_eq!(begin, at + 48);
        let record = [&entry[..32], &entry[48..], &entry[40..48]].concat();
        assert_eq!(bytes[at..begin], record);
        at = begin + len;
        objects.push(Object {
            id: id(entry),
            time: number(&entry[48..]),
            bytes: bytes[begin..at].to_vec(),
        });
    }
    assert_eq!(at, index);
    objects
}

pub fn write(objects: &[Object]) -> Vec<u8> {
    let start = b"CHRPACK\0\x01\0";
    let mut out = start.to_vec();
    let mut entries = BTreeMap::new();
    for object in objects {
        let (time, len) = (object.time, object.bytes.len() as u64);
        out.extend(object.id.as_bytes());
        out.extend([time, len].map(u64::to_le_bytes).concat());
        let numbers = [out.len() as u64, len, time];
        entries.insert(object.id, numbers.map(u64::to_le_bytes).concat());
        out.extend(&object.bytes);
    }
    let mut index = Vec::new();
    for (id, numbers) in &entries {
        index.extend(id.as_bytes());
        index.extend(numbers);
    }
    index.extend((out.len() as u64).to_le_bytes());
    index.extend((entries.len() as u64).to_le_bytes());
    let sum = sha256(&[start, &index[..]].concat());
    [&out[..], &index, &sum, b"CHRPKEND"].concat()
}

/// The packs of the repository at `root`, and nothing else may be beside them.
pub fn packs(root: &Path) -> Vec<PathBuf> {
    let Ok(files) = std::fs::read_dir(root.join("packs")) else {
        return Vec::new();
    };
    let mut packs: Vec<PathBuf> = files.map(|file| file.unwrap().path()).collect();
    for pack in &packs {
        assert!(pack.extension().is_some_and(|e| e == "pack"), "{pack:?}");
    }
    packs.sort();
    packs
}

/// The file of the object `id`, if it has one of its own.
pub fn object_file(root: &Path, id: CommitId) -> PathBuf {
    let hex = id.to_string();
    root.join("objects").join(&hex[..2]).join(&hex[2..])
}

/// The bytes of the object `id`, from its file or a pack.
pub fn object(root: &Path, id: CommitId) -> Option<Vec<u8>> {
    if let Ok(bytes) = std::fs::read(object_file(root, id)) {
        return Some(bytes);
    }
    let packs = packs(root).into_iter();
    let mut objects = packs.flat_map(|pack| read(&std::fs::read(pack).unwrap()));
    objects.find(|object| object.id == id).map(|o| o.bytes)
}

/// Changes every copy of the object `id`, or removes it where `change` returns `None`. A pack gets a new
/// name, as every one that the library writes.
pub fn change(root: &Path, id: CommitId, change: impl Fn(Object) -> Option<Object>) {
    let file = object_file(root, id);
    if let Ok(bytes) = std::fs::read(&file) {
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let time = time.duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
        std::fs::remove_file(&file).unwrap();
        if let Some(object) = change(Object { id, time, bytes }) {
            std::fs::write(&file, object.bytes).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
            let time = UNIX_EPOCH + Duration::from_nanos(object.time);
            file.set_modified(time).unwrap();
        }
    }
    for pack in packs(root) {
        let objects = read(&std::fs::read(&pack).unwrap());
        if objects.iter().any(|object| object.id == id) {
            let objects = objects.into_iter();
            let changed = objects.filter_map(|o| if o.id == id { change(o) } else { Some(o) });
            let changed = write(&changed.collect::<Vec<_>>());
            static NAMES: AtomicU64 = AtomicU64::new(0);
            let name = NAMES.fetch_add(1, Ordering::Relaxed);
            let new = pack.with_file_name(format!("{name:032x}.pack"));
            std::fs::write(new, changed).unwrap();
            std::fs::remove_file(pack).unwrap();
        }
    }
}

/// Replaces the bytes of the object `id`.
pub fn set_bytes(root: &Path, id: CommitId, bytes: &[u8]) {
    change(root, id, |object| {
        let bytes = bytes.to_vec();
        Some(Object { bytes, ..object })
    });
}

pub fn set_time(root: &Path, id: CommitId, time: SystemTime) {
    let time = time.duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    change(root, id, |object| Some(Object { time, ..object }));
}

pub fn remove(root: &Path, id: CommitId) {
    change(root, id, |_| None);
}
