use cynosure_contract::{
    approval::CapabilityApproval,
    flow::Flow,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::Slot,
    types::{Ports, Type, Value},
};
use cynosure_flow_executor::checker::{
    Capability, Code, Effect, EntitySource, Registry, WaitKind, check_flow, check_json,
};
use serde_json::{Value as Json, json};

fn parse(value: Json) -> Flow {
    serde_json::from_value(value).unwrap()
}
fn timer(amount: u64) -> Json {
    json!({"kind":"timer","delay":{"amount":amount,"unit":"seconds"}})
}
fn think(response: Json, inputs: Json) -> Json {
    json!({"kind":"think","spec":{"task":"Synthetic classifier","response":response,"inputs":inputs}})
}
fn graph(nodes: Json, control_edges: Json, data_edges: Json) -> Json {
    json!({"trigger":{"kind":"manual"}, "entry":"start", "nodes":nodes, "control_edges":control_edges, "data_edges":data_edges})
}
fn edge(from: &str, to: &str, route: Json) -> Json {
    json!({"from":from,"to":to,"route":route})
}
fn data(from: &str, to: &str, port: &str, on: Option<&str>) -> Json {
    json!({"from":{"node":from,"port":"result"},"to":{"node":to,"port":port},"on":on})
}
fn fail(value: &Json, registry: &Registry, code: Code, node: Option<&str>, pointer: &str) {
    let doc = value.to_string();
    let err = check_json(&doc, registry).unwrap_err();
    assert_eq!(
        (err.code, err.node.as_deref(), err.pointer.as_str()),
        (code, node, pointer),
        "{err:?}"
    );
    assert_eq!(err, check_json(&doc, registry).unwrap_err());
}
fn pass(value: &Json, registry: &Registry) {
    check_json(&value.to_string(), registry).unwrap();
}

#[test]
fn rejects_malformed_duplicate_and_ignored_fields() {
    let registry = Registry::default();
    let base = graph(json!({"start":timer(1)}), json!({}), json!([]));
    pass(&base, &registry);
    let mut v = base.clone();
    v["nodes"]["start"]["delay"]["amount"] = json!("bad");
    fail(
        &v,
        &registry,
        Code::Schema,
        Some("start"),
        "/nodes/start/delay/amount",
    );
    let mut v = base.clone();
    v["nodes"]["start"]["approval"] = json!(false);
    fail(
        &v,
        &registry,
        Code::Schema,
        Some("start"),
        "/nodes/start/approval",
    );
    let mut v = base.clone();
    v["nodes"]["a/b~c"] = think(json!({"kind":"list","data":{"kind":"bogus"}}), json!({}));
    fail(
        &v,
        &registry,
        Code::Schema,
        Some("a/b~c"),
        "/nodes/a~1b~0c/spec/response/data/kind",
    );
    let mut v = base.clone();
    v.as_object_mut().unwrap().remove("entry");
    fail(&v, &registry, Code::Schema, None, "/entry");
    let duplicated = base
        .to_string()
        .replace("\"amount\":1", "\"amount\":1,\"amount\":1");
    assert_eq!(
        check_json(&duplicated, &registry).unwrap_err().pointer,
        "/nodes/start/delay/amount"
    );
    assert_eq!(
        check_json(&format!("{base} null"), &registry)
            .unwrap_err()
            .code,
        Code::Schema
    );
    assert_eq!(
        check_json(&" ".repeat(256 * 1024 + 1), &registry)
            .unwrap_err()
            .code,
        Code::Limit
    );
    let mut v = base.clone();
    for i in 0..256 {
        v["nodes"][i.to_string()] = timer(1);
    }
    fail(&v, &registry, Code::Limit, None, "/nodes");
}

#[test]
fn one_shot_requires_an_offset_and_typed_entry_bindings() {
    let registry = Registry::default();
    let mut v = graph(
        json!({"start": think(json!({"kind":"text"}), json!({"title":{"kind":"text"}}))}),
        json!({}),
        json!([]),
    );
    v["trigger"] = json!({
        "kind": "once",
        "at": "2026-12-10T10:00:00+03:00",
        "inputs": {"title":Value::Text("Fixture meeting".into())},
    });
    pass(&v, &registry);
    v["trigger"]["at"] = json!("2026-12-10T10:00:00");
    fail(&v, &registry, Code::InvalidSchedule, None, "/trigger/at");
    v["trigger"]["at"] = json!("2026-12-10T10:00:00+03:00");
    v["trigger"]["inputs"]["title"] = json!(Value::Bool(false));
    fail(&v, &registry, Code::TriggerInputs, Some("start"), "/entry");
}

