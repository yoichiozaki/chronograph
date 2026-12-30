//! JSON-LD 1.1 expansion (§5). Keep a typed tree until graph names, reverse
//! links, type and index maps have been resolved, independently of key order.

use std::borrow::Cow;
use std::rc::Rc;

use super::super::{BaseDirection, iri};
use super::context::{Context, keyword};
use super::json::{Json, Object, Value};
use super::{DropReason, MAX_STEPS, Processor};
use crate::{Result, cancel};

pub(super) enum Item {
    Node(Box<Node>),
    Value(ValueObject),
    List(Vec<Self>, Option<String>),
}

#[derive(Default)]
pub(super) struct Node {
    pub at: usize,
    pub id: Option<(String, usize)>,
    pub index: Option<String>,
    pub types: Vec<(String, usize)>,
    pub graph: Option<Vec<Item>>,
    pub included: Vec<Item>,
    pub properties: Vec<Property>,
}

impl Node {
    fn only_graph(&self) -> bool {
        self.graph.is_some()
            && self.properties.is_empty()
            && self.types.is_empty()
            && self.included.is_empty()
    }
}

pub(super) struct Property {
    pub name: String,
    pub at: usize,
    pub reverse: bool,
    pub values: Vec<Item>,
}

pub(super) struct ValueObject {
    pub value: Json,
    pub index: Option<String>,
    pub ty: Option<Rc<str>>,
    pub language: Option<Rc<str>>,
    pub language_at: usize,
    pub direction: Option<BaseDirection>,
}

impl ValueObject {
    fn new(value: &Json) -> Self {
        Self {
            value: value.clone(),
            index: None,
            ty: None,
            language: None,
            language_at: value.at,
            direction: None,
        }
    }
}

/// What a value expands to. Null is no value, not even an empty list, and an array within a list is a
/// list of its own, however either of them has been written.
enum Expanded {
    Null,
    One(Item),
    Array(Vec<Item>),
}

impl Expanded {
    fn items(self) -> Vec<Item> {
        match self {
            Self::Null => Vec::new(),
            Self::One(item) => vec![item],
            Self::Array(items) => items,
        }
    }
}

impl From<Option<Item>> for Expanded {
    fn from(item: Option<Item>) -> Self {
        item.map_or(Self::Null, Self::One)
    }
}

struct Entry<'a> {
    key: &'a str,
    name: String,
    value: &'a Json,
    nested: Option<Rc<Context>>,
}

