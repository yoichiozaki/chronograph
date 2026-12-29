//! Character classes: sorted sets of code point ranges, the Unicode general categories and blocks,
//! the multi-character escapes of XML Schema and the case variants of the `i` flag.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::unicode::{BLOCKS, CATEGORY_RUNS};
use crate::rdf::iri::{PN_CHARS_BASE, PN_CHARS_MORE};

const MAX: u32 = 0x10FFFF;

/// A set of code points: sorted, disjoint, non-adjacent inclusive ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CharSet {
    ranges: Vec<(u32, u32)>,
}

impl CharSet {
    pub(super) fn from_ranges(mut ranges: Vec<(u32, u32)>) -> CharSet {
        ranges.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (lo, hi) in ranges {
            match out.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => out.push((lo, hi)),
            }
        }
        CharSet { ranges: out }
    }

    pub(super) fn single(c: char) -> CharSet {
        CharSet {
            ranges: vec![(c as u32, c as u32)],
        }
    }

    pub(super) fn range(lo: u32, hi: u32) -> CharSet {
        CharSet {
            ranges: vec![(lo, hi)],
        }
    }

    /// Number of ranges.
    pub(super) fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Every code point not in the set.
    pub(super) fn negate(&self) -> CharSet {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        let mut next = 0u32;
        for &(lo, hi) in &self.ranges {
            if lo > next {
                out.push((next, lo - 1));
            }
            next = hi + 1;
        }
        if next <= MAX {
            out.push((next, MAX));
        }
        CharSet { ranges: out }
    }

    /// The code points of `self` that are not in `other`.
    pub(super) fn subtract(&self, other: &CharSet) -> CharSet {
        let keep = other.negate();
        let mut out = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < self.ranges.len() && j < keep.ranges.len() {
            let (a, b) = (self.ranges[i], keep.ranges[j]);
            let (lo, hi) = (a.0.max(b.0), a.1.min(b.1));
            if lo <= hi {
                out.push((lo, hi));
            }
            if a.1 < b.1 {
                i += 1;
            } else {
                j += 1;
            }
        }
        CharSet { ranges: out }
    }

    pub(super) fn contains(&self, c: char) -> bool {
        let c = c as u32;
        let i = self.ranges.partition_point(|&(lo, _)| lo <= c);
        i > 0 && self.ranges[i - 1].1 >= c
    }

    /// The only code point of a one-character set.
    pub(super) fn as_single(&self) -> Option<char> {
        match self.ranges.as_slice() {
            [(lo, hi)] if lo == hi => char::from_u32(*lo),
            _ => None,
        }
    }

    /// The set with every case variant of its members added (the `i` flag, see [`variants`]).
    pub(super) fn with_case_variants(&self) -> CharSet {
        let table = case_table();
        let mut extra = Vec::new();
        for &(lo, hi) in &self.ranges {
            let first = table.of.partition_point(|&(c, _)| c < lo);
            let inside = table.of[first..].iter().take_while(|&&(c, _)| c <= hi);
            for &(_, class) in inside {
                extra.extend(table.classes[class as usize].iter().map(|&v| (v, v)));
            }
        }
        if extra.is_empty() {
            return self.clone();
        }
        extra.extend_from_slice(&self.ranges);
        CharSet::from_ranges(extra)
    }

    #[cfg(test)]
    fn contains_u32(&self, c: u32) -> bool {
        char::from_u32(c).is_some_and(|ch| self.contains(ch))
    }
}

/// Collects the members of a character class. The ranges are merged whenever they have doubled:
/// `k` members take `O(k log k)` time, and never much more memory than their union.
#[derive(Default)]
pub(super) struct Union {
    ranges: Vec<(u32, u32)>,
    merged: usize,
}

impl Union {
    pub(super) fn add(&mut self, set: &CharSet) {
        self.ranges.extend_from_slice(&set.ranges);
        if self.ranges.len() > 2 * self.merged + 1000 {
            self.ranges = CharSet::from_ranges(std::mem::take(&mut self.ranges)).ranges;
            self.merged = self.ranges.len();
        }
    }

    pub(super) fn finish(self) -> CharSet {
        CharSet::from_ranges(self.ranges)
    }
}

