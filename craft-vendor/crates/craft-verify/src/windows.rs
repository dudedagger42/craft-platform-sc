//! Windows platform checks: folder DACL and Authenticode.
#![allow(unsafe_code)]

use crate::Verdict;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2, CryptCATAdminEnumCatalogFromHash,
    CryptCATAdminReleaseCatalogContext, CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALGORITHM, CALG_SHA_256, CERT_CONTEXT, CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW, CryptHashPublicKeyInfo, X509_ASN_ENCODING,
};
use windows_sys::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_CATALOG_INFO, WINTRUST_DATA, WINTRUST_FILE_INFO, WTD_CHOICE_CATALOG, WTD_CHOICE_FILE,
    WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
    WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, GetAce, GetAclInformation,
    OWNER_SECURITY_INFORMATION,
};
use windows_sys::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn sid_string(sid: PSID) -> Result<String, String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` points to a valid SID inside a live buffer and `text` is writable; the result is freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut len = 0;
    // SAFETY: `text` is a NUL-terminated UTF-16 string returned by ConvertSidToStringSidW.
    let string = unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    };
    // SAFETY: the buffer came from ConvertSidToStringSidW, which documents LocalFree; `text` is not used again.
    unsafe { LocalFree(text.cast()) };
    Ok(string)
}

fn current_user_sid() -> Result<String, String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing; `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut needed = 0u32;
    // SAFETY: a null buffer of length 0 asks for the required size.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
    // u64 storage keeps the TOKEN_USER 8-byte aligned.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` is writable for the length passed.
    let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed) };
    let err = std::io::Error::last_os_error();
    // SAFETY: `token` was opened above and is not used again.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err(err.to_string());
    }
    // SAFETY: `buf` holds a TOKEN_USER filled in by GetTokenInformation; its SID points into the same buffer.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    sid_string(sid)
}

/// SIDs that may hold write access to an add-in folder besides the current user.
const TRUSTED_SIDS: [&str; 4] = [
    "S-1-5-18",                                                       // SYSTEM
    "S-1-5-32-544",                                                   // Administrators
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", // TrustedInstaller
    "S-1-3-0",                                                        // CREATOR OWNER
];

/// FILE_WRITE_DATA / ADD_FILE, FILE_APPEND_DATA / ADD_SUBDIRECTORY, FILE_DELETE_CHILD, DELETE, WRITE_DAC, WRITE_OWNER,
/// GENERIC_WRITE, GENERIC_ALL.
const WRITE_MASK: u32 = 0x2 | 0x4 | 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x4000_0000 | 0x1000_0000;
const INHERIT_ONLY_ACE: u8 = 0x08;

/// OWNER RIGHTS: an ACE for it grants its rights only to whoever owns the object now.
const OWNER_RIGHTS: &str = "S-1-3-4";

/// Whether an allow ACE for `sid` may carry write access: the user, the system's own accounts, and
/// OWNER RIGHTS exactly when the object's owner is itself one of those (so it names nobody else).
fn may_write(sid: &str, user: &str, owner: &str) -> bool {
    let trusted = |s: &str| s == user || TRUSTED_SIDS.contains(&s);
    trusted(sid) || (sid == OWNER_RIGHTS && trusted(owner))
}

/// A file or directory only this user and the system's own accounts can change.
pub(crate) fn check_path_private(dir: &Path) -> Result<(), String> {
    let user = current_user_sid()?;
    let path = wide(dir);
    let mut dacl: *mut ACL = null_mut();
    let mut owner_sid: PSID = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `path` is NUL-terminated; the out-pointers are writable; the descriptor is freed below.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
            &mut owner_sid,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if rc != 0 {
        return Err(format!("cannot read the DACL: error {rc}"));
    }
    let owner = if owner_sid.is_null() { Err("the object has no owner".to_string()) } else { sid_string(owner_sid) };
    let result = owner.and_then(|owner| aces_ok(dacl, &user, &owner));
    // SAFETY: GetNamedSecurityInfoW documents LocalFree for the descriptor; `dacl` points into it and is not used after.
    unsafe { LocalFree(descriptor) };
    result
}

