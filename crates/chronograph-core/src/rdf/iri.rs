//! IRI utilities: validation against the generic syntax of RFC 3987, reference resolution as in
//! RFC 3986 §5.2, and prefix compaction for Turtle and TriG.
//!
//! RDF IRIs are absolute: they have a scheme and may have a fragment (the `IRI` production of
//! RFC 3987). Validation is purely syntactic; IRIs are compared character by character, without
//! normalization.
//!
//! ```
//! use chronograph_core::rdf::iri;
//!
//! assert!(iri::is_absolute("http://example.org/a#b"));
//! assert!(!iri::is_absolute("a#b"));
//! assert_eq!(iri::resolve("http://a/b/c/d;p?q", "../g")?, "http://a/b/g");
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::collections::BTreeMap;

use crate::error::{Error, Result};

/// The components of an IRI reference (RFC 3986, Appendix B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Parts<'a> {
    pub scheme: Option<&'a str>,
    pub authority: Option<&'a str>,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub fragment: Option<&'a str>,
}

/// Splits an IRI reference into its five components; never fails (every string matches the
/// regular expression of RFC 3986, Appendix B).
pub(super) fn split(s: &str) -> Parts<'_> {
    let (rest, fragment) = match s.find('#') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let (rest, query) = match rest.find('?') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (scheme, rest) = match rest.find([':', '/']) {
        Some(i) if i > 0 && rest.as_bytes()[i] == b':' => (Some(&rest[..i]), &rest[i + 1..]),
        _ => (None, rest),
    };
    let (authority, path) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find('/').unwrap_or(after.len());
            (Some(&after[..end]), &after[end..])
        }
        None => (None, rest),
    };
    Parts {
        scheme,
        authority,
        path,
        query,
        fragment,
    }
}

fn is_ucschar(c: char) -> bool {
    matches!(c as u32,
        0xA0..=0xD7FF
        | 0xF900..=0xFDCF
        | 0xFDF0..=0xFFEF
        | 0x10000..=0x1FFFD
        | 0x20000..=0x2FFFD
        | 0x30000..=0x3FFFD
        | 0x40000..=0x4FFFD
        | 0x50000..=0x5FFFD
        | 0x60000..=0x6FFFD
        | 0x70000..=0x7FFFD
        | 0x80000..=0x8FFFD
        | 0x90000..=0x9FFFD
        | 0xA0000..=0xAFFFD
        | 0xB0000..=0xBFFFD
        | 0xC0000..=0xCFFFD
        | 0xD0000..=0xDFFFD
        | 0xE1000..=0xEFFFD)
}

fn is_iprivate(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

fn is_unreserved(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')
}

fn is_iunreserved(c: char) -> bool {
    is_unreserved(c) || is_ucschar(c)
}

fn is_sub_delim(c: char) -> bool {
    matches!(
        c,
        '!' | '$' | '&' | '\'' | '(' | ')' | '*' | '+' | ',' | ';' | '='
    )
}

/// Whether `s[i..]` starts with a percent escape `%HH`.
fn pct_at(b: &[u8], i: usize) -> bool {
    i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit()
}

/// Checks `s` against `*( allowed / pct-encoded )`.
fn check_chars(s: &str, allowed: impl Fn(char) -> bool) -> bool {
    let b = s.as_bytes();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '%' {
            if !pct_at(b, i) {
                return false;
            }
            chars.next();
            chars.next();
        } else if !allowed(c) {
            return false;
        }
    }
    true
}

fn is_ipchar(c: char) -> bool {
    is_iunreserved(c) || is_sub_delim(c) || matches!(c, ':' | '@')
}

fn valid_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn valid_dec_octet(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 3
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s.len() == 1 || !s.starts_with('0'))
        && s.parse::<u16>().is_ok_and(|n| n <= 255)
}

fn valid_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| valid_dec_octet(p))
}

