use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{Direction, InvocationId, InvocationRef, NodeOutcome, Payload, RunId, StreamKey},
    journal::{CommitOutcome, CursorAdvance, CursorKey, Journal, OutboundCommand, Transition},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Bindings, Ports, Type, Value},
};
use cynosure_plugin_channels::{ChannelError, Channels, Inbound, SqliteJournal, Validator};
use futures_executor::block_on;
use serde_json::json;

fn database() -> (tempfile::TempDir, PathBuf) {
    let tmp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let dir = tempfile::tempdir_in(tmp).unwrap();
    let path = dir.path().join("journal.sqlite");
    (dir, path)
}

fn stream(plugin: &str, direction: Direction) -> StreamKey {
    StreamKey {
        plugin: plugin.into(),
        direction,
    }
}

fn event(label: &str) -> Payload {
    Payload::Event {
        event: "incoming".into(),
        run: None,
        value: Value::Text(label.into()),
    }
}

fn advance(key: &CursorKey, expected: u64, through: u64) -> CursorAdvance {
    CursorAdvance {
        key: key.clone(),
        expected,
        through,
    }
}

fn command(plugin: &str, run: &RunId, id: &str) -> OutboundCommand {
    OutboundCommand {
        invocation: InvocationRef {
            run: run.clone(),
            invocation: InvocationId(id.into()),
        },
        node: NodeKey {
            plugin: plugin.into(),
            name: "echo".into(),
        },
        inputs: [("text".into(), Value::Text(id.into()))].into(),
    }
}

#[test]
fn acknowledged_prefix_survives_reopen_without_skips_or_repeats() {
    block_on(async {
        let (_dir, path) = database();
        let inbox = stream("stub", Direction::Inbound);
        let other = stream("other", Direction::Inbound);
        let primary = CursorKey {
            reader: "core".into(),
            stream: inbox.clone(),
        };
        let observer = CursorKey {
            reader: "audit".into(),
            stream: inbox.clone(),
        };
        let independent_stream = CursorKey {
            reader: "core".into(),
            stream: other.clone(),
        };
        let db = SqliteJournal::open(&path).unwrap();
        let one = db.append(inbox.clone(), event("one")).await.unwrap();
        assert_eq!(
            db.append(other, event("separate stream"))
                .await
                .unwrap()
                .sequence,
            1
        );
        let two = db.append(inbox.clone(), event("two")).await.unwrap();
        let three = db.append(inbox.clone(), event("three")).await.unwrap();
        assert_eq!((one.sequence, two.sequence, three.sequence), (1, 2, 3));
        assert_eq!(
            db.read_after(inbox.clone(), 0, 2).await.unwrap(),
            [one.clone(), two.clone()]
        );
        assert_eq!(db.cursor(primary.clone()).await.unwrap(), 0);
        assert!(
            db.advance_cursor(advance(&primary, 0, two.sequence))
                .await
                .unwrap()
        );
        assert!(
            !db.advance_cursor(advance(&primary, 0, three.sequence))
                .await
                .unwrap()
        );
        assert_eq!(
            db.read_after(inbox.clone(), two.sequence, 2).await.unwrap(),
            std::slice::from_ref(&three)
        );
        drop(db); // The third entry was delivered but not acknowledged.

        let db = SqliteJournal::open(&path).unwrap();
        let saved = db.cursor(primary.clone()).await.unwrap();
        assert_eq!(saved, two.sequence);
        let four = db.append(inbox.clone(), event("four")).await.unwrap();
        assert_eq!(four.sequence, 4);
        assert_eq!(
            db.read_after(inbox.clone(), saved, 10).await.unwrap(),
            [three.clone(), four.clone()]
        );
        assert_eq!(db.cursor(observer.clone()).await.unwrap(), 0);
        assert_eq!(db.cursor(independent_stream).await.unwrap(), 0);
        let observer_cursor = db.cursor(observer).await.unwrap();
        assert_eq!(
            db.read_after(inbox.clone(), observer_cursor, 10)
                .await
                .unwrap(),
            [one, two, three, four]
        );
        assert!(db.read_after(inbox.clone(), 0, 0).await.unwrap().is_empty());
        assert!(db.read_after(inbox, u64::MAX, 1).await.unwrap().is_empty());
    });
}

