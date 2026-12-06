//! Account reads go through the compiled MCP server and local providers with inline synthetic account responses.
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{Server, WAIT, text};
use crate::provider_support::Fleet;

#[path = "usage_antigravity.rs"]
mod antigravity;
#[path = "usage_claude.rs"]
mod claude;
#[path = "usage_copilot.rs"]
mod copilot;
#[path = "usage_grok.rs"]
mod grok;
#[path = "usage_grok_report.rs"]
mod grok_report;
#[path = "usage_kimi.rs"]
mod kimi;

// Synthetic GitHub CLI account response with a plan and no quota snapshot.
const COPILOT_PLAN: &str = "HTTP/2 200 OK\n\n{\"copilot_plan\":\"individual\"}";

fn unix_seconds() -> i64 {
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(since_epoch.as_secs()).unwrap()
}

/// Removes the read time every Kimi report carries and checks it lies within the call.
fn take_read_at(report: &mut Value, from: i64) -> i64 {
    let to = unix_seconds();
    let read_at = report
        .as_object_mut()
        .unwrap()
        .remove("read_at_unix_seconds")
        .and_then(|read_at| read_at.as_i64())
        .unwrap_or_else(|| panic!("a Kimi report carries its read time: {report}"));
    assert!(
        (from..=to).contains(&read_at),
        "{read_at} not in {from}..={to}"
    );
    read_at
}

fn usage(server: &mut Server, args: Value) -> Value {
    let frame = server.call(7, "usage", args);
    assert_ne!(frame["result"]["isError"], true, "{frame}");
    let body: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_eq!(body["schema_version"], 1);
    body["providers"].clone()
}

pub(super) fn stub_version(fleet: &Fleet, cli: &str, stdout: &str) {
    std::fs::write(
        fleet.root.join(format!("{cli}.version")),
        json!({"stdout": stdout}).to_string(),
    )
    .unwrap();
}

fn measured_usage_fleet(clis: &[&str]) -> Fleet {
    let fleet = Fleet::new(clis);
    for (cli, version) in [
        (
            "claude",
            include_str!("../fixtures/claude/captured-usage-version-macos-2026-11-30.stdout.txt"),
        ),
        (
            "agy",
            include_str!("../fixtures/antigravity/captured-version-macos-2026-11-30.stdout.txt"),
        ),
        (
            "kimi",
            include_str!("../fixtures/kimi/captured-usage-version-linux-2026-12-04.stdout.txt"),
        ),
    ] {
        if clis.contains(&cli) {
            stub_version(&fleet, cli, version);
        }
    }
    fleet
}

/// Wrap an inline synthetic Codex app-server JSON-RPC response in a scripted dialogue.
fn synthetic_rpc(result: Value) -> Value {
    json!({"rpc":[
        {"expect":"initialize","send":format!("{}\n",json!({"id":1,"result":{"userAgent":"synthetic-fixture","codexHome":"private-path"}}))},
        {"expect":"initialized"},
        {"expect":"account/rateLimits/read","send":format!("{}\n{result}\n", json!({"id":2,"method":"account/updated","params":{"private":"unrelated"}}))}
    ]})
}

#[test]
fn shared_usage_reports_selected_windows_and_plan_without_private_fields() {
    let fleet = Fleet::new(&["codex"]);
    // Synthetic Codex GetAccountRateLimitsResponse payload.
    let snapshot = json!({
        "rateLimits":{"limitId":"codex","planType":"plus","primary":{"usedPercent":99}},
        "rateLimitsByLimitId":{
            "codex":{"primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":1700000000}},
            "codex_bengalfox":{"primary":null,"secondary":{"usedPercent":62,"windowDurationMins":null,"resetsAt":null}}
        },
        "ordinaryUsageAllowed":false,"accountId":"private-account",
        "rateLimitResetCredits":{"credits":[{"description":"private-credit"}]}
    });
    let result = json!({"id":2,"result":snapshot});
    fleet.script(
        "codex",
        json!([synthetic_rpc(result.clone()), synthetic_rpc(result)]),
    );
    let mut server = fleet.server("codex");
    let listing = server.request(1, "tools/list", json!({}));
    let tool = listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "usage")
        .unwrap();
    assert_eq!(
        tool["inputSchema"]["properties"]["providers"]["items"]["enum"],
        json!(["codex", "claude", "antigravity", "kimi", "grok", "copilot"])
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["providers"]["maxItems"],
        6
    );
    let expected_windows = json!([
        {"bucket":"codex","period":"primary","used_percent":25,"duration_minutes":300,"resets_at_unix_seconds":1700000000},
        {"bucket":"codex_bengalfox","period":"secondary","used_percent":62,"duration_minutes":null,"resets_at_unix_seconds":null}
    ]);
    let summary = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        summary,
        json!({
            "codex":{
                "status":"available",
                "plan":"plus",
                "windows":expected_windows,
                "ordinary_usage_allowed":false,
                "rate_limit_reached_type":null,
                "spend_control_reached":null
            }
        })
    );
    let full = usage(&mut server, json!({"providers":["codex"],"full":true}));
    let mut expected = summary;
    expected["codex"]["model_prices"] = Value::Null;
    assert_eq!(full, expected);
    let requests = std::fs::read_to_string(fleet.root.join("codex.rpc.jsonl")).unwrap();
    let frames: Vec<Value> = requests
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 6);
    for [initialize, initialized, read] in frames.as_chunks::<3>().0 {
        assert_eq!(initialize["id"], 1);
        assert_eq!(initialize["method"], "initialize");
        assert_eq!(initialized["method"], "initialized");
        assert_eq!(
            read,
            &json!({"id":2,"method":"account/rateLimits/read","params":{"excludeResetCreditDetails":true}})
        );
    }
    let args: Vec<Value> = fleet
        .records()
        .into_iter()
        .map(|record| record["args"].clone())
        .collect();
    assert_eq!(
        args,
        [
            json!(["--version"]),
            json!(["app-server", "--listen", "stdio://"]),
            json!(["--version"]),
            json!(["app-server", "--listen", "stdio://"]),
        ]
    );
}