fn valid_h16(s: &str) -> bool {
    (1..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `IPv6address` of RFC 3986 §3.2.2.
fn valid_ipv6(s: &str) -> bool {
    // The 16-bit pieces on one side of an optional "::"; the last piece may be an IPv4 address
    // (two pieces).
    fn pieces(side: &str, allow_v4_tail: bool) -> Option<usize> {
        if side.is_empty() {
            return Some(0);
        }
        let parts: Vec<&str> = side.split(':').collect();
        let mut n = 0;
        for (i, p) in parts.iter().enumerate() {
            if i + 1 == parts.len() && allow_v4_tail && p.contains('.') {
                if !valid_ipv4(p) {
                    return None;
                }
                n += 2;
            } else if valid_h16(p) {
                n += 1;
            } else {
                return None;
            }
        }
        Some(n)
    }
    match s.find("::") {
        Some(i) => {
            let (left, right) = (&s[..i], &s[i + 2..]);
            if right.contains("::") {
                return false;
            }
            match (pieces(left, false), pieces(right, true)) {
                (Some(l), Some(r)) => l + r <= 7,
                _ => false,
            }
        }
        None => pieces(s, true) == Some(8),
    }
}

fn valid_ip_literal(s: &str) -> bool {
    let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) else {
        return false;
    };
    if let Some(future) = inner.strip_prefix(['v', 'V']) {
        let Some(dot) = future.find('.') else {
            return false;
        };
        let (version, rest) = (&future[..dot], &future[dot + 1..]);
        return !version.is_empty()
            && version.bytes().all(|b| b.is_ascii_hexdigit())
            && !rest.is_empty()
            && rest
                .chars()
                .all(|c| is_unreserved(c) || is_sub_delim(c) || c == ':');
    }
    valid_ipv6(inner)
}

fn valid_authority(s: &str) -> bool {
    let (userinfo, hostport) = match s.rfind('@') {
        Some(i) => (Some(&s[..i]), &s[i + 1..]),
        None => (None, s),
    };
    if let Some(u) = userinfo
        && !check_chars(u, |c| is_iunreserved(c) || is_sub_delim(c) || c == ':')
    {
        return false;
    }
    let (host, port) = if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(i) => {
                let rest = &hostport[i + 1..];
                let port = match rest.strip_prefix(':') {
                    Some(p) => Some(p),
                    None if rest.is_empty() => None,
                    None => return false,
                };
                (&hostport[..=i], port)
            }
            None => return false,
        }
    } else {
        match hostport.rfind(':') {
            Some(i) => (&hostport[..i], Some(&hostport[i + 1..])),
            None => (hostport, None),
        }
    };
    if let Some(p) = port
        && !p.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    if host.starts_with('[') {
        valid_ip_literal(host)
    } else {
        check_chars(host, |c| is_iunreserved(c) || is_sub_delim(c))
    }
}

fn valid_path(path: &str, has_authority: bool, has_scheme: bool) -> bool {
    if has_authority && !path.is_empty() && !path.starts_with('/') {
        return false;
    }
    if !has_authority && path.starts_with("//") {
        return false;
    }
    if !has_scheme && !path.starts_with('/') {
        // ipath-noscheme: the first segment has no colon.
        let first = path.split('/').next().unwrap_or("");
        if first.contains(':') {
            return false;
        }
    }
    path.split('/').all(|seg| check_chars(seg, is_ipchar))
}

fn valid_parts(p: &Parts<'_>) -> bool {
    if let Some(s) = p.scheme
        && !valid_scheme(s)
    {
        return false;
    }
    if let Some(a) = p.authority
        && !valid_authority(a)
    {
        return false;
    }
    valid_path(p.path, p.authority.is_some(), p.scheme.is_some())
        && p.query.is_none_or(|q| {
            check_chars(q, |c| {
                is_ipchar(c) || is_iprivate(c) || matches!(c, '/' | '?')
            })
        })
        && p.fragment
            .is_none_or(|f| check_chars(f, |c| is_ipchar(c) || matches!(c, '/' | '?')))
}

