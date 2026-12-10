//! Capability negotiation. The host runs it on the two hellos and sends the result in
//! `core.ready`; a required capability it cannot serve is a Block naming that capability.

use std::collections::HashSet;

use crate::message::core::{self, AddinHello, CapabilityVersion, HostHello, Requirement};
use crate::message::{Failure, Remedy};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    pub capabilities: Vec<CapabilityVersion>,
    pub absent: Vec<Requirement>,
}

impl Negotiated {
    pub fn ready(&self) -> core::Ready {
        core::Ready { capabilities: self.capabilities.clone(), absent: self.absent.clone(), auth: None }
    }

    pub fn minor(&self, name: &str, major: u32) -> Option<u32> {
        self.capabilities.iter().find(|c| c.name == name && c.major == major).map(|c| c.minor)
    }
}

/// Checks the framing version, that the add-in requires `core@1`, then negotiates.
pub fn negotiate_hello(host: &HostHello, addin: &AddinHello) -> Result<Negotiated, Failure> {
    if host.framing != addin.framing {
        let remedy = if addin.framing < host.framing { Remedy::UpdateAddin } else { Remedy::UpdateHost };
        let message = format!("{} uses channel framing {}; this host uses framing {}.", addin.addin.name, addin.framing, host.framing);
        return Err(core::Code::FramingVersion.failure(message).with_remedy(remedy));
    }
    if !addin.requires.iter().any(|r| r.name == core::NAME && r.major == core::MAJOR) {
        return Err(core::Code::Protocol.failure("The add-in's hello does not require core@1.").with_detail(addin.addin.id.clone()));
    }
    negotiate(&host.offers, &addin.requires, &addin.optional)
}

/// Per capability the highest minor both sides speak. A required capability the host lacks,
/// or serves below `min_minor`, is a Block; a missing optional one is listed as absent.
pub fn negotiate(offers: &[CapabilityVersion], requires: &[Requirement], optional: &[Requirement]) -> Result<Negotiated, Failure> {
    check_unique(offers.iter().map(|o| (o.name.as_str(), o.major)), "offers")?;
    check_unique(requires.iter().chain(optional).map(|r| (r.name.as_str(), r.major)), "requirements")?;
    for r in requires.iter().chain(optional) {
        if r.min_minor > r.minor {
            return Err(core::Code::Protocol
                .failure("The add-in states a minimum version above the version it speaks.")
                .with_detail(format!("{}@{}: min_minor {} > minor {}", r.name, r.major, r.min_minor, r.minor)));
        }
    }

    let mut capabilities = Vec::new();
    let mut missing = Vec::new();
    let mut absent = Vec::new();
    for (r, required) in requires.iter().map(|r| (r, true)).chain(optional.iter().map(|r| (r, false))) {
        match agree(offers, r) {
            Ok(agreed) => capabilities.push(agreed),
            Err(shortfall) if required => missing.push((r, shortfall)),
            Err(_) => absent.push(r.clone()),
        }
    }
    if missing.is_empty() {
        return Ok(Negotiated { capabilities, absent });
    }

    let names: Vec<String> = missing.iter().map(|(r, s)| s.describe(r)).collect();
    let remedy = if missing.iter().any(|(_, s)| matches!(s, Shortfall::NewerMajorOnly)) { Remedy::UpdateAddin } else { Remedy::UpdateHost };
    let message = format!("This add-in needs {} from this SolidCraft.", names.join(", "));
    Err(core::Code::MissingCapability.failure(message).with_remedy(remedy))
}

enum Shortfall {
    NotOffered,
    NewerMajorOnly,
    TooOld { offered: u32 },
}

impl Shortfall {
    fn describe(&self, r: &Requirement) -> String {
        let want = format!("{}@{}.{}", r.name, r.major, r.min_minor);
        match self {
            Shortfall::NotOffered => format!("{want} (not served)"),
            Shortfall::NewerMajorOnly => format!("{want} (only a newer major is served)"),
            Shortfall::TooOld { offered } => format!("{want} (serves {}@{}.{offered})", r.name, r.major),
        }
    }
}

fn agree(offers: &[CapabilityVersion], r: &Requirement) -> Result<CapabilityVersion, Shortfall> {
    let same_name = || offers.iter().filter(|o| o.name == r.name);
    let Some(offer) = same_name().find(|o| o.major == r.major) else {
        return Err(if same_name().any(|o| o.major > r.major) { Shortfall::NewerMajorOnly } else { Shortfall::NotOffered });
    };
    if offer.minor < r.min_minor {
        return Err(Shortfall::TooOld { offered: offer.minor });
    }
    Ok(CapabilityVersion { name: r.name.clone(), major: r.major, minor: offer.minor.min(r.minor) })
}

