//! Pure admission for authored workflows. Do not construct the registry from
//! a workflow, model output or frontend request. See the crate README for usage.
mod json;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cynosure_base_types::{ComponentCatalog, SlotResolution, parse_schedule_cron, timer_delay_ms};
use cynosure_contract::{
    flow::{Flow, Node, SlotNameOverride, Trigger},
    plugin::{NodeKey, PluginRegistration},
    slot::{SlotSelector, Slots},
    types::{Ports, Type},
};
use serde::{Deserialize, Serialize};

use crate::{
    graph::{self, Graph, PortTable},
    plan::Plan,
};

pub use json::check_json;

/// Registered and reviewed capabilities only; absence from `capabilities`
/// means the plugin node is not available to authors, even if registered.
#[derive(Default)]
pub struct Registry {
    pub plugins: BTreeMap<String, PluginRegistration>,
    pub components: ComponentCatalog,
    pub capabilities: HashMap<NodeKey, Capability>,
    /// Facts for this exact candidate under a trusted snapshot; do not carry
    /// origin-indexed facts across edits to a graph. Runtime always rechecks.
    pub slot_facts: BTreeMap<EntitySource, Slots>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Ordinary,
    MoneyOrBudget,
    Personnel,
    CustomerCommitment,
    MailToLeadership,
}

/// Host assertions about the installed handler, not flow metadata. An action
/// that can produce a protected effect on *any* input needs protected policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    pub effect: Effect,
    /// Host can freeze the actual command and present the bound approval.
    pub approval_supported: bool,
    /// Host can prepare the command using resolved slots and freeze its target.
    pub slot_command_supported: bool,
    /// Handler necessarily suspends for an actual human reply/event/positive
    /// timer before continuing, not just an ordinary asynchronous result.
    pub wait: Option<WaitKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    HumanReply,
    Event,
    Timer,
}

/// Complete slot facts guaranteed for all entity values at this origin, for
/// this flow under the caller's snapshot. Do not supply facts about one example
/// when the port could emit another entity. Absence means unknown, not empty.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntitySource {
    Manual { port: String },
    Once { port: String },
    Event { plugin: String, event: String },
    Output { node: String, port: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Schema,
    Limit,
    UnknownNode,
    UnknownEvent,
    InvalidSchedule,
    InvalidTimer,
    InvalidRoute,
    MissingRoutes,
    TriggerInputs,
    UnknownPort,
    TypeMismatch,
    UnusedDataEdge,
    UnavailableOutput,
    DuplicateBinding,
    MissingBinding,
    InvalidSlot,
    UnmetSlot,
    UnsupportedCapability,
    ApprovalRequired,
    Unreachable,
    NoTerminalPath,
    WaitFreeCycle,
    /// A node title is blank, multi-line, too long or contains markup.
    InvalidTitle,
}

/// The first actionable error, in deterministic order. Pointer is RFC 6901
/// (empty for the document root); absent fields may be referenced by pointer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: Code,
    pub node: Option<String>,
    pub field: Option<String>,
    pub pointer: String,
    pub message: Box<str>,
    pub hint: Option<String>,
}

pub(crate) fn at(
    code: Code,
    node: Option<&str>,
    path: &[&str],
    message: impl Into<String>,
) -> Diagnostic {
    let pointer = path
        .iter()
        .map(|p| format!("/{}", p.replace('~', "~0").replace('/', "~1")))
        .collect();
    Diagnostic {
        code,
        node: node.map(str::to_owned),
        field: path.last().map(|p| (*p).into()),
        pointer,
        message: message.into().into_boxed_str(),
        hint: None,
    }
}

