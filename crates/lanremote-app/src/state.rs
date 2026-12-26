use crate::i18n::{self, Strings};
use crate::theme::{self, Palette, ThemeMode};
use crate::views;
use crate::widgets;
use lanremote_core::{
    AppConfig, AppLanguage, AuthManager, ClientEvent, ClientOptions, DiscoveredDevice, HostEvent,
    LanDiscovery, LanRemoteClient, LanRemoteHost, PendingApproval, ReceivedFileOffer, TlsIdentity,
    TransferProgress,
};
use lanremote_platform::{
    GpuAdapterInfo, PermissionStatus, PlatformBackend, PrivacyStatus, SystemTray, TrayEvent,
    TrayLabels,
};
use lanremote_protocol::{AuthCredentials, DisplayDescriptor, HostInfo, VideoCodec};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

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
    pub expected_fp: Option<String>,
    /// `Some(Some(pwd))` saves password, `Some(None)` clears saved password, `None` keeps existing.
    pub password_action: Option<Option<String>>,
}

pub struct ActiveSessionState {
    pub client: Arc<LanRemoteClient>,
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
    pub remote_cursor_mode: bool,
    pub video_codec: VideoCodec,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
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

    // Discovery
    pub _discovery: Option<LanDiscovery>,
    pub discovered_devices: Vec<DiscoveredDevice>,
    pub discovery_rx: Option<tokio::sync::broadcast::Receiver<Vec<DiscoveredDevice>>>,
    pub manual_endpoint: String,
    pub connect_dialog: Option<ConnectDialogState>,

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
    pub local_ips: Vec<String>,
    pub local_gpus: Vec<GpuAdapterInfo>,
    pub persist_config: bool,
    pub capture_runner: Option<UiCaptureRunner>,

    // System tray & close-button interception
    pub tray: Option<Arc<dyn SystemTray>>,
    pub tray_ev_rx: mpsc::UnboundedReceiver<TrayEvent>,
    pub hidden_to_tray: bool,
    pub window_hidden: Arc<AtomicBool>,
    pub allow_quit: bool,
}

impl LanRemoteApp {
    pub fn new(
        ctx: egui::Context,
        rt: Handle,
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
    ) -> Self {
        Self::new_with_options(ctx, rt, config, identity, platform, true)
    }

    fn new_with_options(
        ctx: egui::Context,
        rt: Handle,
        config: AppConfig,
        identity: TlsIdentity,
        platform: Arc<dyn PlatformBackend>,
        enable_tray: bool,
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

        let discovery = LanDiscovery::new(config.device_id.clone()).ok();
        let discovery_rx = discovery.as_ref().map(|d| d.subscribe());
        let permissions = platform.permissions().status();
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
                if is_approval {
                    if let Some(t) = tray_weak.as_ref().and_then(|w| w.upgrade()) {
                        t.activate_main_window();
                    }
                }
                if host_ev_tx_fwd.send(ev).is_err() {
                    break;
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
            local_ips,
            local_gpus,
            persist_config: true,
            capture_runner: None,
            tray,
            tray_ev_rx,
            hidden_to_tray: false,
            window_hidden,
            allow_quit: false,
        };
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
        let mut app = Self::new_with_options(ctx, rt, config, identity, platform, false);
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
        {
            let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
                && std::env::var_os("WINIT_UNIX_BACKEND").as_deref()
                    != Some(std::ffi::OsStr::new("x11"));
            if is_wayland {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
    }

    pub fn restore_from_tray(&mut self, ctx: &egui::Context) {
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
        let password_action = if dlg.auth_mode == AuthInputMode::Password {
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
            expected_fp: fp.clone(),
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
        if let Some(sess) = self.session.take() {
            sess.client.disconnect();
        }
        self.reset_renderer_resources();
    }

    fn drain_events(&mut self) {
        if let Some((_, since)) = &self.toast {
            if since.elapsed() >= Duration::from_secs(3) {
                self.toast = None;
            }
        }

        if self.session.is_none()
            && self.active_tab == HomeTab::Host
            && self.last_perm_check.elapsed().as_secs() >= 3
        {
            self.permissions = self.platform.permissions().status();
            self.last_perm_check = Instant::now();
        }

        if let Some(rx) = self.discovery_rx.as_mut() {
            while let Ok(list) = rx.try_recv() {
                let mut sorted = list;
                sorted.sort_by(|a, b| a.name.cmp(&b.name));
                self.discovered_devices = sorted;
            }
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
                            let (peer_ep, peer_fp) = match meta {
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
                                            self.save_config();
                                        }
                                    }
                                    (m.endpoint, resolved_fp)
                                }
                                None => (String::new(), observed_fp),
                            };
                            self.connect_dialog = None;
                            let controller_resolution = self.primary_display_resolution();
                            self.session = Some(ActiveSessionState {
                                client: Arc::new(client),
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
                                frame_wake_pending: self
                                    .pending_frame_wake_flag
                                    .take()
                                    .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false))),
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
                                remote_cursor_mode: self.config.remote_cursor_mode,
                                video_codec: self.config.video_codec,
                                target_fps: self.config.default_fps,
                                target_bitrate_kbps: self.config.default_bitrate_kbps,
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

        let mut should_close = false;
        let mut peer_to_save: Option<(String, String, String, Option<String>)> = None;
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
                        sess.displays = displays;
                        sess.active_display_id = active_display_id;
                        sess.privacy_active = privacy_active;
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
                        self.host_status_msg = Some(
                            i18n::strings(self.language).session_ended_msg(self.language, &reason),
                        );
                        should_close = true;
                    }
                }
            }
        }
        if let Some((name, endpoint, os, fingerprint)) = peer_to_save {
            if self.persist_config {
                let _ = self
                    .config
                    .upsert_saved_peer(name, endpoint, os, fingerprint, None);
                self.save_config();
            }
        }
        if should_close {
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
            self.session = None;
            self.reset_renderer_resources();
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
        let ppp = ctx.pixels_per_point();
        if sess.fps_mouse_lock {
            let mut rel = egui::Vec2::ZERO;
            for ev in &raw_input.events {
                if let egui::Event::MouseMoved(delta) = ev {
                    rel += *delta;
                }
            }
            if rel != egui::Vec2::ZERO {
                let sens = sess.fps_sensitivity;
                sess.client
                    .send_input(lanremote_protocol::InputEvent::MouseMoveRelative {
                        dx: rel.x * sens * ppp,
                        dy: rel.y * sens * ppp,
                    });
                sess.rel_sent_this_frame = true;
            }
        } else if !sess.show_hud_menu {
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

        if self.hidden_to_tray && ctx.input(|i| i.focused) {
            self.hidden_to_tray = false;
            self.window_hidden.store(false, Ordering::SeqCst);
        }

        if self.pending_approval.is_some() && self.hidden_to_tray {
            self.restore_from_tray(ctx);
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
            ctx.request_repaint_after(Duration::from_millis(500));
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
        self.session = Some(ActiveSessionState {
            client: Arc::new(client),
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
            remote_cursor_mode: false,
            video_codec: VideoCodec::H264AnnexB,
            target_fps: self.config.default_fps,
            target_bitrate_kbps: self.config.default_bitrate_kbps,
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
                        self.active_tab = HomeTab::Settings;
                        self.set_language(AppLanguage::ZhHans);
                        self.set_theme_mode(ThemeMode::Dark);
                    }
                    3 => {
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
}
