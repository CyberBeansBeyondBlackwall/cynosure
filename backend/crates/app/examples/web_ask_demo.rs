//! Explicit, offline demonstration. No mail adapter, model provider, or schedule.
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc};

use cynosure_app::{
    DemoClock, MockUser, Result, UserHost, UserStorage, api::MessageDraft, router, web_ask,
};
use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    think::{Think, ThinkRequest, ThinkSpec},
    types::{EntityId, Type, Value},
};
use cynosure_flow_executor::{Start, Status};
use tokio::net::TcpListener;

struct OfflineDraft;
impl Think for OfflineDraft {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let input = &request.inputs["value"];
            match (request.spec.task.as_str(), input) {
                ("name", Value::Text(_)) => Ok(input.clone()),
                ("draft", Value::Text(name)) => Ok(web_ask::draft_value(MessageDraft {
                    recipient: name.clone(),
                    text: format!(
                        "{name}, добрый день! Пожалуйста, пришлите короткий статус по текущим задачам."
                    ),
                })),
                ("needs_revision", Value::Sum { variant, .. }) => {
                    Ok(Value::Bool(variant == "comment"))
                }
                (
                    "revise",
                    Value::Sum {
                        payload: Some(comment),
                        ..
                    },
                ) => {
                    let (Value::Text(comment), Value::Text(name)) =
                        (comment.as_ref(), &request.inputs["name"])
                    else {
                        return Err("invalid revision inputs".into());
                    };
                    Ok(web_ask::draft_value(MessageDraft {
                        recipient: name.clone(),
                        text: format!(
                            "{name}, добрый день! Уточняю запрос по текущим задачам: {comment}"
                        ),
                    }))
                }
                ("finish", Value::Sum { .. }) => Ok(input.clone()),
                _ => Err("invalid demo step".into()),
            }
        })
    }
}

fn flow() -> Flow {
    use ControlRoute::{False, Next, True};
    let decision = web_ask::decision_type;
    let draft = web_ask::draft_type;
    let think = |task: &str, input, response| {
        let mut inputs = [("value".into(), input)]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        if task == "revise" {
            inputs.insert("name".into(), Type::Text);
        }
        Node::Think {
            spec: ThinkSpec {
                effort: None,
                task: task.into(),
                inputs,
                response,
            },
        }
    };
    // Retain the initial name through the initial node's typed result draft.
    // The revision takes the exact preceding Ask result, not a saved correction.
    let mut flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "name".into(),
        nodes: [
            ("name", think("name", Type::Text, Type::Text)),
            ("draft", think("draft", Type::Text, draft())),
            (
                "ask",
                Node::Plugin {
                    node: web_ask::registration().key,
                    add_approval: false,
                    overrides: vec![],
                },
            ),
            (
                "needs_revision",
                think("needs_revision", decision(), Type::Bool),
            ),
            ("branch", Node::Branch),
            ("revise", think("revise", decision(), draft())),
            ("finish", think("finish", decision(), decision())),
        ]
        .into_iter()
        .map(|(id, node)| (id.into(), node))
        .collect(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    for (from, to, route) in [
        ("name", "draft", Next),
        ("draft", "ask", Next),
        ("ask", "needs_revision", Next),
        ("needs_revision", "branch", Next),
        ("branch", "revise", True),
        ("branch", "finish", False),
        ("revise", "ask", Next),
    ] {
        flow.control_edges.insert(
            from.to_owned() + ":" + to,
            ControlEdge {
                from: from.into(),
                to: to.into(),
                route,
            },
        );
    }
    for (from, out, to, input, on) in [
        ("name", "result", "draft", "value", None),
        ("name", "result", "revise", "name", None),
        ("draft", "result", "ask", "draft", Some("draft:ask")),
        ("ask", "decision", "needs_revision", "value", None),
        ("needs_revision", "result", "branch", "condition", None),
        ("ask", "decision", "revise", "value", None),
        ("revise", "result", "ask", "draft", Some("revise:ask")),
        ("ask", "decision", "finish", "value", None),
    ] {
        flow.data_edges.push(DataEdge {
            from: PortRef {
                node: from.into(),
                port: out.into(),
            },
            to: PortRef {
                node: to.into(),
                port: input.into(),
            },
            on: on.map(Into::into),
        });
    }
    flow
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [opt_in, db, entity, zone, port, case] = args.as_slice() else {
        return Err("expected --offline DB PERSON_ENTITY_ID TIME_ZONE PORT CASE".into());
    };
    if opt_in != "--offline" || !matches!(case.as_str(), "approve" | "reject" | "comment") {
        return Err("expected --offline and case approve, reject or comment".into());
    }
    let storage = UserStorage::new(db, Arc::new(DemoClock::System))?;
    let memory = storage.open_memory()?;
    let person = memory
        .reader()
        .slot_entity(&EntityId(entity.clone()))?
        .ok_or("imported person not found")?;
    let Some(Value::Text(name)) = person.slots.values().find_map(|slot| {
        if slot.slot.type_id.0 == "Person"
            && slot.source.starts_with("demo:org_structure.csv")
            && let Value::Record(fields) = &slot.slot.value
        {
            fields.get("name")
        } else {
            None
        }
    }) else {
        return Err("expected a person imported from the demo archive".into());
    };
    let host = UserHost::open(&storage, Arc::new(OfflineDraft), |_| Ok(()))?;
    let run = RunId(format!("web-ask-demo:{case}"));
    let app = router(
        MockUser::new("local".into(), host.clone()).with_time_zone(zone.clone())?,
        PathBuf::from("web/dist"),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port.parse::<u16>()?)).await?;
    match host.status(&run).await {
        Err(err)
            if matches!(
                err.downcast_ref::<cynosure_flow_executor::Error>(),
                Some(cynosure_flow_executor::Error::MissingRun)
            ) =>
        {
            host.start(
                run.clone(),
                flow(),
                Start::Manual([("value".into(), Value::Text(name.clone()))].into()),
            )
            .await?;
        }
        Err(err) => return Err(err),
        Ok(_) => (),
    }
    tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    tokio::spawn(async move {
        loop {
            if let Ok(Status::Completed { outputs }) = host.status(&run).await {
                match outputs.get("result") {
                    Some(Value::Sum { variant, .. }) if variant == "approve" => {
                        println!("Outcome: approve")
                    }
                    Some(Value::Sum { variant, .. }) if variant == "reject" => {
                        println!("Outcome: reject")
                    }
                    _ => eprintln!("Unexpected demo outcome"),
                }
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
