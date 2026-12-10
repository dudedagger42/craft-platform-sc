//! Finding installed add-ins: each one is a folder (a copied folder or an unpacked release zip)
//! holding `addin.json`. Everything that can be known without starting the add-in is decided
//! here, so the user sees "not available here: reason" before anything runs.
//!
//! ```json
//! {
//!   "id": "fieldcraft", "name": "FieldCraft", "version": "0.10.0",
//!   "platforms": [{"os": "windows", "arch": "x86_64", "executable": "bin/fieldcraft-addin.exe"}],
//!   "blocks": [{"os": "windows", "arch": "aarch64", "reason": "The solver has no ARM build yet."}],
//!   "requires": [{"name": "core", "major": 1, "minor": 0}],
//!   "workspaces": [{"id": "study", "name": "FieldCraft", "ribbon": [...], "panels": [...]}],
//!   "standalone": "https://...",
//!   "icon": "icon.png"
//! }
//! ```
//!
//! `workspaces` repeats what `workspace.list` answers so the host can draw the workspace before
//! the process is up; the live answer replaces it once the add-in is ready. `icon` is the app's
//! own mark, a PNG in the folder ([`Discovered::icon`]); hosts show it wherever the add-in is
//! named (workspace menu, workspace button, settings).

use std::path::{Component, Path, PathBuf};

use craft_channel::message::Failure;
use craft_channel::message::core::{self, CapabilityVersion, Platform, Requirement};
use craft_channel::negotiate::negotiate;
use craft_channel::workspace::Workspace;
use serde::{Deserialize, Serialize};

use crate::process::{LaunchSpec, Scope, Transport};
use crate::trust::{TrustSpec, read_signature};

pub const MANIFEST: &str = "addin.json";
const MAX_MANIFEST: u64 = 256 << 10;
/// The largest icon file a host reads.
pub const MAX_ICON: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The tested artifacts: one executable per platform. Every other platform is blocked.
    pub platforms: Vec<Artifact>,
    /// Platforms known not to work, with the reason shown to the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<KnownBlock>,
    #[serde(default)]
    pub requires: Vec<Requirement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<Requirement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspaces: Vec<Workspace>,
    /// Where the full standalone app is downloaded (shown, never fetched by the host).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub standalone: String,
    /// The app's icon: a PNG inside the add-in's folder, square, at least 32 px.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// The channel transports the add-in speaks, preferred first: `local-1`, `stdio-1`. Absent
    /// means `["stdio-1"]`, so add-ins released before `local-1` keep working.
    #[serde(default = "default_transports", skip_serializing_if = "is_default_transports")]
    pub transports: Vec<String>,
    /// Every shipped file with its SHA-256, written by the packaging step (`cargo xtask
    /// add-files`). The host pins it at install and checks it at every launch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ManifestFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub sha256: String,
}

fn default_transports() -> Vec<String> {
    vec![Transport::Stdio1.name().to_owned()]
}

