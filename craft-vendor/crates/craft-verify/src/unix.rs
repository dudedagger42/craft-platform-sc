//! Unix platform checks: folder ownership and mode, and (macOS only) code-signature validity.
#![allow(unsafe_code)]

use crate::Verdict;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// A file or directory only this user (or root) can change.
pub(crate) fn check_path_private(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let (uid, mode) = (meta.uid(), meta.mode());
    if uid != euid() && uid != 0 {
        return Err(format!("owned by uid {uid}, who is neither this user nor root"));
    }
    if mode & 0o022 != 0 {
        return Err(format!(
            "mode {:o} lets group or others write; the installer must run chmod -R go-w on the add-in (a umask of 002 creates such files)",
            mode & 0o7777
        ));
    }
    Ok(())
}

pub(crate) fn restrict_open(options: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW);
}

pub(crate) fn refine_open_error(e: std::io::Error) -> std::io::Error {
    // O_NOFOLLOW on a symbolic link fails with ELOOP.
    if e.raw_os_error() == Some(libc::ELOOP) { std::io::Error::new(std::io::ErrorKind::InvalidInput, "is a symbolic link") } else { e }
}

pub(crate) fn is_link(_path: &Path, meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(not(target_vendor = "apple"))]
pub(crate) fn verify_opened(_file: &crate::OpenedFile, _mac_team_id: Option<&str>) -> Verdict {
    Verdict::Unsigned
}

#[cfg(target_vendor = "apple")]
pub(crate) fn verify_opened(file: &crate::OpenedFile, team_id: Option<&str>) -> Verdict {
    // Security.framework has no handle-based entry point; the path is checked.
    apple::verify(file.path(), team_id)
}

