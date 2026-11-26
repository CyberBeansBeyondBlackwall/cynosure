//! Type descriptors and wire values. Semantic checks (including component
//! compatibility and timestamp parsing) belong in the base-types crate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Opaque identity assigned by the core, independent of plugin identifiers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntityId(pub String);

pub type PortName = String;
pub type Ports = BTreeMap<PortName, Type>;
pub type Bindings = BTreeMap<PortName, Value>;
pub type ComponentName = String;

/// A schema for a value. A sum maps each variant to its payload schema, or
/// `null` for a variant with no payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Type {
    Text,
    Number,
    Bool,
    Time,
    Duration,
    Record(Ports),
    Tuple(Vec<Type>),
    Sum(BTreeMap<String, Option<Type>>),
    List(Box<Type>),
    Optional(Box<Type>),
    EntityRef,
}

/// Wire representation of a duration independent of any start or end time.
/// Unit validation and calendar arithmetic are not part of the wire contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurationValue {
    pub amount: serde_json::Number,
    /// Unit name (e.g. `seconds`); can represent calendar or business units.
    pub unit: String,
}

/// A tagged value. Compare it against its governing [`Type`] before use.
/// An absent optional is distinct from a missing record field or port.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Value {
    Text(String),
    Number(serde_json::Number),
    Bool(bool),
    /// RFC 3339 timestamp with an explicit UTC designator or numeric offset.
    /// The wire layer carries the string; base-types rejects invalid timestamps.
    Time(String),
    Duration(DurationValue),
    Record(Bindings),
    Tuple(Vec<Value>),
    Sum {
        variant: String,
        payload: Option<Box<Value>>,
    },
    List(Vec<Value>),
    Optional(Option<Box<Value>>),
    EntityRef(EntityId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentDescription {
    pub name: ComponentName,
    pub fields: Ports,
}

/// Required components of the entity reference bound to the named input.
/// Validate when composing a flow and recheck before use; attribute reads can
/// return an optional because a component may disappear before execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentRequirement {
    pub input: PortName,
    pub components: Vec<ComponentName>,
}