#[test]
fn cursor_conflict_rolls_back_earlier_advance_and_leaves_old_checkpoint_and_outbox() {
    block_on(async {
        let (_dir, path) = database();
        let db = SqliteJournal::open(&path).unwrap();
        let peer = SqliteJournal::open(&path).unwrap();
        let inbox = stream("stub", Direction::Inbound);
        let outbox = stream("stub", Direction::Outbound);
        let run = RunId("run".into());
        let first = CursorKey {
            reader: "core".into(),
            stream: inbox.clone(),
        };
        let second = CursorKey {
            reader: "audit".into(),
            stream: inbox.clone(),
        };
        db.append(inbox.clone(), event("one")).await.unwrap();
        db.append(inbox, event("two")).await.unwrap();
        let old_state = json!({"phase": "waiting"});
        assert_eq!(
            db.commit(Transition {
                run: run.clone(),
                expected_revision: None,
                state: old_state.clone(),
                outbox: vec![command("stub", &run, "original")],
                cursors: vec![]
            })
            .await
            .unwrap(),
            CommitOutcome::Committed { revision: 1 }
        );
        assert!(peer.advance_cursor(advance(&second, 0, 1)).await.unwrap());
        let mut next = Transition {
            run: run.clone(),
            expected_revision: Some(1),
            state: json!({"phase": "next"}),
            outbox: vec![
                command("stub", &run, "next"),
                command("other", &run, "separate"),
                command("stub", &run, "last"),
            ],
            cursors: vec![advance(&first, 0, 2), advance(&second, 0, 2)],
        };
        assert_eq!(
            db.commit(next.clone()).await.unwrap(),
            CommitOutcome::Conflict
        );
        assert_eq!(peer.cursor(first.clone()).await.unwrap(), 0);
        assert_eq!(peer.cursor(second.clone()).await.unwrap(), 1);
        let checkpoint = peer.load_checkpoint(run.clone()).await.unwrap().unwrap();
        assert_eq!((checkpoint.revision, checkpoint.state), (1, old_state));
        let old_outbox = peer.read_after(outbox.clone(), 0, 10).await.unwrap();
        assert_eq!(old_outbox.len(), 1);
        assert!(
            matches!(&old_outbox[0].payload, Payload::Command { invocation, .. } if invocation.invocation.0 == "original")
        );
        assert!(
            peer.read_after(stream("other", Direction::Outbound), 0, 10)
                .await
                .unwrap()
                .is_empty()
        );

        next.cursors[1].expected = 1;
        assert_eq!(
            db.commit(next.clone()).await.unwrap(),
            CommitOutcome::Committed { revision: 2 }
        );
        next.cursors.clear();
        assert_eq!(
            peer.commit(next.clone()).await.unwrap(),
            CommitOutcome::Conflict
        );
        drop(db);
        drop(peer);
        let db = SqliteJournal::open(&path).unwrap();
        assert_eq!(
            db.checkpoint_runs().await.unwrap(),
            std::slice::from_ref(&run)
        );
        let checkpoint = db.load_checkpoint(run).await.unwrap().unwrap();
        assert_eq!((checkpoint.revision, checkpoint.state), (2, next.state));
        assert_eq!(db.cursor(first).await.unwrap(), 2);
        assert_eq!(db.cursor(second).await.unwrap(), 2);
        let messages = db.read_after(outbox, 1, 10).await.unwrap();
        let ids: Vec<_> = messages
            .iter()
            .map(|entry| match &entry.payload {
                Payload::Command { invocation, .. } => {
                    (entry.sequence, invocation.invocation.0.as_str())
                }
                payload => panic!("unexpected outbound payload: {payload:?}"),
            })
            .collect();
        assert_eq!(ids, [(2, "next"), (3, "last")]);
        let other = db
            .read_after(stream("other", Direction::Outbound), 0, 10)
            .await
            .unwrap();
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].sequence, 1);
    });
}

