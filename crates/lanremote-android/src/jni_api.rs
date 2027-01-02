use crate::backend::{emit_event_json, register_jni_bridge, AndroidPlatformBackend};
use crate::parse_endpoint;
use jni::objects::{JByteArray, JByteBuffer, JClass, JObject, JObjectArray, JShortArray, JString};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring, JNI_TRUE};
use jni::JNIEnv;
use lanremote_core::{
    is_fatal_connect_error, send_wol, AppConfig, AuthManager, ClientEvent, ClientOptions,
    DiscoveredDevice, HostEvent, LanDiscovery, LanRemoteClient, LanRemoteHost, PendingApproval,
    ReconnectTracker, TlsIdentity,
};
use lanremote_protocol::{
    AuthCredentials, GamepadState, InputEvent, KeyEvent, Modifiers, MouseButton, ResolutionMode,
    VideoCodec,
};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

struct AndroidSessionSnapshot {
    server_addr: std::net::SocketAddr,
    expected_fp: Option<String>,
    device_id: String,
    device_name: String,
    is_password_auth: bool,
    credentials: AuthCredentials,
    options: ClientOptions,
    resolution_req: Option<ResolutionMode>,
    is_hevc: bool,
    fps: u32,
    bitrate_kbps: u32,
    auto_bitrate: bool,
    show_cursor: bool,
    audio_enabled: bool,
    audio_volume: f32,
    privacy: Option<(bool, bool)>,
}

impl AndroidSessionSnapshot {
    fn current_client_options(&self) -> ClientOptions {
        ClientOptions {
            receive_dir: self.options.receive_dir.clone(),
            clipboard_auto_sync_mb: self.options.clipboard_auto_sync_mb,
            gpu_pref: self.options.gpu_pref,
            enable_audio: self.audio_enabled,
            enable_gamepad: self.options.enable_gamepad,
            target_fps: self.fps,
            target_bitrate_kbps: self.bitrate_kbps,
            auto_bitrate: self.auto_bitrate,
            show_remote_cursor: self.show_cursor,
            video_codec: if self.is_hevc {
                VideoCodec::H265AnnexB
            } else {
                VideoCodec::H264AnnexB
            },
        }
    }
}

impl Clone for AndroidSessionSnapshot {
    fn clone(&self) -> Self {
        Self {
            server_addr: self.server_addr,
            expected_fp: self.expected_fp.clone(),
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            is_password_auth: self.is_password_auth,
            credentials: self.credentials.clone(),
            options: self.current_client_options(),
            resolution_req: self.resolution_req.clone(),
            is_hevc: self.is_hevc,
            fps: self.fps,
            bitrate_kbps: self.bitrate_kbps,
            auto_bitrate: self.auto_bitrate,
            show_cursor: self.show_cursor,
            audio_enabled: self.audio_enabled,
            audio_volume: self.audio_volume,
            privacy: self.privacy,
        }
    }
}

struct CoreState {
    rt: Runtime,
    platform: Arc<AndroidPlatformBackend>,
    config: Mutex<AppConfig>,
    config_seq: AtomicU64,
    config_disk_lock: Mutex<u64>,
    identity: TlsIdentity,
    auth: Arc<AuthManager>,
    discovery: Mutex<Option<Arc<LanDiscovery>>>,
    client: Mutex<Option<Arc<LanRemoteClient>>>,
    client_peer: Mutex<Option<(String, Option<String>)>>,
    session_snapshot: Mutex<Option<AndroidSessionSnapshot>>,
    connect_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    event_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    connect_gen: AtomicU64,
    host: Mutex<Option<Arc<LanRemoteHost>>>,
    host_connected_client: Mutex<Option<String>>,
    pending_approvals: Mutex<HashMap<String, PendingApproval>>,
    receive_dir: Mutex<PathBuf>,
}

fn flush_config_snapshot_serialized(
    disk_lock: &Mutex<u64>,
    seq: u64,
    save_fn: impl FnOnce() -> anyhow::Result<()>,
) -> bool {
    let mut disk_seq = disk_lock.lock();
    if seq <= *disk_seq {
        // A strictly newer config revision was already persisted while we waited for `disk_lock`.
        return true;
    }
    if save_fn().is_ok() {
        *disk_seq = seq;
        true
    } else {
        false
    }
}

impl CoreState {
    /// Mutate `AppConfig` inside a brief `self.config.lock()` critical section, release
    /// `self.config.lock()`, and serialize `AppConfig::save()` (`fsync`) under `config_disk_lock`
    /// (never nested with `self.config.lock()`).
    fn update_and_save_config<R>(
        &self,
        mutate: impl FnOnce(&mut AppConfig) -> (R, bool),
    ) -> (R, bool) {
        let (ret, pending) = {
            let mut guard = self.config.lock();
            let (ret, should_save) = mutate(&mut guard);
            let snap = if should_save {
                let seq = self.config_seq.fetch_add(1, Ordering::SeqCst) + 1;
                Some((seq, guard.clone()))
            } else {
                None
            };
            (ret, snap)
        };
        let Some((seq, snapshot)) = pending else {
            return (ret, false);
        };
        let saved =
            flush_config_snapshot_serialized(&self.config_disk_lock, seq, || snapshot.save());
        (ret, saved)
    }
}

static STATE: OnceLock<CoreState> = OnceLock::new();

fn active_client(st: &CoreState) -> Option<Arc<LanRemoteClient>> {
    st.client.lock().clone()
}

fn is_active_session_client(
    st: &CoreState,
    expected_gen: u64,
    client: &Arc<LanRemoteClient>,
) -> bool {
    let slot = st.client.lock();
    st.connect_gen.load(Ordering::SeqCst) == expected_gen
        && slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, client))
}

/// Atomically install `new_client` into `st.client` iff `st.connect_gen == expected_gen`.
fn try_install_active_client(
    st: &CoreState,
    expected_gen: u64,
    new_client: &Arc<LanRemoteClient>,
) -> Result<Option<Arc<LanRemoteClient>>, ()> {
    let mut slot = st.client.lock();
    if st.connect_gen.load(Ordering::SeqCst) != expected_gen {
        return Err(());
    }
    Ok(slot.replace(Arc::clone(new_client)))
}

/// Atomically bump `st.connect_gen` and remove any active client under `st.client.lock()`.
fn invalidate_active_client(st: &CoreState) -> (u64, Option<Arc<LanRemoteClient>>) {
    let mut slot = st.client.lock();
    let next_gen = st.connect_gen.fetch_add(1, Ordering::SeqCst) + 1;
    (next_gen, slot.take())
}

/// Take a slot value iff `connect_gen` still matches `expected_gen`.
fn take_slot_if_gen<T>(
    slot: &Mutex<Option<T>>,
    connect_gen: &AtomicU64,
    expected_gen: u64,
) -> Option<T> {
    let mut guard = slot.lock();
    if connect_gen.load(Ordering::SeqCst) != expected_gen {
        return None;
    }
    guard.take()
}

/// Install a task handle iff `connect_gen` still matches `expected_gen`,
/// aborting any replaced handle (or the incoming handle if superseded).
fn install_task_if_gen(
    slot: &Mutex<Option<tokio::task::JoinHandle<()>>>,
    connect_gen: &AtomicU64,
    expected_gen: u64,
    task: tokio::task::JoinHandle<()>,
) -> bool {
    let mut guard = slot.lock();
    if connect_gen.load(Ordering::SeqCst) == expected_gen {
        if let Some(prev) = guard.replace(task) {
            prev.abort();
        }
        true
    } else {
        task.abort();
        false
    }
}

/// Release tasks, peer/snapshot metadata, and gamepads for an invalidated generation,
/// skipping any slot or side effect superseded by a newer connection generation.
/// `old_client` is always disconnected because `invalidate_active_client` already popped it.
fn cleanup_invalidated_session(
    st: &CoreState,
    my_gen: u64,
    old_client: Option<Arc<LanRemoteClient>>,
) {
    if let Some(task) = take_slot_if_gen(&st.connect_task, &st.connect_gen, my_gen) {
        task.abort();
    }
    if let Some(ev_task) = take_slot_if_gen(&st.event_task, &st.connect_gen, my_gen) {
        ev_task.abort();
    }
    if let Some(client) = old_client {
        client.disconnect();
    }
    let _ = take_slot_if_gen(&st.client_peer, &st.connect_gen, my_gen);
    let _ = take_slot_if_gen(&st.session_snapshot, &st.connect_gen, my_gen);
    // Avoid clearing gamepads registered by a superseding connection generation.
    if st.connect_gen.load(Ordering::SeqCst) == my_gen {
        let _ = st.platform.clear_all_gamepads();
    }
}