impl Processor<'_> {
    pub(super) fn free_floating(&self, value: &Json) -> Result<()> {
        let text = match &value.value {
            Value::Str(s) | Value::Number(s) => s.as_ref(),
            Value::Bool(true) => "true",
            Value::Bool(false) => "false",
            Value::Null => "null",
            Value::Array(_) | Value::Object(_) => "@value",
        };
        self.drop_statement(value.at, DropReason::FreeFloating, text)
    }

    pub(super) fn expand(&mut self, doc: &Json) -> Result<Vec<Item>> {
        let context = self.initial()?;
        self.expand_with(doc, &context)
    }

    pub(super) fn expand_with(&mut self, doc: &Json, context: &Context) -> Result<Vec<Item>> {
        let mut items = self.element(context, "", doc, 0, false)?.items();
        if doc.object().is_some()
            && let [Item::Node(node)] = &mut items[..]
            && node.only_graph()
            && node.id.is_none()
            && node.index.is_none()
        {
            return Ok(node.graph.take().unwrap_or_default());
        }
        Ok(items)
    }

    fn element(
        &mut self,
        ctx: &Context,
        active: &str,
        value: &Json,
        depth: usize,
        from_map: bool,
    ) -> Result<Expanded> {
        if depth > MAX_STEPS {
            return Err(self.error(value, "JSON-LD nesting exceeds 32 levels"));
        }
        self.spend(active.len().saturating_add(8))?;
        match &value.value {
            Value::Null => {
                self.drop_statement(value.at, DropReason::NullValue, "null")?;
                Ok(Expanded::Null)
            }
            Value::Array(array) => {
                let mut result = Vec::new();
                let lists = ctx.has(active, "@list");
                for item in array.iter() {
                    match self.element(ctx, active, item, depth + 1, from_map)? {
                        Expanded::Null => {}
                        Expanded::One(item) => result.push(item),
                        Expanded::Array(items) if lists => result.push(Item::List(items, None)),
                        Expanded::Array(items) => result.extend(items),
                    }
                }
                Ok(Expanded::Array(result))
            }
            Value::Object(map) => self.object(ctx, active, value, map, depth, from_map),
            _ if active.is_empty() || active == "@graph" => {
                self.free_floating(value)?;
                Ok(Expanded::Null)
            }
            _ => {
                let scope = ctx.scope(active);
                let scoped = self.scoped(Cow::Borrowed(ctx), scope, true, value, depth)?;
                Ok(self.scalar(&scoped, active, value)?.into())
            }
        }
    }

    fn scalar(&self, ctx: &Context, active: &str, source: &Json) -> Result<Option<Item>> {
        let def = ctx.term(active);
        let ty = def.and_then(|d| d.ty.as_deref());
        if matches!(ty, Some("@id" | "@vocab"))
            && let Some(text) = source.string()
        {
            let id = self.iri(ctx, text, ty == Some("@vocab"), true)?;
            if id.is_none() {
                self.drop_statement(source.at, DropReason::InvalidIri, text)?;
            }
            return Ok(id.map(|id| {
                Item::Node(Box::new(Node {
                    id: Some((id, source.at)),
                    at: source.at,
                    ..Node::default()
                }))
            }));
        }
        let mut v = ValueObject::new(source);
        if !matches!(ty, None | Some("@id" | "@vocab" | "@none")) {
            v.ty = def.and_then(|d| d.ty.clone());
        } else if source.string().is_some() {
            v.language = def
                .and_then(|d| d.language.clone())
                .unwrap_or_else(|| ctx.language.clone());
            v.direction = def.and_then(|d| d.direction).unwrap_or(ctx.direction);
        }
        Ok(Some(Item::Value(v)))
    }

    /// The context of an object, and the one before the types of the object had a say.
    fn object_context<'c>(
        &mut self,
        outer: &'c Context,
        active: &str,
        source: &Json,
        map: &Object,
        from_map: bool,
        depth: usize,
    ) -> Result<(Cow<'c, Context>, Cow<'c, Context>)> {
        let mut ctx = outer;
        if !from_map && let Some(previous) = &outer.previous {
            let has = |name| {
                map.keys()
                    .any(|k| k == name || outer.keyword(k) == Some(name))
            };
            if !has("@value") && !(map.len() == 1 && has("@id")) {
                ctx = previous;
            }
        }
        let ctx = Cow::Borrowed(ctx);
        let mut ctx = self.scoped(ctx, outer.scope(active), true, source, depth)?;
        if let Some(local) = map.get("@context") {
            ctx = Cow::Owned(self.local(ctx.into_owned(), local, depth)?);
        }
        let before_types = ctx.clone();
        for (key, value) in map {
            cancel::poll();
            if key != "@type" && before_types.keyword(key) != Some("@type") {
                continue;
            }
            let mut names: Vec<_> = value.items().iter().filter_map(Json::string).collect();
            cancel::sort(&mut names);
            for name in names {
                ctx = self.scoped(ctx, before_types.scope(name), false, value, depth)?;
            }
        }
        Ok((ctx, before_types))
    }

    fn entries<'a>(
        &mut self,
        outer: &Context,
        map: &'a Object,
        active: &str,
        depth: usize,
    ) -> Result<Vec<Entry<'a>>> {
        let mut entries: Vec<Entry<'a>> = Vec::with_capacity(map.len());
        let mut pending = vec![(map, None::<Rc<Context>>)];
        while let Some((map, nested)) = pending.pop() {
            let ctx = nested.as_deref().unwrap_or(outer);
            for (key, value) in map {
                if key == "@context" {
                    continue;
                }
                let Some(name) = self.iri(ctx, key, true, false)? else {
                    self.drop_statement(value.key_at, DropReason::UnmappedProperty, key)?;
                    continue;
                };
                if keyword(&name) {
                    if active == "@reverse" {
                        return Err(self.error(value, "invalid reverse property map"));
                    }
                    if nested.is_some() && name == "@value" {
                        return Err(self.error(value, "invalid @nest value"));
                    }
                    if name == "@nest" {
                        let scope = ctx.scope(key);
                        let scope = self.scoped(Cow::Borrowed(ctx), scope, true, value, depth)?;
                        let scope = Rc::new(scope.into_owned());
                        for inner in value.items().iter().rev() {
                            cancel::poll();
                            let inner = inner
                                .object()
                                .ok_or_else(|| self.error(inner, "invalid @nest value"))?;
                            pending.push((inner, Some(scope.clone())));
                        }
                        continue;
                    }
                    // (There are few keywords, so this looks through the entries a few times.)
                    if !matches!(name.as_str(), "@type" | "@included")
                        && entries.iter().any(|e| e.name == name)
                    {
                        return Err(self.error(value, "colliding keywords"));
                    }
                } else if !name.contains(':') {
                    self.drop_statement(value.key_at, DropReason::UnmappedProperty, key)?;
                    continue;
                }
                entries.push(Entry {
                    key,
                    name,
                    value,
                    nested: nested.clone(),
                });
            }
        }
        Ok(entries)
    }

    fn object(
        &mut self,
        outer: &Context,
        active: &str,
        source: &Json,
        map: &Object,
        depth: usize,
        from_map: bool,
    ) -> Result<Expanded> {
        let (ctx, before_types) =
            self.object_context(outer, active, source, map, from_map, depth)?;
        let entries = self.entries(&ctx, map, active, depth)?;
        let find = |key| entries.iter().find(|e| e.name == key).map(|e| e.value);
        let index = find("@index")
            .map(|v| {
                v.string()
                    .ok_or_else(|| self.error(v, "invalid @index value"))
            })
            .transpose()?;
        if let Some(value) = find("@value") {
            let item = self.value_object(&before_types, value, &entries)?;
            if active.is_empty() && item.is_some() {
                self.free_floating(value)?;
            }
            return Ok(item.filter(|_| !active.is_empty()).into());
        }
        if let Some(set) = find("@set").or_else(|| find("@list")) {
            if entries.len() != 1 + usize::from(index.is_some()) {
                return Err(self.error(set, "invalid set or list object"));
            }
            if find("@list").is_some() {
                if active.is_empty() || active == "@graph" || ctx.has(active, "@graph") {
                    self.drop_statement(set.key_at, DropReason::FreeFloating, "@list")?;
                }
                if active.is_empty() {
                    return Ok(Expanded::Null);
                }
                let values = self.element(&ctx, active, set, depth + 1, false)?;
                return Ok(Expanded::One(Item::List(
                    values.items(),
                    index.map(str::to_owned),
                )));
            }
            return self.element(&ctx, active, set, depth + 1, false);
        }
        if entries.len() == 1
            && let Some(language) = find("@language")
        {
            if language.string().is_none() {
                return Err(self.error(language, "invalid language-tagged string"));
            }
            self.drop_statement(language.key_at, DropReason::FreeFloating, "@language")?;
            return Ok(Expanded::Null);
        }
        let mut node = Box::new(Node {
            at: source.at,
            index: index.map(str::to_owned),
            ..Node::default()
        });
        for Entry {
            key,
            name,
            value,
            nested,
        } in entries
        {
            let before_types = nested.as_deref().unwrap_or(&before_types);
            let ctx = nested.as_deref().unwrap_or(&ctx);
            match name.as_str() {
                "@id" => {
                    let id = value
                        .string()
                        .ok_or_else(|| self.error(value, "invalid @id value"))?;
                    let Some(expanded) = self.iri(ctx, id, false, true)? else {
                        self.drop_statement(value.at, DropReason::InvalidIri, id)?;
                        return Ok(Expanded::Null);
                    };
                    if self.dropped.is_some()
                        && map.len() == 1 + usize::from(map.contains_key("@context"))
                        && (matches!(active, "" | "@graph" | "@included")
                            || ctx.has(active, "@graph"))
                        && (expanded.starts_with("_:") || iri::is_absolute(&expanded))
                    {
                        self.free_floating(value)?;
                    }
                    node.id = Some((expanded, value.at));
                }
                "@type" => {
                    for item in value.items() {
                        let ty = item
                            .string()
                            .ok_or_else(|| self.error(item, "invalid type value"))?;
                        if let Some(ty) = self.iri(before_types, ty, true, true)? {
                            node.types.push((ty, item.at));
                        } else {
                            self.drop_statement(item.at, DropReason::InvalidIri, ty)?;
                        }
                    }
                }
                "@graph" => {
                    let items = self.element(ctx, "@graph", value, depth + 1, false)?;
                    node.graph = Some(items.items());
                }
                "@included" => {
                    // Array entries are free-floating. A direct non-node is an error (toRdf in07–09).
                    let active = if matches!(value.value, Value::Array(_)) {
                        ""
                    } else {
                        "@included"
                    };
                    let items = self.element(ctx, active, value, depth + 1, false)?.items();
                    if items.iter().any(|i| !matches!(i, Item::Node(_))) {
                        return Err(self.error(value, "invalid @included value"));
                    }
                    node.included.extend(items);
                }
                "@reverse" => {
                    if value.object().is_none() {
                        return Err(self.error(value, "invalid @reverse value"));
                    }
                    let items = self.element(ctx, "@reverse", value, depth + 1, false)?;
                    for item in items.items() {
                        if let Item::Node(reverse) = item {
                            for mut prop in reverse.properties {
                                prop.reverse = !prop.reverse;
                                self.add_property(&mut node, prop, value)?;
                            }
                        }
                    }
                }
                "@language" if value.string().is_none() => {
                    return Err(self.error(value, "invalid language-tagged string"));
                }
                "@direction" if value.string().and_then(BaseDirection::parse).is_none() => {
                    return Err(self.error(value, "invalid base direction"));
                }
                k if keyword(k) => {}
                _ => {
                    let values = self.property(ctx, key, value, depth + 1)?;
                    if value.is_null() && values.is_empty() {
                        continue;
                    }
                    let reverse = ctx.term(key).is_some_and(|d| d.reverse);
                    self.add_property(
                        &mut node,
                        Property {
                            name,
                            at: value.key_at,
                            reverse,
                            values,
                        },
                        value,
                    )?;
                }
            }
        }
        Ok(Expanded::One(Item::Node(node)))
    }

    fn add_property(&self, node: &mut Node, prop: Property, source: &Json) -> Result<()> {
        if prop.reverse
            && prop
                .values
                .iter()
                .any(|item| !matches!(item, Item::Node(_)))
        {
            return Err(self.error(source, "invalid reverse property value"));
        }
        node.properties.push(prop);
        Ok(())
    }

    fn value_object(
        &self,
        ctx: &Context,
        value: &Json,
        entries: &[Entry<'_>],
    ) -> Result<Option<Item>> {
        let mut v = ValueObject::new(value);
        for entry in entries {
            let item = entry.value;
            match entry.name.as_str() {
                "@value" => {}
                "@index" => v.index = item.string().map(str::to_owned),
                "@language" => {
                    let lang = item
                        .string()
                        .ok_or_else(|| self.error(item, "invalid language-tagged string"))?;
                    v.language = Some(lang.to_ascii_lowercase().into());
                    v.language_at = item.at;
                }
                "@direction" => {
                    let dir = item
                        .string()
                        .and_then(BaseDirection::parse)
                        .ok_or_else(|| self.error(item, "invalid base direction"))?;
                    v.direction = Some(dir);
                }
                "@type" => {
                    let ty = item
                        .string()
                        .filter(|_| v.ty.is_none())
                        .ok_or_else(|| self.error(item, "invalid typed value"))?;
                    v.ty = self.iri(ctx, ty, true, true)?.map(Rc::from);
                }
                _ => return Err(self.error(item, "invalid value object")),
            }
        }
        if v.ty.is_some() && (v.language.is_some() || v.direction.is_some()) {
            return Err(self.error(value, "invalid value object"));
        }
        if v.ty.as_deref() != Some("@json") {
            if matches!(value.value, Value::Array(_) | Value::Object(_)) {
                return Err(self.error(value, "invalid value object value"));
            }
            if value.is_null() {
                self.drop_statement(value.at, DropReason::NullValue, "null")?;
                return Ok(None);
            }
            if v.language.is_some() && value.string().is_none() {
                return Err(self.error(value, "invalid language-tagged value"));
            }
            if v.ty.as_deref().is_some_and(|ty| !iri::is_absolute(ty)) {
                return Err(self.error(value, "invalid typed value"));
            }
        }
        Ok(Some(Item::Value(v)))
    }

    fn property(
        &mut self,
        ctx: &Context,
        key: &str,
        value: &Json,
        depth: usize,
    ) -> Result<Vec<Item>> {
        let has = |k| ctx.has(key, k);
        let expanded = if ctx.term(key).and_then(|d| d.ty.as_deref()) == Some("@json") {
            Expanded::One(Item::Value(ValueObject {
                ty: Some("@json".into()),
                ..ValueObject::new(value)
            }))
        } else if has("@language")
            && let Some(map) = value.object()
        {
            Expanded::Array(self.language_map(ctx, key, map)?)
        } else if (has("@index") || has("@type") || has("@id"))
            && let Some(map) = value.object()
        {
            Expanded::Array(self.index_map(ctx, key, map, depth)?)
        } else {
            self.element(ctx, key, value, depth, false)?
        };
        let mut items = match expanded {
            Expanded::Null => return Ok(Vec::new()),
            Expanded::One(list @ Item::List(..)) => vec![list],
            expanded if has("@list") => vec![Item::List(expanded.items(), None)],
            expanded => expanded.items(),
        };
        if has("@graph") && !has("@id") && !has("@index") {
            items = items.into_iter().map(wrap_graph).collect();
        }
        Ok(items)
    }

    fn language_map(&self, ctx: &Context, key: &str, map: &Object) -> Result<Vec<Item>> {
        let direction = ctx
            .term(key)
            .and_then(|d| d.direction)
            .unwrap_or(ctx.direction);
        let mut items = Vec::new();
        for (lang, values) in map {
            let language = (lang != "@none" && ctx.keyword(lang) != Some("@none"))
                .then(|| Rc::<str>::from(lang.to_ascii_lowercase()));
            for value in values.items() {
                cancel::poll();
                if value.is_null() {
                    self.drop_statement(value.at, DropReason::NullValue, "null")?;
                    continue;
                }
                if value.string().is_none() {
                    return Err(self.error(value, "invalid language map value"));
                }
                items.push(Item::Value(ValueObject {
                    language: language.clone(),
                    language_at: values.key_at,
                    direction,
                    ..ValueObject::new(value)
                }));
            }
        }
        Ok(items)
    }

    fn index_map(
        &mut self,
        ctx: &Context,
        key: &str,
        map: &Object,
        depth: usize,
    ) -> Result<Vec<Item>> {
        let has = |k| ctx.has(key, k);
        let mut items = Vec::new();
        for (index, values) in map {
            let map_context = if has("@id") || has("@type") {
                ctx.previous.as_deref().unwrap_or(ctx)
            } else {
                ctx
            };
            let scope = if has("@type") {
                map_context.scope(index)
            } else {
                None
            };
            let map_context = Cow::Borrowed(map_context);
            let map_context = self.scoped(map_context, scope, false, values, depth)?;
            let expanded = self.iri(ctx, index, true, false)?;
            let custom = ctx.term(key).and_then(|d| d.index.as_deref());
            let values_of = self.element(&map_context, key, values, depth + 1, true)?;
            for mut item in values_of.items() {
                cancel::poll();
                if has("@graph") && !matches!(&item, Item::Node(n) if n.only_graph()) {
                    item = wrap_graph(item);
                }
                if let Some(name) = expanded.as_deref().filter(|s| *s != "@none") {
                    if let Some(property) = custom {
                        let Item::Node(node) = &mut item else {
                            return Err(self.error(values, "invalid value object"));
                        };
                        self.spend(index.len())?;
                        let raw = Json {
                            value: Value::Str(index.as_str().into()),
                            at: values.key_at,
                            key_at: values.key_at,
                            size: index.len(),
                        };
                        if let Some(property_name) = self.iri(ctx, property, true, false)? {
                            node.properties.push(Property {
                                name: property_name,
                                at: values.key_at,
                                reverse: false,
                                values: self.scalar(ctx, property, &raw)?.into_iter().collect(),
                            });
                        }
                    } else if let Item::Value(value) = &mut item
                        && has("@index")
                        && value.index.is_none()
                    {
                        self.spend(index.len())?;
                        value.index = Some(index.clone());
                    } else if let Item::Node(node) = &mut item {
                        if has("@index") && node.index.is_none() {
                            self.spend(index.len())?;
                            node.index = Some(index.clone());
                        } else if has("@id") && node.id.is_none() {
                            node.id = self
                                .iri(ctx, index, false, true)?
                                .map(|id| (id, values.key_at));
                        } else if has("@type") {
                            self.spend(name.len())?;
                            node.types.push((name.into(), values.key_at));
                        }
                    }
                }
                items.push(item);
            }
        }
        Ok(items)
    }
}

fn wrap_graph(item: Item) -> Item {
    Item::Node(Box::new(Node {
        graph: Some(vec![item]),
        ..Node::default()
    }))
}
