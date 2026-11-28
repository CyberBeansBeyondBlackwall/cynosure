use cynosure_contract::{
    chat::{ScenarioGraph, ScenarioRoute, ScenarioStep},
    flow::{ControlRoute, Flow, Node, Trigger},
    types::{DurationValue, Type},
};
use cynosure_flow_executor::checker::Effect;
use serde::Serialize;
use ts_rs::TS;

use super::*;

#[derive(Serialize, TS)]
pub struct ScenarioChange {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    pub revision: String,
    pub at_ms: String,
    pub latest: bool,
    pub viewed: bool,
    pub enabled: bool,
    pub action: ScenarioAction,
}

#[derive(Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioAction {
    Added,
    Edited,
    Disabled,
    Enabled,
}

#[derive(Serialize, TS)]
pub struct ScenarioDetail {
    pub current: ScenarioState,
    pub prior: Option<ScenarioState>,
    pub now_ms: String,
    pub runs: Vec<ScenarioRun>,
}

#[derive(Serialize, TS)]
pub struct ScenarioRun {
    pub id: String,
    pub commit: String,
    pub at: Option<String>,
    pub status: String,
}

#[derive(Serialize, TS)]
pub struct ScenarioState {
    pub enabled: bool,
    pub restore_commit: Option<String>,
    pub graph: Option<ScenarioGraph>,
}

// Display only structural data. Never send prompts, bindings, slot selectors,
// node IDs, or checker diagnostics to the browser from an approved document.
pub(crate) fn graph(
    checked: &CheckedFlow,
    prior: Option<&Flow>,
    meeting_clock_offset: i64,
) -> ScenarioGraph {
    let flow = &checked.flow;
    let join_approved_by_proposal = super::meeting::supports(flow);
    let ids: BTreeMap<_, _> = flow
        .nodes
        .keys()
        .enumerate()
        .map(|(i, id)| (id, i as u32))
        .collect();
    let mut routes = BTreeMap::<_, Vec<_>>::new();
    for (id, edge) in &flow.control_edges {
        let label = match &edge.route {
            ControlRoute::Next => None,
            ControlRoute::True => Some("Да".into()),
            ControlRoute::False => Some("Нет".into()),
            ControlRoute::Tag(tag) if tag == "yes" => Some("Да".into()),
            ControlRoute::Tag(tag) if tag == "no" => Some("Нет".into()),
            ControlRoute::Tag(tag) => Some(tag.clone()),
        };
        routes.entry(&edge.from).or_default().push(ScenarioRoute {
            to: ids[&edge.to],
            label,
            changed: prior.is_some_and(|old| old.control_edges.get(id) != Some(edge)),
        });
    }
    ScenarioGraph {
        trigger: match &flow.trigger {
            Trigger::Manual => "По запросу".into(),
            Trigger::PluginEvent { plugin, event }
                if plugin == crate::mail::PLUGIN && event == crate::mail::RECEIVED =>
            {
                "Приходит письмо".into()
            }
            Trigger::PluginEvent { plugin, event } => format!("{plugin} · {event}"),
            Trigger::Schedule {
                expression,
                time_zone,
            } => schedule_label(expression, time_zone),
            Trigger::Once {
                at, on_approval, ..
            } => {
                let time = chrono::DateTime::parse_from_rfc3339(at)
                    .expect("checked one-shot trigger time");
                if join_approved_by_proposal {
                    super::meeting::timing_label(time, meeting_clock_offset, *on_approval)
                } else {
                    format!("Один раз · {}", time.format("%d.%m.%Y в %H:%M (UTC%:z)"))
                }
            }
        },
        entry: ids[&flow.entry],
        steps: flow
            .nodes
            .iter()
            .map(|(id, node)| {
                let overview = &checked.nodes[id];
                let separate_approval =
                    overview.approval_required && !(join_approved_by_proposal && id == &flow.entry);
                let (kind, text) = describe(node, separate_approval);
                ScenarioStep {
                    kind: kind.into(),
                    terminal: matches!(node, Node::Finish).then_some(true),
                    text: flow.titles.get(id).cloned().or(text),
                    protected: overview.effect.and_then(category).map(Into::into),
                    changed: prior.is_some_and(|old| {
                        old.nodes.get(id) != Some(node)
                            || old.titles.get(id) != flow.titles.get(id)
                            || !old
                                .data_edges
                                .iter()
                                .filter(|e| e.to.node == *id)
                                .eq(flow.data_edges.iter().filter(|e| e.to.node == *id))
                    }),
                    routes: routes.remove(id).unwrap_or_default(),
                }
            })
            .collect(),
    }
}

fn schedule_label(expression: &str, time_zone: &str) -> String {
    if let Some(time) = super::mail_report::daily_time(expression) {
        return format!("Каждый день в {} · {time_zone}", time.format("%H:%M"));
    }
    format!("По расписанию {expression} · {time_zone}")
}

