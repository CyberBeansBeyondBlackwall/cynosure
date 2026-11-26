use cynosure_contract::{
    slot::{
        Slot, SlotChange, SlotName, SlotReadSpec, SlotWrite, SlotWriteReceipt, SlotWriteSpec, Slots,
    },
    types::{Bindings, EntityId, Type, Value},
};
use serde_json::{from_value, json, to_value};

#[test]
fn slots_use_exact_names_and_existing_tagged_values() {
    let wire = json!({
        "summary": {"type_id": "Text", "value": {"kind": "text", "data": "short"}},
        " Summary ": {"type_id": "Contact", "value": {
            "kind": "record", "data": {"email": {"kind": "text", "data": "test@example.test"}}
        }}
    });
    let slots: Slots = from_value(wire.clone()).unwrap();
    assert_eq!(slots["summary"].value, Value::Text("short".into()));
    assert!(slots.contains_key(" Summary "));
    assert!(!slots.contains_key("Summary"));
    assert_eq!(to_value(&slots).unwrap(), wire);
    for blank in ["", " \t", "\u{2003}"] {
        assert!(SlotName::try_from(blank).is_err());
        assert!(from_value::<Slots>(json!({(blank): wire["summary"]})).is_err());
    }
}

#[test]
fn slot_write_binds_a_typed_value_without_a_flow_supplied_schema() {
    let spec_wire = json!({"operation": "set", "name": "summary", "type_id": "Text"});
    let spec: SlotWriteSpec = from_value(spec_wire.clone()).unwrap();
    assert_eq!(to_value(&spec).unwrap(), spec_wire);
    let entity = EntityId("fb5d9fe7-4580-48ca-81fb-7626c670eaca".into());
    let inputs = Bindings::from([
        ("entity".into(), Value::EntityRef(entity.clone())),
        ("source".into(), Value::Text("source-1".into())),
        ("value".into(), Value::Text("short".into())),
    ]);
    let write = spec.bind(inputs.clone()).unwrap();
    assert_eq!(
        write,
        SlotWrite {
            source: "source-1".into(),
            change: SlotChange::Set {
                entity,
                name: "summary".try_into().unwrap(),
                slot: Slot {
                    type_id: "Text".into(),
                    value: Value::Text("short".into()),
                }
            },
        }
    );
    let wire = to_value(&write).unwrap();
    assert_eq!(from_value::<SlotWrite>(wire).unwrap(), write);
    let mut extra_inputs = inputs;
    extra_inputs.insert("schema".into(), Value::Text("anything".into()));
    assert!(spec.bind(extra_inputs).is_none());
    assert!(from_value::<SlotWriteSpec>(json!({"operation": "set", "name": "summary", "type_id": "Text", "schema": {"kind": "text"}})).is_err());
}

#[test]
fn create_does_not_take_an_entity_id_but_its_receipt_returns_one() {
    let spec = SlotWriteSpec::Create {};
    assert!(
        from_value::<SlotWriteSpec>(json!({"operation": "create", "entity": "extra"})).is_err()
    );
    let mut inputs = Bindings::from([("source".into(), Value::Text("source-1".into()))]);
    assert_eq!(
        spec.bind(inputs.clone()).unwrap().change,
        SlotChange::Create {}
    );
    let entity = EntityId("fb5d9fe7-4580-48ca-81fb-7626c670eaca".into());
    inputs.insert("entity".into(), Value::EntityRef(entity.clone()));
    assert!(spec.bind(inputs).is_none());
    assert!(from_value::<SlotChange>(json!({"operation": "create", "entity": entity})).is_err());
    let receipt = SlotWriteReceipt::Created {
        entity: entity.clone(),
        event: 21,
    };
    let wire = to_value(&receipt).unwrap();
    assert_eq!(from_value::<SlotWriteReceipt>(wire).unwrap(), receipt);
    assert_eq!(spec.outputs()["entity"], Type::EntityRef);
    assert_eq!(
        receipt.into_bindings(),
        Bindings::from([
            ("entity".into(), Value::EntityRef(entity)),
            ("event".into(), Value::Number(21.into())),
        ])
    );
}

#[test]
fn read_wire_schema_declares_an_optional_value() {
    let wire = json!({"selector": {"type_id": "Text"}, "value_schema": {"kind": "text"}});
    let spec: SlotReadSpec = from_value(wire.clone()).unwrap();
    assert!(spec.selector.name.is_none());
    assert_eq!(spec.inputs()["entity"], Type::EntityRef);
    assert_eq!(
        spec.outputs()["value"],
        Type::Optional(Box::new(Type::Text))
    );
    assert_eq!(to_value(&spec).unwrap(), wire);
}
