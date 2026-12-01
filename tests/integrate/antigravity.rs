use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Sandbox, absolute_path_string, canonical_path_string, find_check, proxenos_bin, read_json,
    try_file_symlink,
};

const INSTALL: &[&str] = &["integrate", "antigravity"];
const REMOVE: &[&str] = &["integrate", "antigravity", "--remove"];
const DOCTOR: &[&str] = &["doctor", "--json"];
const CLAUDE_INSTALL: &[&str] = &["integrate", "claude-code"];
const CLAUDE_REMOVE: &[&str] = &["integrate", "claude-code", "--remove"];
const CODEX_INSTALL: &[&str] = &["integrate", "codex"];
const CODEX_REMOVE: &[&str] = &["integrate", "codex", "--remove"];
const ARGS: [&str; 3] = ["mcp", "--client", "antigravity"];

fn command(sb: &Sandbox, args: &[&str]) -> Command {
    let mut cmd = sb.command(args);
    cmd.env_remove("CODEX_HOME");
    cmd
}

fn run(sb: &Sandbox, args: &[&str]) -> Output {
    command(sb, args).output().unwrap()
}

fn config_path(sb: &Sandbox) -> PathBuf {
    sb.home.join(".gemini/config/mcp_config.json")
}

fn cli_settings_path(sb: &Sandbox) -> PathBuf {
    sb.home.join(".gemini/antigravity-cli/settings.json")
}

fn backup_path(sb: &Sandbox) -> PathBuf {
    sb.state_dir()
        .join("integrate/backups/antigravity-mcp-config.json")
}

fn try_directory_link(target: &Path, link: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map(|()| true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => Ok(true),
            Err(error) if error.raw_os_error() == Some(1314) => {
                let status = Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .status()?;
                Ok(status.success())
            }
            Err(error) => Err(error),
        }
    }
}

fn unlink_directory_link(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return fs::remove_file(path);
    #[cfg(windows)]
    return fs::remove_dir(path);
}

fn write_config(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn assert_registered(path: &Path, binary: &Path) {
    let config = read_json(path);
    let server = &config["mcpServers"]["proxenos"];
    assert_eq!(server["command"], absolute_path_string(binary));
    assert_eq!(server["args"], json!(ARGS));
    assert_eq!(server.as_object().unwrap().len(), 2, "{config}");
}

#[track_caller]
fn assert_success(out: &Output) {
    assert!(
        out.status.success(),
        "process status: {}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn report(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap()
}

fn non_provider_checks(report: &Value) -> Vec<&str> {
    let names: Vec<_> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"cli.antigravity"));
    for name in &names {
        assert_eq!(
            names.iter().filter(|other| *other == name).count(),
            1,
            "duplicated check {name}"
        );
    }
    names
        .into_iter()
        .filter(|name| !name.starts_with("cli."))
        .collect()
}

fn assert_broken_registration(sb: &Sandbox) {
    let out = run(sb, DOCTOR);
    assert_eq!(out.status.code(), Some(1));
    let broken = report(&out);
    assert_eq!(
        find_check(&broken, "antigravity.registration")["status"],
        "fail"
    );
    let handshake = find_check(&broken, "antigravity.handshake");
    assert_eq!(handshake["status"], "fail");
    assert!(
        handshake["message"]
            .as_str()
            .unwrap()
            .contains("registration")
    );
}

#[test]
fn fresh_registration_round_trips_through_doctor_and_remove() {
    let sb = Sandbox::with_name(&format!("proxenos Antigravity árvíz {}", Uuid::new_v4()));
    let path = config_path(&sb);
    let install = run(&sb, INSTALL);
    assert_success(&install);
    let stdout = String::from_utf8_lossy(&install.stdout);
    assert!(
        stdout.contains("Integrated Proxenos with Antigravity.")
            && stdout.contains("permissions.allow")
            && stdout.contains("mcp(proxenos/*)"),
        "{stdout}"
    );
    assert!(!cli_settings_path(&sb).exists());
    assert_registered(&path, proxenos_bin());
    assert!(
        !sb.root.join("config/gemini").exists(),
        "XDG_CONFIG_HOME must not redirect ~/.gemini/config/mcp_config.json"
    );

    let written = fs::read(&path).unwrap();
    let manifest = read_json(&sb.manifest_path());
    assert_eq!(manifest["schema_version"], 1);
    assert_eq!(manifest["clients"]["antigravity"]["client"], "antigravity");
    assert!(manifest["clients"].get("claude-code").is_none());
    assert!(manifest["clients"].get("codex").is_none());

    let rerun = run(&sb, INSTALL);
    assert_success(&rerun);
    assert!(
        String::from_utf8_lossy(&rerun.stdout)
            .contains("Proxenos Antigravity integration is up to date.")
    );
    assert_eq!(fs::read(&path).unwrap(), written);
    assert_eq!(read_json(&sb.manifest_path()), manifest);

    assert_success(&run(&sb, CLAUDE_REMOVE));
    assert_success(&run(&sb, CODEX_REMOVE));
    assert_eq!(fs::read(&path).unwrap(), written);
    assert_eq!(read_json(&sb.manifest_path()), manifest);

    let out = run(&sb, DOCTOR);
    assert_success(&out);
    let doc = report(&out);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(
        non_provider_checks(&doc),
        [
            "antigravity.registration",
            "antigravity.permissions",
            "state_dir.permissions",
            "catalog.overlay",
            "antigravity.handshake"
        ]
    );
    assert_eq!(find_check(&doc, "antigravity.registration")["status"], "ok");
    assert_eq!(
        find_check(&doc, "antigravity.permissions")["status"],
        "warn"
    );
    let handshake = find_check(&doc, "antigravity.handshake");
    assert_eq!(handshake["status"], "ok");
    assert_eq!(handshake["details"]["args"], json!(ARGS));
    assert_eq!(handshake["details"]["server_name"], "proxenos");

    let text_doc = run(&sb, &["doctor"]);
    assert_success(&text_doc);
    let text = String::from_utf8_lossy(&text_doc.stdout);
    assert!(text.contains("[ok] antigravity.registration:"), "{text}");
    assert!(text.contains("[ok] antigravity.handshake:"), "{text}");

    let rm = run(&sb, REMOVE);
    assert_success(&rm);
    assert!(String::from_utf8_lossy(&rm.stdout).contains("Removed Proxenos Antigravity"));
    assert!(!path.exists());
    assert!(!sb.home.join(".gemini").exists());
    assert!(!sb.manifest_path().exists());

    let rm_again = run(&sb, REMOVE);
    assert_success(&rm_again);
    assert!(String::from_utf8_lossy(&rm_again.stdout).contains("nothing to remove"));
}

