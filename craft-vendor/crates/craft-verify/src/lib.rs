//! Trust checks for an add-in folder (TRANSPORT.md 3.4, checklist items 16 and 19).
//!
//! Pieces the host combines at launch:
//! - [`pin_of`] / [`check_pin`]: one digest over a manifest's `files` list, to store in the host's settings.
//! - [`check_files`]: every listed file still has its listed SHA-256 (streamed, size-bounded).
//! - [`check_folder_private`]: nobody but the user (and root / administrators / SYSTEM) can change the folder.
//! - [`verify_executable`]: the OS's own code-signature check (Authenticode, macOS code signing).
//! - [`verify_detached`] / [`sign_files`]: an ed25519 signature over the manifest bytes, for platforms with no OS check.
//!
//! Failures are values of [`Verdict`], never panics.
#![cfg(not(target_arch = "wasm32"))]

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(unix, windows)))]
compile_error!("craft-verify supports Windows and Unix only");

/// The outcome of a trust check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Verified. `signer` is the identity to pin: `spki-sha256:<hex>` of the leaf certificate (Authenticode), the
    /// Team ID (macOS), or `ed25519:<public key hex>` (detached). It never changes with a certificate renewal that
    /// keeps the key, and cannot be imitated by another organisation's certificate with the same name.
    /// `display` is for the UI only (the certificate's subject name, the Team ID, or the same as `signer`); never
    /// compare or pin it.
    Trusted { signer: String, display: String },
    /// Nothing to verify: the file carries no signature (or the platform has no OS check).
    Unsigned,
    /// A listed file is missing or its content changed.
    Tampered { file: String },
    /// Anything else that means "do not run this": bad signature, unknown signer, unsafe folder, malformed manifest.
    Untrusted { reason: String },
}

/// One entry of a manifest's `files` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Path relative to the add-in folder. Must not be absolute or contain `..`.
    pub path: String,
    /// Lowercase or uppercase hex SHA-256 of the file's bytes.
    pub sha256: String,
}

fn untrusted(reason: impl Into<String>) -> Verdict {
    Verdict::Untrusted { reason: reason.into() }
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 15), 16).unwrap_or('0'));
    }
    out
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = char::from(*bytes.get(i * 2)?).to_digit(16)?;
        let lo = char::from(*bytes.get(i * 2 + 1)?).to_digit(16)?;
        *slot = (hi * 16 + lo) as u8;
    }
    Some(out)
}

/// SHA-256 of a file, read in 64 KiB chunks. Fails with `InvalidData` as soon as the file turns out longer than
/// `max_bytes`, so a huge or endless file cannot stall or exhaust the host.
pub fn sha256_file(path: &Path, max_bytes: u64) -> io::Result<[u8; 32]> {
    hash_reader(&mut File::open(path)?, max_bytes)
}

/// Whether `meta` (from `symlink_metadata(path)`) is a symbolic link or junction. Windows looks at the
/// reparse tag: only name-surrogate tags count, so cloud placeholders and compressed files are files.
pub fn is_link(path: &Path, meta: &std::fs::Metadata) -> bool {
    sys::is_link(path, meta)
}

/// SHA-256 of bytes already in memory.
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hash_reader(file: &mut File, max_bytes: u64) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max_bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("file is larger than the {max_bytes} byte limit")));
        }
        hasher.update(buf.get(..n).unwrap_or_default());
    }
    Ok(hasher.finalize().into())
}

/// A file opened for checking and then running, with the strongest guarantee each platform offers.
///
/// - **Windows:** opened with `FILE_SHARE_READ` only, so nobody else can open it for writing, deleting or renaming while
///   this value lives (nor rename the folders above it). Hash it and check its signature through this one handle and keep
///   it until the program has been started; what ran is what was checked. Links are refused before the open, by reparse
///   tag (symbolic links and junctions only; cloud placeholders and compressed files are ordinary files).
/// - **Linux:** opened with `O_NOFOLLOW`. An open descriptor does **not** stop other writers or a rename, and
///   `Command::spawn` resolves the path again. The real protection is [`check_tree_private`] (nobody else can write
///   there). To run exactly the checked file use [`OpenedFile::exec_path`], which names the descriptor itself; it works for
///   native executables, not for `#!` scripts (the interpreter would see a closed descriptor).
/// - **macOS and other Unix:** `O_NOFOLLOW` only, and signatures are checked by path. Rely on [`check_tree_private`].
#[must_use = "keep the handle open until the program has been spawned"]
#[derive(Debug)]
pub struct OpenedFile {
    file: File,
    path: PathBuf,
}