#[test]
fn usage_refuses_cursor_as_an_invalid_request() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let mut server = fleet.server("codex");
    let frame = server.call(1, "usage", json!({"providers":["cursor"]}));
    assert_eq!(frame["result"]["isError"], true, "{frame}");
    let error: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_eq!(error["failure"]["kind"], "invalid_request", "{frame}");
    assert!(fleet.records().is_empty());
}

#[test]
fn malformed_requests_do_not_launch_a_cli_and_missing_sources_stay_independent() {
    let fleet = Fleet::new(&["gh"]);
    let mut server = fleet.server("copilot");
    for args in [
        json!({}),
        json!({"providers":[]}),
        json!({"providers":["copilot","copilot"]}),
        json!({"providers":["unknown"]}),
        json!({"providers":["copilot"],"full":"yes"}),
        json!({"providers":["codex"],"view":true}),
    ] {
        let frame = server.call(7, "usage", args);
        assert_eq!(frame["result"]["isError"], true);
        let err: Value = serde_json::from_str(text(&frame)).unwrap();
        assert_eq!(err["failure"]["kind"], "invalid_request");
    }
    assert!(fleet.records().is_empty());
    fleet.script("gh", json!([{"stdout":COPILOT_PLAN}]));
    assert_eq!(
        usage(&mut server, json!({"providers":["codex","copilot"]})),
        json!({
            "codex":{"status":"unavailable","reason":"not_found"},
            "copilot":{
                "status":"plan_only","source":"github_account_get","routable":false,
                "plan":"individual","windows":null
            }
        })
    );
}

#[test]
fn all_providers_share_one_envelope_and_only_verified_commands_run() {
    let fleet = measured_usage_fleet(&["claude", "agy", "gh", "grok", "kimi"]);
    for cli in ["claude", "agy", "gh", "kimi"] {
        fleet.script(cli, json!([{"code":1,"stderr":"private@example.invalid"}]));
    }
    fleet.script(
        "grok",
        json!([grok::billing_step(include_str!(
            "../fixtures/grok/usage-acp-billing.stdout.json"
        ))]),
    );
    let mut command = fleet.command("claude");
    command
        .env("GH_DEBUG", "api")
        .env("TZ", "Pacific/Honolulu")
        .env("CLAUDECODE", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let from = unix_seconds();
    let mut reports = usage(
        &mut server,
        json!({"providers":["codex","claude","antigravity","kimi","grok","copilot"],"full":true}),
    );
    take_read_at(&mut reports["kimi"], from);
    assert_eq!(
        reports,
        json!({
            "codex":{"status":"unavailable","reason":"not_found"},
            "claude":{"status":"unavailable","reason":"unavailable","routable":false},
            "antigravity":{"status":"unavailable","reason":"unavailable","routable":false},
            "kimi":{"status":"unavailable","reason":"unavailable","routable":false},
            "grok":{
                "status":"unavailable","reason":"method_not_found","routable":false,
                "detail":"The installed Grok CLI does not expose ACP billing."
            },
            "copilot":{"status":"unavailable","reason":"unavailable","routable":false}
        })
    );

    // Kimi is read after the other providers.
    let records = fleet.records();
    let [
        claude_probe,
        claude,
        agy_probe,
        agy,
        grok_probe,
        grok,
        gh_probe,
        gh,
        kimi_probe,
        kimi,
    ] = records.as_slice()
    else {
        panic!("Expected five usage commands each preceded by a version probe: {records:?}");
    };
    for (record, cli) in [
        (claude_probe, "claude"),
        (agy_probe, "agy"),
        (kimi_probe, "kimi"),
        (grok_probe, "grok"),
        (gh_probe, "gh"),
    ] {
        assert_eq!(record["cli"], cli);
        assert_eq!(record["args"], json!(["--version"]));
    }
    assert_eq!(claude["cli"], "claude");
    assert_eq!(
        claude["args"],
        json!([
            "-p",
            "/usage",
            "--output-format",
            "json",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--no-session-persistence"
        ])
    );
    assert_eq!(claude["env"]["TZ"], "UTC");
    assert!(claude["env"].get("CLAUDECODE").is_none());
    assert_eq!(agy["cli"], "agy");
    assert_eq!(
        agy["args"],
        json!(["--output-format", "json", "--print", "/usage"])
    );
    assert_eq!(kimi["cli"], "kimi");
    assert_eq!(kimi["args"], json!(["web", "--json", "--port", "0"]));
    for cli in [claude_probe, claude, agy_probe, agy, kimi_probe, kimi] {
        let cwd = std::path::Path::new(cli["cwd"].as_str().unwrap());
        assert!(
            cwd.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("proxenos-run-"),
            "{cli}"
        );
        assert!(
            !cwd.exists(),
            "scratch directory remained after usage: {cli}"
        );
    }
    assert_ne!(claude["cwd"], agy["cwd"]);
    assert_ne!(agy["cwd"], kimi["cwd"]);
    assert_eq!(grok["cli"], "grok");
    assert_eq!(grok["args"], json!(["agent", "stdio"]));
    assert_eq!(gh["cli"], "gh");
    assert_eq!(
        gh["args"],
        json!([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "--include",
            "--header",
            "Cache-Control: no-cache",
            "/copilot_internal/user"
        ])
    );
    assert_eq!(gh["env"]["GH_PROMPT_DISABLED"], "1");
    assert_eq!(gh["env"]["NO_COLOR"], "1");
    assert!(gh["env"].get("GH_DEBUG").is_none());
}

#[test]
fn local_usage_checks_the_version_before_passing_the_slash_command() {
    for (provider, cli, old, minimum, prerelease, stdout) in [
        (
            "claude",
            "claude",
            "2.1.331 (Claude Code)",
            "2.1.332 (Claude Code)",
            "99.1.0-beta.1 (Claude Code)",
            include_str!("../fixtures/claude/usage-print-isolated.stdout.json"),
        ),
        (
            "antigravity",
            "agy",
            "1.5.19",
            "1.5.20",
            "99.1.0-beta.1",
            include_str!("../fixtures/antigravity/captured-usage-macos-2026-11-30.stdout.json"),
        ),
    ] {
        let fleet = Fleet::new(&[cli]);
        fleet.script(cli, json!([{"stdout":stdout}]));
        let mut server = fleet.server("codex");
        let args = json!({"providers":[provider]});
        let mut rejected_cases = vec![
            (old, "unmeasured_cli_version"),
            (prerelease, "unmeasured_cli_version"),
            ("unrecognized version", "launch"),
            ("99.1", "launch"),
        ];
        if provider == "claude" {
            rejected_cases.push(("99.1.0", "launch"));
        }
        let expected_probes = rejected_cases.len();
        for (rejected, reason) in rejected_cases {
            stub_version(&fleet, cli, rejected);
            let reports = usage(&mut server, args.clone());
            assert_eq!(reports[provider]["status"], "unavailable");
            assert_eq!(reports[provider]["reason"], reason);
            assert_eq!(reports[provider]["routable"], false);
            assert_eq!(reports[provider]["detail"].is_string(), reason == "launch");
            fleet.assert_steps_remaining(cli, 1);
        }
        assert_eq!(fleet.records().len(), expected_probes);
        assert!(
            fleet
                .records()
                .iter()
                .all(|record| record["args"] == json!(["--version"])),
            "a rejected CLI received the slash command"
        );

        stub_version(&fleet, cli, minimum);
        let report = usage(&mut server, args);
        assert_eq!(report[provider]["source"], "cli_usage", "{report}");
        fleet.assert_steps_remaining(cli, 0);
    }
}

#[test]
fn local_usage_gates_on_matched_version_line_even_when_excerpt_is_withheld() {
    let fleet = Fleet::new(&["claude"]);
    fleet.script(
        "claude",
        json!([{"stdout": include_str!("../fixtures/claude/usage-print-isolated.stdout.json")}]),
    );
    let mut server = fleet.server("codex");
    stub_version(
        &fleet,
        "claude",
        "2.1.331 (Claude Code)\nVisit https://probe.example.invalid/oauth?code=PROBE-1\n",
    );
    let older = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(
        older["claude"],
        json!({"status":"unavailable","reason":"unmeasured_cli_version","routable":false})
    );
    fleet.assert_steps_remaining("claude", 1);

    stub_version(
        &fleet,
        "claude",
        "2.1.332 (Claude Code)\nVisit https://probe.example.invalid/oauth?code=PROBE-1\n",
    );
    let allowed = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(allowed["claude"]["source"], "cli_usage", "{allowed}");
    let wire = allowed.to_string();
    assert!(!wire.contains("probe.example.invalid"), "{allowed}");
    assert!(!wire.contains("PROBE-1"), "{allowed}");
    fleet.assert_steps_remaining("claude", 0);
}

#[test]
fn usage_refuses_a_substituted_cli_before_starting_an_account_command() {
    let grok = include_str!("../fixtures/grok/captured-usage-version-macos-2026-11-30.stdout.txt");
    for (provider, cli, version, other) in [
        ("codex", "codex", grok, "Grok"),
        ("antigravity", "agy", "99.1.0 (Claude Code)", "Claude Code"),
        ("claude", "claude", "agy 99.1.0", "Antigravity"),
        ("grok", "grok", "codex-cli 0.172.0", "Codex"),
        ("copilot", "gh", "codex-cli 0.172.0", "Codex"),
    ] {
        let fleet = Fleet::new(&[cli]);
        stub_version(&fleet, cli, version);
        fleet.script(cli, json!([{"stdout": "unexpected account command"}]));
        let mut server = fleet.server("kimi");
        let reports = usage(&mut server, json!({"providers":[provider]}));
        assert_eq!(reports[provider]["status"], "unavailable");
        assert_eq!(reports[provider]["reason"], "launch");
        let detail = reports[provider]["detail"].as_str().unwrap();
        assert!(detail.contains("another product answered"), "{detail}");
        assert!(detail.contains(&format!("looks like {other}")), "{detail}");
        let records = fleet.records();
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0]["args"], json!(["--version"]));

        if provider != "copilot" {
            let reply = server.call(8, provider, json!({"prompt": "verify the same refusal"}));
            let delegation: Value = serde_json::from_str(text(&reply)).unwrap();
            assert_eq!(delegation["failure"]["kind"], "launch", "{delegation}");
            assert_eq!(delegation["failure"]["message"], detail);
        }
        fleet.assert_steps_remaining(cli, 1);
    }
}

