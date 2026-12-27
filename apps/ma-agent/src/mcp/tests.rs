use super::{MAX_LINE, PROTOCOL, serve};
use serde_json::{Value, json};
use std::io::{BufReader, Write};

fn request(method: &str, params: &Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"id":4,"params":params})
}

fn hello(version: &str) -> Value {
    request(
        "initialize",
        &json!({"protocolVersion":version,"capabilities":{},
                                  "clientInfo":{"name":"test","version":"1"}}),
    )
}

fn ready() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}

fn tool(name: &str, args: &Value) -> Value {
    request("tools/call", &json!({"name":name, "arguments":args}))
}

fn run(messages: &[Value], call: impl FnMut(&str, &Value) -> Result<Value, String>) -> Vec<Value> {
    let mut input = Vec::new();
    for message in messages {
        writeln!(input, "{message}").unwrap();
    }
    let mut output = Vec::new();
    serve(
        BufReader::with_capacity(11, input.as_slice()),
        &mut output,
        call,
    )
    .unwrap();
    String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn no_calls(messages: &[Value]) -> Vec<Value> {
    run(messages, |name, _| panic!("unexpected call to {name}"))
}

#[test]
fn only_an_initialized_session_can_call_tools_and_notifications_never_do() {
    let mut notify = tool("move", &json!({"direction":"forward","duration_ms":50}));
    notify.as_object_mut().unwrap().remove("id");
    let ping = json!({"jsonrpc":"2.0","method":"ping","id":"check"});
    let observe = request("tools/call", &json!({"name":"observe"}));
    let replies = no_calls(&[
        ready(),
        ping,
        observe.clone(),
        request("initialize", &json!({})),
        hello(PROTOCOL),
        observe,
        ready(),
        notify,
        hello(PROTOCOL),
        tool("script", &json!({})),
        request("unexpected", &json!({})),
    ]);
    assert_eq!(replies.len(), 8);
    assert_eq!(
        replies[0],
        json!({"jsonrpc":"2.0","id":"check","result":{}})
    );
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[2]["error"]["code"], -32602);
    let init = &replies[3]["result"];
    assert_eq!(init["protocolVersion"], PROTOCOL);
    assert_eq!(
        init["serverInfo"],
        json!({"name":"ma-agent","version":env!("CARGO_PKG_VERSION")})
    );
    assert_eq!(init["capabilities"], json!({"tools":{}}));
    assert_eq!(replies[4]["error"]["code"], -32600);
    assert_eq!(replies[5]["error"]["code"], -32602);
    assert_eq!(replies[6]["error"]["code"], -32602);
    assert_eq!(replies[7]["error"]["code"], -32601);
}

