use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::common::{NEW_VERSION, Server, meta};
use crate::provider_support::{Fleet, assert_observed_failure, call};

const SEED: &str = include_str!("../../data/catalog.json");
const START: &str = include_str!("../fixtures/codex/finished.jsonl");
const FIXTURE_ID: &str = "eeb3a731-d53a-4444-8a6a-4d9d89e76073";
const WAITING: &str = "catalogue read waiting on test gate";
const WARNING: &str = "proxenos: catalog.overlay:";

fn overlay_path(fleet: &Fleet) -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = fleet.root.join("config");
    #[cfg(target_os = "macos")]
    let base = fleet.root.join("Library/Preferences");
    #[cfg(windows)]
    let base = fleet.root.join("appdata");
    base.join("proxenos").join("catalog.json")
}

fn write_overlay(fleet: &Fleet, overlay: Value) {
    let path = overlay_path(fleet);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, overlay.to_string()).unwrap();
}

fn codex_turn(number: usize) -> Value {
    let thread_id = format!("00000000-0000-4000-8000-{number:012}");
    json!({"stdout": START.replace(FIXTURE_ID, &thread_id)})
}

fn listing(server: &mut Server) -> Value {
    server.request(101, "tools/list", json!({}))
}

fn properties<'a>(list: &'a Value, name: &str) -> &'a Value {
    &list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap()["inputSchema"]["properties"]
}

fn default_overlay(model: &str) -> Value {
    json!({"schema_version":1,"providers":[{"id":"codex","default_model":model}]})
}

