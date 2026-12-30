//! JSON-LD 1.1 compaction (§6). Keep the original JSON number tokens, including
//! those in the supplied context and in literals with an explicit datatype.

mod expanded;
pub(super) use expanded::expanded;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::rc::Rc;

use super::context::Context;
use super::inverse::Inverse;
use super::json::{self, Json, Object, Value};
use super::{MAX_STEPS, Processor};
use crate::{Error, Result, cancel};

fn json(value: Value) -> Json {
    Json {
        value,
        at: 0,
        key_at: 0,
        size: 0,
    }
}

fn string(s: &str) -> Json {
    json(Value::Str(s.into()))
}

fn array(items: Vec<Json>) -> Json {
    json(Value::Array(items.into()))
}

fn object(map: Object) -> Json {
    json(Value::Object(Rc::new(map)))
}

// A language or index map, or two aliases of one property, can reorder
// siblings. Compare as a multiset, never sorting inside a list or @json.
fn same_nodes(left: &[Json], right: &[Json]) -> bool {
    fn sorted(items: &[Json]) -> Vec<String> {
        let mut values = items
            .iter()
            .map(|item| {
                let mut text = String::new();
                write(item, &mut text);
                text
            })
            .collect::<Vec<_>>();
        cancel::sort(&mut values);
        values
    }
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            cancel::poll();
            let (Some(a), Some(b)) = (a.object(), b.object()) else {
                return false;
            };
            a.len() == b.len()
                && a.iter().all(|(key, x)| {
                    let Some(y) = b.get(key) else { return false };
                    match (&x.value, &y.value) {
                        (Value::Array(xs), Value::Array(ys)) if key == "@graph" => {
                            same_nodes(xs, ys)
                        }
                        (Value::Array(xs), Value::Array(ys)) => {
                            xs == ys || sorted(xs) == sorted(ys)
                        }
                        _ => x == y,
                    }
                })
        })
}

pub(super) fn write_expanded(nodes: Vec<Json>) -> Result<String> {
    let doc = array(nodes);
    if !doc.fits(json::MAX_DEPTH) {
        return Err(Error::LimitExceeded(
            "JSON-LD expansion nesting limit exceeded".into(),
        ));
    }
    let mut out = String::new();
    write(&doc, &mut out);
    Ok(out)
}

fn write(value: &Json, out: &mut String) {
    cancel::poll();
    match &value.value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(n),
        Value::Str(s) => json::quote(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                json::quote(key, out);
                out.push(':');
                write(item, out);
            }
            out.push('}');
        }
    }
}

// Collect repeated values before freezing the array. Appending to an Rc slice
// for every value would make a large set or language map quadratic.
#[derive(Default)]
struct Members {
    fields: BTreeMap<String, Self>,
    values: Vec<Json>,
    force: bool,
}

impl Members {
    fn field(&mut self, key: String) -> &mut Self {
        self.fields.entry(key).or_default()
    }

    fn add(&mut self, value: Json, force: bool) {
        self.force |= force;
        self.values.push(value);
    }

    fn finish(self) -> Object {
        self.fields
            .into_iter()
            .map(|(key, mut field)| {
                cancel::poll();
                let value = if !field.fields.is_empty() {
                    object(field.finish())
                } else if !field.force && field.values.len() == 1 {
                    field.values.remove(0)
                } else {
                    array(field.values)
                };
                (key, value)
            })
            .collect()
    }
}

struct Active {
    ctx: Context,
    inverse: Inverse,
}

impl Active {
    fn new(p: &Processor, ctx: Context) -> Result<Self> {
        Ok(Self {
            inverse: Inverse::new(p, &ctx)?,
            ctx,
        })
    }

    fn name(&self, p: &Processor, iri: &str) -> Result<String> {
        self.inverse.iri(p, &self.ctx, iri, None, true, false)
    }

    fn id(&self, p: &Processor, iri: &str, vocab: bool) -> Result<Json> {
        Ok(string(
            &self.inverse.iri(p, &self.ctx, iri, None, vocab, false)?,
        ))
    }

