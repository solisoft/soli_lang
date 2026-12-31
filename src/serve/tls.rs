//! HTTPS in `soli serve` itself, for a server with no proxy in front of it.
//!
//! `SOLI_TLS_CERT` and `SOLI_TLS_KEY` name the PEM files. The server's port
//! then speaks HTTPS, or, with `SOLI_TLS_PORT`, stays on plain HTTP beside one
//! HTTPS port or several. A renewed certificate is taken without a restart: a server that
//! kept the one it started with would serve an expired one months later.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use rustls::crypto::{ring, CryptoProvider};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// How often the files are looked at for a renewal.
const RENEWAL_CHECK: Duration = Duration::from_secs(10);

/// A client that opens a connection and never finishes the handshake.
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The HTTPS side of a server, ready to accept.
pub(super) struct Tls {
    pub acceptor: TlsAcceptor,
    /// The server's own port speaks HTTPS.
    pub on_own_port: bool,
    /// The HTTPS ports beside the server's own.
    pub ports_beside: Vec<u16>,
    certificate: Arc<Certificate>,
}

impl Tls {
    /// What the environment asks for; `None` when it asks for no HTTPS. A
    /// setting that cannot be followed is an error, never plain HTTP instead.
    pub(super) fn from_env(server_port: u16) -> Result<Option<Self>, String> {
        Self::from_settings(server_port, |name| crate::platform::env::var(name).ok())
    }

    fn from_settings(
        server_port: u16,
        setting: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let setting = |name: &str| {
            setting(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let ports = ports("SOLI_TLS_PORT", setting("SOLI_TLS_PORT").as_deref())?;
        let (cert, key) = match (setting("SOLI_TLS_CERT"), setting("SOLI_TLS_KEY")) {
            (Some(cert), Some(key)) => (cert, key),
            (None, None) if ports.is_empty() => return Ok(None),
            _ => {
                return Err(
                    "HTTPS needs both SOLI_TLS_CERT and SOLI_TLS_KEY, the PEM files of the \
                     certificate and of its private key"
                        .to_string(),
                )
            }
        };
        let certificate = Arc::new(Certificate::open(cert.into(), key.into())?);
        let mut config = rustls::ServerConfig::builder_with_provider(certificate.provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("HTTPS: {e}"))?
            .with_no_client_auth()
            .with_cert_resolver(certificate.clone());
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Some(Self {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            on_own_port: ports.is_empty() || ports.contains(&server_port),
            ports_beside: beside(server_port, ports),
            certificate,
        }))
    }

    /// Follow the files for as long as the runtime lives.
    pub(super) fn watch_for_renewal(&self) {
        let certificate = self.certificate.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(RENEWAL_CHECK);
            loop {
                every.tick().await;
                let certificate = certificate.clone();
                let looked = tokio::task::spawn_blocking(move || certificate.renew()).await;
                match looked {
                    Ok(Ok(false)) => {}
                    Ok(Ok(true)) => println!("[serve] the TLS certificate was renewed"),
                    Ok(Err(e)) => {
                        eprintln!("[serve] the TLS files changed, keeping the former pair: {e}")
                    }
                    Err(e) => eprintln!("[serve] TLS renewal check: {e}"),
                }
            }
        });
    }
}

/// The plain HTTP ports `SOLI_HTTP_PORTS` asks for beside the server's own.
pub(super) fn plain_ports_from_env(server_port: u16) -> Result<Vec<u16>, String> {
    let name = "SOLI_HTTP_PORTS";
    let text = crate::platform::env::var(name).ok();
    Ok(beside(server_port, ports(name, text.as_deref())?))
}

/// The ports of a setting, separated by commas, each of them once.
fn ports(name: &str, text: Option<&str>) -> Result<Vec<u16>, String> {
    let mut ports = Vec::new();
    let text = text.map(str::trim).filter(|text| !text.is_empty());
    for one in text.into_iter().flat_map(|text| text.split(',')) {
        match one.trim().parse::<u16>() {
            Ok(port) if port != 0 => {
                if !ports.contains(&port) {
                    ports.push(port);
                }
            }
            _ => {
                return Err(format!(
                    "Invalid {name} '{}': expected a port number, or several \
                     separated by commas",
                    text.unwrap_or_default()
                ))
            }
        }
    }
    Ok(ports)
}

fn beside(server_port: u16, mut ports: Vec<u16>) -> Vec<u16> {
    ports.retain(|port| *port != server_port);
    ports
}

