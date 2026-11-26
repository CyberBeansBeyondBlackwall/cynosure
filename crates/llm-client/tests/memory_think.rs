#[path = "../examples/support/mod.rs"]
mod support;

use cynosure_contract::types::EntityId;
use cynosure_contract::{
    think::{Think, ThinkRequest},
    types::{Type, Value},
};
use cynosure_llm_client::{
    Attribute, MemoryThink, MemoryTool, ModelStep, Step, StepFuture, ThinkError, ToolCall,
    ToolMode, ToolTurn,
};
use cynosure_memory_store::EventKind;
use rusqlite::Connection;
use serde_json::json;
use std::{path::Path, sync::Arc};
use support::{SOURCE, approve_choice, fixture, id, request, set, text};

struct Fake<F>(F);
impl<F> ModelStep for Fake<F>
where
    F: Fn(&ThinkRequest, &[ToolTurn], ToolMode) -> Step + Send + Sync,
{
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move { Ok((self.0)(request, history, mode)) })
    }
}

fn fake(
    f: impl Fn(&ThinkRequest, &[ToolTurn], ToolMode) -> Step + Send + Sync + 'static,
) -> Arc<dyn ModelStep> {
    Arc::new(Fake(f))
}

fn call(id: &str, tool: MemoryTool) -> ToolCall {
    ToolCall {
        id: id.into(),
        tool,
    }
}

fn find(sender: Value) -> MemoryTool {
    MemoryTool::FindEntities {
        components: vec!["Contact".into()],
        attributes: vec![Attribute {
            component: "Contact".into(),
            field: "email".into(),
            value: sender,
        }],
        tag_ids: vec![],
        after: None,
        limit: 1,
    }
}

