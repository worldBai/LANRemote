use crate::i18n::{self, Strings};
use crate::theme::{self, Palette, ThemeMode};
use crate::views;
use crate::widgets;
use lanremote_core::{
    is_fatal_connect_error, normalize_mac, send_wol, AppConfig, AppLanguage, AuthManager,
    ClientEvent, ClientOptions, DiscoveredDevice, HostEvent, LanDiscovery, LanRemoteClient,
    LanRemoteHost, PendingApproval, ReceivedFileOffer, ReconnectTracker, TlsIdentity,
    TransferProgress, DEFAULT_RECONNECT_WINDOW,
};
use lanremote_platform::{
    GpuAdapterInfo, PermissionStatus, PlatformBackend, PrivacyStatus, SystemTray, TrayEvent,
    TrayLabels,
};
use lanremote_protocol::{
    AuthCredentials, DisplayDescriptor, HostInfo, InputEvent, MouseButton, ResolutionMode,
    VideoCodec,
};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
pub(crate) fn is_linux_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("WINIT_UNIX_BACKEND").as_deref() != Some(std::ffi::OsStr::new("x11"))
}

pub(crate) fn fps_cursor_grab_mode() -> egui::CursorGrab {
    #[cfg(target_os = "linux")]
    {
        if is_linux_wayland() {
            egui::CursorGrab::Locked
        } else {
            egui::CursorGrab::Confined
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        egui::CursorGrab::Locked
    }
}

pub(crate) fn egui_pointer_btn_to_wire(btn: egui::PointerButton) -> MouseButton {
    match btn {
        egui::PointerButton::Primary => MouseButton::Left,
        egui::PointerButton::Secondary => MouseButton::Right,
        egui::PointerButton::Middle => MouseButton::Middle,
        egui::PointerButton::Extra1 => MouseButton::Back,
        egui::PointerButton::Extra2 => MouseButton::Forward,
    }
}

pub(crate) fn mouse_btn_bit(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 1 << 0,
        MouseButton::Right => 1 << 1,
        MouseButton::Middle => 1 << 2,
        MouseButton::Back => 1 << 3,
        MouseButton::Forward => 1 << 4,
    }
}

pub(crate) fn effective_remote_cursor_visible(
    remote_cursor_mode: bool,
    fps_mouse_lock: bool,
) -> bool {
    remote_cursor_mode || fps_mouse_lock
}

pub(crate) fn process_fps_raw_events(
    events: &mut Vec<egui::Event>,
    ppp: f32,
    sens: f32,
    screen_height: f32,
    last_pointer_pos: &mut Option<egui::Pos2>,
    warp_skip_frames: &mut u8,
    held_buttons: &mut u8,
) -> (Vec<InputEvent>, Option<egui::Pos2>) {
    let mut rel_raw = egui::Vec2::ZERO;
    let mut latest_ptr_pos: Option<egui::Pos2> = None;
    let mut scroll = egui::Vec2::ZERO;
    let mut button_events: Vec<InputEvent> = Vec::new();

    for ev in events.iter() {
        match ev {
            egui::Event::MouseMoved(delta) => {
                rel_raw += *delta;
            }
            egui::Event::PointerMoved(pos) => {
                latest_ptr_pos = Some(*pos);
            }
            egui::Event::PointerButton {
                button, pressed, ..
            } => {
                let wire_btn = egui_pointer_btn_to_wire(*button);
                let bit = mouse_btn_bit(wire_btn);
                if *pressed {
                    *held_buttons |= bit;
                } else {
                    *held_buttons &= !bit;
                }
                button_events.push(InputEvent::MouseButtonRelative {
                    button: wire_btn,
                    pressed: *pressed,
                });
            }
            egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
            } => {
                let mut d = match unit {
                    egui::MouseWheelUnit::Point => *delta,
                    egui::MouseWheelUnit::Line => *delta * 40.0,
                    egui::MouseWheelUnit::Page => *delta * screen_height,
                };
                if modifiers.shift {
                    d = egui::vec2(d.x + d.y, 0.0);
                }
                scroll += d;
            }
            _ => {}
        }
    }

    let rel = if rel_raw != egui::Vec2::ZERO {
        if let Some(p) = latest_ptr_pos {
            *last_pointer_pos = Some(p);
        }
        rel_raw
    } else if let Some(p) = latest_ptr_pos {
        let delta = if *warp_skip_frames == 0 {
            last_pointer_pos
                .map(|prev| p - prev)
                .unwrap_or(egui::Vec2::ZERO)
        } else {
            egui::Vec2::ZERO
        };
        *last_pointer_pos = Some(p);
        delta
    } else {
        egui::Vec2::ZERO
    };
    *warp_skip_frames = warp_skip_frames.saturating_sub(1);

    let mut out = Vec::with_capacity(button_events.len() + 2);
    if rel != egui::Vec2::ZERO {
        out.push(InputEvent::MouseMoveRelative {
            dx: rel.x * sens * ppp,
            dy: rel.y * sens * ppp,
        });
    }
    out.extend(button_events);
    if scroll != egui::Vec2::ZERO {
        out.push(InputEvent::MouseWheel {
            dx: scroll.x,
            dy: scroll.y,
        });
    }

    // Strip pointer/wheel events so egui never clicks, hovers, drags, or scrolls local HUD while locked.
    events.retain(|ev| {
        !matches!(
            ev,
            egui::Event::PointerButton { .. }
                | egui::Event::PointerMoved(_)
                | egui::Event::MouseWheel { .. }
                | egui::Event::Touch { .. }
                | egui::Event::MouseMoved(_)
        )
    });

    (out, latest_ptr_pos)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    AllowExit,
    DisconnectSession,
    HideToTray,
}

/// Decide what should happen when the OS window close button (`X`) is clicked.
pub fn decide_close_action(
    allow_quit: bool,
    has_active_session: bool,
    has_system_tray: bool,
) -> CloseAction {
    if allow_quit {
        CloseAction::AllowExit
    } else if has_active_session {
        CloseAction::DisconnectSession
    } else if has_system_tray {
        CloseAction::HideToTray
    } else {
        CloseAction::AllowExit
    }
}

pub struct UiCaptureRunner {
    pub out_dir: PathBuf,
    pub step_idx: usize,
    pub settle_frames: u8,
    pub awaiting_screenshot: bool,
    pub step_started_at: Instant,
    pub demo_host: Option<LanRemoteHost>,
}

