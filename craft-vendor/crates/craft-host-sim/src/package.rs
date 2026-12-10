//! `craft-host-sim package`: assemble an installable add-in folder (the manifest, your program,
//! the files you name) and write the `files` list SolidCraft pins and checks at every launch.

use std::path::{Path, PathBuf};

use craft_addin_host::{HostInfo, trust};
use serde_json::{Value, json};

/// What the packaging step did.
pub struct Packaged {
    pub dir: PathBuf,
    pub executable: String,
    pub files: usize,
}

/// Copies `source`'s `addin.json` (and README, LICENSE, the icon and anything in `include`, paths
/// relative to `source`) into `out`, copies `exe` to the manifest's `platforms` path for this
/// machine, and lists every file with its SHA-256 in `out/addin.json`.
pub fn package(source: &Path, exe: &Path, out: &Path, include: &[String]) -> Result<Packaged, String> {
    let manifest_path = source.join("addin.json");
    let text = std::fs::read_to_string(&manifest_path).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let mut manifest: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let here = HostInfo::platform_here();
    let executable = manifest
        .get("platforms")
        .and_then(Value::as_array)
        .and_then(|p| p.iter().find(|a| a["os"] == here.os.as_str() && a["arch"] == here.arch.as_str()))
        .and_then(|a| a.get("executable"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("addin.json has no `platforms` entry for {} {}; add one with the path your program goes to", here.os, here.arch))?
        .to_owned();
    if out.exists() && std::fs::read_dir(out).map_err(|e| e.to_string())?.next().is_some() {
        return Err(format!("{} is not empty; remove it or choose another --out", out.display()));
    }
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;

    let mut shipped: Vec<String> = vec!["README.md".into(), "LICENSE".into(), "LICENSE.md".into(), "LICENSE.txt".into()];
    if let Some(icon) = manifest.get("icon").and_then(Value::as_str).filter(|i| !i.is_empty()) {
        shipped.push(icon.to_owned());
    }
    shipped.extend(include.iter().cloned());
    for rel in shipped {
        let from = source.join(&rel);
        if from.is_file() {
            copy_into(&from, &out.join(&rel))?;
        } else if include.contains(&rel) {
            return Err(format!("--include {rel}: not a file under {}", source.display()));
        }
    }
    copy_into(exe, &out.join(&executable))?;
    // The listing skips addin.json itself, but the folder must hold one while it is listed.
    std::fs::write(out.join("addin.json"), &text).map_err(|e| e.to_string())?;

    let files = trust::manifest_files(out).map_err(|e| e.to_string())?;
    let list: Vec<Value> = files.iter().map(|f| json!({"path": f.path, "sha256": f.sha256})).collect();
    manifest.as_object_mut().ok_or("addin.json is not an object")?.insert("files".into(), Value::Array(list));
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(out.join("addin.json"), bytes).map_err(|e| e.to_string())?;
    private_tree(out).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(Packaged { dir: out.to_path_buf(), executable, files: files.len() })
}

fn copy_into(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::copy(from, to).map(drop).map_err(|e| format!("copy {} to {}: {e}", from.display(), to.display()))
}

/// Unix: clears group and other write on everything under `dir` (and `dir`), as the launch check
/// requires and as a umask of 002 (many desktop Linux setups) would otherwise leave undone.
#[cfg(unix)]
fn private_tree(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir)?.permissions().mode();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode & !0o022))?;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            private_tree(&path)?;
        } else {
            let mode = std::fs::metadata(&path)?.permissions().mode();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & !0o022))?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_tree(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// A new empty folder under the system temp folder that only this user can enter (mode 0700 on
/// Unix), for staging add-ins in tests and scripts. The launch check refuses an add-in whose parent
/// folders others can write to, and `/tmp` itself is such a folder on Linux: stage in
/// `private_temp_dir(..)/<addin>` and remove the whole thing afterwards.
pub fn private_temp_dir(label: &str) -> std::io::Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("craft-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn package_clears_group_and_other_write() {
        let root = private_temp_dir("pkg-test").unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let here = HostInfo::platform_here();
        std::fs::write(
            src.join("addin.json"),
            serde_json::to_vec(
                &json!({"id": "t", "name": "T", "version": "1", "platforms": [{"os": here.os, "arch": here.arch, "executable": "bin/t"}]}),
            )
            .unwrap(),
        )
        .unwrap();
        std::fs::write(src.join("README.md"), "x").unwrap();
        std::fs::set_permissions(src.join("README.md"), std::fs::Permissions::from_mode(0o666)).unwrap();
        let exe = root.join("t");
        std::fs::write(&exe, "x").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o777)).unwrap();
        let out = root.join("out");
        package(&src, &exe, &out, &[]).unwrap();
        for p in ["README.md", "bin/t", "addin.json", "bin", ""] {
            let mode = std::fs::metadata(out.join(p)).unwrap().permissions().mode();
            assert_eq!(mode & 0o022, 0, "{p}: {mode:o}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
