//! Shared HTTP client construction.
//!
//! Every outbound HTTPS connection made here (SimpleFIN, Lunch Flow, hubs,
//! plugin downloads, `tl update`) gets its client from this module. The desktop
//! app's own updater isn't included: it only downloads public, signed files.
//!
//! Traffic recorded today could be decrypted later by a quantum computer. Bank
//! tokens and transactions stay sensitive for that long, so connections use
//! post-quantum key exchange wherever the other side supports it.
//!
//! Default backend: rustls with the aws-lc-rs provider, which offers the
//! post-quantum hybrid key exchange `X25519MLKEM768` first and falls back to
//! classical X25519 / P-256 / P-384 when the server doesn't support it.
//! Certificates are checked against the OS trust store via
//! `rustls-platform-verifier`, so self-signed hub certs a user has trusted in
//! their keychain, corporate roots, and mkcert/Tailscale certs keep working
//! exactly as they did under native-tls.
//!
//! Escape hatch: `TL_TLS_BACKEND=native` switches back to the platform TLS
//! library (Security.framework / SChannel / OpenSSL), which was the
//! only backend in earlier releases. It still verifies certificates; it just can't
//! negotiate post-quantum key exchange. There is deliberately no automatic
//! fallback on handshake failure: silently retrying with a weaker backend
//! would let an on-path attacker force the downgrade.

use std::sync::Arc;

use anyhow::{Context, Result};
use rustls_platform_verifier::BuilderVerifierExt;

/// Environment variable selecting the TLS backend (`rustls` or `native`).
pub const TLS_BACKEND_ENV: &str = "TL_TLS_BACKEND";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsBackend {
    /// rustls + aws-lc-rs + OS trust store (post-quantum hybrid capable).
    Rustls,
    /// Platform TLS library via native-tls (classical key exchange only).
    Native,
}

