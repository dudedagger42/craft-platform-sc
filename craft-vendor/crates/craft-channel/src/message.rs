//! JSON messages and the `core@1` capability. The schema is `capabilities/core/1.json`; the
//! fixtures beside it are decoded by the tests below, so these types and the schema agree.
//!
//! Receivers ignore fields they do not know: inside a major a capability only grows.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::outbox::Priority;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Envelope {
    Request {
        id: u64,
        method: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        params: Value,
    },
    Response {
        id: u64,
        #[serde(flatten)]
        outcome: Outcome,
    },
    Notify {
        method: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        params: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "RawOutcome")]
pub enum Outcome {
    Result(Value),
    Error(Failure),
}

#[derive(Deserialize)]
struct RawOutcome {
    result: Option<Value>,
    error: Option<Failure>,
}

impl TryFrom<RawOutcome> for Outcome {
    type Error = &'static str;
    fn try_from(raw: RawOutcome) -> Result<Self, &'static str> {
        match (raw.result, raw.error) {
            (Some(r), None) => Ok(Self::Result(r)),
            (None, Some(e)) => Ok(Self::Error(e)),
            _ => Err("a response has exactly one of `result` and `error`"),
        }
    }
}

// Serializing the channel's own types cannot fail: they hold no maps with non-string keys.
fn to_value(v: &impl Serialize) -> Value {
    serde_json::to_value(v).unwrap_or_default()
}

impl Envelope {
    pub fn request(id: u64, method: &str, params: &impl Serialize) -> Self {
        Self::Request { id, method: method.to_owned(), params: to_value(params) }
    }

    pub fn notify(method: &str, params: &impl Serialize) -> Self {
        Self::Notify { method: method.to_owned(), params: to_value(params) }
    }

    pub fn ok(id: u64, result: &impl Serialize) -> Self {
        Self::Response { id, outcome: Outcome::Result(to_value(result)) }
    }

    pub fn err(id: u64, failure: Failure) -> Self {
        Self::Response { id, outcome: Outcome::Error(failure) }
    }

    pub fn method(&self) -> Option<&str> {
        match self {
            Self::Request { method, .. } | Self::Notify { method, .. } => Some(method),
            Self::Response { .. } => None,
        }
    }

    /// Cancel and shutdown jump the queue; everything else keeps its order.
    pub fn priority(&self) -> Priority {
        match self {
            Self::Notify { method, .. } if method == core::CANCEL => Priority::Urgent,
            Self::Request { method, .. } if method == core::SHUTDOWN => Priority::Urgent,
            _ => Priority::Normal,
        }
    }

    pub fn encode(&self) -> Result<(Vec<u8>, Priority), serde_json::Error> {
        Ok((serde_json::to_vec(self)?, self.priority()))
    }

    /// A message the peer should never have sent is its defect.
    pub fn decode(bytes: &[u8]) -> Result<Self, Failure> {
        serde_json::from_slice(bytes)
            .map_err(|e| core::Code::Protocol.failure("The add-in channel received a malformed message.").with_detail(e.to_string()))
    }

    /// Typed params of a request or notification.
    pub fn params<T: DeserializeOwned>(&self) -> Result<T, Failure> {
        let params = match self {
            Self::Request { params, .. } | Self::Notify { params, .. } => params,
            Self::Response { .. } => &Value::Null,
        };
        let params = if params.is_null() { &Value::Object(Default::default()) } else { params };
        T::deserialize(params).map_err(|e| core::Code::BadParams.failure("The parameters are not valid.").with_detail(e.to_string()))
    }
}

/// A stable, namespaced failure code: `core.cancelled`, `fieldcraft.stress.no_support`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Code(String);

