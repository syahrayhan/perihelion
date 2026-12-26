//! Certificates the browser pane was told to trust, as T3 Code keeps them: one address, one
//! certificate and one fault, per browser profile.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::browser_profiles::INCOGNITO_PROFILE;
use crate::engine::Engine;
use crate::error::{Error, Result};

const KEY: &str = "browser_certificates";
/// Server-chosen names must not flood the question.
const MAX_NAME: usize = 120;

/// What is wrong with a certificate that the user may overlook. Anything else stays refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateFault {
    Authority,
    Name,
    Date,
}

impl CertificateFault {
    /// The fault for the Security framework's status for a trust evaluation.
    pub fn from_status(status: i64) -> Option<Self> {
        match status {
            // errSecNotTrusted, and errSecCreateChainFailed: the issuer was not sent
            -67843 | -25318 => Some(Self::Authority),
            // errSecHostNameMismatch
            -67602 => Some(Self::Name),
            // errSecCertificateExpired, errSecCertificateNotValidYet
            -67818 | -67819 => Some(Self::Date),
            _ => None,
        }
    }

    /// Chromium's name for it, which an approval is kept under.
    pub fn code(self) -> &'static str {
        match self {
            Self::Authority => "net::ERR_CERT_AUTHORITY_INVALID",
            Self::Name => "net::ERR_CERT_COMMON_NAME_INVALID",
            Self::Date => "net::ERR_CERT_DATE_INVALID",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::Authority => "No trusted authority issued this certificate.",
            Self::Name => "This certificate is not for this address.",
            Self::Date => "This certificate has expired or is not valid yet.",
        }
    }
}

/// One certificate the user trusted for one address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateApproval {
    pub origin: String,
    pub fingerprint: String,
    pub error: String,
}

/// What the question shows of a certificate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CertificateDetails {
    pub subject: String,
    pub issuer: String,
    /// `YYYY-MM-DD`, in UTC.
    pub not_before: String,
    pub not_after: String,
    /// `sha256/` and the base64 of the digest, as T3 Code shows it.
    pub fingerprint: String,
}

/// The address an approval is for: the site without its default port.
pub fn certificate_origin(host: &str, port: u16) -> String {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    match port {
        443 | 0 => format!("https://{host}"),
        port => format!("https://{host}:{port}"),
    }
}

/// One DER element: its tag, its contents and what follows it.
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let length = if first < 0x80 {
        usize::from(first)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 || count > rest.len() {
            return None;
        }
        let (bytes, after) = rest.split_at(count);
        rest = after;
        bytes
            .iter()
            .fold(0, |length, &byte| length << 8 | usize::from(byte))
    };
    (length <= rest.len()).then(|| (tag, &rest[..length], &rest[length..]))
}

fn text(tag: u8, value: &[u8]) -> String {
    let text = if tag == 0x1e {
        let units: Vec<u16> = value
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(value).into_owned()
    };
    // No new lines, and nothing that turns the text around.
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|&c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(MAX_NAME) {
        Some((at, _)) => format!("{}…", &flat[..at]),
        None => flat,
    }
}

/// A name's common name, else its organization.
fn name(mut sets: &[u8]) -> String {
    let (mut common, mut organization) = (None, None);
    while let Some((_, set, after)) = element(sets) {
        sets = after;
        let Some((_, pair, _)) = element(set) else {
            continue;
        };
        let Some((0x06, id, value)) = element(pair) else {
            continue;
        };
        let Some((tag, value, _)) = element(value) else {
            continue;
        };
        match id {
            [0x55, 0x04, 0x03] => common = Some(text(tag, value)),
            [0x55, 0x04, 0x0a] => organization = Some(text(tag, value)),
            _ => {}
        }
    }
    common.or(organization).unwrap_or_default()
}

/// The day of a UTCTime (0x17) or GeneralizedTime (0x18).
fn day(tag: u8, value: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(value).ok()?;
    let value = match tag {
        0x17 => {
            let century = if value.get(..2)? < "50" { "20" } else { "19" };
            format!("{century}{value}")
        }
        0x18 => value.to_owned(),
        _ => return None,
    };
    let digits = value.get(..8)?;
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..]))
}

/// Reads an X.509 certificate in DER. `None` when it is not one.
pub fn certificate_details(der: &[u8]) -> Option<CertificateDetails> {
    let (0x30, certificate, _) = element(der)? else {
        return None;
    };
    let (0x30, mut rest, _) = element(certificate)? else {
        return None;
    };
    // The version is there from version 2 on.
    if let Some((0xa0, _, after)) = element(rest) {
        rest = after;
    }
    let (_, _, rest) = element(rest)?; // serial number
    let (_, _, rest) = element(rest)?; // signature algorithm
    let (_, issuer, rest) = element(rest)?;
    let (_, validity, rest) = element(rest)?;
    let (_, subject, _) = element(rest)?;
    let (tag, from, until) = element(validity)?;
    let not_before = day(tag, from)?;
    let (tag, until, _) = element(until)?;
    Some(CertificateDetails {
        subject: name(subject),
        issuer: name(issuer),
        not_before,
        not_after: day(tag, until)?,
        fingerprint: format!(
            "sha256/{}",
            crate::voice::base64_encode(&crate::sha256::digest(der))
        ),
    })
}

