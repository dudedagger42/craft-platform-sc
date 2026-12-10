//! Is this folder the one that was installed (TRANSPORT.md 3.4): the manifest's `files` list with
//! SHA-256 per file, the host's own pin of it, the folder's writability and a signature, checked
//! before every launch with nothing started until all agree.
//!
//! The order is fixed: pin, files, folder, signature, signer. `Unsigned` runs only with
//! "Developer add-ins" on, and a developer add-in is pinned on first use (trust on first use).
//! A pin kept in a settings file the user can write does not stop that user's own malware; it
//! stops every other way the folder could have changed.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use craft_channel::Failure;
use craft_channel::message::core;
use craft_verify::{FileEntry, OpenedFile, Verdict};
use serde::{Deserialize, Serialize};

use crate::discovery::MANIFEST;

/// The largest file the host hashes at launch.
pub const MAX_FILE: u64 = 4 << 30;
/// A signature file is 64 bytes raw or 128 hex characters.
pub const SIGNATURE_FILE: &str = "addin.json.sig";

/// What discovery knows about one folder, for the launch check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustSpec {
    pub dir: PathBuf,
    pub id: String,
    pub name: String,
    pub version: String,
    pub files: Vec<FileEntry>,
    /// The executable, relative to `dir`; it must be one of `files`.
    pub executable: String,
    /// The exact bytes of `addin.json` that discovery parsed to build this launch. The pin and the
    /// signature are checked against these, never against a second read of the file.
    pub manifest: Vec<u8>,
    /// The detached signature over the manifest bytes, when `addin.json.sig` exists.
    pub signature: Option<Vec<u8>>,
}

/// The current [`Pin::format`].
pub const PIN_FORMAT: u32 = 1;

/// What the host recorded when the add-in was installed or first used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    /// Layout of this record. Pins written before the signer became a stable key
    /// (`spki-sha256:`) have 0 and are not trusted any more: an installed add-in has to be
    /// reinstalled, a developer add-in is pinned again.
    #[serde(default)]
    pub format: u32,
    pub version: String,
    /// SHA-256 of `addin.json` itself, so a swapped manifest (another executable, other
    /// requirements) is caught even when every listed file is intact.
    pub manifest_sha256: String,
    /// `craft_verify::pin_of` the files list.
    pub files_pin: String,
    /// Who signed it: the certificate subject, the Team ID, or `ed25519:<key hex>`. None for a
    /// developer add-in pinned on first use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// The signer's name for messages and the UI (the certificate's subject). Never compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_display: Option<String>,
    /// The publisher's ed25519 public key (hex), for detached signatures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_key: Option<String>,
}

/// The host's own record of installed add-ins (`addins.json` in its settings, never in the
/// add-in's folder).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinStore {
    #[serde(default)]
    addins: BTreeMap<String, Pin>,
}

impl PinStore {
    /// A missing file is an empty store; an unreadable one is an error (never silently empty).
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes next to the file and renames over it, so a crash leaves the old store whole.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn get(&self, id: &str) -> Option<&Pin> {
        self.addins.get(id)
    }

    pub fn set(&mut self, id: &str, pin: Pin) {
        self.addins.insert(id.to_owned(), pin);
    }

    pub fn remove(&mut self, id: &str) -> Option<Pin> {
        self.addins.remove(id)
    }
}

/// The host's trust settings, passed with the other host facts.
#[derive(Clone)]
pub struct TrustPolicy {
    /// False skips every check: for tests and tools that start their own programs. A host never
    /// sets it.
    pub enforce: bool,
    /// The "Developer add-ins" switch: lets unsigned add-ins run and pins them on first use.
    pub developer_addins: bool,
    pub pins: Arc<Mutex<PinStore>>,
    /// The folder holding all add-ins; the writability check covers each folder up to it.
    pub root: Option<PathBuf>,
    /// macOS: the Team ID a signed add-in must carry.
    pub mac_team_id: Option<String>,
    /// Use the detached ed25519 signature instead of the OS one. Default: where the OS has no
    /// check (Linux and the like).
    pub detached_signatures: bool,
}

impl TrustPolicy {
    pub fn off() -> Self {
        Self { enforce: false, ..Self::enforcing(Arc::default(), None) }
    }

    pub fn enforcing(pins: Arc<Mutex<PinStore>>, root: Option<PathBuf>) -> Self {
        Self { enforce: true, developer_addins: false, pins, root, mac_team_id: None, detached_signatures: !cfg!(any(windows, target_os = "macos")) }
    }
}

/// What a launch check established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub signer: Option<String>,
    /// The signer's name for the UI.
    pub signer_display: Option<String>,
    /// The pin the folder matched, or the one a developer add-in would get: the caller stores it
    /// with [`PinStore::set`] when `first_use`.
    pub pin: Pin,
    pub first_use: bool,
}

fn untrusted(spec: &TrustSpec, why: impl std::fmt::Display) -> Failure {
    core::Code::AddinUntrusted
        .failure(format!("{} does not match what was installed ({why}). Reinstall or update it.", spec.name))
        .with_remedy(craft_channel::Remedy::UpdateAddin)
}