/// Whether `s` is an absolute IRI: the `IRI` production of RFC 3987 (a scheme, an optional
/// fragment). This is what RDF calls an IRI.
pub fn is_absolute(s: &str) -> bool {
    let p = split(s);
    p.scheme.is_some() && valid_parts(&p)
}

/// Whether `s` is an IRI reference: an absolute IRI or a relative reference (the
/// `IRI-reference` production of RFC 3987).
pub fn is_reference(s: &str) -> bool {
    valid_parts(&split(s))
}

/// `InvalidArgument` unless `s` is an absolute IRI.
pub fn check_absolute(s: &str) -> Result<()> {
    if is_absolute(s) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "{s:?} is not an absolute IRI (RFC 3987: a scheme, ':' and valid IRI characters)"
        )))
    }
}

/// The `remove_dot_segments` routine of RFC 3986 §5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path;
    // Output segments, each with its leading '/' if it had one.
    let mut output: Vec<&str> = Vec::new();
    while !input.is_empty() {
        if let Some(rest) = input.strip_prefix("../") {
            input = rest;
        } else if let Some(rest) = input.strip_prefix("./") {
            input = rest;
        } else if input.starts_with("/./") {
            input = &input[2..];
        } else if input == "/." {
            input = "/";
        } else if input.starts_with("/../") {
            input = &input[3..];
            output.pop();
        } else if input == "/.." {
            input = "/";
            output.pop();
        } else if input == "." || input == ".." {
            input = "";
        } else {
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |i| i + start);
            output.push(&input[..end]);
            input = &input[end..];
        }
    }
    output.concat()
}

/// Resolves `reference` against the absolute IRI `base` with the strict algorithm of RFC 3986
/// §5.2.2 (the base's fragment is ignored). `InvalidArgument` if `base` is not absolute, if
/// `reference` is not an IRI reference, or if the result is not an absolute IRI.
pub fn resolve(base: &str, reference: &str) -> Result<String> {
    check_absolute(base)?;
    let r = split(reference);
    if !valid_parts(&r) {
        return Err(Error::InvalidArgument(format!(
            "{reference:?} is not an IRI reference"
        )));
    }
    let b = split(base);
    let (scheme, authority, path, query);
    if let Some(s) = r.scheme {
        scheme = s;
        authority = r.authority;
        path = remove_dot_segments(r.path);
        query = r.query;
    } else {
        scheme = b.scheme.expect("absolute base");
        if r.authority.is_some() {
            authority = r.authority;
            path = remove_dot_segments(r.path);
            query = r.query;
        } else {
            authority = b.authority;
            if r.path.is_empty() {
                path = b.path.to_string();
                query = r.query.or(b.query);
            } else {
                path = if r.path.starts_with('/') {
                    remove_dot_segments(r.path)
                } else {
                    // Merge (RFC 3986 §5.2.3).
                    let merged = if b.authority.is_some() && b.path.is_empty() {
                        format!("/{}", r.path)
                    } else {
                        match b.path.rfind('/') {
                            Some(i) => format!("{}{}", &b.path[..=i], r.path),
                            None => r.path.to_string(),
                        }
                    };
                    remove_dot_segments(&merged)
                };
                query = r.query;
            }
        }
    }
    let mut out = String::with_capacity(base.len() + reference.len());
    out.push_str(scheme);
    out.push(':');
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    } else if path.starts_with("//") {
        // An empty authority keeps a path that starts with "//" from reading as one.
        out.push_str("//");
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r.fragment {
        out.push('#');
        out.push_str(f);
    }
    check_absolute(&out)?;
    Ok(out)
}

