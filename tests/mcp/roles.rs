use serde_json::json;

use crate::provider_support::{Fleet, assert_observed_failure, call};

#[test]
fn provider_schemas_advertise_the_same_optional_role_names() {
    let fleet = Fleet::new(&["codex", "agy", "kimi", "claude", "copilot", "grok"]);
    for (client, providers) in [
        ("codex", &["claude"][..]),
        (
            "claude",
            &["antigravity", "codex", "copilot", "grok", "kimi"][..],
        ),
    ] {
        let mut server = fleet.server(client);
        let list = server.request(1, "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        for provider in providers {
            for (name, required) in [
                (provider.to_string(), json!(["prompt"])),
                (format!("{provider}-reply"), json!(["prompt", "thread_id"])),
            ] {
                let schema =
                    &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
                let expert = &schema["properties"]["expert"];
                assert_eq!(expert["type"], "string", "{name}");
                assert_eq!(
                    expert["enum"],
                    json!(["code_reviewer", "debugger", "claim_verifier"]),
                    "{name}"
                );
                let description = expert["description"].as_str().unwrap();
                assert!(description.contains("advice"), "{name}: {description}");
                assert!(description.contains("permission"), "{name}: {description}");
                assert_eq!(schema["required"], required, "{name}");
            }
        }
        assert!(server.finish().0.success());
    }
    assert!(fleet.records().is_empty(), "listing must not invoke a CLI");
}

#[test]
fn invalid_experts_are_refused_before_any_cli_launch() {
    let fleet = Fleet::new(&["agy"]);
    let mut server = fleet.server("claude");
    for expert in [json!("architect"), json!(""), json!(null), json!(42)] {
        let refused = call(
            &mut server,
            "antigravity",
            json!({"prompt": "Describe the expected behavior.", "expert": expert}),
        );
        assert_observed_failure(
            &refused,
            "invalid_request",
            "Unknown expert. Choose one of: code_reviewer, debugger, claim_verifier.",
        );
        assert_eq!(
            refused["observed"]["requested"].get("expert"),
            Some(&expert)
        );
        assert!(refused["observed"]["passed"].is_null());
    }
    assert!(
        fleet.records().is_empty(),
        "invalid arguments reached a CLI"
    );
}
