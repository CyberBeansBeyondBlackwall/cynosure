use cynosure_contract::types::{Bindings, Ports, Type, Value};
use serde_json::{Map, Value as Json, json};

use crate::ThinkError;

/// Strict Chat Completions schemas require a root object even for a scalar.
pub(crate) fn response(ty: &Type) -> Result<Json, ThinkError> {
    Ok(object(Map::from_iter([("result".into(), schema(ty, 0)?)])))
}

fn object(properties: Map<String, Json>) -> Json {
    let required: Vec<_> = properties.keys().cloned().collect();
    json!({"type": "object", "properties": properties, "required": required,
           "additionalProperties": false})
}

fn schema(ty: &Type, depth: usize) -> Result<Json, ThinkError> {
    // Bound recursion independent of provider-specific schema size limits.
    if depth >= 32 {
        return Err(ThinkError::UnsupportedSchema);
    }
    Ok(match ty {
        Type::Text => json!({"type": "string"}),
        Type::Number => json!({"type": "number"}),
        Type::Bool => json!({"type": "boolean"}),
        Type::Record(fields) => object(
            fields
                .iter()
                .map(|(key, ty)| Ok((key.clone(), schema(ty, depth + 1)?)))
                .collect::<Result<_, ThinkError>>()?,
        ),
        Type::List(item) => json!({"type": "array", "items": schema(item, depth + 1)?}),
        Type::Optional(item) if !matches!(**item, Type::Optional(_)) => {
            json!({"anyOf": [schema(item, depth + 1)?, {"type": "null"}]})
        }
        _ => return Err(ThinkError::UnsupportedSchema),
    })
}

pub(crate) fn decode(ty: &Type, content: &str) -> Result<Value, ThinkError> {
    // Derive rejects duplicate `result` keys as well as unexpected fields.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Output {
        result: Json,
    }
    if !content.trim_start().starts_with("{") {
        return Err(ThinkError::SchemaMismatch);
    }
    let output: Output = serde_json::from_str(content).map_err(|_| ThinkError::SchemaMismatch)?;
    value(ty, output.result).ok_or(ThinkError::SchemaMismatch)
}

/// Decode exactly the shapes emitted by `schema`, without coercing values.
fn value(ty: &Type, json: Json) -> Option<Value> {
    match (ty, json) {
        (Type::Text, Json::String(text)) => Some(Value::Text(text)),
        (Type::Number, Json::Number(number)) => Some(Value::Number(number)),
        (Type::Bool, Json::Bool(flag)) => Some(Value::Bool(flag)),
        (Type::Record(fields), Json::Object(mut entries)) if fields.len() == entries.len() => {
            let values = fields
                .iter()
                .map(|(key, ty)| Some((key.clone(), value(ty, entries.remove(key)?)?)));
            Some(Value::Record(values.collect::<Option<_>>()?))
        }
        (Type::List(item), Json::Array(items)) => Some(Value::List(
            items
                .into_iter()
                .map(|v| value(item, v))
                .collect::<Option<_>>()?,
        )),
        (Type::Optional(_), Json::Null) => Some(Value::Optional(None)),
        (Type::Optional(item), json) => Some(Value::Optional(Some(Box::new(value(item, json)?)))),
        _ => None,
    }
}

pub(crate) fn bindings_match(ports: &Ports, bindings: &Bindings) -> bool {
    ports.len() == bindings.len()
        && ports
            .iter()
            .all(|(name, ty)| bindings.get(name).is_some_and(|v| matches_type(ty, v, 0)))
}

// Inputs carry contract tags and are resolved by the executor. Check shape
// here, without assuming ownership of base-types' domain/identity rules.
pub(crate) fn matches_type(ty: &Type, value: &Value, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    let nested = |ty, value| matches_type(ty, value, depth + 1);
    match (ty, value) {
        (Type::Text, Value::Text(_))
        | (Type::Number, Value::Number(_))
        | (Type::Bool, Value::Bool(_))
        | (Type::Time, Value::Time(_))
        | (Type::Duration, Value::Duration(_))
        | (Type::EntityRef, Value::EntityRef(_)) => true,
        (Type::Record(fields), Value::Record(entries)) => {
            fields.len() == entries.len()
                && fields
                    .iter()
                    .all(|(key, ty)| entries.get(key).is_some_and(|v| nested(ty, v)))
        }
        (Type::Tuple(types), Value::Tuple(values)) => {
            types.len() == values.len()
                && types
                    .iter()
                    .zip(values)
                    .all(|(ty, value)| nested(ty, value))
        }
        (Type::List(ty), Value::List(values)) => values.iter().all(|value| nested(ty, value)),
        (Type::Optional(_), Value::Optional(None)) => true,
        (Type::Optional(ty), Value::Optional(Some(value))) => nested(ty, value),
        (Type::Sum(variants), Value::Sum { variant, payload }) => {
            match (variants.get(variant), payload) {
                (Some(None), None) => true,
                (Some(Some(ty)), Some(value)) => nested(ty, value),
                _ => false,
            }
        }
        _ => false,
    }
}
