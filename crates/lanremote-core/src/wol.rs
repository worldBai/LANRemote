use anyhow::{anyhow, Context, Result};
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::Duration;

pub const MAGIC_PACKET_LEN: usize = 102;
const WOL_BURST_COUNT: usize = 3;
const WOL_BURST_INTERVAL: Duration = Duration::from_millis(30);

/// Parse a 6-byte IEEE 802 MAC address from colon, hyphen, or Cisco dot notation.
pub fn parse_mac(input: &str) -> Result<[u8; 6]> {
    let hex_only: String = input
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.'))
        .collect();
    if hex_only.len() != 12 || !hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow!("invalid MAC address format: {input}"));
    }
    let mut mac = [0u8; 6];
    for i in 0..6 {
        mac[i] = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16)
            .map_err(|_| anyhow!("invalid hex byte in MAC address"))?;
    }
    if mac == [0u8; 6] || mac == [0xFFu8; 6] {
        return Err(anyhow!("MAC address cannot be all-zero or broadcast"));
    }
    // Reject multicast bit (bit 0 of first octet) so corrupted strings don't masquerade as unicast NICs.
    if (mac[0] & 0x01) != 0 {
        return Err(anyhow!("MAC address must be a unicast hardware address"));
    }
    Ok(mac)
}

/// Canonicalize a MAC string into lowercase `"aa:bb:cc:dd:ee:ff"` if valid.
pub fn normalize_mac(input: &str) -> Option<String> {
    let mac = parse_mac(input).ok()?;
    Some(format_mac(&mac))
}