#[test]
fn remove_without_state_leaves_foreign_antigravity_registration_untouched() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    let original = r#"{"mcpServers":{"proxenos":{"command":"user-owned-launcher","args":[]}}}"#;
    write_config(&path, original);
    assert!(!sb.state_dir().exists());

    assert_success(&run(&sb, REMOVE));
    assert!(!sb.state_dir().exists());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn registration_preserves_unrelated_keys_order_mode_and_restores_backup() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    let original = concat!(
        "{",
        "\"other\":{\"nested\":true},",
        "\"mcpServers\":{",
        "\"iris\":{\"command\":\"keep-iris\",\"args\":[\"mcp\",\"--client\",\"antigravity\"]},",
        "\"sidecar\":{\"command\":\"keep-sidecar\"}",
        "}",
        "}"
    );
    write_config(&path, original);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    assert_success(&run(&sb, INSTALL));
    assert_registered(&path, proxenos_bin());
    assert_eq!(fs::read_to_string(backup_path(&sb)).unwrap(), original);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
    let installed = read_json(&path);
    let top_keys: Vec<_> = installed.as_object().unwrap().keys().collect();
    assert_eq!(top_keys, ["other", "mcpServers"]);
    let server_keys: Vec<_> = installed["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(server_keys, ["iris", "sidecar", "proxenos"]);

    assert_success(&run(&sb, REMOVE));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(!backup_path(&sb).exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    // Semantic removal preserves later user edits and keeps pre-existing mcpServers.
    assert_success(&run(&sb, INSTALL));
    let mut edited = read_json(&path);
    edited["userEdit"] = json!("keep-me");
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string_pretty(&edited).unwrap()),
    )
    .unwrap();
    assert_success(&run(&sb, REMOVE));
    let after = read_json(&path);
    assert_eq!(after["other"]["nested"], true);
    assert_eq!(after["userEdit"], "keep-me");
    assert_eq!(after["mcpServers"]["iris"]["command"], "keep-iris");
    assert_eq!(after["mcpServers"]["sidecar"]["command"], "keep-sidecar");
    assert!(after["mcpServers"].get("proxenos").is_none());
}

#[test]
fn semantic_remove_deletes_created_mcp_servers_container_when_empty() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    write_config(&path, "{\n  \"theme\": \"dark\"\n}\n");
    assert_success(&run(&sb, INSTALL));

    let mut edited = read_json(&path);
    edited["theme"] = json!("light");
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string_pretty(&edited).unwrap()),
    )
    .unwrap();
    assert_success(&run(&sb, REMOVE));
    assert_eq!(read_json(&path), json!({ "theme": "light" }));
}

#[test]
fn unowned_backup_is_preserved_and_prevents_taking_ownership() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    let backup = backup_path(&sb);
    let original = "{\n  \"keep\": true\n}\n";
    let foreign = "{\"foreignBackup\": true}\n";
    write_config(&path, original);
    write_config(&backup, foreign);

    let out = run(&sb, INSTALL);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Refusing to use existing backup"));
    assert_success(&run(&sb, REMOVE));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert_eq!(fs::read_to_string(&backup).unwrap(), foreign);
    assert!(!sb.manifest_path().exists());
}

#[test]
fn removing_registration_after_user_deletion_cleans_up_only_owned_state() {
    let original = "{\n  \"keep\": \"original\"\n}\n";
    for edited in [None, Some("{\n  \"keep\": \"edited\"\n}\n")] {
        let sb = Sandbox::new();
        let path = config_path(&sb);
        let backup = backup_path(&sb);
        write_config(&path, original);
        assert_success(&run(&sb, INSTALL));
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);

        if let Some(text) = edited {
            fs::write(&path, text).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert_success(&run(&sb, REMOVE));
        if let Some(text) = edited {
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        } else {
            assert!(!path.exists());
        }
        assert!(!backup.exists());
        assert!(!sb.manifest_path().exists());
    }
}

#[test]
fn refuses_foreign_like_for_like_and_changed_managed_registration() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    assert_success(&run(&sb, INSTALL));
    let generated = fs::read_to_string(&path).unwrap();
    assert_success(&run(&sb, REMOVE));
    write_config(&path, &generated);

    let foreign = run(&sb, INSTALL);
    assert_eq!(foreign.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&foreign.stderr).contains("proxenos"));
    assert_eq!(fs::read_to_string(&path).unwrap(), generated);
    assert!(!sb.manifest_path().exists());
    assert_success(&run(&sb, REMOVE));
    assert_eq!(fs::read_to_string(&path).unwrap(), generated);

    fs::remove_file(&path).unwrap();
    assert_success(&run(&sb, INSTALL));
    let manifest_before = fs::read(sb.manifest_path()).unwrap();

    let mut invalid_disabled = read_json(&path);
    invalid_disabled["mcpServers"]["proxenos"]["disabled"] = json!("yes");
    let mut with_env = read_json(&path);
    with_env["mcpServers"]["proxenos"]["env"] = json!({"DEBUG": "1"});
    let mut disabled_with_env = read_json(&path);
    disabled_with_env["mcpServers"]["proxenos"]["disabled"] = json!(false);
    disabled_with_env["mcpServers"]["proxenos"]["env"] = json!({"DEBUG": "1"});
    let mut changed_args = read_json(&path);
    changed_args["mcpServers"]["proxenos"]["args"] = json!(["mcp", "--client", "claude"]);
    let mut wrong_type = read_json(&path);
    wrong_type["mcpServers"]["proxenos"] = json!(42);

    for edited in [
        invalid_disabled,
        with_env,
        disabled_with_env,
        changed_args,
        wrong_type,
    ] {
        let text = format!("{}\n", serde_json::to_string_pretty(&edited).unwrap());
        fs::write(&path, &text).unwrap();
        for args in [INSTALL, REMOVE] {
            let out = run(&sb, args);
            assert_eq!(out.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&out.stderr).contains("modified after integrate"));
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            assert_eq!(fs::read(sb.manifest_path()).unwrap(), manifest_before);
        }
        assert_broken_registration(&sb);
    }
}

#[test]
fn healing_rerun_and_binary_relocation_update_registration() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    write_config(&path, "{\n  \"keep\": 1\n}\n");
    assert_success(&run(&sb, INSTALL));

    // Delete managed entry and edit another key -> rerun heals and clears byte restore digest.
    let mut edited = read_json(&path);
    edited["keep"] = json!(2);
    edited["mcpServers"]
        .as_object_mut()
        .unwrap()
        .shift_remove("proxenos");
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string_pretty(&edited).unwrap()),
    )
    .unwrap();

    let heal = run(&sb, INSTALL);
    assert_success(&heal);
    assert!(
        String::from_utf8_lossy(&heal.stdout).contains("Updated Proxenos Antigravity integration.")
    );
    let manifest = read_json(&sb.manifest_path());
    assert!(
        manifest["clients"]["antigravity"]
            .get("settings_written_sha256")
            .is_none(),
        "{manifest}"
    );

    // Move binary -> updates command, keeps original backup, and doctor warns on PATH mismatch.
    let moved = sb.hard_link_binary("moved/bin");
    let relocate = sb.command_for(&moved, INSTALL).output().unwrap();
    assert_success(&relocate);
    assert!(
        String::from_utf8_lossy(&relocate.stdout)
            .contains("Updated Proxenos Antigravity integration.")
    );
    assert_registered(&path, &moved);

    let mut mismatch_cmd = sb.command(DOCTOR);
    mismatch_cmd.env("PATH", proxenos_bin().parent().unwrap());
    let mismatch_out = mismatch_cmd.output().unwrap();
    assert_success(&mismatch_out);
    let mismatch = report(&mismatch_out);
    let reg = find_check(&mismatch, "antigravity.registration");
    assert_eq!(reg["status"], "warn", "{mismatch}");
    assert!(
        reg["message"]
            .as_str()
            .unwrap()
            .contains("proxenos integrate antigravity")
    );
    assert_eq!(
        find_check(&mismatch, "antigravity.handshake")["status"],
        "ok"
    );

    // Semantic remove preserves the user edit made prior to healing.
    assert_success(&run(&sb, REMOVE));
    assert_eq!(read_json(&path), json!({ "keep": 2 }));
    assert!(!backup_path(&sb).exists());
    assert!(!sb.manifest_path().exists());
}