/// Copy only user-editable settings from `new_cfg` into `guard`, preserving
/// Rust-owned `saved_peers`, `unattended_password_hash`, and immutable `device_id`.
fn apply_settings_patch(guard: &mut AppConfig, new_cfg: AppConfig) {
    guard.device_name = new_cfg.device_name;
    guard.listen_port = if new_cfg.listen_port == 0 {
        lanremote_protocol::DEFAULT_PORT
    } else {
        new_cfg.listen_port
    };
    guard.enable_pin_auth = new_cfg.enable_pin_auth;
    guard.auto_privacy_on_connect = new_cfg.auto_privacy_on_connect;
    guard.clipboard_auto_sync_mb = new_cfg.clipboard_auto_sync_mb;
    guard.receive_dir = new_cfg.receive_dir;
    guard.default_fps = new_cfg.default_fps;
    guard.default_bitrate_kbps = new_cfg.default_bitrate_kbps;
    guard.auto_bitrate = new_cfg.auto_bitrate;
    guard.dark_mode = new_cfg.dark_mode;
    guard.language = new_cfg.language;
    guard.gpu_preference = new_cfg.gpu_preference;
    guard.nvenc = new_cfg.nvenc;
    guard.video_codec = new_cfg.video_codec;
    guard.enable_audio = new_cfg.enable_audio;
    guard.enable_gamepad = new_cfg.enable_gamepad;
    guard.fps_mouse_sensitivity = new_cfg.fps_mouse_sensitivity;
    guard.remote_cursor_mode = new_cfg.remote_cursor_mode;
    guard.sync_host_resolution = new_cfg.sync_host_resolution;
    guard.disconnect_hotkey = new_cfg.disconnect_hotkey;
    guard.privacy_display_mode = new_cfg.privacy_display_mode;
}

/// Clear active session state iff `st.connect_gen == expected_gen`.
fn clear_session_if_gen(st: &CoreState, expected_gen: u64) -> bool {
    {
        let mut slot = st.client.lock();
        if st.connect_gen.load(Ordering::SeqCst) != expected_gen {
            return false;
        }
        *slot = None;
    }
    {
        let mut peer_slot = st.client_peer.lock();
        if st.connect_gen.load(Ordering::SeqCst) == expected_gen {
            *peer_slot = None;
        }
    }
    {
        let mut snap_slot = st.session_snapshot.lock();
        if st.connect_gen.load(Ordering::SeqCst) == expected_gen {
            *snap_slot = None;
        }
    }
    let _ = st.platform.clear_all_gamepads();
    true
}

#[derive(Serialize)]
struct DiscoveredDto {
    id: String,
    name: String,
    os: String,
    addr: String,
    port: u16,
    endpoint: String,
    fingerprint: String,
    auth_modes: String,
    resolution: String,
    mac_addr: Option<String>,
}

impl From<DiscoveredDevice> for DiscoveredDto {
    fn from(d: DiscoveredDevice) -> Self {
        let ep = d.endpoint();
        Self {
            id: d.id,
            name: d.name,
            os: d.os,
            addr: d.addr.to_string(),
            port: d.port,
            endpoint: ep,
            fingerprint: d.fingerprint,
            auth_modes: d.auth_modes,
            resolution: d.resolution,
            mac_addr: d.mac_addr,
        }
    }
}

