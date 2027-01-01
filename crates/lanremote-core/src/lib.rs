pub mod abr;
pub mod auth;
pub mod client;
pub mod clipboard_sync;
pub mod config;
pub mod discovery;
pub mod file_transfer;
pub mod host;
pub mod reconnect;
pub mod tls;
pub mod wol;

pub use abr::{floor_bitrate_kbps, AbrController, AbrDecision, AbrSample, AbrState};
pub use auth::{AuthManager, PendingApproval};
pub use client::{ClientEvent, ClientOptions, ClientTelemetry, LanRemoteClient, ReceivedFileOffer};
pub use config::{AppConfig, AppLanguage};
pub use discovery::{DiscoveredDevice, LanDiscovery};
pub use file_transfer::{TransferDirection, TransferProgress};
pub use host::{HostEvent, LanRemoteHost};
pub use reconnect::{
    is_fatal_connect_error, rate_limit_retry_after, DisconnectReason, FatalConnectError,
    RateLimitedConnectError, ReconnectTracker, APP_CLOSE_HOST_GOODBYE, DEFAULT_RECONNECT_WINDOW,
    RECONNECT_HANDSHAKE_TIMEOUT,
};
pub use tls::TlsIdentity;
pub use wol::{build_magic_packet, detect_primary_mac, normalize_mac, parse_mac, send_wol};

/// Install the default `rustls` crypto provider (`ring`). Safe to call repeatedly.
#[allow(deprecated)]
pub fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Enumerate non-loopback IPv4 addresses on this machine for UI display.
pub fn list_local_lan_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(list) = local_ip_address::list_afinet_netifas() {
        for (_name, ip) in list {
            if let std::net::IpAddr::V4(v4) = ip {
                if !v4.is_loopback() && !v4.is_link_local() {
                    ips.push(v4.to_string());
                }
            }
        }
    }
    ips.sort();
    ips.dedup();
    ips
}
