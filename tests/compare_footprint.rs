#![cfg(feature = "test-tools")]

use std::process::{Command, Output};

const BENCH: &str = env!("CARGO_BIN_EXE_compare_init");

fn assert_failure(out: Output, reason: &str) {
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&out.stderr);
    assert!(diagnostic.contains(reason), "{diagnostic}");
}

#[cfg(not(any(windows, target_os = "linux")))]
#[test]
fn footprint_has_a_platform_diagnostic() {
    let out = Command::new(BENCH).arg("footprint").output().unwrap();
    assert_failure(out, "not supported on this platform");
}

#[cfg(any(windows, target_os = "linux"))]
mod supported {
    use std::env;
    use std::fmt::Write;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    use super::*;

    const STUB: &str = env!("CARGO_BIN_EXE_proxenos-stub");
    const REVISION: &str = "2024-11-05";
    const PEER: &str = "comparison-peer";
    const METRICS: [&str; 6] = [
        "/initialize_ms",
        "/tools_list_ms",
        "/tool_count",
        "/tree/processes",
        "/tree/private_bytes",
        "/tree/rss_bytes",
    ];

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = Path::new(STUB)
                .parent()
                .unwrap()
                .join(format!("footprint fixture {}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            let fixture = Self(path);
            fs::copy(STUB, fixture.executable()).unwrap();
            fixture
        }

        fn executable(&self) -> PathBuf {
            self.0.join(format!("{PEER}{}", env::consts::EXE_SUFFIX))
        }

        fn write(&self, label: &str, data: Value) -> PathBuf {
            let root = self.0.join(label).join("server/codex");
            fs::create_dir_all(&root).unwrap();
            let script = root.join("index.js");
            fs::write(&script, serde_json::to_vec(&data).unwrap()).unwrap();
            script
        }

        fn command(&self) -> Command {
            let mut cmd = Command::new(BENCH);
            cmd.current_dir(&self.0)
                .env("HOME", self.0.join("comparison-home"))
                .env("USERPROFILE", self.0.join("comparison-profile"))
                .env("PATH", &self.0)
                .env_remove("PROXENOS_STUB_DIR")
                .arg("footprint");
            cmd
        }

        fn run_failed_peer(&self, data: Value, reason: &str) {
            let script = self.write("failure", data);
            let out = self
                .command()
                .args(["--idle-seconds", "0", "--target", "failed-peer", "--"])
                .arg(self.executable())
                .arg(script)
                .output()
                .unwrap();
            let diagnostic = String::from_utf8_lossy(&out.stderr);
            assert!(diagnostic.contains("failed-peer"), "{diagnostic}");
            assert_failure(out, reason);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn initialize() -> Value {
        json!({"jsonrpc":"2.0","id":1,"result":{
            "protocolVersion":REVISION,"capabilities":{"tools":{}},
            "serverInfo":{"name":"footprint-peer","version":"2.1.0"}
        }})
    }

    fn listed() -> Value {
        json!({"jsonrpc":"2.0","id":2,"result":{"tools":[
            {"name":"one","inputSchema":{"type":"object"}},
            {"name":"two","inputSchema":{"type":"object"}}
        ]}})
    }

    fn assert_hash(artifact: &Value, path: &Path) {
        assert_eq!(
            artifact["path"],
            path.canonicalize().unwrap().display().to_string()
        );
        let mut expected = String::new();
        for byte in Sha256::digest(fs::read(path).unwrap()) {
            write!(&mut expected, "{byte:02x}").unwrap();
        }
        assert_eq!(artifact["sha256"], expected);
    }

    fn assert_rank(inputs: &[Value], output: &Value, rank: usize, pointer: &str) {
        let mut values: Vec<_> = inputs
            .iter()
            .map(|sample| sample.pointer(pointer).unwrap())
            .collect();
        values.sort_unstable_by(|a, b| a.as_f64().unwrap().total_cmp(&b.as_f64().unwrap()));
        assert_eq!(
            output.pointer(pointer).unwrap(),
            values[rank - 1],
            "{pointer}"
        );
    }

    fn assert_tree(tree: &Value, processes: usize) {
        assert_eq!(tree["processes"], processes);
        let private_bytes = tree["private_bytes"].as_u64().unwrap();
        let rss_bytes = tree["rss_bytes"].as_u64().unwrap();
        assert!(private_bytes > 0);
        assert!(rss_bytes > 0);
        #[cfg(target_os = "linux")]
        {
            assert!(
                private_bytes <= rss_bytes,
                "expected Linux private_bytes <= rss_bytes, got {private_bytes} > {rss_bytes}: {tree}"
            );
            assert!(
                tree.get("private_exceeded_rss").is_none(),
                "unexpected private_exceeded_rss flag: {tree}"
            );
        }
    }

    fn assert_transcripts(fixture: &Fixture, script: &Path, args: &[&str]) {
        let log = fs::read_to_string(script.with_extension("log")).unwrap();
        assert_eq!(log.lines().count(), 21);
        for line in log.lines() {
            let entry: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                Path::new(entry["cwd"].as_str().unwrap())
                    .canonicalize()
                    .unwrap(),
                fixture.0.canonicalize().unwrap()
            );
            assert_eq!(
                entry["home"],
                fixture.0.join("comparison-home").display().to_string()
            );
            assert_eq!(
                entry["userprofile"],
                fixture.0.join("comparison-profile").display().to_string()
            );
            assert_eq!(entry["path"], fixture.0.display().to_string());
            assert_eq!(entry["args"], json!(args));

            let messages: Vec<Value> = entry["input"]
                .as_str()
                .unwrap()
                .lines()
                .map(|wire| serde_json::from_str(wire).unwrap())
                .collect();
            assert_eq!(messages.len(), 3);
            assert_eq!(messages[0]["method"], "initialize");
            assert_eq!(messages[0]["id"], 1);
            assert_eq!(messages[0]["params"]["protocolVersion"], REVISION);
            assert_eq!(
                messages[1],
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            );
            assert_eq!(messages[2]["method"], "tools/list");
            assert_eq!(messages[2]["id"], 2);
        }
    }

    #[test]
    fn footprint_observes_cold_warm_and_idle_sessions_with_the_inherited_profile() {
        let fixture = Fixture::new();
        let notice = json!({"jsonrpc":"2.0","method":"notifications/message","params":{}});
        let tree = fixture.write(
            "tree",
            json!({
                "reply": format!("{notice}\n{}\n", initialize()),
                "tools_reply": format!("{notice}\n{}\n", listed()),
                "footprint_child": true,
                "after_eof_bytes": 128 * 1024,
            }),
        );
        let single = fixture.write(
            "single",
            json!({
                "reply": format!("{}\n", initialize()),
                "tools_reply": format!("{}\n", listed()),
            }),
        );
        let args = ["--fixture-argument", "two words"];
        let out = fixture
            .command()
            .args(["--idle-seconds", "0", "--target", "tree", "--file"])
            .arg(&tree)
            .args(["--file"])
            .arg(&single)
            .args(["--", PEER])
            .arg(&tree)
            .args(args)
            .args(["--target", "single", "--"])
            .arg(fixture.executable())
            .arg(&single)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["scenario"], "startup_and_idle_footprint");
        assert_eq!(report["os"], env::consts::OS);
        assert_eq!(report["architecture"], env::consts::ARCH);
        assert_eq!(report["protocol_revision"], REVISION);
        assert_eq!(report["idle_seconds"], 0);
        assert_eq!(report["idle_sample_interval_seconds"], 1);
        let counters = report["memory_counters"].as_str().unwrap();
        #[cfg(target_os = "linux")]
        for counter in ["Rss", "Private_Clean", "Private_Dirty"] {
            assert!(counters.contains(counter), "{counters}");
        }
        #[cfg(windows)]
        for counter in ["WorkingSetSize", "PrivateUsage"] {
            assert!(counters.contains(counter), "{counters}");
        }

        let targets = report["targets"].as_array().unwrap();
        assert_eq!(targets.len(), 2);
        assert_hash(&targets[0]["files"][0], &tree);
        assert_hash(&targets[0]["files"][1], &single);
        assert_eq!(targets[1]["files"], json!([]));
        for (target, (label, processes)) in targets.iter().zip([("tree", 2), ("single", 1)]) {
            assert_eq!(target["label"], label);
            assert_hash(&target["executable"], &fixture.executable());
            let command = target["command"].as_array().unwrap();
            let argv0 = Path::new(command[0].as_str().unwrap())
                .canonicalize()
                .unwrap();
            assert_eq!(argv0, fixture.executable().canonicalize().unwrap());
            let warm = target["warm"].as_array().unwrap();
            assert_eq!(warm.len(), 20);
            for sample in std::iter::once(&target["cold"]).chain(warm) {
                assert_eq!(sample["tool_count"], 2);
                assert_eq!(sample["server_name"], "footprint-peer");
                assert_eq!(sample["server_version"], "2.1.0");
                let init = sample["initialize_ms"].as_f64().unwrap();
                assert!(init >= 0.0 && sample["tools_list_ms"].as_f64().unwrap() >= init);
                assert_tree(&sample["tree"], processes);
            }
            for pointer in METRICS {
                assert_rank(warm, &target["warm_p50"], 10, pointer);
                assert_rank(warm, &target["warm_p95"], 19, pointer);
            }
            assert_tree(&target["warm_p50"]["tree"], processes);
            assert_tree(&target["warm_p95"]["tree"], processes);
            let idle = target["idle_samples"].as_array().unwrap();
            assert_eq!(idle.len(), 3);
            for sample in idle {
                assert_tree(sample, processes);
            }
            for pointer in ["/processes", "/private_bytes", "/rss_bytes"] {
                assert_rank(idle, &target["idle_p50"], 2, pointer);
            }
            assert_tree(&target["idle_p50"], processes);
        }
        assert_transcripts(&fixture, &tree, &args);
        assert_transcripts(&fixture, &single, &[]);
    }