#[test]
fn resolves_event_schemas_and_scheduler_grammar() {
    let mut registry = Registry::default();
    let mut v = graph(json!({"start":timer(1)}), json!({}), json!([]));
    v["trigger"] =
        json!({"kind":"schedule","expression":"0 9 * * MON-FRI","time_zone":"Europe/Paris"});
    pass(&v, &registry);
    v["trigger"]["expression"] = json!("0 0 9 * * *");
    fail(
        &v,
        &registry,
        Code::InvalidSchedule,
        None,
        "/trigger/expression",
    );
    v["trigger"]["expression"] = json!("0 26 * * *");
    fail(
        &v,
        &registry,
        Code::InvalidSchedule,
        None,
        "/trigger/expression",
    );
    v["trigger"]["expression"] = json!("0 9 * * *");
    v["trigger"]["time_zone"] = json!("Mars/Olympus");
    fail(
        &v,
        &registry,
        Code::InvalidSchedule,
        None,
        "/trigger/time_zone",
    );
    registry.plugins.insert(
        "sample".into(),
        PluginRegistration {
            plugin: "sample".into(),
            nodes: vec![],
            events: [
                ("incoming".into(), Type::Text),
                ("bad name".into(), Type::Text),
            ]
            .into(),
        },
    );
    v["trigger"] = json!({"kind":"plugin_event","plugin":"sample","event":"bad name"});
    fail(&v, &registry, Code::UnknownEvent, None, "/trigger/event");
    v["trigger"]["event"] = json!("incoming");
    fail(&v, &registry, Code::TriggerInputs, Some("start"), "/entry");
    v["nodes"]["start"] = think(json!({"kind":"bool"}), json!({"event":{"kind":"text"}}));
    assert_eq!(
        check_flow(parse(v), &registry)
            .unwrap()
            .trigger_event_schema,
        Some(Type::Text)
    );
    let mut w = graph(
        json!({"start":{"kind":"wait_for_event","plugin":"sample","event":"typo"}}),
        json!({}),
        json!([]),
    );
    fail(
        &w,
        &registry,
        Code::UnknownEvent,
        Some("start"),
        "/nodes/start/event",
    );
    w["nodes"]["start"]["event"] = json!("incoming");
    assert_eq!(
        check_flow(parse(w), &registry).unwrap().nodes["start"].waits_for,
        Some(WaitKind::Event)
    );
}

fn tagged() -> Json {
    graph(
        json!({"start":think(json!({"kind":"sum","data":{"yes":null}}),json!({})),
        "choose":{"kind":"tag_branch","variants":{"yes":null,"no":{"kind":"text"}}}, "done":timer(1)}),
        json!({"choose":edge("start","choose", json!("next")),"yes":edge("choose","done",json!({"tag":"yes"})),"no":edge("choose","done",json!({"tag":"no"}))}),
        json!([data("start", "choose", "condition", None)]),
    )
}

#[test]
fn sum_branches_are_exhaustive_even_when_producer_type_is_narrower() {
    let registry = Registry::default();
    let base = tagged();
    pass(&base, &registry);
    let mut v = base.clone();
    v["control_edges"].as_object_mut().unwrap().remove("no");
    fail(
        &v,
        &registry,
        Code::MissingRoutes,
        Some("choose"),
        "/nodes/choose",
    );
    assert!(
        check_flow(parse(v), &registry)
            .unwrap_err()
            .message
            .contains("no")
    );
    let mut v = base.clone();
    v["control_edges"]["no"]["route"] = json!({"tag":"maybe"});
    fail(
        &v,
        &registry,
        Code::InvalidRoute,
        Some("choose"),
        "/control_edges/no/route",
    );
    let mut v = base.clone();
    v["control_edges"]["yes"]["route"] = json!({"tag":"no"});
    fail(
        &v,
        &registry,
        Code::InvalidRoute,
        Some("choose"),
        "/control_edges/yes/route",
    );
    let mut v = base;
    v["nodes"]["start"]["spec"]["response"]["data"]["yes"] = json!({"kind":"number"});
    fail(
        &v,
        &registry,
        Code::TypeMismatch,
        Some("choose"),
        "/data_edges/0/to/port",
    );
}

