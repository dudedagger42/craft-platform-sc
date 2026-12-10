//! The `core@1.1` proof that a peer holds the per-launch token without sending it.
//!
//! `T` is the 32-byte token, `Nh` and `Na` the host's and the add-in's 32-byte nonces:
//!
//! - add-in proof = HMAC-SHA256(T, `"craft-auth-1\0addin\0" || Nh || Na`)
//! - host proof   = HMAC-SHA256(T, `"craft-auth-1\0host\0" || Na || Nh`)
//!
//! Tokens, nonces and proofs travel as lowercase hex. This module does no I/O and makes no random
//! numbers (the callers hold the OS generator), so it builds for wasm32.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The only scheme `core@1.1` defines.
pub const SCHEME: &str = "hmac-sha256-1";

/// Bytes in a token and in each nonce.
pub const SECRET_LEN: usize = 32;

/// Who the proof is for. Different prefixes keep one side's proof from being replayed as the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Addin,
    Host,
}

impl Role {
    const fn prefix(self) -> &'static [u8] {
        match self {
            Role::Addin => b"craft-auth-1\0addin\0",
            Role::Host => b"craft-auth-1\0host\0",
        }
    }
}

fn mac(token: &[u8], role: Role, first: &[u8], second: &[u8]) -> Option<Hmac<Sha256>> {
    let mut m = Hmac::<Sha256>::new_from_slice(token).ok()?;
    m.update(role.prefix());
    m.update(first);
    m.update(second);
    Some(m)
}

/// The proof as hex; `None` only for a token the MAC cannot take (HMAC takes any length).
pub fn proof(token: &[u8], role: Role, first: &[u8], second: &[u8]) -> Option<String> {
    mac(token, role, first, second).map(|m| to_hex(&m.finalize().into_bytes()))
}

/// Checks a claimed proof in constant time. Anything malformed is simply false.
pub fn verify(token: &[u8], role: Role, first: &[u8], second: &[u8], claimed_hex: &str) -> bool {
    let Some(claimed) = from_hex(claimed_hex) else { return false };
    mac(token, role, first, second).is_some_and(|m| m.verify_slice(&claimed).is_ok())
}

/// Bytes that must not be printed or kept: `Debug` shows nothing, and the memory is wiped when the
/// value goes. The launch token is one.
/// Not `PartialEq`: a derived compare is not constant-time. Use `auth::verify`.
#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// A secret that travels as text (the token's hex in the bootstrap line); same rules as [`Secret`].
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct HexSecret(String);

impl HexSecret {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for HexSecret {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl std::fmt::Debug for HexSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HexSecret(<redacted>)")
    }
}

impl Drop for HexSecret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// Text that is wiped when dropped (the bootstrap line while it is held).
pub use zeroize::Zeroizing;

/// The one line the host writes to the add-in's stdin for `local-1` (TRANSPORT.md 4.2 step 6).
/// The token is the only secret in it, which is why it is not on the command line.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Bootstrap {
    pub craft_bootstrap: u32,
    pub transport: String,
    pub endpoint: String,
    pub token: HexSecret,
    pub host_pid: u32,
}

/// The most an add-in reads for the bootstrap line, newline included.
pub const MAX_BOOTSTRAP_LINE: usize = 4096;

impl Bootstrap {
    pub fn local_1(endpoint: &str, token: &[u8], host_pid: u32) -> Self {
        Self { craft_bootstrap: 1, transport: "local-1".into(), endpoint: endpoint.into(), token: to_hex(token).into(), host_pid }
    }

    /// The line as bytes, in a buffer sized up front so building it never reallocates (a realloc
    /// would leave an unwiped copy of the token behind). Wiped when dropped.
    pub fn to_line(&self) -> Zeroizing<Vec<u8>> {
        let mut line = Zeroizing::new(Vec::with_capacity(MAX_BOOTSTRAP_LINE + 1));
        if serde_json::to_writer(&mut *line, self).is_err() {
            line.clear();
        }
        line.push(b'\n');
        line
    }

    pub fn parse(line: &str) -> Result<Self, String> {
        if line.len() > MAX_BOOTSTRAP_LINE {
            return Err(format!("the bootstrap line is over {MAX_BOOTSTRAP_LINE} bytes"));
        }
        let b: Self = serde_json::from_str(line.trim_end()).map_err(|e| format!("the bootstrap line is not valid: {e}"))?;
        if b.craft_bootstrap != 1 || b.transport != "local-1" {
            return Err(format!("unsupported bootstrap version {} / transport {:?}", b.craft_bootstrap, b.transport));
        }
        if b.token_bytes().is_none() {
            return Err(format!("the token is not {SECRET_LEN} bytes of hex"));
        }
        Ok(b)
    }

    pub fn token_bytes(&self) -> Option<Secret> {
        from_hex(self.token.as_str()).filter(|t| t.len() == SECRET_LEN).map(Secret::new)
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS.get(usize::from(b >> 4)).copied().unwrap_or(b'0')));
        out.push(char::from(DIGITS.get(usize::from(b & 15)).copied().unwrap_or(b'0')));
    }
    out
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || text.len() > 4096 {
        return None;
    }
    text.as_bytes().chunks(2).map(|p| u8::try_from(nibble(*p.first()?)? << 4 | nibble(*p.get(1)?)?).ok()).collect()
}

