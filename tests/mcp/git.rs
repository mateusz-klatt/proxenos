//! Git observations through MCP, using a private repository and two installed provider stubs.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};

use serde_json::{Value, json};

use crate::common::{EXIT_WAIT, Server, WAIT, spawning, text};
use crate::provider_support::{Fleet, assert_observed_failure, call, turn};

struct Repository {
    fleet: Fleet,
    repo: PathBuf,
    git: PathBuf,
}

impl Repository {
    fn new() -> Self {
        Self::in_dir("checkout")
    }
    fn in_dir(name: &str) -> Self {
        let fleet = Fleet::new(&["codex", "agy"]);
        let git = env::split_paths(&env::var_os("PATH").unwrap())
            .filter(|p| p.is_absolute())
            .map(|p| p.join(format!("git{}", env::consts::EXE_SUFFIX)))
            .find(|p| p.is_file())
            .expect("Git is required for its repository fixture");
        let repo = fleet.root.join(name);
        fs::create_dir(&repo).unwrap();
        let result = Self { fleet, repo, git };
        result.git(&["init", "-q", "--template="]);
        result
    }
    fn git(&self, args: &[&str]) -> String {
        let _spawning = spawning();
        let mut git = Command::new(&self.git);
        // A test run from a Git hook can inherit the caller's index and worktree.
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                git.env_remove(key);
            }
        }
        let out = git
            .current_dir(&self.repo)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.fleet.root.join("empty-config"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn commit_file(&self, name: &str, content: &str) -> String {
        fs::write(self.repo.join(name), content).unwrap();
        self.git(&["add", name]);
        self.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Initial",
        ]);
        self.git(&["rev-parse", "HEAD"])
    }
    fn server(&self, temp_dir: &Path) -> Server {
        let mut command = self.fleet.command("codex");
        // Only the provider stand-ins precede git; codex is hidden from its own client.
        let path = env::join_paths([
            self.fleet.root.join("bin"),
            self.git.parent().unwrap().to_owned(),
        ])
        .unwrap();
        command.env("PATH", path);
        for key in ["TMPDIR", "TMP", "TEMP"] {
            command.env(key, temp_dir);
        }
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        server
    }
}

#[test]
fn git_records_commit_and_paths_before_and_after_a_provider_timeout() {
    let repo = Repository::new();
    let oid = repo.commit_file("tracked file", "first");
    let subdir = repo.repo.join("nested");
    fs::create_dir(&subdir).unwrap();
    fs::write(subdir.join("new file"), "temporary").unwrap();
    fs::write(repo.repo.join("tracked file"), "modified content").unwrap();

    // An invalid mandatory filter in the real Git config would make status fail when Git
    // examines the modified file. The snapshot reads no commands from that config.
    fs::write(
        repo.repo.join(".gitattributes"),
        "tracked* filter=private\n",
    )
    .unwrap();
    repo.git(&["config", "filter.private.required", "true"]);
    let ready = repo.fleet.root.join("agy.ready");
    repo.fleet
        .script("agy", json!([{"ready": ready, "sleep_ms": 30000}]));
    let mut server = repo.server(&repo.fleet.root);
    server.request(1, "tools/list", json!({}));
    server.start_call(
        7,
        "antigravity",
        json!({"cwd":subdir,"prompt":"check","timeout_ms":3000}),
    );
    // The stub signals readiness after the before snapshot. Another writer can edit the
    // checkout while the supervised turn is running.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "stub never reached ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(subdir.join("during turn"), "new").unwrap();
    let result: serde_json::Value = serde_json::from_str(text(&server.response(7))).unwrap();
    assert_observed_failure(&result, "timeout", "exceeded the call's deadline");
    repo.fleet.assert_steps_remaining("agy", 0);
    for when in ["before", "after"] {
        let snap = &result["observed"]["git"][when];
        assert_eq!(snap["commit"], oid.trim(), "{result}");
        assert_eq!(snap["changed"], json!(["tracked file"]));
        let paths = if when == "before" {
            json!([".gitattributes", "nested/new file"])
        } else {
            json!([".gitattributes", "nested/during turn", "nested/new file"])
        };
        assert_eq!(snap["untracked"], paths);
    }
}

