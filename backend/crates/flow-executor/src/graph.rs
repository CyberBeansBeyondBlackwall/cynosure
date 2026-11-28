//! Structural semantics shared by authoring admission and the live planner.
use std::collections::{BTreeMap, BTreeSet};

use cynosure_base_types::{edge_is_compatible, value_matches_type};
use cynosure_contract::{
    flow::{ControlRoute, Flow, Node, Trigger},
    types::{Ports, Type},
};

use crate::checker::{Code, Diagnostic, at, node_at};

pub(crate) type PortTable<'a> = BTreeMap<&'a str, (Ports, Ports)>;
pub(crate) type Adj<'a> = BTreeMap<&'a str, Vec<&'a str>>;

pub(crate) struct Graph<'a> {
    pub next: Adj<'a>,
    pub previous: Adj<'a>,
}

pub(crate) fn visit<'a>(
    adj: &Adj<'a>,
    roots: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut work: Vec<_> = roots.into_iter().collect();
    while let Some(id) = work.pop() {
        if seen.insert(id) {
            work.extend(&adj[id]);
        }
    }
    seen
}

pub(crate) fn scheduled_event_type() -> Type {
    Type::Record(
        [
            ("schedule_id".into(), Type::Text),
            ("scheduled_at".into(), Type::Time),
        ]
        .into(),
    )
}