fn aces_ok(dacl: *mut ACL, user: &str, owner: &str) -> Result<(), String> {
    if dacl.is_null() {
        return Err("no DACL, which grants everyone full access".into());
    }
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` is a valid ACL (checked non-null, owned by the live descriptor); `info` is writable with its size passed.
    if unsafe { GetAclInformation(dacl, (&raw mut info).cast(), std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    for index in 0..info.AceCount {
        let mut ace: *mut c_void = null_mut();
        // SAFETY: `index` is below AceCount; `ace` is writable.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: GetAce returned a pointer to an ACE inside the live DACL; the fields read exist in every ACE header.
        let (kind, flags, mask) = unsafe { ((*ace).Header.AceType, (*ace).Header.AceFlags, (*ace).Mask) };
        match kind {
            // Deny ACEs can only make the folder safer; audit ACEs live in the SACL and grant nothing.
            1 | 2 | 3 | 6 | 10 | 13 => continue,
            0 | 9 => {}
            other => return Err(format!("unsupported ACE type {other}")),
        }
        if flags & INHERIT_ONLY_ACE != 0 || mask & WRITE_MASK == 0 {
            continue;
        }
        // SAFETY: for allowed ACEs (types 0 and 9) the SID starts at SidStart; the pointer stays inside the live ACE.
        let sid = sid_string(unsafe { (&raw mut (*ace).SidStart).cast() })?;
        if !may_write(&sid, user, owner) {
            return Err(format!("{sid} may write here (access mask {mask:#x})"));
        }
    }
    Ok(())
}

/// Closes WinVerifyTrust's state when dropped, so every path out of `verify_executable` releases it.
struct TrustState<'a> {
    data: &'a mut WINTRUST_DATA,
}

impl Drop for TrustState<'_> {
    fn drop(&mut self) {
        self.data.dwStateAction = WTD_STATEACTION_CLOSE;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // SAFETY: `data` is the same structure the VERIFY call filled in, with its state handle; CLOSE releases it.
        unsafe { WinVerifyTrust(INVALID_HANDLE_VALUE, &mut action, (self.data as *mut WINTRUST_DATA).cast()) };
    }
}

const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;
const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B_0003_u32 as i32;
const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B_0001_u32 as i32;
const TRUST_E_BAD_DIGEST: i32 = 0x8009_6010_u32 as i32;
const TRUST_E_SUBJECT_NOT_TRUSTED: i32 = 0x800B_0004_u32 as i32;

const FILE_SHARE_READ: u32 = 1;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// Reparse tags with this bit name another file system object (symbolic links, mount points/junctions, and any other
/// name-surrogate tag). Placeholders (OneDrive), WOF compression and dedup are reparse points that are not.
const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

/// No write or delete sharing: nobody can change the file while it is held.
pub(crate) fn restrict_open(options: &mut std::fs::OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(FILE_SHARE_READ);
}

pub(crate) fn refine_open_error(e: std::io::Error) -> std::io::Error {
    e
}

/// True for a symbolic link or junction. Other reparse points (cloud placeholders, WOF, dedup) are ordinary files and
/// folders for this purpose. An unreadable tag counts as a link (fail closed).
pub(crate) fn is_link(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return false;
    }
    reparse_tag(path).is_none_or(tag_names_another_object)
}

fn tag_names_another_object(tag: u32) -> bool {
    tag & REPARSE_TAG_NAME_SURROGATE != 0
}

fn reparse_tag(path: &Path) -> Option<u32> {
    let wide_path = wide(path);
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `wide_path` is NUL-terminated and `data` is writable; the search handle is closed below.
    let search = unsafe { FindFirstFileW(wide_path.as_ptr(), &mut data) };
    if search == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: `search` was returned by FindFirstFileW above and is not used again.
    unsafe { FindClose(search) };
    // For a reparse point, dwReserved0 holds the reparse tag.
    Some(data.dwReserved0)
}

/// Authenticode through the handle the caller already holds (`hFile`), so the bytes checked are the bytes opened.
pub(crate) fn verify_opened(opened: &crate::OpenedFile, _mac_team_id: Option<&str>) -> Verdict {
    let path = opened.path();
    let handle = opened.file().as_raw_handle();
    let wide_path = wide(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide_path.as_ptr(),
        hFile: handle,
        pgKnownSubject: null_mut(),
    };
    let mut data = base_data();
    data.dwUnionChoice = WTD_CHOICE_FILE;
    data.Anonymous.pFile = &mut file;
    let (status, signer) = run(&mut data);
    if matches!(status, TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN) {
        // Most files Windows ships, and many installers' files, carry no embedded signature but are listed in a signed catalog.
        if let Some((status, signer)) = verify_by_catalog(handle, &wide_path) {
            return verdict_of(status, signer, path);
        }
    }
    verdict_of(status, signer, path)
}

fn verdict_of(status: i32, signer: Option<Signer>, path: &Path) -> Verdict {
    match status {
        0 => match signer {
            Some(Signer { id, display }) => Verdict::Trusted { signer: id, display },
            None => Verdict::Untrusted { reason: "signature is valid but the signer name could not be read".into() },
        },
        TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN => Verdict::Unsigned,
        TRUST_E_BAD_DIGEST => Verdict::Tampered { file: path.display().to_string() },
        TRUST_E_SUBJECT_NOT_TRUSTED => Verdict::Untrusted { reason: "the signer is not trusted".into() },
        other => Verdict::Untrusted { reason: format!("WinVerifyTrust: {:#010x}", other as u32) },
    }
}

fn base_data() -> WINTRUST_DATA {
    // No revocation lookups: a launch must not wait on, or fail by, the network.
    WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        ..WINTRUST_DATA::default()
    }
}

/// One VERIFY / CLOSE round trip. `data` must be fully set up for a file or catalog check.
fn run(data: &mut WINTRUST_DATA) -> (i32, Option<Signer>) {
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `action` is the generic-verify GUID and `data` is initialised by the caller, with every pointer in it
    // alive for this call; UI is disabled so no window is shown (INVALID_HANDLE_VALUE is the documented "no UI" window).
    let status = unsafe { WinVerifyTrust(INVALID_HANDLE_VALUE, &mut action, (&raw mut *data).cast()) };
    let state = TrustState { data };
    let signer = if status == 0 { signer_of(state.data.hWVTStateData) } else { None };
    (status, signer)
}

/// Owns a catalog admin context and the catalog entry found in it.
struct Catalog {
    admin: isize,
    info: isize,
}

impl Drop for Catalog {
    fn drop(&mut self) {
        // SAFETY: `info` and `admin` came from the Acquire/Enum calls that built this value and are released once, in this order.
        unsafe {
            if self.info != 0 {
                CryptCATAdminReleaseCatalogContext(self.admin, self.info, 0);
            }
            CryptCATAdminReleaseContext(self.admin, 0);
        }
    }
}

fn verify_by_catalog(handle: HANDLE, wide_path: &[u16]) -> Option<(i32, Option<Signer>)> {
    // SHA-256 catalogs first, then the default (SHA-1) ones of older files.
    for algorithm in [Some(BCRYPT_SHA256_ALGORITHM), None] {
        let mut admin = 0isize;
        // SAFETY: `admin` is writable; a null subsystem, policy and (for None) algorithm select the defaults.
        let ok = unsafe { CryptCATAdminAcquireContext2(&mut admin, null(), algorithm.unwrap_or(null()), null(), 0) };
        if ok == 0 {
            continue;
        }
        let mut catalog = Catalog { admin, info: 0 };
        let mut hash_len = 0u32;
        // SAFETY: a null buffer asks for the hash size; `handle` is an open file handle kept alive by `file`.
        unsafe { CryptCATAdminCalcHashFromFileHandle2(admin, handle, &mut hash_len, null_mut(), 0) };
        if hash_len == 0 {
            continue;
        }
        let mut hash = vec![0u8; hash_len as usize];
        // SAFETY: `hash` is writable for `hash_len` bytes.
        if unsafe { CryptCATAdminCalcHashFromFileHandle2(admin, handle, &mut hash_len, hash.as_mut_ptr(), 0) } == 0 {
            continue;
        }
        // SAFETY: `hash` holds the file's hash; a null previous-catalog pointer starts the enumeration.
        catalog.info = unsafe { CryptCATAdminEnumCatalogFromHash(admin, hash.as_ptr(), hash_len, 0, null_mut()) };
        if catalog.info == 0 {
            continue;
        }
        let mut info = CATALOG_INFO { cbStruct: std::mem::size_of::<CATALOG_INFO>() as u32, wszCatalogFile: [0; 260] };
        // SAFETY: `info.cbStruct` is set and `info` is writable; `catalog.info` is a live catalog context.
        if unsafe { CryptCATCatalogInfoFromContext(catalog.info, &mut info, 0) } == 0 {
            continue;
        }
        let tag: Vec<u16> = hash.iter().flat_map(|b| format!("{b:02X}").encode_utf16().collect::<Vec<_>>()).chain(Some(0)).collect();
        let mut member = WINTRUST_CATALOG_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_CATALOG_INFO>() as u32,
            pcwszCatalogFilePath: info.wszCatalogFile.as_ptr(),
            pcwszMemberTag: tag.as_ptr(),
            pcwszMemberFilePath: wide_path.as_ptr(),
            hMemberFile: handle,
            pbCalculatedFileHash: hash.as_mut_ptr(),
            cbCalculatedFileHash: hash_len,
            hCatAdmin: admin,
            ..WINTRUST_CATALOG_INFO::default()
        };
        let mut data = base_data();
        data.dwUnionChoice = WTD_CHOICE_CATALOG;
        data.Anonymous.pCatalog = &mut member;
        return Some(run(&mut data));
    }
    None
}

/// The leaf certificate's identity: SHA-256 of its encoded SubjectPublicKeyInfo (the pin) and its display name (the UI).
struct Signer {
    id: String,
    display: String,
}

fn signer_of(state: HANDLE) -> Option<Signer> {
    // SAFETY: `state` is the state handle of a successful VERIFY call, still open (closed by TrustState afterwards).
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        return None;
    }
    // SAFETY: `provider` is the live provider data; signer 0 is the primary signature, not a counter-signature.
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) };
    if signer.is_null() {
        return None;
    }
    // SAFETY: `signer` is a live provider signer; certificate 0 is the leaf.
    let cert = unsafe { WTHelperGetProvCertFromChain(signer, 0) };
    if cert.is_null() {
        return None;
    }
    // SAFETY: `cert` is a live provider certificate whose `pCert` is a CERT_CONTEXT owned by the state.
    let context = unsafe { (*cert).pCert };
    if context.is_null() {
        return None;
    }
    let id = spki_sha256(context)?;
    // SAFETY: `context` is valid; a null buffer asks for the length including the terminator.
    let len = unsafe { CertGetNameStringW(context, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), null_mut(), 0) };
    if len <= 1 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` is writable for `len` UTF-16 units, the size just reported.
    let written = unsafe { CertGetNameStringW(context, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), buf.as_mut_ptr(), len) };
    buf.truncate((written as usize).saturating_sub(1));
    Some(Signer { id, display: String::from_utf16_lossy(&buf) })
}

