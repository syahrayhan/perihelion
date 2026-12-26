//! Certificates the user trusted, and reading one from WebKit's trust object.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSData, NSError};
use perihelion_engine::{
    CertificateApproval, CertificateApprovals, CertificateDetails, CertificateFault,
    DEFAULT_PROFILE, certificate_details, profile_store_id,
};

/// An opaque `SecTrustRef`, as WebKit hands it out.
#[repr(C)]
pub(super) struct SecTrust {
    _private: [u8; 0],
}

// SAFETY: a `SecTrustRef` is a pointer to the opaque struct of this name.
unsafe impl RefEncode for SecTrust {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__SecTrust", &[]));
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecTrustEvaluateWithError(trust: *const SecTrust, error: *mut *mut NSError) -> u8;
    fn SecTrustCopyPolicies(trust: *const SecTrust, policies: *mut *mut NSArray) -> i32;
    fn SecTrustSetPolicies(trust: *const SecTrust, policies: &AnyObject) -> i32;
    fn SecPolicyCreateBasicX509() -> *mut AnyObject;
    fn SecTrustSetNetworkFetchAllowed(trust: *const SecTrust, allowed: u8) -> i32;
    /// The certificate is borrowed from the trust.
    fn SecTrustGetCertificateAtIndex(trust: *const SecTrust, index: isize) -> *const c_void;
    fn SecCertificateCopyData(certificate: *const c_void) -> *mut NSData;
}

/// Keeps a trust object past the callback that handed it over.
pub(super) fn retain(trust: NonNull<SecTrust>) -> Option<Retained<AnyObject>> {
    // SAFETY: a CoreFoundation object answers retain and release as an object does.
    unsafe { Retained::retain(trust.as_ptr().cast::<AnyObject>()) }
}

/// What the server sent, as the question shows it.
pub(super) fn details(trust: NonNull<SecTrust>) -> Option<CertificateDetails> {
    // SAFETY: `trust` is a live trust object; the copied data is ours to release.
    let der = unsafe {
        let leaf = SecTrustGetCertificateAtIndex(trust.as_ptr(), 0);
        if leaf.is_null() {
            return None;
        }
        Retained::from_raw(SecCertificateCopyData(leaf))?
    };
    certificate_details(&der.to_vec())
}

/// What is wrong with `trust`, when it is something the user may overlook. Nothing is fetched,
/// so this does not wait for the network.
pub(super) fn fault(trust: NonNull<SecTrust>) -> Option<CertificateFault> {
    let mut error: *mut NSError = std::ptr::null_mut();
    // SAFETY: `trust` is a live trust object; the error is ours to release.
    let error = unsafe {
        SecTrustSetNetworkFetchAllowed(trust.as_ptr(), 0);
        if SecTrustEvaluateWithError(trust.as_ptr(), &mut error) != 0 {
            return None;
        }
        Retained::from_raw(error)?
    };
    let status = error.code() as i64;
    // errSecCertificateIsNotStandard covers more than one thing. Without a trusted root it is
    // the issuer that is in doubt, which the user may judge.
    CertificateFault::from_status(status).or_else(|| {
        (status == -67901 && basic_fault(trust) == Some(CertificateFault::Authority))
            .then_some(CertificateFault::Authority)
    })
}

/// What is wrong with the chain, what is asked of a site's certificate aside. `None` also
/// when that cannot be told, which offers nothing.
fn basic_fault(trust: NonNull<SecTrust>) -> Option<CertificateFault> {
    let trust = trust.as_ptr();
    // SAFETY: `trust` is a live trust object; what is copied and created is ours to release.
    // Its own policies are put back before anyone else looks at it.
    unsafe {
        let mut policies = std::ptr::null_mut();
        if SecTrustCopyPolicies(trust, &mut policies) != 0 {
            return None;
        }
        let (Some(policies), Some(basic)) = (
            Retained::from_raw(policies),
            Retained::from_raw(SecPolicyCreateBasicX509()),
        ) else {
            return None;
        };
        if SecTrustSetPolicies(trust, &basic) != 0 {
            return None;
        }
        let mut error: *mut NSError = std::ptr::null_mut();
        SecTrustEvaluateWithError(trust, &mut error);
        let error = Retained::from_raw(error);
        if SecTrustSetPolicies(trust, &policies) != 0 {
            return None;
        }
        CertificateFault::from_status(error?.code() as i64)
    }
}

/// The question about a page whose certificate the system refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateAsk {
    /// The browser profile the page is in.
    pub(crate) profile: String,
    pub(crate) origin: String,
    pub(crate) fault: CertificateFault,
    pub(crate) details: CertificateDetails,
}

impl CertificateAsk {
    pub(crate) fn approval(&self) -> CertificateApproval {
        CertificateApproval {
            origin: self.origin.clone(),
            fingerprint: self.details.fingerprint.clone(),
            error: self.fault.code().to_owned(),
        }
    }

    /// The site, as the question names it.
    pub(crate) fn host(&self) -> &str {
        self.origin.trim_start_matches("https://")
    }
}

/// Whether the profile's approvals outlive the app: it has a store on disk.
pub(crate) fn kept(profile: &str) -> bool {
    profile == DEFAULT_PROFILE
        || profile_store_id(profile).is_some() && super::data_store::separate_stores()
}

// The delegate asks on the main thread, where the pane answers too.
thread_local! {
    static APPROVALS: RefCell<CertificateApprovals> = RefCell::default();
}

/// Adds what was saved in an earlier run.
pub(crate) fn load(saved: CertificateApprovals) {
    for (profile, approvals) in saved {
        for approval in approvals {
            remember(&profile, approval);
        }
    }
}

