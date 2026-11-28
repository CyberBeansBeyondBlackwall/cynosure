use cynosure_contract::{
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    think::{ThinkRequest, ThinkSpec},
    types::{Ports, Type, Value},
};

use super::{
    Action, Candidate, Change, EVENT, Followup, Result, approved, encoded, record, snapshot,
    string, text, web_ask,
};

fn ports(fields: &[(&str, Type)]) -> Ports {
    fields
        .iter()
        .map(|(k, v)| ((*k).into(), v.clone()))
        .collect()
}

fn think(task: &str, fields: &[(&str, Type)], response: Type) -> Node {
    Node::Think {
        spec: ThinkSpec {
            effort: None,
            task: format!("assignment_followup:{task}"),
            inputs: ports(fields),
            response,
        },
    }
}

fn optional(ty: Type) -> Type {
    Type::Optional(Box::new(ty))
}
fn review_type() -> Type {
    Type::Record(ports(&[
        ("candidate", Type::Text),
        ("remaining", Type::Text),
        ("draft", optional(web_ask::draft_type())),
        ("automation_case", Type::Text),
    ]))
}
fn ask(registration: cynosure_contract::plugin::NodeRegistration) -> Node {
    Node::Plugin {
        node: registration.key,
        add_approval: false,
        overrides: vec![],
    }
}

