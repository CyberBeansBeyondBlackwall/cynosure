#[path = "../examples/support/mod.rs"]
mod support;

use cynosure_contract::{
    think::{Think, ThinkRequest},
    types::{Type, Value},
};
use cynosure_llm_client::{
    Attribute, MemoryThink, MemoryTool, ModelStep, Step, StepFuture, TagQuery, ThinkError,
    ToolCall, ToolMode, ToolTurn,
};
use rusqlite::Connection;
use serde_json::json;
use std::{collections::BTreeSet, path::Path, sync::Arc};
use support::{SOURCE, fixture, id, request, set, text};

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
    let (_tmp, path, store) = fixture();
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
    let thinker = MemoryThink::open(model, store.reader(), &path, None, 3).unwrap();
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
async fn tag_intersection_precedes_limit_even_past_first_memory_page() {
    let (_tmp, path, store) = fixture();
    for i in 0..70 {
        set(
            &store,
            &format!("a{i:02}"),
            "Contact",
            [("email".into(), text(support::SENDER))].into(),
        );
    }
    set(
        &store,
        "jake",
        "Contact",
        [("email".into(), text("other@example.invalid"))].into(),
    );
    let tags: Arc<TagQuery> = Arc::new(|tag| {
        Ok(match tag.0.as_str() {
            "tag-1" => BTreeSet::from([id("a00"), id("ivan"), id("jake")]),
            "tag-2" => BTreeSet::from([id("a99"), id("ivan"), id("jake")]),
            _ => panic!("unexpected tag ID"),
        })
    });
    let model = fake(|req, history, _| {
        if history.is_empty() {
            let mut tool = find(req.inputs["sender"].clone());
            let MemoryTool::FindEntities { tag_ids, .. } = &mut tool else {
                unreachable!()
            };
            *tag_ids = vec![id("tag-1"), id("tag-2")];
            Step::Calls(vec![call("query", tool)])
        } else {
            assert_eq!(history[0][0].output, json!({"ok":true,"result":["ivan"]}));
            Step::Final(Value::Bool(true))
        }
    });
    let mut req = request();
    req.spec.response = Type::Bool;
    assert_eq!(
        MemoryThink::open(model, store.reader(), &path, Some(tags), 2)
            .unwrap()
            .think(req)
            .await
            .unwrap(),
        Value::Bool(true)
    );
}

#[tokio::test]
async fn stops_without_executing_final_turn_calls_and_revalidates_fake_output() {
    let (_tmp, path, store) = fixture();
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
    let thinker = MemoryThink::open(model, store.reader(), &path, None, 2).unwrap();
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
    let err = MemoryThink::open(invalid, store.reader(), &path, None, 1)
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
async fn audit_insert_failure_prevents_read_execution() {
    let (_tmp, path, store) = fixture();
    let tags: Arc<TagQuery> = Arc::new(|_| panic!("read ran without a committed audit row"));
    let model = fake(|_, history, _| {
        assert!(history.is_empty());
        Step::Calls(vec![call(
            "tags",
            MemoryTool::FindEntities {
                components: vec![],
                attributes: vec![],
                tag_ids: vec![id("backend")],
                after: None,
                limit: 1,
            },
        )])
    });
    let think = MemoryThink::open(model, store.reader(), &path, Some(tags), 2).unwrap();
    Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER fail_audit BEFORE INSERT ON llm_tool_audit BEGIN SELECT RAISE(ABORT, 'synthetic diagnostic'); END;").unwrap();
    let err = think.think(request()).await.unwrap_err();
    assert_eq!(err.downcast_ref::<ThinkError>(), Some(&ThinkError::Audit));
    assert!(audit(&path).is_empty());
}
