use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
#[cfg(windows)]
use std::io;
use std::path::Path;

pub const STATE_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Read,
    Write,
    Destructive,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Pause,
    Escalate,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    pub task_type: String,
    pub tool: String,
    pub risk: Risk,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default, skip_deserializing)]
    pub user_override: Option<Decision>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub task_type: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    pub correct: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    pub samples: u64,
    pub failures: u64,
    pub confident_failures: u64,
}

impl Metrics {
    pub fn failure_rate(&self) -> Option<f64> {
        (self.samples != 0).then(|| self.failures as f64 / self.samples as f64)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub version: u32,
    #[serde(default)]
    pub task_types: BTreeMap<String, BTreeMap<String, Metrics>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            task_types: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DecisionResponse {
    pub decision: Decision,
    pub reason: String,
    pub tool: String,
    pub task_type: String,
    pub risk: Risk,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence_bucket: Option<String>,
    pub metrics: Metrics,
}

#[derive(Clone, Copy, Debug)]
pub struct GateConfig {
    pub minimum_samples: u64,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self { minimum_samples: 5 }
    }
}

#[derive(Debug)]
pub enum GateError {
    InvalidInput(String),
    State(String),
}

impl std::fmt::Display for GateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message) | Self::State(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for GateError {}

pub fn confidence_bucket(confidence: f64) -> Result<String, GateError> {
    validate_confidence(confidence)?;
    if confidence == 1.0 {
        return Ok("0.9-1.0".to_owned());
    }
    let lower = (confidence * 10.0).floor() / 10.0;
    Ok(format!("{lower:.1}-{:.1}", lower + 0.1))
}

pub fn record_outcome(state: &mut State, outcome: Outcome) -> Result<(), GateError> {
    validate_state(state)?;
    validate_nonempty("task_type", &outcome.task_type)?;
    if let Some(confidence) = outcome.confidence {
        validate_confidence(confidence)?;
    }
    let bucket = outcome
        .confidence
        .map(confidence_bucket)
        .transpose()?
        .unwrap_or_else(|| "unknown".to_owned());
    let metrics = state
        .task_types
        .entry(outcome.task_type)
        .or_default()
        .entry(bucket)
        .or_default();
    let samples = metrics.samples.checked_add(1).ok_or_else(|| {
        GateError::State("state sample count overflow; refusing to record outcome".into())
    })?;
    let mut failures = metrics.failures;
    let mut confident_failures = metrics.confident_failures;
    if !outcome.correct {
        failures = failures.checked_add(1).ok_or_else(|| {
            GateError::State("state failure count overflow; refusing to record outcome".into())
        })?;
        if outcome.confidence.is_some_and(|value| value >= 0.75) {
            confident_failures = confident_failures.checked_add(1).ok_or_else(|| {
                GateError::State(
                    "state confident failure count overflow; refusing to record outcome".into(),
                )
            })?;
        }
    }
    metrics.samples = samples;
    metrics.failures = failures;
    metrics.confident_failures = confident_failures;
    Ok(())
}

pub fn check(
    state: &State,
    config: GateConfig,
    request: &CheckRequest,
) -> Result<DecisionResponse, GateError> {
    validate_state(state)?;
    if config.minimum_samples == 0 {
        return Err(GateError::State(
            "minimum_samples must be greater than zero".into(),
        ));
    }
    validate_nonempty("task_type", &request.task_type)?;
    validate_nonempty("tool", &request.tool)?;
    if let Some(confidence) = request.confidence {
        validate_confidence(confidence)?;
    }

    let bucket = request.confidence.map(confidence_bucket).transpose()?;
    let metrics = bucket
        .as_ref()
        .and_then(|bucket| state.task_types.get(&request.task_type)?.get(bucket))
        .cloned()
        .unwrap_or_default();

    let (decision, reason) = if let Some(decision) = request.user_override {
        (decision, "explicit user override".to_owned())
    } else if request.confidence.is_none() {
        (
            match request.risk {
                Risk::Read => Decision::Allow,
                Risk::Write => Decision::Pause,
                Risk::Destructive => Decision::Escalate,
            },
            "confidence missing; conservative fallback by action risk".to_owned(),
        )
    } else if metrics.samples < config.minimum_samples {
        (
            match request.risk {
                Risk::Read => Decision::Allow,
                Risk::Write => Decision::Pause,
                Risk::Destructive => Decision::Escalate,
            },
            format!(
                "insufficient samples for this task/confidence bucket ({} < {}); conservative fallback by action risk",
                metrics.samples, config.minimum_samples
            ),
        )
    } else {
        let failure_rate = metrics.failure_rate().expect("samples are nonzero");
        decision_for_rate(request.risk, failure_rate)
    };

    Ok(DecisionResponse {
        decision,
        reason,
        tool: request.tool.clone(),
        task_type: request.task_type.clone(),
        risk: request.risk,
        confidence_bucket: bucket,
        metrics,
    })
}

fn decision_for_rate(risk: Risk, failure_rate: f64) -> (Decision, String) {
    let (pause_at, escalate_at) = match risk {
        Risk::Read => (0.40, 0.75),
        Risk::Write => (0.15, 0.40),
        Risk::Destructive => (0.05, 0.20),
    };
    let decision = if failure_rate >= escalate_at {
        Decision::Escalate
    } else if failure_rate >= pause_at {
        Decision::Pause
    } else {
        Decision::Allow
    };
    (
        decision,
        format!(
            "external outcomes in this task/confidence bucket have a {:.1}% failure rate; risk threshold is {:.1}%-{:.1}%",
            failure_rate * 100.0,
            pause_at * 100.0,
            escalate_at * 100.0
        ),
    )
}

pub fn load_state(path: &Path) -> Result<State, GateError> {
    if !path.exists() {
        return Ok(State::default());
    }
    let text = fs::read_to_string(path)
        .map_err(|error| GateError::State(format!("cannot read {}: {error}", path.display())))?;
    let state: State = serde_json::from_str(&text)
        .map_err(|error| GateError::State(format!("cannot parse {}: {error}", path.display())))?;
    validate_state(&state)?;
    Ok(state)
}

pub fn save_state(path: &Path, state: &State) -> Result<(), GateError> {
    validate_state(state)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            GateError::State(format!("cannot create {}: {error}", parent.display()))
        })?;
    }

    let json = serde_json::to_string_pretty(state)
        .map_err(|error| GateError::State(format!("cannot encode state: {error}")))?;
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, format!("{json}\n")).map_err(|error| {
        GateError::State(format!("cannot write {}: {error}", temporary.display()))
    })?;
    replace_file(&temporary, path)
}