impl OpenedFile {
    /// Fails with `InvalidInput` for a symbolic link, junction or anything that is not a regular file.
    pub fn open(path: &Path) -> io::Result<OpenedFile> {
        let before = std::fs::symlink_metadata(path)?;
        if sys::is_link(path, &before) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "is a symbolic link or junction"));
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        sys::restrict_open(&mut options);
        let file = options.open(path).map_err(sys::refine_open_error)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file (a link, a folder or a device)"));
        }
        Ok(OpenedFile { file, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Linux: a path that runs exactly this open file (`/proc/self/fd/<n>`), whatever happens to the original path.
    /// Valid in this process and in a child forked from it up to its `exec`. Pass it as the program and set `arg0` to the
    /// original name. Native executables only, and the descriptor must still be open when the child execs.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn exec_path(&self) -> PathBuf {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// SHA-256 of the whole file from the start, through the held handle. Bounded like [`sha256_file`].
    pub fn sha256(&mut self, max_bytes: u64) -> io::Result<[u8; 32]> {
        self.file.seek(SeekFrom::Start(0))?;
        hash_reader(&mut self.file, max_bytes)
    }

    /// The OS code-signature check of this file, through the same handle where the OS allows it (Windows:
    /// `WinVerifyTrust` with `hFile`; macOS has no handle-based API and checks the path, so keep the folder private).
    pub fn verify_signature(&self, mac_team_id: Option<&str>) -> Verdict {
        sys::verify_opened(self, mac_team_id)
    }
}

/// The files list in a fixed form: sorted by path, `path NUL hash LF` per entry. Rejects duplicates, bad hashes and
/// paths that could leave the folder.
fn canonical(files: &[FileEntry]) -> Result<Vec<u8>, String> {
    let mut entries: Vec<(&str, String)> = Vec::with_capacity(files.len());
    for f in files {
        check_relative(&f.path)?;
        let hash = parse_hex32(&f.sha256).ok_or_else(|| format!("{}: not a SHA-256 hex digest", f.path))?;
        entries.push((f.path.as_str(), to_hex(&hash)));
    }
    entries.sort();
    if entries.windows(2).any(|w| w.first().map(|e| e.0) == w.get(1).map(|e| e.0)) {
        return Err("a file is listed twice".into());
    }
    let mut out = Vec::new();
    for (path, hash) in entries {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
        out.extend_from_slice(hash.as_bytes());
        out.push(b'\n');
    }
    Ok(out)
}

fn check_relative(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    // A files list is read on every OS: Windows drive letters and backslashes are refused on all of them.
    if path.is_empty() || path.contains(['\0', '\\', ':']) || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("{path:?} is not a relative path inside the add-in folder"));
    }
    Ok(())
}

/// The pin to store for a manifest: SHA-256 over the canonical files list, as hex. Order of entries does not matter.
pub fn pin_of(files: &[FileEntry]) -> Result<String, Verdict> {
    let list = canonical(files).map_err(untrusted)?;
    let mut hasher = Sha256::new();
    hasher.update(b"craft-pin-1\0");
    hasher.update(&list);
    Ok(to_hex(&hasher.finalize()))
}

/// The files list still matches the pin recorded at install.
pub fn check_pin(files: &[FileEntry], pin: &str) -> Result<(), Verdict> {
    if pin_of(files)?.eq_ignore_ascii_case(pin) { Ok(()) } else { Err(untrusted("the manifest's files list differs from the pinned one")) }
}

/// Every listed file exists under `root` as a regular file (not a link) with the listed hash. `Tampered` names the
/// first file that is missing or differs; `Untrusted` is for malformed entries, links and oversized files.
///
/// The files are hashed through handles that are returned still open (Windows: nobody can write to or delete them
/// meanwhile). Hold them until the program has been spawned; dropping them early re-opens the check-to-use gap.
pub fn check_files(root: &Path, files: &[FileEntry], max_file_bytes: u64) -> Result<Vec<OpenedFile>, Verdict> {
    canonical(files).map_err(untrusted)?;
    let mut held = Vec::with_capacity(files.len());
    for f in files {
        let path = root.join(&f.path);
        let tampered = || Verdict::Tampered { file: f.path.clone() };
        let mut opened = match OpenedFile::open(&path) {
            Ok(o) => o,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(tampered()),
            Err(e) => return Err(untrusted(format!("{}: {e}", f.path))),
        };
        let expected = parse_hex32(&f.sha256).ok_or_else(|| untrusted("bad digest"))?;
        match opened.sha256(max_file_bytes) {
            Ok(actual) if actual == expected => {}
            Ok(_) => return Err(tampered()),
            Err(e) => return Err(untrusted(format!("{}: {e}", f.path))),
        }
        held.push(opened);
    }
    Ok(held)
}

