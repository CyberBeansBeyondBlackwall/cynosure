use cynosure_base_types::{
    ComponentCatalog, ComponentError, edge_is_compatible, timestamp_is_valid,
};
use cynosure_contract::{
    slot::Slot,
    types::{ComponentDescription, EntityId, Type, Value},
};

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
    assert_eq!(
        catalog.slot_schema(&"ExternalRef".into()),
        Ok(Type::Record([("code".into(), Type::Text)].into()))
    );
}

#[test]
fn assignment_validates_embedded_time_and_owner_values() {
    let catalog = ComponentCatalog::starter();
    let mut fields: cynosure_contract::types::Bindings = [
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
    let check = |fields| {
        catalog.validate_slot(&Slot {
            type_id: "Assignment".into(),
            value: Value::Record(fields),
        })
    };
    assert_eq!(check(fields.clone()), Ok(()));
    fields.insert("due".into(), Value::Time("2026-11-27T15:30:00".into()));
    assert_eq!(
        check(fields),
        Err(cynosure_base_types::SlotError::InvalidValue(
            "Assignment".into()
        ))
    );
}
