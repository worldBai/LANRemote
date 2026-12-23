use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, ServerConfig, TransportConfig};
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::DigitallySignedStruct;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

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
        if !device_name.is_empty() {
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
            let fingerprint = cert_sha256_hex(&cert_der);
            return Ok(Self {
                cert_der,
                key_der,
                fingerprint,
            });
        }
        let id = Self::generate_ephemeral(device_name)?;
        fs::write(&cert_path, &id.cert_der)?;
        fs::write(&key_path, &id.key_der)?;
        Ok(id)
    }

    pub fn build_server_config(&self) -> Result<ServerConfig> {
        crate::init_crypto();
        let certs = vec![CertificateDer::from(self.cert_der.clone())];
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()));
        let mut tls_cfg = rustls::ServerConfig::builder()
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
    if fp.len() <= 16 {
        fp.to_string()
    } else {
        format!("{}…{}", &fp[..8], &fp[fp.len() - 8..])
    }
}

pub fn build_client_config(expected_fingerprint: Option<String>) -> Result<ClientConfig> {
    crate::init_crypto();
    let verifier = Arc::new(FingerprintVerifier {
        expected_fingerprint: expected_fingerprint.map(|s| s.to_lowercase()),
        observed_fingerprint: Arc::new(parking_lot::Mutex::new(None)),
    });
    let mut tls_cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![b"lanremote/1".to_vec()];

    let quic_crypto = QuicClientConfig::try_from(tls_cfg)
        .context("failed to create QUIC client TLS config")?;
    let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(Arc::new(low_latency_transport()));
    Ok(client_cfg)
}

fn low_latency_transport() -> TransportConfig {
    let mut cfg = TransportConfig::default();
    cfg.max_idle_timeout(Some(Duration::from_secs(15).try_into().unwrap()));
    cfg.keep_alive_interval(Some(Duration::from_secs(2)));
    // LAN baseline instead of Quinn's default 333ms WAN initial RTT.
    cfg.initial_rtt(Duration::from_millis(4));
    // Avoid Linux UDP GSO sendmsg EIO (os error 5) burst drop on first keyframe.
    cfg.enable_segmentation_offload(false);
    // Request immediate ACKs from peer to eliminate 25ms delayed-ACK tail latency.
    let mut ack_cfg = quinn::AckFrequencyConfig::default();
    ack_cfg.ack_eliciting_threshold(0u32.into());
    ack_cfg.max_ack_delay(Some(Duration::from_millis(1)));
    cfg.ack_frequency_config(Some(ack_cfg));
    // Start with a larger congestion window so first 1080p IDR doesn't stall in slow start.
    let mut cubic = quinn::congestion::CubicConfig::default();
    cubic.initial_window(512 * 1024);
    cfg.congestion_controller_factory(Arc::new(cubic));
    // Enable unreliable QUIC datagrams for zero-HoL Ping/Pong and MouseMove fast path.
    cfg.datagram_receive_buffer_size(Some(256 * 1024));
    cfg.datagram_send_buffer_size(64 * 1024);
    cfg.max_concurrent_bidi_streams(64u32.into());
    cfg.max_concurrent_uni_streams(256u32.into());
    // Cap per-stream receive window to 1 MiB to avoid stale video queuing under Wi-Fi jitter.
    cfg.stream_receive_window((1024 * 1024u32).into());
    cfg.receive_window((32 * 1024 * 1024u32).into());
    cfg.send_window(32 * 1024 * 1024u64);
    cfg
}

#[derive(Debug)]
struct FingerprintVerifier {
    expected_fingerprint: Option<String>,
    observed_fingerprint: Arc<parking_lot::Mutex<Option<String>>>,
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
            // Allow prefix match when mDNS TXT carries truncated fingerprint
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
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
