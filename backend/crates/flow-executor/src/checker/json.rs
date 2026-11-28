use std::fmt;

use cynosure_contract::{
    flow::{Flow, Node, Trigger},
    types::Type,
};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use serde_path_to_error::{Path, Segment};

use super::{CheckedFlow, Code, Diagnostic, Registry, at, check_flow};

const MAX_JSON_BYTES: usize = 256 * 1024;

/// Decode a bounded JSON document strictly, then run the typed checker.
pub fn check_json(document: &str, registry: &Registry) -> Result<CheckedFlow, Diagnostic> {
    if document.len() > MAX_JSON_BYTES {
        return Err(at(
            Code::Limit,
            None,
            &[],
            format!("maximum {MAX_JSON_BYTES} JSON bytes"),
        ));
    }
    let mut raw = serde_json::Deserializer::from_str(document);
    let tree: Tree = serde_path_to_error::deserialize(&mut raw)
        .map_err(|e| raw_error(&[], e.path(), e.inner().to_string()))?;
    raw.end()
        .map_err(|e| at(Code::Schema, None, &[], e.to_string()))?;
    let value = tree.into_value(&mut Vec::new())?;
    let flow = match decode::<Flow>(&value, &[]) {
        Ok(flow) => flow,
        Err(fallback) => return Err(refine(&value).unwrap_or(fallback)),
    };
    // The wire type is permissive for trusted callers. For authoring, compare
    // each supplied field to the canonical set of fields in the typed value.
    // Omitted defaults are welcome; an explicitly null omitted Option is too.
    let canonical = serde_json::to_value(&flow).expect("Flow serializes to JSON");
    check_shape(&value, &canonical, &mut Vec::new())?;
    check_flow(flow, registry)
}

fn diagnostic(path: &[&str], message: impl Into<String>) -> Diagnostic {
    let node = match path {
        ["nodes", id, ..] => Some(*id),
        _ => None,
    };
    let mut error = at(Code::Schema, node, path, message);
    if matches!(path, ["nodes", _]) {
        error.field = None;
    }
    error
}

fn raw_error(prefix: &[&str], path: &Path, message: String) -> Diagnostic {
    let mut path: Vec<String> = prefix
        .iter()
        .map(|p| (*p).to_owned())
        .chain(path.iter().filter_map(|segment| match segment {
            Segment::Seq { index } => Some(index.to_string()),
            Segment::Map { key } => Some(key.clone()),
            Segment::Enum { .. } | Segment::Unknown => None,
        }))
        .collect();
    for label in ["missing field `", "unknown field `"] {
        if let Some(field) = message
            .strip_prefix(label)
            .and_then(|s| s.split('`').next())
        {
            path.push(field.into());
            break;
        }
    }
    diagnostic(
        &path.iter().map(String::as_str).collect::<Vec<_>>(),
        message,
    )
}

fn decode<T: DeserializeOwned>(value: &Value, prefix: &[&str]) -> Result<T, Diagnostic> {
    serde_path_to_error::deserialize(value)
        .map_err(|e| raw_error(prefix, e.path(), e.inner().to_string()))
}