const CAPTURE_STEPS: &[&str] = &[
    "01_devices_zh_dark.png",
    "02_host_zh_dark.png",
    "03_settings_zh_dark.png",
    "04_settings_en_light.png",
    "05_devices_zhtw_dark.png",
    "06_connect_modal_zh.png",
    "07_session_floating_hud.png",
    "08_session_hud_popover.png",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeTab {
    Devices,
    Host,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudMode {
    Floating,
    Docked,
    Collapsed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionPreset {
    Host,
    Controller,
    P720,
    P1080,
    P1440,
    P2160,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthInputMode {
    Pin,
    Password,
}

pub struct ConnectDialogState {
    pub target_name: String,
    pub endpoint: String,
    pub expected_fp: Option<String>,
    pub auth_mode: AuthInputMode,
    pub pin_input: String,
    pub password_input: String,
    pub remember_password: bool,
    pub has_saved_password: bool,
    pub auto_connecting: bool,
    pub error: Option<String>,
    pub connecting: bool,
}

pub struct PendingConnectMeta {
    pub target_name: String,
    pub endpoint: String,
    pub server_addr: SocketAddr,
    pub expected_fp: Option<String>,
    pub credentials: AuthCredentials,
    pub is_unattended_password: bool,
    /// `Some(Some(pwd))` saves password, `Some(None)` clears saved password, `None` keeps existing.
    pub password_action: Option<Option<String>>,
}

pub struct EditMacDialogState {
    pub peer_name: String,
    pub endpoint: String,
    pub fingerprint: Option<String>,
    pub mac_input: String,
}

#[derive(Clone)]
pub struct SessionSnapshot {
    pub server_addr: SocketAddr,
    pub expected_fingerprint: Option<String>,
    pub credentials: AuthCredentials,
    pub is_unattended_password: bool,
    pub active_display_id: u32,
    pub display_explicitly_selected: bool,
    pub resolution_mode: ResolutionMode,
    pub video_codec: VideoCodec,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
    pub auto_bitrate: bool,
    pub audio_enabled: bool,
    pub audio_volume: f32,
    pub remote_cursor_mode: bool,
    pub privacy_blackout: Option<(bool, bool)>,
}

pub enum ReconnectUpdate {
    Progress {
        attempt: u32,
        remaining_secs: u32,
    },
    Connected {
        client: Arc<LanRemoteClient>,
        event_rx: mpsc::UnboundedReceiver<ClientEvent>,
        frame_wake_pending: Arc<AtomicBool>,
    },
    Failed {
        reason: String,
    },
}

pub struct ReconnectUiState {
    pub started_at: Instant,
    pub window: Duration,
    pub attempt: u32,
    pub remaining_secs: u32,
    pub last_disconnect_reason: String,
    pub retry_notify: Arc<tokio::sync::Notify>,
    pub task: tokio::task::JoinHandle<()>,
    pub rx: mpsc::UnboundedReceiver<ReconnectUpdate>,
}

impl ReconnectUiState {
    pub fn live_remaining_secs(&self) -> u32 {
        let live = self
            .window
            .saturating_sub(self.started_at.elapsed())
            .as_secs_f32()
            .ceil()
            .max(0.0) as u32;
        live.min(self.remaining_secs)
    }
}

impl Drop for ReconnectUiState {
    fn drop(&mut self) {
        self.task.abort();
        while let Ok(msg) = self.rx.try_recv() {
            if let ReconnectUpdate::Connected { client, .. } = msg {
                client.disconnect();
            }
        }
    }
}

pub struct ActiveSessionState {
    pub client: Arc<LanRemoteClient>,
    pub snapshot: SessionSnapshot,
    pub reconnecting: Option<ReconnectUiState>,
    pub peer_endpoint: String,
    pub peer_fp: Option<String>,
    pub host_info: Option<HostInfo>,
    pub displays: Vec<DisplayDescriptor>,
    pub active_display_id: u32,
    pub privacy_active: bool,
    pub block_local_input: bool,
    pub resolution_preset: ResolutionPreset,
    pub custom_width: String,
    pub custom_height: String,
    pub apply_host_mode: bool,
    pub controller_resolution: (u32, u32),
    pub show_drawer: bool,
    pub show_hud_menu: bool,
    pub hud_mode: HudMode,
    pub texture: Option<egui::TextureHandle>,
    #[cfg(target_os = "macos")]
    pub latest_nv12: Option<(lanremote_platform::macos::MacosNv12Surface, u32, u32)>,
    pub latest_cpu_nv12: Option<(Arc<lanremote_platform::CpuNv12Frame>, u32, u32, u64)>,
    pub last_uploaded_seq: u64,
    pub upload_seq_offset: u64,
    pub frame_wake_pending: Arc<std::sync::atomic::AtomicBool>,
    pub last_mouse_norm: Option<(f32, f32)>,
    pub last_image_rect: Option<egui::Rect>,
    pub last_overlay_rects: Vec<egui::Rect>,
    pub pointer_dragging: bool,
    pub rel_sent_this_frame: bool,
    pub audio_enabled: bool,
    pub audio_volume: f32,
    pub fps_mouse_lock: bool,
    pub fps_lock_applied: bool,
    pub fps_sensitivity: f32,
    pub fps_last_pointer_pos: Option<egui::Pos2>,
    pub fps_held_buttons: u8,
    pub fps_warp_skip_frames: u8,
    pub remote_cursor_mode: bool,
    pub video_codec: VideoCodec,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
    pub auto_bitrate: bool,
    pub fullscreen: bool,
    pub fullscreen_applied: bool,
    pub gamepad_host_supported: bool,
    pub pending_offers: Vec<ReceivedFileOffer>,
    pub transfers: BTreeMap<String, TransferProgress>,
    pub pressed_keys: BTreeMap<String, u16>,
    pub last_mouse_send_at: Option<Instant>,
    pub perf_window_start: Instant,
    pub perf_repaints: u64,
    pub perf_mouse_tx: u64,
}

impl ActiveSessionState {
    pub fn effective_show_remote_cursor(&self) -> bool {
        effective_remote_cursor_visible(self.remote_cursor_mode, self.fps_mouse_lock)
    }

    pub fn release_fps_held_buttons(&mut self) {
        for btn in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Back,
            MouseButton::Forward,
        ] {
            if (self.fps_held_buttons & mouse_btn_bit(btn)) != 0 {
                self.client.send_input(InputEvent::MouseButtonRelative {
                    button: btn,
                    pressed: false,
                });
            }
        }
        self.fps_held_buttons = 0;
    }
}

pub struct LanRemoteApp {
    pub ctx: egui::Context,
    pub rt: Handle,
    pub wgpu_render_state: Option<eframe::egui_wgpu::RenderState>,
    pub config: AppConfig,
    pub identity: TlsIdentity,
    pub platform: Arc<dyn PlatformBackend>,
    pub auth: Arc<AuthManager>,

    // UI state
    pub active_tab: HomeTab,
    pub theme_mode: ThemeMode,
    pub language: AppLanguage,
    pub toast: Option<(String, Instant)>,
    pub port_draft: String,

    // Host side
    pub host: Option<LanRemoteHost>,
    pub host_ev_rx: mpsc::UnboundedReceiver<HostEvent>,
    pub host_ev_tx: mpsc::UnboundedSender<HostEvent>,
    pub host_ev_forward_task: Option<tokio::task::JoinHandle<()>>,
    pub host_pin: String,
    pub host_port_active: Option<u16>,
    pub host_connected_client: Option<String>,
    pub host_privacy: PrivacyStatus,
    pub pending_approval: Option<PendingApproval>,
    pub password_draft: String,
    pub host_status_msg: Option<String>,
    pub recording_disconnect_hotkey: bool,
    pub permissions: PermissionStatus,
    pub last_perm_check: Instant,

    // Discovery & Wake-on-LAN
    pub _discovery: Option<LanDiscovery>,
    pub discovered_devices: Vec<DiscoveredDevice>,
    pub discovery_rx: Option<tokio::sync::broadcast::Receiver<Vec<DiscoveredDevice>>>,
    pub manual_endpoint: String,
    pub connect_dialog: Option<ConnectDialogState>,
    pub edit_mac_dialog: Option<EditMacDialogState>,
    pub pending_wol_wake: Option<(String, Instant)>,
    pub wol_result_tx: mpsc::UnboundedSender<Result<String, String>>,
    pub wol_result_rx: mpsc::UnboundedReceiver<Result<String, String>>,

    // Client session
    pub session: Option<ActiveSessionState>,
    pub next_session_id: u64,
    pub active_session_id: Option<u64>,
    pub client_ev_rx: mpsc::UnboundedReceiver<(u64, ClientEvent)>,
    pub client_ev_tx: mpsc::UnboundedSender<(u64, ClientEvent)>,
    pub client_ev_forward_task: Option<tokio::task::JoinHandle<()>>,
    pub connect_result_rx: Option<mpsc::UnboundedReceiver<(u64, Result<LanRemoteClient, String>)>>,
    pub connect_task: Option<tokio::task::JoinHandle<()>>,
    pub pending_connect_meta: Option<PendingConnectMeta>,
    pub pending_frame_wake_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub picked_files_tx: mpsc::UnboundedSender<Vec<PathBuf>>,
    pub picked_files_rx: mpsc::UnboundedReceiver<Vec<PathBuf>>,
    pub local_ips: Vec<String>,
    pub local_gpus: Vec<GpuAdapterInfo>,
    pub persist_config: bool,
    pub capture_runner: Option<UiCaptureRunner>,

    // System tray, autostart & close-button interception
    pub tray: Option<Arc<dyn SystemTray>>,
    pub tray_ev_rx: mpsc::UnboundedReceiver<TrayEvent>,
    pub hidden_to_tray: bool,
    pub startup_hide_frames: u8,
    pub startup_hide_deadline: Option<Instant>,
    pub window_hidden: Arc<AtomicBool>,
    pub allow_quit: bool,
    pub autostart_enabled: bool,
}

impl LanRemoteApp {
    pub fn new(
        ctx: egui::Context,
        rt: Handle,
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
        start_minimized: bool,
    ) -> Self {
        Self::new_with_options(ctx, rt, config, identity, platform, true, start_minimized)
    }

    fn new_with_options(
        ctx: egui::Context,
        rt: Handle,
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
        enable_tray: bool,
        start_minimized: bool,
    ) -> Self {
        let auth = Arc::new(AuthManager::new(
            config.enable_pin_auth,
            config.unattended_password_hash.clone(),
            false,
        ));
        let host_pin = auth.current_pin();
        let (host_raw_tx, mut host_raw_rx) = mpsc::unbounded_channel();
        let (host_ev_tx, host_ev_rx) = mpsc::unbounded_channel();
        let (client_ev_tx, client_ev_rx) = mpsc::unbounded_channel();
        let (tray_ev_tx, tray_ev_rx) = mpsc::unbounded_channel();
        let (wol_result_tx, wol_result_rx) = mpsc::unbounded_channel();
        let (picked_files_tx, picked_files_rx) = mpsc::unbounded_channel();

        let discovery = LanDiscovery::new(config.device_id.clone()).ok();
        let discovery_rx = discovery.as_ref().map(|d| d.subscribe());
        let permissions = platform.permissions().status();
        let autostart_enabled = platform.autostart().is_enabled().unwrap_or(false);
        let local_ips = lanremote_core::list_local_lan_ips();
        platform.set_nvenc_config(config.nvenc);
        let local_gpus = platform.list_gpus(config.gpu_preference);
        let theme_mode = ThemeMode::from_bool(config.dark_mode.unwrap_or(true));
        let language = config.language;
        let port_draft = config.listen_port.to_string();
        let window_hidden = Arc::new(AtomicBool::new(false));

        let tray: Option<Arc<dyn SystemTray>> = if enable_tray {
            let s = i18n::strings(language);
            let labels = TrayLabels {
                tooltip: s.tray_tooltip.to_string(),
                show_window: s.tray_show_window.to_string(),
                quit: s.tray_quit.to_string(),
            };
            let wake_ctx = ctx.clone();
            platform
                .create_system_tray(
                    crate::APP_ICON_PNG,
                    &labels,
                    Box::new(move |ev| {
                        let _ = tray_ev_tx.send(ev);
                        wake_ctx.request_repaint();
                    }),
                )
                .map(Arc::from)
        } else {
            None
        };

        // Forward host events without retaining a strong Arc<dyn SystemTray> in the Tokio task.
        let tray_weak = tray.as_ref().map(Arc::downgrade);
        let hidden_flag = Arc::clone(&window_hidden);
        let wake_ctx = ctx.clone();
        let host_ev_tx_fwd = host_ev_tx.clone();
        let host_ev_forward_task = rt.spawn(async move {
            while let Some(ev) = host_raw_rx.recv().await {
                let is_approval = matches!(ev, HostEvent::ApprovalRequested(_));
                // Queue the event before activating the OS window so any immediate focus-driven
                // `update()` sees `pending_approval` already waiting in `host_ev_rx`.
                if host_ev_tx_fwd.send(ev).is_err() {
                    break;
                }
                if is_approval {
                    if let Some(t) = tray_weak.as_ref().and_then(|w| w.upgrade()) {
                        t.activate_main_window();
                    }
                }
                if is_approval || !hidden_flag.load(Ordering::Relaxed) {
                    wake_ctx.request_repaint();
                }
            }
        });

        let mut app = Self {
            ctx,
            rt,
            wgpu_render_state: None,
            config,
            identity,
            platform,
            auth,
            active_tab: HomeTab::Devices,
            theme_mode,
            language,
            toast: None,
            port_draft,
            host: None,
            host_ev_rx,
            host_ev_tx: host_raw_tx,
            host_ev_forward_task: Some(host_ev_forward_task),
            host_pin,
            host_port_active: None,
            host_connected_client: None,
            host_privacy: PrivacyStatus::default(),
            pending_approval: None,
            password_draft: String::new(),
            host_status_msg: None,
            recording_disconnect_hotkey: false,
            permissions,
            last_perm_check: Instant::now(),
            _discovery: discovery,
            discovered_devices: Vec::new(),
            discovery_rx,
            manual_endpoint: String::new(),
            connect_dialog: None,
            edit_mac_dialog: None,
            pending_wol_wake: None,
            wol_result_tx,
            wol_result_rx,
            session: None,
            next_session_id: 1,
            active_session_id: None,
            client_ev_rx,
            client_ev_tx,
            client_ev_forward_task: None,
            connect_result_rx: None,
            connect_task: None,
            pending_connect_meta: None,
            pending_frame_wake_flag: None,
            picked_files_tx,
            picked_files_rx,
            local_ips,
            local_gpus,
            persist_config: true,
            capture_runner: None,
            tray,
            tray_ev_rx,
            hidden_to_tray: false,
            startup_hide_frames: 0,
            startup_hide_deadline: None,
            window_hidden,
            allow_quit: false,
            autostart_enabled,
        };
        if start_minimized && app.tray.is_some() {
            // Keep visible when no system tray is available so the GUI process is never unreachable.
            let startup_ctx = app.ctx.clone();
            app.hidden_to_tray = true;
            app.window_hidden.store(true, Ordering::Relaxed);
            app.startup_hide_frames = 3;
            app.startup_hide_deadline = Some(Instant::now() + Duration::from_millis(500));
            app.hide_to_tray(&startup_ctx);
        }
        app.start_host();
        app
    }

    pub fn new_for_capture(
        ctx: egui::Context,
        rt: Handle,
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
        out_dir: PathBuf,
    ) -> Self {
        let mut app = Self::new_with_options(ctx, rt, config, identity, platform, false, false);
        app.persist_config = false;
        app.discovered_devices = vec![DiscoveredDevice {
            id: "demo-mac".into(),
            fullname: "Studio-MacBook._lanremote._udp.local.".into(),
            name: "Studio-MacBook".into(),
            os: "macos".into(),
            addr: std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 3, 102)),
            port: 29480,
            fingerprint: "demo-fp-mac".into(),
            auth_modes: "pin,pwd".into(),
            resolution: "2560x1600".into(),
            mac_addr: Some("02:42:ac:11:00:03".into()),
            last_seen: Instant::now(),
        }];
        app.capture_runner = Some(UiCaptureRunner {
            out_dir,
            step_idx: 0,
            settle_frames: 0,
            awaiting_screenshot: false,
            step_started_at: Instant::now(),
            demo_host: None,
        });
        app
    }

    pub fn palette(&self) -> Palette {
        Palette::for_mode(self.theme_mode)
    }

    pub fn tr(&self) -> &'static Strings {
        i18n::strings(self.language)
    }

    pub fn save_config(&self) {
        self.platform.set_nvenc_config(self.config.nvenc);
        if self.persist_config {
            let _ = self.config.save();
        }
        if let Some(host) = &self.host {
            host.update_config(self.config.clone());
        }
    }

    pub fn tray_labels(&self) -> TrayLabels {
        let s = i18n::strings(self.language);
        TrayLabels {
            tooltip: s.tray_tooltip.to_string(),
            show_window: s.tray_show_window.to_string(),
            quit: s.tray_quit.to_string(),
        }
    }

    pub fn set_language(&mut self, lang: AppLanguage) {
        self.language = lang;
        self.config.language = lang;
        self.save_config();
        let title = i18n::strings(lang).window_title.to_string();
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(title));
        if let Some(tray) = &self.tray {
            tray.set_labels(&self.tray_labels());
        }
    }

    pub fn hide_to_tray(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = true;
        self.window_hidden.store(true, Ordering::SeqCst);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        // On Wayland, ViewportCommand::Visible(false) is a no-op; minimize only when running Wayland.
        #[cfg(target_os = "linux")]
        if is_linux_wayland() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    pub fn restore_from_tray(&mut self, ctx: &egui::Context) {
        self.startup_hide_frames = 0;
        self.startup_hide_deadline = None;
        self.hidden_to_tray = false;
        self.window_hidden.store(false, Ordering::SeqCst);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if let Some(tray) = &self.tray {
            tray.activate_main_window();
        }
        ctx.request_repaint();
    }

    pub fn refresh_autostart_state(&mut self) {
        if self.platform.autostart().is_supported() {
            self.autostart_enabled = self.platform.autostart().is_enabled().unwrap_or(false);
        }
    }

    pub fn trigger_wol(&mut self, mac: String, endpoint: String) {
        let Some(norm) = normalize_mac(&mac) else {
            let msg = self.tr().invalid_mac_toast;
            self.show_toast(msg);
            return;
        };
        self.pending_wol_wake = Some((norm.clone(), Instant::now()));
        let tx = self.wol_result_tx.clone();
        let wake_ctx = self.ctx.clone();
        let _guard = self.rt.enter();
        tokio::task::spawn_blocking(move || {
            let res = send_wol(&norm, Some(&endpoint), None)
                .map(|_| norm)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
            wake_ctx.request_repaint();
        });
    }

    fn sync_saved_peer_macs_from_discovery(&mut self) -> bool {
        let mut changed = false;
        for dev in &self.discovered_devices {
            if let Some(mac) = dev.mac_addr.as_deref() {
                let fp = (!dev.fingerprint.is_empty()).then_some(dev.fingerprint.as_str());
                if self.config.sync_discovered_mac(&dev.endpoint(), fp, mac) {
                    changed = true;
                }
            }
        }
        changed
    }

    fn on_discovered_devices_updated(&mut self) {
        if self.sync_saved_peer_macs_from_discovery() && self.persist_config {
            self.save_config();
        }
        if let Some((wake_mac, since)) = &self.pending_wol_wake {
            if since.elapsed() <= Duration::from_secs(45) {
                if let Some(name) = find_woken_device_name(
                    &self.discovered_devices,
                    &self.config,
                    wake_mac,
                    *since,
                ) {
                    self.pending_wol_wake = None;
                    let msg = format!("{}: {name}", self.tr().wol_online_toast);
                    self.show_toast(msg);
                }
            } else {
                self.pending_wol_wake = None;
            }
        }
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode) {
        self.theme_mode = mode;
        self.config.dark_mode = Some(mode.is_dark());
        self.save_config();
        theme::apply_theme(&self.ctx, mode);
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    pub fn primary_display_resolution(&self) -> (u32, u32) {
        self.platform
            .displays()
            .list_displays()
            .ok()
            .and_then(|ds| ds.iter().find(|d| d.is_primary).or_else(|| ds.first()).cloned())
            .filter(|d| d.width >= 320 && d.height >= 240)
            .map(|d| (d.width, d.height))
            .unwrap_or((1920, 1080))
    }

    pub fn start_host(&mut self) {
        if self.host.is_some() {
            return;
        }
        let cfg = self.config.clone();
        let id = self.identity.clone();
        let plat = Arc::clone(&self.platform);
        let auth = Arc::clone(&self.auth);
        let ev_tx = self.host_ev_tx.clone();
        let res = self
            .rt
            .block_on(LanRemoteHost::start(cfg, id, plat, auth, true, ev_tx));
        match res {
            Ok(h) => {
                self.host_port_active = Some(h.local_port());
                self.host_status_msg = None;
                self.host = Some(h);
            }
            Err(e) => {
                self.host_status_msg = Some(self.tr().host_start_failed_msg(self.language, &e.to_string()));
            }
        }
    }

    pub fn stop_host(&mut self) {
        if let Some(h) = self.host.take() {
            h.stop();
        }
        self.host_port_active = None;
        self.host_connected_client = None;
        self.host_privacy = PrivacyStatus::default();
        self.host_status_msg = None;
    }

    /// Immediately connect using a saved peer password when a fingerprint is pinned; otherwise open the auth dialog.
    pub fn connect_or_open_dialog(&mut self, name: String, endpoint: String, fp: Option<String>) {
        if fp.is_some() {
            if let Some(saved_pwd) = self.config.find_saved_password(&endpoint, fp.as_deref()) {
                self.connect_dialog = Some(ConnectDialogState {
                    target_name: name,
                    endpoint,
                    expected_fp: fp,
                    auth_mode: AuthInputMode::Password,
                    pin_input: String::new(),
                    password_input: saved_pwd,
                    remember_password: true,
                    has_saved_password: true,
                    auto_connecting: true,
                    error: None,
                    connecting: false,
                });
                self.submit_connect();
                return;
            }
        }
        self.open_connect_dialog(name, endpoint, fp);
    }

    pub fn open_connect_dialog(&mut self, name: String, endpoint: String, fp: Option<String>) {
        let saved_pwd = self.config.find_saved_password(&endpoint, fp.as_deref());
        let has_saved = saved_pwd.is_some();
        let (auth_mode, password_input) = match saved_pwd {
            Some(pwd) => (AuthInputMode::Password, pwd),
            None => (AuthInputMode::Pin, String::new()),
        };
        self.connect_dialog = Some(ConnectDialogState {
            target_name: name,
            endpoint,
            expected_fp: fp,
            auth_mode,
            pin_input: String::new(),
            password_input,
            remember_password: true,
            has_saved_password: has_saved,
            auto_connecting: false,
            error: None,
            connecting: false,
        });
    }

    pub fn submit_connect(&mut self) {
        let s = self.tr();
        let Some(dlg) = self.connect_dialog.as_mut() else {
            return;
        };
        let addr: SocketAddr = match dlg.endpoint.trim().parse() {
            Ok(a) => a,
            Err(_) => {
                dlg.error = Some(s.err_bad_addr.into());
                return;
            }
        };
        let creds = match dlg.auth_mode {
            AuthInputMode::Pin => {
                let code: String = dlg
                    .pin_input
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if code.is_empty() {
                    dlg.error = Some(s.err_empty_pin.into());
                    return;
                }
                AuthCredentials::Pin {
                    code,
                    client_name: self.config.device_name.clone(),
                }
            }
            AuthInputMode::Password => {
                if dlg.password_input.is_empty() {
                    dlg.error = Some(s.err_empty_pwd.into());
                    return;
                }
                AuthCredentials::Password {
                    password: dlg.password_input.clone(),
                    client_name: self.config.device_name.clone(),
                }
            }
        };
        dlg.connecting = true;
        dlg.error = None;

        let fp = dlg.expected_fp.clone();
        let is_unattended_password = dlg.auth_mode == AuthInputMode::Password;
        let password_action = if is_unattended_password {
            if dlg.remember_password {
                Some(Some(dlg.password_input.clone()))
            } else if dlg.has_saved_password {
                Some(None)
            } else {
                None
            }
        } else {
            None
        };
        self.pending_connect_meta = Some(PendingConnectMeta {
            target_name: dlg.target_name.clone(),
            endpoint: dlg.endpoint.trim().to_string(),
            server_addr: addr,
            expected_fp: fp.clone(),
            credentials: creds.clone(),
            is_unattended_password,
            password_action,
        });
        let client_id = self.config.device_id.clone();
        let client_name = self.config.device_name.clone();
        let recv_dir = self.config.receive_dir.clone();
        let auto_mb = self.config.clipboard_auto_sync_mb;
        let options = ClientOptions {
            receive_dir: recv_dir,
            clipboard_auto_sync_mb: auto_mb,
            gpu_pref: self.config.gpu_preference,
            enable_audio: self.config.enable_audio,
            enable_gamepad: self.config.enable_gamepad,
            target_fps: self.config.default_fps,
            target_bitrate_kbps: self.config.default_bitrate_kbps,
            auto_bitrate: self.config.auto_bitrate,
            show_remote_cursor: self.config.remote_cursor_mode,
            video_codec: self.config.video_codec,
        };
        let plat = Arc::clone(&self.platform);
        let session_id = self.next_session_id;
        self.next_session_id += 1;
        self.active_session_id = Some(session_id);
        let (sess_raw_tx, mut sess_raw_rx) = mpsc::unbounded_channel();
        let ev_tx_fwd = self.client_ev_tx.clone();
        let wake_ev = self.ctx.clone();
        if let Some(old) = self.client_ev_forward_task.take() {
            old.abort();
        }
        self.client_ev_forward_task = Some(self.rt.spawn(async move {
            while let Some(ev) = sess_raw_rx.recv().await {
                if ev_tx_fwd.send((session_id, ev)).is_err() {
                    break;
                }
                wake_ev.request_repaint();
            }
        }));
        let wake_ctx = self.ctx.clone();
        let frame_wake_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wake_flag = Arc::clone(&frame_wake_pending);
        let (res_tx, res_rx) = mpsc::unbounded_channel();
        self.connect_result_rx = Some(res_rx);
        self.cancel_connect_task();
        let wake_done = self.ctx.clone();
        self.pending_frame_wake_flag = Some(frame_wake_pending);
        self.connect_task = Some(self.rt.spawn(async move {
            let r = LanRemoteClient::connect(
                addr,
                fp,
                client_id,
                client_name,
                creds,
                options,
                plat,
                sess_raw_tx,
                Some(Arc::new(move || {
                    if !wake_flag.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        wake_ctx.request_repaint();
                    }
                })),
            )
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = res_tx.send((session_id, r));
            wake_done.request_repaint();
        }));
    }

    fn cancel_connect_task(&mut self) {
        if let Some(task) = self.connect_task.take() {
            task.abort();
        }
    }

    pub fn cancel_connect(&mut self) {
        self.cancel_connect_task();
        self.connect_result_rx = None;
        self.pending_connect_meta = None;
        self.connect_dialog = None;
        if self.session.is_none() {
            self.active_session_id = None;
            if let Some(task) = self.client_ev_forward_task.take() {
                task.abort();
            }
        }
    }

    fn reset_renderer_resources(&self) {
        if let Some(rs) = &self.wgpu_render_state {
            crate::nv12_renderer::reset_nv12_resources(rs);
        }
    }

    pub fn disconnect_session(&mut self) {
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
        self.active_session_id = None;
        if let Some(task) = self.client_ev_forward_task.take() {
            task.abort();
        }
        if let Some(mut sess) = self.session.take() {
            sess.reconnecting = None;
            sess.release_fps_held_buttons();
            sess.client.disconnect();
        }
        self.reset_renderer_resources();
    }

    fn begin_auto_reconnect(&mut self, reason: String) {
        self.active_session_id = None;
        if let Some(task) = self.client_ev_forward_task.take() {
            task.abort();
        }
        let interrupted_err = self.tr().reconnecting_title.to_string();
        let snap = {
            let Some(sess) = self.session.as_mut() else {
                return;
            };
            if sess.reconnecting.is_some() {
                return;
            }
            // Release the dead QUIC endpoint/tasks immediately while preserving UI texture & snapshot.
            sess.release_fps_held_buttons();
            sess.client.disconnect();

            // Release local FPS mouse grab and held keys immediately so the user's desktop cursor is free.
            sess.fps_mouse_lock = false;
            sess.fps_lock_applied = false;
            sess.fps_last_pointer_pos = None;
            sess.fps_warp_skip_frames = 0;
            sess.show_hud_menu = false;
            sess.pointer_dragging = false;
            sess.rel_sent_this_frame = false;
            sess.pressed_keys.clear();

            // Clear stale file offers and mark unfinished transfers from the dead host session
            // so the HUD active-transfer badge and drawer progress rows never stay stuck.
            sess.pending_offers.clear();
            for t in sess.transfers.values_mut() {
                if !t.finished {
                    t.finished = true;
                    if t.error.is_none() {
                        t.error = Some(interrupted_err.clone());
                    }
                }
            }
            sess.snapshot.clone()
        };
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));

        let recon = self.spawn_reconnect_loop(snap, reason, DEFAULT_RECONNECT_WINDOW);
        if let Some(sess) = self.session.as_mut() {
            sess.reconnecting = Some(recon);
        }
    }

    fn spawn_reconnect_loop(
        &self,
        snap: SessionSnapshot,
        reason: String,
        window: Duration,
    ) -> ReconnectUiState {
        let options = ClientOptions {
            receive_dir: self.config.receive_dir.clone(),
            clipboard_auto_sync_mb: self.config.clipboard_auto_sync_mb,
            gpu_pref: self.config.gpu_preference,
            enable_audio: snap.audio_enabled,
            enable_gamepad: self.config.enable_gamepad,
            target_fps: snap.target_fps,
            target_bitrate_kbps: snap.target_bitrate_kbps,
            auto_bitrate: snap.auto_bitrate,
            show_remote_cursor: snap.remote_cursor_mode,
            video_codec: snap.video_codec,
        };
        let retry_notify = Arc::new(tokio::sync::Notify::new());
        let (tx, rx) = mpsc::unbounded_channel::<ReconnectUpdate>();
        let params = ReconnectLoopParams {
            snap,
            client_id: self.config.device_id.clone(),
            client_name: self.config.device_name.clone(),
            options,
            platform: Arc::clone(&self.platform),
            wake_ui: self.ctx.clone(),
            retry_notify: Arc::clone(&retry_notify),
            tx,
            window,
            initial_reason: reason.clone(),
        };
        let task = self.rt.spawn(run_reconnect_loop(params));

        ReconnectUiState {
            started_at: Instant::now(),
            window,
            attempt: 1,
            remaining_secs: window.as_secs() as u32,
            last_disconnect_reason: reason,
            retry_notify,
            task,
            rx,
        }
    }

    fn finish_auto_reconnect(&mut self, outcome: ReconnectUpdate) {
        match outcome {
            ReconnectUpdate::Progress { .. } => {}
            ReconnectUpdate::Failed { reason } => {
                let msg = i18n::strings(self.language).session_ended_msg(self.language, &reason);
                self.host_status_msg = Some(msg.clone());
                self.show_toast(msg);
                self.disconnect_session();
            }
            ReconnectUpdate::Connected {
                client,
                mut event_rx,
                frame_wake_pending,
            } => {
                let new_sid = self.next_session_id;
                self.next_session_id += 1;
                self.active_session_id = Some(new_sid);
                if let Some(old) = self.client_ev_forward_task.take() {
                    old.abort();
                }
                let ev_tx_fwd = self.client_ev_tx.clone();
                let wake_ev = self.ctx.clone();
                self.client_ev_forward_task = Some(self.rt.spawn(async move {
                    while let Some(ev) = event_rx.recv().await {
                        if ev_tx_fwd.send((new_sid, ev)).is_err() {
                            break;
                        }
                        wake_ev.request_repaint();
                    }
                }));

                if let Some(sess) = self.session.as_mut() {
                    if let Some(fp) = client.peer_fingerprint() {
                        sess.peer_fp = Some(fp.clone());
                        sess.snapshot.expected_fingerprint = Some(fp);
                    }
                    sess.reconnecting = None;
                    sess.upload_seq_offset = sess
                        .upload_seq_offset
                        .saturating_add(sess.last_uploaded_seq);
                    sess.last_uploaded_seq = 0;
                    sess.frame_wake_pending = frame_wake_pending;
                    sess.pointer_dragging = false;
                    sess.rel_sent_this_frame = false;
                    sess.pressed_keys.clear();
                    sess.client = client;
                    replay_session_snapshot(&sess.client, &sess.snapshot);
                }
                let toast = self.tr().reconnected_toast;
                self.show_toast(toast);
            }
        }
    }

    fn drain_events(&mut self) {
        if let Some((_, since)) = &self.toast {
            if since.elapsed() >= Duration::from_secs(3) {
                self.toast = None;
            }
        }

        while let Ok(res) = self.wol_result_rx.try_recv() {
            match res {
                Ok(_mac) => {
                    // Do not overwrite `wol_online_toast` if mDNS already observed the host
                    // online before the multi-packet WoL burst completed.
                    if self.pending_wol_wake.is_some() {
                        let msg = self.tr().wol_sent_toast;
                        self.show_toast(msg);
                    }
                }
                Err(err) => {
                    self.pending_wol_wake = None;
                    self.show_toast(err);
                }
            }
        }

        if let Some((_, since)) = &self.pending_wol_wake {
            if since.elapsed() > Duration::from_secs(45) {
                self.pending_wol_wake = None;
            }
        }

        if self.session.is_none()
            && self.active_tab == HomeTab::Host
            && self.last_perm_check.elapsed().as_secs() >= 3
        {
            self.permissions = self.platform.permissions().status();
            self.last_perm_check = Instant::now();
        }

        let mut discovery_updated = false;
        if let Some(rx) = self.discovery_rx.as_mut() {
            while let Ok(list) = rx.try_recv() {
                let mut sorted = list;
                sorted.sort_by(|a, b| a.name.cmp(&b.name));
                self.discovered_devices = sorted;
                discovery_updated = true;
            }
        }
        if discovery_updated {
            self.on_discovered_devices_updated();
        }

        while let Ok(ev) = self.host_ev_rx.try_recv() {
            match ev {
                HostEvent::Started { port, .. } => {
                    self.host_port_active = Some(port);
                }
                HostEvent::ApprovalRequested(req) => {
                    self.pending_approval = Some(req);
                }
                HostEvent::ClientConnected { name, addr } => {
                    self.host_connected_client = Some(format!("{name} ({addr})"));
                    let msg = self.tr().client_connected_msg(self.language, &name);
                    self.show_toast(msg);
                }
                HostEvent::ClientDisconnected { reason } => {
                    self.host_connected_client = None;
                    self.host_privacy = PrivacyStatus::default();
                    self.host_status_msg = Some(self.tr().client_disconnected_msg(self.language, &reason));
                }
                HostEvent::PrivacyChanged(st) => {
                    self.host_privacy = st;
                }
                HostEvent::TransferProgress(_) => {}
                HostEvent::ClipboardNotice(msg) => {
                    self.host_status_msg = Some(msg.clone());
                    self.show_toast(msg);
                }
                HostEvent::Error(e) => {
                    self.host_status_msg = Some(e);
                }
            }
        }

        if let Some(rx) = self.connect_result_rx.as_mut() {
            if let Ok((sid, res)) = rx.try_recv() {
                if self.active_session_id != Some(sid) {
                    if let Ok(stale_client) = res {
                        stale_client.disconnect();
                    }
                } else {
                    self.connect_result_rx = None;
                    self.connect_task = None;
                    match res {
                        Ok(client) => {
                            let observed_fp = client.peer_fingerprint();
                            let meta = self.pending_connect_meta.take();
                            let (peer_ep, peer_fp, server_addr, credentials, is_unattended_pwd) =
                                match meta {
                                    Some(m) => {
                                        let resolved_fp = observed_fp.or(m.expected_fp.clone());
                                        if let Some(pwd_opt) = m.password_action.as_ref() {
                                            if self.persist_config {
                                                let _ = self.config.upsert_saved_peer(
                                                    m.target_name,
                                                    m.endpoint.clone(),
                                                    "unknown".into(),
                                                    resolved_fp.clone(),
                                                    Some(pwd_opt.as_deref()),
                                                );
                                                let _ = self.sync_saved_peer_macs_from_discovery();
                                                self.save_config();
                                            }
                                        }
                                        (
                                            m.endpoint,
                                            resolved_fp,
                                            m.server_addr,
                                            m.credentials,
                                            m.is_unattended_password,
                                        )
                                    }
                                    None => (
                                        String::new(),
                                        observed_fp,
                                        SocketAddr::from(([127, 0, 0, 1], 0)),
                                        AuthCredentials::Pin {
                                            code: String::new(),
                                            client_name: self.config.device_name.clone(),
                                        },
                                        false,
                                    ),
                                };
                            self.connect_dialog = None;
                            let controller_resolution = self.primary_display_resolution();
                            let snapshot = SessionSnapshot {
                                server_addr,
                                expected_fingerprint: peer_fp.clone(),
                                credentials,
                                is_unattended_password: is_unattended_pwd,
                                active_display_id: 0,
                                display_explicitly_selected: false,
                                resolution_mode: ResolutionMode::Native,
                                video_codec: self.config.video_codec,
                                target_fps: self.config.default_fps,
                                target_bitrate_kbps: self.config.default_bitrate_kbps,
                                auto_bitrate: self.config.auto_bitrate,
                                audio_enabled: self.config.enable_audio,
                                audio_volume: 1.0,
                                remote_cursor_mode: self.config.remote_cursor_mode,
                                privacy_blackout: None,
                            };
                            self.session = Some(ActiveSessionState {
                                client: Arc::new(client),
                                snapshot,
                                reconnecting: None,
                                peer_endpoint: peer_ep,
                                peer_fp,
                                host_info: None,
                                displays: Vec::new(),
                                active_display_id: 0,
                                privacy_active: false,
                                block_local_input: true,
                                resolution_preset: ResolutionPreset::Host,
                                custom_width: "1920".into(),
                                custom_height: "1080".into(),
                                apply_host_mode: self.config.sync_host_resolution,
                                controller_resolution,
                                show_drawer: false,
                                show_hud_menu: false,
                                hud_mode: HudMode::Floating,
                                texture: None,
                                #[cfg(target_os = "macos")]
                                latest_nv12: None,
                                latest_cpu_nv12: None,
                                last_uploaded_seq: 0,
                                upload_seq_offset: 0,
                                frame_wake_pending: self
                                    .pending_frame_wake_flag
                                    .take()
                                    .unwrap_or_else(|| {
                                        Arc::new(std::sync::atomic::AtomicBool::new(false))
                                    }),
                                last_mouse_norm: None,
                                last_image_rect: None,
                                last_overlay_rects: Vec::new(),
                                pointer_dragging: false,
                                rel_sent_this_frame: false,
                                audio_enabled: self.config.enable_audio,
                                audio_volume: 1.0,
                                fps_mouse_lock: false,
                                fps_lock_applied: false,
                                fps_sensitivity: self.config.fps_mouse_sensitivity,
                                fps_last_pointer_pos: None,
                                fps_held_buttons: 0,
                                fps_warp_skip_frames: 0,
                                remote_cursor_mode: self.config.remote_cursor_mode,
                                video_codec: self.config.video_codec,
                                target_fps: self.config.default_fps,
                                target_bitrate_kbps: self.config.default_bitrate_kbps,
                                auto_bitrate: self.config.auto_bitrate,
                                fullscreen: false,
                                fullscreen_applied: false,
                                gamepad_host_supported: false,
                                pending_offers: Vec::new(),
                                transfers: BTreeMap::new(),
                                pressed_keys: BTreeMap::new(),
                                last_mouse_send_at: None,
                                perf_window_start: Instant::now(),
                                perf_repaints: 0,
                                perf_mouse_tx: 0,
                            });
                        }
                        Err(e) => {
                            self.active_session_id = None;
                            if let Some(task) = self.client_ev_forward_task.take() {
                                task.abort();
                            }
                            if let Some(dlg) = self.connect_dialog.as_mut() {
                                dlg.connecting = false;
                                dlg.auto_connecting = false;
                                dlg.error = Some(e);
                            }
                        }
                    }
                }
            }
        }

        let mut reconnect_outcome: Option<ReconnectUpdate> = None;
        if let Some(sess) = self.session.as_mut() {
            if let Some(recon) = sess.reconnecting.as_mut() {
                while let Ok(upd) = recon.rx.try_recv() {
                    match upd {
                        ReconnectUpdate::Progress {
                            attempt,
                            remaining_secs,
                        } => {
                            recon.attempt = attempt;
                            recon.remaining_secs = remaining_secs;
                        }
                        terminal @ (ReconnectUpdate::Connected { .. }
                        | ReconnectUpdate::Failed { .. }) => {
                            reconnect_outcome = Some(terminal);
                            break;
                        }
                    }
                }
            }
        }
        if let Some(outcome) = reconnect_outcome {
            self.finish_auto_reconnect(outcome);
        }

        enum DisconnectHandling {
            None,
            Close(String),
            StartReconnect(String),
        }

        let mut disconnect_action = DisconnectHandling::None;
        let mut peer_to_save: Option<(String, String, String, Option<String>)> = None;
        let allow_reconnect_mode = self.capture_runner.is_none();
        while let Ok((sid, ev)) = self.client_ev_rx.try_recv() {
            if self.active_session_id != Some(sid) {
                continue;
            }
            if let Some(sess) = self.session.as_mut() {
                match ev {
                    ClientEvent::SessionReady {
                        host_info,
                        displays,
                        active_display_id,
                        privacy_active,
                        ..
                    } => {
                        if !sess.peer_endpoint.is_empty() {
                            peer_to_save = Some((
                                host_info.device_name.clone(),
                                sess.peer_endpoint.clone(),
                                host_info.os.clone(),
                                sess.peer_fp.clone(),
                            ));
                        }
                        sess.host_info = Some(host_info);
                        if sess.snapshot.display_explicitly_selected
                            && sess.snapshot.active_display_id != 0
                            && displays.iter().any(|d| d.id == sess.snapshot.active_display_id)
                        {
                            sess.active_display_id = sess.snapshot.active_display_id;
                        } else {
                            sess.active_display_id = active_display_id;
                            sess.snapshot.active_display_id = active_display_id;
                            sess.snapshot.display_explicitly_selected = false;
                        }
                        sess.displays = displays;
                        if let Some((en, _)) = sess.snapshot.privacy_blackout {
                            // Keep the session's target privacy state across reconnects instead of
                            // flashing the host's default `SessionReady` flag before `PrivacyStateChanged` arrives.
                            sess.privacy_active = en;
                        } else {
                            sess.privacy_active = privacy_active;
                            if privacy_active {
                                sess.snapshot.privacy_blackout =
                                    Some((true, sess.block_local_input));
                            }
                        }
                    }
                    ClientEvent::ResolutionApplied { width, height, .. } => {
                        if sess.resolution_preset == ResolutionPreset::Host && width > 0 && height > 0 {
                            let idx = sess
                                .displays
                                .iter()
                                .position(|d| d.id == sess.active_display_id)
                                .or_else(|| (!sess.displays.is_empty()).then_some(0));
                            if let Some(i) = idx {
                                sess.displays[i].width = width;
                                sess.displays[i].height = height;
                            }
                        }
                    }
                    ClientEvent::PrivacyStateChanged { enabled, .. } => {
                        sess.privacy_active = enabled;
                        if enabled {
                            sess.snapshot.privacy_blackout = Some((true, sess.block_local_input));
                        } else if let Some((_, blk)) = sess.snapshot.privacy_blackout {
                            sess.snapshot.privacy_blackout = Some((false, blk));
                        }
                    }
                    ClientEvent::ClipboardNotice(_msg) => {}
                    ClientEvent::LargeFileOffer(offer) => {
                        sess.pending_offers.push(offer);
                        sess.show_drawer = true;
                    }
                    ClientEvent::TransferProgress(p) => {
                        sess.transfers.insert(p.transfer_id.clone(), p);
                    }
                    ClientEvent::GamepadStatus { supported, .. } => {
                        sess.gamepad_host_supported = supported;
                    }
                    ClientEvent::Disconnected(reason) => {
                        let can_reconnect = allow_reconnect_mode
                            && sess
                                .client
                                .disconnect_reason()
                                .allows_auto_reconnect(sess.snapshot.is_unattended_password);
                        if can_reconnect {
                            disconnect_action = DisconnectHandling::StartReconnect(reason);
                        } else {
                            disconnect_action = DisconnectHandling::Close(reason);
                        }
                        break;
                    }
                }
            }
        }
        if let Some((name, endpoint, os, fingerprint)) = peer_to_save {
            if self.persist_config {
                let _ = self
                    .config
                    .upsert_saved_peer(name, endpoint, os, fingerprint, None);
                let _ = self.sync_saved_peer_macs_from_discovery();
                self.save_config();
            }
        }
        match disconnect_action {
            DisconnectHandling::None => {}
            DisconnectHandling::Close(reason) => {
                let msg = i18n::strings(self.language).session_ended_msg(self.language, &reason);
                self.host_status_msg = Some(msg.clone());
                self.show_toast(msg);
                self.disconnect_session();
            }
            DisconnectHandling::StartReconnect(reason) => {
                self.begin_auto_reconnect(reason);
            }
        }

        // Dispatch files picked from the async OS dialog onto the active live client only when
        // a session is connected and not currently inside an auto-reconnect window.
        while let Ok(files) = self.picked_files_rx.try_recv() {
            if let Some(sess) = self.session.as_ref() {
                if sess.reconnecting.is_none() && !files.is_empty() {
                    sess.client.send_files(files);
                }
            }
        }
    }
}