// Category indexes, in the order of the generated table.
const LU: u32 = 0;
const LL: u32 = 1;
const LT: u32 = 2;
const LM: u32 = 3;
const LO: u32 = 4;
const MN: u32 = 5;
const MC: u32 = 6;
const ME: u32 = 7;
const ND: u32 = 8;
const NL: u32 = 9;
const NO: u32 = 10;
const PC: u32 = 11;
const PD: u32 = 12;
const PS: u32 = 13;
const PE: u32 = 14;
const PI: u32 = 15;
const PF: u32 = 16;
const PO: u32 = 17;
const SM: u32 = 18;
const SC: u32 = 19;
const SK: u32 = 20;
const SO: u32 = 21;
const ZS: u32 = 22;
const ZL: u32 = 23;
const ZP: u32 = 24;
const CC: u32 = 25;
const CF: u32 = 26;
const CS: u32 = 27;
const CO: u32 = 28;
const CN: u32 = 29;

const fn bits(cats: &[u32]) -> u32 {
    let mut m = 0;
    let mut i = 0;
    while i < cats.len() {
        m |= 1 << cats[i];
        i += 1;
    }
    m
}

const LETTERS: u32 = bits(&[LU, LL, LT, LM, LO]);
const MARKS: u32 = bits(&[MN, MC, ME]);
const NUMBERS: u32 = bits(&[ND, NL, NO]);
const PUNCTUATION: u32 = bits(&[PC, PD, PS, PE, PI, PF, PO]);
const SEPARATORS: u32 = bits(&[ZS, ZL, ZP]);
const SYMBOLS: u32 = bits(&[SM, SC, SK, SO]);
const OTHERS: u32 = bits(&[CC, CF, CS, CO, CN]);

/// The categories a category name of XML Schema denotes (`L`, `Lu`, ..., `Cn`).
fn category_mask(name: &str) -> Option<u32> {
    let one = |c: u32| Some(1 << c);
    match name {
        "L" => Some(LETTERS),
        "Lu" => one(LU),
        "Ll" => one(LL),
        "Lt" => one(LT),
        "Lm" => one(LM),
        "Lo" => one(LO),
        "M" => Some(MARKS),
        "Mn" => one(MN),
        "Mc" => one(MC),
        "Me" => one(ME),
        "N" => Some(NUMBERS),
        "Nd" => one(ND),
        "Nl" => one(NL),
        "No" => one(NO),
        "P" => Some(PUNCTUATION),
        "Pc" => one(PC),
        "Pd" => one(PD),
        "Ps" => one(PS),
        "Pe" => one(PE),
        "Pi" => one(PI),
        "Pf" => one(PF),
        "Po" => one(PO),
        "Z" => Some(SEPARATORS),
        "Zs" => one(ZS),
        "Zl" => one(ZL),
        "Zp" => one(ZP),
        "S" => Some(SYMBOLS),
        "Sm" => one(SM),
        "Sc" => one(SC),
        "Sk" => one(SK),
        "So" => one(SO),
        "C" => Some(OTHERS),
        "Cc" => one(CC),
        "Cf" => one(CF),
        "Cs" => one(CS),
        "Co" => one(CO),
        "Cn" => one(CN),
        _ => None,
    }
}

/// The code points whose general category is in `mask`.
fn categories(mask: u32) -> CharSet {
    let mut out = Vec::new();
    for (i, &run) in CATEGORY_RUNS.iter().enumerate() {
        if mask & (1 << (run & 31)) != 0 {
            let lo = run >> 5;
            let hi = CATEGORY_RUNS.get(i + 1).map_or(MAX, |next| (next >> 5) - 1);
            out.push((lo, hi));
        }
    }
    CharSet::from_ranges(out)
}

/// The general category index of a code point (tests).
#[cfg(test)]
pub(super) fn category_of(c: char) -> u32 {
    let c = c as u32;
    let i = CATEGORY_RUNS.partition_point(|&run| run >> 5 <= c);
    CATEGORY_RUNS[i - 1] & 31
}

