use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, ServerConfig, TransportConfig};
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::DigitallySignedStruct;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        crate::config::set_owner_only_permissions(parent, true);
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tls");
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
    let write_res = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to write {}", tmp.display()));
    }
    crate::config::set_owner_only_permissions(&tmp, false);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to rename into {}", path.display()));
    }
    crate::config::set_owner_only_permissions(path, false);
    Ok(())
}

/// Self-signed TLS 1.3 identity with persistent SHA-256 fingerprint pinning.
#[derive(Clone)]
pub struct TlsIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

impl TlsIdentity {
    pub fn generate_ephemeral(device_name: &str) -> Result<Self> {
        let mut names = vec!["localhost".to_string(), "lanremote.local".to_string()];
        // rcgen only accepts valid ASCII DNS names (Ia5String) in SAN entries.
        let is_ascii_dns = !device_name.is_empty()
            && device_name.len() <= 63
            && device_name.is_ascii()
            && device_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        if is_ascii_dns && !names.iter().any(|n| n.eq_ignore_ascii_case(device_name)) {
            names.push(device_name.to_string());
        }
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(names).context("failed to generate self-signed cert")?;
        let cert_der = cert.der().to_vec();
        let key_der = key_pair.serialize_der();
        let fingerprint = cert_sha256_hex(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    pub fn load_or_create(dir: &Path, device_name: &str) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let cert_path = dir.join("cert.der");
        let key_path = dir.join("key.der");
        if cert_path.exists() && key_path.exists() {
            let cert_der = fs::read(&cert_path)?;
            let key_der = fs::read(&key_path)?;
            let id = Self {
                fingerprint: cert_sha256_hex(&cert_der),
                cert_der,
                key_der,
            };
            // Fail clearly if a persisted cert/key pair is truncated or mismatched.
            id.build_server_config()
                .context("persisted TLS identity is corrupt or mismatched")?;
            return Ok(id);
        }
        let id = Self::generate_ephemeral(device_name)?;
        write_atomic_0600(&cert_path, &id.cert_der)?;
        write_atomic_0600(&key_path, &id.key_der)?;
        Ok(id)
    }

    pub fn build_server_config(&self) -> Result<ServerConfig> {
        crate::init_crypto();
        let certs = vec![CertificateDer::from(self.cert_der.clone())];
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()));
        let mut tls_cfg = rustls::ServerConfig::builder_with_provider(ring_provider())
            .with_safe_default_protocol_versions()
            .context("failed to configure TLS versions")?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .context("invalid server TLS certificate")?;
        tls_cfg.alpn_protocols = vec![b"lanremote/1".to_vec()];

        let quic_crypto = QuicServerConfig::try_from(tls_cfg)
            .context("failed to create QUIC server TLS config")?;
        let mut server_cfg = ServerConfig::with_crypto(Arc::new(quic_crypto));
        server_cfg.transport_config(Arc::new(low_latency_transport()));
        Ok(server_cfg)
    }
}

pub fn cert_sha256_hex(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    hex::encode(digest)
}

pub fn short_fingerprint(fp: &str) -> String {
    let count = fp.chars().count();
    if count <= 16 {
        fp.to_string()
    } else {
        let prefix: String = fp.chars().take(8).collect();
        let suffix: String = fp.chars().skip(count - 8).collect();
        format!("{prefix}…{suffix}")
    }
}

pub fn normalize_expected_fingerprint(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "null")
}

/// Minimum accepted fingerprint prefix length (supports legacy 16-char mDNS TXT prefixes).
const MIN_FINGERPRINT_PREFIX_LEN: usize = 16;

pub fn build_client_config(expected_fingerprint: Option<String>) -> Result<ClientConfig> {
    build_client_config_with_verifier(expected_fingerprint).map(|(cfg, _)| cfg)
}

pub fn build_client_config_with_verifier(
    expected_fingerprint: Option<String>,
) -> Result<(ClientConfig, Arc<FingerprintVerifier>)> {
    crate::init_crypto();
    let provider = ring_provider();
    let verifier = Arc::new(FingerprintVerifier {
        expected_fingerprint: normalize_expected_fingerprint(expected_fingerprint),
        observed_fingerprint: Arc::new(parking_lot::Mutex::new(None)),
        algorithms: provider.signature_verification_algorithms,
    });
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("failed to configure TLS versions")?
        .dangerous()
        .with_custom_certificate_verifier(
            Arc::clone(&verifier) as Arc<dyn rustls::client::danger::ServerCertVerifier>
        )
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![b"lanremote/1".to_vec()];

    let quic_crypto = QuicClientConfig::try_from(tls_cfg)
        .context("failed to create QUIC client TLS config")?;
    let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(Arc::new(low_latency_transport()));
    Ok((client_cfg, verifier))
}

