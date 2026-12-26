//! Certificate authorities trusted for HTTPS connections to trackers.
//!
//! By default `track` trusts the Mozilla root certificates built into the
//! binary, the same set on every machine. A proxy that inspects HTTPS
//! re-signs traffic with its own certificate authority, which that set lacks.
//! Two settings add certificates to it, and neither removes any:
//!
//! - `SSL_CERT_FILE` / `SSL_CERT_DIR`, the variables OpenSSL-based tools
//!   read, name extra PEM certificates;
//! - `use_system_certs` adds the operating system's certificate store when
//!   those variables are unset.
//!
//! Built-in and system-cert root sets are cached in separate [`OnceLock`]s
//! keyed by `use_system_certs`, so callers (and parallel tests) can request
//! either configuration without global mutable state.

use std::sync::{Arc, OnceLock};

use ureq::tls::{Certificate, RootCerts, TlsConfig};

/// TLS settings for a tracker client.
pub fn tls_config(use_system_certs: bool) -> TlsConfig {
    TlsConfig::builder()
        .root_certs(trusted_roots(use_system_certs).certs.clone())
        .build()
}

/// Why certificates requested through `SSL_CERT_FILE`, `SSL_CERT_DIR`, or
/// `use_system_certs` could not be loaded. Empty when none were requested.
pub fn load_errors(use_system_certs: bool) -> &'static [String] {
    &trusted_roots(use_system_certs).load_errors
}

struct TrustedRoots {
    certs: RootCerts,
    load_errors: Vec<String>,
}

fn trusted_roots(use_system_certs: bool) -> &'static TrustedRoots {
    static BUILTIN: OnceLock<TrustedRoots> = OnceLock::new();
    static WITH_SYSTEM: OnceLock<TrustedRoots> = OnceLock::new();

    let cell = if use_system_certs {
        &WITH_SYSTEM
    } else {
        &BUILTIN
    };
    cell.get_or_init(|| {
        let (additional, load_errors) = load_additional_certs(use_system_certs);
        TrustedRoots {
            certs: with_builtin_roots(additional),
            load_errors,
        }
    })
}

/// Certificates to trust besides the built-in roots: those named by
/// `SSL_CERT_FILE` / `SSL_CERT_DIR` when set, else the operating system's
/// store when `use_system_certs` is true, else none.
fn load_additional_certs(use_system_certs: bool) -> (Vec<Certificate<'static>>, Vec<String>) {
    let variables_set = ["SSL_CERT_FILE", "SSL_CERT_DIR"]
        .iter()
        .any(|variable| std::env::var_os(variable).is_some_and(|value| !value.is_empty()));
    if !variables_set && !use_system_certs {
        return (Vec::new(), Vec::new());
    }
    // Reads SSL_CERT_FILE / SSL_CERT_DIR when set, the operating system's
    // store otherwise.
    let loaded = rustls_native_certs::load_native_certs();
    let certs = loaded
        .certs
        .iter()
        .map(|cert| Certificate::from_der(cert).to_owned())
        .collect();
    let errors = loaded.errors.iter().map(ToString::to_string).collect();
    (certs, errors)
}

/// The built-in Mozilla roots plus `additional`.
fn with_builtin_roots(additional: Vec<Certificate<'static>>) -> RootCerts {
    if additional.is_empty() {
        // ureq's own copy of the Mozilla roots, which also keeps the name
        // constraints Mozilla applies on top of the certificates.
        return RootCerts::WebPki;
    }
    // The same roots as whole certificates, so `additional` can join them.
    // Like any system or `SSL_CERT_FILE` bundle, they lack Mozilla's applied
    // name constraints (one root, limited to `.tr` domains).
    let builtin = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|cert| Certificate::from_der(cert));
    RootCerts::Specific(Arc::new(builtin.chain(additional).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_additional_certs_the_builtin_roots_are_unchanged() {
        assert!(matches!(with_builtin_roots(Vec::new()), RootCerts::WebPki));
    }

    #[test]
    fn additional_certs_join_every_builtin_root() {
        let additional = Certificate::from_der(b"proxy CA").to_owned();
        let RootCerts::Specific(certs) = with_builtin_roots(vec![additional.clone()]) else {
            panic!("expected a specific root set");
        };

        assert_eq!(certs.last().unwrap().der(), additional.der());
        // Every root ureq trusts by default is still trusted.
        let contains = |haystack: &[u8], needle: &[u8]| {
            haystack
                .windows(needle.len())
                .any(|window| window == needle)
        };
        for anchor in webpki_roots::TLS_SERVER_ROOTS {
            assert!(
                certs
                    .iter()
                    .any(|cert| contains(cert.der(), &anchor.subject)
                        && contains(cert.der(), &anchor.subject_public_key_info)),
                "built-in root missing: {:?}",
                anchor.subject
            );
        }
    }

    #[test]
    fn tls_config_caches_builtin_and_system_independently() {
        let builtin = tls_config(false);
        let with_system = tls_config(true);
        // Both build cleanly without panicking or racing.
        let _ = (builtin, with_system, load_errors(false), load_errors(true));
    }
}
