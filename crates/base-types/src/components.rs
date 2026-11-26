use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    error::Error,
    fmt,
};

use cynosure_contract::types::{
    Bindings, ComponentDescription, ComponentName, ComponentRequirement, Ports, Type, Value,
};

use crate::{compatibility::fields_match, slots::builtin_slot_schema, value_matches_type};

/// Component data for one entity, supplied by the host. Identity and storage
/// are deliberately separate from this view.
pub type Components = BTreeMap<ComponentName, Bindings>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentError {
    DuplicateComponent(ComponentName),
    UnknownComponent(ComponentName),
    MissingComponent(ComponentName),
    InvalidComponent(ComponentName),
    MissingInput(String),
    InputNotEntityRef(String),
    UnknownAttribute {
        component: ComponentName,
        field: String,
    },
    InvalidAttribute {
        component: ComponentName,
        field: String,
    },
}

impl fmt::Display for ComponentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateComponent(name) => write!(f, "component {name} is already registered"),
            Self::UnknownComponent(name) => write!(f, "component {name} is not registered"),
            Self::MissingComponent(name) => write!(f, "entity lacks required component {name}"),
            Self::InvalidComponent(name) => write!(f, "component {name} does not match its schema"),
            Self::MissingInput(input) => write!(f, "requirement names undeclared input {input}"),
            Self::InputNotEntityRef(input) => {
                write!(f, "required input {input} is not an entity reference")
            }
            Self::UnknownAttribute { component, field } => {
                write!(f, "undeclared attribute {component}.{field}")
            }
            Self::InvalidAttribute { component, field } => {
                write!(f, "attribute {component}.{field} does not match its schema")
            }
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

    /// Validate a requirement against the node's input declaration and the
    /// catalog before accepting the node registration.
    pub fn validate_requirement(
        &self,
        inputs: &Ports,
        requirement: &ComponentRequirement,
    ) -> Result<(), ComponentError> {
        match inputs.get(&requirement.input) {
            None => return Err(ComponentError::MissingInput(requirement.input.clone())),
            Some(Type::EntityRef) => {}
            Some(_) => return Err(ComponentError::InputNotEntityRef(requirement.input.clone())),
        }
        for name in &requirement.components {
            self.description(name)?;
        }
        Ok(())
    }

    /// Check the component guarantees for the entity bound to this input.
    /// Additional components are allowed. Call again with current presence
    /// before use; an EntityRef on its own carries no component guarantees.
    pub fn check_requirement(
        &self,
        requirement: &ComponentRequirement,
        available: &BTreeSet<ComponentName>,
    ) -> Result<(), ComponentError> {
        for name in &requirement.components {
            self.description(name)?;
            if !available.contains(name) {
                return Err(ComponentError::MissingComponent(name.clone()));
            }
        }
        Ok(())
    }

    /// Check a complete component record against its registered fields.
    pub fn validate_component(
        &self,
        component: &str,
        fields: &Bindings,
    ) -> Result<(), ComponentError> {
        if fields_match(fields, &self.description(component)?.fields) {
            Ok(())
        } else {
            Err(ComponentError::InvalidComponent(component.into()))
        }
    }

    fn field_type(&self, component: &str, field: &str) -> Result<&Type, ComponentError> {
        self.description(component)?
            .fields
            .get(field)
            .ok_or_else(|| ComponentError::UnknownAttribute {
                component: component.into(),
                field: field.into(),
            })
    }

    /// Static type of the read: always optional, even for required components.
    pub fn attribute_type(&self, component: &str, field: &str) -> Result<Type, ComponentError> {
        Ok(Type::Optional(Box::new(
            self.field_type(component, field)?.clone(),
        )))
    }

    /// A declared attribute absent from the current view yields Optional(None).
    /// Unknown declarations and incorrectly typed present data are errors.
    pub fn read_attribute(
        &self,
        current: &Components,
        component: &str,
        field: &str,
    ) -> Result<Value, ComponentError> {
        let schema = self.field_type(component, field)?;
        let value = current.get(component).and_then(|fields| fields.get(field));
        match value {
            Some(value) if !value_matches_type(value, schema) => {
                Err(ComponentError::InvalidAttribute {
                    component: component.into(),
                    field: field.into(),
                })
            }
            _ => Ok(Value::Optional(value.map(|value| Box::new(value.clone())))),
        }
    }
}
