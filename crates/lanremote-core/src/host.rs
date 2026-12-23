use crate::auth::{AuthManager, PendingApproval};
use crate::clipboard_sync::ClipboardSyncState;
use crate::config::AppConfig;
use crate::discovery::LanDiscovery;
use crate::file_transfer::{receive_files_from_stream, send_files_over_quic, TransferProgress};
use crate::tls::TlsIdentity;
use anyhow::{Context, Result};
use lanremote_platform::{
    AudioCapture, CapturePipeline, ClipboardContent, EncodedPacket, PlatformBackend, PrivacyStatus,
};
use lanremote_protocol::{
    pack_audio_datagram, read_frame, sanitize_resolution, write_frame, write_video_frame,
    AuthFailureReason, ClipboardMessage, ControlMessage, GamepadState, HostInfo, InputEvent,
    KeyEvent, Modifiers, MouseButton, ResolutionMode, StreamKind, VideoFrameHeader,
    GAMEPAD_DGRAM_LEN, GAMEPAD_DGRAM_TAG, MOUSE_MOVE_SEQ_DGRAM_TAG, MOUSE_REL_DGRAM_TAG,
    PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rand::RngCore;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

/// Events pushed from the host server to the local UI.
#[derive(Debug)]
pub enum HostEvent {
    Started { port: u16, fingerprint: String },
    ApprovalRequested(PendingApproval),
    ClientConnected { name: String, addr: SocketAddr },
    ClientDisconnected { reason: String },
    PrivacyChanged(PrivacyStatus),
    TransferProgress(TransferProgress),
    ClipboardNotice(String),
    Error(String),
}

/// Manages the QUIC listener, mDNS advertisement, active host session, and strict restore guards.
pub struct LanRemoteHost {
    endpoint: Endpoint,
    local_port: u16,
    fingerprint: String,
    discovery: Option<LanDiscovery>,
    shutdown_tx: watch::Sender<bool>,
    privacy_active: Arc<AtomicBool>,
    platform: Arc<dyn PlatformBackend>,
    config: Arc<RwLock<AppConfig>>,
}

impl LanRemoteHost {
    pub async fn start(
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
        auth: Arc<AuthManager>,
        enable_mdns: bool,
        event_tx: mpsc::UnboundedSender<HostEvent>,
    ) -> Result<Self> {
        let server_cfg = identity.build_server_config()?;
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.listen_port);
        let endpoint = Endpoint::server(server_cfg, bind_addr)
            .with_context(|| format!("failed to bind QUIC UDP socket on {bind_addr}"))?;
        let local_port = endpoint.local_addr()?.port();
        let fingerprint = identity.fingerprint.clone();

        let displays = platform.displays().list_displays().unwrap_or_default();
        let primary_res = displays
            .first()
            .map(|d| format!("{}x{}", d.width, d.height))
            .unwrap_or_else(|| "1920x1080".into());

        let discovery = if enable_mdns {
            match LanDiscovery::new(config.device_id.clone()) {
                Ok(disc) => {
                    if let Err(e) = disc.advertise(
                        &config.device_name,
                        platform.os_name(),
                        local_port,
                        &fingerprint,
                        auth.is_pin_enabled(),
                        auth.has_password(),
                        &primary_res,
                    ) {
                        tracing::warn!("mDNS advertise failed: {e}");
                    }
                    Some(disc)
                }
                Err(e) => {
                    tracing::warn!("mDNS daemon init failed: {e}");
                    None
                }
            }
        } else {
            None
        };

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let privacy_active = Arc::new(AtomicBool::new(false));
        let _ = event_tx.send(HostEvent::Started {
            port: local_port,
            fingerprint: fingerprint.clone(),
        });

        let ep_clone = endpoint.clone();
        let plat_clone = Arc::clone(&platform);
        let cfg_shared = Arc::new(RwLock::new(config));
        let cfg_clone = Arc::clone(&cfg_shared);
        let auth_clone = Arc::clone(&auth);
        let priv_flag = Arc::clone(&privacy_active);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    incoming = ep_clone.accept() => {
                        let Some(incoming) = incoming else { break; };
                        let plat = Arc::clone(&plat_clone);
                        let cfg = cfg_clone.read().clone();
                        let auth = Arc::clone(&auth_clone);
                        let ev = event_tx.clone();
                        let pflag = Arc::clone(&priv_flag);
                        tokio::spawn(async move {
                            match incoming.await {
                                Ok(conn) => {
                                    if let Err(e) = handle_connection(conn, cfg, plat, auth, pflag, ev.clone()).await {
                                        tracing::info!("host session ended: {e}");
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!("incoming QUIC handshake failed: {e}");
                                }
                            }
                        });
                    }
                }
            }
            // Guarantee host cleanup on server shutdown.
            let _ = plat_clone.privacy().disable();
            let _ = plat_clone.displays().restore_all_modes();
            ep_clone.close(0u32.into(), b"host shutdown");
        });

        Ok(Self {
            endpoint,
            local_port,
            fingerprint,
            discovery,
            shutdown_tx,
            privacy_active,
            platform,
            config: cfg_shared,
        })
    }

    pub fn update_config(&self, config: AppConfig) {
        *self.config.write() = config;
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn privacy_active(&self) -> bool {
        self.privacy_active.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(d) = &self.discovery {
            d.unadvertise();
        }
        let _ = self.platform.input().release_all();
        let _ = self.platform.virtual_gamepad().release_all();
        let _ = self.platform.privacy().disable();
        let _ = self.platform.displays().restore_all_modes();
        self.endpoint.close(0u32.into(), b"stopped");
    }
}

