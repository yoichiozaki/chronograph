//! The data values of literals, as the datatype rules of OWL 2 RL (OWL 2 Profiles §4.3, table 8)
//! need them, on the value space of [`xsd`].
//!
//! OWL 2 asks whether two literals have the *same* data value, which is identity and not the
//! equality that comparisons in SPARQL and SHACL use (OWL 2 Structural Specification §4). The value
//! spaces of `xsd:decimal`, `xsd:float` and `xsd:double` are disjoint, positive and negative zero
//! are two values of a floating-point type, and two times that denote one instant in different time
//! zones are two values.

use std::borrow::Cow;

use crate::rdf::{Literal, LiteralRef, RDF_DIR_LANG_STRING, RDF_LANG_STRING, Term, TermRef, xsd};

const RDFS_LITERAL: &str = "http://www.w3.org/2000/01/rdf-schema#Literal";
const PLAIN_LITERAL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";

fn literal(id: &str) -> Option<LiteralRef<'_>> {
    if !id.starts_with('"') {
        return None;
    }
    match TermRef::parse(id).ok()? {
        TermRef::Literal(l) => Some(l),
        _ => None,
    }
}

/// The primitive datatype whose value space has the values of `datatype`; `None` unless [`xsd`]
/// supports it.
fn primitive(datatype: &str) -> Option<&str> {
    match datatype {
        xsd::STRING | xsd::BOOLEAN | xsd::FLOAT | xsd::DOUBLE | xsd::DATE | xsd::DATE_TIME => {
            Some(datatype)
        }
        xsd::DATE_TIME_STAMP => Some(xsd::DATE_TIME),
        _ => xsd::is_supported(datatype).then_some(xsd::DECIMAL),
    }
}

/// The value of a lexical form of `rdf:PlainLiteral`: the text before the last `@`, with the language
/// tag after it or, if nothing follows, as a string. `None` for a text that is no such form.
fn plain_literal(lexical: &str) -> Option<Literal> {
    let (text, tag) = lexical.rsplit_once('@')?;
    if tag.is_empty() {
        return Some(Literal::string(text));
    }
    Literal::lang(text, tag).ok()
}

/// The data value of a literal, named by its canonical literal in the primitive datatype: two
/// literals have the same value exactly if this is the same node ID. `None` for a term that is no
/// literal, an ill-typed literal, a literal of a datatype whose values are not known and a time whose
/// year does not fit in 64 bits.
pub(crate) fn data_value(id: &str) -> Option<Cow<'_, str>> {
    let l = literal(id)?;
    // A string is its own canonical literal. A string with a language tag is the pair of both, and
    // node IDs have the tag in lower case.
    if l.datatype == xsd::STRING || l.language.is_some() {
        return Some(Cow::Borrowed(id));
    }
    if l.datatype == PLAIN_LITERAL {
        let value = Term::Literal(plain_literal(&l.lexical)?);
        return Some(value.to_node_id().into());
    }
    let value = xsd::parse(&l.lexical, l.datatype)?.ok()?;
    let datatype = primitive(l.datatype)?;
    Some(format!("\"{}\"^^<{datatype}>", value.canonical()).into())
}

/// The datatype of a literal whose lexical form is not in its lexical space.
pub(crate) fn ill_typed(id: &str) -> Option<&str> {
    let l = literal(id)?;
    let fits = match l.datatype {
        PLAIN_LITERAL => plain_literal(&l.lexical).is_some(),
        datatype => xsd::is_well_formed(&l.lexical, datatype)?,
    };
    (!fits).then_some(l.datatype)
}

