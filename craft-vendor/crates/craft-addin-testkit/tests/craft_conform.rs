//! `craft-conform` (the folder-level suite of `craft-host-sim`) against the sample add-ins: the good
//! ones pass, the deliberately broken ones fail with a named check.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

use craft_host_sim::conform::{self, Outcome, Report};
use serde_json::json;

/// A folder like an unpacked release: the program, and an `addin.json` that lists it.
fn stage(name: &str, exe: &str, requires: &[(&str, u32)]) -> PathBuf {
    // A private parent: the launch check refuses an add-in under a folder others can write (/tmp on Linux).
    let root = craft_host_sim::package::private_temp_dir(&format!("conform-{name}")).unwrap();
    let dir = root.join("addin");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::copy(exe, dir.join("bin/addin.exe")).unwrap();
    let here = craft_addin_host::HostInfo::platform_here();
    let mut requires: Vec<_> = requires.iter().map(|(n, m)| json!({"name": n, "major": m, "minor": 1})).collect();
    requires.push(json!({"name": "core", "major": 1, "minor": 0}));
    let mut manifest = json!({
        "id": "sample", "name": "Sample", "version": "1.0.0",
        "platforms": [{"os": here.os, "arch": here.arch, "executable": "bin/addin.exe"}],
        "transports": ["local-1", "stdio-1"],
        "requires": requires,
    });
    std::fs::write(dir.join("addin.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    let files = craft_addin_host::trust::manifest_files(&dir).unwrap();
    manifest["files"] = files.iter().map(|f| json!({"path": f.path, "sha256": f.sha256})).collect();
    std::fs::write(dir.join("addin.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    dir
}

fn run(dir: &Path, args: &[&str]) -> Report {
    let mut options = conform::Options::default();
    options.host.args = args.iter().map(|s| s.to_string()).collect();
    options.host.timeout = std::time::Duration::from_secs(3);
    let report = conform::run(dir, &options);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    report
}

#[test]
fn the_echo_addin_passes_on_both_transports() {
    let dir = stage("echo", env!("CARGO_BIN_EXE_craft-echo-addin"), &[("ui", 0), ("addin-commands", 0)]);
    let report = run(&dir, &[]);
    assert!(report.passed(), "{}", report.to_text());
    for name in ["handshake over local-1", "handshake over stdio-1", "a host with the wrong token is refused", "ui.modules and ui.describe"] {
        assert_eq!(report.find(name).map(|c| c.outcome), Some(Outcome::Pass), "{name}: {}", report.to_text());
    }
    // `slow` is cancellable but needs a longer run than the empty params give: the report says so.
    let json = report.to_json();
    assert_eq!(json["passed"], true);
}

#[test]
fn the_cam_demo_passes_with_its_workspace() {
    let dir = stage("cam", env!("CARGO_BIN_EXE_craft-cam-demo"), &[("ui", 0), ("addin-commands", 0), ("workspace", 0)]);
    let report = run(&dir, &[]);
    assert!(report.passed(), "{}", report.to_text());
    assert_eq!(report.find("workspace.list").map(|c| c.outcome), Some(Outcome::Pass));
}

#[test]
fn broken_addins_fail_the_named_check() {
    let cases = [
        ("stdout-noise", "handshake over local-1", None),
        ("defect-on-params", "hostile parameters do not crash a command", Some("core.internal")),
        ("exit-on-command", "hostile parameters do not crash a command", Some("core.addin_exited")),
    ];
    for (mode, check, why) in cases {
        let dir = stage(mode, env!("CARGO_BIN_EXE_craft-broken-addin"), &[("ui", 0), ("addin-commands", 0)]);
        let report = run(&dir, &[mode]);
        let c = report.find(check).unwrap_or_else(|| panic!("{mode}: no check {check}\n{}", report.to_text()));
        // stdout noise only breaks stdio-1; over local-1 stdout is a log. Either way the report must fail somewhere.
        if mode == "stdout-noise" {
            assert!(report.find("handshake over stdio-1").is_some_and(|c| c.outcome == Outcome::Fail), "{}", report.to_text());
            continue;
        }
        assert_eq!(c.outcome, Outcome::Fail, "{mode}: {}", report.to_text());
        assert!(why.is_none_or(|w| c.detail.contains(w)), "{mode}: {}", c.detail);
        assert!(!report.passed());
    }
}

#[test]
fn a_folder_without_a_manifest_fails_cleanly() {
    let dir = craft_host_sim::package::private_temp_dir("conform-empty").unwrap();
    let report = conform::run(&dir, &conform::Options::default());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!report.passed());
    assert_eq!(report.checks.len(), 1, "{}", report.to_text());
}

fn spec_of(exe: &str, args: &[&str]) -> craft_addin_host::LaunchSpec {
    craft_addin_host::LaunchSpec {
        executable: PathBuf::from(exe),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        transports: vec![craft_addin_host::Transport::Local1],
        scope: None,
        trust: None,
    }
}

#[test]
fn the_bad_bootstrap_check_needs_the_addin_to_exit() {
    let data = craft_host_sim::package::private_temp_dir("conform-bootstrap").unwrap();
    // The SDK exits on a bad line; a program that ignores it and keeps running is not good enough.
    assert!(conform::bad_bootstrap_case(&spec_of(env!("CARGO_BIN_EXE_craft-echo-addin"), &[]), &data, b"Loading mesh...\n").is_ok());
    let err = conform::bad_bootstrap_case(&spec_of(env!("CARGO_BIN_EXE_craft-broken-addin"), &["ignore-bootstrap"]), &data, b"Loading mesh...\n")
        .unwrap_err();
    assert!(err.contains("still running"), "{err}");
    let _ = std::fs::remove_dir_all(&data);
}
