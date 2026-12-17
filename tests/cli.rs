use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

fn invoke(command: &str, state: &std::path::Path, input: Option<&str>) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-escalation-gate"))
        .arg(command)
        .arg("--state")
        .arg(state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn hook_emits_machine_readable_decision() {
    let state = std::path::Path::new("target/hook-test-state.json");
    let _ = std::fs::remove_file(state);
    let output = invoke(
        "hook",
        state,
        Some(r#"{"task_type":"debug","tool":"apply_patch","risk":"write","confidence":0.8}"#),
    );
    assert!(output.status.success(), "{:?}", output);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["decision"], "pause");
    assert!(value["reason"].as_str().unwrap().contains("insufficient"));
}

#[test]
fn externally_labeled_outcomes_drive_metrics_and_decisions() {
    let state = std::path::Path::new("target/record-test-state.json");
    let _ = std::fs::remove_file(state);
    for _ in 0..5 {
        let output = invoke(
            "record",
            state,
            Some(r#"{"task_type":"debug","confidence":0.85,"correct":false}"#),
        );
        assert!(output.status.success(), "{:?}", output);
    }

    let output = invoke(
        "hook",
        state,
        Some(r#"{"task_type":"debug","tool":"delete","risk":"destructive","confidence":0.85}"#),
    );
    assert!(output.status.success(), "{:?}", output);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["decision"], "escalate");
    assert_eq!(value["metrics"]["samples"], 5);
    assert_eq!(value["metrics"]["failures"], 5);
    assert_eq!(value["metrics"]["confident_failures"], 5);
}

#[test]
fn hook_rejects_model_supplied_override() {
    let state = std::path::Path::new("target/override-test-state.json");
    let output = invoke(
        "hook",
        state,
        Some(
            r#"{"task_type":"debug","tool":"delete","risk":"destructive","confidence":0.8,"user_override":"allow"}"#,
        ),
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown field"));
}

#[test]
fn native_claude_hook_maps_pause_to_ask() {
    let state = std::path::Path::new("target/claude-test-state.json");
    let _ = std::fs::remove_file(state);
    let output = invoke(
        "claude-hook",
        state,
        Some(r#"{"tool_name":"Bash","tool_input":{"command":"echo test"}}"#),
    );
    assert!(output.status.success(), "{:?}", output);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "ask");
}
