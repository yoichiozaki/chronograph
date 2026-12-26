//! The W3C SPARQL 1.1 and SPARQL 1.2 test suites (the vendored subsets in `tests/data/w3c-sparql`):
//! syntax tests for queries and updates, query evaluation tests (results in the XML, JSON and TSV
//! results formats, graphs in Turtle), update evaluation tests and tests of the CSV results format.
//!
//! Every test listed in a manifest runs, and the run fails if one fails or if the numbers of
//! tests of each kind change. The result of every query evaluation test is also written in the
//! XML, JSON and TSV formats and read back.
//!
//! One test of SPARQL 1.2 expects something else than SPARQL 1.1 defines, see `not_as_in_1_1`.
//!
//! The harness reads manifests and data with Chronograph's own RDF parsers (verified by the
//! W3C RDF suites), and the results formats with small readers below. Results of `SELECT` must
//! have the variables that the expected document declares, whatever the solutions bind;
//! solutions are compared as multisets, up to a renaming of blank nodes; graphs by RDFC-1.0
//! isomorphism.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chronograph_core::rdf::{
    self, BaseDirection, BlankNode, CanonicalOptions, Dataset, Format, Iri, Literal, Quad, Term,
    Triple, xsd,
};
use chronograph_core::sparql::{Query, QueryOptions, QueryResult, Update, UpdateOptions};
use chronograph_core::{Graph, Snapshot};

const BASE: &str = "http://www.w3.org/2009/sparql/docs/tests/data-sparql11/";
const BASE_12: &str = "https://w3c.github.io/rdf-tests/sparql/sparql12/";
const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const QT: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-query#";
const UT: &str = "http://www.w3.org/2009/sparql/tests/test-update#";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

const SUITES: &[&str] = &[
    "aggregates",
    "bind",
    "bindings",
    "cast",
    "construct",
    "csv-tsv-res",
    "exists",
    "functions",
    "grouping",
    "json-res",
    "negation",
    "project-expression",
    "property-path",
    "subquery",
    "syntax-fed",
    "syntax-query",
    "syntax-update-1",
    "syntax-update-2",
    "add",
    "basic-update",
    "clear",
    "copy",
    "delete",
    "delete-data",
    "delete-insert",
    "delete-where",
    "drop",
    "move",
    "update-silent",
];

const SUITES_12: &[&str] = &[
    "codepoint-escapes",
    "eval-triple-terms",
    "expression",
    "grouping",
    "lang-basedir",
    "rdf11",
    "syntax",
    "syntax-triple-terms-negative",
    "syntax-triple-terms-positive",
    "version",
];

fn path_of(iri: &str) -> PathBuf {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/w3c-sparql");
    [(BASE, "sparql11"), (BASE_12, "sparql12")]
        .into_iter()
        .find_map(|(base, dir)| Some(data.join(dir).join(iri.strip_prefix(base)?)))
        .unwrap_or_else(|| panic!("{iri} is not in the test suite"))
}

fn read(iri: &str) -> String {
    let p = path_of(iri);
    let bytes = std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    String::from_utf8(bytes).expect("UTF-8 test file")
}

// ----- the manifest graph -----

struct Manifest {
    by_subject: HashMap<Term, Vec<(String, Term)>>,
}

impl Manifest {
    fn load(base: &str, dir: &str) -> (Manifest, String) {
        let iri = format!("{base}{dir}/manifest.ttl");
        let ds = rdf::parse_dataset(&read(&iri), Format::Turtle, Some(&iri)).expect("manifest");
        let mut by_subject: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
        for q in ds.quads() {
            by_subject
                .entry(q.subject().clone())
                .or_default()
                .push((q.predicate().as_str().to_string(), q.object().clone()));
        }
        (Manifest { by_subject }, iri)
    }