#[test]
fn git_handles_an_unborn_repo_and_omits_an_unavailable_worktree() {
    let repo = Repository::new();
    fs::write(repo.repo.join("staged"), "text").unwrap();
    repo.git(&["add", "staged"]);
    struct Outside(PathBuf);
    impl Drop for Outside {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let external =
        Outside(env::temp_dir().join(format!("proxenos-outside-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&external.0).unwrap();
    repo.fleet
        .script("agy", json!([turn("first"), turn("second")]));
    // Keep private scratch inside this checkout. None of its names belong in the result.
    let temp = repo.repo.join("private scratch");
    fs::create_dir(&temp).unwrap();
    let mut server = repo.server(&temp);
    let start = call(
        &mut server,
        "antigravity",
        json!({"cwd":repo.repo,"prompt":"check"}),
    );
    assert_eq!(start["observed"]["state"], "finished", "{start}");
    assert_eq!(
        start["observed"]["git"]["before"],
        json!({"commit":null,"changed":["staged"],"untracked":[]})
    );
    repo.fleet.assert_steps_remaining("agy", 1);
    let outside = call(
        &mut server,
        "antigravity",
        json!({"cwd":&external.0,"prompt":"check"}),
    );
    assert_eq!(outside["observed"]["state"], "finished", "{outside}");
    assert!(outside["observed"]["git"].is_null());
    repo.fleet.assert_steps_remaining("agy", 0);
    let turns = repo
        .fleet
        .records()
        .into_iter()
        .filter(|record| record["cli"] == "agy" && record["args"] != json!(["--version"]))
        .count();
    assert_eq!(turns, 2);
}

#[test]
fn unavailable_scratch_space_omits_git_observations_and_prevents_dispatch() {
    let repo = Repository::new();
    let mut server = repo.server(&repo.fleet.root.join("missing"));
    let result = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check"}),
    );
    assert_observed_failure(&result, "launch", "");
    // A launch failure from the version probe would not exercise the missing scratch space.
    assert!(
        !result["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Version check"),
        "{result}"
    );
    assert!(result["observed"]["git"].is_null());
    assert_eq!(repo.fleet.records().len(), 1);
    assert_eq!(repo.fleet.records()[0]["args"], json!(["--version"]));
}

#[test]
fn git_omits_an_unsupported_object_format_without_affecting_the_call() {
    let fleet = Fleet::new(&["git", "agy"]);
    let metadata = "worktree\nobjects\nindex\nexclude\nunsupported-hash\n";
    fleet.script("git", json!([{"stdout":metadata},{"stdout":metadata}]));
    fleet.script("agy", json!([turn("done")]));
    let mut server = fleet.server("codex");
    let result = call(&mut server, "antigravity", json!({"prompt":"check"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["observed"]["git"].is_null());
    fleet.assert_steps_remaining("git", 0);
    fleet.assert_steps_remaining("agy", 0);
    let git_runs = fleet
        .records()
        .into_iter()
        .filter(|record| record["cli"] == "git")
        .count();
    assert_eq!(git_runs, 2);
}

#[test]
fn git_omits_unexpected_core_ignore_case_output_without_affecting_the_call() {
    let fleet = Fleet::new(&["git", "agy"]);
    let root = fleet.root.display();
    let missing_exclude = fleet.root.join("missing-exclude");
    let metadata =
        json!({"stdout": format!("{root}\nobjects\nindex\n{}\nsha1\n", missing_exclude.display())});
    let injected = json!({"stdout": "true\n[filter \"evil\"]\nclean = true\n"});
    fleet.script("git", json!([metadata, injected, metadata, injected]));
    fleet.script("agy", json!([turn("done")]));
    let mut server = fleet.server("codex");
    let result = call(&mut server, "antigravity", json!({"prompt": "check"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["observed"]["git"].is_null(), "{result}");
    fleet.assert_steps_remaining("git", 0);
    fleet.assert_steps_remaining("agy", 0);
}

const GATE_WAIT: &str = "git lookup waiting on test gate";
const VIEW_GATE_WAIT: &str = "git view setup waiting on test gate";

struct GateLock(Option<fs::File>);

impl GateLock {
    fn release(&mut self) {
        if let Some(file) = self.0.take() {
            file.unlock().unwrap();
        }
    }
}

impl Drop for GateLock {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            let _ = file.unlock();
        }
    }
}

// Declare `gate` before `server` and `fleet`: struct fields drop in declaration order, so a
// panic releases the external gate before `Server::drop` waits on the child to exit.
struct GatedServer {
    gate: GateLock,
    server: Server,
    fleet: Fleet,
}

impl GatedServer {
    fn new(clis: &[&str]) -> Self {
        Self::with_gate(clis, "PROXENOS_TEST_GIT_LOOKUP_LOCK", None)
    }

    fn with_gate(clis: &[&str], env_var: &str, temp_dir: Option<&str>) -> Self {
        let fleet = Fleet::new(clis);
        let gate_path = fleet.root.join("git-test.lock");
        let gate_file = fs::File::create(&gate_path).unwrap();
        gate_file.lock().unwrap();
        let mut cmd = fleet.command("codex");
        cmd.env(env_var, &gate_path);
        if let Some(name) = temp_dir {
            let dir = fleet.root.join(name);
            fs::create_dir(&dir).unwrap();
            for key in ["TMPDIR", "TMP", "TEMP"] {
                cmd.env(key, &dir);
            }
        }
        let server = Server::start_command(cmd);
        let mut gated = Self {
            gate: GateLock(Some(gate_file)),
            server,
            fleet,
        };
        gated.server.initialize("2025-11-25");
        gated.server.request(1, "tools/list", json!({}));
        gated
    }
}

fn assert_only_version_probe(fleet: &Fleet) {
    let records = fleet.records();
    assert_eq!(records.len(), 1, "unexpected child launch: {records:?}");
    assert_eq!(records[0]["args"], json!(["--version"]));
}

fn assert_no_dispatch_or_git(result: &Value) {
    assert!(result["observed"]["git"].is_null(), "{result}");
    assert!(result["observed"]["passed"].is_null(), "{result}");
}

#[test]
fn stalled_git_lookup_can_be_cancelled_or_timed_out_and_is_reused_after_release() {
    let mut gated = GatedServer::new(&["git", "agy"]);
    let root = gated.fleet.root.display();
    let missing_exclude = gated.fleet.root.join("missing-exclude");
    let metadata =
        json!({"stdout": format!("{root}\nobjects\nindex\n{}\nsha1\n", missing_exclude.display())});
    let ignore_case = json!({"stdout": "false\n"});
    let status = json!({"stdout": "?? recovered.txt\u{0}"});
    let git_steps = json!([metadata, ignore_case, status, metadata, ignore_case, status]);
    let agy_steps = json!([turn("without Git"), turn("with Git")]);
    gated.fleet.script("git", git_steps);
    gated.fleet.script("agy", agy_steps);

    // An ordinary delegation can still run when the best-effort Git observation times out
    // at the 2 s lookup cap.
    let skipped = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "continue"}),
    );
    let lookup_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git lookup: lookup deadline elapsed_ms=",
        1,
        WAIT,
    );
    assert!(
        (1_900..3_500).contains(&lookup_ms),
        "Git lookup cap waited {lookup_ms} ms, expected 1900–3499 ms"
    );
    gated.server.wait_for_stderr(GATE_WAIT);
    assert_eq!(skipped["reported"]["content"], "without Git", "{skipped}");
    assert!(skipped["observed"]["git"].is_null(), "{skipped}");
    gated.fleet.assert_steps_remaining("git", 6);
    gated.fleet.assert_steps_remaining("agy", 1);
    let records_before_interruptions = gated.fleet.records();

    let control = |server: &mut Server, name: &str, args: Value| -> Value {
        let reply = server.call(2, name, args);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        serde_json::from_str(text(&reply)).unwrap()
    };
    let started = control(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "cancel", "wait": false}),
    );
    gated
        .server
        .wait_for_stderr_count("proxenos test git lookup: waiting", 2);
    let handle = started["handle"].as_str().unwrap();
    let cancelled = control(&mut gated.server, "cancel", json!({"handle": handle}));
    assert_eq!(cancelled["cancel_requested"], true, "{cancelled}");
    let done = control(&mut gated.server, "await", json!({"handles": [handle]}));
    gated
        .server
        .wait_for_stderr("proxenos test git lookup: cancelled");
    let cancelled_result = &done["results"][0]["result"];
    assert_observed_failure(cancelled_result, "cancellation", "");
    assert_no_dispatch_or_git(cancelled_result);

    let timed = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "timeout", "timeout_ms": 500}),
    );
    let call_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git lookup: call deadline elapsed_ms=",
        1,
        WAIT,
    );
    assert!(
        call_ms < 1_500,
        "Git lookup waited {call_ms} ms for the short call deadline, expected under 1500 ms"
    );
    assert_observed_failure(&timed, "timeout", "deadline");
    assert_no_dispatch_or_git(&timed);
    assert_eq!(gated.fleet.records(), records_before_interruptions);
    gated.fleet.assert_steps_remaining("git", 6);
    gated.fleet.assert_steps_remaining("agy", 1);

    gated.gate.release();
    // Unlocking lets the worker run. Its cached path must be published before the next wait.
    gated
        .server
        .wait_for_stderr("proxenos test git lookup: published");
    let recovered = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "observe"}),
    );
    assert_eq!(recovered["reported"]["content"], "with Git", "{recovered}");
    for when in ["before", "after"] {
        assert_eq!(
            recovered["observed"]["git"][when]["untracked"],
            json!(["recovered.txt"]),
            "{recovered}"
        );
    }
    gated.fleet.assert_steps_remaining("git", 0);
    gated.fleet.assert_steps_remaining("agy", 0);
    assert!(gated.server.finish().0.success());
    let stderr = gated.server.stderr();
    assert_eq!(stderr.matches(GATE_WAIT).count(), 1);
}

