//! Background delegations, `await`, `cancel`, concurrency limit and shutdown (D17).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use uuid::{Uuid, Variant};

use crate::common::{Server, WAIT, text};
use crate::provider_support::{
    Fleet, WITHHELD_OBSERVED_FAILURE_MESSAGE, assert_observed_failure, call, turn,
};

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn lock_file(path: &Path) -> File {
    let ready = format!("{}.ready", path.display());
    wait_until("stub did not hold lock file", || Path::new(&ready).exists());
    File::options().write(true).open(path).unwrap()
}

fn is_free(file: &File) -> bool {
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            true
        }
        Err(_) => false,
    }
}

fn raw_call(server: &mut Server, id: i64, name: &str, args: Value) -> (Value, bool) {
    let response = server.call(id, name, args);
    let is_error = response["result"]["isError"] == true;
    let body: Value = serde_json::from_str(text(&response)).unwrap();
    (body, is_error)
}

/// How long a result stays readable after the first `await` returned it.
const READ_TTL_MS: u64 = 30 * 60 * 1000;
/// How long a result nobody has read is kept, from completion.
const UNREAD_TTL_MS: u64 = 4 * 60 * 60 * 1000;
const TOMBSTONE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const TEST_EPOCH_MS: u64 = 1_800_000_000_000;

fn retention_server(fleet: &Fleet, small_limits: bool) -> Server {
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_BACKGROUND_COMPLETED", "1");
    if small_limits {
        command.env("PROXENOS_TEST_BACKGROUND_SMALL_LIMITS", "1");
    }
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server
}

fn advance_retention(server: &mut Server, id: i64, delta: u64, elapsed: u64) {
    let (body, is_error) = raw_call(
        server,
        id,
        "test_background_advance_time",
        json!({"ms": delta}),
    );
    assert!(!is_error, "{body}");
    assert_eq!(body, json!({"elapsed_ms": elapsed}));
}

fn start_background(server: &mut Server, id: i64) -> String {
    let (body, is_error) = raw_call(
        server,
        id,
        "antigravity",
        json!({"prompt": "background work", "wait": false}),
    );
    assert!(!is_error, "{body}");
    assert_eq!(body["state"], "running", "{body}");
    body["handle"].as_str().unwrap().to_owned()
}

/// Awaits until every handle is terminal. One `await` may return at its wait limit while a stub
/// turn is still running on a loaded host, so it is repeated. One deadline of `WAIT` covers every
/// request write and response read; no retry starts and no answer counts once it has passed.
fn await_background(server: &mut Server, id: i64, handles: &[&str]) -> Value {
    let deadline = Instant::now() + WAIT;
    let mut attempt = 0;
    loop {
        let request = id + 100_000 * attempt;
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "await did not finish within {WAIT:?}");
        server.start_call_within(request, "await", json!({"handles": handles}), left);
        let response = server
            .response_within(request, deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|diagnostic| {
                panic!("await did not finish within {WAIT:?}: {diagnostic}")
            });
        assert!(
            Instant::now() < deadline,
            "await answered after {WAIT:?}: {response}"
        );
        let body: Value = serde_json::from_str(text(&response)).unwrap();
        assert_ne!(response["result"]["isError"], true, "{body}");
        if body["timed_out"] != true {
            assert_eq!(body["satisfied"], true, "{body}");
            assert_eq!(body["timed_out"], false, "{body}");
            return body;
        }
        assert_eq!(body["satisfied"], false, "{body}");
        attempt += 1;
    }
}

#[test]
fn copilot_drains_descendant_pipes_after_the_leader_exits() {
    let fleet = Fleet::new(&["copilot"]);
    let descendant = fleet.root.join("copilot-descendant.lock");
    let answer_written = fleet.root.join("copilot-stdout.ready");
    let release_leader = fleet.root.join("copilot-leader.release");
    fleet.script(
        "copilot",
        json!([{
            "stdout": include_str!("../fixtures/copilot/captured-start-suffix.stdout.jsonl"),
            "pipe_holding_descendant": descendant,
            "ready": answer_written,
            "wait_for": release_leader
        }]),
    );
    let mut server = fleet.server("codex");
    let (started, is_error) = raw_call(
        &mut server,
        1,
        "copilot",
        json!({"prompt": "check", "wait": false}),
    );
    assert!(!is_error, "{started}");
    let handle = started["handle"].as_str().unwrap();
    let locked_pipe = lock_file(&descendant);
    wait_until("Copilot stub did not write the answer", || {
        answer_written.exists()
    });
    assert!(!is_free(&locked_pipe));

    // The unknown handle satisfies await(any) while the Copilot leader still holds the result.
    let (before_release, is_error) = raw_call(
        &mut server,
        2,
        "await",
        json!({"handles": [handle, "not-a-handle"], "condition": "any"}),
    );
    assert!(!is_error, "{before_release}");
    assert_eq!(before_release["results"][0]["state"], "running");

    fs::write(&release_leader, []).unwrap();
    let completed = await_background(&mut server, 3, &[handle]);
    let delegation = &completed["results"][0];
    assert_eq!(delegation["state"], "finished", "{completed}");
    assert!(delegation["result"]["failure"].is_null(), "{completed}");
    assert_eq!(
        delegation["result"]["reported"]["content"],
        "Deterministic fixture answer."
    );
    wait_until("Copilot pipe-holding descendant survived cleanup", || {
        is_free(&locked_pipe)
    });
}

fn kimi_turn(text: &str) -> Value {
    json!({
        "stdout": format!(
            "{}\n{}\n",
            json!({"role": "assistant", "content": text}),
            json!({"role": "meta", "type": "session.resume_hint", "session_id": "session"})
        )
    })
}

#[test]
fn wait_false_await_before_and_after_completion_and_cancel() {
    let fleet = Fleet::new(&["agy"]);
    let lock_a = fleet.root.join("a.lock");
    let go_a = fleet.root.join("a.go");
    let lock_b = fleet.root.join("b.lock");
    let lock_c = fleet.root.join("c.lock");
    let mut step_a = turn("finished from background");
    step_a["hold_file"] = json!(lock_a);
    step_a["wait_for"] = json!(go_a);
    let mut step_b = turn("should be cancelled");
    step_b["hold_file"] = json!(lock_b);
    step_b["sleep_ms"] = json!(60_000);
    let mut step_c = turn("will fail");
    step_c["hold_file"] = json!(lock_c);
    step_c["code"] = json!(17);
    step_c["stderr"] = json!("boom");
    fleet.script("agy", json!([step_a, step_b, step_c]));

    let mut server = retention_server(&fleet, false);

    // Validation errors on await and cancel, including the 16-handle cap (P2 #7).
    let too_many_handles: Vec<String> = (0..17).map(|i| format!("h-{i}")).collect();
    for bad in [
        json!({}),
        json!({"handles": []}),
        json!({"handles": [""]}),
        json!({"handles": too_many_handles}),
        json!({"handles": ["ok"], "condition": "first"}),
        json!({"handles": ["ok"], "extra": true}),
    ] {
        let (body, is_error) = raw_call(&mut server, 1, "await", bad);
        assert!(is_error, "{body}");
        assert_eq!(body["failure"]["kind"], "invalid_request");
    }
    for bad in [
        json!({}),
        json!({"handle": ""}),
        json!({"handle": "x", "extra": 1}),
    ] {
        let (body, is_error) = raw_call(&mut server, 2, "cancel", bad);
        assert!(is_error, "{body}");
        assert_eq!(body["failure"]["kind"], "invalid_request");
    }

    // Start delegation A in the background.
    let (started_a, is_error) = raw_call(
        &mut server,
        10,
        "antigravity",
        json!({"prompt": "work a", "wait": false}),
    );
    assert!(!is_error, "{started_a}");
    assert_eq!(started_a["schema_version"], 1);
    assert_eq!(started_a["state"], "running");
    assert_eq!(started_a["provider"], "antigravity");
    let handle_a = started_a["handle"].as_str().unwrap().to_owned();
    assert_ne!(handle_a, "session");
    let held_a = lock_file(&lock_a);
    assert!(!is_free(&held_a));

    // Await before completion, then cancel the await request itself: delegation A keeps running.
    server.start_call(
        11,
        "await",
        json!({"handles": [handle_a], "condition": "all"}),
    );
    std::thread::sleep(Duration::from_millis(100));
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 11 }
    }));
    assert_eq!(
        text(&server.call(12, "test_echo", json!({"still_alive": true}))),
        r#"{"still_alive":true}"#
    );
    assert!(
        !is_free(&held_a),
        "cancelling await must not cancel the delegation"
    );

    // Unknown handles report unknown immediately; condition=any returns running + unknown at once.
    let (mixed, is_error) = raw_call(
        &mut server,
        13,
        "await",
        json!({"handles": [handle_a, "not-a-handle"], "condition": "any"}),
    );
    assert!(!is_error, "{mixed}");
    assert_eq!(mixed["condition"], "any");
    assert_eq!(mixed["satisfied"], true);
    assert_eq!(mixed["timed_out"], false);
    assert_eq!(mixed["results"][0]["state"], "running");
    assert_eq!(mixed["results"][0]["cancel_requested"], false);
    assert_eq!(mixed["results"][1]["state"], "unknown");

    // Release delegation A and await after completion.
    fs::write(&go_a, []).unwrap();
    let (done_a, is_error) = raw_call(
        &mut server,
        14,
        "await",
        json!({"handles": [handle_a], "condition": "all"}),
    );
    assert!(!is_error, "{done_a}");
    assert_eq!(done_a["satisfied"], true);
    assert_eq!(done_a["timed_out"], false);
    assert_eq!(done_a["results"][0]["state"], "finished");
    assert_eq!(
        done_a["results"][0]["result"]
            .as_object()
            .unwrap()
            .get("failure"),
        Some(&Value::Null),
        "{done_a}"
    );
    assert_eq!(
        done_a["results"][0]["result"]["reported"]["content"],
        "finished from background"
    );
    assert_eq!(
        done_a["results"][0]["result"]["reported"]["thread_id"],
        "session"
    );

    // Reading a result does not consume it, duplicate handles are deduplicated (P2 #7),
    // and cancel on a finished handle leaves it finished.
    let (again, _) = raw_call(
        &mut server,
        15,
        "await",
        json!({"handles": [handle_a, handle_a]}),
    );
    assert_eq!(again["results"].as_array().unwrap().len(), 1, "{again}");
    assert_eq!(again["results"][0]["state"], "finished");
    assert_eq!(
        again["results"][0]["result"]["reported"]["content"],
        "finished from background"
    );
    let (cancel_finished, is_error) =
        raw_call(&mut server, 16, "cancel", json!({"handle": handle_a}));
    assert!(!is_error, "{cancel_finished}");
    assert_eq!(cancel_finished["state"], "finished");
    assert_eq!(cancel_finished["cancel_requested"], false);

    // Unknown handle on cancel.
    let (cancel_unknown, is_error) =
        raw_call(&mut server, 17, "cancel", json!({"handle": "missing"}));
    assert!(!is_error, "{cancel_unknown}");
    assert_eq!(cancel_unknown["state"], "unknown");
    assert_eq!(cancel_unknown["cancel_requested"], false);

    // Start delegation B in the background and cancel it while running.
    let (started_b, is_error) = raw_call(
        &mut server,
        18,
        "antigravity",
        json!({"prompt": "work b", "wait": false}),
    );
    assert!(!is_error, "{started_b}");
    let handle_b = started_b["handle"].as_str().unwrap().to_owned();
    let held_b = lock_file(&lock_b);
    let (cancelled_b, is_error) = raw_call(&mut server, 19, "cancel", json!({"handle": handle_b}));
    assert!(!is_error, "{cancelled_b}");
    assert_eq!(cancelled_b["state"], "running");
    assert_eq!(cancelled_b["cancel_requested"], true);

    let (awaited_b, is_error) = raw_call(
        &mut server,
        20,
        "await",
        json!({"handles": [handle_b], "condition": "all"}),
    );
    assert!(!is_error, "{awaited_b}");
    assert_eq!(awaited_b["results"][0]["state"], "cancelled");
    assert_eq!(
        awaited_b["results"][0]["result"]["observed"]["failure"]["kind"],
        "cancellation"
    );
    assert_eq!(
        awaited_b["results"][0]["result"]["failure"]["kind"],
        "cancellation"
    );
    assert_eq!(
        awaited_b["results"][0]["result"]["failure"]["source"],
        "observed"
    );
    wait_until("cancelled child lock was not released", || is_free(&held_b));

    // A background delegation that fails stores its failed envelope.
    let (started_c, _) = raw_call(
        &mut server,
        21,
        "antigravity",
        json!({"prompt": "work c", "wait": false}),
    );
    let handle_c = started_c["handle"].as_str().unwrap().to_owned();
    let (awaited_c, _) = raw_call(&mut server, 22, "await", json!({"handles": [handle_c]}));
    assert_eq!(awaited_c["results"][0]["state"], "failed");
    assert_eq!(
        awaited_c["results"][0]["result"]["observed"]["failure"]["kind"],
        "abnormal_exit"
    );
    assert_eq!(
        awaited_c["results"][0]["result"]["failure"]["kind"],
        "abnormal_exit"
    );
    assert_eq!(
        awaited_c["results"][0]["result"]["failure"]["source"],
        "observed"
    );

    advance_retention(&mut server, 23, READ_TTL_MS, READ_TTL_MS);
    let expired = await_background(&mut server, 24, &[&handle_b, &handle_c]);
    assert_eq!(expired["results"][0]["state"], "expired", "{expired}");
    let cancelled = &expired["results"][0]["tombstone"];
    assert_eq!(cancelled["terminal_state"], "cancelled", "{expired}");
    assert_eq!(cancelled["failure_kind"], "cancellation", "{expired}");
    assert_eq!(expired["results"][1]["state"], "expired", "{expired}");
    assert_eq!(
        expired["results"][1]["tombstone"]["terminal_state"],
        "failed"
    );
    assert_eq!(
        expired["results"][1]["tombstone"]["failure_kind"],
        "abnormal_exit"
    );

    // A handle belongs only to its creating server process.
    let mut other = fleet.server("claude");
    let (foreign, _) = raw_call(&mut other, 1, "await", json!({"handles": [handle_a]}));
    assert_eq!(foreign["results"][0]["state"], "unknown");
}