#[test]
fn doctor_identifies_missing_malformed_and_tampered_config_and_usage_errors() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    assert_success(&run(&sb, INSTALL));
    let valid = fs::read_to_string(&path).unwrap();
    let manifest = fs::read(sb.manifest_path()).unwrap();

    fs::remove_file(&path).unwrap();
    assert_broken_registration(&sb);
    fs::create_dir(&path).unwrap();
    assert_broken_registration(&sb);
    fs::remove_dir(&path).unwrap();
    for invalid in [
        &b"{broken\n"[..],
        &b"[]\n"[..],
        &b"{\"mcpServers\": false}\n"[..],
    ] {
        fs::write(&path, invalid).unwrap();
        assert_broken_registration(&sb);
        for args in [INSTALL, REMOVE] {
            assert_eq!(run(&sb, args).status.code(), Some(1));
            assert_eq!(fs::read(&path).unwrap(), invalid);
            assert_eq!(fs::read(sb.manifest_path()).unwrap(), manifest);
        }
    }

    fs::write(&path, "{}\n").unwrap();
    assert_broken_registration(&sb);

    // Tampered manifest with non-antigravity args is refused everywhere.
    fs::write(&path, &valid).unwrap();
    let mut tampered = read_json(&sb.manifest_path());
    tampered["clients"]["antigravity"]["entries"]["args"] = json!(["mcp", "--client", "claude"]);
    let tampered_bytes = serde_json::to_vec_pretty(&tampered).unwrap();
    fs::write(sb.manifest_path(), &tampered_bytes).unwrap();
    assert_broken_registration(&sb);
    for args in [INSTALL, REMOVE] {
        let out = run(&sb, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("invalid command or arguments"));
        assert_eq!(fs::read_to_string(&path).unwrap(), valid);
        assert_eq!(fs::read(sb.manifest_path()).unwrap(), tampered_bytes);
    }

    // Malformed client record is refused cleanly.
    let mut malformed: Value = serde_json::from_slice(&manifest).unwrap();
    malformed["clients"]["antigravity"]["settings_path"] = Value::Bool(false);
    let malformed_bytes = serde_json::to_vec(&malformed).unwrap();
    fs::write(sb.manifest_path(), &malformed_bytes).unwrap();
    for args in [INSTALL, REMOVE] {
        let out = run(&sb, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("Could not parse Antigravity integration record")
        );
    }

    // Restore valid manifest, then delete and replace registered binary.
    fs::write(sb.manifest_path(), &manifest).unwrap();
    let ephemeral = sb.hard_link_binary("ephemeral-bin");
    assert_success(&sb.command_for(&ephemeral, INSTALL).output().unwrap());
    fs::remove_file(&ephemeral).unwrap();
    assert_broken_registration(&sb);
    fs::write(&ephemeral, []).unwrap();
    let broken_bin = run(&sb, DOCTOR);
    assert_eq!(broken_bin.status.code(), Some(1));
    let broken_report = report(&broken_bin);
    assert_eq!(
        find_check(&broken_report, "antigravity.registration")["status"],
        "ok"
    );
    assert_eq!(
        find_check(&broken_report, "antigravity.handshake")["status"],
        "fail"
    );

    // Invalid CLI flags exit with usage code 2.
    let bad_cli = run(&sb, &["integrate", "antigravity", "--unknown"]);
    assert_eq!(bad_cli.status.code(), Some(2));
    assert!(bad_cli.stdout.is_empty());
    assert!(!bad_cli.stderr.is_empty());

    // Unset HOME/USERPROFILE fails cleanly.
    for args in [INSTALL, REMOVE] {
        let missing_home = command(&sb, args)
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .output()
            .unwrap();
        assert_eq!(missing_home.status.code(), Some(1));
    }
}

#[test]
fn antigravity_config_symlink_is_preserved_and_dangling_or_retargeted_refused() {
    let sb = Sandbox::new();
    let path = config_path(&sb);
    let target = sb.root.join("mcp_config_target.json");
    let other = sb.root.join("other_mcp_config.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = "{\n  \"theme\": \"keep\"\n}\n";
    fs::write(&target, original).unwrap();
    fs::write(&other, "{\n  \"theme\": \"other\"\n}\n").unwrap();
    if !try_file_symlink(&target, &path).unwrap() {
        return;
    }

    assert_success(&run(&sb, INSTALL));
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_registered(&target, proxenos_bin());

    // Missing symlink refuses rerun, remove, and doctor.
    fs::remove_file(&path).unwrap();
    let registered = fs::read(&target).unwrap();
    let manifest = fs::read(sb.manifest_path()).unwrap();
    for args in [INSTALL, REMOVE] {
        let out = run(&sb, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("settings symlink is missing"));
        assert!(!path.exists());
        assert_eq!(fs::read(&target).unwrap(), registered);
        assert_eq!(fs::read(sb.manifest_path()).unwrap(), manifest);
    }
    assert_broken_registration(&sb);

    // Retargeted symlink refuses rerun, remove, and doctor.
    assert!(try_file_symlink(&other, &path).unwrap());
    for args in [INSTALL, REMOVE] {
        let out = run(&sb, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("symlink target changed"));
    }
    assert_eq!(
        fs::read_to_string(&other).unwrap(),
        "{\n  \"theme\": \"other\"\n}\n"
    );
    assert_broken_registration(&sb);

    // Restoring original symlink allows clean remove.
    fs::remove_file(&path).unwrap();
    assert!(try_file_symlink(&target, &path).unwrap());
    assert_success(&run(&sb, REMOVE));
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&target).unwrap(), original);

    // Dangling symlink is refused without creating state.
    let sb_dangling = Sandbox::new();
    let dangling_path = config_path(&sb_dangling);
    fs::create_dir_all(dangling_path.parent().unwrap()).unwrap();
    assert!(try_file_symlink(&sb_dangling.root.join("missing.json"), &dangling_path).unwrap());
    let dangling = run(&sb_dangling, INSTALL);
    assert_eq!(dangling.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&dangling.stderr).contains("cannot be resolved"));
    assert!(!sb_dangling.manifest_path().exists());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn changed_settings_path_under_same_state_dir_is_refused() {
    let sb = Sandbox::new();
    let shared_state = sb.root.join("shared-state");
    let h1 = sb.root.join("h1");
    let h2 = sb.root.join("h2");
    let p1 = h1.join(".gemini/config/mcp_config.json");
    let p2 = h2.join(".gemini/config/mcp_config.json");
    write_config(&p1, "{\n  \"home\": 1\n}\n");
    write_config(&p2, "{\n  \"home\": 2\n}\n");

    let run_home = |home: &Path, args: &[&str]| {
        let mut cmd = command(&sb, args);
        cmd.env("HOME", home).env("USERPROFILE", home);
        #[cfg(all(unix, not(target_os = "macos")))]
        cmd.env("XDG_STATE_HOME", &shared_state);
        #[cfg(windows)]
        cmd.env("LOCALAPPDATA", &shared_state);
        cmd.output().unwrap()
    };

    assert_success(&run_home(&h1, INSTALL));
    for args in [INSTALL, REMOVE] {
        let out = run_home(&h2, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("settings path changed"));
    }
    assert_eq!(run_home(&h2, DOCTOR).status.code(), Some(1));
    assert_eq!(fs::read_to_string(&p2).unwrap(), "{\n  \"home\": 2\n}\n");
    assert_success(&run_home(&h1, REMOVE));
    assert_eq!(fs::read_to_string(&p1).unwrap(), "{\n  \"home\": 1\n}\n");
}