    fn value(&self, p: &Processor, key: &str, map: &Object) -> Result<Option<Json>> {
        let def = self.ctx.term(key);
        let ty = def.and_then(|d| d.ty.as_deref());
        let indexed = map.contains_key("@index") && !self.ctx.has(key, "@index");
        if !indexed
            && let Some(id) = map.get("@id").and_then(Json::string)
            && matches!(ty, Some("@id" | "@vocab"))
        {
            return Ok(Some(self.id(p, id, ty == Some("@vocab"))?));
        }
        let Some(value) = map.get("@value") else {
            return Ok(None);
        };
        if indexed || ty == Some("@none") {
            return Ok(None);
        }
        if let Some(datatype) = map.get("@type") {
            return Ok((datatype.string() == ty).then(|| value.clone()));
        }
        let language = def
            .and_then(|d| d.language.as_ref())
            .unwrap_or(&self.ctx.language)
            .as_deref();
        let direction = def
            .and_then(|d| d.direction)
            .unwrap_or(self.ctx.direction)
            .map(|d| d.as_str());
        let matches = map.get("@language").and_then(Json::string) == language
            && map.get("@direction").and_then(Json::string) == direction;
        Ok((matches || value.string().is_none()).then(|| value.clone()))
    }

    fn element(&self, p: &mut Processor, key: &str, item: &Json, depth: usize) -> Result<Json> {
        if depth > MAX_STEPS {
            return Err(p.error(item, "JSON-LD nesting exceeds 32 levels"));
        }
        p.spend(key.len().saturating_add(8))?;
        let Some(map) = item.object() else {
            return Ok(item.clone());
        };
        let simple = map.contains_key("@value") || (map.len() == 1 && map.contains_key("@id"));
        let previous = self.ctx.previous.as_deref().filter(|_| !simple);
        let scope = self.ctx.scope(key);
        let local;
        let active = if previous.is_some() || scope.is_some() {
            let ctx = Cow::Borrowed(previous.unwrap_or(&self.ctx));
            let ctx = p.scoped(ctx, scope, true, item, depth)?;
            local = Self::new(p, ctx.into_owned())?;
            &local
        } else {
            self
        };
        if simple && let Some(value) = active.value(p, key, map)? {
            return Ok(value);
        }
        if let Some(list) = map.get("@list") {
            let values = array(
                list.items()
                    .iter()
                    .map(|v| active.element(p, key, v, depth + 1))
                    .collect::<Result<_>>()?,
            );
            if self.ctx.has(key, "@list") {
                return Ok(values);
            }
            let mut result = Object::from([(active.name(p, "@list")?, values)]);
            if let Some(index) = map.get("@index") {
                result.insert(active.name(p, "@index")?, index.clone());
            }
            return Ok(object(result));
        }
        let mut types = Vec::new();
        if let Some(values) = map.get("@type") {
            for ty in values.items().iter().filter_map(Json::string) {
                types.push(active.name(p, ty)?);
            }
        }
        let mut scoped = None;
        if !map.contains_key("@value") {
            let mut names: Vec<_> = types
                .iter()
                .filter(|name| active.ctx.scope(name).is_some())
                .collect();
            cancel::sort_by(&mut names, |a, b| a.cmp(b));
            for name in names {
                let ctx = scoped.take().unwrap_or(Cow::Borrowed(&active.ctx));
                scoped = Some(p.scoped(ctx, active.ctx.scope(name), false, item, depth)?);
            }
        }
        let typed = scoped.map(|ctx| Self::new(p, ctx.into_owned()));
        let typed = typed.transpose()?;
        let current = typed.as_ref().unwrap_or(active);
        let mut result = Members::default();
        for (iri, values) in map {
            p.spend(iri.len())?;
            match iri.as_str() {
                "@id" => {
                    if let Some(id) = values.string() {
                        result
                            .field(current.name(p, iri)?)
                            .add(current.id(p, id, false)?, false);
                    }
                }
                "@type" => {
                    let alias = current.name(p, iri)?;
                    let force = !map.contains_key("@value")
                        && (!p.arrays() || current.ctx.has(&alias, "@set"));
                    let field = result.field(alias);
                    for name in &types {
                        field.add(string(name), force);
                    }
                }
                "@index" if self.ctx.has(key, "@index") => {}
                "@value" | "@language" | "@direction" | "@index" => {
                    result
                        .field(current.name(p, iri)?)
                        .add(values.clone(), false);
                }
                "@reverse" => {
                    if let Some(reverse) = values.object() {
                        for (property, items) in reverse {
                            current.property(p, &mut result, property, items, true, depth)?;
                        }
                    }
                }
                _ => current.property(p, &mut result, iri, values, false, depth)?,
            }
        }
        Ok(object(result.finish()))
    }