#[cfg(target_vendor = "apple")]
mod apple {
    use crate::Verdict;
    use std::ffi::{CString, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    type CFTypeRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(allocator: CFTypeRef, buffer: *const u8, length: isize, is_directory: u8) -> CFTypeRef;
        fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
        fn CFRelease(object: CFTypeRef);
        fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFStringGetCString(string: CFTypeRef, buffer: *mut c_char, buffer_size: isize, encoding: u32) -> u8;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecStaticCodeCreateWithPath(path: CFTypeRef, flags: u32, out: *mut CFTypeRef) -> i32;
        fn SecRequirementCreateWithString(text: CFTypeRef, flags: u32, out: *mut CFTypeRef) -> i32;
        fn SecStaticCodeCheckValidity(code: CFTypeRef, flags: u32, requirement: CFTypeRef) -> i32;
        fn SecCodeCopySigningInformation(code: CFTypeRef, flags: u32, information: *mut CFTypeRef) -> i32;
        static kSecCodeInfoTeamIdentifier: CFTypeRef;
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_SEC_CS_CHECK_ALL_ARCHITECTURES: u32 = 1;
    const K_SEC_CS_CHECK_NESTED_CODE: u32 = 1 << 3;
    const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    const ERR_SEC_CS_UNSIGNED: i32 = -67062;
    // errSecCSReqFailed: the signature is intact but does not meet the requirement.
    const ERR_SEC_CS_REQ_FAILED: i32 = -67050;
    // errSecCSSignatureFailed, errSecCSSignatureInvalid, errSecCSBadResource, errSecCSResourcesNotFound: the code changed.
    const MODIFIED: [i32; 4] = [-67061, -67053, -67054, -67056];

    /// Owns a CoreFoundation object and releases it on drop.
    struct Cf(CFTypeRef);

    impl Drop for Cf {
        fn drop(&mut self) {
            // SAFETY: the pointer came from a CF "Create" function (one owned reference) and is released once.
            unsafe { CFRelease(self.0) };
        }
    }

    /// The signing Team ID (`kSecCodeInfoTeamIdentifier`) of a code object whose signature already validated.
    fn team_identifier(code: CFTypeRef) -> Option<String> {
        let mut info: CFTypeRef = std::ptr::null();
        // SAFETY: `code` is a live SecStaticCode and `info` is writable; the dictionary is released by `Cf` below.
        let status = unsafe { SecCodeCopySigningInformation(code, K_SEC_CS_SIGNING_INFORMATION, &mut info) };
        if status != 0 || info.is_null() {
            return None;
        }
        let info = Cf(info);
        // SAFETY: `info` is a live CFDictionary and the key is Security.framework's own constant; the value is not owned.
        let value = unsafe { CFDictionaryGetValue(info.0, kSecCodeInfoTeamIdentifier) };
        if value.is_null() {
            return None;
        }
        let mut buf = [0 as c_char; 64];
        // SAFETY: `value` is a CFString (the documented type of this key) and `buf` is writable for its stated size.
        let ok = unsafe { CFStringGetCString(value, buf.as_mut_ptr(), buf.len() as isize, K_CF_STRING_ENCODING_UTF8) };
        if ok == 0 {
            return None;
        }
        // SAFETY: CFStringGetCString NUL-terminated the buffer on success.
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
        Some(text.to_string_lossy().into_owned())
    }

    /// The signature validates on its own (no requirement) and names no Team ID: an ad-hoc signature.
    fn signature_intact_without_team(code: CFTypeRef) -> bool {
        // SAFETY: `code` is a live SecStaticCode; a null requirement checks the signature alone.
        let status = unsafe { SecStaticCodeCheckValidity(code, K_SEC_CS_CHECK_ALL_ARCHITECTURES | K_SEC_CS_CHECK_NESTED_CODE, std::ptr::null()) };
        status == 0 && team_identifier(code).is_none()
    }

    pub(super) fn verify(path: &Path, team_id: Option<&str>) -> Verdict {
        let requirement = match team_id {
            Some(team) if team.len() == 10 && team.bytes().all(|b| b.is_ascii_alphanumeric()) => {
                format!("anchor apple generic and certificate leaf[subject.OU] = \"{team}\"")
            }
            Some(_) => return Verdict::Untrusted { reason: "the Team ID is not 10 letters and digits".into() },
            None => "anchor apple generic".to_string(),
        };
        let (Ok(text), bytes) = (CString::new(requirement), path.as_os_str().as_bytes()) else {
            return Verdict::Untrusted { reason: "bad requirement text".into() };
        };
        // SAFETY: `bytes` is valid for its length; a null allocator selects the default one.
        let url = unsafe { CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0) };
        if url.is_null() {
            return Verdict::Untrusted { reason: "cannot make a URL from the path".into() };
        }
        let url = Cf(url);
        let mut code: CFTypeRef = std::ptr::null();
        // SAFETY: `url` is a live CFURL and `code` is writable.
        let status = unsafe { SecStaticCodeCreateWithPath(url.0, 0, &mut code) };
        if status != 0 || code.is_null() {
            return Verdict::Untrusted { reason: format!("SecStaticCodeCreateWithPath: OSStatus {status}") };
        }
        let code = Cf(code);
        // SAFETY: `text` is NUL-terminated UTF-8; a null allocator selects the default one.
        let text = unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
        if text.is_null() {
            return Verdict::Untrusted { reason: "cannot make the requirement text".into() };
        }
        let text = Cf(text);
        let mut req: CFTypeRef = std::ptr::null();
        // SAFETY: `text` is a live CFString and `req` is writable.
        let status = unsafe { SecRequirementCreateWithString(text.0, 0, &mut req) };
        if status != 0 || req.is_null() {
            return Verdict::Untrusted { reason: format!("SecRequirementCreateWithString: OSStatus {status}") };
        }
        let req = Cf(req);
        // SAFETY: `code` and `req` are live Security objects.
        let status = unsafe { SecStaticCodeCheckValidity(code.0, K_SEC_CS_CHECK_ALL_ARCHITECTURES | K_SEC_CS_CHECK_NESTED_CODE, req.0) };
        match status {
            0 => match team_identifier(code.0) {
                // Apple's own binaries and ad-hoc signatures have no Team ID; there is nothing stable to pin.
                None => Verdict::Untrusted { reason: "the signature has no Team ID to pin".into() },
                Some(team) if team_id.is_some_and(|wanted| wanted != team) => Verdict::Untrusted { reason: format!("signed by Team ID {team}") },
                Some(team) => Verdict::Trusted { display: team.clone(), signer: team },
            },
            ERR_SEC_CS_UNSIGNED => Verdict::Unsigned,
            // Every program the Rust linker writes on Apple silicon carries an ad-hoc ("linker-signed")
            // signature, which the Apple-anchored requirement above refuses. It names no one (no Team ID),
            // so it is exactly an unsigned add-in: it runs under Developer add-ins and is never an
            // installed publisher. An intact signature that does carry a Team ID stays Untrusted.
            ERR_SEC_CS_REQ_FAILED if signature_intact_without_team(code.0) => Verdict::Unsigned,
            s if MODIFIED.contains(&s) => Verdict::Tampered { file: path.display().to_string() },
            s => Verdict::Untrusted { reason: format!("SecStaticCodeCheckValidity: OSStatus {s}") },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Verdict, check_folder_private};
    use std::os::unix::fs::PermissionsExt;

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn group_or_other_writable_folder_or_parent_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let inner = root.path().join("a/b");
        std::fs::create_dir_all(&inner).unwrap();
        set_mode(root.path(), 0o755);
        set_mode(&root.path().join("a"), 0o755);
        set_mode(&inner, 0o755);
        assert_eq!(check_folder_private(&inner, root.path()), Ok(()));

        set_mode(&inner, 0o775);
        assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })), "group-writable folder");
        set_mode(&inner, 0o757);
        assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })), "other-writable folder");
        set_mode(&inner, 0o755);
        set_mode(&root.path().join("a"), 0o777);
        assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })), "writable parent below the root");
        set_mode(&root.path().join("a"), 0o755);
        set_mode(root.path(), 0o777);
        assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })), "the root itself");
        set_mode(root.path(), 0o755);
        assert_eq!(check_folder_private(&inner, root.path()), Ok(()));
    }

    /// What the Rust linker writes on Apple silicon: an ad-hoc signature is "unsigned", not "untrusted",
    /// so a developer add-in built there runs under Developer add-ins (found by the first macOS run).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn an_ad_hoc_signed_program_is_unsigned_and_a_modified_one_is_tampered() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("prog");
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        set_mode(&exe, 0o755);
        let sign = std::process::Command::new("codesign").args(["--force", "--sign", "-", "--timestamp=none"]).arg(&exe).status().unwrap();
        assert!(sign.success());
        assert_eq!(crate::verify_executable(&exe, None), Verdict::Unsigned);
        let mut bytes = std::fs::read(&exe).unwrap();
        if let Some(b) = bytes.get_mut(20) {
            *b ^= 0xff;
        }
        std::fs::write(&exe, bytes).unwrap();
        // Whatever the verdict (changed or unreadable), a modified program is neither unsigned nor trusted.
        assert!(!matches!(crate::verify_executable(&exe, None), Verdict::Unsigned | Verdict::Trusted { .. }));
    }

    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn no_os_signature_check_on_other_unix() {
        assert_eq!(crate::verify_executable(Path::new("/bin/sh"), None), Verdict::Unsigned);
    }

    #[test]
    fn the_whole_tree_is_checked_not_only_the_folder() {
        use crate::check_tree_private;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("addin");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/x"), b"x").unwrap();
        for p in [root.path(), &dir, &dir.join("bin")] {
            set_mode(p, 0o755);
        }
        set_mode(&dir.join("bin/x"), 0o644);
        assert_eq!(check_tree_private(&dir, root.path()), Ok(()));

        set_mode(&dir.join("bin"), 0o777);
        assert!(matches!(check_tree_private(&dir, root.path()), Err(Verdict::Untrusted { .. })), "writable subfolder");
        set_mode(&dir.join("bin"), 0o755);
        set_mode(&dir.join("bin/x"), 0o666);
        assert!(matches!(check_tree_private(&dir, root.path()), Err(Verdict::Untrusted { .. })), "writable file");
        set_mode(&dir.join("bin/x"), 0o644);
        std::os::unix::fs::symlink("/etc", dir.join("bin/link")).unwrap();
        assert!(matches!(check_tree_private(&dir, root.path()), Err(Verdict::Untrusted { .. })), "symbolic link inside");
    }

    #[test]
    fn a_symlink_at_the_folder_or_at_a_parent_is_refused() {
        use crate::check_folder_private;
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("addins");
        let real_parent = base.path().join("real");
        std::fs::create_dir_all(real_parent.join("addin")).unwrap();
        std::fs::create_dir(&root).unwrap();
        for p in [base.path(), root.as_path(), real_parent.as_path(), &real_parent.join("addin")] {
            set_mode(p, 0o755);
        }
        std::fs::create_dir(root.join("plain")).unwrap();
        set_mode(&root.join("plain"), 0o755);
        assert_eq!(check_folder_private(&root.join("plain"), &root), Ok(()));
        std::os::unix::fs::symlink(real_parent.join("addin"), root.join("linked")).unwrap();
        assert!(matches!(check_folder_private(&root.join("linked"), &root), Err(Verdict::Untrusted { .. })), "symlink at the folder");
        std::os::unix::fs::symlink(&real_parent, root.join("group")).unwrap();
        assert!(matches!(check_folder_private(&root.join("group/addin"), &root), Err(Verdict::Untrusted { .. })), "symlink at a parent");
    }
}