    #[test]
    fn a_closed_report_pipe_reports_a_write_failure() {
        let fixture = Fixture::new();
        let script = fixture.write(
            "closed-report",
            json!({
                "reply": format!("{}\n", initialize()),
                "tools_reply": format!("{}\n", listed()),
            }),
        );
        let mut child = fixture
            .command()
            .args(["--idle-seconds", "0", "--target", "peer", "--"])
            .arg(fixture.executable())
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take().unwrap());

        assert_failure(
            child.wait_with_output().unwrap(),
            "writing footprint report",
        );
    }

    #[test]
    fn invalid_setup_stops_before_a_session_starts() {
        let fixture = Fixture::new();
        for args in [
            &[][..],
            &["--unknown"],
            &["--idle-seconds"],
            &["--idle-seconds", "-1", "--target", "peer", "--", PEER],
            &["--target"],
            &["--target", "", "--", PEER],
            &["--target", "peer", "--"],
            &["--target", "peer", "--file"],
            &["--target", "peer", "--file", "--", PEER],
            &["--target", "peer", "--unknown", "--", PEER],
            &["--target", "peer", "--unknown", "value", "--", PEER],
        ] {
            assert_failure(fixture.command().args(args).output().unwrap(), "footprint");
        }
        let out = fixture
            .command()
            .args([
                "--target", "peer", "--", PEER, "--target", "peer", "--", PEER,
            ])
            .output()
            .unwrap();
        assert_failure(out, "peer");
        let out = fixture
            .command()
            .args(["--target", "peer", "--", "comparison-missing-executable"])
            .output()
            .unwrap();
        assert_failure(out, "comparison-missing-executable");
        let out = fixture
            .command()
            .env_remove("PATH")
            .args(["--target", "peer", "--", PEER])
            .output()
            .unwrap();
        assert_failure(out, "PATH is unset");
        let out = fixture
            .command()
            .args(["--target", "peer", "--file"])
            .arg(&fixture.0)
            .args(["--", PEER])
            .output()
            .unwrap();
        assert_failure(out, "expected a file");
    }

    #[test]
    fn protocol_error_stops_a_hung_peer_and_suppresses_its_stderr() {
        let fixture = Fixture::new();
        let start = Instant::now();
        let out = fixture
            .command()
            .args(["--target", "hung-peer", "--"])
            .arg(fixture.executable())
            .args([
                "err:fixture target diagnostic",
                r#"out:{"jsonrpc":"2.0","id":9,"result":{}}"#,
                "sleep:30000",
            ])
            .output()
            .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(9),
            "the peer should be stopped before the 10-second shutdown deadline: {elapsed:?}"
        );
        let diagnostic = String::from_utf8_lossy(&out.stderr);
        assert!(
            !diagnostic.contains("fixture target diagnostic"),
            "{diagnostic}"
        );
        assert_failure(
            out,
            "hung-peer cold session: MCP startup: invalid initialize response",
        );
    }

    #[test]
    fn bad_responses_and_failed_shutdown_reject_the_report() {
        let fixture = Fixture::new();
        let mut bad_init = initialize();
        bad_init["result"]["protocolVersion"] = json!("unsupported");
        fixture.run_failed_peer(json!({"reply": format!("{bad_init}\n")}), "initialize");

        for (pointer, invalid) in [
            ("/jsonrpc", json!("1.0")),
            ("/id", json!(3)),
            ("/result/tools", Value::Null),
        ] {
            let mut bad_list = listed();
            *bad_list.pointer_mut(pointer).unwrap() = invalid;
            fixture.run_failed_peer(
                json!({
                    "reply": format!("{}\n", initialize()),
                    "tools_reply": format!("{bad_list}\n"),
                }),
                "tools/list",
            );
        }
        let mut paginated = listed();
        paginated["result"]["nextCursor"] = json!("next");
        for (tools_reply, reason) in [
            (format!("{paginated}\n"), "tools/list"),
            ("{\n".to_owned(), "EOF while parsing an object"),
            ("x".repeat(1024 * 1024), "1 MiB"),
        ] {
            fixture.run_failed_peer(
                json!({
                    "reply": format!("{}\n", initialize()),
                    "tools_reply": tools_reply,
                }),
                reason,
            );
        }
        fixture.run_failed_peer(
            json!({
                "reply": format!("{}\n", initialize()),
                "tools_reply": format!("{}\n", listed()),
                "exit_code": 9,
            }),
            "server shutdown: server exited unsuccessfully",
        );
    }
}