// Titles are shown to the user as is, so they must be plain short text.
fn check_titles(flow: &Flow) -> Result<(), Diagnostic> {
    for (id, title) in &flow.titles {
        if !flow.nodes.contains_key(id) {
            return Err(node_at(
                Code::UnknownNode,
                id,
                &["title"],
                "a title names a node that is not in the flow",
            ));
        }
        let text = title.trim();
        let problem = if text.is_empty() {
            "expected a non-empty title"
        } else if title.chars().any(char::is_control) {
            "expected a single-line title"
        } else if text.chars().count() > MAX_TITLE_CHARS {
            "expected at most 60 characters"
        } else if markup(text) {
            "expected plain text without markup or links"
        } else {
            continue;
        };
        let mut err = node_at(Code::InvalidTitle, id, &["title"], problem);
        err.hint = Some(
            "Name the step in a few plain words in the user's language, e.g. «Напоминаю владельцу»."
                .into(),
        );
        return Err(err);
    }
    Ok(())
}

fn markup(text: &str) -> bool {
    text.contains(['<', '>', '`', '*', '_', '#', '[', ']', '|'])
        || text.contains("://")
        || text.starts_with(['-', '+'])
}

pub(crate) fn node_at(
    code: Code,
    node: &str,
    fields: &[&str],
    message: impl Into<String>,
) -> Diagnostic {
    let mut path = vec!["nodes", node];
    path.extend(fields);
    let mut err = at(code, Some(node), &path, message);
    err.field = fields.last().map(|p| (*p).into());
    err
}

#[derive(Debug, Serialize)]
pub struct NodeOverview {
    pub inputs: Ports,
    pub outputs: Ports,
    pub approval_required: bool,
    pub effect: Option<Effect>,
    pub waits_for: Option<WaitKind>,
    pub terminal: bool,
}

#[derive(Debug, Serialize)]
pub struct DeferredSlotCheck {
    pub node: String,
    pub input: String,
    pub source: EntitySource,
    pub selector: SlotSelector,
    /// For a read, absence is OK but ambiguity and invalid values are not.
    pub required: bool,
}

/// Inert checked flow and display data. Not a permission or a runtime plan.
#[derive(Debug, Serialize)]
pub struct CheckedFlow {
    pub flow: Flow,
    pub nodes: BTreeMap<String, NodeOverview>,
    /// Schema for a plugin event trigger; manual starts use entry `inputs`.
    pub trigger_event_schema: Option<Type>,
    pub deferred_slot_checks: Vec<DeferredSlotCheck>,
}

const MAX_NODES: usize = 256;
/// A title is one short phone line in the scenario graph.
const MAX_TITLE_CHARS: usize = 60;
const MAX_EDGES: usize = 2048;

