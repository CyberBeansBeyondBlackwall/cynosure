use cynosure_contract::types::{Bindings, Ports, Type, Value};

/// Whether any valid value emitted by `output` can be passed unchanged to
/// `input`. No coercion, record projection, or implicit optional wrapping.
/// A sum can feed a broader sum if all its variants (with matching payload
/// presence and compatible payload types) are accepted by the consumer.
pub fn edge_is_compatible(output: &Type, input: &Type) -> bool {
    match (output, input) {
        (Type::List(out), Type::List(input)) | (Type::Optional(out), Type::Optional(input)) => {
            edge_is_compatible(out, input)
        }
        (Type::Tuple(out), Type::Tuple(input)) => {
            out.len() == input.len()
                && out
                    .iter()
                    .zip(input)
                    .all(|(out, input)| edge_is_compatible(out, input))
        }
        (Type::Record(out), Type::Record(input)) => {
            out.len() == input.len()
                && out.iter().all(|(field, out)| {
                    input
                        .get(field)
                        .is_some_and(|input| edge_is_compatible(out, input))
                })
        }
        (Type::Sum(out), Type::Sum(input)) => {
            out.iter().all(|(tag, out)| match (out, input.get(tag)) {
                (None, Some(None)) => true,
                (Some(out), Some(Some(input))) => edge_is_compatible(out, input),
                _ => false,
            })
        }
        _ => output == input,
    }
}

/// Check a wire value against its schema. This does not resolve entity IDs
/// or interpret duration units; those checks depend on the consumer.
pub fn value_matches_type(value: &Value, schema: &Type) -> bool {
    match (value, schema) {
        (Value::Text(_), Type::Text)
        | (Value::Number(_), Type::Number)
        | (Value::Bool(_), Type::Bool)
        | (Value::Duration(_), Type::Duration)
        | (Value::EntityRef(_), Type::EntityRef)
        | (Value::Optional(None), Type::Optional(_)) => true,
        (Value::Time(timestamp), Type::Time) => crate::timestamp_is_valid(timestamp),
        (Value::Record(fields), Type::Record(schemas)) => fields_match(fields, schemas),
        (Value::Tuple(values), Type::Tuple(schemas)) => {
            values.len() == schemas.len()
                && values
                    .iter()
                    .zip(schemas)
                    .all(|(value, schema)| value_matches_type(value, schema))
        }
        (Value::Sum { variant, payload }, Type::Sum(variants)) => {
            match (payload, variants.get(variant)) {
                (None, Some(None)) => true,
                (Some(value), Some(Some(schema))) => value_matches_type(value, schema),
                _ => false,
            }
        }
        (Value::List(values), Type::List(item)) => {
            values.iter().all(|value| value_matches_type(value, item))
        }
        (Value::Optional(Some(value)), Type::Optional(inner)) => value_matches_type(value, inner),
        _ => false,
    }
}

pub(crate) fn fields_match(fields: &Bindings, schemas: &Ports) -> bool {
    fields.len() == schemas.len()
        && schemas.iter().all(|(field, schema)| {
            fields
                .get(field)
                .is_some_and(|value| value_matches_type(value, schema))
        })
}