#[test]
fn overlay_replaces_whole_rows_and_defaults_only_new_starts_after_restart() {
    let fleet = Fleet::new(&["codex"]);
    write_overlay(
        &fleet,
        json!({
            "schema_version": 1,
            "generated_at_epoch_s": 0,
            "providers": [{
                "id": "codex",
                "default_model": "unlisted-default",
                "models": [
                    {"id":"gpt-6.2-sol","efforts":[]},
                    {"id":"000-overlay","efforts":["xhigh","low"]},
                    {"id":"gpt-6-luna"}
                ]
            }]
        }),
    );
    fleet.script(
        "codex",
        json!([
            codex_turn(1),
            codex_turn(2),
            codex_turn(3),
            codex_turn(2),
            codex_turn(4),
            codex_turn(2)
        ]),
    );
    let mut server = fleet.server("claude");
    let list = listing(&mut server);
    let start = properties(&list, "codex");
    let reply = properties(&list, "codex-reply");
    for schema in [start, reply] {
        assert_eq!(
            schema["model"]["examples"],
            json!(["000-overlay", "gpt-6-luna", "gpt-6.2-astra", "gpt-6.2-sol"])
        );
        assert_eq!(
            schema["effort"]["description"],
            "Catalogue effort hints include 000-overlay (low, xhigh), gpt-6.2-astra (medium, xhigh), gpt-6.2-sol (no effort). The CLI decides compatibility."
        );
        assert!(schema["model"].get("default").is_none());
    }
    assert!(
        start["model"]["description"]
            .as_str()
            .unwrap()
            .starts_with("Configured default model is unlisted-default. ")
    );
    assert!(
        !reply["model"]["description"]
            .as_str()
            .unwrap()
            .contains("unlisted-default")
    );
    // An empty effort list is a hint. It does not change validation or flag forwarding.
    let explicit = call(
        &mut server,
        "codex",
        json!({"prompt":"explicit","model":"gpt-6.2-sol","effort":"ultra"}),
    );
    assert_eq!(explicit["observed"]["state"], "finished", "{explicit}");
    assert_eq!(explicit["observed"]["passed"]["model"], "gpt-6.2-sol");
    assert_eq!(explicit["observed"]["passed"]["effort"], "ultra");

    let implicit = call(&mut server, "codex", json!({"prompt":"default"}));
    assert_eq!(implicit["observed"]["state"], "finished", "{implicit}");
    assert!(implicit["observed"]["requested"]["model"].is_null());
    assert_eq!(implicit["observed"]["passed"]["model"], "unlisted-default");
    let thread = implicit["reported"]["thread_id"].as_str().unwrap();

    write_overlay(&fleet, default_overlay("fresh-default"));
    let cached = call(&mut server, "codex", json!({"prompt":"same server"}));
    assert_eq!(cached["observed"]["passed"]["model"], "unlisted-default");
    assert!(server.finish().0.success());
    assert!(
        !server.stderr().contains(WARNING),
        "a stale overlay still applies silently"
    );

    let mut restarted = fleet.server("claude");
    let resumed = call(
        &mut restarted,
        "codex-reply",
        json!({"prompt":"remembered","thread_id":thread}),
    );
    assert_eq!(resumed["observed"]["state"], "finished", "{resumed}");
    assert_eq!(resumed["observed"]["passed"]["model"], "unlisted-default");
    let fresh = call(&mut restarted, "codex", json!({"prompt":"new server"}));
    assert_eq!(fresh["observed"]["passed"]["model"], "fresh-default");
    let reply_override = call(
        &mut restarted,
        "codex-reply",
        json!({"prompt":"override","thread_id":thread,"model":"reply-override"}),
    );
    assert_eq!(
        reply_override["observed"]["passed"]["model"],
        "reply-override"
    );

    let records = fleet.records();
    let passed: Vec<_> = records
        .iter()
        .filter_map(|record| {
            record["args"]
                .as_array()
                .unwrap()
                .windows(2)
                .find(|pair| pair[0] == "-m")
                .map(|pair| pair[1].as_str().unwrap())
        })
        .collect();
    assert_eq!(
        passed,
        [
            "gpt-6.2-sol",
            "unlisted-default",
            "unlisted-default",
            "unlisted-default",
            "fresh-default",
            "reply-override"
        ]
    );
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn invalid_overlay_warns_once_and_leaves_the_whole_embedded_snapshot_available() {
    let fleet = Fleet::new(&["codex"]);
    write_overlay(
        &fleet,
        json!({"schema_version":1,"providers":[
            {"id":"codex","default_model":"discard-this","models":[{"id":"discard-this"}]},
            {"id":"not-a-provider"}
        ]}),
    );
    fleet.script("codex", json!([codex_turn(1)]));
    let mut server = fleet.server("claude");
    let first = listing(&mut server);
    assert_eq!(
        properties(&first, "codex")["model"]["examples"],
        json!(["gpt-6-luna", "gpt-6.2-astra", "gpt-6.2-sol"])
    );
    server.wait_for_stderr("catalog.overlay: catalog.json names an unknown provider.");
    write_overlay(&fleet, default_overlay("changed"));
    assert_eq!(first, listing(&mut server));
    let start = call(&mut server, "codex", json!({"prompt":"embedded default"}));
    assert_eq!(start["observed"]["state"], "finished", "{start}");
    assert!(start["observed"]["passed"]["model"].is_null());
    assert!(server.finish().0.success());
    assert_eq!(server.stderr().matches(WARNING).count(), 1);
}

#[test]
fn catalogue_read_is_lazy_shared_and_independent_of_waiter_cancellation_or_deadline() {
    let fleet = Fleet::new(&["codex"]);
    write_overlay(&fleet, default_overlay("shared-default"));
    fleet.script(
        "codex",
        json!([codex_turn(1), codex_turn(1), codex_turn(2)]),
    );
    let path = fleet.root.join("catalogue.lock");
    fs::File::create(&path).unwrap();
    let gate = fs::File::open(&path).unwrap();
    gate.lock().unwrap();
    let start_server = || {
        let mut command = fleet.command("claude");
        command.env("PROXENOS_TEST_CATALOG_LOCK", &path);
        Server::start_command(command)
    };
    let mut server = start_server();
    assert!(server.initialize("2025-11-25")["result"].is_object());
    assert!(
        server.request(1, "server/discover", json!({"_meta":meta(NEW_VERSION)}))["result"]
            .is_object()
    );

    let invalid = call(
        &mut server,
        "codex",
        json!({"prompt":"bad","effort":"unsupported"}),
    );
    assert_observed_failure(&invalid, "invalid_request", "effort");
    let invalid = call(&mut server, "codex", json!({"prompt":"-"}));
    assert_observed_failure(&invalid, "invalid_request", "lone dash");
    let explicit = call(
        &mut server,
        "codex",
        json!({"prompt":"explicit","model":"caller-choice"}),
    );
    assert_eq!(explicit["observed"]["state"], "finished", "{explicit}");
    let thread = explicit["reported"]["thread_id"].as_str().unwrap();
    let reply = call(
        &mut server,
        "codex-reply",
        json!({"prompt":"reply","thread_id":thread}),
    );
    assert_eq!(reply["observed"]["state"], "finished", "{reply}");
    assert_eq!(reply["observed"]["passed"]["model"], "caller-choice");
    assert!(server.finish().0.success());
    assert!(
        !server.stderr().contains(WAITING),
        "early requests loaded the catalogue"
    );

    let mut server = start_server();
    server.initialize("2025-11-25");
    server.send(&json!({"jsonrpc":"2.0","id":22,"method":"tools/list","params":{}}));
    server.wait_for_stderr(WAITING);
    server.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":22}}),
    );
    server.wait_for_stderr("catalogue list wait cancelled");

    let before = fleet.records();
    let short = call(
        &mut server,
        "codex",
        json!({"prompt":"wait","timeout_ms":400}),
    );
    assert_observed_failure(
        &short,
        "timeout",
        "Loading the model catalogue exceeded the call's deadline",
    );
    assert_eq!(fleet.records(), before, "timed-out start ran a CLI");
    gate.unlock().unwrap();

    let list = listing(&mut server);
    assert!(
        properties(&list, "codex")["model"]["description"]
            .as_str()
            .unwrap()
            .contains("shared-default")
    );
    let recovered = call(&mut server, "codex", json!({"prompt":"after the deadline"}));
    assert_eq!(recovered["observed"]["state"], "finished", "{recovered}");
    assert_eq!(recovered["observed"]["passed"]["model"], "shared-default");
    assert!(server.finish().0.success());
    assert_eq!(server.stderr().matches(WAITING).count(), 1);
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn a_full_overlay_truncates_whole_sorted_entries_and_keeps_listings_below_the_doctor_limit() {
    let fleet = Fleet::new(&[
        "agy",
        "claude",
        "codex",
        "copilot",
        "cursor-agent",
        "grok",
        "kimi",
    ]);
    let seed: Value = serde_json::from_str(SEED).unwrap();
    let long_ids: Vec<_> = (0..32)
        .map(|i| format!("{i:02}-{}", "é".repeat(118)))
        .collect();
    let mut rows = Vec::new();
    for row in seed["providers"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        let seeds = row["models"].as_array().unwrap().len();
        let models: Vec<_> = long_ids[..32 - seeds]
            .iter()
            .rev()
            .map(|id_value| {
                if matches!(id, "claude" | "codex" | "copilot" | "grok") {
                    json!({"id":id_value,"efforts":["low","medium","high","xhigh"]})
                } else {
                    json!({"id":id_value})
                }
            })
            .collect();
        rows.push(json!({"id":id,"default_model":"d".repeat(256),"models":models}));
    }
    let overlay = json!({"schema_version":1,"providers":rows});
    assert!(overlay.to_string().len() <= 64 * 1024);
    write_overlay(&fleet, overlay);

    for client in [
        "antigravity",
        "claude",
        "codex",
        "copilot",
        "cursor",
        "grok",
        "kimi",
    ] {
        let mut server = fleet.server(client);
        let list = listing(&mut server);
        assert!(list.to_string().len() < 1 << 20);
        for provider in [
            "antigravity",
            "claude",
            "codex",
            "copilot",
            "cursor",
            "grok",
            "kimi",
        ] {
            if provider == client {
                continue;
            }
            for name in [provider.to_owned(), format!("{provider}-reply")] {
                let schema = properties(&list, &name);
                if name == "cursor-reply" {
                    assert!(schema.get("model").is_none());
                    continue;
                }
                let description = schema["model"]["description"].as_str().unwrap();
                let added = if provider == "antigravity" && name.ends_with("-reply") {
                    let without_note = description.split_once("Example model IDs").unwrap().1;
                    without_note.len() + " Example model IDs".len()
                } else {
                    description.len()
                };
                assert!(added <= 2048, "{name} uses {added} bytes");
                assert!(description.ends_with("More catalogue entries omitted."));
                let examples = schema["model"]["examples"].as_array().unwrap();
                assert!(!examples.is_empty());
                assert_eq!(
                    *examples,
                    json!(long_ids[..examples.len()])
                        .as_array()
                        .unwrap()
                        .to_vec()
                );
                for id in &long_ids[..examples.len()] {
                    assert!(description.contains(id), "{name} lost model {id}");
                }
                let omitted = &long_ids[examples.len()];
                assert!(!description.contains(omitted));
                assert!(added + 2 + omitted.len() > 2048);
                if matches!(provider, "claude" | "codex" | "copilot" | "grok") {
                    let effort = schema["effort"]["description"].as_str().unwrap();
                    assert!(effort.len() <= 2048);
                    assert!(effort.ends_with("More catalogue entries omitted."));
                    assert!(
                        effort.contains(&format!("{} (low, medium, high, xhigh)", long_ids[0]))
                    );
                    assert!(!effort.contains(&long_ids[10]));
                }
            }
        }
        assert!(server.finish().0.success());
        assert!(!server.stderr().contains(WARNING));
    }
}