#[test]
fn await_expires_at_the_20_second_limit_without_cancelling_the_delegation() {
    let fleet = Fleet::new(&["agy"]);
    let lock = fleet.root.join("slow.lock");
    let go = fleet.root.join("slow.go");
    let mut step = turn("completed after wait limit");
    step["hold_file"] = json!(lock);
    step["wait_for"] = json!(go);
    fleet.script("agy", json!([step]));

    let mut server = fleet.server("claude");
    let (started, is_error) = raw_call(
        &mut server,
        1,
        "antigravity",
        json!({"prompt": "slow work", "wait": false}),
    );
    assert!(!is_error, "{started}");
    let handle = started["handle"].as_str().unwrap().to_owned();
    let held = lock_file(&lock);

    let began = Instant::now();
    server.start_call(2, "await", json!({"handles": [handle], "condition": "all"}));
    let frame = server
        .next_frame(Instant::now() + Duration::from_secs(30))
        .expect("await returns after 20 s limit");
    let waited = began.elapsed();
    assert_eq!(frame["id"], 2);
    let body: Value = serde_json::from_str(text(&frame)).unwrap();
    assert!(
        waited >= Duration::from_secs(19),
        "await returned too early: {waited:?}"
    );
    assert_eq!(body["satisfied"], false);
    assert_eq!(body["timed_out"], true);
    assert_eq!(body["wait_limit_ms"], 20_000);
    assert_eq!(body["results"][0]["state"], "running");
    assert!(
        !is_free(&held),
        "await timeout must not cancel an unfinished delegation"
    );

    fs::write(&go, []).unwrap();
    let (done, _) = raw_call(&mut server, 3, "await", json!({"handles": [handle]}));
    assert_eq!(done["satisfied"], true);
    assert_eq!(done["timed_out"], false);
    assert_eq!(done["results"][0]["state"], "finished");
    assert_eq!(
        done["results"][0]["result"]["reported"]["content"],
        "completed after wait limit"
    );
}

#[test]
fn await_reports_completion_when_its_deadline_and_the_handle_are_ready_together() {
    let fleet = Fleet::new(&["agy"]);
    let go = fleet.root.join("complete");
    let mut step = turn("done at deadline");
    step["wait_for"] = json!(go);
    fleet.script("agy", json!([step]));
    let mut command = fleet.command("claude");
    command.env("PROXENOS_TEST_AWAIT_DEADLINE_ON_UPDATE", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let (started, is_error) = raw_call(
        &mut server,
        1,
        "antigravity",
        json!({"prompt": "wait for release", "wait": false}),
    );
    assert!(!is_error, "{started}");
    let handle = started["handle"].as_str().unwrap();
    server.start_call(2, "await", json!({"handles": [handle]}));
    server.wait_for_stderr("proxenos test await: waiting for update");
    fs::write(go, []).unwrap();

    let frame = server.next_frame(Instant::now() + WAIT).unwrap();
    assert_eq!(frame["id"], 2, "{frame}");
    let result: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_eq!(result["satisfied"], true, "{result}");
    assert_eq!(result["timed_out"], false, "{result}");
    let item = &result["results"][0];
    assert_eq!(item["handle"], handle, "{result}");
    assert_eq!(item["state"], "finished", "{result}");
    assert_eq!(item["result"]["reported"]["content"], "done at deadline");
}

#[test]
fn fourth_concurrent_delegation_is_refused_as_busy_until_a_slot_frees() {
    let fleet = Fleet::new(&["kimi"]);
    let mut steps = Vec::new();
    let mut locks = Vec::new();
    let mut releases = Vec::new();
    for i in 0..3 {
        let lock = fleet.root.join(format!("slot-{i}.lock"));
        let go = fleet.root.join(format!("slot-{i}.go"));
        let mut step = kimi_turn(&format!("done-{i}"));
        step["hold_file"] = json!(lock);
        step["wait_for"] = json!(go);
        steps.push(step);
        locks.push(lock);
        releases.push(go);
    }
    steps.push(kimi_turn("fourth-after-free"));
    fleet.script("kimi", Value::Array(steps));

    let mut server = fleet.server("claude");
    let mut handles = Vec::new();
    for (i, lock) in locks.iter().enumerate() {
        let (started, is_error) = raw_call(
            &mut server,
            10 + i as i64,
            "kimi",
            json!({"prompt": format!("task {i}"), "wait": false}),
        );
        assert!(!is_error, "{started}");
        handles.push(started["handle"].as_str().unwrap().to_owned());
        let _ = lock_file(lock);
    }

    // Both background and foreground 4th delegations fail immediately with busy.
    let busy_bg = call(
        &mut server,
        "kimi",
        json!({"prompt": "too many bg", "wait": false}),
    );
    assert_eq!(busy_bg["observed"]["state"], "failed");
    assert_eq!(busy_bg["observed"]["failure"]["kind"], "busy");
    assert_eq!(busy_bg["failure"]["kind"], "busy");
    assert_eq!(busy_bg["failure"]["source"], "observed");

    let busy_fg = call(
        &mut server,
        "kimi",
        json!({"prompt": "too many fg", "wait": true}),
    );
    assert_eq!(busy_fg["observed"]["state"], "failed");
    assert_eq!(busy_fg["observed"]["failure"]["kind"], "busy");
    assert_eq!(busy_fg["failure"]["kind"], "busy");
    assert_eq!(busy_fg["failure"]["source"], "observed");

    // Release one slot and await(any) until that slot completes.
    fs::write(&releases[0], []).unwrap();
    let (any_done, is_error) = raw_call(
        &mut server,
        20,
        "await",
        json!({"handles": handles, "condition": "any"}),
    );
    assert!(!is_error, "{any_done}");
    assert_eq!(any_done["satisfied"], true);
    assert_eq!(any_done["results"][0]["state"], "finished");

    // Now a new delegation is admitted and finishes.
    let admitted = call(&mut server, "kimi", json!({"prompt": "slot free"}));
    assert_eq!(admitted["observed"]["state"], "finished");
    assert_eq!(admitted["reported"]["content"], "fourth-after-free");

    // Release remaining two and await(all).
    fs::write(&releases[1], []).unwrap();
    fs::write(&releases[2], []).unwrap();
    let (all_done, _) = raw_call(
        &mut server,
        21,
        "await",
        json!({"handles": [&handles[1], &handles[2]], "condition": "all"}),
    );
    assert_eq!(all_done["satisfied"], true);
    assert_eq!(all_done["results"][0]["state"], "finished");
    assert_eq!(all_done["results"][1]["state"], "finished");
}

#[test]
fn shutdown_stops_running_background_delegations_within_the_ten_second_limit() {
    let fleet = Fleet::new(&["kimi"]);
    let lock_1 = fleet.root.join("bg1.lock");
    let lock_2 = fleet.root.join("bg2.lock");
    let mut step_1 = kimi_turn("never");
    step_1["hold_file"] = json!(lock_1);
    step_1["sleep_ms"] = json!(60_000);
    let mut step_2 = kimi_turn("never");
    step_2["hold_file"] = json!(lock_2);
    step_2["sleep_ms"] = json!(60_000);
    fleet.script("kimi", json!([step_1, step_2]));

    let mut server = fleet.server("claude");
    for id in [1, 2] {
        let (started, is_error) = raw_call(
            &mut server,
            id,
            "kimi",
            json!({"prompt": "long background", "wait": false}),
        );
        assert!(!is_error, "{started}");
    }
    let held_1 = lock_file(&lock_1);
    let held_2 = lock_file(&lock_2);
    assert!(!is_free(&held_1) && !is_free(&held_2));

    let (status, took) = server.finish();
    assert!(status.success(), "{status}: {}", server.stderr());
    assert!(
        took < Duration::from_secs(10),
        "shutdown with background delegations took {took:?}"
    );
    assert!(is_free(&held_1) && is_free(&held_2));
}

#[test]
fn retained_background_results_are_bounded_and_evict_the_oldest() {
    let fleet = Fleet::new(&["agy"]);
    let release = fleet.root.join("release-at-age-boundary");
    let mut steps: Vec<Value> = (0..17).map(|i| turn(&format!("answer-{i}"))).collect();
    let mut last = turn("answer-at-age-boundary");
    last["wait_for"] = json!(release);
    steps.push(last);
    fleet.script("agy", Value::Array(steps));

    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_AWAIT_WAITING", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let mut handles = Vec::new();
    for i in 0..17 {
        let (started, is_error) = raw_call(
            &mut server,
            100 + i,
            "antigravity",
            json!({"prompt": format!("item {i}"), "wait": false}),
        );
        assert!(!is_error, "{started}");
        let handle = started["handle"].as_str().unwrap().to_owned();
        let (done, _) = raw_call(&mut server, 200 + i, "await", json!({"handles": [handle]}));
        assert_eq!(done["results"][0]["state"], "finished", "{done}");
        handles.push(handle);
    }

    let (checked, _) = raw_call(
        &mut server,
        300,
        "await",
        json!({"handles": [&handles[0], &handles[1], &handles[16]], "condition": "all"}),
    );
    assert_eq!(checked["results"][0]["state"], "expired", "{checked}");
    assert_eq!(checked["results"][0]["tombstone"]["reason"], "capacity");
    assert!(checked["results"][0].get("result").is_none());
    assert_eq!(checked["results"][1]["state"], "finished");
    assert_eq!(checked["results"][2]["state"], "finished");

    // Let the next completion exceed the count cap just as the older results reach their TTL.
    let handle = start_background(&mut server, 301);
    let handles_at_boundary = [&handle, &handles[1]];
    server.start_call(302, "await", json!({"handles": handles_at_boundary}));
    server.wait_for_stderr(&format!(
        "proxenos test await: waiting for update {handles_at_boundary:?}"
    ));
    advance_retention(&mut server, 303, READ_TTL_MS, READ_TTL_MS);
    fs::write(release, []).unwrap();
    let result: Value = serde_json::from_str(text(&server.response(302))).unwrap();
    assert_eq!(result["results"][0]["state"], "finished", "{result}");
    assert_eq!(result["results"][1]["state"], "expired", "{result}");
    assert_eq!(result["results"][1]["tombstone"]["reason"], "age");
    assert_eq!(result["results"][1]["tombstone"]["age_rule"], "read");
    let original = await_background(&mut server, 304, &[&handles[0]]);
    assert_eq!(original["results"][0]["tombstone"]["reason"], "capacity");
}

#[test]
fn retained_background_results_evict_the_oldest_when_they_exceed_the_byte_limit() {
    const BYTE_LIMIT: usize = 1 << 20;
    // Escaping the instructions in observed.requested and observed.passed makes the
    // result JSON large while keeping the CLI argument below Windows' length limit.
    let instructions = "\u{0001}".repeat(29 * 1024);
    let answers = ["first answer", "second answer", "third answer"];
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!(answers.map(turn)));

    let mut server = fleet.server("claude");
    let mut handles = Vec::new();
    let mut result_bytes = [0; 3];
    for (index, answer) in answers.into_iter().enumerate() {
        let (started, is_error) = raw_call(
            &mut server,
            10 + index as i64,
            "antigravity",
            json!({"prompt": format!("item {index}"), "instructions": instructions, "wait": false}),
        );
        assert!(!is_error, "{started}");
        assert_eq!(started["state"], "running", "{started}");
        let handle = started["handle"].as_str().unwrap().to_owned();

        // Finish each delegation before starting the next to fix the retention order.
        let (done, is_error) = raw_call(
            &mut server,
            20 + index as i64,
            "await",
            json!({"handles": [handle]}),
        );
        assert!(!is_error, "result {index} failed to await");
        let item = &done["results"][0];
        assert_eq!(item["handle"], handle);
        assert_eq!(
            item["state"], "finished",
            "result {index}: observed failure {}, reported failure {}",
            item["result"]["observed"]["failure"], item["result"]["reported"]["failure"]
        );
        let result = &item["result"];
        assert_eq!(result["reported"]["content"], answer);
        result_bytes[index] = result.to_string().len();
        handles.push(handle);
    }
    assert!(result_bytes[..2].iter().sum::<usize>() <= BYTE_LIMIT);
    assert!(result_bytes.iter().sum::<usize>() > BYTE_LIMIT);

    let (checked, is_error) = raw_call(&mut server, 30, "await", json!({"handles": handles}));
    assert!(!is_error, "retained results failed to await");
    let results = checked["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["handle"], handles[0]);
    assert_eq!(results[0]["state"], "expired", "{checked}");
    assert_eq!(results[0]["tombstone"]["reason"], "capacity");
    assert!(results[0].get("result").is_none());
    for index in 1..3 {
        let item = &results[index];
        assert_eq!(item["handle"], handles[index]);
        assert_eq!(item["state"], "finished");
        assert_eq!(item["result"]["reported"]["content"], answers[index]);
    }
}

#[test]
fn expired_result_keeps_its_thread_id_and_counts_as_done() {
    let fleet = Fleet::new(&["agy"]);
    let release = fleet.root.join("release");
    let mut held = turn("second answer");
    held["wait_for"] = json!(release);
    fleet.script(
        "agy",
        json!([turn("original answer"), held, turn("reply answer")]),
    );
    fs::write(fleet.root.join("session.db"), []).unwrap();
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_AGY_CONVERSATIONS_DIR", &fleet.root)
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_AWAIT_WAITING", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    advance_retention(&mut server, 1, 123, 123);
    let first = start_background(&mut server, 2);
    await_background(&mut server, 3, &[&first]);
    advance_retention(&mut server, 4, READ_TTL_MS - 1, 123 + READ_TTL_MS - 1);
    let retained = await_background(&mut server, 5, &[&first]);
    assert_eq!(
        retained["results"][0]["result"]["reported"]["content"],
        "original answer"
    );
    advance_retention(&mut server, 6, 1, 123 + READ_TTL_MS);

    let (cancelled, is_error) = raw_call(&mut server, 7, "cancel", json!({"handle": first}));
    assert!(!is_error, "{cancelled}");
    assert_eq!(
        cancelled,
        json!({
            "schema_version": 1, "handle": first, "state": "expired", "cancel_requested": false
        })
    );
    let expired = await_background(&mut server, 8, &[&first]);
    assert_eq!(
        expired,
        json!({
            "schema_version": 1,
            "condition": "all",
            "satisfied": true,
            "timed_out": false,
            "wait_limit_ms": 20_000,
            "results": [{
                "handle": first,
                "state": "expired",
                "tombstone": {
                    "provider": "antigravity",
                    "terminal_state": "finished",
                    "failure_kind": null,
                    "failure_reason": null,
                    "finished_at_ms": TEST_EPOCH_MS + 123,
                    "thread_id": "session",
                    "reason": "age",
                    "age_rule": "read"
                }
            }]
        })
    );

    let second = start_background(&mut server, 9);
    let handles = [&first, &second];
    let (any, is_error) = raw_call(
        &mut server,
        10,
        "await",
        json!({"handles": handles, "condition": "any"}),
    );
    assert!(!is_error, "{any}");
    assert_eq!(any["satisfied"], true, "{any}");
    assert_eq!(any["timed_out"], false, "{any}");
    assert_eq!(any["results"][0], expired["results"][0]);
    assert_eq!(any["results"][1]["state"], "running", "{any}");

    server.start_call(11, "await", json!({"handles": handles, "condition": "all"}));
    server.wait_for_stderr(&format!(
        "proxenos test await: waiting for update {handles:?}"
    ));
    fs::write(release, []).unwrap();
    let all: Value = serde_json::from_str(text(&server.response(11))).unwrap();
    assert_eq!(all["satisfied"], true, "{all}");
    assert_eq!(all["timed_out"], false, "{all}");
    assert_eq!(all["results"][0], expired["results"][0]);
    assert_eq!(all["results"][1]["state"], "finished", "{all}");

    let reply = call(
        &mut server,
        "antigravity-reply",
        json!({
            "thread_id": expired["results"][0]["tombstone"]["thread_id"],
            "model": "fixture-model",
            "prompt": "continue"
        }),
    );
    assert_eq!(reply["reported"]["content"], "reply answer", "{reply}");
    let records = fleet.records();
    let args = records.last().unwrap()["args"].as_array().unwrap();
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--conversation" && pair[1] == "session")
    );
}

