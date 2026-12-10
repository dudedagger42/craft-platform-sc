//! Repository checks: `cargo xtask <command>`.
//!
//! - `layers`: each crate depends only on what its layer allows.
//! - `check-schemas`: every capability file is in the dialect, valid fixtures pass, invalid fail.
//! - `diff-schema [--strict] <old.json> <new.json>` or `diff-schema [--strict] --base <git-rev>`:
//!   additive rules; `--strict` holds major-0 drafts to them too (`ci` does).
//! - `fuzz [seconds]`: each cargo-fuzz target for a bounded time (default 60 s; nightly lane).
//! - `add-files <addin-dir>`: writes `files` (every shipped file with its SHA-256) into the
//!   folder's `addin.json`; run it last when packaging, before signing.
//! - `sign-files <addin-dir> <secret-key-file>`: writes `addin.json.sig`, an ed25519 signature over
//!   the files list (the key file holds 64 hex characters).
//! - `toolkit [--check]`: writes (or checks) `toolkit/schemas/` and the generated `toolkit/PROTOCOL.md`.
//! - `ci`: fmt, clippy, tests, the checks above, and the wasm32 build.

use craft_schema::dialect;
mod diff;
mod layers;
mod protocol_doc;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::Value;

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("layers") => layers::run(&root()),
        Some("check-schemas") => check_schemas(&root()),
        Some("diff-schema") => diff_schema(&root(), args.get(1..).unwrap_or_default()),
        Some("fuzz") => fuzz(&root(), args.get(1).map(String::as_str)),
        Some("add-files") => add_files(args.get(1).map(String::as_str)),
        Some("sign-files") => sign_files(args.get(1).map(String::as_str), args.get(2).map(String::as_str)),
        Some("toolkit") => protocol_doc::run(&root(), args.get(1).is_some_and(|a| a == "--check")),
        Some("ci") => ci(&root()),
        _ => Err("usage: cargo xtask <layers | check-schemas | diff-schema [--strict] (<old> <new> | --base <rev>) | fuzz [seconds] | add-files <dir> | sign-files <dir> <key> | toolkit [--check] | ci>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn add_files(dir: Option<&str>) -> Result<()> {
    let dir = Path::new(dir.ok_or("usage: cargo xtask add-files <addin-dir>")?);
    let manifest = dir.join("addin.json");
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?).map_err(|e| e.to_string())?;
    let files = craft_addin_host::trust::manifest_files(dir).map_err(|e| e.to_string())?;
    let list: Vec<Value> = files.iter().map(|f| serde_json::json!({"path": f.path, "sha256": f.sha256})).collect();
    value.as_object_mut().ok_or("addin.json is not an object")?.insert("files".into(), Value::Array(list));
    std::fs::write(&manifest, serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    println!("{} files listed in {}", files.len(), manifest.display());
    Ok(())
}

fn sign_files(dir: Option<&str>, key_file: Option<&str>) -> Result<()> {
    let (Some(dir), Some(key_file)) = (dir, key_file) else { return Err("usage: cargo xtask sign-files <addin-dir> <secret-key-file>".into()) };
    let dir = Path::new(dir);
    // The signature covers the manifest's exact bytes, so the files list and everything else in it are authenticated.
    let manifest_bytes = std::fs::read(dir.join("addin.json")).map_err(|e| e.to_string())?;
    let manifest: craft_addin_host::Manifest = serde_json::from_slice(&manifest_bytes).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(key_file).map_err(|e| format!("{key_file}: {e}"))?;
    let key: [u8; 32] = craft_addin_host::craft_channel::auth::from_hex(text.trim())
        .and_then(|b| b.try_into().ok())
        .ok_or("the key file must hold 64 hex characters")?;
    let sig = craft_verify::sign_files(&manifest_bytes, &key).map_err(|v| format!("{v:?}"))?;
    std::fs::write(dir.join(craft_addin_host::trust::SIGNATURE_FILE), craft_addin_host::craft_channel::auth::to_hex(&sig))
        .map_err(|e| e.to_string())?;
    println!("signed the manifest ({} files listed)", manifest.files.len());
    Ok(())
}

/// The bounded fuzz run for the nightly lane. Needs `cargo +nightly` and `cargo install cargo-fuzz`.
/// Any crash leaves its input under `fuzz/artifacts/` and fails the run.
fn fuzz(root: &Path, seconds: Option<&str>) -> Result<()> {
    let seconds: u32 = seconds.map_or(Ok(60), str::parse).map_err(|e| format!("seconds: {e}"))?;
    for target in ["frame_decoder", "envelope_decode", "bootstrap_parse", "hello_auth", "scope_check"] {
        println!("fuzz {target} for {seconds} s");
        let status = Command::new("cargo")
            .args(["+nightly", "fuzz", "run", target, "--", &format!("-max_total_time={seconds}")])
            .current_dir(root.join("fuzz"))
            .status()
            .map_err(|e| format!("cargo fuzz: {e}"))?;
        if !status.success() {
            return Err(format!("fuzz target {target} failed (see fuzz/artifacts/{target})"));
        }
    }
    Ok(())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(Path::to_path_buf).unwrap_or_default()
}

fn read_json(path: &Path) -> Result<Value> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// `capabilities/<name>/<major>.json`, sorted.
fn capability_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let dir = root.join("capabilities");
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if !path.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&path).map_err(|e| e.to_string())? {
            let file = file.map_err(|e| e.to_string())?.path();
            if file.extension().is_some_and(|x| x == "json") {
                out.push(file);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn fixtures(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    out.sort();
    out
}

/// Fixtures beside a capability file: `valid/` and `invalid/` hold messages checked against the
/// root; a subdirectory `valid/<Def>/` holds instances of that definition (results, for one).
fn fixture_sets(dir: &Path) -> Result<Vec<(PathBuf, Option<String>, bool)>> {
    let mut out = Vec::new();
    for (sub, valid) in [("valid", true), ("invalid", false)] {
        let base = dir.join(sub);
        out.extend(fixtures(&base).into_iter().map(|f| (f, None, valid)));
        for entry in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                let def = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("bad fixture directory")?;
                out.extend(fixtures(&path).into_iter().map(|f| (f, Some(def.clone()), valid)));
            }
        }
    }
    Ok(out)
}

