use cynosure_contract::types::{Bindings, DurationValue, EntityId, Ports, Type, Value};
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
    let nested = |ty| schema(ty, depth + 1);
    Ok(match ty {
        Type::Text => json!({"type": "string"}),
        Type::Number => json!({"type": "number"}),
        Type::Bool => json!({"type": "boolean"}),
        Type::Time => {
            json!({"type": "string", "description": "RFC 3339 timestamp with UTC offset"})
        }
        Type::EntityRef => json!({"type": "string", "description": "Exact existing entity ID"}),
        Type::Duration => object(Map::from_iter([
            ("amount".into(), json!({"type": "number"})),
            ("unit".into(), json!({"type": "string"})),
        ])),
        Type::Record(fields) => object(
            fields
                .iter()
                .map(|(key, ty)| Ok((key.clone(), nested(ty)?)))
                .collect::<Result<_, ThinkError>>()?,
        ),
        // A strict provider schema supports homogeneous arrays. Numbered
        // fields preserve position and per-index types for tuples.
        Type::Tuple(types) => object(
            types
                .iter()
                .enumerate()
                .map(|(index, ty)| Ok((index.to_string(), nested(ty)?)))
                .collect::<Result<_, ThinkError>>()?,
        ),
        Type::List(item) => json!({"type": "array", "items": nested(item)?}),
        Type::Sum(variants) if variants.is_empty() => return Err(ThinkError::UnsupportedSchema),
        Type::Sum(variants) if variants.values().all(Option::is_none) => {
            json!({"type": "string", "enum": variants.keys().collect::<Vec<_>>()})
        }
        Type::Sum(variants) => {
            let branches = variants
                .iter()
                .map(|(tag, payload)| {
                    let mut fields = Map::from_iter([(
                        "variant".into(),
                        json!({"type": "string", "enum": [tag]}),
                    )]);
                    if let Some(ty) = payload {
                        fields.insert("payload".into(), nested(ty)?);
                    }
                    Ok(object(fields))
                })
                .collect::<Result<Vec<_>, ThinkError>>()?;
            json!({"anyOf": branches})
        }
        Type::Optional(item) => {
            let child = nested(item)?;
            // Distinguish None from Some(None) without changing the wire
            // representation of ordinary Optionals.
            let child = if matches!(**item, Type::Optional(_)) {
                object(Map::from_iter([("value".into(), child)]))
            } else {
                child
            };
            json!({"anyOf": [child, {"type": "null"}]})
        }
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
    value(ty, output.result).map_err(|err| under(err, "result"))
}

fn mismatch(expected: &'static str) -> ThinkError {
    ThinkError::SchemaMismatchAt {
        pointer: String::new(),
        expected,
    }
}

/// Follow the JSON Pointer escaping rules. Include only known schema field
/// names and array positions, so the diagnostic never embeds provider text.
fn under(error: ThinkError, field: &str) -> ThinkError {
    match error {
        ThinkError::SchemaMismatchAt { pointer, expected } => ThinkError::SchemaMismatchAt {
            pointer: format!("/{}{pointer}", field.replace('~', "~0").replace('/', "~1")),
            expected,
        },
        other => other,
    }
}

fn take(entries: &mut Map<String, Json>, field: &str) -> Result<Json, ThinkError> {
    entries
        .remove(field)
        .ok_or_else(|| under(mismatch("required field"), field))
}

fn no_extras(entries: &Map<String, Json>) -> Result<(), ThinkError> {
    if entries.is_empty() {
        Ok(())
    } else {
        Err(mismatch("object with only the declared fields"))
    }
}

/// Decode exactly the shapes emitted by `schema`, without coercing values.
fn value(ty: &Type, json: Json) -> Result<Value, ThinkError> {
    Ok(match (ty, json) {
        (Type::Text, Json::String(text)) => Value::Text(text),
        (Type::Number, Json::Number(number)) => Value::Number(number),
        (Type::Bool, Json::Bool(flag)) => Value::Bool(flag),
        (Type::Time, Json::String(text)) if cynosure_base_types::timestamp_is_valid(&text) => {
            Value::Time(text)
        }
        (Type::EntityRef, Json::String(id)) => Value::EntityRef(EntityId(id)),
        (Type::Duration, Json::Object(mut entries)) => {
            let amount = take(&mut entries, "amount")?;
            let unit = take(&mut entries, "unit")?;
            let Json::Number(amount) = amount else {
                return Err(under(mismatch("number"), "amount"));
            };
            let Json::String(unit) = unit else {
                return Err(under(mismatch("string"), "unit"));
            };
            no_extras(&entries)?;
            Value::Duration(DurationValue { amount, unit })
        }
        (Type::Record(fields), Json::Object(mut entries)) => {
            let values = fields
                .iter()
                .map(|(key, ty)| {
                    Ok((
                        key.clone(),
                        value(ty, take(&mut entries, key)?).map_err(|err| under(err, key))?,
                    ))
                })
                .collect::<Result<_, ThinkError>>()?;
            no_extras(&entries)?;
            Value::Record(values)
        }
        (Type::Tuple(types), Json::Object(mut entries)) => {
            let values = types
                .iter()
                .enumerate()
                .map(|(index, ty)| {
                    let key = index.to_string();
                    value(ty, take(&mut entries, &key)?).map_err(|err| under(err, &key))
                })
                .collect::<Result<_, _>>()?;
            no_extras(&entries)?;
            Value::Tuple(values)
        }
        (Type::List(item), Json::Array(items)) => Value::List(
            items
                .into_iter()
                .enumerate()
                .map(|(index, v)| value(item, v).map_err(|err| under(err, &index.to_string())))
                .collect::<Result<_, _>>()?,
        ),
        (Type::Sum(variants), Json::String(variant)) if variants.values().all(Option::is_none) => {
            if !variants.contains_key(&variant) {
                return Err(mismatch("one of the declared enum values"));
            }
            Value::Sum {
                variant,
                payload: None,
            }
        }
        (Type::Sum(variants), Json::Object(mut entries))
            if variants.values().any(Option::is_some) =>
        {
            let tag = take(&mut entries, "variant")?;
            let Json::String(variant) = tag else {
                return Err(under(mismatch("string variant name"), "variant"));
            };
            let ty = variants
                .get(&variant)
                .ok_or_else(|| under(mismatch("one of the declared variant names"), "variant"))?;
            let payload = match ty {
                Some(ty) => Some(Box::new(
                    value(ty, take(&mut entries, "payload")?)
                        .map_err(|err| under(err, "payload"))?,
                )),
                None => None,
            };
            no_extras(&entries)?;
            Value::Sum { variant, payload }
        }
        (Type::Optional(_), Json::Null) => Value::Optional(None),
        (Type::Optional(item), json) if matches!(**item, Type::Optional(_)) => {
            let Json::Object(mut entries) = json else {
                return Err(mismatch("null or object with a value field"));
            };
            let child =
                value(item, take(&mut entries, "value")?).map_err(|err| under(err, "value"))?;
            no_extras(&entries)?;
            Value::Optional(Some(Box::new(child)))
        }
        (Type::Optional(item), json) => Value::Optional(Some(Box::new(value(item, json)?))),
        (ty, _) => return Err(mismatch(expected(ty))),
    })
}

fn expected(ty: &Type) -> &'static str {
    match ty {
        Type::Text | Type::EntityRef => "string",
        Type::Number => "number",
        Type::Bool => "boolean",
        Type::Time => "RFC 3339 timestamp with UTC offset",
        Type::Duration | Type::Record(_) | Type::Tuple(_) => "object with the declared fields",
        Type::List(_) => "array",
        Type::Sum(variants) if variants.values().all(Option::is_none) => {
            "one of the declared enum values"
        }
        Type::Sum(_) => "object with a declared variant",
        Type::Optional(_) => "null or matching value",
    }
}