#[test]
fn usage_gates_unified_grok_builds_without_a_measured_read_before_running_account_commands() {
    for version in [
        super::grok::UNIFIED_VERSION,
        super::grok::UNIFIED_209_VERSION,
    ] {
        let fleet = Fleet::new(&["grok"]);
        stub_version(&fleet, "grok", version);
        fleet.script("grok", json!([{"stdout":"unexpected account command"}]));
        let mut server = fleet.server("kimi");
        let reports = usage(&mut server, json!({"providers":["grok"]}));
        assert_eq!(
            reports["grok"],
            json!({
                "status":"unavailable",
                "reason":"unmeasured_unified_usage",
                "routable":false,
                "detail":"Usage for this Grok Unified build is unmeasured. Only 2.0.13 and later are read, see #104."
            })
        );
        let records = fleet.records();
        assert_eq!(records.len(), 1, "{version}: {records:?}");
        assert_eq!(records[0]["args"], json!(["--version"]));
        fleet.assert_steps_remaining("grok", 1);
    }
}

#[test]
fn usage_refuses_unified_grok_cli_and_unrecognised_gh_before_running_commands() {
    let unified =
        include_str!("../fixtures/grok/captured-usage-version-macos-2026-11-30.stdout.txt");
    let fleet = Fleet::new(&["grok"]);
    stub_version(&fleet, "grok", unified);
    fleet.script("grok", json!([{"stdout": "unexpected account command"}]));
    let mut server = fleet.server("kimi");
    let reports = usage(&mut server, json!({"providers":["grok"]}));
    assert_eq!(reports["grok"]["status"], "unavailable");
    assert_eq!(reports["grok"]["reason"], "launch");
    let detail = reports["grok"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("a new, unmeasured CLI generation, unsupported until captured, see #106"),
        "{detail}"
    );
    assert!(!detail.contains("another product answered"), "{detail}");
    let records = fleet.records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["args"], json!(["--version"]));

    let reply = server.call(8, "grok", json!({"prompt": "verify the same refusal"}));
    let delegation: Value = serde_json::from_str(text(&reply)).unwrap();
    assert_eq!(delegation["failure"]["kind"], "launch", "{delegation}");
    assert_eq!(delegation["failure"]["message"], detail);
    fleet.assert_steps_remaining("grok", 1);

    let gh_fleet = Fleet::new(&["gh"]);
    stub_version(&gh_fleet, "gh", "1.2.3");
    gh_fleet.script("gh", json!([{"stdout": "unexpected gh api"}]));
    let mut server = gh_fleet.server("kimi");
    let reports = usage(&mut server, json!({"providers":["copilot"]}));
    assert_eq!(reports["copilot"]["status"], "unavailable");
    assert_eq!(reports["copilot"]["reason"], "launch");
    assert_eq!(reports["copilot"]["routable"], false);
    let detail = reports["copilot"]["detail"].as_str().unwrap();
    assert!(detail.contains("unrecognised format"), "{detail}");
    assert_eq!(gh_fleet.records().len(), 1);
    assert_eq!(gh_fleet.records()[0]["args"], json!(["--version"]));
    gh_fleet.assert_steps_remaining("gh", 1);
}