/// The characters of `PN_CHARS_BASE`, in order. With `_` and `:` they are the `NameStartChar` of XML
/// 1.0 (Fifth Edition), and with `_` those that begin an `NCName`.
pub(crate) const PN_CHARS_BASE: [(u32, u32); 14] = [
    (0x41, 0x5A),
    (0x61, 0x7A),
    (0xC0, 0xD6),
    (0xD8, 0xF6),
    (0xF8, 0x2FF),
    (0x370, 0x37D),
    (0x37F, 0x1FFF),
    (0x200C, 0x200D),
    (0x2070, 0x218F),
    (0x2C00, 0x2FEF),
    (0x3001, 0xD7FF),
    (0xF900, 0xFDCF),
    (0xFDF0, 0xFFFD),
    (0x10000, 0xEFFFF),
];

/// What `PN_CHARS` has besides `PN_CHARS_U`; with `.` they are what `NameChar` of XML has besides
/// `NameStartChar`.
pub(crate) const PN_CHARS_MORE: [(u32, u32); 5] = [
    (0x2D, 0x2D),
    (0x30, 0x39),
    (0xB7, 0xB7),
    (0x300, 0x36F),
    (0x203F, 0x2040),
];

fn is_in(ranges: &[(u32, u32)], c: char) -> bool {
    ranges
        .iter()
        .any(|&(lo, hi)| (lo..=hi).contains(&(c as u32)))
}

/// Whether `c` may start a Turtle prefix name (`PN_CHARS_BASE`).
pub(crate) fn is_pn_chars_base(c: char) -> bool {
    is_in(&PN_CHARS_BASE, c)
}

/// `PN_CHARS_U`: `PN_CHARS_BASE` or `_`.
pub(crate) fn is_pn_chars_u(c: char) -> bool {
    c == '_' || is_pn_chars_base(c)
}

/// `PN_CHARS`.
pub(crate) fn is_pn_chars(c: char) -> bool {
    is_pn_chars_u(c) || is_in(&PN_CHARS_MORE, c)
}

/// Whether `s` is a valid `PN_PREFIX` (possibly empty, as in the default prefix `:`).
pub fn is_prefix_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    is_pn_chars_base(first) && !s.ends_with('.') && chars.all(|c| is_pn_chars(c) || c == '.')
}

/// Whether `s` can be written as the local part of a prefixed name without escapes: a
/// `PN_LOCAL` made of plain characters, `:` and percent escapes, not ending with `.` (or the
/// empty string).
pub(crate) fn is_plain_local_name(s: &str) -> bool {
    let b = s.as_bytes();
    let mut chars = s.char_indices();
    let mut first = true;
    while let Some((i, c)) = chars.next() {
        let ok = if c == '%' {
            if !pct_at(b, i) {
                return false;
            }
            chars.next();
            chars.next();
            true
        } else if first {
            is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()
        } else {
            is_pn_chars(c) || c == ':' || c == '.'
        };
        if !ok {
            return false;
        }
        first = false;
    }
    !s.ends_with('.')
}

/// Prefix declarations: prefix label (possibly empty) ↦ namespace IRI. Used to write compact
/// Turtle and TriG and to expand CURIEs.
///
/// ```
/// use chronograph_core::rdf::iri::Prefixes;
///
/// let mut p = Prefixes::new();
/// p.insert("ex", "http://example.org/")?;
/// assert_eq!(p.compact("http://example.org/Influenza").as_deref(), Some("ex:Influenza"));
/// assert_eq!(p.compact("http://example.org/a/b"), None); // '/' needs an escape
/// assert_eq!(p.expand("ex:Influenza")?, "http://example.org/Influenza");
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefixes {
    map: BTreeMap<String, String>,
}

impl Prefixes {
    /// No declarations.
    pub fn new() -> Prefixes {
        Prefixes::default()
    }

    /// The common vocabularies: `rdf`, `rdfs`, `xsd` and `owl`.
    pub fn common() -> Prefixes {
        let mut p = Prefixes::new();
        for (k, v) in [
            ("owl", "http://www.w3.org/2002/07/owl#"),
            ("rdf", super::term::RDF),
            ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
            ("xsd", super::xsd::NS),
        ] {
            p.map.insert(k.into(), v.into());
        }
        p
    }

