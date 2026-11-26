use std::{
    collections::{BTreeMap, btree_map::Entry},
    error::Error,
    fmt,
};

use cynosure_contract::types::{ComponentDescription, ComponentName, Type};

use crate::slots::builtin_slot_schema;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentError {
    DuplicateComponent(ComponentName),
    UnknownComponent(ComponentName),
}

impl fmt::Display for ComponentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateComponent(name) => write!(f, "component {name} is already registered"),
            Self::UnknownComponent(name) => write!(f, "component {name} is not registered"),
        }
    }
}

impl Error for ComponentError {}

/// Trusted component definitions. Extending the catalog does not change
/// the compatibility rules. `default()` has no record definitions.
#[derive(Clone, Debug, Default)]
pub struct ComponentCatalog {
    descriptions: BTreeMap<ComponentName, ComponentDescription>,
}

impl ComponentCatalog {
    pub fn starter() -> Self {
        let definitions: [(&str, &[(&str, Type)]); 4] = [
            ("Contact", &[("email", Type::Text)]),
            ("Telegram", &[("id", Type::Text)]),
            (
                "Assignment",
                &[("owner", Type::EntityRef), ("due", Type::Time)],
            ),
            ("Provenance", &[("source", Type::Text)]),
        ];
        Self {
            descriptions: definitions
                .into_iter()
                .map(|(name, fields)| {
                    (
                        name.into(),
                        ComponentDescription {
                            name: name.into(),
                            fields: fields
                                .iter()
                                .map(|(name, schema)| (name.to_string(), schema.clone()))
                                .collect(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Add a definition without silently replacing an existing one.
    pub fn register(&mut self, description: ComponentDescription) -> Result<(), ComponentError> {
        if builtin_slot_schema(&description.name).is_some() {
            return Err(ComponentError::DuplicateComponent(description.name));
        }
        match self.descriptions.entry(description.name.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(description);
                Ok(())
            }
            Entry::Occupied(slot) => Err(ComponentError::DuplicateComponent(slot.key().clone())),
        }
    }

    pub fn descriptions(&self) -> impl Iterator<Item = &ComponentDescription> {
        self.descriptions.values()
    }

    pub fn description(&self, component: &str) -> Result<&ComponentDescription, ComponentError> {
        self.descriptions
            .get(component)
            .ok_or_else(|| ComponentError::UnknownComponent(component.into()))
    }
}
