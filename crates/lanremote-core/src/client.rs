use crate::clipboard_sync::ClipboardSyncState;
use crate::file_transfer::{
    receive_files_from_stream, send_files_over_quic, ReceiveLimits, TransferProgress,
    DEFAULT_MAX_TRANSFER_BYTES, DEFAULT_MAX_TRANSFER_ENTRIES,
};
use crate::tls::{build_client_config_with_verifier, FingerprintVerifier};
use anyhow::{anyhow, Context, Result};
use lanremote_platform::{
    AudioPlayer, ClipboardContent, DecodedFrame, GpuPreference, PlatformBackend, VideoDecoder,
};
use lanremote_protocol::{
    read_frame, read_video_frame, unpack_audio_datagram, write_frame, AuthCredentials,
    AuthFailureReason, ClipboardMessage, ControlMessage, DisplayDescriptor, FileEntryMeta,
    GamepadState, HostInfo, InputEvent, ResolutionMode, ResolutionRequest, StreamKind, VideoCodec,
    AUDIO_DGRAM_TAG, DGRAM_TAG_PING, DGRAM_TAG_PONG, MOUSE_MOVE_SEQ_DGRAM_TAG, MOUSE_REL_DGRAM_TAG,
    PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use quinn::{Connection, Endpoint};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

fn push_client_task(tasks: &Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>, h: tokio::task::JoinHandle<()>) {
    let mut guard = tasks.lock();
    guard.retain(|t| !t.is_finished());
    guard.push(h);
}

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

const MAX_APPROVED_TRANSFERS: usize = 64;

#[derive(Default)]
struct TransferAllowlist {
    approved: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl TransferAllowlist {
    fn approve(&mut self, id: String, max_bytes: u64) {
        if !self.approved.contains_key(&id) {
            self.order.push_back(id.clone());
            while self.order.len() > MAX_APPROVED_TRANSFERS {
                if let Some(old) = self.order.pop_front() {
                    self.approved.remove(&old);
                }
            }
        }
        self.approved.insert(id, max_bytes);
    }

    fn take(&mut self, id: &str) -> Option<u64> {
        self.order.retain(|x| x != id);
        self.approved.remove(id)
    }
}

/// Active client connection to a remote LANRemote host.
pub struct LanRemoteClient {
    rt: tokio::runtime::Handle,
    conn: Connection,
    endpoint: Endpoint,
    verifier: Arc<FingerprintVerifier>,
    ctrl_out_tx: mpsc::UnboundedSender<ControlMessage>,
    input_out_tx: mpsc::UnboundedSender<InputEvent>,
    mouse_seq: AtomicU32,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    frame_seq: Arc<AtomicU64>,
    telemetry: Arc<RwLock<ClientTelemetry>>,
    audio_pkts_acc: Arc<AtomicU64>,
    connected: Arc<AtomicBool>,
    cleaned_up: AtomicBool,
    receive_dir: PathBuf,
    xfer_tx: mpsc::UnboundedSender<TransferProgress>,
    audio_player: Option<Arc<dyn AudioPlayer>>,
    audio_enabled: Arc<AtomicBool>,
    approved_transfers: Arc<Mutex<HashMap<String, u64>>>,
    approved_order: Arc<Mutex<VecDeque<String>>>,
    pending_offer_sizes: Arc<Mutex<TransferAllowlist>>,
    max_receive_bytes: u64,
    tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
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
        let rt = tokio::runtime::Handle::current();
        let receive_dir = options.receive_dir;
        let clipboard_auto_sync_mb = options.clipboard_auto_sync_mb;
        let gpu_pref = options.gpu_pref;
        let enable_audio = options.enable_audio;
        let enable_gamepad = options.enable_gamepad;
        let (client_cfg, verifier) = build_client_config_with_verifier(expected_fingerprint)?;
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let mut endpoint = Endpoint::client(bind_addr)?;
        endpoint.set_default_client_config(client_cfg);

        let connecting = match endpoint.connect(server_addr, "lanremote.local") {
            Ok(c) => c,
            Err(e) => {
                endpoint.close(0u32.into(), b"connect failed");
                return Err(e).context("QUIC connect failed");
            }
        };
        let conn = match tokio::time::timeout(Duration::from_secs(8), connecting).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                endpoint.close(0u32.into(), b"handshake failed");
                return Err(e).context("QUIC handshake failed");
            }
            Err(_) => {
                endpoint.close(0u32.into(), b"connect timeout");
                return Err(anyhow!(
                    "连接超时 ({server_addr})：请确认远端 LANRemote 已启动且 IP/端口正确"
                ));
            }
        };

        let auth_res = tokio::time::timeout(Duration::from_secs(10), async {
            let (mut s, mut r) = conn.open_bi().await.context("failed to open control stream")?;
            s.write_u8(StreamKind::Control as u8).await?;
            write_frame(
                &mut s,
                &ControlMessage::AuthHello {
                    protocol_version: PROTOCOL_VERSION,
                    client_id: client_id.clone(),
                    client_name,
                },
            )
            .await?;
            let challenge: ControlMessage =
                lanremote_protocol::read_frame_with_limit(&mut r, 4096).await?;
            if !matches!(challenge, ControlMessage::AuthChallenge { .. }) {
                return Err(anyhow!("unexpected handshake response from host"));
            }
            write_frame(&mut s, &ControlMessage::AuthSubmit { credentials }).await?;
            Ok::<_, anyhow::Error>((s, r))
        })
        .await;
        let (mut ctrl_send, mut ctrl_recv) = match auth_res {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                conn.close(1u32.into(), b"auth handshake failed");
                endpoint.close(1u32.into(), b"auth handshake failed");
                return Err(e);
            }
            Err(_) => {
                conn.close(1u32.into(), b"auth handshake timeout");
                endpoint.close(1u32.into(), b"auth handshake timeout");
                return Err(anyhow!("认证握手超时 ({server_addr})"));
            }
        };

        let result: ControlMessage = match tokio::time::timeout(
            Duration::from_secs(70),
            lanremote_protocol::read_frame_with_limit(&mut ctrl_recv, 4096),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                conn.close(1u32.into(), b"auth result read failed");
                endpoint.close(1u32.into(), b"auth result read failed");
                return Err(e.into());
            }
            Err(_) => {
                conn.close(1u32.into(), b"auth result timeout");
                endpoint.close(1u32.into(), b"auth result timeout");
                return Err(anyhow!("等待主机认证响应超时"));
            }
        };
        match result {
            ControlMessage::AuthResult { ok: true, .. } => {}
            ControlMessage::AuthResult { ok: false, reason } => {
                let msg = format_auth_error(reason);
                conn.close(1u32.into(), b"auth failed");
                endpoint.close(1u32.into(), b"auth failed");
                return Err(anyhow!(msg));
            }
            _ => {
                conn.close(1u32.into(), b"invalid auth result");
                endpoint.close(1u32.into(), b"invalid auth result");
                return Err(anyhow!("invalid AuthResult from host"));
            }
        }

        let tasks = Arc::new(Mutex::new(Vec::<tokio::task::JoinHandle<()>>::new()));
        let approved_transfers = Arc::new(Mutex::new(HashMap::<String, u64>::new()));
        let approved_order = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let pending_offer_sizes = Arc::new(Mutex::new(TransferAllowlist::default()));

        let _ = ctrl_send.set_priority(50);
        let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let writer_tx_copy = ctrl_out_tx.clone();
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                while let Some(msg) = ctrl_out_rx.recv().await {
                    match write_frame(&mut ctrl_send, &msg).await {
                        Ok(()) => {}
                        Err(lanremote_protocol::ProtocolError::FrameTooLarge { len, max }) => {
                            tracing::warn!("dropping oversized client control frame ({len} > {max})");
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            }),
        );

        // Dedicated highest-priority unidirectional input stream (zero HoL behind clipboard/control RPCs)
        let (input_out_tx, mut input_out_rx) = mpsc::unbounded_channel::<InputEvent>();
        let input_conn = conn.clone();
        let input_fallback_tx = ctrl_out_tx.clone();
        push_client_task(
            &tasks,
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
            }),
        );

        let latest_frame = Arc::new(Mutex::new(None));
        let frame_seq = Arc::new(AtomicU64::new(0));
        let telemetry = Arc::new(RwLock::new(ClientTelemetry {
            audio_enabled: enable_audio,
            ..Default::default()
        }));
        let connected = Arc::new(AtomicBool::new(true));
        let audio_enabled = Arc::new(AtomicBool::new(enable_audio));
        let audio_bytes_acc = Arc::new(AtomicU64::new(0));
        let audio_pkts_acc = Arc::new(AtomicU64::new(0));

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
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                while let Some(p) = xfer_rx.recv().await {
                    let _ = ev_xfer.send(ClientEvent::TransferProgress(p));
                }
            }),
        );

        // Unreliable datagram Ping/Pong fast path (200ms cadence, monotonic clock, zero HoL)
        let session_start = Instant::now();
        let ping_conn = conn.clone();
        let ping_tx = ctrl_out_tx.clone();
        let ping_connected = Arc::clone(&connected);
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(200));
                while ping_connected.load(Ordering::Relaxed) {
                    ticker.tick().await;
                    let ts_us = session_start.elapsed().as_micros() as u64;
                    let mut dgram = [0u8; 9];
                    dgram[0] = DGRAM_TAG_PING;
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
            }),
        );

        let pong_conn = conn.clone();
        let pong_tel = Arc::clone(&telemetry);
        let pong_connected = Arc::clone(&connected);
        let dgram_audio_player = audio_player.clone();
        let dgram_audio_flag = Arc::clone(&audio_enabled);
        let dgram_audio_bytes = Arc::clone(&audio_bytes_acc);
        let dgram_audio_pkts = Arc::clone(&audio_pkts_acc);
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                let mut last_audio_seq: Option<u32> = None;
                while pong_connected.load(Ordering::Relaxed) {
                    let Ok(pkt) = pong_conn.read_datagram().await else {
                        break;
                    };
                    if pkt.len() == 9 && pkt[0] == DGRAM_TAG_PONG {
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
                        if let Some((seq, _codec, pcm)) = unpack_audio_datagram(&pkt) {
                            let is_newer = last_audio_seq
                                .map(|prev| (seq.wrapping_sub(prev) as i32) > 0)
                                .unwrap_or(true);
                            if !is_newer {
                                continue;
                            }
                            last_audio_seq = Some(seq);
                            dgram_audio_bytes.fetch_add(pkt.len() as u64, Ordering::Relaxed);
                            dgram_audio_pkts.fetch_add(1, Ordering::Relaxed);
                            if dgram_audio_flag.load(Ordering::Relaxed) {
                                if let Some(player) = &dgram_audio_player {
                                    player.push_pcm(&pcm);
                                }
                            }
                        }
                    }
                }
            }),
        );

        // 120 Hz physical gamepad polling task sending compact 0x06 datagrams on change or keepalive
        if enable_gamepad {
            let gp_conn = conn.clone();
            let gp_plat = Arc::clone(&platform);
            let gp_tel = Arc::clone(&telemetry);
            let gp_flag = Arc::clone(&connected);
            push_client_task(
                &tasks,
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(Duration::from_millis(8));
                    let mut last_state: Option<GamepadState> = None;
                    let mut last_sent = Instant::now();
                    while gp_flag.load(Ordering::Relaxed) {
                        ticker.tick().await;
                        if let Some(st) = gp_plat.gamepad_reader().poll(0) {
                            if last_state.is_none() {
                                gp_tel.write().gamepad_connected = true;
                            }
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
                            let neutral = GamepadState::default().to_datagram();
                            let _ = gp_conn.send_datagram(bytes::Bytes::copy_from_slice(&neutral));
                        }
                    }
                }),
            );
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
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(250));
                while clip_connected.load(Ordering::Relaxed) {
                    ticker.tick().await;
                    let cs = Arc::clone(&clip_state);
                    let cp = Arc::clone(&clip_plat);
                    let msg = tokio::task::spawn_blocking(move || cs.lock().poll_local(cp.clipboard()))
                        .await
                        .ok()
                        .flatten();
                    if let Some(m) = msg {
                        if clip_ctrl.send(ControlMessage::Clipboard(m)).is_err() {
                            break;
                        }
                    }
                }
            }),
        );

        // Incoming video GOP streams task (cancels stale GOP on new keyframe stream)
        let vid_conn = conn.clone();
        let vid_plat = Arc::clone(&platform);
        let vid_slot = Arc::clone(&latest_frame);
        let vid_seq = Arc::clone(&frame_seq);
        let vid_tel = Arc::clone(&telemetry);
        let vid_conn_flag = Arc::clone(&connected);
        let vid_tasks = Arc::clone(&tasks);
        let vid_kf_tx = ctrl_out_tx.clone();
        let vid_audio_pkts = Arc::clone(&audio_pkts_acc);
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                let latest_gop = Arc::new(AtomicU64::new(0));
                let mut gop_id = 0u64;
                let bytes_acc = Arc::new(AtomicU64::new(0));
                let frames_acc = Arc::new(AtomicU64::new(0));
                let gops_acc = Arc::new(AtomicU64::new(0));
                let dec_drops_acc = Arc::new(AtomicU64::new(0));
                let kf_reqs_acc = Arc::new(AtomicU64::new(0));

                // FPS & bitrate reporter (video + audio)
                let tel_rep = Arc::clone(&vid_tel);
                let bytes_rep = Arc::clone(&bytes_acc);
                let frames_rep = Arc::clone(&frames_acc);
                let audio_bytes_rep = Arc::clone(&audio_bytes_acc);
                let audio_pkts_rep = Arc::clone(&vid_audio_pkts);
                let gops_rep = Arc::clone(&gops_acc);
                let drops_rep = Arc::clone(&dec_drops_acc);
                let kfreq_rep = Arc::clone(&kf_reqs_acc);
                let flag_rep = Arc::clone(&vid_conn_flag);
                push_client_task(
                    &vid_tasks,
                    tokio::spawn(async move {
                        let mut ticker = tokio::time::interval(Duration::from_secs(1));
                        let mut tick_count = 0u64;
                        while flag_rep.load(Ordering::Relaxed) {
                            ticker.tick().await;
                            tick_count += 1;
                            let b = bytes_rep.swap(0, Ordering::Relaxed);
                            let f = frames_rep.swap(0, Ordering::Relaxed);
                            let ab = audio_bytes_rep.swap(0, Ordering::Relaxed);
                            let ap = audio_pkts_rep.load(Ordering::Relaxed);
                            let snap = {
                                let mut t = tel_rep.write();
                                t.fps = f as f32;
                                t.bitrate_kbps = ((b * 8) / 1000) as u32;
                                t.audio_kbps = ((ab * 8) / 1000) as u32;
                                t.audio_packets_received = ap;
                                (
                                    t.frames_received,
                                    t.width,
                                    t.height,
                                    t.fps,
                                    t.rtt_ms,
                                    t.min_rtt_ms,
                                    t.decode_ms,
                                    t.avg_decode_ms,
                                    t.min_decode_ms,
                                    t.bitrate_kbps,
                                    t.codec_name.clone(),
                                )
                            };
                            if tick_count % 2 == 0 && snap.0 > 0 {
                                let g = gops_rep.swap(0, Ordering::Relaxed);
                                let d = drops_rep.swap(0, Ordering::Relaxed);
                                let k = kfreq_rep.swap(0, Ordering::Relaxed);
                                tracing::info!(
                                    "client perf: {}x{} fps={:.1} rtt={:.1}ms(min={:.1}) decode={:.1}ms(avg={:.1},min={:.1}) bitrate={}kbps codec={} gops={} drops={} kf_reqs={}",
                                    snap.1, snap.2, snap.3, snap.4, snap.5, snap.6, snap.7, snap.8, snap.9, snap.10, g, d, k
                                );
                            }
                        }
                    }),
                );

                // Dedicated OS decode thread keeps Tokio workers free for QUIC datagrams/mouse input
                // and purges queued backlog up to the newest keyframe.
                struct DecodeJob {
                    gop: u64,
                    uni_frame: u64,
                    hdr: lanremote_protocol::VideoFrameHeader,
                    payload: Vec<u8>,
                }
                // MediaCodec already buffers several input frames internally; keep Android's queue tighter.
                #[cfg(target_os = "android")]
                const MAX_PENDING_DEC_FRAMES: usize = 6;
                #[cfg(not(target_os = "android"))]
                const MAX_PENDING_DEC_FRAMES: usize = 10;
                const KF_DEBOUNCE_MS: u64 = 250;
                struct DecodeQueueState {
                    q: std::collections::VecDeque<DecodeJob>,
                    waiting_for_kf: bool,
                }
                struct DecodeQueue {
                    inner: std::sync::Mutex<DecodeQueueState>,
                    cv: std::sync::Condvar,
                    closed: AtomicBool,
                }
                impl DecodeQueue {
                    fn new() -> Self {
                        Self {
                            inner: std::sync::Mutex::new(DecodeQueueState {
                                q: std::collections::VecDeque::with_capacity(MAX_PENDING_DEC_FRAMES),
                                waiting_for_kf: false,
                            }),
                            cv: std::sync::Condvar::new(),
                            closed: AtomicBool::new(false),
                        }
                    }
                    /// Returns (dropped_count, need_keyframe). Never drops keyframes or feeds orphaned P-frames.
                    fn push(&self, job: DecodeJob) -> (u64, bool) {
                        if self.closed.load(Ordering::Acquire) {
                            return (0, false);
                        }
                        let mut st = match self.inner.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        let res = if job.hdr.is_keyframe {
                            let dropped = st.q.len() as u64;
                            st.q.clear();
                            st.waiting_for_kf = false;
                            st.q.push_back(job);
                            (dropped, false)
                        } else if st.waiting_for_kf {
                            (1, true)
                        } else if st.q.len() >= MAX_PENDING_DEC_FRAMES {
                            let dropped = st.q.len() as u64 + 1;
                            st.q.clear();
                            st.waiting_for_kf = true;
                            (dropped, true)
                        } else {
                            st.q.push_back(job);
                            (0, false)
                        };
                        self.cv.notify_one();
                        res
                    }
                    fn pop(&self, min_gop: &AtomicU64) -> Option<(DecodeJob, u64)> {
                        let mut st = match self.inner.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        loop {
                            let cur_gop = min_gop.load(Ordering::Acquire);
                            let before = st.q.len();
                            st.q.retain(|j| j.gop >= cur_gop);
                            let dropped = before.saturating_sub(st.q.len()) as u64;
                            if let Some(job) = st.q.pop_front() {
                                return Some((job, dropped));
                            }
                            if self.closed.load(Ordering::Acquire) {
                                return None;
                            }
                            st = match self.cv.wait(st) {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        }
                    }
                    fn close(&self) {
                        let _g = match self.inner.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        self.closed.store(true, Ordering::Release);
                        self.cv.notify_all();
                    }
                }
                let dec_queue = Arc::new(DecodeQueue::new());
                let last_kf_req_ms = Arc::new(AtomicU64::new(0));
            let dec_latest_gop = Arc::clone(&latest_gop);
            let dec_plat = Arc::clone(&vid_plat);
            let dec_slot = Arc::clone(&vid_slot);
            let dec_seq = Arc::clone(&vid_seq);
            let dec_tel = Arc::clone(&vid_tel);
            let dec_frames = Arc::clone(&frames_acc);
            let dec_drops = Arc::clone(&dec_drops_acc);
            let dec_wake = on_frame_wake.clone();
            let dec_q_worker = Arc::clone(&dec_queue);
            let dec_kf_tx = vid_kf_tx.clone();
            let dec_last_kf_ms = Arc::clone(&last_kf_req_ms);
            let dec_kf_reqs = Arc::clone(&kf_reqs_acc);
            let _ = std::thread::Builder::new()
                .name("lanremote-video-dec".into())
                .spawn(move || {
                    let mut decoder_slot: Option<(VideoCodec, Box<dyn VideoDecoder>)> = None;
                    while let Some((job, dropped)) = dec_q_worker.pop(&dec_latest_gop) {
                        if dropped > 0 {
                            dec_drops.fetch_add(dropped, Ordering::Relaxed);
                        }
                        let t0 = Instant::now();
                        let need_new = decoder_slot
                            .as_ref()
                            .map(|(c, _)| *c != job.hdr.codec)
                            .unwrap_or(true);
                        if need_new {
                            match dec_plat.create_decoder(job.hdr.codec, gpu_pref) {
                                Ok(d) => decoder_slot = Some((job.hdr.codec, d)),
                                Err(e) => {
                                    tracing::warn!("decoder init failed: {e}");
                                    continue;
                                }
                            }
                        }
                        let decoded = if let Some((_, dec)) = decoder_slot.as_mut() {
                            let res = dec.decode(
                                job.hdr.codec,
                                job.hdr.width as u32,
                                job.hdr.height as u32,
                                job.hdr.pts_us,
                                &job.payload,
                            );
                            // Query decoder_name() after decode() so lazy-initialized MFTs report their real name on frame #1.
                            let dname = dec.decoder_name();
                            res.map(|opt| (opt, dname))
                        } else {
                            Ok((None, ""))
                        };
                        let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        match decoded {
                            Ok((Some(frame), dname)) => {
                                dec_frames.fetch_add(1, Ordering::Relaxed);
                                let w = frame.width;
                                let h = frame.height;
                                let cname: &str = if frame.is_zero_copy() {
                                    match frame.codec {
                                        VideoCodec::H265AnnexB => "HW H.265 (零拷贝)",
                                        _ => "HW H.264 (零拷贝)",
                                    }
                                } else if !dname.is_empty() {
                                    dname
                                } else {
                                    frame.codec.display_name()
                                };
                                *dec_slot.lock() = Some(frame);
                                dec_seq.fetch_add(1, Ordering::Release);
                                // Wake UI immediately before acquiring telemetry write lock.
                                if let Some(cb) = &dec_wake {
                                    cb();
                                }
                                {
                                    let mut t = dec_tel.write();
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
                                    if t.codec_name != cname {
                                        t.codec_name = cname.to_string();
                                    }
                                    t.frames_received += 1;
                                }
                            }
                            Ok((None, _)) => {
                                if job.gop <= 3 && job.uni_frame <= 3 {
                                    tracing::warn!(
                                        "decoder returned Ok(None) on gop#{} frame#{}",
                                        job.gop,
                                        job.uni_frame
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "decoder error on gop#{} frame#{}: {e}",
                                    job.gop,
                                    job.uni_frame
                                );
                                let now_ms = session_start.elapsed().as_millis() as u64;
                                if now_ms >= 200 {
                                    let prev = dec_last_kf_ms.load(Ordering::Relaxed);
                                    if (prev == 0 || now_ms.saturating_sub(prev) >= KF_DEBOUNCE_MS)
                                        && dec_last_kf_ms
                                            .compare_exchange(
                                                prev,
                                                now_ms.max(1),
                                                Ordering::Relaxed,
                                                Ordering::Relaxed,
                                            )
                                            .is_ok()
                                    {
                                        dec_kf_reqs.fetch_add(1, Ordering::Relaxed);
                                        let _ = dec_kf_tx.send(ControlMessage::RequestKeyFrame);
                                    }
                                }
                            }
                        }
                    }
                });

            let (gop_tx, gop_rx) = watch::channel(0u64);
            while vid_conn_flag.load(Ordering::Relaxed) {
                let Ok(mut uni) = vid_conn.accept_uni().await else {
                    break;
                };
                let latest_gop_ref = Arc::clone(&latest_gop);
                let gop_tx_ref = gop_tx.clone();
                let mut rx_watch = gop_rx.clone();
                let b_acc = Arc::clone(&bytes_acc);
                let g_acc = Arc::clone(&gops_acc);
                let d_acc = Arc::clone(&dec_drops_acc);
                let k_acc = Arc::clone(&kf_reqs_acc);
                let gop_last_kf_ms = Arc::clone(&last_kf_req_ms);
                let q_job = Arc::clone(&dec_queue);
                let kf_tx = vid_kf_tx.clone();
                let gop_child = tokio::spawn(async move {
                    let Ok(Ok(kind_b)) =
                        tokio::time::timeout(Duration::from_secs(5), uni.read_u8()).await
                    else {
                        return;
                    };
                    if StreamKind::from_byte(kind_b).ok() != Some(StreamKind::VideoGop) {
                        return;
                    }
                    let my_gop = uni.id().index() + 1;
                    if my_gop <= latest_gop_ref.load(Ordering::Acquire) {
                        let _ = uni.stop(0u32.into());
                        return;
                    }
                    let mut promoted = false;
                    let mut uni_frames = 0u64;
                    loop {
                        if *rx_watch.borrow() > my_gop {
                            let _ = uni.stop(0u32.into());
                            break;
                        }
                        // Only wake the cancel branch when a *newer* GOP arrives;
                        // read_video_frame is not cancel-safe so we must always break when cancelled.
                        let read_res = tokio::select! {
                            _ = rx_watch.wait_for(|&g| g > my_gop) => {
                                let _ = uni.stop(0u32.into());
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
                        // Promote this GOP only after its first frame finishes reading so the
                        // previous GOP keeps playing smoothly during large IDR transfers.
                        if !promoted {
                            let prev_gop = latest_gop_ref.fetch_max(my_gop, Ordering::AcqRel);
                            if my_gop <= prev_gop {
                                let _ = uni.stop(0u32.into());
                                break;
                            }
                            promoted = true;
                            g_acc.fetch_add(1, Ordering::Relaxed);
                            let _ = gop_tx_ref.send(my_gop);
                        }
                        uni_frames += 1;
                        if uni_frames == 1 && my_gop <= 3 {
                            tracing::info!(
                                "video gop#{my_gop} first pkt: codec={:?} {}x{} kf={} len={}",
                                hdr.codec, hdr.width, hdr.height, hdr.is_keyframe, payload.len()
                            );
                        }
                        b_acc.fetch_add(payload.len() as u64, Ordering::Relaxed);
                        let (dropped, need_kf) = q_job.push(DecodeJob {
                            gop: my_gop,
                            uni_frame: uni_frames,
                            hdr,
                            payload,
                        });
                        if dropped > 0 {
                            d_acc.fetch_add(dropped, Ordering::Relaxed);
                        }
                        if need_kf {
                            let now_ms = session_start.elapsed().as_millis() as u64;
                            // Allow decoder MFT cold-start without triggering a startup IDR storm.
                            if now_ms >= 500 {
                                let prev = gop_last_kf_ms.load(Ordering::Relaxed);
                                if (prev == 0 || now_ms.saturating_sub(prev) >= KF_DEBOUNCE_MS)
                                    && gop_last_kf_ms
                                        .compare_exchange(
                                            prev,
                                            now_ms.max(1),
                                            Ordering::Relaxed,
                                            Ordering::Relaxed,
                                        )
                                        .is_ok()
                                {
                                    k_acc.fetch_add(1, Ordering::Relaxed);
                                    let _ = kf_tx.send(ControlMessage::RequestKeyFrame);
                                }
                            }
                        }
                    }
                });
                let _ = &mut gop_id;
                push_client_task(&vid_tasks, gop_child);
            }
            dec_queue.close();
        }));

        // Incoming file transfer streams (only explicitly requested clipboard file pulls allowed)
        let ft_conn = conn.clone();
        let ft_dir = receive_dir.clone();
        let ft_plat = Arc::clone(&platform);
        let ft_clip = Arc::clone(&clip_sync);
        let ft_xfer = xfer_tx.clone();
        let ft_ev = event_tx.clone();
        let ft_flag = Arc::clone(&connected);
        let ft_allowed = Arc::clone(&approved_transfers);
        let ft_tasks = Arc::clone(&tasks);
        let auto_limit_bytes = clipboard_auto_sync_mb.saturating_mul(1024 * 1024);
        let max_receive_bytes = auto_limit_bytes.max(DEFAULT_MAX_TRANSFER_BYTES);
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                while ft_flag.load(Ordering::Relaxed) {
                    let Ok((send, mut recv)) = ft_conn.accept_bi().await else {
                        break;
                    };
                    let dir = ft_dir.clone();
                    let plat = Arc::clone(&ft_plat);
                    let clip = Arc::clone(&ft_clip);
                    let ptx = ft_xfer.clone();
                    let ev = ft_ev.clone();
                    let allowed = Arc::clone(&ft_allowed);
                    let child = tokio::spawn(async move {
                        let Ok(Ok(b)) =
                            tokio::time::timeout(Duration::from_secs(5), recv.read_u8()).await
                        else {
                            return;
                        };
                        if StreamKind::from_byte(b).ok() != Some(StreamKind::FileTransfer) {
                            return;
                        }
                        let limits = ReceiveLimits {
                            max_entries: DEFAULT_MAX_TRANSFER_ENTRIES,
                            max_total_bytes: max_receive_bytes,
                            allowed_transfer_ids: Some(allowed),
                        };
                        match receive_files_from_stream(send, recv, dir, limits, ptx).await {
                            Ok((_id, roots)) => {
                                if !roots.is_empty() {
                                    let clip_c = Arc::clone(&clip);
                                    let plat_c = Arc::clone(&plat);
                                    let roots_c = roots.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        clip_c.lock().apply_remote_content(
                                            plat_c.clipboard(),
                                            &ClipboardContent::Files(roots_c),
                                        );
                                    })
                                    .await;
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
                    push_client_task(&ft_tasks, child);
                }
            }),
        );

        // Control receive loop
        let conn_for_ctrl = conn.clone();
        let ctrl_tel = Arc::clone(&telemetry);
        let ctrl_ev = event_tx.clone();
        let ctrl_flag = Arc::clone(&connected);
        let ctrl_plat = Arc::clone(&platform);
        let ctrl_clip = Arc::clone(&clip_sync);
        let ctrl_xfer = xfer_tx.clone();
        let ctrl_allowed = Arc::clone(&approved_transfers);
        let ctrl_order = Arc::clone(&approved_order);
        let ctrl_pending_offers = Arc::clone(&pending_offer_sizes);
        let ctrl_tasks = Arc::clone(&tasks);
        push_client_task(
            &tasks,
            tokio::spawn(async move {
                let mut disconnect_reason = "连接已断开".to_string();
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
                                let cc = Arc::clone(&ctrl_clip);
                                let cp = Arc::clone(&ctrl_plat);
                                let _ = tokio::task::spawn_blocking(move || {
                                    cc.lock().apply_remote_content(
                                        cp.clipboard(),
                                        &ClipboardContent::Text(text),
                                    );
                                })
                                .await;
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
                                let cc = Arc::clone(&ctrl_clip);
                                let cp = Arc::clone(&ctrl_plat);
                                let _ = tokio::task::spawn_blocking(move || {
                                    cc.lock().apply_remote_content(
                                        cp.clipboard(),
                                        &ClipboardContent::ImagePng {
                                            width,
                                            height,
                                            png_bytes,
                                        },
                                    );
                                })
                                .await;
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
                                    let cap = total_bytes.min(auto_limit_bytes);
                                    let mut map = ctrl_allowed.lock();
                                    if !map.contains_key(&transfer_id) {
                                        let mut ord = ctrl_order.lock();
                                        ord.push_back(transfer_id.clone());
                                        while ord.len() > MAX_APPROVED_TRANSFERS {
                                            if let Some(old) = ord.pop_front() {
                                                map.remove(&old);
                                            }
                                        }
                                    }
                                    map.insert(transfer_id.clone(), cap);
                                    drop(map);
                                    let _ = writer_tx_copy.send(ControlMessage::Clipboard(
                                        ClipboardMessage::FilePullRequest { transfer_id },
                                    ));
                                    let _ = ctrl_ev.send(ClientEvent::ClipboardNotice(format!(
                                        "正在自动拉取远端剪切板文件 ({} 项)…",
                                        entries.len()
                                    )));
                                } else {
                                    let cap = total_bytes.min(max_receive_bytes);
                                    ctrl_pending_offers.lock().approve(transfer_id.clone(), cap);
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
                                    let child = tokio::spawn(async move {
                                        let _ = send_files_over_quic(c, transfer_id, paths, ptx).await;
                                    });
                                    push_client_task(&ctrl_tasks, child);
                                }
                            }
                            _ => {}
                        },
                        ControlMessage::Goodbye { reason } => {
                            disconnect_reason = reason;
                            break;
                        }
                        _ => {}
                    }
                }
                ctrl_flag.store(false, Ordering::SeqCst);
                let _ = ctrl_ev.send(ClientEvent::Disconnected(disconnect_reason));
            }),
        );

        Ok(Self {
            rt,
            conn,
            endpoint,
            verifier,
            ctrl_out_tx,
            input_out_tx,
            mouse_seq: AtomicU32::new(0),
            latest_frame,
            frame_seq,
            telemetry,
            audio_pkts_acc,
            connected,
            cleaned_up: AtomicBool::new(false),
            receive_dir,
            xfer_tx,
            audio_player,
            audio_enabled,
            approved_transfers,
            approved_order,
            pending_offer_sizes,
            max_receive_bytes,
            tasks,
        })
    }

    pub fn peer_fingerprint(&self) -> Option<String> {
        self.verifier.observed_fingerprint()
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
        let mut t = self.telemetry.read().clone();
        t.audio_packets_received = self.audio_pkts_acc.load(Ordering::Relaxed);
        t
    }

    pub fn receive_dir(&self) -> &PathBuf {
        &self.receive_dir
    }

    pub fn send_input(&self, event: InputEvent) {
        match event {
            InputEvent::MouseMove { norm_x, norm_y } => {
                if self.conn.max_datagram_size().is_some() {
                    let seq = self.mouse_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                    let mut dgram = [0u8; 13];
                    dgram[0] = MOUSE_MOVE_SEQ_DGRAM_TAG;
                    dgram[1..5].copy_from_slice(&seq.to_be_bytes());
                    dgram[5..9].copy_from_slice(&norm_x.to_be_bytes());
                    dgram[9..13].copy_from_slice(&norm_y.to_be_bytes());
                    // Never fall back to reliable control stream when datagrams are supported (avoids HoL stall).
                    let _ = self
                        .conn
                        .send_datagram(bytes::Bytes::copy_from_slice(&dgram));
                    return;
                }
            }
            InputEvent::MouseMoveRelative { dx, dy } => {
                if self.conn.max_datagram_size().is_some() {
                    let mut dgram = [0u8; 9];
                    dgram[0] = MOUSE_REL_DGRAM_TAG;
                    dgram[1..5].copy_from_slice(&dx.to_be_bytes());
                    dgram[5..9].copy_from_slice(&dy.to_be_bytes());
                    let _ = self
                        .conn
                        .send_datagram(bytes::Bytes::copy_from_slice(&dgram));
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
        if self.input_out_tx.send(event.clone()).is_ok() {
            return;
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
        let cap = self
            .pending_offer_sizes
            .lock()
            .take(&transfer_id)
            .unwrap_or(self.max_receive_bytes);
        {
            let mut map = self.approved_transfers.lock();
            if !map.contains_key(&transfer_id) {
                let mut ord = self.approved_order.lock();
                ord.push_back(transfer_id.clone());
                while ord.len() > MAX_APPROVED_TRANSFERS {
                    if let Some(old) = ord.pop_front() {
                        map.remove(&old);
                    }
                }
            }
            map.insert(transfer_id.clone(), cap);
        }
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
        let child = self.rt.spawn(async move {
            if let Err(e) = send_files_over_quic(conn, tid, paths, ptx).await {
                tracing::warn!("client send_files failed: {e}");
            }
        });
        push_client_task(&self.tasks, child);
        transfer_id
    }

    pub fn disconnect(&self) {
        let was_connected = self.connected.swap(false, Ordering::SeqCst);
        if self.cleaned_up.swap(true, Ordering::SeqCst) {
            return;
        }
        if was_connected {
            let _ = self.ctrl_out_tx.send(ControlMessage::Goodbye {
                reason: "控制端主动断开".into(),
            });
        }
        // Always abort background tasks and close QUIC resources even after server-initiated disconnect.
        for h in self.tasks.lock().drain(..) {
            h.abort();
        }
        self.conn.close(0u32.into(), b"client disconnect");
        self.endpoint.close(0u32.into(), b"client disconnect");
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
