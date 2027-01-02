use crate::auth::{AuthManager, PendingApproval};
use crate::clipboard_sync::ClipboardSyncState;
use crate::config::AppConfig;
use crate::discovery::LanDiscovery;
use crate::file_transfer::{
    receive_files_from_stream, send_files_over_quic, ReceiveLimits, TransferProgress,
};
use crate::tls::TlsIdentity;
use anyhow::{Context, Result};
use lanremote_platform::{
    AudioCapture, CapturePipeline, ClipboardContent, DisconnectHotkey, DisconnectHotkeyGuard,
    EncodedPacket, PlatformBackend, PrivacyStatus,
};
use lanremote_protocol::{
    pack_audio_datagram, read_frame, read_frame_with_limit, sanitize_resolution, write_frame,
    AuthFailureReason, ClipboardMessage, ControlMessage, GamepadState, HostInfo,
    InputEvent, KeyEvent, Modifiers, MouseButton, ResolutionMode, StreamKind, VideoFrameHeader,
    DGRAM_TAG_MOUSE_MOVE, DGRAM_TAG_PING, DGRAM_TAG_PONG, GAMEPAD_DGRAM_LEN, GAMEPAD_DGRAM_TAG,
    MOUSE_MOVE_SEQ_DGRAM_TAG, MOUSE_REL_DGRAM_TAG, PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use quinn::{Connection, Endpoint, SendStream};
use rand::RngCore;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot, watch, OwnedMutexGuard, Semaphore};

const MAX_PRE_AUTH_CONNECTIONS: usize = 16;
const PRE_AUTH_FRAME_LIMIT: usize = 4096;
const PRE_AUTH_TIMEOUT: Duration = Duration::from_secs(10);

struct ActiveSessionControl {
    exit_tx: watch::Sender<Option<String>>,
    hotkey_guard: Option<DisconnectHotkeyGuard>,
    ctrl_out_tx: mpsc::WeakUnboundedSender<ControlMessage>,
}

struct HandleConnCtx {
    config: AppConfig,
    platform: Arc<dyn PlatformBackend>,
    auth: Arc<AuthManager>,
    privacy_active: Arc<AtomicBool>,
    session_lock: Arc<tokio::sync::Mutex<()>>,
    active_session: Arc<Mutex<Option<ActiveSessionControl>>>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
}

fn push_tracked_task(tasks: &Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>, handle: tokio::task::JoinHandle<()>) {
    let mut guard = tasks.lock();
    guard.retain(|h| !h.is_finished());
    guard.push(handle);
}