#[test]
fn all_three_clients_coexist_in_manifest_doctor_and_concurrent_operations() {
    let sb = Sandbox::new();
    assert_success(&run(&sb, CLAUDE_INSTALL));
    assert_success(&run(&sb, CODEX_INSTALL));
    assert_success(&run(&sb, INSTALL));

    let manifest = read_json(&sb.manifest_path());
    assert!(manifest["clients"]["claude-code"].is_object());
    assert!(manifest["clients"]["codex"].is_object());
    assert!(manifest["clients"]["antigravity"].is_object());
    assert_registered(&config_path(&sb), proxenos_bin());

    let doc_out = run(&sb, DOCTOR);
    assert_success(&doc_out);
    let doc = report(&doc_out);
    assert_eq!(
        non_provider_checks(&doc),
        [
            "claude-code.registration",
            "codex.registration",
            "antigravity.registration",
            "antigravity.permissions",
            "state_dir.permissions",
            "catalog.overlay",
            "claude-code.handshake",
            "codex.handshake",
            "antigravity.handshake"
        ]
    );

    // Concurrent install and remove across all three clients.
    let sb2 = Sandbox::new();
    let launch = |args: &[&str]| {
        command(&sb2, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = [
        launch(CLAUDE_INSTALL),
        launch(CODEX_INSTALL),
        launch(INSTALL),
    ];
    for child in children {
        assert_success(&child.wait_with_output().unwrap());
    }
    let manifest2 = read_json(&sb2.manifest_path());
    assert!(manifest2["clients"]["claude-code"].is_object());
    assert!(manifest2["clients"]["codex"].is_object());
    assert!(manifest2["clients"]["antigravity"].is_object());

    let removals = [launch(CLAUDE_REMOVE), launch(CODEX_REMOVE), launch(REMOVE)];
    for child in removals {
        assert_success(&child.wait_with_output().unwrap());
    }
    assert!(!sb2.manifest_path().exists());
    assert!(!sb2.state_dir().exists());
    assert!(!config_path(&sb2).exists());
}

#[test]
fn shared_backup_and_custom_settings_directories_survive_until_last_client_removed() {
    // 1. Shared backups directory across codex and antigravity.
    let sb = Sandbox::new();
    let agy_cfg = config_path(&sb);
    let codex_cfg = sb.home.join(".codex/config.toml");
    write_config(&agy_cfg, "{\n  \"keep\": true\n}\n");
    write_config(&codex_cfg, "model = 'keep'\n");
    assert_success(&run(&sb, CODEX_INSTALL));
    assert_success(&run(&sb, INSTALL));
    assert_success(&run(&sb, CODEX_REMOVE));
    assert!(backup_path(&sb).is_file());
    assert_success(&run(&sb, REMOVE));
    assert!(!sb.state_dir().exists());

    // 2. Shared settings directory when antigravity runs first and claude-code shares ~/.gemini/config.
    for remove_agy_first in [true, false] {
        let sb2 = Sandbox::new();
        let shared_dir = config_path(&sb2).parent().unwrap().to_path_buf();
        let invoke_claude_here = |args: &[&str]| {
            command(&sb2, args)
                .env("CLAUDE_CONFIG_DIR", &shared_dir)
                .output()
                .unwrap()
        };
        assert_success(&run(&sb2, INSTALL));
        assert_success(&invoke_claude_here(CLAUDE_INSTALL));
        if remove_agy_first {
            assert_success(&run(&sb2, REMOVE));
            assert!(shared_dir.is_dir());
            assert_success(&invoke_claude_here(CLAUDE_REMOVE));
        } else {
            assert_success(&invoke_claude_here(CLAUDE_REMOVE));
            assert!(shared_dir.is_dir());
            assert_success(&run(&sb2, REMOVE));
        }
        assert!(!shared_dir.exists());
        assert!(!sb2.home.join(".gemini").exists());
        assert!(!sb2.manifest_path().exists());
    }

    // 3. Shared settings directory when claude-code installs first using mixed separators and
    // antigravity shares the directory second.
    let sb3 = Sandbox::new();
    let shared_dir3 = config_path(&sb3).parent().unwrap().to_path_buf();
    let invoke_claude3 = |args: &[&str]| {
        command(&sb3, args)
            .env("CLAUDE_CONFIG_DIR", &shared_dir3)
            .output()
            .unwrap()
    };
    assert_success(&invoke_claude3(CLAUDE_INSTALL));
    assert_success(&run(&sb3, INSTALL));
    assert_success(&invoke_claude3(CLAUDE_REMOVE));
    assert!(shared_dir3.is_dir());
    assert_success(&run(&sb3, REMOVE));
    assert!(!shared_dir3.exists());
    assert!(!sb3.manifest_path().exists());
}

#[cfg(feature = "test-tools")]
#[test]
fn pending_antigravity_install_and_relocation_recover_on_rerun_and_remove() {
    for retry in [true, false] {
        let sb = Sandbox::new();
        let path = config_path(&sb);
        let original = "{\n  \"keep\": true\n}\n";
        write_config(&path, original);
        let failed = command(&sb, INSTALL)
            .env("PROXENOS_TEST_FAIL_FINAL_MANIFEST", "1")
            .output()
            .unwrap();
        assert_eq!(failed.status.code(), Some(1));
        assert_eq!(
            read_json(&sb.manifest_path())["clients"]["antigravity"]["pending"],
            true
        );
        assert_registered(&path, proxenos_bin());
        assert_broken_registration(&sb);

        if retry {
            assert_success(&run(&sb, INSTALL));
            assert!(
                read_json(&sb.manifest_path())["clients"]["antigravity"]
                    .get("pending")
                    .is_none()
            );
            assert_success(&run(&sb, DOCTOR));
        }
        assert_success(&run(&sb, REMOVE));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!sb.manifest_path().exists());
    }

    // Pending backup recovery when backup was removed before retry.
    let sb = Sandbox::new();
    let path = config_path(&sb);
    let backup = backup_path(&sb);
    let original = "{\n  \"keep\": \"backup\"\n}\n";
    write_config(&path, original);
    let failed = command(&sb, INSTALL)
        .env("PROXENOS_TEST_FAIL_FINAL_MANIFEST", "1")
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    fs::write(&path, original).unwrap();
    fs::remove_file(&backup).unwrap();
    assert_success(&run(&sb, INSTALL));
    assert_registered(&path, proxenos_bin());
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert_success(&run(&sb, REMOVE));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    // Pending binary relocation recovery when config still holds the previous command.
    let sb2 = Sandbox::new();
    let path2 = config_path(&sb2);
    let moved = sb2.hard_link_binary("new proxenos ü");
    assert_success(&run(&sb2, INSTALL));
    let original2 = fs::read(&path2).unwrap();
    let failed_reloc = sb2
        .command_for(&moved, INSTALL)
        .env("PROXENOS_TEST_FAIL_FINAL_MANIFEST", "1")
        .output()
        .unwrap();
    assert_eq!(failed_reloc.status.code(), Some(1));
    assert_registered(&path2, &moved);
    fs::write(&path2, original2).unwrap();
    assert_success(&sb2.command_for(&moved, INSTALL).output().unwrap());
    assert_registered(&path2, &moved);
    assert_success(&run(&sb2, DOCTOR));
    assert_success(&run(&sb2, REMOVE));
    assert!(!path2.exists());
}

#[cfg(feature = "test-tools")]
#[test]
fn antigravity_handshake_excludes_its_own_provider_while_doctor_probes_agy() {
    let sb = Sandbox::new();
    let bin_dir = sb.root.join("stub-bin");
    fs::create_dir(&bin_dir).unwrap();
    let stub = env!("CARGO_BIN_EXE_proxenos-stub");
    for name in ["agy", "codex"] {
        fs::hard_link(
            stub,
            bin_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    fs::write(
        sb.root.join("agy.version"),
        json!({"stdout": "1.5.21\n"}).to_string(),
    )
    .unwrap();
    fs::write(
        sb.root.join("codex.version"),
        json!({"stdout": "codex 0.172.0\n"}).to_string(),
    )
    .unwrap();
    assert_success(&run(&sb, INSTALL));

    let out = command(&sb, DOCTOR)
        .env("PATH", &bin_dir)
        .env("PROXENOS_STUB_DIR", &sb.root)
        .output()
        .unwrap();
    assert_success(&out);
    let doc = report(&out);
    assert_eq!(find_check(&doc, "cli.antigravity")["status"], "ok");
    assert_eq!(
        find_check(&doc, "cli.antigravity")["details"]["version"],
        "1.5.21"
    );
    let handshake = find_check(&doc, "antigravity.handshake");
    assert_eq!(handshake["status"], "ok");
    let tools = handshake["details"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool == "codex"));
    assert!(tools.iter().any(|tool| tool == "codex-reply"));
    assert!(
        tools
            .iter()
            .all(|tool| tool != "antigravity" && tool != "antigravity-reply"),
        "{tools:?}"
    );

    // Also verify cli.antigravity failure when stub agy fails --version.
    fs::write(
        sb.root.join("agy.version"),
        json!({"code": 1, "stderr": "broken agy"}).to_string(),
    )
    .unwrap();
    let fail_out = command(&sb, DOCTOR)
        .env("PATH", &bin_dir)
        .env("PROXENOS_STUB_DIR", &sb.root)
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(1));
    let fail_doc = report(&fail_out);
    assert_eq!(find_check(&fail_doc, "cli.antigravity")["status"], "fail");
    assert_eq!(
        find_check(&fail_doc, "antigravity.handshake")["status"],
        "ok"
    );
}

#[test]
fn parent_directory_link_is_bound_and_retargeted_or_dangling_parent_refused() {
    // 1. Aliased HOME before ~/.gemini exists binds the resolved home directory cleanly.
    let sb_alias = Sandbox::new();
    let home_alias = sb_alias.root.join("home-alias");
    if !try_directory_link(&sb_alias.home, &home_alias).unwrap() {
        return;
    }
    let invoke_alias = |home: &Path, args: &[&str]| {
        command(&sb_alias, args)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .output()
            .unwrap()
    };
    let expected_cfg = config_path(&sb_alias);
    assert!(!expected_cfg.parent().unwrap().exists());
    assert_success(&invoke_alias(&home_alias, INSTALL));
    assert_registered(&expected_cfg, proxenos_bin());
    let manifest_after_alias = read_json(&sb_alias.manifest_path());
    assert_eq!(
        manifest_after_alias["clients"]["antigravity"]["settings_path"],
        canonical_path_string(&expected_cfg)
    );
    assert_success(&invoke_alias(&sb_alias.home, INSTALL));
    assert_eq!(read_json(&sb_alias.manifest_path()), manifest_after_alias);
    assert_success(&invoke_alias(&home_alias, DOCTOR));
    assert_success(&invoke_alias(&home_alias, REMOVE));
    assert!(!sb_alias.home.join(".gemini").exists());
    assert!(fs::symlink_metadata(&home_alias).is_ok());

    // 2. Linked ~/.gemini/config binds to target directory and refuses retargeting even with
    // identical config contents.
    let sb = Sandbox::new();
    let gemini_dir = sb.home.join(".gemini");
    let link = gemini_dir.join("config");
    let dir_a = sb.root.join("dir-a");
    let dir_b = sb.root.join("dir-b");
    let cfg_a = dir_a.join("mcp_config.json");
    let cfg_b = dir_b.join("mcp_config.json");
    let original = "{\n  \"theme\": \"keep\"\n}\n";
    write_config(&cfg_a, original);
    fs::create_dir(&dir_b).unwrap();
    fs::create_dir_all(&gemini_dir).unwrap();
    assert!(try_directory_link(&dir_a, &link).unwrap());

    assert_success(&run(&sb, INSTALL));
    assert_registered(&cfg_a, proxenos_bin());
    assert_eq!(
        read_json(&sb.manifest_path())["clients"]["antigravity"]["settings_path"],
        canonical_path_string(&cfg_a)
    );
    assert_success(&run(&sb, DOCTOR));
    let registered = fs::read(&cfg_a).unwrap();
    let manifest = fs::read(sb.manifest_path()).unwrap();
    fs::write(&cfg_b, &registered).unwrap();

    unlink_directory_link(&link).unwrap();
    assert!(try_directory_link(&dir_b, &link).unwrap());
    for args in [INSTALL, REMOVE] {
        let out = run(&sb, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("settings path changed"));
    }
    assert_broken_registration(&sb);
    assert_eq!(fs::read(&cfg_a).unwrap(), registered);
    assert_eq!(fs::read(&cfg_b).unwrap(), registered);
    assert_eq!(fs::read(sb.manifest_path()).unwrap(), manifest);

    unlink_directory_link(&link).unwrap();
    assert!(try_directory_link(&dir_a, &link).unwrap());
    assert_success(&run(&sb, REMOVE));
    assert_eq!(fs::read_to_string(&cfg_a).unwrap(), original);
    assert_eq!(fs::read(&cfg_b).unwrap(), registered);
    assert_eq!(
        fs::canonicalize(&link).unwrap(),
        fs::canonicalize(&dir_a).unwrap()
    );

    // 3. Dangling parent link and non-directory ancestor are refused without creating state.
    let sb_dangling = Sandbox::new();
    let gone = sb_dangling.root.join("gone-dir");
    fs::create_dir(&gone).unwrap();
    fs::create_dir_all(sb_dangling.home.join(".gemini")).unwrap();
    let dangling_link = sb_dangling.home.join(".gemini/config");
    assert!(try_directory_link(&gone, &dangling_link).unwrap());
    fs::remove_dir(&gone).unwrap();
    let dangling = run(&sb_dangling, INSTALL);
    assert_eq!(dangling.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&dangling.stderr)
            .contains("Cannot resolve Antigravity MCP configuration")
    );
    assert!(!sb_dangling.manifest_path().exists());

    let sb_file = Sandbox::new();
    fs::write(sb_file.home.join(".gemini"), "not-a-directory").unwrap();
    let file_parent = run(&sb_file, INSTALL);
    assert_eq!(file_parent.status.code(), Some(1));
    let file_parent_stderr = String::from_utf8_lossy(&file_parent.stderr);
    assert!(
        file_parent_stderr.contains("Antigravity MCP configuration path")
            && file_parent_stderr.contains("is not a directory."),
        "{file_parent_stderr}"
    );
    assert!(!sb_file.manifest_path().exists());
}

