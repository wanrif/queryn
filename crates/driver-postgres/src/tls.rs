//! TLS connector builder supporting native system roots, webpki roots, optional custom CA
//! bundle (`ssl_root_cert`), and optional client mTLS certificate/key (`ssl_client_cert`,
//! `ssl_client_key`).

use std::sync::Arc;

use queryn_core::{ConnectionConfig, QuerynError, Result};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore};
use tokio_postgres_rustls::MakeRustlsConnect;

/// Build a `MakeRustlsConnect` configured for `cfg`, loading custom PEM CA and client
/// certificates when provided, or falling back to native/webpki roots.
pub fn make_rustls_connect(cfg: &ConnectionConfig) -> Result<MakeRustlsConnect> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let has_custom_ca = cfg
        .ssl_root_cert
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_client_cert = cfg
        .ssl_client_cert
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && cfg
            .ssl_client_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

    if !has_custom_ca && !has_client_cert {
        return match MakeRustlsConnect::with_native_certs() {
            Ok((connector, _)) => Ok(connector),
            Err(_) => Ok(MakeRustlsConnect::with_webpki_roots()),
        };
    }

    let mut roots = RootCertStore::empty();
    if let Some(ca_path) = cfg
        .ssl_root_cert
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(ca_path)
            .map_err(|e| {
                QuerynError::Connection(format!("failed to read SSL root CA '{ca_path}': {e}"))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| {
                QuerynError::Connection(format!("invalid PEM in SSL root CA '{ca_path}': {e}"))
            })?;
        let (added, _) = roots.add_parsable_certificates(certs);
        if added == 0 {
            return Err(QuerynError::Connection(format!(
                "no valid certificates found in '{ca_path}'"
            )));
        }
    } else {
        // Use standard Mozilla roots if only client mTLS certs were specified.
        return match MakeRustlsConnect::with_native_certs() {
            Ok((connector, _)) => Ok(connector),
            Err(_) => Ok(MakeRustlsConnect::with_webpki_roots()),
        };
    }

    let builder = ClientConfig::builder().with_root_certificates(Arc::new(roots));
    let client_config = if let (Some(cert_path), Some(key_path)) = (
        cfg.ssl_client_cert
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        cfg.ssl_client_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        let cert_chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
            .map_err(|e| {
                QuerynError::Connection(format!(
                    "failed to read SSL client cert '{cert_path}': {e}"
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| {
                QuerynError::Connection(format!(
                    "invalid PEM in SSL client cert '{cert_path}': {e}"
                ))
            })?;
        let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| {
            QuerynError::Connection(format!("failed to read SSL client key '{key_path}': {e}"))
        })?;
        builder
            .with_client_auth_cert(cert_chain, key)
            .map_err(|e| QuerynError::Connection(format!("invalid SSL client cert/key: {e}")))?
    } else {
        builder.with_no_client_auth()
    };

    Ok(MakeRustlsConnect::new(client_config))
}