fn validate_state(state: &State) -> Result<(), GateError> {
    if state.version != STATE_VERSION {
        return Err(GateError::State(format!(
            "unsupported state version {} (expected {STATE_VERSION})",
            state.version
        )));
    }
    for (task_type, buckets) in &state.task_types {
        if task_type.trim().is_empty() {
            return Err(GateError::State("state contains an empty task type".into()));
        }
        for (bucket, metrics) in buckets {
            if bucket.trim().is_empty() {
                return Err(GateError::State(format!(
                    "state contains an empty confidence bucket for task {task_type}"
                )));
            }
            if metrics.failures > metrics.samples || metrics.confident_failures > metrics.failures {
                return Err(GateError::State(format!(
                    "invalid metrics for task {task_type} bucket {bucket}"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> Result<(), GateError> {
    let backup = destination.with_extension("bak");
    match fs::remove_file(&backup) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(GateError::State(format!(
                "cannot clear {}: {error}",
                backup.display()
            )));
        }
    }
    let had_destination = match fs::rename(destination, &backup) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(GateError::State(format!(
                "cannot preserve {}: {error}",
                destination.display()
            )));
        }
    };
    if let Err(error) = fs::rename(source, destination) {
        if had_destination {
            let _ = fs::rename(&backup, destination);
        }
        return Err(GateError::State(format!(
            "cannot replace {}: {error}",
            destination.display()
        )));
    }
    if had_destination && let Err(error) = fs::remove_file(&backup) {
        return Err(GateError::State(format!(
            "state saved but cannot remove {}: {error}",
            backup.display()
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> Result<(), GateError> {
    fs::rename(source, destination).map_err(|error| {
        GateError::State(format!("cannot replace {}: {error}", destination.display()))
    })
}

fn validate_nonempty(field: &str, value: &str) -> Result<(), GateError> {
    if value.trim().is_empty() {
        return Err(GateError::InvalidInput(format!("{field} cannot be empty")));
    }
    Ok(())
}

fn validate_confidence(confidence: f64) -> Result<(), GateError> {
    if !(0.0..=1.0).contains(&confidence) {
        return Err(GateError::InvalidInput(
            "confidence must be between 0.0 and 1.0".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(task_type: &str, confidence: f64, samples: u64, failures: u64) -> State {
        let mut state = State::default();
        for index in 0..samples {
            record_outcome(
                &mut state,
                Outcome {
                    task_type: task_type.to_owned(),
                    confidence: Some(confidence),
                    correct: index >= failures,
                },
            )
            .unwrap();
        }
        state
    }

    #[test]
    fn buckets_are_stable_and_include_one() {
        assert_eq!(confidence_bucket(0.0).unwrap(), "0.0-0.1");
        assert_eq!(confidence_bucket(0.79).unwrap(), "0.7-0.8");
        assert_eq!(confidence_bucket(0.9).unwrap(), "0.9-1.0");
        assert_eq!(confidence_bucket(1.0).unwrap(), "0.9-1.0");
    }

    #[test]
    fn rejects_invalid_confidence() {
        assert!(confidence_bucket(1.01).is_err());
        assert!(confidence_bucket(-0.01).is_err());
        assert!(confidence_bucket(f64::NAN).is_err());
    }

    #[test]
    fn records_confident_failures_separately() {
        let mut state = State::default();
        record_outcome(
            &mut state,
            Outcome {
                task_type: "refactor".to_owned(),
                confidence: Some(0.9),
                correct: false,
            },
        )
        .unwrap();
        record_outcome(
            &mut state,
            Outcome {
                task_type: "refactor".to_owned(),
                confidence: Some(0.5),
                correct: false,
            },
        )
        .unwrap();
        assert_eq!(
            state.task_types["refactor"]["0.9-1.0"].confident_failures,
            1
        );
        assert_eq!(state.task_types["refactor"]["0.5-0.6"].failures, 1);
    }

    #[test]
    fn missing_confidence_uses_risk_sensitive_fallback() {
        let mut request = CheckRequest {
            task_type: "migration".to_owned(),
            tool: "reader".to_owned(),
            risk: Risk::Read,
            confidence: None,
            user_override: None,
        };
        assert_eq!(
            check(&State::default(), GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Allow
        );
        request.risk = Risk::Write;
        assert_eq!(
            check(&State::default(), GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Pause
        );
        request.risk = Risk::Destructive;
        assert_eq!(
            check(&State::default(), GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Escalate
        );
    }

    #[test]
    fn insufficient_data_is_conservative_for_write() {
        let request = CheckRequest {
            task_type: "migration".to_owned(),
            tool: "apply".to_owned(),
            risk: Risk::Write,
            confidence: Some(0.95),
            user_override: None,
        };
        let state = state_with("migration", 0.95, 4, 0);
        assert_eq!(
            check(&state, GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Pause
        );
    }

    #[test]
    fn same_history_has_stricter_destructive_decision() {
        let state = state_with("migration", 0.95, 10, 2);
        let mut request = CheckRequest {
            task_type: "migration".to_owned(),
            tool: "command".to_owned(),
            risk: Risk::Read,
            confidence: Some(0.95),
            user_override: None,
        };
        assert_eq!(
            check(&state, GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Allow
        );
        request.risk = Risk::Write;
        assert_eq!(
            check(&state, GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Pause
        );
        request.risk = Risk::Destructive;
        assert_eq!(
            check(&state, GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Escalate
        );
    }

    #[test]
    fn task_types_are_not_mixed() {
        let state = state_with("migration", 0.8, 10, 8);
        let request = CheckRequest {
            task_type: "unit-test".to_owned(),
            tool: "apply".to_owned(),
            risk: Risk::Destructive,
            confidence: Some(0.8),
            user_override: None,
        };
        assert_eq!(
            check(&state, GateConfig::default(), &request)
                .unwrap()
                .decision,
            Decision::Escalate
        );
    }

    #[test]
    fn explicit_override_has_precedence() {
        let state = state_with("migration", 0.95, 10, 10);
        let request = CheckRequest {
            task_type: "migration".to_owned(),
            tool: "delete".to_owned(),
            risk: Risk::Destructive,
            confidence: Some(0.95),
            user_override: Some(Decision::Allow),
        };
        let response = check(&state, GateConfig::default(), &request).unwrap();
        assert_eq!(response.decision, Decision::Allow);
        assert!(response.reason.contains("override"));
    }

    #[test]
    fn invalid_state_and_zero_sample_config_fail_closed() {
        let mut state = state_with("migration", 0.95, 1, 1);
        state
            .task_types
            .get_mut("migration")
            .unwrap()
            .get_mut("0.9-1.0")
            .unwrap()
            .failures = 2;
        let request = CheckRequest {
            task_type: "migration".into(),
            tool: "reader".into(),
            risk: Risk::Read,
            confidence: Some(0.95),
            user_override: None,
        };
        assert!(check(&state, GateConfig::default(), &request).is_err());

        let state = State::default();
        assert!(check(&state, GateConfig { minimum_samples: 0 }, &request).is_err());
    }

    #[test]
    fn counter_overflow_does_not_wrap() {
        let mut state = State::default();
        state
            .task_types
            .entry("migration".into())
            .or_default()
            .insert(
                "0.9-1.0".into(),
                Metrics {
                    samples: u64::MAX,
                    failures: 0,
                    confident_failures: 0,
                },
            );
        let error = record_outcome(
            &mut state,
            Outcome {
                task_type: "migration".into(),
                confidence: Some(0.95),
                correct: true,
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("overflow"));
        assert_eq!(state.task_types["migration"]["0.9-1.0"].samples, u64::MAX);
    }
}
