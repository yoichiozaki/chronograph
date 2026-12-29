//! Minimal, dependency-free XML 1.0 (Fifth Edition) and Namespaces in XML 1.0 parser for
//! RDF/XML, with internal DTD general entity expansion, strict resource bounds, and Exclusive
//! XML Canonicalization for `rdf:parseType="Literal"`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::iter::Peekable;
use std::str::CharIndices;

use super::iri::{self, Prefixes};
use super::lex::syntax_error;
use crate::cancel;
use crate::error::{Error, Result};

/// The `xml` namespace IRI.
pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
/// The `xmlns` namespace IRI.
pub(crate) const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// Maximum nesting depth of XML elements (guards memory and keeps everything iterative).
pub(crate) const MAX_XML_DEPTH: usize = 256;
/// Maximum number of general entity declarations in an internal DTD subset.
const MAX_ENTITIES: usize = 4_096;
/// Maximum nesting of general entity references inside entity replacement text or content.
const MAX_ENTITY_DEPTH: usize = 16;
/// Maximum size in bytes of one expanded general entity value.
const MAX_ENTITY_VALUE_LEN: usize = 65_536;

/// Decodes an XML byte slice: UTF-8 (with or without BOM) or UTF-16 with a byte order mark.
/// Positions in returned syntax errors are 1-based line/column and byte offset in `bytes`.
/// Text that was UTF-16 is owned: [`utf16_error`] gives the errors of its parser their offsets in `bytes`.
pub fn decode_xml(bytes: &[u8]) -> Result<Cow<'_, str>> {
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) || bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00])
    {
        return Err(Error::RdfSyntax {
            message: "UTF-32 encoding is not supported (expected UTF-8, or UTF-16 with a byte order mark)".into(),
            line: 1,
            column: 1,
            offset: 0,
        });
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(bytes, true);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(bytes, false);
    }
    if bytes.starts_with(&[0x00, b'<']) || bytes.starts_with(&[b'<', 0x00]) {
        return Err(Error::RdfSyntax {
            message: "UTF-16 without a byte order mark is not supported".into(),
            line: 1,
            column: 1,
            offset: 0,
        });
    }
    let text = super::lex::decode(bytes)?;
    if let Some(enc) = declared_encoding_prefix(text) {
        let lower = enc.to_ascii_lowercase();
        if lower.starts_with("utf-16") {
            return Err(syntax_error(
                text,
                0,
                format!(
                    "XML declaration specifies {enc:?}, but the input has no UTF-16 byte order mark"
                ),
            ));
        }
        let content = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        if matches!(lower.as_str(), "us-ascii" | "ascii")
            && let Some(at) = content.bytes().position(|b| !b.is_ascii())
        {
            return Err(syntax_error(
                text,
                text.len() - content.len() + at,
                format!("XML declaration specifies {enc:?}, but this character is not ASCII"),
            ));
        }
    }
    Ok(Cow::Borrowed(text))
}

/// The error `error` in `text`, which [`decode_xml`] made of UTF-16, with the offset of a syntax error counted in the
/// bytes of that input, its byte order mark included.
pub fn utf16_error(mut error: Error, text: &str) -> Error {
    if let Error::RdfSyntax { offset, .. } = &mut error {
        let before = text.char_indices().take_while(|&(i, _)| i < *offset);
        *offset = 2 + 2 * before.map(|(_, c)| c.len_utf16()).sum::<usize>();
    }
    error
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> Result<Cow<'_, str>> {
    let body = &bytes[2..];
    let (pairs, rem) = body.as_chunks::<2>();
    let mut out = String::with_capacity(body.len());
    let mut line = 1usize;
    let mut col = 1usize;
    let mut prev_cr = false;
    let mut units = pairs.iter().enumerate();
    while let Some((idx, &chunk)) = units.next() {
        if idx & 1023 == 0 {
            cancel::poll();
        }
        let u = if big_endian {
            u16::from_be_bytes(chunk)
        } else {
            u16::from_le_bytes(chunk)
        };
        let ch = if (0xD800..=0xDBFF).contains(&u) {
            let Some((_, &next_chunk)) = units.next() else {
                return Err(Error::RdfSyntax {
                    message: "unpaired UTF-16 high surrogate at end of input".into(),
                    line,
                    column: col,
                    offset: 2 + idx * 2,
                });
            };
            let u2 = if big_endian {
                u16::from_be_bytes(next_chunk)
            } else {
                u16::from_le_bytes(next_chunk)
            };
            if !(0xDC00..=0xDFFF).contains(&u2) {
                return Err(Error::RdfSyntax {
                    message: "invalid UTF-16 surrogate pair".into(),
                    line,
                    column: col,
                    offset: 2 + idx * 2,
                });
            }
            let code = 0x10000 + (((u as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
            char::from_u32(code).expect("valid supplementary scalar value")
        } else if (0xDC00..=0xDFFF).contains(&u) {
            return Err(Error::RdfSyntax {
                message: "unpaired UTF-16 low surrogate".into(),
                line,
                column: col,
                offset: 2 + idx * 2,
            });
        } else {
            char::from_u32(u as u32).expect("non-surrogate u16")
        };
        out.push(ch);
        match ch {
            '\r' => {
                line += 1;
                col = 1;
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    line += 1;
                    col = 1;
                }
                prev_cr = false;
            }
            _ => {
                col += 1;
                prev_cr = false;
            }
        }
    }
    if !rem.is_empty() {
        return Err(Error::RdfSyntax {
            message: "truncated UTF-16 input (odd number of bytes)".into(),
            line,
            column: col,
            offset: bytes.len() - 1,
        });
    }
    if let Some(enc) = declared_encoding_prefix(&out) {
        let lower = enc.to_ascii_lowercase();
        let ok = if big_endian {
            matches!(lower.as_str(), "utf-16" | "utf-16be")
        } else {
            matches!(lower.as_str(), "utf-16" | "utf-16le")
        };
        if !ok {
            return Err(Error::RdfSyntax {
                message: format!(
                    "XML declaration encoding {enc:?} conflicts with the UTF-16 byte order mark"
                ),
                line: 1,
                column: 1,
                offset: 2,
            });
        }
    }
    Ok(Cow::Owned(out))
}

/// Extracts `encoding="..."` from a leading XML declaration if present, for BOM checks.
fn declared_encoding_prefix(text: &str) -> Option<&str> {
    let s = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let rest = s.strip_prefix("<?xml")?;
    if !rest.starts_with([' ', '\t', '\r', '\n']) {
        return None;
    }
    let end = rest.find("?>")?;
    let decl = &rest[..end];
    let idx = decl.find("encoding")?;
    let after = decl[idx + "encoding".len()..].trim_start_matches([' ', '\t', '\r', '\n']);
    let after = after
        .strip_prefix('=')?
        .trim_start_matches([' ', '\t', '\r', '\n']);
    let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let val = &after[1..];
    val.split_once(quote).map(|(v, _)| v)
}

/// XML 1.0 Fifth Edition `[2] Char`.
#[inline]
pub(crate) fn is_xml_char(c: char) -> bool {
    matches!(
        c as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// XML 1.0 Fifth Edition `[4] NameStartChar` without `:` (`NCNameStartChar`).
#[inline]
pub(crate) fn is_ncname_start(c: char) -> bool {
    iri::is_pn_chars_u(c)
}

/// XML 1.0 Fifth Edition `[4a] NameChar` without `:` (`NCNameChar`).
#[inline]
pub(crate) fn is_ncname_char(c: char) -> bool {
    iri::is_pn_chars(c) || c == '.'
}

/// XML Namespaces 1.0 `NCName`.
pub(crate) fn is_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_ncname_start) && chars.all(is_ncname_char)
}

/// XML 1.0 `[5] Name` (used for DOCTYPE root name).
fn is_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c == ':' || is_ncname_start(c))
        && chars.all(|c| c == ':' || is_ncname_char(c))
}

/// Splits an XML `QName` into `(prefix, local)` (empty prefix when unprefixed).
pub(crate) fn split_qname(qname: &str) -> Option<(&str, &str)> {
    match qname.split_once(':') {
        Some((p, l)) => (is_ncname(p) && is_ncname(l)).then_some((p, l)),
        None => is_ncname(qname).then_some(("", qname)),
    }
}

#[inline]
pub(crate) fn is_xml_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// The value of an attribute, without the spaces that do not count in a type other than `CDATA` (XML 1.0 §3.3.3).
fn normalized(value: String, tokenized: bool) -> String {
    if !tokenized {
        return value;
    }
    let tokens: Vec<&str> = value.split(' ').filter(|t| !t.is_empty()).collect();
    tokens.join(" ")
}