impl Drop for LanRemoteHost {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct SessionInputTracker {
    held_buttons: Vec<(MouseButton, u32, f32, f32)>,
    held_keys: HashMap<String, (u32, u16)>,
}

impl SessionInputTracker {
    fn record(&mut self, display_id: u32, ev: &InputEvent) {
        match ev {
            InputEvent::MouseButton {
                norm_x,
                norm_y,
                button,
                pressed,
            } => {
                self.held_buttons.retain(|(b, _, _, _)| b != button);
                if *pressed {
                    self.held_buttons.push((*button, display_id, *norm_x, *norm_y));
                }
            }
            InputEvent::MouseButtonRelative { button, pressed } => {
                self.held_buttons.retain(|(b, _, _, _)| b != button);
                if *pressed {
                    self.held_buttons.push((*button, display_id, 0.5, 0.5));
                }
            }
            InputEvent::Key(k) => {
                if k.pressed {
                    self.held_keys
                        .insert(k.logical_key.clone(), (display_id, k.vk_code));
                } else {
                    self.held_keys.remove(&k.logical_key);
                }
            }
            _ => {}
        }
    }

    fn release_all_held(&mut self, platform: &dyn PlatformBackend) {
        for (button, did, norm_x, norm_y) in self.held_buttons.drain(..) {
            let _ = platform.input().inject(
                did,
                &InputEvent::MouseButton {
                    norm_x,
                    norm_y,
                    button,
                    pressed: false,
                },
            );
        }
        for (logical_key, (did, vk_code)) in self.held_keys.drain() {
            let _ = platform.input().inject(
                did,
                &InputEvent::Key(KeyEvent {
                    logical_key,
                    vk_code,
                    pressed: false,
                    modifiers: Modifiers::default(),
                }),
            );
        }
        platform.input().release_all();
    }
}

fn inject_tracked(
    platform: &Arc<dyn PlatformBackend>,
    tracker: &Mutex<SessionInputTracker>,
    display_id: u32,
    ev: &InputEvent,
) {
    tracker.lock().record(display_id, ev);
    let _ = platform.input().inject(display_id, ev);
}

/// RAII guard guaranteeing privacy blackout, held inputs, gamepads, and display modes
/// always restore to pre-connection state on disconnect, error, or panic.
struct SessionCleanupGuard {
    platform: Arc<dyn PlatformBackend>,
    privacy_active: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
    input_tracker: Arc<Mutex<SessionInputTracker>>,
    disconnect_notified: Arc<AtomicBool>,
    task_handles: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        for h in self.task_handles.lock().drain(..) {
            h.abort();
        }
        self.input_tracker
            .lock()
            .release_all_held(self.platform.as_ref());
        self.platform.virtual_gamepad().release_all();
        if self.privacy_active.swap(false, Ordering::SeqCst) {
            if let Ok(st) = self.platform.privacy().disable() {
                let _ = self.event_tx.send(HostEvent::PrivacyChanged(st));
            }
        } else {
            let _ = self.platform.privacy().disable();
        }
        let _ = self.platform.displays().restore_all_modes();
        if !self.disconnect_notified.swap(true, Ordering::SeqCst) {
            let _ = self.event_tx.send(HostEvent::ClientDisconnected {
                reason: "连接已断开".into(),
            });
        }
    }
}

async fn send_auth_failure_and_drain(
    conn: &Connection,
    ctrl_send: &mut quinn::SendStream,
    reason: AuthFailureReason,
) {
    let _ = write_frame(
        ctrl_send,
        &ControlMessage::AuthResult {
            ok: false,
            reason: Some(reason),
        },
    )
    .await;
    let _ = ctrl_send.finish();
    // Wait briefly for client to read AuthResult and close gracefully.
    let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
}