/// `folder` and each parent up to and including `root` can be changed only by the current user and the system's own
/// accounts. Unix: owner is this user or root and no group/other write bit. Windows: no allow-ACE giving write to
/// anyone but this user, SYSTEM, Administrators or TrustedInstaller. Parents above `root` are not examined.
///
/// None of these folders may be a symbolic link or junction: a link's target is not what is being checked, and whoever
/// can retarget the link can swap the add-in between this check and the spawn. So a developer folder made with
/// `mklink /J` or `ln -s` is refused; copy or install the add-in into the folder instead. `folder` must lie lexically
/// under `root` (no `..`), and the path given here is the path to spawn from.
pub fn check_folder_private(folder: &Path, root: &Path) -> Result<(), Verdict> {
    if folder.components().any(|c| matches!(c, Component::ParentDir)) || !folder.starts_with(root) {
        return Err(untrusted(format!("{} is not directly inside {}", folder.display(), root.display())));
    }
    let mut dir = folder;
    loop {
        let meta = std::fs::symlink_metadata(dir).map_err(|e| untrusted(format!("{}: {e}", dir.display())))?;
        if sys::is_link(dir, &meta) {
            return Err(untrusted(format!("{} is a symbolic link or junction; use a real folder", dir.display())));
        }
        sys::check_path_private(dir).map_err(|why| untrusted(format!("{}: {why}", dir.display())))?;
        if dir == root {
            return Ok(());
        }
        dir = dir.parent().ok_or_else(|| untrusted("reached the file system root before the add-ins root"))?;
    }
}

/// [`check_folder_private`] plus everything inside `folder`: every subdirectory and file must be changeable only by
/// the user and the system's own accounts (Unix: owner and no group/other write; Windows: the DACLs of the
/// directories and of the files themselves), and nothing may be a symbolic link or junction.
pub fn check_tree_private(folder: &Path, root: &Path) -> Result<(), Verdict> {
    check_folder_private(folder, root)?;
    let mut seen = 0usize;
    walk_private(folder, 0, &mut seen)
}

const MAX_TREE_ENTRIES: usize = 100_000;
const MAX_TREE_DEPTH: usize = 64;

fn walk_private(dir: &Path, depth: usize, seen: &mut usize) -> Result<(), Verdict> {
    if depth > MAX_TREE_DEPTH {
        return Err(untrusted(format!("{} is nested more than {MAX_TREE_DEPTH} folders deep", dir.display())));
    }
    let entries = std::fs::read_dir(dir).map_err(|e| untrusted(format!("{}: {e}", dir.display())))?;
    for entry in entries {
        let path = entry.map_err(|e| untrusted(format!("{}: {e}", dir.display())))?.path();
        *seen += 1;
        if *seen > MAX_TREE_ENTRIES {
            return Err(untrusted("the add-in folder holds too many files to check"));
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|e| untrusted(format!("{}: {e}", path.display())))?;
        if sys::is_link(&path, &meta) {
            return Err(untrusted(format!("{} is a symbolic link or junction", path.display())));
        }
        sys::check_path_private(&path).map_err(|why| untrusted(format!("{}: {why}", path.display())))?;
        if meta.is_dir() {
            walk_private(&path, depth + 1, seen)?;
        }
    }
    Ok(())
}

/// The operating system's own code-signature check of one executable.
///
/// Windows: Authenticode through `WinVerifyTrust` (embedded signatures; revocation is not checked, so the launch
/// never waits on the network). macOS: `SecStaticCodeCheckValidity`, requiring `mac_team_id` as the signer's Team ID
/// when given. Other Unix: always [`Verdict::Unsigned`]; use [`verify_detached`] there.
pub fn verify_executable(path: &Path, mac_team_id: Option<&str>) -> Verdict {
    match OpenedFile::open(path) {
        Ok(file) => file.verify_signature(mac_team_id),
        Err(e) => untrusted(format!("{}: {e}", path.display())),
    }
}

