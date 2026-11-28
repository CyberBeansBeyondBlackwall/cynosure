use cynosure_app::{
    DemoClock, MockUser, Result, UserHost, UserStorage, api::Inbox,
    calendar_reschedule::start_imported_mail, mail, router,
};
use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    slot::{Slot, SlotChange},
    think::{Think, ThinkRequest},
    types::Value,
};
use cynosure_flow_executor::Status;
use reqwest::{Client, StatusCode};
use rusqlite::Connection;
use serde_json::json;
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

const ORIGINAL: &str = "2030-05-06T00:00:00+03:00";
const PROPOSED: &str = "2030-05-08T11:00:00+03:00";

struct Interpretation;
impl Think for Interpretation {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            assert_eq!(request.inputs.len(), 3);
            let Value::Text(subject) = &request.inputs["subject"] else {
                panic!("subject")
            };
            Ok(Value::Record(
                [
                    ("topic".into(), Value::Text(subject.clone())),
                    ("original_day".into(), Value::Time(ORIGINAL.into())),
                    ("new_start".into(), Value::Time(PROPOSED.into())),
                ]
                .into(),
            ))
        })
    }
}

async fn seed(
    storage: &UserStorage,
    events: &[(&str, &str, &str, &str)],
    messages: &[(&str, &str)],
) -> Result<()> {
    let memory = storage.open_memory()?;
    for &(id, title, start, end) in events {
        let entity = memory.reserve_entity("calendar-test", id)?;
        let source = format!("demo:calendar.ics:{id}");
        memory.put_source(&source, "Synthetic test event")?;
        memory.apply_trusted_slot(
            &source,
            SlotChange::Set {
                entity,
                name: "meeting".try_into()?,
                slot: Slot {
                    type_id: "Meeting".into(),
                    value: Value::Record(
                        [
                            ("summary".into(), Value::Text(title.into())),
                            ("start".into(), Value::Time(start.into())),
                            ("end".into(), Value::Time(end.into())),
                        ]
                        .into(),
                    ),
                },
            },
        )?;
    }
    let endpoint = mail::register(&mut storage.open_channels()?)?;
    for &(id, topic) in messages {
        let mut fields: cynosure_contract::types::Bindings = [
            ("id", id),
            ("source", "demo:inbox.csv:fixture"),
            ("subject", topic),
            ("body", "Please move the meeting."),
            ("from_email", "sender@example.test"),
            ("from_name", "Sender"),
            ("sender_role", "colleague"),
            ("to", "boss@example.test"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), Value::Text(value.into())))
        .collect();
        fields.insert("received".into(), Value::Time(ORIGINAL.into()));
        endpoint
            .publish_event(mail::RECEIVED.into(), None, Value::Record(fields))
            .await?;
    }
    Ok(())
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    storage: UserStorage,
}
impl Fixture {
    fn new() -> Result<Self> {
        std::fs::create_dir_all("tmp")?;
        let dir = tempfile::tempdir_in("tmp")?;
        let path = dir.path().join("calendar.sqlite");
        let storage =
            UserStorage::new(&path, Arc::new(DemoClock::System))?.with_calendar_reschedule();
        Ok(Self {
            _dir: dir,
            path,
            storage,
        })
    }
    fn host(&self) -> Result<Arc<UserHost>> {
        UserHost::open(&self.storage, Arc::new(Interpretation), |_| Ok(()))
    }
    fn move_count(&self) -> Result<i64> {
        Ok(Connection::open(&self.path)?.query_row(
            "SELECT count(*) FROM calendar_local_move",
            [],
            |r| r.get(0),
        )?)
    }
}