pub(crate) fn bindings_match(ports: &Ports, bindings: &Bindings) -> bool {
    ports.len() == bindings.len()
        && ports
            .iter()
            .all(|(name, ty)| bindings.get(name).is_some_and(|v| matches_type(ty, v, 0)))
}

// The executor owns identity resolution and consumer-specific semantics.
pub(crate) fn matches_type(ty: &Type, value: &Value, depth: usize) -> bool {
    validated(ty, value, depth).is_ok()
}

/// Validate a final value already in contract form, such as an in-process
/// model reply. Report its location using the same paths as provider decoding.
pub(crate) fn validate_value(ty: &Type, value: &Value) -> Result<(), ThinkError> {
    validated(ty, value, 0).map_err(|err| under(err, "result"))
}

fn validated(ty: &Type, value: &Value, depth: usize) -> Result<(), ThinkError> {
    if depth >= 32 {
        return Err(mismatch("value nested at most 32 levels"));
    }
    let child = |ty, value| validated(ty, value, depth + 1);
    match (ty, value) {
        (Type::Text, Value::Text(_))
        | (Type::Number, Value::Number(_))
        | (Type::Bool, Value::Bool(_))
        | (Type::Duration, Value::Duration(_))
        | (Type::EntityRef, Value::EntityRef(_))
        | (Type::Optional(_), Value::Optional(None)) => Ok(()),
        (Type::Time, Value::Time(text)) if cynosure_base_types::timestamp_is_valid(text) => Ok(()),
        (Type::Record(fields), Value::Record(entries)) => {
            for (key, ty) in fields {
                let v = entries
                    .get(key)
                    .ok_or_else(|| under(mismatch("required field"), key))?;
                child(ty, v).map_err(|err| under(err, key))?;
            }
            if fields.len() != entries.len() {
                return Err(mismatch("object with only the declared fields"));
            }
            Ok(())
        }
        (Type::Tuple(types), Value::Tuple(values)) if types.len() == values.len() => types
            .iter()
            .zip(values)
            .enumerate()
            .try_for_each(|(index, (ty, value))| {
                child(ty, value).map_err(|err| under(err, &index.to_string()))
            }),
        (Type::List(ty), Value::List(values)) => {
            values.iter().enumerate().try_for_each(|(index, value)| {
                child(ty, value).map_err(|err| under(err, &index.to_string()))
            })
        }
        (Type::Optional(ty), Value::Optional(Some(value))) => {
            let result = child(ty, value);
            if matches!(**ty, Type::Optional(_)) {
                result.map_err(|err| under(err, "value"))
            } else {
                result
            }
        }
        (Type::Sum(variants), Value::Sum { variant, payload }) => {
            match (variants.get(variant), payload) {
                (Some(None), None) => Ok(()),
                (Some(Some(ty)), Some(value)) => {
                    child(ty, value).map_err(|err| under(err, "payload"))
                }
                (Some(Some(_)), None) => Err(under(mismatch("required field"), "payload")),
                (Some(None), Some(_)) => {
                    Err(under(mismatch("no payload for this variant"), "payload"))
                }
                (None, _) if variants.values().all(Option::is_none) => Err(mismatch(expected(ty))),
                (None, _) => Err(under(
                    mismatch("one of the declared variant names"),
                    "variant",
                )),
            }
        }
        (ty, _) => Err(mismatch(expected(ty))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_enum_and_nested_list_are_checked_without_coercion() {
        let decision = Type::Sum([("yes".into(), None), ("no".into(), None)].into());
        let description = Type::Record(
            [
                ("decision".into(), decision),
                ("why/list".into(), Type::List(Box::new(Type::Text))),
            ]
            .into(),
        );
        let schema = response(&description).unwrap();
        assert_eq!(
            schema["properties"]["result"]["properties"]["decision"],
            json!({"type": "string", "enum": ["no", "yes"]})
        );
        let reply = decode(
            &description,
            r#"{"result":{"decision":"yes","why/list":["deadline today"]}}"#,
        )
        .unwrap();
        assert_eq!(
            reply,
            Value::Record(
                [
                    (
                        "decision".into(),
                        Value::Sum {
                            variant: "yes".into(),
                            payload: None
                        }
                    ),
                    (
                        "why/list".into(),
                        Value::List(vec![Value::Text("deadline today".into())])
                    )
                ]
                .into()
            )
        );
        assert_eq!(
            decode(
                &description,
                r#"{"result":{"decision":"yes","why/list":[34]}}"#
            ),
            Err(ThinkError::SchemaMismatchAt {
                pointer: "/result/why~1list/0".into(),
                expected: "string",
            })
        );
        assert_eq!(
            decode(
                &description,
                r#"{"result":{"decision":"maybe","why/list":[]}}"#
            ),
            Err(ThinkError::SchemaMismatchAt {
                pointer: "/result/decision".into(),
                expected: "one of the declared enum values",
            })
        );
    }

    #[test]
    fn payload_sum_preserves_typed_tuple_and_adjacent_optionals() {
        let ty = Type::Sum(
            [
                ("none".into(), None),
                (
                    "found".into(),
                    Some(Type::Tuple(vec![
                        Type::Time,
                        Type::EntityRef,
                        Type::Duration,
                        Type::Optional(Box::new(Type::Optional(Box::new(Type::Bool)))),
                    ])),
                ),
            ]
            .into(),
        );
        let schema = response(&ty).unwrap();
        assert_eq!(
            schema["properties"]["result"]["anyOf"][0]["properties"]["payload"]["required"],
            json!(["0", "1", "2", "3"])
        );
        let value = decode(
            &ty,
            r#"{"result":{"variant":"found","payload":{"0":"2026-12-10T08:00:00+03:00","1":"e","2":{"amount":1,"unit":"hours"},"3":{"value":null}}}}"#,
        )
        .unwrap();
        assert_eq!(
            value,
            Value::Sum {
                variant: "found".into(),
                payload: Some(Box::new(Value::Tuple(vec![
                    Value::Time("2026-12-10T08:00:00+03:00".into()),
                    Value::EntityRef(EntityId("e".into())),
                    Value::Duration(DurationValue {
                        amount: 1.into(),
                        unit: "hours".into()
                    }),
                    Value::Optional(Some(Box::new(Value::Optional(None)))),
                ]))),
            }
        );
        assert!(validate_value(&ty, &value).is_ok());
        assert_eq!(
            decode(
                &ty,
                r#"{"result":{"variant":"found","payload":{"0":"tomorrow"}}}"#
            ),
            Err(ThinkError::SchemaMismatchAt {
                pointer: "/result/payload/0".into(),
                expected: "RFC 3339 timestamp with UTC offset",
            })
        );
    }
}