#[tokio::test]
async fn finds_sender_checks_context_and_audits_success_and_failure_in_user_file() {
    let (_tmp, path, store) = fixture(false);
    let model = fake(|req, history, mode| match history {
        [] => {
            assert_eq!(mode, ToolMode::Allow);
            Step::Calls(vec![call("find", find(req.inputs["sender"].clone()))])
        }
        [found] => {
            assert_eq!(found[0].output, json!({"ok":true,"result":["ivan"]}));
            let who = id(found[0].output["result"][0].as_str().unwrap());
            Step::Calls(vec![
                call("entity", MemoryTool::ReadEntity { id: who.clone() }),
                call("links", MemoryTool::Links { id: who, limit: 3 }),
                call(
                    "backlinks",
                    MemoryTool::Backlinks {
                        id: id("platform"),
                        limit: 3,
                    },
                ),
                call(
                    "fts",
                    MemoryTool::SearchText {
                        text: "backend developer".into(),
                        limit: 2,
                    },
                ),
                call(
                    "source",
                    MemoryTool::ReadSource {
                        id: "roster".into(),
                    },
                ),
                call("bad-attr", find(Value::Bool(true))),
            ])
        }
        [_, evidence] => {
            assert_eq!(mode, ToolMode::FinalOnly);
            let entity = &evidence[0].output["result"];
            let role = entity["components"]["Profile"]["data"]["role"]["data"]
                .as_str()
                .unwrap();
            let email = &entity["components"]["Contact"]["data"]["email"]["data"];
            assert_eq!(
                email,
                serde_json::to_value(&req.inputs["sender"]).unwrap()["data"]
                    .as_str()
                    .unwrap()
            );
            assert_eq!(entity["components"]["Profile"]["source"], "roster");
            assert_eq!(entity["components"]["Profile"]["event"], 2);
            assert!(entity["components"]["Profile"]["at"].is_string());
            let link =
                json!([{"from":"ivan","target":"platform","component":"Profile","field":"team"}]);
            assert_eq!(evidence[1].output["result"], link);
            assert_eq!(evidence[2].output["result"], link);
            assert_eq!(
                evidence[3].output["result"],
                json!([{"kind":"source","id":"roster"},{"kind":"component","entity":"ivan","component":"Profile","source":"roster"}])
            );
            assert_eq!(evidence[4].output["result"], SOURCE);
            assert_eq!(
                evidence[5].output,
                json!({"ok":false,"error":"memory read failed"})
            );
            let matched = role == "backend developer"
                && matches!(&req.inputs["body"], Value::Text(body) if body.contains("backend"));
            Step::Final(Value::Record(
                [
                    (
                        "status".into(),
                        text(if matched { "match" } else { "unclear" }),
                    ),
                    (
                        "entity".into(),
                        Value::Optional(
                            matched.then(|| Box::new(text(entity["id"].as_str().unwrap()))),
                        ),
                    ),
                    (
                        "reasons".into(),
                        Value::List(vec![
                            text("Exact sender address"),
                            text(&format!(
                                "Stored role: {role}; email concerns a backend outage"
                            )),
                        ]),
                    ),
                ]
                .into(),
            ))
        }
        _ => panic!("extra step"),
    });
    let thinker = MemoryThink::open(model, store.reader(), 3).unwrap();
    let Value::Record(answer) = thinker.think(request()).await.unwrap() else {
        panic!("wrong shape")
    };
    assert_eq!(answer["status"], text("match"));
    assert_eq!(
        answer["entity"],
        Value::Optional(Some(Box::new(text("ivan"))))
    );
    assert_eq!(
        answer["reasons"],
        Value::List(vec![
            text("Exact sender address"),
            text("Stored role: backend developer; email concerns a backend outage")
        ])
    );
    drop(thinker);
    drop(store);
    assert_eq!(
        audit(&path),
        vec![
            (1, 1, "find_entities".into(), "ok".into()),
            (2, 1, "read_entity".into(), "ok".into()),
            (2, 2, "links".into(), "ok".into()),
            (2, 3, "backlinks".into(), "ok".into()),
            (2, 4, "search_text".into(), "ok".into()),
            (2, 5, "read_source".into(), "ok".into()),
            (2, 6, "find_entities".into(), "error".into()),
        ]
    );
    let db = Connection::open(&path).unwrap();
    let correlation: (String, String, u32, u32) = db.query_row("SELECT run_id, invocation_id, count(DISTINCT attempt_id), count(finished_at) FROM llm_tool_audit", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
    assert_eq!(
        correlation,
        ("synthetic-run".into(), "synthetic-invocation".into(), 1, 7)
    );
    let columns: String = db
        .query_row(
            "SELECT group_concat(name, ',') FROM pragma_table_info('llm_tool_audit')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        columns,
        "seq,run_id,invocation_id,attempt_id,step,call,tool,outcome,started_at,finished_at"
    );
}

fn audit(path: &Path) -> Vec<(u32, u32, String, String)> {
    Connection::open(path)
        .unwrap()
        .prepare("SELECT step, call, tool, outcome FROM llm_tool_audit ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[tokio::test]
async fn tag_filter_observes_approval_merges_and_pagination() {
    let (_tmp, path, store) = fixture(true);
    let reader = store.reader();
    let proposals = store.proposal_writer().unwrap();
    let curator = store.curator().unwrap();
    let backend = id("tag-backend");
    let on_call = id("tag-on-call");
    let synonym = id("tag-server");
    for (tag, label) in [
        (&backend, "Backend"),
        (&on_call, "On call"),
        (&synonym, "Server"),
    ] {
        proposals.propose_tag("roster", tag, label).unwrap();
    }
    store
        .put_source("user-decision", "Synthetic user decision.")
        .unwrap();
    curator
        .decide("user-decision", &approve_choice(&store, &backend))
        .unwrap();

    let profile = reader.entity(&id("ivan")).unwrap().unwrap().components["Profile"]
        .data
        .clone();
    // More than one internal page of component/attribute and backend matches,
    // none of which has the required second tag.
    for i in 0..70 {
        let entity = format!("a{i:02}");
        set(
            &store,
            &entity,
            "Contact",
            [("email".into(), text(support::SENDER))].into(),
        );
        set(&store, &entity, "Profile", profile.clone());
        proposals
            .associate("roster", &id(&entity), &backend)
            .unwrap();
    }
    for (entity, email, has_profile) in [
        ("a-contact-only", support::SENDER, false),
        ("a-other-email", "other@example.invalid", true),
        ("zoe", support::SENDER, true),
    ] {
        set(
            &store,
            entity,
            "Contact",
            [("email".into(), text(email))].into(),
        );
        if has_profile {
            set(&store, entity, "Profile", profile.clone());
        }
        for tag in [&backend, &on_call] {
            proposals.associate("roster", &id(entity), tag).unwrap();
        }
    }
    // Ivan's marks are addressed to an alias of the eventual result ID.
    set(
        &store,
        "ivan-alias",
        "Contact",
        [("email".into(), text(support::SENDER))].into(),
    );
    for tag in [&synonym, &on_call] {
        proposals
            .associate("roster", &id("ivan-alias"), tag)
            .unwrap();
    }
    store
        .apply_trusted(
            "roster",
            EventKind::Merge {
                from: id("ivan-alias"),
                into: id("ivan"),
            },
        )
        .unwrap();

    let search = |tag: EntityId, after: Option<EntityId>| {
        let model = fake(move |req, history, _| {
            if history.is_empty() {
                Step::Calls(vec![call(
                    "query",
                    MemoryTool::FindEntities {
                        components: vec!["Profile".into()],
                        attributes: vec![Attribute {
                            component: "Contact".into(),
                            field: "email".into(),
                            value: req.inputs["sender"].clone(),
                        }],
                        tag_ids: vec![tag.clone(), id("tag-on-call")],
                        after: after.clone(),
                        limit: 1,
                    },
                )])
            } else {
                let output = &history[0][0].output;
                assert_eq!(output["ok"], true);
                Step::Final(Value::List(
                    output["result"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|value| text(value.as_str().unwrap()))
                        .collect(),
                ))
            }
        });
        let thinker = MemoryThink::open(model, reader.clone(), 2).unwrap();
        let mut req = request();
        req.spec.response = Type::List(Box::new(Type::Text));
        async move { thinker.think(req).await.unwrap() }
    };
    let empty = Value::List(vec![]);
    assert_eq!(search(backend.clone(), None).await, empty); // on-call is phantom
    curator
        .decide("user-decision", &approve_choice(&store, &on_call))
        .unwrap();
    assert_eq!(
        search(backend.clone(), None).await,
        Value::List(vec![text("zoe")])
    );

    let merge_choice = reader
        .synonym_choice(&approve_choice(&store, &synonym), &backend)
        .unwrap();
    let merge = curator.decide("user-decision", &merge_choice).unwrap();
    assert_eq!(
        search(synonym.clone(), None).await,
        Value::List(vec![text("ivan")])
    );
    assert_eq!(
        search(synonym.clone(), Some(id("ivan"))).await,
        Value::List(vec![text("zoe")])
    );
    assert_eq!(search(synonym.clone(), Some(id("zoe"))).await, empty);
    curator.undo_tag_merge("user-decision", merge).unwrap();
    assert_eq!(search(synonym, None).await, empty);
    assert_eq!(search(backend, None).await, Value::List(vec![text("zoe")]));
    assert_eq!(
        audit(&path),
        vec![(1, 1, "find_entities".into(), "ok".into()); 7]
    );
}

#[tokio::test]
async fn filtering_by_tag_in_a_store_without_tag_schemas_returns_no_matches() {
    let (_tmp, path, store) = fixture(false);
    let model = fake(|req, history, _| {
        if history.is_empty() {
            let plain = find(req.inputs["sender"].clone());
            let mut tagged = plain.clone();
            let MemoryTool::FindEntities { tag_ids, .. } = &mut tagged else {
                unreachable!()
            };
            tag_ids.push(id("tag-backend"));
            Step::Calls(vec![call("plain", plain), call("tagged", tagged)])
        } else {
            assert_eq!(history[0][0].output, json!({"ok":true,"result":["ivan"]}));
            assert_eq!(history[0][1].output, json!({"ok":true,"result":[]}));
            Step::Final(Value::Bool(true))
        }
    });
    let thinker = MemoryThink::open(model, store.reader(), 2).unwrap();
    let mut req = request();
    req.spec.response = Type::Bool;
    assert_eq!(thinker.think(req).await.unwrap(), Value::Bool(true));
    assert_eq!(
        audit(&path),
        vec![
            (1, 1, "find_entities".into(), "ok".into()),
            (1, 2, "find_entities".into(), "ok".into()),
        ]
    );
}

#[tokio::test]
async fn stops_without_executing_final_turn_calls_and_revalidates_fake_output() {
    let (_tmp, path, store) = fixture(false);
    let model = fake(|_, history, mode| {
        assert_eq!(
            mode,
            if history.is_empty() {
                ToolMode::Allow
            } else {
                ToolMode::FinalOnly
            }
        );
        Step::Calls(vec![call(
            "loop",
            MemoryTool::ReadSource {
                id: "roster".into(),
            },
        )])
    });
    let thinker = MemoryThink::open(model, store.reader(), 2).unwrap();
    for _ in 0..2 {
        let err = thinker.think(request()).await.unwrap_err();
        assert_eq!(
            err.downcast_ref::<ThinkError>(),
            Some(&ThinkError::StepLimit)
        );
    }
    assert_eq!(
        audit(&path),
        vec![(1, 1, "read_source".into(), "ok".into()); 2]
    );
    let attempts: u32 = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT count(DISTINCT attempt_id) FROM llm_tool_audit",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 2);
    let invalid = fake(|_, _, _| Step::Final(Value::Bool(true)));
    let err = MemoryThink::open(invalid, store.reader(), 1)
        .unwrap()
        .think(request())
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<ThinkError>(),
        Some(&ThinkError::SchemaMismatch)
    );
}

#[tokio::test]
async fn audit_insert_failure_aborts_tool_turn() {
    let (_tmp, path, store) = fixture(false);
    let model = fake(|_, history, _| {
        assert!(history.is_empty());
        Step::Calls(vec![call(
            "source",
            MemoryTool::ReadSource {
                id: "roster".into(),
            },
        )])
    });
    let think = MemoryThink::open(model, store.reader(), 2).unwrap();
    Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER fail_audit BEFORE INSERT ON llm_tool_audit BEGIN SELECT RAISE(ABORT, 'synthetic diagnostic'); END;").unwrap();
    let err = think.think(request()).await.unwrap_err();
    assert_eq!(err.downcast_ref::<ThinkError>(), Some(&ThinkError::Audit));
    assert!(audit(&path).is_empty());
}