pub(crate) fn remember(profile: &str, approval: CertificateApproval) {
    APPROVALS.with_borrow_mut(|all| {
        let list = all.entry(profile.to_owned()).or_default();
        if !list.contains(&approval) {
            list.push(approval);
        }
    });
}

pub(crate) fn forget(profile: &str) {
    APPROVALS.with_borrow_mut(|all| all.remove(profile));
}

/// The faults approved for this certificate at this address.
pub(super) fn approved(profile: &str, origin: &str, fingerprint: &str) -> Vec<String> {
    APPROVALS.with_borrow(|all| {
        all.get(profile)
            .into_iter()
            .flatten()
            .filter(|a| a.origin == origin && a.fingerprint == fingerprint)
            .map(|a| a.error.clone())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSDate, NSString, NSURLCredential};

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecCertificateCreateWithData(allocator: *const c_void, data: &NSData) -> *const c_void;
        fn SecPolicyCreateSSL(server: u8, host: &NSString) -> *const c_void;
        fn SecTrustCreateWithCertificates(
            certificate: *const c_void,
            policy: *const c_void,
            trust: *mut *mut SecTrust,
        ) -> i32;
        fn SecTrustSetVerifyDate(trust: *const SecTrust, date: &NSDate) -> i32;
        fn SecTrustSetAnchorCertificates(trust: *const SecTrust, anchors: &NSArray) -> i32;
    }

    const CERTIFICATE: &[u8] =
        include_bytes!("../../../perihelion-engine/src/browser_certificates_test.der");
    /// 2027-06-01, while the test certificate is valid.
    const VALID: f64 = 1_811_808_000.;

    /// The same, but made for 900 days, which is too long for a site's certificate.
    const LONG: &[u8] =
        include_bytes!("../../../perihelion-engine/src/browser_certificates_long_test.der");

    /// A trust as a connection to `host` at `unix` would have it. Leaks; a test.
    fn trust(host: &str, unix: f64) -> NonNull<SecTrust> {
        trust_of(CERTIFICATE, host, unix)
    }

    fn trust_of(der: &[u8], host: &str, unix: f64) -> NonNull<SecTrust> {
        // SAFETY: the calls take the objects the earlier ones made.
        unsafe {
            let certificate =
                SecCertificateCreateWithData(std::ptr::null(), &NSData::with_bytes(der));
            let policy = SecPolicyCreateSSL(1, &NSString::from_str(host));
            let mut trust = std::ptr::null_mut();
            assert_eq!(
                SecTrustCreateWithCertificates(certificate, policy, &mut trust),
                0
            );
            SecTrustSetVerifyDate(trust, &NSDate::dateWithTimeIntervalSince1970(unix));
            NonNull::new(trust).unwrap()
        }
    }

    #[test]
    fn a_self_signed_certificate_is_read_and_its_fault_named() {
        let good_host = trust("dev.example.test", VALID);
        assert_eq!(fault(good_host), Some(CertificateFault::Authority));
        let details = details(good_host).unwrap();
        assert_eq!(details.subject, "dev.example.test");
        // The path WebKit takes once approved: a credential for this very trust.
        let held = retain(good_host).unwrap();
        // SAFETY: a class method taking the trust, as the delegate calls it.
        let credential: Option<Retained<NSURLCredential>> = unsafe {
            msg_send![class!(NSURLCredential), credentialForTrust: good_host.as_ptr().cast_const()]
        };
        assert!(credential.is_some());
        drop(held);
        // Each other fault is one of the three, or nothing that may be trusted.
        assert!(fault(trust("other.example.test", VALID)).is_some());
        assert!(fault(trust("dev.example.test", VALID + 3.0e8)).is_some());
    }

    #[test]
    fn a_certificate_made_for_too_long_is_asked_about_unless_its_root_is_trusted() {
        let long = trust_of(LONG, "dev.example.test", VALID);
        assert_eq!(fault(long), Some(CertificateFault::Authority));
        // The question's check leaves the trust as it found it.
        assert_eq!(fault(long), Some(CertificateFault::Authority));
        // With its root trusted, what is left is the certificate itself: never offered.
        trust_its_root(long);
        assert_eq!(fault(long), None);
        // Expired as well, the trusted root is no more in doubt than before.
        let expired = trust_of(LONG, "dev.example.test", VALID + 3.0e8);
        trust_its_root(expired);
        assert_ne!(fault(expired), Some(CertificateFault::Authority));
    }

    fn trust_its_root(trust: NonNull<SecTrust>) {
        // SAFETY: a live certificate from the trust, in an array for the trust to copy.
        unsafe {
            let root: *const AnyObject = SecTrustGetCertificateAtIndex(trust.as_ptr(), 0).cast();
            let anchors = NSArray::from_slice(&[&*root]);
            assert_eq!(SecTrustSetAnchorCertificates(trust.as_ptr(), &anchors), 0);
        }
    }

    #[test]
    fn an_approval_is_for_one_certificate_in_one_profile() {
        let approval = CertificateApproval {
            origin: "https://a".into(),
            fingerprint: "sha256/x".into(),
            error: CertificateFault::Authority.code().into(),
        };
        load([("default".to_owned(), vec![approval.clone()])].into());
        assert_eq!(
            approved("default", "https://a", "sha256/x"),
            std::slice::from_ref(&approval.error)
        );
        for (profile, origin, fingerprint) in [
            ("work", "https://a", "sha256/x"),
            ("default", "https://b", "sha256/x"),
            ("default", "https://a", "sha256/changed"),
        ] {
            assert!(approved(profile, origin, fingerprint).is_empty());
        }
        forget("default");
        assert!(approved("default", "https://a", "sha256/x").is_empty());
    }
}