fn loose(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// The set of a character property `\p{name}`: a general category (`Lu`, `L`, ...) or a block
/// (`IsBasicLatin`; block names are those of Blocks.txt without spaces, also matched loosely,
/// ignoring case and hyphens). `None` for an unknown name and for one with other characters than
/// letters, digits and hyphens, which XML Schema does not allow (production `IsBlock`).
pub(super) fn property(name: &str) -> Option<CharSet> {
    if let Some(mask) = category_mask(name) {
        return Some(categories(mask));
    }
    let block = name.strip_prefix("Is")?;
    if !block
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let found = BLOCKS.iter().find(|(n, _, _)| *n == block).or_else(|| {
        let wanted = loose(block);
        BLOCKS.iter().find(|(n, _, _)| loose(n) == wanted)
    })?;
    Some(CharSet::range(found.1, found.2))
}

/// The sets of the multi-character escapes `\s \i \c \d \w` (and their complements in upper
/// case), as XML Schema defines them.
pub(super) fn multi_char_escape(c: char) -> Option<CharSet> {
    let positive = |c: char| -> CharSet {
        match c {
            's' => CharSet::from_ranges(vec![(0x20, 0x20), (0x9, 0x9), (0xA, 0xA), (0xD, 0xD)]),
            'i' => name_start(),
            'c' => {
                let mut r = name_start().ranges;
                r.extend(PN_CHARS_MORE);
                r.push((u32::from('.'), u32::from('.')));
                CharSet::from_ranges(r)
            }
            'd' => categories(1 << ND),
            _ => categories(PUNCTUATION | SEPARATORS | OTHERS).negate(),
        }
    };
    match c {
        's' | 'i' | 'c' | 'd' | 'w' => Some(positive(c)),
        'S' | 'I' | 'C' | 'D' | 'W' => Some(positive(c.to_ascii_lowercase()).negate()),
        _ => None,
    }
}

/// `NameStartChar` of XML 1.0 (Fifth Edition), the set of `\i`.
fn name_start() -> CharSet {
    let mut ranges = PN_CHARS_BASE.to_vec();
    ranges.extend([':', '_'].map(|c| (u32::from(c), u32::from(c))));
    CharSet::from_ranges(ranges)
}

/// The case variants of the `i` flag (XPath F&O 3.1, 5.6.1.1): `c2` is a case variant of `c1`
/// when `lower-case(c1) = lower-case(c2)` or `upper-case(c1) = upper-case(c2)`, with the full
/// case mappings of the Unicode version Rust's `char` implements.
struct CaseTable {
    /// Code points that have another case variant, sorted, with the index of their variants.
    of: Vec<(u32, u32)>,
    /// Sorted variant sets (each including the code point itself).
    classes: Vec<Vec<u32>>,
}

fn case_table() -> &'static CaseTable {
    static TABLE: OnceLock<CaseTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let plain = |c: char| {
            c.to_lowercase().eq(std::iter::once(c)) && c.to_uppercase().eq(std::iter::once(c))
        };
        let mut by_lower: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_upper: HashMap<String, Vec<u32>> = HashMap::new();
        for c in (0..=MAX).filter_map(char::from_u32).filter(|&c| !plain(c)) {
            by_lower
                .entry(c.to_lowercase().collect())
                .or_default()
                .push(c as u32);
            by_upper
                .entry(c.to_uppercase().collect())
                .or_default()
                .push(c as u32);
        }
        // A code point without case mappings maps to itself, and is a variant of the code
        // points whose lower or upper case it is.
        for c in (0..=MAX).filter_map(char::from_u32).filter(|&c| plain(c)) {
            let mut buf = [0u8; 4];
            let own: &str = c.encode_utf8(&mut buf);
            if let Some(group) = by_lower.get_mut(own) {
                group.push(c as u32);
            }
            if let Some(group) = by_upper.get_mut(own) {
                group.push(c as u32);
            }
        }
        let mut variants: HashMap<u32, Vec<u32>> = HashMap::new();
        for group in by_lower.values().chain(by_upper.values()) {
            if group.len() < 2 {
                continue;
            }
            for &c in group {
                variants.entry(c).or_default().extend(group);
            }
        }
        let mut of = Vec::with_capacity(variants.len());
        let mut classes: Vec<Vec<u32>> = Vec::new();
        let mut index: HashMap<Vec<u32>, u32> = HashMap::new();
        let mut keys: Vec<u32> = variants.keys().copied().collect();
        keys.sort_unstable();
        for c in keys {
            let mut set = variants.remove(&c).expect("present");
            set.sort_unstable();
            set.dedup();
            let id = *index.entry(set.clone()).or_insert_with(|| {
                classes.push(set);
                (classes.len() - 1) as u32
            });
            of.push((c, id));
        }
        CaseTable { of, classes }
    })
}

