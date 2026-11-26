use std::collections::{BTreeMap, BTreeSet};

use cynosure_contract::{
    flow::{ControlRoute, Flow, Node, SlotNameOverride, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::{SlotRequirement, SlotSelector, SlotTypeId, SlotWriteSpec},
    types::{Ports, Type, Value},
};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, Semantics, invalid};

pub(crate) type Catalog = BTreeMap<String, PluginRegistration>;
pub(crate) type Requirements = BTreeMap<String, BTreeMap<String, Vec<SlotRequirement>>>;

#[derive(Serialize, Deserialize)]
pub(crate) struct Plan {
    pub flow: Flow,
    pub catalog: Catalog,
    #[serde(default)]
    pub requirements: Requirements,
    #[serde(default)]
    pub slot_schemas: BTreeMap<SlotTypeId, Type>,
}

impl Plan {
    pub fn compile(
        flow: Flow,
        catalog: &Catalog,
        requirements: &Requirements,
        semantics: &dyn Semantics,
    ) -> Result<Self> {
        let mut selected = Catalog::new();
        for plugin in flow
            .nodes
            .values()
            .filter_map(|node| match node {
                Node::Plugin { node, .. } | Node::PluginWithSlots { node, .. } => {
                    Some(&node.plugin)
                }
                Node::WaitForEvent { plugin, .. } => Some(plugin),
                _ => None,
            })
            .chain(match &flow.trigger {
                Trigger::PluginEvent { plugin, .. } => Some(plugin),
                _ => None,
            })
        {
            let registration = catalog
                .get(plugin)
                .ok_or_else(|| invalid(format!("unknown plugin {plugin}")))?;
            selected.insert(plugin.clone(), registration.clone());
        }
        let mut plan = Self {
            flow,
            requirements: selected
                .keys()
                .filter_map(|plugin| {
                    requirements
                        .get(plugin)
                        .map(|reqs| (plugin.clone(), reqs.clone()))
                })
                .collect(),
            catalog: selected,
            slot_schemas: BTreeMap::new(),
        };
        let mut ids = BTreeSet::new();
        for node in plan.flow.nodes.values() {
            match node {
                Node::SlotRead { spec } => {
                    ids.insert(spec.selector.type_id.clone());
                }
                Node::SlotWrite {
                    spec: SlotWriteSpec::Set { type_id, .. } | SlotWriteSpec::Remove { type_id, .. },
                } => {
                    ids.insert(type_id.clone());
                }
                _ => ids.extend(
                    plan.selectors(node)?
                        .into_iter()
                        .map(|(_, selector)| selector.type_id),
                ),
            }
        }
        for id in ids {
            let schema = semantics.slot_schema(&id).map_err(Error::Slot)?;
            plan.slot_schemas.insert(id, schema);
        }
        plan.validate_graph(semantics)?;
        semantics
            .validate_flow(&plan.flow, &plan.catalog)
            .map_err(Error::Validation)?;
        Ok(plan)
    }

    pub fn registration(&self, key: &NodeKey) -> Result<&NodeRegistration> {
        self.catalog[&key.plugin]
            .nodes
            .iter()
            .find(|node| node.key == *key)
            .ok_or_else(|| invalid(format!("unknown capability {key:?}")))
    }

    pub fn event(&self, plugin: &str, event: &str) -> Result<&Type> {
        self.catalog[plugin]
            .events
            .get(event)
            .ok_or_else(|| invalid(format!("unknown event {plugin}/{event}")))
    }

    pub fn selectors(&self, node: &Node) -> Result<Vec<(String, SlotSelector)>> {
        let (key, overrides): (_, &[SlotNameOverride]) = match node {
            Node::Plugin { node, .. } => (node, &[]),
            Node::PluginWithSlots {
                node, overrides, ..
            } => (node, overrides),
            _ => return Ok(vec![]),
        };
        let declared = self
            .requirements
            .get(&key.plugin)
            .and_then(|p| p.get(&key.name))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut names = BTreeMap::new();
        for entry in overrides {
            if !declared
                .iter()
                .any(|req| req.input == entry.input && req.type_id == entry.type_id)
            {
                return Err(invalid(format!(
                    "undeclared slot override on {} for {}",
                    entry.input, entry.type_id
                )));
            }
            if names
                .insert((&entry.input, &entry.type_id), entry.name.clone())
                .is_some()
            {
                return Err(invalid("duplicate slot override"));
            }
        }
        Ok(declared
            .iter()
            .map(|req| {
                (
                    req.input.clone(),
                    req.selector(names.remove(&(&req.input, &req.type_id))),
                )
            })
            .collect())
    }

    pub fn slot_schema(&self, id: &SlotTypeId) -> Result<&Type> {
        self.slot_schemas
            .get(id)
            .ok_or(Error::Invariant("slot schema not in plan"))
    }

