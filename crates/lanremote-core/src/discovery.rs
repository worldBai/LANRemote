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
    pub last_seen: Instant,
}

impl DiscoveredDevice {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.addr, self.port)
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
        let devices = Arc::new(RwLock::new(HashMap::new()));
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
                                .find(|ip| ip.is_ipv4())
                                .copied()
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
                                last_seen: Instant::now(),
                            };
                            let snapshot = {
                                let mut map = dev_map.write();
                                map.insert(id, device);
                                map.values().cloned().collect::<Vec<_>>()
                            };
                            let _ = tx.send(snapshot);
                        }
                        ServiceEvent::ServiceRemoved(_ty, fullname) => {
                            let snapshot = {
                                let mut map = dev_map.write();
                                map.retain(|_, d| d.fullname != fullname);
                                map.values().cloned().collect::<Vec<_>>()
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
        let short_id = &self.self_id[..self.self_id.len().min(8)];
        let instance_name = format!(
            "{}-{}",
            device_name.replace('.', "-").chars().take(24).collect::<String>(),
            short_id
        );
        let host_label = format!("lanremote-{short_id}.local.");
        let fp_short: String = fingerprint.chars().take(16).collect();
        let auth = match (has_pin, has_password) {
            (true, true) => "pin,pwd",
            (true, false) => "pin",
            (false, true) => "pwd",
            (false, false) => "none",
        };
        let props = [
            ("id", self.self_id.as_str()),
            ("name", device_name),
            ("os", os),
            ("ver", "1"),
            ("fp", fp_short.as_str()),
            ("auth", auth),
            ("res", resolution),
        ];

        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_label,
            "",
            port,
            &props[..],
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
