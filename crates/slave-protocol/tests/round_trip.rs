//! Round-trip every Directive + Event variant through NDJSON encode/decode.
//! Any schema change that breaks this test will also break the slash-command host,
//! so the test is the canary for protocol drift.

use rust_decimal::Decimal;
use slave_core::Budget;
use slave_protocol::{decode_line, encode_line, Directive, Event, PROTOCOL_VERSION};
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;

fn usd(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

fn rt_directive(d: Directive) {
    let line = encode_line(&d).unwrap();
    assert!(line.ends_with('\n'), "frames must be newline-terminated");
    let back: Directive = decode_line(&line).unwrap();
    assert_eq!(d, back);
}

fn rt_event(e: Event) {
    let line = encode_line(&e).unwrap();
    assert!(line.ends_with('\n'));
    let back: Event = decode_line(&line).unwrap();
    assert_eq!(e, back);
}

#[test]
fn directive_hello_round_trip() {
    rt_directive(Directive::Hello {
        protocol_version: PROTOCOL_VERSION,
        slave_version: "0.0.1".into(),
        capabilities: slave_protocol::directive::Capabilities::default(),
    });
}

#[test]
fn directive_run_agent_round_trip() {
    rt_directive(Directive::RunAgent {
        request_id: "req-001".into(),
        agent_name: "test".into(),
        prompt: "write failing tests for login".into(),
        allowed_tools: vec!["Read".into(), "Write".into(), "Bash(cargo test*)".into()],
        cwd: PathBuf::from("/tmp/slave/wt/00-S-1"),
        max_turns: 25,
        timeout_seconds: 600,
    });
}

#[test]
fn directive_state_update_round_trip() {
    rt_directive(Directive::StateUpdate {
        state: serde_json::json!({"kind":"sprint_running","sprint_idx":1}),
        sprint: Some(1),
        active_count: 2,
        budget: Budget::new(usd("25.00")),
    });
}

#[test]
fn directive_prompt_user_round_trip() {
    rt_directive(Directive::PromptUser {
        request_id: "req-p".into(),
        message: "Approve generated sprint plan?".into(),
        allow_multiline: false,
    });
}

#[test]
fn directive_run_verify_round_trip() {
    let mut env = HashMap::new();
    env.insert("CARGO_TARGET_DIR".into(), "/tmp/target".into());
    rt_directive(Directive::RunVerify {
        request_id: "req-v".into(),
        cwd: PathBuf::from("/proj"),
        cmd: "cargo".into(),
        args: vec!["test".into(), "--workspace".into()],
        env,
    });
}

#[test]
fn directive_run_shell_round_trip() {
    rt_directive(Directive::RunShell {
        request_id: "req-s".into(),
        cwd: PathBuf::from("/proj"),
        cmd: "gh".into(),
        args: vec!["pr".into(), "create".into(), "--fill".into()],
    });
}

#[test]
fn directive_ping_round_trip() { rt_directive(Directive::Ping); }

#[test]
fn directive_done_round_trip() {
    rt_directive(Directive::Done {
        pr_url: Some("https://github.com/x/y/pull/42".into()),
        branch: "feat/csv-to-json".into(),
        spent_usd: usd("3.27"),
    });
}

#[test]
fn directive_blocked_rfc_round_trip() {
    rt_directive(Directive::BlockedRfc {
        reason: "scope audit exceeded retries".into(),
        rfc_path: PathBuf::from("/proj/.slave/rfcs/2026-05-25-x.md"),
    });
}

#[test]
fn directive_error_round_trip() {
    rt_directive(Directive::Error {
        message: "claude CLI not found".into(),
        retriable: false,
    });
}

#[test]
fn event_hello_round_trip() {
    rt_event(Event::Hello {
        protocol_version: PROTOCOL_VERSION,
        host_name: "claude-code".into(),
        host_version: "2.1.150".into(),
        max_concurrent_agents: 3,
    });
}

#[test]
fn event_agent_complete_round_trip() {
    rt_event(Event::AgentComplete {
        request_id: "req-001".into(),
        final_text: "wrote 4 failing tests".into(),
        final_json: Some(serde_json::json!({"test_files":["tests/login.rs"]})),
        cost_usd: Some(usd("0.18")),
        session_id: Some("sess-abc".into()),
        turns: Some(7),
    });
}

#[test]
fn event_agent_failed_round_trip() {
    rt_event(Event::AgentFailed {
        request_id: "req-001".into(),
        error: "task killed by timeout".into(),
        cost_usd: Some(usd("0.42")),
    });
}

#[test]
fn event_user_response_round_trip() {
    rt_event(Event::UserResponse { request_id: "req-p".into(), response: "approve".into() });
}

#[test]
fn event_verify_result_round_trip() {
    rt_event(Event::VerifyResult {
        request_id: "req-v".into(),
        exit_code: 0,
        stdout: "test result: ok. 19 passed".into(),
        stderr: "".into(),
        duration_ms: 1234,
    });
}

#[test]
fn event_shell_result_round_trip() {
    rt_event(Event::ShellResult {
        request_id: "req-s".into(),
        exit_code: 0,
        stdout: "https://github.com/x/y/pull/42\n".into(),
        stderr: "".into(),
    });
}

#[test]
fn event_heartbeat_round_trip() { rt_event(Event::Heartbeat); }
#[test]
fn event_pause_round_trip() { rt_event(Event::Pause { reason: "user pressed p".into() }); }
#[test]
fn event_resume_round_trip() { rt_event(Event::Resume); }
#[test]
fn event_cancel_round_trip() { rt_event(Event::Cancel); }

#[test]
fn ndjson_framing_is_strictly_one_line() {
    let d = Directive::Ping;
    let line = encode_line(&d).unwrap();
    let newlines = line.chars().filter(|c| *c == '\n').count();
    assert_eq!(newlines, 1, "exactly one terminating newline");
    assert!(!line.trim_end_matches('\n').contains('\n'), "payload must not contain raw newlines");
}