#[test]
fn rejects_invalid_writes_without_publishing_a_partial_transition() {
    block_on(async {
        let (_dir, path) = database();
        let db = SqliteJournal::open(path).unwrap();
        let run = RunId("run".into());
        let inbox = stream("stub", Direction::Inbound);
        let outbox = stream("stub", Direction::Outbound);
        let input = CursorKey {
            reader: "core".into(),
            stream: inbox.clone(),
        };
        let output = CursorKey {
            reader: "core".into(),
            stream: outbox.clone(),
        };
        assert!(
            db.append(outbox.clone(), event("wrong direction"))
                .await
                .is_err()
        );
        let outbound = command("stub", &run, "command");
        assert!(
            db.append(
                inbox.clone(),
                Payload::Command {
                    invocation: outbound.invocation.clone(),
                    node: outbound.node.name.clone(),
                    inputs: outbound.inputs.clone()
                }
            )
            .await
            .is_err()
        );
        db.append(inbox, event("one")).await.unwrap();
        assert!(db.advance_cursor(advance(&input, 0, 0)).await.is_err());
        assert!(db.advance_cursor(advance(&input, 0, 2)).await.is_err());

        let transition = Transition {
            run: run.clone(),
            expected_revision: None,
            state: json!("waiting"),
            outbox: vec![outbound],
            cursors: vec![advance(&input, 0, 1), advance(&output, 0, 1)],
        };
        // The cursor cannot acknowledge the command that this same commit would publish.
        assert!(db.commit(transition.clone()).await.is_err());
        let mut duplicate = transition.clone();
        duplicate.cursors[1] = duplicate.cursors[0].clone();
        assert!(db.commit(duplicate).await.is_err());
        let mut foreign = transition;
        foreign.cursors.pop();
        foreign.outbox[0].invocation.run = RunId("foreign".into());
        assert!(db.commit(foreign).await.is_err());
        assert_eq!(db.cursor(input).await.unwrap(), 0);
        assert_eq!(db.cursor(output).await.unwrap(), 0);
        assert!(db.load_checkpoint(run).await.unwrap().is_none());
        assert!(db.read_after(outbox, 0, 10).await.unwrap().is_empty());
    });
}

// Only recognizes the exact fixture schemas/values; production semantics
// must come from base-types, not from the channel crate.
struct FixtureValidator;
impl Validator for FixtureValidator {
    fn validate_value(&self, schema: &Type, value: &Value) -> Result<(), String> {
        if schema == &Type::Text && value == &Value::Text("sample event".into()) {
            Ok(())
        } else {
            Err("not the fixture event".into())
        }
    }

    fn validate_bindings(&self, ports: &Ports, bindings: &Bindings) -> Result<(), String> {
        let input_fixture = ports == &[("text".into(), Type::Text)].into()
            && bindings == &[("text".into(), Value::Text("echo this".into()))].into();
        let output_fixture = ports == &[("echo".into(), Type::Text)].into()
            && bindings == &[("echo".into(), Value::Text("echo this".into()))].into();
        if input_fixture || output_fixture {
            Ok(())
        } else {
            Err("not the fixture bindings".into())
        }
    }
}

fn registration(plugin: &str) -> PluginRegistration {
    PluginRegistration {
        plugin: plugin.into(),
        nodes: vec![NodeRegistration {
            key: NodeKey {
                plugin: plugin.into(),
                name: "echo".into(),
            },
            inputs: [("text".into(), Type::Text)].into(),
            outputs: [("echo".into(), Type::Text)].into(),
            component_requirements: vec![],
            approval: CapabilityApproval::NotRequired,
        }],
        events: [("incoming".into(), Type::Text)].into(),
    }
}

