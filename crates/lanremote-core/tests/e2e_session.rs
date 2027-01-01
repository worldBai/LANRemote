use lanremote_core::auth::hash_password;
use lanremote_core::{
    AppConfig, AuthManager, ClientEvent, ClientOptions, HostEvent, LanDiscovery, LanRemoteClient,
    LanRemoteHost, TlsIdentity,
};
use lanremote_platform::{ClipboardContent, GpuPreference, MockPlatformBackend, PlatformBackend};
use lanremote_protocol::{
    gamepad_buttons, AuthCredentials, GamepadState, InputEvent, KeyEvent, Modifiers, MouseButton,
    ResolutionMode, VideoCodec,
};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[tokio::test]
async fn full_loopback_session_covers_all_five_requirements() {
    lanremote_core::init_crypto();
    let tmp = tempfile::tempdir().unwrap();
    let host_recv_dir = tmp.path().join("host_recv");
    let client_recv_dir = tmp.path().join("client_recv");

    let host_platform = Arc::new(MockPlatformBackend::new(640, 360));
    let client_platform = Arc::new(MockPlatformBackend::new(640, 360));

    let pwd_hash = hash_password("secret-123").unwrap();
    let host_cfg = AppConfig {
        device_id: "host-test-001".into(),
        device_name: "TestHost".into(),
        listen_port: 0, // ephemeral UDP port
        default_fps: 30,
        receive_dir: host_recv_dir.clone(),
        unattended_password_hash: Some(pwd_hash.clone()),
        ..Default::default()
    };

    let auth = Arc::new(AuthManager::new(true, Some(pwd_hash), true));
    auth.set_pin_for_test("123456");

    let identity = TlsIdentity::generate_ephemeral("TestHost").unwrap();
    let fp = identity.fingerprint.clone();

    let (host_ev_tx, mut host_ev_rx) = mpsc::unbounded_channel::<HostEvent>();
    let host = LanRemoteHost::start(
        host_cfg,
        identity,
        host_platform.clone(),
        auth,
        false, // mDNS tested separately below
        host_ev_tx,
    )
    .await
    .unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.local_port());

    // 0. Reject wrong password first
    let (bad_tx, _bad_rx) = mpsc::unbounded_channel();
    let bad_res = LanRemoteClient::connect(
        addr,
        Some(fp.clone()),
        "client-bad".into(),
        "BadClient".into(),
        AuthCredentials::Password {
            password: "wrong".into(),
            client_name: "BadClient".into(),
        },
        ClientOptions {
            receive_dir: client_recv_dir.clone(),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: true,
            enable_gamepad: true,
            target_fps: 60,
            target_bitrate_kbps: 12_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        client_platform.clone(),
        bad_tx,
        None,
    )
    .await;
    assert!(bad_res.is_err(), "expected wrong password to be rejected");

    // 0.5 Verify dual-GPU iGPU-first selector
    let gpus = host_platform.list_gpus(GpuPreference::PreferIntegrated);
    assert!(gpus.iter().any(|g| g.is_integrated && g.selected_for_codec));
    let gpus_d = host_platform.list_gpus(GpuPreference::PreferDiscrete);
    assert!(gpus_d.iter().any(|g| !g.is_integrated && g.selected_for_codec));

    // 1. Connect with valid password & pinned TLS fingerprint
    let (cli_tx, mut cli_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let client = LanRemoteClient::connect(
        addr,
        Some(fp),
        "client-test-001".into(),
        "TestClient".into(),
        AuthCredentials::Password {
            password: "secret-123".into(),
            client_name: "TestClient".into(),
        },
        ClientOptions {
            receive_dir: client_recv_dir.clone(),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: true,
            enable_gamepad: true,
            target_fps: 60,
            target_bitrate_kbps: 12_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        client_platform.clone(),
        cli_tx,
        None,
    )
    .await
    .unwrap();

    // Wait for initial low-latency video frames
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.latest_frame_seq() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("did not receive video frames in time");
    let frame = client.take_latest_frame().expect("expected decoded frame");
    assert_eq!((frame.width, frame.height), (640, 360));

    // Verify input injection arrives on host (absolute + relative FPS mouse)
    client.send_input(InputEvent::MouseMove {
        norm_x: 0.5,
        norm_y: 0.25,
    });
    client.send_input(InputEvent::MouseMoveRelative { dx: 10.5, dy: -4.0 });
    let gp = GamepadState {
        index: 0,
        buttons: gamepad_buttons::A | gamepad_buttons::RB,
        left_trigger: 20,
        right_trigger: 200,
        left_stick_x: 1000,
        left_stick_y: -2000,
        right_stick_x: 500,
        right_stick_y: 600,
    };
    client.send_gamepad_state(gp);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (got_rel, got_gp) = {
                let s = host_platform.shared.lock();
                (
                    s.injected_inputs
                        .iter()
                        .any(|(_, ev)| matches!(ev, InputEvent::MouseMoveRelative { .. })),
                    s.last_gamepad == Some(gp),
                )
            };
            let got_audio = client_platform.shared.lock().audio_samples_played > 0;
            if got_rel && got_gp && got_audio {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("host/client did not receive relative mouse, gamepad, or audio datagrams");

    // 2. Host native & custom resolution switching (with host display mode toggle)
    client.set_resolution(ResolutionMode::Custom {
        width: 960,
        height: 540,
        apply_host_mode: true,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ClientEvent::ResolutionApplied {
                width,
                height,
                host_mode_changed,
            }) = cli_rx.recv().await
            {
                assert_eq!((width, height), (960, 540));
                assert!(host_mode_changed);
                break;
            }
        }
    })
    .await
    .expect("did not receive ResolutionApplied");
    assert_eq!(host_platform.shared.lock().active_mode, (960, 540));

    client.set_resolution(ResolutionMode::Native);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ClientEvent::ResolutionApplied {
                width,
                height,
                host_mode_changed,
            }) = cli_rx.recv().await
            {
                assert_eq!((width, height), (640, 360));
                assert!(host_mode_changed);
                break;
            }
        }
    })
    .await
    .expect("did not receive ResolutionApplied for Native");
    assert_eq!(host_platform.shared.lock().active_mode, (640, 360));

    // Switch back to a custom mode so disconnect cleanup verifies restoring it.
    client.set_resolution(ResolutionMode::Custom {
        width: 960,
        height: 540,
        apply_host_mode: true,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ClientEvent::ResolutionApplied {
                width,
                height,
                host_mode_changed,
            }) = cli_rx.recv().await
            {
                assert_eq!((width, height), (960, 540));
                assert!(host_mode_changed);
                break;
            }
        }
    })
    .await
    .expect("did not receive ResolutionApplied before disconnect check");
    assert_eq!(host_platform.shared.lock().active_mode, (960, 540));

    // 4. Shared clipboard text + nested file/directory transfer with SHA-256 verification
    host_platform
        .clipboard()
        .write(&ClipboardContent::Text("Hello LAN 剪切板".into()))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Ok(Some(ClipboardContent::Text(s))) = client_platform.clipboard().read() {
                if s == "Hello LAN 剪切板" {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("clipboard text did not sync from host to client");

    // Prepare a nested directory + binary file on client and send to host
    let src_dir = tmp.path().join("bundle");
    let sub_dir = src_dir.join("sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let payload_bytes = b"LANRemote SHA-256 verified payload 0123456789".repeat(100);
    fs::write(sub_dir.join("demo.bin"), &payload_bytes).unwrap();
    client.send_files(vec![src_dir.clone()]);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(HostEvent::ClipboardNotice(msg)) = host_ev_rx.recv().await {
                if msg.contains("已接收") {
                    break;
                }
            }
        }
    })
    .await
    .expect("host did not finish receiving transferred directory");

    let host_clip = host_platform.clipboard().read().unwrap();
    let Some(ClipboardContent::Files(roots)) = host_clip else {
        panic!("expected host clipboard to contain received file URLs");
    };
    let received_file = roots[0].join("sub").join("demo.bin");
    assert_eq!(fs::read(received_file).unwrap(), payload_bytes);

    // Also test host -> client clipboard file offer auto-pull
    let host_file = tmp.path().join("from_host.txt");
    fs::write(&host_file, b"copied from host clipboard").unwrap();
    host_platform
        .clipboard()
        .write(&ClipboardContent::Files(vec![host_file]))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(Some(ClipboardContent::Files(roots))) = client_platform.clipboard().read() {
                if roots.iter().any(|p| p.ends_with("from_host.txt")) {
                    let data = fs::read(&roots[0]).unwrap();
                    assert_eq!(data, b"copied from host clipboard");
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("host clipboard file offer did not auto-sync to client");

    // 5. Privacy blackout enable & automatic restore on disconnect
    client.set_privacy_blackout(true, true);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !host.privacy_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("privacy blackout did not activate on host");
    assert!(host_platform.shared.lock().privacy_enable_calls >= 1);

    // Disconnect client and confirm privacy blackout + host display mode auto-restore!
    client.disconnect();
    drop(client);
    tokio::time::timeout(Duration::from_secs(4), async {
        while host.privacy_active() || !host_platform.shared.lock().mode_restored {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("privacy blackout or display mode did not auto-restore after disconnect");
    assert_eq!(host_platform.shared.lock().active_mode, (640, 360));
    assert!(
        host_platform.shared.lock().gamepad_released,
        "virtual gamepad must be released on disconnect"
    );

    host.stop();
}

#[test]
fn mdns_discovery_advertises_and_discovers_peer() {
    let host_disc = LanDiscovery::new("mdns-host-111".into()).unwrap();
    let client_disc = LanDiscovery::new("mdns-client-222".into()).unwrap();
    host_disc
        .advertise(
            "OfficeMac",
            "macos",
            29489,
            "abcdef0123456789",
            true,
            true,
            "1920x1080",
        )
        .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while std::time::Instant::now() < deadline {
        if client_disc
            .list_devices()
            .iter()
            .any(|d| d.id == "mdns-host-111" && d.port == 29489)
        {
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(found, "mDNS peer was not discovered within 5 seconds");
}

#[tokio::test]
async fn wrong_pin_returns_clear_auth_error_not_connection_lost() {
    lanremote_core::init_crypto();
    let tmp = tempfile::tempdir().unwrap();
    let host_platform = Arc::new(MockPlatformBackend::new(640, 360));
    let client_platform = Arc::new(MockPlatformBackend::new(640, 360));

    let host_cfg = AppConfig {
        device_id: "host-pin-test".into(),
        device_name: "PinTestHost".into(),
        listen_port: 0,
        receive_dir: tmp.path().join("host_recv"),
        ..Default::default()
    };

    let auth = Arc::new(AuthManager::new(true, None, false));
    auth.set_pin_for_test("123456");

    let identity = TlsIdentity::generate_ephemeral("PinTestHost").unwrap();
    let fp = identity.fingerprint.clone();

    let (host_ev_tx, _host_ev_rx) = mpsc::unbounded_channel::<HostEvent>();
    let host = LanRemoteHost::start(
        host_cfg,
        identity,
        host_platform,
        auth,
        false,
        host_ev_tx,
    )
    .await
    .unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.local_port());

    let (cli_tx, _cli_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let res = LanRemoteClient::connect(
        addr,
        Some(fp),
        "client-pin-test".into(),
        "PinTestClient".into(),
        AuthCredentials::Pin {
            code: "999999".into(),
            client_name: "PinTestClient".into(),
        },
        ClientOptions {
            receive_dir: tmp.path().join("client_recv"),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: true,
            enable_gamepad: true,
            target_fps: 60,
            target_bitrate_kbps: 12_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        client_platform,
        cli_tx,
        None,
    )
    .await;

    let err_msg = match res {
        Ok(_) => panic!("expected wrong PIN to be rejected"),
        Err(e) => e.to_string(),
    };
    assert!(
        !err_msg.contains("connection lost"),
        "expected structured auth error, got: {err_msg}"
    );
    assert!(
        err_msg.contains("配对码") || err_msg.contains("PIN"),
        "expected PIN mismatch message, got: {err_msg}"
    );

    host.stop();
}

#[tokio::test]
async fn disconnect_restores_host_state_completely() {
    lanremote_core::init_crypto();
    let tmp = tempfile::tempdir().unwrap();
    let host_platform = Arc::new(MockPlatformBackend::new(640, 360));
    let client_platform = Arc::new(MockPlatformBackend::new(640, 360));

    let pwd_hash = hash_password("restore-pass").unwrap();
    let host_cfg = AppConfig {
        device_id: "host-restore-test".into(),
        device_name: "RestoreHost".into(),
        listen_port: 0,
        auto_privacy_on_connect: true,
        receive_dir: tmp.path().join("host_recv"),
        unattended_password_hash: Some(pwd_hash.clone()),
        ..Default::default()
    };

    let auth = Arc::new(AuthManager::new(false, Some(pwd_hash), true));
    let identity = TlsIdentity::generate_ephemeral("RestoreHost").unwrap();
    let fp = identity.fingerprint.clone();

    let (host_ev_tx, mut host_ev_rx) = mpsc::unbounded_channel::<HostEvent>();
    let host = LanRemoteHost::start(
        host_cfg,
        identity,
        host_platform.clone(),
        auth,
        false,
        host_ev_tx,
    )
    .await
    .unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.local_port());

    let (cli_tx, mut cli_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let client = LanRemoteClient::connect(
        addr,
        Some(fp.clone()),
        "client-restore-test".into(),
        "RestoreClient".into(),
        AuthCredentials::Password {
            password: "restore-pass".into(),
            client_name: "RestoreClient".into(),
        },
        ClientOptions {
            receive_dir: tmp.path().join("client_recv"),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: true,
            enable_gamepad: true,
            target_fps: 60,
            target_bitrate_kbps: 12_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        client_platform.clone(),
        cli_tx,
        None,
    )
    .await
    .unwrap();

    // Mutate host state: display resolution, privacy blackout, held mouse button, held keys, gamepad.
    client.set_resolution(ResolutionMode::Custom {
        width: 960,
        height: 540,
        apply_host_mode: true,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ClientEvent::ResolutionApplied { width, height, .. }) = cli_rx.recv().await
            {
                assert_eq!((width, height), (960, 540));
                break;
            }
        }
    })
    .await
    .expect("resolution switch did not apply");

    client.set_privacy_blackout(true, true);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !host.privacy_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("privacy blackout did not enable");

    client.send_input(InputEvent::MouseButton {
        norm_x: 0.4,
        norm_y: 0.6,
        button: MouseButton::Left,
        pressed: true,
    });
    client.send_input(InputEvent::Key(KeyEvent {
        logical_key: "Shift".into(),
        vk_code: 16,
        pressed: true,
        modifiers: Modifiers {
            shift: true,
            ..Default::default()
        },
    }));
    client.send_input(InputEvent::Key(KeyEvent {
        logical_key: "W".into(),
        vk_code: 87,
        pressed: true,
        modifiers: Modifiers {
            shift: true,
            ..Default::default()
        },
    }));
    client.send_gamepad_state(GamepadState {
        index: 0,
        buttons: gamepad_buttons::A,
        left_trigger: 120,
        right_trigger: 255,
        left_stick_x: 5000,
        left_stick_y: -3000,
        right_stick_x: 0,
        right_stick_y: 0,
    });

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let ready = {
                let s = host_platform.shared.lock();
                let got_btn = s.injected_inputs.iter().any(|(_, ev)| {
                    matches!(
                        ev,
                        InputEvent::MouseButton {
                            button: MouseButton::Left,
                            pressed: true,
                            ..
                        }
                    )
                });
                let got_shift = s.injected_inputs.iter().any(|(_, ev)| {
                    matches!(ev, InputEvent::Key(k) if k.logical_key == "Shift" && k.pressed)
                });
                let got_w = s.injected_inputs.iter().any(|(_, ev)| {
                    matches!(ev, InputEvent::Key(k) if k.logical_key == "W" && k.pressed)
                });
                got_btn && got_shift && got_w && s.last_gamepad.is_some()
            };
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("host did not receive held inputs before disconnect");

    // Abrupt disconnect without releasing buttons/keys/privacy/resolution.
    client.disconnect();
    drop(client);

    // Wait for HostEvent::ClientDisconnected emitted reliably by disconnect/SessionCleanupGuard.
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match host_ev_rx.recv().await {
                Some(HostEvent::ClientDisconnected { .. }) => break,
                Some(_) => continue,
                None => panic!("host event channel closed before ClientDisconnected"),
            }
        }
    })
    .await
    .expect("host did not emit ClientDisconnected after abrupt disconnect");

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let all_restored = {
            let s = host_platform.shared.lock();
            !host.privacy_active()
                && s.privacy_disable_calls >= 1
                && s.mode_restored
                && s.active_mode == (640, 360)
                && s.gamepad_released
                && s.input_released
        };
        if all_restored {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "host state did not fully restore after disconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    {
        let s = host_platform.shared.lock();
        assert!(s.injected_inputs.iter().any(|(_, ev)| matches!(
            ev,
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: false,
                ..
            }
        )));
        assert!(s.injected_inputs.iter().any(|(_, ev)| matches!(
            ev,
            InputEvent::Key(k) if k.logical_key == "Shift" && !k.pressed
        )));
        assert!(s.injected_inputs.iter().any(|(_, ev)| matches!(
            ev,
            InputEvent::Key(k) if k.logical_key == "W" && !k.pressed
        )));
    }

    // Second connect -> host-initiated exit ("退出被控") while the host stays running.
    let prev_disable_calls = host_platform.shared.lock().privacy_disable_calls;
    let (cli_tx2, mut cli_rx2) = mpsc::unbounded_channel::<ClientEvent>();
    let client2 = LanRemoteClient::connect(
        addr,
        Some(fp),
        "client-restore-test-2".into(),
        "RestoreClient2".into(),
        AuthCredentials::Password {
            password: "restore-pass".into(),
            client_name: "RestoreClient2".into(),
        },
        ClientOptions {
            receive_dir: tmp.path().join("client_recv"),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: true,
            enable_gamepad: true,
            target_fps: 60,
            target_bitrate_kbps: 12_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        client_platform,
        cli_tx2,
        None,
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while !host.privacy_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("auto privacy did not enable on second connection");

    assert!(host.disconnect_client("被控端已退出控制"));

    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match host_ev_rx.recv().await {
                Some(HostEvent::ClientDisconnected { .. }) => break,
                Some(_) => continue,
                None => panic!("host event channel closed before second ClientDisconnected"),
            }
        }
    })
    .await
    .expect("host did not emit ClientDisconnected after host-initiated exit");

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match cli_rx2.recv().await {
                Some(ClientEvent::Disconnected(_)) => break,
                Some(_) => continue,
                None => break,
            }
        }
    })
    .await
    .expect("client did not observe disconnect after host-initiated exit");
    drop(client2);

    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let restored = {
            let s = host_platform.shared.lock();
            !host.privacy_active()
                && s.privacy_disable_calls > prev_disable_calls
                && s.mode_restored
                && s.active_mode == (640, 360)
        };
        if restored {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline2,
            "host state did not restore on second disconnect before host.stop()"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    host.stop();
}

