//! Exercise the private attachment command without a live desktop or connection.
use std::process::Command;
use tempfile::tempdir;

#[test]
fn an_older_host_without_takeover_support_cannot_be_driven() {
    let root = tempdir().unwrap();
    let control = root.path().join("inbox");
    std::fs::create_dir(&control).unwrap();
    let status = serde_json::json!({
 "version":1,"instance":"old","revision":1,"last_processed_id":0,"client_state":"open","control_health":"ready",
 "world":{"zone":"example","admission_id":23},"admission_id":23,
 "agent":{"version":1,"connection_revision":2,"nearby":[],"target":null,
 "player":{"heading":0,"hp_percent":90,"position":{"x":1,"y":2,"z":3}}}});
    std::fs::write(control.join("status.json"), status.to_string()).unwrap();
    let registry = root.path().join("registry");
    let output = Command::new(env!("CARGO_BIN_EXE_ma-agent"))
        .args(["residents", "--private-registry"])
        .arg(&registry)
        .arg("--resident")
        .arg(format!("1:scout:{}", control.display()))
        .args(["--seconds", "1"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("takeover_unavailable"));
    assert!(!control.join("request.json").exists());
    assert!(registry.join("residents.json").is_file());
}