/// Check typed in-memory flow data. Use `check_json` for untrusted documents;
/// serde-decoding beforehand would erase duplicate/ignored fields.
pub fn check_flow(flow: Flow, registry: &Registry) -> Result<CheckedFlow, Diagnostic> {
    for (field, count, max) in [
        ("nodes", flow.nodes.len(), MAX_NODES),
        ("control_edges", flow.control_edges.len(), MAX_EDGES),
        ("data_edges", flow.data_edges.len(), MAX_EDGES),
    ] {
        if count > max {
            return Err(at(
                Code::Limit,
                None,
                &[field],
                format!("maximum {max} entries"),
            ));
        }
    }
    check_titles(&flow)?;
    let mut plan = Plan {
        flow,
        catalog: BTreeMap::new(),
        slot_schemas: BTreeMap::new(),
    };
    let event = match &plan.flow.trigger {
        Trigger::Manual => None,
        Trigger::Schedule {
            expression,
            time_zone,
        } => {
            parse_schedule_cron(expression)
                .map_err(|e| at(Code::InvalidSchedule, None, &["trigger", "expression"], e))?;
            time_zone.parse::<chrono_tz::Tz>().map_err(|_| {
                at(
                    Code::InvalidSchedule,
                    None,
                    &["trigger", "time_zone"],
                    "expected an IANA time zone (e.g. Europe/Paris)",
                )
            })?;
            None
        }
        Trigger::Once { at: time, .. } => {
            if !cynosure_base_types::timestamp_is_valid(time) {
                return Err(at(
                    Code::InvalidSchedule,
                    None,
                    &["trigger", "at"],
                    "expected an RFC 3339 time with an offset",
                ));
            }
            None
        }
        Trigger::PluginEvent { plugin, event } => {
            Some(resolve_event(registry, None, plugin, event)?.clone())
        }
    };
    let mut requirements = BTreeMap::new();
    let mut nodes = BTreeMap::new();
    let mut ports = PortTable::new();
    let flow = &plan.flow;
    for (id, node) in &flow.nodes {
        let (mut approval_required, mut effect, mut waits_for) = (false, None, None);
        match node {
            Node::Agent {
                instruction,
                output_schema,
                ..
            } => {
                if !cynosure_contract::think::valid_agent_instruction(instruction) {
                    return Err(node_at(
                        Code::Schema,
                        id,
                        &["instruction"],
                        "give a nonempty instruction or criterion of at most 2000 characters",
                    ));
                }
                check_agent_schema(id, output_schema)?;
            }
            Node::Timer { delay } => {
                let ms = timer_delay_ms(delay).map_err(|e| {
                    let field = if e == "unsupported timer unit" {
                        "unit"
                    } else {
                        "amount"
                    };
                    node_at(Code::InvalidTimer, id, &["delay", field], e)
                })?;
                if ms > 0 {
                    waits_for = Some(WaitKind::Timer);
                }
            }
            Node::WaitForEvent { plugin, event } => {
                resolve_event(registry, Some(id), plugin, event)?;
                install_plugin(&mut plan.catalog, registry, plugin);
                waits_for = Some(WaitKind::Event);
            }
            Node::SlotRead { spec } => {
                let schema = registry
                    .components
                    .slot_schema(&spec.selector.type_id)
                    .map_err(|e| {
                        node_at(
                            Code::InvalidSlot,
                            id,
                            &["spec", "selector", "type_id"],
                            e.to_string(),
                        )
                    })?;
                if schema != spec.value_schema {
                    return Err(node_at(
                        Code::InvalidSlot,
                        id,
                        &["spec", "value_schema"],
                        "declared schema differs from the registered slot schema",
                    ));
                }
                plan.slot_schemas
                    .insert(spec.selector.type_id.clone(), schema);
            }
            Node::SlotWrite { .. } => {
                return Err(node_at(
                    Code::UnsupportedCapability,
                    id,
                    &["kind"],
                    "core slot writes have no reviewed authoring policy",
                ));
            }
            Node::Plugin {
                node: key,
                add_approval,
                overrides,
            } => {
                let (reg, meta) = check_capability(id, key, *add_approval, registry)?;
                approval_required = reg.approval.requires_approval(*add_approval);
                effect = Some(meta.effect);
                waits_for = if approval_required {
                    Some(WaitKind::HumanReply)
                } else {
                    meta.wait
                };
                check_overrides(id, overrides, reg)?;
                for req in &reg.slot_requirements {
                    registry
                        .components
                        .validate_slot_requirement(&reg.inputs, req)
                        .map_err(|e| node_at(Code::InvalidSlot, id, &["node"], e.to_string()))?;
                    let schema = registry
                        .components
                        .slot_schema(&req.type_id)
                        .expect("validated requirement");
                    plan.slot_schemas.insert(req.type_id.clone(), schema);
                }
                install_plugin(&mut plan.catalog, registry, &key.plugin);
            }
            _ => {}
        }
        nodes.insert(id.clone(), (approval_required, effect, waits_for));
    }
    for (id, node) in &flow.nodes {
        ports.insert(
            id.as_str(),
            plan.ports(node)
                .map_err(|e| node_at(Code::Schema, id, &["kind"], e.to_string()))?,
        );
        let selectors = if let Node::SlotRead { spec } = node {
            vec![("entity".into(), spec.selector.clone())]
        } else {
            plan.selectors(node)
                .map_err(|e| node_at(Code::InvalidSlot, id, &["node"], e.to_string()))?
        };
        requirements.insert(id.as_str(), selectors);
    }
    let graph = graph::validate(flow, &ports, event.as_ref())?;
    let waits: BTreeSet<_> = nodes
        .iter()
        .filter_map(|(id, (_, _, wait))| wait.is_some().then_some(id.as_str()))
        .collect();
    check_progress(&graph, &waits)?;
    let deferred_slot_checks = check_slot_facts(flow, registry, &requirements)?;
    let nodes = nodes
        .into_iter()
        .map(|(id, (approval_required, effect, waits_for))| {
            let (inputs, outputs) = ports.remove(id.as_str()).expect("known node");
            let terminal = graph.next[id.as_str()].is_empty();
            (
                id,
                NodeOverview {
                    inputs,
                    outputs,
                    approval_required,
                    effect,
                    waits_for,
                    terminal,
                },
            )
        })
        .collect();
    Ok(CheckedFlow {
        flow: plan.flow,
        nodes,
        trigger_event_schema: event,
        deferred_slot_checks,
    })
}