#[test]
fn the_advertised_result_retention_is_the_one_applied() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("kept answer"), turn("unread answer")]));
    let mut server = retention_server(&fleet, false);
    let list = server.request(1, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let description = tools
        .iter()
        .find(|tool| tool["name"] == "await")
        .and_then(|tool| tool["description"].as_str())
        .unwrap();
    assert!(
        description.contains("kept until an await returns it, for at most 4 hours from completion")
            && description.contains("30 minutes after that first read")
            && description.contains("more than 16 results or 1024 KiB")
            && description.contains("reason is age, with age_rule read or unread, or capacity")
            && description.contains("even if the answer never reaches the caller")
            && description.contains("the newest result is kept even if it alone is larger")
            && description.contains("do not survive its restart"),
        "{description}"
    );

    let (body, is_error) = raw_call(
        &mut server,
        2,
        "antigravity",
        json!({"prompt": "background work", "wait": false}),
    );
    assert!(!is_error, "{body}");
    assert_eq!(body["result_retention_ms"], UNREAD_TTL_MS, "{body}");
    assert_eq!(body["read_result_retention_ms"], READ_TTL_MS, "{body}");
    let read = body["handle"].as_str().unwrap().to_owned();
    let finished = await_background(&mut server, 3, &[&read]);
    assert_eq!(finished["results"][0]["state"], "finished", "{finished}");
    // The second finishes and is not read.
    let unread = start_background(&mut server, 4);
    server.wait_for_stderr(&format!("proxenos test background: completed {unread}"));

    // A read result stays readable until the advertised time has passed since its first read,
    // and reading it again does not extend that.
    advance_retention(&mut server, 7, READ_TTL_MS - 1, READ_TTL_MS - 1);
    let kept = await_background(&mut server, 8, &[&read]);
    assert_eq!(kept["results"][0]["state"], "finished", "{kept}");
    advance_retention(&mut server, 9, 1, READ_TTL_MS);
    let expired = await_background(&mut server, 10, &[&read]);
    assert_eq!(expired["results"][0]["state"], "expired", "{expired}");
    assert_eq!(
        expired["results"][0]["tombstone"]["reason"], "age",
        "{expired}"
    );
    assert_eq!(expired["results"][0]["tombstone"]["age_rule"], "read");

    // An unread result outlives the read one, up to the advertised time since completion.
    let (still, _) = raw_call(&mut server, 11, "cancel", json!({"handle": unread}));
    assert_eq!(still["state"], "finished", "{still}");
    advance_retention(
        &mut server,
        12,
        UNREAD_TTL_MS - READ_TTL_MS - 1,
        UNREAD_TTL_MS - 1,
    );
    let (still, _) = raw_call(&mut server, 13, "cancel", json!({"handle": unread}));
    assert_eq!(still["state"], "finished", "{still}");
    advance_retention(&mut server, 14, 1, UNREAD_TTL_MS);
    let expired = await_background(&mut server, 15, &[&unread]);
    assert_eq!(expired["results"][0]["state"], "expired", "{expired}");
    assert_eq!(
        expired["results"][0]["tombstone"]["reason"], "age",
        "{expired}"
    );
    assert_eq!(expired["results"][0]["tombstone"]["age_rule"], "unread");
}

#[test]
fn a_first_read_late_in_the_unread_window_still_gets_its_read_time() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("late answer")]));
    let mut server = retention_server(&fleet, false);
    let handle = start_background(&mut server, 1);
    server.wait_for_stderr(&format!("proxenos test background: completed {handle}"));
    advance_retention(&mut server, 3, UNREAD_TTL_MS - 1, UNREAD_TTL_MS - 1);
    let first = await_background(&mut server, 4, &[&handle]);
    assert_eq!(
        first["results"][0]["result"]["reported"]["content"],
        "late answer"
    );
    // Past four hours from completion, but within the read retention of its first read.
    advance_retention(
        &mut server,
        5,
        READ_TTL_MS - 1,
        UNREAD_TTL_MS + READ_TTL_MS - 2,
    );
    let again = await_background(&mut server, 6, &[&handle]);
    assert_eq!(again["results"][0]["state"], "finished", "{again}");
    advance_retention(&mut server, 7, 1, UNREAD_TTL_MS + READ_TTL_MS - 1);
    let expired = await_background(&mut server, 8, &[&handle]);
    assert_eq!(
        expired["results"][0]["tombstone"]["reason"], "age",
        "{expired}"
    );
    assert_eq!(expired["results"][0]["tombstone"]["age_rule"], "read");
}

#[test]
fn with_every_result_unread_the_count_limit_evicts_the_oldest() {
    let fleet = Fleet::new(&["agy"]);
    let steps: Vec<Value> = (0..17).map(|i| turn(&format!("answer-{i}"))).collect();
    fleet.script("agy", Value::Array(steps));
    let mut server = retention_server(&fleet, false);
    let mut handles = Vec::new();
    for i in 0..17 {
        let handle = start_background(&mut server, 100 + i);
        server.wait_for_stderr(&format!("proxenos test background: completed {handle}"));
        handles.push(handle);
    }
    let checked = await_background(&mut server, 200, &[&handles[0], &handles[1]]);
    assert_eq!(checked["results"][0]["state"], "expired", "{checked}");
    assert_eq!(
        checked["results"][0]["tombstone"]["reason"], "capacity",
        "{checked}"
    );
    assert_eq!(
        checked["results"][0]["tombstone"].get("age_rule"),
        Some(&Value::Null),
        "{checked}"
    );
    assert_eq!(
        checked["results"][1]["result"]["reported"]["content"], "answer-1",
        "{checked}"
    );
}

#[test]
fn tombstones_age_out_by_completion_even_when_results_left_out_of_order() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("older answer"), turn("newer answer")]));
    let mut server = retention_server(&fleet, false);
    // The older result finishes at 0 and is never read; the newer finishes an hour later and is
    // read at once, so it is evicted first, three and a half hours before the older one.
    let older = start_background(&mut server, 1);
    server.wait_for_stderr(&format!("proxenos test background: completed {older}"));
    const HOUR_MS: u64 = 60 * 60 * 1000;
    advance_retention(&mut server, 2, HOUR_MS, HOUR_MS);
    let newer = start_background(&mut server, 3);
    await_background(&mut server, 4, &[&newer]);
    advance_retention(&mut server, 5, READ_TTL_MS, HOUR_MS + READ_TTL_MS);
    // Looking the newer one up now evicts it, while the older one is still kept.
    let newer_gone = await_background(&mut server, 50, &[&newer]);
    assert_eq!(
        newer_gone["results"][0]["tombstone"]["age_rule"], "read",
        "{newer_gone}"
    );
    advance_retention(
        &mut server,
        6,
        UNREAD_TTL_MS - HOUR_MS - READ_TTL_MS,
        UNREAD_TTL_MS,
    );
    let both = await_background(&mut server, 7, &[&older, &newer]);
    assert_eq!(
        both["results"][0]["tombstone"]["age_rule"], "unread",
        "{both}"
    );
    assert_eq!(
        both["results"][1]["tombstone"]["age_rule"], "read",
        "{both}"
    );

    // Each tombstone lasts 24 hours from its own completion, whatever order the results left in.
    advance_retention(
        &mut server,
        8,
        TOMBSTONE_TTL_MS - UNREAD_TTL_MS,
        TOMBSTONE_TTL_MS,
    );
    let aged = await_background(&mut server, 9, &[&older, &newer]);
    assert_eq!(aged["results"][0]["tombstone"], Value::Null, "{aged}");
    assert_eq!(
        aged["results"][1]["tombstone"]["finished_at_ms"],
        TEST_EPOCH_MS + HOUR_MS,
        "{aged}"
    );
}