fn low_latency_transport() -> TransportConfig {
    let mut cfg = TransportConfig::default();
    cfg.max_idle_timeout(Some(Duration::from_secs(15).try_into().unwrap()));
    cfg.keep_alive_interval(Some(Duration::from_secs(2)));
    // LAN baseline instead of Quinn's default 333ms WAN initial RTT.
    cfg.initial_rtt(Duration::from_millis(4));
    // Avoid Linux UDP GSO sendmsg EIO (os error 5) burst drop on first keyframe.
    #[cfg(target_os = "linux")]
    cfg.enable_segmentation_offload(false);
    // Acknowledge every 4th packet (<=1ms tail delay) to avoid Wi-Fi reverse-ACK contention.
    let mut ack_cfg = quinn::AckFrequencyConfig::default();
    ack_cfg.ack_eliciting_threshold(4u32.into());
    ack_cfg.max_ack_delay(Some(Duration::from_millis(1)));
    cfg.ack_frequency_config(Some(ack_cfg));
    // CUBIC avoids Quinn's experimental BBR collapsing cwnd on low-RTT LAN and 200ms ProbeRTT stalls.
    let mut cubic = quinn::congestion::CubicConfig::default();
    cubic.initial_window(512 * 1024);
    cfg.congestion_controller_factory(Arc::new(cubic));
    let mut mtu = quinn::MtuDiscoveryConfig::default();
    mtu.upper_bound(1452);
    mtu.interval(Duration::from_secs(30));
    cfg.mtu_discovery_config(Some(mtu));
    // Enable unreliable QUIC datagrams for zero-HoL Ping/Pong and MouseMove fast path.
    cfg.datagram_receive_buffer_size(Some(64 * 1024));
    cfg.datagram_send_buffer_size(16 * 1024);
    cfg.max_concurrent_bidi_streams(64u32.into());
    cfg.max_concurrent_uni_streams(256u32.into());
    // Balance headroom for 30-80 Mbps @ 120fps bursts against bounded in-QUIC buffering.
    cfg.stream_receive_window((2 * 1024 * 1024u32).into());
    cfg.receive_window((16 * 1024 * 1024u32).into());
    cfg.send_window(16 * 1024 * 1024u64);
    cfg
}

#[derive(Debug)]
pub struct FingerprintVerifier {
    expected_fingerprint: Option<String>,
    observed_fingerprint: Arc<parking_lot::Mutex<Option<String>>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl FingerprintVerifier {
    pub fn observed_fingerprint(&self) -> Option<String> {
        self.observed_fingerprint.lock().clone()
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fp = cert_sha256_hex(end_entity.as_ref());
        *self.observed_fingerprint.lock() = Some(fp.clone());
        if let Some(expected) = &self.expected_fingerprint {
            let valid_hex = expected.bytes().all(|b| b.is_ascii_hexdigit());
            if !valid_hex || expected.len() < MIN_FINGERPRINT_PREFIX_LEN || expected.len() > 64 {
                return Err(rustls::Error::General(format!(
                    "invalid expected TLS fingerprint format/length: {expected}"
                )));
            }
            // Allow prefix match (>= 16 hex chars) for legacy mDNS TXT records.
            if !fp.eq_ignore_ascii_case(expected) && !fp.starts_with(expected) {
                return Err(rustls::Error::General(format!(
                    "TLS fingerprint mismatch: expected {expected}, got {fp}"
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_expected_fingerprint_drops_empty_and_null_literal() {
        assert_eq!(normalize_expected_fingerprint(None), None);
        assert_eq!(normalize_expected_fingerprint(Some("".into())), None);
        assert_eq!(normalize_expected_fingerprint(Some("   ".into())), None);
        assert_eq!(normalize_expected_fingerprint(Some("null".into())), None);
        assert_eq!(normalize_expected_fingerprint(Some("NULL".into())), None);
        assert_eq!(normalize_expected_fingerprint(Some(" Null ".into())), None);
        assert_eq!(
            normalize_expected_fingerprint(Some("  AbCdEf0123  ".into())),
            Some("abcdef0123".into())
        );
    }

    #[test]
    fn short_fingerprint_handles_multibyte_utf8() {
        let s = "中文指纹测试超过十六个字符的一段文本测试内容";
        let out = short_fingerprint(s);
        assert!(out.contains('…'));
    }

    #[test]
    fn verifier_rejects_short_and_non_hex_fingerprints() {
        let id = TlsIdentity::generate_ephemeral("test-node").unwrap();
        let cert = CertificateDer::from(id.cert_der.clone());
        let server_name = ServerName::try_from("localhost").unwrap();
        let algorithms = ring_provider().signature_verification_algorithms;

        for bad in [&id.fingerprint[..8], "not-valid-hex-123456"] {
            let v = FingerprintVerifier {
                expected_fingerprint: Some(bad.to_string()),
                observed_fingerprint: Arc::new(parking_lot::Mutex::new(None)),
                algorithms,
            };
            assert!(v
                .verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now())
                .is_err());
        }

        let exact_verifier = FingerprintVerifier {
            expected_fingerprint: Some(id.fingerprint.clone()),
            observed_fingerprint: Arc::new(parking_lot::Mutex::new(None)),
            algorithms,
        };
        assert!(exact_verifier
            .verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now())
            .is_ok());

        // load_or_create rejects corrupt persisted keypair files.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("cert.der"), &id.cert_der).unwrap();
        std::fs::write(tmp.path().join("key.der"), b"truncated-key").unwrap();
        assert!(TlsIdentity::load_or_create(tmp.path(), "test-node").is_err());
    }

    #[test]
    fn generate_ephemeral_allows_non_ascii_device_name() {
        let id = TlsIdentity::generate_ephemeral("白’s MacBook 中文").unwrap();
        assert_eq!(id.fingerprint.len(), 64);
    }
}