#[test]
fn an_unavailable_scratch_directory_prevents_the_isolated_reads() {
    let fleet = Fleet::new(&["claude", "agy", "kimi"]);
    let mut command = fleet.command("codex");
    for key in ["TEMP", "TMPDIR", "TMP"] {
        command.env(key, fleet.root.join("missing"));
    }
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let from = unix_seconds();
    let mut reports = usage(
        &mut server,
        json!({"providers":["claude","antigravity","kimi"]}),
    );
    take_read_at(&mut reports["kimi"], from);
    for provider in ["claude", "antigravity", "kimi"] {
        assert_eq!(
            reports[provider],
            json!({"status":"unavailable","reason":"temp_dir_unavailable","routable":false})
        );
    }
    assert!(fleet.records().is_empty());
}

#[test]
fn copilot_usage_refuses_oversized_and_nonzero_account_output() {
    let fleet = Fleet::new(&["gh"]);
    fleet.script(
        "gh",
        json!([
            {"stdout":format!("{COPILOT_PLAN}{}"," ".repeat(256<<10))},
            {"code":1,"stdout":COPILOT_PLAN,"stderr":"private-account"}
        ]),
    );
    let mut server = fleet.server("codex");
    for reason in ["capture", "unavailable"] {
        assert_eq!(
            usage(&mut server, json!({"providers":["copilot"]})),
            json!({"copilot":{"status":"unavailable","reason":reason,"routable":false}})
        );
    }
}

#[test]
fn uuid_and_token_shaped_labels_never_reach_the_client() {
    let fleet = Fleet::new(&["codex"]);
    let uuid_label = "550e8400-e29b-41d4-a716-446655440000";
    let token_label = "tok_live_secret_9f8e7d6c";
    let single_token = "bearer-secret-single-bucket";

    // Synthetic Codex responses: documented names alongside single, empty and multiple unknown buckets/plans.
    fleet.script(
        "codex",
        json!([
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{"limitId":"","planType":uuid_label,"rateLimitReachedType":token_label},
                "rateLimitsByLimitId":{
                    "codex":{"primary":{"usedPercent":10}},
                    "": {"secondary":{"usedPercent":20}},
                    uuid_label: {"primary":{"usedPercent":30}},
                    token_label: {"secondary":{"usedPercent":40}}
                }
            }})),
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{"planType":"prolite"},
                "rateLimitsByLimitId":{
                    "codex_other":{"primary":{"usedPercent":15}},
                    uuid_label: {"secondary":{"usedPercent":25}}
                }
            }})),
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{"limitId":single_token,"planType":"","primary":{"usedPercent":55}}
            }})),
        ]),
    );
    let mut server = fleet.server("codex");
    let first_frame = server.call(8, "usage", json!({"providers":["codex"]}));
    let first_raw = text(&first_frame);
    for forbidden in [uuid_label, token_label] {
        assert!(
            !first_raw.contains(forbidden),
            "leaked label {forbidden}: {first_raw}"
        );
    }
    let first: Value = serde_json::from_str(first_raw).unwrap();
    // BTreeMap orders keys lexicographically: "", uuid_label, "codex", token_label.
    assert_eq!(
        first["providers"]["codex"],
        json!({
            "status":"available",
            "plan":"other",
            "windows":[
                {"bucket":null,"period":"secondary","used_percent":20,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"other_1","period":"primary","used_percent":30,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"codex","period":"primary","used_percent":10,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"other_2","period":"secondary","used_percent":40,"duration_minutes":null,"resets_at_unix_seconds":null}
            ],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":"other",
            "spend_control_reached":null
        })
    );

    let second_frame = server.call(9, "usage", json!({"providers":["codex"]}));
    let second_raw = text(&second_frame);
    assert!(
        !second_raw.contains(uuid_label),
        "leaked label {uuid_label}: {second_raw}"
    );
    let second: Value = serde_json::from_str(second_raw).unwrap();
    assert_eq!(
        second["providers"]["codex"],
        json!({
            "status":"available",
            "plan":"prolite",
            "windows":[
                {"bucket":"other","period":"secondary","used_percent":25,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"codex_other","period":"primary","used_percent":15,"duration_minutes":null,"resets_at_unix_seconds":null}
            ],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null
        })
    );

    let third_frame = server.call(10, "usage", json!({"providers":["codex"]}));
    let third_raw = text(&third_frame);
    assert!(
        !third_raw.contains(single_token),
        "leaked label {single_token}: {third_raw}"
    );
    let third: Value = serde_json::from_str(third_raw).unwrap();
    assert_eq!(
        third["providers"]["codex"],
        json!({
            "status":"available",
            "plan":null,
            "windows":[
                {"bucket":"other","period":"primary","used_percent":55,"duration_minutes":null,"resets_at_unix_seconds":null}
            ],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null
        })
    );
}