/// The certificate being served, and the files it came from.
#[derive(Debug)]
struct Certificate {
    cert: PathBuf,
    key: PathBuf,
    provider: Arc<CryptoProvider>,
    served: RwLock<Served>,
}

#[derive(Debug)]
struct Served {
    pair: Arc<CertifiedKey>,
    /// What the files were when they were last read, valid or not.
    read: [Option<Stamp>; 2],
}

type Stamp = (SystemTime, u64);

impl Certificate {
    fn open(cert: PathBuf, key: PathBuf) -> Result<Self, String> {
        let provider = Arc::new(ring::default_provider());
        let read = [stamp(&cert), stamp(&key)];
        let pair = Arc::new(load(&cert, &key, &provider)?);
        Ok(Self {
            cert,
            key,
            provider,
            served: RwLock::new(Served { pair, read }),
        })
    }

    /// Serve the files' new pair if they changed. A renewal writes one file
    /// after the other: a pair that does not match is refused, and the second
    /// write is one more change.
    fn renew(&self) -> Result<bool, String> {
        let now = [stamp(&self.cert), stamp(&self.key)];
        if self.served.read().unwrap_or_else(|e| e.into_inner()).read == now {
            return Ok(false);
        }
        let loaded = load(&self.cert, &self.key, &self.provider);
        let mut served = self.served.write().unwrap_or_else(|e| e.into_inner());
        served.read = now;
        served.pair = Arc::new(loaded?);
        Ok(true)
    }
}

impl ResolvesServerCert for Certificate {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let served = self.served.read().unwrap_or_else(|e| e.into_inner());
        Some(served.pair.clone())
    }
}

/// `None` for a file that is not there; links are followed, as certbot's are.
fn stamp(path: &Path) -> Option<Stamp> {
    let file = std::fs::metadata(path).ok()?;
    Some((file.modified().ok()?, file.len()))
}

fn load(cert: &Path, key: &Path, provider: &CryptoProvider) -> Result<CertifiedKey, String> {
    let chain = CertificateDer::pem_file_iter(cert)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| format!("cannot read the certificate {}: {e}", cert.display()))?;
    if chain.is_empty() {
        return Err(format!("no certificate in {}", cert.display()));
    }
    let private = PrivateKeyDer::from_pem_file(key)
        .map_err(|e| format!("cannot read the private key {}: {e}", key.display()))?;
    CertifiedKey::from_der(chain, private, provider).map_err(|e| {
        format!(
            "the certificate {} and the private key {} are not a usable pair: {e}",
            cert.display(),
            key.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(settings: &[(&str, &str)]) -> String {
        Tls::from_settings(5011, |name| {
            let found = settings.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.to_string())
        })
        .err()
        .unwrap_or_default()
    }

    #[test]
    fn a_setting_names_one_port_or_several() {
        let given = |text| ports("SOLI_HTTP_PORTS", Some(text));
        assert_eq!(ports("SOLI_HTTP_PORTS", None), Ok(vec![]));
        assert_eq!(given(" "), Ok(vec![]));
        assert_eq!(given("8443"), Ok(vec![8443]));
        assert_eq!(given(" 8081, 8443,8081 "), Ok(vec![8081, 8443]));
        for text in ["0", "https", "70000", "8081,", "8081 8443"] {
            let refused = given(text).err().unwrap_or_default();
            assert!(refused.contains("SOLI_HTTP_PORTS"), "{text}: {refused}");
        }
        // The server's own port is not beside itself.
        assert_eq!(beside(5011, vec![5011, 8443]), [8443]);
    }

    #[test]
    fn a_setting_that_cannot_be_followed_is_an_error() {
        assert!(matches!(Tls::from_settings(5011, |_| None), Ok(None)));
        assert!(matches!(
            Tls::from_settings(5011, |_| Some(" ".to_string())),
            Ok(None)
        ));
        let both = "both SOLI_TLS_CERT and SOLI_TLS_KEY";
        assert!(refused(&[("SOLI_TLS_PORT", "8443")]).contains(both));
        assert!(refused(&[("SOLI_TLS_CERT", "a.pem")]).contains(both));
        assert!(refused(&[("SOLI_TLS_KEY", "a.key")]).contains(both));
        for port in ["0", "https", "70000"] {
            assert!(refused(&[("SOLI_TLS_PORT", port)]).contains("SOLI_TLS_PORT"));
        }
        let missing = refused(&[("SOLI_TLS_CERT", "no.pem"), ("SOLI_TLS_KEY", "no.key")]);
        assert!(missing.contains("no.pem"), "{missing}");
    }
}
