# agent-escalation-gate

`agent-escalation-gate` is a standalone Rust SDK and CLI for a narrow pre-tool
decision: **allow, pause, or escalate**. It is designed for coding-agent hooks
such as Copilot or Claude Code, but has no dependency on either host.

The gate calibrates by **task type and confidence bucket**, using outcomes
labeled by an external source. It combines that observed history with action
risk. It is not a generic command firewall: it does not infer the safety of
arbitrary commands or supply a policy DSL.

## Why this is different

Toolgate (GitHub `RiskAverseTech/toolgate`) provides a pre-tool firewall with
decision-model axes and per-session confirmation. This project instead
calibrates a particular task type/confidence region from externally observed
correct/incorrect outcomes and applies risk-specific thresholds. A read with
insufficient evidence remains independently separable from a write or
destructive action.

The user-provided MIRROR paper, [arXiv:2604.19809](https://arxiv.org/abs/2604.19809),
reports a benchmark reduction from 0.600 to 0.143. That is cited only as an
external benchmark, not as a result, claim, saving, or expected performance of
this plugin.

## Build

```text
cargo build --release
```

The binary is `target/release/agent-escalation-gate`.

## Hook protocol

Invoke `hook` with JSON on stdin:

```text
echo '{"task_type":"refactor","tool":"apply_patch","risk":"write","confidence":0.82}' |
  agent-escalation-gate hook --state .agent-escalation-gate.json
```

It emits one JSON object on stdout:

```json
{
  "decision": "pause",
  "reason": "insufficient samples for this task/confidence bucket (0 < 5); conservative fallback by action risk",
  "tool": "apply_patch",
  "task_type": "refactor",
  "risk": "write",
  "confidence_bucket": "0.8-0.9",
  "metrics": {
    "samples": 0,
    "failures": 0,
    "confident_failures": 0
  }
}
```

`risk` is `read`, `write`, or `destructive`. `confidence` is optional and must
be in `0.0..=1.0`. The hook rejects `user_override`; only a trusted Rust host
can explicitly set it in a `CheckRequest` after separate approval.

With no confidence, a read is allowed, a write pauses, and a destructive action
escalates. The same conservative defaults apply when a task/confidence bucket
has fewer than five samples. This is deliberately not micromanagement: reads do
not require repeated confirmation, while evidence-poor mutations are paused or
escalated.

For a generic hook, interpret `decision` as:

- `allow`: proceed without an intervention.
- `pause`: ask a human to review the action.
- `escalate`: require a stronger authorization or a separate reviewer.

Hook failure on malformed input is reported on stderr with a nonzero exit.
State is local JSON and the plugin performs no network operations. The default
state path is a host-owned user-data location:
`$AGENT_ESCALATION_GATE_STATE` when set, otherwise a
`.agent-escalation-gate/state.json` file below the platform user data or home
directory. Invalid counter relationships, unsupported versions, and counter
overflows are rejected before a decision or update.

## Claude Code plugin

Build `cargo build --release` and put `target/release/agent-escalation-gate` on
the host `PATH`. The included `.claude-plugin/plugin.json` and `hooks/hooks.json`
register `PreToolUse`. The host can set `AGENT_TASK_TYPE` and `AGENT_CONFIDENCE`
from trusted context; they are not read from model-controlled tool input.
The bundled hook intentionally omits `--state`, so the agent's working tree is
not the calibration store.
The adapter maps known read tools to `read`, delete/remove tools to
`destructive`, and unknown tools (including Bash) to `write`. It maps `pause`
to Claude's `ask` and `escalate` to `deny`. Configure a fail-closed host for
mutating actions: if the hook process fails or times out, this plugin cannot
enforce a decision itself. No native Copilot adapter is included.

## External outcome labels

The agent must not label its own confidence as correct. After an independent
test, reviewer, build result, incident outcome, or user judgment exists, send
that external label:

```text
echo '{"task_type":"refactor","confidence":0.82,"correct":false}' |
  agent-escalation-gate record
```

`confidence` may be omitted; that outcome is stored in the `unknown` bucket but
cannot calibrate a numeric confidence region. Each task type and confidence
bucket tracks:

- `samples`: all externally labeled observations.
- `failures`: observations labeled incorrect.
- `confident_failures`: incorrect observations at confidence `>= 0.75`.

Read current state with `metrics --state <file>`. State files should generally
be local or team-shared according to your privacy and governance policy.
Confidence values are bucketed in tenths (`0.8-0.9`); 1.0 belongs to
`0.9-1.0`.

## Decision behavior

Once at least five task-specific bucket samples exist, observed failure rate
controls the decision:

| Risk | Allow below | Pause below | Escalate at/above |
| --- | ---: | ---: | ---: |
| read | 40% | 75% | 75% |
| write | 15% | 40% | 40% |
| destructive | 5% | 20% | 20% |

These are conservative defaults, not a learned optimal policy. “Known-safe
read” in this release means the declared `read` action class with optional
calibrated escalation; the SDK does not establish that an arbitrary read-only
tool is intrinsically safe.

## Rust SDK

Use `load_state`, `record_outcome`, `check`, and `save_state` from the
`agent_escalation_gate` library. Core types are serializable and deterministic:
`CheckRequest`, `Outcome`, `State`, `DecisionResponse`, `Risk`, and `Decision`.
The library is also offline and makes no host or network calls.

## Quality

```text
cargo fmt --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

No production cost, token, latency, or savings claims are made. License: MIT.