pub(crate) fn check_agent_schema(id: &str, schema: &Type) -> Result<(), Diagnostic> {
    fn validate(
        id: &str,
        schema: &Type,
        path: &mut Vec<String>,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        let problem = if depth >= 32 {
            Some("output schema is nested more than 32 levels")
        } else if matches!(schema, Type::Sum(variants) if variants.is_empty()) {
            Some("an enum must declare at least one variant")
        } else {
            None
        };
        if let Some(message) = problem {
            let fields: Vec<_> = path.iter().map(String::as_str).collect();
            return Err(node_at(Code::Schema, id, &fields, message));
        }
        let mut child = |key: Option<String>, ty: &Type| {
            let parent = path.len();
            path.push("data".into());
            path.extend(key);
            let result = validate(id, ty, path, depth + 1);
            path.truncate(parent);
            result
        };
        match schema {
            Type::Record(fields) => {
                for (name, ty) in fields {
                    child(Some(name.clone()), ty)?;
                }
            }
            Type::Sum(variants) => {
                for (name, ty) in variants {
                    if let Some(ty) = ty {
                        child(Some(name.clone()), ty)?;
                    }
                }
            }
            Type::Tuple(items) => {
                for (index, ty) in items.iter().enumerate() {
                    child(Some(index.to_string()), ty)?;
                }
            }
            Type::List(ty) | Type::Optional(ty) => child(None, ty)?,
            _ => {}
        }
        Ok(())
    }
    validate(id, schema, &mut vec!["output_schema".into()], 0)
}

fn install_plugin(
    catalog: &mut BTreeMap<String, PluginRegistration>,
    registry: &Registry,
    plugin: &str,
) {
    catalog
        .entry(plugin.into())
        .or_insert_with(|| registry.plugins[plugin].clone());
}

fn resolve_event<'a>(
    registry: &'a Registry,
    id: Option<&str>,
    plugin: &str,
    event: &str,
) -> Result<&'a Type, Diagnostic> {
    let reg = registry
        .plugins
        .get(plugin)
        .filter(|reg| reg.plugin == plugin);
    if !event.is_empty()
        && !event.chars().any(|c| c.is_whitespace() || c.is_control())
        && let Some(schema) = reg.and_then(|reg| reg.events.get(event))
    {
        return Ok(schema);
    }
    let field = if reg.is_some() { "event" } else { "plugin" };
    let message = format!("unregistered or invalid event {plugin:?}/{event:?}");
    let mut err = match id {
        Some(id) => node_at(Code::UnknownEvent, id, &[field], message),
        None => at(Code::UnknownEvent, None, &["trigger", field], message),
    };
    if let Some(reg) = reg {
        err.hint = Some(format!(
            "Registered events: {:?}",
            reg.events.keys().collect::<Vec<_>>()
        ));
    }
    Err(err)
}