fn describe(node: &Node, approval: bool) -> (&'static str, Option<String>) {
    match node {
        Node::Think { spec } => (
            "Ассистент",
            Some(match &spec.response {
                Type::Bool => "Решаю: да или нет".into(),
                Type::Sum(variants) => format!(
                    "Выбираю: {}",
                    variants.keys().cloned().collect::<Vec<_>>().join(" или ")
                ),
                _ => "Готовлю ответ".into(),
            }),
        ),
        Node::Agent { .. } => ("Ассистент", Some("Исследую и готовлю результат".into())),
        Node::Finish => ("Конец", None),
        Node::Branch => ("Если", Some("Да или нет?".into())),
        Node::TagBranch { .. } => ("Если", Some("Какой вариант?".into())),
        Node::WaitForEvent { plugin, event } => {
            ("Пауза", Some(format!("Жду события «{plugin} · {event}»")))
        }
        Node::Timer { delay } => ("Пауза", Some(duration(delay))),
        Node::SlotRead { .. } => ("Действие", Some("Читаю правило".into())),
        Node::SlotWrite { .. } => ("Действие", Some("Запоминаю правило".into())),
        Node::Plugin { node, .. } => (
            if approval {
                "Ваше решение"
            } else {
                "Действие"
            },
            Some(format!("{} · {}", node.plugin, node.name)),
        ),
    }
}

// The four categories that always wait for the user, whatever the flow says.
fn category(effect: Effect) -> Option<&'static str> {
    match effect {
        Effect::Ordinary => None,
        Effect::MoneyOrBudget => Some("деньги и бюджет"),
        Effect::Personnel => Some("кадровые решения"),
        Effect::CustomerCommitment => Some("обязательства перед клиентом"),
        Effect::MailToLeadership => Some("письма руководству"),
    }
}

fn duration(delay: &DurationValue) -> String {
    let forms = match delay.unit.as_str() {
        "milliseconds" => ["миллисекунда", "миллисекунды", "миллисекунд"],
        "seconds" => ["секунда", "секунды", "секунд"],
        "minutes" => ["минута", "минуты", "минут"],
        "hours" => ["час", "часа", "часов"],
        unit => return format!("{} {unit}", delay.amount),
    };
    let Some(n) = delay.amount.as_u64() else {
        return format!("{} {}", delay.amount, forms[2]);
    };
    let form = match (n % 10, n % 100) {
        (1, r) if r != 11 => forms[0],
        (2..=4, r) if !(12..=14).contains(&r) => forms[1],
        _ => forms[2],
    };
    format!("{n} {form}")
}

impl UserHost {
    pub(crate) fn chat_scenarios(&self) -> Result<Vec<ScenarioChange>> {
        match &self.authored_workflows {
            Some(authored) => self.scenario_changes(&authored.config.actor),
            None => Ok(vec![]),
        }
    }

    pub(crate) fn scenario_changes(&self, actor: &str) -> Result<Vec<ScenarioChange>> {
        let Some(authored) = &self.authored_workflows else {
            return Ok(vec![]);
        };
        authored.authorize(actor)?;
        self.chat.scenario_changes(actor)
    }

    pub(crate) fn scenario_viewed(&self, actor: &str, revision: i64) -> Result<()> {
        self.authored()?.authorize(actor)?;
        self.chat.scenario_viewed(actor, revision)
    }