fn normalize_fingerprint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn jstr_to_string(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn to_jstring(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn btn_from_int(b: jint) -> MouseButton {
    match b {
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        _ => MouseButton::Left,
    }
}

fn mods_from_int(m: jint) -> Modifiers {
    Modifiers {
        shift: (m & 1) != 0,
        ctrl: (m & 2) != 0,
        alt: (m & 4) != 0,
        meta: (m & 8) != 0,
    }
}

fn init_logging() {
    #[cfg(target_os = "android")]
    {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("LANRemoteRust"),
        );
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    bridge_obj: JObject,
    files_dir: JString,
    download_dir: JString,
    device_name: JString,
) -> jboolean {
    init_logging();
    if !register_jni_bridge(&mut env, bridge_obj) {
        return 0;
    }

    let cfg_dir = PathBuf::from(jstr_to_string(&mut env, &files_dir));
    let dl_dir = PathBuf::from(jstr_to_string(&mut env, &download_dir));
    let model_name = jstr_to_string(&mut env, &device_name);

    if STATE.get().is_some() {
        return JNI_TRUE;
    }

    lanremote_core::init_crypto();
    let _ = std::fs::create_dir_all(&cfg_dir);
    let _ = std::fs::create_dir_all(&dl_dir);
    lanremote_core::config::set_config_dir(cfg_dir.clone());

    let mut cfg = AppConfig::load_or_create().unwrap_or_default();
    if cfg.device_name == "LANRemote-Device" || cfg.device_name.is_empty() || cfg.device_name == "localhost" {
        if !model_name.is_empty() {
            cfg.device_name = model_name;
        }
    }
    if !dl_dir.as_os_str().is_empty() {
        cfg.receive_dir = dl_dir.clone();
    }
    let _ = cfg.save();

    let identity = match TlsIdentity::load_or_create(&cfg_dir, &cfg.device_name) {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("TLS identity init failed: {e}");
            return 0;
        }
    };
    let auth = Arc::new(AuthManager::new(
        cfg.enable_pin_auth,
        cfg.unattended_password_hash.clone(),
        false,
    ));
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .thread_name("lanremote-rt")
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("Tokio runtime init failed: {e}");
            return 0;
        }
    };

    let _ = STATE.set(CoreState {
        rt,
        platform: Arc::new(AndroidPlatformBackend::new()),
        config: Mutex::new(cfg),
        config_seq: AtomicU64::new(0),
        config_disk_lock: Mutex::new(0),
        identity,
        auth,
        discovery: Mutex::new(None),
        client: Mutex::new(None),
        client_peer: Mutex::new(None),
        session_snapshot: Mutex::new(None),
        connect_task: Mutex::new(None),
        event_task: Mutex::new(None),
        connect_gen: AtomicU64::new(0),
        host: Mutex::new(None),
        host_connected_client: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        receive_dir: Mutex::new(dl_dir),
    });

    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeGetConfigJson(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(st) = STATE.get() else {
        return to_jstring(&mut env, "{}");
    };
    let json = serde_json::to_string(&*st.config.lock()).unwrap_or_else(|_| "{}".into());
    to_jstring(&mut env, &json)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSaveConfigJson(
    mut env: JNIEnv,
    _class: JClass,
    config_json: JString,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let raw = jstr_to_string(&mut env, &config_json);
    let Ok(new_cfg) = serde_json::from_str::<AppConfig>(&raw) else {
        return 0;
    };
    // Patch only user-editable settings so concurrent Rust updates to `saved_peers`
    // or `unattended_password_hash` are never overwritten by a stale Kotlin snapshot.
    let (_, saved) = st.update_and_save_config(|guard| {
        apply_settings_patch(guard, new_cfg);
        ((), true)
    });
    if saved {
        let updated_cfg = st.config.lock().clone();
        if let Some(host) = st.host.lock().clone() {
            host.update_config(updated_cfg);
        }
    }
    u8::from(saved)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetUnattendedPassword(
    mut env: JNIEnv,
    _class: JClass,
    password: JString,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let pwd = jstr_to_string(&mut env, &password);
    if pwd.is_empty() {
        return 0;
    }
    let Ok(hash) = st.auth.set_password(Some(&pwd)) else {
        return 0;
    };
    let (_, saved) = st.update_and_save_config(|cfg| {
        cfg.unattended_password_hash = hash;
        ((), true)
    });
    u8::from(saved)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeClearUnattendedPassword(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let _ = st.auth.set_password(None);
    let (_, saved) = st.update_and_save_config(|cfg| {
        cfg.unattended_password_hash = None;
        ((), true)
    });
    u8::from(saved)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeGetSavedPassword(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    fingerprint: JString,
) -> jstring {
    let Some(st) = STATE.get() else {
        return to_jstring(&mut env, "");
    };
    let ep = jstr_to_string(&mut env, &endpoint);
    let canonical_ep = parse_endpoint(&ep, lanremote_protocol::DEFAULT_PORT)
        .map(|a| a.to_string())
        .unwrap_or(ep);
    let fp = jstr_to_string(&mut env, &fingerprint);
    let fp_opt = normalize_fingerprint(&fp);
    let pwd = st
        .config
        .lock()
        .find_saved_password(&canonical_ep, fp_opt.as_deref())
        .unwrap_or_default();
    to_jstring(&mut env, &pwd)
}

fn sync_discovered_macs(st: &CoreState, list: &[DiscoveredDto]) {
    let _ = st.update_and_save_config(|cfg| {
        let mut updated = false;
        for d in list {
            if let Some(mac) = d.mac_addr.as_deref() {
                let fp = normalize_fingerprint(&d.fingerprint);
                if cfg.sync_discovered_mac(&d.endpoint, fp.as_deref(), mac) {
                    updated = true;
                }
            }
        }
        ((), updated)
    });
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeStartDiscovery(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    if st.discovery.lock().is_some() {
        return JNI_TRUE;
    }
    let dev_id = st.config.lock().device_id.clone();
    let Ok(disc) = LanDiscovery::new(dev_id) else {
        return 0;
    };
    let disc = Arc::new(disc);
    let mut rx = {
        let mut guard = st.discovery.lock();
        if guard.is_some() {
            return JNI_TRUE;
        }
        let rx = disc.subscribe();
        *guard = Some(Arc::clone(&disc));
        rx
    };

    st.rt.spawn(async move {
        while let Ok(devices) = rx.recv().await {
            let list: Vec<DiscoveredDto> = devices.into_iter().map(Into::into).collect();
            if let Some(st_ref) = STATE.get() {
                sync_discovered_macs(st_ref, &list);
            }
            let ev = json!({
                "type": "discovered",
                "devices": list,
            });
            emit_event_json(&ev.to_string());
        }
    });
    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeGetDiscoveredJson(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(st) = STATE.get() else {
        return to_jstring(&mut env, "[]");
    };
    // Keep getter read-only; background discovery task in `nativeStartDiscovery` syncs MACs off UI thread.
    let list: Vec<DiscoveredDto> = st
        .discovery
        .lock()
        .as_ref()
        .map(|d| d.list_devices().into_iter().map(Into::into).collect())
        .unwrap_or_default();
    let s = serde_json::to_string(&list).unwrap_or_else(|_| "[]".into());
    to_jstring(&mut env, &s)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeWakePeer(
    mut env: JNIEnv,
    _class: JClass,
    mac_addr: JString,
    endpoint: JString,
) -> jboolean {
    let mac = jstr_to_string(&mut env, &mac_addr);
    let ep = jstr_to_string(&mut env, &endpoint);
    let ep_trimmed = ep.trim();
    u8::from(
        send_wol(
            &mac,
            (!ep_trimmed.is_empty()).then_some(ep_trimmed),
            None,
        )
        .is_ok(),
    )
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetSavedPeerMac(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    mac_addr: JString,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let ep = jstr_to_string(&mut env, &endpoint);
    let mac = jstr_to_string(&mut env, &mac_addr);
    let (changed, saved) = st.update_and_save_config(|cfg| {
        let ok = matches!(cfg.set_saved_peer_mac(&ep, None, Some(&mac)), Ok(true));
        (ok, ok)
    });
    u8::from(changed && saved)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeUpdateDisplayMetrics(
    _env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
    refresh_hz: jint,
    density_dpi: jint,
) {
    if let Some(st) = STATE.get() {
        st.platform.update_display_metrics(
            width.max(320) as u32,
            height.max(240) as u32,
            refresh_hz.max(30) as u32,
            density_dpi.max(80) as u32,
        );
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetPermissions(
    _env: JNIEnv,
    _class: JClass,
    screen_capture: jboolean,
    accessibility: jboolean,
) {
    if let Some(st) = STATE.get() {
        st.platform
            .set_permission_flags(screen_capture != 0, accessibility != 0);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeStartHost(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    if st.host.lock().is_some() {
        return JNI_TRUE;
    }
    let cfg = st.config.lock().clone();
    let id = st.identity.clone();
    let plat = Arc::clone(&st.platform);
    let auth = Arc::clone(&st.auth);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<HostEvent>();

    let res = st.rt.block_on(async move {
        LanRemoteHost::start(cfg, id, plat, auth, true, ev_tx).await
    });
    let host = match res {
        Ok(h) => h,
        Err(e) => {
            emit_event_json(&json!({ "type": "host_error", "message": format!("{e:#}") }).to_string());
            return 0;
        }
    };

    let ips = lanremote_core::list_local_lan_ips();
    let port = host.local_port();
    let fp = lanremote_core::tls::short_fingerprint(host.fingerprint());
    let pin = st.auth.current_pin();
    *st.host.lock() = Some(Arc::new(host));

    emit_event_json(
        &json!({
            "type": "host_started",
            "port": port,
            "ips": ips,
            "fingerprint": fp,
            "pin": pin,
        })
        .to_string(),
    );

    st.rt.spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            let Some(st_ref) = STATE.get() else { break };
            match ev {
                HostEvent::ApprovalRequested(req) => {
                    let id = req.id.clone();
                    let name = req.client_name.clone();
                    let ip = req.client_ip.clone();
                    st_ref.pending_approvals.lock().insert(id.clone(), req);
                    emit_event_json(
                        &json!({
                            "type": "host_approval",
                            "id": id,
                            "client_name": name,
                            "client_ip": ip,
                        })
                        .to_string(),
                    );
                }
                HostEvent::ClientConnected { name, addr } => {
                    *st_ref.host_connected_client.lock() = Some(name.clone());
                    emit_event_json(
                        &json!({
                            "type": "host_client_connected",
                            "name": name,
                            "addr": addr.to_string(),
                        })
                        .to_string(),
                    );
                }
                HostEvent::ClientDisconnected { reason } => {
                    *st_ref.host_connected_client.lock() = None;
                    emit_event_json(
                        &json!({
                            "type": "host_client_disconnected",
                            "reason": reason,
                        })
                        .to_string(),
                    );
                }
                HostEvent::PrivacyChanged(ps) => {
                    emit_event_json(
                        &json!({
                            "type": "host_privacy",
                            "active": ps.active,
                        })
                        .to_string(),
                    );
                }
                HostEvent::TransferProgress(p) => {
                    emit_event_json(
                        &json!({
                            "type": "transfer_progress",
                            "transfer_id": p.transfer_id,
                            "direction": format!("{:?}", p.direction),
                            "current_file": p.current_file,
                            "bytes_done": p.bytes_done,
                            "total_bytes": p.total_bytes,
                            "finished": p.finished,
                            "error": p.error,
                        })
                        .to_string(),
                    );
                }
                HostEvent::ClipboardNotice(msg) => {
                    emit_event_json(&json!({ "type": "notice", "message": msg }).to_string());
                }
                HostEvent::Error(err) => {
                    emit_event_json(&json!({ "type": "host_error", "message": err }).to_string());
                }
                HostEvent::Started { .. } => {}
            }
        }
    });
    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeStopHost(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        let host_opt = st.host.lock().take();
        if let Some(host) = host_opt {
            host.stop();
        }
        *st.host_connected_client.lock() = None;
        st.pending_approvals.lock().clear();
        emit_event_json(&json!({ "type": "host_stopped" }).to_string());
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeGetHostStatusJson(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(st) = STATE.get() else {
        return to_jstring(&mut env, "{}");
    };
    let host_opt = st.host.lock().clone();
    let payload = if let Some(host) = host_opt.as_ref() {
        let connected_client = st.host_connected_client.lock().clone();
        json!({
            "running": true,
            "port": host.local_port(),
            "ips": lanremote_core::list_local_lan_ips(),
            "fingerprint": lanremote_core::tls::short_fingerprint(host.fingerprint()),
            "pin": st.auth.current_pin(),
            "connected_client": connected_client,
            "privacy_active": host.privacy_active(),
        })
    } else {
        json!({
            "running": false,
            "pin": st.auth.current_pin(),
        })
    };
    to_jstring(&mut env, &payload.to_string())
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeDisconnectHostClient(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        let host_opt = st.host.lock().clone();
        if let Some(host) = host_opt {
            let _ = host.disconnect_client("被控端已退出控制");
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeDisableHostPrivacy(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        if let Some(host) = st.host.lock().clone() {
            host.disable_privacy();
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeRefreshPin(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(st) = STATE.get() else {
        return to_jstring(&mut env, "");
    };
    let pin = st.auth.refresh_pin();
    to_jstring(&mut env, &pin)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeRespondApproval(
    mut env: JNIEnv,
    _class: JClass,
    id: JString,
    approve: jboolean,
) {
    let Some(st) = STATE.get() else { return };
    let key = jstr_to_string(&mut env, &id);
    let req_opt = st.pending_approvals.lock().remove(&key);
    if let Some(req) = req_opt {
        let _ = req.respond.send(approve != 0);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeOnEncodedVideoPacket(
    env: JNIEnv,
    _class: JClass,
    data: JByteArray,
    width: jint,
    height: jint,
    pts_us: jlong,
    is_keyframe: jboolean,
    is_hevc: jboolean,
) {
    let Some(st) = STATE.get() else { return };
    let Ok(bytes) = env.convert_byte_array(data) else {
        return;
    };
    st.platform.push_encoded_video_packet(
        bytes,
        width.max(0) as u32,
        height.max(0) as u32,
        pts_us.max(0) as u64,
        is_keyframe != 0,
        is_hevc != 0,
    );
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeOnEncodedVideoBuffer(
    env: JNIEnv,
    _class: JClass,
    buf: JByteBuffer,
    offset: jint,
    size: jint,
    csd: JByteArray,
    width: jint,
    height: jint,
    pts_us: jlong,
    is_keyframe: jboolean,
    is_hevc: jboolean,
) {
    let Some(st) = STATE.get() else { return };
    if offset < 0 || size <= 0 || buf.is_null() {
        return;
    }
    let off = offset as usize;
    let len = size as usize;
    let Ok(ptr) = env.get_direct_buffer_address(&buf) else {
        return;
    };
    let Ok(cap) = env.get_direct_buffer_capacity(&buf) else {
        return;
    };
    if off.checked_add(len).is_none_or(|end| end > cap) {
        tracing::warn!("ignoring out-of-bounds encoded video buffer (off={off}, len={len}, cap={cap})");
        return;
    }
    let csd_bytes = if csd.is_null() {
        None
    } else {
        env.convert_byte_array(&csd).ok()
    };
    let total_len = len + csd_bytes.as_ref().map_or(0, Vec::len);
    let mut out = Vec::with_capacity(total_len);
    if let Some(prefix) = csd_bytes {
        out.extend_from_slice(&prefix);
    }
    // Safety: bounds verified against `get_direct_buffer_capacity` above, and buffer stays valid during JNI call.
    let slice = unsafe { std::slice::from_raw_parts(ptr.add(off), len) };
    out.extend_from_slice(slice);
    st.platform.push_encoded_video_packet(
        out,
        width.max(0) as u32,
        height.max(0) as u32,
        pts_us.max(0) as u64,
        is_keyframe != 0,
        is_hevc != 0,
    );
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeRequestKeyframe(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.request_keyframe();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeOnCapturedAudioPcm(
    env: JNIEnv,
    _class: JClass,
    pcm: JShortArray,
) {
    let Some(st) = STATE.get() else { return };
    let Ok(len) = env.get_array_length(&pcm) else {
        return;
    };
    if len <= 0 {
        return;
    }
    let mut buf = vec![0i16; len as usize];
    if env.get_short_array_region(&pcm, 0, &mut buf).is_ok() {
        st.platform.push_captured_audio_pcm(&buf);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeOnClipboardChanged(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        st.platform.notify_clipboard_changed();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeConnect(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    fingerprint: JString,
    auth_mode: JString,
    secret: JString,
    remember_password: jboolean,
) {
    let Some(st) = STATE.get() else { return };
    let ep_str = jstr_to_string(&mut env, &endpoint);
    let fp_str = jstr_to_string(&mut env, &fingerprint);
    let mode = jstr_to_string(&mut env, &auth_mode);
    let sec = jstr_to_string(&mut env, &secret);
    let remember = remember_password != 0;

    let Some(addr) = parse_endpoint(&ep_str, lanremote_protocol::DEFAULT_PORT) else {
        emit_event_json(&json!({ "type": "connect_error", "message": "无效的 IP 或端口" }).to_string());
        return;
    };
    let canonical_ep = addr.to_string();
    let fp_opt = normalize_fingerprint(&fp_str);

    let is_password_auth = mode == "password";
    let cfg = st.config.lock().clone();
    let creds = if is_password_auth {
        AuthCredentials::Password {
            password: sec.clone(),
            client_name: cfg.device_name.clone(),
        }
    } else {
        AuthCredentials::Pin {
            code: sec.chars().filter(|c| !c.is_whitespace()).collect(),
            client_name: cfg.device_name.clone(),
        }
    };

    let receive_dir = st.receive_dir.lock().clone();
    let options = ClientOptions {
        receive_dir: receive_dir.clone(),
        clipboard_auto_sync_mb: cfg.clipboard_auto_sync_mb,
        gpu_pref: cfg.gpu_preference,
        enable_audio: cfg.enable_audio,
        enable_gamepad: cfg.enable_gamepad,
        target_fps: cfg.default_fps,
        target_bitrate_kbps: cfg.default_bitrate_kbps,
        auto_bitrate: cfg.auto_bitrate,
        show_remote_cursor: cfg.remote_cursor_mode,
        video_codec: cfg.video_codec,
    };
    let snapshot_options = ClientOptions {
        receive_dir,
        clipboard_auto_sync_mb: cfg.clipboard_auto_sync_mb,
        gpu_pref: cfg.gpu_preference,
        enable_audio: cfg.enable_audio,
        enable_gamepad: cfg.enable_gamepad,
        target_fps: cfg.default_fps,
        target_bitrate_kbps: cfg.default_bitrate_kbps,
        auto_bitrate: cfg.auto_bitrate,
        show_remote_cursor: cfg.remote_cursor_mode,
        video_codec: cfg.video_codec,
    };
    let plat = Arc::clone(&st.platform);
    let dev_id = cfg.device_id.clone();
    let dev_name = cfg.device_name.clone();
    let snapshot_dev_id = dev_id.clone();
    let snapshot_dev_name = dev_name.clone();
    let snapshot_creds = creds.clone();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let ep_for_save = canonical_ep.clone();
    let fp_for_save = fp_opt.clone();

    let (my_gen, prev_client) = invalidate_active_client(st);
    if let Some(prev) = take_slot_if_gen(&st.connect_task, &st.connect_gen, my_gen) {
        prev.abort();
    }
    if let Some(prev) = take_slot_if_gen(&st.event_task, &st.connect_gen, my_gen) {
        prev.abort();
    }
    if let Some(old) = prev_client {
        old.disconnect();
    }
    let _ = take_slot_if_gen(&st.client_peer, &st.connect_gen, my_gen);
    let _ = take_slot_if_gen(&st.session_snapshot, &st.connect_gen, my_gen);

    let task = st.rt.spawn(async move {
        let Some(st_ref) = STATE.get() else { return };
        match LanRemoteClient::connect(
            addr,
            fp_opt,
            dev_id,
            dev_name,
            creds,
            options,
            plat,
            ev_tx,
            None,
        )
        .await
        {
            Ok(client) => {
                let mut resolved_fp = client.peer_fingerprint().or(fp_for_save);
                let mut client_arc = Arc::new(client);
                let prev_installed = match try_install_active_client(st_ref, my_gen, &client_arc) {
                    Ok(prev) => prev,
                    Err(()) => {
                        client_arc.disconnect();
                        return;
                    }
                };
                // Disconnect the replaced client immediately because `try_install_active_client`
                // already popped it from `st_ref.client` before any later early return.
                if let Some(old) = prev_installed {
                    old.disconnect();
                }
                if let Some(ev) = take_slot_if_gen(&st_ref.event_task, &st_ref.connect_gen, my_gen)
                {
                    ev.abort();
                }
                if st_ref.connect_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                {
                    let mut peer_slot = st_ref.client_peer.lock();
                    if st_ref.connect_gen.load(Ordering::SeqCst) != my_gen {
                        return;
                    }
                    *peer_slot = Some((ep_for_save.clone(), resolved_fp.clone()));
                }
                {
                    let mut snap_slot = st_ref.session_snapshot.lock();
                    if st_ref.connect_gen.load(Ordering::SeqCst) != my_gen {
                        return;
                    }
                    *snap_slot = Some(AndroidSessionSnapshot {
                        server_addr: addr,
                        expected_fp: resolved_fp.clone(),
                        device_id: snapshot_dev_id,
                        device_name: snapshot_dev_name,
                        is_password_auth,
                        credentials: snapshot_creds,
                        options: snapshot_options,
                        resolution_req: None,
                        is_hevc: cfg.video_codec == VideoCodec::H265AnnexB,
                        fps: cfg.default_fps,
                        bitrate_kbps: cfg.default_bitrate_kbps,
                        auto_bitrate: cfg.auto_bitrate,
                        show_cursor: cfg.remote_cursor_mode,
                        audio_enabled: cfg.enable_audio,
                        audio_volume: 1.0,
                        privacy: None,
                    });
                }
                if is_password_auth && remember && !sec.is_empty() {
                    let _ = st_ref.update_and_save_config(|c| {
                        let _ = c.upsert_saved_peer(
                            ep_for_save.clone(),
                            ep_for_save.clone(),
                            "unknown".into(),
                            resolved_fp.clone(),
                            Some(Some(&sec)),
                        );
                        ((), true)
                    });
                }
                // Re-verify generation after any `save()` (`fsync`) so a concurrent cancel/disconnect
                // cannot emit a stale `"connected"` event or install a ghost event loop.
                if !is_active_session_client(st_ref, my_gen, &client_arc) {
                    return;
                }
                let mut ev_rx = ev_rx;
                emit_event_json(
                    &json!({
                        "type": "connected",
                        "endpoint": ep_for_save,
                    })
                    .to_string(),
                );
                let ev_handle = st_ref.rt.spawn(async move {
                    let Some(st_ev) = STATE.get() else { return };
                    'session_loop: loop {
                        while let Some(ev) = ev_rx.recv().await {
                            match ev {
                                ClientEvent::SessionReady {
                                    host_info,
                                    displays,
                                    active_display_id,
                                    privacy_active,
                                    width,
                                    height,
                                } => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    let discovered = st_ev
                                        .discovery
                                        .lock()
                                        .as_ref()
                                        .map(|d| d.list_devices())
                                        .unwrap_or_default();
                                    let host_name_save = host_info.device_name.clone();
                                    let host_os_save = host_info.os.clone();
                                    let ep_save = ep_for_save.clone();
                                    let fp_save = resolved_fp.clone();
                                    let _ = st_ev.update_and_save_config(|c| {
                                        let _ = c.upsert_saved_peer(
                                            host_name_save,
                                            ep_save,
                                            host_os_save,
                                            fp_save,
                                            None,
                                        );
                                        for d in discovered {
                                            if let Some(mac) = d.mac_addr.as_deref() {
                                                let dfp = normalize_fingerprint(&d.fingerprint);
                                                let _ = c.sync_discovered_mac(
                                                    &d.endpoint(),
                                                    dfp.as_deref(),
                                                    mac,
                                                );
                                            }
                                        }
                                        ((), true)
                                    });
                                    // Re-verify `connect_gen == my_gen` and active `Arc` pointer
                                    // after `save()` (`fsync`) before emitting `session_ready`.
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "session_ready",
                                            "host_name": host_info.device_name,
                                            "host_os": host_info.os,
                                            "encoder_name": host_info.encoder_name,
                                            "displays": displays,
                                            "active_display_id": active_display_id,
                                            "privacy_active": privacy_active,
                                            "width": width,
                                            "height": height,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::ResolutionApplied {
                                    width,
                                    height,
                                    host_mode_changed,
                                } => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "resolution_applied",
                                            "width": width,
                                            "height": height,
                                            "host_mode_changed": host_mode_changed,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::PrivacyStateChanged { enabled, .. } => {
                                    {
                                        let mut snap_guard = st_ev.session_snapshot.lock();
                                        if st_ev.connect_gen.load(Ordering::SeqCst) != my_gen {
                                            break 'session_loop;
                                        }
                                        if !enabled {
                                            if let Some(snap) = snap_guard.as_mut() {
                                                if snap.privacy.is_some_and(|(on, _)| on) {
                                                    snap.privacy = Some((false, false));
                                                }
                                            }
                                        }
                                    }
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "privacy_changed",
                                            "enabled": enabled,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::ClipboardNotice(msg) => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({ "type": "notice", "message": msg }).to_string(),
                                    );
                                }
                                ClientEvent::LargeFileOffer(offer) => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "file_offer",
                                            "transfer_id": offer.transfer_id,
                                            "count": offer.entries.len(),
                                            "total_bytes": offer.total_bytes,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::TransferProgress(p) => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "transfer_progress",
                                            "transfer_id": p.transfer_id,
                                            "direction": format!("{:?}", p.direction),
                                            "current_file": p.current_file,
                                            "bytes_done": p.bytes_done,
                                            "total_bytes": p.total_bytes,
                                            "finished": p.finished,
                                            "error": p.error,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::GamepadStatus { supported, message } => {
                                    if !is_active_session_client(st_ev, my_gen, &client_arc) {
                                        break 'session_loop;
                                    }
                                    emit_event_json(
                                        &json!({
                                            "type": "gamepad_status",
                                            "supported": supported,
                                            "message": message,
                                        })
                                        .to_string(),
                                    );
                                }
                                ClientEvent::Disconnected(reason) => {
                                    let is_current = {
                                        let mut slot = st_ev.client.lock();
                                        let matches = slot
                                            .as_ref()
                                            .is_some_and(|cur| Arc::ptr_eq(cur, &client_arc))
                                            && st_ev.connect_gen.load(Ordering::SeqCst) == my_gen;
                                        if matches {
                                            *slot = None;
                                        }
                                        matches
                                    };
                                    let disc_kind = client_arc.disconnect_reason();
                                    client_arc.disconnect();
                                    if !is_current {
                                        break 'session_loop;
                                    }
                                    let _ = st_ev.platform.clear_all_gamepads();

                                    let can_reconnect = st_ev
                                        .session_snapshot
                                        .lock()
                                        .as_ref()
                                        .is_some_and(|snap| {
                                            disc_kind.allows_auto_reconnect(snap.is_password_auth)
                                        });

                                    if !can_reconnect {
                                        if clear_session_if_gen(st_ev, my_gen) {
                                            emit_event_json(
                                                &json!({
                                                    "type": "disconnected",
                                                    "reason": reason,
                                                })
                                                .to_string(),
                                            );
                                        }
                                        break 'session_loop;
                                    }

                                    let mut tracker = ReconnectTracker::default();
                                    let mut last_err = reason;
                                    loop {
                                        if st_ev.connect_gen.load(Ordering::SeqCst) != my_gen {
                                            break 'session_loop;
                                        }
                                        let attempt = tracker.attempt() + 1;
                                        let remaining_secs = tracker.remaining_secs();
                                        let Some(delay) = tracker.next_delay() else {
                                            if clear_session_if_gen(st_ev, my_gen) {
                                                emit_event_json(
                                                    &json!({
                                                        "type": "disconnected",
                                                        "reason": last_err,
                                                    })
                                                    .to_string(),
                                                );
                                            }
                                            break 'session_loop;
                                        };

                                        emit_event_json(
                                            &json!({
                                                "type": "reconnecting",
                                                "attempt": attempt,
                                                "remaining_secs": remaining_secs,
                                            })
                                            .to_string(),
                                        );

                                        if !delay.is_zero() {
                                            tokio::time::sleep(delay).await;
                                        }
                                        if st_ev.connect_gen.load(Ordering::SeqCst) != my_gen {
                                            break 'session_loop;
                                        }

                                        let Some(snap) = st_ev.session_snapshot.lock().clone()
                                        else {
                                            break 'session_loop;
                                        };
                                        let (new_ev_tx, new_ev_rx) =
                                            mpsc::unbounded_channel::<ClientEvent>();
                                        match LanRemoteClient::connect_for_reconnect(
                                            snap.server_addr,
                                            snap.expected_fp.clone(),
                                            snap.device_id.clone(),
                                            snap.device_name.clone(),
                                            snap.credentials.clone(),
                                            snap.current_client_options(),
                                            Arc::clone(&st_ev.platform)
                                                as Arc<dyn lanremote_platform::PlatformBackend>,
                                            new_ev_tx,
                                            None,
                                        )
                                        .await
                                        {
                                            Ok(new_client) => {
                                                let new_arc = Arc::new(new_client);
                                                let prev_reconnect = match try_install_active_client(
                                                    st_ev, my_gen, &new_arc,
                                                ) {
                                                    Ok(prev) => prev,
                                                    Err(()) => {
                                                        new_arc.disconnect();
                                                        break 'session_loop;
                                                    }
                                                };
                                                if let Some(old) = prev_reconnect {
                                                    old.disconnect();
                                                }
                                                let observed_fp = new_arc.peer_fingerprint();
                                                if let Some(fp) = &observed_fp {
                                                    resolved_fp = Some(fp.clone());
                                                }
                                                let latest_snap = {
                                                    let mut snap_slot =
                                                        st_ev.session_snapshot.lock();
                                                    if st_ev.connect_gen.load(Ordering::SeqCst)
                                                        != my_gen
                                                    {
                                                        break 'session_loop;
                                                    }
                                                    if let (Some(fp), Some(s)) =
                                                        (observed_fp, snap_slot.as_mut())
                                                    {
                                                        if s.expected_fp.is_none() {
                                                            s.expected_fp = Some(fp);
                                                        }
                                                    }
                                                    let Some(cloned) = snap_slot.clone() else {
                                                        break 'session_loop;
                                                    };
                                                    cloned
                                                };
                                                {
                                                    let mut peer_slot = st_ev.client_peer.lock();
                                                    if st_ev.connect_gen.load(Ordering::SeqCst)
                                                        != my_gen
                                                    {
                                                        break 'session_loop;
                                                    }
                                                    *peer_slot = Some((
                                                        ep_for_save.clone(),
                                                        resolved_fp.clone(),
                                                    ));
                                                }
                                                if !is_active_session_client(
                                                    st_ev, my_gen, &new_arc,
                                                ) {
                                                    break 'session_loop;
                                                }

                                                if let Some(req) = latest_snap.resolution_req {
                                                    new_arc.set_resolution(req);
                                                }
                                                if latest_snap.is_hevc != snap.is_hevc {
                                                    new_arc.set_video_codec(
                                                        if latest_snap.is_hevc {
                                                            VideoCodec::H265AnnexB
                                                        } else {
                                                            VideoCodec::H264AnnexB
                                                        },
                                                    );
                                                }
                                                if latest_snap.fps != snap.fps {
                                                    new_arc.set_fps(latest_snap.fps);
                                                }
                                                if latest_snap.bitrate_kbps != snap.bitrate_kbps {
                                                    new_arc.set_bitrate(latest_snap.bitrate_kbps);
                                                }
                                                if latest_snap.auto_bitrate != snap.auto_bitrate {
                                                    new_arc
                                                        .set_auto_bitrate(latest_snap.auto_bitrate);
                                                }
                                                if latest_snap.show_cursor != snap.show_cursor {
                                                    new_arc.set_show_remote_cursor(
                                                        latest_snap.show_cursor,
                                                    );
                                                }
                                                if latest_snap.audio_enabled != snap.audio_enabled {
                                                    new_arc.set_audio_enabled(
                                                        latest_snap.audio_enabled,
                                                    );
                                                }
                                                new_arc.set_audio_volume(latest_snap.audio_volume);
                                                if let Some((priv_on, block_local)) =
                                                    latest_snap.privacy
                                                {
                                                    new_arc
                                                        .set_privacy_blackout(priv_on, block_local);
                                                }
                                                new_arc.request_keyframe();

                                                emit_event_json(
                                                    &json!({ "type": "reconnected" }).to_string(),
                                                );

                                                client_arc = new_arc;
                                                ev_rx = new_ev_rx;
                                                continue 'session_loop;
                                            }
                                            Err(err) => {
                                                if st_ev.connect_gen.load(Ordering::SeqCst)
                                                    != my_gen
                                                {
                                                    break 'session_loop;
                                                }
                                                last_err = format!("{err:#}");
                                                if is_fatal_connect_error(&err) {
                                                    if clear_session_if_gen(st_ev, my_gen) {
                                                        emit_event_json(
                                                            &json!({
                                                                "type": "disconnected",
                                                                "reason": last_err,
                                                            })
                                                            .to_string(),
                                                        );
                                                    }
                                                    break 'session_loop;
                                                }
                                                if let Some(wait) =
                                                    lanremote_core::rate_limit_retry_after(&err)
                                                {
                                                    if wait >= tracker.remaining() {
                                                        if clear_session_if_gen(st_ev, my_gen) {
                                                            emit_event_json(
                                                                &json!({
                                                                    "type": "disconnected",
                                                                    "reason": last_err,
                                                                })
                                                                .to_string(),
                                                            );
                                                        }
                                                        break 'session_loop;
                                                    }
                                                    tokio::time::sleep(wait).await;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        break 'session_loop;
                    }
                });
                {
                    let mut ev_slot = st_ref.event_task.lock();
                    if st_ref.connect_gen.load(Ordering::SeqCst) == my_gen {
                        if let Some(prev) = ev_slot.replace(ev_handle) {
                            prev.abort();
                        }
                    } else {
                        ev_handle.abort();
                    }
                }
            }
            Err(e) => {
                if st_ref.connect_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                tracing::warn!("connect to {ep_for_save} failed: {e:#}");
                emit_event_json(
                    &json!({
                        "type": "connect_error",
                        "message": format!("{e:#}"),
                    })
                    .to_string(),
                );
            }
        }
    });
    install_task_if_gen(&st.connect_task, &st.connect_gen, my_gen, task);
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeCancelConnect(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        let (my_gen, old_client) = invalidate_active_client(st);
        cleanup_invalidated_session(st, my_gen, old_client);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeRemoveSavedPeer(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let ep = jstr_to_string(&mut env, &endpoint);
    let (removed, saved) = st.update_and_save_config(|cfg| {
        let ok = cfg.remove_saved_peer(&ep);
        (ok, ok)
    });
    u8::from(removed && saved)
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeDisconnect(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        let (my_gen, old_client) = invalidate_active_client(st);
        cleanup_invalidated_session(st, my_gen, old_client);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendMouseMove(
    _env: JNIEnv,
    _class: JClass,
    norm_x: jfloat,
    norm_y: jfloat,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.send_input(InputEvent::MouseMove { norm_x, norm_y });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendMouseButton(
    _env: JNIEnv,
    _class: JClass,
    norm_x: jfloat,
    norm_y: jfloat,
    button: jint,
    pressed: jboolean,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.send_input(InputEvent::MouseButton {
            norm_x,
            norm_y,
            button: btn_from_int(button),
            pressed: pressed != 0,
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendMouseWheel(
    _env: JNIEnv,
    _class: JClass,
    dx: jfloat,
    dy: jfloat,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.send_input(InputEvent::MouseWheel { dx, dy });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendMouseRelative(
    _env: JNIEnv,
    _class: JClass,
    dx: jfloat,
    dy: jfloat,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.send_input(InputEvent::MouseMoveRelative { dx, dy });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendMouseButtonRelative(
    _env: JNIEnv,
    _class: JClass,
    button: jint,
    pressed: jboolean,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.send_input(InputEvent::MouseButtonRelative {
            button: btn_from_int(button),
            pressed: pressed != 0,
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendKey(
    mut env: JNIEnv,
    _class: JClass,
    logical_key: JString,
    vk_code: jint,
    pressed: jboolean,
    mods: jint,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        let key = jstr_to_string(&mut env, &logical_key);
        client.send_input(InputEvent::Key(KeyEvent {
            logical_key: key,
            vk_code: vk_code.max(0) as u16,
            pressed: pressed != 0,
            modifiers: mods_from_int(mods),
        }));
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetResolution(
    mut env: JNIEnv,
    _class: JClass,
    mode: JString,
    width: jint,
    height: jint,
    apply_host_mode: jboolean,
) {
    let Some(st) = STATE.get() else {
        return;
    };
    let m = jstr_to_string(&mut env, &mode);
    let req = match m.as_str() {
        "native" => ResolutionMode::Native,
        _ => ResolutionMode::Custom {
            width: width.max(320) as u32,
            height: height.max(240) as u32,
            apply_host_mode: apply_host_mode != 0,
        },
    };
    if let Some(snap) = st.session_snapshot.lock().as_mut() {
        snap.resolution_req = Some(req.clone());
    }
    if let Some(client) = active_client(st) {
        client.set_resolution(req);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetCodec(
    _env: JNIEnv,
    _class: JClass,
    is_hevc: jboolean,
) {
    if let Some(st) = STATE.get() {
        let hevc = is_hevc != 0;
        let codec = if hevc {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.is_hevc = hevc;
        }
        if let Some(client) = active_client(st) {
            client.set_video_codec(codec);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.video_codec = codec;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetFps(
    _env: JNIEnv,
    _class: JClass,
    fps: jint,
) {
    if let Some(st) = STATE.get() {
        let clamped = fps.clamp(15, 240) as u32;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.fps = clamped;
        }
        if let Some(client) = active_client(st) {
            client.set_fps(clamped);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.default_fps = clamped;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetBitrate(
    _env: JNIEnv,
    _class: JClass,
    bitrate_kbps: jint,
) {
    if let Some(st) = STATE.get() {
        let clamped = bitrate_kbps.clamp(500, 100_000) as u32;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.bitrate_kbps = clamped;
        }
        if let Some(client) = active_client(st) {
            client.set_bitrate(clamped);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.default_bitrate_kbps = clamped;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetAutoBitrate(
    _env: JNIEnv,
    _class: JClass,
    enabled: jboolean,
) {
    if let Some(st) = STATE.get() {
        let on = enabled != 0;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.auto_bitrate = on;
        }
        if let Some(client) = active_client(st) {
            client.set_auto_bitrate(on);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.auto_bitrate = on;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetShowCursor(
    _env: JNIEnv,
    _class: JClass,
    show: jboolean,
) {
    if let Some(st) = STATE.get() {
        let on = show != 0;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.show_cursor = on;
        }
        if let Some(client) = active_client(st) {
            client.set_show_remote_cursor(on);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.remote_cursor_mode = on;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetAudioEnabled(
    _env: JNIEnv,
    _class: JClass,
    enabled: jboolean,
) {
    if let Some(st) = STATE.get() {
        let on = enabled != 0;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.audio_enabled = on;
        }
        if let Some(client) = active_client(st) {
            client.set_audio_enabled(on);
        }
        let _ = st.update_and_save_config(|cfg| {
            cfg.enable_audio = on;
            ((), true)
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetAudioVolume(
    _env: JNIEnv,
    _class: JClass,
    volume: jfloat,
) {
    if let Some(st) = STATE.get() {
        let clamped = volume.clamp(0.0, 1.5);
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.audio_volume = clamped;
        }
        if let Some(client) = active_client(st) {
            client.set_audio_volume(clamped);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetPrivacy(
    _env: JNIEnv,
    _class: JClass,
    enabled: jboolean,
    block_local_input: jboolean,
) {
    if let Some(st) = STATE.get() {
        let on = enabled != 0;
        let block = block_local_input != 0;
        if let Some(snap) = st.session_snapshot.lock().as_mut() {
            snap.privacy = Some((on, block));
        }
        if let Some(client) = active_client(st) {
            client.set_privacy_blackout(on, block);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSendFiles(
    mut env: JNIEnv,
    _class: JClass,
    paths: JObjectArray,
) {
    let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) else {
        return;
    };
    let Ok(len) = env.get_array_length(&paths) else {
        return;
    };
    let mut out = Vec::new();
    for i in 0..len {
        let path = env.with_local_frame(8, |env| {
            let elem = env.get_object_array_element(&paths, i)?;
            let p = jstr_to_string(env, &JString::from(elem));
            Ok::<_, jni::errors::Error>(p)
        });
        if let Ok(p) = path {
            if !p.is_empty() {
                out.push(PathBuf::from(p));
            }
        }
    }
    if !out.is_empty() {
        client.send_files(out);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeAcceptFileOffer(
    mut env: JNIEnv,
    _class: JClass,
    transfer_id: JString,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        let tid = jstr_to_string(&mut env, &transfer_id);
        client.pull_file_offer(tid);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeUpdateGamepad(
    _env: JNIEnv,
    _class: JClass,
    index: jint,
    buttons: jint,
    lt: jint,
    rt: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
) {
    let Some(st) = STATE.get() else { return };
    let gp = GamepadState {
        index: index.clamp(0, 3) as u8,
        buttons: buttons as u16,
        left_trigger: lt.clamp(0, 255) as u8,
        right_trigger: rt.clamp(0, 255) as u8,
        left_stick_x: lx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        left_stick_y: ly.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        right_stick_x: rx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        right_stick_y: ry.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
    };
    st.platform.update_gamepad(gp);
    if let Some(client) = active_client(st) {
        client.send_gamepad_state(gp);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeClearGamepads(
    _env: JNIEnv,
    _class: JClass,
) {
    let Some(st) = STATE.get() else { return };
    if st.platform.clear_all_gamepads() {
        if let Some(client) = active_client(st) {
            client.send_gamepad_state(GamepadState::default());
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeGetTelemetryJson(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) else {
        return to_jstring(&mut env, "{}");
    };
    let t = client.telemetry();
    let j = json!({
        "rtt_ms": t.rtt_ms,
        "min_rtt_ms": t.min_rtt_ms,
        "fps": t.fps,
        "bitrate_kbps": t.bitrate_kbps,
        "target_bitrate_kbps": t.target_bitrate_kbps,
        "auto_bitrate": t.auto_bitrate,
        "decode_ms": t.decode_ms,
        "width": t.width,
        "height": t.height,
        "codec_name": t.codec_name,
        "host_encoder_name": t.host_encoder_name,
        "audio_enabled": t.audio_enabled,
        "gamepad_connected": t.gamepad_connected,
    });
    to_jstring(&mut env, &j.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        apply_settings_patch, cleanup_invalidated_session, flush_config_snapshot_serialized,
        install_task_if_gen, take_slot_if_gen, AndroidPlatformBackend, AndroidSessionSnapshot,
        CoreState,
    };
    use lanremote_core::config::SavedPeer;
    use lanremote_core::{AppConfig, AppLanguage, AuthManager, ClientOptions, TlsIdentity};
    use lanremote_protocol::{AuthCredentials, GamepadState, VideoCodec};
    use parking_lot::Mutex;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn serialized_config_flush_skips_stale_out_of_order_snapshots() {
        let disk_lock = Mutex::new(0u64);
        let disk_value = Cell::new(0u64);

        // Newer snapshot (seq 2) reaches disk first.
        assert!(flush_config_snapshot_serialized(&disk_lock, 2, || {
            disk_value.set(2);
            Ok(())
        }));
        assert_eq!(disk_value.get(), 2);

        // Older snapshot (seq 1) arriving late must NOT overwrite seq 2.
        assert!(flush_config_snapshot_serialized(&disk_lock, 1, || {
            disk_value.set(1);
            Ok(())
        }));
        assert_eq!(disk_value.get(), 2);

        // Failing save does not advance `disk_seq`, allowing retry or subsequent revision to write.
        assert!(!flush_config_snapshot_serialized(&disk_lock, 3, || {
            anyhow::bail!("simulated io error")
        }));
        assert_eq!(*disk_lock.lock(), 2);
        assert!(flush_config_snapshot_serialized(&disk_lock, 3, || {
            disk_value.set(3);
            Ok(())
        }));
        assert_eq!(disk_value.get(), 3);
    }

    #[test]
    fn gen_guarded_slot_ops_preserve_newer_gen_and_abort_stale_or_replaced_tasks() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let connect_gen = AtomicU64::new(2);
        let peer_slot = Mutex::new(Some("newer-peer"));
        assert_eq!(take_slot_if_gen(&peer_slot, &connect_gen, 1), None);
        assert_eq!(*peer_slot.lock(), Some("newer-peer"));
        assert_eq!(
            take_slot_if_gen(&peer_slot, &connect_gen, 2),
            Some("newer-peer")
        );
        assert_eq!(*peer_slot.lock(), None);

        let task_slot = Mutex::new(None);
        let t_stale = rt.spawn(std::future::pending::<()>());
        let abort_stale = t_stale.abort_handle();
        assert!(!install_task_if_gen(&task_slot, &connect_gen, 1, t_stale));
        rt.block_on(tokio::task::yield_now());
        assert!(abort_stale.is_finished());
        assert!(task_slot.lock().is_none());

        let t_first = rt.spawn(std::future::pending::<()>());
        let abort_first = t_first.abort_handle();
        assert!(install_task_if_gen(&task_slot, &connect_gen, 2, t_first));
        let t_second = rt.spawn(std::future::pending::<()>());
        assert!(install_task_if_gen(&task_slot, &connect_gen, 2, t_second));
        rt.block_on(tokio::task::yield_now());
        assert!(abort_first.is_finished());
        assert!(task_slot.lock().is_some());

        connect_gen.store(3, Ordering::SeqCst);
        let t_newer = rt.spawn(std::future::pending::<()>());
        assert!(install_task_if_gen(&task_slot, &connect_gen, 3, t_newer));
        assert!(take_slot_if_gen(&task_slot, &connect_gen, 2).is_none());
        assert!(task_slot.lock().is_some());
    }

    #[test]
    fn apply_settings_patch_preserves_rust_owned_fields_and_normalizes_port() {
        let mut current = AppConfig {
            device_id: "orig-device-id".into(),
            unattended_password_hash: Some("$argon2id$current".into()),
            saved_peers: vec![SavedPeer {
                name: "Updated Host".into(),
                endpoint: "192.168.1.50:29480".into(),
                os: "Windows".into(),
                fingerprint: Some("abcdef1234567890".into()),
                saved_password_enc: Some("v2:enc".into()),
                mac_addr: Some("aa:bb:cc:dd:ee:ff".into()),
            }],
            ..AppConfig::default()
        };

        let incoming = AppConfig {
            device_id: "stale-device-id".into(),
            listen_port: 0,
            language: AppLanguage::En,
            default_fps: 120,
            default_bitrate_kbps: 35_000,
            auto_bitrate: false,
            video_codec: VideoCodec::H265AnnexB,
            enable_audio: false,
            sync_host_resolution: false,
            remote_cursor_mode: true,
            dark_mode: Some(false),
            unattended_password_hash: Some("$argon2id$stale".into()),
            saved_peers: vec![SavedPeer {
                name: "Stale Host".into(),
                endpoint: "192.168.1.50:29480".into(),
                os: "Linux".into(),
                fingerprint: None,
                saved_password_enc: None,
                mac_addr: None,
            }],
            ..AppConfig::default()
        };

        let expected_peers = current.saved_peers.clone();
        apply_settings_patch(&mut current, incoming);

        assert_eq!(current.device_id, "orig-device-id");
        assert_eq!(
            current.unattended_password_hash.as_deref(),
            Some("$argon2id$current")
        );
        assert_eq!(current.saved_peers, expected_peers);
        assert_eq!(current.listen_port, lanremote_protocol::DEFAULT_PORT);
        assert_eq!(current.language, AppLanguage::En);
        assert_eq!(current.default_fps, 120);
        assert_eq!(current.default_bitrate_kbps, 35_000);
        assert!(!current.auto_bitrate);
        assert_eq!(current.video_codec, VideoCodec::H265AnnexB);
        assert!(!current.enable_audio);
        assert!(!current.sync_host_resolution);
        assert!(current.remote_cursor_mode);
        assert_eq!(current.dark_mode, Some(false));
    }

    #[test]
    fn cleanup_invalidated_session_preserves_newer_gen_and_clears_matching_gen() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "lanremote-android-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let identity = TlsIdentity::load_or_create(&tmp_dir, "test-device").unwrap();
        let st = CoreState {
            rt,
            platform: Arc::new(AndroidPlatformBackend::new()),
            config: Mutex::new(AppConfig::default()),
            config_seq: AtomicU64::new(0),
            config_disk_lock: Mutex::new(0),
            identity,
            auth: Arc::new(AuthManager::new(false, None, false)),
            discovery: Mutex::new(None),
            client: Mutex::new(None),
            client_peer: Mutex::new(Some(("127.0.0.1:29480".into(), None))),
            session_snapshot: Mutex::new(Some(AndroidSessionSnapshot {
                server_addr: "127.0.0.1:29480".parse().unwrap(),
                expected_fp: None,
                device_id: "dev-1".into(),
                device_name: "Test".into(),
                is_password_auth: false,
                credentials: AuthCredentials::Pin {
                    code: "0000".into(),
                    client_name: "Test".into(),
                },
                options: ClientOptions {
                    receive_dir: PathBuf::new(),
                    clipboard_auto_sync_mb: 0,
                    gpu_pref: lanremote_platform::GpuPreference::Auto,
                    enable_audio: true,
                    enable_gamepad: true,
                    target_fps: 60,
                    target_bitrate_kbps: 10_000,
                    auto_bitrate: true,
                    show_remote_cursor: false,
                    video_codec: VideoCodec::H264AnnexB,
                },
                resolution_req: None,
                is_hevc: false,
                fps: 60,
                bitrate_kbps: 10_000,
                auto_bitrate: true,
                show_cursor: false,
                audio_enabled: true,
                audio_volume: 1.0,
                privacy: None,
            })),
            connect_task: Mutex::new(None),
            event_task: Mutex::new(None),
            connect_gen: AtomicU64::new(5),
            host: Mutex::new(None),
            host_connected_client: Mutex::new(None),
            pending_approvals: Mutex::new(HashMap::new()),
            receive_dir: Mutex::new(PathBuf::new()),
        };

        let conn_task = st.rt.spawn(std::future::pending::<()>());
        let conn_abort = conn_task.abort_handle();
        let ev_task = st.rt.spawn(std::future::pending::<()>());
        let ev_abort = ev_task.abort_handle();
        *st.connect_task.lock() = Some(conn_task);
        *st.event_task.lock() = Some(ev_task);
        st.platform.update_gamepad(GamepadState {
            index: 0,
            buttons: 1,
            ..GamepadState::default()
        });

        // Stale generation must not abort tasks, clear peer/snapshot, or reset gamepads.
        cleanup_invalidated_session(&st, 4, None);
        st.rt.block_on(tokio::task::yield_now());
        assert!(!conn_abort.is_finished());
        assert!(!ev_abort.is_finished());
        assert!(st.connect_task.lock().is_some());
        assert!(st.event_task.lock().is_some());
        assert!(st.client_peer.lock().is_some());
        assert!(st.session_snapshot.lock().is_some());
        assert!(st.platform.clear_all_gamepads());

        // Re-arm gamepad state, then verify matching generation clears all resources.
        st.platform.update_gamepad(GamepadState {
            index: 0,
            buttons: 1,
            ..GamepadState::default()
        });
        cleanup_invalidated_session(&st, 5, None);
        st.rt.block_on(tokio::task::yield_now());
        assert!(conn_abort.is_finished());
        assert!(ev_abort.is_finished());
        assert!(st.connect_task.lock().is_none());
        assert!(st.event_task.lock().is_none());
        assert!(st.client_peer.lock().is_none());
        assert!(st.session_snapshot.lock().is_none());
        assert!(!st.platform.clear_all_gamepads());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