fn is_default_transports(t: &[String]) -> bool {
    t == [Transport::Stdio1.name()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub os: String,
    pub arch: String,
    /// Relative to the add-in's folder.
    pub executable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownBlock {
    pub os: String,
    pub arch: String,
    pub reason: String,
}

// Boxing would change the type every host matches on; one value per discovered add-in.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Available(LaunchSpec),
    Blocked(Failure),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Discovered {
    pub dir: PathBuf,
    /// `None` when `addin.json` could not be read; `status` then says why.
    pub manifest: Option<Manifest>,
    pub status: Status,
}

impl Discovered {
    /// The manifest's icon file, when it names a `.png` inside the folder that exists and is at
    /// most [`MAX_ICON`]. Anything else is no icon: the host draws its generic one.
    pub fn icon(&self) -> Option<PathBuf> {
        let rel = &self.manifest.as_ref()?.icon;
        if !rel.to_ascii_lowercase().ends_with(".png") {
            return None;
        }
        let path = inside(&self.dir, rel)?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        (meta.is_file() && meta.len() <= MAX_ICON).then_some(path)
    }
}

/// Every add-in folder directly under each root (or a root that is itself one), sorted by
/// folder. `offers` are the capabilities this host serves. An id is used by one folder only: when
/// two have the same id (they would share a pin and a data folder), the one under the earlier root
/// wins, and the others are blocked.
pub fn discover(roots: &[PathBuf], here: &Platform, offers: &[CapabilityVersion]) -> Vec<Discovered> {
    let mut dirs: Vec<(PathBuf, usize)> = Vec::new();
    for (rank, root) in roots.iter().enumerate() {
        if root.join(MANIFEST).is_file() {
            dirs.push((root.clone(), rank));
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        dirs.extend(entries.flatten().map(|e| e.path()).filter(|p| p.join(MANIFEST).is_file()).map(|p| (p, rank)));
    }
    dirs.sort();
    dirs.dedup_by(|a, b| a.0 == b.0);
    let mut found: Vec<(Discovered, usize)> = dirs.into_iter().map(|(dir, rank)| (inspect(&dir, here, offers), rank)).collect();
    // The winner of each id: the earliest root, then the first folder.
    let mut winner: std::collections::HashMap<String, (usize, PathBuf)> = std::collections::HashMap::new();
    for (d, rank) in &found {
        if let Some(m) = &d.manifest {
            let entry = winner.entry(m.id.clone()).or_insert_with(|| (*rank, d.dir.clone()));
            if *rank < entry.0 {
                *entry = (*rank, d.dir.clone());
            }
        }
    }
    for (d, _) in &mut found {
        let Some(m) = &d.manifest else { continue };
        if winner.get(&m.id).is_some_and(|(_, first)| *first != d.dir) {
            let f = core::Code::AddinUntrusted
                .failure(format!("Another add-in folder already uses the id {}.", m.id))
                .with_remedy(craft_channel::Remedy::UpdateAddin);
            d.status = Status::Blocked(f);
        }
    }
    found.into_iter().map(|(d, _)| d).collect()
}

pub fn inspect(dir: &Path, here: &Platform, offers: &[CapabilityVersion]) -> Discovered {
    let (manifest, bytes) = match read_manifest(dir) {
        Ok(m) => m,
        Err(f) => return Discovered { dir: dir.to_path_buf(), manifest: None, status: Status::Blocked(f) },
    };
    let status = status(dir, &manifest, bytes, here, offers);
    Discovered { dir: dir.to_path_buf(), manifest: Some(manifest), status }
}

/// The parsed manifest and the exact bytes that were parsed (what the launch check compares and verifies).
fn read_manifest(dir: &Path) -> Result<(Manifest, Vec<u8>), Failure> {
    let path = dir.join(MANIFEST);
    let broken = |detail: String| core::Code::Protocol.failure("This add-in's addin.json cannot be read.").with_detail(detail);
    let size = std::fs::metadata(&path).map_err(|e| broken(e.to_string()))?.len();
    if size > MAX_MANIFEST {
        return Err(broken(format!("{size} bytes, over {MAX_MANIFEST}")));
    }
    let bytes = std::fs::read(&path).map_err(|e| broken(e.to_string()))?;
    let m: Manifest = serde_json::from_slice(&bytes).map_err(|e| broken(e.to_string()))?;
    let id_ok = !m.id.is_empty() && m.id.len() <= 64 && m.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !id_ok {
        return Err(broken(format!("id {:?} is not lowercase letters, digits and hyphens", m.id)));
    }
    for w in &m.workspaces {
        // The modules are only known from the running add-in, so the panels are checked then.
        let panels: Vec<String> = w.panels.iter().map(|p| p.module.clone()).collect();
        w.check(&panels).map_err(broken)?;
    }
    Ok((m, bytes))
}

fn status(dir: &Path, m: &Manifest, manifest_bytes: Vec<u8>, here: &Platform, offers: &[CapabilityVersion]) -> Status {
    let matches = |os: &str, arch: &str| os == here.os && arch == here.arch;
    if let Some(b) = m.blocks.iter().find(|b| matches(&b.os, &b.arch)) {
        return Status::Blocked(core::Code::PlatformUnsupported.failure(format!("{} is not available here: {}", m.name, b.reason)));
    }
    let Some(artifact) = m.platforms.iter().find(|a| matches(&a.os, &a.arch)) else {
        let message = format!("{} is not available for {} on {}.", m.name, pretty_os(&here.os), here.arch);
        return Status::Blocked(core::Code::PlatformUnsupported.failure(message));
    };
    if let Err(f) = negotiate(offers, &m.requires, &m.optional) {
        return Status::Blocked(f);
    }
    let Some(exe) = inside(dir, &artifact.executable) else {
        return Status::Blocked(
            core::Code::Protocol.failure("This add-in's executable path leaves its folder.").with_detail(artifact.executable.clone()),
        );
    };
    if !exe.is_file() {
        let f = core::Code::Internal.failure(format!("{} is not installed completely: its program is missing.", m.name));
        return Status::Blocked(f.with_detail(exe.display().to_string()));
    }
    // Names this host does not know are skipped: a newer add-in may list a transport it adds
    // beside the ones we speak. Listing only unknown ones leaves nothing to start it with.
    let mut transports: Vec<Transport> = Vec::new();
    for t in m.transports.iter().filter_map(|n| Transport::parse(n)) {
        if !transports.contains(&t) {
            transports.push(t);
        }
    }
    if transports.is_empty() {
        let f = core::Code::PlatformUnsupported
            .failure(format!("{} needs a newer SolidCraft: it uses a channel transport this version does not have.", m.name));
        return Status::Blocked(f.with_detail(m.transports.join(", ")).with_remedy(craft_channel::Remedy::UpdateHost));
    }
    Status::Available(LaunchSpec {
        executable: exe,
        args: vec![],
        cwd: Some(dir.to_path_buf()),
        transports,
        scope: Some(Scope { requires: m.requires.clone(), optional: m.optional.clone() }),
        trust: Some(TrustSpec {
            dir: dir.to_path_buf(),
            id: m.id.clone(),
            name: m.name.clone(),
            version: m.version.clone(),
            files: m.files.iter().map(|f| craft_verify::FileEntry { path: f.path.clone(), sha256: f.sha256.clone() }).collect(),
            executable: artifact.executable.clone(),
            manifest: manifest_bytes,
            signature: read_signature(dir),
        }),
    })
}

/// `rel` joined to `dir`, refused if it is absolute or climbs out. A manifest is read on every
/// platform, so the Windows forms (`C:/x`, `\\host\x`, `a\..\b`) are refused on all of them: `std::path` only
/// knows a drive prefix on Windows.
fn inside(dir: &Path, rel: &str) -> Option<PathBuf> {
    if rel.contains(':') || rel.contains('\\') {
        return None;
    }
    let rel = Path::new(rel);
    let plain = rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    (plain && !rel.as_os_str().is_empty()).then(|| dir.join(rel))
}

fn pretty_os(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        "freebsd" => "FreeBSD",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_channel::message::Class;
    use serde_json::json;

    fn here() -> Platform {
        Platform { os: "windows".into(), arch: "x86_64".into() }
    }

    fn offers() -> Vec<CapabilityVersion> {
        vec![CapabilityVersion { name: "core".into(), major: 1, minor: 0 }, CapabilityVersion { name: "ui".into(), major: 0, minor: 1 }]
    }

    fn manifest(extra: serde_json::Value) -> serde_json::Value {
        let mut m = json!({
            "id": "demo", "name": "Demo", "version": "1.0.0",
            "platforms": [{"os": "windows", "arch": "x86_64", "executable": "bin/demo.exe"}],
            "blocks": [{"os": "windows", "arch": "aarch64", "reason": "The solver has no ARM build yet."}],
            "requires": [{"name": "core", "major": 1, "minor": 0}, {"name": "ui", "major": 0, "minor": 1}]
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            m[k] = v.clone();
        }
        m
    }

    fn install(root: &Path, name: &str, manifest: &serde_json::Value, exe: bool) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join(MANIFEST), serde_json::to_vec(manifest).unwrap()).unwrap();
        if exe {
            std::fs::write(dir.join("bin/demo.exe"), b"").unwrap();
        }
        dir
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("craft-discovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn blocked(d: &Discovered) -> &Failure {
        match &d.status {
            Status::Blocked(f) => f,
            Status::Available(s) => panic!("available: {s:?}"),
        }
    }

    #[test]
    fn inside_refuses_windows_and_absolute_and_climbing_paths_on_every_os() {
        let dir = Path::new("addin");
        for bad in ["", "../evil.exe", "a/../../b", "/etc/x", "C:/Windows/notepad.exe", "C:x", "\\\\host\\share\\x", "bin\\..\\..\\x", "bin/a:stream"]
        {
            assert!(inside(dir, bad).is_none(), "{bad:?} must be refused");
        }
        assert_eq!(inside(dir, "bin/demo.exe"), Some(dir.join("bin/demo.exe")));
    }

    #[test]
    fn statuses() {
        let root = scratch("statuses");
        install(&root, "a-ok", &manifest(json!({"id": "a-ok"})), true);
        install(&root, "b-missing-exe", &manifest(json!({"id": "b-missing-exe"})), false);
        install(&root, "c-needs-mesh", &manifest(json!({"id": "c-needs-mesh", "requires": [{"name": "mesh", "major": 1, "minor": 0}]})), true);
        install(
            &root,
            "d-escape",
            &manifest(json!({"id": "d-escape", "platforms": [{"os": "windows", "arch": "x86_64", "executable": "../evil.exe"}]})),
            true,
        );
        install(
            &root,
            "e-absolute",
            &manifest(json!({"id": "e-absolute", "platforms": [{"os": "windows", "arch": "x86_64", "executable": "C:/Windows/notepad.exe"}]})),
            true,
        );
        install(&root, "f-bad-id", &manifest(json!({"id": "Bad Id"})), true);
        std::fs::create_dir_all(root.join("g-garbage")).unwrap();
        std::fs::write(root.join("g-garbage").join(MANIFEST), b"{not json").unwrap();
        std::fs::create_dir_all(root.join("h-not-an-addin")).unwrap();

        let found = discover(std::slice::from_ref(&root), &here(), &offers());
        let names: Vec<_> = found.iter().map(|d| d.dir.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a-ok", "b-missing-exe", "c-needs-mesh", "d-escape", "e-absolute", "f-bad-id", "g-garbage"]);
        let Status::Available(spec) = &found[0].status else { panic!("{:?}", found[0].status) };
        assert_eq!(spec.executable, root.join("a-ok").join("bin/demo.exe"));
        assert_eq!(blocked(&found[1]).code().as_str(), "core.internal");
        let f = blocked(&found[2]);
        assert_eq!((f.class(), f.code().as_str()), (Class::Block, "core.missing_capability"));
        assert!(f.message().contains("mesh@1.0"));
        for d in &found[3..5] {
            assert_eq!(blocked(d).code().as_str(), "core.protocol");
        }
        for d in &found[5..7] {
            assert!(d.manifest.is_none());
            assert!(blocked(d).message().contains("addin.json"));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn transports_default_to_stdio_and_keep_their_order() {
        let root = scratch("transports");
        let spec = |name: &str, extra: serde_json::Value| {
            let dir = install(&root, name, &manifest(extra), true);
            let d = inspect(&dir, &here(), &offers());
            match d.status {
                Status::Available(s) => Ok((s.transports, d.manifest.unwrap().transports)),
                Status::Blocked(f) => Err(f),
            }
        };
        assert_eq!(spec("absent", json!({})).unwrap().0, [Transport::Stdio1]);
        assert_eq!(spec("both", json!({"transports": ["local-1", "stdio-1"]})).unwrap().0, [Transport::Local1, Transport::Stdio1]);
        assert_eq!(spec("only-local", json!({"transports": ["local-1"]})).unwrap().0, [Transport::Local1]);
        // Unknown names are skipped, repeats collapse.
        assert_eq!(spec("newer", json!({"transports": ["quic-9", "stdio-1", "stdio-1"]})).unwrap().0, [Transport::Stdio1]);
        let f = spec("none-known", json!({"transports": ["quic-9"]})).unwrap_err();
        assert!(matches!(f, Failure::Block { remedy: Some(craft_channel::Remedy::UpdateHost), .. }), "{f:?}");
        // An empty list names nothing, so it is not the default.
        assert!(spec("empty", json!({"transports": []})).is_err());
        // The default is not written back out.
        let m: Manifest = serde_json::from_value(manifest(json!({}))).unwrap();
        assert!(serde_json::to_value(&m).unwrap().get("transports").is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn static_workspaces_are_read_and_checked() {
        let root = scratch("workspaces");
        let ws = json!({"id": "study", "name": "Demo", "ribbon": [{"name": "Setup", "groups": [{"name": "Loads", "commands": [{"command": "force", "title": "Force"}]}]}],
            "panels": [{"module": "demo.tree", "zone": "left"}]});
        let dir = install(&root, "ok", &manifest(json!({"workspaces": [ws], "standalone": "https://example.invalid/demo"})), true);
        let m = inspect(&dir, &here(), &offers()).manifest.unwrap();
        assert_eq!(
            (m.workspaces[0].ribbon[0].groups[0].commands[0].command.as_str(), m.standalone.as_str()),
            ("force", "https://example.invalid/demo")
        );
        let dir = install(&root, "bad", &manifest(json!({"workspaces": [{"id": "Bad", "name": "x", "ribbon": [], "panels": []}]})), true);
        assert!(inspect(&dir, &here(), &offers()).manifest.is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_icon_is_a_png_inside_the_folder() {
        let root = scratch("icons");
        let dir = install(&root, "ok", &manifest(json!({"icon": "art/icon.png"})), true);
        std::fs::create_dir_all(dir.join("art")).unwrap();
        std::fs::write(dir.join("art/icon.png"), b"png").unwrap();
        assert_eq!(inspect(&dir, &here(), &offers()).icon(), Some(dir.join("art/icon.png")));
        for (name, icon) in
            [("escape", "../ok/art/icon.png"), ("absolute", "/etc/icon.png"), ("svg", "icon.svg"), ("missing", "none.png"), ("none", "")]
        {
            let dir = install(&root, name, &manifest(json!({"icon": icon})), true);
            std::fs::write(dir.join("icon.svg"), b"<svg/>").unwrap();
            assert_eq!(inspect(&dir, &here(), &offers()).icon(), None, "{name}");
        }
        let dir = install(&root, "big", &manifest(json!({"icon": "icon.png"})), true);
        std::fs::write(dir.join("icon.png"), vec![0u8; (MAX_ICON + 1) as usize]).unwrap();
        assert_eq!(inspect(&dir, &here(), &offers()).icon(), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn platform_blocks_are_decided_before_launch() {
        let root = scratch("platforms");
        let dir = install(&root, "demo", &manifest(json!({})), true);
        let arm = Platform { os: "windows".into(), arch: "aarch64".into() };
        let f = inspect(&dir, &arm, &offers()).status;
        let Status::Blocked(f) = f else { panic!() };
        assert_eq!((f.class(), f.code().as_str()), (Class::Block, "core.platform_unsupported"));
        assert_eq!(f.message(), "Demo is not available here: The solver has no ARM build yet.");
        let mac = Platform { os: "macos".into(), arch: "x86_64".into() };
        let Status::Blocked(f) = inspect(&dir, &mac, &offers()).status else { panic!() };
        assert_eq!(f.message(), "Demo is not available for macOS on x86_64.");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_root_can_be_the_addin_itself_and_oversized_manifests_are_refused() {
        let root = scratch("self");
        let dir = install(&root, "demo", &manifest(json!({})), true);
        assert!(matches!(discover(std::slice::from_ref(&dir), &here(), &offers())[0].status, Status::Available(_)));
        let mut big = manifest(json!({}));
        big["description"] = json!("x".repeat(300 << 10));
        let dir = install(&root, "big", &big, true);
        assert!(inspect(&dir, &here(), &offers()).manifest.is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn two_folders_with_one_id_are_not_both_available_and_the_earlier_root_wins() {
        let (installed, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = install(installed.path(), "a", &manifest(json!({"id": "same"})), true);
        let b = install(dev.path(), "b", &manifest(json!({"id": "same"})), true);
        let found = discover(&[installed.path().to_path_buf(), dev.path().to_path_buf()], &here(), &offers());
        let status_of = |dir: &Path| found.iter().find(|d| d.dir == dir).map(|d| matches!(d.status, Status::Available(_))).unwrap();
        assert!(status_of(&a), "the installed one is available");
        assert!(!status_of(&b), "the developer copy with the same id is blocked");
        // Reversed: the first root wins.
        let found = discover(&[dev.path().to_path_buf(), installed.path().to_path_buf()], &here(), &offers());
        let status_of = |dir: &Path| found.iter().find(|d| d.dir == dir).map(|d| matches!(d.status, Status::Available(_))).unwrap();
        assert!(status_of(&b) && !status_of(&a));
    }
}