fn check_capability<'a>(
    id: &str,
    key: &NodeKey,
    add_approval: bool,
    registry: &'a Registry,
) -> Result<(&'a cynosure_contract::plugin::NodeRegistration, Capability), Diagnostic> {
    let plugin = registry
        .plugins
        .get(&key.plugin)
        .filter(|reg| reg.plugin == key.plugin);
    let mut matches = plugin
        .into_iter()
        .flat_map(|reg| &reg.nodes)
        .filter(|reg| reg.key == *key);
    let reg = matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(|| {
            let field = if plugin.is_some() { "name" } else { "plugin" };
            node_at(
                Code::UnknownNode,
                id,
                &["node", field],
                format!("no unique registered capability {key:?}"),
            )
        })?;
    let meta = registry.capabilities.get(key).copied().ok_or_else(|| {
        node_at(
            Code::UnsupportedCapability,
            id,
            &["node"],
            "capability has no reviewed authoring policy",
        )
    })?;
    if meta.effect != Effect::Ordinary && !reg.approval.requires_approval(false) {
        return Err(node_at(
            Code::ApprovalRequired,
            id,
            &["node"],
            format!(
                "{:?} requires an invocation gate in the trusted registration",
                meta.effect
            ),
        ));
    }
    if reg.approval.requires_approval(add_approval) && !meta.approval_supported {
        return Err(node_at(
            Code::UnsupportedCapability,
            id,
            &[if add_approval && !reg.approval.requires_approval(false) {
                "add_approval"
            } else {
                "node"
            }],
            "host cannot guarantee a bound approval for this capability",
        ));
    }
    if !reg.slot_requirements.is_empty() && !meta.slot_command_supported {
        return Err(node_at(
            Code::UnsupportedCapability,
            id,
            &["node"],
            "host cannot prepare this slot-backed command",
        ));
    }
    Ok((reg, meta))
}

fn check_overrides(
    id: &str,
    overrides: &[SlotNameOverride],
    reg: &cynosure_contract::plugin::NodeRegistration,
) -> Result<(), Diagnostic> {
    let mut seen = BTreeSet::new();
    for req in &reg.slot_requirements {
        if !seen.insert((&req.input, &req.type_id)) {
            return Err(node_at(
                Code::InvalidSlot,
                id,
                &["node"],
                "registration repeats a slot requirement",
            ));
        }
    }
    for (i, item) in overrides.iter().enumerate() {
        let pair = (&item.input, &item.type_id);
        if !seen.contains(&pair) {
            let field = if reg
                .slot_requirements
                .iter()
                .any(|req| req.input == item.input)
            {
                "type_id"
            } else {
                "input"
            };
            return Err(node_at(
                Code::InvalidSlot,
                id,
                &["overrides", &i.to_string(), field],
                "override does not name a registered input/type requirement",
            ));
        }
        if overrides[..i]
            .iter()
            .any(|prev| prev.input == item.input && prev.type_id == item.type_id)
        {
            return Err(node_at(
                Code::InvalidSlot,
                id,
                &["overrides", &i.to_string()],
                "duplicate slot override",
            ));
        }
    }
    Ok(())
}

fn check_progress(graph: &Graph<'_>, waits: &BTreeSet<&str>) -> Result<(), Diagnostic> {
    // Strip all guaranteed waits, then topologically remove what remains.
    // Inspecting SCCs for *a* wait would miss a hot subcycle inside an SCC.
    let mut degrees: BTreeMap<_, _> = graph
        .previous
        .iter()
        .filter(|(id, _)| !waits.contains(*id))
        .map(|(&id, from)| (id, from.iter().filter(|src| !waits.contains(*src)).count()))
        .collect();
    let mut ready: Vec<_> = degrees
        .iter()
        .filter_map(|(&id, &n)| (n == 0).then_some(id))
        .collect();
    while let Some(id) = ready.pop() {
        degrees.remove(id);
        for target in &graph.next[id] {
            if let Some(n) = degrees.get_mut(target) {
                *n -= 1;
                if *n == 0 {
                    ready.push(target);
                }
            }
        }
    }
    if let Some(&root) = degrees.keys().next() {
        // A residual node may only be downstream from a cycle. Follow residual
        // predecessors to report a node that is actually on one.
        let mut id = root;
        let mut seen = BTreeSet::new();
        while seen.insert(id) {
            id = graph.previous[id]
                .iter()
                .find(|src| degrees.contains_key(*src))
                .expect("residual predecessor");
        }
        let mut err = node_at(
            Code::WaitFreeCycle,
            id,
            &[],
            "cycle can repeat without a guaranteed wait",
        );
        err.hint = Some("Ensure every loop path passes through a positive timer, event wait, or real human wait".into());
        return Err(err);
    }
    let terminals = graph
        .next
        .iter()
        .filter_map(|(&id, next)| next.is_empty().then_some(id));
    let can_end = graph::visit(&graph.previous, terminals);
    if let Some(id) = graph.next.keys().find(|id| !can_end.contains(*id)) {
        return Err(node_at(
            Code::NoTerminalPath,
            id,
            &[],
            "node has no control path to successful completion",
        ));
    }
    Ok(())
}

