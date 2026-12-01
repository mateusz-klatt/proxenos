use std::fs::{File, read_to_string};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{WAIT, text};
use crate::provider_support::Fleet;

use super::usage;

pub(super) fn billing_step(response: &str) -> Value {
    // Keep serving after a reply. The reader stops the agent without waiting for EOF.
    // A stub already running its exit handlers could be killed during a profile write.
    json!({
        "rpc":[
            {"expect":"initialize"},
            {"expect":"_x.ai/billing","send":response}
        ],
        "sleep_ms":60_000
    })
}

#[test]
fn grok_ignores_unrelated_frames_and_stops_its_group_after_billing() {
    let fleet = Fleet::new(&["grok"]);
    let leader = fleet.root.join("leader.lock");
    let descendant = fleet.root.join("descendant.lock");
    let stay_open = fleet.root.join("keep-pipes-open");
    let stream =
        include_str!("../fixtures/grok/synthetic-usage-acp-billing-notifications.stdout.jsonl");
    let mut step = billing_step("");
    step["hold_file"] = json!(leader);
    step["pipe_holding_descendant"] = json!(descendant);
    step["wait_for"] = json!(stay_open);
    step["stdout"] = json!(format!("non-JSON diagnostic\n{stream}"));
    step["stderr"] = json!("SYNTHETIC_IGNORED");
    fleet.script("grok", json!([step]));

    let mut server = fleet.server("grok");
    let before = Instant::now();
    server.start_call(9, "usage", json!({"providers":["grok"]}));
    let frame = server
        .next_frame(before + Duration::from_secs(8))
        .expect("billing should return while the peer would still be holding its pipes");
    assert_eq!(frame["id"], 9);
    let payload = text(&frame);
    assert!(!payload.contains("SYNTHETIC_IGNORED"), "{payload}");
    let reply: Value = serde_json::from_str(payload).unwrap();
    let report = &reply["providers"]["grok"];
    assert_eq!(report["source"], "grok_acp_billing");
    assert_eq!(report["plan"], "SuperGrok Plus");
    assert_eq!(report["windows"][0]["used_percent"], 42.5);
    assert_eq!(report["routable"], false);
    for lock in [leader, descendant] {
        let witness = File::options().write(true).open(lock).unwrap();
        let until = Instant::now() + WAIT;
        while witness.try_lock().is_err() {
            assert!(
                Instant::now() < until,
                "the Grok process group retained a lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let requests = read_to_string(fleet.root.join("grok.rpc.jsonl")).unwrap();
    assert_eq!(
        requests,
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"_x.ai/billing","params":{}}"#,
            "\n"
        )
    );
    let records = fleet.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["args"], json!(["--version"]));
    assert_eq!(records[1]["args"], json!(["agent", "stdio"]));
    assert!(server.finish().0.success());
    assert!(!server.stderr().contains("SYNTHETIC_IGNORED"));
}

#[test]
fn grok_reports_fixed_diagnostics_for_captured_billing_errors() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([
            billing_step(include_str!(
                "../fixtures/grok/usage-acp-billing-extension.stdout.json"
            )),
            billing_step(include_str!(
                "../fixtures/grok/usage-acp-billing.stdout.json"
            ))
        ]),
    );
    let mut server = fleet.server("grok");
    for (reason, detail) in [
        (
            "authentication",
            "Sign in to Grok to read subscription usage.",
        ),
        (
            "method_not_found",
            "The installed Grok CLI does not expose ACP billing.",
        ),
    ] {
        let response = usage(&mut server, json!({"providers":["grok"],"full":true}));
        assert_eq!(
            response["grok"],
            json!({"status":"unavailable","reason":reason,"detail":detail,"routable":false})
        );
    }
}

#[test]
fn grok_refuses_invalid_or_incomplete_billing_frames() {
    let fleet = Fleet::new(&["grok"]);
    let cases = [
        ("", true, "invalid_report"),
        (
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}",
            true,
            "invalid_report",
        ),
        ("{\"jsonrpc\":\"2.0\",\"id\":2}\n", false, "invalid_report"),
        (
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{},\"error\":{}}\n",
            false,
            "invalid_report",
        ),
        (
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{}}\n",
            false,
            "invalid_report",
        ),
        (
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32603,\"message\":\"private diagnostic\"}}\n",
            false,
            "unavailable",
        ),
    ];
    let mut steps = cases
        .iter()
        .map(|(line, close_output, _)| {
            let mut step = billing_step(line);
            if *close_output {
                step["sleep_ms"] = json!(0);
            }
            step
        })
        .collect::<Vec<_>>();
    steps.push(billing_step(&"x".repeat((256 << 10) + 1)));
    fleet.script("grok", json!(steps));
    let mut server = fleet.server("grok");
    for reason in cases
        .map(|(_, _, reason)| reason)
        .into_iter()
        .chain(["capture"])
    {
        let response = usage(&mut server, json!({"providers":["grok"]}));
        assert_eq!(
            response["grok"],
            json!({"status":"unavailable","reason":reason,"routable":false})
        );
    }
}

#[test]
fn grok_discards_large_stderr_and_reports_missing_billing_response() {
    let fleet = Fleet::new(&["grok"]);
    let mut step = billing_step("");
    step["stderr"] = json!("private diagnostic".repeat(32_768));
    step["sleep_ms"] = json!(0);
    fleet.script("grok", json!([step]));
    let mut server = fleet.server("grok");
    let response = usage(&mut server, json!({"providers":["grok"]}));
    assert_eq!(response["grok"]["reason"], "invalid_report");
    assert!(server.finish().0.success());
    assert!(!server.stderr().contains("private diagnostic"));
}
