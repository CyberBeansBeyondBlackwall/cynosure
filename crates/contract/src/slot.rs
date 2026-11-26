//! Named slots separate entity-local identity from a trusted nominal type.
//! Deserialization validates names and wire shape, not catalog membership,
//! value compatibility, existence of entity references, or permission to write.
//!
//! # Integration
//!
//! - Storage supplies `Slots` snapshots keyed by exact name. Implement
//!   `SlotWriter` with transaction-time type and permission checks. On Create,
//!   persist the allocated UUID with the event so retries return the same
//!   receipt. Trusted import/triage identity reservation is a separate store
//!   operation keyed by `(namespace, key)`, not a flow write variant.
//! - Wire `SlotWriteSpec` and `SlotReadSpec` into flow nodes. Resolve write
//!   input types and check read output schemas against the trusted catalog
//!   before checking data edges. Bind writes and validate the receipt's output
//!   ports; read a fresh snapshot and propagate ambiguity rather than treating
//!   it as absence.
//! - Replace the legacy registration requirements with `SlotRequirement`.
//!   Key any flow-provided name overrides by the declared input and type; reject
//!   overrides without a matching trusted requirement. Check requirements at
//!   composition where the entity is known, and again before invoking a node.
//!   Missing or ambiguous required slots do not satisfy a requirement. Keep
//!   existing plugin capability and approval checks independent of slot lookup.
//! - The legacy `Node`, `MemoryChange` and registration shapes remain in use
//!   until their call sites switch; remove the old component-by-type path at
//!   that point rather than maintaining both as storage models.

use std::{borrow::Borrow, collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

use crate::{
    ContractFuture,
    channel::InvocationRef,
    types::{Bindings, EntityId, PortName, Ports, Type, Value},
};

/// Nonblank, case-sensitive key. Never trimmed or normalized.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SlotName(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlankSlotName;

impl fmt::Display for BlankSlotName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("slot name must not be blank")
    }
}

impl std::error::Error for BlankSlotName {}

impl SlotName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for SlotName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl TryFrom<String> for SlotName {
    type Error = BlankSlotName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name.trim().is_empty() {
            return Err(BlankSlotName);
        }
        Ok(Self(name))
    }
}

impl TryFrom<&str> for SlotName {
    type Error = BlankSlotName;

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        name.to_owned().try_into()
    }
}

impl From<SlotName> for String {
    fn from(name: SlotName) -> Self {
        name.0
    }
}

impl fmt::Display for SlotName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A nominal ID such as `Text` or `Contact`, checked against the host catalog.
/// Equal structural schemas do not imply equal IDs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotTypeId(pub String);

impl From<&str> for SlotTypeId {
    fn from(id: &str) -> Self {
        Self(id.into())
    }
}

impl fmt::Display for SlotTypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub type_id: SlotTypeId,
    pub value: Value,
}

pub type Slots = BTreeMap<SlotName, Slot>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotSelector {
    pub type_id: SlotTypeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<SlotName>,
}

/// The trusted node registration declares the input and required nominal type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotRequirement {
    pub input: PortName,
    pub type_id: SlotTypeId,
}

impl SlotRequirement {
    /// A flow supplies only a name override for this requirement, not a type.
    pub fn selector(&self, name: Option<SlotName>) -> SlotSelector {
        SlotSelector {
            type_id: self.type_id.clone(),
            name,
        }
    }
}

/// The host checks `value_schema` for exact equality with the trusted catalog
/// schema before using the declared `value` output in flow validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotReadSpec {
    pub selector: SlotSelector,
    pub value_schema: Type,
}

impl SlotReadSpec {
    pub fn inputs(&self) -> Ports {
        Ports::from([("entity".into(), Type::EntityRef)])
    }

    pub fn outputs(&self) -> Ports {
        Ports::from([(
            "value".into(),
            Type::Optional(Box::new(self.value_schema.clone())),
        )])
    }
}

/// One source-backed operation per activation. The catalog, not the flow,
/// supplies the schema for the `value` port of `Set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum SlotWriteSpec {
    Create {},
    Set { name: SlotName, type_id: SlotTypeId },
    Remove { name: SlotName, type_id: SlotTypeId },
    Merge {},
}

impl SlotWriteSpec {
    pub fn outputs(&self) -> Ports {
        let mut ports = Ports::from([("event".into(), Type::Number)]);
        if matches!(self, Self::Create {}) {
            ports.insert("entity".into(), Type::EntityRef);
        }
        ports
    }

    /// Bind the wire shape only. The host must check port and catalog schemas,
    /// and the writer must validate the request again at commit time.
    pub fn bind(&self, mut inputs: Bindings) -> Option<SlotWrite> {
        fn entity(inputs: &mut Bindings, port: &str) -> Option<EntityId> {
            match inputs.remove(port)? {
                Value::EntityRef(entity) => Some(entity),
                _ => None,
            }
        }

        let Value::Text(source) = inputs.remove("source")? else {
            return None;
        };
        let change = match self {
            Self::Create {} => SlotChange::Create {},
            Self::Set { name, type_id } => SlotChange::Set {
                entity: entity(&mut inputs, "entity")?,
                name: name.clone(),
                slot: Slot {
                    type_id: type_id.clone(),
                    value: inputs.remove("value")?,
                },
            },
            Self::Remove { name, type_id } => SlotChange::Remove {
                entity: entity(&mut inputs, "entity")?,
                name: name.clone(),
                type_id: type_id.clone(),
            },
            Self::Merge {} => SlotChange::Merge {
                from: entity(&mut inputs, "from")?,
                into: entity(&mut inputs, "into")?,
            },
        };
        inputs.is_empty().then_some(SlotWrite { source, change })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotWrite {
    /// ID of an existing source in this user's store, not source text or a path.
    pub source: String,
    pub change: SlotChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum SlotChange {
    /// Create an empty entity. Only the store allocates the UUID.
    Create {},
    /// Inserts a slot or replaces its value if the nominal ID is unchanged.
    Set {
        entity: EntityId,
        name: SlotName,
        slot: Slot,
    },
    /// Removes the slot only if its current nominal ID matches `type_id`.
    Remove {
        entity: EntityId,
        name: SlotName,
        type_id: SlotTypeId,
    },
    Merge {
        from: EntityId,
        into: EntityId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum SlotWriteReceipt {
    Created { entity: EntityId, event: i64 },
    Written { event: i64 },
}

impl SlotWriteReceipt {
    pub fn into_bindings(self) -> Bindings {
        let (event, entity) = match self {
            Self::Created { entity, event } => (event, Some(entity)),
            Self::Written { event } => (event, None),
        };
        let mut out = Bindings::from([("event".into(), Value::Number(event.into()))]);
        if let Some(entity) = entity {
            out.insert("entity".into(), Value::EntityRef(entity));
        }
        out
    }
}

pub trait SlotWriter: Send + Sync {
    /// Commit the event and projection atomically. Reusing an invocation with
    /// the identical request returns its original receipt (including the UUID
    /// for Create). Reject reuse with a different request.
    fn write(
        &self,
        invocation: InvocationRef,
        request: SlotWrite,
    ) -> ContractFuture<'_, SlotWriteReceipt>;
}