#[test]
fn refuses_non_strict_json_duplicate_keys_and_non_roundtripping_numbers() {
    // 1. Legacy ~/.gemini/antigravity/mcp_config.json is never read or modified.
    let sb_legacy = Sandbox::new();
    let legacy = sb_legacy.home.join(".gemini/antigravity/mcp_config.json");
    write_config(&legacy, "{broken legacy jsonc // ignored\n");
    assert_success(&run(&sb_legacy, INSTALL));
    assert_registered(&config_path(&sb_legacy), proxenos_bin());
    assert_success(&run(&sb_legacy, DOCTOR));
    assert_eq!(
        fs::read_to_string(&legacy).unwrap(),
        "{broken legacy jsonc // ignored\n"
    );
    assert_success(&run(&sb_legacy, REMOVE));

    // 2. JSONC comments, trailing commas, UTF-8 BOM, duplicate keys, and non-round-tripping
    // numbers are refused before any write on install.
    let strict_cases = [
        ("\u{feff}{\"theme\":\"dark\"}\n", "strict JSON"),
        (
            "{\n  // line comment\n  \"theme\": \"dark\"\n}\n",
            "strict JSON",
        ),
        (
            "{\n  /* block comment */\n  \"theme\": \"dark\"\n}\n",
            "strict JSON",
        ),
        ("{\n  \"theme\": \"dark\",\n}\n", "strict JSON"),
        (
            r#"{"mcpServers":{"proxenos":{"command":"/foreign","args":[]},"proxenos":{"command":"/other","args":[]}}}"#,
            "duplicate JSON key",
        ),
        (
            r#"{"mcpServers":{"\u0070roxenos":{"command":"/foreign","args":[]},"proxenos":{"command":"/other","args":[]}}}"#,
            "duplicate JSON key",
        ),
        (
            r#"{"other":{"dup":1,"dup":2},"mcpServers":{}}"#,
            "duplicate JSON key",
        ),
        (
            r#"{"big":18446744073709551616}"#,
            "cannot be preserved losslessly",
        ),
        (
            r#"{"neg":-9223372036854775809}"#,
            "cannot be preserved losslessly",
        ),
        (
            r#"{"prec":9007199254740993.0}"#,
            "cannot be preserved losslessly",
        ),
        (
            r#"{"frac":0.1234567890123456789}"#,
            "cannot be preserved losslessly",
        ),
        (r#"{"tiny":1e-400}"#, "cannot be preserved losslessly"),
        (r#"{"negzero":-0}"#, "cannot be preserved losslessly"),
    ];
    for (body, needle) in strict_cases {
        let sb = Sandbox::new();
        let path = config_path(&sb);
        write_config(&path, body);
        let out = run(&sb, INSTALL);
        assert_eq!(out.status.code(), Some(1), "case: {body}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(needle),
            "case: {body}, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), body);
        assert!(!sb.manifest_path().exists());
        assert!(!backup_path(&sb).exists());
    }

    // 3. Same non-strict/lossy payloads are refused on --remove, install rerun, and doctor.
    let sb_rm = Sandbox::new();
    let path_rm = config_path(&sb_rm);
    write_config(&path_rm, "{\n  \"keep\": \"orig\"\n}\n");
    assert_success(&run(&sb_rm, INSTALL));
    let valid_installed = fs::read_to_string(&path_rm).unwrap();
    let manifest_before = fs::read(sb_rm.manifest_path()).unwrap();
    let bin_json = json!(absolute_path_string(proxenos_bin())).to_string();
    let args_json = json!(ARGS).to_string();

    let remove_cases = [
        format!(
            "\u{feff}{{\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}}}"
        ),
        format!(
            "{{\n  // comment\n  \"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}\n}}\n"
        ),
        format!(
            "{{\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}},\"proxenos\":{{\"command\":\"/other\",\"args\":[]}}}}}}"
        ),
        format!(
            "{{\"mcpServers\":{{\"\\u0070roxenos\":{{\"command\":{bin_json},\"args\":{args_json}}},\"proxenos\":{{\"command\":\"/other\",\"args\":[]}}}}}}"
        ),
        format!(
            "{{\"other\":{{\"a\":1,\"a\":2}},\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}}}"
        ),
        format!(
            "{{\"big\":18446744073709551616,\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}}}"
        ),
        format!(
            "{{\"frac\":0.1234567890123456789,\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}}}"
        ),
        format!(
            "{{\"tiny\":1e-400,\"mcpServers\":{{\"proxenos\":{{\"command\":{bin_json},\"args\":{args_json}}}}}}}"
        ),
    ];
    for body in &remove_cases {
        fs::write(&path_rm, body).unwrap();
        for args in [REMOVE, INSTALL] {
            let out = run(&sb_rm, args);
            assert_eq!(out.status.code(), Some(1), "args: {args:?}, body: {body}");
            assert_eq!(fs::read_to_string(&path_rm).unwrap(), *body);
            assert_eq!(fs::read(sb_rm.manifest_path()).unwrap(), manifest_before);
            assert_eq!(
                fs::read_to_string(backup_path(&sb_rm)).unwrap(),
                "{\n  \"keep\": \"orig\"\n}\n"
            );
        }
        assert_broken_registration(&sb_rm);
    }
    fs::write(&path_rm, &valid_installed).unwrap();
    assert_success(&run(&sb_rm, REMOVE));

    // 4. Valid lossless edge values (empty object/array, literals, escapes, exact ints/floats)
    // round-trip cleanly across install, doctor, and semantic remove.
    let sb_ok = Sandbox::new();
    let path_ok = config_path(&sb_ok);
    let edge_valid = concat!(
        "{",
        "\"empty_obj\":{},",
        "\"empty_arr\":[],",
        "\"vals\":[true,false,null,\"escaped\\\"quote\",0,0.0,-5,3.5,1.0,1e2,18446744073709551615,-9223372036854775808,-3.5,-1.5e-2],",
        "\"keep\":\"before\"",
        "}"
    );
    write_config(&path_ok, edge_valid);
    assert_success(&run(&sb_ok, INSTALL));
    assert_success(&run(&sb_ok, DOCTOR));
    let mut edited = read_json(&path_ok);
    edited["keep"] = json!("after");
    fs::write(
        &path_ok,
        format!("{}\n", serde_json::to_string_pretty(&edited).unwrap()),
    )
    .unwrap();
    assert_success(&run(&sb_ok, REMOVE));
    let remaining = read_json(&path_ok);
    assert_eq!(remaining["keep"], "after");
    assert_eq!(remaining["empty_obj"], json!({}));
    assert_eq!(remaining["empty_arr"], json!([]));
    assert_eq!(remaining["vals"][0], true);
    assert_eq!(remaining["vals"][1], false);
    assert!(remaining["vals"][2].is_null());
    assert_eq!(remaining["vals"][3], "escaped\"quote");
    assert_eq!(remaining["vals"][10], json!(u64::MAX));
    assert_eq!(remaining["vals"][11], json!(i64::MIN));
    assert_eq!(remaining["vals"][12], json!(-3.5));
    assert_eq!(remaining["vals"][13], json!(-0.015));
}

#[test]
fn disabled_false_is_owned_and_disabled_true_allows_remove_while_doctor_and_install_refuse() {
    // 1. Foreign entry with disabled: false and no manifest is still refused.
    let sb_foreign = Sandbox::new();
    let path_foreign = config_path(&sb_foreign);
    let foreign_body = json!({
        "mcpServers": {
            "proxenos": {
                "command": absolute_path_string(proxenos_bin()),
                "args": ARGS,
                "disabled": false
            }
        }
    });
    write_config(
        &path_foreign,
        &format!("{}\n", serde_json::to_string_pretty(&foreign_body).unwrap()),
    );
    let foreign_out = run(&sb_foreign, INSTALL);
    assert_eq!(foreign_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&foreign_out.stderr).contains("was not written by proxenos"));
    assert!(!sb_foreign.manifest_path().exists());

    // 2. Owned entry with disabled: false (agy mcp enable proxenos) is owned across install,
    // relocation, doctor, and remove.
    let sb = Sandbox::new();
    let path = config_path(&sb);
    assert_success(&run(&sb, INSTALL));
    let mut enabled = read_json(&path);
    enabled["mcpServers"]["proxenos"]["disabled"] = json!(false);
    let enabled_text = format!("{}\n", serde_json::to_string_pretty(&enabled).unwrap());
    fs::write(&path, &enabled_text).unwrap();

    let rerun = run(&sb, INSTALL);
    assert_success(&rerun);
    assert!(
        String::from_utf8_lossy(&rerun.stdout)
            .contains("Proxenos Antigravity integration is up to date.")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), enabled_text);
    assert_success(&run(&sb, DOCTOR));

    let moved = sb.hard_link_binary("moved-disabled-false");
    #[cfg(feature = "test-tools")]
    {
        let failed_reloc = sb
            .command_for(&moved, INSTALL)
            .env("PROXENOS_TEST_FAIL_FINAL_MANIFEST", "1")
            .output()
            .unwrap();
        assert_eq!(failed_reloc.status.code(), Some(1));
        fs::write(&path, &enabled_text).unwrap();
    }
    assert_success(&sb.command_for(&moved, INSTALL).output().unwrap());
    assert_registered(&path, &moved);
    assert_success(&run(&sb, REMOVE));
    assert!(!path.exists());
    assert!(!sb.manifest_path().exists());

    // 3. Owned entry with disabled: true (agy mcp disable proxenos) causes install and doctor
    // (distinct "disabled" failure) to refuse, while --remove removes it cleanly.
    for pre_existing in [false, true] {
        let sb_dis = Sandbox::new();
        let path_dis = config_path(&sb_dis);
        let original = "{\n  \"theme\": \"dark\"\n}\n";
        if pre_existing {
            write_config(&path_dis, original);
        }
        assert_success(&run(&sb_dis, INSTALL));
        let mut disabled = read_json(&path_dis);
        disabled["mcpServers"]["proxenos"]["disabled"] = json!(true);
        let disabled_text = format!("{}\n", serde_json::to_string_pretty(&disabled).unwrap());
        fs::write(&path_dis, &disabled_text).unwrap();
        let manifest_before = fs::read(sb_dis.manifest_path()).unwrap();

        let install_refused = run(&sb_dis, INSTALL);
        assert_eq!(install_refused.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&install_refused.stderr).contains("disabled"),
            "{}",
            String::from_utf8_lossy(&install_refused.stderr)
        );
        assert_eq!(fs::read_to_string(&path_dis).unwrap(), disabled_text);
        assert_eq!(fs::read(sb_dis.manifest_path()).unwrap(), manifest_before);

        let doc_out = run(&sb_dis, DOCTOR);
        assert_eq!(doc_out.status.code(), Some(1));
        let doc = report(&doc_out);
        let reg = find_check(&doc, "antigravity.registration");
        assert_eq!(reg["status"], "fail");
        let reg_msg = reg["message"].as_str().unwrap();
        assert!(
            reg_msg.contains("disabled") && !reg_msg.contains("modified after integrate"),
            "{reg}"
        );
        assert_eq!(find_check(&doc, "antigravity.handshake")["status"], "fail");

        assert_success(&run(&sb_dis, REMOVE));
        assert!(!sb_dis.manifest_path().exists());
        if pre_existing {
            assert_eq!(read_json(&path_dis), json!({ "theme": "dark" }));
        } else {
            assert!(!path_dis.exists());
            assert!(!sb_dis.home.join(".gemini").exists());
        }
    }
}