impl eframe::App for LanRemoteApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.pending_approval.is_some() {
            return;
        }
        let Some(sess) = self.session.as_mut() else {
            return;
        };
        if sess.reconnecting.is_some() {
            return;
        }
        let ppp = ctx.pixels_per_point();
        if sess.fps_mouse_lock && sess.fps_lock_applied {
            if !raw_input.focused {
                return;
            }
            let screen_h = raw_input
                .screen_rect
                .map(|r| r.height())
                .unwrap_or_else(|| ctx.screen_rect().height())
                .max(1.0);
            let (to_send, latest_ptr_pos) = process_fps_raw_events(
                &mut raw_input.events,
                ppp,
                sess.fps_sensitivity,
                screen_h,
                &mut sess.fps_last_pointer_pos,
                &mut sess.fps_warp_skip_frames,
                &mut sess.fps_held_buttons,
            );
            for ev in to_send {
                sess.client.send_input(ev);
            }
            sess.rel_sent_this_frame = true;

            // On Linux X11 (which only supports CursorGrab::Confined, not Locked), recenter
            // when the hidden cursor approaches the viewport edge so relative motion never clips.
            // NEVER call CursorPosition while locked on macOS: winit's macOS set_cursor_position
            // re-associates mouse & cursor (breaking CursorGrab::Locked).
            #[cfg(target_os = "linux")]
            if !is_linux_wayland() {
                if let (Some(pos), Some(rect)) = (latest_ptr_pos, sess.last_image_rect) {
                    let margin = 24.0_f32.min(rect.width() * 0.2).min(rect.height() * 0.2);
                    if !rect.shrink(margin).contains(pos) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(rect.center()));
                        sess.fps_warp_skip_frames = 2;
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = latest_ptr_pos;
        } else if !sess.fps_mouse_lock && !sess.show_hud_menu {
            let Some(image_rect) = sess.last_image_rect else {
                return;
            };
            let last_pos = raw_input.events.iter().rev().find_map(|ev| match ev {
                egui::Event::PointerMoved(pos) => Some(*pos),
                _ => None,
            });
            if let Some(pos) = last_pos {
                let inside = image_rect.contains(pos)
                    && !sess.last_overlay_rects.iter().any(|r| r.contains(pos));
                if inside || sess.pointer_dragging {
                    let norm_x =
                        ((pos.x - image_rect.left()) / image_rect.width()).clamp(0.0, 1.0);
                    let norm_y =
                        ((pos.y - image_rect.top()) / image_rect.height()).clamp(0.0, 1.0);
                    let moved = sess
                        .last_mouse_norm
                        .map(|(lx, ly)| (norm_x - lx).abs() > 1e-4 || (norm_y - ly).abs() > 1e-4)
                        .unwrap_or(true);
                    if moved
                        && sess
                            .last_mouse_send_at
                            .map(|t| t.elapsed() >= Duration::from_millis(2))
                            .unwrap_or(true)
                    {
                        sess.last_mouse_send_at = Some(Instant::now());
                        sess.last_mouse_norm = Some((norm_x, norm_y));
                        sess.perf_mouse_tx += 1;
                        sess.client
                            .send_input(lanremote_protocol::InputEvent::MouseMove {
                                norm_x,
                                norm_y,
                            });
                    }
                }
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut tray_events = Vec::new();
        while let Ok(ev) = self.tray_ev_rx.try_recv() {
            tray_events.push(ev);
        }
        for ev in tray_events {
            match ev {
                TrayEvent::ShowWindow => self.restore_from_tray(ctx),
                TrayEvent::Quit => {
                    self.allow_quit = true;
                    self.disconnect_session();
                    self.stop_host();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        self.drain_events();

        if self.pending_approval.is_some() && self.hidden_to_tray {
            self.restore_from_tray(ctx);
        }

        // Drain the 3 `--minimized` startup hide frames promptly (~50ms) and enforce a wall-clock
        // deadline so a hidden viewport that stops repainting never re-hides minutes later.
        if self
            .startup_hide_deadline
            .is_some_and(|d| Instant::now() >= d)
        {
            self.startup_hide_frames = 0;
            self.startup_hide_deadline = None;
        }
        if self.startup_hide_frames > 0 {
            self.startup_hide_frames -= 1;
            if self.startup_hide_frames == 0 {
                self.startup_hide_deadline = None;
            }
            if self.hidden_to_tray {
                self.hide_to_tray(ctx);
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.hidden_to_tray && ctx.input(|i| i.focused) {
            self.hidden_to_tray = false;
            self.window_hidden.store(false, Ordering::SeqCst);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            match decide_close_action(
                self.allow_quit,
                self.session.is_some(),
                self.tray.is_some(),
            ) {
                CloseAction::AllowExit => {}
                CloseAction::DisconnectSession => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.disconnect_session();
                }
                CloseAction::HideToTray => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.hide_to_tray(ctx);
                }
            }
        }

        let p = self.palette();

        if self.session.is_some() {
            views::session::render(self, ctx);
            if let Some(sess) = self.session.as_mut() {
                sess.perf_repaints += 1;
                let elapsed = sess.perf_window_start.elapsed().as_secs_f32();
                if elapsed >= 2.0 {
                    let (uploads, upload_us) = crate::nv12_renderer::take_cpu_upload_stats();
                    let avg_upload_ms = if uploads > 0 {
                        (upload_us as f32 / uploads as f32) / 1000.0
                    } else {
                        0.0
                    };
                    tracing::info!(
                        "ui perf: repaints/s={:.1} uploads/s={:.1} avg_upload_ms={:.2} mouse_tx/s={:.1}",
                        sess.perf_repaints as f32 / elapsed,
                        uploads as f32 / elapsed,
                        avg_upload_ms,
                        sess.perf_mouse_tx as f32 / elapsed
                    );
                    sess.perf_window_start = Instant::now();
                    sess.perf_repaints = 0;
                    sess.perf_mouse_tx = 0;
                }
            }
        } else {
            views::home::render(self, ctx);
        }

        // Incoming connection approval modal with dimmed scrim
        if let Some(req) = self.pending_approval.take() {
            let s = self.tr();
            let screen = ctx.screen_rect();
            egui::Area::new(egui::Id::new("approval_scrim"))
                .order(egui::Order::Foreground)
                .fade_in(false)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                    ui.painter().rect_filled(r, egui::CornerRadius::ZERO, p.scrim);
                });

            let mut decision: Option<bool> = None;
            egui::Area::new(egui::Id::new("approval_modal"))
                .order(egui::Order::Tooltip)
                .fade_in(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    widgets::card_frame(&p).show(ui, |ui| {
                        ui.set_width(340.0);
                        widgets::icon_title(
                            ui,
                            widgets::IconKind::Shield,
                            18.0,
                            p.accent_hover,
                            s.approval_title,
                            16.5,
                            p.text_primary,
                        );
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(format!("{} ({})", req.client_name, req.client_ip))
                                .color(p.text_primary)
                                .strong(),
                        );
                        ui.label(
                            egui::RichText::new(s.approval_desc)
                                .color(p.text_muted)
                                .size(12.5),
                        );
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if widgets::primary_button(ui, &p, s.btn_allow).clicked() {
                                    decision = Some(true);
                                }
                                if widgets::secondary_button(ui, &p, s.btn_reject).clicked() {
                                    decision = Some(false);
                                }
                            });
                        });
                    });
                });

            match decision {
                Some(allow) => {
                    let _ = req.respond.send(allow);
                }
                None => {
                    self.pending_approval = Some(req);
                }
            }
        }

        if let Some((msg, _)) = &self.toast {
            widgets::toast_banner(ctx, &p, msg);
        }

        if self.capture_runner.is_some() {
            self.tick_capture_runner(ctx);
        } else if self.session.is_some() && !self.hidden_to_tray {
            let is_reconnecting = self
                .session
                .as_ref()
                .and_then(|s| s.reconnecting.as_ref())
                .is_some();
            let interval = if is_reconnecting {
                Duration::from_millis(200)
            } else {
                Duration::from_millis(500)
            };
            ctx.request_repaint_after(interval);
        } else if self.session.is_none() && !self.hidden_to_tray {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }
}