#[test]
fn discovery_negotiates_versions_and_publishes_closed_schemas() {
    let fallback = no_calls(&[hello("unknown")]);
    assert_eq!(fallback[0]["result"]["protocolVersion"], "2025-11-25");
    let replies = no_calls(&[
        hello("2025-06-18"),
        ready(),
        request("tools/list", &json!({})),
    ]);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "observe",
            "move",
            "face",
            "target",
            "approach",
            "stop",
            "operation",
            "group_invite",
            "group_accept",
            "wait_group",
            "session_state",
            "enter_world",
            "camp",
            "say",
            "attack_on",
            "attack_off",
            "cast",
            "interrupt",
            "nearby_page",
            "changes_since",
            "group_decline",
            "group_leave",
            "group_disband",
            "assist",
            "tell",
            "group_chat",
            "guild_chat",
            "raid_chat",
        ]
    );
    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        let required = schema["required"].as_array().unwrap();
        for key in schema["properties"].as_object().unwrap().keys() {
            assert_eq!(required.contains(&json!(key)), key != "wait_ms");
        }
    }
    let properties = |i: usize| &tools[i]["inputSchema"]["properties"];
    assert_eq!(properties(0), &json!({}));
    assert_eq!(
        properties(1)["direction"]["enum"],
        json!([
            "forward",
            "back",
            "strafe_left",
            "strafe_right",
            "turn_left",
            "turn_right"
        ])
    );
    assert_eq!(
        properties(1)["duration_ms"],
        json!({"type":"integer","minimum":1,"maximum":5000})
    );
    assert_eq!(properties(2)["heading"]["maximum"], 511);
    assert_eq!(properties(3)["spawn_id"]["maximum"], 65535);
    assert_eq!(properties(3)["revision"]["maximum"], u64::MAX);
    assert_eq!(properties(4)["distance"]["maximum"], 100);
    assert_eq!(properties(4)["duration_ms"], properties(1)["duration_ms"]);
    assert_eq!(properties(5)["run_id"]["maximum"], u64::MAX);
    assert_eq!(properties(6)["wait_ms"]["maximum"], 1000);
    assert_eq!(properties(7), properties(3));
    assert_eq!(properties(8)["invitation_id"]["minimum"], 1);
    assert_eq!(properties(9), properties(6));
    assert_eq!(
        properties(18),
        &json!({"revision":{"type":"integer","minimum":1,"maximum":u64::MAX}})
    );
    assert_eq!(
        properties(19),
        &json!({"cursor":{"type":"integer","minimum":0,"maximum":u64::MAX}})
    );
}

#[test]
fn valid_tools_reach_the_controller_once_and_errors_stay_structured() {
    let mut input = vec![
        hello(PROTOCOL),
        ready(),
        request("tools/call", &json!({"name":"observe"})),
    ];
    for direction in [
        "forward",
        "back",
        "strafe_left",
        "strafe_right",
        "turn_left",
        "turn_right",
    ] {
        input.push(tool(
            "move",
            &json!({"direction":direction,"duration_ms":5000}),
        ));
    }
    input.extend([
        tool("nearby_page", &json!({"revision":1})),
        tool("nearby_page", &json!({"revision":u64::MAX})),
        tool("changes_since", &json!({"cursor":0})),
        tool("changes_since", &json!({"cursor":u64::MAX})),
        tool("face", &json!({"heading":0})),
        tool("face", &json!({"heading":511})),
        tool("target", &json!({"spawn_id":65535, "revision":u64::MAX})),
        tool("approach", &json!({"duration_ms":1, "distance":100})),
        tool("group_invite", &json!({"spawn_id":8, "revision":15})),
        tool("group_accept", &json!({"invitation_id":41})),
        tool("wait_group", &json!({})),
        tool("wait_group", &json!({"wait_ms":1000})),
        tool("session_state", &json!({})),
        tool("camp", &json!({})),
        tool("group_decline", &json!({"invitation_id": 42})),
        tool("group_leave", &json!({})),
        tool("group_disband", &json!({})),
        tool("assist", &json!({"spawn_id": 1, "revision": 3})),
        tool("tell", &json!({"recipient": "Rin", "text": "Hail"})),
        tool("group_chat", &json!({"text": "Hail"})),
        tool("guild_chat", &json!({"text": "Hail"})),
        tool("raid_chat", &json!({"text": "Hail"})),
        tool("say", &json!({"text":"Hail!"})),
        tool("attack_on", &json!({"spawn_id":3,"revision":7})),
        tool("attack_off", &json!({})),
        tool(
            "cast",
            &json!({"gem":8,"spell_id":14,"spawn_id":3,"revision":7}),
        ),
        tool("interrupt", &json!({"spell_id":14,"cast_revision":7})),
        tool("enter_world", &json!({"slot":0})),
        tool("stop", &json!({"run_id":u64::MAX})),
        tool("operation", &json!({})),
        tool("operation", &json!({"wait_ms":0})),
        tool("operation", &json!({"wait_ms":1000})),
    ]);
    let mut calls = Vec::new();
    let replies = run(&input, |name, args| {
        calls.push(json!({"name":name,"arguments":args}));
        if name == "target" {
            return Err(String::from("cursor_item"));
        }
        Ok(json!({"called":name}))
    });
    assert_eq!(calls.len(), input.len() - 2);
    assert_eq!(replies.len(), calls.len() + 1);
    assert_eq!(calls[0], json!({"name":"observe","arguments":{}}));
    for (index, call) in calls.iter().enumerate() {
        if index > 0 {
            assert_eq!(call, &input[index + 2]["params"]);
        }
        let result = &replies[index + 1]["result"];
        let refused = call["name"] == "target";
        let expected = if refused {
            json!({"error":"cursor_item"})
        } else {
            json!({"called":call["name"]})
        };
        assert_eq!(result["isError"], refused);
        assert_eq!(result["structuredContent"], expected);
        assert_eq!(
            result["content"],
            json!([{"type":"text","text":expected.to_string()}])
        );
    }
}

