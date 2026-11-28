use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::Arc,
    time::Duration,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    think::ThinkSpec,
    types::Type,
};
use cynosure_memory_store::MemoryStore;
use serde_json::json;

use super::*;
use crate::{ConfiguredThink, MemoryThink};

const ANSWER: &str = include_str!("../../tests/fixtures/chatgpt/answer.sse");
const TOOLS: &str = include_str!("../../tests/fixtures/chatgpt/tools.sse");
const EXPIRED: &str = include_str!("../../tests/fixtures/chatgpt/expired.json");
const REFRESH: &str = include_str!("../../tests/fixtures/chatgpt/refresh.json");

fn request() -> ThinkRequest {
    ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: RunId("not-on-wire".into()),
            invocation: InvocationId("also-local".into()),
        },
        spec: ThinkSpec {
            effort: None,
            task: "Return true if the source says the cube is blue.".into(),
            inputs: Default::default(),
            response: Type::Bool,
        },
        inputs: Default::default(),
    }
}

fn seeded_store() -> (tempfile::TempDir, Store) {
    // The auth store deliberately refuses to write within a checkout. This is
    // a private, disposable directory containing only artificial credentials.
    let temp = tempfile::tempdir().unwrap();
    let store = Store::test_store(&temp.path().join("auth"));
    let tokens: Tokens = serde_json::from_value(json!({
        "access_token": "fixture-access", "refresh_token": "fixture-refresh", "account_id": "fixture-account"
    })).unwrap();
    store.lock().unwrap().save(&tokens).unwrap();
    (temp, store)
}

fn harness(store: Store) -> (ChatGptThink, tiny_http::Server) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    (
        ChatGptThink {
            model: "synthetic-model".into(),
            reasoning_effort: None,
            transport: super::Transport::Live(
                Box::new(super::Live {
                    http: transport::client().unwrap(),
                    store,
                    refresh: Mutex::new(()),
                    responses_url: format!("{base}/responses"),
                    token_url: format!("{base}/oauth/token"),
                }),
                None,
            ),
        },
        server,
    )
}

fn incoming(
    server: &tiny_http::Server,
    path: &str,
    access: Option<&str>,
) -> (tiny_http::Request, Json) {
    let mut request = server
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .expect("expected request");
    assert_eq!(request.method(), &tiny_http::Method::Post);
    assert_eq!(request.url(), path);
    let header = |name: &'static str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str())
    };
    let bearer = access.map(|value| format!("Bearer {value}"));
    assert_eq!(header("Authorization"), bearer.as_deref());
    assert_eq!(
        header("ChatGPT-Account-ID"),
        access.map(|_| "fixture-account")
    );
    let data = serde_json::from_reader(request.as_reader()).unwrap();
    (request, data)
}

fn reply(request: tiny_http::Request, status: u16, media_type: &str, body: &str) {
    request
        .respond(
            tiny_http::Response::from_string(body)
                .with_status_code(status)
                .with_header(tiny_http::Header::from_bytes("Content-Type", media_type).unwrap()),
        )
        .unwrap();
}