#[test]
fn an_await_still_waiting_does_not_read_and_its_answer_does() {
    let fleet = Fleet::new(&["agy"]);
    let release = fleet.root.join("release");
    let mut held = turn("held answer");
    held["wait_for"] = json!(release);
    fleet.script("agy", json!([turn("finished answer"), held]));
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_BACKGROUND_COMPLETED", "1")
        .env("PROXENOS_TEST_AWAIT_WAITING", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let finished = start_background(&mut server, 1);
    server.wait_for_stderr(&format!("proxenos test background: completed {finished}"));
    let held = start_background(&mut server, 2);

    // The pending await sees the finished body while it waits, but has not returned it.
    let handles = [finished.clone(), held.clone()];
    server.start_call(3, "await", json!({"handles": handles, "condition": "all"}));
    server.wait_for_stderr(&format!(
        "proxenos test await: waiting for update {handles:?}"
    ));
    advance_retention(&mut server, 4, READ_TTL_MS, READ_TTL_MS);
    let (state, _) = raw_call(&mut server, 5, "cancel", json!({"handle": finished}));
    assert_eq!(state["state"], "finished", "{state}");

    // Its answer returns the body, which starts the read retention there.
    fs::write(release, []).unwrap();
    let answer = server.response(3);
    let answered: Value = serde_json::from_str(text(&answer)).unwrap();
    assert_eq!(
        answered["results"][0]["result"]["reported"]["content"], "finished answer",
        "{answered}"
    );
    advance_retention(&mut server, 6, READ_TTL_MS - 1, 2 * READ_TTL_MS - 1);
    let (state, _) = raw_call(&mut server, 7, "cancel", json!({"handle": finished}));
    assert_eq!(state["state"], "finished", "{state}");
    advance_retention(&mut server, 8, 1, 2 * READ_TTL_MS);
    let gone = await_background(&mut server, 9, &[&finished]);
    assert_eq!(
        gone["results"][0]["tombstone"]["age_rule"], "read",
        "{gone}"
    );
}

#[test]
fn a_lone_result_over_the_byte_limit_is_kept() {
    const BYTE_LIMIT: usize = 1 << 20;
    let fleet = Fleet::new(&["git", "agy"]);
    let root = fleet.root.display();
    let missing_common = fleet.root.join("missing-common");
    let metadata = json!({
        "stdout": format!("{root}\nobjects\nindex\n{}\nsha1\n", missing_common.display())
    });
    let ignore_case = json!({"stdout": "false\n"});
    // Stay below git::LIMIT (256 KiB) in stdout while JSON escaping pushes the finalized
    // envelope past 1 MiB without putting any large text on a child command line.
    let oversized_status = json!({
        "stdout": format!("?? {}\0", "\u{0001}".repeat(176 * 1024))
    });
    let no_git = json!({"code": 1});
    fleet.script(
        "git",
        json!([
            metadata,
            ignore_case,
            oversized_status,
            no_git,
            no_git,
            no_git,
            metadata,
            ignore_case,
            oversized_status,
            no_git,
        ]),
    );
    fleet.script(
        "agy",
        json!([
            turn("lone oversized"),
            turn("small older"),
            turn("newest oversized"),
        ]),
    );
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_BACKGROUND_COMPLETED", "1")
        .env("PROXENOS_TEST_GIT_TIMEOUT_MS", "10000");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    // 1. On an empty cache, a lone result over 1 MiB is kept both while unread and after reading.
    let lone = start_background(&mut server, 1);
    server.wait_for_stderr(&format!("proxenos test background: completed {lone}"));
    let (unread_state, is_error) = raw_call(&mut server, 2, "cancel", json!({"handle": &lone}));
    assert!(!is_error, "{unread_state}");
    assert_eq!(unread_state["state"], "finished", "{unread_state}");
    let first = await_background(&mut server, 3, &[&lone]);
    assert_eq!(first["results"][0]["state"], "finished");
    assert_eq!(
        first["results"][0]["result"]["reported"]["content"],
        "lone oversized"
    );
    let lone_bytes = first["results"][0]["result"].to_string().len();
    assert!(
        lone_bytes > BYTE_LIMIT,
        "expected lone result > {BYTE_LIMIT} bytes, got {lone_bytes}"
    );

    // 2. A small follow-up evicts the oversized read result under capacity while remaining
    // retained itself (checked via cancel so it stays unread).
    let older = start_background(&mut server, 4);
    server.wait_for_stderr(&format!("proxenos test background: completed {older}"));
    let (lone_after_older, is_error) = raw_call(&mut server, 5, "cancel", json!({"handle": &lone}));
    assert!(!is_error, "{lone_after_older}");
    assert_eq!(lone_after_older["state"], "expired", "{lone_after_older}");
    let (older_retained, is_error) = raw_call(&mut server, 6, "cancel", json!({"handle": &older}));
    assert!(!is_error, "{older_retained}");
    assert_eq!(older_retained["state"], "finished", "{older_retained}");

    // 3. A newer oversized result evicts the unread older one and is still kept alone.
    let newest = start_background(&mut server, 7);
    server.wait_for_stderr(&format!("proxenos test background: completed {newest}"));
    let checked = await_background(&mut server, 8, &[&lone, &older, &newest]);
    for index in [0, 1] {
        assert_eq!(checked["results"][index]["state"], "expired");
        assert_eq!(
            checked["results"][index]["tombstone"]["reason"], "capacity",
            "{}",
            checked["results"][index]
        );
        assert_eq!(
            checked["results"][index]["tombstone"].get("age_rule"),
            Some(&Value::Null),
            "{}",
            checked["results"][index]
        );
        assert!(checked["results"][index].get("result").is_none());
    }
    assert_eq!(checked["results"][2]["state"], "finished");
    assert_eq!(
        checked["results"][2]["result"]["reported"]["content"],
        "newest oversized"
    );
    let newest_bytes = checked["results"][2]["result"].to_string().len();
    assert!(
        newest_bytes > BYTE_LIMIT,
        "expected newest result > {BYTE_LIMIT} bytes, got {newest_bytes}"
    );

    for record in fleet.records() {
        let argv_bytes: usize = record["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap().len())
            .sum();
        assert!(
            argv_bytes < 8 * 1024,
            "child command line unexpectedly large ({argv_bytes} bytes) for {}",
            record["cli"]
        );
    }
    fleet.assert_steps_remaining("git", 0);
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn a_timed_out_await_counts_as_a_read_of_a_finished_sibling() {
    const HOUR_MS: u64 = 60 * 60 * 1000;
    let fleet = Fleet::new(&["kimi"]);
    let lock_running = fleet.root.join("running.lock");
    let release_running = fleet.root.join("running.go");
    let release_trigger = fleet.root.join("trigger.go");
    let mut running_step = kimi_turn("still running");
    running_step["hold_file"] = json!(lock_running);
    running_step["wait_for"] = json!(release_running);
    let mut trigger_step = kimi_turn("triggered update");
    trigger_step["wait_for"] = json!(release_trigger);
    fleet.script(
        "kimi",
        json!([
            kimi_turn("finished before await timeout"),
            running_step,
            trigger_step,
        ]),
    );
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_BACKGROUND_COMPLETED", "1")
        .env("PROXENOS_TEST_AWAIT_DEADLINE_ON_UPDATE", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let (started_finished, is_error) = raw_call(
        &mut server,
        1,
        "kimi",
        json!({"prompt": "finish first", "wait": false}),
    );
    assert!(!is_error, "{started_finished}");
    let finished = started_finished["handle"].as_str().unwrap().to_owned();
    server.wait_for_stderr(&format!("proxenos test background: completed {finished}"));

    // Advance past completion so the read timestamp is distinct from completion time.
    advance_retention(&mut server, 2, HOUR_MS, HOUR_MS);

    let (started_running, is_error) = raw_call(
        &mut server,
        3,
        "kimi",
        json!({"prompt": "stay running", "wait": false}),
    );
    assert!(!is_error, "{started_running}");
    let running = started_running["handle"].as_str().unwrap().to_owned();
    let held = lock_file(&lock_running);
    assert!(!is_free(&held));

    let handles = [finished.clone(), running.clone()];
    server.start_call(4, "await", json!({"handles": handles, "condition": "all"}));
    server.wait_for_stderr(&format!(
        "proxenos test await: waiting for update {handles:?}"
    ));

    // Starting a third background delegation publishes a state update while `running` stays held,
    // so PROXENOS_TEST_AWAIT_DEADLINE_ON_UPDATE forces the await to time out with `finished` ready.
    server.start_call(
        5,
        "kimi",
        json!({"prompt": "trigger update", "wait": false}),
    );
    let deadline = Instant::now() + WAIT;
    let mut timed_out_frame = None;
    let mut trigger_frame = None;
    while timed_out_frame.is_none() || trigger_frame.is_none() {
        let frame = server
            .next_frame(deadline)
            .expect("await timeout and trigger responses arrived");
        match frame["id"].as_i64() {
            Some(4) => timed_out_frame = Some(frame),
            Some(5) => trigger_frame = Some(frame),
            other => panic!("unexpected frame id {other:?}: {frame}"),
        }
    }
    let trigger_frame = trigger_frame.unwrap();
    assert_ne!(trigger_frame["result"]["isError"], true, "{trigger_frame}");
    let trigger_body: Value = serde_json::from_str(text(&trigger_frame)).unwrap();
    let trigger = trigger_body["handle"].as_str().unwrap().to_owned();

    let timed_out_frame = timed_out_frame.unwrap();
    assert_ne!(
        timed_out_frame["result"]["isError"], true,
        "{timed_out_frame}"
    );
    let timed_out: Value = serde_json::from_str(text(&timed_out_frame)).unwrap();
    assert_eq!(timed_out["condition"], "all", "{timed_out}");
    assert_eq!(timed_out["satisfied"], false, "{timed_out}");
    assert_eq!(timed_out["timed_out"], true, "{timed_out}");
    assert_eq!(timed_out["wait_limit_ms"], 20_000, "{timed_out}");
    assert_eq!(timed_out["results"][0]["handle"], finished, "{timed_out}");
    assert_eq!(timed_out["results"][0]["state"], "finished", "{timed_out}");
    assert_eq!(
        timed_out["results"][0]["result"]["reported"]["content"], "finished before await timeout",
        "{timed_out}"
    );
    assert_eq!(timed_out["results"][1]["handle"], running, "{timed_out}");
    assert_eq!(timed_out["results"][1]["state"], "running", "{timed_out}");

    // The timed-out await counted as a read at HOUR_MS, so the finished result expires at
    // HOUR_MS + READ_TTL_MS rather than staying unread until UNREAD_TTL_MS.
    advance_retention(&mut server, 6, READ_TTL_MS - 1, HOUR_MS + READ_TTL_MS - 1);
    let (still, is_error) = raw_call(&mut server, 7, "cancel", json!({"handle": &finished}));
    assert!(!is_error, "{still}");
    assert_eq!(still["state"], "finished", "{still}");
    advance_retention(&mut server, 8, 1, HOUR_MS + READ_TTL_MS);
    let expired = await_background(&mut server, 9, &[&finished]);
    assert_eq!(expired["results"][0]["state"], "expired", "{expired}");
    assert_eq!(
        expired["results"][0]["tombstone"]["reason"], "age",
        "{expired}"
    );
    assert_eq!(
        expired["results"][0]["tombstone"]["age_rule"], "read",
        "{expired}"
    );
    assert_eq!(
        expired["results"][0]["tombstone"]["finished_at_ms"], TEST_EPOCH_MS,
        "{expired}"
    );

    fs::write(&release_running, []).unwrap();
    fs::write(&release_trigger, []).unwrap();
    server.wait_for_stderr(&format!("proxenos test background: completed {running}"));
    server.wait_for_stderr(&format!("proxenos test background: completed {trigger}"));
    wait_until("running stub released lock", || is_free(&held));
    fleet.assert_steps_remaining("kimi", 0);
    assert!(server.finish().0.success());
}

#[test]
fn a_cancelled_await_all_counts_as_a_read_of_a_finished_sibling() {
    const HOUR_MS: u64 = 60 * 60 * 1000;
    let fleet = Fleet::new(&["kimi"]);
    let lock_running = fleet.root.join("cancel-running.lock");
    let release_running = fleet.root.join("cancel-running.go");
    let mut running_step = kimi_turn("still running");
    running_step["hold_file"] = json!(lock_running);
    running_step["wait_for"] = json!(release_running);
    fleet.script(
        "kimi",
        json!([kimi_turn("finished before cancel"), running_step]),
    );
    let mut command = fleet.command("claude");
    command
        .env("PROXENOS_TEST_BACKGROUND_CLOCK", "1")
        .env("PROXENOS_TEST_BACKGROUND_COMPLETED", "1")
        .env("PROXENOS_TEST_AWAIT_WAITING", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let (started_finished, is_error) = raw_call(
        &mut server,
        1,
        "kimi",
        json!({"prompt": "finish first", "wait": false}),
    );
    assert!(!is_error, "{started_finished}");
    let finished = started_finished["handle"].as_str().unwrap().to_owned();
    server.wait_for_stderr(&format!("proxenos test background: completed {finished}"));

    advance_retention(&mut server, 2, HOUR_MS, HOUR_MS);

    let (started_running, is_error) = raw_call(
        &mut server,
        3,
        "kimi",
        json!({"prompt": "stay running", "wait": false}),
    );
    assert!(!is_error, "{started_running}");
    let running = started_running["handle"].as_str().unwrap().to_owned();
    let held = lock_file(&lock_running);
    assert!(!is_free(&held));

    let handles = [finished.clone(), running.clone()];
    server.start_call(4, "await", json!({"handles": handles, "condition": "all"}));
    server.wait_for_stderr(&format!(
        "proxenos test await: waiting for update {handles:?}"
    ));

    // Cancelling the pending await still runs its final snapshot, marking the finished sibling
    // read even though rmcp drops the answer.
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 4 }
    }));
    server.wait_for_stderr(&format!(
        "proxenos test await: snapshot complete {handles:?}"
    ));

    let mut exact_call = |id: i64, name: &str, args: Value| -> Value {
        server.start_call(id, name, args);
        let frame = server.exact_next_frame();
        assert_eq!(frame["id"], id, "{frame}");
        assert_ne!(frame["result"]["isError"], true, "{frame}");
        serde_json::from_str(text(&frame)).unwrap()
    };

    let echo = exact_call(5, "test_echo", json!({"still_alive": true}));
    assert_eq!(echo, json!({"still_alive": true}));
    assert!(
        !is_free(&held),
        "cancelling await must not cancel a running delegation"
    );

    let elapsed_before = exact_call(
        6,
        "test_background_advance_time",
        json!({"ms": READ_TTL_MS - 1}),
    );
    assert_eq!(
        elapsed_before,
        json!({"elapsed_ms": HOUR_MS + READ_TTL_MS - 1})
    );
    let still = exact_call(7, "cancel", json!({"handle": &finished}));
    assert_eq!(still["state"], "finished", "{still}");
    let elapsed_at = exact_call(8, "test_background_advance_time", json!({"ms": 1}));
    assert_eq!(elapsed_at, json!({"elapsed_ms": HOUR_MS + READ_TTL_MS}));
    let expired = exact_call(9, "await", json!({"handles": [&finished]}));
    assert_eq!(expired["satisfied"], true, "{expired}");
    assert_eq!(expired["timed_out"], false, "{expired}");
    assert_eq!(expired["results"][0]["state"], "expired", "{expired}");
    assert_eq!(
        expired["results"][0]["tombstone"]["reason"], "age",
        "{expired}"
    );
    assert_eq!(
        expired["results"][0]["tombstone"]["age_rule"], "read",
        "{expired}"
    );
    assert_eq!(
        expired["results"][0]["tombstone"]["finished_at_ms"], TEST_EPOCH_MS,
        "{expired}"
    );

    fs::write(&release_running, []).unwrap();
    let done = exact_call(10, "await", json!({"handles": [&running]}));
    assert_eq!(done["satisfied"], true, "{done}");
    assert_eq!(done["timed_out"], false, "{done}");
    assert_eq!(done["results"][0]["state"], "finished", "{done}");
    assert_eq!(
        done["results"][0]["result"]["reported"]["content"], "still running",
        "{done}"
    );
    wait_until("running stub released lock", || is_free(&held));
    fleet.assert_steps_remaining("kimi", 0);
    server.close_input();
    assert_eq!(server.frames_until_end(), Vec::<Value>::new());
    assert!(server.finish().0.success());
}

#[test]
fn under_the_count_limit_results_already_read_are_evicted_before_unread_ones() {
    let fleet = Fleet::new(&["agy"]);
    let steps: Vec<Value> = (0..17).map(|i| turn(&format!("answer-{i}"))).collect();
    fleet.script("agy", Value::Array(steps));
    let mut server = retention_server(&fleet, false);
    let mut handles = Vec::new();
    for i in 0..16 {
        let handle = start_background(&mut server, 100 + i);
        server.wait_for_stderr(&format!("proxenos test background: completed {handle}"));
        handles.push(handle);
    }
    // Read only the newest; the fifteen older ones stay unread.
    let read = await_background(&mut server, 300, &[&handles[15]]);
    assert_eq!(read["results"][0]["state"], "finished", "{read}");

    // The seventeenth result pushes the count over the limit.
    let newest = start_background(&mut server, 301);
    let checked = await_background(&mut server, 302, &[&newest, &handles[15], &handles[0]]);
    assert_eq!(checked["results"][0]["state"], "finished", "{checked}");
    assert_eq!(checked["results"][1]["state"], "expired", "{checked}");
    assert_eq!(
        checked["results"][1]["tombstone"]["reason"], "capacity",
        "{checked}"
    );
    // The oldest result was never read, so it is still there.
    assert_eq!(
        checked["results"][2]["result"]["reported"]["content"], "answer-0",
        "{checked}"
    );
}

#[test]
fn expired_failure_keeps_the_primary_kind_until_the_tombstone_ages_out() {
    let fleet = Fleet::new(&["agy"]);
    let quota = json!({"status": "ERROR", "error": "Quota exhausted"});
    fleet.script("agy", json!([{"stdout": quota.to_string(), "code": 1}]));
    let mut server = retention_server(&fleet, false);

    let handle = start_background(&mut server, 1);
    let failed = await_background(&mut server, 2, &[&handle]);
    let result = &failed["results"][0]["result"];
    assert_eq!(
        result["observed"]["failure"]["kind"], "abnormal_exit",
        "{failed}"
    );
    assert_eq!(result["failure"]["kind"], "quota", "{failed}");

    advance_retention(&mut server, 3, TOMBSTONE_TTL_MS - 1, TOMBSTONE_TTL_MS - 1);
    let expired = await_background(&mut server, 4, &[&handle]);
    assert_eq!(
        expired["results"][0],
        json!({
            "handle": handle, "state": "expired", "tombstone": {
                "provider": "antigravity", "terminal_state": "failed", "failure_kind": "quota",
                "failure_reason": null,
                "finished_at_ms": TEST_EPOCH_MS, "thread_id": null, "reason": "age", "age_rule": "read"
            }
        })
    );
    advance_retention(&mut server, 5, 1, TOMBSTONE_TTL_MS);
    let expired = await_background(&mut server, 6, &[&handle]);
    assert_eq!(
        expired["results"][0],
        json!({"handle": handle, "state": "expired", "tombstone": null})
    );
    let (cancelled, is_error) = raw_call(&mut server, 7, "cancel", json!({"handle": handle}));
    assert!(!is_error, "{cancelled}");
    assert_eq!(
        cancelled,
        json!({
            "schema_version": 1, "handle": handle, "state": "expired", "cancel_requested": false
        })
    );
}

#[test]
fn expired_codex_failures_keep_a_reason_code_and_no_provider_text() {
    let fleet = Fleet::new(&["codex"]);
    let started = json!({"type":"thread.started","thread_id":CODEX_THREAD}).to_string();
    let flagged =
        "This request has been flagged for possible cybersecurity risk. Ref secret-token.";
    let refused = json!({"type":"turn.failed","error":{"message":"This request has been flagged for possible cybersecurity risk."}});
    let failed = json!({"type":"turn.failed","error":{"message":flagged}});
    let error = json!({"type":"error","message":"This request has been flagged for possible cybersecurity risk."});
    fleet.script(
        "codex",
        json!([
            {"stdout":format!("{started}\n{refused}"),"code":1},
            {"stdout":format!("{started}\n{failed}"),"code":1},
            {"stdout":format!("{started}\n{error}"),"code":1},
            {"stdout":started,"stderr":"You've hit your usage limit.","code":1}
        ]),
    );
    let mut server = retention_server(&fleet, false);
    let mut handles = Vec::new();
    for index in 0..4 {
        let (body, is_error) = raw_call(
            &mut server,
            2 * index + 1,
            "codex",
            json!({"prompt": "background work", "wait": false}),
        );
        assert!(!is_error, "{body}");
        let handle = body["handle"].as_str().unwrap().to_owned();
        await_background(&mut server, 2 * index + 2, &[&handle]);
        handles.push(handle);
    }
    advance_retention(&mut server, 10, READ_TTL_MS, READ_TTL_MS);
    let requested: Vec<&str> = handles.iter().map(String::as_str).collect();
    let expired = await_background(&mut server, 11, &requested);
    let tombstones: Vec<_> = expired["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let tombstone = &item["tombstone"];
            (
                tombstone["failure_kind"].as_str().unwrap(),
                tombstone["failure_reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        tombstones,
        [
            ("refusal", "cyber_policy"),
            ("unknown", "turn_failed"),
            ("unknown", "error_without_turn_end"),
            ("quota", "stderr"),
        ],
        "{expired}"
    );
    assert!(!expired.to_string().contains("flagged"), "{expired}");
    assert!(!expired.to_string().contains("secret-token"), "{expired}");
}

#[test]
fn tombstone_count_and_thread_id_bytes_are_bounded_independently() {
    for (count, id_bytes) in [(3, 5), (2, 20)] {
        let fleet = Fleet::new(&["agy"]);
        let steps: Vec<Value> = (0..count)
            .map(|index| {
                let id = index.to_string().repeat(id_bytes);
                let stdout =
                    json!({"status": "SUCCESS", "response": "answer", "conversation_id": id});
                json!({"stdout": stdout.to_string()})
            })
            .collect();
        fleet.script("agy", json!(steps));
        let mut server = retention_server(&fleet, true);
        let mut handles = Vec::new();
        for index in 0..count {
            let handle = start_background(&mut server, 2 * index + 1);
            await_background(&mut server, 2 * index + 2, &[&handle]);
            handles.push(handle);
        }
        advance_retention(&mut server, 10, READ_TTL_MS, READ_TTL_MS);
        let requested: Vec<&str> = handles.iter().map(String::as_str).collect();
        let expired = await_background(&mut server, 11, &requested);
        assert_eq!(
            expired["results"][0],
            json!({
                "handle": handles[0], "state": "expired", "tombstone": null
            })
        );
        for (index, item) in expired["results"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .skip(1)
        {
            assert_eq!(item["state"], "expired", "{expired}");
            assert_eq!(
                item["tombstone"]["thread_id"],
                index.to_string().repeat(id_bytes),
                "{expired}"
            );
        }
    }
}

#[test]
fn handles_recognize_only_issued_sequences_with_this_process_prefix() {
    let fleet = Fleet::new(&["agy"]);
    let release = fleet.root.join("release-original");
    let mut original = turn("original");
    original["wait_for"] = json!(release);
    fleet.script("agy", json!([original, turn("after restart")]));
    let mut server = retention_server(&fleet, false);
    let first = start_background(&mut server, 1);
    let uuid = Uuid::try_parse(&first).unwrap();
    assert_eq!(uuid.get_version_num(), 8);
    assert_eq!(uuid.get_variant(), Variant::RFC4122);
    let mut bytes = *uuid.as_bytes();
    assert_eq!(bytes[12..], 1_u32.to_be_bytes());
    bytes[15] = 0;
    let zero = Uuid::from_bytes(bytes).to_string();
    bytes[15] = 2;
    let future = Uuid::from_bytes(bytes).to_string();
    bytes[15] = 1;
    bytes[0] ^= 1;
    let other_prefix = Uuid::from_bytes(bytes).to_string();
    let alternate_spellings = [
        first.to_ascii_uppercase(),
        uuid.simple().to_string(),
        uuid.braced().to_string(),
        uuid.urn().to_string(),
    ];
    // Uppercasing a UUID with no hex letters produces the original spelling.
    let aliases: Vec<&str> = alternate_spellings
        .iter()
        .map(String::as_str)
        .filter(|&handle| handle != first.as_str())
        .collect();
    let mut unknown = vec![
        "not-a-uuid",
        zero.as_str(),
        future.as_str(),
        other_prefix.as_str(),
    ];
    unknown.extend(aliases.iter().copied());
    let mut handles = vec![first.as_str(), first.as_str()];
    handles.extend(unknown.iter().copied());
    let (result, is_error) = raw_call(
        &mut server,
        2,
        "await",
        json!({"handles": handles, "condition": "any"}),
    );
    assert!(!is_error, "{result}");
    assert_eq!(result["satisfied"], true, "{result}");
    assert_eq!(result["timed_out"], false, "{result}");
    let entries = result["results"].as_array().unwrap();
    assert_eq!(entries.len(), unknown.len() + 1, "{result}");
    assert_eq!(
        entries[0],
        json!({"handle": first, "state": "running", "provider": "antigravity", "cancel_requested": false})
    );
    for (entry, handle) in entries[1..].iter().zip(unknown) {
        assert_eq!(*entry, json!({"handle": handle, "state": "unknown"}));
    }
    for (index, handle) in aliases.into_iter().enumerate() {
        assert_eq!(Uuid::try_parse(handle).unwrap(), uuid);
        let (cancelled, is_error) = raw_call(
            &mut server,
            3 + index as i64,
            "cancel",
            json!({"handle": handle}),
        );
        assert!(!is_error, "{cancelled}");
        assert_eq!(
            cancelled,
            json!({"schema_version": 1, "handle": handle, "state": "unknown", "cancel_requested": false})
        );
    }
    fs::write(release, []).unwrap();
    let completed = await_background(&mut server, 7, &[&first]);
    assert_eq!(completed["results"][0]["state"], "finished", "{completed}");
    assert!(server.finish().0.success());

    let mut restarted = fleet.server("claude");
    let next = start_background(&mut restarted, 1);
    let lookup = await_background(&mut restarted, 2, &[&first, &next]);
    assert_eq!(
        lookup["results"][0],
        json!({"handle": first, "state": "unknown"})
    );
    assert_eq!(
        lookup["results"][1]["result"]["reported"]["content"],
        "after restart"
    );
}

#[test]
fn exhausting_background_handle_sequences_releases_the_admission_slot() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!(vec![turn("answer"); 5]));
    let mut server = retention_server(&fleet, true);
    for index in 0..4 {
        let handle = start_background(&mut server, 2 * index + 1);
        await_background(&mut server, 2 * index + 2, &[&handle]);
    }
    for id in 9..13 {
        let (busy, is_error) = raw_call(
            &mut server,
            id,
            "antigravity",
            json!({"prompt": "exhausted", "wait": false}),
        );
        assert!(is_error, "{busy}");
        assert_observed_failure(&busy, "busy", "has issued all of its background handles");
    }
    let foreground = call(&mut server, "antigravity", json!({"prompt": "foreground"}));
    assert_eq!(foreground["reported"]["content"], "answer", "{foreground}");
}

#[test]
fn virtual_retention_clock_requires_opt_in_and_a_nonnegative_delta() {
    let fleet = Fleet::new(&[]);
    let mut server = fleet.server("claude");
    for (args, message) in [
        (
            json!({"ms": 1}),
            "The virtual background clock is disabled.",
        ),
        (
            json!({"ms": -1}),
            "Expected only a nonnegative millisecond delta in ms.",
        ),
    ] {
        let (error, is_error) = raw_call(&mut server, 1, "test_background_advance_time", args);
        assert!(is_error, "{error}");
        assert_eq!(error["failure"]["kind"], "invalid_request", "{error}");
        assert_eq!(error["failure"]["message"], message, "{error}");
    }
}

#[test]
fn a_background_panic_carrying_sign_in_material_is_withheld() {
    // Synthetic panic text, substituted through the test-tools hook because every real panic
    // message is a fixed Proxenos sentence.
    let fleet = Fleet::new(&["agy"]);
    let mut command = fleet.command("claude");
    command.env("PROXENOS_TEST_BACKGROUND_CLOCK", "1").env(
        "PROXENOS_TEST_PANIC_MESSAGE",
        "Sign in at https://login.example.invalid/device?code=ABCD-1234 to continue.",
    );
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let (started, is_error) = raw_call(&mut server, 1, "test_panic", json!({"background": true}));
    assert!(!is_error, "{started}");
    let handle = started["handle"].as_str().unwrap().to_owned();
    let (awaited, is_error) = raw_call(
        &mut server,
        2,
        "await",
        json!({"handles": [handle], "condition": "all"}),
    );
    assert!(!is_error, "{awaited}");
    let result = &awaited["results"][0]["result"];
    assert_eq!(result["observed"]["redacted"], true, "{awaited}");
    assert_eq!(
        result["observed"]["failure"]["message"], WITHHELD_OBSERVED_FAILURE_MESSAGE,
        "{awaited}"
    );
    assert_eq!(
        result["failure"]["message"], WITHHELD_OBSERVED_FAILURE_MESSAGE,
        "{awaited}"
    );
    assert!(
        !awaited.to_string().contains("login.example.invalid"),
        "{awaited}"
    );
    advance_retention(&mut server, 3, READ_TTL_MS, READ_TTL_MS);
    let expired = await_background(&mut server, 4, &[&handle]);
    assert_eq!(
        expired["results"][0],
        json!({
            "handle": handle, "state": "expired", "tombstone": {
                "provider": "test", "terminal_state": "failed", "failure_kind": "unknown",
                "failure_reason": null,
                "finished_at_ms": TEST_EPOCH_MS, "thread_id": null, "reason": "age", "age_rule": "read"
            }
        })
    );
}

#[test]
fn panicking_background_task_completes_handle_as_failed_and_frees_slot() {
    let fleet = Fleet::new(&["kimi"]);
    let release = fleet.root.join("after-panic.go");
    let locks = [1, 2, 3].map(|i| fleet.root.join(format!("after-panic-{i}.lock")));
    let steps = locks.each_ref().map(|lock| {
        let mut step = kimi_turn("completed after panic");
        step["hold_file"] = json!(lock);
        step["wait_for"] = json!(release);
        step
    });
    fleet.script("kimi", json!(steps));
    let mut server = fleet.server("claude");

    let (started, is_error) = raw_call(&mut server, 1, "test_panic", json!({"background": true}));
    assert!(!is_error, "{started}");
    let handle = started["handle"].as_str().unwrap().to_owned();

    let (awaited, is_error) = raw_call(
        &mut server,
        2,
        "await",
        json!({"handles": [handle], "condition": "all"}),
    );
    assert!(!is_error, "{awaited}");
    assert_eq!(awaited["satisfied"], true);
    assert_eq!(awaited["results"][0]["state"], "failed", "{awaited}");
    let panic_result = &awaited["results"][0]["result"];
    assert_eq!(panic_result["schema_version"], 1, "{awaited}");
    assert_eq!(panic_result["failure"]["kind"], "unknown", "{awaited}");
    assert_eq!(panic_result["failure"]["source"], "observed", "{awaited}");
    assert!(
        panic_result["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("failed unexpectedly"),
        "{awaited}"
    );
    assert!(
        panic_result["failure"].get("reset_at").is_none(),
        "{awaited}"
    );
    assert!(panic_result["reported"].is_object(), "{awaited}");
    assert!(panic_result["not_claimed"].is_array(), "{awaited}");
    assert!(panic_result["observed"]["attempts"].is_array(), "{awaited}");
    // The panic text is Proxenos's own fixed sentence, so the detector finds nothing to withhold.
    assert_eq!(panic_result["observed"]["redacted"], false, "{awaited}");
    assert_eq!(
        panic_result["observed"]["failure"]["kind"], "unknown",
        "{awaited}"
    );
    assert!(
        panic_result["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("failed unexpectedly"),
        "{awaited}"
    );

    // Server remains healthy and all 3 concurrency slots are available.
    assert_eq!(
        text(&server.call(3, "test_echo", json!({"alive": true}))),
        r#"{"alive":true}"#
    );
    let mut handles = Vec::new();
    for (i, lock) in locks.iter().enumerate() {
        let (bg, is_error) = raw_call(
            &mut server,
            10 + i as i64,
            "kimi",
            json!({"prompt": format!("after panic {i}"), "wait": false}),
        );
        assert!(!is_error, "{bg}");
        assert_eq!(bg["state"], "running", "{bg}");
        handles.push(bg["handle"].as_str().unwrap().to_owned());
        assert!(!is_free(&lock_file(lock)), "stub {i} must hold its slot");
    }
    fs::write(release, []).unwrap();
    let (done, _) = raw_call(
        &mut server,
        20,
        "await",
        json!({"handles": handles, "condition": "all"}),
    );
    assert_eq!(done["satisfied"], true);
    assert!(
        done["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "finished"),
        "{done}"
    );
}

const CODEX_FINISHED: &str = include_str!("../fixtures/codex/finished.jsonl");
const CODEX_THREAD: &str = "eeb3a731-d53a-4444-8a6a-4d9d89e76073";

fn seed_codex_session(fleet: &Fleet) -> PathBuf {
    fleet.script("codex", json!([{"stdout": CODEX_FINISHED}]));
    let mut seed = fleet.server("claude");
    let seeded = call(&mut seed, "codex", json!({"prompt": "seed"}));
    assert_eq!(seeded["observed"]["state"], "finished", "{seeded}");
    assert!(seed.finish().0.success());

    #[cfg(all(unix, not(target_os = "macos")))]
    let provider_dir = fleet.root.join(".local/state/proxenos/sessions/codex");
    #[cfg(target_os = "macos")]
    let provider_dir = fleet
        .root
        .join("Library/Application Support/proxenos/sessions/codex");
    #[cfg(windows)]
    let provider_dir = fleet.root.join("proxenos/sessions/codex");

    fs::read_dir(&provider_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap()
        .with_extension("lock")
}

fn acquire_exclusive_lock(path: &Path) -> File {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    lock.lock().unwrap();
    lock
}

#[test]
fn cancelled_or_expired_wait_false_request_does_not_spawn_background_delegation() {
    let fleet = Fleet::new(&["codex"]);
    let lock_path = seed_codex_session(&fleet);

    // Declare `server` before `lock` so unwind releases the OS lock before server cleanup.
    let mut server = fleet.server("claude");
    let lock = acquire_exclusive_lock(&lock_path);
    let before = fleet.records().len();
    let timed = call(
        &mut server,
        "codex-reply",
        json!({
            "thread_id": CODEX_THREAD,
            "prompt": "expired wait false",
            "wait": false,
            "timeout_ms": 500
        }),
    );
    assert_eq!(timed["observed"]["failure"]["kind"], "timeout", "{timed}");
    assert_eq!(timed["failure"]["kind"], "timeout", "{timed}");
    assert_eq!(timed["failure"]["source"], "observed", "{timed}");

    server.start_call(
        50,
        "codex-reply",
        json!({
            "thread_id": CODEX_THREAD,
            "prompt": "cancelled wait false",
            "wait": false
        }),
    );
    std::thread::sleep(Duration::from_millis(100));
    server.close_input();
    let cancelled: Value = serde_json::from_str(text(&server.response(50))).unwrap();
    assert_eq!(cancelled["observed"]["state"], "cancelled", "{cancelled}");
    assert_eq!(
        cancelled["observed"]["failure"]["kind"], "cancellation",
        "{cancelled}"
    );
    assert_eq!(cancelled["failure"]["kind"], "cancellation", "{cancelled}");
    assert_eq!(cancelled["failure"]["source"], "observed", "{cancelled}");
    assert_eq!(
        fleet.records().len(),
        before,
        "cancelled/expired wait:false must not spawn a provider"
    );

    drop(lock);
    assert!(server.finish().0.success());
}

#[test]
fn cancellation_and_deadline_at_background_handoff_prevent_launch() {
    for (mode, timeout_ms) in [("cancel", 60_000), ("deadline", 2_000)] {
        let fleet = Fleet::new(&["agy"]);
        fleet.script("agy", json!([turn("unexpected provider turn")]));
        let mut command = fleet.command("claude");
        command.env("PROXENOS_TEST_BACKGROUND_HANDOFF", mode);
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        server.request(1, "tools/list", json!({}));
        let before = fleet.records().len();

        server.start_call(
            2,
            "antigravity",
            json!({"prompt": "handoff", "wait": false, "timeout_ms": timeout_ms}),
        );
        server.wait_for_stderr("proxenos test background handoff: preflight complete");
        if mode == "cancel" {
            server.send(&json!({
                "jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": 2}
            }));
            // The client connection stays open and rmcp suppresses the cancelled call's reply.
            // The marker comes from the handoff's bounded check after cancellation reaches it.
            server.wait_for_stderr(
                "proxenos test background handoff: Starting the background delegation was cancelled.",
            );
            server.start_call(3, "test_echo", json!({"alive": true}));
            let next = server.exact_next_frame();
            assert_eq!(next["id"], 3, "{next}");
            assert_eq!(text(&next), r#"{"alive":true}"#);
        } else {
            let reply = server.exact_next_frame();
            assert_eq!(reply["id"], 2, "{reply}");
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            let timed: Value = serde_json::from_str(text(&reply)).unwrap();
            assert_observed_failure(
                &timed,
                "timeout",
                "Starting the background delegation exceeded the call's deadline.",
            );
            assert!(timed.get("handle").is_none(), "{timed}");
        }

        server.close_input();
        let rest = server.frames_until_end();
        assert!(rest.is_empty(), "{mode}: {rest:?}");
        assert!(server.finish().0.success());
        assert_eq!(fleet.records().len(), before, "{mode} launched a provider");
    }
}

#[test]
fn waiting_in_preflight_occupies_slots_before_background_handles_are_returned() {
    let fleet = Fleet::new(&["codex"]);
    let lock_path = seed_codex_session(&fleet);
    let steps = [(); 3].map(|()| json!({"stdout": CODEX_FINISHED}));
    fleet.script("codex", json!(steps));
    let mut command = fleet.command("claude");
    command.env("PROXENOS_TEST_SAVE_LOCK_MARKERS", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server.request(1, "tools/list", json!({}));
    let before = fleet.records().len();
    let session_lock = acquire_exclusive_lock(&lock_path);

    for id in 10..13 {
        server.start_call(
            id,
            "codex-reply",
            json!({"thread_id": CODEX_THREAD, "prompt": "blocked reply", "wait": false}),
        );
    }
    // One reply holds the key lock during the blocked session load. Two more are waiting for it.
    server.wait_for_stderr_count("proxenos test session reply: waiting for key lock", 2);
    server.start_call(
        13,
        "codex-reply",
        json!({
            "thread_id": CODEX_THREAD, "prompt": "fourth reply", "wait": false, "timeout_ms": 1_000
        }),
    );
    let first = server.exact_next_frame();
    assert_eq!(first["id"], 13, "{first}");
    let busy: Value = serde_json::from_str(text(&first)).unwrap();
    assert_observed_failure(&busy, "busy", "At most 3 delegations may run at once.");
    assert_eq!(
        fleet.records().len(),
        before,
        "preflight launched a provider"
    );

    drop(session_lock);
    let mut reply_ids = Vec::new();
    let mut handles = Vec::new();
    for _ in 0..3 {
        let reply = server.exact_next_frame();
        reply_ids.push(reply["id"].as_i64().unwrap());
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        let started: Value = serde_json::from_str(text(&reply)).unwrap();
        assert_eq!(started["state"], "running", "{started}");
        handles.push(started["handle"].as_str().unwrap().to_owned());
    }
    reply_ids.sort_unstable();
    assert_eq!(reply_ids, [10, 11, 12]);
    let (done, is_error) = raw_call(&mut server, 14, "await", json!({"handles": handles}));
    assert!(!is_error, "{done}");
    assert_eq!(done["satisfied"], true, "{done}");
    assert!(
        done["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "finished"),
        "{done}"
    );
    assert!(server.finish().0.success());
    // Each admitted reply probes on its own. Those probes are not turns.
    let turns = fleet
        .records()
        .iter()
        .skip(before)
        .filter(|record| {
            record["args"]
                .as_array()
                .is_none_or(|args| args.iter().all(|arg| arg.as_str() != Some("--version")))
        })
        .count();
    assert_eq!(turns, 3, "{:?}", fleet.records());
}

#[test]
fn fourth_reply_is_refused_as_busy_before_blocked_session_load() {
    let fleet = Fleet::new(&["codex", "agy", "kimi", "grok"]);
    let lock_path = seed_codex_session(&fleet);

    let locks = [0, 1, 2].map(|i| fleet.root.join(format!("busy-slot-{i}.lock")));
    let releases = [0, 1, 2].map(|i| fleet.root.join(format!("busy-slot-{i}.go")));
    fleet.script(
        "agy",
        json!([{
            "stdout": json!({
                "status": "SUCCESS",
                "conversation_id": "busy-agy",
                "response": "agy-done"
            }).to_string(),
            "hold_file": locks[0],
            "wait_for": releases[0],
        }]),
    );
    fleet.script(
        "kimi",
        json!([{
            "stdout": format!(
                "{}\n{}\n",
                json!({"role": "assistant", "content": "kimi-done"}),
                json!({"role": "meta", "type": "session.resume_hint", "session_id": "busy-kimi"})
            ),
            "hold_file": locks[1],
            "wait_for": releases[1],
        }]),
    );
    fleet.script(
        "grok",
        json!([{
            "stdout": json!({
                "stopReason": "end_turn",
                "num_turns": 1,
                "sessionId": "{{arg}}",
                "text": "grok-done"
            }).to_string(),
            "stdout_arg": "--session-id",
            "hold_file": locks[2],
            "wait_for": releases[2],
        }]),
    );

    // Fresh tested server has an empty StartStore; declare `server` before `session_lock` so
    // an assert panic drops the external OS lock before `Server::drop` waits on cleanup.
    let mut server = fleet.server("claude");
    server.request(1, "tools/list", json!({}));
    let session_lock = acquire_exclusive_lock(&lock_path);

    let mut handles = Vec::new();
    for (i, (provider, lock)) in ["antigravity", "kimi", "grok"]
        .into_iter()
        .zip(&locks)
        .enumerate()
    {
        let (started, is_error) = raw_call(
            &mut server,
            10 + i as i64,
            provider,
            json!({"prompt": format!("occupy slot {i}"), "wait": false}),
        );
        assert!(!is_error, "{provider}: {started}");
        assert_eq!(started["state"], "running", "{started}");
        handles.push(started["handle"].as_str().unwrap().to_owned());
        assert!(!is_free(&lock_file(lock)), "{provider} stub must hold slot");
    }

    let before = fleet.records().len();
    for wait in [false, true] {
        let busy = call(
            &mut server,
            "codex-reply",
            json!({
                "thread_id": CODEX_THREAD,
                "prompt": "fourth reply while locked",
                "wait": wait,
                "timeout_ms": 500
            }),
        );
        assert_eq!(busy["observed"]["state"], "failed", "wait={wait}: {busy}");
        assert_eq!(
            busy["observed"]["failure"]["kind"], "busy",
            "wait={wait}: {busy}"
        );
    }
    assert_eq!(
        fleet.records().len(),
        before,
        "busy fourth reply must not launch any provider child"
    );

    fs::write(&releases[0], []).unwrap();
    let (first_done, is_error) = raw_call(
        &mut server,
        20,
        "await",
        json!({"handles": [&handles[0]], "condition": "all"}),
    );
    assert!(!is_error, "{first_done}");
    assert_eq!(
        first_done["results"][0]["state"], "finished",
        "{first_done}"
    );

    drop(session_lock);
    fleet.script("codex", json!([{"stdout": CODEX_FINISHED}]));
    let resumed = call(
        &mut server,
        "codex-reply",
        json!({"thread_id": CODEX_THREAD, "prompt": "resume after slot frees"}),
    );
    assert_eq!(resumed["observed"]["state"], "finished", "{resumed}");
    assert_eq!(resumed["reported"]["content"], "The two paragraphs agree.");

    fs::write(&releases[1], []).unwrap();
    fs::write(&releases[2], []).unwrap();
    let (rest_done, is_error) = raw_call(
        &mut server,
        21,
        "await",
        json!({"handles": [&handles[1], &handles[2]], "condition": "all"}),
    );
    assert!(!is_error, "{rest_done}");
    assert!(
        rest_done["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "finished"),
        "{rest_done}"
    );
    assert!(server.finish().0.success());
}

#[test]
fn preflight_failure_after_admission_releases_capacity() {
    let fleet = Fleet::new(&["codex", "kimi"]);
    let lock_path = seed_codex_session(&fleet);

    let locks = [0, 1, 2].map(|i| fleet.root.join(format!("cap-{i}.lock")));
    let releases = [0, 1, 2].map(|i| fleet.root.join(format!("cap-{i}.go")));
    let steps = [0, 1, 2].map(|i| {
        let mut step = kimi_turn(&format!("cap-{i}"));
        step["hold_file"] = json!(locks[i]);
        step["wait_for"] = json!(releases[i]);
        step
    });
    fleet.script("kimi", json!(steps));

    let mut server = fleet.server("claude");
    server.request(1, "tools/list", json!({}));
    let session_lock = acquire_exclusive_lock(&lock_path);

    let mut handles = Vec::new();
    for (i, lock) in locks.iter().take(2).enumerate() {
        let (started, is_error) = raw_call(
            &mut server,
            10 + i as i64,
            "kimi",
            json!({"prompt": format!("hold {i}"), "wait": false}),
        );
        assert!(!is_error, "{started}");
        handles.push(started["handle"].as_str().unwrap().to_owned());
        assert!(!is_free(&lock_file(lock)), "stub {i} must hold slot");
    }

    let before = fleet.records().len();
    let bad_turn = call(
        &mut server,
        "codex",
        json!({"prompt": "bad effort", "effort": "bogus"}),
    );
    assert_eq!(bad_turn["observed"]["failure"]["kind"], "invalid_request");

    let bad_preflight = call(&mut server, "codex", json!({"prompt": "-", "wait": false}));
    assert_eq!(
        bad_preflight["observed"]["failure"]["kind"],
        "invalid_request"
    );

    let timed_load = call(
        &mut server,
        "codex-reply",
        json!({
            "thread_id": CODEX_THREAD,
            "prompt": "blocked load",
            "wait": false,
            "timeout_ms": 500
        }),
    );
    assert_eq!(timed_load["observed"]["failure"]["kind"], "timeout");
    drop(session_lock);
    assert_eq!(
        fleet.records().len(),
        before,
        "preflight failures must not launch any provider child"
    );

    let (third, is_error) = raw_call(
        &mut server,
        12,
        "kimi",
        json!({"prompt": "third slot", "wait": false}),
    );
    assert!(!is_error, "{third}");
    assert_eq!(third["state"], "running", "{third}");
    handles.push(third["handle"].as_str().unwrap().to_owned());
    assert!(!is_free(&lock_file(&locks[2])), "stub 2 must hold slot");

    let busy = call(
        &mut server,
        "kimi",
        json!({"prompt": "fourth must be busy", "wait": false}),
    );
    assert_eq!(busy["observed"]["failure"]["kind"], "busy");

    for release in &releases {
        fs::write(release, []).unwrap();
    }
    let (done, is_error) = raw_call(
        &mut server,
        20,
        "await",
        json!({"handles": handles, "condition": "all"}),
    );
    assert!(!is_error, "{done}");
    assert!(
        done["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "finished"),
        "{done}"
    );
    assert!(server.finish().0.success());
}

#[test]
fn antigravity_wait_bound_applies_to_a_reply_blocked_in_preflight() {
    let fleet = Fleet::new(&["codex"]);
    let lock_path = seed_codex_session(&fleet);
    let mut command = fleet.command("antigravity");
    command.env("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS", "500");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let lock = acquire_exclusive_lock(&lock_path);
    let before = fleet.records().len();
    let (result, is_error) = raw_call(
        &mut server,
        1,
        "codex-reply",
        json!({"thread_id": CODEX_THREAD, "prompt": "blocked reply", "timeout_ms": 3_000}),
    );
    assert!(is_error, "{result}");
    assert_observed_failure(&result, "timeout", "foreground wait limit");
    assert_eq!(result["observed"]["attempts"], json!([]), "{result}");
    assert!(result.get("handle").is_none(), "{result}");
    assert_eq!(fleet.records().len(), before);
    drop(lock);
    assert!(server.finish().0.success());
}

#[test]
fn completing_an_antigravity_foreground_call_preserves_retained_background_results() {
    let fleet = Fleet::new(&["kimi"]);
    fleet.script("kimi", json!(vec![kimi_turn("answer"); 17]));
    let mut server = fleet.server("antigravity");
    let mut first_handle = String::new();
    for id in 0..16 {
        let (body, is_error) = raw_call(
            &mut server,
            2 * id + 1,
            "kimi",
            json!({"prompt": "retain", "wait": false}),
        );
        assert!(!is_error, "{body}");
        let handle = body["handle"].as_str().unwrap();
        let done = await_background(&mut server, 2 * id + 2, &[handle]);
        assert_eq!(done["results"][0]["state"], "finished", "{done}");
        if id == 0 {
            first_handle = handle.to_owned();
        }
    }

    let (foreground, is_error) = raw_call(
        &mut server,
        33,
        "kimi",
        json!({"prompt": "return directly"}),
    );
    assert!(!is_error, "{foreground}");
    assert_eq!(foreground["reported"]["content"], "answer", "{foreground}");
    assert!(foreground.get("handle").is_none(), "{foreground}");
    let oldest = await_background(&mut server, 34, &[&first_handle]);
    assert_eq!(oldest["results"][0]["state"], "finished", "{oldest}");
    assert_eq!(
        oldest["results"][0]["result"]["reported"]["content"], "answer",
        "{oldest}"
    );
    assert!(server.finish().0.success());
}

#[test]
fn rejected_antigravity_handoff_stops_the_child_and_releases_capacity() {
    let fleet = Fleet::new(&["kimi"]);
    let lock_path = fleet.root.join("rejected-handoff.lock");
    let mut slow = kimi_turn("the handoff should fail");
    slow["hold_file"] = json!(lock_path);
    slow["sleep_ms"] = json!(60_000);
    let mut steps = vec![kimi_turn("retained"); 4];
    steps.extend([slow, kimi_turn("still serving")]);
    fleet.script("kimi", json!(steps));
    // The slow turn outlasts any bound, so it always reaches the handoff. The foreground call
    // at the end must finish inside the bound, which leaves it headroom on a loaded host: a
    // one-second bound was passed by 1 ms once.
    let mut command = fleet.command("antigravity");
    command
        .env("PROXENOS_TEST_BACKGROUND_SMALL_LIMITS", "1")
        .env("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS", "5000");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    for id in 0..4 {
        let (body, is_error) = raw_call(
            &mut server,
            2 * id + 1,
            "kimi",
            json!({"prompt": "issue a handle", "wait": false}),
        );
        assert!(!is_error, "{body}");
        await_background(&mut server, 2 * id + 2, &[body["handle"].as_str().unwrap()]);
    }
    server.start_call(9, "kimi", json!({"prompt": "try a fifth handoff"}));
    let lock = lock_file(&lock_path);
    let response = server.response(9);
    let rejected: Value = serde_json::from_str(text(&response)).unwrap();
    assert_eq!(response["result"]["isError"], true, "{rejected}");
    assert_observed_failure(
        &rejected,
        "busy",
        "has issued all of its background handles",
    );
    assert_eq!(
        rejected["observed"]["attempts"].as_array().unwrap().len(),
        1
    );
    assert!(rejected.get("handle").is_none(), "{rejected}");
    assert!(is_free(&lock), "the child must be reaped before replying");

    let (foreground, is_error) =
        raw_call(&mut server, 10, "kimi", json!({"prompt": "direct result"}));
    assert!(!is_error, "{foreground}");
    assert_eq!(foreground["reported"]["content"], "still serving");
    assert!(server.finish().0.success());
}

fn await_antigravity_terminal(
    server: &mut Server,
    next_id: &mut i64,
    handle: &str,
    wait_limit_ms: u64,
) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < deadline,
            "delegation {handle} did not finish"
        );
        let id = *next_id;
        *next_id += 1;
        server.start_call(id, "await", json!({"handles": [handle]}));
        let response = loop {
            let frame = server
                .next_frame(deadline)
                .unwrap_or_else(|| panic!("no await response for delegation {handle}"));
            if frame["id"] == id {
                break frame;
            }
        };
        let body: Value = serde_json::from_str(text(&response)).unwrap();
        assert_ne!(response["result"]["isError"], true, "{body}");
        assert_eq!(body["wait_limit_ms"], wait_limit_ms, "{body}");
        if body["satisfied"] == true {
            assert_eq!(body["timed_out"], false, "{body}");
            return body;
        }
        assert_eq!(body["satisfied"], false, "{body}");
        assert_eq!(body["timed_out"], true, "{body}");
        assert_eq!(body["results"][0]["state"], "running", "{body}");
    }
}

#[test]
fn antigravity_wait_bound_hands_off_a_pending_delegation() {
    // The stubs stay running until released or stopped, so this bound can
    // leave room for provider discovery, launch and cleanup on a busy host.
    const WAIT_LIMIT_MS: u64 = 1_000;
    let fleet = Fleet::new(&["kimi"]);

    let start_lock_path = fleet.root.join("agy-start.lock");
    let start_release = fleet.root.join("agy-start.go");
    let mut slow_start = kimi_turn("slow start answer");
    slow_start["hold_file"] = json!(start_lock_path);
    slow_start["wait_for"] = json!(start_release);

    let reply_lock_path = fleet.root.join("agy-reply.lock");
    let mut slow_reply = kimi_turn("slow reply should cancel");
    slow_reply["hold_file"] = json!(reply_lock_path);
    slow_reply["sleep_ms"] = json!(60_000);

    let shutdown_lock_path = fleet.root.join("agy-shutdown.lock");
    let mut shutdown_step = kimi_turn("the connection will close");
    shutdown_step["hold_file"] = json!(shutdown_lock_path);
    shutdown_step["sleep_ms"] = json!(60_000);
    fleet.script("kimi", json!([slow_start, slow_reply, shutdown_step]));

    let mut command = fleet.command("antigravity");
    command.env(
        "PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS",
        WAIT_LIMIT_MS.to_string(),
    );
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    // A held wait: true start exceeds the bound and hands off a running handle.
    let (handoff, handoff_err) = raw_call(&mut server, 2, "kimi", json!({"prompt": "slow start"}));
    assert!(!handoff_err, "{handoff}");
    assert_eq!(handoff["schema_version"], 1, "{handoff}");
    assert_eq!(handoff["state"], "running", "{handoff}");
    assert_eq!(handoff["provider"], "kimi", "{handoff}");
    assert_eq!(handoff["wait_limit_ms"], WAIT_LIMIT_MS, "{handoff}");
    assert_eq!(handoff["result_retention_ms"], UNREAD_TTL_MS, "{handoff}");
    assert_eq!(
        handoff["read_result_retention_ms"], READ_TTL_MS,
        "{handoff}"
    );
    let reason = handoff["reason"].as_str().unwrap();
    assert!(
        reason.contains("3-minute") && reason.contains("await"),
        "{handoff}"
    );
    let handle = handoff["handle"].as_str().unwrap().to_owned();
    assert_eq!(Uuid::try_parse(&handle).unwrap().get_version_num(), 8);

    let start_lock = lock_file(&start_lock_path);
    assert!(!is_free(&start_lock), "handed-off start must keep running");

    // await respects the clamped wait limit while the delegation is still running.
    let (waiting, waiting_err) = raw_call(
        &mut server,
        3,
        "await",
        json!({"handles": [&handle], "condition": "all"}),
    );
    assert!(!waiting_err, "{waiting}");
    assert_eq!(waiting["satisfied"], false, "{waiting}");
    assert_eq!(waiting["timed_out"], true, "{waiting}");
    assert_eq!(waiting["wait_limit_ms"], WAIT_LIMIT_MS, "{waiting}");
    assert_eq!(waiting["results"][0]["state"], "running", "{waiting}");

    fs::write(&start_release, []).unwrap();
    let mut next_await_id = 20;
    let done = await_antigravity_terminal(&mut server, &mut next_await_id, &handle, WAIT_LIMIT_MS);
    assert_eq!(done["results"][0]["state"], "finished", "{done}");
    assert_eq!(
        done["results"][0]["result"]["reported"]["content"], "slow start answer",
        "{done}"
    );
    assert_eq!(
        done["results"][0]["result"]["reported"]["thread_id"], "session",
        "{done}"
    );
    wait_until("finished start releases lock", || is_free(&start_lock));

    // Slow wait: true -reply also hands off at the bound and can be stopped with cancel.
    let (reply_handoff, reply_err) = raw_call(
        &mut server,
        5,
        "kimi-reply",
        json!({"thread_id": "session", "prompt": "slow reply"}),
    );
    assert!(!reply_err, "{reply_handoff}");
    assert_eq!(reply_handoff["state"], "running", "{reply_handoff}");
    assert_eq!(
        reply_handoff["wait_limit_ms"], WAIT_LIMIT_MS,
        "{reply_handoff}"
    );
    assert_eq!(
        reply_handoff["result_retention_ms"], UNREAD_TTL_MS,
        "{reply_handoff}"
    );
    let reply_handle = reply_handoff["handle"].as_str().unwrap().to_owned();
    let reply_lock = lock_file(&reply_lock_path);
    assert!(!is_free(&reply_lock));

    let (cancelled, cancel_err) =
        raw_call(&mut server, 6, "cancel", json!({"handle": &reply_handle}));
    assert!(!cancel_err, "{cancelled}");
    assert_eq!(cancelled["cancel_requested"], true, "{cancelled}");
    let after_cancel = await_antigravity_terminal(
        &mut server,
        &mut next_await_id,
        &reply_handle,
        WAIT_LIMIT_MS,
    );
    assert_eq!(
        after_cancel["results"][0]["state"], "cancelled",
        "{after_cancel}"
    );
    wait_until("cancelled reply releases lock", || is_free(&reply_lock));

    // Closing the connection stops a handed-off call without an explicit cancel.
    let (closing, is_error) = raw_call(&mut server, 8, "kimi", json!({"prompt": "drain on EOF"}));
    assert!(!is_error, "{closing}");
    assert_eq!(closing["state"], "running", "{closing}");
    assert!(closing["handle"].is_string(), "{closing}");
    let shutdown_lock = lock_file(&shutdown_lock_path);
    assert!(!is_free(&shutdown_lock));
    assert!(server.finish().0.success());
    assert!(
        is_free(&shutdown_lock),
        "server shutdown must stop the child"
    );

    // MCP notifications/cancelled before the wait bound stops the child and drains promptly.
    let cancel_fleet = Fleet::new(&["kimi"]);
    let cancel_lock_path = cancel_fleet.root.join("agy-cancel.lock");
    let mut cancel_step = kimi_turn("cancelled before bound");
    cancel_step["hold_file"] = json!(cancel_lock_path);
    cancel_step["sleep_ms"] = json!(60_000);
    cancel_fleet.script("kimi", json!([cancel_step]));

    let mut cancel_cmd = cancel_fleet.command("antigravity");
    cancel_cmd.env("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS", "10000");
    let mut cancel_server = Server::start_command(cancel_cmd);
    cancel_server.initialize("2025-11-25");

    let started = Instant::now();
    cancel_server.start_call(10, "kimi", json!({"prompt": "cancel before bound"}));
    let cancel_lock = lock_file(&cancel_lock_path);
    assert!(!is_free(&cancel_lock));
    cancel_server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 10 }
    }));
    wait_until("MCP-cancelled wait: true child releases lock", || {
        is_free(&cancel_lock)
    });
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation must not wait for the 10s Antigravity bound"
    );
    assert_eq!(
        text(&cancel_server.call(11, "test_echo", json!({"still_alive": true}))),
        r#"{"still_alive":true}"#
    );
    assert!(cancel_server.finish().0.success());
}

#[test]
fn antigravity_wait_bound_uses_default_170s_and_ignores_other_clients() {
    // 1. Non-Antigravity clients ignore the Antigravity wait-limit override and wait to finish.
    let claude_fleet = Fleet::new(&["kimi"]);
    let mut claude_step = kimi_turn("claude waited");
    claude_step["sleep_ms"] = json!(350);
    claude_fleet.script("kimi", json!([claude_step, kimi_turn("claude bg")]));

    let mut claude_cmd = claude_fleet.command("claude");
    claude_cmd.env("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS", "100");
    let mut claude_server = Server::start_command(claude_cmd);
    claude_server.initialize("2025-11-25");

    let (waited, waited_err) = raw_call(&mut claude_server, 1, "kimi", json!({"prompt": "wait"}));
    assert!(!waited_err, "{waited}");
    assert_eq!(waited["observed"]["state"], "finished", "{waited}");
    assert_eq!(waited["reported"]["content"], "claude waited", "{waited}");
    assert!(waited.get("handle").is_none(), "{waited}");

    let (bg, bg_err) = raw_call(
        &mut claude_server,
        2,
        "kimi",
        json!({"prompt": "bg", "wait": false}),
    );
    assert!(!bg_err, "{bg}");
    let bg_handle = bg["handle"].as_str().unwrap().to_owned();
    let (bg_done, bg_done_err) = raw_call(
        &mut claude_server,
        3,
        "await",
        json!({"handles": [&bg_handle]}),
    );
    assert!(!bg_done_err, "{bg_done}");
    assert_eq!(bg_done["wait_limit_ms"], 20_000, "{bg_done}");
    assert!(claude_server.finish().0.success());

    // 2. --client antigravity without test override uses the default 170s bound and keeps await at 20s.
    let agy_fleet = Fleet::new(&["kimi"]);
    agy_fleet.script(
        "kimi",
        json!([kimi_turn("default bound"), kimi_turn("default bg")]),
    );

    let mut agy_cmd = agy_fleet.command("antigravity");
    agy_cmd.env_remove("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS");
    let mut agy_server = Server::start_command(agy_cmd);
    agy_server.initialize("2025-11-25");

    let (fast, fast_err) = raw_call(&mut agy_server, 1, "kimi", json!({"prompt": "fast"}));
    assert!(!fast_err, "{fast}");
    assert_eq!(fast["observed"]["state"], "finished", "{fast}");
    assert_eq!(fast["reported"]["content"], "default bound", "{fast}");
    assert!(fast.get("handle").is_none(), "{fast}");

    let (agy_bg, agy_bg_err) = raw_call(
        &mut agy_server,
        2,
        "kimi",
        json!({"prompt": "bg", "wait": false}),
    );
    assert!(!agy_bg_err, "{agy_bg}");
    let agy_handle = agy_bg["handle"].as_str().unwrap().to_owned();
    let (agy_done, agy_done_err) = raw_call(
        &mut agy_server,
        3,
        "await",
        json!({"handles": [&agy_handle]}),
    );
    assert!(!agy_done_err, "{agy_done}");
    assert_eq!(agy_done["wait_limit_ms"], 20_000, "{agy_done}");
    assert!(agy_server.finish().0.success());
}
