//! Inverse context creation, term selection and IRI compaction (§§4.3, 4.4, 6.2).

use std::collections::BTreeMap;
use std::rc::Rc;

use super::context::{Context, Definition, reserved};
use super::json::{Json, Object};
use super::{Processor, iri, lex};
use crate::{Result, cancel};

pub(super) struct Inverse {
    terms: BTreeMap<Rc<str>, BTreeMap<String, Terms>>,
    prefixes: Vec<(Rc<str>, Rc<str>)>,
}

struct Terms {
    any: Rc<str>,
    types: BTreeMap<Rc<str>, Rc<str>>,
    languages: BTreeMap<Rc<str>, Rc<str>>,
}

fn language(lang: Option<&str>, dir: Option<&str>, fallback: &str) -> String {
    match dir {
        Some(dir) => format!("{}_{dir}", lang.unwrap_or_default()),
        None => lang.unwrap_or(fallback).into(),
    }
}

impl Terms {
    fn add(&mut self, term: &Rc<str>, d: &Definition, default: &Rc<str>) {
        let mut ty = |key| {
            self.types.entry(key).or_insert_with(|| term.clone());
        };
        let mut lang = |key| {
            self.languages.entry(key).or_insert_with(|| term.clone());
        };
        if d.reverse {
            ty("@reverse".into());
        } else if d.ty.as_deref() == Some("@none") {
            lang("@any".into());
            ty("@any".into());
        } else if let Some(t) = &d.ty {
            ty(t.clone());
        } else if d.language.is_some() || d.direction.is_some() {
            lang(
                language(
                    d.language.as_ref().and_then(|l| l.as_deref()),
                    d.direction.flatten().map(|d| d.as_str()),
                    if d.language.is_some() {
                        "@null"
                    } else {
                        "@none"
                    },
                )
                .into(),
            );
        } else {
            lang(default.clone());
            lang("@none".into());
            ty("@none".into());
        }
    }
}

