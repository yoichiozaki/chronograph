//! Context processing, term definitions and IRI expansion (§§4.1, 4.2, 5.2).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::super::{BaseDirection, iri};
use super::json::{self, Json, Object, Value};
use super::{MAX_STEPS, Processor};
use crate::{Error, Result, cancel};

#[derive(Clone, Default)]
pub(super) struct Context {
    pub previous: Option<Rc<Self>>,
    pub base: Option<Rc<str>>,
    pub language: Option<Rc<str>>,
    pub direction: Option<BaseDirection>,
    pub vocab: Option<Rc<str>>,
    pub terms: Rc<BTreeMap<Rc<str>, Rc<Definition>>>,
    // A null context on each of many siblings must not rescan the table.
    protected_terms: usize,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Definition {
    pub iri: Option<Rc<str>>,
    protected: bool,
    pub prefix: bool,
    pub reverse: bool,
    pub ty: Option<Rc<str>>,
    pub language: Option<Option<Rc<str>>>,
    pub direction: Option<Option<BaseDirection>>,
    pub container: BTreeSet<Rc<str>>,
    pub index: Option<Rc<str>>,
    pub scope: Option<Scope>,
    pub nest: Option<Rc<str>>,
}

#[derive(Clone)]
pub(super) struct Scope {
    context: Json,
    url: Option<Rc<str>>,
    /// Whether it comes from `expand_context`, which its positions then refer to.
    supplied: bool,
}

// Where it was read is not part of the definition of a protected term.
impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        self.context == other.context && self.url == other.url
    }
}

impl Context {
    pub fn term(&self, key: &str) -> Option<&Definition> {
        self.terms.get(key).map(Rc::as_ref)
    }

    pub fn scope(&self, key: &str) -> Option<&Scope> {
        self.term(key)?.scope.as_ref()
    }

    pub fn keyword(&self, key: &str) -> Option<&str> {
        self.term(key)?.iri.as_deref().filter(|s| keyword(s))
    }

    pub fn has(&self, key: &str, container: &str) -> bool {
        self.term(key)
            .is_some_and(|d| d.container.contains(container))
    }
}

pub(super) fn keyword(s: &str) -> bool {
    matches!(
        s,
        "@base"
            | "@container"
            | "@context"
            | "@direction"
            | "@graph"
            | "@id"
            | "@import"
            | "@included"
            | "@index"
            | "@json"
            | "@language"
            | "@list"
            | "@nest"
            | "@none"
            | "@prefix"
            | "@propagate"
            | "@protected"
            | "@reverse"
            | "@set"
            | "@type"
            | "@value"
            | "@version"
            | "@vocab"
    )
}

pub(super) fn reserved(s: &str) -> bool {
    s.starts_with('@') && s.len() > 1 && s[1..].bytes().all(|b| b.is_ascii_alphabetic())
}

fn special(key: &str) -> bool {
    matches!(
        key,
        "@base"
            | "@direction"
            | "@import"
            | "@language"
            | "@propagate"
            | "@protected"
            | "@version"
            | "@vocab"
    )
}

fn compact(s: &str) -> Option<(&str, &str)> {
    s.split_once(':').filter(|(p, _)| !p.is_empty())
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Local,
    Property,
    Type,
    Validate,
}