    pub(crate) fn scenario_detail(&self, actor: &str, revision: i64) -> Result<ScenarioDetail> {
        let authored = self.authored()?;
        authored.authorize(actor)?;
        let (current, prior) = self.chat.scenario_snapshots(actor, revision)?;
        let old = prior
            .as_ref()
            .and_then(|(_, snapshot)| serde_json::from_str::<Flow>(&snapshot.document).ok());
        let state =
            |(enabled, snapshot): (bool, WorkflowSnapshot), old: Option<&Flow>| ScenarioState {
                enabled,
                // Registrations can change or disappear. Keep history but don't
                // show an unchecked graph or an incorrect gate badge in that case.
                restore_commit: (!enabled
                    && serde_json::from_str::<Flow>(&snapshot.document)
                        .is_ok_and(|flow| !matches!(flow.trigger, Trigger::Once { .. })))
                .then(|| snapshot.version.commit.clone()),
                graph: authored
                    .check(&snapshot)
                    .ok()
                    .map(|checked| graph(&checked, old, self.clock.offset_ms())),
            };
        let runs = self.chat.scenario_runs(actor, &current.1.version.name)?;
        Ok(ScenarioDetail {
            runs,
            current: state(current, old.as_ref()),
            prior: prior.map(|prior| state(prior, None)),
            now_ms: self.clock.now_ms().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use cynosure_contract::{
        approval::CapabilityApproval,
        plugin::{NodeKey, NodeRegistration, PluginRegistration},
    };
    use cynosure_flow_executor::checker::{Capability, Registry, check_json};

    use super::*;

    fn registry() -> Registry {
        let key = NodeKey {
            plugin: "fixture".into(),
            name: "confirm".into(),
        };
        let mut registry = Registry::default();
        registry.plugins.insert(
            "fixture".into(),
            PluginRegistration {
                plugin: "fixture".into(),
                nodes: vec![NodeRegistration {
                    key: key.clone(),
                    inputs: Default::default(),
                    outputs: Default::default(),
                    slot_requirements: vec![],
                    approval: CapabilityApproval::Required,
                }],
                events: Default::default(),
            },
        );
        registry.capabilities.insert(
            key,
            Capability {
                effect: Effect::CustomerCommitment,
                approval_supported: true,
                slot_command_supported: false,
                wait: None,
            },
        );
        registry
    }

    // Synthetic: a yes/no choice, a retry loop through a timer, and a
    // protected customer action behind a tag branch.
    fn document(delay: u32) -> String {
        serde_json::json!({
            "trigger": {"kind":"manual"}, "entry":"choose",
            "nodes": {
                "choose":{"kind":"think","spec":{"task":"Synthetic private prompt","inputs":{},"response":{"kind":"bool"}},"title":"Смотрю, ответил ли клиент"},
                "check":{"kind":"branch","title":"Клиент ответил?"},
                "classify":{"kind":"think","spec":{"task":"Synthetic prompt","inputs":{},"response":{"kind":"sum","data":{"confirm":null,"wait":null}}},"title":"Понимаю, согласен ли он"},
                "category":{"kind":"tag_branch","variants":{"confirm":null,"wait":null}},
                "confirm":{"kind":"plugin","node":{"plugin":"fixture","name":"confirm"},"add_approval":false,"title":"Подтверждаю клиенту срок"},
                "wait":{"kind":"timer","delay":{"amount":delay,"unit":"minutes"}}
            },
            "control_edges": {
                "a":{"from":"choose","to":"check","route":"next"},
                "b":{"from":"check","to":"classify","route":"true"},
                "c":{"from":"check","to":"wait","route":"false"},
                "d":{"from":"wait","to":"choose","route":"next"},
                "e":{"from":"classify","to":"category","route":"next"},
                "f":{"from":"category","to":"confirm","route":{"tag":"confirm"}},
                "g":{"from":"category","to":"wait","route":{"tag":"wait"}}
            },
            "data_edges":[{"from":{"node":"choose","port":"result"},"to":{"node":"check","port":"condition"}},
                {"from":{"node":"classify","port":"result"},"to":{"node":"category","port":"condition"}}]
        })
        .to_string()
    }

    #[test]
    fn graph_from_workflow_json_keeps_cycles_and_protected_steps_without_prompts() {
        let registry = registry();
        let old = check_json(&document(1), &registry).unwrap().flow;
        let shown = graph(&check_json(&document(2), &registry).unwrap(), Some(&old), 0);
        let step = |text: &str| {
            shown
                .steps
                .iter()
                .position(|s| s.text.as_deref() == Some(text))
                .unwrap_or_else(|| panic!("missing step {text}"))
        };
        let choose = step("Смотрю, ответил ли клиент");
        // Untitled steps keep the generic structural text.
        step("Какой вариант?");
        let wait = step("2 минуты");
        assert_eq!(shown.entry as usize, choose);
        assert_eq!(shown.trigger, "По запросу");
        // The cycle stays an edge back to the start; the layout draws it as ↺.
        assert_eq!(shown.steps[wait].kind, "Пауза");
        assert_eq!(shown.steps[wait].routes[0].to as usize, choose);
        let confirm = &shown.steps[step("Подтверждаю клиенту срок")];
        assert_eq!(confirm.kind, "Ваше решение");
        assert_eq!(
            confirm.protected.as_deref(),
            Some("обязательства перед клиентом")
        );
        assert_eq!(
            shown.steps.iter().filter(|s| s.protected.is_some()).count(),
            1
        );
        let labels: Vec<_> = shown
            .steps
            .iter()
            .flat_map(|s| s.routes.iter().filter_map(|r| r.label.clone()))
            .collect();
        assert_eq!(labels, ["confirm", "wait", "Да", "Нет"]);
        // Only the edited timer is marked, not the whole scheme.
        let changed: Vec<_> = shown.steps.iter().filter(|s| s.changed).collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].text.as_deref(), Some("2 минуты"));
        let json = serde_json::to_string(&shown).unwrap();
        assert!(!json.contains("Synthetic") && !json.contains("\"choose\""));
    }
}