#[test]
fn stalled_git_lookup_holds_shutdown_until_watchdog_after_call_times_out() {
    let mut gated = GatedServer::new(&["agy"]);
    // This server is cold, so the call's deadline also covers the `agy --version` probe. A
    // loaded Windows host has spent more than 500 ms on that spawn alone, so the call gets room
    // for the probe. The deadline stays at the Git lookup's own 2 s cap: the lookup starts after
    // the probe, so the call's deadline always ends its wait first, and the event below proves
    // that the timeout came from the stalled Git lookup.
    let timed = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "timeout", "timeout_ms": 2_000}),
    );
    // A probe that still used up the call's deadline fails here, with the call's own envelope.
    assert!(
        !timed["observed"]["failure"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Version check"),
        "{timed}"
    );
    gated.server.wait_for_stderr(GATE_WAIT);
    gated
        .server
        .wait_for_stderr("proxenos test git lookup: call deadline elapsed_ms=");
    assert_observed_failure(&timed, "timeout", "deadline");
    assert_no_dispatch_or_git(&timed);
    assert_only_version_probe(&gated.fleet);

    let closed = Instant::now();
    gated.server.close_input();
    let (status, _) = gated.server.wait_for_exit(EXIT_WAIT);
    let elapsed = closed.elapsed();
    gated.gate.release();

    assert_eq!(status.code(), Some(1), "{}", gated.server.stderr());
    let stderr = gated.server.stderr();
    assert!(stderr.contains("did not finish within 10 s"), "{stderr}");
    let watchdog_ms: u64 = stderr
        .lines()
        .find_map(|line| line.strip_prefix("proxenos test watchdog elapsed_ms="))
        .unwrap_or_else(|| panic!("watchdog did not report elapsed time: {stderr}"))
        .parse()
        .unwrap();
    assert!(
        watchdog_ms >= 9_900,
        "watchdog expired too early: {watchdog_ms} ms"
    );
    assert!(
        elapsed >= Duration::from_millis(9_900),
        "shutdown finished too early: {elapsed:?}"
    );
    assert_eq!(stderr.matches(GATE_WAIT).count(), 1);
    assert_only_version_probe(&gated.fleet);
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_turn_with_mid_turn_edit(repo: &Repository, cwd: &Path, on_ready: impl FnOnce()) -> Value {
    let ready = repo.fleet.root.join("agy.ready");
    let release = repo.fleet.root.join("agy.release");
    let mut step = turn("done");
    step["ready"] = json!(ready);
    step["wait_for"] = json!(release);
    repo.fleet.script("agy", json!([step]));
    let mut server = repo.server(&repo.fleet.root);
    server.request(1, "tools/list", json!({}));
    server.start_call(7, "antigravity", json!({"cwd": cwd, "prompt": "check"}));
    wait_for_file(&ready);
    on_ready();
    fs::write(&release, []).unwrap();
    let result: Value = serde_json::from_str(text(&server.response(7))).unwrap();
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["failure"].is_null(), "{result}");
    repo.fleet.assert_steps_remaining("agy", 0);
    result
}

