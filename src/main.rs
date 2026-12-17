use agent_escalation_gate::{
    CheckRequest, GateConfig, Outcome, check, load_state, record_outcome, save_state,
};
use serde::de::DeserializeOwned;
use std::env;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agent-escalation-gate: {error}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<(), String> {
    let mut arguments = env::args().skip(1);
    let command = arguments.next().ok_or_else(usage)?;
    match command.as_str() {
        "hook" | "check" => {
            let state_path = parse_state_path(arguments)?;
            run_check(&state_path)
        }
        "claude-hook" => {
            let state_path = parse_state_path(arguments)?;
            run_claude(&state_path)
        }
        "record" => {
            let state_path = parse_state_path(arguments)?;
            run_record(&state_path)
        }
        "metrics" => {
            let state_path = parse_state_path(arguments)?;
            let state = load_state(&state_path).map_err(|error| error.to_string())?;
            print_json(&state).map_err(|error| error.to_string())
        }
        "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        _ => Err(format!("unknown command '{command}'\n\n{}", usage())),
    }
}

fn run_check(state_path: &Path) -> Result<(), String> {
    let request: CheckRequest = read_json_stdin()?;
    let state = load_state(state_path).map_err(|error| error.to_string())?;
    let response =
        check(&state, GateConfig::default(), &request).map_err(|error| error.to_string())?;
    print_json(&response).map_err(|error| error.to_string())
}

fn run_claude(state_path: &Path) -> Result<(), String> {
    let event: serde_json::Value = read_json_stdin()?;
    let tool = event
        .get("tool_name")
        .and_then(serde_json::Value::as_str)
        .ok_or("Claude hook missing tool_name")?;
    let task_type = env::var("AGENT_TASK_TYPE").unwrap_or_else(|_| "unknown".into());
    let confidence = match env::var("AGENT_CONFIDENCE") {
        Ok(value) => Some(
            value
                .parse::<f64>()
                .map_err(|error| format!("invalid AGENT_CONFIDENCE: {error}"))?,
        ),
        Err(env::VarError::NotPresent) => None,
        Err(error) => return Err(format!("invalid AGENT_CONFIDENCE: {error}")),
    };
    let risk = match tool {
        "Read" | "Glob" | "Grep" | "LS" | "WebFetch" | "WebSearch" => {
            agent_escalation_gate::Risk::Read
        }
        "Delete" | "Remove" => agent_escalation_gate::Risk::Destructive,
        _ => agent_escalation_gate::Risk::Write,
    };
    let state = load_state(state_path).map_err(|error| error.to_string())?;
    let request = CheckRequest {
        task_type,
        tool: tool.into(),
        risk,
        confidence,
        user_override: None,
    };
    let decision =
        check(&state, GateConfig::default(), &request).map_err(|error| error.to_string())?;
    let permission = match decision.decision {
        agent_escalation_gate::Decision::Allow => "allow",
        agent_escalation_gate::Decision::Pause => "ask",
        agent_escalation_gate::Decision::Escalate => "deny",
    };
    print_json(&serde_json::json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":permission,"permissionDecisionReason":decision.reason}})).map_err(|error| error.to_string())
}

fn run_record(state_path: &Path) -> Result<(), String> {
    let outcome: Outcome = read_json_stdin()?;
    let mut state = load_state(state_path).map_err(|error| error.to_string())?;
    record_outcome(&mut state, outcome).map_err(|error| error.to_string())?;
    save_state(state_path, &state).map_err(|error| error.to_string())
}

fn read_json_stdin<T: DeserializeOwned>() -> Result<T, String> {
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|error| format!("cannot read stdin: {error}"))?;
    if input.trim().is_empty() {
        return Err("expected JSON on stdin".to_owned());
    }
    serde_json::from_str(&input).map_err(|error| format!("invalid input JSON: {error}"))
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), serde_json::Error> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn parse_state_path(mut arguments: impl Iterator<Item = String>) -> Result<PathBuf, String> {
    match (arguments.next(), arguments.next(), arguments.next()) {
        (None, None, None) => default_state_path(),
        (Some(flag), Some(path), None) if flag == "--state" => Ok(PathBuf::from(path)),
        _ => Err("expected optional --state <path>".to_owned()),
    }
}

fn default_state_path() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("AGENT_ESCALATION_GATE_STATE") {
        if !path.is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    let root = env::var_os("LOCALAPPDATA")
        .or_else(|| env::var_os("APPDATA"))
        .or_else(|| env::var_os("HOME"))
        .or_else(|| env::var_os("USERPROFILE"))
        .ok_or("cannot determine a host-owned state directory")?;
    Ok(PathBuf::from(root)
        .join(".agent-escalation-gate")
        .join("state.json"))
}

fn usage() -> String {
    "Usage:\n  agent-escalation-gate hook [--state <file>]\n  agent-escalation-gate check [--state <file>]\n  agent-escalation-gate claude-hook [--state <file>]\n  agent-escalation-gate record [--state <file>]\n  agent-escalation-gate metrics [--state <file>]\n\n\
     hook/check read a decision request from stdin and write one JSON response.\n\
     record reads an externally labeled outcome from stdin and updates state.\n\
     metrics prints state statistics as JSON."
        .to_owned()
}