struct Serving {
    url: String,
    web: JoinHandle<()>,
    drive: JoinHandle<()>,
}
impl Drop for Serving {
    fn drop(&mut self) {
        self.web.abort();
        self.drive.abort();
    }
}
impl Serving {
    async fn start(host: Arc<UserHost>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}/api", listener.local_addr()?);
        let app = router(
            MockUser::new("test".into(), host.clone()),
            Path::new("tmp").into(),
        );
        let web = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let drive = tokio::spawn(async move {
            host.drive().await;
        });
        Ok(Self { url, web, drive })
    }
    async fn inbox(&self, client: &Client, count: usize) -> Result<Inbox> {
        for _ in 0..150 {
            let inbox: Inbox = client
                .get(format!("{}/inbox", self.url))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if inbox.asks.len() == count {
                return Ok(inbox);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("expected asks not present".into())
    }
    async fn decide(&self, client: &Client, token: &str, action: &str) -> Result<StatusCode> {
        Ok(client
            .post(format!("{}/decisions", self.url))
            .json(&json!({
                "kind":"ask", "token":token, "decision":{"action":action}
            }))
            .send()
            .await?
            .status())
    }
}

async fn terminal(host: &UserHost, run: &RunId) -> Result<Status> {
    for _ in 0..150 {
        let status = host.status(run).await?;
        if matches!(status, Status::Completed { .. } | Status::Failed { .. }) {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("run did not reach its terminal state".into())
}

const CEDAR: (&str, &str, &str, &str) = (
    "zebra-uid",
    "Cedar—Planning",
    "2030-05-06T15:00:00+03:00",
    "2030-05-06T15:45:00+03:00",
);
const NEIGHBOR: (&str, &str, &str, &str) = (
    "neighbor",
    "Acorn Check-in",
    "2030-05-08T11:45:00+03:00",
    "2030-05-08T12:10:00+03:00",
);

#[tokio::test(flavor = "multi_thread")]
async fn matches_by_topic_and_day_and_only_approved_preview_moves() -> Result<()> {
    let fixture = Fixture::new()?;
    seed(
        &fixture.storage,
        &[
            CEDAR,
            NEIGHBOR,
            (
                "other-date",
                CEDAR.1,
                "2030-05-10T15:00:00+03:00",
                "2030-05-10T16:00:00+03:00",
            ),
        ],
        &[
            ("arbitrary-mail-a", "CEDAR PLANNING"),
            ("arbitrary-mail-b", "cedar-planning"),
            ("arbitrary-mail-c", "cedar planning"),
        ],
    )
    .await?;
    let host = fixture.host()?;
    let first = start_imported_mail(&host, "arbitrary-mail-a").await?;
    let serving = Serving::start(host.clone()).await?;
    let http = Client::new();
    serving.inbox(&http, 1).await?;
    let stale = start_imported_mail(&host, "arbitrary-mail-b").await?;
    serving.inbox(&http, 2).await?;
    let rejected = start_imported_mail(&host, "arbitrary-mail-c").await?;
    let inbox = serving.inbox(&http, 3).await?;
    for card in &inbox.asks {
        let preview = card.calendar.as_ref().unwrap();
        assert_eq!(preview.days.len(), 2);
        assert_eq!(preview.days[0].before[0].title, CEDAR.1);
        assert!(preview.days[0].after.is_empty());
        assert_eq!(preview.days[1].before[0].title, NEIGHBOR.1);
        assert_eq!(preview.days[1].after[0].start, PROPOSED);
        assert_eq!(preview.days[1].after[0].end, NEIGHBOR.2);
        assert!(preview.days[1].after[0].changed);
        assert_eq!(card.draft.recipient, "sender@example.test");
    }
    assert_eq!(fixture.move_count()?, 0);
    let [a, b, c] = inbox.asks.as_slice() else {
        unreachable!()
    };
    assert_eq!(
        serving.decide(&http, &c.token, "reject").await?,
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        terminal(&host, &rejected).await?,
        Status::Completed { .. }
    ));
    assert_eq!(fixture.move_count()?, 0);
    assert_eq!(
        serving.decide(&http, &a.token, "approve").await?,
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        terminal(&host, &first).await?,
        Status::Completed { .. }
    ));
    assert_eq!(
        serving.decide(&http, &a.token, "approve").await?,
        StatusCode::CONFLICT
    );
    assert_eq!(
        serving.decide(&http, &b.token, "approve").await?,
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        terminal(&host, &stale).await?,
        Status::Failed { .. }
    ));
    assert_eq!(fixture.move_count()?, 1);
    let recorded: (String, String) = Connection::open(&fixture.path)?.query_row(
        "SELECT source, simulated_to FROM calendar_local_move",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(
        recorded,
        (
            "demo:calendar.ics:zebra-uid".into(),
            "sender@example.test".into()
        )
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn ambiguity_and_busy_slot_stop_before_asking() -> Result<()> {
    let blocked = (
        "blocked",
        "Occupied",
        "2030-05-08T11:44:00+03:00",
        "2030-05-08T12:00:00+03:00",
    );
    let duplicate = ("duplicate", CEDAR.1, CEDAR.2, CEDAR.3);
    for (event, reason) in [(blocked, "not free"), (duplicate, "No unique meeting")] {
        let fixture = Fixture::new()?;
        seed(
            &fixture.storage,
            &[CEDAR, event],
            &[("unrelated-id", "Cedar Planning")],
        )
        .await?;
        let host = fixture.host()?;
        let run = start_imported_mail(&host, "unrelated-id").await?;
        let serving = Serving::start(host.clone()).await?;
        assert!(
            matches!(terminal(&host, &run).await?, Status::Failed { message } if message.contains(reason))
        );
        serving.inbox(&Client::new(), 0).await?;
        assert_eq!(fixture.move_count()?, 0);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_approve_value_without_browser_reply_cannot_move() -> Result<()> {
    use cynosure_contract::{
        flow::{Flow, Node, Trigger},
        plugin::NodeKey,
        types::EntityId,
    };
    use cynosure_flow_executor::Start;
    let fixture = Fixture::new()?;
    seed(&fixture.storage, &[CEDAR], &[]).await?;
    let host = fixture.host()?;
    let _serving = Serving::start(host.clone()).await?;
    let run = RunId("unauthorized-local-test".into());
    let plan = Value::Record(
        [
            (
                "entity".into(),
                Value::EntityRef(EntityId("fixture".into())),
            ),
            ("old_start".into(), Value::Time(CEDAR.2.into())),
            ("new_start".into(), Value::Time(PROPOSED.into())),
            ("days".into(), Value::List(vec![])),
        ]
        .into(),
    );
    let node = Node::Plugin {
        node: NodeKey {
            plugin: "calendar".into(),
            name: "move".into(),
        },
        add_approval: false,
        overrides: vec![],
    };
    host.start(
        run.clone(),
        Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "move".into(),
            nodes: [("move".into(), node)].into(),
            control_edges: Default::default(),
            data_edges: vec![],
            titles: Default::default(),
        },
        Start::Manual(
            [
                ("plan".into(), plan),
                (
                    "draft".into(),
                    cynosure_app::web_ask::draft_value(cynosure_app::api::MessageDraft {
                        recipient: "sender@example.test".into(),
                        text: "Synthetic".into(),
                    }),
                ),
                (
                    "decision".into(),
                    Value::Sum {
                        variant: "approve".into(),
                        payload: None,
                    },
                ),
            ]
            .into(),
        ),
    )
    .await?;
    assert!(
        matches!(terminal(&host, &run).await?, Status::Failed { message } if message.contains("No matching browser approval"))
    );
    assert_eq!(fixture.move_count()?, 0);
    Ok(())
}
