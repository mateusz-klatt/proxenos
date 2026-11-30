use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use crate::provider_support::Fleet;

use super::grok::billing_step;
use super::usage;

fn synthetic_billing(start: DateTime<Utc>, end: DateTime<Utc>, plan: Value) -> Value {
    json!({
        "config":{
            "creditUsagePercent":42.5,
            "currentPeriod":{
                "type":"USAGE_PERIOD_TYPE_WEEKLY",
                "start":start.to_rfc3339(),
                "end":end.to_rfc3339()
            }
        },
        "subscription_tier":plan
    })
}

fn synthetic_step(result: &Value) -> Value {
    let response = json!({"jsonrpc":"2.0","id":2,"result":result});
    billing_step(&format!("{response}\n"))
}

#[test]
fn grok_reports_the_weekly_credits_and_plan_from_the_signed_in_capture() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([billing_step(include_str!(
            "../fixtures/grok/captured-usage-acp-billing-holzera-2026-12-01.stdout.json"
        ))]),
    );
    let mut server = fleet.server("grok");
    let report = usage(&mut server, json!({"providers":["grok"],"full":true}));
    let status = report["grok"]["status"].as_str().unwrap();
    assert!(matches!(status, "freshness_unknown" | "stale"));
    assert_eq!(
        report["grok"],
        json!({
            "status":status,
            "source":"grok_acp_billing",
            "routable":false,
            "plan":"SuperGrok Plus",
            "windows":[{
                "bucket":"credits",
                "period":"weekly",
                "used_percent":100.0,
                "duration_minutes":10_080,
                "starts_at_unix_seconds":1_795_765_939,
                "resets_at_unix_seconds":1_796_370_739
            }],
            "model_prices":null
        })
    );
}

#[test]
fn grok_distinguishes_expired_periods_from_unknown_freshness_without_routing() {
    let fleet = Fleet::new(&["grok"]);
    let now = DateTime::<Utc>::from(SystemTime::now());
    let cases = [
        (
            now - TimeDelta::days(1),
            now + TimeDelta::days(6),
            json!("private-tier-label"),
            json!("other"),
            "freshness_unknown",
        ),
        (
            now - TimeDelta::days(8),
            now - TimeDelta::days(1),
            Value::Null,
            Value::Null,
            "stale",
        ),
    ];
    let steps: Vec<_> = cases
        .iter()
        .map(|(start, end, plan, _, _)| {
            synthetic_step(&synthetic_billing(*start, *end, plan.clone()))
        })
        .collect();
    fleet.script("grok", json!(steps));
    let mut server = fleet.server("codex");
    for (start, end, _, plan, status) in cases {
        let report = usage(&mut server, json!({"providers":["grok"]}));
        assert_eq!(
            report["grok"],
            json!({
                "status":status,
                "source":"grok_acp_billing",
                "routable":false,
                "plan":plan,
                "windows":[{
                    "bucket":"credits",
                    "period":"weekly",
                    "used_percent":42.5,
                    "duration_minutes":10_080,
                    "starts_at_unix_seconds":start.timestamp(),
                    "resets_at_unix_seconds":end.timestamp()
                }]
            })
        );
    }
}

#[test]
fn grok_rejects_malformed_or_unsupported_credit_windows() {
    let fleet = Fleet::new(&["grok"]);
    let now = DateTime::<Utc>::from(SystemTime::now());
    let good = synthetic_billing(now, now + TimeDelta::days(7), json!("SuperGrok Plus"));
    let mut steps = vec![synthetic_step(&json!({"config":{}}))];
    for (field, invalid) in [
        ("/config/creditUsagePercent", json!(101)),
        (
            "/config/currentPeriod/type",
            json!("USAGE_PERIOD_TYPE_MONTHLY"),
        ),
        ("/config/currentPeriod/start", json!("not a timestamp")),
        ("/config/currentPeriod/end", json!("not a timestamp")),
        ("/config/currentPeriod/end", json!(now.to_rfc3339())),
    ] {
        let mut reading = good.clone();
        *reading.pointer_mut(field).unwrap() = invalid;
        steps.push(synthetic_step(&reading));
    }
    let step_count = steps.len();
    fleet.script("grok", json!(steps));
    let mut server = fleet.server("codex");
    for _ in 0..step_count {
        let report = usage(&mut server, json!({"providers":["grok"]}));
        assert_eq!(report["grok"]["status"], "unavailable");
        assert_eq!(report["grok"]["reason"], "invalid_report");
        assert_eq!(report["grok"]["routable"], false);
        assert!(report["grok"].get("windows").is_none());
    }
}
