use crate::clipboard_sync::ClipboardSyncState;
use crate::file_transfer::{receive_files_from_stream, send_files_over_quic, TransferProgress};
use crate::tls::build_client_config;
use anyhow::{anyhow, Context, Result};
use lanremote_platform::{
    AudioPlayer, ClipboardContent, DecodedFrame, GpuPreference, PlatformBackend, VideoDecoder,
};
use lanremote_protocol::{
    read_frame, read_video_frame, unpack_audio_datagram, write_frame, AuthCredentials,
    AuthFailureReason, ClipboardMessage, ControlMessage, DisplayDescriptor, FileEntryMeta,
    GamepadState, HostInfo, InputEvent, ResolutionMode, ResolutionRequest, StreamKind, VideoCodec,
    AUDIO_DGRAM_TAG, MOUSE_MOVE_SEQ_DGRAM_TAG, MOUSE_REL_DGRAM_TAG, PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use quinn::{Connection, Endpoint};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

/// Client session options configuring codec GPU preference and gaming features.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub receive_dir: PathBuf,
    pub clipboard_auto_sync_mb: u64,
    pub gpu_pref: GpuPreference,
    pub enable_audio: bool,
    pub enable_gamepad: bool,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
    pub show_remote_cursor: bool,
    pub video_codec: VideoCodec,
}

/// Live performance metrics shown in the client HUD.
#[derive(Debug, Clone, Default)]
pub struct ClientTelemetry {
    pub rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub fps: f32,
    pub bitrate_kbps: u32,
    pub decode_ms: f32,
    pub avg_decode_ms: f32,
    pub min_decode_ms: f32,
    pub width: u32,
    pub height: u32,
    pub codec_name: String,
    pub host_encoder_name: String,
    pub frames_received: u64,
    pub audio_enabled: bool,
    pub audio_packets_received: u64,
    pub audio_kbps: u32,
    pub gamepad_connected: bool,
}

/// Metadata for a large clipboard file offer awaiting user confirmation.
#[derive(Debug, Clone)]
pub struct ReceivedFileOffer {
    pub transfer_id: String,
    pub entries: Vec<FileEntryMeta>,
    pub total_bytes: u64,
}

/// Events emitted by `LanRemoteClient` to the UI.
#[derive(Debug, Clone)]
pub enum ClientEvent {
    SessionReady {
        host_info: HostInfo,
        displays: Vec<DisplayDescriptor>,
        active_display_id: u32,
        privacy_active: bool,
        width: u32,
        height: u32,
    },
    ResolutionApplied {
        width: u32,
        height: u32,
        host_mode_changed: bool,
    },
    PrivacyStateChanged {
        enabled: bool,
        brightness_dimmed: bool,
        curtain_active: bool,
    },
    ClipboardNotice(String),
    LargeFileOffer(ReceivedFileOffer),
    TransferProgress(TransferProgress),
    GamepadStatus {
        supported: bool,
        message: String,
    },
    Disconnected(String),
}

/// Active client connection to a remote LANRemote host.
pub struct LanRemoteClient {
    conn: Connection,
    endpoint: Endpoint,
    ctrl_out_tx: mpsc::UnboundedSender<ControlMessage>,
    input_out_tx: mpsc::UnboundedSender<InputEvent>,
    mouse_seq: AtomicU32,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    frame_seq: Arc<AtomicU64>,
    telemetry: Arc<RwLock<ClientTelemetry>>,
    connected: Arc<AtomicBool>,
    receive_dir: PathBuf,
    xfer_tx: mpsc::UnboundedSender<TransferProgress>,
    audio_player: Option<Arc<dyn AudioPlayer>>,
    audio_enabled: Arc<AtomicBool>,
}