fn predefined_entity(name: &str) -> Option<&'static str> {
    match name {
        "lt" => Some("<"),
        "gt" => Some(">"),
        "amp" => Some("&"),
        "apos" => Some("'"),
        "quot" => Some("\""),
        _ => None,
    }
}

/// A resolved attribute on an element (excluding `xmlns` and `xmlns:*` declarations).
#[derive(Clone, Debug)]
pub(crate) struct XmlAttr {
    pub(crate) prefix: String,
    pub(crate) local: String,
    pub(crate) namespace: String,
    pub(crate) value: String,
    pub(crate) offset: usize,
}

/// A resolved start-element event.
#[derive(Clone, Debug)]
pub(crate) struct XmlStart {
    pub(crate) local: String,
    pub(crate) namespace: String,
    pub(crate) attrs: Vec<XmlAttr>,
    pub(crate) offset: usize,
}

/// Events yielded to the RDF/XML grammar outside `rdf:parseType="Literal"`.
#[derive(Debug)]
pub(crate) enum XmlEvent {
    Start(XmlStart),
    End { offset: usize },
    Text { text: String, offset: usize },
    Eof,
}

struct ElementScope {
    qname: String,
    ns_mark: usize,
    open_offset: usize,
}

struct InputFrame {
    text: String,
    pos: usize,
    /// Byte offset in the root document where this frame was entered (for error reporting).
    doc_offset: usize,
    /// `Some(element_depth)` for an expanded entity frame; `None` for the root document.
    entity_base_depth: Option<usize>,
    entity_name: Option<String>,
}

/// What the `<!ATTLIST>` declarations of the internal subset say about the elements of one name.
#[derive(Default)]
struct AttributeList {
    /// The declared attributes, and whether they have another type than `CDATA`.
    tokenized: HashMap<String, bool>,
    /// The names and values of those with a default.
    defaults: Vec<(String, String)>,
}

/// A default value in an `<!ATTLIST>` declaration. It is read when all entities are known.
struct DeclaredDefault {
    element: String,
    attribute: String,
    offset: usize,
    /// Whether this is the first declaration of the attribute. The others have no effect (XML 1.0 §3.3).
    binding: bool,
}

/// An attribute before its namespace is looked up: `(qname, prefix, local, value, offset)`.
type RawAttr = (String, String, String, String, usize);

/// Streaming, non-recursive XML 1.0 + Namespaces parser.
pub(crate) struct XmlParser<'a> {
    root_text: &'a str,
    frames: Vec<InputFrame>,
    entities: HashMap<String, String>,
    external_entities: HashSet<String>,
    /// Those that cannot be expanded. That is an error where one is used.
    broken_entities: HashMap<String, Error>,
    attribute_lists: HashMap<String, AttributeList>,
    remaining_expansion: usize,
    /// [`MAX_XML_DEPTH`], or less for content that stands inside other elements later.
    max_depth: usize,
    ns_map: HashMap<String, String>,
    ns_undo: Vec<(String, Option<String>)>,
    /// Gets the prefixes that the document declares, if somebody asks for them.
    pub(crate) declared: Option<Prefixes>,
    elements: Vec<ElementScope>,
    pending_end: Option<usize>,
    seen_root: bool,
    finished_root: bool,
}

impl<'a> XmlParser<'a> {
    pub(crate) fn new(text: &'a str) -> Result<Self> {
        let start_pos = if text.starts_with('\u{FEFF}') {
            '\u{FEFF}'.len_utf8()
        } else {
            0
        };
        let remaining_expansion = text.len().saturating_mul(16).max(1_048_576);
        let mut parser = XmlParser {
            root_text: text,
            frames: vec![InputFrame {
                text: String::new(),
                pos: start_pos,
                doc_offset: 0,
                entity_base_depth: None,
                entity_name: None,
            }],
            entities: HashMap::new(),
            external_entities: HashSet::new(),
            broken_entities: HashMap::new(),
            attribute_lists: HashMap::new(),
            remaining_expansion,
            max_depth: MAX_XML_DEPTH,
            ns_map: HashMap::from([("xml".into(), XML_NS.into())]),
            ns_undo: Vec::new(),
            declared: None,
            elements: Vec::new(),
            pending_end: None,
            seen_root: false,
            finished_root: false,
        };
        parser.parse_prolog()?;
        Ok(parser)
    }

    /// Declared entity values from the internal DTD subset (which may contain elements).
    pub(crate) fn entity_values(&self) -> impl Iterator<Item = &str> {
        self.entities.values().map(String::as_str)
    }

    pub(crate) fn err<T>(&self, offset: usize, message: impl Into<String>) -> Result<T> {
        Err(syntax_error(self.root_text, offset, message))
    }

    #[inline]
    fn cur_slice(&self) -> &str {
        let f = self.frames.last().expect("at least root frame");
        if f.entity_base_depth.is_none() {
            &self.root_text[f.pos..]
        } else {
            &f.text[f.pos..]
        }
    }

    #[inline]
    pub(crate) fn doc_offset(&self) -> usize {
        let f = self.frames.last().expect("at least root frame");
        if f.entity_base_depth.is_none() {
            f.pos
        } else {
            f.doc_offset
        }
    }

    /// Whether the input is the document itself, and not what an entity stands for.
    fn is_in_document(&self) -> bool {
        let frame = self.frames.last().expect("at least root frame");
        frame.entity_base_depth.is_none()
    }

    /// The character `c`, which has just been read, or the line feed that it stands for: every line of the
    /// document ends with one (XML 1.0 §2.11). What an entity stands for has been read before. A carriage return
    /// there comes from a character reference.
    fn line_end(&self, c: char, rest: &mut Peekable<CharIndices<'_>>) -> char {
        if c != '\r' || !self.is_in_document() {
            return c;
        }
        rest.next_if(|&(_, next)| next == '\n');
        '\n'
    }

    #[inline]
    fn advance(&mut self, n: usize) {
        self.frames.last_mut().expect("frame").pos += n;
    }

    #[inline]
    fn peek_byte(&self) -> Option<u8> {
        self.cur_slice().as_bytes().first().copied()
    }

    #[inline]
    fn starts_with(&self, s: &str) -> bool {
        self.cur_slice().starts_with(s)
    }

    /// Pops exhausted entity frames, checking balanced element depth per XML 1.0 §4.3.2.
    fn pop_exhausted_frames(&mut self) -> Result<()> {
        while self.frames.len() > 1 && self.cur_slice().is_empty() {
            let f = self.frames.pop().expect("entity frame");
            if let Some(expected_depth) = f.entity_base_depth
                && self.elements.len() != expected_depth
            {
                return self.err(
                    f.doc_offset,
                    "unclosed XML element inside replacement text of general entity",
                );
            }
        }
        Ok(())
    }

    fn skip_ws(&mut self) -> bool {
        let mut skipped = false;
        loop {
            let bytes = self.cur_slice().as_bytes();
            let mut n = 0;
            while n < bytes.len() && is_xml_space(bytes[n]) {
                n += 1;
            }
            if n > 0 {
                self.advance(n);
                skipped = true;
            } else {
                break;
            }
        }
        skipped
    }