async fn handle_connection(
    conn: Connection,
    config: AppConfig,
    platform: Arc<dyn PlatformBackend>,
    auth: Arc<AuthManager>,
    privacy_active: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
) -> Result<()> {
    let remote_addr = conn.remote_address();
    let (mut ctrl_send, mut ctrl_recv) = conn
        .accept_bi()
        .await
        .context("failed to accept control stream")?;
    let kind = StreamKind::from_byte(ctrl_recv.read_u8().await?)?;
    if kind != StreamKind::Control {
        anyhow::bail!("expected Control stream first, got {:?}", kind);
    }

    // 1. Auth handshake
    let hello: ControlMessage = read_frame(&mut ctrl_recv).await?;
    let client_name = match hello {
        ControlMessage::AuthHello {
            protocol_version,
            client_name,
            ..
        } => {
            if protocol_version != PROTOCOL_VERSION {
                send_auth_failure_and_drain(
                    &conn,
                    &mut ctrl_send,
                    AuthFailureReason::ProtocolMismatch,
                )
                .await;
                anyhow::bail!("protocol version mismatch");
            }
            client_name
        }
        _ => anyhow::bail!("expected AuthHello"),
    };

    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    write_frame(
        &mut ctrl_send,
        &ControlMessage::AuthChallenge {
            nonce,
            capabilities: auth.capabilities(),
            host_name: config.device_name.clone(),
        },
    )
    .await?;

    let submit: ControlMessage = read_frame(&mut ctrl_recv).await?;
    let creds = match submit {
        ControlMessage::AuthSubmit { credentials } => credentials,
        _ => anyhow::bail!("expected AuthSubmit"),
    };

    match auth.verify_credentials(remote_addr.ip(), &creds) {
        Ok(needs_approval) => {
            if needs_approval {
                let (resp_tx, resp_rx) = oneshot::channel();
                let _ = event_tx.send(HostEvent::ApprovalRequested(PendingApproval {
                    id: uuid::Uuid::new_v4().to_string(),
                    client_name: client_name.clone(),
                    client_ip: remote_addr.ip().to_string(),
                    respond: resp_tx,
                }));
                let approved = tokio::time::timeout(Duration::from_secs(60), resp_rx)
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or(false);
                if !approved {
                    send_auth_failure_and_drain(
                        &conn,
                        &mut ctrl_send,
                        AuthFailureReason::UserRejected,
                    )
                    .await;
                    anyhow::bail!("user rejected connection");
                }
            }
            write_frame(
                &mut ctrl_send,
                &ControlMessage::AuthResult {
                    ok: true,
                    reason: None,
                },
            )
            .await?;
        }
        Err(reason) => {
            send_auth_failure_and_drain(&conn, &mut ctrl_send, reason.clone()).await;
            anyhow::bail!("auth failed: {:?}", reason);
        }
    }

    // 2. Session established — install RAII cleanup guard!
    let input_tracker = Arc::new(Mutex::new(SessionInputTracker::default()));
    let disconnect_notified = Arc::new(AtomicBool::new(false));
    let task_handles = Arc::new(Mutex::new(Vec::<tokio::task::JoinHandle<()>>::new()));
    let _cleanup_guard = SessionCleanupGuard {
        platform: Arc::clone(&platform),
        privacy_active: Arc::clone(&privacy_active),
        event_tx: event_tx.clone(),
        input_tracker: Arc::clone(&input_tracker),
        disconnect_notified: Arc::clone(&disconnect_notified),
        task_handles: Arc::clone(&task_handles),
    };

    let _ = event_tx.send(HostEvent::ClientConnected {
        name: client_name,
        addr: remote_addr,
    });

    let displays = platform.displays().list_displays().unwrap_or_default();
    let active_display = displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .cloned();
    let mut active_display_id = active_display.as_ref().map(|d| d.id).unwrap_or(0);
    let (native_w, native_h) = active_display
        .as_ref()
        .map(|d| (d.width, d.height))
        .unwrap_or((1280, 720));
    let (mut active_w, mut active_h) = sanitize_resolution(native_w, native_h);

    // Outbound control writer task
    let _ = ctrl_send.set_priority(50);
    let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::unbounded_channel::<ControlMessage>();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = ctrl_out_rx.recv().await {
            if write_frame(&mut ctrl_send, &msg).await.is_err() {
                break;
            }
        }
    });

    // Optionally enable privacy blackout automatically on connect
    if config.auto_privacy_on_connect {
        let ctrl_tx_em = ctrl_out_tx.clone();
        let ev_em = event_tx.clone();
        let pf_em = Arc::clone(&privacy_active);
        if let Ok(st) = platform.privacy().enable(
            active_display_id,
            true,
            Box::new(move || {
                pf_em.store(false, Ordering::SeqCst);
                let st = PrivacyStatus::default();
                let _ = ev_em.send(HostEvent::PrivacyChanged(st));
                let _ = ctrl_tx_em.send(ControlMessage::PrivacyStateChanged {
                    enabled: false,
                    brightness_dimmed: false,
                    curtain_active: false,
                });
            }),
        ) {
            privacy_active.store(st.active, Ordering::SeqCst);
            let _ = event_tx.send(HostEvent::PrivacyChanged(st));
        }
    }

    // Start capture pipeline pushing encoded packets into a tight low-latency channel (cap=4)
    let (pkt_tx, pkt_rx) = mpsc::channel::<EncodedPacket>(4);
    let (kf_req_tx, mut kf_req_rx) = mpsc::unbounded_channel::<()>();
    let mut active_fps = config.default_fps.clamp(15, 240);
    let mut capture: Option<Box<dyn CapturePipeline>> = match platform.start_capture(
        active_display_id,
        active_w,
        active_h,
        active_fps,
        config.default_bitrate_kbps,
        platform.privacy().excluded_window_ids(),
        config.gpu_preference,
        config.video_codec,
        Box::new(move |pkt| {
            if let Err(mpsc::error::TrySendError::Full(_)) = pkt_tx.try_send(pkt) {
                let _ = kf_req_tx.send(());
            }
        }),
    ) {
        Ok(pipe) => Some(pipe),
        Err(e) => {
            let msg = format!("屏幕采集启动失败: {e}");
            let _ = event_tx.send(HostEvent::Error(msg));
            None
        }
    };

    // Start low-latency system audio capture pushing 5ms datagrams (0x04)
    let audio_enabled = Arc::new(AtomicBool::new(config.enable_audio));
    let audio_conn = conn.clone();
    let audio_flag = Arc::clone(&audio_enabled);
    let audio_seq = Arc::new(AtomicU32::new(0));
    let mut audio_capture: Option<Box<dyn AudioCapture>> = match platform.start_audio_capture(
        Box::new(move |pcm| {
            if !audio_flag.load(Ordering::Relaxed) {
                return;
            }
            let max_dgram = audio_conn.max_datagram_size().unwrap_or(1150);
            let seq = audio_seq.fetch_add(1, Ordering::Relaxed);
            let payload = pack_audio_datagram(seq, pcm, max_dgram);
            let _ = audio_conn.send_datagram(bytes::Bytes::from(payload));
        }),
    ) {
        Ok(cap) => Some(cap),
        Err(e) => {
            tracing::warn!("音频采集未启动: {e}");
            None
        }
    };

    let encoder_name = capture
        .as_ref()
        .map(|c| c.encoder_name().to_string())
        .unwrap_or_else(|| "unavailable".into());

    let _ = ctrl_out_tx.send(ControlMessage::SessionReady {
        host_info: HostInfo {
            device_id: config.device_id.clone(),
            device_name: config.device_name.clone(),
            os: platform.os_name().into(),
            protocol_version: PROTOCOL_VERSION,
            encoder_name,
        },
        displays: displays.clone(),
        active_display_id,
        privacy_active: privacy_active.load(Ordering::Relaxed),
        active_width: active_w,
        active_height: active_h,
    });

    // Report honest virtual gamepad capability to the client
    let (gp_supported, gp_msg) = match platform.virtual_gamepad().check_support() {
        Ok(()) => (true, "虚拟 Xbox 360 手柄就绪".to_string()),
        Err(msg) => (false, msg),
    };
    let _ = ctrl_out_tx.send(ControlMessage::GamepadStatus {
        supported: gp_supported,
        active_controllers: 0,
        message: gp_msg,
    });

    // Video GOP sender task: each keyframe opens a fresh unidirectional QUIC stream.
    let video_conn = conn.clone();
    let video_task = tokio::spawn(video_sender_loop(video_conn, pkt_rx));

    // Unreliable datagram fast path: Ping/Pong (0x01/0x02), MouseMove (0x03), MouseMoveRelative (0x05), Gamepad (0x06).
    let dgram_conn = conn.clone();
    let dgram_plat = Arc::clone(&platform);
    let dgram_display_id = Arc::new(AtomicU64::new(active_display_id as u64));
    let dgram_did_rx = Arc::clone(&dgram_display_id);
    // Dedicated unidirectional input stream acceptor (clicks, wheel, keys bypass control/clipboard HoL).
    let uni_input_conn = conn.clone();
    let uni_input_plat = Arc::clone(&platform);
    let uni_input_did = Arc::clone(&dgram_display_id);
    let uni_input_tracker = Arc::clone(&input_tracker);
    let uni_input_task = tokio::spawn(async move {
        while let Ok(mut uni) = uni_input_conn.accept_uni().await {
            let Ok(kind_b) = uni.read_u8().await else {
                continue;
            };
            if StreamKind::from_byte(kind_b).ok() != Some(StreamKind::Input) {
                continue;
            }
            let plat = Arc::clone(&uni_input_plat);
            let did_ref = Arc::clone(&uni_input_did);
            let trk = Arc::clone(&uni_input_tracker);
            tokio::spawn(async move {
                while let Ok(ev) = read_frame::<_, InputEvent>(&mut uni).await {
                    let did = did_ref.load(Ordering::Relaxed) as u32;
                    inject_tracked(&plat, &trk, did, &ev);
                }
            });
        }
    });

    let dgram_tracker = Arc::clone(&input_tracker);
    let dgram_task = tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        while let Ok(pkt) = dgram_conn.read_datagram().await {
            if pkt.len() == 9 && pkt[0] == 0x01 {
                let mut pong = [0u8; 9];
                pong[0] = 0x02;
                pong[1..9].copy_from_slice(&pkt[1..9]);
                let _ = dgram_conn.send_datagram(bytes::Bytes::copy_from_slice(&pong));
            } else if pkt.len() == 13 && pkt[0] == MOUSE_MOVE_SEQ_DGRAM_TAG {
                let seq = u32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let is_newer = last_mouse_seq
                    .map(|prev| (seq.wrapping_sub(prev) as i32) > 0)
                    .unwrap_or(true);
                if !is_newer {
                    continue;
                }
                last_mouse_seq = Some(seq);
                let nx = f32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
                let ny = f32::from_be_bytes([pkt[9], pkt[10], pkt[11], pkt[12]]);
                let did = dgram_did_rx.load(Ordering::Relaxed) as u32;
                inject_tracked(
                    &dgram_plat,
                    &dgram_tracker,
                    did,
                    &InputEvent::MouseMove {
                        norm_x: nx,
                        norm_y: ny,
                    },
                );
            } else if pkt.len() == 9 && pkt[0] == 0x03 {
                let nx = f32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let ny = f32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
                let did = dgram_did_rx.load(Ordering::Relaxed) as u32;
                inject_tracked(
                    &dgram_plat,
                    &dgram_tracker,
                    did,
                    &InputEvent::MouseMove {
                        norm_x: nx,
                        norm_y: ny,
                    },
                );
            } else if pkt.len() == 9 && pkt[0] == MOUSE_REL_DGRAM_TAG {
                let dx = f32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let dy = f32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
                let did = dgram_did_rx.load(Ordering::Relaxed) as u32;
                inject_tracked(
                    &dgram_plat,
                    &dgram_tracker,
                    did,
                    &InputEvent::MouseMoveRelative { dx, dy },
                );
            } else if pkt.len() == GAMEPAD_DGRAM_LEN && pkt[0] == GAMEPAD_DGRAM_TAG {
                if let Some(st) = GamepadState::from_datagram(&pkt) {
                    let _ = dgram_plat.virtual_gamepad().update(&st);
                }
            }
        }
    });

    // Clipboard sync state & watcher task
    let clip_sync = Arc::new(Mutex::new(ClipboardSyncState::new(
        config.device_id.clone(),
        platform.clipboard().change_count(),
    )));
    let clip_task = spawn_clipboard_watcher(
        Arc::clone(&platform),
        Arc::clone(&clip_sync),
        ctrl_out_tx.clone(),
    );

    // Transfer progress forwarder
    let (xfer_tx, mut xfer_rx) = mpsc::unbounded_channel::<TransferProgress>();
    let ev_xfer = event_tx.clone();
    let xfer_fwd = tokio::spawn(async move {
        while let Some(p) = xfer_rx.recv().await {
            let _ = ev_xfer.send(HostEvent::TransferProgress(p));
        }
    });

    // Accept incoming file transfer streams (e.g., client drag-and-drop uploads)
    let ft_conn = conn.clone();
    let recv_dir = config.receive_dir.clone();
    let ft_plat = Arc::clone(&platform);
    let ft_clip = Arc::clone(&clip_sync);
    let ft_xfer = xfer_tx.clone();
    let ft_ev = event_tx.clone();
    let ft_task = tokio::spawn(async move {
        while let Ok((send, mut recv)) = ft_conn.accept_bi().await {
            let Ok(b) = recv.read_u8().await else { continue };
            if StreamKind::from_byte(b).ok() != Some(StreamKind::FileTransfer) {
                continue;
            }
            let dir = recv_dir.clone();
            let plat = Arc::clone(&ft_plat);
            let clip = Arc::clone(&ft_clip);
            let ptx = ft_xfer.clone();
            let ev = ft_ev.clone();
            tokio::spawn(async move {
                match receive_files_from_stream(send, recv, dir, ptx).await {
                    Ok((_id, roots)) => {
                        if !roots.is_empty() {
                            clip.lock()
                                .apply_remote_content(plat.clipboard(), &ClipboardContent::Files(roots.clone()));
                            let _ = ev.send(HostEvent::ClipboardNotice(format!(
                                "已接收 {} 个文件/目录并写入剪切板",
                                roots.len()
                            )));
                        }
                    }
                    Err(e) => {
                        let _ = ev.send(HostEvent::Error(format!("文件接收失败: {e}")));
                    }
                }
            });
        }
    });

    // 3. Main control message loop (reader task keeps read_frame cancel-safe alongside keyframe recovery)
    let (ctrl_in_tx, mut ctrl_in_rx) = mpsc::unbounded_channel::<ControlMessage>();
    let ctrl_reader_task = tokio::spawn(async move {
        while let Ok(msg) = read_frame::<_, ControlMessage>(&mut ctrl_recv).await {
            if ctrl_in_tx.send(msg).is_err() {
                break;
            }
        }
    });
    // Register session tasks so SessionCleanupGuard::drop aborts them before restoring host state.
    {
        let mut handles = task_handles.lock();
        handles.push(uni_input_task);
        handles.push(dgram_task);
        handles.push(clip_task);
        handles.push(ft_task);
        handles.push(video_task);
        handles.push(ctrl_reader_task);
        handles.push(xfer_fwd);
    }
    let mut last_drop_kf = Instant::now() - Duration::from_secs(1);
    let mut active_bitrate = config.default_bitrate_kbps;
    loop {
        let msg = tokio::select! {
            m = ctrl_in_rx.recv() => {
                match m {
                    Some(msg) => msg,
                    None => break,
                }
            }
            Some(()) = kf_req_rx.recv() => {
                if last_drop_kf.elapsed() >= Duration::from_millis(250) {
                    last_drop_kf = Instant::now();
                    if let Some(cap) = capture.as_mut() {
                        cap.request_keyframe();
                    }
                }
                continue;
            }
        };
        match msg {
            ControlMessage::Ping { ts_us } => {
                let _ = ctrl_out_tx.send(ControlMessage::Pong { ts_us });
            }
            ControlMessage::Input(ev) => {
                inject_tracked(&platform, &input_tracker, active_display_id, &ev);
            }
            ControlMessage::SetAudioEnabled { enabled } => {
                audio_enabled.store(enabled, Ordering::Relaxed);
            }
            ControlMessage::SetShowCursor { show } => {
                if let Some(cap) = capture.as_mut() {
                    cap.set_show_cursor(show);
                }
            }
            ControlMessage::SetCodec { codec } => {
                if let Some(cap) = capture.as_mut() {
                    let _ = cap.set_codec(codec);
                }
            }
            ControlMessage::SetResolution(req) => {
                let mut mode_changed = false;
                let (next_w, next_h) = match req.mode {
                    ResolutionMode::Native => {
                        mode_changed = platform.displays().restore_mode(active_display_id).is_ok();
                        let (nw, nh) =
                            current_display_size(&platform, active_display_id, (native_w, native_h));
                        sanitize_resolution(nw, nh)
                    }
                    ResolutionMode::Adaptive {
                        width,
                        height,
                        apply_host_mode,
                    }
                    | ResolutionMode::Custom {
                        width,
                        height,
                        apply_host_mode,
                    } => {
                        let (sw, sh) = sanitize_resolution(width, height);
                        if apply_host_mode {
                            mode_changed = platform
                                .displays()
                                .set_mode(active_display_id, sw, sh, None)
                                .is_ok();
                        } else {
                            let _ = platform.displays().restore_mode(active_display_id);
                        }
                        let (cur_dw, cur_dh) =
                            current_display_size(&platform, active_display_id, (native_w, native_h));
                        if (cur_dw as i64 - sw as i64).abs() <= 4
                            && (cur_dh as i64 - sh as i64).abs() <= 4
                        {
                            sanitize_resolution(cur_dw, cur_dh)
                        } else {
                            fit_aspect_preserving(cur_dw, cur_dh, sw, sh, false)
                        }
                    }
                };
                active_w = next_w;
                active_h = next_h;
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                }
                let _ = ctrl_out_tx.send(ControlMessage::ResolutionApplied {
                    width: active_w,
                    height: active_h,
                    host_mode_changed: mode_changed,
                });
            }
            ControlMessage::SelectDisplay { display_id } => {
                active_display_id = display_id;
                dgram_display_id.store(display_id as u64, Ordering::Relaxed);
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                }
            }
            ControlMessage::SetBitrate { bitrate_kbps } => {
                active_bitrate = bitrate_kbps.clamp(500, 100_000);
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                }
            }
            ControlMessage::SetFps { fps } => {
                let clamped = fps.clamp(15, 240);
                if clamped != active_fps {
                    active_fps = clamped;
                    if let Some(cap) = capture.as_mut() {
                        let excluded = platform.privacy().excluded_window_ids();
                        let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                    }
                }
            }
            ControlMessage::RequestKeyFrame => {
                if let Some(cap) = capture.as_mut() {
                    cap.request_keyframe();
                }
            }
            ControlMessage::SetPrivacyBlackout {
                enabled,
                block_local_input,
            } => {
                let st = if enabled {
                    let ctrl_tx_em = ctrl_out_tx.clone();
                    let ev_em = event_tx.clone();
                    let pf_em = Arc::clone(&privacy_active);
                    platform
                        .privacy()
                        .enable(
                            active_display_id,
                            block_local_input,
                            Box::new(move || {
                                pf_em.store(false, Ordering::SeqCst);
                                let off = PrivacyStatus::default();
                                let _ = ev_em.send(HostEvent::PrivacyChanged(off));
                                let _ = ctrl_tx_em.send(ControlMessage::PrivacyStateChanged {
                                    enabled: false,
                                    brightness_dimmed: false,
                                    curtain_active: false,
                                });
                            }),
                        )
                        .unwrap_or_default()
                } else {
                    platform.privacy().disable().unwrap_or_default()
                };
                privacy_active.store(st.active, Ordering::SeqCst);
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                }
                let _ = event_tx.send(HostEvent::PrivacyChanged(st));
                let _ = ctrl_out_tx.send(ControlMessage::PrivacyStateChanged {
                    enabled: st.active,
                    brightness_dimmed: st.brightness_dimmed,
                    curtain_active: st.curtain_active,
                });
            }
            ControlMessage::Clipboard(clip_msg) => match clip_msg {
                ClipboardMessage::Text { origin_id, text } if origin_id != config.device_id => {
                    clip_sync
                        .lock()
                        .apply_remote_content(platform.clipboard(), &ClipboardContent::Text(text));
                    let _ = event_tx.send(HostEvent::ClipboardNotice("已同步远端文本剪切板".into()));
                }
                ClipboardMessage::ImagePng {
                    origin_id,
                    width,
                    height,
                    png_bytes,
                } if origin_id != config.device_id => {
                    clip_sync.lock().apply_remote_content(
                        platform.clipboard(),
                        &ClipboardContent::ImagePng {
                            width,
                            height,
                            png_bytes,
                        },
                    );
                    let _ = event_tx.send(HostEvent::ClipboardNotice("已同步远端图片剪切板".into()));
                }
                ClipboardMessage::FilePullRequest { transfer_id } => {
                    if let Some(paths) = clip_sync.lock().take_offer(&transfer_id) {
                        let c = conn.clone();
                        let ptx = xfer_tx.clone();
                        tokio::spawn(async move {
                            if let Err(e) = send_files_over_quic(c, transfer_id, paths, ptx).await {
                                tracing::warn!("file send failed: {e}");
                            }
                        });
                    }
                }
                _ => {}
            },
            ControlMessage::Goodbye { reason } => {
                disconnect_notified.store(true, Ordering::SeqCst);
                let _ = event_tx.send(HostEvent::ClientDisconnected { reason });
                break;
            }
            _ => {}
        }
    }

    if let Some(mut acap) = audio_capture.take() {
        acap.stop();
    }
    if let Some(mut cap) = capture.take() {
        cap.stop();
    }
    for h in task_handles.lock().drain(..) {
        h.abort();
    }
    drop(ctrl_out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn video_sender_loop(conn: Connection, mut pkt_rx: mpsc::Receiver<EncodedPacket>) {
    let seq = AtomicU64::new(0);
    let mut current_stream: Option<SendStream> = None;

    let mut pending = std::collections::VecDeque::<EncodedPacket>::new();
    let mut sent_any = false;
    loop {
        if pending.is_empty() {
            let Some(pkt) = pkt_rx.recv().await else {
                break;
            };
            pending.push_back(pkt);
        }
        // Drain any immediately queued packets; only drop older frames when a newer keyframe arrives
        // so H.264 inter-frame P-frame references stay intact.
        while let Ok(newer) = pkt_rx.try_recv() {
            pending.push_back(newer);
        }
        if let Some(kf_idx) = pending.iter().rposition(|p| p.is_keyframe) {
            if kf_idx > 0 {
                pending.drain(0..kf_idx);
            }
        }
        let Some(pkt) = pending.pop_front() else {
            continue;
        };
        // Never start the very first GOP stream on a P-frame (would fail to decode without SPS/PPS).
        if !sent_any && !pkt.is_keyframe {
            continue;
        }
        if !sent_any {
            tracing::info!(
                "host sending first video pkt: codec={:?} {}x{} kf={} len={}",
                pkt.codec, pkt.width, pkt.height, pkt.is_keyframe, pkt.data.len()
            );
            sent_any = true;
        }
        if pkt.is_keyframe || current_stream.is_none() {
            if let Some(mut old) = current_stream.take() {
                let _ = old.finish();
            }
            match conn.open_uni().await {
                Ok(mut s) => {
                    let _ = s.set_priority(10);
                    if s.write_u8(StreamKind::VideoGop as u8).await.is_ok() {
                        current_stream = Some(s);
                    } else {
                        continue;
                    }
                }
                Err(_) => break,
            }
        }

        if let Some(stream) = current_stream.as_mut() {
            let hdr = VideoFrameHeader {
                seq: seq.fetch_add(1, Ordering::Relaxed),
                pts_us: pkt.pts_us,
                width: pkt.width as u16,
                height: pkt.height as u16,
                codec: pkt.codec,
                is_keyframe: pkt.is_keyframe,
                payload_len: pkt.data.len() as u32,
            };
            if write_video_frame(stream, &hdr, &pkt.data).await.is_err() {
                current_stream = None;
            }
        }
    }

    if let Some(mut old) = current_stream.take() {
        let _ = old.finish();
    }
}

fn spawn_clipboard_watcher(
    platform: Arc<dyn PlatformBackend>,
    sync: Arc<Mutex<ClipboardSyncState>>,
    ctrl_out_tx: mpsc::UnboundedSender<ControlMessage>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        loop {
            ticker.tick().await;
            let msg = sync.lock().poll_local(platform.clipboard());
            if let Some(clip_msg) = msg {
                if ctrl_out_tx
                    .send(ControlMessage::Clipboard(clip_msg))
                    .is_err()
                {
                    break;
                }
            }
        }
    })
}