pub(crate) fn validate<'a>(
    flow: &'a Flow,
    ports: &PortTable<'a>,
    event: Option<&Type>,
) -> Result<Graph<'a>, Diagnostic> {
    let entry = flow.entry.as_str();
    let Some((inputs, _)) = ports.get(entry) else {
        return Err(at(
            Code::UnknownNode,
            None,
            &["entry"],
            "entry node does not exist",
        ));
    };
    let matches_trigger = match &flow.trigger {
        Trigger::Manual => true,
        Trigger::Schedule { .. } => {
            inputs.is_empty()
                || (inputs.len() == 1 && inputs.get("event") == Some(&scheduled_event_type()))
        }
        Trigger::Once {
            inputs: scheduled, ..
        } => {
            inputs.len() == scheduled.len()
                && inputs.iter().all(|(port, ty)| {
                    scheduled
                        .get(port)
                        .is_some_and(|value| value_matches_type(value, ty))
                })
        }
        Trigger::PluginEvent { .. } => {
            inputs.len() == 1
                && event
                    .zip(inputs.get("event"))
                    .is_some_and(|(out, input)| edge_is_compatible(out, input))
        }
    };
    if !matches_trigger {
        return Err(at(
            Code::TriggerInputs,
            Some(entry),
            &["entry"],
            "entry inputs do not match trigger",
        ));
    }

    let mut graph = Graph {
        next: ports.keys().map(|&id| (id, vec![])).collect(),
        previous: ports.keys().map(|&id| (id, vec![])).collect(),
    };
    let mut routes: BTreeMap<_, BTreeSet<_>> =
        ports.keys().map(|&id| (id, BTreeSet::new())).collect();
    for (id, edge) in &flow.control_edges {
        let from = edge.from.as_str();
        let to = edge.to.as_str();
        for (field, endpoint) in [("from", from), ("to", to)] {
            if !ports.contains_key(endpoint) {
                return Err(at(
                    Code::UnknownNode,
                    Some(endpoint),
                    &["control_edges", id, field],
                    "control endpoint does not exist",
                ));
            }
        }
        graph.next.get_mut(from).unwrap().push(to);
        graph.previous.get_mut(to).unwrap().push(from);
        let allowed = match (&flow.nodes[from], &edge.route) {
            (Node::Branch, ControlRoute::True | ControlRoute::False) => true,
            (Node::TagBranch { variants }, ControlRoute::Tag(tag)) => variants.contains_key(tag),
            (Node::Branch | Node::TagBranch { .. } | Node::Finish, _) => false,
            (_, ControlRoute::Next) => true,
            _ => false,
        };
        let from_routes = routes.get_mut(from).unwrap();
        if !allowed || !from_routes.insert(edge.route.clone()) {
            let mut err = at(
                Code::InvalidRoute,
                Some(from),
                &["control_edges", id, "route"],
                "route is not allowed on this node or is already used",
            );
            if let Node::TagBranch { variants } = &flow.nodes[from] {
                err.hint = Some(format!(
                    "Allowed tags: {:?}",
                    variants.keys().collect::<Vec<_>>()
                ));
            }
            return Err(err);
        }
    }
    for (id, node) in &flow.nodes {
        let actual = &routes[id.as_str()];
        let expected: Vec<_> = match node {
            Node::Branch => vec![ControlRoute::True, ControlRoute::False],
            Node::TagBranch { variants } => {
                if variants.is_empty() {
                    return Err(node_at(
                        Code::InvalidRoute,
                        id,
                        &["variants"],
                        "tag branch requires a nonempty closed sum",
                    ));
                }
                variants.keys().cloned().map(ControlRoute::Tag).collect()
            }
            _ => continue,
        };
        let missing: Vec<_> = expected
            .iter()
            .filter(|route| !actual.contains(route))
            .collect();
        if !missing.is_empty() {
            let mut err = node_at(
                Code::MissingRoutes,
                id,
                &[],
                format!("branch has no route for {missing:?}"),
            );
            err.field = Some("control_edges".into());
            err.hint = Some("Add one outgoing control edge for each missing route".into());
            return Err(err);
        }
    }

    let reachable = visit(&graph.next, [entry]);
    if let Some(id) = ports.keys().find(|id| !reachable.contains(*id)) {
        return Err(node_at(
            Code::Unreachable,
            id,
            &[],
            "node is unreachable from the entry",
        ));
    }

    let mut by_destination: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, edge) in flow.data_edges.iter().enumerate() {
        let index = i.to_string();
        let src = edge.from.node.as_str();
        let dest = edge.to.node.as_str();
        for (field, endpoint) in [("from", src), ("to", dest)] {
            if !ports.contains_key(endpoint) {
                return Err(at(
                    Code::UnknownNode,
                    Some(endpoint),
                    &["data_edges", &index, field, "node"],
                    "data endpoint does not exist",
                ));
            }
        }
        let output = ports[src].1.get(&edge.from.port).ok_or_else(|| {
            at(
                Code::UnknownPort,
                Some(src),
                &["data_edges", &index, "from", "port"],
                "output port does not exist",
            )
        })?;
        let input = ports[dest].0.get(&edge.to.port).ok_or_else(|| {
            at(
                Code::UnknownPort,
                Some(dest),
                &["data_edges", &index, "to", "port"],
                "input port does not exist",
            )
        })?;
        if !edge_is_compatible(output, input) {
            return Err(at(
                Code::TypeMismatch,
                Some(dest),
                &["data_edges", &index, "to", "port"],
                format!("output {output:?} cannot feed input {input:?}"),
            ));
        }
        let applies = match &edge.on {
            Some(on) => flow
                .control_edges
                .get(on)
                .is_some_and(|control| control.to == dest),
            None => !graph.previous[dest].is_empty(),
        };
        if !applies {
            return Err(at(
                Code::UnusedDataEdge,
                Some(dest),
                &["data_edges", &index, "on"],
                "data edge never applies",
            ));
        }
        by_destination.entry(dest).or_default().push(i);
    }

    // For a producer different from the immediate predecessor, find paths
    // to that predecessor that avoid the producer. If there is one, its
    // output is not guaranteed to exist. Cache one traversal per producer.
    let mut without_producer = BTreeMap::new();
    for (id, control) in &flow.control_edges {
        let mut bound = BTreeSet::new();
        for &i in by_destination
            .get(control.to.as_str())
            .into_iter()
            .flatten()
        {
            let data = &flow.data_edges[i];
            if data.on.as_ref().is_some_and(|on| on != id) {
                continue;
            }
            let src = data.from.node.as_str();
            if src != control.from
                && without_producer
                    .entry(src)
                    .or_insert_with(|| {
                        let mut seen = BTreeSet::new();
                        let mut work = vec![entry];
                        while let Some(n) = work.pop() {
                            if n != src && seen.insert(n) {
                                work.extend(&graph.next[n]);
                            }
                        }
                        seen
                    })
                    .contains(control.from.as_str())
            {
                return Err(at(
                    Code::UnavailableOutput,
                    Some(src),
                    &["data_edges", &i.to_string(), "from"],
                    format!("{src} may not have completed on route {id}"),
                ));
            }
            if !bound.insert(&data.to.port) {
                return Err(at(
                    Code::DuplicateBinding,
                    Some(&control.to),
                    &["data_edges", &i.to_string(), "to", "port"],
                    format!("duplicate input binding on route {id}"),
                ));
            }
        }
        if let Some(port) = ports[control.to.as_str()]
            .0
            .keys()
            .find(|port| !bound.contains(port))
        {
            return Err(at(
                Code::MissingBinding,
                Some(&control.to),
                &["control_edges", id, "to"],
                format!("missing input binding for {port:?} on route {id}"),
            ));
        }
    }
    Ok(graph)
}