fn nibble(c: u8) -> Option<u32> {
    char::from(c).to_digit(16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::core::Code;

    const T: [u8; 32] = [7; 32];
    const NH: [u8; 32] = [1; 32];
    const NA: [u8; 32] = [2; 32];

    #[test]
    fn the_token_is_not_in_debug_output() {
        let b = Bootstrap::local_1("e", &[0xab; SECRET_LEN], 1);
        let shown = format!("{b:?} {:?}", b.token_bytes().unwrap());
        assert!(!shown.contains("abab") && !shown.contains("171"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn the_bootstrap_line_round_trips_and_refuses_junk() {
        let b = Bootstrap::local_1("/run/user/1000/craft-ab/s", &T, 4242);
        let line = String::from_utf8(b.to_line().to_vec()).unwrap();
        assert!(line.ends_with('\n') && line.len() < MAX_BOOTSTRAP_LINE && !line[..line.len() - 1].contains('\n'));
        let back = Bootstrap::parse(&line).unwrap();
        assert_eq!(
            (back.craft_bootstrap, &back.transport, &back.endpoint, back.token.as_str(), back.host_pid),
            (b.craft_bootstrap, &b.transport, &b.endpoint, b.token.as_str(), b.host_pid)
        );
        assert_eq!(b.token_bytes().unwrap().expose(), T);
        let short = Bootstrap { token: String::from("00").into(), ..b.clone() };
        let other = Bootstrap { transport: "stdio-1".into(), ..b.clone() };
        let big = Bootstrap { endpoint: "x".repeat(MAX_BOOTSTRAP_LINE), ..b };
        for bad in [
            String::from_utf8(Vec::from(&**short.to_line())).unwrap(),
            String::from_utf8(Vec::from(&**other.to_line())).unwrap(),
            String::from_utf8(Vec::from(&**big.to_line())).unwrap(),
            "{}\n".into(),
            "Loading mesh...\n".into(),
            String::new(),
        ] {
            assert!(Bootstrap::parse(&bad).is_err(), "{bad:.60}");
        }
    }

    #[test]
    fn hex_round_trips_and_rejects_junk() {
        assert_eq!(to_hex(&[0, 1, 0xab, 0xff]), "0001abff");
        assert_eq!(from_hex("0001abff"), Some(vec![0, 1, 0xab, 0xff]));
        assert_eq!(from_hex("0001ABFF"), Some(vec![0, 1, 0xab, 0xff]));
        for bad in ["0", "zz", "0g", "+1", " 1"] {
            assert_eq!(from_hex(bad), None, "{bad}");
        }
    }

    #[test]
    fn proof_matches_the_hmac_sha256_test_vector() {
        // RFC 4231 test case 2 pins the HMAC itself: key "Jefe", data "what do ya want for nothing?".
        let mut m = Hmac::<Sha256>::new_from_slice(b"Jefe").unwrap();
        m.update(b"what do ya want for nothing?");
        assert_eq!(to_hex(&m.finalize().into_bytes()), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn proofs_match_the_fixtures_made_with_python_hmac() {
        assert_eq!(proof(&T, Role::Addin, &NH, &NA).unwrap(), "b0e4d15a95ce5812c35125afef00f65d4646ed79aeb0f6acc0e05f890961c9ea");
        assert_eq!(proof(&T, Role::Host, &NA, &NH).unwrap(), "98186f8657d2d2f35f4ad085bac5afcc5f260ba4d8afbe42df793b454c64ef73");
    }

    #[test]
    fn both_roles_verify_and_nothing_else_does() {
        let addin = proof(&T, Role::Addin, &NH, &NA).unwrap();
        let host = proof(&T, Role::Host, &NA, &NH).unwrap();
        assert_eq!(addin.len(), 64);
        assert_ne!(addin, host);
        assert!(verify(&T, Role::Addin, &NH, &NA, &addin));
        assert!(verify(&T, Role::Host, &NA, &NH, &host));
        // Wrong role, swapped nonces, other token, replayed other side's proof, malformed.
        assert!(!verify(&T, Role::Host, &NH, &NA, &addin));
        assert!(!verify(&T, Role::Addin, &NA, &NH, &addin));
        assert!(!verify(&[8; 32], Role::Addin, &NH, &NA, &addin));
        assert!(!verify(&T, Role::Addin, &NH, &NA, &host));
        for bad in ["", "00", "zz", &addin[..62], &format!("{addin}00")] {
            assert!(!verify(&T, Role::Addin, &NH, &NA, bad), "{bad}");
        }
        assert!(!verify(&T, Role::Addin, &NH, &[3; 32], &addin));
    }

    #[test]
    fn auth_codes_have_the_class_and_remedy_the_design_gives() {
        let f = Code::AuthFailed.failure("The add-in did not prove it was started by the host.");
        assert_eq!((f.class(), f.code().as_str()), (crate::message::Class::Refusal, "core.auth_failed"));
        assert!(matches!(f, crate::Failure::Refusal { remedy: crate::Remedy::RestartAddin, .. }));
        let f = Code::AddinUntrusted.failure("This add-in does not match what was installed.");
        assert!(matches!(f, crate::Failure::Block { remedy: Some(crate::Remedy::UpdateAddin), .. }));
    }
}