    fn objects(&self, s: &Term, p: &str) -> Vec<Term> {
        self.by_subject
            .get(s)
            .map(|v| {
                v.iter()
                    .filter(|(x, _)| x == p)
                    .map(|(_, o)| o.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn object(&self, s: &Term, p: &str) -> Option<Term> {
        self.objects(s, p).into_iter().next()
    }

    fn list(&self, head: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut node = head.clone();
        while let Some(first) = self.object(&node, RDF_FIRST) {
            out.push(first);
            match self.object(&node, RDF_REST) {
                Some(rest) => node = rest,
                None => break,
            }
        }
        out
    }
}

fn iri_of(t: &Term) -> &str {
    t.as_iri().unwrap_or_else(|| panic!("not an IRI: {t}"))
}

// ----- XML and JSON readers for the results formats -----

#[derive(Debug, Clone)]
struct Element {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
}

#[derive(Debug, Clone)]
enum XmlNode {
    Element(Element),
    Text(String),
}

impl Element {
    fn local(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or(&self.name)
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|c| match c {
            XmlNode::Element(e) => Some(e),
            XmlNode::Text(_) => None,
        })
    }

    fn text(&self) -> String {
        self.children
            .iter()
            .map(|c| match c {
                XmlNode::Text(t) => t.clone(),
                XmlNode::Element(e) => e.text(),
            })
            .collect()
    }
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let end = rest[i..].find(';').expect("entity end") + i;
        let entity = &rest[i + 1..end];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            e if e.starts_with("#x") => {
                out.push(char::from_u32(u32::from_str_radix(&e[2..], 16).unwrap()).unwrap())
            }
            e if e.starts_with('#') => out.push(char::from_u32(e[1..].parse().unwrap()).unwrap()),
            other => panic!("unknown entity &{other};"),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_xml(text: &str) -> Element {
    let mut stack: Vec<Element> = vec![Element {
        name: "#document".into(),
        attrs: vec![],
        children: vec![],
    }];
    let mut rest = text.trim_start_matches('\u{FEFF}');
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<?") {
            rest = &after[after.find("?>").unwrap() + 2..];
        } else if let Some(after) = rest.strip_prefix("<!--") {
            rest = &after[after.find("-->").unwrap() + 3..];
        } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after.find("]]>").unwrap();
            stack
                .last_mut()
                .unwrap()
                .children
                .push(XmlNode::Text(after[..end].to_string()));
            rest = &after[end + 3..];
        } else if let Some(after) = rest.strip_prefix("<!") {
            rest = &after[after.find('>').unwrap() + 1..];
        } else if let Some(after) = rest.strip_prefix("</") {
            let end = after.find('>').unwrap();
            let e = stack.pop().unwrap();
            assert_eq!(e.name, after[..end].trim(), "mismatched XML end tag");
            stack.last_mut().unwrap().children.push(XmlNode::Element(e));
            rest = &after[end + 1..];
        } else if let Some(after) = rest.strip_prefix('<') {
            // A start tag: name, attributes, maybe self-closing.
            let mut i = 0;
            let b = after.as_bytes();
            while !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>') {
                i += 1;
            }
            let name = after[..i].to_string();
            let mut attrs = Vec::new();
            let mut j = i;
            loop {
                while matches!(b[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                if b[j] == b'/' || b[j] == b'>' {
                    break;
                }
                let eq = j + after[j..].find('=').unwrap();
                let key = after[j..eq].trim().to_string();
                let mut k = eq + 1;
                while matches!(b[k], b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                }
                let quote = b[k] as char;
                let close = k + 1 + after[k + 1..].find(quote).unwrap();
                attrs.push((key, xml_unescape(&after[k + 1..close])));
                j = close + 1;
            }
            let e = Element {
                name,
                attrs,
                children: vec![],
            };
            if b[j] == b'/' {
                stack.last_mut().unwrap().children.push(XmlNode::Element(e));
                rest = &after[j + 2..];
            } else {
                stack.push(e);
                rest = &after[j + 1..];
            }
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let t = xml_unescape(&rest[..end]);
            stack.last_mut().unwrap().children.push(XmlNode::Text(t));
            rest = &rest[end..];
        }
    }
    assert_eq!(stack.len(), 1, "unclosed XML elements");
    let doc = stack.pop().unwrap();
    doc.elements().next().cloned().expect("a root element")
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num,
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            other => panic!("not a JSON string: {other:?}"),
        }
    }
}

fn parse_json(text: &str) -> Json {
    fn ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }
    fn value(s: &str, i: &mut usize) -> Json {
        let b = s.as_bytes();
        ws(b, i);
        match b[*i] {
            b'{' => {
                *i += 1;
                let mut entries = Vec::new();
                ws(b, i);
                if b[*i] == b'}' {
                    *i += 1;
                    return Json::Obj(entries);
                }
                loop {
                    ws(b, i);
                    let Json::Str(k) = value(s, i) else {
                        panic!("key")
                    };
                    ws(b, i);
                    assert_eq!(b[*i], b':');
                    *i += 1;
                    let v = value(s, i);
                    entries.push((k, v));
                    ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b'}');
                        *i += 1;
                        return Json::Obj(entries);
                    }
                }
            }
            b'[' => {
                *i += 1;
                let mut items = Vec::new();
                ws(b, i);
                if b[*i] == b']' {
                    *i += 1;
                    return Json::Arr(items);
                }
                loop {
                    items.push(value(s, i));
                    ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b']');
                        *i += 1;
                        return Json::Arr(items);
                    }
                }
            }
            b'"' => {
                *i += 1;
                let mut out = String::new();
                loop {
                    let c = s[*i..].chars().next().unwrap();
                    *i += c.len_utf8();
                    match c {
                        '"' => return Json::Str(out),
                        '\\' => {
                            let e = b[*i];
                            *i += 1;
                            match e {
                                b'n' => out.push('\n'),
                                b't' => out.push('\t'),
                                b'r' => out.push('\r'),
                                b'b' => out.push('\u{8}'),
                                b'f' => out.push('\u{C}'),
                                b'u' => {
                                    let mut code = u32::from_str_radix(&s[*i..*i + 4], 16).unwrap();
                                    *i += 4;
                                    if (0xD800..0xDC00).contains(&code) {
                                        let low =
                                            u32::from_str_radix(&s[*i + 2..*i + 6], 16).unwrap();
                                        *i += 6;
                                        code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                    }
                                    out.push(char::from_u32(code).unwrap());
                                }
                                other => out.push(other as char),
                            }
                        }
                        c => out.push(c),
                    }
                }
            }
            b't' => {
                *i += 4;
                Json::Bool(true)
            }
            b'f' => {
                *i += 5;
                Json::Bool(false)
            }
            b'n' => {
                *i += 4;
                Json::Null
            }
            _ => {
                let start = *i;
                while *i < b.len()
                    && matches!(b[*i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                {
                    *i += 1;
                }
                let _ = &s[start..*i];
                Json::Num
            }
        }
    }
    let mut i = 0;
    value(text.trim_start_matches('\u{FEFF}'), &mut i)
}

