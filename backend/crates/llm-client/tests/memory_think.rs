#[path = "../examples/support/mod.rs"]
mod support;

use cynosure_contract::{
    slot::{SlotChange, SlotSelector},
    think::{Think, ThinkRequest},
    types::{EntityId, Type, Value},
};
use cynosure_llm_client::{
    Attribute, FieldMatch, MemoryThink, MemoryTool, ModelStep, SlotMatch, Step, StepFuture,
    ThinkError, TimeMatch, ToolCall, ToolMode, ToolTurn,
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{SOURCE, approve_choice, fixture, request, reserve, set, set_contact, text};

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

fn selector(type_id: &str, name: Option<&str>) -> SlotSelector {
    SlotSelector {
        type_id: type_id.into(),
        name: name.map(|name| name.try_into().unwrap()),
    }
}

fn find(sender: Value) -> MemoryTool {
    MemoryTool::FindEntities {
        slots: vec![],
        field_filters: vec![FieldMatch {
            selector: selector("Contact", Some("corporate")),
            fields: vec![Attribute {
                field: "email".into(),
                value: sender,
            }],
        }],
        time_filters: vec![],
        tag_ids: vec![],
        after: None,
        limit: 1,
    }
}

#[tokio::test]
async fn finds_sender_checks_context_and_audits_success_and_failure_in_user_file() {
    let (_tmp, path, store, ivan, platform) = fixture(false);
    let expected = ivan.clone();
    let model = fake(move |req, history, mode| match history {
        [] => {
            assert_eq!(mode, ToolMode::Allow);
            Step::Calls(vec![call("find", find(req.inputs["sender"].clone()))])
        }
        [found] => {
            assert_eq!(found[0].output, json!({"ok":true,"result":[expected]}));
            let who = EntityId(found[0].output["result"][0].as_str().unwrap().into());
            Step::Calls(vec![
                call("entity", MemoryTool::ReadEntity { id: who.clone() }),
                call("links", MemoryTool::Links { id: who, limit: 3 }),
                call(
                    "backlinks",
                    MemoryTool::Backlinks {
                        id: platform.clone(),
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
            let role = entity["slots"]["profile"]["value"]["data"]["role"]["data"]
                .as_str()
                .unwrap();
            let email = &entity["slots"]["corporate"]["value"]["data"]["email"]["data"];
            assert_eq!(
                email,
                serde_json::to_value(&req.inputs["sender"]).unwrap()["data"]
                    .as_str()
                    .unwrap()
            );
            assert_eq!(entity["slots"]["profile"]["source"], "roster");
            assert_eq!(entity["slots"]["profile"]["type_id"], "Profile");
            assert_eq!(
                entity["slots"]["personal"]["value"],
                json!(support::contact("personal@example.invalid"))
            );
            let event = entity["slots"]["profile"]["event"].as_i64().unwrap();
            assert!(entity["slots"]["profile"]["at"].is_string());
            let link = json!([{"from":expected,"target":platform,"name":"profile","type_id":"Profile","field":"team"}]);
            assert_eq!(evidence[1].output["result"], link);
            assert_eq!(evidence[2].output["result"], link);
            assert_eq!(
                evidence[3].output["result"],
                json!([{"kind":"source","id":"roster"},{"kind":"slot","entity":expected,"name":"profile","type_id":"Profile","event":event,"source":"roster"}])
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
        Value::Optional(Some(Box::new(text(&ivan.0))))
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
    let (_tmp, path, store, ivan, _) = fixture(true);
    let reader = store.reader();
    let proposals = store.proposal_writer().unwrap();
    let curator = store.curator().unwrap();
    let backend = reserve(&store, "tag-backend");
    let on_call = reserve(&store, "tag-on-call");
    let synonym = reserve(&store, "tag-server");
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

    let profile = reader.slot_entity(&ivan).unwrap().unwrap().slots["profile"]
        .slot
        .value
        .clone();
    let mut candidates: Vec<_> = (0..71)
        .map(|i| reserve(&store, &format!("candidate-{i}")))
        .collect();
    candidates.sort();
    let zoe = candidates.pop().unwrap();
    // More than one internal page of slot and backend matches before Zoe.
    for entity in candidates {
        set_contact(&store, &entity, support::SENDER);
        set(&store, &entity, "profile", "Profile", profile.clone());
        proposals.associate("roster", &entity, &backend).unwrap();
    }
    for (entity, email, has_profile) in [
        (reserve(&store, "contact-only"), support::SENDER, false),
        (
            reserve(&store, "other-email"),
            "other@example.invalid",
            true,
        ),
        (zoe.clone(), support::SENDER, true),
    ] {
        set_contact(&store, &entity, email);
        if has_profile {
            set(&store, &entity, "profile", "Profile", profile.clone());
        }
        for tag in [&backend, &on_call] {
            proposals.associate("roster", &entity, tag).unwrap();
        }
    }
    let alias = reserve(&store, "ivan-alias");
    set_contact(&store, &alias, support::SENDER);
    for tag in [&synonym, &on_call] {
        proposals.associate("roster", &alias, tag).unwrap();
    }
    store
        .apply_trusted_slot(
            "roster",
            SlotChange::Merge {
                from: alias,
                into: ivan.clone(),
            },
        )
        .unwrap();

    let search = |tag: EntityId, after: Option<EntityId>| {
        let on_call = on_call.clone();
        let model = fake(move |req, history, _| {
            if history.is_empty() {
                let mut tool = find(req.inputs["sender"].clone());
                let MemoryTool::FindEntities {
                    slots,
                    tag_ids,
                    after: cursor,
                    ..
                } = &mut tool
                else {
                    unreachable!()
                };
                slots.push(SlotMatch {
                    selector: selector("Profile", None),
                    value: None,
                });
                tag_ids.extend([tag.clone(), on_call.clone()]);
                *cursor = after.clone();
                Step::Calls(vec![call("query", tool)])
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
        Value::List(vec![text(&zoe.0)])
    );

    let merge_choice = reader
        .synonym_choice(&approve_choice(&store, &synonym), &backend)
        .unwrap();
    let merge = curator.decide("user-decision", &merge_choice).unwrap();
    let mut sorted = [ivan, zoe.clone()];
    sorted.sort();
    for (after, expected) in [(None, &sorted[0]), (Some(sorted[0].clone()), &sorted[1])] {
        assert_eq!(
            search(synonym.clone(), after).await,
            Value::List(vec![text(&expected.0)])
        );
    }
    assert_eq!(
        search(synonym.clone(), Some(sorted[1].clone())).await,
        empty
    );
    curator.undo_tag_merge("user-decision", merge).unwrap();
    assert_eq!(search(synonym, None).await, empty);
    assert_eq!(search(backend, None).await, Value::List(vec![text(&zoe.0)]));
    assert_eq!(
        audit(&path),
        vec![(1, 1, "find_entities".into(), "ok".into()); 7]
    );
}

#[tokio::test]
async fn filtering_by_tag_in_a_store_without_tag_schemas_returns_no_matches() {
    let (_tmp, path, store, expected, _) = fixture(false);
    let missing_tag = reserve(&store, "unmaterialized-tag");
    let model = fake(move |req, history, _| {
        if history.is_empty() {
            let plain = find(req.inputs["sender"].clone());
            let mut tagged = plain.clone();
            let MemoryTool::FindEntities { tag_ids, .. } = &mut tagged else {
                unreachable!()
            };
            tag_ids.push(missing_tag.clone());
            Step::Calls(vec![call("plain", plain), call("tagged", tagged)])
        } else {
            assert_eq!(history[0][0].output, json!({"ok":true,"result":[expected]}));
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
    let (_tmp, path, store, _, _) = fixture(false);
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
        Some(&ThinkError::SchemaMismatchAt {
            pointer: "/result".into(),
            expected: "object with the declared fields",
        })
    );
}

#[tokio::test]
async fn workflow_agent_repairs_one_submission_with_the_same_memory_evidence() {
    let (_tmp, _path, store, _, _) = fixture(false);
    let mut spec = request();
    spec.spec.response = Type::Record(
        [
            (
                "decision".into(),
                Type::Sum([("no".into(), None), ("yes".into(), None)].into()),
            ),
            ("reason".into(), Type::Text),
        ]
        .into(),
    );
    let answer = |decision: &str| {
        Value::Record(
            [
                (
                    "decision".into(),
                    Value::Sum {
                        variant: decision.into(),
                        payload: None,
                    },
                ),
                ("reason".into(), text("The roster confirms the role.")),
            ]
            .into(),
        )
    };
    for repair_succeeds in [true, false] {
        let calls = Arc::new(AtomicUsize::new(0));
        let model_calls = calls.clone();
        let model = fake(move |request, history, mode| {
            let attempt = model_calls.fetch_add(1, Ordering::Relaxed);
            if attempt == 0 {
                assert!(history.is_empty());
                assert_eq!(mode, ToolMode::Allow);
                return Step::Calls(vec![call(
                    "read",
                    MemoryTool::ReadSource {
                        id: "roster".into(),
                    },
                )]);
            }
            assert_eq!(history.len(), 1);
            assert_eq!(history[0][0].output, json!({"ok": true, "result": SOURCE}));
            match attempt {
                1 => Step::Final(answer("maybe")),
                2 => {
                    assert_eq!(mode, ToolMode::FinalOnly);
                    assert!(request.spec.task.contains("/result/decision"));
                    assert!(
                        request
                            .spec
                            .task
                            .contains("one of the declared enum values")
                    );
                    Step::Final(answer(if repair_succeeds { "yes" } else { "maybe" }))
                }
                _ => panic!("the workflow agent exceeded its correction budget"),
            }
        });
        let model = MemoryThink::open(model, store.reader(), 3).unwrap();
        let response = model.agent(spec.clone()).await;
        if repair_succeeds {
            assert_eq!(response.unwrap(), answer("yes"));
        } else {
            assert_eq!(
                response.unwrap_err().downcast_ref::<ThinkError>(),
                Some(&ThinkError::SchemaMismatchAt {
                    pointer: "/result/decision".into(),
                    expected: "one of the declared enum values",
                })
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }
}

#[tokio::test]
async fn audit_insert_failure_aborts_tool_turn() {
    let (_tmp, path, store, _, _) = fixture(false);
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

#[tokio::test]
async fn exact_values_and_grouped_fields_match_slots_not_cross_slot_fragments() {
    let (_tmp, _, store, ivan, platform) = fixture(false);
    let other = reserve(&store, "other");
    let profile = |name, role| {
        Value::Record(
            [
                ("name".into(), text(name)),
                ("role".into(), text(role)),
                ("team".into(), Value::EntityRef(platform.clone())),
            ]
            .into(),
        )
    };
    set(
        &store,
        &other,
        "profile",
        "Profile",
        profile("Another name", "backend developer"),
    );
    set(
        &store,
        &other,
        "archived",
        "Profile",
        profile("Ivan Ivanov", "designer"),
    );
    for entity in [&ivan, &other] {
        set(&store, entity, "score", "Number", Value::Number(7.into()));
    }
    set(&store, &platform, "score", "Text", text("7"));
    let mut ordered = [ivan.clone(), other];
    ordered.sort();
    let query = |slots, field_filters, after| MemoryTool::FindEntities {
        slots,
        field_filters,
        time_filters: vec![],
        after,
        tag_ids: vec![],
        limit: 1,
    };
    let score = SlotMatch {
        selector: selector("Number", Some("score")),
        value: Some(Value::Number(7.into())),
    };
    let grouped = FieldMatch {
        selector: selector("Profile", None),
        fields: vec![
            Attribute {
                field: "name".into(),
                value: text("Ivan Ivanov"),
            },
            Attribute {
                field: "role".into(),
                value: text("backend developer"),
            },
        ],
    };
    let model = fake(move |_, history, _| match history {
        [] => Step::Calls(vec![
            call("first", query(vec![score.clone()], vec![], None)),
            call("grouped", query(vec![], vec![grouped.clone()], None)),
            call(
                "grouped-all",
                MemoryTool::FindEntities {
                    slots: vec![],
                    field_filters: vec![grouped.clone()],
                    time_filters: vec![],
                    tag_ids: vec![],
                    after: None,
                    limit: 50,
                },
            ),
            call(
                "case",
                query(
                    vec![SlotMatch {
                        selector: selector("Number", Some("Score")),
                        ..score.clone()
                    }],
                    vec![],
                    None,
                ),
            ),
            call(
                "wrong-type",
                query(
                    vec![SlotMatch {
                        value: Some(text("7")),
                        ..score.clone()
                    }],
                    vec![],
                    None,
                ),
            ),
        ]),
        [turn] => {
            for (index, result) in [json!([ordered[0]]), json!([ivan]), json!([ivan]), json!([])]
                .into_iter()
                .enumerate()
            {
                assert_eq!(turn[index].output, json!({"ok":true,"result":result}));
            }
            assert_eq!(turn[4].output["ok"], false);
            let last = serde_json::from_value(turn[0].output["result"][0].clone()).unwrap();
            Step::Calls(vec![call(
                "next",
                query(vec![score.clone()], vec![], Some(last)),
            )])
        }
        [_, next] => {
            assert_eq!(next[0].output, json!({"ok":true,"result":[ordered[1]]}));
            Step::Final(Value::Bool(true))
        }
        _ => panic!("extra step"),
    });
    let thinker = MemoryThink::open(model, store.reader(), 3).unwrap();
    let mut req = request();
    req.spec.response = Type::Bool;
    assert_eq!(thinker.think(req).await.unwrap(), Value::Bool(true));
}

#[tokio::test]
async fn discovers_bounded_slot_names_and_tag_pages_without_approving_pending_tags() {
    let (_tmp, path, store, ivan, _) = fixture(true);
    let other = reserve(&store, "another-contact");
    set_contact(&store, &other, "other@example.invalid");
    let proposals = store.proposal_writer().unwrap();
    let approved = reserve(&store, "approved");
    let phantom = reserve(&store, "phantom");
    for (tag, label) in [(&approved, "Backend"), (&phantom, "Platform")] {
        proposals.propose_tag("roster", tag, label).unwrap();
        proposals.associate("roster", &ivan, tag).unwrap();
    }
    store
        .curator()
        .unwrap()
        .decide("roster", &approve_choice(&store, &approved))
        .unwrap();
    let mut tags = [
        (
            &approved,
            json!({"id":approved,"label":"Backend","status":"approved","approved":true}),
        ),
        (
            &phantom,
            json!({"id":phantom,"label":"Platform","status":"phantom","approved":false}),
        ),
    ];
    tags.sort_by(|a, b| a.0.cmp(b.0));
    let [(_, first), (_, second)] = tags;
    let model = fake(move |req, history, _| match history {
        [] => Step::Calls(vec![
            call(
                "names",
                MemoryTool::ListSlotNames {
                    type_id: "Contact".into(),
                    limit: 2,
                },
            ),
            call(
                "top-name",
                MemoryTool::ListSlotNames {
                    type_id: "Contact".into(),
                    limit: 1,
                },
            ),
            call(
                "tags",
                MemoryTool::ListTags {
                    after: None,
                    limit: 1,
                },
            ),
        ]),
        [turn] => {
            assert_eq!(
                turn[0].output,
                json!({"ok":true,"result":[{"name":"corporate","count":2},{"name":"personal","count":1}]})
            );
            assert_eq!(
                turn[1].output,
                json!({"ok":true,"result":[{"name":"corporate","count":2}]})
            );
            assert_eq!(turn[2].output, json!({"ok":true,"result":[first]}));
            let last = serde_json::from_value(turn[2].output["result"][0]["id"].clone()).unwrap();
            let using = |tag| {
                let mut tool = find(req.inputs["sender"].clone());
                let MemoryTool::FindEntities { tag_ids, .. } = &mut tool else {
                    unreachable!()
                };
                tag_ids.push(tag);
                tool
            };
            Step::Calls(vec![
                call(
                    "next",
                    MemoryTool::ListTags {
                        after: Some(last),
                        limit: 1,
                    },
                ),
                call("filter-approved", using(approved.clone())),
                call("filter-phantom", using(phantom.clone())),
            ])
        }
        [_, turn] => {
            assert_eq!(turn[0].output, json!({"ok":true,"result":[second]}));
            assert_eq!(turn[1].output, json!({"ok":true,"result":[ivan]}));
            assert_eq!(turn[2].output, json!({"ok":true,"result":[]}));
            Step::Final(Value::Bool(true))
        }
        _ => panic!("extra step"),
    });
    let thinker = MemoryThink::open(model, store.reader(), 3).unwrap();
    let mut req = request();
    req.spec.response = Type::Bool;
    assert_eq!(thinker.think(req).await.unwrap(), Value::Bool(true));
    assert_eq!(
        audit(&path)
            .into_iter()
            .map(|(_, _, tool, outcome)| {
                assert_eq!(outcome, "ok");
                tool
            })
            .collect::<Vec<_>>(),
        [
            "list_slot_names",
            "list_slot_names",
            "list_tags",
            "list_tags",
            "find_entities",
            "find_entities"
        ]
    );
}

#[tokio::test]
async fn rejects_oversized_calls_before_audit_and_redacts_oversized_results() {
    let (_tmp, path, store, _, _) = fixture(false);
    let oversized = fake(|_, _, _| {
        Step::Calls(vec![call(
            "large",
            MemoryTool::SearchText {
                text: "x".repeat(16 * 1024),
                limit: 1,
            },
        )])
    });
    let err = MemoryThink::open(oversized, store.reader(), 2)
        .unwrap()
        .think(request())
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<ThinkError>(),
        Some(&ThinkError::InvalidToolCall)
    );
    assert!(audit(&path).is_empty());

    store
        .put_source("large", &"synthetic ".repeat(8192))
        .unwrap();
    let model = fake(|_, history, _| match history {
        [] => Step::Calls(vec![call(
            "large",
            MemoryTool::ReadSource { id: "large".into() },
        )]),
        [turn] => {
            assert_eq!(
                turn[0].output,
                json!({"ok":false,"error":"memory tool result exceeded the size limit"})
            );
            Step::Final(Value::Bool(true))
        }
        _ => panic!("extra step"),
    });
    let mut req = request();
    req.spec.response = Type::Bool;
    assert_eq!(
        MemoryThink::open(model, store.reader(), 2)
            .unwrap()
            .think(req)
            .await
            .unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        audit(&path),
        vec![(1, 1, "read_source".into(), "error".into())]
    );
}

#[tokio::test]
async fn observed_evidence_does_not_promote_failed_reads_or_model_claims() {
    use cynosure_llm_client::{
        Evidence, MailDecisionPage, ObservedOptions, OpenMailDecision, PriorMailEvidence,
    };

    let (_tmp, path, store, ivan, _) = fixture(false);
    let mail = |query: &str, cursor| MemoryTool::FindOpenMailDecisions {
        query: query.into(),
        cursor,
        limit: 1,
    };
    let model = fake(move |req, history, _| match history {
        [] => Step::Calls(vec![
            call("entity", find(req.inputs["sender"].clone())),
            call("mail", mail("folder", None)),
            call("next", mail("folder", Some("next-page".into()))),
        ]),
        [turn] => {
            assert_eq!(
                turn[1].output["result"]["decisions"][0]["authority_ref"],
                "real-authority"
            );
            assert_eq!(
                turn[2].output,
                json!({"ok": false, "error": "memory read failed"})
            );
            Step::Final(Value::Text("invented-authority".into()))
        }
        _ => panic!("unexpected turn"),
    });
    let agent = MemoryThink::open(model, store.reader(), 2).unwrap();
    let mut req = request();
    req.spec.response = Type::Text;
    let err = agent.think(req.clone()).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<ThinkError>(),
        Some(&ThinkError::InvalidToolCall)
    );
    assert!(audit(&path).is_empty());
    let options = ObservedOptions {
        history: false,
        find_open_mail_decisions: Some(Arc::new(|query| {
            Box::pin(async move {
                tokio::task::yield_now().await;
                assert_eq!(query.query, "folder");
                assert_eq!(query.limit, 1);
                if let Some(cursor) = query.cursor {
                    assert_eq!(cursor, "next-page");
                    return Err(ThinkError::AuthRequired); // Sanitized to MemoryRead.
                }
                Ok(MailDecisionPage {
                    tasks: vec![],
                    decisions: vec![OpenMailDecision {
                        authority_ref: "real-authority".into(),
                        question: "Which folder?".into(),
                        question_at: "2025-12-07T12:30:00Z".into(),
                        prior_messages: vec![PriorMailEvidence {
                            entity_id: EntityId("mail-entity".into()),
                            source_id: "mail-source".into(),
                            received_at: "2025-12-07T12:00:00Z".into(),
                            excerpt: "Blue or green?".into(),
                        }],
                    }],
                    next_cursor: Some("next-page".into()),
                })
            })
        })),
    };
    let report = agent.run_observed(req, options).await;
    assert_eq!(
        report.result.unwrap(),
        Value::Text("invented-authority".into())
    );
    assert_eq!(report.turns.len(), 2);
    assert!(report.turns.iter().all(|turn| turn.usage.is_none()));
    assert_eq!(report.evidence.len(), 2);
    let (memory, mail) = (&report.evidence[0], &report.evidence[1]);
    assert_eq!(
        [(memory.step, memory.call), (mail.step, mail.call)],
        [(1, 1), (1, 2)]
    );
    assert!(
        matches!(&memory.data, Evidence::Memory { entities, sources } if entities == &[ivan] && sources.is_empty())
    );
    let Evidence::OpenMailDecisions(page) = &mail.data else {
        panic!("expected mail evidence");
    };
    assert_eq!(page.decisions[0].authority_ref, "real-authority");
    assert_eq!(page.decisions[0].prior_messages[0].source_id, "mail-source");
    assert_eq!(
        audit(&path),
        vec![
            (1, 1, "find_entities".into(), "ok".into()),
            (1, 2, "find_open_mail_decisions".into(), "ok".into()),
            (1, 3, "find_open_mail_decisions".into(), "error".into()),
        ]
    );
}

#[tokio::test]
async fn time_filters_compare_instants_and_require_bounds_on_the_same_slot() {
    use cynosure_memory_store::{TimeBound, TimeComparison::*};

    let (_tmp, _, store, ivan, platform) = fixture(false);
    let assignment = |due: &str| {
        Value::Record(
            [
                ("owner".into(), Value::EntityRef(ivan.clone())),
                ("due".into(), Value::Time(due.into())),
            ]
            .into(),
        )
    };
    set(
        &store,
        &ivan,
        "assignment",
        "Assignment",
        assignment("2026-12-08T21:00:00Z"),
    );
    set(
        &store,
        &platform,
        "before",
        "Assignment",
        assignment("2026-12-09T00:00:00+04:00"),
    );
    set(
        &store,
        &platform,
        "after",
        "Assignment",
        assignment("2026-12-10T00:00:00+03:00"),
    );
    set(
        &store,
        &platform,
        "created",
        "Time",
        Value::Time("2026-12-09T21:00:00Z".into()),
    );

    let bound = |field: Option<&str>, op, at: &str| TimeBound {
        field: field.map(str::to_owned),
        op,
        at: at.into(),
    };
    let window = TimeMatch {
        selector: selector("Assignment", None),
        bounds: vec![
            bound(Some("due"), Ge, "2026-12-09T00:00:00+03:00"),
            bound(Some("due"), Lt, "2026-12-10T00:00:00+03:00"),
        ],
    };
    let scalar = TimeMatch {
        selector: selector("Time", Some("created")),
        bounds: vec![bound(None, Le, "2026-12-10T00:00:00+03:00")],
    };
    let mut wrong_field = window.clone();
    wrong_field.bounds[0].field = Some("owner".into());
    let mut invalid_time = window.clone();
    invalid_time.bounds[0].at = "2026-12-09".into();

    let query = |filter| MemoryTool::FindEntities {
        slots: vec![],
        field_filters: vec![],
        time_filters: vec![filter],
        tag_ids: vec![],
        after: None,
        limit: 50,
    };
    let model = fake(move |_, history, _| match history {
        [] => Step::Calls(vec![
            call("day", query(window.clone())),
            call("scalar", query(scalar.clone())),
            call("wrong-field", query(wrong_field.clone())),
            call("invalid-time", query(invalid_time.clone())),
        ]),
        [turn] => {
            assert_eq!(turn[0].output, json!({"ok":true,"result":[ivan]}));
            assert_eq!(turn[1].output, json!({"ok":true,"result":[platform]}));
            assert_eq!(turn[2].output["ok"], false);
            assert_eq!(turn[3].output["ok"], false);
            Step::Final(Value::Bool(true))
        }
        _ => unreachable!(),
    });
    let mut request = request();
    request.spec.response = Type::Bool;
    assert_eq!(
        MemoryThink::open(model, store.reader(), 2)
            .unwrap()
            .think(request)
            .await
            .unwrap(),
        Value::Bool(true)
    );
}
