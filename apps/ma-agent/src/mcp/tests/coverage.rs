//! Bind the coverage inventory to discovery, the local wire and the workbench.
use std::collections::{BTreeMap, BTreeSet};

use super::{PROTOCOL, hello, no_calls, ready, request};
use eq_client_script::{
    COMMANDS, ClickTarget, Step,
    control::protocol::{self, Combat, Operation},
};
use serde_json::{Value, json};

const GUIDE: &str = include_str!("../../../COVERAGE.md");

fn rows(title: &str, classes: &[&str]) -> Vec<Vec<&'static str>> {
    let mut lines = GUIDE.lines();
    assert!(
        lines.any(|line| line.strip_prefix("## ") == Some(title)),
        "missing section {title}"
    );
    let rows = lines
        .skip_while(|line| !line.starts_with('|'))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let cells = line
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect::<Vec<_>>();
            assert!(
                cells.iter().all(|cell| !cell.is_empty()),
                "unclassified field: {line}"
            );
            if !classes.is_empty() {
                let [_, scope, _] = cells.as_slice() else {
                    panic!("{line}")
                };
                assert!(classes.contains(scope), "unclassified scope: {line}");
            }
            cells
        })
        .collect::<Vec<_>>();
    assert!(!rows.is_empty(), "{title}");
    rows
}

fn code(text: &str) -> &str {
    text.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or_else(|| panic!("expected a code name: {text}"))
}

fn unique<'a>(entries: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut set = BTreeSet::new();
    for name in entries {
        assert!(set.insert(name), "duplicate classification for {name}");
    }
    set
}

pub(super) fn tool_rows() -> BTreeMap<&'static str, &'static str> {
    let mut routes = BTreeMap::new();
    for row in rows("Tool inventory", &[]) {
        let [name, route, scope, _, headless, _] = row.as_slice() else {
            panic!("{row:?}")
        };
        let name = code(name);
        assert!(matches!(*scope, "shared" | "graphical only"), "{row:?}");
        assert_eq!(
            *scope == "graphical only",
            headless.starts_with("Unavailable"),
            "{row:?}"
        );
        if protocol::DIRECT_ACTIONS.contains(&name) {
            assert_eq!(
                eq_client_script::control::play::WINDOWLESS.contains(&name),
                *scope == "shared",
                "{name}"
            );
        }
        assert!(routes.insert(name, *route).is_none(), "duplicate {name}");
    }
    routes
}

#[test]
fn discovered_tools_and_advertised_actions_have_a_single_host_classification() {
    let answers = no_calls(&[hello(PROTOCOL), ready(), request("tools/list", &json!({}))]);
    let tools = answers.last().unwrap()["result"]["tools"]
        .as_array()
        .unwrap();
    let discovered = unique(tools.iter().map(|t| t["name"].as_str().unwrap()));
    let routes = tool_rows();
    assert_eq!(discovered, unique(routes.keys().copied()));
    let direct = unique(protocol::DIRECT_ACTIONS.iter().copied());
    for (name, route) in &routes {
        let expected = match *name {
            "session_state" | "observe" | "nearby_page" | "changes_since" | "wait_group"
            | "operation" => "read",
            "stop" => "stop",
            "enter_world" => "enter_world",
            _ => "act",
        };
        assert_eq!(*route, expected, "{name}");
    }
    let advertised = unique(
        routes
            .iter()
            .filter_map(|(&name, &route)| matches!(route, "act" | "enter_world").then_some(name)),
    );
    assert_eq!(advertised, direct);
    let windowless = unique(eq_client_script::control::play::WINDOWLESS.iter().copied());
    assert!(windowless.is_subset(&direct), "{windowless:?}");
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        if direct.contains(name) {
            check_program(name, &tool["inputSchema"]);
        }
    }
}

fn parse(mut fields: Value) -> Operation {
    fields["version"] = json!(protocol::VERSION);
    fields["instance"] = json!("offline");
    fields["id"] = json!(1);
    protocol::parse(&serde_json::to_vec(&fields).unwrap())
        .unwrap()
        .operation
}

// Use the exposed argument names, bounds and directions. The bridge adds the
// observed target to approach and supplies the selection ID for enter_world.
fn sample_arguments(name: &str, schema: &Value) -> Value {
    let mut args = json!({});
    for (field, spec) in schema["properties"].as_object().unwrap() {
        args[field] = match spec["type"].as_str() {
            Some("integer") => spec["minimum"].clone(),
            Some("string") if field == "text" || field == "recipient" => json!("Hail"),
            Some("string") => spec["enum"][0].clone(),
            _ => panic!("unclassified argument {name}.{field}"),
        };
    }
    args
}