    fn parse_prolog(&mut self) -> Result<()> {
        if self.starts_with("<?xml")
            && self
                .cur_slice()
                .as_bytes()
                .get(5)
                .is_none_or(|&b| is_xml_space(b) || b == b'?')
        {
            self.parse_xml_decl()?;
        }
        let mut seen_doctype = false;
        loop {
            cancel::poll();
            self.skip_ws();
            if self.starts_with("<!--") {
                self.skip_comment()?;
            } else if self.starts_with("<?") {
                let _ = self.parse_pi()?;
            } else if self.starts_with("<!DOCTYPE") {
                if seen_doctype {
                    return self.err(self.doc_offset(), "duplicate <!DOCTYPE> declaration");
                }
                seen_doctype = true;
                self.parse_doctype()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_xml_decl(&mut self) -> Result<()> {
        let decl_at = self.doc_offset();
        self.advance(5); // "<?xml"
        if !self.skip_ws() {
            return self.err(self.doc_offset(), "expected whitespace after '<?xml'");
        }
        let ver_at = self.doc_offset();
        let (name, version) = self.parse_pseudo_attr()?;
        if name != "version" {
            return self.err(
                ver_at,
                format!("expected 'version' first in XML declaration, found {name:?}"),
            );
        }
        if version != "1.0" {
            return self.err(
                ver_at,
                format!("XML version {version:?} is not supported (expected \"1.0\")"),
            );
        }
        let mut had_ws = self.skip_ws();
        let mut seen_encoding = false;
        let mut seen_standalone = false;
        while !self.starts_with("?>") {
            if !had_ws {
                return self.err(
                    self.doc_offset(),
                    "expected whitespace or '?>' in XML declaration",
                );
            }
            let attr_at = self.doc_offset();
            let (k, v) = self.parse_pseudo_attr()?;
            match k.as_str() {
                "encoding" if !seen_encoding && !seen_standalone => {
                    check_encoding_name(&v)
                        .map_err(|msg| syntax_error(self.root_text, attr_at, msg))?;
                    let lower = v.to_ascii_lowercase();
                    let supported = matches!(
                        lower.as_str(),
                        "utf-8"
                            | "utf8"
                            | "unicode-1-1-utf-8"
                            | "unicode11utf8"
                            | "unicode20utf8"
                            | "x-unicode20utf8"
                            | "us-ascii"
                            | "ascii"
                            | "utf-16"
                            | "utf-16le"
                            | "utf-16be"
                    );
                    if !supported {
                        return self.err(
                            attr_at,
                            format!(
                                "XML encoding {v:?} is not supported (expected UTF-8, or UTF-16 with a byte order mark)"
                            ),
                        );
                    }
                    seen_encoding = true;
                }
                "standalone" if !seen_standalone => {
                    if v != "yes" && v != "no" {
                        return self.err(
                            attr_at,
                            format!(
                                "standalone in XML declaration must be \"yes\" or \"no\", not {v:?}"
                            ),
                        );
                    }
                    seen_standalone = true;
                }
                _ => {
                    return self.err(
                        attr_at,
                        format!("unexpected attribute {k:?} in XML declaration"),
                    );
                }
            }
            had_ws = self.skip_ws();
        }
        if !self.starts_with("?>") {
            return self.err(decl_at, "unterminated XML declaration (expected '?>')");
        }
        self.advance(2);
        Ok(())
    }

    fn parse_pseudo_attr(&mut self) -> Result<(String, String)> {
        let at = self.doc_offset();
        let name = self.read_name().ok_or_else(|| {
            syntax_error(
                self.root_text,
                at,
                "expected attribute name in XML declaration",
            )
        })?;
        self.skip_ws();
        if self.peek_byte() != Some(b'=') {
            return self.err(self.doc_offset(), "expected '=' in XML declaration");
        }
        self.advance(1);
        self.skip_ws();
        let Some(quote) = self.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return self.err(
                self.doc_offset(),
                "expected quoted value in XML declaration",
            );
        };
        let val_at = self.doc_offset();
        self.advance(1);
        let s = self.cur_slice();
        let Some(end) = s.find(char::from(quote)) else {
            return self.err(val_at, "unterminated quoted value in XML declaration");
        };
        let val = s[..end].to_string();
        for c in val.chars() {
            if !is_xml_char(c) {
                return self.err(val_at, "invalid XML character in XML declaration");
            }
        }
        self.advance(end + 1);
        Ok((name, val))
    }

    fn read_name(&mut self) -> Option<String> {
        let s = self.cur_slice();
        let mut end = 0;
        for (i, c) in s.char_indices() {
            let ok = if i == 0 {
                c == ':' || is_ncname_start(c)
            } else {
                c == ':' || is_ncname_char(c)
            };
            if !ok {
                break;
            }
            end = i + c.len_utf8();
        }
        if end == 0 {
            return None;
        }
        let out = s[..end].to_string();
        self.advance(end);
        Some(out)
    }

    fn skip_comment(&mut self) -> Result<String> {
        let start_at = self.doc_offset();
        self.advance(4); // "<!--"
        let s = self.cur_slice();
        let mut out = String::new();
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if !is_xml_char(c) {
                return self.err(
                    start_at + 4 + i,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == '-' && s[i + 1..].starts_with('-') {
                if s[i + 2..].starts_with('>') {
                    self.advance(i + 3);
                    return Ok(out);
                }
                return self.err(
                    start_at + 4 + i,
                    "'--' is not allowed inside an XML comment",
                );
            }
            out.push(self.line_end(c, &mut chars));
        }
        self.err(start_at, "unterminated XML comment (missing '-->')")
    }

    fn parse_pi(&mut self) -> Result<(String, String)> {
        let start_at = self.doc_offset();
        self.advance(2); // "<?"
        let target_at = self.doc_offset();
        let Some(target) = self.read_name() else {
            return self.err(target_at, "expected processing instruction target name");
        };
        if !is_ncname(&target) {
            return self.err(
                target_at,
                format!("processing instruction target {target:?} must not contain ':'"),
            );
        }
        if target.eq_ignore_ascii_case("xml") {
            return self.err(
                start_at,
                format!("processing instruction target {target:?} is reserved (XML declaration must be at start of document)"),
            );
        }
        if self.starts_with("?>") {
            self.advance(2);
            return Ok((target, String::new()));
        }
        if !self.skip_ws() {
            return self.err(
                self.doc_offset(),
                "expected whitespace or '?>' after processing instruction target",
            );
        }
        let body_at = self.doc_offset();
        let s = self.cur_slice();
        let mut data = String::new();
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if !is_xml_char(c) {
                return self.err(
                    body_at + i,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == '?' && s[i + 1..].starts_with('>') {
                self.advance(i + 2);
                return Ok((target, data));
            }
            data.push(self.line_end(c, &mut chars));
        }
        self.err(
            start_at,
            "unterminated processing instruction (missing '?>')",
        )
    }

    fn parse_doctype(&mut self) -> Result<()> {
        let dt_at = self.doc_offset();
        self.advance("<!DOCTYPE".len());
        if !self.skip_ws() {
            return self.err(self.doc_offset(), "expected whitespace after '<!DOCTYPE'");
        }
        let name_at = self.doc_offset();
        let Some(name) = self.read_name() else {
            return self.err(name_at, "expected root element name in <!DOCTYPE>");
        };
        if !is_xml_name(&name) {
            return self.err(name_at, format!("invalid name {name:?} in <!DOCTYPE>"));
        }
        let had_ws = self.skip_ws();
        if had_ws && (self.starts_with("SYSTEM") || self.starts_with("PUBLIC")) {
            self.skip_external_id()?;
            self.skip_ws();
        }
        let mut raw_entities: Vec<(String, String, usize)> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut defaults: Vec<DeclaredDefault> = Vec::new();
        if self.peek_byte() == Some(b'[') {
            self.advance(1);
            loop {
                cancel::poll();
                self.skip_ws();
                if self.peek_byte() == Some(b']') {
                    self.advance(1);
                    self.skip_ws();
                    break;
                }
                if self.cur_slice().is_empty() {
                    return self.err(dt_at, "unterminated internal DTD subset (missing ']')");
                }
                if self.starts_with("<!--") {
                    self.skip_comment()?;
                } else if self.starts_with("<?") {
                    let _ = self.parse_pi()?;
                } else if self.starts_with("<!ENTITY")
                    && self
                        .cur_slice()
                        .as_bytes()
                        .get(8)
                        .is_some_and(|&b| is_xml_space(b))
                {
                    let ent_at = self.doc_offset();
                    self.advance(8);
                    self.skip_ws();
                    let is_param = if self.peek_byte() == Some(b'%') {
                        self.advance(1);
                        if !self.skip_ws() {
                            return self.err(
                                self.doc_offset(),
                                "expected whitespace after '%' in <!ENTITY>",
                            );
                        }
                        true
                    } else {
                        false
                    };
                    let ename_at = self.doc_offset();
                    let Some(ename) = self.read_name() else {
                        return self.err(ename_at, "expected entity name in <!ENTITY>");
                    };
                    if !is_ncname(&ename) {
                        return self.err(
                            ename_at,
                            format!("entity name {ename:?} must be a valid NCName (no ':')"),
                        );
                    }
                    if !self.skip_ws() {
                        return self.err(
                            self.doc_offset(),
                            "expected whitespace after entity name in <!ENTITY>",
                        );
                    }
                    if self.starts_with("SYSTEM") || self.starts_with("PUBLIC") {
                        self.skip_external_id()?;
                        let ws_after = self.skip_ws();
                        if ws_after && !is_param && self.starts_with("NDATA") {
                            self.advance(5);
                            if !self.skip_ws() || self.read_name().is_none() {
                                return self
                                    .err(self.doc_offset(), "expected notation name after NDATA");
                            }
                            self.skip_ws();
                        }
                        if self.peek_byte() != Some(b'>') {
                            return self.err(self.doc_offset(), "expected '>' at end of <!ENTITY>");
                        }
                        self.advance(1);
                        if !is_param && seen_names.insert(ename.clone()) {
                            self.external_entities.insert(ename);
                        }
                    } else {
                        let val = self.parse_entity_literal()?;
                        self.skip_ws();
                        if self.peek_byte() != Some(b'>') {
                            return self.err(self.doc_offset(), "expected '>' at end of <!ENTITY>");
                        }
                        self.advance(1);
                        if !is_param && seen_names.insert(ename.clone()) {
                            if raw_entities.len() >= MAX_ENTITIES {
                                return self.err(
                                    ent_at,
                                    format!(
                                        "too many <!ENTITY> declarations (limit is {MAX_ENTITIES})"
                                    ),
                                );
                            }
                            raw_entities.push((ename, val, ent_at));
                        }
                    }
                } else if self.starts_with("<!ATTLIST") {
                    self.parse_attlist_decl(&seen_names, &mut defaults)?;
                } else if self.starts_with("<!ELEMENT") || self.starts_with("<!NOTATION") {
                    self.skip_dtd_markup_decl()?;
                } else if self.peek_byte() == Some(b'%') {
                    return self.err(
                        self.doc_offset(),
                        "parameter entity references in internal DTD subsets are not supported",
                    );
                } else {
                    return self.err(self.doc_offset(), "unexpected token in internal DTD subset");
                }
            }
        }
        if self.peek_byte() != Some(b'>') {
            return self.err(self.doc_offset(), "expected '>' to close <!DOCTYPE>");
        }
        self.advance(1);

        // Every entity is expanded after those that it refers to, with checks for cycles and sizes.
        let raw_map: HashMap<&str, (&str, usize)> = raw_entities
            .iter()
            .map(|(k, v, at)| (k.as_str(), (v.as_str(), *at)))
            .collect();
        let mut stack: Vec<&str> = Vec::new();
        for (name, _, _) in &raw_entities {
            if let Err(error) = self.resolve_entity_decl(name, &raw_map, &mut stack) {
                self.broken_entities.insert(name.clone(), error);
                stack.clear();
            }
        }

        let end = self.doc_offset();
        for default in defaults {
            self.frames.last_mut().expect("frame").pos = default.offset;
            let value = self.parse_attr_value()?;
            if default.binding {
                let list = self
                    .attribute_lists
                    .get_mut(&default.element)
                    .expect("declared");
                let value = normalized(value, list.tokenized[&default.attribute]);
                list.defaults.push((default.attribute, value));
            }
        }
        self.frames.last_mut().expect("frame").pos = end;
        Ok(())
    }

    /// Reads an `<!ATTLIST>` declaration (XML 1.0 §3.3) and adds its default values to `defaults`. `entities` are the
    /// names of the entities that have been declared before it.
    fn parse_attlist_decl(
        &mut self,
        entities: &HashSet<String>,
        defaults: &mut Vec<DeclaredDefault>,
    ) -> Result<()> {
        self.advance("<!ATTLIST".len());
        self.expect_attlist_ws()?;
        let Some(element) = self.read_name() else {
            return self.err(self.doc_offset(), "expected element name in <!ATTLIST>");
        };
        self.attribute_lists.entry(element.clone()).or_default();
        loop {
            cancel::poll();
            let had_ws = self.skip_ws();
            if self.peek_byte() == Some(b'>') {
                self.advance(1);
                return Ok(());
            }
            if !had_ws {
                return self.err(
                    self.doc_offset(),
                    "expected whitespace or '>' in <!ATTLIST>",
                );
            }
            let Some(attribute) = self.read_name() else {
                return self.err(
                    self.doc_offset(),
                    "expected attribute name or '>' in <!ATTLIST>",
                );
            };
            self.expect_attlist_ws()?;
            let tokenized = self.parse_attribute_type()?;
            self.expect_attlist_ws()?;
            let list = self.attribute_lists.get_mut(&element).expect("declared");
            let binding = !list.tokenized.contains_key(&attribute);
            if binding {
                list.tokenized.insert(attribute.clone(), tokenized);
            }
            let at = self.doc_offset();
            if self.peek_byte() == Some(b'#') {
                self.advance(1);
                match self.read_name().as_deref() {
                    Some("REQUIRED" | "IMPLIED") => continue,
                    Some("FIXED") => self.expect_attlist_ws()?,
                    _ => {
                        return self.err(
                            at,
                            "expected #REQUIRED, #IMPLIED, #FIXED or a default value in <!ATTLIST>",
                        );
                    }
                }
            }
            let offset = self.doc_offset();
            let literal = self.skip_quoted_literal()?;
            for reference in literal.split('&').skip(1) {
                let name = reference.split(';').next().unwrap_or_default();
                if is_ncname(name) && predefined_entity(name).is_none() && !entities.contains(name)
                {
                    return self.err(
                        offset,
                        format!("entity '&{name};' is not declared before this default value"),
                    );
                }
            }
            defaults.push(DeclaredDefault {
                element: element.clone(),
                attribute,
                offset,
                binding,
            });
        }
    }

    fn expect_attlist_ws(&mut self) -> Result<()> {
        if self.skip_ws() {
            return Ok(());
        }
        self.err(self.doc_offset(), "expected whitespace in <!ATTLIST>")
    }

    /// Reads the type of an attribute, and says whether it is another one than `CDATA`.
    fn parse_attribute_type(&mut self) -> Result<bool> {
        let at = self.doc_offset();
        if self.peek_byte() != Some(b'(') {
            match self.read_name().as_deref() {
                Some("CDATA") => return Ok(false),
                Some(
                    "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS",
                ) => return Ok(true),
                Some("NOTATION") => self.expect_attlist_ws()?,
                _ => return self.err(at, "expected an attribute type in <!ATTLIST>"),
            }
            if self.peek_byte() != Some(b'(') {
                return self.err(self.doc_offset(), "expected '(' after NOTATION");
            }
        }
        loop {
            cancel::poll();
            self.advance(1); // '(' or '|'
            self.skip_ws();
            let s = self.cur_slice();
            let len = s
                .find(|c| c != ':' && !is_ncname_char(c))
                .unwrap_or(s.len());
            if len == 0 {
                return self.err(self.doc_offset(), "expected a name in an enumerated type");
            }
            self.advance(len);
            self.skip_ws();
            match self.peek_byte() {
                Some(b'|') => {}
                Some(b')') => {
                    self.advance(1);
                    return Ok(true);
                }
                _ => {
                    return self.err(
                        self.doc_offset(),
                        "expected '|' or ')' in an enumerated type",
                    );
                }
            }
        }
    }

    fn resolve_entity_decl<'m>(
        &mut self,
        name: &'m str,
        raw_map: &HashMap<&'m str, (&'m str, usize)>,
        stack: &mut Vec<&'m str>,
    ) -> Result<()> {
        if self.entities.contains_key(name) || self.external_entities.contains(name) {
            return Ok(());
        }
        let Some(&(raw, at)) = raw_map.get(name) else {
            return Ok(());
        };
        if stack.contains(&name) {
            return self.err(at, format!("entity '&{name};' refers to itself"));
        }
        if stack.len() >= MAX_ENTITY_DEPTH {
            return self.err(
                at,
                format!("entity declarations nested deeper than {MAX_ENTITY_DEPTH} levels"),
            );
        }
        stack.push(name);
        let mut expanded = String::with_capacity(raw.len());
        let mut i = 0;
        let bytes = raw.as_bytes();
        while i < bytes.len() {
            cancel::poll();
            if bytes[i] == b'&' {
                let Some(semi_rel) = raw[i + 1..].find(';') else {
                    return self.err(at, format!("unterminated reference in entity '&{name};'"));
                };
                let ref_name = &raw[i + 1..i + 1 + semi_rel];
                i += semi_rel + 2;
                if let Some(ch_str) = ref_name.strip_prefix('#') {
                    let _ = parse_char_ref(ch_str)
                        .map_err(|msg| syntax_error(self.root_text, at, msg))?;
                    expanded.push_str("&#");
                    expanded.push_str(ch_str);
                    expanded.push(';');
                } else if predefined_entity(ref_name).is_some() {
                    expanded.push('&');
                    expanded.push_str(ref_name);
                    expanded.push(';');
                } else if self.external_entities.contains(ref_name) {
                    return self.err(
                        at,
                        format!("external entity '&{ref_name};' is not supported"),
                    );
                } else if raw_map.contains_key(ref_name) {
                    self.resolve_entity_decl(ref_name, raw_map, stack)?;
                    let sub = self.entities.get(ref_name).expect("just resolved");
                    if expanded.len() + sub.len() > MAX_ENTITY_VALUE_LEN {
                        return self.err(
                            at,
                            format!(
                                "expanded entity '&{name};' exceeds the limit of {MAX_ENTITY_VALUE_LEN} bytes"
                            ),
                        );
                    }
                    expanded.push_str(sub);
                } else {
                    return self.err(at, format!("undeclared entity '&{ref_name};'"));
                }
            } else {
                let c = raw[i..].chars().next().expect("non-empty");
                expanded.push(c);
                i += c.len_utf8();
            }
            if expanded.len() > MAX_ENTITY_VALUE_LEN {
                return self.err(
                    at,
                    format!(
                        "expanded entity '&{name};' exceeds the limit of {MAX_ENTITY_VALUE_LEN} bytes"
                    ),
                );
            }
        }
        stack.pop();
        self.entities.insert(name.to_string(), expanded);
        Ok(())
    }

    fn parse_entity_literal(&mut self) -> Result<String> {
        let at = self.doc_offset();
        let Some(quote) = self.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return self.err(at, "expected quoted entity value in <!ENTITY>");
        };
        self.advance(1);
        let s = self.cur_slice();
        let mut out = String::new();
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if !is_xml_char(c) {
                return self.err(
                    at + 1 + i,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == char::from(quote) {
                self.advance(i + 1);
                return Ok(out);
            }
            if c == '%' {
                return self.err(
                    at + 1 + i,
                    "parameter entity references inside internal subset entity values are not supported",
                );
            }
            if c == '&' {
                let Some(ref_body) = read_reference(s, i, &mut chars) else {
                    return self.err(at + 1 + i, "unterminated entity reference in <!ENTITY>");
                };
                if let Some(num) = ref_body.strip_prefix('#') {
                    // A character reference is resolved here, other references where the entity is used (XML 1.0
                    // §4.5): `&#38;#60;` stands for the text `&#60;`.
                    let ch = parse_char_ref(num)
                        .map_err(|msg| syntax_error(self.root_text, at + 1 + i, msg))?;
                    out.push(ch);
                } else {
                    if !is_ncname(ref_body) {
                        return self.err(
                            at + 1 + i,
                            format!("invalid entity reference '&{ref_body};' in <!ENTITY>"),
                        );
                    }
                    out.push('&');
                    out.push_str(ref_body);
                    out.push(';');
                }
            } else {
                out.push(self.line_end(c, &mut chars));
            }
        }
        self.err(at, "unterminated entity value in <!ENTITY>")
    }

    fn skip_external_id(&mut self) -> Result<()> {
        if self.starts_with("SYSTEM") {
            self.advance(6);
            if !self.skip_ws() {
                return self.err(self.doc_offset(), "expected whitespace after SYSTEM");
            }
            self.skip_quoted_literal()?;
        } else if self.starts_with("PUBLIC") {
            self.advance(6);
            if !self.skip_ws() {
                return self.err(self.doc_offset(), "expected whitespace after PUBLIC");
            }
            let pub_lit = self.skip_quoted_literal()?;
            if !pub_lit.bytes().all(is_pubid_char) {
                return self.err(self.doc_offset(), "invalid character in PUBLIC identifier");
            }
            if !self.skip_ws() {
                return self.err(self.doc_offset(), "expected system literal after PUBLIC id");
            }
            self.skip_quoted_literal()?;
        }
        Ok(())
    }

    fn skip_quoted_literal(&mut self) -> Result<String> {
        let at = self.doc_offset();
        let Some(q) = self.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return self.err(at, "expected quoted string literal");
        };
        self.advance(1);
        let s = self.cur_slice();
        let Some(end) = s.find(char::from(q)) else {
            return self.err(at, "unterminated quoted literal in DTD");
        };
        let lit = s[..end].to_string();
        for c in lit.chars() {
            if !is_xml_char(c) {
                return self.err(at, "invalid XML character in DTD literal");
            }
        }
        self.advance(end + 1);
        Ok(lit)
    }

    fn skip_dtd_markup_decl(&mut self) -> Result<()> {
        let at = self.doc_offset();
        self.advance(2); // "<!"
        let s = self.cur_slice();
        let mut quote: Option<u8> = None;
        let mut depth = 0usize;
        for (i, c) in s.char_indices() {
            if !is_xml_char(c) {
                return self.err(at + 2 + i, "invalid XML character in DTD declaration");
            }
            let b = c as u32;
            if let Some(q) = quote {
                if b == q as u32 {
                    quote = None;
                }
            } else {
                match c {
                    '"' | '\'' => quote = Some(c as u8),
                    '<' => depth += 1,
                    '>' => {
                        if depth == 0 {
                            self.advance(i + 1);
                            return Ok(());
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
        }
        self.err(at, "unterminated declaration in internal DTD subset")
    }

    /// Reads the next resolved Infoset event outside `rdf:parseType="Literal"`.
    pub(crate) fn next_event(&mut self) -> Result<XmlEvent> {
        if let Some(offset) = self.pending_end.take() {
            self.pop_element_scope();
            return Ok(XmlEvent::End { offset });
        }
        loop {
            cancel::poll();
            self.pop_exhausted_frames()?;
            if self.finished_root {
                return self.finish_epilog();
            }
            if !self.seen_root {
                self.skip_ws();
                if self.cur_slice().is_empty() {
                    return self.err(
                        self.doc_offset(),
                        "empty XML document (expected root element)",
                    );
                }
                if self.starts_with("<!--") {
                    self.skip_comment()?;
                    continue;
                }
                if self.starts_with("<?") {
                    let _ = self.parse_pi()?;
                    continue;
                }
                if self.peek_byte() != Some(b'<')
                    || self.starts_with("</")
                    || self.starts_with("<!")
                {
                    return self.err(self.doc_offset(), "expected root XML element");
                }
                self.seen_root = true;
                return self.parse_start_tag();
            }

            // Inside an open element.
            if self.cur_slice().is_empty() {
                let open = self.elements.last().map_or(0, |e| e.open_offset);
                return self.err(open, "unexpected end of input (unclosed XML element)");
            }
            if self.peek_byte() == Some(b'<') {
                if self.starts_with("<!--") {
                    self.skip_comment()?;
                    continue;
                }
                if self.starts_with("<?") {
                    let _ = self.parse_pi()?;
                    continue;
                }
                if self.starts_with("<![CDATA[") {
                    let text_at = self.doc_offset();
                    let mut text = self.read_cdata()?;
                    self.collect_following_text(&mut text)?;
                    if !text.is_empty() {
                        return Ok(XmlEvent::Text {
                            text,
                            offset: text_at,
                        });
                    }
                    continue;
                }
                if self.starts_with("</") {
                    return self.parse_end_tag();
                }
                if self.starts_with("<!") {
                    return self.err(
                        self.doc_offset(),
                        "unexpected '<!' declaration inside XML element",
                    );
                }
                return self.parse_start_tag();
            }

            // Text or entity reference at cursor.
            if self.peek_byte() == Some(b'&') {
                let ref_at = self.doc_offset();
                if let Some(ch) = self.try_read_predefined_or_char_ref()? {
                    let mut text = String::new();
                    text.push(ch);
                    self.collect_following_text(&mut text)?;
                    return Ok(XmlEvent::Text {
                        text,
                        offset: ref_at,
                    });
                }
                self.push_general_entity_frame()?;
                continue;
            }

            let text_at = self.doc_offset();
            let mut text = String::new();
            self.collect_following_text(&mut text)?;
            return Ok(XmlEvent::Text {
                text,
                offset: text_at,
            });
        }
    }

    fn finish_epilog(&mut self) -> Result<XmlEvent> {
        loop {
            cancel::poll();
            self.pop_exhausted_frames()?;
            self.skip_ws();
            if self.cur_slice().is_empty() {
                return Ok(XmlEvent::Eof);
            }
            if self.starts_with("<!--") {
                self.skip_comment()?;
            } else if self.starts_with("<?") {
                let _ = self.parse_pi()?;
            } else {
                return self.err(
                    self.doc_offset(),
                    "unexpected content after root XML element",
                );
            }
        }
    }

    fn read_cdata(&mut self) -> Result<String> {
        let start_at = self.doc_offset();
        self.advance("<![CDATA[".len());
        let s = self.cur_slice();
        let mut out = String::new();
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if !is_xml_char(c) {
                return self.err(
                    start_at + 9 + i,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == ']' && s[i + 1..].starts_with("]>") {
                self.advance(i + 3);
                return Ok(out);
            }
            out.push(self.line_end(c, &mut chars));
        }
        self.err(start_at, "unterminated CDATA section (missing ']]>')")
    }

    /// Appends the text up to the next tag to `out`: character data, CDATA sections and what references stand for.
    /// Comments and processing instructions do not divide it (`<a>x<!--c-->y</a>` has the text `xy`).
    fn collect_following_text(&mut self, out: &mut String) -> Result<()> {
        loop {
            cancel::poll();
            self.pop_exhausted_frames()?;
            if self.cur_slice().is_empty() {
                return Ok(());
            }
            match self.peek_byte() {
                Some(b'<') => {
                    if self.starts_with("<![CDATA[") {
                        let cdata = self.read_cdata()?;
                        out.push_str(&cdata);
                        continue;
                    }
                    if self.starts_with("<!--") {
                        self.skip_comment()?;
                        continue;
                    }
                    if self.starts_with("<?") {
                        let _ = self.parse_pi()?;
                        continue;
                    }
                    return Ok(());
                }
                Some(b'&') => {
                    if let Some(ch) = self.try_read_predefined_or_char_ref()? {
                        out.push(ch);
                        continue;
                    }
                    self.push_general_entity_frame()?;
                    continue;
                }
                _ => {
                    self.read_plain_text_chunk(out)?;
                }
            }
        }
    }

    fn read_plain_text_chunk(&mut self, out: &mut String) -> Result<()> {
        let base_at = self.doc_offset();
        let is_root_frame = self.is_in_document();
        let s = self.cur_slice();
        let mut consumed = 0usize;
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if c == '<' || c == '&' {
                break;
            }
            let err_at = if is_root_frame { base_at + i } else { base_at };
            if !is_xml_char(c) {
                return self.err(
                    err_at,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == ']' && s[i + 1..].starts_with("]>") {
                return self.err(err_at, "']]>' is not allowed in XML character data");
            }
            out.push(self.line_end(c, &mut chars));
            consumed = chars.peek().map_or(s.len(), |&(next, _)| next);
        }
        self.advance(consumed);
        Ok(())
    }

    /// If the reference at `&` is `&#...;` or one of `&lt;`, `&gt;`, `&amp;`, `&apos;`, `&quot;`,
    /// consumes it and returns `Some(char)`. Otherwise leaves cursor at `&` and returns `Ok(None)`.
    fn try_read_predefined_or_char_ref(&mut self) -> Result<Option<char>> {
        let at = self.doc_offset();
        let s = self.cur_slice();
        let Some(semi) = s[1..].find(';') else {
            return self.err(
                at,
                "unterminated entity or character reference (missing ';')",
            );
        };
        let body = &s[1..1 + semi];
        if let Some(num) = body.strip_prefix('#') {
            let c = parse_char_ref(num).map_err(|msg| syntax_error(self.root_text, at, msg))?;
            self.advance(semi + 2);
            return Ok(Some(c));
        }
        if let Some(pre) = predefined_entity(body) {
            self.advance(semi + 2);
            return Ok(Some(pre.chars().next().expect("1 char")));
        }
        Ok(None)
    }

    fn push_general_entity_frame(&mut self) -> Result<()> {
        let at = self.doc_offset();
        let s = self.cur_slice();
        let Some(semi) = s[1..].find(';') else {
            return self.err(at, "unterminated entity reference (missing ';')");
        };
        let name = s[1..1 + semi].to_string();
        if !is_ncname(&name) {
            return self.err(at, format!("invalid entity reference '&{name};'"));
        }
        if self.external_entities.contains(&name) {
            return self.err(
                at,
                format!("external entity '&{name};' is not supported (external resources are never loaded)"),
            );
        }
        let Some(val) = self.entities.get(&name).cloned() else {
            return match self.broken_entities.get(&name) {
                Some(error) => Err(error.clone()),
                None => self.err(at, format!("undeclared entity '&{name};'")),
            };
        };
        if self
            .frames
            .iter()
            .any(|f| f.entity_name.as_deref() == Some(name.as_str()))
        {
            return self.err(at, format!("recursive entity reference '&{name};'"));
        }
        if self.frames.len() > MAX_ENTITY_DEPTH {
            return self.err(
                at,
                format!("entity references nested deeper than {MAX_ENTITY_DEPTH} levels"),
            );
        }
        if val.len() > self.remaining_expansion {
            return self.err(at, "entity expansion limit exceeded");
        }
        self.remaining_expansion -= val.len();
        self.advance(semi + 2);
        let depth = self.elements.len();
        self.frames.push(InputFrame {
            text: val,
            pos: 0,
            doc_offset: at,
            entity_base_depth: Some(depth),
            entity_name: Some(name),
        });
        Ok(())
    }

    fn parse_start_tag(&mut self) -> Result<XmlEvent> {
        let tag_at = self.doc_offset();
        if self.elements.len() >= self.max_depth {
            return self.err(
                tag_at,
                format!("XML elements nested deeper than {MAX_XML_DEPTH} levels"),
            );
        }
        self.advance(1); // '<'
        let Some(qname) = self.read_name() else {
            return self.err(tag_at + 1, "expected XML element name after '<'");
        };
        let Some((elem_prefix, elem_local)) = split_qname(&qname) else {
            return self.err(
                tag_at + 1,
                format!("element name {qname:?} is not a valid XML QName"),
            );
        };
        let elem_prefix = elem_prefix.to_string();
        let elem_local = elem_local.to_string();

        let ns_mark = self.ns_undo.len();
        let mut raw_attrs: Vec<RawAttr> = Vec::new();
        let mut seen_raw_names: HashSet<String> = HashSet::new();

        let mut had_ws = self.skip_ws();
        let self_closing = loop {
            cancel::poll();
            if self.peek_byte() == Some(b'>') {
                self.advance(1);
                break false;
            }
            if self.starts_with("/>") {
                self.advance(2);
                break true;
            }
            if !had_ws {
                return self.err(
                    self.doc_offset(),
                    format!("expected whitespace, '>' or '/>' in <{qname}>"),
                );
            }
            let attr_at = self.doc_offset();
            let Some(aqname) = self.read_name() else {
                return self.err(
                    attr_at,
                    format!("expected attribute name or '>' in <{qname}>"),
                );
            };
            if !seen_raw_names.insert(aqname.clone()) {
                return self.err(attr_at, format!("duplicate attribute {aqname:?}"));
            }
            self.skip_ws();
            if self.peek_byte() != Some(b'=') {
                return self.err(
                    self.doc_offset(),
                    format!("expected '=' after attribute {aqname:?}"),
                );
            }
            self.advance(1);
            self.skip_ws();
            let val = self.parse_attr_value()?;
            let list = self.attribute_lists.get(&qname);
            let tokenized = list.is_some_and(|l| l.tokenized.get(&aqname) == Some(&true));
            self.add_attribute(aqname, normalized(val, tokenized), attr_at, &mut raw_attrs)?;
            had_ws = self.skip_ws();
        };
        if let Some(list) = self.attribute_lists.get(&qname) {
            let absent = |(name, _): &&(String, String)| !seen_raw_names.contains(name);
            let defaults: Vec<(String, String)> =
                list.defaults.iter().filter(absent).cloned().collect();
            for (name, value) in defaults {
                // As with entities, a short document could otherwise stand for a very long one.
                let size = name.len() + value.len();
                if size > self.remaining_expansion {
                    return self.err(tag_at, "attribute default expansion limit exceeded");
                }
                self.remaining_expansion -= size;
                self.add_attribute(name, value, tag_at, &mut raw_attrs)?;
            }
        }

        let elem_ns = self.lookup_ns(&elem_prefix).ok_or_else(|| {
            syntax_error(
                self.root_text,
                tag_at + 1,
                format!("unbound namespace prefix {elem_prefix:?} on <{qname}>"),
            )
        })?;
        let elem_ns = elem_ns.to_string();

        let mut attrs = Vec::with_capacity(raw_attrs.len());
        let mut seen_expanded: HashSet<(String, String)> = HashSet::new();
        for (aqname, aprefix, alocal, value, offset) in raw_attrs {
            let ns = if aprefix.is_empty() {
                String::new()
            } else {
                self.lookup_ns(&aprefix)
                    .ok_or_else(|| {
                        syntax_error(
                            self.root_text,
                            offset,
                            format!("unbound namespace prefix {aprefix:?} on attribute {aqname:?}"),
                        )
                    })?
                    .to_string()
            };
            if !ns.is_empty() && !seen_expanded.insert((ns.clone(), alocal.clone())) {
                return self.err(
                    offset,
                    format!("duplicate expanded attribute name {{{ns}}}{alocal}"),
                );
            }
            attrs.push(XmlAttr {
                prefix: aprefix,
                local: alocal,
                namespace: ns,
                value,
                offset,
            });
        }

        self.elements.push(ElementScope {
            qname,
            ns_mark,
            open_offset: tag_at,
        });
        if self_closing {
            self.pending_end = Some(tag_at);
        }
        Ok(XmlEvent::Start(XmlStart {
            local: elem_local,
            namespace: elem_ns,
            attrs,
            offset: tag_at,
        }))
    }

    /// Binds the prefix that an attribute declares, or adds the attribute to `attrs`.
    fn add_attribute(
        &mut self,
        aqname: String,
        val: String,
        offset: usize,
        attrs: &mut Vec<RawAttr>,
    ) -> Result<()> {
        let Some((aprefix, alocal)) = split_qname(&aqname) else {
            return self.err(
                offset,
                format!("attribute name {aqname:?} is not a valid XML QName"),
            );
        };
        let (aprefix, alocal) = (aprefix.to_string(), alocal.to_string());
        if aprefix.is_empty() && alocal == "xmlns" {
            if val == XML_NS || val == XMLNS_NS {
                return self.err(
                    offset,
                    format!("namespace {val:?} cannot be bound as the default namespace"),
                );
            }
            self.bind(String::new(), val);
        } else if aprefix == "xmlns" {
            if alocal == "xmlns" {
                return self.err(offset, "prefix 'xmlns' cannot be declared");
            }
            if val.is_empty() {
                return self.err(
                    offset,
                    format!("prefix {alocal:?} cannot be bound to the empty namespace"),
                );
            }
            if val == XMLNS_NS {
                return self.err(
                    offset,
                    format!("namespace {XMLNS_NS:?} cannot be bound to a prefix"),
                );
            }
            if (alocal == "xml") != (val == XML_NS) {
                return self.err(
                    offset,
                    "prefix 'xml' must be bound only to 'http://www.w3.org/XML/1998/namespace'",
                );
            }
            self.bind(alocal, val);
        } else {
            attrs.push((aqname, aprefix, alocal, val, offset));
        }
        Ok(())
    }

    fn bind(&mut self, prefix: String, namespace: String) {
        if let Some(declared) = &mut self.declared {
            declared.note(&prefix, &namespace);
        }
        let prev = self.ns_map.insert(prefix.clone(), namespace);
        self.ns_undo.push((prefix, prev));
    }

    fn parse_end_tag(&mut self) -> Result<XmlEvent> {
        let end_at = self.doc_offset();
        if let Some(min_depth) = self.frames.last().and_then(|f| f.entity_base_depth)
            && self.elements.len() <= min_depth
        {
            return self.err(
                end_at,
                "closing tag inside entity closes an element opened outside the entity",
            );
        }
        self.advance(2); // "</"
        let Some(qname) = self.read_name() else {
            return self.err(end_at + 2, "expected element name in closing tag");
        };
        self.skip_ws();
        if self.peek_byte() != Some(b'>') {
            return self.err(
                self.doc_offset(),
                format!("expected '>' in closing tag </{qname}>"),
            );
        }
        self.advance(1);
        let expected = self.elements.last().map(|e| e.qname.as_str()).unwrap_or("");
        if qname != expected {
            return self.err(
                end_at,
                format!("mismatched closing tag </{qname}> (expected </{expected}>)"),
            );
        }
        self.pop_element_scope();
        Ok(XmlEvent::End { offset: end_at })
    }

    fn pop_element_scope(&mut self) {
        let scope = self.elements.pop().expect("open element");
        while self.ns_undo.len() > scope.ns_mark {
            let (prefix, prev) = self.ns_undo.pop().expect("undo entry");
            match prev {
                Some(uri) => {
                    self.ns_map.insert(prefix, uri);
                }
                None => {
                    self.ns_map.remove(&prefix);
                }
            }
        }
        if self.elements.is_empty() {
            self.finished_root = true;
        }
    }

    fn lookup_ns(&self, prefix: &str) -> Option<&str> {
        if let Some(uri) = self.ns_map.get(prefix) {
            Some(uri.as_str())
        } else {
            prefix.is_empty().then_some("")
        }
    }

    fn parse_attr_value(&mut self) -> Result<String> {
        let at = self.doc_offset();
        let Some(quote) = self.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return self.err(at, "expected quoted attribute value");
        };
        self.advance(1);
        let mut rem = self.remaining_expansion;
        let s = self.cur_slice();
        let mut out = String::new();
        let mut chars = s.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if i & 1023 == 0 {
                cancel::poll();
            }
            if !is_xml_char(c) {
                return self.err(
                    at + 1 + i,
                    format!("character U+{:04X} is not allowed in XML", c as u32),
                );
            }
            if c == char::from(quote) {
                self.advance(i + 1);
                self.remaining_expansion = rem;
                return Ok(out);
            }
            if c == '<' {
                return self.err(at + 1 + i, "'<' is not allowed in an XML attribute value");
            }
            if c == '&' {
                let Some(body) = read_reference(s, i, &mut chars) else {
                    return self.err(
                        at + 1 + i,
                        "unterminated entity or character reference in attribute value",
                    );
                };
                if let Some(error) = self.broken_entities.get(body) {
                    return Err(error.clone());
                }
                expand_attr_ref(
                    self.root_text,
                    &self.entities,
                    &self.external_entities,
                    &mut rem,
                    body,
                    at + 1 + i,
                    &mut out,
                )?;
            } else {
                let c = self.line_end(c, &mut chars);
                let is_space = matches!(c, '\t' | '\n' | '\r');
                out.push(if is_space { ' ' } else { c });
            }
        }
        self.err(at, "unterminated XML attribute value")
    }

    /// Reads the content of the currently open `rdf:parseType="Literal"` element (up to and
    /// consuming its closing tag) and serializes it with Exclusive XML Canonicalization
    /// (`http://www.w3.org/2001/10/xml-exc-c14n#` with comments).
    pub(crate) fn read_canonical_xml_literal(&mut self) -> Result<String> {
        if let Some(_offset) = self.pending_end.take() {
            self.pop_element_scope();
            return Ok(String::new());
        }
        let outer_depth = self.elements.len();
        debug_assert!(outer_depth >= 1);
        let mut out = String::new();
        let mut rendered_map: HashMap<String, String> =
            HashMap::from([(String::new(), String::new())]);
        let mut rendered_undo: Vec<(String, Option<String>)> = Vec::new();
        let mut rendered_marks: Vec<usize> = Vec::new();

        loop {
            cancel::poll();
            if let Some(_offset) = self.pending_end.take() {
                let qname = self.elements.last().expect("element").qname.clone();
                out.push_str("</");
                out.push_str(&qname);
                out.push('>');
                self.pop_element_scope();
                let mark = rendered_marks.pop().expect("rendered mark");
                while rendered_undo.len() > mark {
                    let (k, prev) = rendered_undo.pop().expect("undo");
                    match prev {
                        Some(v) => {
                            rendered_map.insert(k, v);
                        }
                        None => {
                            rendered_map.remove(&k);
                        }
                    }
                }
                continue;
            }
            self.pop_exhausted_frames()?;
            if self.cur_slice().is_empty() {
                let open = self.elements.last().map_or(0, |e| e.open_offset);
                return self.err(
                    open,
                    "unexpected end of input inside rdf:parseType=\"Literal\"",
                );
            }
            if self.peek_byte() == Some(b'<') {
                if self.starts_with("<!--") {
                    let comment = self.skip_comment()?;
                    out.push_str("<!--");
                    out.push_str(&comment);
                    out.push_str("-->");
                    continue;
                }
                if self.starts_with("<?") {
                    let (target, data) = self.parse_pi()?;
                    out.push_str("<?");
                    out.push_str(&target);
                    if !data.is_empty() {
                        out.push(' ');
                        out.push_str(&data);
                    }
                    out.push_str("?>");
                    continue;
                }
                if self.starts_with("<![CDATA[") {
                    let cdata = self.read_cdata()?;
                    write_c14n_text(&mut out, &cdata);
                    continue;
                }
                if self.starts_with("</") {
                    let qname = self
                        .elements
                        .last()
                        .map(|e| e.qname.clone())
                        .unwrap_or_default();
                    let _ = self.parse_end_tag()?;
                    if self.elements.len() < outer_depth {
                        return Ok(out);
                    }
                    out.push_str("</");
                    out.push_str(&qname);
                    out.push('>');
                    let mark = rendered_marks.pop().expect("rendered mark");
                    while rendered_undo.len() > mark {
                        let (k, prev) = rendered_undo.pop().expect("undo");
                        match prev {
                            Some(v) => {
                                rendered_map.insert(k, v);
                            }
                            None => {
                                rendered_map.remove(&k);
                            }
                        }
                    }
                    continue;
                }
                if self.starts_with("<!") {
                    return self.err(
                        self.doc_offset(),
                        "unexpected '<!' declaration inside rdf:parseType=\"Literal\"",
                    );
                }
                let XmlEvent::Start(start) = self.parse_start_tag()? else {
                    unreachable!()
                };
                let qname = self.elements.last().expect("pushed").qname.clone();
                let elem_prefix = qname.split_once(':').map_or("", |(p, _)| p);

                rendered_marks.push(rendered_undo.len());
                let mut to_declare: BTreeMap<&str, &str> = BTreeMap::new();

                // Element's own prefix (including `""` for default namespace) is visibly utilized,
                // except `xml` which is never declared in Exc-C14N.
                if elem_prefix != "xml" {
                    let want = start.namespace.as_str();
                    if rendered_map.get(elem_prefix).map(String::as_str) != Some(want) {
                        to_declare.insert(elem_prefix, want);
                    }
                }
                // Non-empty attribute prefixes (except `xml`) are visibly utilized.
                for a in &start.attrs {
                    if !a.prefix.is_empty() && a.prefix != "xml" {
                        let want = a.namespace.as_str();
                        if rendered_map.get(a.prefix.as_str()).map(String::as_str) != Some(want) {
                            to_declare.insert(&a.prefix, want);
                        }
                    }
                }

                out.push('<');
                out.push_str(&qname);
                for (pfx, uri) in &to_declare {
                    if pfx.is_empty() {
                        out.push_str(" xmlns=\"");
                    } else {
                        out.push_str(" xmlns:");
                        out.push_str(pfx);
                        out.push_str("=\"");
                    }
                    write_c14n_attr(&mut out, uri);
                    out.push('"');
                    let prev = rendered_map.insert((*pfx).to_string(), (*uri).to_string());
                    rendered_undo.push(((*pfx).to_string(), prev));
                }

                // Canonical XML sorts attributes by (namespace URI, local name).
                let mut sorted_attrs: Vec<&XmlAttr> = start.attrs.iter().collect();
                sorted_attrs.sort_by(|a, b| {
                    a.namespace
                        .cmp(&b.namespace)
                        .then_with(|| a.local.cmp(&b.local))
                });
                for a in sorted_attrs {
                    out.push(' ');
                    if !a.prefix.is_empty() {
                        out.push_str(&a.prefix);
                        out.push(':');
                    }
                    out.push_str(&a.local);
                    out.push_str("=\"");
                    write_c14n_attr(&mut out, &a.value);
                    out.push('"');
                }
                out.push('>');
                continue;
            }

            if self.peek_byte() == Some(b'&') {
                if let Some(ch) = self.try_read_predefined_or_char_ref()? {
                    let mut buf = [0u8; 4];
                    write_c14n_text(&mut out, ch.encode_utf8(&mut buf));
                    continue;
                }
                self.push_general_entity_frame()?;
                continue;
            }

            let mut chunk = String::new();
            self.read_plain_text_chunk(&mut chunk)?;
            write_c14n_text(&mut out, &chunk);
        }
    }
}

/// What stands between the `&` at byte `at` of `s`, which has just been read from `chars`, and the next `;`. Both are
/// consumed.
fn read_reference<'s>(
    s: &'s str,
    at: usize,
    chars: &mut Peekable<CharIndices<'_>>,
) -> Option<&'s str> {
    let start = at + 1;
    let end = start + s[start..].find(';')?;
    while chars.next_if(|&(i, _)| i <= end).is_some() {}
    Some(&s[start..end])
}

fn expand_attr_ref(
    root_text: &str,
    entities: &HashMap<String, String>,
    external_entities: &HashSet<String>,
    remaining_expansion: &mut usize,
    body: &str,
    at: usize,
    out: &mut String,
) -> Result<()> {
    if let Some(num) = body.strip_prefix('#') {
        let c = parse_char_ref(num).map_err(|msg| syntax_error(root_text, at, msg))?;
        out.push(c);
        return Ok(());
    }
    if let Some(pre) = predefined_entity(body) {
        out.push_str(pre);
        return Ok(());
    }
    if !is_ncname(body) {
        return Err(syntax_error(
            root_text,
            at,
            format!("invalid entity reference '&{body};'"),
        ));
    }
    if external_entities.contains(body) {
        return Err(syntax_error(
            root_text,
            at,
            format!(
                "external entity '&{body};' is not supported (external resources are never loaded)"
            ),
        ));
    }
    let Some(val) = entities.get(body) else {
        return Err(syntax_error(
            root_text,
            at,
            format!("undeclared entity '&{body};'"),
        ));
    };
    if val.len() > *remaining_expansion {
        return Err(syntax_error(
            root_text,
            at,
            "entity expansion limit exceeded",
        ));
    }
    *remaining_expansion -= val.len();
    let mut i = 0;
    let bytes = val.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            return Err(syntax_error(
                root_text,
                at,
                format!(
                    "entity '&{body};' contains '<', which is not allowed in an attribute value"
                ),
            ));
        }
        if bytes[i] == b'&' {
            let semi = val[i + 1..]
                .find(';')
                .expect("validated during entity resolution");
            let sub = &val[i + 1..i + 1 + semi];
            if let Some(num) = sub.strip_prefix('#') {
                let c = parse_char_ref(num).expect("validated during entity resolution");
                out.push(c);
            } else {
                let pre = predefined_entity(sub).expect("only predefined entities remain");
                out.push_str(pre);
            }
            i += semi + 2;
        } else {
            let c = val[i..].chars().next().expect("char");
            i += c.len_utf8();
            let is_space = matches!(c, '\t' | '\n' | '\r');
            out.push(if is_space { ' ' } else { c });
        }
    }
    Ok(())
}

/// Checks whether `fragment` is well-formed XML content whose Exclusive XML Canonicalization
/// (with no outer default namespace) equals `fragment` itself, and which can be read inside `depth` open elements.
pub(crate) fn is_canonical_xml_literal(fragment: &str, depth: usize) -> bool {
    if fragment.is_empty() || fragment.contains("<!DOCTYPE") || fragment.contains("<![CDATA[") {
        return false;
    }
    let wrapped =
        format!("<w xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">{fragment}</w>");
    let Ok(mut p) = XmlParser::new(&wrapped) else {
        return false;
    };
    let Ok(XmlEvent::Start(_)) = p.next_event() else {
        return false;
    };
    // `<w>` stands for all of them.
    p.max_depth = (MAX_XML_DEPTH + 1).saturating_sub(depth);
    let Ok(canon) = p.read_canonical_xml_literal() else {
        return false;
    };
    canon == fragment && matches!(p.next_event(), Ok(XmlEvent::Eof))
}

pub(crate) fn write_c14n_text(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
}

pub(crate) fn write_c14n_attr(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
}

fn parse_char_ref(num: &str) -> std::result::Result<char, String> {
    let code = if let Some(hex) = num.strip_prefix('x') {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid hexadecimal character reference '&#{num};'"
            ));
        }
        u32::from_str_radix(hex, 16)
            .map_err(|_| format!("character reference '&#{num};' is out of range"))?
    } else {
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid decimal character reference '&#{num};'"));
        }
        num.parse::<u32>()
            .map_err(|_| format!("character reference '&#{num};' is out of range"))?
    };
    let Some(c) = char::from_u32(code).filter(|&c| is_xml_char(c)) else {
        return Err(format!(
            "character reference '&#{num};' (U+{code:04X}) is not a valid XML 1.0 character"
        ));
    };
    Ok(c)
}

fn check_encoding_name(enc: &str) -> std::result::Result<(), String> {
    let mut bytes = enc.bytes();
    let ok = bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(format!("invalid encoding name {enc:?} in XML declaration"))
    }
}

fn is_pubid_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b' ' | b'\r'
                | b'\n'
                | b'-'
                | b'\''
                | b'('
                | b')'
                | b'+'
                | b','
                | b'.'
                | b'/'
                | b':'
                | b'='
                | b'?'
                | b';'
                | b'!'
                | b'*'
                | b'#'
                | b'@'
                | b'$'
                | b'_'
                | b'%'
        )
}