fn diamond() -> Json {
    graph(
        json!({"start":{"kind":"branch"},"a":think(json!({"kind":"text"}),json!({})),"b":think(json!({"kind":"text"}),json!({})),"join":think(json!({"kind":"text"}),json!({"input":{"kind":"text"}}))}),
        json!({"a":edge("start","a",json!("true")),"b":edge("start","b",json!("false")),"join_a":edge("a","join",json!("next")),"join_b":edge("b","join",json!("next"))}),
        json!([
            data("a", "join", "input", Some("join_a")),
            data("b", "join", "input", Some("join_b"))
        ]),
    )
}

#[test]
fn bindings_are_checked_for_each_arrival() {
    let registry = Registry::default();
    let base = diamond();
    pass(&base, &registry);
    let mut v = base.clone();
    v["data_edges"].as_array_mut().unwrap().pop();
    fail(
        &v,
        &registry,
        Code::MissingBinding,
        Some("join"),
        "/control_edges/join_b/to",
    );
    let mut v = base.clone();
    v["data_edges"][0]["on"] = Json::Null;
    fail(
        &v,
        &registry,
        Code::UnavailableOutput,
        Some("a"),
        "/data_edges/0/from",
    );
    let mut v = base.clone();
    v["data_edges"][0]["on"] = json!("b");
    fail(
        &v,
        &registry,
        Code::UnusedDataEdge,
        Some("join"),
        "/data_edges/0/on",
    );
    let mut v = base.clone();
    v["data_edges"][0]["to"]["port"] = json!("typo");
    fail(
        &v,
        &registry,
        Code::UnknownPort,
        Some("join"),
        "/data_edges/0/to/port",
    );
    let mut v = base.clone();
    v["data_edges"][0]["from"]["port"] = json!("typo");
    fail(
        &v,
        &registry,
        Code::UnknownPort,
        Some("a"),
        "/data_edges/0/from/port",
    );
    let mut v = base.clone();
    v["data_edges"]
        .as_array_mut()
        .unwrap()
        .push(base["data_edges"][0].clone());
    fail(
        &v,
        &registry,
        Code::DuplicateBinding,
        Some("join"),
        "/data_edges/2/to/port",
    );
    let mut v = base.clone();
    v["control_edges"]["a"]["to"] = json!("absent");
    fail(
        &v,
        &registry,
        Code::UnknownNode,
        Some("absent"),
        "/control_edges/a/to",
    );
    let mut v = base.clone();
    v["nodes"]["orphan"] = timer(1);
    fail(
        &v,
        &registry,
        Code::Unreachable,
        Some("orphan"),
        "/nodes/orphan",
    );
    let mut v = base;
    v["entry"] = json!("absent");
    fail(&v, &registry, Code::UnknownNode, None, "/entry");
}

fn loop_graph() -> Json {
    graph(
        json!({"start":think(json!({"kind":"sum","data":{"done":null,"wait":null,"retry":null}}),json!({})),
        "choice":{"kind":"tag_branch","variants":{"done":null,"wait":null,"retry":null}},"pause":timer(1),"retry":timer(2),"done":timer(0)}),
        json!({"choose":edge("start","choice",json!("next")),"done":edge("choice","done",json!({"tag":"done"})),"wait":edge("choice","pause",json!({"tag":"wait"})),"retry":edge("choice","retry",json!({"tag":"retry"})),"again":edge("pause","start",json!("next")),"again_fast":edge("retry","start",json!("next"))}),
        json!([data("start", "choice", "condition", None)]),
    )
}

#[test]
fn every_cycle_must_wait_and_every_node_must_have_a_terminal_path() {
    let registry = Registry::default();
    let base = loop_graph();
    pass(&base, &registry);
    let mut v = base.clone();
    v["nodes"]["retry"] = timer(0);
    fail(
        &v,
        &registry,
        Code::WaitFreeCycle,
        Some("choice"),
        "/nodes/choice",
    );
    let mut v = base.clone();
    v["nodes"]["retry"] = think(json!({"kind":"bool"}), json!({}));
    fail(
        &v,
        &registry,
        Code::WaitFreeCycle,
        Some("choice"),
        "/nodes/choice",
    );
    let mut v = base.clone();
    v["nodes"]["retry"]["delay"]["unit"] = json!("days");
    fail(
        &v,
        &registry,
        Code::InvalidTimer,
        Some("retry"),
        "/nodes/retry/delay/unit",
    );
    let mut v = base;
    v["control_edges"]["again"]["to"] = json!("pause");
    fail(
        &v,
        &registry,
        Code::NoTerminalPath,
        Some("pause"),
        "/nodes/pause",
    );
}

