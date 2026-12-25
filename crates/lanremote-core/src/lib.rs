pub mod auth;
pub mod client;
pub mod clipboard_sync;
pub mod config;
pub mod discovery;
pub mod file_transfer;
pub mod host;
pub mod tls;

pub use auth::{AuthManager, PendingApproval};
pub use client::{ClientEvent, ClientOptions, ClientTelemetry, LanRemoteClient, ReceivedFileOffer};
pub use config::{AppConfig, AppLanguage};
pub use discovery::{DiscoveredDevice, LanDiscovery};
pub use file_transfer::{TransferDirection, TransferProgress};
pub use host::{HostEvent, LanRemoteHost};
pub use tls::TlsIdentity;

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