impl LanRemoteClient {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        server_addr: SocketAddr,
        expected_fingerprint: Option<String>,
        client_id: String,
        client_name: String,
        credentials: AuthCredentials,
        options: ClientOptions,
        platform: Arc<dyn PlatformBackend>,
        event_tx: mpsc::UnboundedSender<ClientEvent>,
        on_frame_wake: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
    ) -> Result<Self> {
        let receive_dir = options.receive_dir;
        let clipboard_auto_sync_mb = options.clipboard_auto_sync_mb;
        let gpu_pref = options.gpu_pref;
        let enable_audio = options.enable_audio;
        let enable_gamepad = options.enable_gamepad;
        let client_cfg = build_client_config(expected_fingerprint)?;
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let mut endpoint = Endpoint::client(bind_addr)?;
        endpoint.set_default_client_config(client_cfg);

        let connecting = endpoint
            .connect(server_addr, "lanremote.local")
            .context("QUIC connect failed")?;
        let conn = tokio::time::timeout(Duration::from_secs(8), connecting)
            .await
            .map_err(|_| {
                anyhow!("连接超时 ({server_addr})：请确认远端 LANRemote 已启动且 IP/端口正确")
            })?
            .context("QUIC handshake failed")?;

        let (mut ctrl_send, mut ctrl_recv) = conn
            .open_bi()
            .await
            .context("failed to open control stream")?;
        ctrl_send.write_u8(StreamKind::Control as u8).await?;

        // 1. Auth handshake
        write_frame(
            &mut ctrl_send,
            &ControlMessage::AuthHello {
                protocol_version: PROTOCOL_VERSION,
                client_id: client_id.clone(),
                client_name,
            },
        )
        .await?;

        let challenge: ControlMessage = read_frame(&mut ctrl_recv).await?;
        if !matches!(challenge, ControlMessage::AuthChallenge { .. }) {
            return Err(anyhow!("unexpected handshake response from host"));
        }

        write_frame(&mut ctrl_send, &ControlMessage::AuthSubmit { credentials }).await?;

        let result: ControlMessage = read_frame(&mut ctrl_recv).await?;
        match result {
            ControlMessage::AuthResult { ok: true, .. } => {}
            ControlMessage::AuthResult { ok: false, reason } => {
                let msg = format_auth_error(reason);
                conn.close(1u32.into(), b"auth failed");
                return Err(anyhow!(msg));
            }
            _ => return Err(anyhow!("invalid AuthResult from host")),
        }

        let _ = ctrl_send.set_priority(50);
        let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let writer_tx_copy = ctrl_out_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = ctrl_out_rx.recv().await {
                if write_frame(&mut ctrl_send, &msg).await.is_err() {
                    break;
                }
            }
        });

        // Dedicated highest-priority unidirectional input stream (zero HoL behind clipboard/control RPCs)
        let (input_out_tx, mut input_out_rx) = mpsc::unbounded_channel::<InputEvent>();
        let input_conn = conn.clone();
        let input_fallback_tx = ctrl_out_tx.clone();
        tokio::spawn(async move {
            let mut input_send = match input_conn.open_uni().await {
                Ok(mut s) => {
                    let _ = s.set_priority(100);
                    if s.write_u8(StreamKind::Input as u8).await.is_ok() {
                        Some(s)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            };
            while let Some(ev) = input_out_rx.recv().await {
                if let Some(s) = input_send.as_mut() {
                    if write_frame(s, &ev).await.is_ok() {
                        continue;
                    }
                    input_send = None;
                }
                if input_fallback_tx
                    .send(ControlMessage::Input(ev))
                    .is_err()
                {
                    break;
                }
            }
        });

        let latest_frame = Arc::new(Mutex::new(None));
        let frame_seq = Arc::new(AtomicU64::new(0));
        let telemetry = Arc::new(RwLock::new(ClientTelemetry {
            audio_enabled: enable_audio,
            ..Default::default()
        }));
        let connected = Arc::new(AtomicBool::new(true));
        let audio_enabled = Arc::new(AtomicBool::new(enable_audio));
        let audio_bytes_acc = Arc::new(AtomicU64::new(0));

        let audio_player: Option<Arc<dyn AudioPlayer>> = match platform.create_audio_player() {
            Ok(p) => {
                p.set_muted(!enable_audio);
                Some(Arc::from(p))
            }
            Err(e) => {
                tracing::warn!("音频播放初始化失败: {e}");
                None
            }
        };

        // Sync initial client preferences (audio, FPS, bitrate) to host.
        let _ = ctrl_out_tx.send(ControlMessage::SetAudioEnabled {
            enabled: enable_audio,
        });
        if options.target_fps > 0 {
            let _ = ctrl_out_tx.send(ControlMessage::SetFps {
                fps: options.target_fps.clamp(15, 240),
            });
        }
        if options.target_bitrate_kbps > 0 {
            let _ = ctrl_out_tx.send(ControlMessage::SetBitrate {
                bitrate_kbps: options.target_bitrate_kbps.clamp(500, 100_000),
            });
        }
        let _ = ctrl_out_tx.send(ControlMessage::SetShowCursor {
            show: options.show_remote_cursor,
        });
        let _ = ctrl_out_tx.send(ControlMessage::SetCodec {
            codec: options.video_codec,
        });

        let (xfer_tx, mut xfer_rx) = mpsc::unbounded_channel::<TransferProgress>();
        let ev_xfer = event_tx.clone();
        tokio::spawn(async move {
            while let Some(p) = xfer_rx.recv().await {
                let _ = ev_xfer.send(ClientEvent::TransferProgress(p));
            }
        });

        // Unreliable datagram Ping/Pong fast path (200ms cadence, monotonic clock, zero HoL)
        let session_start = Instant::now();
        let ping_conn = conn.clone();
        let ping_tx = ctrl_out_tx.clone();
        let ping_connected = Arc::clone(&connected);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(200));
            while ping_connected.load(Ordering::Relaxed) {
                ticker.tick().await;
                let ts_us = session_start.elapsed().as_micros() as u64;
                let mut dgram = [0u8; 9];
                dgram[0] = 0x01;
                dgram[1..9].copy_from_slice(&ts_us.to_be_bytes());
                if ping_conn
                    .send_datagram(bytes::Bytes::copy_from_slice(&dgram))
                    .is_err()
                {
                    let wall_us = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_micros() as u64)
                        .unwrap_or(0);
                    if ping_tx.send(ControlMessage::Ping { ts_us: wall_us }).is_err() {
                        break;
                    }
                }
            }
        });

        let pong_conn = conn.clone();
        let pong_tel = Arc::clone(&telemetry);
        let pong_connected = Arc::clone(&connected);
        let dgram_audio_player = audio_player.clone();
        let dgram_audio_flag = Arc::clone(&audio_enabled);
        let dgram_audio_bytes = Arc::clone(&audio_bytes_acc);
        tokio::spawn(async move {
            while pong_connected.load(Ordering::Relaxed) {
                let Ok(pkt) = pong_conn.read_datagram().await else {
                    break;
                };
                if pkt.len() == 9 && pkt[0] == 0x02 {
                    let sent_us = u64::from_be_bytes([
                        pkt[1], pkt[2], pkt[3], pkt[4], pkt[5], pkt[6], pkt[7], pkt[8],
                    ]);
                    let now_us = session_start.elapsed().as_micros() as u64;
                    if now_us >= sent_us {
                        let rtt = (now_us - sent_us) as f32 / 1000.0;
                        let mut t = pong_tel.write();
                        t.rtt_ms = rtt;
                        if t.min_rtt_ms == 0.0 || rtt < t.min_rtt_ms {
                            t.min_rtt_ms = rtt;
                        }
                    }
                } else if !pkt.is_empty() && pkt[0] == AUDIO_DGRAM_TAG {
                    if let Some((_seq, _codec, pcm)) = unpack_audio_datagram(&pkt) {
                        dgram_audio_bytes.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                        {
                            let mut t = pong_tel.write();
                            t.audio_packets_received += 1;
                        }
                        if dgram_audio_flag.load(Ordering::Relaxed) {
                            if let Some(player) = &dgram_audio_player {
                                player.push_pcm(&pcm);
                            }
                        }
                    }
                }
            }
        });

        // 120 Hz physical gamepad polling task sending compact 0x06 datagrams on change or keepalive
        if enable_gamepad {
            let gp_conn = conn.clone();
            let gp_plat = Arc::clone(&platform);
            let gp_tel = Arc::clone(&telemetry);
            let gp_flag = Arc::clone(&connected);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(8));
                let mut last_state: Option<GamepadState> = None;
                let mut last_sent = Instant::now();
                while gp_flag.load(Ordering::Relaxed) {
                    ticker.tick().await;
                    if let Some(st) = gp_plat.gamepad_reader().poll(0) {
                        gp_tel.write().gamepad_connected = true;
                        let changed = last_state != Some(st);
                        if changed || last_sent.elapsed() >= Duration::from_millis(250) {
                            let dgram = st.to_datagram();
                            let _ = gp_conn.send_datagram(bytes::Bytes::copy_from_slice(&dgram));
                            last_state = Some(st);
                            last_sent = Instant::now();
                        }
                    } else if last_state.is_some() {
                        last_state = None;
                        gp_tel.write().gamepad_connected = false;
                    }
                }
            });
        }

        // Clipboard sync state & watcher
        let clip_sync = Arc::new(Mutex::new(ClipboardSyncState::new(
            client_id.clone(),
            platform.clipboard().change_count(),
        )));
        let clip_plat = Arc::clone(&platform);
        let clip_state = Arc::clone(&clip_sync);
        let clip_ctrl = ctrl_out_tx.clone();
        let clip_connected = Arc::clone(&connected);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(250));
            while clip_connected.load(Ordering::Relaxed) {
                ticker.tick().await;
                let msg = clip_state.lock().poll_local(clip_plat.clipboard());
                if let Some(m) = msg {
                    if clip_ctrl.send(ControlMessage::Clipboard(m)).is_err() {
                        break;
                    }
                }
            }
        });

        // Incoming video GOP streams task (cancels stale GOP on new keyframe stream)
        let vid_conn = conn.clone();
        let vid_plat = Arc::clone(&platform);
        let vid_slot = Arc::clone(&latest_frame);
        let vid_seq = Arc::clone(&frame_seq);
        let vid_tel = Arc::clone(&telemetry);
        let vid_conn_flag = Arc::clone(&connected);
        tokio::spawn(async move {
            let (gop_tx, gop_rx) = watch::channel(0u64);
            let mut gop_id = 0u64;
            let bytes_acc = Arc::new(AtomicU64::new(0));
            let frames_acc = Arc::new(AtomicU64::new(0));

            // FPS & bitrate reporter (video + audio)
            let tel_rep = Arc::clone(&vid_tel);
            let bytes_rep = Arc::clone(&bytes_acc);
            let frames_rep = Arc::clone(&frames_acc);
            let audio_bytes_rep = Arc::clone(&audio_bytes_acc);
            let flag_rep = Arc::clone(&vid_conn_flag);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                while flag_rep.load(Ordering::Relaxed) {
                    ticker.tick().await;
                    let b = bytes_rep.swap(0, Ordering::Relaxed);
                    let f = frames_rep.swap(0, Ordering::Relaxed);
                    let ab = audio_bytes_rep.swap(0, Ordering::Relaxed);
                    let mut t = tel_rep.write();
                    t.fps = f as f32;
                    t.bitrate_kbps = ((b * 8) / 1000) as u32;
                    t.audio_kbps = ((ab * 8) / 1000) as u32;
                }
            });

            let mut decoder_slot: Option<(VideoCodec, Box<dyn VideoDecoder>)> = None;
            let shared_decoder = Arc::new(Mutex::new(decoder_slot.take()));

            while vid_conn_flag.load(Ordering::Relaxed) {
                let Ok(mut uni) = vid_conn.accept_uni().await else {
                    break;
                };
                let Ok(kind_b) = uni.read_u8().await else {
                    continue;
                };
                if StreamKind::from_byte(kind_b).ok() != Some(StreamKind::VideoGop) {
                    continue;
                }
                gop_id += 1;
                let my_gop = gop_id;
                let _ = gop_tx.send(my_gop);

                let mut rx_watch = gop_rx.clone();
                let dec_holder = Arc::clone(&shared_decoder);
                let plat = Arc::clone(&vid_plat);
                let slot = Arc::clone(&vid_slot);
                let seq_counter = Arc::clone(&vid_seq);
                let tel = Arc::clone(&vid_tel);
                let b_acc = Arc::clone(&bytes_acc);
                let f_acc = Arc::clone(&frames_acc);
                let wake = on_frame_wake.clone();

                let mut uni_frames = 0u64;
                tokio::spawn(async move {
                    loop {
                        if *rx_watch.borrow() > my_gop {
                            break;
                        }
                        // Only wake the cancel branch when a *newer* GOP arrives;
                        // read_video_frame is not cancel-safe so we must always break when cancelled.
                        let read_res = tokio::select! {
                            _ = rx_watch.wait_for(|&g| g > my_gop) => {
                                break;
                            }
                            r = read_video_frame(&mut uni) => r,
                        };
                        let (hdr, payload) = match read_res {
                            Ok(v) => v,
                            Err(e) => {
                                if uni_frames == 0 {
                                    tracing::warn!("video gop#{my_gop} read failed before first frame: {e}");
                                }
                                break;
                            }
                        };
                        uni_frames += 1;
                        if uni_frames == 1 && my_gop <= 3 {
                            tracing::info!(
                                "video gop#{my_gop} first pkt: codec={:?} {}x{} kf={} len={}",
                                hdr.codec, hdr.width, hdr.height, hdr.is_keyframe, payload.len()
                            );
                        }
                        b_acc.fetch_add(payload.len() as u64, Ordering::Relaxed);
                        let t0 = Instant::now();
                        let decoded = {
                            let mut guard = dec_holder.lock();
                            let need_new = guard
                                .as_ref()
                                .map(|(c, _)| *c != hdr.codec)
                                .unwrap_or(true);
                            if need_new {
                                match plat.create_decoder(hdr.codec, gpu_pref) {
                                    Ok(d) => *guard = Some((hdr.codec, d)),
                                    Err(e) => {
                                        tracing::warn!("decoder init failed: {e}");
                                        break;
                                    }
                                }
                            }
                            if let Some((_, dec)) = guard.as_mut() {
                                let dname = dec.decoder_name();
                                let res = dec.decode(
                                    hdr.codec,
                                    hdr.width as u32,
                                    hdr.height as u32,
                                    hdr.pts_us,
                                    &payload,
                                );
                                res.map(|opt| (opt, dname))
                            } else {
                                Ok((None, ""))
                            }
                        };
                        let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        match decoded {
                            Ok((Some(frame), dname)) => {
                                f_acc.fetch_add(1, Ordering::Relaxed);
                                let w = frame.width;
                                let h = frame.height;
                                let cname = if frame.is_zero_copy() {
                                    match frame.codec {
                                        VideoCodec::H265AnnexB => "HW H.265 (零拷贝)".to_string(),
                                        _ => "HW H.264 (零拷贝)".to_string(),
                                    }
                                } else if !dname.is_empty() {
                                    dname.to_string()
                                } else {
                                    frame.codec.display_name().to_string()
                                };
                                *slot.lock() = Some(frame);
                                seq_counter.fetch_add(1, Ordering::Release);
                                {
                                    let mut t = tel.write();
                                    t.decode_ms = decode_ms;
                                    if t.avg_decode_ms == 0.0 {
                                        t.avg_decode_ms = decode_ms;
                                    } else {
                                        t.avg_decode_ms = t.avg_decode_ms * 0.8 + decode_ms * 0.2;
                                    }
                                    if t.min_decode_ms == 0.0 || decode_ms < t.min_decode_ms {
                                        t.min_decode_ms = decode_ms;
                                    }
                                    t.width = w;
                                    t.height = h;
                                    t.codec_name = cname;
                                    t.frames_received += 1;
                                }
                                if let Some(cb) = &wake {
                                    cb();
                                }
                            }
                            Ok((None, _)) => {
                                if my_gop <= 3 && uni_frames <= 3 {
                                    tracing::warn!("decoder returned Ok(None) on gop#{my_gop} frame#{uni_frames}");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("decoder error on gop#{my_gop} frame#{uni_frames}: {e}");
                            }
                        }
                    }
                });
            }
        });

        // Incoming file transfer streams (clipboard file pulls from host)
        let ft_conn = conn.clone();
        let ft_dir = receive_dir.clone();
        let ft_plat = Arc::clone(&platform);
        let ft_clip = Arc::clone(&clip_sync);
        let ft_xfer = xfer_tx.clone();
        let ft_ev = event_tx.clone();
        let ft_flag = Arc::clone(&connected);
        tokio::spawn(async move {
            while ft_flag.load(Ordering::Relaxed) {
                let Ok((send, mut recv)) = ft_conn.accept_bi().await else {
                    break;
                };
                let Ok(b) = recv.read_u8().await else { continue };
                if StreamKind::from_byte(b).ok() != Some(StreamKind::FileTransfer) {
                    continue;
                }
                let dir = ft_dir.clone();
                let plat = Arc::clone(&ft_plat);
                let clip = Arc::clone(&ft_clip);
                let ptx = ft_xfer.clone();
                let ev = ft_ev.clone();
                tokio::spawn(async move {
                    match receive_files_from_stream(send, recv, dir, ptx).await {
                        Ok((_id, roots)) => {
                            if !roots.is_empty() {
                                clip.lock().apply_remote_content(
                                    plat.clipboard(),
                                    &ClipboardContent::Files(roots.clone()),
                                );
                                let _ = ev.send(ClientEvent::ClipboardNotice(format!(
                                    "已同步 {} 个远端文件到本地剪切板 (可 Cmd/Ctrl+V 粘贴)",
                                    roots.len()
                                )));
                            }
                        }
                        Err(e) => {
                            let _ = ev.send(ClientEvent::ClipboardNotice(format!(
                                "文件同步失败: {e}"
                            )));
                        }
                    }
                });
            }
        });

        // Control receive loop
        let conn_for_ctrl = conn.clone();
        let ctrl_tel = Arc::clone(&telemetry);
        let ctrl_ev = event_tx.clone();
        let ctrl_flag = Arc::clone(&connected);
        let ctrl_plat = Arc::clone(&platform);
        let ctrl_clip = Arc::clone(&clip_sync);
        let ctrl_xfer = xfer_tx.clone();
        let auto_limit_bytes = clipboard_auto_sync_mb * 1024 * 1024;
        tokio::spawn(async move {
            while ctrl_flag.load(Ordering::Relaxed) {
                let msg: ControlMessage = match read_frame(&mut ctrl_recv).await {
                    Ok(m) => m,
                    Err(_) => break,
                };
                match msg {
                    ControlMessage::SessionReady {
                        host_info,
                        displays,
                        active_display_id,
                        privacy_active,
                        active_width,
                        active_height,
                    } => {
                        ctrl_tel.write().host_encoder_name = host_info.encoder_name.clone();
                        let _ = ctrl_ev.send(ClientEvent::SessionReady {
                            host_info,
                            displays,
                            active_display_id,
                            privacy_active,
                            width: active_width,
                            height: active_height,
                        });
                    }
                    ControlMessage::GamepadStatus {
                        supported,
                        message,
                        ..
                    } => {
                        let _ = ctrl_ev.send(ClientEvent::GamepadStatus { supported, message });
                    }
                    ControlMessage::Pong { ts_us } => {
                        let now_us = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_micros() as u64)
                            .unwrap_or(0);
                        if now_us >= ts_us {
                            let rtt = (now_us - ts_us) as f32 / 1000.0;
                            ctrl_tel.write().rtt_ms = rtt;
                        }
                    }
                    ControlMessage::ResolutionApplied {
                        width,
                        height,
                        host_mode_changed,
                    } => {
                        let _ = ctrl_ev.send(ClientEvent::ResolutionApplied {
                            width,
                            height,
                            host_mode_changed,
                        });
                    }
                    ControlMessage::PrivacyStateChanged {
                        enabled,
                        brightness_dimmed,
                        curtain_active,
                    } => {
                        let _ = ctrl_ev.send(ClientEvent::PrivacyStateChanged {
                            enabled,
                            brightness_dimmed,
                            curtain_active,
                        });
                    }
                    ControlMessage::Clipboard(clip_msg) => match clip_msg {
                        ClipboardMessage::Text { origin_id, text } if origin_id != client_id => {
                            ctrl_clip.lock().apply_remote_content(
                                ctrl_plat.clipboard(),
                                &ClipboardContent::Text(text),
                            );
                            let _ = ctrl_ev.send(ClientEvent::ClipboardNotice(
                                "已同步远端文本剪切板".into(),
                            ));
                        }
                        ClipboardMessage::ImagePng {
                            origin_id,
                            width,
                            height,
                            png_bytes,
                        } if origin_id != client_id => {
                            ctrl_clip.lock().apply_remote_content(
                                ctrl_plat.clipboard(),
                                &ClipboardContent::ImagePng {
                                    width,
                                    height,
                                    png_bytes,
                                },
                            );
                            let _ = ctrl_ev.send(ClientEvent::ClipboardNotice(
                                "已同步远端图片剪切板".into(),
                            ));
                        }
                        ClipboardMessage::FileOffer {
                            origin_id,
                            transfer_id,
                            entries,
                            total_bytes,
                        } if origin_id != client_id => {
                            if total_bytes <= auto_limit_bytes {
                                let _ = writer_tx_copy.send(ControlMessage::Clipboard(
                                    ClipboardMessage::FilePullRequest { transfer_id },
                                ));
                                let _ = ctrl_ev.send(ClientEvent::ClipboardNotice(format!(
                                    "正在自动拉取远端剪切板文件 ({} 项)…",
                                    entries.len()
                                )));
                            } else {
                                let _ = ctrl_ev.send(ClientEvent::LargeFileOffer(
                                    ReceivedFileOffer {
                                        transfer_id,
                                        entries,
                                        total_bytes,
                                    },
                                ));
                            }
                        }
                        ClipboardMessage::FilePullRequest { transfer_id } => {
                            if let Some(paths) = ctrl_clip.lock().take_offer(&transfer_id) {
                                let c = conn_for_ctrl.clone();
                                let ptx = ctrl_xfer.clone();
                                tokio::spawn(async move {
                                    let _ = send_files_over_quic(c, transfer_id, paths, ptx).await;
                                });
                            }
                        }
                        _ => {}
                    },
                    ControlMessage::Goodbye { reason } => {
                        let _ = ctrl_ev.send(ClientEvent::Disconnected(reason));
                        break;
                    }
                    _ => {}
                }
            }
            ctrl_flag.store(false, Ordering::SeqCst);
            let _ = ctrl_ev.send(ClientEvent::Disconnected("连接已断开".into()));
        });

        Ok(Self {
            conn,
            endpoint,
            ctrl_out_tx,
            input_out_tx,
            mouse_seq: AtomicU32::new(0),
            latest_frame,
            frame_seq,
            telemetry,
            connected,
            receive_dir,
            xfer_tx,
            audio_player,
            audio_enabled,
        })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn latest_frame_seq(&self) -> u64 {
        self.frame_seq.load(Ordering::Acquire)
    }

    pub fn take_latest_frame(&self) -> Option<DecodedFrame> {
        self.latest_frame.lock().take()
    }

    pub fn telemetry(&self) -> ClientTelemetry {
        self.telemetry.read().clone()
    }

    pub fn receive_dir(&self) -> &PathBuf {
        &self.receive_dir
    }

    pub fn send_input(&self, event: InputEvent) {
        match event {
            InputEvent::MouseMove { norm_x, norm_y } => {
                let seq = self.mouse_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                let mut dgram = [0u8; 13];
                dgram[0] = MOUSE_MOVE_SEQ_DGRAM_TAG;
                dgram[1..5].copy_from_slice(&seq.to_be_bytes());
                dgram[5..9].copy_from_slice(&norm_x.to_be_bytes());
                dgram[9..13].copy_from_slice(&norm_y.to_be_bytes());
                if self
                    .conn
                    .send_datagram(bytes::Bytes::copy_from_slice(&dgram))
                    .is_ok()
                {
                    return;
                }
            }
            InputEvent::MouseMoveRelative { dx, dy } => {
                let mut dgram = [0u8; 9];
                dgram[0] = MOUSE_REL_DGRAM_TAG;
                dgram[1..5].copy_from_slice(&dx.to_be_bytes());
                dgram[5..9].copy_from_slice(&dy.to_be_bytes());
                if self
                    .conn
                    .send_datagram(bytes::Bytes::copy_from_slice(&dgram))
                    .is_ok()
                {
                    return;
                }
            }
            other => {
                if self.input_out_tx.send(other.clone()).is_ok() {
                    return;
                }
                let _ = self.ctrl_out_tx.send(ControlMessage::Input(other));
                return;
            }
        }
        let _ = self.ctrl_out_tx.send(ControlMessage::Input(event));
    }

    pub fn set_audio_enabled(&self, enabled: bool) {
        self.audio_enabled.store(enabled, Ordering::Relaxed);
        self.telemetry.write().audio_enabled = enabled;
        if let Some(p) = &self.audio_player {
            p.set_muted(!enabled);
        }
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::SetAudioEnabled { enabled });
    }

    pub fn set_show_remote_cursor(&self, show: bool) {
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::SetShowCursor { show });
    }

    pub fn set_video_codec(&self, codec: VideoCodec) {
        let _ = self.ctrl_out_tx.send(ControlMessage::SetCodec { codec });
    }

    pub fn set_audio_volume(&self, volume: f32) {
        if let Some(p) = &self.audio_player {
            p.set_volume(volume);
        }
    }

    pub fn send_gamepad_state(&self, state: GamepadState) {
        let dgram = state.to_datagram();
        let _ = self
            .conn
            .send_datagram(bytes::Bytes::copy_from_slice(&dgram));
    }

    pub fn set_resolution(&self, mode: ResolutionMode) {
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::SetResolution(ResolutionRequest { mode }));
    }

    pub fn select_display(&self, display_id: u32) {
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::SelectDisplay { display_id });
    }

    pub fn set_privacy_blackout(&self, enabled: bool, block_local_input: bool) {
        let _ = self.ctrl_out_tx.send(ControlMessage::SetPrivacyBlackout {
            enabled,
            block_local_input,
        });
    }

    pub fn set_bitrate(&self, bitrate_kbps: u32) {
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::SetBitrate { bitrate_kbps });
    }

    pub fn set_fps(&self, fps: u32) {
        let _ = self.ctrl_out_tx.send(ControlMessage::SetFps { fps });
    }

    pub fn request_keyframe(&self) {
        let _ = self.ctrl_out_tx.send(ControlMessage::RequestKeyFrame);
    }

    pub fn pull_file_offer(&self, transfer_id: String) {
        let _ = self
            .ctrl_out_tx
            .send(ControlMessage::Clipboard(ClipboardMessage::FilePullRequest {
                transfer_id,
            }));
    }

    /// Push local files/directories directly to the host (used by drag-and-drop and file picker).
    pub fn send_files(&self, paths: Vec<PathBuf>) -> String {
        let transfer_id = Uuid::new_v4().to_string();
        let conn = self.conn.clone();
        let ptx = self.xfer_tx.clone();
        let tid = transfer_id.clone();
        tokio::spawn(async move {
            if let Err(e) = send_files_over_quic(conn, tid, paths, ptx).await {
                tracing::warn!("client send_files failed: {e}");
            }
        });
        transfer_id
    }

    pub fn disconnect(&self) {
        if self.connected.swap(false, Ordering::SeqCst) {
            let _ = self.ctrl_out_tx.send(ControlMessage::Goodbye {
                reason: "控制端主动断开".into(),
            });
            self.conn.close(0u32.into(), b"client disconnect");
            self.endpoint.close(0u32.into(), b"client disconnect");
        }
    }
}

impl Drop for LanRemoteClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn format_auth_error(reason: Option<AuthFailureReason>) -> String {
    match reason {
        Some(AuthFailureReason::InvalidPin) => "配对码错误".into(),
        Some(AuthFailureReason::InvalidPassword) => "访问密码错误".into(),
        Some(AuthFailureReason::UserRejected) => "被控端拒绝了连接请求".into(),
        Some(AuthFailureReason::RateLimited { retry_after_secs }) => {
            format!("错误次数过多，请 {retry_after_secs} 秒后重试")
        }
        Some(AuthFailureReason::MethodDisabled) => "被控端未启用该认证方式".into(),
        Some(AuthFailureReason::ProtocolMismatch) => "协议版本不匹配".into(),
        Some(AuthFailureReason::InternalError(e)) => format!("被控端内部错误: {e}"),
        None => "认证失败".into(),
    }
}
