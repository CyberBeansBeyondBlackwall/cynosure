use cynosure_base_types::{ComponentCatalog, SlotError, SlotResolution};
use cynosure_contract::{
    slot::{Slot, SlotName, SlotReadSpec, SlotRequirement, SlotTypeId, SlotWriteSpec, Slots},
    types::{Bindings, ComponentDescription, EntityId, Ports, Type, Value},
};

fn contact(type_id: &str, email: &str) -> Slot {
    Slot {
        type_id: type_id.into(),
        value: Value::Record(Bindings::from([(
            "email".into(),
            Value::Text(email.into()),
        )])),
    }
}

#[test]
fn requirement_can_narrow_by_exact_name_but_never_by_another_type() {
    let mut catalog = ComponentCatalog::starter();
    catalog
        .register(ComponentDescription {
            name: "OtherContact".into(),
            fields: catalog.description("Contact").unwrap().fields.clone(),
        })
        .unwrap();
    let req = SlotRequirement {
        input: "recipient".into(),
        type_id: "Contact".into(),
    };
    assert!(
        catalog
            .validate_slot_requirement(&Ports::from([("recipient".into(), Type::EntityRef)]), &req)
            .is_ok()
    );
    assert_eq!(
        catalog.validate_slot_requirement(&Ports::from([("recipient".into(), Type::Text)]), &req),
        Err(SlotError::InputNotEntityRef("recipient".into()))
    );
    let corporate: SlotName = "corporate".try_into().unwrap();
    let personal: SlotName = "personal".try_into().unwrap();
    let mut slots = Slots::from([
        (
            personal.clone(),
            contact("Contact", "personal@example.test"),
        ),
        (
            corporate.clone(),
            contact("Contact", "corporate@example.test"),
        ),
        (
            "other".try_into().unwrap(),
            contact("OtherContact", "other@example.test"),
        ),
    ]);
    for slot in slots.values() {
        catalog.validate_slot(slot).unwrap();
    }
    assert_eq!(
        catalog.resolve_slot(&slots, &req.selector(None)).unwrap(),
        SlotResolution::Ambiguous(vec![corporate.clone(), personal.clone()])
    );
    assert_eq!(
        catalog
            .resolve_slot(&slots, &req.selector(Some(corporate.clone())))
            .unwrap(),
        SlotResolution::Unique {
            name: &corporate,
            slot: &slots[&corporate]
        }
    );
    for wrong in ["Corporate", "other", "absent"] {
        assert_eq!(
            catalog
                .resolve_slot(&slots, &req.selector(Some(wrong.try_into().unwrap())))
                .unwrap(),
            SlotResolution::Missing
        );
    }
    slots.remove(&corporate);
    assert_eq!(
        catalog.resolve_slot(&slots, &req.selector(None)).unwrap(),
        SlotResolution::Unique {
            name: &personal,
            slot: &slots[&personal]
        }
    );
    assert_eq!(
        catalog
            .resolve_slot(&Slots::new(), &req.selector(None))
            .unwrap(),
        SlotResolution::Missing
    );
}

#[test]
fn primitive_reads_check_the_declared_schema_and_report_ambiguity() {
    let catalog = ComponentCatalog::starter();
    let text = Slot {
        type_id: "Text".into(),
        value: Value::Text("content".into()),
    };
    let name: SlotName = "summary".try_into().unwrap();
    let transcript: SlotName = "transcript".try_into().unwrap();
    let slots = Slots::from([
        (name.clone(), text.clone()),
        (transcript.clone(), text.clone()),
    ]);
    let mut spec = SlotReadSpec {
        selector: SlotRequirement {
            input: "entity".into(),
            type_id: "Text".into(),
        }
        .selector(None),
        value_schema: Type::Text,
    };
    assert_eq!(
        catalog.read_slot(&slots, &spec),
        Err(SlotError::Ambiguous(vec![name.clone(), transcript]))
    );
    spec.selector.name = Some(name);
    assert_eq!(
        catalog.read_slot(&slots, &spec),
        Ok(Value::Optional(Some(Box::new(text.value))))
    );
    assert_eq!(
        catalog.read_slot(&Slots::new(), &spec),
        Ok(Value::Optional(None))
    );
    spec.value_schema = Type::Number;
    assert_eq!(
        catalog.read_slot(&Slots::new(), &spec),
        Err(SlotError::ReadSchemaMismatch("Text".into()))
    );
}

#[test]
fn writes_validate_types_against_the_catalog_and_current_name() {
    let mut catalog = ComponentCatalog::starter();
    assert!(
        catalog
            .register(ComponentDescription {
                name: "Text".into(),
                fields: Ports::new()
            })
            .is_err()
    );
    let reference = Slot {
        type_id: "EntityRef".into(),
        value: Value::EntityRef(EntityId("example-ref".into())),
    };
    let spec = SlotWriteSpec::Set {
        name: "owner".try_into().unwrap(),
        type_id: reference.type_id.clone(),
    };
    assert_eq!(
        catalog.slot_write_inputs(&spec).unwrap()["value"],
        Type::EntityRef
    );
    assert!(catalog.validate_slot_set(&reference, None).is_ok());
    assert!(
        catalog
            .validate_slot_set(&reference, Some(&reference.type_id))
            .is_ok()
    );
    let text = SlotTypeId::from("Text");
    assert!(matches!(
        catalog.validate_slot_set(&reference, Some(&text)),
        Err(SlotError::TypeMismatch { .. })
    ));
    assert!(matches!(
        catalog.validate_slot_remove(&text, Some(&reference.type_id)),
        Err(SlotError::TypeMismatch { .. })
    ));
    assert_eq!(
        catalog.validate_slot_remove(&text, None),
        Err(SlotError::MissingSlot)
    );
    assert!(
        catalog
            .validate_slot_remove(&reference.type_id, Some(&reference.type_id))
            .is_ok()
    );
    let invalid = Slot {
        type_id: reference.type_id.clone(),
        value: Value::Text("not a ref".into()),
    };
    assert_eq!(
        catalog.validate_slot(&invalid),
        Err(SlotError::InvalidValue(reference.type_id))
    );
    let unknown = Slot {
        type_id: "CustomString".into(),
        value: Value::Text("not registered".into()),
    };
    assert_eq!(
        catalog.validate_slot(&unknown),
        Err(SlotError::UnknownType(unknown.type_id))
    );
}