fn check_slot_facts(
    flow: &Flow,
    registry: &Registry,
    requirements: &BTreeMap<&str, Vec<(String, SlotSelector)>>,
) -> Result<Vec<DeferredSlotCheck>, Diagnostic> {
    let mut deferred = Vec::new();
    for (&node, selectors) in requirements {
        for (input, selector) in selectors {
            let required = !matches!(flow.nodes[node], Node::SlotRead { .. });
            let check = |source| DeferredSlotCheck {
                node: node.into(),
                input: input.clone(),
                source,
                selector: selector.clone(),
                required,
            };
            if node == flow.entry {
                let source = match &flow.trigger {
                    Trigger::Manual => EntitySource::Manual {
                        port: input.clone(),
                    },
                    Trigger::Once { .. } => EntitySource::Once {
                        port: input.clone(),
                    },
                    Trigger::PluginEvent { plugin, event } => EntitySource::Event {
                        plugin: plugin.clone(),
                        event: event.clone(),
                    },
                    Trigger::Schedule { .. } => unreachable!("validated entry inputs"),
                };
                let field = if matches!(flow.trigger, Trigger::Manual) {
                    "entry"
                } else {
                    "trigger"
                };
                check_slot_fact(registry, &mut deferred, check(source), &[field])?;
            }
            // Graph validation has established that each of these binds at
            // least one real activation, and every arrival has one binding.
            for (i, data) in flow
                .data_edges
                .iter()
                .enumerate()
                .filter(|(_, d)| d.to.node == node && d.to.port == *input)
            {
                let source = EntitySource::Output {
                    node: data.from.node.clone(),
                    port: data.from.port.clone(),
                };
                check_slot_fact(
                    registry,
                    &mut deferred,
                    check(source),
                    &["data_edges", &i.to_string(), "to", "port"],
                )?;
            }
        }
    }
    Ok(deferred)
}

fn check_slot_fact(
    registry: &Registry,
    deferred: &mut Vec<DeferredSlotCheck>,
    check: DeferredSlotCheck,
    path: &[&str],
) -> Result<(), Diagnostic> {
    let Some(slots) = registry.slot_facts.get(&check.source) else {
        deferred.push(check);
        return Ok(());
    };
    let resolution = registry.components.resolve_slot(slots, &check.selector);
    if matches!(resolution, Ok(SlotResolution::Unique { .. }))
        || (!check.required && matches!(resolution, Ok(SlotResolution::Missing)))
    {
        return Ok(());
    }
    let mut err = at(
        Code::UnmetSlot,
        Some(&check.node),
        path,
        format!(
            "known entity slots do not satisfy {:?} / {}",
            check.input, check.selector.type_id
        ),
    );
    err.hint = match resolution {
        Ok(SlotResolution::Ambiguous(names)) => Some(format!(
            "Choose a slot name from {:?}",
            names.iter().map(|n| n.as_str()).collect::<Vec<_>>()
        )),
        Ok(_) => Some("Bind an entity with the required nominal slot and name".into()),
        Err(e) => Some(e.to_string()),
    };
    Err(err)
}