#[test]
fn invalid_arguments_never_reach_the_controller() {
    let mut input = vec![hello(PROTOCOL), ready()];
    input.extend([
        tool("observe", &Value::Null),
        tool("group_invite", &json!({"spawn_id":8})),
        tool("group_accept", &json!({"invitation_id":0})),
        tool(
            "group_accept",
            &json!({"invitation_id":41,"inviter":"Name"}),
        ),
        tool("observe", &json!([])),
        tool("observe", &json!({"path":"elsewhere"})),
        tool("nearby_page", &json!({})),
        tool("nearby_page", &json!({"revision":0})),
        tool("nearby_page", &json!({"revision":-1})),
        tool("nearby_page", &json!({"revision":1.5})),
        tool("nearby_page", &json!({"revision":"1"})),
        tool("nearby_page", &json!({"revision":1,"offset":12})),
        tool("changes_since", &json!({})),
        tool("changes_since", &json!({"cursor":-1})),
        tool("changes_since", &json!({"cursor":0.5})),
        tool("changes_since", &json!({"cursor":"0"})),
        tool("changes_since", &json!({"cursor":0,"channel":"say"})),
        tool("move", &json!({"direction":"forward"})),
        tool("move", &json!({"direction":"forward","duration_ms":0})),
        tool("move", &json!({"direction":"back","duration_ms":5001})),
        tool("move", &json!({"direction":"turn_left","duration_ms":true})),
        tool("move", &json!({"direction":"jump","duration_ms":1})),
        tool(
            "move",
            &json!({"direction":"back","duration_ms":1,"source":"quit()"}),
        ),
        tool("face", &json!({"heading":512})),
        tool("face", &json!({"heading":-1})),
        tool("face", &json!({"heading":1.0})),
        tool("face", &json!({"heading":"5"})),
        tool("target", &json!({"spawn_id":0, "revision":1})),
        tool("target", &json!({"spawn_id":65536, "revision":1})),
        tool("target", &json!({"spawn_id":1, "revision":0})),
        tool("target", &json!({"spawn_id":1, "revision":1.85e19})),
        tool("approach", &json!({"distance":0,"duration_ms":500})),
        tool("approach", &json!({"distance":101,"duration_ms":500})),
        tool(
            "approach",
            &json!({"distance":1,"duration_ms":500,"spawn_id":1}),
        ),
        tool("stop", &json!({})),
        tool("stop", &json!({"run_id":0})),
        tool("operation", &json!({"wait_ms":1001})),
        tool("operation", &json!({"wait_ms":null})),
        tool("wait_group", &json!({"wait_ms":1001})),
        tool("session_state", &json!({"account":"x"})),
        tool("camp", &json!({"force":true})),
        tool("group_decline", &json!({"invitation_id": 0})),
        tool("group_leave", &json!({"member": "Rin"})),
        tool("group_disband", &json!({"confirm": true})),
        tool("assist", &json!({"revision": 1})),
        tool("tell", &json!({"recipient": "Rin /quit", "text": "Hi"})),
        tool("tell", &json!({"recipient": "Rin", "text": "#quit"})),
        tool("group_chat", &json!({"text": "/quit"})),
        tool("guild_chat", &json!({"text": "/quit"})),
        tool("raid_chat", &json!({"text": "/quit"})),
        tool("say", &json!({"text":"#help"})),
        tool("say", &json!({"text":"/quit"})),
        tool("say", &json!({"text":"say\nquit"})),
        tool("attack_on", &json!({"spawn_id":3})),
        tool("attack_off", &json!({"force":true})),
        tool(
            "cast",
            &json!({"gem":9,"spell_id":14,"spawn_id":3,"revision":7}),
        ),
        tool("interrupt", &json!({"spell_id":14})),
        tool("enter_world", &json!({"slot":256})),
        tool("enter_world", &json!({"slot":1,"password":"x"})),
        tool("wait_group", &json!({"wait_ms":-1})),
        tool("wait_group", &json!({"inviter":"Rin"})),
    ]);
    let replies = no_calls(&input);
    assert_eq!(replies.len(), input.len() - 1);
    for reply in &replies[1..] {
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(
            reply["result"]["structuredContent"]["error"],
            "invalid_arguments"
        );
    }
}