impl Code {
    pub fn new(code: &str) -> Option<Self> {
        let segment_ok = |s: &str| {
            let mut chars = s.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        };
        let ok = code.len() <= 128 && code.split('.').count() >= 2 && code.split('.').all(segment_ok);
        ok.then(|| Self(code.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `addin.refused`: the code for a refusal whose own code was malformed.
    pub fn refused() -> Self {
        Self("addin.refused".to_owned())
    }
}

impl TryFrom<String> for Code {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Self::new(&s).ok_or_else(|| format!("`{s}` is not a failure code (namespace.name, lowercase)"))
    }
}

impl From<Code> for String {
    fn from(c: Code) -> String {
        c.0
    }
}

/// Every failure has one of four classes. Only `Defect` is a bug and shown as an error; the
/// others are expected outcomes with a sentence the user reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum Failure {
    /// Known before anything runs: the platform, a missing capability, a version.
    Block {
        code: Code,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remedy: Option<Remedy>,
    },
    /// The work cannot be done as asked; the remedy says what to do instead.
    Refusal {
        code: Code,
        message: String,
        remedy: Remedy,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The user or the host stopped the work; nothing was kept.
    Stopped { code: Code, message: String },
    /// A bug. Reported with the code and the detail.
    Defect {
        code: Code,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

impl Failure {
    pub fn code(&self) -> &Code {
        match self {
            Self::Block { code, .. } | Self::Refusal { code, .. } | Self::Stopped { code, .. } | Self::Defect { code, .. } => code,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Block { message, .. } | Self::Refusal { message, .. } | Self::Stopped { message, .. } | Self::Defect { message, .. } => message,
        }
    }

    pub fn class(&self) -> Class {
        match self {
            Self::Block { .. } => Class::Block,
            Self::Refusal { .. } => Class::Refusal,
            Self::Stopped { .. } => Class::Stopped,
            Self::Defect { .. } => Class::Defect,
        }
    }

    /// Sets the diagnostic detail where the class carries one.
    /// The failure with any remedy only the host may give removed: what an add-in sends must not
    /// be able to offer "Trust this build".
    #[must_use]
    pub fn without_host_only_remedy(mut self) -> Self {
        match &mut self {
            Self::Block { remedy, .. } if matches!(remedy, Some(Remedy::TrustBuild)) => *remedy = None,
            Self::Refusal { remedy, .. } if matches!(remedy, Remedy::TrustBuild) => *remedy = Remedy::Unknown,
            _ => {}
        }
        self
    }

    pub fn with_detail(mut self, text: impl Into<String>) -> Self {
        if let Self::Refusal { detail, .. } | Self::Defect { detail, .. } = &mut self {
            *detail = Some(text.into());
        }
        self
    }

    pub fn with_remedy(mut self, new: Remedy) -> Self {
        match &mut self {
            Self::Block { remedy, .. } => *remedy = Some(new),
            Self::Refusal { remedy, .. } => *remedy = new,
            Self::Stopped { .. } | Self::Defect { .. } => {}
        }
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    Block,
    Refusal,
    Stopped,
    Defect,
}

/// What the user can do about a failure. A closed list that grows by variants; a receiver
/// that meets one it does not know shows the message and offers nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Remedy {
    /// Change part of the input: `what` names it ("faces", "material", a parameter).
    ChangeInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        what: Option<String>,
    },
    /// Ask a different size; `size` is the one that works where it is known.
    Resize {
        bound: Bound,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        measure: Option<String>,
    },
    Retry,
    RestartAddin,
    UpdateAddin,
    /// A developer add-in changed since the user allowed it: offer "Trust this build". Host-only: the
    /// host makes it on its own launch failures and removes it from anything an add-in sends
    /// ([`Failure::without_host_only_remedy`]); a UI honours it only on a launch failure.
    TrustBuild,
    UpdateHost,
    /// Do this in the standalone app instead ("Open in FieldCraft").
    OpenStandalone,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound {
    AtMost,
    AtLeast,
}

pub mod core {
    //! `core@1`: hello and negotiation, lifecycle, log, progress, cancel, failure codes.
    //!
    //! | method | kind | direction |
    //! |---|---|---|
    //! | `core.hello` | request | host -> add-in, first message |
    //! | `core.ready` | request | host -> add-in, the negotiated set |
    //! | `core.ping` | request | either way |
    //! | `core.shutdown` | request, urgent | host -> add-in; it answers, then exits |
    //! | `core.cancel` | notify, urgent | host -> add-in; the request ends with `core.cancelled` |
    //! | `core.progress` | notify | add-in -> host |
    //! | `core.log` | notify | add-in -> host |
    //!
    //! `core@1.1` adds the optional `auth` fields of the hello, its response and `core.ready`,
    //! and the codes `core.auth_failed` and `core.addin_untrusted`.

    use serde::{Deserialize, Serialize};

    use super::{Bound, Class, Failure, Remedy};
    use crate::frame::Limits;

    pub const NAME: &str = "core";
    pub const MAJOR: u32 = 1;
    pub const MINOR: u32 = 1;

    pub const HELLO: &str = "core.hello";
    pub const READY: &str = "core.ready";
    pub const PING: &str = "core.ping";
    pub const SHUTDOWN: &str = "core.shutdown";
    pub const CANCEL: &str = "core.cancel";
    pub const PROGRESS: &str = "core.progress";
    pub const LOG: &str = "core.log";

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Product {
        pub id: String,
        pub name: String,
        pub version: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Platform {
        pub os: String,
        pub arch: String,
    }

    /// A capability version one side serves: `name@major.minor`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CapabilityVersion {
        pub name: String,
        pub major: u32,
        pub minor: u32,
    }

    /// What an add-in needs: it speaks `name@major` up to `minor`, and cannot work below
    /// `min_minor`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Requirement {
        pub name: String,
        pub major: u32,
        pub minor: u32,
        #[serde(default, skip_serializing_if = "is_zero")]
        pub min_minor: u32,
    }

    fn is_zero(n: &u32) -> bool {
        *n == 0
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HostHello {
        pub framing: u32,
        pub host: Product,
        pub platform: Platform,
        pub offers: Vec<CapabilityVersion>,
        pub limits: Limits,
        /// Asks the add-in to prove it holds the launch token (core@1.1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auth: Option<HostAuth>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AddinHello {
        pub framing: u32,
        pub addin: Product,
        pub requires: Vec<Requirement>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub optional: Vec<Requirement>,
        pub limits: Limits,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auth: Option<AddinAuth>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Ready {
        pub capabilities: Vec<CapabilityVersion>,
        /// Optional capabilities the host does not serve: tools needing them show disabled.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub absent: Vec<Requirement>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auth: Option<ReadyAuth>,
    }

    /// The host's half of the challenge: a fresh nonce (hex of 32 random bytes).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HostAuth {
        pub scheme: String,
        pub nonce: String,
    }

    /// The add-in's answer: its own nonce and its proof of the token (see [`crate::auth`]).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AddinAuth {
        pub scheme: String,
        pub nonce: String,
        pub proof: String,
    }

    /// The host's proof, for the add-in to check before it serves anything but `core.*`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReadyAuth {
        pub proof: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Shutdown {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Cancel {
        pub request: u64,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Progress {
        pub request: u64,
        /// 0 to 1; absent while the amount of work is unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fraction: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Level {
        Error,
        Warn,
        Info,
        Debug,
        Trace,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Log {
        pub level: Level,
        pub message: String,
    }

    /// The failure codes `core@1` defines. Each has one class, fixed for the major.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Code {
        PlatformUnsupported,
        MissingCapability,
        FramingVersion,
        Cancelled,
        AddinExited,
        Timeout,
        LimitExceeded,
        BadParams,
        UnknownMethod,
        Protocol,
        Internal,
        AuthFailed,
        AddinUntrusted,
    }

    impl Code {
        pub const ALL: [Code; 13] = [
            Code::PlatformUnsupported,
            Code::MissingCapability,
            Code::FramingVersion,
            Code::Cancelled,
            Code::AddinExited,
            Code::Timeout,
            Code::LimitExceeded,
            Code::BadParams,
            Code::UnknownMethod,
            Code::Protocol,
            Code::Internal,
            Code::AuthFailed,
            Code::AddinUntrusted,
        ];

        pub const fn as_str(self) -> &'static str {
            match self {
                Code::PlatformUnsupported => "core.platform_unsupported",
                Code::MissingCapability => "core.missing_capability",
                Code::FramingVersion => "core.framing_version",
                Code::Cancelled => "core.cancelled",
                Code::AddinExited => "core.addin_exited",
                Code::Timeout => "core.timeout",
                Code::LimitExceeded => "core.limit_exceeded",
                Code::BadParams => "core.bad_params",
                Code::UnknownMethod => "core.unknown_method",
                Code::Protocol => "core.protocol",
                Code::Internal => "core.internal",
                Code::AuthFailed => "core.auth_failed",
                Code::AddinUntrusted => "core.addin_untrusted",
            }
        }

        pub const fn class(self) -> Class {
            match self {
                Code::PlatformUnsupported | Code::MissingCapability | Code::FramingVersion | Code::AddinUntrusted => Class::Block,
                Code::AddinExited | Code::Timeout | Code::LimitExceeded | Code::BadParams | Code::AuthFailed => Class::Refusal,
                Code::Cancelled => Class::Stopped,
                Code::UnknownMethod | Code::Protocol | Code::Internal => Class::Defect,
            }
        }

        pub fn from_code(code: &super::Code) -> Option<Self> {
            Self::ALL.into_iter().find(|c| c.as_str() == code.as_str())
        }

        /// A failure of this code's class with its usual remedy; `with_remedy` changes it.
        pub fn failure(self, message: impl Into<String>) -> Failure {
            let code = super::Code(self.as_str().to_owned());
            let message = message.into();
            let remedy = match self {
                Code::AddinExited | Code::AuthFailed => Remedy::RestartAddin,
                Code::AddinUntrusted => Remedy::UpdateAddin,
                Code::Timeout => Remedy::Retry,
                Code::LimitExceeded => Remedy::Resize { bound: Bound::AtMost, size: None, measure: None },
                _ => Remedy::ChangeInput { what: None },
            };
            match self.class() {
                Class::Block => Failure::Block { code, message, remedy: (self == Code::AddinUntrusted).then_some(remedy) },
                Class::Refusal => Failure::Refusal { code, message, remedy, detail: None },
                Class::Stopped => Failure::Stopped { code, message },
                Class::Defect => Failure::Defect { code, message, detail: None },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::core::{AddinHello, HostHello};
    use super::*;
    use std::path::{Path, PathBuf};

    fn fixtures(dir: &str) -> Vec<(PathBuf, Value)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../capabilities/core/1").join(dir);
        let mut out: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                let v = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
                (p, v)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        assert!(!out.is_empty(), "no fixtures in {}", root.display());
        out
    }

    /// Decodes params by method, so each method's fixture is checked against its Rust type.
    fn decode_params(env: &Envelope) -> Result<(), Failure> {
        match env.method() {
            Some(core::HELLO) => env.params::<HostHello>().map(drop),
            Some(core::READY) => env.params::<core::Ready>().map(drop),
            Some(core::PING) => env.params::<serde_json::Map<String, Value>>().map(drop),
            Some(core::SHUTDOWN) => env.params::<core::Shutdown>().map(drop),
            Some(core::CANCEL) => env.params::<core::Cancel>().map(drop),
            Some(core::PROGRESS) => env.params::<core::Progress>().map(drop),
            Some(core::LOG) => env.params::<core::Log>().map(drop),
            Some(other) => panic!("fixture uses a method core@1 does not define: {other}"),
            None => Ok(()),
        }
    }

    #[test]
    fn valid_fixtures_decode_and_round_trip() {
        for (path, json) in fixtures("valid") {
            let env: Envelope = serde_json::from_value(json.clone()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            decode_params(&env).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hello-reply")) {
                let Envelope::Response { outcome: Outcome::Result(r), .. } = &env else { panic!("{}", path.display()) };
                serde_json::from_value::<AddinHello>(r.clone()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            }
            assert_eq!(serde_json::to_value(&env).unwrap(), json, "{} does not round-trip", path.display());
        }
    }

    #[test]
    fn every_core_code_has_a_fixture_of_its_class() {
        let mut seen = std::collections::HashSet::new();
        for (path, json) in fixtures("valid") {
            let Ok(Envelope::Response { outcome: Outcome::Error(f), .. }) = serde_json::from_value(json) else { continue };
            if !f.code().as_str().starts_with("core.") {
                continue;
            }
            let code = core::Code::from_code(f.code()).unwrap_or_else(|| panic!("{}: not a core code", path.display()));
            assert_eq!(f.class(), code.class(), "{}", path.display());
            seen.insert(code);
        }
        for code in core::Code::ALL {
            assert!(seen.contains(&code), "no fixture for {}", code.as_str());
        }
    }

    #[test]
    fn the_minor_in_the_schema_is_the_minor_in_code() {
        let schema: Value =
            serde_json::from_slice(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../capabilities/core/1.json")).unwrap()).unwrap();
        assert_eq!(schema["x-craft"]["minor"], core::MINOR);
    }

    #[test]
    fn auth_fixtures_carry_the_proofs_the_code_makes() {
        use crate::auth::{self, Role};
        let (nh, na, token) = ([1u8; 32], [2u8; 32], [7u8; 32]);
        let reply = fixtures("valid").into_iter().find(|(p, _)| p.ends_with("hello-reply-auth.json")).unwrap().1;
        let hello: AddinHello = serde_json::from_value(reply["result"].clone()).unwrap();
        let a = hello.auth.unwrap();
        assert_eq!(a.scheme, auth::SCHEME);
        assert_eq!(auth::from_hex(&a.nonce).unwrap(), na);
        assert!(auth::verify(&token, Role::Addin, &nh, &na, &a.proof));
        let ready = fixtures("valid").into_iter().find(|(p, _)| p.ends_with("ready-auth.json")).unwrap().1;
        let ready: core::Ready = serde_json::from_value(ready["params"].clone()).unwrap();
        assert!(auth::verify(&token, Role::Host, &na, &nh, &ready.auth.unwrap().proof));
    }

    #[test]
    fn codes_are_validated() {
        for good in ["core.cancelled", "fieldcraft.stress.no_support", "a.b1_2"] {
            assert!(Code::new(good).is_some(), "{good}");
        }
        for bad in ["", "core", "Core.x", "core.", ".x", "core.x-y", "core.1x", "core..x", &"a.".repeat(70)] {
            assert!(Code::new(bad).is_none(), "{bad}");
        }
        let bad = r#"{"class":"defect","code":"NotACode","message":"m"}"#;
        assert!(serde_json::from_str::<Failure>(bad).is_err());
    }

    #[test]
    fn unknown_remedy_and_extra_fields_are_tolerated() {
        let json = r#"{"class":"refusal","code":"x.y","message":"m","remedy":{"action":"buy_more_ram"},"new_field":1}"#;
        let f: Failure = serde_json::from_str(json).unwrap();
        assert!(matches!(f, Failure::Refusal { remedy: Remedy::Unknown, .. }));
    }

    #[test]
    fn hostile_messages_are_failures_not_panics() {
        let cases: &[&[u8]] = &[
            b"",
            b"\xff\xfe",
            b"null",
            b"[]",
            br#"{"kind":"request"}"#,
            br#"{"kind":"request","id":-1,"method":"core.ping"}"#,
            br#"{"kind":"response","id":1}"#,
            br#"{"kind":"response","id":1,"result":{},"error":{"class":"defect","code":"a.b","message":"m"}}"#,
            br#"{"kind":"teleport"}"#,
            br#"{"kind":"notify","method":7}"#,
        ];
        for bytes in cases {
            let err = Envelope::decode(bytes).expect_err(&String::from_utf8_lossy(bytes));
            assert_eq!(err.code().as_str(), "core.protocol");
            assert_eq!(err.class(), Class::Defect);
        }
        let env = Envelope::decode(br#"{"kind":"notify","method":"core.cancel","params":{"request":"x"}}"#).unwrap();
        assert_eq!(env.params::<core::Cancel>().unwrap_err().class(), Class::Refusal);
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(Envelope::decode(deep.as_bytes()).is_err());
    }

    #[test]
    fn priority_follows_method() {
        assert_eq!(Envelope::notify(core::CANCEL, &core::Cancel { request: 1 }).priority(), Priority::Urgent);
        assert_eq!(Envelope::request(1, core::SHUTDOWN, &core::Shutdown { reason: None }).priority(), Priority::Urgent);
        assert_eq!(Envelope::request(1, core::PING, &serde_json::json!({})).priority(), Priority::Normal);
        assert_eq!(Envelope::notify(core::PROGRESS, &serde_json::json!({})).priority(), Priority::Normal);
    }
}
