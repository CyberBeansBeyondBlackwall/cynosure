use std::{error::Error, fmt};

use cynosure_contract::{
    slot::{
        Slot, SlotName, SlotReadSpec, SlotRequirement, SlotSelector, SlotTypeId, SlotWriteSpec,
        Slots,
    },
    types::{Ports, Type, Value},
};

use crate::{ComponentCatalog, value_matches_type};

pub(crate) fn builtin_slot_schema(id: &str) -> Option<Type> {
    Some(match id {
        "Text" => Type::Text,
        "Number" => Type::Number,
        "Bool" => Type::Bool,
        "Time" => Type::Time,
        "Duration" => Type::Duration,
        "EntityRef" => Type::EntityRef,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotResolution<'a> {
    Missing,
    Unique {
        name: &'a SlotName,
        slot: &'a Slot,
    },
    /// Exact matching names, in ascending order.
    Ambiguous(Vec<SlotName>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotError {
    UnknownType(SlotTypeId),
    InvalidValue(SlotTypeId),
    ReadSchemaMismatch(SlotTypeId),
    TypeMismatch {
        expected: SlotTypeId,
        actual: SlotTypeId,
    },
    MissingSlot,
    Ambiguous(Vec<SlotName>),
    MissingInput(String),
    InputNotEntityRef(String),
}

impl fmt::Display for SlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownType(id) => write!(f, "slot type {id} is not registered"),
            Self::InvalidValue(id) => write!(f, "value does not match slot type {id}"),
            Self::ReadSchemaMismatch(id) => {
                write!(f, "declared read schema differs from slot type {id}")
            }
            Self::TypeMismatch { expected, actual } => {
                write!(f, "expected slot type {expected}, found {actual}")
            }
            Self::MissingSlot => f.write_str("slot is missing"),
            Self::Ambiguous(names) => {
                f.write_str("choose a slot by name:")?;
                for name in names {
                    write!(f, " {:?}", name.as_str())?;
                }
                Ok(())
            }
            Self::MissingInput(input) => {
                write!(f, "slot requirement names undeclared input {input}")
            }
            Self::InputNotEntityRef(input) => write!(
                f,
                "slot requirement input {input} is not an entity reference"
            ),
        }
    }
}

impl Error for SlotError {}

impl ComponentCatalog {
    /// Built-in types plus the same trusted record definitions already
    /// registered by host code. Slot names never participate in this lookup.
    pub fn slot_schema(&self, type_id: &SlotTypeId) -> Result<Type, SlotError> {
        if let Some(schema) = builtin_slot_schema(&type_id.0) {
            return Ok(schema);
        }
        self.description(&type_id.0)
            .map(|description| Type::Record(description.fields.clone()))
            .map_err(|_| SlotError::UnknownType(type_id.clone()))
    }

    pub fn validate_slot(&self, slot: &Slot) -> Result<(), SlotError> {
        if value_matches_type(&slot.value, &self.slot_schema(&slot.type_id)?) {
            Ok(())
        } else {
            Err(SlotError::InvalidValue(slot.type_id.clone()))
        }
    }

    /// Check a Set with the current nominal ID at the same name, if present.
    /// The store supplies this ID from inside its write transaction.
    pub fn validate_slot_set(
        &self,
        slot: &Slot,
        current: Option<&SlotTypeId>,
    ) -> Result<(), SlotError> {
        self.validate_slot(slot)?;
        if let Some(current) = current {
            check_type(current, &slot.type_id)?;
        }
        Ok(())
    }

    /// Remove requires a present name with the requested nominal ID. Replay
    /// of an already accepted invocation is handled before this check.
    pub fn validate_slot_remove(
        &self,
        expected: &SlotTypeId,
        current: Option<&SlotTypeId>,
    ) -> Result<(), SlotError> {
        self.slot_schema(expected)?;
        check_type(expected, current.ok_or(SlotError::MissingSlot)?)
    }

    /// Static input schemas for the executor. Set uses the catalog schema for
    /// `value`; Remove still checks that its nominal type is registered.
    pub fn slot_write_inputs(&self, spec: &SlotWriteSpec) -> Result<Ports, SlotError> {
        let mut ports = Ports::from([("source".into(), Type::Text)]);
        match spec {
            SlotWriteSpec::Create {} => {}
            SlotWriteSpec::Set { type_id, .. } => {
                ports.insert("entity".into(), Type::EntityRef);
                ports.insert("value".into(), self.slot_schema(type_id)?);
            }
            SlotWriteSpec::Remove { type_id, .. } => {
                self.slot_schema(type_id)?;
                ports.insert("entity".into(), Type::EntityRef);
            }
            SlotWriteSpec::Merge {} => {
                ports.insert("from".into(), Type::EntityRef);
                ports.insert("into".into(), Type::EntityRef);
            }
        }
        Ok(ports)
    }

    /// Validate a trusted registration before checking specific entities.
    pub fn validate_slot_requirement(
        &self,
        inputs: &Ports,
        req: &SlotRequirement,
    ) -> Result<(), SlotError> {
        match inputs.get(&req.input) {
            None => return Err(SlotError::MissingInput(req.input.clone())),
            Some(Type::EntityRef) => {}
            Some(_) => return Err(SlotError::InputNotEntityRef(req.input.clone())),
        }
        self.slot_schema(&req.type_id)?;
        Ok(())
    }

    /// Compare nominal IDs, even for types with identical record fields. A
    /// named lookup with the wrong type is missing, not a fallback to another
    /// name. Multiple unnamed matches are reported without choosing a value.
    pub fn resolve_slot<'a>(
        &self,
        slots: &'a Slots,
        selector: &SlotSelector,
    ) -> Result<SlotResolution<'a>, SlotError> {
        self.slot_schema(&selector.type_id)?;
        let (name, slot) = if let Some(name) = &selector.name {
            let Some(entry) = slots
                .get_key_value(name)
                .filter(|(_, slot)| slot.type_id == selector.type_id)
            else {
                return Ok(SlotResolution::Missing);
            };
            entry
        } else {
            let mut matches = slots
                .iter()
                .filter(|(_, slot)| slot.type_id == selector.type_id);
            let Some((name, slot)) = matches.next() else {
                return Ok(SlotResolution::Missing);
            };
            if let Some((second, _)) = matches.next() {
                let names = [name, second]
                    .into_iter()
                    .chain(matches.map(|(name, _)| name))
                    .cloned()
                    .collect();
                return Ok(SlotResolution::Ambiguous(names));
            }
            (name, slot)
        };
        self.validate_slot(slot)?;
        Ok(SlotResolution::Unique { name, slot })
    }

    /// Check before using the read spec's declared output in flow validation.
    pub fn validate_slot_read(&self, spec: &SlotReadSpec) -> Result<(), SlotError> {
        if self.slot_schema(&spec.selector.type_id)? == spec.value_schema {
            Ok(())
        } else {
            Err(SlotError::ReadSchemaMismatch(spec.selector.type_id.clone()))
        }
    }

    /// Reads always give Optional, since an entity can lose a slot after
    /// validation. Ambiguous reads fail explicitly instead of picking a value.
    pub fn read_slot(&self, slots: &Slots, spec: &SlotReadSpec) -> Result<Value, SlotError> {
        self.validate_slot_read(spec)?;
        match self.resolve_slot(slots, &spec.selector)? {
            SlotResolution::Missing => Ok(Value::Optional(None)),
            SlotResolution::Unique { slot, .. } => {
                Ok(Value::Optional(Some(Box::new(slot.value.clone()))))
            }
            SlotResolution::Ambiguous(names) => Err(SlotError::Ambiguous(names)),
        }
    }
}

fn check_type(expected: &SlotTypeId, actual: &SlotTypeId) -> Result<(), SlotError> {
    if expected == actual {
        Ok(())
    } else {
        Err(SlotError::TypeMismatch {
            expected: expected.clone(),
            actual: actual.clone(),
        })
    }
}
