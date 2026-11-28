use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::Duration,
};

use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Type, Value},
};
use cynosure_llm_client::{OpenAiThink, ThinkError};
use serde_json::{Value as Json, json};

const SSE: &str = "text/event-stream; charset=utf-8";
const JSON: &str = "application/json";
const KEY: &str = "synthetic-test-key";
const MARKER: &str = "synthetic provider diagnostic";
// Restore the blank line that terminates the final SSE frame.
const SUCCESS: &str = concat!(include_str!("fixtures/success.sse"), "\n");

fn request(response: Type) -> ThinkRequest {
    ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: RunId("synthetic-run".into()),
            invocation: InvocationId("synthetic-invocation".into()),
        },
        spec: ThinkSpec {
            effort: None,
            task: "Summarize the fictional folder decision.".into(),
            inputs: [("draft".into(), Type::Text)].into(),
            response,
        },
        inputs: [("draft".into(), Value::Text("Use the blue folder.".into()))].into(),
    }
}

fn mock(status: &str, mime: &str, body: &str) -> (OpenAiThink, JoinHandle<(String, Json)>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base_url = format!("http://{}/fixture/v1/", listener.local_addr().unwrap());
    let client = OpenAiThink::new(&base_url, "synthetic-model", Some(KEY)).unwrap();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let len = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap();
        let mut payload = vec![0; len];
        reader.read_exact(&mut payload).unwrap();
        reader.into_inner().write_all(response.as_bytes()).unwrap();
        (headers, serde_json::from_slice(&payload).unwrap())
    });
    (client, server)
}

#[tokio::test]
async fn sse_success_returns_a_typed_record_and_sends_a_strict_schema() {
    let (client, server) = mock("200 OK", SSE, SUCCESS);
    let thinker: &dyn Think = &client;
    let result = thinker
        .think(request(Type::Record(
            [
                ("ready".into(), Type::Bool),
                ("notes".into(), Type::List(Box::new(Type::Text))),
                ("score".into(), Type::Optional(Box::new(Type::Number))),
            ]
            .into(),
        )))
        .await
        .unwrap();
    assert_eq!(
        result,
        Value::Record(
            [
                ("ready".into(), Value::Bool(true)),
                (
                    "notes".into(),
                    Value::List(vec![Value::Text("café".into())])
                ),
                ("score".into(), Value::Optional(None)),
            ]
            .into()
        )
    );
    let (headers, body) = server.join().unwrap();
    assert!(headers.starts_with("POST /fixture/v1/chat/completions HTTP/1.1"));
    assert!(
        headers
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {KEY}\r\n"))
    );
    assert_eq!(body["model"], "synthetic-model");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][0]["role"], "user");
    let prompt: Json =
        serde_json::from_str(body["messages"][0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        prompt,
        json!({
            "task": "Summarize the fictional folder decision.",
            "inputs": {"draft": {"kind":"text", "data":"Use the blue folder."}},
        })
    );
    assert_eq!(
        body["response_format"],
        json!({"type":"json_schema", "json_schema": {
            "strict":true, "name":"cynosure_think", "schema": {
                "type":"object", "required":["result"], "additionalProperties":false,
                "properties":{"result":{
                    "type":"object", "required":["notes", "ready", "score"], "additionalProperties":false,
                    "properties":{"notes":{"type":"array", "items":{"type":"string"}},
                    "ready":{"type":"boolean"}, "score":{"anyOf":[{"type":"number"},{"type":"null"}]}}
                }}
            }
        }})
    );
}

async fn assert_error(status: &str, mime: &str, body: &str, expected: ThinkError) {
    let (client, server) = mock(status, mime, body);
    let err = client.think(request(Type::Bool)).await.unwrap_err();
    server.join().unwrap();
    assert_eq!(err.downcast_ref::<ThinkError>(), Some(&expected));
    let diagnostic = format!("{err}: {err:?}");
    for private in [KEY, MARKER, "127.0.0.1", "Use the blue folder."] {
        assert!(!diagnostic.contains(private));
    }
    assert!(err.source().is_none());
}