/// Approvals by browser profile.
pub type CertificateApprovals = BTreeMap<String, Vec<CertificateApproval>>;

impl Engine {
    /// What the user trusted and Perihelion kept. An unreadable record trusts nothing.
    pub fn certificate_approvals(&self) -> CertificateApprovals {
        self.saved_certificate_approvals().unwrap_or_default()
    }

    fn saved_certificate_approvals(&self) -> Result<CertificateApprovals> {
        let Some(saved) = self.store().get_setting(KEY)? else {
            return Ok(CertificateApprovals::new());
        };
        serde_json::from_str(&saved)
            .map_err(|_| Error::Invalid("Couldn't read the trusted certificates".into()))
    }

    fn save_certificate_approvals(&self, approvals: &CertificateApprovals) -> Result<()> {
        let json = serde_json::to_string(approvals)
            .map_err(|_| Error::Invalid("Couldn't save the certificate approval".into()))?;
        Ok(self.store().set_setting(KEY, &json)?)
    }

    /// Keeps `approval` for `profile`. Incognito keeps nothing.
    pub fn trust_certificate(&self, profile: &str, approval: &CertificateApproval) -> Result<()> {
        if profile == INCOGNITO_PROFILE {
            return Ok(());
        }
        let mut all = self.saved_certificate_approvals()?;
        let list = all.entry(profile.to_owned()).or_default();
        if !list.contains(approval) {
            list.push(approval.clone());
        }
        self.save_certificate_approvals(&all)
    }

    /// Forgets `profile`'s approvals, as clearing its cookies does.
    pub fn forget_certificates(&self, profile: &str) -> Result<()> {
        let mut all = self.saved_certificate_approvals()?;
        if all.remove(profile).is_some() {
            self.save_certificate_approvals(&all)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A self-signed certificate made for these tests; its key was never kept.
    const CERTIFICATE: &[u8] = include_bytes!("browser_certificates_test.der");

    #[test]
    fn a_certificate_is_read_for_the_question() {
        let details = certificate_details(CERTIFICATE).unwrap();
        assert_eq!(
            details,
            CertificateDetails {
                subject: "dev.example.test".into(),
                issuer: "dev.example.test".into(),
                not_before: "2026-12-26".into(),
                not_after: "2027-12-26".into(),
                fingerprint: "sha256/8XK5pB+yZp5BndSWmxbmtSt1kjbhgP2USBWSBud7GhI=".into(),
            }
        );
        for bad in [&[][..], &CERTIFICATE[..40], b"not a certificate"] {
            assert_eq!(certificate_details(bad), None);
        }
    }

    #[test]
    fn a_name_cannot_add_lines_or_flood_the_question() {
        assert_eq!(text(0x0c, b"a\nb\t c\xe2\x80\xae"), "a b c");
        assert_eq!(text(0x0c, &[b'a'; 200]).chars().count(), MAX_NAME + 1);
    }

    #[test]
    fn only_faults_the_user_can_judge_are_offered() {
        assert_eq!(
            CertificateFault::from_status(-67843),
            Some(CertificateFault::Authority)
        );
        assert_eq!(
            CertificateFault::from_status(-25318),
            Some(CertificateFault::Authority)
        );
        // errSecCertificateRevoked, and "not standards compliant", which needs the chain read
        assert_eq!(CertificateFault::from_status(-67820), None);
        assert_eq!(CertificateFault::from_status(-67901), None);
        assert_eq!(
            certificate_origin("Example.COM", 443),
            "https://example.com"
        );
        assert_eq!(certificate_origin("::1", 8443), "https://[::1]:8443");
        assert_eq!(certificate_origin("[::1]", 8443), "https://[::1]:8443");
    }

    #[test]
    fn an_approval_is_kept_per_profile_until_forgotten() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let approval = CertificateApproval {
            origin: "https://localhost:8443".into(),
            fingerprint: "sha256/x".into(),
            error: CertificateFault::Authority.code().into(),
        };
        engine.trust_certificate("default", &approval).unwrap();
        engine.trust_certificate("default", &approval).unwrap();
        engine
            .trust_certificate(INCOGNITO_PROFILE, &approval)
            .unwrap();
        let kept = engine.certificate_approvals();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept["default"], std::slice::from_ref(&approval));
        engine.forget_certificates("default").unwrap();
        assert!(engine.certificate_approvals().is_empty());
    }

    #[test]
    fn a_record_that_cannot_be_read_is_not_written_over() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine.store().set_setting(KEY, "not json").unwrap();
        assert!(engine.certificate_approvals().is_empty());
        let approval = CertificateApproval {
            origin: "https://a".into(),
            fingerprint: "sha256/x".into(),
            error: CertificateFault::Authority.code().into(),
        };
        assert!(engine.trust_certificate("default", &approval).is_err());
        assert!(engine.forget_certificates("default").is_err());
        assert_eq!(
            engine.store().get_setting(KEY).unwrap().as_deref(),
            Some("not json")
        );
    }
}