#[tokio::test]
async fn structured_answer_replays_fixture_and_checks_wire_schema() {
    let (_temp, store) = seeded_store();
    let (mut client, server) = harness(store);
    client.model = "gpt-6.2-sol".into();
    client.reasoning_effort = Some("medium");
    let worker = std::thread::spawn(move || {
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        let header = |name: &'static str| {
            req.headers()
                .iter()
                .find(|h| h.field.equiv(name))
                .map(|h| h.value.as_str())
        };
        assert_eq!(body["model"], "gpt-6.2-sol");
        assert_eq!(body["reasoning"], json!({"effort":"medium"}));
        assert_eq!(header("Originator"), Some("cynosure"));
        assert_eq!(
            header("User-Agent"),
            Some(concat!("cynosure/", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(header("client_version"), None);
        assert!(body.get("client_version").is_none());
        assert_eq!(
            body["text"]["format"]["schema"]["properties"]["result"],
            json!({"type":"boolean"})
        );
        assert_eq!(body["text"]["format"]["strict"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"], json!([]));
        assert!(!body.to_string().contains("not-on-wire"));
        reply(req, 200, "text/event-stream", ANSWER);
    });
    assert_eq!(client.think(request()).await.unwrap(), Value::Bool(true));
    worker.join().unwrap();
}

#[tokio::test]
async fn accepts_completed_sse_with_a_non_sse_media_type() {
    let (_temp, store) = seeded_store();
    let (client, server) = harness(store);
    let worker = std::thread::spawn(move || {
        let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
        reply(
            req,
            200,
            "application/octet-stream",
            include_str!("../../tests/fixtures/chatgpt/completed-answer.sse"),
        );
    });
    assert_eq!(client.think(request()).await.unwrap(), Value::Bool(true));
    worker.join().unwrap();
}

#[tokio::test]
async fn does_not_fall_back_to_json_for_a_non_sse_body() {
    let (_temp, store) = seeded_store();
    let (client, server) = harness(store);
    let worker = std::thread::spawn(move || {
        let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
        reply(req, 200, "application/json", r#"{"result":true}"#);
    });
    assert!(client.think(request()).await.is_err());
    worker.join().unwrap();
}

#[tokio::test]
async fn executes_multiple_typed_calls_and_replays_outputs_with_original_call_ids() {
    let (_temp, credentials) = seeded_store();
    let (client, server) = harness(credentials);
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch).unwrap();
    let db = temp.path().join("synthetic.sqlite");
    let store =
        Arc::new(MemoryStore::open(&db, ComponentCatalog::starter(), Default::default()).unwrap());
    store.put_source("paper", "The cube is blue.").unwrap();
    let agent = MemoryThink::open(
        Arc::new(ConfiguredThink::ChatGpt(client)),
        store.reader(),
        2,
    )
    .unwrap();
    let worker = std::thread::spawn(move || {
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        assert!(body.get("reasoning").is_none());
        assert!(body["tools"].as_array().unwrap().iter().any(|tool| {
            tool["type"] == "function"
                && tool["name"] == "read_source"
                && tool.get("function").is_none()
        }));
        let instructions = body["instructions"].as_str().unwrap();
        assert!(instructions.contains(r#""Лада""#));
        for expected in [
            "Before suggesting a new slot name or tag",
            "list_slot_names",
            "list_tags",
            "reuse a suitable existing name or tag",
            "never treat them as approved",
        ] {
            assert!(instructions.contains(expected));
        }
        for name in ["list_slot_names", "list_tags"] {
            assert!(
                body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == name
                        && tool["parameters"]["additionalProperties"] == false)
            );
        }
        reply(req, 200, "text/event-stream", TOOLS);
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        assert_eq!(body["tools"], json!([]));
        let items = body["input"].as_array().unwrap();
        assert_eq!(items.len(), 6);
        assert_eq!(items[1]["encrypted_content"], "synthetic-opaque-data");
        assert_eq!(items[2]["call_id"], "call_alpha");
        assert_eq!(items[3]["call_id"], "call_beta");
        for (index, id, value) in [
            (4, "call_alpha", json!("The cube is blue.")),
            (5, "call_beta", Json::Null),
        ] {
            assert_eq!(items[index]["type"], "function_call_output");
            assert_eq!(items[index]["call_id"], id);
            let output: Json =
                serde_json::from_str(items[index]["output"].as_str().unwrap()).unwrap();
            assert_eq!(output, json!({"ok":true,"result":value}));
        }
        reply(req, 200, "text/event-stream", ANSWER);
    });
    let mut request = request();
    request.assistant_name = Some("Лада".into());
    assert_eq!(agent.think(request).await.unwrap(), Value::Bool(true));
    worker.join().unwrap();
    let conn = rusqlite::Connection::open(db).unwrap();
    let n: u32 = conn
        .query_row("SELECT COUNT(*) FROM llm_tool_audit", [], |row| row.get(0))
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn unauthorized_once_refreshes_persists_and_replays_once() {
    let (temp, store) = seeded_store();
    let (client, server) = harness(store);
    let worker = std::thread::spawn(move || {
        let (req, original) = incoming(&server, "/responses", Some("fixture-access"));
        reply(req, 401, "application/json", EXPIRED);
        let (req, grant) = incoming(&server, "/oauth/token", None);
        assert_eq!(grant["grant_type"], "refresh_token");
        assert_eq!(grant["refresh_token"], "fixture-refresh");
        reply(req, 200, "application/json", REFRESH);
        let (req, repeated) = incoming(&server, "/responses", Some("fixture-access-next"));
        assert_eq!(original, repeated);
        reply(req, 200, "text/event-stream", ANSWER);
    });
    assert_eq!(client.think(request()).await.unwrap(), Value::Bool(true));
    worker.join().unwrap();
    let file = temp.path().join("auth/chatgpt-auth.json");
    let saved: Json = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["access_token"], "fixture-access-next");
    assert_eq!(saved["refresh_token"], "fixture-refresh-next");
}

#[tokio::test]
async fn denied_refresh_surfaces_only_status_without_overwriting_credentials() {
    let (_temp, store) = seeded_store();
    let (client, server) = harness(store);
    let worker = std::thread::spawn(move || {
        let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
        reply(req, 401, "application/json", EXPIRED);
        let (req, _) = incoming(&server, "/oauth/token", None);
        reply(req, 403, "application/json", EXPIRED);
        assert!(
            server
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
    });
    let err = client.think(request()).await.unwrap_err();
    assert_eq!(err.downcast_ref(), Some(&ThinkError::AuthStatus(403)));
    assert_eq!(err.to_string(), "ChatGPT token exchange returned HTTP 403");
    let Transport::Live(live, _) = &client.transport else {
        panic!("expected the fixture transport");
    };
    assert_eq!(live.store.load().unwrap().access_token, "fixture-access");
    worker.join().unwrap();
}

#[tokio::test]
async fn credential_requests_do_not_follow_redirects() {
    let (_temp, store) = seeded_store();
    let (client, server) = harness(store);
    let worker = std::thread::spawn(move || {
        let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
        let location = format!("http://{}/other", server.server_addr());
        req.respond(
            tiny_http::Response::empty(307)
                .with_header(tiny_http::Header::from_bytes("Location", location).unwrap()),
        )
        .unwrap();
        assert!(
            server
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
    });
    let err = client.think(request()).await.unwrap_err();
    assert_eq!(err.downcast_ref(), Some(&ThinkError::HttpStatus(307)));
    worker.join().unwrap();
}

#[test]
fn credentials_require_private_regular_files_and_a_lock_outside_checkout() {
    let (temp, store) = seeded_store();
    let dir = temp.path().join("auth");
    let path = dir.join("chatgpt-auth.json");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let tokens = store.load().unwrap();
    let lock = store.lock().unwrap();
    assert!(matches!(store.lock(), Err(ThinkError::AuthBusy)));
    drop(lock);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(store.load(), Err(ThinkError::AuthStore)));
    let target = temp.path().join("target");
    fs::rename(&path, &target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, &path).unwrap();
    assert!(matches!(store.load(), Err(ThinkError::AuthStore)));
    assert!(matches!(
        store.lock().unwrap().save(&tokens),
        Err(ThinkError::AuthStore)
    ));
    fs::write(temp.path().join(".git"), "gitdir: ignored").unwrap();
    assert!(matches!(store.lock(), Err(ThinkError::AuthStore)));
    assert!(matches!(
        Store::test_store(&temp.path().join("nonexistent/nested/auth")).lock(),
        Err(ThinkError::AuthStore)
    ));
    assert!(!temp.path().join("nonexistent").exists());
}

#[test]
fn refuses_incomplete_and_malformed_streams() {
    let no_completion = ANSWER.split("event: response.completed").next().unwrap();
    assert_eq!(
        responses::completed(no_completion.as_bytes()),
        Err(ThinkError::Incomplete)
    );
    assert_eq!(
        responses::completed(b"data: {\"type\":\"response.failed\"}\n\n"),
        Err(ThinkError::ProviderError)
    );
    assert_eq!(
        responses::completed(b"data: {\"type\":\"response.incomplete\"}\n\n"),
        Err(ThinkError::Incomplete)
    );
    let items = responses::completed(TOOLS.as_bytes()).unwrap();
    assert!(matches!(
        responses::decode(&Type::Bool, &items, ToolMode::FinalOnly),
        Err(ThinkError::StepLimit)
    ));
    let mut duplicate = items.clone();
    duplicate[2]["call_id"] = duplicate[1]["call_id"].clone();
    assert!(matches!(
        responses::decode(&Type::Bool, &duplicate, ToolMode::Allow),
        Err(ThinkError::InvalidToolCall)
    ));
    let refusal = [
        json!({"type":"message", "role":"assistant", "content":[{"type":"refusal", "refusal":"opaque"}]}),
    ];
    assert!(matches!(
        responses::decode(&Type::Bool, &refusal, ToolMode::FinalOnly),
        Err(ThinkError::Refused)
    ));
}

#[test]
fn completed_reports_usage_when_present_and_tolerates_its_absence() {
    let body = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":1200,\"output_tokens\":300,\"output_tokens_details\":{\"reasoning_tokens\":120}}}}\n\n";
    let (_, usage) = responses::completed_with_usage(body.as_bytes()).unwrap();
    assert_eq!(
        usage,
        Some(cynosure_contract::think::ThinkUsage {
            input_tokens: 1200,
            output_tokens: 300,
            reasoning_tokens: Some(120),
        })
    );
    let bare = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"odd\":1}}}\n\n";
    assert_eq!(
        responses::completed_with_usage(bare.as_bytes()).unwrap().1,
        None
    );
}

#[tokio::test]
async fn observed_responses_recovers_with_same_mail_evidence_and_meters_each_turn() {
    use crate::{
        Evidence, FinalRejection, MailDecisionPage, ObservedOptions, OpenMailDecision,
        ResearchStage,
    };

    let (_temp, credentials) = seeded_store();
    let (client, server) = harness(credentials);
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch).unwrap();
    let store = Arc::new(
        MemoryStore::open(
            temp.path().join("fixture.sqlite"),
            ComponentCatalog::starter(),
            Default::default(),
        )
        .unwrap(),
    );
    let agent = MemoryThink::open(
        Arc::new(ConfiguredThink::ChatGpt(client)),
        store.reader(),
        2,
    )
    .unwrap();
    let worker = std::thread::spawn(move || {
        let receive = || incoming(&server, "/responses", Some("fixture-access"));
        let complete = |req, output, usage| {
            let frame = json!({"type": "response.completed", "response": {"status": "completed", "output": output, "usage": usage}});
            reply(req, 200, "text/event-stream", &format!("data: {frame}\n\n"));
        };
        let (req, body) = receive();
        assert!(
            !body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "find_open_mail_decisions")
        );
        reply(req, 200, "text/event-stream", ANSWER);
        let (req, body) = receive();
        let mail = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "find_open_mail_decisions")
            .unwrap();
        assert_eq!(mail["type"], "function");
        assert_eq!(
            mail["parameters"]["required"],
            json!(["cursor", "limit", "query"])
        );
        assert_eq!(
            body["text"]["format"]["schema"]["properties"]["result"]["type"],
            "boolean"
        );
        complete(
            req,
            json!([{"type": "function_call", "id": "item-42", "call_id": "mail-42", "name": "find_open_mail_decisions", "arguments": "{\"query\":\"folder\",\"cursor\":null,\"limit\":1}"}]),
            json!({"input_tokens": 11, "output_tokens": 3}),
        );
        let (req, body) = receive();
        assert_eq!(body["tools"], json!([]));
        let items = body["input"].as_array().unwrap();
        assert_eq!(items[1]["id"], "item-42");
        assert_eq!(items[2]["type"], "function_call_output");
        assert_eq!(items[2]["call_id"], items[1]["call_id"]);
        let output: Json = serde_json::from_str(items[2]["output"].as_str().unwrap()).unwrap();
        assert_eq!(
            output["result"]["decisions"][0]["authority_ref"],
            "authority-from-store"
        );
        complete(
            req,
            json!([{"type": "message", "role": "assistant", "content": [{"type":"output_text","text":"{\"result\":\"fixture-private-invalid-value\"}"}]}]),
            json!({"input_tokens": 21, "output_tokens": 4}),
        );
        let assert_same_history = |body: &Json, feedback: &str| {
            let next = body["input"].as_array().unwrap();
            assert_eq!(&next[1..], &items[1..]);
            assert_eq!(body["tools"], json!([]));
            assert!(
                next[0]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(feedback)
            );
            assert!(!body.to_string().contains("fixture-private-invalid-value"));
        };
        let (req, body) = receive();
        assert_same_history(&body, "/result");
        assert_same_history(&body, "expected boolean");
        complete(
            req,
            json!([{"type": "message", "role": "assistant", "content": [{"type":"output_text","text":"{\"result\":false}"}]}]),
            json!({"input_tokens": 22, "output_tokens": 4}),
        );
        let (req, body) = receive();
        assert_same_history(&body, "The evidence supports a positive answer.");
        complete(
            req,
            json!([{"type": "message", "role": "assistant", "content": [{"type":"output_text","text":"{\"result\":true}"}]}]),
            json!({"input_tokens": 23, "output_tokens": 8, "output_tokens_details": {"reasoning_tokens": 5}}),
        );
    });
    assert_eq!(agent.think(request()).await.unwrap(), Value::Bool(true));
    let options = ObservedOptions {
        history: false,
        find_open_mail_decisions: Some(Arc::new(|q| {
            Box::pin(async move {
                assert_eq!((q.query.as_str(), q.cursor, q.limit), ("folder", None, 1));
                Ok(MailDecisionPage {
                    tasks: vec![],
                    decisions: vec![OpenMailDecision {
                        authority_ref: "authority-from-store".into(),
                        question: "Which folder?".into(),
                        question_at: "2025-12-07T12:30:00Z".into(),
                        prior_messages: vec![],
                    }],
                    next_cursor: None,
                })
            })
        })),
    };
    let report = agent
        .run_observed_recovering(request(), options, |value, evidence| {
            assert_eq!(evidence.len(), 1);
            if *value == Value::Bool(false) {
                return Err(FinalRejection {
                    code: "unsupported_fixture_answer",
                    feedback: Some("\nThe evidence supports a positive answer.".into()),
                });
            }
            Ok(())
        })
        .await;
    assert_eq!(report.tool_calls, 1);
    assert_eq!(
        report
            .issues
            .iter()
            .map(|i| (i.step, i.stage, i.code, i.retried))
            .collect::<Vec<_>>(),
        [
            (2, ResearchStage::FinalSchema, "schema_mismatch", true),
            (
                3,
                ResearchStage::HostValidation,
                "unsupported_fixture_answer",
                true
            ),
        ]
    );
    assert!(
        !serde_json::to_string(&report.issues)
            .unwrap()
            .contains("fixture-private-invalid-value")
    );
    assert_eq!(report.result, Ok(Value::Bool(true)));
    assert!(
        matches!(&report.evidence[0].data, Evidence::OpenMailDecisions(page) if page.decisions[0].authority_ref == "authority-from-store")
    );
    assert_eq!(
        report
            .turns
            .iter()
            .map(|t| t
                .usage
                .map(|u| (u.input_tokens, u.output_tokens, u.reasoning_tokens)))
            .collect::<Vec<_>>(),
        [
            Some((11, 3, None)),
            Some((21, 4, None)),
            Some((22, 4, None)),
            Some((23, 8, Some(5)))
        ]
    );
    worker.join().unwrap();
}

fn call(id: &str, name: &str, arguments: &str) -> Json {
    json!({"type":"function_call", "call_id":id, "name":name, "arguments":arguments})
}

fn completed_calls(req: tiny_http::Request, items: &[Json]) {
    let body = json!({
        "type": "response.completed", "response": {
            "status":"completed", "output":items,
            "usage":{"input_tokens":17,"output_tokens":5,"output_tokens_details":{"reasoning_tokens":2}},
        }
    });
    reply(req, 200, "text/event-stream", &format!("data: {body}\n\n"));
}

fn mail_options() -> crate::ObservedOptions {
    crate::ObservedOptions {
        history: false,
        find_open_mail_decisions: Some(Arc::new(|_| panic!("no mail-decision lookup expected"))),
    }
}

fn mail_agent(client: ChatGptThink) -> (tempfile::TempDir, std::path::PathBuf, MemoryThink) {
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch).unwrap();
    let db = temp.path().join("synthetic.sqlite");
    let store = MemoryStore::open(&db, ComponentCatalog::starter(), Default::default()).unwrap();
    store.put_source("paper", "The cube is blue.").unwrap();
    let agent = MemoryThink::open(
        Arc::new(ConfiguredThink::ChatGpt(client)),
        Arc::new(store).reader(),
        3,
    )
    .unwrap();
    (temp, db, agent)
}

fn outputs(body: &Json) -> Vec<(&str, Json)> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| {
            (
                item["call_id"].as_str().unwrap(),
                serde_json::from_str(item["output"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

fn audited_steps(db: &std::path::Path) -> Vec<u32> {
    let db = rusqlite::Connection::open(db).unwrap();
    db.prepare("SELECT step FROM llm_tool_audit ORDER BY step")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[tokio::test]
async fn mail_tool_correction_preserves_history_usage_and_validates_final_once() {
    let (_credentials, store) = seeded_store();
    let (client, server) = harness(store);
    let (_temp, db, agent) = mail_agent(client);
    let worker = std::thread::spawn(move || {
        let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
        completed_calls(req, &[call("first", "read_source", r#"{"id":"paper"}"#)]);
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        let prior = outputs(&body);
        assert_eq!(
            prior,
            [("first", json!({"ok":true,"result":"The cube is blue."}))]
        );
        let rejected = [
            call("sibling", "read_source", r#"{"id":"paper"}"#),
            call(
                "bad",
                "read_source",
                r#"{"id":42,"bad":"synthetic-private-marker"}"#,
            ),
        ];
        completed_calls(req, &rejected);
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        assert_eq!(body["input"].as_array().unwrap()[3..5], rejected); // original call envelopes and IDs
        let corrected = outputs(&body);
        assert_eq!(corrected[0], prior[0]);
        assert_eq!(corrected.len(), 3);
        for ((id, output), expected_id) in corrected[1..].iter().zip(["sibling", "bad"]) {
            assert_eq!(*id, expected_id);
            assert_eq!(output["ok"], false);
            assert_eq!(output["error"]["code"], "tool_argument_schema");
            assert!(output.get("result").is_none());
            assert!(!output.to_string().contains("synthetic-private-marker"));
        }
        completed_calls(
            req,
            &[call("corrected", "read_source", r#"{"id":"paper"}"#)],
        );
        let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
        let final_outputs = outputs(&body);
        assert_eq!(final_outputs[..3], corrected);
        assert_eq!(final_outputs[3], ("corrected", prior[0].1.clone()));
        assert_eq!(body["tools"], json!([])); // no extra tool round purchased
        reply(req, 200, "text/event-stream", ANSWER);
    });
    let mut accepted = 0;
    let observed = agent
        .run_observed_recovering(request(), mail_options(), |value, evidence| {
            assert_eq!(*value, Value::Bool(true));
            assert_eq!(evidence.iter().map(|e| e.step).collect::<Vec<_>>(), [1, 3]);
            accepted += 1;
            Ok(())
        })
        .await;
    worker.join().unwrap();
    assert_eq!(observed.result, Ok(Value::Bool(true)));
    assert_eq!(accepted, 1);
    assert_eq!(observed.tool_calls, 2);
    assert_eq!(audited_steps(&db), [1, 3]);
    assert_eq!(observed.turns.len(), 4);
    assert_eq!(observed.turns[1].usage.unwrap().input_tokens, 17);
    assert_eq!(observed.turns[1].usage.unwrap().reasoning_tokens, Some(2));
    assert_eq!(
        observed.issues,
        [crate::ObservedIssue {
            step: 2,
            stage: crate::ResearchStage::ModelDecode,
            code: "tool_argument_schema",
            http_status: None,
            retried: true,
        }]
    );
}

#[tokio::test]
async fn mail_tool_correction_stops_after_one_and_default_paths_do_not_retry() {
    for (observed_mail, recovery) in [(true, true), (true, false), (false, true)] {
        let (_credentials, store) = seeded_store();
        let (client, server) = harness(store);
        let (_temp, db, agent) = mail_agent(client);
        let worker = std::thread::spawn(move || {
            let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
            completed_calls(req, &[call("bad", "read_source", r#"{"id":42}"#)]);
            if observed_mail && recovery {
                let (req, body) = incoming(&server, "/responses", Some("fixture-access"));
                assert_eq!(outputs(&body)[0].0, "bad");
                completed_calls(
                    req,
                    &[call(
                        "bad_again",
                        "search_text",
                        r#"{"text":"cube","limit":51}"#,
                    )],
                );
            }
        });
        let options = if observed_mail {
            mail_options()
        } else {
            Default::default()
        };
        let observed = if recovery {
            agent
                .run_observed_recovering(request(), options, |_, _| panic!("no final answer"))
                .await
        } else {
            agent.run_observed(request(), options).await
        };
        worker.join().unwrap();
        assert_eq!(observed.result, Err(ThinkError::InvalidToolCall));
        assert_eq!(observed.tool_calls, 0);
        assert!(observed.evidence.is_empty());
        assert!(audited_steps(&db).is_empty());
        assert_eq!(
            observed
                .issues
                .iter()
                .map(|i| (i.code, i.retried))
                .collect::<Vec<_>>(),
            if observed_mail && recovery {
                vec![
                    ("tool_argument_schema", true),
                    ("tool_argument_limits", false),
                ]
            } else {
                vec![("invalid_tool_call", false)]
            }
        );
    }
}

#[test]
fn tool_reply_inspection_classifies_limits_but_never_repairs_unsafe_siblings() {
    let read = |id: &str| call(id, "read_source", r#"{"id":"paper"}"#);
    let bad = call("bad", "read_source", r#"{"id":42}"#);
    let mut missing_arguments = read("missing");
    missing_arguments
        .as_object_mut()
        .unwrap()
        .remove("arguments");
    let oversized = (0..=crate::model::MAX_CALLS)
        .map(|i| read(&format!("new_{i}")))
        .collect();
    for (items, code, output_count) in [
        (oversized, "tool_batch_size", 9),
        (vec![bad.clone(), missing_arguments], "tool_call_framing", 0),
        (vec![bad.clone(), read("bad")], "tool_call_correlation", 0),
        (vec![bad.clone(), read("prior")], "tool_call_correlation", 0),
        (vec![bad.clone(), read(" ")], "tool_call_correlation", 0),
        (
            vec![bad, call("other", "change_memory", "{}")],
            "tool_not_advertised",
            0,
        ),
        (
            vec![call(
                "big",
                "read_source",
                &" ".repeat(crate::tools::MAX_ARGUMENT_BYTES + 1),
            )],
            "tool_argument_size",
            0,
        ),
    ] {
        let mut context = ModelContext {
            mail: true,
            tool_correction: true,
            responses: vec![vec![read("prior")]],
            ..Default::default()
        };
        assert_eq!(
            responses::inspect_tool_reply(&items, ToolMode::Allow, &mut context),
            Err(ThinkError::InvalidToolCall)
        );
        assert_eq!(context.tool_issue.unwrap().code(), code);
        assert_eq!(
            context
                .rejected_items
                .iter()
                .filter(|i| i["type"] == "function_call_output")
                .count(),
            output_count
        );
    }
}

#[tokio::test]
async fn recording_replays_metered_responses_and_rejects_missing_requests() {
    let (temp, store) = seeded_store();
    let path = temp.path().join("run.jsonl");
    let (mut client, server) = harness(store);
    let Transport::Live(_, writer) = &mut client.transport else {
        panic!("expected the fixture transport");
    };
    *writer = Some(recording::Writer::open(&path).unwrap());
    let worker = std::thread::spawn(move || {
        for result in [true, false] {
            let (req, _) = incoming(&server, "/responses", Some("fixture-access"));
            let output = json!([{
                "type": "message", "role": "assistant",
                "content": [{"type":"output_text", "text": json!({"result":result}).to_string()}],
            }]);
            let frame = json!({
                "type": "response.completed",
                "response": {"status":"completed", "output":output, "usage":{
                    "input_tokens":7, "output_tokens":3,
                    "output_tokens_details":{"reasoning_tokens":1},
                }},
            });
            reply(req, 200, "text/event-stream", &format!("data: {frame}\n\n"));
        }
    });
    let first = client.think_metered(request()).await.unwrap();
    let second = client.think_metered(request()).await.unwrap();
    worker.join().unwrap();
    assert_ne!(first.value, second.value);
    assert_eq!(first.usage.unwrap().input_tokens, 7);
    assert_eq!(first.usage.unwrap().reasoning_tokens, Some(1));

    for _ in 0..2 {
        let replay = ChatGptThink {
            model: client.model.clone(),
            reasoning_effort: None,
            transport: Transport::Replay(recording::Replay::open(&path).unwrap()),
        };
        let mut unknown = request();
        unknown.spec.task.push('?');
        let err = replay.think_metered(unknown).await.unwrap_err();
        assert_eq!(
            err.downcast_ref::<ThinkError>(),
            Some(&ThinkError::ReplayMiss)
        );
        assert_eq!(replay.think_metered(request()).await.unwrap(), first);
        assert_eq!(replay.think_metered(request()).await.unwrap(), second);
        let err = replay.think_metered(request()).await.unwrap_err();
        assert_eq!(
            err.downcast_ref::<ThinkError>(),
            Some(&ThinkError::ReplayMiss)
        );
    }
}
