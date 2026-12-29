//! The results formats of SPARQL 1.1 beside JSON: CSV and TSV (W3C Recommendation *SPARQL 1.1
//! Query Results CSV and TSV Formats*) and XML (*SPARQL Query Results XML Format, Second
//! Edition*). Triple terms and base directions are written as in the working drafts for SPARQL 1.2
//! (CSV and TSV of 19 November 2026, XML of 10 December 2026, JSON of 17 December 2026).

use super::results::{QueryResult, Solutions};
use crate::cancel;
use crate::error::{Error, Result};
use crate::rdf::{Literal, Term, xsd};

/// Declared only when a literal has a base direction.
const ITS: &str = " xmlns:its=\"http://www.w3.org/2005/11/its\" its:version=\"2.0\"";

impl Solutions {
    /// The solutions in the SPARQL 1.1 CSV format: a header line with the names of the
    /// variables, then one line per solution, every line ending in CRLF (RFC 4180).
    ///
    /// Values are plain strings: IRIs and lexical forms without datatype or language, `_:label`
    /// for a blank node, `<<( s p "o" )>>` for a triple term, nothing for an unbound variable. The
    /// format cannot tell them apart; [`Solutions::to_tsv`] can.
    pub fn to_csv(&self) -> String {
        let mut out = String::new();
        let mut line = |fields: &mut dyn Iterator<Item = String>| {
            for (i, field) in fields.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&csv_field(field));
            }
            out.push_str("\r\n");
        };
        line(&mut self.variables.iter().cloned());
        for row in &self.rows {
            cancel::poll();
            line(
                &mut row
                    .iter()
                    .map(|t| t.as_ref().map_or(String::new(), csv_term)),
            );
        }
        out
    }

    /// The solutions in the SPARQL 1.1 TSV format: a header line with the variables (with `?`),
    /// then one line per solution, terms in the syntax of Turtle, nothing for an unbound
    /// variable. Every term can be read back exactly.
    pub fn to_tsv(&self) -> String {
        let mut out = String::new();
        let header: Vec<String> = self.variables.iter().map(|v| format!("?{v}")).collect();
        out.push_str(&header.join("\t"));
        out.push('\n');
        for row in &self.rows {
            cancel::poll();
            for (i, t) in row.iter().enumerate() {
                if i > 0 {
                    out.push('\t');
                }
                match t {
                    None => {}
                    Some(Term::Iri(iri)) => {
                        out.push('<');
                        out.push_str(iri.as_str());
                        out.push('>');
                    }
                    Some(Term::Literal(l)) if is_turtle_number(l) => out.push_str(l.lexical()),
                    // The canonical N-Triples form, which escapes tabs and line breaks.
                    Some(t) => out.push_str(&t.to_node_id()),
                }
            }
            out.push('\n');
        }
        out
    }

    /// The solutions in the SPARQL Query Results XML Format. `InvalidArgument` for a value with
    /// a character that no XML 1.0 document can hold (most control characters).
    pub fn to_xml(&self) -> Result<String> {
        let rows = self.rows.iter().inspect(|_| cancel::poll());
        let directions = rows.flatten().flatten().any(has_direction);
        let mut out = xml_start(directions);
        for v in &self.variables {
            out.push_str("<variable name=\"");
            xml_text(&mut out, v, true)?;
            out.push_str("\"/>");
        }
        out.push_str("</head>\n<results>");
        for row in &self.rows {
            cancel::poll();
            out.push_str("\n<result>");
            for (v, t) in self.variables.iter().zip(row) {
                let Some(t) = t else { continue };
                out.push_str("<binding name=\"");
                xml_text(&mut out, v, true)?;
                out.push_str("\">");
                xml_term(&mut out, t)?;
                out.push_str("</binding>");
            }
            out.push_str("</result>");
        }
        out.push_str("\n</results>\n</sparql>\n");
        Ok(out)
    }
}

impl QueryResult {
    /// The result of a `SELECT` query in the CSV format (see [`Solutions::to_csv`]);
    /// `InvalidArgument` for any other, for which the format has no form.
    pub fn to_csv(&self) -> Result<String> {
        self.table("CSV").map(Solutions::to_csv)
    }

    /// The result of a `SELECT` query in the TSV format (see [`Solutions::to_tsv`]);
    /// `InvalidArgument` for any other, for which the format has no form.
    pub fn to_tsv(&self) -> Result<String> {
        self.table("TSV").map(Solutions::to_tsv)
    }

