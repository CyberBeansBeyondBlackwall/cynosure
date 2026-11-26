use std::collections::{BTreeMap, BTreeSet};

use cynosure_contract::{
    flow::{ControlRoute, Flow, Node, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Ports, Type, Value},
};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, Semantics, invalid};

pub(crate) type Catalog = BTreeMap<String, PluginRegistration>;

#[derive(Serialize, Deserialize)]
pub(crate) struct Plan {
    pub flow: Flow,
    pub catalog: Catalog,
}

impl Plan {
    pub fn compile(flow: Flow, catalog: &Catalog, semantics: &dyn Semantics) -> Result<Self> {
        let mut selected = Catalog::new();
        for plugin in flow
            .nodes
            .values()
            .filter_map(|node| match node {
                Node::Plugin { node, .. } => Some(&node.plugin),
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
        let plan = Self {
            flow,
            catalog: selected,
        };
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

    pub fn ports(&self, node: &Node) -> Result<(Ports, Ports)> {
        let empty = Ports::new;
        let one = |name: &str, schema| Ports::from([(name.into(), schema)]);
        Ok(match node {
            Node::Think { spec } => (spec.inputs.clone(), one("result", spec.response.clone())),
            Node::MemoryWrite { spec } => (spec.inputs(), one("event", Type::Number)),
            Node::Branch => (one("condition", Type::Bool), empty()),
            Node::Timer { .. } => (empty(), empty()),
            Node::WaitForEvent { plugin, event } => {
                (empty(), one("event", self.event(plugin, event)?.clone()))
            }
            Node::Plugin { node, .. } => {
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