#[test]
fn colliding_near_duplicate_codex_buckets_get_distinct_labels_and_separate_limits() {
    let fleet = Fleet::new(&["codex"]);
    let near_case = "Codex";
    let near_hyphen = "codex-other";
    // Synthetic Codex payload mixing exact bucket IDs with case/hyphen near-duplicates.
    fleet.script(
        "codex",
        json!([synthetic_rpc(json!({"id":2,"result":{
            "rateLimits":{},
            "rateLimitsByLimitId":{
                "codex":{"primary":{"usedPercent":10},"spendControlReached":false},
                near_case:{"secondary":{"usedPercent":35}},
                near_hyphen:{"primary":{"usedPercent":90},"rateLimitReachedType":"rate_limit_reached","spendControlReached":true},
                "codex_other":{"primary":{"usedPercent":15},"rateLimitReachedType":null,"spendControlReached":false}
            }
        }}))]),
    );
    let mut server = fleet.server("claude");
    let frame = server.call(7, "usage", json!({"providers":["codex"]}));
    let raw = text(&frame);
    for forbidden in [near_case, near_hyphen] {
        assert!(!raw.contains(forbidden), "leaked label {forbidden}: {raw}");
    }
    let body: Value = serde_json::from_str(raw).unwrap();
    // BTreeMap orders keys lexicographically: "Codex", "codex", "codex-other", "codex_other".
    assert_eq!(
        body["providers"]["codex"],
        json!({
            "status":"available",
            "plan":null,
            "windows":[
                {"bucket":"other_1","period":"secondary","used_percent":35,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"codex","period":"primary","used_percent":10,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"other_2","period":"primary","used_percent":90,"duration_minutes":null,"resets_at_unix_seconds":null},
                {"bucket":"codex_other","period":"primary","used_percent":15,"duration_minutes":null,"resets_at_unix_seconds":null}
            ],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null,
            "bucket_limits":[
                {"bucket":"codex","rate_limit_reached_type":null,"spend_control_reached":false},
                {"bucket":"other_2","rate_limit_reached_type":"rate_limit_reached","spend_control_reached":true},
                {"bucket":"codex_other","rate_limit_reached_type":null,"spend_control_reached":false}
            ]
        })
    );
}

#[test]
fn codex_preserves_explicit_limit_and_permission_signals_without_windows() {
    let fleet = Fleet::new(&["codex"]);
    // Synthetic Codex responses comparing no-decision empty payloads against explicit exhaustion.
    fleet.script(
        "codex",
        json!([
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{}}})),
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{"rateLimitReachedType":"rate_limit_reached"}}})),
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{},"ordinaryUsageAllowed":false}})),
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{"spendControlReached":false},"ordinaryUsageAllowed":true}})),
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{},
                "rateLimitsByLimitId":{
                    "codex":{"spendControlReached":false}
                }
            }})),
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{},
                "rateLimitsByLimitId":{
                    "codex_bengalfox":{"spendControlReached":true}
                }
            }})),
            synthetic_rpc(json!({"id":2,"result":{
                "rateLimits":{},
                "rateLimitsByLimitId":{
                    "codex_bengalfox":{"rateLimitReachedType":"workspace_member_usage_limit_reached","spendControlReached":true}
                }
            }}))
        ]),
    );
    let mut server = fleet.server("claude");

    let empty = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        empty["codex"],
        json!({
            "status":"no_windows",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null
        })
    );

    let reached = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        reached["codex"],
        json!({
            "status":"limit_reached",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":"rate_limit_reached",
            "spend_control_reached":null
        })
    );
    assert_ne!(reached["codex"], empty["codex"]);

    let disallowed = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        disallowed["codex"],
        json!({
            "status":"limit_reached",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":false,
            "rate_limit_reached_type":null,
            "spend_control_reached":null
        })
    );

    let allowed = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        allowed["codex"],
        json!({
            "status":"no_windows",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":true,
            "rate_limit_reached_type":null,
            "spend_control_reached":false
        })
    );

    let bucket_spend_ok = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        bucket_spend_ok["codex"],
        json!({
            "status":"no_windows",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null,
            "bucket_limits":[
                {
                    "bucket":"codex",
                    "rate_limit_reached_type":null,
                    "spend_control_reached":false
                }
            ]
        })
    );

    let bucket_spend_reached = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        bucket_spend_reached["codex"],
        json!({
            "status":"limit_reached",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null,
            "bucket_limits":[
                {
                    "bucket":"codex_bengalfox",
                    "rate_limit_reached_type":null,
                    "spend_control_reached":true
                }
            ]
        })
    );

    let bucket_exhausted = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        bucket_exhausted["codex"],
        json!({
            "status":"limit_reached",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null,
            "bucket_limits":[
                {
                    "bucket":"codex_bengalfox",
                    "rate_limit_reached_type":"workspace_member_usage_limit_reached",
                    "spend_control_reached":true
                }
            ]
        })
    );
}

#[test]
fn codex_falls_back_to_the_single_bucket_and_preserves_unavailable_windows() {
    let fleet = Fleet::new(&["codex"]);
    // Synthetic Codex responses for single-bucket fallback, empty response and malformed window.
    fleet.script("codex",json!([
        synthetic_rpc(json!({"id":2,"result":{"rateLimits":{"limitId":"codex","secondary":{"usedPercent":0}}}})),
        synthetic_rpc(json!({"id":2,"result":{"rateLimits":{},"rateLimitsByLimitId":{}}})),
        synthetic_rpc(json!({"id":2,"result":{"rateLimits":{"primary":{"usedPercent":"50"}}}}))
    ]));
    let mut server = fleet.server("codex");
    let report = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        report["codex"]["windows"],
        json!([{"bucket":"codex","period":"secondary","used_percent":0,"duration_minutes":null,"resets_at_unix_seconds":null}])
    );
    let none = usage(&mut server, json!({"providers":["codex"],"full":true}));
    assert_eq!(
        none["codex"],
        json!({
            "status":"no_windows",
            "plan":null,
            "windows":[],
            "ordinary_usage_allowed":null,
            "rate_limit_reached_type":null,
            "spend_control_reached":null,
            "model_prices":null
        })
    );
    let invalid = usage(&mut server, json!({"providers":["codex"]}));
    assert_eq!(
        invalid["codex"],
        json!({"status":"unavailable","reason":"invalid_report"})
    );
}