    /// Declares `prefix` (a `PN_PREFIX`, possibly empty) for the absolute IRI `namespace`,
    /// replacing an earlier declaration of the same prefix.
    pub fn insert(&mut self, prefix: &str, namespace: &str) -> Result<()> {
        if !is_prefix_name(prefix) {
            return Err(Error::InvalidArgument(format!(
                "{prefix:?} is not a valid prefix name (PN_PREFIX)"
            )));
        }
        check_absolute(namespace)?;
        self.map.insert(prefix.into(), namespace.into());
        Ok(())
    }

    /// Notes a declaration of a document: the first one of a prefix counts, and one that
    /// [`insert`](Self::insert) refuses does not.
    pub(crate) fn note(&mut self, prefix: &str, namespace: &str) {
        if self.get(prefix).is_none() {
            let _ = self.insert(prefix, namespace);
        }
    }

    /// The namespace of `prefix`.
    pub fn get(&self, prefix: &str) -> Option<&str> {
        self.map.get(prefix).map(String::as_str)
    }

    /// The declarations in prefix order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.map.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Number of declarations.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether there is no declaration.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The prefixed name `prefix:local` for `iri`, if a namespace is a prefix of it and the
    /// rest is a local name that needs no escapes. Among several candidates the longest
    /// namespace wins, then the smallest prefix label.
    pub fn compact(&self, iri: &str) -> Option<String> {
        self.compact_with(iri)
            .map(|(p, local)| format!("{p}:{local}"))
    }

    pub(crate) fn compact_with<'s, 'i>(&'s self, iri: &'i str) -> Option<(&'s str, &'i str)> {
        let mut best: Option<(&str, &str, usize)> = None;
        for (prefix, ns) in &self.map {
            if let Some(local) = iri.strip_prefix(ns.as_str())
                && is_plain_local_name(local)
                && best.is_none_or(|(_, _, len)| ns.len() > len)
            {
                best = Some((prefix, local, ns.len()));
            }
        }
        best.map(|(p, l, _)| (p, l))
    }

    /// Expands the CURIE `prefix:local` (`InvalidArgument` for an undeclared prefix, text
    /// without a colon or a result that is not an absolute IRI). The local part is appended as
    /// it is.
    pub fn expand(&self, curie: &str) -> Result<String> {
        let Some(colon) = curie.find(':') else {
            return Err(Error::InvalidArgument(format!(
                "{curie:?} is not a prefixed name (no ':')"
            )));
        };
        let (prefix, local) = (&curie[..colon], &curie[colon + 1..]);
        let ns = self.get(prefix).ok_or_else(|| {
            Error::InvalidArgument(format!("prefix {prefix:?} of {curie:?} is not declared"))
        })?;
        let iri = format!("{ns}{local}");
        check_absolute(&iri)?;
        Ok(iri)
    }
}

/// Characters of an attribute key kept as they are in the property IRI of an annotation (see
/// `rdf::ATTRIBUTE_NAMESPACE`); every other character is percent-encoded.
fn kept_in_key(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') || is_ucschar(c)
}

/// The percent-encoding of an attribute key used in annotation property IRIs.
pub(crate) fn encode_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut buf = [0u8; 4];
    for c in key.chars() {
        if kept_in_key(c) {
            out.push(c);
        } else {
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push('%');
                out.push(char::from(b"0123456789ABCDEF"[usize::from(b >> 4)]));
                out.push(char::from(b"0123456789ABCDEF"[usize::from(b & 15)]));
            }
        }
    }
    out
}