#[test]
fn git_honours_info_exclude_and_ignore_precedence_before_and_after() {
    let repo = Repository::new();
    let oid = repo.commit_file("tracked.txt", "first\n");

    let xdg_git = repo.fleet.root.join("config").join("git");
    fs::create_dir_all(&xdg_git).unwrap();
    fs::write(
        xdg_git.join("ignore"),
        "global-ignored.txt\nunignored-by-info.txt\n",
    )
    .unwrap();

    let info_dir = repo.repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    let exclude_content =
        ".local/\nunignored-by-gitignore.txt\n!unignored-by-info.txt\nignored-during-turn.txt\n";
    fs::write(info_dir.join("exclude"), exclude_content).unwrap();

    fs::write(
        repo.repo.join(".gitignore"),
        "!unignored-by-gitignore.txt\nignored-by-gitignore.txt\n",
    )
    .unwrap();

    let local_dir = repo.repo.join(".local");
    fs::create_dir(&local_dir).unwrap();
    fs::write(local_dir.join("secret.txt"), "private\n").unwrap();
    for name in [
        "global-ignored.txt",
        "unignored-by-info.txt",
        "unignored-by-gitignore.txt",
        "ignored-by-gitignore.txt",
        "visible-before.txt",
    ] {
        fs::write(repo.repo.join(name), "content\n").unwrap();
    }

    let result = run_turn_with_mid_turn_edit(&repo, &repo.repo, || {
        fs::write(local_dir.join("during-turn.txt"), "private\n").unwrap();
        fs::write(repo.repo.join("ignored-during-turn.txt"), "private\n").unwrap();
        fs::write(repo.repo.join("visible-after.txt"), "public\n").unwrap();
    });

    assert_eq!(
        result["observed"]["git"]["before"],
        json!({
            "commit": oid.trim(),
            "changed": [],
            "untracked": [
                ".gitignore",
                "unignored-by-gitignore.txt",
                "unignored-by-info.txt",
                "visible-before.txt",
            ],
        }),
        "{result}"
    );
    assert_eq!(
        result["observed"]["git"]["after"],
        json!({
            "commit": oid.trim(),
            "changed": [],
            "untracked": [
                ".gitignore",
                "unignored-by-gitignore.txt",
                "unignored-by-info.txt",
                "visible-after.txt",
                "visible-before.txt",
            ],
        }),
        "{result}"
    );
    let info_entries: Vec<_> = fs::read_dir(&info_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(info_entries, [std::ffi::OsString::from("exclude")]);
    assert_eq!(
        fs::read_to_string(info_dir.join("exclude")).unwrap(),
        exclude_content
    );
}

#[test]
fn git_honours_common_info_exclude_in_a_linked_worktree() {
    let repo = Repository::new();
    let oid = repo.commit_file("tracked.txt", "first\n");

    let worktree = repo.fleet.root.join("linked-worktree");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feature",
        worktree.to_str().unwrap(),
    ]);

    let info_dir = repo.repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(info_dir.join("exclude"), ".local/\n").unwrap();

    let local_dir = worktree.join(".local");
    fs::create_dir(&local_dir).unwrap();
    fs::write(local_dir.join("private.txt"), "secret\n").unwrap();
    fs::write(worktree.join("visible-before.txt"), "public\n").unwrap();

    let result = run_turn_with_mid_turn_edit(&repo, &worktree, || {
        fs::write(local_dir.join("during-turn.txt"), "secret\n").unwrap();
        fs::write(worktree.join("visible-after.txt"), "public\n").unwrap();
    });

    assert_eq!(
        result["observed"]["git"]["before"],
        json!({
            "commit": oid.trim(),
            "changed": [],
            "untracked": ["visible-before.txt"],
        }),
        "{result}"
    );
    assert_eq!(
        result["observed"]["git"]["after"],
        json!({
            "commit": oid.trim(),
            "changed": [],
            "untracked": ["visible-after.txt", "visible-before.txt"],
        }),
        "{result}"
    );
}

