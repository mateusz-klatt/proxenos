use std::time::SystemTime;

use chrono::{DateTime, FixedOffset, SecondsFormat, TimeDelta, Utc};
use serde_json::{Value, json};

use super::usage;
use crate::provider_support::Fleet;

const FIRST_GET: &str =
    include_str!("../fixtures/copilot/redacted-usage-macos-gh-usage.stdout.http");
const REPEAT_GET: &str =
    include_str!("../fixtures/copilot/redacted-usage-macos-gh-usage-repeat.stdout.http");

#[test]
fn copilot_reports_the_captured_overage_and_hides_account_details() {
    let fleet = Fleet::new(&["gh"]);
    fleet.script("gh", json!([{"stdout":FIRST_GET}, {"stdout":REPEAT_GET}]));
    let mut server = fleet.server("copilot");
    let expected = json!({
        "source":"github_account_get",
        "plan":"individual_max",
        "observed_at_unix_seconds":1796079558,
        "windows":[{
            "bucket":"premium_interactions",
            "period":"monthly",
            "used_percent":100.0,
            "duration_minutes":null,
            "resets_at_unix_seconds":1796083200,
            "used":21180.6,
            "entitlement":20000.0,
            "remaining":-1180.6,
            "overage_count":948.0,
            "overage_entitlement":1000.0,
            "overage_permitted":true,
            "token_based_billing":true
        }],
        "model_prices":null
    });
    for step in 0..2 {
        if step == 1 {
            super::stub_version(
                &fleet,
                "gh",
                include_str!("../fixtures/copilot/captured-usage-macos-gh-version.stdout.txt"),
            );
        }
        let mut report = usage(&mut server, json!({"providers":["copilot"],"full":true}));
        // The synthetic responses below test freshness independently of the capture date.
        let quota = report["copilot"].as_object_mut().unwrap();
        quota.remove("status");
        quota.remove("routable");
        assert_eq!(report["copilot"], expected);
    }
    fleet.assert_steps_remaining("gh", 0);
}

fn http_date(at: DateTime<Utc>) -> String {
    format!("Date: {}\n", at.format("%a, %d %b %Y %H:%M:%S GMT"))
}

fn response(headers: &str, body: &Value) -> String {
    format!("HTTP/2.0 200 OK\n{headers}\n{body}")
}

fn monthly(snapshot: DateTime<Utc>, reset: DateTime<Utc>) -> Value {
    json!({
        "copilot_plan":"individual_pro",
        "quota_reset_date_utc":reset.to_rfc3339_opts(SecondsFormat::Millis, true),
        "quota_snapshots":{"premium_interactions":{
            "entitlement":500,
            "remaining":375,
            "percent_remaining":75,
            "unlimited":false,
            "timestamp_utc":snapshot.to_rfc3339_opts(SecondsFormat::Millis, true)
        }}
    })
}

#[test]
fn copilot_requires_a_current_uncached_snapshot_to_route() {
    let fleet = Fleet::new(&["gh"]);
    let mut server = fleet.server("codex");
    let now = DateTime::<Utc>::from(SystemTime::now());
    let snapshot = now - TimeDelta::seconds(2);
    let recent = now - TimeDelta::seconds(30);
    let old = now - TimeDelta::seconds(61);
    let future = now + TimeDelta::hours(1);
    let reset = now + TimeDelta::days(1);
    let mut recent_quota = monthly(recent, reset);
    let offset = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();
    recent_quota["quota_snapshots"]["premium_interactions"]["timestamp_utc"] =
        json!(recent.with_timezone(&offset).to_rfc3339());
    let fresh = monthly(snapshot, reset);
    let mut no_reset = fresh.clone();
    no_reset["quota_reset_date_utc"] = Value::Null;
    let with_age = format!("{}aGe: 0\n", http_date(snapshot));
    let cases = [
        (response(&http_date(recent), &recent_quota), "available"),
        (response(&http_date(old), &monthly(old, reset)), "stale"),
        (response(&with_age, &fresh), "cached"),
        (response(&http_date(now), &fresh), "cached"),
        (
            response(&http_date(snapshot), &monthly(snapshot, now)),
            "stale",
        ),
        (response("", &fresh), "freshness_unknown"),
        (response("Date: malformed\n", &fresh), "freshness_unknown"),
        (
            response("Date: Mon, 30 ??? 2026 22:59:18 GMT\n", &fresh),
            "freshness_unknown",
        ),
        (
            response(&http_date(snapshot), &no_reset),
            "freshness_unknown",
        ),
        (
            response(&http_date(snapshot - TimeDelta::seconds(1)), &fresh),
            "freshness_unknown",
        ),
        (
            response(
                &http_date(future + TimeDelta::seconds(1)),
                &monthly(future, reset),
            ),
            "cached",
        ),
        (
            response(&http_date(future), &monthly(future, reset)),
            "freshness_unknown",
        ),
    ];
    fleet.script(
        "gh",
        Value::Array(
            cases
                .iter()
                .map(|(stdout, _)| json!({"stdout":stdout}))
                .collect(),
        ),
    );
    for (_, status) in cases {
        let report = usage(&mut server, json!({"providers":["copilot"]}));
        let copilot = &report["copilot"];
        assert_eq!(copilot["status"], status, "{copilot}");
        assert_eq!(copilot["routable"], status == "available");
        assert_eq!(copilot["windows"][0]["used_percent"], 25.0);
        assert_eq!(copilot["windows"][0]["used"], 125.0);
    }
}

#[test]
fn copilot_keeps_plan_only_and_invalid_account_reports_nonroutable() {
    let fleet = Fleet::new(&["gh"]);
    let mut server = fleet.server("codex");
    let plan_only = json!({"copilot_plan":"private-plan@example.invalid","quota_snapshots":{
        "premium_interactions":{"unlimited":true,"entitlement":0,"remaining":0,"percent_remaining":100}
    }});
    let contradictory = json!({"quota_snapshots":{"premium_interactions":{
        "entitlement":500,"remaining":600,"percent_remaining":90,"unlimited":false
    }}});
    fleet.script(
        "gh",
        json!([
            {"stdout":response("", &plan_only)},
            {"stdout":response("", &json!({"quota_snapshots":{}}))},
            {"stdout":"no HTTP headers"},
            {"stdout":"HTTP/1.1 403 Forbidden\n\n{}"},
            {"stdout":"HTTP/1.1 200 OK\n\nnot JSON"},
            {"stdout":response("", &contradictory)}
        ]),
    );
    let report = usage(&mut server, json!({"providers":["copilot"]}));
    assert_eq!(
        report["copilot"],
        json!({"status":"plan_only","source":"github_account_get","routable":false,"plan":"other","windows":null})
    );
    for reason in [
        "quota_not_reported",
        "invalid_report",
        "invalid_report",
        "invalid_report",
        "invalid_report",
    ] {
        let report = usage(&mut server, json!({"providers":["copilot"]}));
        assert_eq!(report["copilot"]["status"], "unavailable");
        assert_eq!(report["copilot"]["reason"], reason);
        assert_eq!(report["copilot"]["routable"], false);
    }
}