// ----- expected results -----

type Row = BTreeMap<String, Term>;

/// The variables of a result set, in the order of its header, and its solutions.
#[derive(Debug, Clone, PartialEq)]
struct Table {
    variables: Vec<String>,
    rows: Vec<Row>,
}

#[derive(Debug)]
enum Expected {
    Solutions(Table),
    Boolean(bool),
    Graph(Dataset),
}

fn literal(lex: &str, datatype: Option<&str>, lang: Option<&str>, dir: Option<&str>) -> Term {
    Term::Literal(match (lang, datatype) {
        (Some(l), _) => match dir {
            None => Literal::lang(lex, l).unwrap(),
            Some(d) => Literal::dir_lang(lex, l, BaseDirection::parse(d).unwrap()).unwrap(),
        },
        (None, Some(dt)) if dt != xsd::STRING => Literal::typed(lex, dt).unwrap(),
        _ => Literal::string(lex),
    })
}

fn triple(s: Term, p: Term, o: Term) -> Term {
    let Term::Iri(p) = p else {
        panic!("the predicate {p} is not an IRI")
    };
    Term::from(Triple::new(s, p, o).unwrap())
}

fn srx_term(v: &Element) -> Term {
    match v.local() {
        "uri" => Term::iri(&v.text()).unwrap(),
        "bnode" => Term::blank(v.text().trim()).unwrap(),
        "literal" => literal(
            &v.text(),
            v.attr("datatype"),
            v.attr("xml:lang"),
            v.attr("its:dir"),
        ),
        "triple" => {
            let part = |name: &str| {
                let part = v.elements().find(|e| e.local() == name).expect(name);
                srx_term(part.elements().next().expect("a value"))
            };
            triple(part("subject"), part("predicate"), part("object"))
        }
        other => panic!("unknown SRX value {other}"),
    }
}

fn srx(text: &str) -> Expected {
    let root = parse_xml(text);
    if let Some(b) = root.elements().find(|e| e.local() == "boolean") {
        return Expected::Boolean(b.text().trim() == "true");
    }
    let head = root.elements().find(|e| e.local() == "head").expect("head");
    let variables = head
        .elements()
        .filter(|e| e.local() == "variable")
        .map(|e| e.attr("name").expect("a variable name").to_string())
        .collect();
    let results = root
        .elements()
        .find(|e| e.local() == "results")
        .expect("results");
    let mut rows = Vec::new();
    for r in results.elements().filter(|e| e.local() == "result") {
        let mut row = Row::new();
        for b in r.elements().filter(|e| e.local() == "binding") {
            let name = b.attr("name").unwrap().to_string();
            row.insert(name, srx_term(b.elements().next().expect("a value")));
        }
        rows.push(row);
    }
    Expected::Solutions(Table { variables, rows })
}

fn srj_term(v: &Json) -> Term {
    let kind = v.get("type").unwrap().str();
    let value = v.get("value").unwrap();
    if kind == "triple" {
        let part = |name: &str| srj_term(value.get(name).expect(name));
        return triple(part("subject"), part("predicate"), part("object"));
    }
    let value = value.str();
    match kind {
        "uri" => Term::iri(value).unwrap(),
        "bnode" => Term::blank(value).unwrap(),
        "literal" | "typed-literal" => literal(
            value,
            v.get("datatype").map(Json::str),
            v.get("xml:lang").map(Json::str),
            v.get("its:dir").map(Json::str),
        ),
        other => panic!("unknown SRJ type {other}"),
    }
}

fn srj(text: &str) -> Expected {
    let j = parse_json(text);
    if let Some(Json::Bool(b)) = j.get("boolean") {
        return Expected::Boolean(*b);
    }
    let Some(Json::Arr(vars)) = j.get("head").and_then(|h| h.get("vars")) else {
        panic!("no variables")
    };
    let Some(Json::Arr(bindings)) = j.get("results").and_then(|r| r.get("bindings")) else {
        panic!("no bindings")
    };
    let variables = vars.iter().map(|v| v.str().to_string()).collect();
    let rows = bindings
        .iter()
        .map(|b| match b {
            Json::Obj(entries) => entries
                .iter()
                .map(|(k, v)| (k.clone(), srj_term(v)))
                .collect(),
            _ => panic!("a binding is an object"),
        })
        .collect();
    Expected::Solutions(Table { variables, rows })
}

/// A term in the TSV results format (Turtle syntax), read through the Turtle parser.
fn tsv_term(cell: &str) -> Term {
    let doc = format!("<http://s> <http://p> {cell} .");
    let mut out = None;
    rdf::parse_quads(&doc, Format::Turtle, None, |q| {
        out = Some(q.object().clone());
        Ok(())
    })
    .unwrap_or_else(|e| panic!("TSV cell {cell:?}: {e}"));
    out.unwrap()
}