#[test]
fn codex_requires_a_matching_rpc_response_and_keeps_account_errors_private() {
    let fleet = Fleet::new(&["codex"]);
    let err = |id, code, message| json!({"id":id,"error":{"code":code,"message":message}});
    // Synthetic Codex RPC error and framing responses.
    let mut nonzero = synthetic_rpc(json!({"id":2,"result":{"rateLimits":{}}}));
    nonzero["code"] = json!(7);
    let mut tail = synthetic_rpc(json!({"id":2,"result":{"rateLimits":{}}}));
    tail["stdout"] = json!(" ".repeat((256 << 10) + 1));
    fleet.script(
        "codex",
        json!([
            synthetic_rpc(err(2,-32600,"codex account authentication required to read rate limits")),
            synthetic_rpc(err(2,-32600,"unrelated private failure")),
            // Synthetic malformed/oversized JSON-RPC handshake frames.
            {"rpc":[{"expect":"initialize","send":"not JSON\n"}]},
            {"rpc":[{"expect":"initialize","send":"{\"id\":999,\"result\":{}}\n"}]},
            {"rpc":[{"expect":"initialize","send":"{\"id\":1}\n"}]},
            {"rpc":[{"expect":"initialize","send":"x".repeat((256<<10)+1)}]},
            {"stderr":"x".repeat((256<<10)+1),"sleep_ms":1000}, nonzero, tail
        ]),
    );
    let mut server = fleet.server("claude");
    for (i, reason) in [
        "authentication",
        "unavailable",
        "invalid_report",
        "invalid_report",
        "invalid_report",
        "capture",
        "capture",
        "unavailable",
        "capture",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            usage(&mut server, json!({"providers":["codex"]})),
            json!({"codex":{"status":"unavailable","reason":reason}}),
            "{i}: {reason}"
        );
    }
}