const SIGNED_PREFIX: &[u8] = b"craft-manifest-1\0";

fn signed_message(manifest: &[u8]) -> Vec<u8> {
    let mut message = SIGNED_PREFIX.to_vec();
    message.extend_from_slice(manifest);
    message
}

/// Signs the manifest (`addin.json`) bytes with an ed25519 secret key, for the packaging tool. The files list is
/// inside the manifest, so this covers it along with the executable, transports and requested capabilities.
pub fn sign_files(manifest: &[u8], secret_key: &[u8; 32]) -> Result<[u8; 64], Verdict> {
    use ed25519_dalek::Signer;
    Ok(ed25519_dalek::SigningKey::from_bytes(secret_key).sign(&signed_message(manifest)).to_bytes())
}

/// Checks a detached ed25519 signature over the exact manifest bytes against the publisher's public key. This proves
/// the manifest, and so the files list in it, is the publisher's; [`check_files`] proves the files match that list.
/// Pass the bytes that were parsed to build the launch, not a fresh read.
pub fn verify_detached(manifest: &[u8], signature: &[u8], public_key: &[u8; 32]) -> Verdict {
    let message = signed_message(manifest);
    let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else {
        return untrusted("the signature is not 64 bytes");
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(public_key) else {
        return untrusted("the publisher key is not a valid ed25519 key");
    };
    // verify_strict also rejects small-order keys and malleable signatures.
    match key.verify_strict(&message, &signature) {
        Ok(()) => {
            let signer = format!("ed25519:{}", to_hex(public_key));
            Verdict::Trusted { display: signer.clone(), signer }
        }
        Err(_) => untrusted("the signature does not match the manifest and publisher key"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn entry(root: &Path, name: &str, content: &[u8]) -> FileEntry {
        fs::write(root.join(name), content).unwrap();
        FileEntry { path: name.into(), sha256: to_hex(&Sha256::digest(content)) }
    }

    fn folder() -> (tempfile::TempDir, Vec<FileEntry>) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        let files = vec![entry(dir.path(), "addin.json", b"{\"id\":\"x\"}"), entry(dir.path(), "bin/x.exe", b"MZ-original-bytes")];
        (dir, files)
    }

    const LIMIT: u64 = 1 << 20;

    #[test]
    fn intact_folder_passes() {
        let (dir, files) = folder();
        assert!(check_files(dir.path(), &files, LIMIT).is_ok());
    }

    #[test]
    fn one_flipped_byte_is_tampered() {
        let (dir, files) = folder();
        let mut bytes = fs::read(dir.path().join("bin/x.exe")).unwrap();
        bytes[3] ^= 1;
        fs::write(dir.path().join("bin/x.exe"), bytes).unwrap();
        assert_eq!(check_files(dir.path(), &files, LIMIT).err(), Some(Verdict::Tampered { file: "bin/x.exe".into() }));
    }

    #[test]
    fn swapped_file_is_tampered() {
        let (dir, files) = folder();
        fs::write(dir.path().join("bin/x.exe"), b"a different program").unwrap();
        assert_eq!(check_files(dir.path(), &files, LIMIT).err(), Some(Verdict::Tampered { file: "bin/x.exe".into() }));
    }

    #[test]
    fn missing_file_is_tampered() {
        let (dir, files) = folder();
        fs::remove_file(dir.path().join("addin.json")).unwrap();
        assert_eq!(check_files(dir.path(), &files, LIMIT).err(), Some(Verdict::Tampered { file: "addin.json".into() }));
    }

    #[test]
    fn paths_that_leave_the_folder_are_refused() {
        let (dir, files) = folder();
        for bad in ["../x", "/etc/passwd", "a/../../b", "", "C:\\x"] {
            let mut list = files.clone();
            list.push(FileEntry { path: bad.into(), sha256: files[0].sha256.clone() });
            assert!(matches!(check_files(dir.path(), &list, LIMIT), Err(Verdict::Untrusted { .. })), "{bad:?}");
            assert!(pin_of(&list).is_err(), "{bad:?}");
        }
        let mut dup = files.clone();
        dup.push(files[0].clone());
        assert!(pin_of(&dup).is_err());
    }

    #[test]
    fn file_over_the_limit_is_refused_not_hashed_to_the_end() {
        let (dir, files) = folder();
        assert!(matches!(check_files(dir.path(), &files, 4), Err(Verdict::Untrusted { .. })));
        assert_eq!(sha256_file(&dir.path().join("addin.json"), 4).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let big = dir.path().join("big");
        fs::write(&big, vec![7u8; 300_000]).unwrap();
        assert_eq!(to_hex(&sha256_file(&big, LIMIT).unwrap()), to_hex(&Sha256::digest(vec![7u8; 300_000])), "multi-chunk hashing is right");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_file_is_refused() {
        let (dir, files) = folder();
        fs::rename(dir.path().join("bin/x.exe"), dir.path().join("real.exe")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real.exe"), dir.path().join("bin/x.exe")).unwrap();
        assert!(matches!(check_files(dir.path(), &files, LIMIT), Err(Verdict::Untrusted { .. })));
    }

    #[test]
    fn pin_ignores_order_and_catches_any_change() {
        let (_dir, files) = folder();
        let pin = pin_of(&files).unwrap();
        assert_eq!(pin.len(), 64);
        let mut reversed = files.clone();
        reversed.reverse();
        assert_eq!(check_pin(&reversed, &pin), Ok(()));
        let mut changed = files.clone();
        changed[1].sha256 = to_hex(&Sha256::digest(b"other"));
        assert!(matches!(check_pin(&changed, &pin), Err(Verdict::Untrusted { .. })));
        let mut renamed = files.clone();
        renamed[1].path = "bin/y.exe".into();
        assert!(check_pin(&renamed, &pin).is_err());
        assert!(check_pin(&files[..1], &pin).is_err());
    }

    #[test]
    fn detached_signature_covers_the_whole_manifest() {
        let manifest = br#"{"id":"x","executable":"bin/x.exe","transports":["local-1"],"requires":["core"],"files":[]}"#;
        let secret = [9u8; 32];
        let public = ed25519_dalek::SigningKey::from_bytes(&secret).verifying_key().to_bytes();
        let sig = sign_files(manifest, &secret).unwrap();
        let signer = format!("ed25519:{}", to_hex(&public));
        assert_eq!(verify_detached(manifest, &sig, &public), Verdict::Trusted { signer: signer.clone(), display: signer });

        // Any edit, however small and outside the files list, breaks it: executable, transports, requirements.
        for (from, to) in [("bin/x.exe", "bin/y.exe"), ("local-1", "stdio-1"), ("\"core\"", "\"core\",\"design.write\"")] {
            let edited = String::from_utf8_lossy(manifest).replace(from, to);
            assert!(matches!(verify_detached(edited.as_bytes(), &sig, &public), Verdict::Untrusted { .. }), "{from} -> {to}");
        }
        assert!(matches!(verify_detached(&manifest[..manifest.len() - 1], &sig, &public), Verdict::Untrusted { .. }), "truncated");

        let other = ed25519_dalek::SigningKey::from_bytes(&[8u8; 32]).verifying_key().to_bytes();
        assert!(matches!(verify_detached(manifest, &sig, &other), Verdict::Untrusted { .. }), "different publisher");
        let mut flipped = sig;
        flipped[0] ^= 1;
        assert!(matches!(verify_detached(manifest, &flipped, &public), Verdict::Untrusted { .. }));
        assert!(matches!(verify_detached(manifest, &sig[..10], &public), Verdict::Untrusted { .. }));
    }

    #[test]
    fn private_folder_passes_and_escape_is_refused() {
        let (dir, _) = folder();
        assert_eq!(check_folder_private(&dir.path().join("bin"), dir.path()), Ok(()));
        let outside = tempfile::tempdir().unwrap();
        assert!(matches!(check_folder_private(outside.path(), dir.path()), Err(Verdict::Untrusted { .. })));
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn exec_path_runs_the_held_file_not_whatever_is_at_the_path_now() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tool");
        std::fs::copy("/bin/true", &program).unwrap();
        let held = OpenedFile::open(&program).unwrap();
        // Swap what the path names for a program that fails.
        std::fs::remove_file(&program).unwrap();
        std::fs::copy("/bin/false", &program).unwrap();
        assert!(!std::process::Command::new(&program).status().unwrap().success(), "the path now runs the swapped program");
        let status = std::process::Command::new(held.exec_path()).arg0("tool").status().unwrap();
        assert!(status.success(), "the held descriptor still runs the original");
    }
}