pub fn format_mac(mac: &[u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Build a standard 102-byte Wake-on-LAN Magic Packet (`6 * 0xFF` + `16 * MAC`).
pub fn build_magic_packet(mac: &[u8; 6]) -> [u8; MAGIC_PACKET_LEN] {
    let mut pkt = [0xFFu8; MAGIC_PACKET_LEN];
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(mac);
    }
    pkt
}

/// Derive deduplicated UDP broadcast targets (global 255.255.255.255:9/7 + peer /24 directed broadcast).
pub fn collect_broadcast_targets(
    peer_endpoint: Option<&str>,
    custom_broadcast: Option<&str>,
) -> Vec<SocketAddrV4> {
    let mut targets = BTreeSet::new();
    targets.insert((Ipv4Addr::BROADCAST, 9));
    targets.insert((Ipv4Addr::BROADCAST, 7));

    if let Some(ep) = peer_endpoint {
        let host_part = ep
            .trim()
            .parse::<SocketAddr>()
            .ok()
            .and_then(|sa| match sa.ip() {
                std::net::IpAddr::V4(v4) => Some(v4),
                _ => None,
            })
            .or_else(|| ep.trim().split(':').next()?.parse::<Ipv4Addr>().ok());
        if let Some(v4) = host_part {
            if !v4.is_loopback() && !v4.is_unspecified() {
                let oct = v4.octets();
                let directed = Ipv4Addr::new(oct[0], oct[1], oct[2], 255);
                targets.insert((directed, 9));
                targets.insert((directed, 7));
            }
        }
    }

    if let Some(cb) = custom_broadcast {
        if let Ok(v4) = cb.trim().parse::<Ipv4Addr>() {
            targets.insert((v4, 9));
        }
    }

    targets
        .into_iter()
        .map(|(ip, port)| SocketAddrV4::new(ip, port))
        .collect()
}

/// Broadcast a triple-burst Wake-on-LAN Magic Packet across global and subnet broadcast addresses.
/// Note: Blocks for ~60 ms across the 3 bursts; call from a background/IO thread rather than UI main thread.
pub fn send_wol(
    mac_str: &str,
    peer_endpoint: Option<&str>,
    custom_broadcast: Option<&str>,
) -> Result<usize> {
    let mac = parse_mac(mac_str)?;
    let packet = build_magic_packet(&mac);
    let targets = collect_broadcast_targets(peer_endpoint, custom_broadcast);

    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .context("failed to bind UDP socket for Wake-on-LAN")?;
    sock.set_broadcast(true)
        .context("failed to enable SO_BROADCAST on Wake-on-LAN socket")?;

    let mut sent_packets = 0usize;
    for burst in 0..WOL_BURST_COUNT {
        for target in &targets {
            if sock.send_to(&packet, SocketAddr::V4(*target)).is_ok() {
                sent_packets += 1;
            }
        }
        if burst + 1 < WOL_BURST_COUNT {
            thread::sleep(WOL_BURST_INTERVAL);
        }
    }
    if sent_packets == 0 {
        return Err(anyhow!(
            "failed to transmit Wake-on-LAN packet to any broadcast target"
        ));
    }
    Ok(sent_packets)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", test))]
fn is_virtual_interface_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "lo"
        || n.starts_with("lo")
        || n.starts_with("docker")
        || n.starts_with("veth")
        || n.starts_with("br-")
        || n.starts_with("virbr")
        || n.starts_with("tun")
        || n.starts_with("tap")
        || n.starts_with("utun")
        || n.starts_with("wg")
        || n.starts_with("tailscale")
        || n.starts_with("zt")
        || n.starts_with("awdl")
        || n.starts_with("llw")
        || n.starts_with("bridge")
        || n.starts_with("gif")
        || n.starts_with("stf")
        || n.starts_with("anpi")
        || n.starts_with("ap")
        || n.starts_with("nan")
}

/// Best-effort detection of this host's primary physical unicast MAC address for mDNS advertisement.
pub fn detect_primary_mac() -> Option<String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        return detect_primary_mac_linux();
    }
    #[cfg(target_os = "macos")]
    {
        return detect_primary_mac_macos();
    }
    #[cfg(target_os = "windows")]
    {
        return detect_primary_mac_windows();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn detect_primary_mac_linux() -> Option<String> {
    let mut entries: Vec<_> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());

    let mut best: Option<(i32, String)> = None;
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_virtual_interface_name(&name) {
            continue;
        }
        let path = entry.path();
        let Some(mac) = std::fs::read_to_string(path.join("address"))
            .ok()
            .and_then(|s| parse_mac(&s).ok())
        else {
            continue;
        };
        let is_up = std::fs::read_to_string(path.join("operstate"))
            .map(|s| s.trim().eq_ignore_ascii_case("up"))
            .unwrap_or(false);
        let has_hw_device = path.join("device").exists();
        let is_universal = (mac[0] & 0x02) == 0;
        let score = (i32::from(is_up) * 100)
            + (i32::from(has_hw_device) * 40)
            + (i32::from(is_universal) * 10);
        if best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, format_mac(&mac)));
        }
    }
    best.map(|(_, m)| m)
}