    fn property(
        &self,
        p: &mut Processor,
        result: &mut Members,
        iri: &str,
        values: &Json,
        reverse: bool,
        depth: usize,
    ) -> Result<()> {
        let items = values.items();
        for item in items
            .iter()
            .map(Some)
            .chain(items.is_empty().then_some(None))
        {
            let key = self
                .inverse
                .iri(p, &self.ctx, iri, item.or(Some(values)), true, reverse)?;
            let def = self.ctx.term(&key);
            let has = |name| self.ctx.has(&key, name);
            let force = !p.arrays() || has("@set") || matches!(iri, "@graph" | "@list");
            let mut target = &mut *result;
            if reverse && !def.is_some_and(|d| d.reverse) {
                target = target.field(self.name(p, "@reverse")?);
            }
            if let Some(nest) = def.and_then(|d| d.nest.as_deref()) {
                if nest != "@nest" && self.ctx.keyword(nest) != Some("@nest") {
                    return Err(p.error(values, "invalid @nest value"));
                }
                p.spend(nest.len())?;
                target = target.field(nest.to_owned());
            }
            // Under these terms the whole array means one value. A second
            // list or JSON literal must not turn into part of the first.
            if (has("@list") || def.and_then(|d| d.ty.as_deref()) == Some("@json"))
                && target.fields.contains_key(&key)
                && let Some(item) = item
            {
                target.field(iri.to_owned()).add(item.clone(), true);
                continue;
            }
            let target = target.field(key.clone());
            let Some(item) = item else { continue };
            let Some(map) = item.object() else { continue };
            if let Some(graph) = map.get("@graph")
                && map
                    .keys()
                    .all(|s| matches!(s.as_str(), "@graph" | "@id" | "@index"))
                && iri != "@graph"
            {
                let mut nodes = graph
                    .items()
                    .iter()
                    .map(|v| self.element(p, &key, v, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                if !has("@graph") || (!has("@id") && map.contains_key("@id")) {
                    let mut wrapper = Object::new();
                    let inner = if p.arrays() && nodes.len() == 1 {
                        nodes.remove(0)
                    } else {
                        array(nodes)
                    };
                    wrapper.insert(self.name(p, "@graph")?, inner);
                    if let Some(id) = map.get("@id").and_then(Json::string) {
                        wrapper.insert(self.name(p, "@id")?, self.id(p, id, false)?);
                    }
                    if let Some(index) = map.get("@index") {
                        wrapper.insert(self.name(p, "@index")?, index.clone());
                    }
                    target.add(object(wrapper), force);
                } else if has("@id") || has("@index") {
                    let name = if has("@id") { "@id" } else { "@index" };
                    let index = match map.get(name).and_then(Json::string) {
                        Some(id) if has("@id") => {
                            self.inverse.iri(p, &self.ctx, id, None, false, false)?
                        }
                        Some(index) => index.to_owned(),
                        None => self.name(p, "@none")?,
                    };
                    let field = target.field(index);
                    field.force |= force;
                    field.values.append(&mut nodes);
                } else if nodes.len() > 1 {
                    target.add(
                        object(Object::from([(self.name(p, "@included")?, array(nodes))])),
                        force,
                    );
                } else {
                    target.values.append(&mut nodes);
                    target.force |= force;
                }
                continue;
            }
            let mut compact = self.element(p, &key, item, depth + 1)?;
            if !has("@graph") && (has("@language") || has("@index") || has("@id") || has("@type")) {
                let index = if has("@language") {
                    if let Some(raw) = map.get("@value") {
                        compact = raw.clone();
                    }
                    map.get("@language")
                        .and_then(Json::string)
                        .map(str::to_owned)
                } else if has("@index") && def.is_none_or(|d| d.index.is_none()) {
                    map.get("@index").and_then(Json::string).map(str::to_owned)
                } else {
                    let property = def
                        .and_then(|d| d.index.as_deref())
                        .unwrap_or(if has("@id") { "@id" } else { "@type" });
                    let alias = if compact.object().is_some_and(|m| m.contains_key(property)) {
                        property.to_owned()
                    } else {
                        let name = p.iri(&self.ctx, property, true, false)?.unwrap_or_default();
                        self.name(p, &name)?
                    };
                    let index = take_first(
                        &mut compact,
                        &alias,
                        !p.arrays() || self.ctx.has(&alias, "@set"),
                    );
                    if has("@type")
                        && let Some(rest) = compact.object()
                        && rest.len() == 1
                        && rest.contains_key(&self.name(p, "@id")?)
                        && let Some(id) = map.get("@id").and_then(Json::string)
                    {
                        compact =
                            self.id(p, id, def.and_then(|d| d.ty.as_deref()) == Some("@vocab"))?;
                    }
                    index
                };
                let index = match index {
                    Some(s) => s,
                    None => self.name(p, "@none")?,
                };
                target.field(index).add(compact, force);
            } else if def.and_then(|d| d.ty.as_deref()) == Some("@json")
                && matches!(compact.value, Value::Array(_))
            {
                target.add(compact, false);
            } else {
                target.add(compact, force && !has("@list"));
            }
        }
        Ok(())
    }
}

fn take_first(item: &mut Json, key: &str, force: bool) -> Option<String> {
    let Value::Object(map) = &mut item.value else {
        return None;
    };
    let map = Rc::make_mut(map);
    let items = map.get(key)?.items();
    let index = items.first()?.string()?.to_owned();
    match &items[1..] {
        [] => {
            map.remove(key);
        }
        [one] if !force => {
            map.insert(key.into(), one.clone());
        }
        rest => {
            map.insert(key.into(), array(rest.to_vec()));
        }
    }
    Some(index)
}

impl Processor<'_> {
    fn arrays(&self) -> bool {
        self.options.compact_arrays != Some(false)
    }

    pub(super) fn compact(&mut self, nodes: Vec<Json>, writing: bool) -> Result<String> {
        let text = self.options.context.as_deref().unwrap_or("null");
        self.text = text;
        let context = Self::supplied_context(text)?;
        let mut initial = Context::default();
        initial.base = self.original.clone();
        let ctx = self.local(initial, &context, 0)?;
        let active = Active::new(self, ctx)?;
        let mut items = Vec::new();
        for node in &nodes {
            match active.element(self, "", node, 0) {
                Err(Error::RdfSyntax { message, .. })
                    if writing && message == "IRI confused with prefix" =>
                {
                    items.push(explicit(node));
                }
                result => items.push(result?),
            }
        }
        let mut result = if items.is_empty() {
            Object::new()
        } else if items.len() == 1
            && self.arrays()
            && !items[0]
                .object()
                .is_some_and(|m| m.contains_key("@context"))
        {
            items.remove(0).object().cloned().unwrap_or_default()
        } else {
            Object::from([(active.name(self, "@graph")?, array(items))])
        };
        if writing
            || !(context.is_null()
                || context.object().is_some_and(Object::is_empty)
                || context.items().is_empty())
        {
            result.insert("@context".into(), context.clone());
        }
        let doc = object(result);
        if !doc.fits(json::MAX_DEPTH) {
            return Err(Error::LimitExceeded(
                "JSON-LD compaction nesting limit exceeded".into(),
            ));
        }
        let mut out = String::new();
        write(&doc, &mut out);
        if writing {
            // Check the actual output with the reader's own limits. A prefix
            // can shadow even a full IRI, so isolate the fallback from it.
            let mut reader = self.options.processor(&out, None, None)?;
            reader.dropped = None;
            let read = reader.expand_with(&doc, &Context::default()).map(expanded);
            match read {
                Ok(items) if same_nodes(&items, &nodes) => {}
                Ok(_) | Err(Error::RdfSyntax { .. }) => {
                    let fallback = object(Object::from([
                        ("@context".into(), context),
                        ("@graph".into(), array(nodes.iter().map(explicit).collect())),
                    ]));
                    out.clear();
                    write(&fallback, &mut out);
                    let mut reader = self.options.processor(&out, None, None)?;
                    reader.dropped = None;
                    if let Err(error) = reader.expand_with(&json::parse(&out)?, &Context::default())
                    {
                        return Err(match error {
                            Error::RdfSyntax { .. } => Error::InvalidArgument(
                                "cannot write this dataset under the supplied context: \
                                 @protected terms prevent resetting it when a prefix shadows an IRI \
                                 or a term changes its meaning"
                                    .into(),
                            ),
                            other => other,
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(out)
    }
}

fn explicit(node: &Json) -> Json {
    cancel::poll();
    let mut map = node.object().cloned().unwrap_or_default();
    map.insert("@context".into(), json(Value::Null));
    object(map)
}