impl LanRemoteApp {
    fn ensure_demo_session(&mut self) {
        if self.session.is_some() {
            return;
        }
        let mock_host = Arc::new(lanremote_platform::MockPlatformBackend::new(1280, 720));
        let mock_client = Arc::new(lanremote_platform::MockPlatformBackend::new(1280, 720));
        let hcfg = AppConfig {
            device_id: "demo-host".into(),
            device_name: "linux-host".into(),
            listen_port: 0,
            default_fps: 60,
            ..Default::default()
        };
        let auth = Arc::new(AuthManager::new(true, None, true));
        auth.set_pin_for_test("123456");
        let id = TlsIdentity::generate_ephemeral("linux-host").unwrap();
        let fp = id.fingerprint.clone();
        let (htx, _hrx) = mpsc::unbounded_channel();
        let host = self
            .rt
            .block_on(LanRemoteHost::start(hcfg, id, mock_host, auth, false, htx))
            .unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], host.local_port()));
        let wake_ctx = self.ctx.clone();
        let session_id = self.next_session_id;
        self.next_session_id += 1;
        self.active_session_id = Some(session_id);
        let (sess_raw_tx, mut sess_raw_rx) = mpsc::unbounded_channel();
        let ev_tx_fwd = self.client_ev_tx.clone();
        let wake_ev = self.ctx.clone();
        if let Some(old) = self.client_ev_forward_task.take() {
            old.abort();
        }
        self.client_ev_forward_task = Some(self.rt.spawn(async move {
            while let Some(ev) = sess_raw_rx.recv().await {
                if ev_tx_fwd.send((session_id, ev)).is_err() {
                    break;
                }
                wake_ev.request_repaint();
            }
        }));
        let client = self
            .rt
            .block_on(LanRemoteClient::connect(
                addr,
                Some(fp.clone()),
                "demo-cli".into(),
                "DemoMac".into(),
                AuthCredentials::Pin {
                    code: "123456".into(),
                    client_name: "DemoMac".into(),
                },
                ClientOptions {
                    receive_dir: std::env::temp_dir().join("lanremote_demo_recv"),
                    clipboard_auto_sync_mb: 50,
                    gpu_pref: lanremote_platform::GpuPreference::PreferIntegrated,
                    enable_audio: true,
                    enable_gamepad: false,
                    target_fps: 60,
                    target_bitrate_kbps: 12_000,
                    auto_bitrate: self.config.auto_bitrate,
                    show_remote_cursor: false,
                    video_codec: VideoCodec::H264AnnexB,
                },
                mock_client,
                sess_raw_tx,
                Some(Arc::new(move || wake_ctx.request_repaint())),
            ))
            .unwrap();
        if let Some(runner) = self.capture_runner.as_mut() {
            runner.demo_host = Some(host);
        }
        let controller_resolution = self.primary_display_resolution();
        let demo_snapshot = SessionSnapshot {
            server_addr: addr,
            expected_fingerprint: Some(fp.clone()),
            credentials: AuthCredentials::Pin {
                code: "123456".into(),
                client_name: "DemoMac".into(),
            },
            is_unattended_password: false,
            active_display_id: 1,
            display_explicitly_selected: false,
            resolution_mode: ResolutionMode::Native,
            video_codec: VideoCodec::H264AnnexB,
            target_fps: self.config.default_fps,
            target_bitrate_kbps: self.config.default_bitrate_kbps,
            auto_bitrate: self.config.auto_bitrate,
            audio_enabled: true,
            audio_volume: 0.85,
            remote_cursor_mode: false,
            privacy_blackout: None,
        };
        self.session = Some(ActiveSessionState {
            client: Arc::new(client),
            snapshot: demo_snapshot,
            reconnecting: None,
            peer_endpoint: addr.to_string(),
            peer_fp: Some(fp),
            host_info: Some(HostInfo {
                device_id: "demo-host".into(),
                device_name: "linux-host".into(),
                os: "linux".into(),
                protocol_version: lanremote_protocol::PROTOCOL_VERSION,
                encoder_name: "dGPU NVENC H.264".into(),
            }),
            displays: vec![DisplayDescriptor {
                id: 1,
                name: "DP-0".into(),
                width: 1920,
                height: 1080,
                scale_percent: 100,
                refresh_hz: 120,
                is_primary: true,
            }],
            active_display_id: 1,
            privacy_active: false,
            block_local_input: true,
            resolution_preset: ResolutionPreset::Host,
            custom_width: "1920".into(),
            custom_height: "1080".into(),
            apply_host_mode: false,
            controller_resolution,
            show_drawer: false,
            show_hud_menu: false,
            hud_mode: HudMode::Floating,
            texture: None,
            #[cfg(target_os = "macos")]
            latest_nv12: None,
            latest_cpu_nv12: None,
            last_uploaded_seq: 0,
            upload_seq_offset: 0,
            frame_wake_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_mouse_norm: None,
            last_image_rect: None,
            last_overlay_rects: Vec::new(),
            pointer_dragging: false,
            rel_sent_this_frame: false,
            audio_enabled: true,
            audio_volume: 0.85,
            fps_mouse_lock: false,
            fps_lock_applied: false,
            fps_sensitivity: 1.0,
            fps_last_pointer_pos: None,
            fps_held_buttons: 0,
            fps_warp_skip_frames: 0,
            remote_cursor_mode: false,
            video_codec: VideoCodec::H264AnnexB,
            target_fps: self.config.default_fps,
            target_bitrate_kbps: self.config.default_bitrate_kbps,
            auto_bitrate: self.config.auto_bitrate,
            fullscreen: false,
            fullscreen_applied: false,
            gamepad_host_supported: false,
            pending_offers: Vec::new(),
            transfers: BTreeMap::new(),
            pressed_keys: BTreeMap::new(),
            last_mouse_send_at: None,
            perf_window_start: Instant::now(),
            perf_repaints: 0,
            perf_mouse_tx: 0,
        });
    }

    fn tick_capture_runner(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();

        let captured = ctx.input(|i| {
            i.events.iter().find_map(|ev| match ev {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });

        let Some(mut runner) = self.capture_runner.take() else {
            return;
        };

        if let Some(img) = captured {
            if let Some(name) = CAPTURE_STEPS.get(runner.step_idx) {
                let path = runner.out_dir.join(name);
                if let Err(e) = save_color_image_png(&path, &img) {
                    tracing::error!("UI capture save failed ({}): {e}", path.display());
                } else {
                    tracing::info!(
                        "UI_CAPTURED {} ({}x{})",
                        path.display(),
                        img.width(),
                        img.height()
                    );
                }
            }
            runner.step_idx += 1;
            runner.settle_frames = 0;
            runner.awaiting_screenshot = false;
            runner.step_started_at = Instant::now();
        }

        if runner.step_idx >= CAPTURE_STEPS.len() {
            self.disconnect_session();
            if let Some(h) = runner.demo_host.take() {
                h.stop();
            }
            self.allow_quit = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if !runner.awaiting_screenshot {
            let idx = runner.step_idx;
            if runner.settle_frames == 0 {
                match idx {
                    0 => {
                        self.session = None;
                        self.connect_dialog = None;
                        self.active_tab = HomeTab::Devices;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                    }
                    1 => {
                        self.active_tab = HomeTab::Host;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                    }
                    2 => {
                        self.refresh_autostart_state();
                        self.active_tab = HomeTab::Settings;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                    }
                    3 => {
                        self.refresh_autostart_state();
                        self.active_tab = HomeTab::Settings;
                        self.set_language(AppLanguage::En);
                        self.set_theme_mode(ThemeMode::Light);
                    }
                    4 => {
                        self.active_tab = HomeTab::Devices;
                        self.set_language(AppLanguage::ZhHant);
                        self.set_theme_mode(ThemeMode::Dark);
                    }
                    5 => {
                        self.active_tab = HomeTab::Devices;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                        self.open_connect_dialog(
                            "linux-host".into(),
                            "192.168.1.100:29480".into(),
                            Some("01234567".into()),
                        );
                        if let Some(dlg) = self.connect_dialog.as_mut() {
                            dlg.auth_mode = AuthInputMode::Password;
                            dlg.has_saved_password = true;
                            dlg.remember_password = true;
                            dlg.password_input = "demo1234".into();
                        }
                    }
                    6 => {
                        self.connect_dialog = None;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                        self.capture_runner = Some(runner);
                        self.ensure_demo_session();
                        runner = self.capture_runner.take().unwrap();
                        if let Some(sess) = self.session.as_mut() {
                            sess.hud_mode = HudMode::Floating;
                            sess.show_hud_menu = false;
                            sess.show_drawer = false;
                        }
                    }
                    7 => {
                        if let Some(sess) = self.session.as_mut() {
                            sess.hud_mode = HudMode::Floating;
                            sess.show_hud_menu = true;
                            sess.show_drawer = true;
                        }
                    }
                    _ => {}
                }
            }

            runner.settle_frames = runner.settle_frames.saturating_add(1);
            let session_ready = if idx >= 6 {
                let has_frame = self
                    .session
                    .as_ref()
                    .map(|s| s.last_uploaded_seq >= 1)
                    .unwrap_or(false);
                has_frame || runner.step_started_at.elapsed() >= Duration::from_secs(3)
            } else {
                true
            };

            if runner.settle_frames >= 6 && session_ready {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                runner.awaiting_screenshot = true;
            }
        }

        self.capture_runner = Some(runner);
    }
}

struct ReconnectLoopParams {
    snap: SessionSnapshot,
    client_id: String,
    client_name: String,
    options: ClientOptions,
    platform: Arc<dyn PlatformBackend>,
    wake_ui: egui::Context,
    retry_notify: Arc<tokio::sync::Notify>,
    tx: mpsc::UnboundedSender<ReconnectUpdate>,
    window: Duration,
    initial_reason: String,
}

async fn try_reconnect_once(
    params: &ReconnectLoopParams,
    timeout_budget: Duration,
) -> Result<anyhow::Result<ReconnectUpdate>, tokio::time::error::Elapsed> {
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let frame_wake_pending = Arc::new(AtomicBool::new(false));
    let wake_flag = Arc::clone(&frame_wake_pending);
    let wake_frame_ctx = params.wake_ui.clone();

    let connect_fut = LanRemoteClient::connect_for_reconnect(
        params.snap.server_addr,
        params.snap.expected_fingerprint.clone(),
        params.client_id.clone(),
        params.client_name.clone(),
        params.snap.credentials.clone(),
        params.options.clone(),
        Arc::clone(&params.platform),
        ev_tx,
        Some(Arc::new(move || {
            if !wake_flag.swap(true, Ordering::AcqRel) {
                wake_frame_ctx.request_repaint();
            }
        })),
    );

    tokio::time::timeout(timeout_budget, connect_fut)
        .await
        .map(|res| {
            res.map(|client| ReconnectUpdate::Connected {
                client: Arc::new(client),
                event_rx: ev_rx,
                frame_wake_pending,
            })
        })
}

fn find_woken_device_name(
    discovered: &[DiscoveredDevice],
    config: &AppConfig,
    wake_mac: &str,
    since: Instant,
) -> Option<String> {
    discovered.iter().find_map(|dev| {
        // Ignore pre-sleep mDNS cache entries observed before this WoL request started.
        if dev.last_seen < since {
            return None;
        }
        let fp = (!dev.fingerprint.is_empty()).then_some(dev.fingerprint.as_str());
        // Check both mDNS-advertised MAC and user-saved WoL MAC override independently so
        // dual-NIC hosts (woken via motherboard Ethernet MAC_A while advertising Wi-Fi MAC_B) match.
        let matches_advertised = dev
            .mac_addr
            .as_deref()
            .and_then(normalize_mac)
            .as_deref()
            == Some(wake_mac);
        let matches_saved = config.find_saved_mac(&dev.endpoint(), fp).as_deref() == Some(wake_mac);
        (matches_advertised || matches_saved).then(|| dev.name.clone())
    })
}

async fn drain_retry_notify(notify: &tokio::sync::Notify) {
    tokio::select! {
        biased;
        _ = notify.notified() => {}
        _ = std::future::ready(()) => {}
    }
}

async fn wait_before_reconnect_attempt(
    rate_limit_wait: Option<Duration>,
    backoff: Duration,
    remaining: Duration,
    retry_notify: &tokio::sync::Notify,
) {
    if let Some(rl_wait) = rate_limit_wait {
        // Never allow manual "Retry Now" clicks or buffered permits to bypass host auth rate-limit cooldowns.
        let mandatory = rl_wait.max(backoff).min(remaining);
        if !mandatory.is_zero() {
            tokio::time::sleep(mandatory).await;
        }
        drain_retry_notify(retry_notify).await;
    } else {
        let delay = backoff.min(remaining);
        if delay.is_zero() {
            drain_retry_notify(retry_notify).await;
        } else {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = retry_notify.notified() => {}
            }
        }
    }
}

async fn run_reconnect_loop(mut params: ReconnectLoopParams) {
    let mut tracker = ReconnectTracker::new(params.window);
    let mut last_err = std::mem::take(&mut params.initial_reason);
    let mut rate_limit_wait: Option<Duration> = None;

    while let Some(backoff) = tracker.next_delay() {
        let _ = params.tx.send(ReconnectUpdate::Progress {
            attempt: tracker.attempt(),
            remaining_secs: tracker.remaining_secs(),
        });
        params.wake_ui.request_repaint();

        wait_before_reconnect_attempt(
            rate_limit_wait.take(),
            backoff,
            tracker.remaining(),
            &params.retry_notify,
        )
        .await;

        if tracker.is_expired() {
            break;
        }

        let _ = params.tx.send(ReconnectUpdate::Progress {
            attempt: tracker.attempt(),
            remaining_secs: tracker.remaining_secs(),
        });
        params.wake_ui.request_repaint();

        let rem = tracker.remaining();
        if rem.is_zero() {
            break;
        }

        let attempt_res = try_reconnect_once(&params, rem).await;
        // Consume any permit buffered while the handshake attempt itself was already in flight.
        drain_retry_notify(&params.retry_notify).await;

        match attempt_res {
            Ok(Ok(connected)) => {
                let _ = params.tx.send(connected);
                params.wake_ui.request_repaint();
                return;
            }
            Ok(Err(err)) => {
                // Honor host auth rate-limit cooldown rather than hammering handshakes; fail
                // fast if the required wait already exceeds the remaining reconnect budget.
                if let Some(wait) = lanremote_core::rate_limit_retry_after(&err) {
                    if wait >= tracker.remaining() {
                        let _ = params.tx.send(ReconnectUpdate::Failed {
                            reason: format!("{err:#}"),
                        });
                        params.wake_ui.request_repaint();
                        return;
                    }
                    rate_limit_wait = Some(wait);
                } else if is_fatal_connect_error(&err) {
                    let _ = params.tx.send(ReconnectUpdate::Failed {
                        reason: format!("{err:#}"),
                    });
                    params.wake_ui.request_repaint();
                    return;
                }
                last_err = format!("{err:#}");
            }
            Err(_) => break,
        }
    }

    let _ = params.tx.send(ReconnectUpdate::Failed { reason: last_err });
    params.wake_ui.request_repaint();
}

/// Replay post-handshake session overrides not already transmitted via `ClientOptions`.
fn replay_session_snapshot(client: &LanRemoteClient, snap: &SessionSnapshot) {
    if snap.display_explicitly_selected && snap.active_display_id != 0 {
        client.select_display(snap.active_display_id);
    }
    if !matches!(snap.resolution_mode, ResolutionMode::Native) {
        client.set_resolution(snap.resolution_mode.clone());
    }
    client.set_audio_volume(snap.audio_volume);
    if let Some((priv_en, block_input)) = snap.privacy_blackout {
        client.set_privacy_blackout(priv_en, block_input);
    }
    client.request_keyframe();
}

fn save_color_image_png(path: &std::path::Path, image: &egui::ColorImage) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::create(path)?;
    let w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(image.as_raw())?;
    Ok(())
}