/// The case variants of `c` (including `c`), for tests and literal characters.
pub(super) fn variants(c: char) -> CharSet {
    let table = case_table();
    match table.of.binary_search_by_key(&(c as u32), |&(x, _)| x) {
        Ok(i) => CharSet::from_ranges(
            table.classes[table.of[i].1 as usize]
                .iter()
                .map(|&v| (v, v))
                .collect(),
        ),
        Err(_) => CharSet::single(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the productions `NameStartChar` and `NameChar` of XML 1.0 (Fifth Edition) and
    /// `PN_CHARS_BASE` and `PN_CHARS` of Turtle, written out.
    #[test]
    fn names_have_the_characters_of_xml_and_turtle() {
        use crate::rdf::iri::{is_pn_chars, is_pn_chars_base, is_pn_chars_u};
        let base = |c: char| {
            matches!(c, 'A'..='Z' | 'a'..='z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}'
                | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
                | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
                | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
                | '\u{10000}'..='\u{EFFFF}')
        };
        let more = |c: char| {
            matches!(c, '-' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}'
                | '\u{203F}'..='\u{2040}')
        };
        let (start, name) = (
            multi_char_escape('i').unwrap(),
            multi_char_escape('c').unwrap(),
        );
        for c in '\0'..=char::MAX {
            assert_eq!(is_pn_chars_base(c), base(c), "{c:?}");
            assert_eq!(is_pn_chars_u(c), base(c) || c == '_', "{c:?}");
            assert_eq!(is_pn_chars(c), base(c) || c == '_' || more(c), "{c:?}");
            let begins = base(c) || matches!(c, ':' | '_');
            assert_eq!(start.contains(c), begins, "{c:?}");
            assert_eq!(name.contains(c), begins || more(c) || c == '.', "{c:?}");
        }
    }

    fn set(s: &str) -> CharSet {
        CharSet::from_ranges(s.chars().map(|c| (c as u32, c as u32)).collect())
    }

    #[test]
    fn set_operations_match_a_model() {
        let a = CharSet::from_ranges(vec![(10, 20), (30, 40), (21, 22), (5, 5)]);
        assert_eq!(a.ranges, vec![(5, 5), (10, 22), (30, 40)]);
        let b = CharSet::from_ranges(vec![(15, 35)]);
        let model = |s: &CharSet| (0..60).filter(|&c| s.contains_u32(c)).collect::<Vec<_>>();
        let minus: Vec<u32> = model(&a)
            .into_iter()
            .filter(|c| !(15..=35).contains(c))
            .collect();
        assert_eq!(model(&a.subtract(&b)), minus);
        assert_eq!(a.negate().negate(), a);
        assert!(!a.negate().contains_u32(10) && a.negate().contains_u32(0));
        assert!(CharSet::default().negate().contains_u32(MAX));
        let mut both = Union::default();
        both.add(&a);
        both.add(&b);
        assert_eq!(both.finish().ranges, vec![(5, 5), (10, 40)]);
        // Many members, in no order and some twice, against a sorted set.
        let mut union = Union::default();
        let mut model = std::collections::BTreeSet::new();
        for i in 0..5000u32 {
            let lo = i.wrapping_mul(0x9E37_79B1) % 20_000;
            union.add(&CharSet::range(lo, lo + i % 3));
            model.extend(lo..=lo + i % 3);
        }
        let union = union.finish();
        let members = union.ranges.iter().flat_map(|&(lo, hi)| lo..=hi);
        assert!(members.eq(model));
    }

    #[test]
    fn categories_follow_the_unicode_database() {
        assert_eq!(category_of('A'), LU);
        assert_eq!(category_of('a'), LL);
        assert_eq!(category_of('ǅ'), LT);
        assert_eq!(category_of('٣'), ND);
        assert_eq!(category_of('_'), PC);
        assert_eq!(category_of('€'), SC);
        assert_eq!(category_of('\u{2028}'), ZL);
        assert_eq!(category_of('\u{E000}'), CO);
        assert_eq!(category_of('\u{10FFFF}'), CN);
        let nd = property("Nd").unwrap();
        assert!(nd.contains('7') && nd.contains('٣') && !nd.contains('Ⅻ'));
        let w = multi_char_escape('w').unwrap();
        assert!(w.contains('a') && !w.contains('_') && w.contains('€'));
        assert!(!w.contains(' ') && !w.contains('-'));
        assert!(property("IsBasicLatin").unwrap().contains('~'));
        assert!(!property("IsBasicLatin").unwrap().contains('é'));
        assert!(property("IsLatin-1Supplement").unwrap().contains('é'));
        assert!(property("Islatin1supplement").unwrap().contains('é'));
        assert!(property("IsNoSuchBlock").is_none() && property("Lx").is_none());
        assert_eq!(super::super::unicode::VERSION, "18.0.0");
    }

    #[test]
    fn case_variants_follow_lower_and_upper_case() {
        assert_eq!(variants('k'), set("kK\u{212A}"));
        assert_eq!(variants('\u{212A}'), set("kK\u{212A}"));
        assert_eq!(variants('q'), set("qQ"));
        assert_eq!(variants('1'), set("1"));
        // ſ (long s) upper-cases to S.
        assert!(variants('s').contains('\u{17F}'));
        let az = CharSet::range(u32::from('A'), u32::from('Z')).with_case_variants();
        assert!(az.contains('a') && az.contains('\u{212A}') && !az.contains('1'));
    }
}