pub(super) fn followup() -> Flow {
    use ControlRoute::{False, Next, True};
    let review = review_type;
    let decision = web_ask::decision_type;
    let draft = web_ask::draft_type;
    let nodes = [
        (
            "scan",
            think(
                "scan",
                &[(
                    "event",
                    Type::Record(ports(&[
                        ("schedule_id", Type::Text),
                        ("scheduled_at", Type::Time),
                    ])),
                )],
                Type::Text,
            ),
        ),
        (
            "review",
            think("review", &[("queue", Type::Text)], review()),
        ),
        (
            "has_review",
            think("has_review", &[("review", review())], Type::Bool),
        ),
        ("review_branch", Node::Branch),
        ("draft", think("draft", &[("review", review())], draft())),
        (
            "current_draft",
            think("current_draft", &[("draft", draft())], draft()),
        ),
        ("ask", ask(super::reminder_ask_registration())),
        (
            "automation_case",
            think("automation_case", &[("review", review())], Type::Text),
        ),
        (
            "offer_after",
            think("offer_after", &[("review", review())], Type::Text),
        ),
        (
            "auto_rule",
            think("auto_rule", &[("review", review())], Type::Text),
        ),
        (
            "can_auto",
            think("can_auto", &[("rule", Type::Text)], Type::Bool),
        ),
        ("auto_branch", Node::Branch),
        (
            "auto_remind",
            think(
                "auto_remind",
                &[("review", review()), ("rule", Type::Text)],
                Type::Text,
            ),
        ),
        (
            "is_revision",
            think("is_revision", &[("decision", decision())], Type::Bool),
        ),
        ("revision_branch", Node::Branch),
        (
            "revise",
            think(
                "revise",
                &[
                    ("review", review()),
                    ("decision", decision()),
                    ("draft", draft()),
                ],
                draft(),
            ),
        ),
        (
            "first_decision",
            think(
                "first_decision",
                &[
                    ("review", review()),
                    ("decision", decision()),
                    ("draft", draft()),
                ],
                optional(draft()),
            ),
        ),
        (
            "has_confirmation",
            think(
                "has_confirmation",
                &[("confirmation", optional(draft()))],
                Type::Bool,
            ),
        ),
        ("confirmation_branch", Node::Branch),
        (
            "confirmation",
            think(
                "confirmation",
                &[("confirmation", optional(draft()))],
                draft(),
            ),
        ),
        ("confirm", ask(web_ask::registration())),
        (
            "apply_change",
            think(
                "apply_change",
                &[
                    ("review", review()),
                    ("decision", decision()),
                    ("confirmation_decision", decision()),
                ],
                Type::Text,
            ),
        ),
        (
            "remaining",
            think("remaining", &[("review", review())], Type::Text),
        ),
        ("done", think("done", &[], Type::Text)),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v))
    .collect();
    let control_edges = [
        ("scan", "review", Next),
        ("review", "has_review", Next),
        ("has_review", "review_branch", Next),
        ("review_branch", "auto_rule", True),
        ("auto_rule", "can_auto", Next),
        ("can_auto", "auto_branch", Next),
        ("auto_branch", "auto_remind", True),
        ("auto_remind", "remaining", Next),
        ("auto_branch", "automation_case", False),
        ("automation_case", "offer_after", Next),
        ("offer_after", "draft", Next),
        ("review_branch", "done", False),
        ("draft", "current_draft", Next),
        ("current_draft", "ask", Next),
        ("ask", "is_revision", Next),
        ("is_revision", "revision_branch", Next),
        ("revision_branch", "revise", True),
        ("revise", "current_draft", Next),
        ("revision_branch", "first_decision", False),
        ("first_decision", "has_confirmation", Next),
        ("has_confirmation", "confirmation_branch", Next),
        ("confirmation_branch", "confirmation", True),
        ("confirmation_branch", "remaining", False),
        ("confirmation", "confirm", Next),
        ("confirm", "apply_change", Next),
        ("apply_change", "remaining", Next),
        ("remaining", "review", Next),
    ]
    .into_iter()
    .map(|(from, to, route)| {
        (
            format!("{from}:{to}"),
            ControlEdge {
                from: from.into(),
                to: to.into(),
                route,
            },
        )
    })
    .collect();
    let data_edges = [
        ("scan", "result", "review", "queue", Some("scan:review")),
        (
            "remaining",
            "result",
            "review",
            "queue",
            Some("remaining:review"),
        ),
        ("review", "result", "has_review", "review", None),
        ("has_review", "result", "review_branch", "condition", None),
        ("review", "result", "draft", "review", None),
        ("review", "result", "auto_rule", "review", None),
        ("review", "result", "automation_case", "review", None),
        ("automation_case", "result", "ask", "automation_case", None),
        ("review", "result", "offer_after", "review", None),
        ("offer_after", "result", "ask", "offer_after", None),
        ("auto_rule", "result", "can_auto", "rule", None),
        ("can_auto", "result", "auto_branch", "condition", None),
        ("auto_rule", "result", "auto_remind", "rule", None),
        ("review", "result", "auto_remind", "review", None),
        (
            "draft",
            "result",
            "current_draft",
            "draft",
            Some("draft:current_draft"),
        ),
        (
            "revise",
            "result",
            "current_draft",
            "draft",
            Some("revise:current_draft"),
        ),
        ("current_draft", "result", "ask", "draft", None),
        ("ask", "decision", "is_revision", "decision", None),
        (
            "is_revision",
            "result",
            "revision_branch",
            "condition",
            None,
        ),
        ("review", "result", "revise", "review", None),
        ("ask", "decision", "revise", "decision", None),
        ("current_draft", "result", "revise", "draft", None),
        ("current_draft", "result", "first_decision", "draft", None),
        ("review", "result", "first_decision", "review", None),
        ("ask", "decision", "first_decision", "decision", None),
        (
            "first_decision",
            "result",
            "has_confirmation",
            "confirmation",
            None,
        ),
        (
            "has_confirmation",
            "result",
            "confirmation_branch",
            "condition",
            None,
        ),
        (
            "first_decision",
            "result",
            "confirmation",
            "confirmation",
            None,
        ),
        ("confirmation", "result", "confirm", "draft", None),
        (
            "confirm",
            "decision",
            "apply_change",
            "confirmation_decision",
            None,
        ),
        ("ask", "decision", "apply_change", "decision", None),
        ("review", "result", "apply_change", "review", None),
        ("review", "result", "remaining", "review", None),
    ]
    .into_iter()
    .map(|(from, out, to, input, on)| DataEdge {
        from: PortRef {
            node: from.into(),
            port: out.into(),
        },
        to: PortRef {
            node: to.into(),
            port: input.into(),
        },
        on: on.map(Into::into),
    })
    .collect();
    Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: "scheduler".into(),
            event: EVENT.into(),
        },
        entry: "scan".into(),
        nodes,
        control_edges,
        data_edges,
        titles: Default::default(),
    }
}

fn present(v: &Value) -> Result<&Value> {
    match v {
        Value::Optional(Some(v)) => Ok(v),
        _ => Err("missing reviewed draft".into()),
    }
}