#[test]
fn antigravity_cli_permissions_check_warns_without_failing_and_never_exposes_contents() {
    let sb = Sandbox::new();
    let settings = cli_settings_path(&sb);

    // 1. Missing settings file -> install prints hint, doctor warns without failing or creating it.
    let install_missing = run(&sb, INSTALL);
    assert_success(&install_missing);
    let install_stdout = String::from_utf8_lossy(&install_missing.stdout);
    assert!(
        install_stdout.contains("permissions.allow")
            && install_stdout.contains("mcp(proxenos/*)")
            && install_stdout.contains("auto-denied")
            && install_stdout.contains("headless mode cannot prompt")
            && install_stdout.contains("exit 0")
            && install_stdout.contains("status SUCCESS"),
        "{install_stdout}"
    );
    assert!(!settings.exists());

    let doc_missing = run(&sb, DOCTOR);
    assert_success(&doc_missing);
    let rep_missing = report(&doc_missing);
    assert_eq!(rep_missing["ok"], true);
    let perm_missing = find_check(&rep_missing, "antigravity.permissions");
    assert_eq!(perm_missing["status"], "warn");
    let msg_missing = perm_missing["message"].as_str().unwrap();
    assert!(
        msg_missing.contains("auto-denied")
            && msg_missing.contains("headless mode cannot prompt")
            && msg_missing.contains("exit 0")
            && msg_missing.contains("status SUCCESS")
            && msg_missing.contains("mcp(proxenos/*)"),
        "{perm_missing}"
    );
    assert!(!settings.exists());

    // 2. Malformed JSON, JSON lacking matching rule, directory at path, and >1 MiB file all warn,
    // never fail, and never print settings contents.
    let secret = "SECRET-DO-NOT-PRINT-IN-DOCTOR";
    write_config(&settings, &format!("{{broken {secret}"));
    let doc_malformed = run(&sb, DOCTOR);
    assert_success(&doc_malformed);
    let rep_malformed = report(&doc_malformed);
    assert_eq!(
        find_check(&rep_malformed, "antigravity.permissions")["status"],
        "warn"
    );
    assert!(!String::from_utf8_lossy(&doc_malformed.stdout).contains(secret));
    assert!(!String::from_utf8_lossy(&doc_malformed.stderr).contains(secret));

    write_config(
        &settings,
        &json!({
            "secret": secret,
            "permissions": {
                "allow": ["mcp(other/*)", 123]
            }
        })
        .to_string(),
    );
    let doc_no_rule = run(&sb, DOCTOR);
    assert_success(&doc_no_rule);
    let rep_no_rule = report(&doc_no_rule);
    assert_eq!(
        find_check(&rep_no_rule, "antigravity.permissions")["status"],
        "warn"
    );
    let no_rule_stdout = String::from_utf8_lossy(&doc_no_rule.stdout);
    assert!(!no_rule_stdout.contains(secret));
    assert!(!no_rule_stdout.contains("mcp(other/*)"));

    let oversized = format!("{{\"pad\":\"{}\"}}", "x".repeat(1024 * 1024 + 32));
    write_config(&settings, &oversized);
    let doc_oversized = run(&sb, DOCTOR);
    assert_success(&doc_oversized);
    assert_eq!(
        find_check(&report(&doc_oversized), "antigravity.permissions")["status"],
        "warn"
    );
    assert!(!String::from_utf8_lossy(&doc_oversized.stdout).contains("xxxx"));

    fs::remove_file(&settings).unwrap();
    fs::create_dir(&settings).unwrap();
    let doc_dir = run(&sb, DOCTOR);
    assert_success(&doc_dir);
    assert_eq!(
        find_check(&report(&doc_dir), "antigravity.permissions")["status"],
        "warn"
    );
    fs::remove_dir(&settings).unwrap();

    #[cfg(not(target_os = "macos"))]
    {
        let mut missing_home_cmd = command(&sb, DOCTOR);
        missing_home_cmd
            .env_remove("HOME")
            .env_remove("USERPROFILE");
        #[cfg(all(unix, not(target_os = "macos")))]
        missing_home_cmd.env("XDG_STATE_HOME", sb.state_dir().parent().unwrap());
        let missing_home_out = missing_home_cmd.output().unwrap();
        assert_eq!(missing_home_out.status.code(), Some(1));
        assert_eq!(
            find_check(&report(&missing_home_out), "antigravity.permissions")["status"],
            "warn"
        );
    }

    // 3. Valid allow rules ("mcp(proxenos/*)" and "mcp(*)") report ok in doctor and omit note on
    // integrate.
    for rule in ["mcp(proxenos/*)", "mcp(*)"] {
        write_config(
            &settings,
            &json!({
                "secret": secret,
                "permissions": {
                    "allow": [rule]
                }
            })
            .to_string(),
        );
        let doc_ok = run(&sb, DOCTOR);
        assert_success(&doc_ok);
        let rep_ok = report(&doc_ok);
        assert_eq!(rep_ok["ok"], true);
        let perm_ok = find_check(&rep_ok, "antigravity.permissions");
        assert_eq!(perm_ok["status"], "ok");
        assert!(!String::from_utf8_lossy(&doc_ok.stdout).contains(secret));

        let rerun_ok = run(&sb, INSTALL);
        assert_success(&rerun_ok);
        assert!(!String::from_utf8_lossy(&rerun_ok.stdout).contains("auto-denied"));
    }
}

