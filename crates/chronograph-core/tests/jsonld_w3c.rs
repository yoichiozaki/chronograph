//! W3C JSON-LD 1.1, toRdf, fromRdf and compact. See tests/data/w3c-jsonld/LICENSE.md.
//! Neither the manifests nor the expected JSON are read with the parser under test.

#[path = "common/json.rs"]
mod json;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chronograph_core::Error;
use chronograph_core::rdf::jsonld::{Options, RdfDirection};
use chronograph_core::rdf::{self, Format};
use json::{Json, parse_json};

const ROOT: &str = "https://w3c.github.io/json-ld-api/tests/";

fn directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/w3c-jsonld/json-ld-api")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(directory().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn contexts() -> BTreeMap<String, String> {
    let mut documents = BTreeMap::new();
    for path in ["toRdf", "toRdf/c031"] {
        for file in std::fs::read_dir(directory().join(path)).unwrap() {
            let file = file.unwrap();
            let name = file.file_name().into_string().unwrap();
            if name.ends_with(".jsonld") {
                let name = format!("{path}/{name}");
                documents.insert(format!("{ROOT}{name}"), read(&name));
            }
        }
    }
    documents
}

// JSON-LD object comparison: the order of @list (and of arrays within JSON
// literals) matters. Blank nodes retain their N-Quads labels in this API.
fn normalized(value: Json, ordered: bool, literal: bool) -> Json {
    match value {
        Json::Obj(mut fields) => {
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            let json = fields
                .iter()
                .any(|(key, v)| key == "@type" && matches!(v, Json::Str(t) if t == "@json"));
            Json::Obj(
                fields
                    .into_iter()
                    .map(|(k, v)| {
                        let json_value = literal || (json && k == "@value");
                        let keep = k == "@list" || json_value;
                        (k, normalized(v, keep, json_value))
                    })
                    .collect(),
            )
        }
        Json::Arr(values) => {
            let mut values: Vec<_> = values
                .into_iter()
                .map(|v| normalized(v, literal, literal))
                .collect();
            if !ordered {
                values.sort_by_cached_key(|v| format!("{v:?}"));
            }
            Json::Arr(values)
        }
        other => other,
    }
}

fn check(case: &Json, suite: &str, options: &mut Options) -> Result<(), String> {
    let input = case.get("input").unwrap().str();
    let text = read(input);
    let option = |name| case.get("option").and_then(|opts| opts.get(name));
    options.expand_context = option("expandContext").map(|url| format!("{ROOT}{}", url.str()));
    options.rdf_direction = option("rdfDirection").map(|mode| match mode.str() {
        "i18n-datatype" => RdfDirection::I18nDatatype,
        "compound-literal" => RdfDirection::CompoundLiteral,
        _ => panic!("unknown rdfDirection"),
    });
    options.use_native_types = option("useNativeTypes") == Some(&Json::Bool(true));
    options.use_rdf_type = option("useRdfType") == Some(&Json::Bool(true));
    let url = format!("{ROOT}{input}");
    let base = option("base").map_or(url.as_str(), Json::str);
    let result = if suite == "toRdf" {
        options.dropped = Some(rdf::Dropped::default());
        options.parse_dataset(&text, Some(base)).map(|got| {
            if let Some(output) = case.get("expect") {
                let expected =
                    rdf::parse_dataset(&read(output.str()), Format::NQuads, None).unwrap();
                if expected.is_empty()
                    && !text.trim().is_empty()
                    && options.dropped.as_ref().unwrap().count() == 0
                {
                    return Err("empty result but no drop reported".into());
                }
                if !got.is_isomorphic(&expected, &Default::default()).unwrap() {
                    return Err(format!(
                        "got {}expected {}",
                        got.to_nquads(),
                        expected.to_nquads()
                    ));
                }
            }
            Ok(())
        })
    } else {
        let result = if suite == "compact" {
            let boolean = |name| {
                option(name).map(|v| match v {
                    Json::Bool(b) => *b,
                    _ => panic!("invalid {name}"),
                })
            };
            options.context = Some(read(case.get("context").unwrap().str()));
            options.compact_arrays = boolean("compactArrays");
            options.compact_to_relative = boolean("compactToRelative");
            options.compact(&text, Some(base))
        } else {
            let data = rdf::parse_dataset(&text, Format::NQuads, None).unwrap();
            options.write(&data)
        };
        result.map(|got| {
            if let Some(output) = case.get("expect") {
                let expected = read(output.str());
                // Compacted lists and JSON literals can be hidden behind aliases.
                let ordered = suite == "compact";
                if normalized(parse_json(&got), ordered, ordered)
                    != normalized(parse_json(&expected), ordered, ordered)
                {
                    return Err(format!("got {got}\nexpected {expected}"));
                }
                if suite == "compact" {
                    // a038 assigns conflicting indexes to one node. This is
                    // valid for compaction but not for conversion to RDF.
                    let data = if case.get("@id").unwrap().str() == "#ta038" {
                        rdf::parse_dataset("<urn:s> <urn:p> \"value\" .", Format::NQuads, None)
                            .unwrap()
                    } else {
                        options
                            .parse_dataset(&text, Some(base))
                            .map_err(|e| e.to_string())?
                    };
                    let written = options.write(&data).map_err(|e| e.to_string())?;
                    let read_back = options
                        .parse_dataset(&written, None)
                        .map_err(|e| e.to_string())?;
                    if !data.is_isomorphic(&read_back, &Default::default()).unwrap() {
                        return Err(format!("dataset changed after writing {written}"));
                    }
                }
            }
            Ok(())
        })
    };
    let expected_error = case.get("expectErrorCode").map(Json::str);
    match (result, expected_error) {
        (Ok(check), None) => check,
        (Err(Error::RdfSyntax { message, .. } | Error::InvalidArgument(message)), Some(code))
            if message.split(':').next() == Some(code) =>
        {
            Ok(())
        }
        (Ok(_), Some(code)) => Err(format!("expected {code}, no error")),
        (Err(e), code) => Err(format!("expected {}, got {e}", code.unwrap_or("success"))),
    }
}