    pub fn ports(&self, node: &Node) -> Result<(Ports, Ports)> {
        let empty = Ports::new;
        let one = |name: &str, schema| Ports::from([(name.into(), schema)]);
        Ok(match node {
            Node::Think { spec } => (spec.inputs.clone(), one("result", spec.response.clone())),
            Node::MemoryWrite { spec } => (spec.inputs(), one("event", Type::Number)),
            Node::SlotRead { spec } => {
                if self.slot_schema(&spec.selector.type_id)? != &spec.value_schema {
                    return Err(Error::Slot(crate::SlotLookupError::Invalid(format!(
                        "declared read schema differs from slot type {}",
                        spec.selector.type_id
                    ))));
                }
                (spec.inputs(), spec.outputs())
            }
            Node::SlotWrite { spec } => {
                let mut inputs = one("source", Type::Text);
                match spec {
                    SlotWriteSpec::Create {} => {}
                    SlotWriteSpec::Set { type_id, .. } => {
                        inputs.insert("entity".into(), Type::EntityRef);
                        inputs.insert("value".into(), self.slot_schema(type_id)?.clone());
                    }
                    SlotWriteSpec::Remove { type_id, .. } => {
                        self.slot_schema(type_id)?;
                        inputs.insert("entity".into(), Type::EntityRef);
                    }
                    SlotWriteSpec::Merge {} => {
                        inputs.insert("from".into(), Type::EntityRef);
                        inputs.insert("into".into(), Type::EntityRef);
                    }
                }
                (inputs, spec.outputs())
            }
            Node::Branch => (one("condition", Type::Bool), empty()),
            Node::Timer { .. } => (empty(), empty()),
            Node::WaitForEvent { plugin, event } => {
                (empty(), one("event", self.event(plugin, event)?.clone()))
            }
            Node::Plugin { node, .. } | Node::PluginWithSlots { node, .. } => {
                let reg = self.registration(node)?;
                (reg.inputs.clone(), reg.outputs.clone())
            }
        })
    }

    fn validate_graph(&self, semantics: &dyn Semantics) -> Result<()> {
        let flow = &self.flow;
        if !flow.nodes.contains_key(&flow.entry) {
            return Err(invalid("missing entry node"));
        }
        let mut ports = BTreeMap::new();
        for (id, node) in &flow.nodes {
            ports.insert(id, self.ports(node)?);
            if let Node::Timer { delay } = node {
                semantics
                    .validate_value(&Type::Duration, &Value::Duration(delay.clone()))
                    .map_err(Error::Validation)?;
            }
        }
        match &flow.trigger {
            Trigger::Manual => {}
            Trigger::Schedule { .. } if ports[&flow.entry].0.is_empty() => {}
            Trigger::PluginEvent { plugin, event }
                if ports[&flow.entry].0
                    == Ports::from([("event".into(), self.event(plugin, event)?.clone())]) => {}
            _ => return Err(invalid("entry inputs do not match trigger")),
        }

        for (id, edge) in &flow.control_edges {
            if !flow.nodes.contains_key(&edge.from) || !flow.nodes.contains_key(&edge.to) {
                return Err(invalid(format!("unknown endpoint on control edge {id}")));
            }
        }
        for (id, node) in &flow.nodes {
            let routes: Vec<_> = flow
                .control_edges
                .values()
                .filter(|edge| &edge.from == id)
                .map(|edge| edge.route)
                .collect();
            let valid = if matches!(node, Node::Branch) {
                routes.len() == 2
                    && routes.contains(&ControlRoute::True)
                    && routes.contains(&ControlRoute::False)
            } else {
                matches!(routes.as_slice(), [] | [ControlRoute::Next])
            };
            if !valid {
                return Err(invalid(format!("invalid control routes on {id}")));
            }
        }

        let mut reachable = BTreeSet::new();
        let mut frontier = vec![&flow.entry];
        while let Some(node) = frontier.pop() {
            if reachable.insert(node) {
                frontier.extend(
                    flow.control_edges
                        .values()
                        .filter(|edge| &edge.from == node)
                        .map(|edge| &edge.to),
                );
            }
        }
        if reachable.len() != flow.nodes.len() {
            return Err(invalid("unreachable flow node"));
        }

        for edge in &flow.data_edges {
            let from = ports
                .get(&edge.from.node)
                .and_then(|(_, out)| out.get(&edge.from.port));
            let to = ports
                .get(&edge.to.node)
                .and_then(|(input, _)| input.get(&edge.to.port));
            if from.is_none() || from != to {
                return Err(invalid(format!(
                    "unknown or incompatible ports on {edge:?}"
                )));
            }
            if !flow.control_edges.iter().any(|(id, control)| {
                control.to == edge.to.node && edge.on.as_ref().is_none_or(|on| on == id)
            }) {
                return Err(invalid(format!("data edge never applies: {edge:?}")));
            }
        }

        // Greatest fixed point of the nodes known to have completed on every
        // arrival. Initial entry has no history, regardless of its loopbacks.
        let mut completed: BTreeMap<_, _> = reachable
            .iter()
            .map(|&id| {
                (
                    id,
                    if id == &flow.entry {
                        BTreeSet::new()
                    } else {
                        reachable.clone()
                    },
                )
            })
            .collect();
        loop {
            let mut changed = false;
            for edge in flow
                .control_edges
                .values()
                .filter(|edge| edge.to != flow.entry)
            {
                let mut before = completed[&edge.from].clone();
                before.insert(&edge.from);
                let target = completed.get_mut(&edge.to).expect("validated target");
                let count = target.len();
                target.retain(|node| before.contains(node));
                changed |= count != target.len();
            }
            if !changed {
                break;
            }
        }
        for (id, control) in &flow.control_edges {
            let mut bound = BTreeSet::new();
            for data in flow.data_edges.iter().filter(|data| {
                data.to.node == control.to && data.on.as_ref().is_none_or(|on| on == id)
            }) {
                if data.from.node != control.from
                    && !completed[&control.from].contains(&data.from.node)
                {
                    return Err(invalid(format!(
                        "{} may not have completed on route {id}",
                        data.from.node
                    )));
                }
                if !bound.insert(&data.to.port) {
                    return Err(invalid(format!("duplicate input binding on route {id}")));
                }
            }
            if bound.len() != ports[&control.to].0.len() {
                return Err(invalid(format!("missing input binding on route {id}")));
            }
        }
        Ok(())
    }
}