fn capability(effect: Effect, approval: CapabilityApproval, inputs: Ports) -> (Registry, NodeKey) {
    let key = NodeKey {
        plugin: "sample".into(),
        name: "apply".into(),
    };
    let registration = NodeRegistration {
        key: key.clone(),
        inputs,
        outputs: Ports::new(),
        slot_requirements: vec![],
        approval,
    };
    let mut registry = Registry::default();
    registry.plugins.insert(
        key.plugin.clone(),
        PluginRegistration {
            plugin: key.plugin.clone(),
            nodes: vec![registration],
            events: Default::default(),
        },
    );
    registry.capabilities.insert(
        key.clone(),
        Capability {
            effect,
            approval_supported: true,
            slot_command_supported: true,
            wait: None,
        },
    );
    (registry, key)
}

fn plugin_node(key: &NodeKey) -> Json {
    json!({"kind":"plugin","node":key,"add_approval":false})
}

#[test]
fn protected_action_cannot_use_an_ordinary_branch_or_self_claim_as_approval() {
    for effect in [
        Effect::MoneyOrBudget,
        Effect::Personnel,
        Effect::CustomerCommitment,
        Effect::MailToLeadership,
    ] {
        let (mut registry, key) = capability(effect, CapabilityApproval::NotRequired, Ports::new());
        let mut v = graph(
            json!({"start":{"kind":"branch"},"effect":plugin_node(&key),"done":timer(1)}),
            json!({"true":edge("start","effect",json!("true")),"false":edge("start","effect",json!("false")),"next":edge("effect","done",json!("next"))}),
            json!([]),
        );
        fail(
            &v,
            &registry,
            Code::ApprovalRequired,
            Some("effect"),
            "/nodes/effect/node",
        );
        v["nodes"]["effect"]["add_approval"] = json!(true);
        fail(
            &v,
            &registry,
            Code::ApprovalRequired,
            Some("effect"),
            "/nodes/effect/node",
        );
        v["nodes"]["effect"]["add_approval"] = json!(false);
        registry.plugins.get_mut(&key.plugin).unwrap().nodes[0].approval =
            CapabilityApproval::Required;
        let checked = check_flow(parse(v.clone()), &registry).unwrap();
        assert!(checked.nodes["effect"].approval_required);
        assert_eq!(
            checked.nodes["effect"].waits_for,
            Some(WaitKind::HumanReply)
        );
        registry
            .capabilities
            .get_mut(&key)
            .unwrap()
            .approval_supported = false;
        fail(
            &v,
            &registry,
            Code::UnsupportedCapability,
            Some("effect"),
            "/nodes/effect/node",
        );
        registry.capabilities.remove(&key);
        fail(
            &v,
            &registry,
            Code::UnsupportedCapability,
            Some("effect"),
            "/nodes/effect/node",
        );
        v["nodes"]["effect"]["node"]["name"] = json!("absent");
        fail(
            &v,
            &registry,
            Code::UnknownNode,
            Some("effect"),
            "/nodes/effect/node/name",
        );
    }
    let v = graph(
        json!({"start":{"kind":"slot_write","spec":{"operation":"create"}}}),
        json!({}),
        json!([]),
    );
    fail(
        &v,
        &Registry::default(),
        Code::UnsupportedCapability,
        Some("start"),
        "/nodes/start/kind",
    );
}

#[test]
fn only_trusted_interruptible_plugin_waits_break_cycles() {
    let (mut registry, key) = capability(
        Effect::Ordinary,
        CapabilityApproval::NotRequired,
        Ports::new(),
    );
    let mut v = loop_graph();
    v["nodes"]["retry"] = plugin_node(&key);
    fail(
        &v,
        &registry,
        Code::WaitFreeCycle,
        Some("choice"),
        "/nodes/choice",
    );
    v["nodes"]["retry"]["wait"] = json!(true);
    fail(
        &v,
        &registry,
        Code::Schema,
        Some("retry"),
        "/nodes/retry/wait",
    );
    v["nodes"]["retry"].as_object_mut().unwrap().remove("wait");
    registry.capabilities.get_mut(&key).unwrap().wait = Some(WaitKind::HumanReply);
    pass(&v, &registry);
    registry.capabilities.get_mut(&key).unwrap().wait = None;
    registry.plugins.get_mut(&key.plugin).unwrap().nodes[0].approval = CapabilityApproval::Required;
    pass(&v, &registry);
}

