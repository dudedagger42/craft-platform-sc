//! Which crate may depend on what. Every workspace crate must be listed; anything not allowed
//! for it (normal, build or dev dependency) fails.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const CHANNEL: &[&str] = &["serde", "serde_json", "thiserror", "hmac", "sha2", "zeroize"];

const RULES: &[(&str, &[&str])] = &[
    ("craft-channel", CHANNEL),
    ("craft-stdout", &["libc", "windows-sys"]),
    ("craft-verify", &["sha2", "ed25519-dalek", "libc", "windows-sys", "tempfile"]),
    ("craft-transport", &["getrandom", "libc", "windows-sys", "tempfile"]),
    ("craft-addin", &["craft-channel", "craft-stdout", "craft-transport", "getrandom", "serde", "serde_json", "thiserror"]),
    (
        "craft-addin-host",
        &["craft-channel", "craft-transport", "craft-verify", "tempfile", "ed25519-dalek", "getrandom", "serde", "serde_json", "thiserror"],
    ),
    (
        "craft-addin-testkit",
        &[
            "craft-channel",
            "craft-addin",
            "craft-addin-host",
            "craft-host-sim",
            "craft-stdout",
            "craft-transport",
            "getrandom",
            "serde",
            "serde_json",
            "thiserror",
        ],
    ),
    ("craft-schema", &["serde_json"]),
    ("craft-host-sim", &["craft-channel", "craft-addin-host", "craft-schema", "craft-transport", "getrandom", "serde", "serde_json"]),
    ("hello-workspace", &["craft-addin", "serde", "craft-host-sim", "serde_json"]),
    ("results-overlay", &["craft-addin", "serde", "craft-host-sim", "serde_json"]),
    ("xtask", &["serde_json", "craft-addin-host", "craft-verify", "craft-schema"]),
];

pub fn run(root: &Path) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .output()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let meta: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let errs = check(&meta);
    if errs.is_empty() {
        println!("layers OK");
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn check(meta: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    for pkg in meta["packages"].as_array().into_iter().flatten() {
        let name = pkg["name"].as_str().unwrap_or("?");
        let Some((_, allowed)) = RULES.iter().find(|(n, _)| *n == name) else {
            errs.push(format!("{name}: not in xtask/src/layers.rs RULES"));
            continue;
        };
        for dep in pkg["dependencies"].as_array().into_iter().flatten() {
            let dep = dep["name"].as_str().unwrap_or("?");
            if !allowed.contains(&dep) {
                errs.push(format!("{name} may not depend on {dep}"));
            }
        }
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rules_are_enforced() {
        let meta = json!({"packages": [
            {"name": "craft-channel", "dependencies": [{"name": "serde"}, {"name": "tokio"}]},
            {"name": "craft-addin", "dependencies": [{"name": "craft-channel"}]},
            {"name": "mystery", "dependencies": []}
        ]});
        assert_eq!(check(&meta), vec!["craft-channel may not depend on tokio".to_owned(), "mystery: not in xtask/src/layers.rs RULES".to_owned()]);
    }

    #[test]
    fn this_workspace_passes() {
        run(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
    }
}