#[test]
fn bad_envelopes_are_refused_without_echoing_the_input() {
    let replies = no_calls(&[
        hello(PROTOCOL),
        ready(),
        json!([]),
        json!({"method":"ping"}),
        request("tools/call", &json!([])),
        json!({"jsonrpc":"2.0","method":"tools/call","id":null}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":"x".repeat(257)}),
    ]);
    assert_eq!(replies.len(), 6);
    for (reply, code) in replies[1..]
        .iter()
        .zip([-32600, -32600, -32602, -32600, -32600])
    {
        assert_eq!(reply["error"]["code"], code);
        if code != -32602 {
            assert!(reply["id"].is_null());
        }
    }
}

#[test]
fn oversized_input_drains_one_line_then_resumes_at_the_next_request() {
    let mut bytes = Vec::new();
    writeln!(bytes, "{}\n{}", hello(PROTOCOL), ready()).unwrap();
    bytes.extend(std::iter::repeat_n(b' ', MAX_LINE + 1));
    writeln!(bytes, "{}", tool("face", &json!({"heading":0}))).unwrap();
    bytes.extend_from_slice(b"{\n\xff\n");
    writeln!(bytes, "{}", request("ping", &json!({}))).unwrap();
    let mut output = Vec::new();
    serve(
        BufReader::with_capacity(17, bytes.as_slice()),
        &mut output,
        |_, _| panic!("oversized call"),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[2]["error"]["code"], -32700);
    assert_eq!(replies[3]["error"]["code"], -32700);
    assert_eq!(replies[4]["result"], json!({}));
}

#[test]
fn full_packs_actor_pages_perception_and_events_fit_status_and_separate_replies() {
    use eq_client_script::{
        control::files,
        language::{BAG_CELLS, PACKS},
    };
    let item =
        json!({"id":u32::MAX,"name":"\\".repeat(48),"stack_count":u32::MAX,"bag_slots":BAG_CELLS});
    let pack =
        json!({"item":item, "cells":vec![item.clone();usize::from(BAG_CELLS)],"partial":false});
    let inventory = json!({
        "admission_id":u64::MAX,"worker_revision":u64::MAX,"received":true,"stale":false,
        "predicted":true,"moves_pending":false,"inventory_capability":false,
        "correction_pending":false,"ground_drop_projected":false,"bandage_stock_pending":false,
        "cursor_coins":null,"contents":{"cursor_queue":false,"cursor_item":false,
            "packs":vec![pack;usize::from(PACKS)]}
    });
    let position = json!({"x":1,"y":2,"z":3});
    let actors: Vec<_> = (1..=24)
        .map(|id| {
            json!({"spawn_id":id,"revision":u64::MAX,"kind":"npc","name":"\\".repeat(128),
                "position":position,"distance":3})
        })
        .collect();
    let entries: Vec<_> = (1..=16)
        .map(|seq| {
            json!({"seq":seq,"kind":"chat","channel":"say","sender":"Rin",
            "text":"\\".repeat(100),"truncated":false})
        })
        .collect();
    let buffs: Vec<_> = (0..32)
        .map(|slot| json!({"slot":slot,"spell_id":u32::MAX}))
        .collect();
    let ground: Vec<_> = (1..=12)
        .map(|id| json!({"drop_id":id,"revision":u64::MAX,"position":position,"distance":3}))
        .collect();
    let status = json!({
        "admission_id":u64::MAX,"revision":1,"world":{"zone":"fixture","admission_id":u64::MAX},
        "agent":{"version":1,"connection_revision":0,"inventory":inventory,
            "events":{"cursor":16,"entries":entries},
            "perception":{"admission_id":u64::MAX,"mana":25,"endurance":null,
                "group_hp_percent":[],"selection_revision":null,
                "buffs":buffs,"buffs_truncated":true,"ground":ground,"ground_truncated":true},
            "player":{"position":position,"heading":0,"hp_percent":null},
            "target":null,"nearby":&actors[..12],
            "nearby_more":&actors[12..],"nearby_truncated":true}
    });
    assert!(status.to_string().len() + files::MAX_EXPORT_BYTES < files::MAX_STATUS_BYTES);
    let (observed, page) = crate::observation::paged_observation(&status).unwrap();
    let page = page.unwrap();
    let changes = crate::observation::snapshot(&status, Some(0))
        .unwrap()
        .changes
        .unwrap();
    let responses = run(
        &[
            hello(PROTOCOL),
            ready(),
            tool("observe", &json!({})),
            tool("nearby_page", &json!({"revision":1})),
            tool("changes_since", &json!({"cursor":0})),
        ],
        |name, _| match name {
            "observe" => Ok(observed.clone()),
            "nearby_page" => Ok(page.clone()),
            "changes_since" => Ok(changes.clone()),
            _ => panic!("unexpected call to {name}"),
        },
    );
    let view = &responses[1]["result"]["structuredContent"];
    assert_eq!(view["inventory"], inventory);
    assert_eq!(view["nearby"], json!(&actors[..12]));
    assert_eq!(view["nearby_next"], 1);
    assert!(view.get("nearby_more").is_none());
    assert!(view.get("nearby_truncated").is_none());
    assert!(view.get("events").is_none());
    assert_eq!(view["event_cursor"], 16);
    assert_eq!(view["perception"]["ground"].as_array().unwrap().len(), 12);
    assert_eq!(
        responses[3]["result"]["structuredContent"],
        json!({"cursor":16,"entries":entries})
    );
    assert_eq!(
        responses[2]["result"]["structuredContent"],
        json!({"revision":1,"nearby":&actors[12..],"truncated":true})
    );
    for response in &responses[1..] {
        let bytes = response.to_string().len();
        assert!(bytes < MAX_LINE, "{bytes}");
    }
}

#[test]
fn every_tool_has_a_host_row_and_each_action_has_a_tool() {
    // Only the tool inventory lists MCP registrations. The other tables
    // classify local file operations and the wider script grammar.
    let documented: Vec<_> = coverage::tool_rows().into_keys().collect();
    assert_eq!(documented.len(), super::TOOLS.len());
    for tool in super::TOOLS {
        assert!(documented.contains(&tool.name), "{}", tool.name);
        let query_or_stop = matches!(
            tool.name,
            "session_state"
                | "observe"
                | "nearby_page"
                | "changes_since"
                | "operation"
                | "wait_group"
                | "stop"
        );
        assert_eq!(
            eq_client_script::control::protocol::DIRECT_ACTIONS.contains(&tool.name),
            !query_or_stop,
            "{}",
            tool.name
        );
    }
    for name in eq_client_script::control::protocol::DIRECT_ACTIONS {
        assert!(documented.contains(name), "{name}");
    }
}

mod coverage;