#[test]
fn codex_reports_unavailable_when_the_app_server_closes_stdin_after_initialize() {
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([{
            "rpc": [{
                "expect": "initialize",
                "close_input": true,
                "send": format!("{}\n", json!({"id":1,"result":{"userAgent":"synthetic-fixture"}}))
            }]
        }]),
    );
    let mut server = fleet.server("claude");
    assert_eq!(
        usage(&mut server, json!({"providers":["codex"]})),
        json!({"codex":{"status":"unavailable","reason":"unavailable"}})
    );
    let records = fleet.records();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["args"], json!(["--version"]));
    assert_eq!(
        records[1]["args"],
        json!(["app-server", "--listen", "stdio://"])
    );
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn a_reported_account_error_allows_the_app_server_to_exit_normally() {
    let fleet = Fleet::new(&["codex"]);
    let lock = fleet.root.join("rpc-error");
    let release = fleet.root.join("allow-exit");
    // Synthetic Codex RPC authentication error step.
    let mut step = synthetic_rpc(
        json!({"id":2,"error":{"code":-32600,"message":"codex account authentication required to read rate limits"}}),
    );
    step["hold_file"] = json!(lock);
    step["wait_for"] = json!(release);
    fleet.script("codex", json!([step]));
    let mut server = fleet.server("claude");
    server.start_call(14, "usage", json!({"providers":["codex"]}));
    let until = Instant::now() + WAIT;
    while !lock.with_extension("ready").exists() {
        assert!(
            Instant::now() < until,
            "app-server failed to finish its RPC exchange"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        server
            .next_frame(Instant::now() + Duration::from_millis(150))
            .is_none()
    );
    let witness = std::fs::File::options().write(true).open(&lock).unwrap();
    assert!(matches!(
        witness.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    std::fs::write(release, []).unwrap();
    let report: Value = serde_json::from_str(text(&server.response(14))).unwrap();
    assert_eq!(
        report["providers"]["codex"],
        json!({"status":"unavailable","reason":"authentication"})
    );
    assert!(witness.try_lock().is_ok());
}

#[test]
fn a_closed_connection_stops_each_running_account_read() {
    // The next provider is read after the held one and is cancelled with it. Kimi is read
    // last, so the provider requested after it was read first and was missing.
    for (source, cli, next, next_reason) in [
        ("codex", "codex", "copilot", "cancelled"),
        ("copilot", "gh", "codex", "cancelled"),
        ("antigravity", "agy", "codex", "cancelled"),
        ("grok", "grok", "codex", "cancelled"),
        ("kimi", "kimi", "codex", "not_found"),
    ] {
        let fleet = measured_usage_fleet(&[cli]);
        let lock = fleet.root.join("holding");
        fleet.script(cli, json!([{"hold_file":lock,"sleep_ms":60_000}]));
        let mut server = fleet.server(source);
        server.start_call(12, "usage", json!({"providers":[source,next]}));
        let until = Instant::now() + WAIT;
        while !lock.with_extension("ready").is_file() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        server.close_input();
        let report: Value = serde_json::from_str(text(&server.response(12))).unwrap();
        assert_eq!(
            report["providers"][source]["reason"], "cancelled",
            "{report}"
        );
        assert_eq!(report["providers"][next]["reason"], next_reason, "{report}");
        assert!(server.finish().0.success());
        if matches!(source, "antigravity" | "kimi") {
            let records = fleet.records();
            let cwd = std::path::Path::new(records.last().unwrap()["cwd"].as_str().unwrap());
            assert_ne!(cwd, fleet.root);
            assert!(!cwd.exists(), "cancelled usage left its scratch directory");
        }
        assert!(
            std::fs::File::options()
                .write(true)
                .open(&lock)
                .unwrap()
                .try_lock()
                .is_ok()
        );
    }
}

#[test]
fn a_timeout_releases_the_process_for_each_account_source() {
    let sources = [
        (20, "codex", "codex"),
        (21, "copilot", "gh"),
        (22, "grok", "grok"),
        (23, "kimi", "kimi"),
    ];
    let fleet = measured_usage_fleet(&sources.map(|(_, _, cli)| cli));
    let mut server = fleet.server("claude");
    for (id, source, cli) in sources {
        let lock = fleet.root.join(format!("{source}.lock"));
        fleet.script(cli, json!([{"hold_file":lock,"sleep_ms":60_000}]));
        server.start_call(id, "usage", json!({"providers":[source]}));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ids = Vec::new();
    while ids.len() < sources.len() {
        let frame = server
            .next_frame(deadline)
            .expect("all usage requests should time out");
        let id = frame["id"].as_i64().unwrap();
        let &(_, source, _) = sources
            .iter()
            .find(|(expected, _, _)| *expected == id)
            .unwrap();
        let report: Value = serde_json::from_str(text(&frame)).unwrap();
        assert_eq!(report["providers"][source]["reason"], "timeout", "{report}");
        let lock = fleet.root.join(format!("{source}.lock"));
        assert!(
            std::fs::File::options()
                .write(true)
                .open(lock)
                .unwrap()
                .try_lock()
                .is_ok()
        );
        ids.push(id);
    }
    ids.sort_unstable();
    assert_eq!(ids, sources.map(|(id, _, _)| id));
}

#[test]
fn an_exited_account_reader_cannot_leave_its_output_pipes_with_a_descendant() {
    let fleet = Fleet::new(&["codex", "gh"]);
    let mut server = fleet.server("codex");
    for (id, source, cli, mut step) in [
        (
            13,
            "codex",
            "codex",
            // Synthetic Codex payload while a descendant holds the output pipes.
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{}}})),
        ),
        (14, "copilot", "gh", json!({"stdout":COPILOT_PLAN})),
    ] {
        let lock = fleet.root.join(format!("{source}-descendant"));
        let release = fleet.root.join(format!("{source}-release-leader"));
        step["pipe_holding_descendant"] = json!(lock);
        step["wait_for"] = json!(release);
        fleet.script(cli, json!([step]));
        server.start_call(id, "usage", json!({"providers":[source]}));
        let until = Instant::now() + WAIT;
        while !lock.with_extension("ready").exists() {
            assert!(
                Instant::now() < until,
                "{source} descendant did not acquire its lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let witness = std::fs::File::options().write(true).open(&lock).unwrap();
        assert!(matches!(
            witness.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        std::fs::write(release, []).unwrap();
        let started = Instant::now();
        let report: Value = serde_json::from_str(text(&server.response(id))).unwrap();
        let expected = if source == "copilot" {
            json!({"status":"unavailable","reason":"timeout","routable":false})
        } else {
            json!({"status":"unavailable","reason":"timeout"})
        };
        assert_eq!(report["providers"][source], expected);
        assert!(started.elapsed() >= Duration::from_millis(1900));
        let until = Instant::now() + WAIT;
        loop {
            match witness.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    assert!(
                        Instant::now() < until,
                        "{source} descendant survived its parent"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("could not verify the {source} descendant lock: {error}"),
            }
        }
    }
}

fn lock_unlaunchable(path: &std::path::Path) -> std::fs::File {
    std::fs::copy(crate::provider_support::stub(), path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::File::open(path).unwrap()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }
}

#[test]
fn an_unlaunchable_account_cli_reports_redacted_probe_launch_failure() {
    let fleet = Fleet::new(&[]);
    let mut server = fleet.server("claude");
    for (source, cli, step) in [
        (
            "codex",
            "codex",
            // Synthetic Codex payload (never reached on an unlaunchable image).
            synthetic_rpc(json!({"id":2,"result":{"rateLimits":{}}})),
        ),
        ("copilot", "gh", json!({"stdout":COPILOT_PLAN})),
    ] {
        fleet.script(cli, json!([step]));
        let path = fleet
            .root
            .join("bin")
            .join(format!("{cli}{}", std::env::consts::EXE_SUFFIX));
        let _locked_image = lock_unlaunchable(&path);
        assert!(path.is_file(), "CLI discovery should see the private copy");
        let reports = usage(&mut server, json!({"providers":[source]}));
        assert_eq!(reports[source]["status"], "unavailable", "{reports}");
        assert_eq!(reports[source]["reason"], "launch", "{reports}");
        assert_eq!(
            reports[source]["routable"].is_boolean(),
            source == "copilot"
        );
        let detail = reports[source]["detail"].as_str().unwrap();
        assert!(
            detail.starts_with("Version check could not run ") && detail.contains(cli),
            "{reports}"
        );
        assert!(
            fleet.records().is_empty(),
            "a locked or non-executable CLI started"
        );
        fleet.assert_steps_remaining(cli, 1);
    }

    let secret_dir = fleet.root.join("sk-usage-launch-secret");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret_codex = secret_dir.join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    let locked_secret = lock_unlaunchable(&secret_codex);
    let mut cmd = fleet.command("claude");
    cmd.env("PATH", &secret_dir);
    let mut redacted_server = Server::start_command(cmd);
    redacted_server.initialize("2025-11-25");
    let redacted = usage(&mut redacted_server, json!({"providers":["codex"]}));
    drop(locked_secret);
    assert_eq!(redacted["codex"]["status"], "unavailable", "{redacted}");
    assert_eq!(redacted["codex"]["reason"], "launch", "{redacted}");
    assert_eq!(
        redacted["codex"]["detail"],
        crate::provider_support::WITHHELD_OBSERVED_FAILURE_MESSAGE
    );
    assert!(!redacted.to_string().contains("sk-usage-launch-secret"));
}

#[cfg(windows)]
#[test]
fn windows_unsupported_github_cli_launcher_includes_path_free_hint() {
    let fleet = Fleet::new(&[]);
    let bin = fleet.root.join("bin");
    std::fs::write(
        bin.join("gh.cmd"),
        "@echo off\r\nif exist \"%~dp0gh.exe\" \"%~dp0gh.exe\" %*\r\n",
    )
    .unwrap();
    let mut server = fleet.server("codex");
    let report = usage(&mut server, json!({"providers":["copilot"]}));
    let copilot = &report["copilot"];
    assert_eq!(copilot["status"], "unavailable");
    assert_eq!(copilot["reason"], "unsupported_launcher");
    let hint = copilot["hint"].as_str().expect("fixed hint");
    assert!(hint.contains("PATH"), "{copilot}");
    let root = fleet.root.to_string_lossy();
    assert!(!hint.contains(root.as_ref()), "leaked root path: {hint}");
    assert!(
        !hint.contains('\\') && !hint.contains('/'),
        "hint contained path separator: {hint}"
    );
    assert!(fleet.records().is_empty());
}

fn unix_seconds_of(timestamp: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .unwrap()
        .timestamp()
}

/// The report expected from a Unified usage capture, judged against the current time.
fn unified_grok_report(capture: &str) -> Value {
    let raw: Value = serde_json::from_str(capture).unwrap();
    let reset = unix_seconds_of(raw["resetsAt"].as_str().unwrap());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    json!({
        "status": if reset <= now { "stale" } else { "freshness_unknown" },
        "source": "grok_usage_json",
        "routable": false,
        "plan": "Super",
        "windows": [{
            "bucket": "credits",
            "period": "weekly",
            "used_percent": raw["usedPercent"],
            "duration_minutes": 10_080,
            "resets_at_unix_seconds": reset
        }]
    })
}

#[test]
fn usage_reads_the_plan_window_of_unified_grok_2013_from_its_captures() {
    // A later release, for which no capture exists, is read with the same parser (ADR 010).
    for (version, capture) in [
        (
            super::grok::UNIFIED_2013_VERSION,
            include_str!("../fixtures/grok/captured-unified-2.0.13-usage.stdout.json"),
        ),
        (
            super::grok::UNIFIED_2013_VERSION,
            include_str!("../fixtures/grok/captured-unified-2.0.13-usage-2026-12-06.stdout.json"),
        ),
        (
            super::grok::LATER_UNIFIED_VERSION,
            include_str!("../fixtures/grok/captured-unified-2.0.13-usage-2026-12-06.stdout.json"),
        ),
    ] {
        let fleet = Fleet::new(&["grok"]);
        stub_version(&fleet, "grok", version);
        fleet.script("grok", json!([{"stdout": capture}]));
        let mut server = fleet.server("kimi");
        let mut reports = usage(&mut server, json!({"providers":["grok"]}));
        // The status depends on the clock, and the reset can pass between the read and this
        // check; the test with fixed past and future resets checks each status.
        let status = reports["grok"]["status"].take();
        assert!(
            status == "freshness_unknown" || status == "stale",
            "{status}"
        );
        let mut expected = unified_grok_report(capture);
        expected["status"] = Value::Null;
        assert_eq!(reports["grok"], expected);
        let records = fleet.records();
        assert_eq!(records.len(), 2, "{records:?}");
        assert_eq!(records[0]["args"], json!(["--version"]));
        assert_eq!(records[1]["args"], json!(["usage", "--json"]));
        // The read runs in its own scratch directory, removed afterwards.
        let cwd = std::path::Path::new(records[1]["cwd"].as_str().unwrap());
        assert!(
            cwd.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("proxenos-run-"),
            "{records:?}"
        );
        assert!(!cwd.exists(), "{records:?}");
        fleet.assert_steps_remaining("grok", 0);
    }
}

#[test]
fn usage_refuses_unified_grok_output_outside_the_measured_shape() {
    let capture: Value = serde_json::from_str(include_str!(
        "../fixtures/grok/captured-unified-2.0.13-usage-2026-12-06.stdout.json"
    ))
    .unwrap();
    let changed = |field: &str, value: Value| {
        let mut changed = capture.clone();
        changed[field] = value;
        changed.to_string()
    };
    let refused = [
        changed("status", json!("error")),
        changed("period", json!("monthly")),
        changed("partialFailure", json!({"reason":"plan"})),
        changed("usedPercent", json!(100.5)),
        changed("usedPercent", json!(-1)),
        changed("resetsAt", json!("next week")),
        "not json".to_owned(),
    ];
    let fleet = Fleet::new(&["grok"]);
    stub_version(&fleet, "grok", super::grok::UNIFIED_2013_VERSION);
    let mut steps: Vec<Value> = refused
        .iter()
        .map(|stdout| json!({"stdout": stdout}))
        .collect();
    // An unknown plan name is reported as "other", and the window is still read.
    steps.push(json!({"stdout": changed("plan", json!("Enterprise"))}));
    // A failed read reports no window.
    steps.push(json!({"stderr": "Error: Not signed in.", "code": 1}));
    fleet.script("grok", Value::Array(steps));
    let mut server = fleet.server("kimi");
    for stdout in &refused {
        let reports = usage(&mut server, json!({"providers":["grok"]}));
        assert_eq!(reports["grok"]["status"], "unavailable", "{stdout}");
        assert_eq!(reports["grok"]["reason"], "invalid_report", "{stdout}");
    }
    let unknown_plan = usage(&mut server, json!({"providers":["grok"]}));
    let mut expected = unified_grok_report(&capture.to_string());
    expected["plan"] = json!("other");
    assert_eq!(unknown_plan["grok"], expected);
    let failed = usage(&mut server, json!({"providers":["grok"]}));
    assert_eq!(failed["grok"]["status"], "unavailable", "{failed}");
    assert_eq!(failed["grok"]["reason"], "unavailable", "{failed}");
    fleet.assert_steps_remaining("grok", 0);
}

#[test]
fn usage_marks_a_unified_grok_window_stale_only_after_its_reset() {
    let capture: Value = serde_json::from_str(include_str!(
        "../fixtures/grok/captured-unified-2.0.13-usage-2026-12-06.stdout.json"
    ))
    .unwrap();
    let with_reset = |reset: &str| {
        let mut changed = capture.clone();
        changed["resetsAt"] = json!(reset);
        changed.to_string()
    };
    let past = with_reset("2001-01-01T00:00:00Z");
    let future = with_reset("2999-01-01T00:00:00Z");
    let fleet = Fleet::new(&["grok"]);
    stub_version(&fleet, "grok", super::grok::UNIFIED_2013_VERSION);
    fleet.script("grok", json!([{"stdout": past}, {"stdout": future}]));
    let mut server = fleet.server("kimi");
    let stale = usage(&mut server, json!({"providers":["grok"]}));
    assert_eq!(stale["grok"]["status"], "stale", "{stale}");
    assert_eq!(stale["grok"], unified_grok_report(&past));
    let open = usage(&mut server, json!({"providers":["grok"]}));
    assert_eq!(open["grok"]["status"], "freshness_unknown", "{open}");
    assert_eq!(open["grok"], unified_grok_report(&future));
}