impl Processor<'_> {
    pub(super) fn iri(
        &self,
        ctx: &Context,
        value: &str,
        vocab: bool,
        relative: bool,
    ) -> Result<Option<String>> {
        self.spend(value.len())?;
        if keyword(value) {
            return Ok(Some(value.into()));
        }
        if reserved(value) {
            return Ok(None);
        }
        if let Some(d) = ctx.term(value)
            && (vocab || d.iri.as_deref().is_some_and(keyword))
        {
            if let Some(iri) = &d.iri {
                self.spend(iri.len())?;
            }
            return Ok(d.iri.as_deref().map(str::to_owned));
        }
        if let Some((prefix, suffix)) = compact(value) {
            if prefix != "_"
                && !suffix.starts_with("//")
                && let Some(ns) = ctx
                    .term(prefix)
                    .filter(|d| d.prefix)
                    .and_then(|d| d.iri.as_deref())
            {
                self.spend(ns.len())?;
                return Ok(Some(format!("{ns}{suffix}")));
            }
            if prefix == "_" || suffix.starts_with("//") || iri::is_absolute(value) {
                return Ok(Some(value.into()));
            }
        }
        if vocab && let Some(ns) = &ctx.vocab {
            self.spend(ns.len())?;
            return Ok(Some(format!("{ns}{value}")));
        }
        if relative && let Some(base) = &ctx.base {
            self.spend(base.len())?;
            if let Ok(resolved) = iri::resolve(base, value) {
                return Ok(Some(resolved));
            }
        }
        // The conversion to RDF drops references that remain relative.
        Ok(Some(value.into()))
    }

    pub(super) fn initial(&mut self) -> Result<Context> {
        let ctx = Context {
            base: self.original.clone(),
            ..Context::default()
        };
        let Some(extra) = self.options.expand_context.as_deref() else {
            return Ok(ctx);
        };
        self.in_expand_context(0, |p| p.local(ctx, &Self::supplied_context(extra)?, 0))
    }

    pub(super) fn supplied_context(extra: &str) -> Result<Json> {
        let text = extra.trim_start_matches([' ', '\t', '\r', '\n', '\u{feff}']);
        let extra = if text.starts_with(['{', '[', '"']) || text.trim_end() == "null" {
            json::parse(extra)?
        } else {
            Json {
                value: Value::Str(extra.into()),
                at: 0,
                key_at: 0,
                size: extra.len(),
            }
        };
        let local = extra
            .object()
            .and_then(|m| m.get("@context"))
            .unwrap_or(&extra);
        Ok(local.clone())
    }

    pub(super) fn local(&mut self, ctx: Context, local: &Json, depth: usize) -> Result<Context> {
        self.context(ctx, local, self.original.clone(), Mode::Local, depth)
    }

    /// Applies the scoped context of a term, which `user` in the document needs.
    pub(super) fn scoped<'c>(
        &mut self,
        ctx: Cow<'c, Context>,
        scope: Option<&Scope>,
        property: bool,
        user: &Json,
        depth: usize,
    ) -> Result<Cow<'c, Context>> {
        let Some(scope) = scope else { return Ok(ctx) };
        let ctx = ctx.into_owned();
        let mode = if property { Mode::Property } else { Mode::Type };
        let apply = |p: &mut Self| p.context(ctx, &scope.context, scope.url.clone(), mode, depth);
        let ctx = if scope.supplied {
            self.in_expand_context(user.at, apply)
        } else {
            apply(self)
        };
        ctx.map(Cow::Owned)
    }

    fn url(&self, base: Option<&str>, value: &Json, name: &str) -> Result<String> {
        if iri::is_absolute(name) {
            return Ok(name.into());
        }
        if let Some(base) = base {
            self.spend(base.len())?;
            if let Ok(url) = iri::resolve(base, name) {
                return Ok(url);
            }
        }
        Err(self.error(
            value,
            format!("loading document failed: cannot resolve {name:?}"),
        ))
    }

    fn document(&mut self, url: &str, source: &Json) -> Result<Json> {
        if let Some(value) = self.loaded.get(url) {
            return Ok(value.clone());
        }
        let Some(text) = self.options.contexts.get(url) else {
            return Err(self.error(
                source,
                format!("loading remote context failed: {url} is not in contexts"),
            ));
        };
        self.spend(text.len())?;
        let doc = json::parse(text).map_err(|error| {
            self.error(
                source,
                format!("loading remote context failed: {url}: {error}"),
            )
        })?;
        let Some(context) = doc.object().and_then(|map| map.get("@context")) else {
            return Err(self.error(
                source,
                format!("invalid remote context: {url} has no @context"),
            ));
        };
        self.loaded.insert(url.into(), context.clone());
        Ok(context.clone())
    }

    fn context(
        &mut self,
        mut ctx: Context,
        local: &Json,
        url: Option<Rc<str>>,
        mode: Mode,
        depth: usize,
    ) -> Result<Context> {
        if depth >= MAX_STEPS {
            return Err(self.error(local, "context overflow: context nesting limit"));
        }
        self.spend(local.size)?;
        let override_protected = matches!(mode, Mode::Property | Mode::Validate);
        let propagate = local
            .object()
            .and_then(|m| m.get("@propagate"))
            .and_then(Json::boolean)
            .unwrap_or(mode != Mode::Type);
        if !propagate && ctx.previous.is_none() {
            ctx.previous = Some(Rc::new(ctx.clone()));
        }
        for item in local.items() {
            self.spend(16)?;
            match &item.value {
                Value::Null => {
                    if !override_protected && ctx.protected_terms != 0 {
                        return Err(self.error(item, "invalid context nullification"));
                    }
                    ctx = Context {
                        base: self.original.clone(),
                        previous: if propagate { None } else { ctx.previous },
                        ..Context::default()
                    };
                }
                Value::Str(name) => {
                    let key = self.url(url.as_deref(), item, name)?;
                    if self.remote.iter().any(|r| **r == key) {
                        if mode == Mode::Validate {
                            continue;
                        }
                        return Err(self.error(
                            item,
                            format!("context overflow: recursive context inclusion of {key}"),
                        ));
                    }
                    let remote = self.document(&key, item)?;
                    let key: Rc<str> = key.into();
                    self.remote.push(key.clone());
                    let next = if mode == Mode::Validate {
                        Mode::Validate
                    } else {
                        Mode::Local
                    };
                    let result = self.context(ctx, &remote, Some(key.clone()), next, depth + 1);
                    self.remote.pop();
                    ctx = result.map_err(|error| match error {
                        Error::RdfSyntax { message, .. } => {
                            self.error(item, format!("{message}: in {key}"))
                        }
                        other => other,
                    })?;
                }
                Value::Object(map) => {
                    if let Some(v) = map.get("@version")
                        && !matches!(&v.value, Value::Number(n) if json::finite(n) == Some(1.1))
                    {
                        return Err(self.error(v, "invalid @version value"));
                    }
                    let mut merged;
                    let mut local = map.as_ref();
                    if let Some(import) = map.get("@import") {
                        let name = import
                            .string()
                            .ok_or_else(|| self.error(import, "invalid @import value"))?;
                        let key = self.url(url.as_deref(), import, name)?;
                        let remote = self.document(&key, import)?;
                        let source = remote.object().ok_or_else(|| {
                            self.error(import, format!("invalid remote context: {key}"))
                        })?;
                        if source.contains_key("@import") {
                            return Err(self.error(
                                import,
                                format!("invalid context entry: nested @import in {key}"),
                            ));
                        }
                        self.spend(remote.size)?;
                        merged = source.clone();
                        merged.extend(map.as_ref().clone());
                        local = &merged;
                    }
                    self.settings(&mut ctx, local)?;
                    let protected = self.flag(local, "@protected", false)?;
                    let mut definitions = Definitions {
                        processor: self,
                        ctx: &mut ctx,
                        local,
                        defined: BTreeMap::new(),
                        protected,
                        override_protected,
                        url: url.clone(),
                    };
                    for key in local.keys().filter(|k| !special(k)) {
                        definitions.define(key, depth)?;
                    }
                    // Validate even an unused scoped context. During validation
                    // a scoped reference back to a remote ancestor is legal.
                    for (key, value) in local {
                        if let Some(nested) = value.object().and_then(|v| v.get("@context"))
                            && let Some(scope) = ctx.scope(key)
                        {
                            self.context(
                                ctx.clone(),
                                nested,
                                scope.url.clone(),
                                Mode::Validate,
                                depth + 1,
                            )
                            .map_err(|e| match e {
                                Error::RdfSyntax { message, .. } => {
                                    self.error(nested, format!("invalid scoped context: {message}"))
                                }
                                other => other,
                            })?;
                        }
                    }
                }
                _ => return Err(self.error(item, "invalid local context")),
            }
        }
        Ok(ctx)
    }

    fn flag(&self, map: &Object, name: &str, default: bool) -> Result<bool> {
        map.get(name).map_or(Ok(default), |v| {
            v.boolean()
                .ok_or_else(|| self.error(v, format!("invalid {name} value")))
        })
    }

    fn language(&self, value: &Json, code: &str) -> Result<Option<Rc<str>>> {
        if value.is_null() {
            return Ok(None);
        }
        value
            .string()
            .map(|s| Some(s.to_ascii_lowercase().into()))
            .ok_or_else(|| self.error(value, code))
    }

    fn direction(&self, value: &Json) -> Result<Option<BaseDirection>> {
        if value.is_null() {
            return Ok(None);
        }
        value
            .string()
            .and_then(BaseDirection::parse)
            .map(Some)
            .ok_or_else(|| self.error(value, "invalid base direction"))
    }

    fn settings(&self, ctx: &mut Context, map: &Object) -> Result<()> {
        if self.remote.is_empty()
            && let Some(v) = map.get("@base")
        {
            ctx.base = if v.is_null() {
                None
            } else {
                let s = v
                    .string()
                    .ok_or_else(|| self.error(v, "invalid base IRI"))?;
                if iri::is_absolute(s)
                    || (!iri::is_reference(s)
                        && compact(s).is_some_and(|(scheme, _)| scheme != "_"))
                {
                    // Even if it is no valid IRI: then what is relative to it gives no triple (toRdf#tli12).
                    Some(s.into())
                } else {
                    let base = self.url(ctx.base.as_deref(), v, s);
                    let base = base.map_err(|_| self.error(v, "invalid base IRI"))?;
                    Some(base.into())
                }
            };
        }
        if let Some(v) = map.get("@vocab") {
            ctx.vocab = if v.is_null() {
                None
            } else {
                let s = v
                    .string()
                    .ok_or_else(|| self.error(v, "invalid vocab mapping"))?;
                let expanded = self
                    .iri(ctx, s, true, true)?
                    .filter(|x| compact(x).is_some())
                    .ok_or_else(|| self.error(v, "invalid vocab mapping"))?;
                Some(expanded.into())
            };
        }
        if let Some(v) = map.get("@language") {
            ctx.language = self.language(v, "invalid default language")?;
        }
        if let Some(v) = map.get("@direction") {
            ctx.direction = self.direction(v)?;
        }
        self.flag(map, "@propagate", true)?;
        Ok(())
    }
}

