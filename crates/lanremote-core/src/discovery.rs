use anyhow::Result;
use lanremote_protocol::MDNS_SERVICE_TYPE;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::broadcast;

/// A remote host discovered via mDNS on the local network.
#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    pub id: String,
    pub fullname: String,
    pub name: String,
    pub os: String,
    pub addr: IpAddr,
    pub port: u16,
    pub fingerprint: String,
    pub auth_modes: String,
    pub resolution: String,
    pub mac_addr: Option<String>,
    pub last_seen: Instant,
}

impl DiscoveredDevice {
    pub fn endpoint(&self) -> String {
        std::net::SocketAddr::new(self.addr, self.port).to_string()
    }
}

/// Pure-Rust mDNS / DNS-SD advertisement and discovery service.
pub struct LanDiscovery {
    daemon: ServiceDaemon,
    self_id: String,
    devices: Arc<RwLock<HashMap<String, DiscoveredDevice>>>,
    events_tx: broadcast::Sender<Vec<DiscoveredDevice>>,
    registered_fullname: parking_lot::Mutex<Option<String>>,
}

impl LanDiscovery {
    pub fn new(self_id: String) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let devices = Arc::new(RwLock::new(HashMap::<String, DiscoveredDevice>::new()));
        let (events_tx, _) = broadcast::channel(32);

        let receiver = daemon.browse(MDNS_SERVICE_TYPE)?;
        let dev_map = Arc::clone(&devices);
        let tx = events_tx.clone();
        let own_id = self_id.clone();

        std::thread::Builder::new()
            .name("lanremote-mdns-browse".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let props = info.get_properties();
                            let id = props
                                .get_property_val_str("id")
                                .unwrap_or("")
                                .to_string();
                            if id.is_empty() || id == own_id {
                                continue;
                            }
                            let preferred_ip = info
                                .get_addresses()
                                .iter()
                                .find(|ip| ip.is_ipv4() && !ip.is_loopback() && !is_link_local(ip))
                                .copied()
                                .or_else(|| {
                                    info.get_addresses()
                                        .iter()
                                        .find(|ip| !ip.is_loopback() && !is_link_local(ip))
                                        .copied()
                                })
                                .or_else(|| info.get_addresses().iter().next().copied());
                            let Some(addr) = preferred_ip else {
                                continue;
                            };
                            let device = DiscoveredDevice {
                                id: id.clone(),
                                fullname: info.get_fullname().to_string(),
                                name: props
                                    .get_property_val_str("name")
                                    .unwrap_or("Unknown")
                                    .to_string(),
                                os: props
                                    .get_property_val_str("os")
                                    .unwrap_or("unknown")
                                    .to_string(),
                                addr,
                                port: info.get_port(),
                                fingerprint: props
                                    .get_property_val_str("fp")
                                    .unwrap_or("")
                                    .to_string(),
                                auth_modes: props
                                    .get_property_val_str("auth")
                                    .unwrap_or("pin")
                                    .to_string(),
                                resolution: props
                                    .get_property_val_str("res")
                                    .unwrap_or("")
                                    .to_string(),
                                mac_addr: props
                                    .get_property_val_str("mac")
                                    .and_then(crate::wol::normalize_mac),
                                last_seen: Instant::now(),
                            };
                            let snapshot = {
                                let mut map = dev_map.write();
                                if !map.contains_key(&id) && map.len() >= 256 {
                                    if let Some(oldest_k) = map
                                        .iter()
                                        .min_by_key(|(_, d)| d.last_seen)
                                        .map(|(k, _)| k.clone())
                                    {
                                        map.remove(&oldest_k);
                                    }
                                }
                                map.insert(id, device);
                                sorted_snapshot(&map)
                            };
                            let _ = tx.send(snapshot);
                        }
                        ServiceEvent::ServiceRemoved(_ty, fullname) => {
                            let snapshot = {
                                let mut map = dev_map.write();
                                map.retain(|_, d| d.fullname != fullname);
                                sorted_snapshot(&map)
                            };
                            let _ = tx.send(snapshot);
                        }
                        _ => {}
                    }
                }
            })?;

        Ok(Self {
            daemon,
            self_id,
            devices,
            events_tx,
            registered_fullname: parking_lot::Mutex::new(None),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn advertise(
        &self,
        device_name: &str,
        os: &str,
        port: u16,
        fingerprint: &str,
        has_pin: bool,
        has_password: bool,
        resolution: &str,
    ) -> Result<()> {
        self.unadvertise();
        let short_id: String = self
            .self_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(8)
            .collect();
        let short_id = if short_id.is_empty() {
            "node".to_string()
        } else {
            short_id
        };
        let instance_name = build_instance_name(device_name, &short_id);
        let host_label = format!("lanremote-{short_id}.local.");
        let fp_full = fingerprint.trim().to_ascii_lowercase();
        let auth = match (has_pin, has_password) {
            (true, true) => "pin,pwd",
            (true, false) => "pin",
            (false, true) => "pwd",
            (false, false) => "none",
        };
        let local_mac = crate::wol::detect_primary_mac().unwrap_or_default();
        let mut props = vec![
            ("id", self.self_id.as_str()),
            ("name", device_name),
            ("os", os),
            ("ver", "1"),
            ("fp", fp_full.as_str()),
            ("auth", auth),
            ("res", resolution),
        ];
        if !local_mac.is_empty() {
            props.push(("mac", local_mac.as_str()));
        }

        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_label,
            "",
            port,
            props.as_slice(),
        )?
        .enable_addr_auto();

        let fullname = info.get_fullname().to_string();
        self.daemon.register(info)?;
        *self.registered_fullname.lock() = Some(fullname);
        Ok(())
    }

    pub fn unadvertise(&self) {
        if let Some(fullname) = self.registered_fullname.lock().take() {
            let _ = self.daemon.unregister(&fullname);
        }
    }

    pub fn list_devices(&self) -> Vec<DiscoveredDevice> {
        let mut list: Vec<DiscoveredDevice> = self.devices.read().values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Vec<DiscoveredDevice>> {
        self.events_tx.subscribe()
    }
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        self.unadvertise();
        let _ = self.daemon.shutdown();
    }
}

fn is_link_local(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn sorted_snapshot(map: &HashMap<String, DiscoveredDevice>) -> Vec<DiscoveredDevice> {
    let mut list: Vec<DiscoveredDevice> = map.values().cloned().collect();
    list.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    list
}

/// Build a DNS-SD instance label guaranteed to be <= 63 UTF-8 bytes so `mdns-sd` never panics.
fn build_instance_name(device_name: &str, short_id: &str) -> String {
    let max_prefix_bytes = 63usize.saturating_sub(1 + short_id.len());
    let sanitized = device_name.replace('.', "-");
    let mut prefix = String::new();
    for ch in sanitized.chars() {
        let len = ch.len_utf8();
        if prefix.len() + len > max_prefix_bytes {
            break;
        }
        prefix.push(ch);
    }
    if prefix.is_empty() {
        prefix.push_str("node");
    }
    format!("{prefix}-{short_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_name_stays_within_dns_label_byte_limit() {
        let name = build_instance_name(&"测试设备中文名称".repeat(4), "12345678");
        assert!(name.len() <= 63, "len={}", name.len());
        assert!(name.ends_with("-12345678"));
    }
}