impl Inverse {
    pub(super) fn new(p: &Processor, ctx: &Context) -> Result<Self> {
        let mut inverse = Self {
            terms: BTreeMap::new(),
            prefixes: Vec::new(),
        };
        p.spend(ctx.language.as_deref().map_or(0, str::len))?;
        let default: Rc<str> = language(
            ctx.language.as_deref(),
            ctx.direction.map(|d| d.as_str()),
            "@none",
        )
        .into();
        let mut ordered = Vec::new();
        for (term, d) in ctx.terms.iter() {
            p.spend(32 + term.len())?;
            if let Some(iri) = &d.iri {
                p.spend(iri.len() + default.len())?;
                ordered.push((term.chars().count(), term, iri, d));
            }
        }
        // Keep only the first term for each combination of container and mapping.
        cancel::sort_by(&mut ordered, |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        for (_, term, iri, d) in ordered {
            cancel::poll();
            if d.prefix {
                inverse.prefixes.push((term.clone(), iri.clone()));
            }
            let container = if d.container.is_empty() {
                "@none".into()
            } else {
                d.container.iter().map(AsRef::as_ref).collect()
            };
            inverse
                .terms
                .entry(iri.clone())
                .or_default()
                .entry(container)
                .or_insert_with(|| Terms {
                    any: term.clone(),
                    types: BTreeMap::new(),
                    languages: BTreeMap::new(),
                })
                .add(term, d, &default);
        }
        Ok(inverse)
    }

    pub(super) fn iri(
        &self,
        p: &Processor,
        ctx: &Context,
        iri: &str,
        value: Option<&Json>,
        vocab: bool,
        reverse: bool,
    ) -> Result<String> {
        p.spend(iri.len())?;
        if vocab {
            if let Some(map) = self.terms.get(iri)
                && let Some(term) = self.select(p, ctx, map, value, reverse)?
            {
                p.spend(term.len())?;
                return Ok(term.to_string());
            }
            if let Some(ns) = &ctx.vocab
                && let Some(suffix) = iri.strip_prefix(ns.as_ref())
                && !suffix.is_empty()
                && ctx.term(suffix).is_none()
                && p.iri(ctx, suffix, true, false)?.as_deref() == Some(iri)
            {
                return Ok(suffix.into());
            }
        }
        let mut best: Option<(usize, String)> = None;
        for (prefix, ns) in &self.prefixes {
            p.spend(16 + ns.len().min(iri.len()))?;
            let Some(rest) = iri.strip_prefix(ns.as_ref()) else {
                continue;
            };
            if rest.is_empty() || rest.starts_with("//") || &**prefix == "_" {
                continue;
            }
            p.spend(prefix.len() + rest.len())?;
            let candidate = format!("{prefix}:{rest}");
            if let Some(d) = ctx.term(&candidate)
                && (value.is_some() || d.iri.as_deref() != Some(iri))
            {
                continue;
            }
            let choice = (candidate.chars().count(), candidate);
            if best.as_ref().is_none_or(|previous| choice < *previous) {
                best = Some(choice);
            }
        }
        if let Some((_, name)) = best {
            return Ok(name);
        }
        if let Some((scheme, rest)) = iri.split_once(':')
            && !rest.starts_with("//")
            && scheme != "_"
            && ctx.term(scheme).is_some_and(|d| d.prefix)
        {
            return Err(lex::syntax_error(p.text, 0, "IRI confused with prefix"));
        }
        if !vocab
            && p.options.compact_to_relative != Some(false)
            && let Some(base) = &ctx.base
        {
            p.spend(base.len())?;
            if let Some(name) = relative(ctx, base, iri)
                && p.iri(ctx, &name, false, true)?.as_deref() == Some(iri)
            {
                return Ok(name);
            }
        }
        Ok(iri.into())
    }

    fn select<'a>(
        &self,
        p: &Processor,
        ctx: &Context,
        map: &'a BTreeMap<String, Terms>,
        value: Option<&Json>,
        reverse: bool,
    ) -> Result<Option<&'a Rc<str>>> {
        let empty = Object::new();
        let obj = value.and_then(Json::object).unwrap_or(&empty);
        let (containers, mapping) = preferences(p, obj, reverse)?;
        let key = match &mapping {
            Mapping::Any => return Ok(containers.iter().find_map(|&c| map.get(c).map(|t| &t.any))),
            Mapping::Language(k) | Mapping::Type(k) => k.as_str(),
        };
        let mut keys = Vec::new();
        if key == "@reverse" {
            keys.push("@reverse");
        }
        if matches!(key, "@id" | "@reverse")
            && let Some(id) = obj.get("@id").and_then(Json::string)
        {
            // Only a matching term can prefer @vocab. The property scope
            // that will apply to the identifier may reset a shadowing prefix.
            if self.terms.contains_key(id)
                && ctx
                    .term(&self.iri(p, ctx, id, None, true, false)?)
                    .and_then(|d| d.iri.as_deref())
                    == Some(id)
            {
                keys.extend(["@vocab", "@id"]);
            } else {
                keys.extend(["@id", "@vocab"]);
            }
        } else {
            keys.push(key);
        }
        keys.extend(["@none", "@any"]);
        if let Some(i) = key.find('_') {
            keys.push(&key[i..]);
        }
        for terms in containers.iter().filter_map(|&c| map.get(c)) {
            let choices = if matches!(mapping, Mapping::Type(_)) {
                &terms.types
            } else {
                &terms.languages
            };
            if let Some(term) = keys.iter().find_map(|&key| choices.get(key)) {
                return Ok(Some(term));
            }
        }
        Ok(None)
    }
}

enum Mapping {
    Any,
    Language(String),
    Type(String),
}

fn value_mapping(obj: &Object, indexed: bool) -> Mapping {
    let lang = obj.get("@language").and_then(Json::string);
    let dir = obj.get("@direction").and_then(Json::string);
    if !indexed && (lang.is_some() || dir.is_some()) {
        Mapping::Language(language(lang, dir, "@null").to_ascii_lowercase())
    } else if let Some(ty) = obj.get("@type").and_then(Json::string) {
        Mapping::Type(ty.into())
    } else {
        Mapping::Language("@null".into())
    }
}