fn fit_aspect_preserving(
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    allow_upscale: bool,
) -> (u32, u32) {
    let sw = src_w.max(1) as f64;
    let sh = src_h.max(1) as f64;
    let mut scale = (max_w.max(1) as f64 / sw).min(max_h.max(1) as f64 / sh);
    if !allow_upscale {
        scale = scale.min(1.0);
    }
    let out_w = (sw * scale).round() as u32;
    let out_h = (sh * scale).round() as u32;
    sanitize_resolution(out_w, out_h)
}

fn current_display_size(
    platform: &Arc<dyn PlatformBackend>,
    display_id: u32,
    fallback: (u32, u32),
) -> (u32, u32) {
    platform
        .displays()
        .list_displays()
        .ok()
        .and_then(|ds| ds.into_iter().find(|x| x.id == display_id))
        .map(|x| (x.width, x.height))
        .unwrap_or(fallback)
}

/// Helper used by tests or UI to accept a generic control-side file stream.
#[allow(dead_code)]
async fn _unused_stream_marker(_: RecvStream) {}

#[cfg(test)]
mod tests {
    use super::fit_aspect_preserving;

    #[test]
    fn fit_aspect_preserving_prevents_stretching() {
        assert_eq!(fit_aspect_preserving(1920, 1080, 3440, 1440, false), (1920, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 1280, 720, false), (1280, 720));
        assert_eq!(fit_aspect_preserving(1920, 1080, 1280, 800, false), (1280, 720));
        assert_eq!(fit_aspect_preserving(1920, 1200, 1920, 1080, false), (1728, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 3840, 2160, false), (1920, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 3840, 2160, true), (3840, 2160));
    }
}