impl TlsBackend {
    /// Read the backend from `TL_TLS_BACKEND`. Unset or empty means rustls.
    pub fn from_env() -> Result<Self> {
        Self::parse(std::env::var(TLS_BACKEND_ENV).ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Result<Self> {
        let value = value.map(|v| v.trim().to_ascii_lowercase());
        match value.as_deref() {
            None | Some("") | Some("rustls") => Ok(Self::Rustls),
            Some("native") => Ok(Self::Native),
            Some(other) => anyhow::bail!(
                "Unknown {}={:?}: expected \"rustls\" (default) or \"native\"",
                TLS_BACKEND_ENV,
                other
            ),
        }
    }
}

/// Make aws-lc-rs the process-wide rustls provider.
///
/// Only matters for code that calls `rustls::ClientConfig::builder()` without
/// naming a provider (our own config names it explicitly). When both the
/// `ring` and `aws_lc_rs` rustls features end up enabled in one binary — the
/// desktop app pulls `ring` in through Tauri's updater — rustls refuses to
/// guess and panics on such calls unless a default is installed. Call this
/// once at startup; repeated calls are harmless.
pub fn install_default_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// rustls client config: aws-lc-rs provider (X25519MLKEM768 preferred),
/// TLS 1.2+ (rustls has never supported 1.0/1.1), OS trust store.
///
/// No ALPN is advertised, so connections stay on HTTP/1.1 — the same as the
/// native-tls backend, which was built without ALPN.
pub fn rustls_client_config() -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("Failed to configure TLS protocol versions")?
        .with_platform_verifier()
        .context("Failed to load the system certificate store")?
        .with_no_client_auth();
    Ok(config)
}

/// A blocking reqwest `ClientBuilder` using the configured TLS backend.
/// Callers add timeouts etc. and call `.build()`.
pub fn blocking_client_builder() -> Result<reqwest::blocking::ClientBuilder> {
    let builder = reqwest::blocking::Client::builder();
    Ok(match TlsBackend::from_env()? {
        TlsBackend::Rustls => builder.use_preconfigured_tls(rustls_client_config()?),
        TlsBackend::Native => builder.use_native_tls(),
    })
}

/// A blocking reqwest `Client` with default settings and the configured TLS
/// backend. Replacement for `reqwest::blocking::Client::new()`.
pub fn blocking_client() -> Result<reqwest::blocking::Client> {
    blocking_client_builder()?
        .build()
        .context("Failed to create HTTP client")
}

/// Describe a failed request by its root cause. reqwest's own top-level
/// message is just "error sending request for url (...)", which hides
/// whether the problem was DNS, a refused connection, or a certificate.
/// TLS/certificate failures get a hint, since self-hosted hubs with private
/// certificates are the most likely place to hit them.
pub fn explain_error(err: &reqwest::Error) -> String {
    let mut root: &dyn std::error::Error = err;
    while let Some(source) = root.source() {
        root = source;
    }
    let cause = root.to_string();
    if is_tls_error(&cause) {
        format!(
            "TLS error: {cause}. If this server uses a private or self-signed certificate, \
             trust it in your operating system's certificate store. To use the platform TLS \
             library instead, set {TLS_BACKEND_ENV}=native."
        )
    } else {
        cause
    }
}

fn is_tls_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    ["certificate", "unknownissuer", "handshake", "tls", "ssl"]
        .iter()
        .any(|needle| m.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn backend_defaults_to_rustls() {
        assert_eq!(TlsBackend::parse(None).unwrap(), TlsBackend::Rustls);
        assert_eq!(TlsBackend::parse(Some("")).unwrap(), TlsBackend::Rustls);
        assert_eq!(
            TlsBackend::parse(Some(" RUSTLS ")).unwrap(),
            TlsBackend::Rustls
        );
    }

    #[test]
    fn backend_native_escape_hatch() {
        assert_eq!(
            TlsBackend::parse(Some("native")).unwrap(),
            TlsBackend::Native
        );
        assert_eq!(
            TlsBackend::parse(Some("Native")).unwrap(),
            TlsBackend::Native
        );
    }

    #[test]
    fn backend_rejects_unknown_values() {
        let err = TlsBackend::parse(Some("openssl")).unwrap_err().to_string();
        assert!(err.contains("TL_TLS_BACKEND"), "{err}");
    }

    #[test]
    fn rustls_config_prefers_post_quantum_hybrid() {
        let config = rustls_client_config().unwrap();
        let groups: Vec<NamedGroup> = config
            .crypto_provider()
            .kx_groups
            .iter()
            .map(|g| g.name())
            .collect();
        assert_eq!(
            groups.first(),
            Some(&NamedGroup::X25519MLKEM768),
            "{groups:?}"
        );
        // Classical fallbacks must remain so old hubs/proxies keep working.
        assert!(groups.contains(&NamedGroup::X25519), "{groups:?}");
        assert!(groups.contains(&NamedGroup::secp256r1), "{groups:?}");
        assert!(groups.contains(&NamedGroup::secp384r1), "{groups:?}");
    }

    #[test]
    fn rustls_config_has_no_alpn() {
        // Keep HTTP/1.1 parity with the native-tls backend.
        assert!(rustls_client_config().unwrap().alpn_protocols.is_empty());
    }

    #[test]
    fn tls_errors_are_recognized() {
        assert!(is_tls_error("invalid peer certificate: UnknownIssuer"));
        assert!(is_tls_error("received fatal alert: HandshakeFailure"));
        assert!(!is_tls_error("Connection refused (os error 61)"));
        assert!(!is_tls_error(
            "dns error: failed to lookup address information"
        ));
    }

    #[test]
    fn both_backends_build() {
        reqwest::blocking::Client::builder()
            .use_preconfigured_tls(rustls_client_config().unwrap())
            .build()
            .unwrap();
        reqwest::blocking::Client::builder()
            .use_native_tls()
            .build()
            .unwrap();
    }
}
