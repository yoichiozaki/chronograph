//! Recover expanded JSON-LD without the information loss of conversion to RDF.

use std::collections::BTreeMap;

use super::super::expand::{Item, Property};
use super::super::json::{Json, Object};
use super::{array, object, string};
use crate::cancel;

pub(in super::super) fn expanded(nodes: Vec<Item>) -> Vec<Json> {
    nodes.into_iter().map(item).collect()
}

fn item(value: Item) -> Json {
    cancel::poll();
    let mut map = Object::new();
    let index = match value {
        Item::Node(node) => {
            if let Some((id, _)) = node.id {
                map.insert("@id".into(), string(&id));
            }
            if !node.types.is_empty() {
                let types = node.types.into_iter().map(|(ty, _)| {
                    cancel::poll();
                    string(&ty)
                });
                map.insert("@type".into(), array(types.collect()));
            }
            if let Some(graph) = node.graph {
                map.insert("@graph".into(), array(expanded(graph)));
            }
            if !node.included.is_empty() {
                map.insert("@included".into(), array(expanded(node.included)));
            }
            properties(&mut map, node.properties);
            node.index
        }
        Item::Value(value) => {
            map.insert("@value".into(), value.value);
            if let Some(ty) = value.ty {
                map.insert("@type".into(), string(&ty));
            }
            if let Some(language) = value.language {
                map.insert("@language".into(), string(&language));
            }
            if let Some(direction) = value.direction {
                map.insert("@direction".into(), string(direction.as_str()));
            }
            value.index
        }
        Item::List(items, index) => {
            map.insert("@list".into(), array(expanded(items)));
            index
        }
    };
    if let Some(index) = index {
        map.insert("@index".into(), string(&index));
    }
    object(map)
}

fn properties(map: &mut Object, properties: Vec<Property>) {
    let mut forward = BTreeMap::<String, Vec<Json>>::new();
    let mut reverse = BTreeMap::<String, Vec<Json>>::new();
    for property in properties {
        cancel::poll();
        let target = if property.reverse {
            &mut reverse
        } else {
            &mut forward
        };
        target
            .entry(property.name)
            .or_default()
            .extend(property.values.into_iter().map(item));
    }
    let entry = |(key, values)| (key, array(values));
    map.extend(forward.into_iter().map(entry));
    if !reverse.is_empty() {
        map.insert(
            "@reverse".into(),
            object(reverse.into_iter().map(entry).collect()),
        );
    }
}
