mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};

use common::mock_server::{serve, stream};

#[test]
fn only_a_completed_run_replaces_the_output_file() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let notes = cwd.join("notes.md");
    fs::write(&notes, "earlier result").unwrap();
    let interim = || {
        stream(&[
            json!({"type": "response.output_text.delta", "delta": "Let me look."}),
            json!({
                "type": "response.output_item.done", "output_index": 0,
                "item": {
                    "type": "function_call", "name": "read_file", "call_id": "c1",
                    "arguments": r#"{"path":"notes.md"}"#
                }
            }),
        ])
    };

    // The model announces its work and calls a tool, then the API fails.
    let rejected = "400 Bad Request\r\nConnection: close\r\n\r\noffline failure".to_owned();
    let failed = exec(cwd, vec![interim(), rejected]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(
        String::from_utf8_lossy(&failed.stdout).contains("Let me look."),
        "{failed:?}"
    );
    assert_eq!(fs::read_to_string(&notes).unwrap(), "earlier result");
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("notes.md not written"),
        "{failed:?}"
    );

    let answer = stream(&[json!({"type": "response.output_text.delta", "delta": "Final notes."})]);
    let completed = exec(cwd, vec![interim(), answer]);
    assert!(completed.status.success(), "{completed:?}");
    assert_eq!(fs::read_to_string(&notes).unwrap(), "Final notes.");
}

#[test]
fn a_json_run_reports_an_invalid_providers_file_on_stdout() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("providers.json"), "{ not json").unwrap();
    for args in [["exec", "hi", "--json"], ["-p", "hi", "--json"]] {
        let run = Command::new(env!("CARGO_BIN_EXE_sakana"))
            .current_dir(home.path())
            .env("SAKANA_HOME", home.path())
            .args(args)
            .output()
            .unwrap();
        let event: Value = serde_json::from_slice(&run.stdout)
            .unwrap_or_else(|e| panic!("expected one event ({e}): {run:?}"));
        assert_eq!(event["type"], "turn.failed");
        let message = event["error"]["message"].as_str().unwrap();
        assert!(message.contains("providers.json"), "{message}");
        assert_eq!(String::from_utf8_lossy(&run.stderr), "");
        assert_eq!(run.status.code(), Some(1));
    }
}

/// Run `sakana exec -o notes.md`, answering its model requests in order.
fn exec(cwd: &Path, replies: Vec<String>) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sakana"))
        .current_dir(cwd)
        .env("HOME", cwd)
        .env("SAKANA_HOME", cwd)
        .env("SAKANA_API_KEY", "dummy")
        .env("SAKANA_BASE_URL", serve(replies))
        .env("SAKANA_MAX_RETRIES", "0")
        .env("NO_PROXY", "127.0.0.1")
        .env_remove("SAKANA_MODEL")
        .env_remove("SAKANA_REASONING_EFFORT")
        .args(["exec", "draft", "-o", "notes.md"])
        .output()
        .unwrap()
}
