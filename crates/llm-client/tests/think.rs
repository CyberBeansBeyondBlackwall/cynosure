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
        invocation: InvocationRef {
            run: RunId("synthetic-run".into()),
            invocation: InvocationId("synthetic-invocation".into()),
        },
        spec: ThinkSpec {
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
        ("wrong_type", ThinkError::SchemaMismatch),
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
    let err = client.think(request(Type::Time)).await.unwrap_err();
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