    /// The result in the SPARQL Query Results XML Format (`SELECT` and `ASK`; see
    /// [`Solutions::to_xml`]); `InvalidArgument` for a graph, which has an RDF syntax instead.
    pub fn to_xml(&self) -> Result<String> {
        match self {
            QueryResult::Solutions(s) => s.to_xml(),
            QueryResult::Boolean(b) => Ok(format!(
                "{}</head>\n<boolean>{b}</boolean>\n</sparql>\n",
                xml_start(false)
            )),
            QueryResult::Graph(_) => Err(super::results::not_a_result_set()),
        }
    }

    fn table(&self, format: &str) -> Result<&Solutions> {
        match self {
            QueryResult::Solutions(s) => Ok(s),
            QueryResult::Boolean(_) => Err(Error::InvalidArgument(format!(
                "the {format} results format has no form for the answer of an ASK query"
            ))),
            QueryResult::Graph(_) => Err(super::results::not_a_result_set()),
        }
    }
}

fn csv_quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// A field of a CSV document (RFC 4180).
fn csv_field(text: String) -> String {
    if text.contains(['"', ',', '\r', '\n']) {
        csv_quoted(&text)
    } else {
        text
    }
}

/// A term as a string. The parts of a triple term are fields of their own, and a literal is always
/// in quotation marks there. A triple term inside another one is not quoted again: `<<( )>>` holds
/// it together, and its quotation marks would double with every level.
fn csv_term(t: &Term) -> String {
    let part = |t: &Term| match t {
        Term::Literal(l) => csv_quoted(l.lexical()),
        Term::Triple(_) => csv_term(t),
        _ => csv_field(t.to_node_id()),
    };
    match t {
        Term::Literal(l) => l.lexical().to_owned(),
        Term::Triple(t) => format!(
            "<<( {} {} {} )>>",
            part(t.subject()),
            csv_field(t.predicate().as_str().to_owned()),
            part(t.object())
        ),
        _ => t.to_node_id(),
    }
}

/// Whether Turtle reads the bare lexical form as this literal.
fn is_turtle_number(l: &Literal) -> bool {
    turtle_number(l.lexical()) == Some(l.datatype())
}

/// The datatype of a number that Turtle writes bare, if this is one.
pub(super) fn turtle_number(lexical: &str) -> Option<&'static str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = lexical.strip_prefix(['+', '-']).unwrap_or(lexical);
    if digits(unsigned) {
        return Some(xsd::INTEGER);
    }
    if let Some((mantissa, exponent)) = unsigned.split_once(['e', 'E']) {
        let double = digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))
            && match mantissa.split_once('.') {
                None => digits(mantissa),
                Some(("", part)) => digits(part),
                Some((whole, part)) => digits(whole) && (part.is_empty() || digits(part)),
            };
        return double.then_some(xsd::DOUBLE);
    }
    let (whole, part) = unsigned.split_once('.')?;
    ((whole.is_empty() || digits(whole)) && digits(part)).then_some(xsd::DECIMAL)
}

fn has_direction(t: &Term) -> bool {
    match t {
        Term::Literal(l) => l.direction().is_some(),
        Term::Triple(t) => has_direction(t.subject()) || has_direction(t.object()),
        _ => false,
    }
}

fn xml_start(directions: bool) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"{}>\n<head>",
        if directions { ITS } else { "" }
    )
}

/// Character data, or the value of an attribute in double quotes.
fn xml_text(out: &mut String, text: &str, attribute: bool) -> Result<()> {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            // XML readers turn CR into LF, and white space in attributes into spaces.
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' if attribute => out.push_str(&format!("&#{};", c as u32)),
            '\t' | '\n' => out.push(c),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {
                return Err(Error::InvalidArgument(format!(
                    "XML 1.0 has no way to write the character U+{:04X}; use the JSON or the TSV \
                     results format",
                    c as u32
                )));
            }
            c => out.push(c),
        }
    }
    Ok(())
}