#[test]
fn git_omits_snapshot_when_info_exclude_is_a_directory() {
    let repo = Repository::new();
    repo.commit_file("tracked.txt", "first\n");

    fs::create_dir_all(repo.repo.join(".git").join("info").join("exclude")).unwrap();
    let local_dir = repo.repo.join(".local");
    fs::create_dir(&local_dir).unwrap();
    fs::write(local_dir.join("secret.txt"), "private\n").unwrap();
    fs::write(repo.repo.join("visible.txt"), "public\n").unwrap();

    repo.fleet.script("agy", json!([turn("done")]));
    let mut server = repo.server(&repo.fleet.root);
    let result = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check"}),
    );
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["observed"]["git"].is_null(), "{result}");
    repo.fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn git_propagates_core_ignore_case_to_info_exclude_and_omits_invalid_boolean() {
    let repo = Repository::new();
    let oid = repo.commit_file("tracked.txt", "first\n");
    repo.git(&["config", "core.ignoreCase", "true"]);

    let info_dir = repo.repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(info_dir.join("exclude"), "private.txt\n").unwrap();

    fs::write(repo.repo.join("Private.txt"), "secret\n").unwrap();
    fs::write(repo.repo.join("visible.txt"), "public\n").unwrap();

    repo.fleet
        .script("agy", json!([turn("case-folded"), turn("invalid-bool")]));
    let mut server = repo.server(&repo.fleet.root);
    let folded = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check case folding"}),
    );
    assert_eq!(folded["observed"]["state"], "finished", "{folded}");
    for when in ["before", "after"] {
        assert_eq!(
            folded["observed"]["git"][when],
            json!({
                "commit": oid.trim(),
                "changed": [],
                "untracked": ["visible.txt"],
            }),
            "{folded}"
        );
    }

    // An invalid core.ignoreCase boolean fails closed by omitting the Git snapshot.
    repo.git(&["config", "core.ignoreCase", "not-a-bool"]);
    let invalid = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check invalid bool"}),
    );
    assert_eq!(invalid["observed"]["state"], "finished", "{invalid}");
    assert!(invalid["observed"]["git"].is_null(), "{invalid}");
    repo.fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn git_omits_snapshot_when_info_exclude_exceeds_size_limit_or_is_fifo() {
    let repo = Repository::new();
    repo.commit_file("tracked.txt", "first\n");
    fs::write(repo.repo.join("visible.txt"), "public\n").unwrap();

    let exclude = repo.repo.join(".git").join("info").join("exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, vec![b'a'; 256 * 1024 + 1]).unwrap();

    let steps = if cfg!(unix) {
        json!([turn("oversized"), turn("fifo")])
    } else {
        json!([turn("oversized")])
    };
    repo.fleet.script("agy", steps);
    let mut server = repo.server(&repo.fleet.root);

    let oversized = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check oversized exclude"}),
    );
    assert_eq!(oversized["observed"]["state"], "finished", "{oversized}");
    assert!(oversized["observed"]["git"].is_null(), "{oversized}");

    #[cfg(unix)]
    {
        fs::remove_file(&exclude).unwrap();
        let status = Command::new("mkfifo")
            .arg(&exclude)
            .status()
            .expect("mkfifo runs");
        assert!(status.success(), "mkfifo failed: {status}");

        let fifo = call(
            &mut server,
            "antigravity",
            json!({"cwd": repo.repo, "prompt": "check fifo exclude", "timeout_ms": 5_000}),
        );
        assert_eq!(fifo["observed"]["state"], "finished", "{fifo}");
        assert!(fifo["observed"]["git"].is_null(), "{fifo}");
    }

    repo.fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[cfg(unix)]
#[test]
fn git_preserves_trailing_carriage_return_in_worktree_path() {
    let repo = Repository::in_dir("checkout\r");
    let oid = repo.commit_file("tracked.txt", "first\n");

    let info_dir = repo.repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(info_dir.join("exclude"), "secret.txt\n").unwrap();
    fs::write(repo.repo.join("secret.txt"), "private\n").unwrap();
    fs::write(repo.repo.join("visible.txt"), "public\n").unwrap();

    repo.fleet.script("agy", json!([turn("cr-path")]));
    let mut server = repo.server(&repo.fleet.root);
    let result = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check trailing CR"}),
    );
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    for when in ["before", "after"] {
        assert_eq!(
            result["observed"]["git"][when],
            json!({
                "commit": oid.trim(),
                "changed": [],
                "untracked": ["visible.txt"],
            }),
            "{result}"
        );
    }
    repo.fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn stalled_git_view_setup_can_be_cancelled_or_timed_out_and_cleans_up_after_release() {
    let mut gated = GatedServer::with_gate(
        &["git", "agy"],
        "PROXENOS_TEST_GIT_VIEW_SETUP_LOCK",
        Some("scratch"),
    );
    let scratch = gated.fleet.root.join("scratch");
    let root = gated.fleet.root.display();
    let missing_common_dir = gated.fleet.root.join("missing-common-dir");
    let metadata = json!({"stdout": format!("{root}\nobjects\nindex\n{}\nsha1\n", missing_common_dir.display())});
    let ignore_case = json!({"stdout": "false\n"});
    let status = json!({"stdout": "?? recovered.txt\u{0}"});
    let git_steps = json!([
        // 1. Cancel during before-snapshot view setup (after-snapshot skips on cancel).
        metadata,
        ignore_case,
        // 2. Short call deadline during before-snapshot view setup (call cap) + after-snapshot (2 s cap).
        metadata,
        ignore_case,
        metadata,
        ignore_case,
        // 3. Ordinary call hitting the 2 s cap on both before and after snapshots.
        metadata,
        ignore_case,
        metadata,
        ignore_case,
        // 4. Recovery after gate release (full before + after snapshots).
        metadata,
        ignore_case,
        status,
        metadata,
        ignore_case,
        status,
    ]);
    gated.fleet.script("git", git_steps);
    gated
        .fleet
        .script("agy", json!([turn("without Git"), turn("with Git")]));

    let control = |server: &mut Server, name: &str, args: Value| -> Value {
        let reply = server.call(2, name, args);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        serde_json::from_str(text(&reply)).unwrap()
    };

    // 1. Cancellation interrupts a stalled view-setup worker well before the 2 s Git cap.
    let started = control(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "cancel", "wait": false}),
    );
    gated.server.wait_for_stderr_count(VIEW_GATE_WAIT, 1);
    let cancel_started = Instant::now();
    let handle = started["handle"].as_str().unwrap();
    let cancelled = control(&mut gated.server, "cancel", json!({"handle": handle}));
    assert_eq!(cancelled["cancel_requested"], true, "{cancelled}");
    let done = control(&mut gated.server, "await", json!({"handles": [handle]}));
    assert!(
        cancel_started.elapsed() < Duration::from_millis(1_500),
        "cancellation waited too long: {:?}",
        cancel_started.elapsed()
    );
    let cancelled_result = &done["results"][0]["result"];
    assert_observed_failure(cancelled_result, "cancellation", "");
    assert_no_dispatch_or_git(cancelled_result);
    gated.fleet.assert_steps_remaining("git", 14);
    gated.fleet.assert_steps_remaining("agy", 2);

    // 2. A short call deadline interrupts the pre-turn view-setup worker before the 2 s Git cap,
    // and the post-turn snapshot (which has no call deadline) stops at the 2 s Git cap.
    let timed = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "timeout", "timeout_ms": 700}),
    );
    let call_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git view setup: call deadline elapsed_ms=",
        1,
        WAIT,
    );
    assert!(
        call_ms < 1_500,
        "pre-turn view setup waited {call_ms} ms for short call deadline, expected under 1500 ms"
    );
    let after_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git view setup: setup deadline elapsed_ms=",
        1,
        WAIT,
    );
    assert!(
        (1_900..3_500).contains(&after_ms),
        "post-turn view setup waited {after_ms} ms, expected 1900–3499 ms"
    );
    gated.server.wait_for_stderr_count(VIEW_GATE_WAIT, 3);
    assert_observed_failure(&timed, "timeout", "deadline");
    assert_no_dispatch_or_git(&timed);
    gated.fleet.assert_steps_remaining("git", 10);
    gated.fleet.assert_steps_remaining("agy", 2);

    // 3. An ordinary delegation bounds both before and after view setup to the 2 s Git cap
    // and still completes its provider turn cleanly.
    let skipped = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "continue"}),
    );
    let before_cap_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git view setup: setup deadline elapsed_ms=",
        2,
        WAIT,
    );
    let after_cap_ms = gated.server.wait_for_stderr_u64(
        "proxenos test git view setup: setup deadline elapsed_ms=",
        3,
        WAIT,
    );
    assert!(
        (1_900..3_500).contains(&before_cap_ms) && (1_900..3_500).contains(&after_cap_ms),
        "expected both 2 s setup caps, got before={before_cap_ms} ms after={after_cap_ms} ms"
    );
    gated.server.wait_for_stderr_count(VIEW_GATE_WAIT, 5);
    assert_eq!(skipped["observed"]["state"], "finished", "{skipped}");
    assert_eq!(skipped["reported"]["content"], "without Git", "{skipped}");
    assert!(skipped["observed"]["git"].is_null(), "{skipped}");
    gated.fleet.assert_steps_remaining("git", 6);
    gated.fleet.assert_steps_remaining("agy", 1);

    // 4. Releasing the gate allows subsequent snapshots to succeed and every stalled lease to
    // clean up its private directory before orderly shutdown finishes.
    gated.gate.release();
    let recovered = call(
        &mut gated.server,
        "antigravity",
        json!({"prompt": "observe"}),
    );
    assert_eq!(recovered["observed"]["state"], "finished", "{recovered}");
    assert_eq!(recovered["reported"]["content"], "with Git", "{recovered}");
    for when in ["before", "after"] {
        assert_eq!(
            recovered["observed"]["git"][when]["untracked"],
            json!(["recovered.txt"]),
            "{recovered}"
        );
    }
    gated.fleet.assert_steps_remaining("git", 0);
    gated.fleet.assert_steps_remaining("agy", 0);
    assert!(gated.server.finish().0.success());
    assert_eq!(gated.server.stderr().matches(VIEW_GATE_WAIT).count(), 7);
    let leaked: Vec<_> = fs::read_dir(&scratch)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with("proxenos-run-"))
        .collect();
    assert!(leaked.is_empty(), "leaked Git view directories: {leaked:?}");
}

