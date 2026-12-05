//! MCP behaviour of the binary built with the release feature set.
#![cfg(not(feature = "test-tools"))]

#[allow(dead_code)]
mod common;

use common::{Server, text};
use serde_json::{Value, json};

#[test]
fn a_release_build_lists_only_shared_tools_and_refuses_the_test_ones() {
    let (mut server, _) = Server::initialized("2025-11-25");
    let listed = server.request(1, "tools/list", json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(names, ["await", "cancel", "usage"]);
    for (id, name) in [
        (2, "test_echo"),
        (3, "test_panic"),
        (4, "test_wait"),
        (5, "test_run"),
        (6, "test_background_advance_time"),
        (7, "test_usage_shift_clocks"),
    ] {
        let refused = server.call(id, name, json!({}));
        assert_eq!(refused["error"]["code"], -32602, "{name}: {refused}");
    }
    let (status, _) = server.finish();
    assert!(status.success());
}

#[test]
fn a_release_build_retains_a_background_failure_for_a_missing_provider() {
    let (mut server, _) = Server::initialized("2025-11-25");
    let response = server.call(1, "codex", json!({"prompt": "check", "wait": false}));
    let started: Value = serde_json::from_str(text(&response)).unwrap();
    assert_eq!(started["state"], "running", "{started}");
    let handle = started["handle"].as_str().expect("a background handle");

    for id in [2, 3] {
        let response = server.call(id, "await", json!({"handles": [handle]}));
        let awaited: Value = serde_json::from_str(text(&response)).unwrap();
        assert_eq!(awaited["satisfied"], true, "{awaited}");
        let entry = &awaited["results"][0];
        assert_eq!(entry["handle"], handle);
        assert_eq!(entry["provider"], "codex");
        assert_eq!(entry["state"], "failed");
        let result = &entry["result"];
        assert_eq!(result["failure"]["kind"], "not_found");
        assert_eq!(result["failure"]["source"], "observed");
        assert_eq!(result["observed"]["attempts"], json!([]));
    }

    let (status, _) = server.finish();
    assert!(status.success());
}