#[tokio::test]
async fn unattended_session_auto_reconnects_after_transport_drop() {
    lanremote_core::init_crypto();
    let tmp = tempfile::tempdir().unwrap();
    let host_platform = Arc::new(MockPlatformBackend::new(640, 360));
    let client_platform = Arc::new(MockPlatformBackend::new(640, 360));

    let pwd_hash = hash_password("reconnect-pass").unwrap();
    let host_cfg = AppConfig {
        device_id: "host-reconn-test".into(),
        device_name: "ReconnHost".into(),
        listen_port: 0,
        receive_dir: tmp.path().join("host_recv"),
        unattended_password_hash: Some(pwd_hash.clone()),
        ..Default::default()
    };
    let auth = Arc::new(AuthManager::new(false, Some(pwd_hash), true));
    let identity = TlsIdentity::generate_ephemeral("ReconnHost").unwrap();
    let fp = identity.fingerprint.clone();

    let (host_ev_tx, _host_ev_rx) = mpsc::unbounded_channel::<HostEvent>();
    let host = LanRemoteHost::start(
        host_cfg,
        identity,
        host_platform.clone(),
        auth,
        false,
        host_ev_tx,
    )
    .await
    .unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.local_port());

    let opts = ClientOptions {
        receive_dir: tmp.path().join("client_recv"),
        clipboard_auto_sync_mb: 50,
        gpu_pref: GpuPreference::PreferIntegrated,
        enable_audio: false,
        enable_gamepad: false,
        target_fps: 60,
        target_bitrate_kbps: 10_000,
        auto_bitrate: true,
        show_remote_cursor: false,
        video_codec: VideoCodec::H264AnnexB,
    };

    let (cli_tx1, mut cli_rx1) = mpsc::unbounded_channel::<ClientEvent>();
    let client1 = LanRemoteClient::connect(
        addr,
        Some(fp.clone()),
        "client-reconn-1".into(),
        "ReconnClient".into(),
        AuthCredentials::Password {
            password: "reconnect-pass".into(),
            client_name: "ReconnClient".into(),
        },
        opts.clone(),
        client_platform.clone(),
        cli_tx1,
        None,
    )
    .await
    .unwrap();

    // Simulate an abrupt transport drop (no Goodbye frame).
    client1.simulate_transport_drop_for_test();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = cli_rx1.recv().await {
            if matches!(ev, ClientEvent::Disconnected(_)) {
                break;
            }
        }
    })
    .await
    .expect("client1 did not detect transport drop");

    assert_eq!(
        client1.disconnect_reason(),
        lanremote_core::DisconnectReason::TransportLost
    );
    assert!(client1.disconnect_reason().allows_auto_reconnect(true));

    // Backoff & reconnect onto the same running host, then replay resolution state.
    let mut tracker = lanremote_core::ReconnectTracker::default();
    let delay = tracker.next_delay().expect("first backoff delay");
    tokio::time::sleep(delay).await;

    let (cli_tx2, mut cli_rx2) = mpsc::unbounded_channel::<ClientEvent>();
    let client2 = LanRemoteClient::connect_for_reconnect(
        addr,
        Some(fp),
        "client-reconn-1".into(),
        "ReconnClient".into(),
        AuthCredentials::Password {
            password: "reconnect-pass".into(),
            client_name: "ReconnClient".into(),
        },
        opts,
        client_platform,
        cli_tx2,
        None,
    )
    .await
    .expect("silent auto-reconnect failed");

    client2.set_resolution(ResolutionMode::Custom {
        width: 800,
        height: 450,
        apply_host_mode: true,
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match cli_rx2.recv().await {
                Some(ClientEvent::ResolutionApplied {
                    width: 800,
                    height: 450,
                    ..
                }) => break,
                Some(_) => continue,
                None => panic!("reconnected event channel closed early"),
            }
        }
    })
    .await
    .expect("reconnected session did not apply replayed resolution");

    assert!(
        !client2.is_video_decoder_stopped(),
        "expected lanremote-video-dec OS thread to be active during live session"
    );
    client2.disconnect();
    assert_eq!(
        client2.disconnect_reason(),
        lanremote_core::DisconnectReason::LocalUserInitiated
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !client2.is_video_decoder_stopped() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("lanremote-video-dec OS thread leaked after client2.disconnect()");
    host.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_goodbye_and_auth_or_tls_mismatch_never_trigger_auto_reconnect() {
    lanremote_core::init_crypto();
    let tmp = tempfile::tempdir().unwrap();
    let host_platform = Arc::new(MockPlatformBackend::new(640, 360));
    let client_platform = Arc::new(MockPlatformBackend::new(640, 360));

    let pwd_hash = hash_password("initial-pass").unwrap();
    let host_cfg = AppConfig {
        device_id: "host-redline-test".into(),
        device_name: "RedlineHost".into(),
        listen_port: 0,
        receive_dir: tmp.path().join("host_recv"),
        unattended_password_hash: Some(pwd_hash.clone()),
        ..Default::default()
    };
    let auth = Arc::new(AuthManager::new(false, Some(pwd_hash), true));
    let identity = TlsIdentity::generate_ephemeral("RedlineHost").unwrap();
    let fp = identity.fingerprint.clone();

    let (host_ev_tx, _host_ev_rx) = mpsc::unbounded_channel::<HostEvent>();
    let host = LanRemoteHost::start(
        host_cfg,
        identity,
        host_platform,
        Arc::clone(&auth),
        false,
        host_ev_tx,
    )
    .await
    .unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.local_port());

    let opts = ClientOptions {
        receive_dir: tmp.path().join("client_recv"),
        clipboard_auto_sync_mb: 50,
        gpu_pref: GpuPreference::PreferIntegrated,
        enable_audio: false,
        enable_gamepad: false,
        target_fps: 60,
        target_bitrate_kbps: 10_000,
        auto_bitrate: true,
        show_remote_cursor: false,
        video_codec: VideoCodec::H264AnnexB,
    };

    let (cli_tx, mut cli_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let client = LanRemoteClient::connect(
        addr,
        Some(fp.clone()),
        "client-redline".into(),
        "RedlineClient".into(),
        AuthCredentials::Password {
            password: "initial-pass".into(),
            client_name: "RedlineClient".into(),
        },
        opts.clone(),
        client_platform.clone(),
        cli_tx,
        None,
    )
    .await
    .unwrap();

    // 1. Host emergency exit sends ControlMessage::Goodbye -> classified as RemoteGoodbye (0 retries).
    assert!(host.disconnect_client("被控端紧急退出"));
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = cli_rx.recv().await {
            if matches!(ev, ClientEvent::Disconnected(_)) {
                break;
            }
        }
    })
    .await
    .expect("client did not receive Goodbye disconnect");
    assert_eq!(
        client.disconnect_reason(),
        lanremote_core::DisconnectReason::RemoteGoodbye
    );
    assert!(!client.disconnect_reason().allows_auto_reconnect(true));

    // 2. Password revocation / mismatch during reconnect is classified as fatal (0 retries).
    auth.set_password(Some("rotated-pass")).unwrap();
    let (bad_pwd_tx, _) = mpsc::unbounded_channel();
    let bad_pwd_err = match LanRemoteClient::connect_for_reconnect(
        addr,
        Some(fp),
        "client-redline".into(),
        "RedlineClient".into(),
        AuthCredentials::Password {
            password: "initial-pass".into(),
            client_name: "RedlineClient".into(),
        },
        opts.clone(),
        client_platform.clone(),
        bad_pwd_tx,
        None,
    )
    .await
    {
        Ok(_) => panic!("expected rotated password to reject reconnect"),
        Err(e) => e,
    };
    assert!(
        lanremote_core::is_fatal_connect_error(&bad_pwd_err),
        "expected fatal auth error, got: {bad_pwd_err:#}"
    );

    // 3. TLS fingerprint mismatch during reconnect is classified as fatal (0 retries).
    let (bad_fp_tx, _) = mpsc::unbounded_channel();
    let bad_fp_err = match LanRemoteClient::connect_for_reconnect(
        addr,
        Some("deadbeefdeadbeefdeadbeefdeadbeef".into()),
        "client-redline".into(),
        "RedlineClient".into(),
        AuthCredentials::Password {
            password: "rotated-pass".into(),
            client_name: "RedlineClient".into(),
        },
        opts,
        client_platform,
        bad_fp_tx,
        None,
    )
    .await
    {
        Ok(_) => panic!("expected wrong TLS fingerprint to reject reconnect"),
        Err(e) => e,
    };
    assert!(
        lanremote_core::is_fatal_connect_error(&bad_fp_err),
        "expected fatal TLS crypto error, got: {bad_fp_err:#}"
    );

    // 4. Abrupt `host.stop()` (without waiting 60ms for control-stream `Goodbye` flush) still signals
    // `APP_CLOSE_HOST_GOODBYE` over QUIC ApplicationClose so client classifies it as `RemoteGoodbye`.
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let client_before_stop = LanRemoteClient::connect(
        addr,
        None,
        "client-stop-redline".into(),
        "StopClient".into(),
        AuthCredentials::Password {
            password: "rotated-pass".into(),
            client_name: "StopClient".into(),
        },
        ClientOptions {
            receive_dir: tmp.path().join("client_recv_stop"),
            clipboard_auto_sync_mb: 50,
            gpu_pref: GpuPreference::PreferIntegrated,
            enable_audio: false,
            enable_gamepad: false,
            target_fps: 60,
            target_bitrate_kbps: 10_000,
            auto_bitrate: true,
            show_remote_cursor: false,
            video_codec: VideoCodec::H264AnnexB,
        },
        Arc::new(MockPlatformBackend::new(640, 360)),
        stop_tx,
        None,
    )
    .await
    .unwrap();

    host.stop();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = stop_rx.recv().await {
            if matches!(ev, ClientEvent::Disconnected(_)) {
                break;
            }
        }
    })
    .await
    .expect("client did not observe disconnect on host.stop()");
    assert_eq!(
        client_before_stop.disconnect_reason(),
        lanremote_core::DisconnectReason::RemoteGoodbye,
        "host.stop() must classify as RemoteGoodbye via APP_CLOSE_HOST_GOODBYE"
    );
}