#[tokio::test]
async fn json_fixture_errors_fail_closed() {
    let samples: Json = serde_json::from_str(include_str!("fixtures/responses.json")).unwrap();
    let (client, server) = mock("200 OK", JSON, &samples["valid"].to_string());
    assert_eq!(
        client.think(request(Type::Bool)).await.unwrap(),
        Value::Bool(true)
    );
    server.join().unwrap();
    for (sample, expected) in [
        (
            "wrong_type",
            ThinkError::SchemaMismatchAt {
                pointer: "/result".into(),
                expected: "boolean",
            },
        ),
        ("extra_key", ThinkError::SchemaMismatch),
        ("missing_key", ThinkError::SchemaMismatch),
        ("array_root", ThinkError::SchemaMismatch),
        ("malformed", ThinkError::SchemaMismatch),
        ("filtered", ThinkError::Incomplete),
        ("truncated", ThinkError::Incomplete),
        ("refused", ThinkError::Refused),
        ("provider_error", ThinkError::ProviderError),
        ("tool_call", ThinkError::InvalidResponse),
    ] {
        assert_error("200 OK", JSON, &samples[sample].to_string(), expected).await;
    }
    assert_error(
        "401 Unauthorized",
        JSON,
        &samples["provider_error"].to_string(),
        ThinkError::HttpStatus(401),
    )
    .await;
    assert_error(
        "200 OK",
        JSON,
        &"x".repeat(2 * 1024 * 1024 + 1),
        ThinkError::ResponseTooLarge,
    )
    .await;
}

