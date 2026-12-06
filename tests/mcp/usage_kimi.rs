//! Kimi account reads through the MCP server. The stub CLI prints the ready line, and a loopback
//! listener in the test answers on the port that line names.

use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::common::{Server, WAIT, text};
use crate::provider_support::Fleet;

use super::{measured_usage_fleet, stub_version, take_read_at, usage};

const READY: &str =
    include_str!("../fixtures/kimi/redacted-usage-web-ready-linux-2026-12-04.stdout.jsonl");
const CAPTURED_PORT: &str = "33359";
const TOKEN: &str = "REDACTED_REDACTED_REDACTED_REDACTED_REDACTE";
const ACCOUNT: &[u8] =
    include_bytes!("../fixtures/kimi/captured-usage-account-linux-2026-12-04.response.http");
const SIGNED_OUT: &[u8] =
    include_bytes!("../fixtures/kimi/captured-usage-signed-out-linux-2026-12-04.response.http");
const UNAUTHORIZED: &[u8] =
    include_bytes!("../fixtures/kimi/captured-usage-unauthorized-linux-2026-12-04.response.http");
const REPORT_LIMIT: usize = 256 << 10;

/// Stands in for the server behind the ready line.
struct Listener(TcpListener);

impl Listener {
    fn bind() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn port(&self) -> u16 {
        self.0.local_addr().unwrap().port()
    }

    /// The captured ready line, naming this listener's port in place of the captured one.
    fn ready(&self) -> String {
        READY.replace(CAPTURED_PORT, &self.port().to_string())
    }

    /// A stub step that prints `line` and keeps running, as the server does until it is stopped.
    /// A stub that was already leaving could be killed while it writes its coverage profile.
    fn step(line: &str) -> Value {
        json!({"stdout":line,"sleep_ms":60_000})
    }