// Serde buffers internally tagged variants, losing inner path tracking during
// that replay. Decode their independently typed fields for precise locations.
fn refine(value: &Value) -> Option<Diagnostic> {
    if value
        .get("trigger")
        .is_some_and(|v| decode::<Trigger>(v, &["trigger"]).is_err())
    {
        let trigger = &value["trigger"];
        return match trigger.get("kind").and_then(Value::as_str) {
            Some("schedule") => fields(trigger, &["trigger"], &["expression", "time_zone"]),
            Some("once") => fields(trigger, &["trigger"], &["at"]).or_else(|| {
                field::<cynosure_contract::types::Bindings>(trigger, &["trigger"], "inputs")
            }),
            Some("plugin_event") => fields(trigger, &["trigger"], &["plugin", "event"]),
            _ => Some(diagnostic(
                &["trigger", "kind"],
                "expected a supported trigger kind",
            )),
        };
    }
    for (id, node) in value
        .get("nodes")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let p = ["nodes", id.as_str()];
        if decode::<Node>(node, &p).is_ok() {
            continue;
        }
        let p = |field: &str| vec!["nodes".to_owned(), id.clone(), field.to_owned()];
        let prefix = ["nodes", id.as_str()];
        return match node.get("kind").and_then(Value::as_str) {
            Some("timer") => {
                field::<cynosure_contract::types::DurationValue>(node, &prefix, "delay")
            }
            Some("plugin") => field::<cynosure_contract::plugin::NodeKey>(node, &prefix, "node")
                .or_else(|| {
                    node.get("add_approval")
                        .and_then(|v| decode::<bool>(v, &["nodes", id, "add_approval"]).err())
                })
                .or_else(|| {
                    node.get("overrides").and_then(|v| {
                        decode::<Vec<cynosure_contract::flow::SlotNameOverride>>(
                            v,
                            &["nodes", id, "overrides"],
                        )
                        .err()
                    })
                }),
            Some("wait_for_event") => fields(node, &prefix, &["plugin", "event"]),
            Some("tag_branch") => type_fields(&node["variants"], &mut p("variants"), true),
            Some("agent") => fields(node, &prefix, &["instruction"])
                .or_else(|| type_error(&node["item_type"], &mut p("item_type")))
                .or_else(|| type_error(&node["output_schema"], &mut p("output_schema"))),
            Some("think") => {
                let spec = &node["spec"];
                fields(spec, &["nodes", id, "spec"], &["task"])
                    .or_else(|| {
                        type_fields(
                            &spec["inputs"],
                            &mut [p("spec"), vec!["inputs".into()]].concat(),
                            false,
                        )
                    })
                    .or_else(|| {
                        type_error(
                            &spec["response"],
                            &mut [p("spec"), vec!["response".into()]].concat(),
                        )
                    })
            }
            Some("slot_read") => {
                let spec = &node["spec"];
                field::<cynosure_contract::slot::SlotSelector>(
                    spec,
                    &["nodes", id, "spec"],
                    "selector",
                )
                .or_else(|| {
                    type_error(
                        &spec["value_schema"],
                        &mut [p("spec"), vec!["value_schema".into()]].concat(),
                    )
                })
            }
            Some("slot_write") => {
                field::<cynosure_contract::slot::SlotWriteSpec>(node, &prefix, "spec")
            }
            _ if node.is_object() => Some(diagnostic(
                &["nodes", id, "kind"],
                "expected a supported node kind",
            )),
            _ => None,
        };
    }
    None
}

fn fields(value: &Value, prefix: &[&str], strings: &[&str]) -> Option<Diagnostic> {
    strings
        .iter()
        .find_map(|key| field::<String>(value, prefix, key))
}

fn field<T: DeserializeOwned>(value: &Value, prefix: &[&str], key: &str) -> Option<Diagnostic> {
    let mut path = prefix.to_vec();
    path.push(key);
    match value.get(key) {
        Some(v) => decode::<T>(v, &path).err(),
        None => Some(diagnostic(&path, "missing field")),
    }
}

fn type_fields(value: &Value, path: &mut Vec<String>, nullable: bool) -> Option<Diagnostic> {
    let Some(entries) = value.as_object() else {
        return Some(diagnostic(&refs(path), "expected a map of type schemas"));
    };
    for (name, ty) in entries {
        if nullable && ty.is_null() {
            continue;
        }
        path.push(name.clone());
        if let Some(err) = type_error(ty, path) {
            return Some(err);
        }
        path.pop();
    }
    None
}