#[tokio::test]
async fn sse_accepts_usage_with_a_repeated_empty_stop_choice() {
    let usage = r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":{"completion_tokens":22}}"#;
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{{\\\"result\\\":true}}\"}},\"finish_reason\":\"stop\"}}]}}\n\n{usage}\n\ndata: [DONE]\n\n"
    );
    let (client, server) = mock("200 OK", SSE, &body);
    assert_eq!(
        client.think(request(Type::Bool)).await.unwrap(),
        Value::Bool(true)
    );
    server.join().unwrap();
    let extra_text = body.replace(
        usage,
        &usage.replace("\"content\":\"\"", "\"content\":\"extra\""),
    );
    assert_error("200 OK", SSE, &extra_text, ThinkError::InvalidResponse).await;
}

#[tokio::test]
async fn sse_refusal_and_missing_done_fail_closed() {
    assert_error(
        "200 OK",
        SSE,
        concat!(include_str!("fixtures/refusal.sse"), "\n"),
        ThinkError::Refused,
    )
    .await;
    assert_error(
        "200 OK",
        SSE,
        SUCCESS.split_once("data: [DONE]").unwrap().0,
        ThinkError::Incomplete,
    )
    .await;
}

#[tokio::test]
async fn unsupported_response_and_wrong_inputs_fail_before_network() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = OpenAiThink::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "synthetic-model",
        None,
    )
    .unwrap();
    let err = client
        .think(request(Type::Sum(Default::default())))
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<ThinkError>(),
        Some(&ThinkError::UnsupportedSchema)
    );
    let mut wrong = request(Type::Text);
    wrong.inputs.insert("draft".into(), Value::Bool(false));
    let err = client.think(wrong).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<ThinkError>(),
        Some(&ThinkError::InvalidInputs)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn http_tool_call_round_trip_preserves_typed_arguments_and_correlation() {
    use cynosure_contract::slot::SlotSelector;
    use cynosure_llm_client::{
        Attribute, FieldMatch, MemoryTool, ModelStep, SlotMatch, Step, ToolMode, ToolResult,
    };

    let mut req = request(Type::Bool);
    req.assistant_name = Some("Лада".into());
    let (client, server) = mock("200 OK", JSON, include_str!("fixtures/tool-call.json"));
    let Step::Calls(calls) = client.step(&req, &[], ToolMode::Allow).await.unwrap() else {
        panic!("expected calls");
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_fixture");
    assert_eq!(
        calls[0].tool,
        MemoryTool::FindEntities {
            slots: vec![SlotMatch {
                selector: SlotSelector {
                    type_id: "Contact".into(),
                    name: None
                },
                value: None
            }],
            field_filters: vec![FieldMatch {
                selector: SlotSelector {
                    type_id: "Contact".into(),
                    name: Some("corporate".try_into().unwrap())
                },
                fields: vec![Attribute {
                    field: "email".into(),
                    value: Value::Text("i.ivanov@example.invalid".into())
                }],
            }],
            time_filters: vec![],
            tag_ids: vec![],
            after: None,
            limit: 1,
        }
    );
    let (_, body) = server.join().unwrap();
    assert_eq!(body["stream"], false);
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    let tools = body["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "find_entities",
            "read_entity",
            "links",
            "backlinks",
            "search_text",
            "list_slot_names",
            "list_tags",
            "read_source"
        ]
    );
    assert_eq!(body["messages"][0]["role"], "system");
    let instructions = body["messages"][0]["content"].as_str().unwrap();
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
    let find = &tools[0]["function"]["parameters"];
    assert_eq!(
        find["required"],
        json!([
            "after",
            "field_filters",
            "limit",
            "slots",
            "tag_ids",
            "time_filters"
        ])
    );
    assert_eq!(find["additionalProperties"], false);
    let result = json!({"ok":true,"result":["ivan"]});
    let (client, server) = mock(
        "200 OK",
        JSON,
        r#"{"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"{\"result\":true}"}}]}"#,
    );
    let outcome = client
        .step(
            &req,
            &[vec![ToolResult {
                call: calls[0].clone(),
                output: result.clone(),
            }]],
            ToolMode::FinalOnly,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, Step::Final(Value::Bool(true))));
    let (_, body) = server.join().unwrap();
    assert_eq!(body["tool_choice"], "none");
    let messages = &body["messages"];
    assert_eq!(messages[2]["role"], "assistant");
    let wire_call = &messages[2]["tool_calls"][0];
    assert_eq!(wire_call["id"], "call_fixture");
    assert_eq!(wire_call["function"]["name"], "find_entities");
    let sent: Json =
        serde_json::from_str(wire_call["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(sent, json!(calls[0].tool)["arguments"]);
    assert_eq!(
        messages[3],
        json!({"role":"tool", "tool_call_id":"call_fixture", "content":result.to_string()})
    );
}

#[tokio::test]
async fn http_step_rejects_malformed_calls_and_wrong_final_schema() {
    use cynosure_llm_client::{ModelStep, ToolMode};

    let req = request(Type::Bool);
    let raw: Json = serde_json::from_str(include_str!("fixtures/tool-call.json")).unwrap();
    for (name, args) in [
        ("write_source", r#"{"id":"roster"}"#),
        ("read_source", r#"{"id":"roster","extra":true}"#),
        ("read_source", r#"{"id":"a","id":"b"}"#),
        ("read_entity", r#"{"id":123}"#),
        ("links", r#"{"id":"ivan","limit":51}"#),
        (
            "find_entities",
            r#"{"slots":[],"field_filters":[],"tag_ids":[],"limit":1}"#,
        ),
        ("list_tags", r#"{"limit":1}"#),
        ("list_slot_names", r#"{"type_id":"Text","limit":0}"#),
        (
            "find_entities",
            r#"{"slots":[{"selector":{"type_id":"Text"},"value":null}],"field_filters":[],"tag_ids":[],"after":null,"limit":1}"#,
        ),
    ] {
        let mut reply = raw.clone();
        reply["choices"][0]["message"]["tool_calls"][0]["function"] =
            json!({"name": name, "arguments": args});
        let (client, server) = mock("200 OK", JSON, &reply.to_string());
        assert!(matches!(
            client.step(&req, &[], ToolMode::Allow).await,
            Err(ThinkError::InvalidToolCall)
        ));
        server.join().unwrap();
    }
    let (client, server) = mock(
        "200 OK",
        JSON,
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"result\":\"true\"}"}}]}"#,
    );
    assert!(matches!(
        client.step(&req, &[], ToolMode::FinalOnly).await,
        Err(ThinkError::SchemaMismatchAt { .. })
    ));
    server.join().unwrap();
}

#[tokio::test]
async fn observed_chat_completions_correlates_mail_and_preserves_usage_on_invalid_output() {
    use cynosure_base_types::ComponentCatalog;
    use cynosure_llm_client::{
        ConfiguredThink, Evidence, MailDecisionPage, MemoryThink, ObservedOptions,
    };
    use cynosure_memory_store::MemoryStore;
    use std::sync::Arc;

    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch).unwrap();
    let store = Arc::new(
        MemoryStore::open(
            temp.path().join("fixture.sqlite"),
            ComponentCatalog::starter(),
            Default::default(),
        )
        .unwrap(),
    );
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", server.server_addr());
    let agent = MemoryThink::open(
        Arc::new(ConfiguredThink::OpenAi(
            OpenAiThink::new(&url, "synthetic-model", None).unwrap(),
        )),
        store.reader(),
        2,
    )
    .unwrap();
    let worker = thread::spawn(move || {
        let receive = || {
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let body: Json = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(req.url(), "/v1/chat/completions");
            assert_eq!(body["stream"], false);
            assert_eq!(
                body["response_format"]["json_schema"]["schema"]["properties"]["result"]["type"],
                "boolean"
            );
            (req, body)
        };
        let reply = |req: tiny_http::Request, body: Json| {
            req.respond(
                tiny_http::Response::from_string(body.to_string())
                    .with_header(tiny_http::Header::from_bytes("Content-Type", JSON).unwrap()),
            )
            .unwrap();
        };
        let (req, body) = receive();
        assert_eq!(body["tool_choice"], "auto");
        let functions = body["tools"].as_array().unwrap();
        assert!(
            functions
                .iter()
                .any(|tool| tool["function"]["name"] == "read_source")
        );
        let mail = functions
            .iter()
            .find(|tool| tool["function"]["name"] == "find_open_mail_decisions")
            .unwrap();
        assert_eq!(
            mail["function"]["parameters"]["required"],
            json!(["cursor", "limit", "query"])
        );
        reply(
            req,
            json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "tool_calls": [{"id": "mail-call", "type": "function", "function": {"name": "find_open_mail_decisions", "arguments": "{\"query\":\"folder\",\"cursor\":null,\"limit\":1}"}}]}}], "usage": {"prompt_tokens": 12, "completion_tokens": 3}}),
        );
        let (req, body) = receive();
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "mail-call");
        assert_eq!(body["messages"][3]["tool_call_id"], "mail-call");
        let output: Json =
            serde_json::from_str(body["messages"][3]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            output,
            json!({"ok":true,"result":{"decisions":[],"next_cursor":null}})
        );
        reply(
            req,
            json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "{\"result\":\"wrong type\"}"}}], "usage": {"prompt_tokens": 20, "completion_tokens": 7, "completion_tokens_details": {"reasoning_tokens": 4}}}),
        );
        let (req, body) = receive();
        assert!(
            !body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "find_open_mail_decisions")
        );
        reply(
            req,
            json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "{\"result\":true}"}}], "usage": {"prompt_tokens": "unavailable"}}),
        );
    });
    let options = ObservedOptions {
        history: false,
        find_open_mail_decisions: Some(Arc::new(|q| {
            Box::pin(async move {
                assert_eq!((q.query.as_str(), q.cursor, q.limit), ("folder", None, 1));
                Ok(MailDecisionPage {
                    tasks: vec![],
                    decisions: vec![],
                    next_cursor: None,
                })
            })
        })),
    };
    let report = agent.run_observed(request(Type::Bool), options).await;
    assert_eq!(
        report.result,
        Err(ThinkError::SchemaMismatchAt {
            pointer: "/result".into(),
            expected: "boolean",
        })
    );
    assert!(matches!(
        report.evidence[0].data,
        Evidence::OpenMailDecisions(_)
    ));
    assert_eq!(
        report
            .turns
            .iter()
            .map(|turn| turn
                .usage
                .map(|u| (u.input_tokens, u.output_tokens, u.reasoning_tokens)))
            .collect::<Vec<_>>(),
        [Some((12, 3, None)), Some((20, 7, Some(4)))]
    );
    let report = agent
        .run_observed(request(Type::Bool), ObservedOptions::default())
        .await;
    assert_eq!(report.result, Ok(Value::Bool(true)));
    assert!(report.evidence.is_empty());
    assert_eq!(report.turns[0].usage, None);
    worker.join().unwrap();
}