#[test]
fn git_omits_snapshot_when_info_exclude_is_symlink_or_reparse_point() {
    let repo = Repository::new();
    let oid = repo.commit_file("tracked.txt", "first\n");
    fs::write(repo.repo.join("secret.txt"), "private\n").unwrap();
    fs::write(repo.repo.join("visible.txt"), "public\n").unwrap();

    let info_dir = repo.repo.join(".git").join("info");
    let exclude = info_dir.join("exclude");
    let target_dir = repo.fleet.root.join("exclude-dir-target");
    fs::create_dir(&target_dir).unwrap();
    let target_file = repo.fleet.root.join("exclude-target");
    fs::write(&target_file, "secret.txt\n").unwrap();
    let missing_target = repo.fleet.root.join("missing-exclude-target");

    #[cfg(windows)]
    let can_file_symlink = {
        let probe = repo.fleet.root.join("symlink-probe");
        match std::os::windows::fs::symlink_file(&target_file, &probe) {
            Ok(()) => {
                fs::remove_file(&probe).unwrap();
                true
            }
            Err(error) if error.raw_os_error() == Some(1314) => false,
            Err(error) => panic!("unexpected symlink_file error: {error}"),
        }
    };

    let mut steps = vec![turn("info-dir-link"), turn("empty-info-dir")];
    #[cfg(unix)]
    steps.extend([turn("dangling-link"), turn("file-link")]);
    #[cfg(windows)]
    {
        steps.push(turn("junction"));
        if can_file_symlink {
            steps.extend([turn("dangling-link"), turn("file-link")]);
        }
    }
    steps.push(turn("regular-file"));
    repo.fleet.script("agy", Value::Array(steps));
    let mut server = repo.server(&repo.fleet.root);

    // 1. A symlink/junction at .git/info itself fails closed rather than being followed.
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_dir, &info_dir).unwrap();
    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&info_dir)
            .arg(&target_dir)
            .status()
            .expect("cmd mklink /J runs");
        assert!(status.success(), "mklink /J failed: {status}");
    }
    let linked_dir = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check linked info dir"}),
    );
    assert_eq!(linked_dir["observed"]["state"], "finished", "{linked_dir}");
    assert!(linked_dir["observed"]["git"].is_null(), "{linked_dir}");
    #[cfg(unix)]
    fs::remove_file(&info_dir).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&info_dir).unwrap();

    // 2. A real .git/info directory with no exclude file succeeds normally without excludes.
    fs::create_dir(&info_dir).unwrap();
    let empty_info = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check empty info dir"}),
    );
    assert_eq!(empty_info["observed"]["state"], "finished", "{empty_info}");
    for when in ["before", "after"] {
        assert_eq!(
            empty_info["observed"]["git"][when],
            json!({
                "commit": oid.trim(),
                "changed": [],
                "untracked": ["secret.txt", "visible.txt"],
            }),
            "{empty_info}"
        );
    }

    // 3. Symlinks (including dangling links) and Windows junctions at .git/info/exclude fail closed.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&missing_target, &exclude).unwrap();
        let dangling = call(
            &mut server,
            "antigravity",
            json!({"cwd": repo.repo, "prompt": "check dangling exclude symlink"}),
        );
        assert_eq!(dangling["observed"]["state"], "finished", "{dangling}");
        assert!(dangling["observed"]["git"].is_null(), "{dangling}");
        fs::remove_file(&exclude).unwrap();

        std::os::unix::fs::symlink(&target_file, &exclude).unwrap();
        let linked = call(
            &mut server,
            "antigravity",
            json!({"cwd": repo.repo, "prompt": "check live exclude symlink"}),
        );
        assert_eq!(linked["observed"]["state"], "finished", "{linked}");
        assert!(linked["observed"]["git"].is_null(), "{linked}");
        fs::remove_file(&exclude).unwrap();
    }

    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&exclude)
            .arg(&target_dir)
            .status()
            .expect("cmd mklink /J runs");
        assert!(status.success(), "mklink /J failed: {status}");
        let junction = call(
            &mut server,
            "antigravity",
            json!({"cwd": repo.repo, "prompt": "check junction exclude"}),
        );
        assert_eq!(junction["observed"]["state"], "finished", "{junction}");
        assert!(junction["observed"]["git"].is_null(), "{junction}");
        fs::remove_dir(&exclude).unwrap();

        if can_file_symlink {
            std::os::windows::fs::symlink_file(&missing_target, &exclude).unwrap();
            let dangling = call(
                &mut server,
                "antigravity",
                json!({"cwd": repo.repo, "prompt": "check dangling exclude symlink"}),
            );
            assert_eq!(dangling["observed"]["state"], "finished", "{dangling}");
            assert!(dangling["observed"]["git"].is_null(), "{dangling}");
            fs::remove_file(&exclude).unwrap();

            std::os::windows::fs::symlink_file(&target_file, &exclude).unwrap();
            let linked = call(
                &mut server,
                "antigravity",
                json!({"cwd": repo.repo, "prompt": "check live exclude symlink"}),
            );
            assert_eq!(linked["observed"]["state"], "finished", "{linked}");
            assert!(linked["observed"]["git"].is_null(), "{linked}");
            fs::remove_file(&exclude).unwrap();
        }
    }

    // 4. A regular .git/info/exclude file is copied and applied normally.
    fs::write(&exclude, "secret.txt\n").unwrap();
    let regular = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check regular exclude"}),
    );
    assert_eq!(regular["observed"]["state"], "finished", "{regular}");
    for when in ["before", "after"] {
        assert_eq!(
            regular["observed"]["git"][when],
            json!({
                "commit": oid.trim(),
                "changed": [],
                "untracked": ["visible.txt"],
            }),
            "{regular}"
        );
    }

    repo.fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn git_queries_core_ignore_case_from_cwd_when_core_worktree_is_external() {
    let repo = Repository::new();
    let external = repo.fleet.root.join("external-worktree");
    fs::create_dir(&external).unwrap();
    repo.git(&["config", "core.worktree", external.to_str().unwrap()]);
    repo.git(&["config", "core.ignoreCase", "true"]);

    let info_dir = repo.repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(info_dir.join("exclude"), "private.txt\n").unwrap();
    fs::write(external.join("Private.txt"), "secret\n").unwrap();
    fs::write(external.join("visible.txt"), "public\n").unwrap();

    repo.fleet.script("agy", json!([turn("external-worktree")]));
    let mut server = repo.server(&repo.fleet.root);
    let result = call(
        &mut server,
        "antigravity",
        json!({"cwd": repo.repo, "prompt": "check external core.worktree"}),
    );
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    for when in ["before", "after"] {
        assert_eq!(
            result["observed"]["git"][when],
            json!({
                "commit": null,
                "changed": [],
                "untracked": ["visible.txt"],
            }),
            "{result}"
        );
    }
    repo.fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}