#[cfg(feature = "test-tools")]
#[test]
fn concurrent_edit_aborts_without_writing_and_keeps_manifest_consistent() {
    // 1. Fresh install where agy concurrently creates mcp_config.json before write_atomic.
    let sb_fresh = Sandbox::new();
    let path_fresh = config_path(&sb_fresh);
    let race_fresh = "{\"mcpServers\":{\"agy_other\":{\"command\":\"keep\"}}}\n";
    let out_fresh = command(&sb_fresh, INSTALL)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", race_fresh)
        .output()
        .unwrap();
    assert_eq!(out_fresh.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_fresh.stderr).contains("changed concurrently"));
    assert_eq!(fs::read_to_string(&path_fresh).unwrap(), race_fresh);
    assert!(!sb_fresh.manifest_path().exists());

    // 2. Existing config where agy edits mcp_config.json after backup is taken: aborts, preserves
    // concurrent edit, removes newly taken backup, and removes pending manifest.
    let sb_backup = Sandbox::new();
    let path_backup = config_path(&sb_backup);
    let initial = "{\n  \"theme\": \"dark\"\n}\n";
    let race_edit = "{\n  \"theme\": \"concurrent\"\n}\n";
    write_config(&path_backup, initial);
    let out_backup = command(&sb_backup, INSTALL)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", race_edit)
        .output()
        .unwrap();
    assert_eq!(out_backup.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_backup.stderr).contains("changed concurrently"));
    assert_eq!(fs::read_to_string(&path_backup).unwrap(), race_edit);
    assert!(!backup_path(&sb_backup).exists());
    assert!(!sb_backup.manifest_path().exists());

    // 3. Installed relocation and pending recovery where agy edits concurrently: restores prior
    // manifest state consistently and leaves concurrent edit intact.
    let sb_reloc = Sandbox::new();
    let path_reloc = config_path(&sb_reloc);
    assert_success(&run(&sb_reloc, INSTALL));
    let manifest_committed = fs::read(sb_reloc.manifest_path()).unwrap();
    let moved = sb_reloc.hard_link_binary("concurrent-reloc");
    let race_reloc = "{\"concurrent\":\"reloc\"}\n";
    let out_reloc = sb_reloc
        .command_for(&moved, INSTALL)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", race_reloc)
        .output()
        .unwrap();
    assert_eq!(out_reloc.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&path_reloc).unwrap(), race_reloc);
    assert_eq!(
        fs::read(sb_reloc.manifest_path()).unwrap(),
        manifest_committed
    );

    let sb_pend = Sandbox::new();
    let path_pend = config_path(&sb_pend);
    let fail_pend = command(&sb_pend, INSTALL)
        .env("PROXENOS_TEST_FAIL_FINAL_MANIFEST", "1")
        .output()
        .unwrap();
    assert_eq!(fail_pend.status.code(), Some(1));
    let manifest_pending = fs::read(sb_pend.manifest_path()).unwrap();
    let race_pend = "{\"concurrent\":\"pending\"}\n";
    let out_pend = sb_pend
        .command_for(&moved, INSTALL)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", race_pend)
        .output()
        .unwrap();
    assert_eq!(out_pend.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&path_pend).unwrap(), race_pend);
    assert_eq!(fs::read(sb_pend.manifest_path()).unwrap(), manifest_pending);

    // 4. --remove aborts cleanly before replace or unlink on concurrent edit or deletion, keeping
    // manifest and backup intact.
    let sb_rm = Sandbox::new();
    let path_rm = config_path(&sb_rm);
    write_config(&path_rm, "{\n  \"theme\": \"keep\"\n}\n");
    assert_success(&run(&sb_rm, INSTALL));
    let manifest_rm = fs::read(sb_rm.manifest_path()).unwrap();
    let race_rm = "{\"concurrent\":\"remove\"}\n";
    let out_rm = command(&sb_rm, REMOVE)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", race_rm)
        .output()
        .unwrap();
    assert_eq!(out_rm.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_rm.stderr).contains("changed concurrently"));
    assert_eq!(fs::read_to_string(&path_rm).unwrap(), race_rm);
    assert!(backup_path(&sb_rm).is_file());
    assert_eq!(fs::read(sb_rm.manifest_path()).unwrap(), manifest_rm);

    let sb_unlink = Sandbox::new();
    let path_unlink = config_path(&sb_unlink);
    assert_success(&run(&sb_unlink, INSTALL));
    let manifest_unlink = fs::read(sb_unlink.manifest_path()).unwrap();
    let out_del = command(&sb_unlink, REMOVE)
        .env("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT", "DELETE")
        .output()
        .unwrap();
    assert_eq!(out_del.status.code(), Some(1));
    assert!(!path_unlink.exists());
    assert_eq!(
        fs::read(sb_unlink.manifest_path()).unwrap(),
        manifest_unlink
    );
    assert_success(&run(&sb_unlink, REMOVE));
    assert!(!sb_unlink.manifest_path().exists());
}
