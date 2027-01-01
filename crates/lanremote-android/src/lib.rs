pub mod backend;
pub mod jni_api;

use std::net::SocketAddr;

/// Parse a user-entered endpoint string (`IP`, `IP:PORT`, or `[IPv6]:PORT`) with default port fallback.
pub fn parse_endpoint(input: &str, default_port: u16) -> Option<SocketAddr> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Some(addr);
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return Some(SocketAddr::new(ip, default_port));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use lanremote_protocol::{GamepadState, VideoCodec};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn parse_endpoint_supports_default_port_and_explicit_port() {
        assert_eq!(
            parse_endpoint("192.168.1.100:29480", 29480),
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 100)), 29480))
        );
        assert_eq!(
            parse_endpoint(" 192.168.1.100 ", 29480),
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 100)), 29480))
        );
        assert_eq!(
            parse_endpoint("10.0.2.2:12345", 29480),
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)), 12345))
        );
        assert_eq!(
            parse_endpoint("::1", 29480),
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 29480))
        );
        assert_eq!(
            parse_endpoint("[::1]:29481", 29480),
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 29481))
        );
        assert_eq!(parse_endpoint("", 29480), None);
        assert_eq!(parse_endpoint("not-an-ip:abc", 29480), None);
    }

    #[test]
    fn android_backend_tracks_display_clipboard_and_gamepad_state() {
        use lanremote_platform::traits::PlatformBackend;
        let backend = backend::AndroidPlatformBackend::new();
        backend.update_display_metrics(1080, 2400, 120, 420);
        let displays = backend.displays().list_displays().unwrap();
        assert_eq!(displays.len(), 1);
        assert_eq!(displays[0].width, 1080);
        assert_eq!(displays[0].height, 2400);
        assert_eq!(displays[0].refresh_hz, 120);

        let before = backend.clipboard().change_count();
        backend.notify_clipboard_changed();
        assert_eq!(backend.clipboard().change_count(), before + 1);

        let gp = GamepadState {
            index: 0,
            buttons: 0x05,
            left_trigger: 128,
            right_trigger: 255,
            left_stick_x: 1000,
            left_stick_y: -500,
            right_stick_x: 0,
            right_stick_y: 0,
        };
        backend.update_gamepad(gp);
        let mut gp2 = gp;
        gp2.index = 2;
        backend.update_gamepad(gp2);
        assert_eq!(backend.gamepad_reader().poll(0), Some(gp));
        assert_eq!(backend.gamepad_reader().poll(1), None);
        assert_eq!(backend.gamepad_reader().poll(2), Some(gp2));
        assert!(backend.clear_all_gamepads());
        for slot in 0..4 {
            assert_eq!(backend.gamepad_reader().poll(slot), None);
        }
        assert!(!backend.clear_all_gamepads());

        // Verify codec enum serialization round-trip used by JSON config/events.
        let cfg = lanremote_core::AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: lanremote_core::AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.listen_port, lanremote_protocol::DEFAULT_PORT);
        assert_eq!(parsed.video_codec, VideoCodec::H264AnnexB);
    }
}