/// Whether the value space of `datatype` has the value that [`data_value`] calls `value`; `None` if
/// that value space is not known.
pub(crate) fn in_datatype(value: &str, datatype: &str) -> Option<bool> {
    let l = literal(value)?;
    Some(match datatype {
        RDFS_LITERAL => true,
        PLAIN_LITERAL => matches!(l.datatype, xsd::STRING | RDF_LANG_STRING),
        RDF_LANG_STRING | RDF_DIR_LANG_STRING => l.datatype == datatype,
        _ => {
            let space = primitive(datatype)?;
            // The lexical forms of a datatype derived by restriction are those of its values.
            l.datatype == space
                && (datatype == space || xsd::is_well_formed(&l.lexical, datatype) == Some(true))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xsd(lexical: &str, local: &str) -> String {
        format!("\"{lexical}\"^^<{}{local}>", xsd::NS)
    }

    #[test]
    fn values_are_identical_not_equal() {
        let same = |a: &str, b: &str| data_value(a).unwrap() == data_value(b).unwrap();
        // One number in every datatype below xsd:decimal, whatever its lexical form.
        for other in [
            xsd("1", "integer"),
            xsd("+001", "integer"),
            xsd("1.0", "decimal"),
            xsd("1.", "decimal"),
            xsd("1", "byte"),
            xsd("01", "unsignedLong"),
            xsd("1", "nonNegativeInteger"),
        ] {
            assert!(same(&xsd("1", "positiveInteger"), &other), "{other}");
        }
        assert!(same(&xsd("-0", "integer"), &xsd("0.00", "decimal")));
        assert!(same(&xsd("true", "boolean"), &xsd("1", "boolean")));
        assert!(same(&xsd("1.50E1", "double"), &xsd("15", "double")));
        assert!(same(&xsd("NaN", "float"), &xsd("NaN", "float")));
        // Midnight at the end of a day is the start of the next one; a zone of +00:00 is UTC.
        assert!(same(
            &xsd("2024-12-31T24:00:00Z", "dateTime"),
            &xsd("2025-01-01T00:00:00.000+00:00", "dateTimeStamp"),
        ));
        for (a, b) in [
            // The examples of the OWL 2 Structural Specification, sections 4.2 and 4.7.
            (xsd("17", "double"), xsd("17", "integer")),
            (xsd("+0", "float"), xsd("-0", "float")),
            (
                xsd("1956-06-25T04:00:00-05:00", "dateTime"),
                xsd("1956-06-25T10:00:00+01:00", "dateTime"),
            ),
            (xsd("1", "float"), xsd("1", "double")),
            (xsd("1", "boolean"), xsd("1", "integer")),
            (xsd("1", "integer"), "\"1\"".into()),
            ("\"chat\"@en".into(), "\"chat\"@fr".into()),
            ("\"chat\"@en".into(), "\"chat\"".into()),
            ("\"chat\"@en".into(), "\"chat\"@en--ltr".into()),
            (
                xsd("2024-01-01T00:00:00", "dateTime"),
                xsd("2024-01-01T00:00:00Z", "dateTime"),
            ),
            (xsd("2024-01-01", "date"), xsd("2024-01-01Z", "date")),
        ] {
            assert!(!same(&a, &b), "{a} {b}");
        }
        for unknown in [
            "http://ex/a",
            "_:b",
            "\"a",
            "\"x\"^^<http://ex/dt>",
            &xsd("abc", "integer"),
            &xsd("a b", "token"),
        ] {
            assert_eq!(data_value(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn ill_typed_literals_have_a_datatype_and_no_value() {
        for (lexical, local) in [
            ("abc", "integer"),
            (" 1", "integer"),
            ("256", "unsignedByte"),
            ("-1", "nonNegativeInteger"),
            ("1e3", "decimal"),
            ("yes", "boolean"),
            ("2023-02-29T00:00:00", "dateTime"),
            ("2024-01-01T00:00:00", "dateTimeStamp"),
        ] {
            let id = xsd(lexical, local);
            assert_eq!(
                ill_typed(&id),
                Some(&*format!("{}{local}", xsd::NS)),
                "{id}"
            );
            assert_eq!(data_value(&id), None, "{id}");
        }
        for fine in ["\"a\"", "\"a\"@en", "\"x\"^^<http://ex/dt>", "http://ex/a"] {
            assert_eq!(ill_typed(fine), None, "{fine}");
        }
        // The year needs more than 64 bits.
        let beyond = xsd("9223372036854775808-01-01", "date");
        assert_eq!(ill_typed(&beyond), None);
        assert_eq!(data_value(&beyond), None);
    }

    /// The tables of section 3 of "rdf:PlainLiteral: A Datatype for RDF Plain Literals".
    #[test]
    fn plain_literals_have_a_language_tag_in_their_lexical_form() {
        let plain = |lexical: &str| format!("\"{lexical}\"^^<{PLAIN_LITERAL}>");
        for (lexical, value) in [
            ("Family Guy@en", "\"Family Guy\"@en"),
            ("Family Guy@EN", "\"Family Guy\"@en"),
            ("Family Guy@FOX@en", "\"Family Guy@FOX\"@en"),
            ("Family Guy@", "\"Family Guy\""),
            ("Family Guy@FOX@", "\"Family Guy@FOX\""),
            ("@", "\"\""),
            ("a\\n\\\"b\\\"@de-AT", "\"a\\n\\\"b\\\"\"@de-at"),
        ] {
            let id = plain(lexical);
            assert_eq!(data_value(&id).as_deref(), Some(value), "{id}");
            assert_eq!(data_value(value).as_deref(), Some(value), "{id}");
            assert_eq!(ill_typed(&id), None, "{id}");
        }
        for lexical in ["Family Guy", "Family Guy@12", "", "a@en b", "a@en--ltr"] {
            let id = plain(lexical);
            assert_eq!(ill_typed(&id), Some(PLAIN_LITERAL), "{id}");
            assert_eq!(data_value(&id), None, "{id}");
        }
    }

    #[test]
    fn value_spaces_contain_values_whatever_the_datatype_of_the_literal() {
        let within = |id: &str, datatype: &str| in_datatype(&data_value(id).unwrap(), datatype);
        let types = |id: &str| -> Vec<&str> {
            let all = [
                "decimal integer nonNegativeInteger nonPositiveInteger positiveInteger",
                "negativeInteger long int short byte unsignedLong unsignedInt unsignedShort",
                "unsignedByte float double string boolean dateTime dateTimeStamp date",
            ];
            let holds = |local: &&str| within(id, &format!("{}{local}", xsd::NS)) == Some(true);
            all.iter()
                .flat_map(|l| l.split(' '))
                .filter(holds)
                .collect()
        };
        assert_eq!(
            types(&xsd("200.0", "decimal")).join(" "),
            "decimal integer nonNegativeInteger positiveInteger long int short unsignedLong \
             unsignedInt unsignedShort unsignedByte"
        );
        assert_eq!(
            types(&xsd("-128", "integer")).join(" "),
            "decimal integer nonPositiveInteger negativeInteger long int short byte"
        );
        assert_eq!(
            types(&xsd("18446744073709551616", "integer")).join(" "),
            "decimal integer nonNegativeInteger positiveInteger"
        );
        assert_eq!(types(&xsd("0.5", "decimal")), ["decimal"]);
        assert_eq!(types(&xsd("5", "double")), ["double"]);
        assert_eq!(types("\"5\""), ["string"]);
        assert_eq!(types("\"5\"@en"), [""; 0]);
        assert_eq!(
            types(&xsd("2024-01-01T00:00:00Z", "dateTime")),
            ["dateTime", "dateTimeStamp"]
        );
        assert_eq!(types(&xsd("2024-01-01T00:00:00", "dateTime")), ["dateTime"]);
        for (id, plain, lang, dir) in [
            ("\"a\"", true, false, false),
            ("\"a\"@en", true, true, false),
            ("\"a\"@en--rtl", false, false, true),
            (&*xsd("1", "integer"), false, false, false),
        ] {
            assert_eq!(within(id, RDFS_LITERAL), Some(true), "{id}");
            assert_eq!(within(id, PLAIN_LITERAL), Some(plain), "{id}");
            assert_eq!(within(id, RDF_LANG_STRING), Some(lang), "{id}");
            assert_eq!(within(id, RDF_DIR_LANG_STRING), Some(dir), "{id}");
            // Nothing is concluded about datatypes whose value spaces are not known.
            assert_eq!(within(id, &format!("{}anyURI", xsd::NS)), None, "{id}");
            assert_eq!(within(id, "http://ex/dt"), None, "{id}");
        }
    }
}