fn tsv(text: &str) -> Expected {
    let mut lines = text.lines();
    // A result set without variables has an empty header line.
    let variables: Vec<String> = lines
        .next()
        .unwrap()
        .split('\t')
        .filter(|v| !v.is_empty())
        .map(|v| v.trim_start_matches(['?', '$']).to_string())
        .collect();
    let mut rows = Vec::new();
    for line in lines {
        let mut row = Row::new();
        for (v, cell) in variables.iter().zip(line.split('\t')) {
            if !cell.is_empty() {
                row.insert(v.clone(), tsv_term(cell));
            }
        }
        rows.push(row);
    }
    Expected::Solutions(Table { variables, rows })
}

/// The lines of a CSV document (RFC 4180, with LF or CRLF).
fn csv(text: &str) -> Vec<Vec<String>> {
    let mut lines = vec![vec![String::new()]];
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        let line = lines.last_mut().unwrap();
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                line.last_mut().unwrap().push('"');
            }
            '"' => quoted = !quoted,
            c if quoted => line.last_mut().unwrap().push(c),
            ',' => line.push(String::new()),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => lines.push(vec![String::new()]),
            c => line.last_mut().unwrap().push(c),
        }
    }
    assert_eq!(
        lines.pop(),
        Some(vec![String::new()]),
        "no line break at the end"
    );
    lines
}

/// Whether two CSV documents are equal up to a renaming of blank nodes.
fn same_csv(a: &str, b: &str) -> bool {
    let (a, b) = (csv(a), csv(b));
    let (mut map, mut rev) = (HashMap::new(), HashMap::new());
    a.len() == b.len()
        && a.iter().zip(&b).all(|(x, y)| {
            x.len() == y.len()
                && x.iter().zip(y).all(|(x, y)| {
                    if x.starts_with("_:") && y.starts_with("_:") {
                        map.entry(x.clone()).or_insert_with(|| y.clone()) == y
                            && rev.entry(y.clone()).or_insert_with(|| x.clone()) == x
                    } else {
                        x == y
                    }
                })
        })
}

/// Writes a result in every format that can hold it and reads it back.
fn formats_round_trip(result: &QueryResult) -> Result<(), String> {
    let text = |r: chronograph_core::Result<String>| r.map_err(|e| format!("not written: {e}"));
    let xml = srx(&text(result.to_xml())?);
    let json = srj(&text(result.to_json())?);
    if let Some(b) = result.boolean() {
        let same = |e: &Expected| matches!(e, Expected::Boolean(x) if *x == b);
        return if same(&xml) && same(&json) {
            Ok(())
        } else {
            Err(format!("{b} came back as {xml:?} and {json:?}"))
        };
    }
    let table = table_of(result).expect("solutions");
    let tsv = tsv(&text(result.to_tsv())?);
    for (format, read) in [("XML", xml), ("JSON", json), ("TSV", tsv)] {
        match read {
            Expected::Solutions(got) if got == table => {}
            got => return Err(format!("{format}: wrote {table:?}\n read {got:?}")),
        }
    }
    let lines = csv(&text(result.to_csv())?);
    if lines.len() != table.rows.len() + 1 {
        return Err(format!(
            "CSV: {} lines for {} rows",
            lines.len(),
            table.rows.len()
        ));
    }
    if lines[0].join(",") != table.variables.join(",") {
        return Err(format!(
            "CSV: the header {:?} is not {:?}",
            lines[0], table.variables
        ));
    }
    Ok(())
}

fn expected(iri: &str) -> Expected {
    let text = read(iri);
    match Path::new(iri).extension().and_then(|e| e.to_str()) {
        Some("srx") => srx(&text),
        Some("srj") => srj(&text),
        Some("tsv") => tsv(&text),
        Some("ttl") => {
            let ds = rdf::parse_dataset(&text, Format::Turtle, Some(iri)).unwrap();
            result_set(&ds).unwrap_or(Expected::Graph(ds))
        }
        Some("nt") => Expected::Graph(rdf::parse_dataset(&text, Format::NTriples, None).unwrap()),
        other => panic!("unknown result format {other:?} of {iri}"),
    }
}

const RS: &str = "http://www.w3.org/2001/sw/DataAccess/tests/result-set#";

