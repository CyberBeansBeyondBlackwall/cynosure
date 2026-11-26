//! Deterministic core memory operations. This is not a privileged host writer.
use serde::{Deserialize, Serialize};

use crate::{
    ContractFuture,
    channel::InvocationRef,
    types::{Bindings, ComponentName, EntityId, Ports, Type, Value},
};

/// One operation per activation. A set consumes a complete typed record;
/// its declared schema must match the trusted store catalog at write time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum MemoryWriteSpec {
    Set {
        component: ComponentName,
        fields: Ports,
    },
    Remove {
        component: ComponentName,
    },
    Merge,
}

impl MemoryWriteSpec {
    pub fn inputs(&self) -> Ports {
        let mut ports = Ports::from([("source".into(), Type::Text)]);
        match self {
            Self::Set { fields, .. } => {
                ports.insert("entity".into(), Type::EntityRef);
                ports.insert("fields".into(), Type::Record(fields.clone()));
            }
            Self::Remove { .. } => {
                ports.insert("entity".into(), Type::EntityRef);
            }
            Self::Merge => {
                ports.insert("from".into(), Type::EntityRef);
                ports.insert("into".into(), Type::EntityRef);
            }
        }
        ports
    }

    pub fn bind(&self, mut inputs: Bindings) -> Option<MemoryWrite> {
        fn entity(inputs: &mut Bindings, name: &str) -> Option<EntityId> {
            match inputs.remove(name)? {
                Value::EntityRef(id) => Some(id),
                _ => None,
            }
        }
        let Value::Text(source) = inputs.remove("source")? else {
            return None;
        };
        let change = match self {
            Self::Set { component, fields } => {
                let entity = entity(&mut inputs, "entity")?;
                let Value::Record(data) = inputs.remove("fields")? else {
                    return None;
                };
                MemoryChange::Set {
                    entity,
                    component: component.clone(),
                    schema: fields.clone(),
                    data,
                }
            }
            Self::Remove { component } => MemoryChange::Remove {
                entity: entity(&mut inputs, "entity")?,
                component: component.clone(),
            },
            Self::Merge => MemoryChange::Merge {
                from: entity(&mut inputs, "from")?,
                into: entity(&mut inputs, "into")?,
            },
        };
        inputs.is_empty().then_some(MemoryWrite { source, change })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryWrite {
    /// ID of an existing source in this user's store, not source text or a path.
    pub source: String,
    pub change: MemoryChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryChange {
    Set {
        entity: EntityId,
        component: ComponentName,
        schema: Ports,
        data: Bindings,
    },
    Remove {
        entity: EntityId,
        component: ComponentName,
    },
    Merge {
        from: EntityId,
        into: EntityId,
    },
}

pub trait MemoryWriter: Send + Sync {
    /// Return the durable event sequence. Atomically commit the event and its
    /// projection; replay of an identical invocation/request returns that
    /// sequence without a new write. Reject reuse with a different request.
    fn write(&self, invocation: InvocationRef, request: MemoryWrite) -> ContractFuture<'_, i64>;
}