fn check_program(name: &str, schema: &Value) {
    let mut args = sample_arguments(name, schema);
    if name == "enter_world" {
        let Operation::EnterWorld(entry) =
            parse(json!({"op":name,"observed_revision":1,"selection_id":1,"slot":args["slot"]}))
        else {
            panic!("expected entry")
        };
        assert!(matches!(
            entry
                .program("Example".into())
                .into_steps()
                .unwrap()
                .as_slice(),
            [Step::Select(_)]
        ));
        return;
    }
    if name == "target" {
        args["spawn_id"] = json!(43);
        args["revision"] = json!(79);
    }
    if name == "approach" {
        args["spawn_id"] = json!(3);
        args["revision"] = json!(1);
    }
    args["kind"] = json!(name);
    let Operation::Act(action) = parse(json!({"op":"act","action":args,"observed_revision":1,
       "expected_world":{"admission_id":1,"zone":"example"}}))
    else {
        panic!("expected direct action")
    };
    // Only a selection has a semantic actor identity independent of how
    // the graphical host constructs its click. Use nonidentical identifiers.
    if name == "target" {
        assert_eq!(action.selection(), Some((1, 43, 79)));
        assert!(action.requires_empty_cursor());
    } else {
        assert!(action.selection().is_none(), "{name}");
    }
    let steps = action.program().into_steps().unwrap();
    let [step] = steps.as_slice() else {
        panic!("expected one step for {name}")
    };
    let kind = match step {
        Step::Chat(line) if action.social().is_some() => {
            let social = action.social().unwrap();
            assert_eq!(social.chat().as_ref(), Some(line));
            social.kind()
        }
        Step::Slash(line) if action.social().is_some() => {
            let social = action.social().unwrap();
            assert_eq!(*line, social.slash());
            social.kind()
        }

        Step::Slash(line) if line == "/invite" => {
            use eq_client_script::control::party::GroupRequest;
            match action.group_request().unwrap() {
                GroupRequest::Invite(..) => "group_invite",
                GroupRequest::Accept(_) => "group_accept",
            }
        }
        Step::Slash(line) if line == "/camp" && action.is_camp() => "camp",
        Step::Slash(line) => match action.combat().unwrap() {
            Combat::Attack(true) => {
                assert_eq!(line, "/attack on");
                "attack_on"
            }
            Combat::Attack(false) => {
                assert_eq!(line, "/attack off");
                "attack_off"
            }
            Combat::Cast { gem, .. } => {
                assert_eq!(line, &format!("/cast {}", gem + 1));
                "cast"
            }
            Combat::Interrupt { .. } => {
                assert_eq!(line, "/stopcast");
                "interrupt"
            }
        },
        Step::Chat(_) if action.speech().is_some() => "say",
        Step::Move(..) => "move",
        Step::FaceHeading(_) => "face",
        Step::Click(ClickTarget::Spawn {
            admission,
            id,
            revision,
        }) => {
            assert_eq!(action.selection(), Some((*admission, *id, *revision)));
            "target"
        }
        Step::Approach(..) => "approach",
        other => panic!("unclassified direct action {other:?}"),
    };
    assert_eq!(kind, name);
}

#[test]
fn local_operations_include_the_non_agent_controls() {
    let samples = [
        json!({"op":"status"}),
        json!({"op":"start","source":"wait 1"}),
        json!({"op":"stop","run_id":1}),
        json!({"op":"enter_world","observed_revision":1,"selection_id":1,"slot":0}),
        json!({"op":"act","action":{"kind":"face","heading":1},"observed_revision":1,
            "expected_world":{"admission_id":1,"zone":"example"}}),
        json!({"op":"runbook_start","runbook":{"title":"Review","items":[{"id":"a","label":"A"}]}}),
        json!({"op":"runbook_result","result":{"runbook_id":1,"item_id":"a","status":"running"}}),
        json!({"op":"runbook_export","runbook_id":1}),
    ];
    let expected = unique(samples.into_iter().map(|wire| {
        let op = match parse(wire.clone()) {
            Operation::Act(_) => "act",
            Operation::Start(_) => "start",
            Operation::Stop(_) => "stop",
            Operation::Status => "status",
            Operation::EnterWorld(_) => "enter_world",
            Operation::RunbookStart(_) => "runbook_start",
            Operation::RunbookResult(_) => "runbook_result",
            Operation::RunbookExport(_) => "runbook_export",
        };
        assert_eq!(wire["op"], op);
        op
    }));
    let listed = rows("Local request operations", &["shared", "graphical only"]);
    assert_eq!(unique(listed.iter().map(|r| code(r[0]))), expected);
}

#[test]
fn every_registered_script_command_has_one_inventory_entry() {
    let listed = rows(
        "Script commands",
        &["unavailable", "missing", "presentation only"],
    );
    let commands = unique(
        listed
            .iter()
            .flat_map(|row| row[0].split(',').map(|s| code(s.trim()))),
    );
    assert_eq!(commands, unique(COMMANDS.iter().copied()));
}

#[test]
fn discovery_describes_actor_pages_selection_methods_and_camp_destinations() {
    let answers = no_calls(&[hello(PROTOCOL), ready(), request("tools/list", &json!({}))]);
    let tools = answers.last().unwrap()["result"]["tools"]
        .as_array()
        .unwrap();
    for (name, facts) in [
        (
            "session_state",
            ["supported", "capabilities", "target_method"],
        ),
        ("observe", ["nearby_next", "nearby_page", "untrusted"]),
        ("nearby_page", ["nearby_next", "revision", "truncated"]),
        (
            "changes_since",
            ["event_cursor", "resync_required", "untrusted"],
        ),
        ("target", ["scene_click", "nearest_name", "empty cursor"]),
        ("camp", ["character select", "desktop", "logout_reply"]),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let description = tool["description"].as_str().unwrap();
        for fact in facts {
            assert!(description.contains(fact), "{name} should explain {fact}");
        }
    }
}