/// A result set written in RDF with the DAWG result-set vocabulary, if the graph holds one.
fn result_set(ds: &Dataset) -> Option<Expected> {
    let mut by_subject: HashMap<&Term, Vec<(&str, &Term)>> = HashMap::new();
    for q in ds.quads() {
        by_subject
            .entry(q.subject())
            .or_default()
            .push((q.predicate().as_str(), q.object()));
    }
    let rs_type = Term::iri(&format!("{RS}ResultSet")).unwrap();
    let set = ds
        .quads()
        .iter()
        .find(|q| q.predicate().as_str() == RDF_TYPE && *q.object() == rs_type)?
        .subject();
    let props = |s: &Term, p: &str| -> Vec<Term> {
        by_subject
            .get(s)
            .map(|v| {
                v.iter()
                    .filter(|(x, _)| *x == p)
                    .map(|(_, o)| (*o).clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(Term::Literal(b)) = props(set, &format!("{RS}boolean")).first() {
        return Some(Expected::Boolean(b.lexical() == "true"));
    }
    let variables = props(set, &format!("{RS}resultVariable"))
        .iter()
        .map(|v| match v {
            Term::Literal(l) => l.lexical().to_string(),
            other => panic!("rs:resultVariable {other}"),
        })
        .collect();
    let mut rows = Vec::new();
    for sol in props(set, &format!("{RS}solution")) {
        let mut row = Row::new();
        for b in props(&sol, &format!("{RS}binding")) {
            let var = props(&b, &format!("{RS}variable"));
            let Some(Term::Literal(name)) = var.first() else {
                panic!("rs:variable")
            };
            let value = props(&b, &format!("{RS}value"))
                .into_iter()
                .next()
                .expect("rs:value");
            row.insert(name.lexical().to_string(), value);
        }
        rows.push(row);
    }
    Some(Expected::Solutions(Table { variables, rows }))
}

// ----- data -----

/// The quads of an RDF/XML document in the striped subset the suite uses: `rdf:Description`
/// with `rdf:about` / `rdf:nodeID`, property elements with `rdf:resource`, `rdf:nodeID`,
/// `rdf:datatype`, `xml:lang` or text.
fn rdf_xml(text: &str, base: &str) -> Vec<Quad> {
    let root = parse_xml(text);
    let mut ns: HashMap<String, String> = HashMap::new();
    for (k, v) in &root.attrs {
        if let Some(p) = k.strip_prefix("xmlns:") {
            ns.insert(p.to_string(), v.clone());
        }
    }
    let expand = |name: &str| -> String {
        let (p, l) = name.split_once(':').expect("a qualified name");
        format!("{}{l}", ns[p])
    };
    let resolve = |r: &str| Term::iri(&rdf::iri::resolve(base, r).unwrap()).unwrap();
    let mut out = Vec::new();
    for d in root.elements() {
        assert_eq!(
            expand(&d.name),
            format!("{RDF_NS}Description"),
            "unsupported RDF/XML"
        );
        let subject = match (d.attr("rdf:about"), d.attr("rdf:nodeID")) {
            (Some(a), _) => resolve(a),
            (None, Some(n)) => Term::blank(n).unwrap(),
            _ => panic!("unsupported RDF/XML subject"),
        };
        for p in d.elements() {
            let predicate = Iri::new(&expand(&p.name)).unwrap();
            let object = if let Some(r) = p.attr("rdf:resource") {
                resolve(r)
            } else if let Some(n) = p.attr("rdf:nodeID") {
                Term::blank(n).unwrap()
            } else {
                literal(&p.text(), p.attr("rdf:datatype"), p.attr("xml:lang"), None)
            };
            out.push(Quad::new(subject.clone(), predicate, object, None).unwrap());
        }
    }
    out
}

fn relabel(t: &Term, prefix: &str) -> Term {
    match t {
        Term::BlankNode(b) => {
            Term::BlankNode(BlankNode::new(&format!("{prefix}{}", b.label())).unwrap())
        }
        Term::Triple(t) => triple(
            relabel(t.subject(), prefix),
            Term::Iri(t.predicate().clone()),
            relabel(t.object(), prefix),
        ),
        other => other.clone(),
    }
}

/// The quads of a data file, in `graph`, with blank node labels kept apart per file.
fn load(iri: &str, graph: Option<&Term>, file: usize) -> Vec<Quad> {
    let text = read(iri);
    let ext = Path::new(iri)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let quads: Vec<Quad> = match ext {
        "rdf" => rdf_xml(&text, iri),
        _ => {
            let format = match ext {
                "ttl" => Format::Turtle,
                "nt" => Format::NTriples,
                "nq" => Format::NQuads,
                "trig" => Format::TriG,
                other => panic!("unknown data format {other} of {iri}"),
            };
            rdf::parse_dataset(&text, format, Some(iri))
                .unwrap()
                .into_quads()
        }
    };
    let prefix = format!("f{file}x");
    quads
        .into_iter()
        .map(|q| {
            let g = match graph {
                Some(g) => Some(g.clone()),
                None => q.graph().map(|g| relabel(g, &prefix)),
            };
            Quad::new(
                relabel(q.subject(), &prefix),
                q.predicate().clone(),
                relabel(q.object(), &prefix),
                g,
            )
            .unwrap()
        })
        .collect()
}

fn snapshot_of(quads: Vec<Quad>) -> Snapshot {
    rdf::from_dataset(&Dataset::from_quads(quads), None, "test data").expect("test data")
}

// ----- comparison -----

fn table_of(result: &QueryResult) -> Option<Table> {
    let s = result.solutions()?;
    let rows = s
        .rows()
        .iter()
        .map(|r| {
            assert_eq!(
                r.len(),
                s.variables().len(),
                "a value or a gap per variable"
            );
            s.variables()
                .iter()
                .zip(r)
                .filter_map(|(v, t)| t.clone().map(|t| (v.clone(), t)))
                .collect()
        })
        .collect();
    Some(Table {
        variables: s.variables().to_vec(),
        rows,
    })
}

/// Whether the variables of a query have no order: "If SELECT * is used, the order of the names
/// is undefined" (SPARQL Query Results XML Format, 2.3.1); otherwise they are in the order of the
/// `SELECT` clause.
fn selects_all(query: &str) -> bool {
    let text = query.to_ascii_uppercase();
    let mut words = text.split_whitespace().skip_while(|w| *w != "SELECT");
    words
        .find(|w| !matches!(*w, "SELECT" | "DISTINCT" | "REDUCED"))
        .is_some_and(|w| w.starts_with('*'))
}

/// Why `actual` is not the result set `expected`: another header, other solutions or (with
/// `ordered`) another order of solutions.
fn compare_tables(actual: &Table, expected: &Table, ordered: bool) -> Result<(), String> {
    let unique: BTreeSet<&String> = actual.variables.iter().collect();
    if actual.variables != expected.variables || unique.len() != actual.variables.len() {
        return Err(format!(
            "expected the variables {:?}, got {:?}",
            expected.variables, actual.variables
        ));
    }
    let (got, rows) = (&actual.rows, &expected.rows);
    if !same_solutions(got, rows) {
        return Err(format!("expected {rows:?}\n got {got:?}"));
    }
    if ordered
        && !rows
            .iter()
            .zip(got)
            .all(|(e, a)| same_solutions(std::slice::from_ref(a), std::slice::from_ref(e)))
    {
        return Err(format!("order differs: expected {rows:?}\n got {got:?}"));
    }
    Ok(())
}

fn term_matches(
    a: &Term,
    b: &Term,
    map: &mut HashMap<String, String>,
    rev: &mut HashMap<String, String>,
) -> bool {
    match (a, b) {
        (Term::BlankNode(x), Term::BlankNode(y)) => {
            match (map.get(x.label()), rev.get(y.label())) {
                (Some(m), _) => m == y.label(),
                (None, Some(_)) => false,
                (None, None) => {
                    map.insert(x.label().to_string(), y.label().to_string());
                    rev.insert(y.label().to_string(), x.label().to_string());
                    true
                }
            }
        }
        (Term::Literal(x), Term::Literal(y)) => a == b || same_value(x, y),
        (Term::Triple(x), Term::Triple(y)) => {
            term_matches(x.subject(), y.subject(), map, rev)
                && x.predicate() == y.predicate()
                && term_matches(x.object(), y.object(), map, rev)
        }
        _ => a == b,
    }
}

/// Literals of one datatype with equal values: the expected results of the suite write numbers,
/// booleans and dates in various lexical forms (`1.0E0`, `1E0`, `1`).
fn same_value(x: &Literal, y: &Literal) -> bool {
    if x.datatype() != y.datatype() || x.language().is_some() {
        return false;
    }
    match (
        xsd::parse(x.lexical(), x.datatype()),
        xsd::parse(y.lexical(), y.datatype()),
    ) {
        (Some(Ok(a)), Some(Ok(b))) => {
            !matches!(a, xsd::Value::String(_)) && xsd::equal(&a, &b) == Some(true)
        }
        _ => false,
    }
}

/// Whether the two multisets of solutions are equal up to a renaming of blank nodes.
fn same_solutions(actual: &[Row], expected: &[Row]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    fn search(
        actual: &[Row],
        expected: &[Row],
        used: &mut Vec<bool>,
        k: usize,
        map: &HashMap<String, String>,
        rev: &HashMap<String, String>,
    ) -> bool {
        if k == expected.len() {
            return true;
        }
        for i in 0..actual.len() {
            if used[i] || actual[i].len() != expected[k].len() {
                continue;
            }
            let (mut m, mut r) = (map.clone(), rev.clone());
            let ok = expected[k].iter().all(|(v, t)| {
                actual[i]
                    .get(v)
                    .is_some_and(|a| term_matches(a, t, &mut m, &mut r))
            });
            if ok {
                used[i] = true;
                if search(actual, expected, used, k + 1, &m, &r) {
                    return true;
                }
                used[i] = false;
            }
        }
        false
    }
    let mut used = vec![false; actual.len()];
    search(
        actual,
        expected,
        &mut used,
        0,
        &HashMap::new(),
        &HashMap::new(),
    )
}

fn isomorphic(a: &Dataset, b: &Dataset) -> bool {
    a.is_isomorphic(b, &CanonicalOptions::default())
        .unwrap_or(false)
}

fn result_graph(result: &QueryResult) -> Option<Dataset> {
    result.to_dataset().ok()
}

// ----- running tests -----

#[derive(Default)]
struct Report {
    counts: BTreeMap<String, (usize, usize)>,
    failures: Vec<(String, String)>,
}

fn options(base: &str) -> QueryOptions {
    QueryOptions {
        base: Some(base.to_string()),
        now: Some("2026-12-22T12:00:00Z".into()),
        ..Default::default()
    }
}

fn graph_data(m: &Manifest, node: &Term, pred_data: &str, pred_graph: &str, ut: bool) -> Vec<Quad> {
    let mut quads = Vec::new();
    let mut file = 0;
    if let Some(d) = m.object(node, pred_data) {
        quads.extend(load(iri_of(&d), None, file));
        file += 1;
    }
    for g in m.objects(node, pred_graph) {
        let (data, name) = if ut {
            let data = m.object(&g, &format!("{UT}graph")).expect("ut:graph");
            let name = m.object(&g, RDFS_LABEL).expect("rdfs:label");
            let Term::Literal(l) = &name else {
                panic!("label")
            };
            (data, Term::iri(l.lexical()).unwrap())
        } else {
            (g.clone(), g.clone())
        };
        quads.extend(load(iri_of(&data), Some(&name), file));
        file += 1;
    }
    quads
}

/// The solutions of a test of SPARQL 1.2 as SPARQL 1.1 defines them, where the two differ: the
/// Recommendation gives a language-tagged string the effective boolean value of a string, and an
/// ill-typed boolean `false`; for the draft both are errors.
fn not_as_in_1_1(query: &str, solutions: &mut Table) {
    if !query.ends_with("/expression/not-not.rq") {
        return;
    }
    let boolean = |value: &str| literal(value, Some(xsd::BOOLEAN), None, None);
    for (v, ebv) in [
        (literal("a", None, Some("en"), None), boolean("true")),
        (boolean("z"), boolean("false")),
    ] {
        let row = solutions.rows.iter_mut().find(|r| r["v"] == v).unwrap();
        assert_eq!(row.insert("ebv".into(), ebv), None, "the draft has changed");
    }
}

fn run_test(m: &Manifest, kind: &str, action: &Term, result: Option<&Term>) -> Result<(), String> {
    match kind.trim_end_matches("11") {
        "PositiveSyntaxTest" | "NegativeSyntaxTest" => {
            let iri = iri_of(action);
            let parsed = Query::parse(&read(iri), Some(iri));
            match (kind.starts_with("Positive"), parsed) {
                (true, Err(e)) => Err(format!("rejected: {e}")),
                (false, Ok(_)) => Err("accepted".into()),
                _ => Ok(()),
            }
        }
        "PositiveUpdateSyntaxTest" | "NegativeUpdateSyntaxTest" => {
            let iri = iri_of(action);
            let parsed = Update::parse(&read(iri), Some(iri));
            match (kind.starts_with("Positive"), parsed) {
                (true, Err(e)) => Err(format!("rejected: {e}")),
                (false, Ok(_)) => Err("accepted".into()),
                _ => Ok(()),
            }
        }
        "QueryEvaluationTest" | "CSVResultFormatTest" => {
            let q = m.object(action, &format!("{QT}query")).expect("qt:query");
            let qi = iri_of(&q);
            let data = graph_data(
                m,
                action,
                &format!("{QT}data"),
                &format!("{QT}graphData"),
                false,
            );
            let snapshot = snapshot_of(data);
            let query = Query::parse(&read(qi), Some(qi)).map_err(|e| format!("parse: {e}"))?;
            let actual = query
                .run(&snapshot, &options(qi))
                .map_err(|e| format!("run: {e}"))?;
            let want = iri_of(result.expect("mf:result"));
            if kind == "CSVResultFormatTest" {
                let (want, got) = (read(want), actual.to_csv().map_err(|e| e.to_string())?);
                // The last test asks for CRLF, the others accept it.
                let same = if want.contains('\r') {
                    want == got
                } else {
                    same_csv(&want, &got)
                };
                return if same {
                    Ok(())
                } else {
                    Err(format!("expected {want:?}\n got {got:?}"))
                };
            }
            if actual.triples().is_none() {
                formats_round_trip(&actual)?;
            }
            match expected(want) {
                Expected::Boolean(b) => {
                    if actual.boolean() == Some(b) {
                        Ok(())
                    } else {
                        Err(format!("expected {b}, got {actual:?}"))
                    }
                }
                Expected::Solutions(mut table) => {
                    let mut got = table_of(&actual)
                        .ok_or_else(|| format!("expected solutions, got {actual:?}"))?;
                    not_as_in_1_1(qi, &mut table);
                    let text = read(qi);
                    // An RDF result set has a set of variables.
                    if want.ends_with(".ttl") || selects_all(&text) {
                        got.variables.sort();
                        table.variables.sort();
                    }
                    // With ORDER BY the sequence matters too: each solution must match the one
                    // at the same position (the expected files list them in order).
                    let ordered = text.to_ascii_uppercase().contains("ORDER BY");
                    compare_tables(&got, &table, ordered)
                }
                Expected::Graph(ds) => {
                    let got = result_graph(&actual)
                        .ok_or_else(|| format!("expected a graph, got {actual:?}"))?;
                    if isomorphic(&got, &ds) {
                        Ok(())
                    } else {
                        Err(format!(
                            "expected\n{}\n got\n{}",
                            ds.to_nquads(),
                            got.to_nquads()
                        ))
                    }
                }
            }
        }
        "UpdateEvaluationTest" => {
            let request = m
                .object(action, &format!("{UT}request"))
                .expect("ut:request");
            let ri = iri_of(&request);
            let before = graph_data(
                m,
                action,
                &format!("{UT}data"),
                &format!("{UT}graphData"),
                true,
            );
            let result = result.expect("mf:result");
            let after = graph_data(
                m,
                result,
                &format!("{UT}data"),
                &format!("{UT}graphData"),
                true,
            );
            let mut g: Graph = snapshot_of(before).branch();
            let update = Update::parse(&read(ri), Some(ri)).map_err(|e| format!("parse: {e}"))?;
            let opts = UpdateOptions {
                base: Some(ri.to_string()),
                now: Some("2026-12-22T12:00:00Z".into()),
                ..Default::default()
            };
            update.run(&mut g, &opts).map_err(|e| format!("run: {e}"))?;
            let got = rdf::to_dataset(&g.commit("after")).map_err(|e| format!("dataset: {e}"))?;
            let want = Dataset::from_quads(after);
            if isomorphic(&got, &want) {
                Ok(())
            } else {
                Err(format!(
                    "expected\n{}\n got\n{}",
                    want.to_nquads(),
                    got.to_nquads()
                ))
            }
        }
        other => Err(format!("unknown test type {other}")),
    }
}

/// Runs the tests that the manifests in the directories `dirs` list, whose base is `base`, and
/// returns how many there are of each kind. All must pass.
fn run_suites(title: &str, base: &str, dirs: &[&str]) -> Vec<(String, usize)> {
    let mut report = Report::default();
    for dir in dirs {
        let (m, manifest_iri) = Manifest::load(base, dir);
        let manifest = Term::iri(&manifest_iri).unwrap();
        let entries: Vec<Term> = m
            .objects(&manifest, &format!("{MF}entries"))
            .iter()
            .flat_map(|l| m.list(l))
            .collect();
        for entry in entries {
            let iri = iri_of(&entry).to_string();
            let name = format!("{dir}/{}", iri.rsplit('#').next().unwrap());
            let kind = m
                .object(&entry, RDF_TYPE)
                .map(|t| iri_of(&t).rsplit('#').next().unwrap().to_string())
                .expect("a test type");
            let action = m.object(&entry, &format!("{MF}action")).expect("mf:action");
            let result = m.object(&entry, &format!("{MF}result"));
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_test(&m, &kind, &action, result.as_ref())
            }))
            .unwrap_or_else(|p| {
                Err(format!(
                    "panicked: {}",
                    p.downcast_ref::<String>()
                        .cloned()
                        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default()
                ))
            });
            let entry = report.counts.entry(kind.clone()).or_default();
            entry.0 += 1;
            match outcome {
                Ok(()) => entry.1 += 1,
                Err(e) => report.failures.push((name.clone(), e)),
            }
        }
    }
    let total: usize = report.counts.values().map(|c| c.0).sum();
    let passed: usize = report.counts.values().map(|c| c.1).sum();
    eprintln!("W3C {title}: {passed} of {total} tests pass");
    for (k, (n, p)) in &report.counts {
        eprintln!("  {k}: {p} of {n}");
    }
    for (name, why) in &report.failures {
        eprintln!("FAIL {name}: {why}");
    }
    assert!(
        report.failures.is_empty(),
        "{} tests fail",
        report.failures.len()
    );
    assert_eq!(passed, total);
    let counts = report.counts.into_iter();
    counts.map(|(kind, (n, _))| (kind, n)).collect()
}

fn counts(expected: &[(&str, usize)]) -> Vec<(String, usize)> {
    let owned = expected.iter().map(|&(kind, n)| (kind.to_string(), n));
    owned.collect()
}

// The numbers of tests of each kind are also counted independently with rdflib (see
// tests/python/test_sparql.py).

#[test]
fn w3c_sparql11_suite() {
    assert_eq!(
        run_suites("SPARQL 1.1", BASE, SUITES),
        counts(&[
            ("CSVResultFormatTest", 4),
            ("NegativeSyntaxTest11", 49),
            ("NegativeUpdateSyntaxTest11", 13),
            ("PositiveSyntaxTest11", 68),
            ("PositiveUpdateSyntaxTest11", 42),
            ("QueryEvaluationTest", 254),
            ("UpdateEvaluationTest", 94),
        ])
    );
}

#[test]
fn w3c_sparql12_suite() {
    assert_eq!(
        run_suites("SPARQL 1.2", BASE_12, SUITES_12),
        counts(&[
            ("NegativeSyntaxTest", 81),
            ("NegativeUpdateSyntaxTest", 2),
            ("PositiveSyntaxTest", 102),
            ("PositiveUpdateSyntaxTest", 18),
            ("QueryEvaluationTest", 65),
            ("UpdateEvaluationTest", 3),
        ])
    );
}

/// The harness itself: solutions that bind the expected values under another header are not the
/// expected result, whether the document is empty or not.
#[test]
fn results_with_other_variables_fail() {
    let read = |file: &str| match expected(&format!("{BASE}{file}")) {
        Expected::Solutions(t) => t,
        other => panic!("not solutions: {other:?}"),
    };
    let data = snapshot_of(load(&format!("{BASE}csv-tsv-res/data.ttl"), None, 0));
    let run = |projection: &str, pattern: &str| {
        let q = format!("SELECT {projection} WHERE {{ {pattern} }} ORDER BY ?s ?p ?o");
        let q = Query::parse(&q, None).unwrap();
        table_of(&q.run(&data, &QueryOptions::default()).unwrap()).unwrap()
    };
    for (file, pattern, right, wrong) in [
        (
            "aggregates/agg-empty-group-max-1.srx",
            "FILTER(false)",
            "?x ?max",
            ["?wrong", "?x", "?max ?x", "?x ?max ?extra"],
        ),
        (
            "csv-tsv-res/csvtsv01.tsv",
            "?s ?p ?o",
            "?s ?p ?o",
            ["?s ?p (?o AS ?x)", "?s ?p", "?o ?s ?p", "?s ?p ?o ?extra"],
        ),
    ] {
        let want = read(file);
        assert_eq!(compare_tables(&run(right, pattern), &want, true), Ok(()));
        for projection in wrong {
            let e = compare_tables(&run(projection, pattern), &want, true).unwrap_err();
            assert!(e.contains("expected the variables"), "{projection}: {e}");
        }
    }
    // A name twice in the header, as in no valid result set.
    let twice = Table {
        variables: vec!["x".into(), "x".into()],
        rows: vec![],
    };
    assert!(compare_tables(&twice, &twice, false).is_err());
}
