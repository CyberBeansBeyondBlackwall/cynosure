mod support;

use std::{collections::BTreeMap, sync::Arc};

use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    flow::{Flow, Node, Trigger},
    memory::MemoryWriteSpec,
    plugin::{NodeRegistration, PluginRegistration},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, Type, Value},
};
use cynosure_flow_executor::{Error, Executor, Semantics, Start, Status};
use cynosure_plugin_channels::SqliteJournal;
use futures_executor::block_on;
use support::{contact, contact_schema, fixture, id, set};

struct NoThink;
impl Think for NoThink {
    fn think(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
        panic!("memory write must not invoke Think")
    }
}

struct TestSemantics;
impl Semantics for TestSemantics {
    fn validate_flow(
        &self,
        _: &Flow,
        _: &BTreeMap<String, PluginRegistration>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn validate_value(&self, schema: &Type, value: &Value) -> Result<(), String> {
        cynosure_base_types::value_matches_type(value, schema)
            .then_some(())
            .ok_or("type mismatch".into())
    }
    fn validate_components(&self, _: &NodeRegistration, _: &Bindings) -> Result<(), String> {
        panic!("unexpected plugin")
    }
    fn timer_deadline(&self, _: i64, _: &DurationValue) -> Result<i64, String> {
        panic!("unexpected timer")
    }
    fn freeze_for_approval(&self, _: &NodeRegistration, _: &Bindings) -> Result<Bindings, String> {
        panic!("unexpected approval")
    }
}

#[test]
fn executor_retries_same_persisted_activation_after_checkpoint_failure() {
    let (_tmp, path, store) = fixture();
    let run = RunId("synthetic-run".into());
    let make_executor = || {
        Executor::wire(
            Arc::new(SqliteJournal::open(&path).unwrap()),
            Arc::new(NoThink),
            Arc::new(TestSemantics),
            [],
        )
        .unwrap()
        .0
    };
    let flow = Flow {
        trigger: Trigger::Manual,
        entry: "write".into(),
        nodes: [(
            "write".into(),
            Node::MemoryWrite {
                spec: MemoryWriteSpec::Set {
                    component: "Contact".into(),
                    fields: contact_schema(),
                },
            },
        )]
        .into(),
        control_edges: BTreeMap::new(),
        data_edges: vec![],
    };
    let unwired = make_executor();
    assert!(unwired.validate_flow(flow.clone()).is_err());
    let wired = unwired.with_memory_writer(Arc::new(store.flow_writer().unwrap()));
    let inputs = [
        ("entity".into(), Value::EntityRef(id("p"))),
        ("source".into(), Value::Text("mail-1".into())),
        (
            "fields".into(),
            Value::Record(contact("from-flow@example.invalid")),
        ),
    ]
    .into();
    assert!(matches!(
        block_on(wired.start(run.clone(), flow, Start::Manual(inputs))).unwrap(),
        Status::Ready { .. }
    ));
    let db = rusqlite::Connection::open(path.clone()).unwrap();
    db.execute_batch("CREATE TRIGGER fail_checkpoint BEFORE UPDATE ON checkpoints BEGIN SELECT RAISE(ABORT, 'checkpoint failed'); END;").unwrap();
    assert!(matches!(
        block_on(wired.poll(&run, 100)),
        Err(Error::Journal(_))
    ));
    drop(wired);
    let reader = store.reader();
    let history = reader.history(&id("p"), 0, 10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].invocation.as_ref().unwrap().run, run);
    assert_eq!(
        reader.entity(&id("p")).unwrap().unwrap().components["Contact"].data,
        contact("from-flow@example.invalid")
    );
    db.execute_batch("DROP TRIGGER fail_checkpoint").unwrap();
    // An intervening trusted update must not be overwritten by replay.
    set(
        &store,
        "mail-1",
        "p",
        "Contact",
        contact("later@example.invalid"),
    );
    let reopened = support::open(&path);
    let restored = make_executor().with_memory_writer(Arc::new(reopened.flow_writer().unwrap()));
    assert_eq!(
        block_on(restored.poll(&run, 200)).unwrap().status,
        Status::Completed {
            outputs: [("event".into(), Value::Number(history[0].id.into()))].into()
        }
    );
    assert_eq!(reader.history(&id("p"), 0, 10).unwrap().len(), 2);
    assert_eq!(
        reader.entity(&id("p")).unwrap().unwrap().components["Contact"].data,
        contact("later@example.invalid")
    );
}