impl LanRemoteApp {
    fn shutdown(&mut self) {
        self.cancel_connect_task();
        if let Some(task) = self.host_ev_forward_task.take() {
            task.abort();
        }
        if let Some(task) = self.client_ev_forward_task.take() {
            task.abort();
        }
        self.disconnect_session();
        self.stop_host();
        self.tray = None;
    }
}

impl Drop for LanRemoteApp {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::{decide_close_action, CloseAction};

    #[test]
    fn close_action_allows_exit_when_quit_requested() {
        assert_eq!(decide_close_action(true, false, true), CloseAction::AllowExit);
        assert_eq!(decide_close_action(true, true, true), CloseAction::AllowExit);
        assert_eq!(decide_close_action(true, false, false), CloseAction::AllowExit);
    }

    #[test]
    fn close_action_disconnects_when_session_active() {
        assert_eq!(
            decide_close_action(false, true, true),
            CloseAction::DisconnectSession
        );
        assert_eq!(
            decide_close_action(false, true, false),
            CloseAction::DisconnectSession
        );
    }

    #[test]
    fn close_action_hides_to_tray_or_exits_on_home() {
        assert_eq!(
            decide_close_action(false, false, true),
            CloseAction::HideToTray
        );
        assert_eq!(
            decide_close_action(false, false, false),
            CloseAction::AllowExit
        );
    }