/// A `false` entry is on the dependency stack. Term and prefix dependencies
/// are evaluated once each, irrespective of their order in the source.
struct Definitions<'a, 'b> {
    processor: &'a Processor<'b>,
    ctx: &'a mut Context,
    local: &'a Object,
    defined: BTreeMap<String, bool>,
    protected: bool,
    override_protected: bool,
    url: Option<Rc<str>>,
}

impl Definitions<'_, '_> {
    fn define(&mut self, term: &str, depth: usize) -> Result<()> {
        cancel::poll();
        let Some(value) = self.local.get(term) else {
            return Ok(());
        };
        let p = self.processor;
        if let Some(done) = self.defined.get(term) {
            return if *done {
                Ok(())
            } else {
                Err(p.error(value, "cyclic IRI mapping"))
            };
        }
        if depth >= MAX_STEPS {
            return Err(p.error(value, "context overflow: term dependency limit"));
        }
        if term.is_empty() {
            return Err(p.error(value, "invalid term definition"));
        }
        if keyword(term) {
            if term != "@type"
                || !value.object().is_some_and(|m| {
                    !m.is_empty()
                        && m.iter().all(|(k, v)| {
                            k == "@protected" || (k == "@container" && v.string() == Some("@set"))
                        })
                })
            {
                return Err(p.error(value, "keyword redefinition"));
            }
        } else if reserved(term) {
            return Ok(());
        }
        self.defined.insert(term.into(), false);
        if Rc::strong_count(&self.ctx.terms) > 1 {
            p.spend(self.ctx.terms.len().saturating_mul(32))?;
        }
        let previous = Rc::make_mut(&mut self.ctx.terms).remove(term);
        if previous.as_ref().is_some_and(|d| d.protected) {
            self.ctx.protected_terms -= 1;
        }
        let mut definition = self.definition(term, value, depth)?;
        if let Some(old) = previous.filter(|d| d.protected && !self.override_protected) {
            if let Some(d) = &mut definition {
                d.protected = true;
            }
            if definition.as_ref() != Some(old.as_ref()) {
                return Err(p.error(value, "protected term redefinition"));
            }
        }
        if let Some(definition) = definition {
            if definition.prefix
                && let (Some(declared), Some(iri)) = (&p.declared, &definition.iri)
            {
                declared.borrow_mut().note(term, iri);
            }
            self.ctx.protected_terms += usize::from(definition.protected);
            Rc::make_mut(&mut self.ctx.terms).insert(term.into(), Rc::new(definition));
        }
        self.defined.insert(term.into(), true);
        Ok(())
    }