fn type_error(value: &Value, path: &mut Vec<String>) -> Option<Diagnostic> {
    let err = decode::<Type>(value, &refs(path)).err()?;
    if !value.is_object() {
        return Some(err);
    }
    let data = &value["data"];
    let tag = value.get("kind").and_then(Value::as_str);
    path.push("data".into());
    match tag {
        Some("record" | "sum") => type_fields(data, path, tag == Some("sum")).or(Some(err)),
        Some("list" | "optional") => type_error(data, path).or(Some(err)),
        Some("tuple") => {
            if let Some(items) = data.as_array() {
                for (i, item) in items.iter().enumerate() {
                    path.push(i.to_string());
                    if let Some(err) = type_error(item, path) {
                        return Some(err);
                    }
                    path.pop();
                }
            } else {
                return Some(diagnostic(&refs(path), "expected an array of type schemas"));
            }
            Some(err)
        }
        _ => {
            *path.last_mut().unwrap() = "kind".into();
            Some(diagnostic(&refs(path), err.message))
        }
    }
}

fn refs(path: &[String]) -> Vec<&str> {
    path.iter().map(String::as_str).collect()
}

fn check_shape(actual: &Value, expected: &Value, path: &mut Vec<String>) -> Result<(), Diagnostic> {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, value) in actual {
                path.push(key.clone());
                match expected.get(key) {
                    Some(expected) => check_shape(value, expected, path)?,
                    None if value.is_null() && is_omitted_option(path) => {}
                    None => return Err(diagnostic(&refs(path), "unknown or ignored field")),
                }
                path.pop();
            }
        }
        (Value::Array(actual), Value::Array(expected)) if actual.len() == expected.len() => {
            for (i, (value, expected)) in actual.iter().zip(expected).enumerate() {
                path.push(i.to_string());
                check_shape(value, expected, path)?;
                path.pop();
            }
        }
        (actual, expected) if actual == expected => {}
        _ => {
            return Err(diagnostic(
                &refs(path),
                "expected the canonical JSON shape for this field",
            ));
        }
    }
    Ok(())
}

fn is_omitted_option(path: &[String]) -> bool {
    matches!(
        refs(path).as_slice(),
        ["nodes", _, "spec", "selector", "name"] | ["data_edges", _, "on"]
    )
}

// Preserve keys until we can check duplicates, including in registries of
// nodes, edges, ports or sum tags (ordinary JSON Value silently overwrites).
struct Tree(TreeKind);
enum TreeKind {
    Atom(Value),
    Seq(Vec<Tree>),
    Object(Vec<(String, Tree)>),
}

impl Tree {
    fn into_value(self, path: &mut Vec<String>) -> Result<Value, Diagnostic> {
        Ok(match self.0 {
            TreeKind::Atom(v) => v,
            TreeKind::Seq(items) => Value::Array(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(i, item)| {
                        path.push(i.to_string());
                        let value = item.into_value(path)?;
                        path.pop();
                        Ok(value)
                    })
                    .collect::<Result<_, Diagnostic>>()?,
            ),
            TreeKind::Object(items) => {
                let mut output = serde_json::Map::new();
                for (key, item) in items {
                    path.push(key.clone());
                    if output.contains_key(&key) {
                        return Err(diagnostic(&refs(path), "duplicate field"));
                    }
                    output.insert(key, item.into_value(path)?);
                    path.pop();
                }
                Value::Object(output)
            }
        })
    }
}

struct TreeVisitor;
impl<'de> Visitor<'de> for TreeVisitor {
    type Value = Tree;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(Value::Null)))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(v.into())))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(v.into())))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(v.into())))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(v.into())))
    }
    fn visit_str<E>(self, v: &str) -> Result<Tree, E> {
        Ok(Tree(TreeKind::Atom(v.into())))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Tree, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Tree(TreeKind::Seq(items)))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tree, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = map.next_entry()? {
            items.push(item);
        }
        Ok(Tree(TreeKind::Object(items)))
    }
}

impl<'de> Deserialize<'de> for Tree {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(TreeVisitor)
    }
}