fn xml_term(out: &mut String, t: &Term) -> Result<()> {
    let element = |out: &mut String, name: &str, text: &str| {
        out.push_str(&format!("<{name}>"));
        xml_text(out, text, false)?;
        out.push_str(&format!("</{name}>"));
        Ok(())
    };
    match t {
        Term::Iri(i) => element(out, "uri", i.as_str()),
        Term::BlankNode(b) => element(out, "bnode", b.label()),
        Term::Literal(l) => {
            out.push_str("<literal");
            if let Some(lang) = l.language() {
                out.push_str(" xml:lang=\"");
                xml_text(out, lang, true)?;
                out.push('"');
                if let Some(d) = l.direction() {
                    out.push_str(&format!(" its:dir=\"{}\"", d.as_str()));
                }
            } else if l.datatype() != xsd::STRING {
                out.push_str(" datatype=\"");
                xml_text(out, l.datatype(), true)?;
                out.push('"');
            }
            out.push('>');
            xml_text(out, l.lexical(), false)?;
            out.push_str("</literal>");
            Ok(())
        }
        Term::Triple(t) => {
            out.push_str("<triple><subject>");
            xml_term(out, t.subject())?;
            out.push_str("</subject><predicate>");
            element(out, "uri", t.predicate().as_str())?;
            out.push_str("</predicate><object>");
            xml_term(out, t.object())?;
            out.push_str("</object></triple>");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdf::{BaseDirection, Triple};

    fn solutions(variables: &[&str], rows: Vec<Vec<Option<Term>>>) -> Solutions {
        Solutions::new(variables.iter().map(|v| v.to_string()).collect(), rows).unwrap()
    }

    #[test]
    fn solutions_are_tables_of_terms_under_names_of_variables() {
        let table = |names: &[&str], widths: &[usize]| {
            let names = names.iter().map(|v| v.to_string()).collect();
            let rows = widths.iter().map(|&n| vec![None; n]).collect();
            Solutions::new(names, rows)
        };
        assert_eq!(table(&["a", "b"], &[2, 2]).unwrap().len(), 2);
        assert_eq!(table(&[], &[0]).unwrap().len(), 1);
        for (names, widths) in [
            (vec!["a\tb"], vec![]),
            (vec!["?a"], vec![]),
            (vec!["a", "b", "a"], vec![]),
            (vec!["a", "b"], vec![2, 1]),
            (vec!["a"], vec![1, 2]),
        ] {
            let result = table(&names, &widths);
            assert!(
                matches!(result, Err(Error::InvalidArgument(_))),
                "{names:?} {widths:?}"
            );
        }
    }

    fn typed(lexical: &str, datatype: &str) -> Term {
        Term::Literal(Literal::typed(lexical, datatype).unwrap())
    }

    #[test]
    fn csv_quotes_what_needs_quotes_and_ends_lines_with_crlf() {
        let s = solutions(
            &["a", "b"],
            vec![
                vec![Some(Term::iri("http://ex/a,b").unwrap()), None],
                vec![
                    Some(Term::Literal(Literal::string("say \"hi\"\nthere"))),
                    Some(Term::Literal(Literal::lang("chat", "fr").unwrap())),
                ],
                vec![
                    Some(Term::blank("x").unwrap()),
                    Some(typed("007", xsd::INTEGER)),
                ],
            ],
        );
        assert_eq!(
            s.to_csv(),
            "a,b\r\n\"http://ex/a,b\",\r\n\"say \"\"hi\"\"\nthere\",chat\r\n_:x,007\r\n"
        );
    }

    /// The example of section 3.4 of the CSV and TSV formats for SPARQL 1.2, then terms that it
    /// does not show.
    #[test]
    fn csv_writes_the_parts_of_triple_terms_as_fields() {
        for (term, field) in [
            (
                "<<( <http://example/alice> <http://example/knows> <http://example/bob> )>>",
                "<<( http://example/alice http://example/knows http://example/bob )>>",
            ),
            (
                r#"<<( <http://example/carol> <http://example/says> "Hello world, my name is \"Alice\"." )>>"#,
                r#""<<( http://example/carol http://example/says ""Hello world, my name is """"Alice""""."" )>>""#,
            ),
            (
                r#"<<( _:b <http://example/a,b> "chat"@fr--ltr )>>"#,
                r#""<<( _:b ""http://example/a,b"" ""chat"" )>>""#,
            ),
            (
                r#"<<( _:b <http://example/p> <<( _:c <http://example/p> "x" )>> )>>"#,
                r#""<<( _:b http://example/p <<( _:c http://example/p ""x"" )>> )>>""#,
            ),
        ] {
            let s = solutions(&["t"], vec![vec![Some(Term::from_node_id(term).unwrap())]]);
            assert_eq!(s.to_csv(), format!("t\r\n{field}\r\n"));
            assert_eq!(s.to_tsv(), format!("?t\n{term}\n"));
        }
    }

    #[test]
    fn tsv_writes_numbers_bare_only_where_turtle_reads_them_back() {
        for (lexical, datatype, bare) in [
            ("5", xsd::INTEGER, true),
            ("-007", xsd::INTEGER, true),
            ("5.", xsd::DECIMAL, false),
            ("5", xsd::DECIMAL, false),
            (".5", xsd::DECIMAL, true),
            ("+1.50", xsd::DECIMAL, true),
            ("1", xsd::DOUBLE, false),
            ("1.5", xsd::DOUBLE, false),
            ("1e0", xsd::DOUBLE, true),
            ("1.E+3", xsd::DOUBLE, true),
            (".5e-3", xsd::DOUBLE, true),
            (".e1", xsd::DOUBLE, false),
            ("1e", xsd::DOUBLE, false),
            ("INF", xsd::DOUBLE, false),
            ("abc", xsd::INTEGER, false),
            ("5", "http://www.w3.org/2001/XMLSchema#int", false),
            ("true", "http://www.w3.org/2001/XMLSchema#boolean", false),
        ] {
            let s = solutions(&["x"], vec![vec![Some(typed(lexical, datatype))]]);
            let quoted = format!("\"{lexical}\"^^<{datatype}>");
            let cell = if bare { lexical } else { &quoted };
            assert_eq!(s.to_tsv(), format!("?x\n{cell}\n"));
        }
        let s = solutions(
            &["x", "y"],
            vec![vec![
                Some(Term::Literal(Literal::string("a\tb\nc\r\""))),
                None,
            ]],
        );
        assert_eq!(s.to_tsv(), "?x\t?y\n\"a\\tb\\nc\\r\\\"\"\t\n");
    }

    #[test]
    fn xml_escapes_and_refuses_what_it_cannot_hold() {
        let s = solutions(
            &["x"],
            vec![
                vec![Some(Term::Literal(Literal::string(
                    "a<b> & \"c\"\r\n\t]]>",
                )))],
                vec![None],
                vec![Some(typed("5", xsd::INTEGER))],
            ],
        );
        assert_eq!(
            s.to_xml().unwrap(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\n\
             <head><variable name=\"x\"/></head>\n<results>\n\
             <result><binding name=\"x\"><literal>a&lt;b&gt; &amp; \"c\"&#13;\n\t]]&gt;</literal>\
             </binding></result>\n<result></result>\n\
             <result><binding name=\"x\">\
             <literal datatype=\"http://www.w3.org/2001/XMLSchema#integer\">5</literal>\
             </binding></result>\n</results>\n</sparql>\n"
        );
        for bad in ["\u{0}", "a\u{b}", "\u{ffff}"] {
            let s = solutions(
                &["x"],
                vec![vec![Some(Term::Literal(Literal::string(bad)))]],
            );
            assert!(matches!(s.to_xml(), Err(Error::InvalidArgument(_))));
            assert!(s.to_json().contains("literal"));
        }
    }

    #[test]
    fn xml_holds_triple_terms_and_directions() {
        let greeting = Literal::dir_lang("مرحبا", "ar", BaseDirection::Rtl).unwrap();
        let t = Triple::new(
            Term::blank("b").unwrap(),
            crate::rdf::Iri::new("http://ex/p").unwrap(),
            Term::Literal(greeting),
        )
        .unwrap();
        let s = solutions(&["t"], vec![vec![Some(Term::from(t))]]);
        let xml = s.to_xml().unwrap();
        assert!(xml.contains("xmlns:its=\"http://www.w3.org/2005/11/its\" its:version=\"2.0\""));
        assert!(xml.contains(
            "<triple><subject><bnode>b</bnode></subject><predicate><uri>http://ex/p</uri>\
             </predicate><object><literal xml:lang=\"ar\" its:dir=\"rtl\">مرحبا</literal></object>\
             </triple>"
        ));
    }

    #[test]
    fn the_answer_of_ask_has_an_xml_form_only_and_graphs_have_none() {
        assert!(
            QueryResult::Boolean(true)
                .to_xml()
                .unwrap()
                .contains("<head></head>\n<boolean>true</boolean>")
        );
        assert!(QueryResult::Boolean(true).to_csv().is_err());
        assert!(QueryResult::Boolean(true).to_tsv().is_err());
        let graph = QueryResult::Graph(Vec::new());
        assert!(graph.to_csv().is_err() && graph.to_tsv().is_err() && graph.to_xml().is_err());
    }
}
