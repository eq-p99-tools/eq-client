//! Drive the compiled binary over the same streams used by the MCP host.
use std::{
    io::Write,
    process::{Command, Stdio},
};

use eq_client_script::control::files::Writer;
use serde_json::{Value, json};

#[test]
fn the_stdio_binary_reads_an_existing_client_and_prints_only_replies() {
    let root = tempfile::tempdir().unwrap();
    let writer = Writer::new(root.path());
    let status = json!({
        "version": 1, "instance": "client-42", "revision": 6, "last_processed_id": 0,
        "client_state": "open", "control_health": "ready", "admission_id": 7,
        "world": {"zone": "example", "admission_id": 7},
        "agent": {"version": 1, "connection_revision": 3, "nearby": [], "player": {
            "position": {"x": 0, "y": 0, "z": 1}, "heading": 21, "private": "PRIVATE"}},
        "session":{"version":1,"host":"graphical","phase":"world","connection_revision":3,"capabilities":["camp","enter_world"],"private":"PRIVATE"},
        "message": "PRIVATE"
    });
    assert!(
        writer
            .exchange(&serde_json::to_vec(&status).unwrap())
            .unwrap()
            .is_none()
    );
    let mut process = Command::new(env!("CARGO_BIN_EXE_ma-agent"))
        .arg("--control")
        .arg(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = process.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"observe"}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"session_state"}}),
    ] {
        writeln!(stream, "{message}").unwrap();
    }
    drop(stream);
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, b"");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("PRIVATE"));
    let replies: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[4]["result"]["structuredContent"]["phase"], "world");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "ma-agent");
    assert_eq!(replies[1]["result"], json!({}));
    let tools = replies[2]["result"]["tools"].as_array().unwrap();
    for name in eq_client_script::control::protocol::DIRECT_ACTIONS {
        assert!(tools.iter().any(|tool| tool["name"] == *name), "{name}");
    }
    assert!(tools.iter().any(|tool| tool["name"] == "changes_since"));
    assert!(tools.iter().any(|tool| tool["name"] == "nearby_page"));
    assert_eq!(
        replies[3]["result"]["structuredContent"]["world"],
        status["world"]
    );
    assert!(!root.path().join("request.json").exists());
}
