use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

use super::{Sandbox, find_check};

fn overlay_path(sb: &Sandbox) -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = sb.root.join("config");
    #[cfg(target_os = "macos")]
    let base = sb.home.join("Library/Preferences");
    #[cfg(windows)]
    let base = sb.root.join("appdata");
    base.join("proxenos").join("catalog.json")
}

fn check(mut command: Command, status: &str, message: &str) -> Value {
    let output = command.output().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let check = find_check(&report, "catalog.overlay");
    assert_eq!(check["status"], status, "{check}");
    assert!(
        check["message"].as_str().unwrap().contains(message),
        "{check}"
    );
    report
}

#[test]
fn doctor_reports_missing_unconfigured_current_and_stale_catalogues() {
    let sb = Sandbox::new();
    let doctor = || sb.command(&["doctor", "--json"]);
    check(doctor(), "ok", "No catalog.json");

    let mut unconfigured = doctor();
    unconfigured
        .env("XDG_CONFIG_HOME", sb.root.join("../dirty"))
        .env("HOME", "relative-home")
        .env("APPDATA", "relative-appdata");
    check(unconfigured, "warn", "No clean absolute configuration root");

    let path = overlay_path(&sb);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for (timestamp, expected, message) in [
        (None, "ok", "valid"),
        (Some(u64::MAX), "ok", "valid"),
        (
            Some(0),
            "warn",
            "older than the embedded snapshot. It still applies",
        ),
    ] {
        let mut overlay =
            json!({"schema_version":1,"providers":[{"id":"codex","default_model":"some-model"}]});
        if let Some(timestamp) = timestamp {
            overlay["generated_at_epoch_s"] = json!(timestamp);
        }
        fs::write(&path, overlay.to_string()).unwrap();
        check(doctor(), expected, message);
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn invalid_xdg_config_root_falls_back_to_the_home_config_directory() {
    let sb = Sandbox::new();
    let path = sb.home.join(".config/proxenos/catalog.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, r#"{"schema_version":1,"providers":[]}"#).unwrap();
    let mut doctor = sb.command(&["doctor", "--json"]);
    doctor.env("XDG_CONFIG_HOME", sb.root.join("../invalid"));
    check(doctor, "ok", "overlay is valid");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_preferences_and_private_state_have_independent_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let sb = Sandbox::new();
    let config_file = overlay_path(&sb);
    let config_dir = config_file.parent().unwrap();
    fs::create_dir_all(config_dir).unwrap();
    fs::set_permissions(config_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(config_file, r#"{"schema_version":1,"providers":[]}"#).unwrap();

    let state_dir = sb.state_dir();
    fs::create_dir_all(&state_dir).unwrap();
    // An invalid file in private state must not serve as the overlay.
    fs::write(state_dir.join("catalog.json"), "invalid").unwrap();
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let report = check(sb.command(&["doctor", "--json"]), "ok", "overlay is valid");
    assert_eq!(find_check(&report, "state_dir.permissions")["status"], "ok");
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let report = check(sb.command(&["doctor", "--json"]), "ok", "overlay is valid");
    assert_eq!(
        find_check(&report, "state_dir.permissions")["status"],
        "fail"
    );
}

#[test]
fn doctor_checks_overlay_shape_model_ids_and_merge_limits() {
    let sb = Sandbox::new();
    let path = overlay_path(&sb);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let doctor = || sb.command(&["doctor", "--json"]);
    fs::write(&path, "{").unwrap();
    check(doctor(), "warn", "JSON shape");
    fs::write(&path, vec![b' '; (64 << 10) + 1]).unwrap();
    check(doctor(), "warn", "64 KiB");

    let codex = |models: Value| json!({"id":"codex","models":models});
    let too_many: Vec<_> = (0..30).map(|i| json!({"id":format!("new-{i}")})).collect();
    for (overlay, message) in [
        (
            json!({"schema_version":2,"providers":[]}),
            "unsupported schema version",
        ),
        (
            json!({"schema_version":1,"providers":[],"generated_at_epoch_s":-1}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[],"generated_at_epoch_s":null}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[],"unknown":true}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"imaginary"}]}),
            "unknown provider",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex"},{"id":"codex"}]}),
            "repeats a provider",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex","default_model":" padded"}]}),
            "invalid default",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex","default_model":"--flag"}]}),
            "invalid default",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex","default_model":null}]}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex","models":null}]}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[{"id":"codex","unknown":true}]}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"padded "}]))]}),
            "invalid model ID",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"id"},{"id":"id"}]))]}),
            "repeats a model",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"id","efforts":null}]))]}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"id","unknown":true}]))]}),
            "JSON shape",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"id","efforts":["unlisted"]}]))]}),
            "unsupported or repeated effort",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!([{"id":"id","efforts":["high","high"]}]))]}),
            "unsupported or repeated effort",
        ),
        (
            json!({"schema_version":1,"providers":[codex(json!(too_many))]}),
            "more than 32 models",
        ),
    ] {
        fs::write(&path, overlay.to_string()).unwrap();
        check(doctor(), "warn", message);
    }
}

#[test]
fn doctor_rejects_nonregular_or_unreadable_overlays() {
    let sb = Sandbox::new();
    let path = overlay_path(&sb);
    fs::create_dir_all(&path).unwrap();
    let doctor = || sb.command(&["doctor", "--json"]);
    check(doctor(), "warn", "as a regular file");
    fs::remove_dir(&path).unwrap();
    fs::write(&path, r#"{"schema_version":1,"providers":[]}"#).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&path).is_err() {
            check(doctor(), "warn", "Cannot read catalog.json");
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        check(doctor(), "warn", "Cannot read catalog.json");
    }
}

#[test]
fn doctor_refuses_a_leaf_link_even_when_its_target_exists() {
    let sb = Sandbox::new();
    let path = overlay_path(&sb);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let target = sb.root.join("other-catalog");
    #[cfg(unix)]
    {
        fs::write(&target, r#"{"schema_version":1,"providers":[]}"#).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
    }
    #[cfg(windows)]
    {
        fs::create_dir(&target).unwrap();
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&path)
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success());
    }
    check(
        sb.command(&["doctor", "--json"]),
        "warn",
        "Symlinks and reparse points",
    );
    #[cfg(unix)]
    {
        fs::remove_file(target).unwrap();
        check(
            sb.command(&["doctor", "--json"]),
            "warn",
            "Symlinks and reparse points",
        );
    }
    #[cfg(windows)]
    fs::remove_dir(path).unwrap();
}