/// Inverse of [`encode_key`]: `None` unless `s` is exactly the encoding of some key.
pub(crate) fn decode_key(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut bytes = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            bytes.push(b[i]);
            i += 1;
        }
    }
    let key = String::from_utf8(bytes).ok()?;
    (encode_key(&key) == s).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of RFC 3986 §5.4.
    #[test]
    fn rfc3986_reference_resolution_examples() {
        let base = "http://a/b/c/d;p?q";
        let normal = [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"),
            ("g;x", "http://a/b/c/g;x"),
            ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../", "http://a/"),
            ("../../g", "http://a/g"),
        ];
        let abnormal = [
            ("../../../g", "http://a/g"),
            ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"),
            ("g/./h", "http://a/b/c/g/h"),
            ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"),
            ("g?y/../x", "http://a/b/c/g?y/../x"),
            ("g#s/./x", "http://a/b/c/g#s/./x"),
            ("g#s/../x", "http://a/b/c/g#s/../x"),
            ("http:g", "http:g"),
        ];
        for (r, expected) in normal.iter().chain(&abnormal) {
            assert_eq!(resolve(base, r).unwrap(), *expected, "reference {r:?}");
        }
    }

    #[test]
    fn validation_follows_rfc3987() {
        for ok in [
            "http://example.org/",
            "urn:isbn:0451450523",
            "mailto:a@example.org",
            "http://[::1]:8080/x",
            "http://[2001:db8::7]/c=GB?objectClass?one",
            "http://192.168.0.1/",
            "http://例え.テスト/パス?問い#断片",
            "scheme:!$%25&'()*+,-./0123456789:/@ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz~?#",
            "tag:x",
            "http://a/b#",
        ] {
            assert!(is_absolute(ok), "{ok}");
        }
        for bad in [
            "",
            "relative",
            "/abs/path",
            "http://example.org/a b",
            "http://example.org/<a>",
            "http://example.org/%zz",
            "http://example.org/%4",
            "1http://x",
            "http://[::1/",
            "http://[1:2:3:4:5:6:7:8:9]/",
            "http://ex.org:80a/",
            "http://ex.org/a#b#c",
            "http://ex.org/\u{1}",
            "http://ex.org/{x}",
            "http://ex.org/a\\b",
        ] {
            assert!(!is_absolute(bad), "{bad:?}");
        }
        assert!(is_reference("../a?b#c"));
        assert!(is_reference(""));
        assert!(!is_reference("a:b c"));
        assert!(!is_reference("a:b/c:d e"));
    }

    #[test]
    fn keys_encode_reversibly() {
        for key in [
            "source",
            "data source",
            "a%b",
            "",
            "é/ü?#",
            "日本語",
            "a\u{0}b",
        ] {
            let enc = encode_key(key);
            assert!(is_absolute(&format!("http://x/attr#{enc}")), "{enc}");
            assert_eq!(decode_key(&enc).as_deref(), Some(key));
        }
        assert_eq!(decode_key("%41"), None); // 'A' is never encoded
        assert_eq!(decode_key("%2f"), None); // lowercase hex is not canonical
        assert_eq!(decode_key("a%2"), None);
    }

    #[test]
    fn prefixes_compact_and_expand() {
        let mut p = Prefixes::common();
        p.insert("ex", "http://example.org/").unwrap();
        p.insert("", "http://example.org/ns#").unwrap();
        assert_eq!(p.compact("http://example.org/ns#a").as_deref(), Some(":a"));
        assert_eq!(p.compact("http://example.org/a."), None);
        assert_eq!(p.compact("http://example.org/1a").as_deref(), Some("ex:1a"));
        assert_eq!(
            p.compact("http://example.org/a%20b").as_deref(),
            Some("ex:a%20b")
        );
        assert_eq!(p.compact("http://example.org/").as_deref(), Some("ex:"));
        assert_eq!(p.expand("rdf:type").unwrap(), super::super::term::RDF_TYPE);
        assert!(p.expand("nope:x").is_err());
        assert!(p.insert("1x", "http://x/").is_err());
        assert!(p.insert("x", "relative").is_err());
    }
}
