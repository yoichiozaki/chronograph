//! Streaming parser for N-Triples and N-Quads (RDF 1.2: triple terms, directional language
//! tags and the `VERSION` directive). One statement per line; IRIs must be absolute.

use super::lex::{Interner, Lexer};
use super::term::{Iri, Quad, Term};
use crate::cancel;
use crate::error::Result;

/// Parses an N-Triples (`quads == false`) or N-Quads document, calling `sink` with each quad in
/// document order. Blank node labels are kept as they are written.
pub(crate) fn parse<F>(text: &str, quads: bool, iris: &mut Interner, mut sink: F) -> Result<()>
where
    F: FnMut(Quad) -> Result<()>,
{
    let mut lx = Lexer::document(text);
    let format = if quads { "N-Quads" } else { "N-Triples" };
    loop {
        cancel::poll();
        // White space, blank lines and comments between statements.
        loop {
            match lx.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => lx.pos += 1,
                Some(b'#') => skip_comment(&mut lx),
                _ => break,
            }
        }
        if lx.at_end() {
            return Ok(());
        }
        if lx.starts_with("VERSION") {
            lx.pos += "VERSION".len();
            lx.skip_spaces();
            if lx.peek() != Some(b'"') {
                return Err(lx.error(
                    lx.pos,
                    format!(
                        "expected a version string (\"...\") after VERSION, found {}",
                        lx.found()
                    ),
                ));
            }
            lx.string(false)?;
        } else {
            let quad = statement(&mut lx, quads, format, iris)?;
            end_of_line(&mut lx)?;
            sink(quad)?;
            continue;
        }
        end_of_line(&mut lx)?;
    }
}

fn skip_comment(lx: &mut Lexer<'_>) {
    cancel::poll();
    while !matches!(lx.peek(), None | Some(b'\r' | b'\n')) {
        lx.pos += 1;
    }
}

/// After a statement: spaces, an optional comment, then a line break or the end.
fn end_of_line(lx: &mut Lexer<'_>) -> Result<()> {
    lx.skip_spaces();
    if lx.peek() == Some(b'#') {
        skip_comment(lx);
    }
    match lx.peek() {
        None | Some(b'\r' | b'\n') => Ok(()),
        _ => Err(lx.error(
            lx.pos,
            format!(
                "expected the end of the line after the statement, found {}",
                lx.found()
            ),
        )),
    }
}

fn resource(lx: &mut Lexer<'_>, what: &str, iris: &mut Interner) -> Result<Term> {
    let at = lx.pos;
    match lx.peek() {
        Some(b'<') if lx.starts_with("<<") => Err(lx.error(
            at,
            format!("a triple term cannot be {what}; triple terms are only allowed as objects"),
        )),
        Some(b'<') => {
            let raw = lx.iriref()?;
            Ok(Term::iri_unchecked(lx.absolute_iri(&raw, at, iris)?))
        }
        Some(b'_') => Ok(Term::blank_unchecked(lx.blank_node_label()?.into())),
        _ => Err(lx.error(
            at,
            format!(
                "expected {what} (an IRI or a blank node), found {}",
                lx.found()
            ),
        )),
    }
}

fn statement(lx: &mut Lexer<'_>, quads: bool, format: &str, iris: &mut Interner) -> Result<Quad> {
    let subject = resource(lx, "a subject", iris)?;
    lx.skip_spaces();
    let p_at = lx.pos;
    if lx.peek() != Some(b'<') || lx.starts_with("<<") {
        return Err(lx.error(
            p_at,
            format!("expected a predicate IRI, found {}", lx.found()),
        ));
    }
    let raw = lx.iriref()?;
    let predicate = Iri::unchecked(lx.absolute_iri(&raw, p_at, iris)?);
    lx.skip_spaces();
    let object = lx.nt_term_with(0, iris)?;
    lx.skip_spaces();
    let mut graph = None;
    if quads && matches!(lx.peek(), Some(b'<' | b'_')) {
        graph = Some(resource(lx, "a graph name", iris)?);
        lx.skip_spaces();
    }
    if lx.peek() != Some(b'.') {
        let hint = if !quads && matches!(lx.peek(), Some(b'<' | b'_')) {
            " (N-Triples statements have three terms; graph names need N-Quads)"
        } else {
            ""
        };
        return Err(lx.error(
            lx.pos,
            format!(
                "expected '.' to end the {format} statement, found {}{hint}",
                lx.found()
            ),
        ));
    }
    lx.pos += 1;
    Ok(Quad {
        subject,
        predicate,
        object,
        graph,
    })
}