fn check_unique<'a>(items: impl Iterator<Item = (&'a str, u32)>, what: &str) -> Result<(), Failure> {
    let mut seen = HashSet::new();
    for (name, major) in items {
        let valid = name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(core::Code::Protocol.failure("A capability name is not valid.").with_detail(format!("{what}: {name:?}")));
        }
        if !seen.insert((name, major)) {
            return Err(core::Code::Protocol.failure("A capability is listed twice.").with_detail(format!("{what}: {name}@{major}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Limits;
    use crate::message::Class;
    use crate::message::core::{Platform, Product};

    fn offer(s: &str) -> CapabilityVersion {
        let (name, v) = s.split_once('@').unwrap();
        let (major, minor) = v.split_once('.').unwrap();
        CapabilityVersion { name: name.into(), major: major.parse().unwrap(), minor: minor.parse().unwrap() }
    }

    /// `name@major.minor` or `name@major.minor>=min_minor`.
    fn req(s: &str) -> Requirement {
        let (v, min) = s.split_once(">=").map_or((s, 0), |(v, m)| (v, m.parse().unwrap()));
        let o = offer(v);
        Requirement { name: o.name, major: o.major, minor: o.minor, min_minor: min }
    }

    fn list<T>(s: &str, f: fn(&str) -> T) -> Vec<T> {
        s.split_whitespace().map(f).collect()
    }

    #[test]
    fn table() {
        struct Case {
            offers: &'static str,
            requires: &'static str,
            optional: &'static str,
            agreed: &'static str,
            absent: &'static str,
        }
        let cases = [
            Case { offers: "core@1.0", requires: "core@1.0", optional: "", agreed: "core@1.0", absent: "" },
            // Highest common minor, from either side.
            Case { offers: "core@1.3 mesh@1.1", requires: "core@1.1 mesh@1.4", optional: "", agreed: "core@1.1 mesh@1.1", absent: "" },
            // Several majors offered: the add-in's major is chosen.
            Case { offers: "ui@1.2 ui@2.0", requires: "ui@1.5", optional: "", agreed: "ui@1.2", absent: "" },
            Case { offers: "ui@1.2 ui@2.0", requires: "ui@2.1", optional: "", agreed: "ui@2.0", absent: "" },
            // Optional: agreed when served, absent otherwise, never a failure.
            Case {
                offers: "core@1.0 values@1.0",
                requires: "core@1.0",
                optional: "values@1.0 jobs@1.0 mesh@1.2>=2",
                agreed: "core@1.0 values@1.0",
                absent: "jobs@1.0 mesh@1.2",
            },
            Case { offers: "core@1.0", requires: "", optional: "", agreed: "", absent: "" },
        ];
        for c in cases {
            let got = negotiate(&list(c.offers, offer), &list(c.requires, req), &list(c.optional, req)).unwrap();
            assert_eq!(got.capabilities, list(c.agreed, offer), "{}", c.offers);
            let absent: Vec<_> = got.absent.iter().map(|r| CapabilityVersion { name: r.name.clone(), major: r.major, minor: r.minor }).collect();
            assert_eq!(absent, list(c.absent, offer), "{}", c.offers);
        }
    }

    #[test]
    fn missing_required_is_a_block_naming_it() {
        let cases = [
            ("core@1.0", "core@1.0 mesh@1.0", "mesh@1.0 (not served)", Remedy::UpdateHost),
            ("core@1.0 mesh@1.1", "mesh@1.3>=2", "mesh@1.2 (serves mesh@1.1)", Remedy::UpdateHost),
            ("ui@2.0", "ui@1.4", "ui@1.0 (only a newer major is served)", Remedy::UpdateAddin),
        ];
        for (offers, requires, named, remedy) in cases {
            let f = negotiate(&list(offers, offer), &list(requires, req), &[]).unwrap_err();
            assert_eq!(f.class(), Class::Block);
            assert_eq!(f.code().as_str(), "core.missing_capability");
            assert!(f.message().contains(named), "{} lacks {named}", f.message());
            assert!(matches!(f, Failure::Block { remedy: Some(ref r), .. } if *r == remedy), "{f:?}");
        }
        let both = negotiate(&list("core@1.0", offer), &list("mesh@1.0 jobs@1.0", req), &[]).unwrap_err();
        assert!(both.message().contains("mesh@1.0") && both.message().contains("jobs@1.0"));
    }

    #[test]
    fn malformed_lists_are_defects() {
        let cases = [
            ("core@1.0 core@1.1", "core@1.0", ""),
            ("core@1.0", "core@1.0 core@1.2", ""),
            ("core@1.0", "core@1.0", "core@1.0"),
            ("core@1.0", "core@1.0>=1", ""),
            ("Core@1.0", "", ""),
            ("core@1.0", "mesh_x@1.0", ""),
        ];
        for (offers, requires, optional) in cases {
            let f = negotiate(&list(offers, offer), &list(requires, req), &list(optional, req)).unwrap_err();
            assert_eq!(f.class(), Class::Defect, "{offers} / {requires} / {optional}");
        }
    }

    fn hellos(host_framing: u32, addin_framing: u32, requires: &str) -> (HostHello, AddinHello) {
        let product = |id: &str| Product { id: id.into(), name: id.into(), version: "0.1.0".into() };
        let host = HostHello {
            framing: host_framing,
            host: product("solidcraft"),
            platform: Platform { os: "windows".into(), arch: "x86_64".into() },
            offers: list("core@1.0 mesh@1.0", offer),
            limits: Limits::default(),
            auth: None,
        };
        let addin = AddinHello {
            framing: addin_framing,
            addin: product("fieldcraft"),
            requires: list(requires, req),
            optional: vec![],
            limits: Limits::default(),
            auth: None,
        };
        (host, addin)
    }

    #[test]
    fn hello_checks_framing_and_core() {
        let (h, a) = hellos(1, 1, "core@1.0 mesh@1.0");
        assert_eq!(negotiate_hello(&h, &a).unwrap().minor("mesh", 1), Some(0));
        let (h, a) = hellos(1, 2, "core@1.0");
        let f = negotiate_hello(&h, &a).unwrap_err();
        assert_eq!((f.class(), f.code().as_str()), (Class::Block, "core.framing_version"));
        let (h, a) = hellos(1, 1, "mesh@1.0");
        assert_eq!(negotiate_hello(&h, &a).unwrap_err().class(), Class::Defect);
    }
}