    #[test]
    fn wol_online_detection_matches_dual_nic_host_with_saved_mac_override() {
        use super::find_woken_device_name;
        use lanremote_core::{AppConfig, DiscoveredDevice};
        use std::net::{IpAddr, Ipv4Addr};
        use std::time::{Duration, Instant};

        let mut cfg = AppConfig::default();
        cfg.upsert_saved_peer(
            "Studio-Workstation".into(),
            "192.168.1.50:29480".into(),
            "windows".into(),
            Some("fp-dual-nic".into()),
            None,
        )
        .unwrap();
        // User manually configured motherboard wired WoL MAC_A.
        cfg.set_saved_peer_mac(
            "192.168.1.50:29480",
            Some("fp-dual-nic"),
            Some("02:11:22:33:44:01"),
        )
        .unwrap();

        let wake_started = Instant::now();
        let post_wake = wake_started + Duration::from_millis(50);

        // Host wakes up and advertises primary active Wi-Fi NIC MAC_B via mDNS.
        let dual_nic_dev = DiscoveredDevice {
            id: "dev-1".into(),
            fullname: "Studio-Workstation._lanremote._udp.local.".into(),
            name: "Studio-Workstation".into(),
            os: "windows".into(),
            addr: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
            port: 29480,
            fingerprint: "fp-dual-nic".into(),
            auth_modes: "pin,pwd".into(),
            resolution: "3840x2160".into(),
            mac_addr: Some("02:11:22:33:44:02".into()),
            last_seen: post_wake,
        };

        assert_eq!(
            find_woken_device_name(
                std::slice::from_ref(&dual_nic_dev),
                &cfg,
                "02:11:22:33:44:01",
                wake_started,
            ),
            Some("Studio-Workstation".into())
        );

        // Pre-sleep mDNS cache entries observed before `wake_started` are ignored.
        let mut stale_dev = dual_nic_dev;
        stale_dev.last_seen = wake_started - Duration::from_millis(10);
        assert_eq!(
            find_woken_device_name(&[stale_dev], &cfg, "02:11:22:33:44:01", wake_started),
            None
        );
    }