fn spki_sha256(context: *const CERT_CONTEXT) -> Option<String> {
    let mut hash = [0u8; 32];
    let mut len = hash.len() as u32;
    // SAFETY: `context` is a live certificate whose `pCertInfo` stays valid while the trust state is open; `hash` is
    // writable for `len` bytes. A zero provider selects the default.
    let ok = unsafe {
        CryptHashPublicKeyInfo(0, CALG_SHA_256, 0, X509_ASN_ENCODING, &(*(*context).pCertInfo).SubjectPublicKeyInfo, hash.as_mut_ptr(), &mut len)
    };
    (ok != 0 && len == 32).then(|| format!("spki-sha256:{}", crate::to_hex(&hash)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_folder_private;
    use std::process::Command;

    fn icacls(dir: &Path, args: &[&str]) {
        let status = Command::new("icacls").arg(dir).args(args).output().unwrap();
        assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stdout));
    }

    #[test]
    fn folder_with_a_write_ace_for_everyone_is_refused_and_removing_it_fixes_it() {
        let root = tempfile::tempdir().unwrap();
        let inner = root.path().join("a");
        std::fs::create_dir(&inner).unwrap();
        assert_eq!(check_folder_private(&inner, root.path()), Ok(()), "a fresh temp folder under the user profile is private");

        icacls(&inner, &["/grant", "*S-1-1-0:(OI)(CI)W"]);
        let Err(Verdict::Untrusted { reason }) = check_folder_private(&inner, root.path()) else { panic!("an Everyone write ACE must be refused") };
        assert!(reason.contains("S-1-1-0"), "{reason}");
        icacls(&inner, &["/remove", "*S-1-1-0"]);
        assert_eq!(check_folder_private(&inner, root.path()), Ok(()));

        icacls(root.path(), &["/grant", "*S-1-5-11:(OI)(CI)M"]);
        assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })), "Authenticated Users with modify on the root");
        icacls(root.path(), &["/remove", "*S-1-5-11"]);
    }

    #[test]
    fn an_owner_rights_ace_counts_only_when_the_owner_is_trusted() {
        let user = "S-1-5-21-1-2-3-1001";
        assert!(may_write(OWNER_RIGHTS, user, user), "the user owns it");
        assert!(may_write(OWNER_RIGHTS, user, "S-1-5-32-544"), "Administrators own it");
        assert!(may_write(OWNER_RIGHTS, user, "S-1-5-18"), "SYSTEM owns it");
        assert!(!may_write(OWNER_RIGHTS, user, "S-1-5-21-1-2-3-1002"), "another user owns it");
        assert!(!may_write(OWNER_RIGHTS, user, "S-1-1-0"), "Everyone owns it");
        assert!(!may_write("S-1-5-21-1-2-3-1002", user, user), "an ordinary other user is still refused");
    }

    #[test]
    fn a_folder_with_an_owner_rights_ace_passes_when_the_user_owns_it_like_python_mkdtemp_folders() {
        let root = tempfile::tempdir().unwrap();
        let inner = root.path().join("a");
        std::fs::create_dir(&inner).unwrap();
        icacls(&inner, &["/grant", "*S-1-3-4:(OI)(CI)F"]);
        assert_eq!(check_folder_private(&inner, root.path()), Ok(()), "OWNER RIGHTS with full control, owned by the user");
        // Owned by someone else it must be refused. Setting another owner needs a privilege a normal
        // user lacks; when it cannot be set the case is covered by the may_write test above.
        let set = Command::new("icacls").arg(&inner).args(["/setowner", "*S-1-1-0"]).output().unwrap();
        if set.status.success() {
            assert!(matches!(check_folder_private(&inner, root.path()), Err(Verdict::Untrusted { .. })));
        }
    }

    #[test]
    fn current_user_sid_looks_like_a_sid() {
        assert!(current_user_sid().unwrap().starts_with("S-1-5-21-") || current_user_sid().unwrap().starts_with("S-1-"));
    }

    #[test]
    fn test_executable_is_unsigned() {
        let me = std::env::current_exe().unwrap();
        assert_eq!(crate::verify_executable(&me, None), Verdict::Unsigned);
    }

    #[test]
    fn notepad_is_trusted_and_signed_by_microsoft() {
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let verdict = crate::verify_executable(&Path::new(&windir).join("System32\\notepad.exe"), None);
        assert!(
            matches!(&verdict, Verdict::Trusted { signer, display } if signer.starts_with("spki-sha256:") && signer.len() == 12 + 64 && display.contains("Microsoft")),
            "{verdict:?}"
        );
    }

    #[test]
    fn microsoft_signed_executable_is_trusted() {
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let mut found = Vec::new();
        for candidate in ["System32\\notepad.exe", "System32\\WindowsPowerShell\\v1.0\\powershell.exe", "explorer.exe", "System32\\cmd.exe"] {
            let verdict = crate::verify_executable(&Path::new(&windir).join(candidate), None);
            eprintln!("{candidate}: {verdict:?}");
            found.push(verdict);
        }
        assert!(
            found.iter().any(|v| matches!(v, Verdict::Trusted { display, .. } if display.contains("Microsoft"))),
            "at least one Microsoft binary has an embedded signature: {found:?}"
        );
    }

    #[test]
    fn a_held_file_cannot_be_overwritten_or_deleted_but_can_still_be_run() {
        use crate::OpenedFile;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("copy.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut held = OpenedFile::open(&exe).unwrap();
        assert!(std::fs::write(&exe, b"swapped").is_err(), "no write while held");
        assert!(std::fs::remove_file(&exe).is_err(), "no delete while held");
        assert!(std::fs::rename(&exe, dir.path().join("other.exe")).is_err(), "no rename while held");
        // The held bytes are what was opened, and the OS can still start the program (CreateProcess maps it).
        assert_eq!(held.sha256(1 << 30).unwrap(), crate::sha256_file(&exe, 1 << 30).unwrap());
        let status = Command::new(&exe).args(["--list"]).output().unwrap();
        assert!(status.status.success(), "the held program still starts");
        assert_eq!(held.verify_signature(None), Verdict::Unsigned);
        drop(held);
        assert!(std::fs::remove_file(&exe).is_ok(), "released after the handle closes");
    }

    #[test]
    fn a_file_with_a_loose_acl_inside_the_tree_is_refused() {
        use crate::check_tree_private;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("addin");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let file = dir.join("bin/x.dll");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(check_tree_private(&dir, root.path()), Ok(()));
        icacls(&file, &["/grant", "*S-1-1-0:W"]);
        let Err(Verdict::Untrusted { reason }) = check_tree_private(&dir, root.path()) else { panic!("loose file ACL must be refused") };
        assert!(reason.contains("x.dll") && reason.contains("S-1-1-0"), "{reason}");
        icacls(&file, &["/remove", "*S-1-1-0"]);
        let sub = dir.join("bin");
        icacls(&sub, &["/grant", "*S-1-1-0:(OI)(CI)W"]);
        assert!(matches!(check_tree_private(&dir, root.path()), Err(Verdict::Untrusted { .. })), "loose subfolder ACL");
    }

    #[test]
    fn a_junction_inside_the_tree_is_refused() {
        use crate::check_tree_private;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("addin");
        std::fs::create_dir_all(&dir).unwrap();
        let target = root.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(dir.join("j")).arg(&target).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let Err(Verdict::Untrusted { reason }) = check_tree_private(&dir, root.path()) else { panic!("junction must be refused") };
        assert!(reason.contains("link or junction"), "{reason}");
    }

    #[test]
    fn a_junction_at_the_folder_or_at_a_parent_is_refused() {
        use crate::{check_folder_private, check_tree_private};
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("addins");
        let real_parent = base.path().join("real");
        std::fs::create_dir_all(real_parent.join("addin")).unwrap();
        std::fs::create_dir(&root).unwrap();
        let junction = |at: &Path, to: &Path| {
            let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        };
        // Control: the same folder reached without a junction is fine.
        std::fs::create_dir(root.join("plain")).unwrap();
        assert_eq!(check_tree_private(&root.join("plain"), &root), Ok(()));

        junction(&root.join("linked"), &real_parent.join("addin"));
        let Err(Verdict::Untrusted { reason }) = check_folder_private(&root.join("linked"), &root) else {
            panic!("a junction at the folder must be refused")
        };
        assert!(reason.contains("symbolic link or junction"), "{reason}");

        junction(&root.join("group"), &real_parent);
        let through_parent = root.join("group").join("addin");
        assert!(through_parent.is_dir(), "the path works through the junction");
        assert!(matches!(check_folder_private(&through_parent, &root), Err(Verdict::Untrusted { .. })), "a junction at a parent up to the root");
        assert!(matches!(check_tree_private(&through_parent, &root), Err(Verdict::Untrusted { .. })));
    }

    #[test]
    fn only_name_surrogate_reparse_tags_count_as_links() {
        // Real tags from winnt.h. Placeholders, WOF compression and dedup stay ordinary files; links and junctions do not.
        for (name, tag, link) in [
            ("IO_REPARSE_TAG_SYMLINK", 0xA000_000C_u32, true),
            ("IO_REPARSE_TAG_MOUNT_POINT (junction)", 0xA000_0003, true),
            ("IO_REPARSE_TAG_CLOUD_1A (OneDrive placeholder)", 0x9000_001A, false),
            ("IO_REPARSE_TAG_WOF (compact /exe)", 0x8000_0017, false),
            ("IO_REPARSE_TAG_DEDUP", 0x8000_0013, false),
            ("IO_REPARSE_TAG_APPEXECLINK", 0x8000_001B, false),
        ] {
            assert_eq!(tag_names_another_object(tag), link, "{name}");
        }
    }

    #[test]
    fn the_real_tag_of_a_junction_is_read_and_classified_as_a_link() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let junction = root.path().join("j");
        let made = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&junction).arg(&target).output().unwrap();
        assert!(made.status.success());
        assert_eq!(reparse_tag(&junction), Some(0xA000_0003), "IO_REPARSE_TAG_MOUNT_POINT");
        assert!(is_link(&junction, &std::fs::symlink_metadata(&junction).unwrap()));
        assert!(!is_link(&target, &std::fs::symlink_metadata(&target).unwrap()), "a plain folder is not a link");
    }
}