#[test]
fn w3c_jsonld_test_suites() {
    let mut failures = Vec::new();
    for (suite, expected) in [
        ("toRdf", [340, 93, 16, 19]),
        ("fromRdf", [51, 2, 0, 1]),
        ("compact", [226, 8, 0, 13]),
    ] {
        let mut options = Options {
            contexts: contexts(),
            ..Options::default()
        };
        let manifest = parse_json(&read(&format!("{suite}-manifest.jsonld")));
        assert_eq!(manifest.get("baseIri").unwrap().str(), ROOT);
        let Some(Json::Arr(sequence)) = manifest.get("sequence") else {
            panic!("no sequence")
        };
        let mut counts = [0; 4];
        let mut excluded = Vec::new();
        for case in sequence {
            let id = case.get("@id").unwrap().str();
            // All exclusions, including the two generalized RDF cases, request 1.0
            // processing or are marked as specific to the 1.0 specification.
            if ["specVersion", "processingMode"].iter().any(|key| {
                case.get("option").and_then(|o| o.get(key)).map(Json::str) == Some("json-ld-1.0")
            }) {
                counts[3] += 1;
                excluded.push(id);
                continue;
            }
            let Some(Json::Arr(types)) = case.get("@type") else {
                panic!("no type")
            };
            let kind = match types[0].str() {
                "jld:PositiveEvaluationTest" => 0,
                "jld:NegativeEvaluationTest" => 1,
                "jld:PositiveSyntaxTest" => 2,
                other => panic!("unexpected kind {other}"),
            };
            counts[kind] += 1;
            assert_eq!(case.get("expect").is_some(), kind == 0);
            assert_eq!(case.get("expectErrorCode").is_some(), kind == 1);
            if let Err(problem) = check(case, suite, &mut options) {
                failures.push(format!(
                    "{suite}{id} {}: {problem}",
                    case.get("name").unwrap().str()
                ));
            }
        }
        assert_eq!(counts, expected, "{suite}");
        let one_only: &[&str] = if suite == "toRdf" {
            &[
                "#t0118", "#tc029", "#te014", "#te026", "#te038", "#te071", "#te075", "#te115",
                "#te116", "#tep02", "#ter02", "#ter03", "#ter21", "#ter24", "#ter32", "#ter42",
                "#tpi01", "#tso01", "#ttn01",
            ]
        } else if suite == "compact" {
            &[
                "#t0038", "#t0075", "#t0106", "#te001", "#tep05", "#tep07", "#tep10", "#tep11",
                "#tep12", "#tep13", "#tep14", "#tep15", "#tp001",
            ]
        } else {
            &["#t0008"]
        };
        assert_eq!(
            excluded, one_only,
            "{suite}: update the reasons in docs/rdf.md"
        );
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