    fn connection(&self) -> Option<TcpStream> {
        match self.0.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                Some(stream)
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => None,
            Err(error) => panic!("the test listener failed: {error}"),
        }
    }

    fn wait_for_connection(&self) -> TcpStream {
        let until = Instant::now() + WAIT;
        loop {
            if let Some(stream) = self.connection() {
                return stream;
            }
            assert!(Instant::now() < until, "Proxenos did not connect");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Answer the next request with `response`, close the connection and return the request.
    fn answer(self, response: Vec<u8>) -> JoinHandle<String> {
        thread::spawn(move || {
            let stream = self.wait_for_connection();
            let request = request_head(&stream);
            (&stream).write_all(&response).unwrap();
            request
        })
    }
}

fn request_head(stream: &TcpStream) -> String {
    let mut request = Vec::new();
    let mut reader = BufReader::new(stream);
    while !request.ends_with(b"\r\n\r\n") {
        let read = reader.read_until(b'\n', &mut request).unwrap();
        assert_ne!(read, 0, "the request ended early");
    }
    String::from_utf8(request).unwrap()
}

fn expected_request(port: u16) -> String {
    format!(
        "GET /api/v1/oauth/usage HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    )
}

/// A synthetic successful response in the captured envelope.
fn answer_with(data: Value) -> Vec<u8> {
    let body = json!({"code":0,"msg":"success","data":data,"request_id":"synthetic"}).to_string();
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// `response` with `from` in its head replaced by `to`, the body left as captured.
fn with_head(response: &[u8], from: &str, to: &str) -> Vec<u8> {
    let response = std::str::from_utf8(response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.contains(from), "{head}");
    format!("{}\r\n\r\n{body}", head.replacen(from, to, 1)).into_bytes()
}

/// `response` with its declared length replaced by `header(actual body length)`.
fn framed(response: &[u8], header: impl Fn(usize) -> String) -> Vec<u8> {
    let response = std::str::from_utf8(response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let declared = format!("content-length: {}", body.len());
    assert!(head.contains(&declared), "{head}");
    let head = head.replace(
        &declared,
        &format!("content-length: {}", header(body.len())),
    );
    format!("{head}\r\n\r\n{body}").into_bytes()
}

fn quota(usages: Value) -> Value {
    json!({"kind":"ok","quota":{"usages":usages,"extraUsage":null}})
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(now.as_secs()).unwrap()
}

fn rfc3339(unix_seconds: i64) -> String {
    chrono::DateTime::from_timestamp(unix_seconds, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn assert_released(lock: &std::path::Path) {
    let witness = File::options().write(true).open(lock).unwrap();
    let until = Instant::now() + WAIT;
    while witness.try_lock().is_err() {
        assert!(Instant::now() < until, "{} stayed locked", lock.display());
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn kimi_reads_the_captured_windows_from_its_local_server_and_stops_the_group() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let leader = fleet.root.join("leader.lock");
    let descendant = fleet.root.join("descendant.lock");
    let listener = Listener::bind();
    let port = listener.port();
    let mut step = Listener::step(&listener.ready());
    step["hold_file"] = json!(leader);
    step["pipe_holding_descendant"] = json!(descendant);
    step["stderr"] = json!("SYNTHETIC_IGNORED");
    fleet.script("kimi", json!([step]));
    let request = listener.answer(ACCOUNT.to_vec());

    let mut server = fleet.server("claude");
    #[cfg(unix)]
    let started = Instant::now();
    let before = unix_now();
    let frame = server.call(7, "usage", json!({"providers":["kimi"],"full":true}));
    // D6 asks the group to end before it kills it. The descendant ignores the request, so
    // the read returns only after the grace period.
    #[cfg(unix)]
    assert!(
        started.elapsed() >= Duration::from_millis(2900),
        "the server's group was killed without being asked to end"
    );
    let payload = text(&frame);
    assert!(!payload.contains(TOKEN), "{payload}");
    assert!(!payload.contains("SYNTHETIC_IGNORED"), "{payload}");
    let reply: Value = serde_json::from_str(payload).unwrap();
    let mut kimi = reply["providers"]["kimi"].clone();
    take_read_at(&mut kimi, before);
    let five_hour_reset = 1_796_409_087_i64;
    let month_reset = 1_797_206_400_i64;
    // The capture's resets are fixed instants, so its reading goes stale once the first passes.
    let status = if five_hour_reset <= unix_now() {
        "stale"
    } else {
        "freshness_unknown"
    };
    assert_eq!(
        kimi,
        json!({
            "status":status,
            "source":"kimi_server_usage",
            "routable":false,
            "windows":[
                {"bucket":"all","period":"five_hour","duration_minutes":300,
                 "used_percent":0.0,"resets_at_unix_seconds":five_hour_reset},
                {"bucket":"all","period":"monthly","duration_minutes":null,
                 "used_percent":97.25,"resets_at_unix_seconds":month_reset},
                {"bucket":"kimi_code","period":"monthly","duration_minutes":null,
                 "used_percent":97.25,"resets_at_unix_seconds":month_reset}
            ],
            "reused":false,
            "model_prices":null
        })
    );
    assert_eq!(request.join().unwrap(), expected_request(port));
    for lock in [&leader, &descendant] {
        assert_released(lock);
    }

    let records = fleet.records();
    let [probe, web] = records.as_slice() else {
        panic!("Expected the version probe and the server command: {records:?}");
    };
    assert_eq!(probe["args"], json!(["--version"]));
    assert_eq!(web["args"], json!(["web", "--json", "--port", "0"]));
    // The server command uses only options that the captured help of this release lists.
    let help = include_str!("../fixtures/kimi/captured-usage-web-help-linux-2026-12-04.stdout.txt");
    for option in ["--json", "--port"] {
        assert!(help.contains(&format!("\n  {option} ")), "{option}");
    }
    assert_ne!(probe["cwd"], web["cwd"]);
    for record in [probe, web] {
        let cwd = std::path::Path::new(record["cwd"].as_str().unwrap());
        assert!(
            cwd.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("proxenos-run-"),
            "{record}"
        );
        assert!(!cwd.exists(), "scratch directory remained: {record}");
    }
    assert!(server.finish().0.success());
    let diagnostics = server.stderr();
    assert!(!diagnostics.contains(TOKEN), "{diagnostics}");
    assert!(!diagnostics.contains("SYNTHETIC_IGNORED"), "{diagnostics}");
}

#[test]
fn kimi_reports_a_signed_out_profile_with_a_fixed_diagnostic() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let listener = Listener::bind();
    let port = listener.port();
    fleet.script("kimi", json!([Listener::step(&listener.ready())]));
    let request = listener.answer(SIGNED_OUT.to_vec());
    let mut server = fleet.server("kimi");
    let from = unix_now();
    let mut reports = usage(&mut server, json!({"providers":["kimi"]}));
    // A failure carries the time of its attempt too, and is never reused.
    take_read_at(&mut reports["kimi"], from);
    assert_eq!(
        reports["kimi"],
        json!({
            "status":"unavailable",
            "reason":"authentication",
            "routable":false,
            "detail":"Sign in to Kimi Code to read subscription usage."
        })
    );
    assert_eq!(request.join().unwrap(), expected_request(port));
}

#[test]
fn kimi_maps_each_limit_to_a_window_and_judges_freshness_by_the_resets() {
    let fleet = measured_usage_fleet(&["kimi"]);
    // Each read below is fresh, so this server keeps no report between them.
    let mut command = fleet.command("codex");
    command.env("PROXENOS_TEST_KIMI_USAGE_REUSE_MS", "0");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let now = unix_now();
    let soon = now + 3_600;
    let later = now + 86_400;
    let passed = now - 60;
    let mut read = |usages: Value, extra: Value| {
        let listener = Listener::bind();
        fleet.script("kimi", json!([Listener::step(&listener.ready())]));
        let mut data = quota(usages);
        data["quota"]["extraUsage"] = extra;
        let request = listener.answer(answer_with(data));
        let from = unix_now();
        let reports = usage(&mut server, json!({"providers":["kimi"]}));
        request.join().unwrap();
        let mut report = reports["kimi"].clone();
        take_read_at(&mut report, from);
        let reused = report.as_object_mut().unwrap().remove("reused");
        assert_eq!(reused, Some(json!(false)), "{report}");
        report
    };

    let wallet = json!({"balanceCents":1,"totalCents":2,"monthlyChargeLimitEnabled":false,
        "monthlyChargeLimitCents":0,"monthlyUsedCents":0,"currency":"USD"});
    let every_limit = json!({
        "limit5h":{"usedRatio":0.125,"resetAt":rfc3339(soon)},
        "limit7d":{"usedRatio":1,"resetAt":rfc3339(later)},
        "monthTotal":{"usedRatio":0.5},
        "monthCode":{"usedRatio":0.25,"resetAt":rfc3339(later)},
        "limit30d":{"usedRatio":0.75},
        "note":"unknown entries are not windows"
    });
    assert_eq!(
        read(every_limit, wallet),
        json!({
            "status":"freshness_unknown",
            "source":"kimi_server_usage",
            "routable":false,
            "windows":[
                {"bucket":"all","period":"five_hour","duration_minutes":300,
                 "used_percent":12.5,"resets_at_unix_seconds":soon},
                {"bucket":"all","period":"weekly","duration_minutes":10_080,
                 "used_percent":100.0,"resets_at_unix_seconds":later},
                {"bucket":"all","period":"monthly","duration_minutes":null,
                 "used_percent":50.0,"resets_at_unix_seconds":null},
                {"bucket":"kimi_code","period":"monthly","duration_minutes":null,
                 "used_percent":25.0,"resets_at_unix_seconds":later}
            ]
        })
    );

    let elapsed = json!({
        "limit5h":{"usedRatio":0.5,"resetAt":rfc3339(passed)},
        "limit7d":{"usedRatio":0.5,"resetAt":rfc3339(later)}
    });
    let stale = read(elapsed, Value::Null);
    assert_eq!(stale["status"], "stale", "{stale}");
    assert_eq!(stale["windows"][0]["resets_at_unix_seconds"], passed);
    assert_eq!(stale["windows"].as_array().unwrap().len(), 2);

    assert_eq!(
        read(json!({"limit30d":{"usedRatio":0.75}}), Value::Null),
        json!({"status":"no_windows","source":"kimi_server_usage","routable":false,"windows":[]})
    );
}

/// One fresh Kimi read that answers with a five-hour window resetting at `reset`.
fn fresh_read(fleet: &Fleet, server: &mut Server, reset: i64) -> Value {
    let listener = Listener::bind();
    fleet.script("kimi", json!([Listener::step(&listener.ready())]));
    let limit = json!({"limit5h":{"usedRatio":0.5,"resetAt":rfc3339(reset)}});
    let request = listener.answer(answer_with(quota(limit)));
    let report = usage(server, json!({"providers":["kimi"]}))["kimi"].clone();
    request.join().unwrap();
    assert_eq!(report["reused"], false, "{report}");
    report
}

fn shift_clocks(server: &mut Server, monotonic_ms: u64, wall_ms: i64) {
    let args = json!({"monotonic_ms": monotonic_ms, "wall_ms": wall_ms});
    let frame = server.call(8, "test_usage_shift_clocks", args);
    assert_ne!(frame["result"]["isError"], true, "{frame}");
}

#[test]
fn kimi_reuses_its_last_report_until_its_window_ends() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let mut server = fleet.server("codex");
    let refused = server.call(
        8,
        "test_usage_shift_clocks",
        json!({"monotonic_ms":-1,"wall_ms":0}),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    // A shift whose sum overflows changes neither offset.
    shift_clocks(&mut server, 0, i64::MAX);
    let overflow = server.call(
        8,
        "test_usage_shift_clocks",
        json!({"monotonic_ms":5,"wall_ms":1}),
    );
    assert_eq!(overflow["result"]["isError"], true, "{overflow}");
    let back = server.call(
        8,
        "test_usage_shift_clocks",
        json!({"monotonic_ms":0,"wall_ms":-i64::MAX}),
    );
    assert_eq!(
        serde_json::from_str::<Value>(text(&back)).unwrap(),
        json!({"monotonic_ms":0,"wall_ms":0})
    );

    let first = fresh_read(&fleet, &mut server, unix_now() + 3_600);
    assert_eq!(first["status"], "freshness_unknown", "{first}");
    let mut reused = first.clone();
    reused["reused"] = json!(true);
    // A reused report is returned as kept: `full` adds prices to the reply only.
    let mut priced = reused.clone();
    priced["model_prices"] = Value::Null;
    assert_eq!(
        usage(&mut server, json!({"providers":["kimi"],"full":true}))["kimi"],
        priced
    );
    assert_eq!(
        usage(&mut server, json!({"providers":["kimi"]}))["kimi"],
        reused
    );
    shift_clocks(&mut server, 30_000, 30_000);
    assert_eq!(
        usage(&mut server, json!({"providers":["kimi"]}))["kimi"],
        reused
    );
    assert_eq!(
        fleet.records().len(),
        2,
        "one version probe and one server start"
    );

    // Past the minute on both clocks, Kimi is read again.
    shift_clocks(&mut server, 31_000, 31_000);
    let second = fresh_read(&fleet, &mut server, unix_now() + 3_600);
    assert_eq!(fleet.records().len(), 4);
    // The new reading's minute starts at its own read, after the shifts so far.
    let mut reused = second.clone();
    reused["reused"] = json!(true);
    assert_eq!(
        usage(&mut server, json!({"providers":["kimi"]}))["kimi"],
        reused
    );
    assert_eq!(fleet.records().len(), 4);
}

#[test]
fn kimi_reads_again_when_a_reset_passes_or_either_clock_leaves_the_window() {
    let fleet = measured_usage_fleet(&["kimi"]);
    // (monotonic ms, wall ms): a reset inside the minute passes; the monotonic clock alone
    // passes that reset, as when the wall clock was set back; a suspend moves only the wall
    // clock; the wall clock is set back; only the monotonic clock passes the minute.
    for (reset_in, monotonic_ms, wall_ms) in [
        (20, 21_000, 21_000),
        (20, 21_000, 0),
        (3_600, 0, 61_000),
        (3_600, 0, -61_000),
        (3_600, 61_000, 0),
    ] {
        let mut server = fleet.server("codex");
        let records = fleet.records().len();
        fresh_read(&fleet, &mut server, unix_now() + reset_in);
        shift_clocks(&mut server, monotonic_ms, wall_ms);
        fresh_read(&fleet, &mut server, unix_now() + 3_600);
        assert_eq!(
            fleet.records().len(),
            records + 4,
            "{monotonic_ms} {wall_ms}"
        );
        assert!(server.finish().0.success());
    }

    // A reading that is already stale is not kept, so every call reads Kimi.
    let mut server = fleet.server("codex");
    for _ in 0..2 {
        let stale = fresh_read(&fleet, &mut server, unix_now() - 60);
        assert_eq!(stale["status"], "stale", "{stale}");
    }
}

#[test]
fn a_response_older_than_the_latest_is_not_kept_after_the_latest_is_dropped() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let gate = fleet.root.join("store-gate");
    let held = gate.with_extension("held");
    std::fs::write(&gate, []).unwrap();
    let mut command = fleet.command("codex");
    command.env("PROXENOS_TEST_KIMI_STORE_GATE", &gate);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    // The first read gets its response and is held before it is stored.
    let listener = Listener::bind();
    fleet.script("kimi", json!([Listener::step(&listener.ready())]));
    let limit = json!({"limit5h":{"usedRatio":0.5,"resetAt":rfc3339(unix_now() + 3_600)}});
    let request = listener.answer(answer_with(quota(limit)));
    server.start_call(11, "usage", json!({"providers":["kimi"]}));
    request.join().unwrap();
    let until = Instant::now() + WAIT;
    while !held.exists() {
        assert!(Instant::now() < until, "the first read was not held");
        thread::sleep(Duration::from_millis(10));
    }

    // A later read is stored, then dropped once its reset passes; its read fails.
    fresh_read(&fleet, &mut server, unix_now() + 20);
    shift_clocks(&mut server, 0, 21_000);
    fleet.script("kimi", json!([{"code":1}]));
    let failed = usage(&mut server, json!({"providers":["kimi"]}))["kimi"].clone();
    assert_eq!(failed["status"], "unavailable", "{failed}");

    // The held read finishes. Its response is older than the dropped one, so it is not kept.
    std::fs::remove_file(&held).unwrap();
    let frame = server.response(11);
    let body: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_eq!(body["providers"]["kimi"]["reused"], false, "{body}");
    let records = fleet.records().len();
    fresh_read(&fleet, &mut server, unix_now() + 3_600);
    assert_eq!(fleet.records().len(), records + 2, "Kimi was read again");
    assert!(server.finish().0.success());
}

#[test]
fn a_later_stale_response_drops_the_kept_report() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let mut server = fleet.server("codex");

    // The first read connects and waits for its answer while a second read is kept.
    let listener = Listener::bind();
    fleet.script("kimi", json!([Listener::step(&listener.ready())]));
    server.start_call(11, "usage", json!({"providers":["kimi"]}));
    let pending = listener.wait_for_connection();
    assert_eq!(request_head(&pending), expected_request(listener.port()));
    fresh_read(&fleet, &mut server, unix_now() + 3_600);

    // The first read's answer arrives later and is already stale.
    let limit = json!({"limit5h":{"usedRatio":0.5,"resetAt":rfc3339(unix_now() - 60)}});
    (&pending).write_all(&answer_with(quota(limit))).unwrap();
    drop(pending);
    let body: Value = serde_json::from_str(text(&server.response(11))).unwrap();
    assert_eq!(body["providers"]["kimi"]["status"], "stale", "{body}");

    // The kept report was replaced by nothing, so Kimi is read again.
    let records = fleet.records().len();
    fresh_read(&fleet, &mut server, unix_now() + 3_600);
    assert_eq!(fleet.records().len(), records + 2, "Kimi was read again");
    assert!(server.finish().0.success());
}

#[test]
fn kimi_refuses_an_answer_that_is_not_the_measured_account_response() {
    let oversized = {
        let mut response = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        response.resize(REPORT_LIMIT + 1, b' ');
        response
    };
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (UNAUTHORIZED.to_vec(), "unavailable"),
        (Vec::new(), "invalid_report"),
        (b"not an HTTP response\r\n\r\n{}".to_vec(), "invalid_report"),
        (b"HTTP/1.1\r\n\r\n{}".to_vec(), "invalid_report"),
        // The code on a later line is not the status, even with a valid account body.
        (
            with_head(ACCOUNT, "HTTP/1.1 200 OK", "HTTP/1.1\r\n200 OK"),
            "invalid_report",
        ),
        // A bare LF or CR in the head could hide a header from a CRLF reader.
        (
            with_head(ACCOUNT, "Connection: close", "X-Note: a\nConnection: close"),
            "invalid_report",
        ),
        (
            with_head(ACCOUNT, "Connection: close", "X-Note: a\rConnection: close"),
            "invalid_report",
        ),
        (
            with_head(ACCOUNT, "HTTP/1.1 200 OK", "HTTP/1.1 200 OK\nX-Note: a"),
            "invalid_report",
        ),
        // A field name with space or a control byte, or no name at all.
        (
            with_head(ACCOUNT, "content-length:", "content-length :"),
            "invalid_report",
        ),
        (
            with_head(ACCOUNT, "Connection: close", "Connection: close\r\n: empty"),
            "invalid_report",
        ),
        (
            with_head(
                ACCOUNT,
                "Connection: close",
                "Connection: close\r\nX\x01Note: a",
            ),
            "invalid_report",
        ),
        (
            b"HTTP/1.1 200 OK\r\nnot a header\r\n\r\n{}".to_vec(),
            "invalid_report",
        ),
        (
            framed(ACCOUNT, |length| (length + 1).to_string()),
            "invalid_report",
        ),
        (
            framed(ACCOUNT, |length| (length - 1).to_string()),
            "invalid_report",
        ),
        (framed(ACCOUNT, |_| "private".to_owned()), "invalid_report"),
        (
            framed(ACCOUNT, |length| {
                format!("{length}\r\nContent-Length: {}", length + 1)
            }),
            "invalid_report",
        ),
        (
            framed(ACCOUNT, |length| {
                format!("{length}\r\nTransfer-Encoding: chunked")
            }),
            "invalid_report",
        ),
        (
            b"HTTP/1.1 200 OK\r\n\r\nnot JSON".to_vec(),
            "invalid_report",
        ),
        (b"HTTP/1.1 200 OK\r\n\r\n\xff".to_vec(), "invalid_report"),
        (b"HTTP/1.1 200 OK\n\n{}".to_vec(), "invalid_report"),
        (
            answer_with(json!({"kind":"error","status":500,"message":"private diagnostic"})),
            "unavailable",
        ),
        (
            answer_with(json!({"kind":"error","message":"private diagnostic"})),
            "unavailable",
        ),
        (answer_with(json!({"kind":"private"})), "invalid_report"),
        (answer_with(Value::Null), "invalid_report"),
        (
            answer_with(quota(json!({"limit5h":{"usedRatio":1.5}}))),
            "invalid_report",
        ),
        (
            answer_with(quota(json!({"monthCode":{"usedRatio":-0.1}}))),
            "invalid_report",
        ),
        (
            answer_with(quota(json!({"limit7d":{"usedRatio":"private"}}))),
            "invalid_report",
        ),
        (
            answer_with(quota(
                json!({"monthTotal":{"usedRatio":0.5,"resetAt":"private"}}),
            )),
            "invalid_report",
        ),
        (oversized, "capture"),
    ];
    let fleet = measured_usage_fleet(&["kimi"]);
    let mut server = fleet.server("codex");
    for (response, reason) in cases {
        let listener = Listener::bind();
        let port = listener.port();
        fleet.script("kimi", json!([Listener::step(&listener.ready())]));
        let sent = String::from_utf8_lossy(&response[..response.len().min(120)]).into_owned();
        let request = listener.answer(response);
        let from = unix_now();
        let mut reports = usage(&mut server, json!({"providers":["kimi"],"full":true}));
        take_read_at(&mut reports["kimi"], from);
        assert_eq!(
            reports["kimi"],
            json!({"status":"unavailable","reason":reason,"routable":false}),
            "{sent}"
        );
        assert_eq!(request.join().unwrap(), expected_request(port));
    }
}

#[test]
fn kimi_refuses_a_ready_line_it_cannot_use_without_connecting() {
    let listener = Listener::bind();
    let port = listener.port();
    let line = |origin: &str, token: &str| format!("{}\n", json!({"origin":origin,"token":token}));
    let loopback = format!("http://127.0.0.1:{port}");
    let cases = [
        (Listener::step("not JSON\n"), "invalid_report"),
        (
            Listener::step(&format!("{}\n", json!({"origin":loopback}))),
            "invalid_report",
        ),
        (
            Listener::step(&line(&format!("http://localhost:{port}"), TOKEN)),
            "invalid_report",
        ),
        (
            Listener::step(&line(&format!("https://127.0.0.1:{port}"), TOKEN)),
            "invalid_report",
        ),
        (
            Listener::step(&line(&format!("{loopback}/"), TOKEN)),
            "invalid_report",
        ),
        (
            Listener::step(&line("http://127.0.0.1:65536", TOKEN)),
            "invalid_report",
        ),
        (
            Listener::step(&line(&format!("http://127.0.0.1:+{port}"), TOKEN)),
            "invalid_report",
        ),
        (
            Listener::step(&line(
                &format!("http://127.0.0.1:{port}@example.invalid"),
                TOKEN,
            )),
            "invalid_report",
        ),
        (
            Listener::step(&line("http://127.0.0.1:0", TOKEN)),
            "invalid_report",
        ),
        // serde maps a JSON array onto the same fields, but the server prints an object.
        (
            Listener::step(&format!("{}\n", json!([loopback, TOKEN]))),
            "invalid_report",
        ),
        // A usable line that the stream ends before its newline.
        (
            json!({"stdout":line(&loopback, TOKEN).trim_end()}),
            "invalid_report",
        ),
        (Listener::step(&line(&loopback, "")), "invalid_report"),
        (
            Listener::step(&line(&loopback, "two words")),
            "invalid_report",
        ),
        (
            Listener::step(&line(&loopback, "token\r\nX-Injected: 1")),
            "invalid_report",
        ),
        (Listener::step(&"x".repeat(REPORT_LIMIT + 1)), "capture"),
        (
            json!({"code":1,"stderr":"private diagnostic"}),
            "unavailable",
        ),
    ];
    let fleet = measured_usage_fleet(&["kimi"]);
    let mut server = fleet.server("codex");
    for (step, reason) in cases {
        fleet.script("kimi", json!([step]));
        let from = unix_now();
        let mut reports = usage(&mut server, json!({"providers":["kimi"]}));
        take_read_at(&mut reports["kimi"], from);
        assert_eq!(
            reports["kimi"],
            json!({"status":"unavailable","reason":reason,"routable":false}),
            "{step}"
        );
        fleet.assert_steps_remaining("kimi", 0);
    }
    assert!(listener.connection().is_none(), "a refused line was used");
    assert!(server.finish().0.success());
    assert!(!server.stderr().contains("private diagnostic"));
}

#[test]
fn kimi_usage_requires_the_measured_release_before_starting_the_server() {
    let fleet = Fleet::new(&["kimi"]);
    fleet.script("kimi", json!([{"stdout":"unexpected server start"}]));
    let mut server = fleet.server("codex");
    let cases = [
        (
            include_str!("../fixtures/kimi/captured-usage-version-macos-2026-11-30.stdout.txt"),
            "unmeasured_cli_version",
        ),
        ("2.8.999", "unmeasured_cli_version"),
        ("99.1.0-beta.1", "unmeasured_cli_version"),
        ("2.9.0-rc.1+build.1", "unmeasured_cli_version"),
        ("unrecognized version", "launch"),
    ];
    for (version, reason) in cases {
        stub_version(&fleet, "kimi", version);
        let reports = usage(&mut server, json!({"providers":["kimi"]}));
        assert_eq!(reports["kimi"]["status"], "unavailable", "{version}");
        assert_eq!(reports["kimi"]["reason"], reason, "{version}");
        assert_eq!(reports["kimi"]["routable"], false);
        assert_eq!(reports["kimi"]["detail"].is_string(), reason == "launch");
        fleet.assert_steps_remaining("kimi", 1);
    }
    let records = fleet.records();
    assert_eq!(records.len(), cases.len());
    assert!(
        records
            .iter()
            .all(|record| record["args"] == json!(["--version"])),
        "an unmeasured Kimi release was asked to start its server"
    );
}

#[test]
fn a_kimi_server_that_cannot_be_started_leaves_no_scratch_directory() {
    let fleet = Fleet::new(&["kimi"]);
    let probing = fleet.root.join("probing");
    let release = fleet.root.join("release");
    // The probe answers with the measured release and stays alive until the test releases it.
    std::fs::write(
        fleet.root.join("kimi.version"),
        json!({"stdout":"2.9.0\n","ready":probing,"wait_for":release}).to_string(),
    )
    .unwrap();
    fleet.script("kimi", json!([{"stdout":"unexpected server start"}]));
    let mut server = fleet.server("codex");
    let from = unix_now();
    server.start_call(15, "usage", json!({"providers":["kimi"]}));
    let until = Instant::now() + WAIT;
    while !probing.exists() {
        assert!(Instant::now() < until, "the version probe did not start");
        thread::sleep(Duration::from_millis(10));
    }
    // Proxenos has located the executable. Moving it now makes the second launch fail.
    let installed = fleet
        .root
        .join("bin")
        .join(format!("kimi{}", std::env::consts::EXE_SUFFIX));
    std::fs::rename(&installed, installed.with_extension("moved")).unwrap();
    std::fs::write(&release, []).unwrap();

    let mut report: Value = serde_json::from_str(text(&server.response(15))).unwrap();
    take_read_at(&mut report["providers"]["kimi"], from);
    assert_eq!(
        report["providers"]["kimi"],
        json!({"status":"unavailable","reason":"unavailable","routable":false})
    );
    let records = fleet.records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["args"], json!(["--version"]));
    fleet.assert_steps_remaining("kimi", 1);
    let scratch: Vec<_> = std::fs::read_dir(&fleet.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("proxenos-run-"))
        .collect();
    assert!(scratch.is_empty(), "{scratch:?}");
}

#[test]
fn a_closed_connection_stops_kimi_while_its_server_has_yet_to_answer() {
    let fleet = measured_usage_fleet(&["kimi"]);
    let lock = fleet.root.join("holding");
    let listener = Listener::bind();
    let mut step = Listener::step(&listener.ready());
    step["hold_file"] = json!(lock);
    fleet.script("kimi", json!([step]));
    let mut server = fleet.server("claude");
    let from = unix_now();
    server.start_call(12, "usage", json!({"providers":["kimi"]}));
    // The request has arrived and no answer follows, so the read is waiting on the socket.
    let pending = listener.wait_for_connection();
    assert_eq!(request_head(&pending), expected_request(listener.port()));
    server.close_input();
    let mut report: Value = serde_json::from_str(text(&server.response(12))).unwrap();
    take_read_at(&mut report["providers"]["kimi"], from);
    assert_eq!(
        report["providers"]["kimi"],
        json!({"status":"unavailable","reason":"cancelled","routable":false})
    );
    assert!(server.finish().0.success());
    assert_released(&lock);
    let records = fleet.records();
    let cwd = std::path::Path::new(records.last().unwrap()["cwd"].as_str().unwrap());
    assert!(!cwd.exists(), "cancelled usage left its scratch directory");
}

#[test]
fn kimi_usage_accepts_build_metadata_on_the_measured_release() {
    let fleet = measured_usage_fleet(&["kimi"]);
    stub_version(&fleet, "kimi", "2.9.0+build.1\n");
    let listener = Listener::bind();
    let port = listener.port();
    fleet.script("kimi", json!([Listener::step(&listener.ready())]));
    let request = listener.answer(SIGNED_OUT.to_vec());
    let mut server = fleet.server("kimi");
    let reports = usage(&mut server, json!({"providers":["kimi"]}));
    // Reaching the account read shows that the version passed the floor.
    assert_eq!(reports["kimi"]["reason"], "authentication", "{reports}");
    assert_eq!(request.join().unwrap(), expected_request(port));
}