fn input_has_finite_floats(ev: &InputEvent) -> bool {
    match ev {
        InputEvent::MouseMove { norm_x, norm_y } => norm_x.is_finite() && norm_y.is_finite(),
        InputEvent::MouseButton { norm_x, norm_y, .. } => norm_x.is_finite() && norm_y.is_finite(),
        InputEvent::MouseWheel { dx, dy } => dx.is_finite() && dy.is_finite(),
        InputEvent::MouseMoveRelative { dx, dy } => dx.is_finite() && dy.is_finite(),
        InputEvent::Key(_) | InputEvent::MouseButtonRelative { .. } => true,
    }
}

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
    active_session: Arc<Mutex<Option<ActiveSessionControl>>>,
    platform: Arc<dyn PlatformBackend>,
    config: Arc<RwLock<AppConfig>>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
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
        let active_session: Arc<Mutex<Option<ActiveSessionControl>>> = Arc::new(Mutex::new(None));
        let session_lock = Arc::new(tokio::sync::Mutex::new(()));
        let pre_auth_sem = Arc::new(Semaphore::new(MAX_PRE_AUTH_CONNECTIONS));
        let init_hk = normalized_hotkey(&config.disconnect_hotkey);
        platform.set_privacy_hotkey(&init_hk);
        platform.set_privacy_mode(config.privacy_display_mode);
        platform.set_nvenc_config(config.nvenc);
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
        let active_session_accept = Arc::clone(&active_session);
        let session_lock_accept = Arc::clone(&session_lock);
        let ev_accept = event_tx.clone();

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
                        let Ok(permit) = Arc::clone(&pre_auth_sem).try_acquire_owned() else {
                            tracing::warn!("pre-auth connection cap reached; refusing incoming connection");
                            incoming.refuse();
                            continue;
                        };
                        let ctx = HandleConnCtx {
                            config: cfg_clone.read().clone(),
                            platform: Arc::clone(&plat_clone),
                            auth: Arc::clone(&auth_clone),
                            privacy_active: Arc::clone(&priv_flag),
                            session_lock: Arc::clone(&session_lock_accept),
                            active_session: Arc::clone(&active_session_accept),
                            event_tx: ev_accept.clone(),
                        };
                        tokio::spawn(async move {
                            let conn_res = tokio::time::timeout(PRE_AUTH_TIMEOUT, incoming).await;
                            match conn_res {
                                Ok(Ok(conn)) => {
                                    if let Err(e) = handle_connection(conn, ctx, Some(permit)).await {
                                        tracing::info!("host session ended: {e}");
                                    }
                                }
                                Ok(Err(e)) => {
                                    drop(permit);
                                    tracing::warn!("incoming QUIC handshake failed: {e}");
                                }
                                Err(_) => {
                                    drop(permit);
                                    tracing::warn!("incoming QUIC handshake timed out");
                                }
                            }
                        });
                    }
                }
            }
            // Guarantee host cleanup on server shutdown.
            if let Some(ctrl) = active_session_accept.lock().take() {
                drop(ctrl.hotkey_guard);
            }
            let _ = plat_clone.privacy().disable();
            let _ = plat_clone.displays().restore_all_modes();
            ep_clone.close(
                crate::reconnect::APP_CLOSE_HOST_GOODBYE.into(),
                b"host shutdown",
            );
        });

        Ok(Self {
            endpoint,
            local_port,
            fingerprint,
            discovery,
            shutdown_tx,
            privacy_active,
            active_session,
            platform,
            config: cfg_shared,
            event_tx,
        })
    }

    pub fn update_config(&self, config: AppConfig) {
        let new_hk = normalized_hotkey(&config.disconnect_hotkey);
        let new_privacy_mode = config.privacy_display_mode;
        let new_nvenc = config.nvenc;
        *self.config.write() = config;
        self.platform.set_privacy_hotkey(&new_hk);
        self.platform.set_privacy_mode(new_privacy_mode);
        self.platform.set_nvenc_config(new_nvenc);
        // Re-bind active session hotkey atomically under the single session mutex so a
        // concurrent disconnect can never leave an orphaned DisconnectHotkeyGuard behind.
        let mut slot = self.active_session.lock();
        if let Some(ctrl) = slot.as_mut() {
            let exit_tx = ctrl.exit_tx.clone();
            let display = new_hk.display_string();
            ctrl.hotkey_guard = None;
            ctrl.hotkey_guard = self.platform.start_disconnect_hotkey(
                &new_hk,
                Box::new(move || {
                    let _ = exit_tx.send(Some(format!("被控端通过快捷键 {display} 退出控制")));
                }),
            );
            if ctrl.hotkey_guard.is_none() {
                tracing::warn!(
                    "failed to register global disconnect hotkey: {}",
                    new_hk.display_string()
                );
            }
        }
    }

    /// Disable privacy blackout and notify both the host UI and any active remote client.
    pub fn disable_privacy(&self) {
        let st = self.platform.privacy().disable().unwrap_or_default();
        self.privacy_active.store(st.active, Ordering::SeqCst);
        let _ = self.event_tx.send(HostEvent::PrivacyChanged(st));
        if let Some(tx) = self
            .active_session
            .lock()
            .as_ref()
            .and_then(|ctrl| ctrl.ctrl_out_tx.upgrade())
        {
            let _ = tx.send(ControlMessage::PrivacyStateChanged {
                enabled: st.active,
                brightness_dimmed: st.brightness_dimmed,
                curtain_active: st.curtain_active,
            });
        }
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

    /// Disconnect the active remote controller while keeping the host listening.
    pub fn disconnect_client(&self, reason: impl Into<String>) -> bool {
        let tx = self
            .active_session
            .lock()
            .as_ref()
            .map(|ctrl| ctrl.exit_tx.clone());
        if let Some(tx) = tx {
            tx.send(Some(reason.into())).is_ok()
        } else {
            false
        }
    }

    pub fn stop(&self) {
        if let Some(d) = &self.discovery {
            d.unadvertise();
        }
        if let Some(ctrl) = self.active_session.lock().take() {
            let _ = ctrl.exit_tx.send(Some("被控端已停止服务".into()));
            drop(ctrl.hotkey_guard);
        }
        // Close QUIC endpoint with `APP_CLOSE_HOST_GOODBYE` before waking the accept loop via
        // `shutdown_tx` so first-close-wins never races against another worker thread.
        self.endpoint
            .close(crate::reconnect::APP_CLOSE_HOST_GOODBYE.into(), b"stopped");
        let _ = self.shutdown_tx.send(true);
        self.platform.input().release_all();
        self.platform.virtual_gamepad().release_all();
        let _ = self.platform.privacy().disable();
        let _ = self.platform.displays().restore_all_modes();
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
                    if self.held_keys.len() < 128 || self.held_keys.contains_key(&k.logical_key) {
                        self.held_keys
                            .insert(k.logical_key.clone(), (display_id, k.vk_code));
                    }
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
    if !input_has_finite_floats(ev) {
        return;
    }
    if !matches!(
        ev,
        InputEvent::MouseMove { .. }
            | InputEvent::MouseMoveRelative { .. }
            | InputEvent::MouseWheel { .. }
    ) {
        tracker.lock().record(display_id, ev);
    }
    let _ = platform.input().inject(display_id, ev);
}

enum FastInputKind {
    MouseMove { display_id: u32, norm_x: f32, norm_y: f32 },
    MouseMoveRelative { display_id: u32, dx: f32, dy: f32 },
    Gamepad(GamepadState),
}

#[derive(Default)]
struct FastInputPending {
    abs_move: Option<(u32, f32, f32)>,
    rel_move: Option<(u32, f32, f32)>,
    gamepad: Option<GamepadState>,
}

impl FastInputPending {
    fn is_empty(&self) -> bool {
        self.abs_move.is_none() && self.rel_move.is_none() && self.gamepad.is_none()
    }
}

struct MouseMoveCoalescerState {
    pending: std::sync::Mutex<FastInputPending>,
    cv: std::sync::Condvar,
    stopped: AtomicBool,
}

/// Coalesces high-rate MouseMove, MouseMoveRelative (accumulating dx/dy), and Gamepad datagrams
/// onto a dedicated OS thread so synchronous OS injection never stalls QUIC PING/PONG.
struct MouseMoveCoalescer {
    state: Arc<MouseMoveCoalescerState>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl MouseMoveCoalescer {
    fn spawn<F>(mut inject: F) -> Self
    where
        F: FnMut(FastInputKind) + Send + 'static,
    {
        let state = Arc::new(MouseMoveCoalescerState {
            pending: std::sync::Mutex::new(FastInputPending::default()),
            cv: std::sync::Condvar::new(),
            stopped: AtomicBool::new(false),
        });
        let worker_state = Arc::clone(&state);
        let worker = std::thread::Builder::new()
            .name("lanremote-mouse-inj".into())
            .spawn(move || {
                loop {
                    let batch = {
                        let mut slot = match worker_state.pending.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        while slot.is_empty() && !worker_state.stopped.load(Ordering::Acquire) {
                            slot = match worker_state.cv.wait(slot) {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        }
                        if worker_state.stopped.load(Ordering::Acquire) {
                            break;
                        }
                        std::mem::take(&mut *slot)
                    };
                    if let Some((did, nx, ny)) = batch.abs_move {
                        inject(FastInputKind::MouseMove {
                            display_id: did,
                            norm_x: nx,
                            norm_y: ny,
                        });
                    }
                    if let Some((did, dx, dy)) = batch.rel_move {
                        inject(FastInputKind::MouseMoveRelative {
                            display_id: did,
                            dx,
                            dy,
                        });
                    }
                    if let Some(gp) = batch.gamepad {
                        inject(FastInputKind::Gamepad(gp));
                    }
                }
            })
            .ok();
        Self { state, worker }
    }

    fn handle(&self) -> MouseMoveHandle {
        MouseMoveHandle {
            state: Arc::clone(&self.state),
        }
    }

    fn stop(&mut self) {
        {
            let _guard = match self.state.pending.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            self.state.stopped.store(true, Ordering::Release);
            self.state.cv.notify_all();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MouseMoveCoalescer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct MouseMoveHandle {
    state: Arc<MouseMoveCoalescerState>,
}

impl MouseMoveHandle {
    fn push(&self, display_id: u32, norm_x: f32, norm_y: f32) {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return;
        }
        let mut slot = match self.state.pending.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        slot.abs_move = Some((display_id, norm_x, norm_y));
        self.state.cv.notify_one();
    }

    fn push_relative(&self, display_id: u32, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let mut slot = match self.state.pending.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        match &mut slot.rel_move {
            Some((did, acc_x, acc_y)) if *did == display_id => {
                *acc_x += dx;
                *acc_y += dy;
            }
            dst => *dst = Some((display_id, dx, dy)),
        }
        self.state.cv.notify_one();
    }

    fn push_gamepad(&self, state: GamepadState) {
        let mut slot = match self.state.pending.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        slot.gamepad = Some(state);
        self.state.cv.notify_one();
    }
}

/// Single-tier bounded send queue that never drops keyframes and gates P-frames after overflow
/// until a fresh keyframe arrives (preventing reference-broken GOPs on the decoder).
struct VideoSendQueueState {
    q: std::collections::VecDeque<(Instant, EncodedPacket)>,
    waiting_for_kf: bool,
}

struct VideoSendQueue {
    inner: Mutex<VideoSendQueueState>,
    notify: tokio::sync::Notify,
    closed: AtomicBool,
    drops: AtomicU64,
}

impl VideoSendQueue {
    const MAX_FRAMES: usize = 8;

    fn new() -> Self {
        Self {
            inner: Mutex::new(VideoSendQueueState {
                q: std::collections::VecDeque::with_capacity(Self::MAX_FRAMES),
                waiting_for_kf: false,
            }),
            notify: tokio::sync::Notify::new(),
            closed: AtomicBool::new(false),
            drops: AtomicU64::new(0),
        }
    }

    /// Returns `true` when P-frames were dropped and the caller should request a keyframe.
    fn push(&self, pkt: EncodedPacket) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let need_kf = {
            let mut st = self.inner.lock();
            if pkt.is_keyframe {
                if !st.q.is_empty() {
                    self.drops.fetch_add(st.q.len() as u64, Ordering::Relaxed);
                    st.q.clear();
                }
                st.waiting_for_kf = false;
                st.q.push_back((Instant::now(), pkt));
                false
            } else if st.waiting_for_kf {
                self.drops.fetch_add(1, Ordering::Relaxed);
                true
            } else if st.q.len() >= Self::MAX_FRAMES {
                self.drops.fetch_add(st.q.len() as u64 + 1, Ordering::Relaxed);
                st.q.clear();
                st.waiting_for_kf = true;
                true
            } else {
                st.q.push_back((Instant::now(), pkt));
                false
            }
        };
        self.notify.notify_one();
        need_kf
    }

    async fn pop(&self) -> Option<(Instant, EncodedPacket)> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(item) = self.inner.lock().q.pop_front() {
                return Some(item);
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            notified.await;
        }
    }

    fn take_drops(&self) -> u64 {
        self.drops.swap(0, Ordering::Relaxed)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// RAII guard guaranteeing privacy blackout, held inputs, gamepads, and display modes
/// always restore to pre-connection state on disconnect, error, or panic.
struct SessionCleanupGuard {
    conn: Connection,
    platform: Arc<dyn PlatformBackend>,
    privacy_active: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
    input_tracker: Arc<Mutex<SessionInputTracker>>,
    mouse_coalescer: MouseMoveCoalescer,
    disconnect_notified: Arc<AtomicBool>,
    task_handles: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    active_session: Arc<Mutex<Option<ActiveSessionControl>>>,
    session_exit_tx: watch::Sender<Option<String>>,
    _session_lock_guard: OwnedMutexGuard<()>,
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        let close_code = if self.session_exit_tx.borrow().is_some() {
            crate::reconnect::APP_CLOSE_HOST_GOODBYE
        } else {
            0u32
        };
        self.conn.close(close_code.into(), b"session ended");
        let guard_to_drop = {
            let mut slot = self.active_session.lock();
            if slot
                .as_ref()
                .is_some_and(|ctrl| ctrl.exit_tx.same_channel(&self.session_exit_tx))
            {
                slot.take().and_then(|ctrl| ctrl.hotkey_guard)
            } else {
                None
            }
        };
        drop(guard_to_drop);
        for h in self.task_handles.lock().drain(..) {
            h.abort();
        }
        self.mouse_coalescer.stop();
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

fn normalized_hotkey(hk: &DisconnectHotkey) -> DisconnectHotkey {
    if hk.is_valid() {
        hk.clone()
    } else {
        DisconnectHotkey::default()
    }
}

async fn handle_connection(
    conn: Connection,
    ctx: HandleConnCtx,
    pre_auth_permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Result<()> {
    let HandleConnCtx {
        config,
        platform,
        auth,
        privacy_active,
        session_lock,
        active_session,
        event_tx,
    } = ctx;
    let remote_addr = conn.remote_address();
    let (mut ctrl_send, mut ctrl_recv) = tokio::time::timeout(PRE_AUTH_TIMEOUT, conn.accept_bi())
        .await
        .context("timed out waiting for control stream")?
        .context("failed to accept control stream")?;
    let kind = StreamKind::from_byte(
        tokio::time::timeout(PRE_AUTH_TIMEOUT, ctrl_recv.read_u8())
            .await
            .context("timed out reading stream kind")??,
    )?;
    if kind != StreamKind::Control {
        anyhow::bail!("expected Control stream first, got {:?}", kind);
    }

    // 1. Auth handshake (bounded frame size and timeouts prevent pre-auth DoS).
    let hello: ControlMessage = tokio::time::timeout(
        PRE_AUTH_TIMEOUT,
        read_frame_with_limit(&mut ctrl_recv, PRE_AUTH_FRAME_LIMIT),
    )
    .await
    .context("timed out waiting for AuthHello")??;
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
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    write_frame(
        &mut ctrl_send,
        &ControlMessage::AuthChallenge {
            nonce,
            capabilities: auth.capabilities(),
            host_name: config.device_name.clone(),
        },
    )
    .await?;

    let submit: ControlMessage = tokio::time::timeout(
        PRE_AUTH_TIMEOUT,
        read_frame_with_limit(&mut ctrl_recv, PRE_AUTH_FRAME_LIMIT),
    )
    .await
    .context("timed out waiting for AuthSubmit")??;
    let creds = match submit {
        ControlMessage::AuthSubmit { credentials } => credentials,
        _ => anyhow::bail!("expected AuthSubmit"),
    };

    match auth.verify_credentials_async(remote_addr.ip(), creds).await {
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
        }
        Err(reason) => {
            send_auth_failure_and_drain(&conn, &mut ctrl_send, reason.clone()).await;
            anyhow::bail!("auth failed: {:?}", reason);
        }
    }
    drop(pre_auth_permit);

    // Enforce a single active host session: gracefully preempt any existing session and wait
    // until its SessionCleanupGuard completes before starting the new session.
    // Poll preemption in short steps so a concurrent auth completing before active_session
    // publication is still signaled reliably.
    let preempt_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let session_lock_guard = loop {
        if let Some(prev) = active_session.lock().as_ref() {
            let _ = prev
                .exit_tx
                .send(Some("已被新的控制端连接接管".into()));
        }
        if let Ok(g) = Arc::clone(&session_lock).try_lock_owned() {
            break g;
        }
        let now = tokio::time::Instant::now();
        if now >= preempt_deadline {
            send_auth_failure_and_drain(
                &conn,
                &mut ctrl_send,
                AuthFailureReason::InternalError("previous session still closing".into()),
            )
            .await;
            anyhow::bail!("timed out waiting for previous session to tear down");
        }
        let wait = (preempt_deadline - now).min(Duration::from_millis(50));
        match tokio::time::timeout(wait, Arc::clone(&session_lock).lock_owned()).await {
            Ok(g) => break g,
            Err(_) => continue,
        }
    };

    tokio::time::timeout(
        Duration::from_secs(5),
        write_frame(
            &mut ctrl_send,
            &ControlMessage::AuthResult {
                ok: true,
                reason: None,
            },
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out sending AuthResult"))??;

    // 2. Session established — install RAII cleanup guard!
    let input_tracker = Arc::new(Mutex::new(SessionInputTracker::default()));
    let disconnect_notified = Arc::new(AtomicBool::new(false));
    let task_handles = Arc::new(Mutex::new(Vec::<tokio::task::JoinHandle<()>>::new()));
    let (session_exit_tx, mut session_exit_rx) = watch::channel::<Option<String>>(None);
    let hotkey = normalized_hotkey(&config.disconnect_hotkey);
    platform.set_privacy_hotkey(&hotkey);
    platform.set_privacy_mode(config.privacy_display_mode);
    platform.set_nvenc_config(config.nvenc);
    let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::unbounded_channel::<ControlMessage>();
    {
        let stale_guard = {
            let mut slot = active_session.lock();
            slot.take().and_then(|old| old.hotkey_guard)
        };
        drop(stale_guard);
        let exit_tx_hk = session_exit_tx.clone();
        let display = hotkey.display_string();
        let hk_guard = platform.start_disconnect_hotkey(
            &hotkey,
            Box::new(move || {
                let _ = exit_tx_hk.send(Some(format!("被控端通过快捷键 {display} 退出控制")));
            }),
        );
        if hk_guard.is_none() {
            tracing::warn!(
                "failed to register global disconnect hotkey: {}",
                hotkey.display_string()
            );
        }
        *active_session.lock() = Some(ActiveSessionControl {
            exit_tx: session_exit_tx.clone(),
            hotkey_guard: hk_guard,
            ctrl_out_tx: ctrl_out_tx.downgrade(),
        });
    }
    let mouse_coalescer = {
        let plat_m = Arc::clone(&platform);
        MouseMoveCoalescer::spawn(move |kind| match kind {
            FastInputKind::MouseMove {
                display_id,
                norm_x,
                norm_y,
            } => {
                let _ = plat_m
                    .input()
                    .inject(display_id, &InputEvent::MouseMove { norm_x, norm_y });
            }
            FastInputKind::MouseMoveRelative { display_id, dx, dy } => {
                let _ = plat_m
                    .input()
                    .inject(display_id, &InputEvent::MouseMoveRelative { dx, dy });
            }
            FastInputKind::Gamepad(st) => {
                let _ = plat_m.virtual_gamepad().update(&st);
            }
        })
    };
    let mouse_move_handle = mouse_coalescer.handle();
    let _cleanup_guard = SessionCleanupGuard {
        conn: conn.clone(),
        platform: Arc::clone(&platform),
        privacy_active: Arc::clone(&privacy_active),
        event_tx: event_tx.clone(),
        input_tracker: Arc::clone(&input_tracker),
        mouse_coalescer,
        disconnect_notified: Arc::clone(&disconnect_notified),
        task_handles: Arc::clone(&task_handles),
        active_session: Arc::clone(&active_session),
        session_exit_tx: session_exit_tx.clone(),
        _session_lock_guard: session_lock_guard,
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
    let (mut native_w, mut native_h) = active_display
        .as_ref()
        .map(|d| (d.width, d.height))
        .unwrap_or((1280, 720));
    let (max_w, max_h) = max_4k_bounds_for(native_w, native_h);
    let (mut active_w, mut active_h) = fit_aspect_preserving(native_w, native_h, max_w, max_h, false);

    // Outbound control writer task
    let _ = ctrl_send.set_priority(50);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = ctrl_out_rx.recv().await {
            match write_frame(&mut ctrl_send, &msg).await {
                Ok(()) => {}
                Err(lanremote_protocol::ProtocolError::FrameTooLarge { len, max }) => {
                    tracing::warn!("dropping oversized outbound control frame ({len} > {max})");
                    continue;
                }
                Err(_) => break,
            }
        }
    });

    // Optionally enable privacy blackout automatically on connect
    if config.auto_privacy_on_connect {
        let ctrl_tx_em = ctrl_out_tx.downgrade();
        let ev_em = event_tx.clone();
        let pf_em = Arc::clone(&privacy_active);
        let exit_tx_em = session_exit_tx.clone();
        if let Ok(st) = platform.privacy().enable(
            active_display_id,
            true,
            Box::new(move || {
                pf_em.store(false, Ordering::SeqCst);
                let st = PrivacyStatus::default();
                let _ = ev_em.send(HostEvent::PrivacyChanged(st));
                if let Some(tx) = ctrl_tx_em.upgrade() {
                    let _ = tx.send(ControlMessage::PrivacyStateChanged {
                        enabled: false,
                        brightness_dimmed: false,
                        curtain_active: false,
                    });
                }
                let _ = exit_tx_em.send(Some("被控端已退出控制".into()));
            }),
        ) {
            privacy_active.store(st.active, Ordering::SeqCst);
            let _ = event_tx.send(HostEvent::PrivacyChanged(st));
        }
    }

    // Single-tier IDR-preserving video send queue (cap=4 frames / 50 ms max age).
    let pkt_queue = Arc::new(VideoSendQueue::new());
    let cap_pkt_queue = Arc::clone(&pkt_queue);
    let (kf_req_tx, mut kf_req_rx) = mpsc::unbounded_channel::<()>();
    let cap_kf_req_tx = kf_req_tx.clone();
    let kf_debounce_start = std::time::Instant::now();
    let last_kf_req_ms = Arc::new(AtomicU64::new(0));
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
            if cap_pkt_queue.push(pkt) {
                let now_ms = kf_debounce_start.elapsed().as_millis() as u64;
                let prev = last_kf_req_ms.load(Ordering::Relaxed);
                if prev == 0 || now_ms.saturating_sub(prev) >= 200 {
                    last_kf_req_ms.store(now_ms.max(1), Ordering::Relaxed);
                    let _ = cap_kf_req_tx.send(());
                }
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
    let mut audio_capture: Option<Box<dyn AudioCapture>> = if capture.is_some() {
        let audio_conn = conn.clone();
        let audio_flag = Arc::clone(&audio_enabled);
        let audio_seq = Arc::new(AtomicU32::new(0));
        match platform.start_audio_capture(Box::new(move |pcm| {
            if !audio_flag.load(Ordering::Relaxed) {
                return;
            }
            let max_dgram = audio_conn.max_datagram_size().unwrap_or(1150);
            let seq = audio_seq.fetch_add(1, Ordering::Relaxed);
            let payload = pack_audio_datagram(seq, pcm, max_dgram);
            let _ = audio_conn.send_datagram(bytes::Bytes::from(payload));
        })) {
            Ok(cap) => Some(cap),
            Err(e) => {
                tracing::warn!("音频采集未启动: {e}");
                None
            }
        }
    } else {
        None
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
    let mouse_dgrams_acc = Arc::new(AtomicU64::new(0));
    let video_conn = conn.clone();
    let video_kf_tx = kf_req_tx.clone();
    let video_mouse_acc = Arc::clone(&mouse_dgrams_acc);
    let video_pkt_queue = Arc::clone(&pkt_queue);
    let video_task = tokio::spawn(video_sender_loop(
        video_conn,
        video_pkt_queue,
        video_kf_tx,
        video_mouse_acc,
    ));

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
    let uni_input_tasks = Arc::clone(&task_handles);
    let uni_input_task = tokio::spawn(async move {
        while let Ok(mut uni) = uni_input_conn.accept_uni().await {
            let plat = Arc::clone(&uni_input_plat);
            let did_ref = Arc::clone(&uni_input_did);
            let trk = Arc::clone(&uni_input_tracker);
            let child = tokio::spawn(async move {
                let Ok(Ok(kind_b)) =
                    tokio::time::timeout(Duration::from_secs(5), uni.read_u8()).await
                else {
                    return;
                };
                if StreamKind::from_byte(kind_b).ok() != Some(StreamKind::Input) {
                    return;
                }
                while let Ok(ev) = read_frame::<_, InputEvent>(&mut uni).await {
                    let did = did_ref.load(Ordering::Relaxed) as u32;
                    inject_tracked(&plat, &trk, did, &ev);
                }
            });
            push_tracked_task(&uni_input_tasks, child);
        }
    });

    let dgram_mouse_acc = Arc::clone(&mouse_dgrams_acc);
    let dgram_mouse_tx = mouse_move_handle;
    let dgram_task = tokio::spawn(async move {
        let mut last_mouse_seq: Option<u32> = None;
        while let Ok(pkt) = dgram_conn.read_datagram().await {
            if pkt.len() == 9 && pkt[0] == DGRAM_TAG_PING {
                let mut pong = [0u8; 9];
                pong[0] = DGRAM_TAG_PONG;
                pong[1..9].copy_from_slice(&pkt[1..9]);
                let _ = dgram_conn.send_datagram(bytes::Bytes::copy_from_slice(&pong));
            } else if pkt.len() == 13 && pkt[0] == MOUSE_MOVE_SEQ_DGRAM_TAG {
                dgram_mouse_acc.fetch_add(1, Ordering::Relaxed);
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
                dgram_mouse_tx.push(did, nx, ny);
            } else if pkt.len() == 9 && pkt[0] == DGRAM_TAG_MOUSE_MOVE {
                let nx = f32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let ny = f32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
                let did = dgram_did_rx.load(Ordering::Relaxed) as u32;
                dgram_mouse_tx.push(did, nx, ny);
            } else if pkt.len() == 9 && pkt[0] == MOUSE_REL_DGRAM_TAG {
                let dx = f32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let dy = f32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
                let did = dgram_did_rx.load(Ordering::Relaxed) as u32;
                dgram_mouse_tx.push_relative(did, dx, dy);
            } else if pkt.len() == GAMEPAD_DGRAM_LEN && pkt[0] == GAMEPAD_DGRAM_TAG {
                if let Some(st) = GamepadState::from_datagram(&pkt) {
                    dgram_mouse_tx.push_gamepad(st);
                }
            }
        }
    });
    let _ = dgram_plat;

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
    let ft_tasks = Arc::clone(&task_handles);
    let ft_task = tokio::spawn(async move {
        let ft_sem = Arc::new(tokio::sync::Semaphore::new(8));
        while let Ok((send, mut recv)) = ft_conn.accept_bi().await {
            let Ok(permit) = Arc::clone(&ft_sem).try_acquire_owned() else {
                tracing::warn!("host file transfer concurrency limit reached, dropping stream");
                continue;
            };
            let dir = recv_dir.clone();
            let plat = Arc::clone(&ft_plat);
            let clip = Arc::clone(&ft_clip);
            let ptx = ft_xfer.clone();
            let ev = ft_ev.clone();
            let child = tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(b)) =
                    tokio::time::timeout(Duration::from_secs(5), recv.read_u8()).await
                else {
                    return;
                };
                if StreamKind::from_byte(b).ok() != Some(StreamKind::FileTransfer) {
                    return;
                }
                match receive_files_from_stream(send, recv, dir, ReceiveLimits::default(), ptx)
                    .await
                {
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
            push_tracked_task(&ft_tasks, child);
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
    let mut last_client_kf_req = Instant::now() - Duration::from_secs(1);
    let mut active_bitrate = config.default_bitrate_kbps;
    let mut active_codec = config.video_codec;
    let mut active_show_cursor: Option<bool> = None;
    let mut host_initiated_exit = false;
    let mut writer_task = Some(writer_task);
    // Sequential worker so large remote clipboard PNG writes never stall kf_req_rx or control loop.
    let (clip_apply_tx, mut clip_apply_rx) = mpsc::channel::<(ClipboardContent, &'static str)>(4);
    {
        let clip_c = Arc::clone(&clip_sync);
        let plat_c = Arc::clone(&platform);
        let ev_c = event_tx.clone();
        let clip_worker = tokio::spawn(async move {
            while let Some((content, notice)) = clip_apply_rx.recv().await {
                let cs = Arc::clone(&clip_c);
                let pl = Arc::clone(&plat_c);
                let _ = tokio::task::spawn_blocking(move || {
                    cs.lock().apply_remote_content(pl.clipboard(), &content);
                })
                .await;
                let _ = ev_c.send(HostEvent::ClipboardNotice(notice.into()));
            }
        });
        push_tracked_task(&task_handles, clip_worker);
    }
    loop {
        let msg = tokio::select! {
            m = ctrl_in_rx.recv() => {
                match m {
                    Some(msg) => msg,
                    None => break,
                }
            }
            changed = session_exit_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                if let Some(reason) = session_exit_rx.borrow().clone() {
                    let _ = ctrl_out_tx.send(ControlMessage::Goodbye {
                        reason: reason.clone(),
                    });
                    disconnect_notified.store(true, Ordering::SeqCst);
                    let _ = event_tx.send(HostEvent::ClientDisconnected { reason });
                    host_initiated_exit = true;
                    break;
                }
                continue;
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
                if active_show_cursor != Some(show) {
                    active_show_cursor = Some(show);
                    if let Some(cap) = capture.as_mut() {
                        cap.set_show_cursor(show);
                    }
                }
            }
            ControlMessage::SetCodec { codec } => {
                if codec != active_codec {
                    active_codec = codec;
                    if let Some(cap) = capture.as_mut() {
                        let _ = cap.set_codec(codec);
                    }
                }
            }
            ControlMessage::SetResolution(req) => {
                let mut mode_changed = false;
                let (next_w, next_h) = match req.mode {
                    ResolutionMode::Native => {
                        mode_changed = platform.displays().restore_mode(active_display_id).is_ok();
                        let (nw, nh) =
                            current_display_size(&platform, active_display_id, (native_w, native_h));
                        let (max_w, max_h) = max_4k_bounds_for(nw, nh);
                        fit_aspect_preserving(nw, nh, max_w, max_h, false)
                    }
                    #[allow(deprecated)]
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
                        let (max_w, max_h) = max_4k_bounds_for(width, height);
                        let (sw, sh) = fit_aspect_preserving(width, height, max_w, max_h, false);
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
                            let (cmax_w, cmax_h) = max_4k_bounds_for(cur_dw, cur_dh);
                            fit_aspect_preserving(cur_dw, cur_dh, cmax_w, cmax_h, false)
                        } else {
                            fit_aspect_preserving(cur_dw, cur_dh, sw, sh, false)
                        }
                    }
                };
                active_w = next_w;
                active_h = next_h;
                tracing::info!(
                    "host SetResolution: req={:?} -> {}x{} mode_changed={}",
                    req.mode,
                    active_w,
                    active_h,
                    mode_changed
                );
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    if let Err(e) = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded) {
                        tracing::warn!("host capture reconfigure failed ({active_w}x{active_h}): {e}");
                    }
                }
                let _ = ctrl_out_tx.send(ControlMessage::ResolutionApplied {
                    width: active_w,
                    height: active_h,
                    host_mode_changed: mode_changed,
                });
            }
            ControlMessage::SelectDisplay { display_id } => {
                let valid = platform
                    .displays()
                    .list_displays()
                    .ok()
                    .and_then(|ds| ds.into_iter().find(|d| d.id == display_id));
                let Some(desc) = valid else {
                    tracing::warn!("ignoring SelectDisplay for unknown display_id={display_id}");
                    continue;
                };
                active_display_id = desc.id;
                native_w = desc.width;
                native_h = desc.height;
                let (max_w, max_h) = max_4k_bounds_for(native_w, native_h);
                let (sw, sh) = fit_aspect_preserving(native_w, native_h, max_w, max_h, false);
                active_w = sw;
                active_h = sh;
                dgram_display_id.store(active_display_id as u64, Ordering::Relaxed);
                if let Some(cap) = capture.as_mut() {
                    let excluded = platform.privacy().excluded_window_ids();
                    let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                }
                let _ = ctrl_out_tx.send(ControlMessage::ResolutionApplied {
                    width: active_w,
                    height: active_h,
                    host_mode_changed: false,
                });
            }
            ControlMessage::SetBitrate { bitrate_kbps } => {
                let clamped = bitrate_kbps.clamp(500, 100_000);
                if clamped != active_bitrate {
                    active_bitrate = clamped;
                    if let Some(cap) = capture.as_mut() {
                        let excluded = platform.privacy().excluded_window_ids();
                        let _ = cap.reconfigure(active_display_id, active_w, active_h, active_fps, active_bitrate, &excluded);
                    }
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
                if last_client_kf_req.elapsed() >= Duration::from_millis(250) {
                    last_client_kf_req = Instant::now();
                    if let Some(cap) = capture.as_mut() {
                        cap.request_keyframe();
                    }
                }
            }
            ControlMessage::SetPrivacyBlackout {
                enabled,
                block_local_input,
            } => {
                let st = if enabled {
                    let ctrl_tx_em = ctrl_out_tx.downgrade();
                    let ev_em = event_tx.clone();
                    let pf_em = Arc::clone(&privacy_active);
                    let exit_tx_em = session_exit_tx.clone();
                    platform
                        .privacy()
                        .enable(
                            active_display_id,
                            block_local_input,
                            Box::new(move || {
                                pf_em.store(false, Ordering::SeqCst);
                                let off = PrivacyStatus::default();
                                let _ = ev_em.send(HostEvent::PrivacyChanged(off));
                                if let Some(tx) = ctrl_tx_em.upgrade() {
                                    let _ = tx.send(ControlMessage::PrivacyStateChanged {
                                        enabled: false,
                                        brightness_dimmed: false,
                                        curtain_active: false,
                                    });
                                }
                                let _ = exit_tx_em.send(Some("被控端已退出控制".into()));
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
                    let _ = clip_apply_tx.try_send((
                        ClipboardContent::Text(text),
                        "已同步远端文本剪切板",
                    ));
                }
                ClipboardMessage::ImagePng {
                    origin_id,
                    width,
                    height,
                    png_bytes,
                } if origin_id != config.device_id => {
                    let _ = clip_apply_tx.try_send((
                        ClipboardContent::ImagePng {
                            width,
                            height,
                            png_bytes,
                        },
                        "已同步远端图片剪切板",
                    ));
                }
                ClipboardMessage::FilePullRequest { transfer_id } => {
                    if let Some(paths) = clip_sync.lock().take_offer(&transfer_id) {
                        let c = conn.clone();
                        let ptx = xfer_tx.clone();
                        let child = tokio::spawn(async move {
                            if let Err(e) = send_files_over_quic(c, transfer_id, paths, ptx).await {
                                tracing::warn!("file send failed: {e}");
                            }
                        });
                        push_tracked_task(&task_handles, child);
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

    if host_initiated_exit {
        // Give writer_task a brief chance to flush ControlMessage::Goodbye before closing QUIC.
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    pkt_queue.close();
    let close_code = if host_initiated_exit {
        crate::reconnect::APP_CLOSE_HOST_GOODBYE
    } else {
        0u32
    };
    conn.close(close_code.into(), b"session ended");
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
    // Abort writer_task so handle_connection always returns promptly and runs SessionCleanupGuard.
    if let Some(wt) = writer_task.take() {
        wt.abort();
        let _ = wt.await;
    }
    Ok(())
}

async fn video_sender_loop(
    conn: Connection,
    pkt_queue: Arc<VideoSendQueue>,
    kf_req_tx: mpsc::UnboundedSender<()>,
    mouse_dgrams_acc: Arc<AtomicU64>,
) {
    const MAX_FRAME_AGE: Duration = Duration::from_millis(150);
    let seq = AtomicU64::new(0);
    let mut current_stream: Option<SendStream> = None;
    let mut sent_any = false;
    let mut perf_start = Instant::now();
    let mut perf_frames = 0u64;
    let mut perf_bytes = 0u64;
    let mut perf_kfs = 0u64;
    let mut last_age_kf = Instant::now() - Duration::from_secs(1);
    loop {
        let Some((enqueued_at, pkt)) = pkt_queue.pop().await else {
            break;
        };
        if !pkt.is_keyframe && enqueued_at.elapsed() > MAX_FRAME_AGE {
            pkt_queue.drops.fetch_add(1, Ordering::Relaxed);
            if let Some(mut old) = current_stream.take() {
                let _ = old.reset(0u32.into());
            }
            if last_age_kf.elapsed() >= Duration::from_millis(200) {
                last_age_kf = Instant::now();
                let _ = kf_req_tx.send(());
            }
            continue;
        }
        // Never open a new VideoGop stream on a P-frame (clients cannot decode without SPS/PPS/IDR).
        if (!sent_any || current_stream.is_none()) && !pkt.is_keyframe {
            let _ = kf_req_tx.send(());
            continue;
        }
        if !sent_any {
            tracing::info!(
                "host sending first video pkt: codec={:?} {}x{} kf={} len={}",
                pkt.codec, pkt.width, pkt.height, pkt.is_keyframe, pkt.data.len()
            );
            sent_any = true;
        }
        let mut opened_new = false;
        if pkt.is_keyframe {
            perf_kfs += 1;
            if let Some(mut old) = current_stream.take() {
                // Gracefully finish normal GOP transitions so in-flight tail frames are not aborted.
                let _ = old.finish();
            }
            match conn.open_uni().await {
                Ok(s) => {
                    let _ = s.set_priority(10);
                    current_stream = Some(s);
                    opened_new = true;
                }
                Err(_) => break,
            }
        }

        if let Some(stream) = current_stream.as_mut() {
            let payload_len = pkt.data.len();
            let width = pkt.width;
            let height = pkt.height;
            let hdr = VideoFrameHeader {
                seq: seq.fetch_add(1, Ordering::Relaxed),
                pts_us: pkt.pts_us,
                width: width as u16,
                height: height as u16,
                codec: pkt.codec,
                is_keyframe: pkt.is_keyframe,
                payload_len: payload_len as u32,
            };
            let raw_hdr = hdr.encode();
            let kind_byte = [StreamKind::VideoGop as u8];
            let write_t0 = Instant::now();
            let write_res = if opened_new {
                let mut chunks = [
                    bytes::Bytes::copy_from_slice(&kind_byte),
                    bytes::Bytes::copy_from_slice(&raw_hdr),
                    bytes::Bytes::from(pkt.data),
                ];
                stream.write_all_chunks(&mut chunks).await
            } else {
                let mut chunks = [
                    bytes::Bytes::copy_from_slice(&raw_hdr),
                    bytes::Bytes::from(pkt.data),
                ];
                stream.write_all_chunks(&mut chunks).await
            };
            if write_res.is_err() {
                current_stream = None;
                let _ = kf_req_tx.send(());
            } else {
                if !pkt.is_keyframe && write_t0.elapsed() > MAX_FRAME_AGE {
                    if let Some(mut old) = current_stream.take() {
                        let _ = old.reset(0u32.into());
                    }
                    if last_age_kf.elapsed() >= Duration::from_millis(200) {
                        last_age_kf = Instant::now();
                        let _ = kf_req_tx.send(());
                    }
                }
                perf_frames += 1;
                perf_bytes += payload_len as u64;
                let elapsed = perf_start.elapsed().as_secs_f32();
                if elapsed >= 2.0 {
                    let mouse_rx = mouse_dgrams_acc.swap(0, Ordering::Relaxed);
                    let perf_drops = pkt_queue.take_drops();
                    tracing::info!(
                        "host perf: {}x{} sent_fps={:.1} bitrate={}kbps kfs={} drops={} mouse_rx/s={:.1}",
                        width,
                        height,
                        perf_frames as f32 / elapsed,
                        ((perf_bytes * 8) as f32 / elapsed / 1000.0) as u32,
                        perf_kfs,
                        perf_drops,
                        mouse_rx as f32 / elapsed
                    );
                    perf_start = Instant::now();
                    perf_frames = 0;
                    perf_bytes = 0;
                    perf_kfs = 0;
                }
            }
        }
    }

    if let Some(mut old) = current_stream.take() {
        let _ = old.reset(0u32.into());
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
            let sync_c = Arc::clone(&sync);
            let plat_c = Arc::clone(&platform);
            let msg = tokio::task::spawn_blocking(move || {
                sync_c.lock().poll_local(plat_c.clipboard())
            })
            .await
            .ok()
            .flatten();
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

fn max_4k_bounds_for(w: u32, h: u32) -> (u32, u32) {
    if h > w {
        (2160, 3840)
    } else {
        (3840, 2160)
    }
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

#[cfg(test)]
mod tests {
    use super::{fit_aspect_preserving, max_4k_bounds_for, FastInputKind, MouseMoveCoalescer};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn mouse_move_coalescer_keeps_latest_and_stops_cleanly() {
        let seen = Arc::new(Mutex::new(Vec::<(u32, f32, f32)>::new()));
        let rel = Arc::new(Mutex::new((0.0f32, 0.0f32)));
        let seen_w = Arc::clone(&seen);
        let rel_w = Arc::clone(&rel);
        let mut c = MouseMoveCoalescer::spawn(move |kind| match kind {
            FastInputKind::MouseMove {
                display_id,
                norm_x,
                norm_y,
            } => {
                std::thread::sleep(Duration::from_millis(15));
                seen_w.lock().unwrap().push((display_id, norm_x, norm_y));
            }
            FastInputKind::MouseMoveRelative { dx, dy, .. } => {
                let mut r = rel_w.lock().unwrap();
                r.0 += dx;
                r.1 += dy;
            }
            FastInputKind::Gamepad(_) => {}
        });
        let h = c.handle();
        for i in 0..50 {
            h.push(1, i as f32 / 50.0, 0.5);
        }
        h.push_relative(1, 3.0, -2.0);
        h.push_relative(1, 4.5, 1.5);
        // Invalid floats must be ignored.
        h.push(1, f32::NAN, 0.5);
        h.push_relative(1, f32::NAN, 1.0);
        std::thread::sleep(Duration::from_millis(60));
        c.stop();
        let got = seen.lock().unwrap();
        assert!(!got.is_empty());
        assert!(got.len() < 10, "expected burst coalescing, got {}", got.len());
        assert_eq!(got.last().copied(), Some((1, 49.0 / 50.0, 0.5)));
        assert_eq!(*rel.lock().unwrap(), (7.5, -0.5));
    }

    #[test]
    fn fit_aspect_preserving_prevents_stretching() {
        assert_eq!(fit_aspect_preserving(1920, 1080, 3440, 1440, false), (1920, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 1280, 720, false), (1280, 720));
        assert_eq!(fit_aspect_preserving(1920, 1080, 1280, 800, false), (1280, 720));
        assert_eq!(fit_aspect_preserving(1920, 1200, 1920, 1080, false), (1728, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 3840, 2160, false), (1920, 1080));
        assert_eq!(fit_aspect_preserving(1920, 1080, 3840, 2160, true), (3840, 2160));
    }

    #[test]
    fn max_4k_bounds_preserves_portrait_native_resolution() {
        assert_eq!(max_4k_bounds_for(1080, 2400), (2160, 3840));
        assert_eq!(max_4k_bounds_for(2400, 1080), (3840, 2160));
        assert_eq!(max_4k_bounds_for(1920, 1080), (3840, 2160));
        let (max_w, max_h) = max_4k_bounds_for(1080, 2400);
        assert_eq!(fit_aspect_preserving(1080, 2400, max_w, max_h, false), (1080, 2400));
    }
}
