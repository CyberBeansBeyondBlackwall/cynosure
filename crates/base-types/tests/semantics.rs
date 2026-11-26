use std::collections::BTreeSet;

use cynosure_base_types::{
    ComponentCatalog, ComponentError, Components, edge_is_compatible, timestamp_is_valid,
    value_matches_type,
};
use cynosure_contract::types::{ComponentDescription, ComponentRequirement, EntityId, Type, Value};

#[test]
fn edges_pass_values_unchanged_without_coercion() {
    let optional = |ty| Type::Optional(Box::new(ty));
    let record = |ty| Type::Record([("status".into(), ty)].into());
    let narrow = Type::Sum([("waiting".into(), None)].into());
    let wide = Type::Sum([("waiting".into(), None), ("done".into(), Some(Type::Text))].into());
    let nested = |ty| Type::Tuple(vec![Type::List(Box::new(record(optional(ty)))), Type::Bool]);
    assert!(edge_is_compatible(&Type::Text, &Type::Text));
    assert!(edge_is_compatible(
        &nested(narrow.clone()),
        &nested(wide.clone())
    ));
    assert!(!edge_is_compatible(&nested(wide), &nested(narrow.clone())));
    assert!(!edge_is_compatible(
        &narrow,
        &Type::Sum([("waiting".into(), Some(Type::Text))].into())
    ));
    assert!(!edge_is_compatible(&Type::Duration, &Type::Time));
    assert!(!edge_is_compatible(&Type::Text, &optional(Type::Text)));
    assert!(!edge_is_compatible(&optional(Type::Text), &Type::Text));
    assert!(!edge_is_compatible(
        &record(Type::Text),
        &Type::Record(Default::default())
    ));
    assert!(!edge_is_compatible(
        &Type::Tuple(vec![Type::Text]),
        &Type::Tuple(vec![])
    ));
}

#[test]
fn timestamps_require_explicit_offsets_and_valid_dates() {
    for timestamp in [
        "2024-02-29T09:30:00Z",
        "2024-02-29T09:30:00.123+05:30",
        "2024-02-29t09:30:00-03:30",
        "2024-02-29T09:30:00z",
    ] {
        assert!(timestamp_is_valid(timestamp), "{timestamp}");
    }
    for timestamp in [
        "2024-02-29T09:30:00",
        "2024-02-29",
        "2023-02-29T09:30:00Z",
        "2024-02-29T25:30:00Z",
        "2024-02-29T09:30:00+05",
        "2024-02-29T09:30:00+0530",
        "2024-02-29T09:30:00+24:00",
        "2024-02-29T09:30:00+05:60",
        "2024-02-29 09:30:00Z",
        "2024-02-29T09:30:00Zjunk",
    ] {
        assert!(!timestamp_is_valid(timestamp), "{timestamp}");
    }
}

#[test]
fn registration_and_entity_presence_are_distinct_checks() {
    let catalog = ComponentCatalog::starter();
    let mut requirement = ComponentRequirement {
        input: "recipient".into(),
        components: vec!["Contact".into(), "Provenance".into()],
    };
    let ports = [("recipient".into(), Type::EntityRef)].into();
    assert_eq!(catalog.validate_requirement(&ports, &requirement), Ok(()));
    assert_eq!(
        catalog.validate_requirement(&Default::default(), &requirement),
        Err(ComponentError::MissingInput("recipient".into()))
    );
    assert_eq!(
        catalog.validate_requirement(
            &[(
                "recipient".into(),
                Type::Optional(Box::new(Type::EntityRef))
            )]
            .into(),
            &requirement
        ),
        Err(ComponentError::InputNotEntityRef("recipient".into()))
    );
    let mut available = BTreeSet::from(["Contact".into(), "Telegram".into(), "Provenance".into()]);
    assert_eq!(catalog.check_requirement(&requirement, &available), Ok(()));
    available.remove("Contact");
    assert_eq!(
        catalog.check_requirement(&requirement, &available),
        Err(ComponentError::MissingComponent("Contact".into()))
    );
    requirement.components = vec!["Typo".into()];
    assert_eq!(
        catalog.validate_requirement(&ports, &requirement),
        Err(ComponentError::UnknownComponent("Typo".into()))
    );
}

#[test]
fn extensions_use_the_same_rules_as_starter_components() {
    let mut catalog = ComponentCatalog::starter();
    let description = ComponentDescription {
        name: "ExternalRef".into(),
        fields: [("code".into(), Type::Text)].into(),
    };
    assert_eq!(catalog.register(description.clone()), Ok(()));
    let mut conflicting = description;
    conflicting.fields.insert("code".into(), Type::Bool);
    assert_eq!(
        catalog.register(conflicting),
        Err(ComponentError::DuplicateComponent("ExternalRef".into()))
    );
    let requirement = ComponentRequirement {
        input: "subject".into(),
        components: vec!["ExternalRef".into()],
    };
    assert_eq!(
        catalog.validate_requirement(&[("subject".into(), Type::EntityRef)].into(), &requirement),
        Ok(())
    );
    assert_eq!(
        catalog.check_requirement(&requirement, &["ExternalRef".into()].into()),
        Ok(())
    );
    assert_eq!(
        catalog.attribute_type("ExternalRef", "code"),
        Ok(Type::Optional(Box::new(Type::Text)))
    );
}

#[test]
fn a_declared_attribute_read_is_optional_but_invalid_data_is_not_absence() {
    let catalog = ComponentCatalog::starter();
    let email = Value::Text("sample@example.test".into());
    let mut data = Components::from([("Contact".into(), [("email".into(), email.clone())].into())]);
    let schema = catalog.attribute_type("Contact", "email").unwrap();
    let present = catalog.read_attribute(&data, "Contact", "email").unwrap();
    assert_eq!(present, Value::Optional(Some(Box::new(email))));
    assert!(value_matches_type(&present, &schema));
    assert!(!edge_is_compatible(&schema, &Type::Text));
    data.get_mut("Contact")
        .unwrap()
        .insert("email".into(), Value::Bool(true));
    assert!(matches!(
        catalog.read_attribute(&data, "Contact", "email"),
        Err(ComponentError::InvalidAttribute { .. })
    ));
    data.get_mut("Contact").unwrap().remove("email");
    assert_eq!(
        catalog.read_attribute(&data, "Contact", "email"),
        Ok(Value::Optional(None))
    );
    data.remove("Contact");
    assert_eq!(
        catalog.read_attribute(&data, "Contact", "email"),
        Ok(Value::Optional(None))
    );
    assert!(matches!(
        catalog.read_attribute(&data, "Contact", "typo"),
        Err(ComponentError::UnknownAttribute { .. })
    ));
}

#[test]
fn assignment_validates_embedded_time_and_owner_values() {
    let catalog = ComponentCatalog::starter();
    let mut fields = [
        (
            "owner".into(),
            Value::EntityRef(EntityId("demo-owner".into())),
        ),
        (
            "due".into(),
            Value::Time("2026-11-27T15:30:00+03:00".into()),
        ),
    ]
    .into();
    assert_eq!(catalog.validate_component("Assignment", &fields), Ok(()));
    fields.insert("due".into(), Value::Time("2026-11-27T15:30:00".into()));
    assert_eq!(
        catalog.validate_component("Assignment", &fields),
        Err(ComponentError::InvalidComponent("Assignment".into()))
    );
}