pub(super) async fn evaluate(host: &Followup, request: ThinkRequest) -> Result<Value> {
    let task = request
        .spec
        .task
        .strip_prefix("assignment_followup:")
        .ok_or("unknown follow-up step")?;
    let input = &request.inputs;
    let review = || record(&input["review"]);
    let candidate =
        || -> Result<Candidate> { Ok(serde_json::from_str(string(&review()?["candidate"])?)?) };
    let case = || -> Result<&str> { string(&review()?["automation_case"]) };
    let make_card = |draft| Value::Optional(Some(Box::new(web_ask::draft_value(draft))));
    match task {
        "scan" => {
            let Value::Time(at) = &record(&input["event"])?["scheduled_at"] else {
                return Err("missing scheduled time".into());
            };
            let mut queue = snapshot::scan(&host.memory.reader(), &host.scope, at)?;
            queue.reverse();
            encoded(queue)
        }
        "review" => {
            let mut queue: Vec<Candidate> = serde_json::from_str(string(&input["queue"])?)?;
            while let Some(c) = queue.pop() {
                if let Some((draft, discrepancy)) =
                    host.review(&c, request.invocation.clone()).await?
                {
                    return Ok(Value::Record(
                        [
                            ("candidate".into(), encoded(&c)?),
                            ("remaining".into(), encoded(queue)?),
                            ("draft".into(), make_card(draft)),
                            (
                                "automation_case".into(),
                                text(if discrepancy {
                                    crate::automation::AutomationCase::ID
                                } else {
                                    ""
                                }),
                            ),
                        ]
                        .into(),
                    ));
                }
            }
            Ok(Value::Record(
                [
                    ("candidate".into(), text("")),
                    ("remaining".into(), text("[]")),
                    ("draft".into(), Value::Optional(None)),
                    ("automation_case".into(), text("")),
                ]
                .into(),
            ))
        }
        "has_review" => Ok(Value::Bool(present(&review()?["draft"]).is_ok())),
        "automation_case" => Ok(text(case()?)),
        "offer_after" => Ok(text(if case()?.is_empty() { "" } else { "yes" })),
        "auto_rule" => Ok(text(if case()? == crate::automation::AutomationCase::ID {
            host.auto_revision()?.unwrap_or_default()
        } else {
            String::new()
        })),
        "can_auto" => Ok(Value::Bool(!string(&input["rule"])?.is_empty())),
        "auto_remind" => {
            let revision = string(&input["rule"])?;
            if case()? != crate::automation::AutomationCase::ID || revision.is_empty() {
                return Err("missing local reminder authorization".into());
            }
            let draft = record(present(&review()?["draft"])?)?;
            host.auto_remind(
                request.invocation,
                &candidate()?,
                string(&draft["text"])?.to_owned(),
                revision.into(),
            )
            .await?;
            Ok(text("local reminder processed"))
        }
        "draft" => Ok(present(&review()?["draft"])?.clone()),
        "current_draft" => Ok(input["draft"].clone()),
        "is_revision" => {
            let decision = &input["decision"];
            Ok(Value::Bool(
                super::comment(decision).is_some() && Change::parse_comment(decision).is_none(),
            ))
        }
        "revise" => {
            let c = candidate()?;
            let comment = super::comment(&input["decision"]).ok_or("missing reminder comment")?;
            super::revision::revise(
                host.judgment.as_ref(),
                request.invocation,
                &c,
                &input["draft"],
                comment,
            )
            .await
        }
        "first_decision" => {
            let c = candidate()?;
            let decision = &input["decision"];
            if approved(decision) {
                let draft = record(&input["draft"])?;
                host.commit(
                    request.invocation,
                    &c,
                    Action::Reminder(string(&draft["text"])?.into()),
                )
                .await?;
                return Ok(Value::Optional(None));
            }
            let Some(change) = Change::from_comment(decision, &c.due) else {
                return Ok(Value::Optional(None));
            };
            let description = match change {
                Change::Due(new) => format!("Изменить срок с {} на {}", c.due, new),
                Change::Close => "Закрыть поручение".into(),
            };
            Ok(make_card(crate::api::MessageDraft {
                recipient: "Руководитель (подтверждение изменения)".into(),
                text: format!(
                    "{description}: «{}». Одобрение запишет это изменение в историю. Письмо не отправляется.",
                    c.title
                ),
            }))
        }
        "has_confirmation" => Ok(Value::Bool(present(&input["confirmation"]).is_ok())),
        "confirmation" => Ok(present(&input["confirmation"])?.clone()),
        "apply_change" if approved(&input["confirmation_decision"]) => {
            let c = candidate()?;
            let change = Change::from_comment(&input["decision"], &c.due)
                .ok_or("no explicit change request")?;
            host.commit(request.invocation, &c, Action::Change(change))
                .await
        }
        "apply_change" => Ok(text("not approved")),
        "remaining" => Ok(review()?["remaining"].clone()),
        "done" => Ok(text("review complete")),
        _ => Err("unknown follow-up step".into()),
    }
}
