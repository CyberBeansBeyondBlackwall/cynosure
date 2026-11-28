//! Versioned, deterministic steps for checked inbound-mail notification graphs.
use std::{collections::BTreeMap, sync::Arc};

use cynosure_contract::{
    ContractFuture,
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Ports, Type, Value},
};
use serde::{Deserialize, Serialize};

use crate::{Result, host::notification_node, mail};

const MATCH: &str = "cynosure/mail-notify/v1/match/";
const NONEMPTY: &str = "cynosure/mail-notify/v1/nonempty";
const IGNORE: &str = "cynosure/mail-notify/v1/ignore";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Filter {
    field: Field,
    equals: String,
    /// The author's step titles by node ID, shown in the scenario graph. The
    /// workflow checker validates them; they never change what runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    titles: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Field {
    SenderRole,
    FromEmail,
    FromName,
}

impl Field {
    fn key(self) -> &'static str {
        match self {
            Self::SenderRole => "sender_role",
            Self::FromEmail => "from_email",
            Self::FromName => "from_name",
        }
    }
}

impl Filter {
    pub(crate) fn from_email(equals: String) -> Self {
        Self {
            field: Field::FromEmail,
            equals,
            titles: BTreeMap::new(),
        }
    }

    pub(crate) fn with_titles(mut self, titles: BTreeMap<String, String>) -> Self {
        self.titles = titles;
        self
    }

    pub(crate) fn matches(&self, event: &Value) -> bool {
        let Value::Record(fields) = event else {
            return false;
        };
        matches!(fields.get(self.field.key()), Some(Value::Text(value))
            if value.trim().to_lowercase() == self.equals.trim().to_lowercase())
    }

    fn validate(&self) -> Result<()> {
        if self.equals.trim().is_empty()
            || self.equals.len() > 240
            || self.equals.chars().any(char::is_control)
        {
            return Err(
                "equals must be a nonempty single-line sender value (240 bytes max)".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn flow(&self) -> Result<Flow> {
        self.validate()?;
        let think = |task: String, inputs: Ports, response| Node::Think {
            spec: ThinkSpec {
                effort: None,
                task,
                inputs,
                response,
            },
        };
        let edge = |from: &str, to: &str, route| ControlEdge {
            from: from.into(),
            to: to.into(),
            route,
        };
        let data = |from: &str, to: &str, port: &str| DataEdge {
            from: PortRef {
                node: from.into(),
                port: "result".into(),
            },
            to: PortRef {
                node: to.into(),
                port: port.into(),
            },
            on: None,
        };
        Ok(Flow {
            title: Some("Уведомления о письмах".into()),
            trigger: Trigger::PluginEvent {
                plugin: mail::PLUGIN.into(),
                event: mail::RECEIVED.into(),
            },
            entry: "match".into(),
            nodes: [
                (
                    "match".into(),
                    think(
                        format!("{MATCH}{}", serde_json::to_string(self)?),
                        [("event".into(), mail::received_schema())].into(),
                        Type::Text,
                    ),
                ),
                (
                    "matched".into(),
                    think(
                        NONEMPTY.into(),
                        [("message".into(), Type::Text)].into(),
                        Type::Bool,
                    ),
                ),
                ("route".into(), Node::Branch),
                (
                    "ignore".into(),
                    think(IGNORE.into(), Ports::new(), Type::Bool),
                ),
                (
                    "notify".into(),
                    Node::Plugin {
                        node: notification_node(),
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
            ]
            .into(),
            control_edges: [
                ("check".into(), edge("match", "matched", ControlRoute::Next)),
                (
                    "choose".into(),
                    edge("matched", "route", ControlRoute::Next),
                ),
                ("yes".into(), edge("route", "notify", ControlRoute::True)),
                ("no".into(), edge("route", "ignore", ControlRoute::False)),
            ]
            .into(),
            data_edges: vec![
                data("match", "matched", "message"),
                data("matched", "route", "condition"),
                data("match", "notify", "message"),
            ],
            titles: self.titles.clone(),
        })
    }

    pub(crate) fn from_flow(flow: &Flow) -> Option<Self> {
        let Node::Think { spec } = flow.nodes.get("match")? else {
            return None;
        };
        let filter: Self = serde_json::from_str(spec.task.strip_prefix(MATCH)?).ok()?;
        let mut expected = filter.flow().ok()?;
        expected.title.clone_from(&flow.title);
        (expected == *flow).then_some(filter)
    }

    pub(crate) fn description(&self) -> String {
        let field = match self.field {
            Field::SenderRole => "должность отправителя",
            Field::FromEmail => "адрес отправителя",
            Field::FromName => "имя отправителя",
        };
        format!(
            "Сразу показать письмо в чате, если {field} совпадает с «{}» (без учёта регистра).",
            self.equals.trim()
        )
    }
}

pub(crate) fn evaluate(req: &ThinkRequest) -> Option<Result<Value>> {
    let task = req.spec.task.as_str();
    if let Some(filter) = task.strip_prefix(MATCH) {
        return Some((|| {
            let filter: Filter = serde_json::from_str(filter)?;
            filter.validate()?;
            let Some(value @ Value::Record(event)) = req.inputs.get("event") else {
                return Err("expected mail event".into());
            };
            let text = |key: &str| match event.get(key) {
                Some(Value::Text(s)) => s.as_str(),
                _ => "",
            };
            let message = if filter.matches(value) {
                let clean = |key, max| {
                    text(key)
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(max)
                        .collect::<String>()
                };
                format!(
                    "Новое письмо от {}: {}",
                    clean("from_name", 160),
                    clean("subject", 320)
                )
            } else {
                String::new()
            };
            Ok(Value::Text(message))
        })());
    }
    match task {
        NONEMPTY => Some(match req.inputs.get("message") {
            Some(Value::Text(s)) => Ok(Value::Bool(!s.is_empty())),
            _ => Err("expected notification text".into()),
        }),
        IGNORE => Some(Ok(Value::Bool(false))),
        _ => None,
    }
}

pub(crate) struct Steps(pub Arc<dyn Think>);

impl Think for Steps {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        match evaluate(&request) {
            Some(result) => Box::pin(async move { result }),
            None => self.0.think(request),
        }
    }

    fn think_metered(
        &self,
        request: ThinkRequest,
    ) -> ContractFuture<'_, cynosure_contract::think::Metered> {
        match evaluate(&request) {
            Some(result) => Box::pin(async move {
                Ok(cynosure_contract::think::Metered {
                    value: result?,
                    usage: None,
                })
            }),
            None => self.0.think_metered(request),
        }
    }
}