#[test]
fn slot_selectors_use_nominal_catalog_and_check_known_arrivals() {
    let (mut registry, key) = capability(
        Effect::Ordinary,
        CapabilityApproval::NotRequired,
        Ports::from([("target".into(), Type::EntityRef)]),
    );
    let req = |id: &str| cynosure_contract::slot::SlotRequirement {
        input: "target".into(),
        type_id: id.into(),
    };
    registry.plugins.get_mut(&key.plugin).unwrap().nodes[0].slot_requirements = vec![req("Text")];
    let mut v = graph(
        json!({"start":think(json!({"kind":"entity_ref"}),json!({})),"apply":plugin_node(&key)}),
        json!({"next":edge("start","apply",json!("next"))}),
        json!([data("start", "apply", "target", None)]),
    );
    let checked = check_flow(parse(v.clone()), &registry).unwrap();
    assert_eq!(checked.deferred_slot_checks.len(), 1);
    assert_eq!(checked.deferred_slot_checks[0].selector.type_id.0, "Text");
    let source = EntitySource::Output {
        node: "start".into(),
        port: "result".into(),
    };
    registry
        .slot_facts
        .insert(source.clone(), Default::default());
    fail(
        &v,
        &registry,
        Code::UnmetSlot,
        Some("apply"),
        "/data_edges/0/to/port",
    );
    let facts = registry.slot_facts.get_mut(&source).unwrap();
    for name in ["a", "b"] {
        facts.insert(
            name.try_into().unwrap(),
            Slot {
                type_id: "Text".into(),
                value: Value::Text("synthetic".into()),
            },
        );
    }
    fail(
        &v,
        &registry,
        Code::UnmetSlot,
        Some("apply"),
        "/data_edges/0/to/port",
    );
    v["nodes"]["apply"]["overrides"] = json!([{"input":"target","type_id":"Text","name":"b"}]);
    assert!(
        check_flow(parse(v.clone()), &registry)
            .unwrap()
            .deferred_slot_checks
            .is_empty()
    );
    v["nodes"]["apply"]["overrides"][0]["type_id"] = json!("Number");
    fail(
        &v,
        &registry,
        Code::InvalidSlot,
        Some("apply"),
        "/nodes/apply/overrides/0/type_id",
    );
    v["nodes"]["apply"]
        .as_object_mut()
        .unwrap()
        .remove("overrides");
    registry.plugins.get_mut(&key.plugin).unwrap().nodes[0].slot_requirements =
        vec![req("Unknown")];
    fail(
        &v,
        &registry,
        Code::InvalidSlot,
        Some("apply"),
        "/nodes/apply/node",
    );
    let mut w = graph(
        json!({"start":{"kind":"slot_read","spec":{"selector":{"type_id":"Text","name":null},"value_schema":{"kind":"number"}}}}),
        json!({}),
        json!([]),
    );
    fail(
        &w,
        &registry,
        Code::InvalidSlot,
        Some("start"),
        "/nodes/start/spec/value_schema",
    );
    w["nodes"]["start"]["spec"]["value_schema"] = json!({"kind":"text"});
    pass(&w, &registry);
}

#[test]
fn node_titles_are_optional_plain_short_lines() {
    let registry = Registry::default();
    let base = graph(json!({"start":timer(1)}), json!({}), json!([]));
    let mut titled = base.clone();
    titled["nodes"]["start"]["title"] = json!("Жду минуту");
    pass(&titled, &registry);
    let flow = check_json(&titled.to_string(), &registry).unwrap().flow;
    assert_eq!(flow.titles["start"], "Жду минуту");
    assert_eq!(serde_json::to_value(&flow).unwrap(), titled);
    assert_eq!(parse(base.clone()).titles.len(), 0);
    for bad in [
        "  ",
        "Жду\nминуту",
        "<b>Жду</b>",
        "**Жду**",
        "[Жду](https://example.invalid)",
        &"Жду ".repeat(20),
    ] {
        let mut v = base.clone();
        v["nodes"]["start"]["title"] = json!(bad);
        fail(
            &v,
            &registry,
            Code::InvalidTitle,
            Some("start"),
            "/nodes/start/title",
        );
    }
    let mut v = base.clone();
    v["nodes"]["start"]["title"] = json!(1);
    fail(
        &v,
        &registry,
        Code::Schema,
        Some("start"),
        "/nodes/start/title",
    );
    let mut flow = parse(base);
    flow.titles.insert("missing".into(), "Жду".into());
    assert_eq!(
        check_flow(flow, &registry).unwrap_err().code,
        Code::UnknownNode
    );
}