fn list_mapping(p: &Processor, list: &[Json]) -> Result<Mapping> {
    let mut common_type = None;
    let mut common_lang = None;
    for item in list {
        p.spend(16)?;
        let value = item.object().filter(|o| o.contains_key("@value"));
        let (ty, lang) = match value.map(|obj| value_mapping(obj, false)) {
            Some(Mapping::Language(l)) => ("@none".into(), l),
            Some(Mapping::Type(t)) => (t, "@none".into()),
            _ => ("@id".into(), "@none".into()),
        };
        if common_type.as_ref().is_some_and(|t| *t != ty) {
            common_type = Some("@none".into());
        } else {
            common_type = Some(ty);
        }
        if common_lang.is_none() {
            common_lang = Some(lang);
        } else if value.is_some() && common_lang.as_ref() != Some(&lang) {
            common_lang = Some("@none".into());
        }
        if common_type.as_deref() == Some("@none") && common_lang.as_deref() == Some("@none") {
            break;
        }
    }
    Ok(match common_type {
        None => Mapping::Any,
        Some(t) if t != "@none" => Mapping::Type(t),
        _ => Mapping::Language(common_lang.unwrap_or_default()),
    })
}

fn preferences(p: &Processor, obj: &Object, reverse: bool) -> Result<(Vec<&'static str>, Mapping)> {
    let indexed = obj.contains_key("@index");
    let graph = obj.contains_key("@graph")
        && obj
            .keys()
            .all(|k| matches!(&**k, "@graph" | "@id" | "@index"));
    let mut containers = Vec::new();
    if indexed && !graph {
        containers.extend(["@index", "@index@set"]);
    }
    let mapping = if reverse {
        containers.push("@set");
        Mapping::Type("@reverse".into())
    } else if let Some(list) = obj.get("@list") {
        if !indexed {
            containers.push("@list");
        }
        list_mapping(p, list.items())?
    } else if graph {
        let named = obj.contains_key("@id");
        for present in [true, false] {
            if indexed == present {
                containers.extend(["@graph@index", "@graph@index@set"]);
            }
            if named == present {
                containers.extend(["@graph@id", "@graph@id@set"]);
            }
            if present {
                containers.extend(["@graph", "@graph@set", "@set"]);
            }
        }
        containers.extend(["@index", "@index@set"]);
        Mapping::Type("@id".into())
    } else if obj.contains_key("@value") {
        if !indexed && (obj.contains_key("@language") || obj.contains_key("@direction")) {
            containers.extend(["@language", "@language@set"]);
        }
        containers.push("@set");
        value_mapping(obj, indexed)
    } else {
        containers.extend(["@id", "@id@set", "@type", "@set@type", "@set"]);
        Mapping::Type("@id".into())
    };
    containers.push("@none");
    if !indexed {
        containers.extend(["@index", "@index@set"]);
    }
    if obj.len() == 1 && obj.get("@value").and_then(Json::string).is_some() {
        containers.extend(["@language", "@language@set"]);
    }
    Ok((containers, mapping))
}

// Remove only whole, common directory segments. A bare filename is retained
// when the target equals the document, but not for query and fragment links.
fn relative(ctx: &Context, base: &str, target: &str) -> Option<String> {
    let b = iri::split(base);
    let t = iri::split(target);
    if b.scheme != t.scheme
        || b.authority != t.authority
        || (t.authority.is_none() && !t.path.starts_with('/'))
    {
        return None;
    }
    let mut name = String::new();
    if b.path != t.path || (t.query.is_none() && (t.fragment.is_none() || b.query.is_some())) {
        let base_path = b.path.strip_prefix('/').unwrap_or(b.path);
        let mut path = t.path.strip_prefix('/').unwrap_or(t.path);
        for dir in base_path.split_inclusive('/').filter(|s| s.ends_with('/')) {
            if name.is_empty()
                && let Some(rest) = path.strip_prefix(dir)
            {
                path = rest;
            } else {
                name.push_str("../");
            }
        }
        let first = path.split('/').next().unwrap_or_default();
        if name.is_empty() && (first.is_empty() || first.contains(':')) {
            name.push_str("./");
        }
        name.push_str(path);
    }
    if let Some(query) = t.query {
        name.push('?');
        name.push_str(query);
    }
    if let Some(fragment) = t.fragment {
        name.push('#');
        name.push_str(fragment);
    }
    if reserved(&name) || ctx.keyword(&name).is_some() {
        name.insert_str(0, "./");
    }
    Some(name)
}