#[cfg(target_os = "macos")]
fn detect_primary_mac_macos() -> Option<String> {
    use std::collections::BTreeMap;
    use std::ffi::CStr;

    const AF_INET: i32 = 2;
    const AF_LINK: i32 = 18;
    const IFT_ETHER: u8 = 0x06;
    const IFF_UP: u32 = 0x1;
    const IFF_LOOPBACK: u32 = 0x8;
    const IFF_POINTOPOINT: u32 = 0x10;

    #[repr(C)]
    struct SockAddrHdr {
        sa_len: u8,
        sa_family: u8,
    }

    // Read only the fixed 8-byte header of `sockaddr_dl` (`/usr/include/net/if_dl.h`), then validate
    // `sdl_len` before reading `sdl_data` via raw byte pointer so packed 20-byte records never read OOB.
    #[repr(C)]
    struct SockAddrDlHdr {
        sdl_len: u8,
        sdl_family: u8,
        sdl_index: u16,
        sdl_type: u8,
        sdl_nlen: u8,
        sdl_alen: u8,
        sdl_slen: u8,
    }

    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *const i8,
        ifa_flags: u32,
        ifa_addr: *const SockAddrHdr,
        ifa_netmask: *const SockAddrHdr,
        ifa_dstaddr: *const SockAddrHdr,
        ifa_data: *mut core::ffi::c_void,
    }

    extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> i32;
        fn freeifaddrs(ifa: *mut IfAddrs);
    }

    unsafe {
        let mut head: *mut IfAddrs = std::ptr::null_mut();
        if getifaddrs(&mut head) != 0 || head.is_null() {
            return None;
        }
        let mut active_v4 = BTreeSet::new();
        let mut mac_by_name = BTreeMap::new();
        let hdr_len = std::mem::size_of::<SockAddrDlHdr>();
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                let flags = ifa.ifa_flags;
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                if (flags & IFF_UP) != 0
                    && (flags & (IFF_LOOPBACK | IFF_POINTOPOINT)) == 0
                    && !is_virtual_interface_name(&name)
                {
                    let sa = &*ifa.ifa_addr;
                    let fam = sa.sa_family as i32;
                    if fam == AF_INET {
                        active_v4.insert(name);
                    } else if fam == AF_LINK && (sa.sa_len as usize) >= hdr_len {
                        let sdl = std::ptr::read_unaligned(ifa.ifa_addr as *const SockAddrDlHdr);
                        let nlen = sdl.sdl_nlen as usize;
                        let alen = sdl.sdl_alen as usize;
                        let total_needed = hdr_len.saturating_add(nlen).saturating_add(6);
                        if sdl.sdl_type == IFT_ETHER
                            && alen == 6
                            && (sdl.sdl_len as usize) >= total_needed
                        {
                            let mut mac = [0u8; 6];
                            let mac_ptr = (ifa.ifa_addr as *const u8).add(hdr_len + nlen);
                            std::ptr::copy_nonoverlapping(mac_ptr, mac.as_mut_ptr(), 6);
                            if let Some(norm) = normalize_mac(&format_mac(&mac)) {
                                mac_by_name.insert(name, norm);
                            }
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        freeifaddrs(head);

        if let Some(en0) = active_v4
            .contains("en0")
            .then(|| mac_by_name.get("en0"))
            .flatten()
        {
            return Some(en0.clone());
        }
        for name in active_v4.iter().filter(|n| n.starts_with("en")) {
            if let Some(m) = mac_by_name.get(name) {
                return Some(m.clone());
            }
        }
        for name in &active_v4 {
            if let Some(m) = mac_by_name.get(name) {
                return Some(m.clone());
            }
        }
        None
    }
}

#[cfg(target_os = "windows")]
fn detect_primary_mac_windows() -> Option<String> {
    use std::ffi::c_void;

    const AF_INET: u32 = 2;
    const GAA_FLAGS: u32 = 0x0002 | 0x0004 | 0x0008; // skip anycast, multicast, dns
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;
    const IF_OPER_STATUS_UP: i32 = 1;

    #[repr(C)]
    struct IpAdapterAddresses {
        length: u32,
        if_index: u32,
        next: *mut IpAdapterAddresses,
        adapter_name: *const i8,
        first_unicast_address: *const c_void,
        first_anycast_address: *const c_void,
        first_multicast_address: *const c_void,
        first_dns_server_address: *const c_void,
        dns_suffix: *const u16,
        description: *const u16,
        friendly_name: *const u16,
        physical_address: [u8; 8],
        physical_address_length: u32,
        flags: u32,
        mtu: u32,
        if_type: u32,
        oper_status: i32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetAdaptersAddresses(
            family: u32,
            flags: u32,
            reserved: *mut c_void,
            adapter_addresses: *mut IpAdapterAddresses,
            size_pointer: *mut u32,
        ) -> u32;
    }

    unsafe fn wide_ptr_to_lower(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while len < 256 && *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len)).to_ascii_lowercase()
    }

    fn is_virtual_win_adapter(desc: &str, friendly: &str) -> bool {
        const KEYWORDS: [&str; 9] = [
            "virtual",
            "hyper-v",
            "vethernet",
            "wsl",
            "vmware",
            "vbox",
            "tap-",
            "wireguard",
            "tailscale",
        ];
        KEYWORDS
            .iter()
            .any(|k| desc.contains(k) || friendly.contains(k))
    }

    unsafe {
        let mut size: u32 = 16 * 1024;
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let mut rc = GetAdaptersAddresses(
            AF_INET,
            GAA_FLAGS,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        );
        if rc == ERROR_BUFFER_OVERFLOW {
            buf.resize((size as usize).div_ceil(8), 0);
            rc = GetAdaptersAddresses(
                AF_INET,
                GAA_FLAGS,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            );
        }
        if rc != 0 {
            return None;
        }
        let mut best: Option<(i32, String)> = None;
        let mut cur: *const IpAdapterAddresses = buf.as_ptr().cast();
        while !cur.is_null() {
            let a = &*cur;
            if a.oper_status == IF_OPER_STATUS_UP
                && (a.if_type == IF_TYPE_ETHERNET_CSMACD || a.if_type == IF_TYPE_IEEE80211)
                && a.physical_address_length == 6
                && !a.first_unicast_address.is_null()
            {
                let mut mac = [0u8; 6];
                mac.copy_from_slice(&a.physical_address[..6]);
                if let Some(norm) = normalize_mac(&format_mac(&mac)) {
                    let desc = wide_ptr_to_lower(a.description);
                    let friendly = wide_ptr_to_lower(a.friendly_name);
                    let non_virtual = !is_virtual_win_adapter(&desc, &friendly);
                    let universal_mac = (mac[0] & 0x02) == 0;
                    let wired_bonus = a.if_type == IF_TYPE_ETHERNET_CSMACD;
                    let score = (i32::from(non_virtual) * 100)
                        + (i32::from(universal_mac) * 20)
                        + (i32::from(wired_bonus) * 5);
                    if best.as_ref().is_none_or(|(b, _)| score > *b) {
                        best = Some((score, norm));
                    }
                }
            }
            cur = a.next;
        }
        best.map(|(_, m)| m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_normalize_mac_accepts_common_formats_and_rejects_invalid() {
        assert_eq!(
            normalize_mac("AA-BB-CC-11-22-33").as_deref(),
            Some("aa:bb:cc:11:22:33")
        );
        assert_eq!(
            normalize_mac("0011.2233.4455").as_deref(),
            Some("00:11:22:33:44:55")
        );
        assert!(parse_mac("00:00:00:00:00:00").is_err());
        assert!(parse_mac("ff:ff:ff:ff:ff:ff").is_err());
        assert!(parse_mac("01:00:5e:00:00:fb").is_err());
        assert!(parse_mac("aa:bb:cc:dd:ee").is_err());
    }

    #[test]
    fn magic_packet_has_exact_102_byte_wire_layout() {
        let mac = parse_mac("02:42:ac:11:00:02").unwrap();
        let pkt = build_magic_packet(&mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[0..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..12 + i * 6], &mac);
        }
    }

    #[test]
    fn broadcast_targets_include_global_and_directed_subnet() {
        let targets = collect_broadcast_targets(Some("192.168.31.9:29480"), None);
        assert!(targets.contains(&SocketAddrV4::new(Ipv4Addr::BROADCAST, 9)));
        assert!(targets.contains(&SocketAddrV4::new(Ipv4Addr::new(192, 168, 31, 255), 9)));
    }

    #[test]
    fn detect_primary_mac_executes_safely_without_oob() {
        // Exercises real OS `getifaddrs` / sysfs / `GetAdaptersAddresses` safely on the test host.
        if let Some(mac) = detect_primary_mac() {
            assert!(parse_mac(&mac).is_ok(), "returned invalid MAC: {mac}");
        }
    }
}