    fn expand(&mut self, name: &str, depth: usize) -> Result<Option<String>> {
        if !reserved(name) {
            self.define(name, depth + 1)?;
            // (A term stands for its IRI, whatever it looks like. So it has no prefix that has to be known.)
            if self.ctx.term(name).is_none()
                && let Some((prefix, suffix)) = compact(name)
                && prefix != "_"
                && !suffix.starts_with("//")
            {
                self.define(prefix, depth + 1)?;
            }
        }
        self.processor.iri(self.ctx, name, true, false)
    }

    fn definition(&mut self, term: &str, value: &Json, depth: usize) -> Result<Option<Definition>> {
        let p = self.processor;
        let empty = Object::new();
        let (map, id) = match &value.value {
            Value::Null | Value::Str(_) => (&empty, Some(value)),
            Value::Object(m) => (m.as_ref(), m.get("@id")),
            _ => return Err(p.error(value, "invalid term definition")),
        };
        let mut d = Definition {
            protected: p.flag(map, "@protected", self.protected)?,
            ..Definition::default()
        };
        if let Some(v) = map.get("@type") {
            let invalid = || p.error(v, "invalid type mapping");
            let ty = self
                .expand(v.string().ok_or_else(invalid)?, depth)?
                .ok_or_else(invalid)?;
            if !matches!(ty.as_str(), "@id" | "@vocab" | "@json" | "@none")
                && !iri::is_absolute(&ty)
            {
                return Err(invalid());
            }
            d.ty = Some(ty.into());
        }
        if let Some(rev) = map.get("@reverse") {
            if id.is_some() || map.contains_key("@nest") {
                return Err(p.error(value, "invalid reverse property"));
            }
            let name = rev
                .string()
                .ok_or_else(|| p.error(rev, "invalid IRI mapping"))?;
            if reserved(name) {
                return Ok(None);
            }
            let mapped = self
                .expand(name, depth)?
                .filter(|s| compact(s).is_some())
                .ok_or_else(|| p.error(rev, "invalid IRI mapping"))?;
            d.iri = Some(mapped.into());
            d.reverse = true;
            if let Some(v) = map.get("@container")
                && !v.is_null()
            {
                let c = v
                    .string()
                    .filter(|s| matches!(*s, "@index" | "@set"))
                    .ok_or_else(|| p.error(v, "invalid reverse property"))?;
                d.container.insert(c.into());
            }
            self.index(&mut d, map, depth)?;
            return Ok(Some(d));
        }
        if let Some(id) = id.filter(|id| id.string() != Some(term)) {
            if !id.is_null() {
                let invalid = || p.error(id, "invalid IRI mapping");
                let name = id.string().ok_or_else(invalid)?;
                if reserved(name) && !keyword(name) {
                    return Ok(None);
                }
                let mapped = self.expand(name, depth)?.ok_or_else(invalid)?;
                if mapped == "@context" {
                    return Err(p.error(id, "invalid keyword alias"));
                }
                if compact(&mapped).is_none() && !keyword(&mapped) {
                    return Err(invalid());
                }
                if term.contains('/') || compact(term).is_some_and(|(_, s)| !s.is_empty()) {
                    self.defined.insert(term.into(), true);
                    if self.expand(term, depth)?.as_deref() != Some(mapped.as_str()) {
                        return Err(invalid());
                    }
                }
                d.prefix = value.string().is_some()
                    && !term.contains([':', '/'])
                    && (mapped.starts_with("_:")
                        || mapped.ends_with([':', '/', '?', '#', '[', ']', '@']));
                d.iri = Some(mapped.into());
            }
        } else if let Some((prefix, suffix)) = compact(term) {
            self.define(prefix, depth + 1)?;
            d.iri = Some(
                if let Some(ns) = self.ctx.term(prefix).and_then(|d| d.iri.as_deref()) {
                    p.spend(ns.len())?;
                    format!("{ns}{suffix}").into()
                } else {
                    term.into()
                },
            );
        } else {
            let mapped = p
                .iri(self.ctx, term, true, false)?
                .filter(|s| s == "@type" || compact(s).is_some())
                .ok_or_else(|| p.error(value, "invalid IRI mapping"))?;
            d.iri = Some(mapped.into());
        }
        if let Some(v) = map.get("@container") {
            for c in v.items() {
                let Some(name) = c.string() else {
                    return Err(p.error(v, "invalid container mapping"));
                };
                d.container.insert(name.into());
            }
            let has = |s: &str| d.container.contains(s);
            let n = d.container.len() - usize::from(has("@set"));
            let valid = match n {
                0 => has("@set"),
                1 => {
                    has("@graph")
                        || has("@id")
                        || has("@index")
                        || has("@language")
                        || has("@type")
                        || (has("@list") && !has("@set"))
                }
                2 => has("@graph") && (has("@id") || has("@index")),
                _ => false,
            };
            if !valid || d.container.len() != v.items().len() {
                return Err(p.error(v, "invalid container mapping"));
            }
            if has("@type") {
                if !matches!(d.ty.as_deref(), None | Some("@id" | "@vocab")) {
                    return Err(p.error(v, "invalid type mapping"));
                }
                d.ty.get_or_insert_with(|| "@id".into());
            }
        }
        self.index(&mut d, map, depth)?;
        if let Some(context) = map.get("@context") {
            d.scope = Some(Scope {
                context: context.clone(),
                url: self.url.clone(),
                supplied: p.supplied,
            });
        }
        if !map.contains_key("@type") {
            if let Some(v) = map.get("@language") {
                d.language = Some(p.language(v, "invalid language mapping")?);
            }
            if let Some(v) = map.get("@direction") {
                d.direction = Some(p.direction(v)?);
            }
        }
        if let Some(v) = map.get("@nest") {
            let nest = v
                .string()
                .filter(|s| !keyword(s) || *s == "@nest")
                .ok_or_else(|| p.error(v, "invalid @nest value"))?;
            d.nest = Some(nest.into());
        }
        if let Some(v) = map.get("@prefix") {
            if term.contains([':', '/']) {
                return Err(p.error(v, "invalid term definition"));
            }
            d.prefix = p.flag(map, "@prefix", false)?;
            if d.prefix && d.iri.as_deref().is_some_and(keyword) {
                return Err(p.error(v, "invalid term definition"));
            }
        }
        if map.keys().any(|key| {
            !matches!(
                key.as_str(),
                "@id"
                    | "@type"
                    | "@reverse"
                    | "@language"
                    | "@direction"
                    | "@nest"
                    | "@context"
                    | "@prefix"
                    | "@index"
                    | "@protected"
                    | "@container"
            )
        }) {
            return Err(p.error(value, "invalid term definition"));
        }
        Ok(Some(d))
    }

    fn index(&mut self, d: &mut Definition, map: &Object, depth: usize) -> Result<()> {
        if let Some(v) = map.get("@index") {
            let invalid = || self.processor.error(v, "invalid term definition");
            let index = v
                .string()
                .filter(|_| d.container.contains("@index"))
                .ok_or_else(invalid)?;
            if !self
                .expand(index, depth)?
                .as_deref()
                .is_some_and(iri::is_absolute)
            {
                return Err(self.processor.error(v, "invalid term definition"));
            }
            d.index = Some(index.into());
        }
        Ok(())
    }
}