fn check_schemas(root: &Path) -> Result<()> {
    let mut errs = Vec::new();
    let files = capability_files(root)?;
    if files.is_empty() {
        return Err("no capability files under capabilities/".into());
    }
    for file in files {
        let rel = file.strip_prefix(root).unwrap_or(&file).display().to_string().replace('\\', "/");
        let schema = read_json(&file)?;
        let dialect_errs = dialect::check(&schema);
        errs.extend(dialect_errs.iter().map(|e| format!("{rel}{e}")));
        if !dialect_errs.is_empty() {
            continue;
        }
        if let Ok(h) = dialect::header(&schema) {
            let expected = format!("capabilities/{}/{}.json", h.capability, h.major);
            if rel != expected {
                errs.push(format!("{rel}: x-craft says it is {expected}"));
            }
        }
        let dir = file.with_extension("");
        if fixtures(&dir.join("valid")).is_empty() {
            errs.push(format!("{rel}: no fixtures in {}/valid", dir.display()));
        }
        for (f, def, valid) in fixture_sets(&dir)? {
            let instance = read_json(&f)?;
            let found = match &def {
                Some(def) => dialect::validate_def(&schema, def, &instance),
                None => dialect::validate(&schema, &instance),
            };
            match (valid, found.is_empty()) {
                (true, false) => errs.extend(found.into_iter().map(|e| format!("{}: {e}", f.display()))),
                (false, true) => errs.push(format!("{}: an invalid fixture passes", f.display())),
                _ => {}
            }
        }
    }
    report(errs, "schemas and fixtures OK")
}

fn diff_schema(root: &Path, args: &[String]) -> Result<()> {
    let (strict, args) = match args.split_first() {
        Some((flag, rest)) if flag == "--strict" => (true, rest),
        _ => (false, args),
    };
    let errs = match args {
        [flag, rev] if flag == "--base" => diff_against(root, rev, strict)?,
        [old, new] => {
            let (old, new) = (read_json(Path::new(old))?, read_json(Path::new(new))?);
            if strict { diff::diff_strict(&old, &new) } else { diff::diff(&old, &new) }
        }
        _ => return Err("usage: cargo xtask diff-schema [--strict] (<old.json> <new.json> | --base <git-rev>)".into()),
    };
    report(errs, "every capability only grew")
}

fn diff_against(root: &Path, rev: &str, strict: bool) -> Result<Vec<String>> {
    let listed = git(root, &["ls-tree", "-r", "--name-only", rev, "--", "capabilities"])?;
    let mut errs = Vec::new();
    for path in listed.lines().filter(|p| is_capability_path(p)) {
        let old: Value = serde_json::from_str(&git(root, &["show", &format!("{rev}:{path}")])?).map_err(|e| format!("{rev}:{path}: {e}"))?;
        let new_path = root.join(path);
        if !new_path.exists() {
            errs.push(format!("{path}: released capability file deleted"));
            continue;
        }
        let new = read_json(&new_path)?;
        let found = if strict { diff::diff_strict(&old, &new) } else { diff::diff(&old, &new) };
        errs.extend(found.into_iter().map(|e| format!("{path}{e}")));
    }
    Ok(errs)
}

fn is_capability_path(p: &str) -> bool {
    let parts: Vec<&str> = p.split('/').collect();
    matches!(parts.as_slice(), ["capabilities", _, file] if file.ends_with(".json"))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").current_dir(root).args(args).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn report(errs: Vec<String>, ok: &str) -> Result<()> {
    if errs.is_empty() {
        println!("{ok}");
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn ci(root: &Path) -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let steps: &[&[&str]] = &[
        &["fmt", "--all", "--check"],
        &["clippy", "--workspace", "--all-targets", "--quiet", "--", "-D", "warnings"],
        &["test", "--workspace", "--quiet"],
        &["build", "--quiet", "-p", "craft-channel", "-p", "craft-addin", "--target", "wasm32-unknown-unknown"],
    ];
    for step in steps {
        println!("== cargo {}", step.join(" "));
        let status = Command::new(&cargo).current_dir(root).args(*step).status().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("cargo {} failed", step.join(" ")));
        }
    }
    println!("== layers");
    layers::run(root)?;
    println!("== check-schemas");
    check_schemas(root)?;
    println!("== toolkit --check");
    protocol_doc::run(root, true)?;
    if git(root, &["rev-parse", "--verify", "--quiet", "origin/main"]).is_ok() {
        println!("== diff-schema --strict --base origin/main");
        report(diff_against(root, "origin/main", true)?, "every capability only grew")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_schemas_and_fixtures_pass() {
        check_schemas(&root()).unwrap();
    }

    #[test]
    fn toolkit_is_up_to_date() {
        // A vendored copy of the crates has no toolkit/ next to it (it lives at the repository root there).
        if !root().join("toolkit").is_dir() {
            return;
        }
        protocol_doc::run(&root(), true).unwrap();
    }

    #[test]
    fn capability_paths() {
        assert!(is_capability_path("capabilities/core/1.json"));
        assert!(!is_capability_path("capabilities/README.md"));
        assert!(!is_capability_path("capabilities/core/1/valid/hello.json"));
    }
}
