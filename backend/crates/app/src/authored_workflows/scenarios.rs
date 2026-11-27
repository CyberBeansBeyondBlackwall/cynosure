use cynosure_contract::flow::{ControlRoute, Flow, Node, Trigger};
use serde::Serialize;
use ts_rs::TS;

use super::*;

#[derive(Serialize, TS)]
pub struct ScenarioChange {
    pub name: String,
    pub revision: String,
    pub at_ms: String,
    pub latest: bool,
    pub viewed: bool,
    pub enabled: bool,
}

#[derive(Serialize, TS)]
pub struct ScenarioDetail {
    pub current: ScenarioState,
    pub prior: Option<ScenarioState>,
    pub now_ms: String,
}

#[derive(Serialize, TS)]
pub struct ScenarioState {
    pub enabled: bool,
    pub graph: Option<ScenarioGraph>,
}

#[derive(Serialize, TS)]
pub struct ScenarioGraph {
    pub trigger: String,
    pub entry: u32,
    pub steps: Vec<ScenarioStep>,
}

#[derive(Serialize, TS)]
pub struct ScenarioStep {
    pub kind: String,
    pub action: Option<String>,
    pub approval: bool,
    pub changed: bool,
    pub routes: Vec<ScenarioRoute>,
}

#[derive(Serialize, TS)]
pub struct ScenarioRoute {
    pub to: u32,
    pub label: Option<String>,
    pub changed: bool,
}

// Display only structural data. Never send prompts, bindings, slot selectors,
// node IDs, or checker diagnostics to the browser from an approved document.
fn graph(checked: CheckedFlow, prior: Option<&Flow>) -> ScenarioGraph {
    let flow = checked.flow;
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
            Trigger::PluginEvent { plugin, event } => format!("{plugin} · {event}"),
            Trigger::Schedule { .. } => "По расписанию".into(),
        },
        entry: ids[&flow.entry],
        steps: flow
            .nodes
            .iter()
            .map(|(id, node)| {
                let approval = checked.nodes[id].approval_required;
                let (kind, action) = match node {
                    Node::Think { .. } => ("Ассистент", None),
                    Node::Branch | Node::TagBranch { .. } => ("Если", None),
                    Node::WaitForEvent { .. } | Node::Timer { .. } => ("Пауза", None),
                    Node::SlotRead { .. } => ("Действие", Some("Прочитать правило".into())),
                    Node::SlotWrite { .. } => ("Действие", Some("Сохранить правило".into())),
                    Node::Plugin { node, .. } => (
                        if approval {
                            "Ваше решение"
                        } else {
                            "Действие"
                        },
                        Some(format!("{} · {}", node.plugin, node.name)),
                    ),
                };
                ScenarioStep {
                    kind: kind.into(),
                    action,
                    approval,
                    changed: prior.is_some_and(|old| {
                        old.nodes.get(id) != Some(node)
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

impl UserHost {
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
                graph: authored
                    .check(&snapshot)
                    .ok()
                    .map(|checked| graph(checked, old)),
            };
        Ok(ScenarioDetail {
            current: state(current, old.as_ref()),
            prior: prior.map(|prior| state(prior, None)),
            now_ms: self.clock.now_ms().to_string(),
        })
    }
}