#[test]
fn registered_stub_reads_its_command_and_replies_on_its_inbound_stream() {
    block_on(async {
        let (_dir, path) = database();
        let db = Arc::new(SqliteJournal::open(path).unwrap());
        let mut channels = Channels::new(db.clone(), Arc::new(FixtureValidator));
        let stub_registration = registration("stub");
        let mut duplicate = stub_registration.clone();
        duplicate.nodes.push(duplicate.nodes[0].clone());
        assert!(matches!(
            channels.register(duplicate, "plugin"),
            Err(ChannelError::Registration(_))
        ));
        let mut foreign = stub_registration.clone();
        foreign.nodes[0].key.plugin = "other".into();
        assert!(matches!(
            channels.register(foreign, "plugin"),
            Err(ChannelError::Registration(_))
        ));
        let stub = channels
            .register(stub_registration.clone(), "plugin")
            .unwrap();
        assert!(matches!(
            channels.register(stub_registration.clone(), "duplicate"),
            Err(ChannelError::Registration(_))
        ));
        let other = channels.register(registration("other"), "plugin").unwrap();
        assert_eq!(
            channels.registrations().find(|p| p.plugin == "stub"),
            Some(&stub_registration)
        );
        let core = channels.core_reader("stub", "core").unwrap();
        let run = RunId("roundtrip".into());
        let mut initial = Transition {
            run: run.clone(),
            expected_revision: None,
            state: json!("waiting"),
            outbox: vec![command("stub", &run, "echo this")],
            cursors: vec![],
        };
        let mut invalid = initial.clone();
        invalid.outbox[0].inputs.clear();
        assert!(matches!(
            channels.commit(invalid).await,
            Err(ChannelError::InvalidValue(_))
        ));
        assert!(db.load_checkpoint(run.clone()).await.unwrap().is_none());
        assert!(stub.read_after(0, 10).await.unwrap().is_empty());
        assert!(matches!(
            stub.publish_event("missing".into(), None, Value::Bool(true))
                .await,
            Err(ChannelError::UnknownEvent(_))
        ));
        assert!(matches!(
            stub.publish_event("incoming".into(), None, Value::Bool(true))
                .await,
            Err(ChannelError::InvalidValue(_))
        ));
        let event_seq = stub
            .publish_event("incoming".into(), None, Value::Text("sample event".into()))
            .await
            .unwrap();
        initial.cursors.push(core.advance(0, event_seq));
        assert!(matches!(
            core.read_after(0, 1).await.unwrap()[0].message,
            Inbound::Event { .. }
        ));
        assert_eq!(
            channels.commit(initial.clone()).await.unwrap(),
            CommitOutcome::Committed { revision: 1 }
        );
        assert_eq!(core.cursor().await.unwrap(), event_seq);
        assert!(other.read_after(0, 10).await.unwrap().is_empty());
        let position = stub.cursor().await.unwrap();
        let mut commands = stub.read_after(position, 10).await.unwrap();
        assert_eq!(commands.len(), 1);
        let command = commands.pop().unwrap();
        assert_eq!(command.node(), "echo");
        assert_eq!(command.invocation(), &initial.outbox[0].invocation);
        let outcome = NodeOutcome::Succeeded {
            outputs: [("echo".into(), command.inputs()["text"].clone())].into(),
        };
        assert!(matches!(
            other.reply(&command, outcome.clone()).await,
            Err(ChannelError::ForeignCommand)
        ));
        assert!(matches!(
            stub.reply(
                &command,
                NodeOutcome::Succeeded {
                    outputs: Bindings::new()
                }
            )
            .await,
            Err(ChannelError::InvalidValue(_))
        ));
        let reply = stub.reply(&command, outcome.clone()).await.unwrap();
        assert!(
            stub.acknowledge(position, command.sequence())
                .await
                .unwrap()
        );
        let received = core.read_after(event_seq, 10).await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].sequence, reply);
        assert_eq!(
            received[0].message,
            Inbound::Result {
                invocation: command.invocation().clone(),
                outcome
            }
        );
        assert!(core.acknowledge(event_seq, reply).await.unwrap());
        assert_eq!(stub.cursor().await.unwrap(), command.sequence());
        assert_eq!(core.cursor().await.unwrap(), reply);
    });
}