/// A developer add-in's folder is not what the user allowed: the next step is "Trust this build",
/// not a reinstall.
fn changed_since_allowed(spec: &TrustSpec, what: impl std::fmt::Display) -> Failure {
    core::Code::AddinUntrusted.failure(format!("{} changed since you allowed it ({what}).", spec.name)).with_remedy(craft_channel::Remedy::TrustBuild)
}

fn from_verdict(spec: &TrustSpec, v: Verdict) -> Failure {
    match v {
        Verdict::Tampered { file } => untrusted(spec, format!("{file} changed")),
        Verdict::Untrusted { reason } => untrusted(spec, reason),
        Verdict::Unsigned => untrusted(spec, "unsigned"),
        Verdict::Trusted { .. } => untrusted(spec, "unexpected"),
    }
}

fn manifest_hash(spec: &TrustSpec) -> String {
    craft_verify::to_hex(&craft_verify::sha256_bytes(&spec.manifest))
}

/// A path as the file system compares it: slashes, and case-folded where the file system is
/// case-insensitive.
fn norm(path: &str) -> String {
    let p = path.replace('\\', "/");
    if cfg!(any(windows, target_os = "macos")) { p.to_lowercase() } else { p }
}

/// Nothing in the folder may run or load that the `files` list does not name: every regular file
/// must be listed (except the manifest and its signature) and nothing may be a link. A planted
/// `bin/tool.exe` next to a listed `bin/tool`, a DLL the program imports, a module a script would
/// import all stop here.
fn check_no_extras(spec: &TrustSpec, files: &[FileEntry]) -> Result<(), Failure> {
    use std::collections::HashSet;
    let listed: HashSet<String> = files.iter().map(|f| norm(&f.path)).collect();
    let mut seen = 0usize;
    fn walk(spec: &TrustSpec, listed: &HashSet<String>, dir: &Path, depth: usize, seen: &mut usize) -> Result<(), Failure> {
        if depth > 64 {
            return Err(untrusted(spec, "its folders are nested too deep"));
        }
        let entries = std::fs::read_dir(dir).map_err(|e| untrusted(spec, format!("{}: {e}", dir.display())))?;
        for entry in entries {
            let path = entry.map_err(|e| untrusted(spec, format!("{}: {e}", dir.display())))?.path();
            *seen += 1;
            if *seen > 100_000 {
                return Err(untrusted(spec, "it holds too many files to check"));
            }
            let rel = path
                .strip_prefix(&spec.dir)
                .unwrap_or(&path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let meta = std::fs::symlink_metadata(&path).map_err(|e| untrusted(spec, format!("{rel}: {e}")))?;
            if craft_verify::is_link(&path, &meta) {
                return Err(untrusted(spec, format!("{rel} is a symbolic link or junction")));
            }
            if meta.is_dir() {
                walk(spec, listed, &path, depth + 1, seen)?;
            } else if depth == 0 && matches!(norm(&rel).as_str(), m if m == norm(MANIFEST) || m == norm(SIGNATURE_FILE)) {
                continue;
            } else if !(meta.is_file() && listed.contains(&norm(&rel))) {
                return Err(untrusted(spec, format!("{rel} is not in the manifest's files list")));
            }
        }
        Ok(())
    }
    walk(spec, &listed, &spec.dir, 0, &mut seen)
}

/// [`check_launch_held`] for callers that only want the verdict: the checked files are not kept
/// open. A host that starts the program must use the held form.
pub fn check_launch(policy: &TrustPolicy, spec: &TrustSpec, exe: &Path) -> Result<Verified, Failure> {
    check_launch_held(policy, spec, exe).map(|(v, _)| v)
}

/// Runs the whole launch check for `spec` whose program is `exe`. The listed files come back
/// open, with nobody able to write to or delete them: hold them until the program has been
/// started, so what runs is what was checked.
pub fn check_launch_held(policy: &TrustPolicy, spec: &TrustSpec, exe: &Path) -> Result<(Verified, Vec<OpenedFile>), Failure> {
    let developer = policy.developer_addins;
    let mut stored = policy.pins.lock().map_err(|_| untrusted(spec, "the pin store is unavailable"))?.get(&spec.id).cloned();
    if let Some(pin) = &stored
        && pin.format < PIN_FORMAT
    {
        // An installed pin is exactly one pin_for_install made: it has the publisher's key.
        if pin.publisher_key.is_some() {
            return Err(untrusted(spec, "SolidCraft was updated and needs this add-in reinstalled to check it again"));
        }
        // A developer pin of an older layout is dropped; the add-in is pinned again as on first use.
        stored = None;
    }
    // A pin with no publisher key is the one a developer add-in got on first use (signed or not).
    let dev_pin = stored.as_ref().is_some_and(|p| p.publisher_key.is_none());
    let fail = |why: String| if dev_pin { changed_since_allowed(spec, &why) } else { untrusted(spec, why) };
    // Hashed once: a developer add-in without a list is listed from the folder (through handles),
    // and those hashes are the ones checked.
    let mut held = Vec::new();
    let files: Vec<FileEntry> = if spec.files.is_empty() {
        if !developer {
            return Err(untrusted(spec, "the manifest lists no files to check"));
        }
        let (list, opened) =
            list_and_open(&spec.dir, MAX_ENTRIES, Some(&spec.executable)).map_err(|e| untrusted(spec, format!("its files cannot be listed: {e}")))?;
        held = opened;
        list
    } else {
        spec.files.clone()
    };
    if !files.iter().any(|f| norm(&f.path) == norm(&spec.executable)) {
        return Err(untrusted(spec, format!("the program {} is not in the manifest's files list", spec.executable)));
    }
    let manifest_sha256 = manifest_hash(spec);
    let files_pin = craft_verify::pin_of(&files).map_err(|v| from_verdict(spec, v))?;
    match &stored {
        Some(pin) => {
            if pin.version != spec.version {
                return Err(fail(format!("version {} was installed, this is {}", pin.version, spec.version)));
            }
            if pin.manifest_sha256 != manifest_sha256 {
                return Err(fail(format!("{MANIFEST} changed")));
            }
            if pin.files_pin != files_pin {
                return Err(fail("its list of files changed".into()));
            }
        }
        None if !developer => return Err(untrusted(spec, "it was not installed through the installer")),
        None => {}
    }
    check_exe_name(spec)?;
    if spec.files.is_empty() {
        // Hashed through the handles above just now; nothing to hash again.
    } else {
        held = craft_verify::check_files(&spec.dir, &files, MAX_FILE).map_err(|v| match v {
            Verdict::Tampered { file } => fail(format!("{file} changed")),
            other => from_verdict(spec, other),
        })?;
    }
    check_no_extras(spec, &files).map_err(|f| if dev_pin { changed_since_allowed(spec, f.message()) } else { f })?;
    let root = policy.root.clone().or_else(|| spec.dir.parent().map(Path::to_path_buf)).unwrap_or_else(|| spec.dir.clone());
    craft_verify::check_tree_private(&spec.dir, &root).map_err(|v| from_verdict(spec, v))?;

    let verdict = if policy.detached_signatures {
        let key = stored.as_ref().and_then(|p| p.publisher_key.as_deref()).and_then(parse_key);
        match (&spec.signature, key) {
            (Some(sig), Some(key)) => craft_verify::verify_detached(&spec.manifest, sig, &key),
            (Some(_), None) | (None, _) => Verdict::Unsigned,
        }
    } else {
        os_verdict(&held, &spec.dir.join(&spec.executable), exe, policy.mac_team_id.as_deref())
    };
    let first_use = stored.is_none();
    let (signer, signer_display) = judge(
        spec,
        verdict,
        stored.as_ref().and_then(|p| p.publisher.as_deref()),
        stored.as_ref().and_then(|p| p.publisher_display.as_deref()),
        developer,
    )?;
    let pin = match stored {
        Some(pin) => pin,
        None => Pin {
            format: PIN_FORMAT,
            version: spec.version.clone(),
            manifest_sha256,
            files_pin,
            publisher: signer.clone(),
            publisher_display: signer_display.clone(),
            publisher_key: None,
        },
    };
    Ok((Verified { signer, signer_display, pin, first_use }, held))
}

/// "Trust this build": the user has seen that a developer add-in changed and allows it as it is
/// now. Checks the folder again as for first use and stores the new pin. Only for a developer pin
/// (one with no publisher key): an installed add-in is never re-trusted from here.
pub fn trust_build(policy: &TrustPolicy, spec: &TrustSpec, exe: &Path) -> Result<Verified, Failure> {
    if !policy.developer_addins {
        return Err(untrusted(spec, "turn on Developer add-ins to trust a build"));
    }
    // One lock from the look at the stored pin to the store, so it cannot change in between.
    let mut pins = policy.pins.lock().map_err(|_| untrusted(spec, "the pin store is unavailable"))?;
    // Any pin with a publisher key was made by an install, in whatever layout.
    if pins.get(&spec.id).is_some_and(|p| p.publisher_key.is_some()) {
        return Err(untrusted(spec, "an installed add-in cannot be trusted this way; update or reinstall it"));
    }
    let mut again = policy.clone();
    again.pins = Arc::new(Mutex::new(PinStore::default()));
    let (v, _held) = check_launch_held(&again, spec, exe)?;
    pins.set(&spec.id, v.pin.clone());
    Ok(v)
}

/// Windows runs an extensionless path as path + ".exe" when that exists: an unlisted file. Checked
/// at launch and at install, so a package that could never launch is not installed.
fn check_exe_name(spec: &TrustSpec) -> Result<(), Failure> {
    if cfg!(windows) && !spec.executable.to_ascii_lowercase().ends_with(".exe") {
        return Err(untrusted(spec, format!("the program {} does not end in .exe", spec.executable)));
    }
    Ok(())
}

/// The OS signature check through the handle that was hashed, when `exe` is that file.
fn os_verdict(held: &[OpenedFile], listed_exe: &Path, exe: &Path, mac_team_id: Option<&str>) -> Verdict {
    let same = |a: &Path, b: &Path| norm(&a.to_string_lossy()) == norm(&b.to_string_lossy());
    match held.iter().find(|o| same(o.path(), listed_exe)).filter(|_| same(listed_exe, exe)) {
        Some(opened) => opened.verify_signature(mac_team_id),
        None => craft_verify::verify_executable(exe, mac_team_id),
    }
}

/// The install-time half (the installer's seam, PLAN.md step 5): the folder was unpacked, the
/// publisher's key comes from the signed index record. Checks the files and folder, requires the
/// detached signature over the manifest to verify against `publisher_key`, and on platforms with
/// an OS check (Windows, macOS) also requires the executable's own signature to be trusted. Returns
/// the pin to store, whose publisher is the signer the launch check will see on this platform.
pub fn pin_for_install(policy: &TrustPolicy, spec: &TrustSpec, exe: &Path, publisher_key: &[u8; 32]) -> Result<Pin, Failure> {
    check_exe_name(spec)?;
    let held = craft_verify::check_files(&spec.dir, &spec.files, MAX_FILE).map_err(|v| from_verdict(spec, v))?;
    check_no_extras(spec, &spec.files)?;
    let root = policy.root.clone().or_else(|| spec.dir.parent().map(Path::to_path_buf)).unwrap_or_else(|| spec.dir.clone());
    craft_verify::check_tree_private(&spec.dir, &root).map_err(|v| from_verdict(spec, v))?;
    let sig = spec.signature.as_deref().ok_or_else(|| untrusted(spec, "no signature file"))?;
    let listed = match craft_verify::verify_detached(&spec.manifest, sig, publisher_key) {
        Verdict::Trusted { signer, display } => (signer, display),
        other => return Err(from_verdict(spec, other)),
    };
    let (publisher, display) = if policy.detached_signatures {
        listed
    } else {
        match os_verdict(&held, &spec.dir.join(&spec.executable), exe, policy.mac_team_id.as_deref()) {
            Verdict::Trusted { signer, display } => (signer, display),
            other => return Err(from_verdict(spec, other)),
        }
    };
    Ok(Pin {
        format: PIN_FORMAT,
        version: spec.version.clone(),
        manifest_sha256: manifest_hash(spec),
        files_pin: craft_verify::pin_of(&spec.files).map_err(|v| from_verdict(spec, v))?,
        publisher: Some(publisher),
        publisher_display: Some(display),
        publisher_key: Some(craft_verify::to_hex(publisher_key)),
    })
}

/// Trusted signers must match the pinned publisher; unsigned runs only for developers; everything
/// else blocks. Returns the signer and its display name when there is one. Messages name the
/// signers by display name.
fn judge(
    spec: &TrustSpec,
    verdict: Verdict,
    pinned_publisher: Option<&str>,
    pinned_display: Option<&str>,
    developer: bool,
) -> Result<(Option<String>, Option<String>), Failure> {
    match verdict {
        Verdict::Trusted { signer, display } => match pinned_publisher {
            Some(p) if p != signer => Err(untrusted(spec, format!("signed by {display}, installed from {}", pinned_display.unwrap_or(p)))),
            _ => Ok((Some(signer), Some(display))),
        },
        Verdict::Unsigned if developer && pinned_publisher.is_none() => Ok((None, None)),
        Verdict::Unsigned if pinned_publisher.is_some() => Err(untrusted(spec, "it was signed when installed and is not now")),
        Verdict::Unsigned => Err(untrusted(spec, "it is not signed; turn on Developer add-ins to run unsigned add-ins")),
        other => Err(from_verdict(spec, other)),
    }
}

fn parse_key(hex: &str) -> Option<[u8; 32]> {
    let b = craft_channel::auth::from_hex(hex)?;
    b.try_into().ok()
}

/// The signature file next to the manifest: 64 raw bytes or 128 hex characters.
pub fn read_signature(dir: &Path) -> Option<Vec<u8>> {
    let path = dir.join(SIGNATURE_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() == 64 {
        return Some(bytes);
    }
    craft_channel::auth::from_hex(std::str::from_utf8(&bytes).ok()?.trim()).filter(|b| b.len() == 64)
}

/// The most entries (files and folders) the host lists or walks in one add-in folder.
pub const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;
/// Handles kept open by [`list_and_open`] besides the program itself: a developer add-in's few
/// DLLs, not a `node_modules`.
const KEEP_HANDLES: usize = 256;

/// The `files` list for a folder: every regular file except the manifest and its signature,
/// sorted, with SHA-256. Symlinks are refused, and so are more than [`MAX_ENTRIES`] entries or
/// folders nested over 64 deep. Used by the packaging step (`cargo xtask add-files`).
pub fn manifest_files(dir: &Path) -> io::Result<Vec<FileEntry>> {
    list_and_open(dir, MAX_ENTRIES, None).map(|(list, _)| list)
}

/// [`manifest_files`] that hashes each file through a handle opened without following links, and
/// returns the handles still open for `keep` (matched like a listed path) and the first
/// [`KEEP_HANDLES`] others, so the caller need not hash again.
fn list_and_open(dir: &Path, max_entries: usize, keep: Option<&str>) -> io::Result<(Vec<FileEntry>, Vec<OpenedFile>)> {
    struct State {
        out: Vec<FileEntry>,
        held: Vec<OpenedFile>,
        seen: usize,
        max: usize,
        keep: Option<String>,
    }
    fn walk(root: &Path, dir: &Path, depth: usize, st: &mut State) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("folders nested more than {MAX_DEPTH} deep")));
        }
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            st.seen += 1;
            if st.seen > st.max {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("more than {} files and folders", st.max)));
            }
            let meta = std::fs::symlink_metadata(&path)?;
            let rel = path.strip_prefix(root).map_err(io::Error::other)?;
            let rel_text = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            if craft_verify::is_link(&path, &meta) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{rel_text} is a symbolic link")));
            }
            if meta.is_dir() {
                walk(root, &path, depth + 1, st)?;
            } else if rel_text != MANIFEST && rel_text != SIGNATURE_FILE {
                let mut opened = OpenedFile::open(&path)?;
                let hash = opened.sha256(MAX_FILE)?;
                let is_keep = st.keep.as_deref().is_some_and(|k| k == norm(&rel_text));
                if st.keep.is_some() && (is_keep || st.held.len() < KEEP_HANDLES) {
                    st.held.push(opened);
                }
                st.out.push(FileEntry { path: rel_text, sha256: craft_verify::to_hex(&hash) });
            }
        }
        Ok(())
    }
    let mut st = State { out: Vec::new(), held: Vec::new(), seen: 0, max: max_entries, keep: keep.map(norm) };
    walk(dir, dir, 0, &mut st)?;
    st.out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((st.out, st.held))
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_verify::{sign_files, to_hex};

    const KEY: [u8; 32] = [7; 32];

    fn public() -> [u8; 32] {
        ed25519_dalek::SigningKey::from_bytes(&KEY).verifying_key().to_bytes()
    }

    struct Folder {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        dir: PathBuf,
    }

    fn folder() -> Folder {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let dir = root.join("demo");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/demo.exe"), b"program bytes").unwrap();
        std::fs::write(dir.join("data.bin"), b"data").unwrap();
        std::fs::write(dir.join(MANIFEST), br#"{"id":"demo"}"#).unwrap();
        Folder { _tmp: tmp, root, dir }
    }

    fn manifest_of(s: &TrustSpec) -> Vec<u8> {
        s.manifest.clone()
    }

    fn spec(f: &Folder) -> TrustSpec {
        TrustSpec {
            dir: f.dir.clone(),
            id: "demo".into(),
            name: "Demo".into(),
            version: "1.0.0".into(),
            files: manifest_files(&f.dir).unwrap(),
            executable: "bin/demo.exe".into(),
            manifest: std::fs::read(f.dir.join(MANIFEST)).unwrap(),
            signature: None,
        }
    }

    fn policy(f: &Folder, developer: bool) -> TrustPolicy {
        let mut p = TrustPolicy::enforcing(Arc::default(), Some(f.root.clone()));
        p.developer_addins = developer;
        p.detached_signatures = true;
        p
    }

    fn pin(policy: &TrustPolicy, s: &TrustSpec, publisher: Option<&str>) {
        let v = check_launch(
            &{
                let mut d = policy.clone();
                d.developer_addins = true;
                d.pins = Arc::default();
                d
            },
            s,
            &s.dir.join(&s.executable),
        )
        .unwrap();
        let mut pin = v.pin;
        pin.publisher = publisher.map(str::to_owned);
        pin.publisher_key = publisher.map(|_| to_hex(&public()));
        policy.pins.lock().unwrap().set(&s.id, pin);
    }

    fn blocked<T>(r: Result<T, Failure>) -> String {
        let Err(f) = r else { panic!("should be blocked") };
        assert_eq!((f.class(), f.code().as_str()), (craft_channel::message::Class::Block, "core.addin_untrusted"), "{f:?}");
        assert!(matches!(f, Failure::Block { remedy: Some(craft_channel::Remedy::UpdateAddin | craft_channel::Remedy::TrustBuild), .. }));
        format!("{} {f:?}", f.message())
    }

    #[test]
    fn the_files_list_is_generated_sorted_and_excludes_the_manifest_and_signature() {
        let f = folder();
        std::fs::write(f.dir.join(SIGNATURE_FILE), [0u8; 64]).unwrap();
        let files = manifest_files(&f.dir).unwrap();
        assert_eq!(files.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["bin/demo.exe", "data.bin"]);
        assert!(files.iter().all(|e| e.sha256.len() == 64));
    }

    #[test]
    fn a_developer_addin_runs_unsigned_and_is_pinned_on_first_use() {
        let f = folder();
        let s = spec(&f);
        let v = check_launch(&policy(&f, true), &s, &s.dir.join("bin/demo.exe")).unwrap();
        assert!(v.first_use && v.signer.is_none());
        // Without the switch and without a pin: not installed, so it does not start.
        assert!(blocked(check_launch(&policy(&f, false), &s, &s.dir.join("bin/demo.exe"))).contains("not installed through the installer"));
    }

    #[test]
    fn the_tampered_folder_row_blocks_before_launch() {
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        pin(&p, &s, None);
        assert!(!check_launch(&p, &s, &exe).unwrap().first_use);
        // A flipped byte in the program.
        std::fs::write(&exe, b"program bytez").unwrap();
        assert!(blocked(check_launch(&p, &s, &exe)).contains("bin/demo.exe changed"));
        std::fs::write(&exe, b"program bytes").unwrap();
        // A swapped manifest, with every listed file intact.
        std::fs::write(f.dir.join(MANIFEST), br#"{"id":"demo","platforms":[{"executable":"data.bin"}]}"#).unwrap();
        assert!(blocked(check_launch(&p, &spec(&f), &exe)).contains("addin.json changed"));
        // The launch uses the bytes discovery parsed: a swap on disk that discovery never saw does
        // not change what is checked.
        assert!(check_launch(&p, &s, &exe).is_ok());
        std::fs::write(f.dir.join(MANIFEST), br#"{"id":"demo"}"#).unwrap();
        // A changed files list (a file added), or a different version.
        let mut more = s.clone();
        more.files.push(FileEntry { path: "evil.dll".into(), sha256: "0".repeat(64) });
        assert!(blocked(check_launch(&p, &more, &exe)).contains("list of files changed"));
        let mut newer = s.clone();
        newer.version = "9.9.9".into();
        assert!(blocked(check_launch(&p, &newer, &exe)).contains("version 1.0.0 was installed"));
        // `executable` pointing at a file that is not in the list, or missing on disk.
        let mut elsewhere = s.clone();
        elsewhere.executable = "other.exe".into();
        assert!(blocked(check_launch(&p, &elsewhere, &exe)).contains("not in the manifest's files list"));
        std::fs::remove_file(f.dir.join("data.bin")).unwrap();
        assert!(blocked(check_launch(&p, &s, &exe)).contains("data.bin changed"));
        std::fs::write(f.dir.join("data.bin"), b"data").unwrap();
        assert!(check_launch(&p, &s, &exe).is_ok(), "restored, it runs again");
    }

    #[test]
    fn a_signed_addin_runs_without_the_developer_switch_and_signers_are_compared() {
        let f = folder();
        let mut s = spec(&f);
        s.signature = Some(sign_files(&manifest_of(&s), &KEY).unwrap().to_vec());
        let exe = s.dir.join("bin/demo.exe");
        let signer = format!("ed25519:{}", to_hex(&public()));
        let p = policy(&f, false);
        pin(&p, &s, Some(&signer));
        let v = check_launch(&p, &s, &exe).unwrap();
        assert_eq!(v.signer.as_deref(), Some(signer.as_str()));
        // The signature of other bytes, a corrupted one, a missing one after it was signed.
        let mut forged = s.clone();
        forged.signature = Some(sign_files(b"{}", &KEY).unwrap().to_vec());
        assert!(blocked(check_launch(&p, &forged, &exe)).contains("signature"));
        let mut missing = s.clone();
        missing.signature = None;
        assert!(blocked(check_launch(&p, &missing, &exe)).contains("signed when installed"));
        // Signed by a key other than the pinned publisher.
        let other = sign_files(&manifest_of(&s), &[9; 32]).unwrap().to_vec();
        let mut wrong = s.clone();
        wrong.signature = Some(other);
        assert!(blocked(check_launch(&p, &wrong, &exe)).contains("signature"));
        // The same list pinned to a different publisher name: the signer no longer matches.
        pin(&p, &s, Some("ed25519:someone-else"));
        assert!(blocked(check_launch(&p, &s, &exe)).contains("signed by"));
    }

    #[test]
    fn installing_pins_the_publisher_and_a_launch_then_needs_no_developer_switch() {
        let f = folder();
        let mut s = spec(&f);
        let exe = s.dir.join("bin/demo.exe");
        let p = policy(&f, false);
        // No signature, a forged one, and a signature by another key are all refused at install.
        assert!(blocked(pin_for_install(&p, &s, &exe, &public())).contains("no signature"));
        s.signature = Some(sign_files(&manifest_of(&s), &[9; 32]).unwrap().to_vec());
        assert!(blocked(pin_for_install(&p, &s, &exe, &public())).contains("signature"));
        s.signature = Some(sign_files(&manifest_of(&s), &KEY).unwrap().to_vec());
        let pin = pin_for_install(&p, &s, &exe, &public()).unwrap();
        assert_eq!(pin.publisher.as_deref(), Some(format!("ed25519:{}", to_hex(&public())).as_str()));
        p.pins.lock().unwrap().set("demo", pin);
        assert!(check_launch(&p, &s, &exe).is_ok());
        // A file changed after install is caught at install time too.
        std::fs::write(f.dir.join("data.bin"), b"other").unwrap();
        assert!(blocked(pin_for_install(&p, &s, &exe, &public())).contains("data.bin changed"));
    }

    #[test]
    fn pins_survive_a_round_trip_and_an_unreadable_store_is_an_error() {
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        pin(&p, &s, None);
        let file = f.root.join("addins.json");
        p.pins.lock().unwrap().save(&file).unwrap();
        assert_eq!(PinStore::load(&file).unwrap(), *p.pins.lock().unwrap());
        assert_eq!(PinStore::load(&f.root.join("missing.json")).unwrap(), PinStore::default());
        std::fs::write(&file, b"{not json").unwrap();
        assert!(PinStore::load(&file).is_err());
    }

    #[test]
    fn a_missing_trust_record_or_files_list_blocks_a_host_that_enforces() {
        let f = folder();
        let mut s = spec(&f);
        s.files.clear();
        assert!(blocked(check_launch(&policy(&f, false), &s, &s.dir.join("bin/demo.exe"))).contains("lists no files"));
    }

    #[cfg(unix)]
    #[test]
    fn a_group_writable_folder_blocks() {
        use std::os::unix::fs::PermissionsExt;
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        std::fs::set_permissions(&f.dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(blocked(check_launch(&p, &s, &s.dir.join("bin/demo.exe"))).contains("writ"));
    }

    #[test]
    fn files_the_manifest_does_not_list_block_the_launch() {
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        pin(&p, &s, None);
        assert!(check_launch(&p, &s, &exe).is_ok());
        // A planted program next to the listed one, and a planted DLL the program would load.
        for planted in ["bin/demo2.exe", "bin/version.dll"] {
            std::fs::write(f.dir.join(planted), b"planted").unwrap();
            assert!(blocked(check_launch(&p, &s, &exe)).contains(&format!("{planted} is not in the manifest")), "{planted}");
            std::fs::remove_file(f.dir.join(planted)).unwrap();
        }
        // The signature file next to the manifest is allowed.
        std::fs::write(f.dir.join(SIGNATURE_FILE), [0u8; 64]).unwrap();
        assert!(check_launch(&p, &s, &exe).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_an_extensionless_program_is_refused_because_it_would_run_as_dot_exe() {
        let f = folder();
        std::fs::write(f.dir.join("bin/tool"), b"listed").unwrap();
        std::fs::write(f.dir.join("bin/tool.exe"), b"planted").unwrap();
        let mut s = spec(&f);
        s.executable = "bin/tool".into();
        let msg = blocked(check_launch(&policy(&f, true), &s, &s.dir.join("bin/tool")));
        assert!(msg.contains("does not end in .exe"), "{msg}");
        // The install check refuses it too, instead of installing what could never launch.
        let mut signed = s.clone();
        signed.signature = Some(sign_files(&signed.manifest, &KEY).unwrap().to_vec());
        let msg = blocked(pin_for_install(&policy(&f, false), &signed, &signed.dir.join("bin/tool"), &public()));
        assert!(msg.contains("does not end in .exe"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_anywhere_in_the_folder_blocks_the_launch() {
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        pin(&p, &s, None);
        std::os::unix::fs::symlink("/etc/passwd", f.dir.join("bin/link")).unwrap();
        assert!(blocked(check_launch(&p, &s, &exe)).contains("symbolic link"));
    }

    #[test]
    fn a_developer_addin_with_no_files_list_is_pinned_by_what_the_folder_holds() {
        let f = folder();
        let mut s = spec(&f);
        s.files.clear();
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        let first = check_launch(&p, &s, &exe).unwrap();
        assert!(first.first_use);
        p.pins.lock().unwrap().set(&s.id, first.pin);
        assert!(!check_launch(&p, &s, &exe).unwrap().first_use);
        // The program swapped after first use is noticed, though the manifest lists nothing.
        std::fs::write(&exe, b"another program").unwrap();
        assert!(blocked(check_launch(&p, &s, &exe)).contains("list of files changed"));
    }

    #[test]
    fn the_signature_covers_the_whole_manifest_not_just_the_files_list() {
        let f = folder();
        let mut s = spec(&f);
        s.signature = Some(sign_files(&s.manifest, &KEY).unwrap().to_vec());
        let p = policy(&f, false);
        let exe = s.dir.join("bin/demo.exe");
        assert!(pin_for_install(&p, &s, &exe, &public()).is_ok());
        // Same files, same list; only `executable`, `transports` or `requires` edited in addin.json.
        let mut edited = s.clone();
        edited.manifest = br#"{"id":"demo","transports":["stdio-1"]}"#.to_vec();
        assert!(blocked(pin_for_install(&p, &edited, &exe, &public())).contains("signature"));
    }

    #[test]
    fn a_file_a_developer_addin_writes_into_its_folder_is_a_changed_build_and_trusting_it_runs() {
        let f = folder();
        let mut s = spec(&f);
        s.files.clear();
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        let first = check_launch(&p, &s, &exe).unwrap();
        p.pins.lock().unwrap().set(&s.id, first.pin);
        assert!(check_launch(&p, &s, &exe).is_ok());
        // A .pyc (or a log) written by the add-in itself.
        std::fs::write(f.dir.join("bin/demo.cpython-312.pyc"), b"bytecode").unwrap();
        let Err(failure) = check_launch(&p, &s, &exe) else { panic!("a changed folder ran") };
        assert!(failure.message().contains("Demo changed since you allowed it"), "{failure:?}");
        assert!(matches!(failure, Failure::Block { remedy: Some(craft_channel::Remedy::TrustBuild), .. }), "{failure:?}");
        // Trust this build: pinned as it is now, and it runs again.
        trust_build(&p, &s, &exe).unwrap();
        assert!(!check_launch(&p, &s, &exe).unwrap().first_use);
        // Not without the Developer add-ins switch.
        let mut off = p.clone();
        off.developer_addins = false;
        assert!(trust_build(&off, &s, &exe).is_err());
    }

    #[test]
    fn an_installed_addin_is_never_re_trusted_from_the_build_path() {
        let f = folder();
        let mut s = spec(&f);
        s.signature = Some(sign_files(&s.manifest, &KEY).unwrap().to_vec());
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        let pin = pin_for_install(&p, &s, &exe, &public()).unwrap();
        p.pins.lock().unwrap().set("demo", pin);
        std::fs::write(f.dir.join("bin/extra.pyc"), b"x").unwrap();
        let msg = blocked(check_launch(&p, &s, &exe));
        assert!(msg.contains("not in the manifest"), "{msg}");
        std::fs::remove_file(f.dir.join("bin/extra.pyc")).unwrap();
        assert!(blocked(trust_build(&p, &s, &exe)).contains("cannot be trusted this way"));
        assert!(p.pins.lock().unwrap().get("demo").unwrap().publisher_key.is_some());
    }

    #[test]
    fn more_entries_than_the_limit_are_refused_instead_of_hashed() {
        let f = folder();
        let err = list_and_open(&f.dir, 2, None).expect_err("three entries over a limit of two");
        assert!(err.to_string().contains("more than 2 files and folders"), "{err}");
        assert!(list_and_open(&f.dir, 10, None).is_ok());
        // Through the launch check too: a developer add-in with no list fails closed.
        let mut s = spec(&f);
        s.files.clear();
        let deep = (0..70).fold(f.dir.clone(), |d, i| d.join(format!("d{i}")));
        std::fs::create_dir_all(&deep).unwrap();
        let msg = blocked(check_launch(&policy(&f, true), &s, &s.dir.join("bin/demo.exe")));
        assert!(msg.contains("cannot be listed") && msg.contains("nested"), "{msg}");
    }

    #[test]
    fn pins_from_an_older_layout_are_reinstalled_or_dropped_and_names_are_display_names() {
        let f = folder();
        let mut s = spec(&f);
        s.signature = Some(sign_files(&s.manifest, &KEY).unwrap().to_vec());
        let exe = s.dir.join("bin/demo.exe");
        let p = policy(&f, true);
        // Installed, written before the format existed: reinstall.
        let mut old = pin_for_install(&p, &s, &exe, &public()).unwrap();
        old.format = 0;
        p.pins.lock().unwrap().set("demo", old);
        assert!(blocked(check_launch(&p, &s, &exe)).contains("needs this add-in reinstalled"));
        // Developer pin of the old layout: dropped, pinned again as first use.
        let mut dev = check_launch(&policy(&f, true), &s, &exe).unwrap().pin;
        dev.format = 0;
        dev.publisher = None;
        dev.publisher_key = None;
        p.pins.lock().unwrap().set("demo", dev);
        assert!(check_launch(&p, &s, &exe).unwrap().first_use);
        // A signer mismatch names both signers as people read them.
        let spec2 = spec(&f);
        let verdict = Verdict::Trusted { signer: "spki-sha256:bb".into(), display: "Evil Ltd".into() };
        let Err(e) = judge(&spec2, verdict, Some("spki-sha256:aa"), Some("Contoso"), false) else { panic!("a different signer passed") };
        assert!(e.message().contains("signed by Evil Ltd, installed from Contoso") && !e.message().contains("spki"), "{}", e.message());
    }

    #[test]
    fn a_signed_developer_addin_that_changed_gets_trust_this_build_not_reinstall() {
        let f = folder();
        let s = spec(&f);
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        // A developer pin whose build was signed (a publisher, but no publisher key: not installed).
        pin(&p, &s, None);
        {
            let mut pins = p.pins.lock().unwrap();
            let mut pin = pins.get("demo").unwrap().clone();
            pin.publisher = Some("spki-sha256:aa".into());
            pins.set("demo", pin);
        }
        std::fs::write(f.dir.join("bin/log.txt"), b"x").unwrap();
        let Err(e) = check_launch(&p, &s, &exe) else { panic!("a changed folder ran") };
        assert!(matches!(e, Failure::Block { remedy: Some(craft_channel::Remedy::TrustBuild), .. }), "{e:?}");
        // Old layout: dropped and pinned again, not "reinstall".
        std::fs::remove_file(f.dir.join("bin/log.txt")).unwrap();
        p.pins.lock().unwrap().remove("demo");
        pin(&p, &s, None);
        {
            let mut pins = p.pins.lock().unwrap();
            let mut pin = pins.get("demo").unwrap().clone();
            pin.format = 0;
            pin.publisher = Some("CN=Dev".into());
            pins.set("demo", pin);
        }
        assert!(check_launch(&p, &s, &exe).unwrap().first_use);
    }

    #[test]
    fn an_installed_pin_in_the_old_layout_is_never_re_trusted() {
        let f = folder();
        let mut s = spec(&f);
        s.signature = Some(sign_files(&s.manifest, &KEY).unwrap().to_vec());
        let p = policy(&f, true);
        let exe = s.dir.join("bin/demo.exe");
        let mut old = pin_for_install(&p, &s, &exe, &public()).unwrap();
        old.format = 0;
        p.pins.lock().unwrap().set("demo", old.clone());
        assert!(blocked(trust_build(&p, &s, &exe)).contains("cannot be trusted this way"));
        assert_eq!(p.pins.lock().unwrap().get("demo"), Some(&old), "the installed pin was replaced");
    }

    #[test]
    fn the_link_test_is_the_tag_based_one_from_craft_verify() {
        // Ordinary files and folders are not links (a cloud placeholder or a compressed file would
        // not be either: only symlinks and junctions count).
        let f = folder();
        for path in [f.dir.join("data.bin"), f.dir.join("bin")] {
            let meta = std::fs::symlink_metadata(&path).unwrap();
            assert!(!craft_verify::is_link(&path, &meta), "{}", path.display());
        }
        assert!(check_no_extras(&spec(&f), &spec(&f).files).is_ok());
    }
}
