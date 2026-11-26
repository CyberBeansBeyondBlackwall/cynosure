use std::{collections::BTreeSet, fmt};

use cynosure_contract::{
    flow::Node,
    plugin::NodeSlotRequirements,
    slot::{Slot, SlotName, SlotSelector},
    types::{Bindings, EntityId, PortName, Type, Value},
};

use crate::{
    Error, Host, Result, Semantics, invalid,
    plan::{Catalog, Plan, Requirements},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotLookupError {
    Invalid(String),
    Ambiguous(Vec<SlotName>),
    MissingRequired(PortName),
}

impl fmt::Display for SlotLookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid slot: {reason}"),
            Self::Ambiguous(names) => write!(f, "ambiguous slot; choose one of {names:?}"),
            Self::MissingRequired(input) => write!(f, "required slot missing on input {input}"),
        }
    }
}

impl std::error::Error for SlotLookupError {}

/// A resolved trusted requirement, available to the host's command preparation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedSlot {
    pub input: PortName,
    pub name: SlotName,
    pub slot: Slot,
}

pub(crate) fn register_requirements(
    catalog: &Catalog,
    semantics: &dyn Semantics,
    declarations: impl IntoIterator<Item = NodeSlotRequirements>,
) -> Result<Requirements> {
    let mut by_plugin = Requirements::new();
    for NodeSlotRequirements { key, requirements } in declarations {
        let reg = catalog
            .get(&key.plugin)
            .and_then(|plugin| plugin.nodes.iter().find(|reg| reg.key == key))
            .ok_or_else(|| invalid(format!("slot requirements on unknown capability {key:?}")))?;
        let mut keys = BTreeSet::new();
        for req in &requirements {
            if reg.inputs.get(&req.input) != Some(&Type::EntityRef) {
                return Err(invalid(format!(
                    "slot requirement on non-entity input: {key:?}/{}",
                    req.input
                )));
            }
            if !keys.insert((&req.input, &req.type_id)) {
                return Err(invalid(format!("duplicate slot requirement for {key:?}")));
            }
            semantics.slot_schema(&req.type_id).map_err(Error::Slot)?;
        }
        if by_plugin
            .entry(key.plugin)
            .or_default()
            .insert(key.name, requirements)
            .is_some()
        {
            return Err(invalid("duplicate slot requirement declaration"));
        }
    }
    Ok(by_plugin)
}

impl Host {
    pub(crate) fn resolve_slot(
        &self,
        plan: &Plan,
        entity: &EntityId,
        selector: &SlotSelector,
    ) -> Result<Option<(SlotName, Slot)>> {
        let schema = plan.slot_schema(&selector.type_id)?;
        let resolved = self
            .semantics
            .resolve_slot(entity, selector)
            .map_err(Error::Slot)?;
        if let Some((name, slot)) = &resolved {
            if slot.type_id != selector.type_id
                || selector
                    .name
                    .as_ref()
                    .is_some_and(|expected| expected != name)
            {
                return Err(Error::Slot(SlotLookupError::Invalid(
                    "lookup returned a different name or type".into(),
                )));
            }
            self.semantics
                .validate_value(schema, &slot.value)
                .map_err(|reason| Error::Slot(SlotLookupError::Invalid(reason)))?;
        }
        Ok(resolved)
    }

    pub(crate) fn required_slots(
        &self,
        plan: &Plan,
        node: &Node,
        inputs: &Bindings,
    ) -> Result<Vec<CheckedSlot>> {
        plan.selectors(node)?
            .into_iter()
            .map(|(input, selector)| {
                let Some(Value::EntityRef(entity)) = inputs.get(&input) else {
                    return Err(Error::Invariant("validated slot requirement inputs"));
                };
                let (name, slot) = self
                    .resolve_slot(plan, entity, &selector)?
                    .ok_or_else(|| Error::Slot(SlotLookupError::MissingRequired(input.clone())))?;
                Ok(CheckedSlot { input, name, slot })
            })
            .collect()
    }
}
