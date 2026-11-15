//! HTTPS to the authority's control plane with public-key pinning (TRUST-03).
//!
//! A server is accepted only when all of these hold:
//!
//! - the leaf certificate's SubjectPublicKeyInfo hashes (SHA-256) to a pin from the
//!   signed authority configuration;
//! - the certificate is valid now and names the endpoint we dialled (DNS SAN for a
//!   hostname, IP SAN for an address; no wildcards);
//! - the handshake signature verifies with that key (TLS 1.2 or 1.3).
//!
//! There is no certificate-authority path and no way to skip any check: the pin is
//! the trust anchor, delivered under the root's signature. Redirects are never
//! followed, and responses are size-limited.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Debug, Error)]
pub enum PinnedError {
    #[error("could not connect: {0}")]
    Connect(String),
    #[error("the server's key does not match the configuration's pins")]
    PinMismatch,
    #[error("the server's certificate does not name {0}")]
    NameMismatch(String),
    #[error("the server's certificate is expired or not yet valid")]
    CertTime,
    #[error("TLS failed: {0}")]
    Tls(String),
    #[error("timed out")]
    Timeout,
    #[error("the server answered {0}")]
    Status(u16),
    #[error("invalid HTTP response: {0}")]
    Http(&'static str),
}

/// What the verifier concluded, recorded so errors can name the real reason.
#[derive(Debug, Default)]
struct Verdict(std::sync::Mutex<Option<PinnedError>>);

#[derive(Debug)]
struct PinVerifier {
    pins: Vec<[u8; 32]>,
    provider: Arc<CryptoProvider>,
    verdict: Arc<Verdict>,
}

fn fail(v: &Verdict, e: PinnedError) -> TlsError {
    let msg = e.to_string();
    if let Ok(mut g) = v.0.lock() {
        *g = Some(e);
    }
    TlsError::General(msg)
}

fn names_match(
    cert: &x509_parser::certificate::X509Certificate<'_>,
    name: &ServerName<'_>,
) -> bool {
    use x509_parser::extensions::GeneralName;
    let Ok(Some(san)) = cert.subject_alternative_name() else {
        return false;
    };
    san.value.general_names.iter().any(|g| match (g, name) {
        (GeneralName::DNSName(d), ServerName::DnsName(n)) => d.eq_ignore_ascii_case(n.as_ref()),
        (GeneralName::IPAddress(bytes), ServerName::IpAddress(ip)) => {
            let ip: IpAddr = (*ip).into();
            match ip {
                IpAddr::V4(v4) => *bytes == v4.octets(),
                IpAddr::V6(v6) => *bytes == v6.octets(),
            }
        }
        _ => false,
    })
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let (_, cert) = x509_parser::parse_x509_certificate(end_entity.as_ref()).map_err(|_| {
            fail(
                &self.verdict,
                PinnedError::Tls("unreadable certificate".into()),
            )
        })?;
        let spki = Sha256::digest(cert.tbs_certificate.subject_pki.raw);
        if !self.pins.iter().any(|p| p[..] == spki[..]) {
            return Err(fail(&self.verdict, PinnedError::PinMismatch));
        }
        let now = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        let validity = cert.validity();
        if now < validity.not_before.timestamp() || now > validity.not_after.timestamp() {
            return Err(fail(&self.verdict, PinnedError::CertTime));
        }
        if !names_match(&cert, server_name) {
            return Err(fail(
                &self.verdict,
                PinnedError::NameMismatch(server_name.to_str().into_owned()),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A successful (2xx) response body.
pub struct Response {
    pub body: Vec<u8>,
}

/// `GET https://host:port/path` with the configuration's pins. Never follows redirects.
pub async fn get(
    host: &str,
    port: u16,
    path: &str,
    pins: &[[u8; 32]],
) -> Result<Response, PinnedError> {
    tokio::time::timeout(TOTAL_TIMEOUT, get_inner(host, port, path, pins))
        .await
        .map_err(|_| PinnedError::Timeout)?
}

async fn get_inner(
    host: &str,
    port: u16,
    path: &str,
    pins: &[[u8; 32]],
) -> Result<Response, PinnedError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verdict = Arc::new(Verdict::default());
    let verifier = Arc::new(PinVerifier {
        pins: pins.to_vec(),
        provider: provider.clone(),
        verdict: verdict.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| PinnedError::Tls(e.to_string()))?
        .dangerous() // the custom verifier is stricter than the default, not looser
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let name = match host.parse::<IpAddr>() {
        Ok(ip) => ServerName::IpAddress(ip.into()),
        Err(_) => ServerName::try_from(host.to_owned())
            .map_err(|_| PinnedError::Connect("invalid host".into()))?,
    };
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| PinnedError::Timeout)?
        .map_err(|e| PinnedError::Connect(e.to_string()))?;
    let mut tls = match TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
    {
        Ok(s) => s,
        Err(e) => {
            let recorded = verdict.0.lock().ok().and_then(|mut g| g.take());
            return Err(recorded.unwrap_or_else(|| PinnedError::Tls(e.to_string())));
        }
    };
    let host_header = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: ArcoreHub/{}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );
    tls.write_all(request.as_bytes())
        .await
        .map_err(|e| PinnedError::Tls(e.to_string()))?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match tls.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_RESPONSE {
                    return Err(PinnedError::Http("response too large"));
                }
            }
            // Servers that close without close_notify after the full response.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => break,
            Err(e) => return Err(PinnedError::Tls(e.to_string())),
        }
    }
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<Response, PinnedError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(PinnedError::Http("no header terminator"))?;
    let head =
        std::str::from_utf8(&raw[..split]).map_err(|_| PinnedError::Http("non-UTF-8 headers"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(PinnedError::Http("no status line"))?;
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or(PinnedError::Http("bad status line"))?;
    let chunked = lines.any(|l| {
        l.to_ascii_lowercase()
            .replace(' ', "")
            .starts_with("transfer-encoding:chunked")
    });
    let body = &raw[split + 4..];
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    if !(200..300).contains(&status) {
        return Err(PinnedError::Status(status));
    }
    Ok(Response { body })
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, PinnedError> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(PinnedError::Http("bad chunk"))?;
        let size_text =
            std::str::from_utf8(&body[..line_end]).map_err(|_| PinnedError::Http("bad chunk"))?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| PinnedError::Http("bad chunk size"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size + 2 {
            return Err(PinnedError::Http("truncated chunk"));
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_chunked_responses_and_refuses_redirects() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").expect("plain");
        assert_eq!(r.body.as_slice(), b"ok".as_slice());
        let r = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n1\r\n!\r\n0\r\n\r\n",
        )
        .expect("chunked");
        assert_eq!(r.body, b"ok!");
        assert!(matches!(
            parse_response(b"HTTP/1.1 302 Found\r\nLocation: https://evil.example\r\n\r\n"),
            Err(PinnedError::Status(302))
        ));
        assert!(parse_response(b"garbage").is_err());
    }
}