    #[tokio::test]
    async fn rate_limit_cooldown_cannot_be_bypassed_by_retry_notify() {
        use super::{drain_retry_notify, wait_before_reconnect_attempt};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let notify = Arc::new(tokio::sync::Notify::new());

        // Pre-buffer a stale permit (as if "Retry Now" was clicked during an in-flight handshake).
        notify.notify_one();
        drain_retry_notify(&notify).await;

        // Buffer another permit right before entering mandatory RateLimited wait AND click again mid-wait.
        notify.notify_one();
        let notify_bg = Arc::clone(&notify);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            notify_bg.notify_one();
        });

        let start = Instant::now();
        wait_before_reconnect_attempt(
            Some(Duration::from_millis(80)),
            Duration::from_millis(10),
            Duration::from_secs(5),
            &notify,
        )
        .await;
        assert!(
            start.elapsed() >= Duration::from_millis(70),
            "mandatory RateLimited sleep finished early at {:?}",
            start.elapsed()
        );

        // Verify the mid-cooldown click permit was also drained so the next normal backoff doesn't skip 0ms.
        let next_start = Instant::now();
        wait_before_reconnect_attempt(
            None,
            Duration::from_millis(45),
            Duration::from_secs(5),
            &notify,
        )
        .await;
        assert!(
            next_start.elapsed() >= Duration::from_millis(35),
            "stale permit from cooldown wait leaked into next backoff: {:?}",
            next_start.elapsed()
        );
    }

    #[test]
    fn process_fps_raw_events_forwards_strips_and_tracks_buttons() {
        use super::{mouse_btn_bit, process_fps_raw_events};
        use lanremote_protocol::{InputEvent, MouseButton};

        let mut events = vec![
            egui::Event::PointerMoved(egui::pos2(100.0, 200.0)),
            egui::Event::MouseMoved(egui::vec2(5.0, -3.0)),
            egui::Event::PointerButton {
                pos: egui::pos2(100.0, 200.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: egui::pos2(100.0, 200.0),
                button: egui::PointerButton::Extra1,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: egui::pos2(100.0, 200.0),
                button: egui::PointerButton::Extra2,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 1.5),
                modifiers: egui::Modifiers::SHIFT,
            },
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(2.0, -4.0),
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key: egui::Key::W,
                physical_key: Some(egui::Key::W),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::WindowFocused(true),
        ];

        let mut last_pos = None;
        let mut warp_skip = 0;
        let mut held = 0;
        let (out, latest_pos) = process_fps_raw_events(
            &mut events,
            2.0,
            1.5,
            800.0,
            &mut last_pos,
            &mut warp_skip,
            &mut held,
        );

        assert_eq!(latest_pos, Some(egui::pos2(100.0, 200.0)));
        assert_eq!(last_pos, Some(egui::pos2(100.0, 200.0)));
        assert_eq!(
            held,
            mouse_btn_bit(MouseButton::Left)
                | mouse_btn_bit(MouseButton::Back)
                | mouse_btn_bit(MouseButton::Forward)
        );
        // Movement must precede button events, followed by combined wheel delta.
        assert_eq!(
            out,
            vec![
                InputEvent::MouseMoveRelative { dx: 15.0, dy: -9.0 },
                InputEvent::MouseButtonRelative {
                    button: MouseButton::Left,
                    pressed: true,
                },
                InputEvent::MouseButtonRelative {
                    button: MouseButton::Back,
                    pressed: true,
                },
                InputEvent::MouseButtonRelative {
                    button: MouseButton::Forward,
                    pressed: true,
                },
                InputEvent::MouseWheel { dx: 62.0, dy: -4.0 },
            ]
        );
        // Only non-pointer events survive for egui.
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], egui::Event::Key { .. }));
        assert!(matches!(events[1], egui::Event::WindowFocused(true)));

        // Releasing primary clears only its bit.
        let mut rel_events = vec![egui::Event::PointerButton {
            pos: egui::pos2(100.0, 200.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }];
        let (out2, _) = process_fps_raw_events(
            &mut rel_events,
            2.0,
            1.5,
            800.0,
            &mut last_pos,
            &mut warp_skip,
            &mut held,
        );
        assert_eq!(
            out2,
            vec![InputEvent::MouseButtonRelative {
                button: MouseButton::Left,
                pressed: false,
            }]
        );
        assert_eq!(
            held,
            mouse_btn_bit(MouseButton::Back) | mouse_btn_bit(MouseButton::Forward)
        );
    }

    #[test]
    fn process_fps_raw_events_skips_warp_jump_and_allows_fallback_delta() {
        use super::process_fps_raw_events;
        use lanremote_protocol::InputEvent;

        let mut last_pos = Some(egui::pos2(10.0, 10.0));
        let mut warp_skip = 1;
        let mut held = 0;

        // First frame after warp ignores large synthetic jump.
        let mut warp_evs = vec![egui::Event::PointerMoved(egui::pos2(500.0, 300.0))];
        let (out1, _) = process_fps_raw_events(
            &mut warp_evs,
            1.0,
            1.0,
            600.0,
            &mut last_pos,
            &mut warp_skip,
            &mut held,
        );
        assert!(out1.is_empty());
        assert_eq!(last_pos, Some(egui::pos2(500.0, 300.0)));
        assert_eq!(warp_skip, 0);

        // Next frame without raw MouseMoved falls back to PointerMoved delta.
        let mut move_evs = vec![egui::Event::PointerMoved(egui::pos2(512.0, 296.0))];
        let (out2, _) = process_fps_raw_events(
            &mut move_evs,
            1.0,
            1.5,
            600.0,
            &mut last_pos,
            &mut warp_skip,
            &mut held,
        );
        assert_eq!(
            out2,
            vec![InputEvent::MouseMoveRelative { dx: 18.0, dy: -6.0 }]
        );
    }

    #[test]
    fn effective_remote_cursor_visible_forces_host_cursor_in_fps_mode() {
        use super::effective_remote_cursor_visible;

        assert!(!effective_remote_cursor_visible(false, false));
        assert!(effective_remote_cursor_visible(false, true));
        assert!(effective_remote_cursor_visible(true, false));
        assert!(effective_remote_cursor_visible(true, true));
    }
}
