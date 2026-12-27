use crate::backend::{emit_event_json, register_jni_bridge, AndroidPlatformBackend};
use crate::parse_endpoint;
use jni::objects::{JByteArray, JByteBuffer, JClass, JObject, JObjectArray, JShortArray, JString};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring, JNI_TRUE};
use jni::JNIEnv;
use lanremote_core::{
    AppConfig, AuthManager, ClientEvent, ClientOptions, DiscoveredDevice, HostEvent,
    LanDiscovery, LanRemoteClient, LanRemoteHost, PendingApproval, TlsIdentity,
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

struct CoreState {
    rt: Runtime,
    platform: Arc<AndroidPlatformBackend>,
    config: Mutex<AppConfig>,
    identity: TlsIdentity,
    auth: Arc<AuthManager>,
    discovery: Mutex<Option<Arc<LanDiscovery>>>,
    client: Mutex<Option<Arc<LanRemoteClient>>>,
    client_peer: Mutex<Option<(String, Option<String>)>>,
    connect_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    event_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    connect_gen: AtomicU64,
    host: Mutex<Option<Arc<LanRemoteHost>>>,
    host_connected_client: Mutex<Option<String>>,
    pending_approvals: Mutex<HashMap<String, PendingApproval>>,
    receive_dir: Mutex<PathBuf>,
}

static STATE: OnceLock<CoreState> = OnceLock::new();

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
        identity,
        auth,
        discovery: Mutex::new(None),
        client: Mutex::new(None),
        client_peer: Mutex::new(None),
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
    let Ok(mut new_cfg) = serde_json::from_str::<AppConfig>(&raw) else {
        return 0;
    };
    // Preserve server-owned password hash and saved_peers if omitted/unchanged unexpectedly.
    {
        let mut guard = st.config.lock();
        if new_cfg.listen_port == 0 {
            new_cfg.listen_port = lanremote_protocol::DEFAULT_PORT;
        }
        if new_cfg.unattended_password_hash.is_none() {
            new_cfg.unattended_password_hash = guard.unattended_password_hash.clone();
        }
        if new_cfg.saved_peers.is_empty() && !guard.saved_peers.is_empty() {
            new_cfg.saved_peers = guard.saved_peers.clone();
        }
        *guard = new_cfg.clone();
    }
    u8::from(new_cfg.save().is_ok())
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
    let mut cfg = st.config.lock();
    cfg.unattended_password_hash = hash;
    u8::from(cfg.save().is_ok())
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeClearUnattendedPassword(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let _ = st.auth.set_password(None);
    let mut cfg = st.config.lock();
    cfg.unattended_password_hash = None;
    u8::from(cfg.save().is_ok())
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

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeStartDiscovery(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(st) = STATE.get() else { return 0 };
    let mut guard = st.discovery.lock();
    if guard.is_some() {
        return JNI_TRUE;
    }
    let dev_id = st.config.lock().device_id.clone();
    let Ok(disc) = LanDiscovery::new(dev_id) else {
        return 0;
    };
    let disc = Arc::new(disc);
    let mut rx = disc.subscribe();
    *guard = Some(Arc::clone(&disc));
    drop(guard);

    st.rt.spawn(async move {
        while let Ok(devices) = rx.recv().await {
            let list: Vec<DiscoveredDto> = devices.into_iter().map(Into::into).collect();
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
        if let Some(host) = st.host.lock().take() {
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
    let payload = if let Some(host) = st.host.lock().as_ref() {
        json!({
            "running": true,
            "port": host.local_port(),
            "ips": lanremote_core::list_local_lan_ips(),
            "fingerprint": lanremote_core::tls::short_fingerprint(host.fingerprint()),
            "pin": st.auth.current_pin(),
            "connected_client": st.host_connected_client.lock().clone(),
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
        if let Some(host) = st.host.lock().as_ref() {
            let _ = host.disconnect_client("被控端已退出控制");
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
    if let Some(req) = st.pending_approvals.lock().remove(&key) {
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

    let cfg = st.config.lock().clone();
    let creds = if mode == "password" {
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

    let options = ClientOptions {
        receive_dir: st.receive_dir.lock().clone(),
        clipboard_auto_sync_mb: cfg.clipboard_auto_sync_mb,
        gpu_pref: cfg.gpu_preference,
        enable_audio: cfg.enable_audio,
        enable_gamepad: cfg.enable_gamepad,
        target_fps: cfg.default_fps,
        target_bitrate_kbps: cfg.default_bitrate_kbps,
        show_remote_cursor: cfg.remote_cursor_mode,
        video_codec: cfg.video_codec,
    };
    let plat = Arc::clone(&st.platform);
    let dev_id = cfg.device_id.clone();
    let dev_name = cfg.device_name.clone();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let ep_for_save = canonical_ep.clone();
    let fp_for_save = fp_opt.clone();

    let my_gen = st.connect_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(prev) = st.connect_task.lock().take() {
        prev.abort();
    }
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
                if st_ref.connect_gen.load(Ordering::SeqCst) != my_gen {
                    client.disconnect();
                    return;
                }
                let resolved_fp = client.peer_fingerprint().or(fp_for_save);
                if let Some(old_ev) = st_ref.event_task.lock().take() {
                    old_ev.abort();
                }
                if let Some(old) = st_ref.client.lock().take() {
                    old.disconnect();
                }
                *st_ref.client_peer.lock() = Some((ep_for_save.clone(), resolved_fp.clone()));
                if mode == "password" && remember && !sec.is_empty() {
                    let mut c = st_ref.config.lock();
                    let _ = c.upsert_saved_peer(
                        ep_for_save.clone(),
                        ep_for_save.clone(),
                        "unknown".into(),
                        resolved_fp.clone(),
                        Some(Some(&sec)),
                    );
                    let _ = c.save();
                }
                let client_arc = Arc::new(client);
                *st_ref.client.lock() = Some(Arc::clone(&client_arc));
                emit_event_json(
                    &json!({
                        "type": "connected",
                        "endpoint": ep_for_save,
                    })
                    .to_string(),
                );
                let ev_handle = st_ref.rt.spawn(async move {
                    let Some(st_ev) = STATE.get() else { return };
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
                                {
                                    let mut c = st_ev.config.lock();
                                    let _ = c.upsert_saved_peer(
                                        host_info.device_name.clone(),
                                        ep_for_save.clone(),
                                        host_info.os.clone(),
                                        resolved_fp.clone(),
                                        None,
                                    );
                                    let _ = c.save();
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
                                emit_event_json(
                                    &json!({
                                        "type": "privacy_changed",
                                        "enabled": enabled,
                                    })
                                    .to_string(),
                                );
                            }
                            ClientEvent::ClipboardNotice(msg) => {
                                emit_event_json(&json!({ "type": "notice", "message": msg }).to_string());
                            }
                            ClientEvent::LargeFileOffer(offer) => {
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
                                        .is_some_and(|cur| Arc::ptr_eq(cur, &client_arc));
                                    if matches {
                                        *slot = None;
                                    }
                                    matches
                                };
                                if is_current {
                                    *st_ev.client_peer.lock() = None;
                                    st_ev.platform.clear_gamepad(0);
                                    emit_event_json(
                                        &json!({
                                            "type": "disconnected",
                                            "reason": reason,
                                        })
                                        .to_string(),
                                    );
                                }
                                break;
                            }
                        }
                    }
                });
                *st_ref.event_task.lock() = Some(ev_handle);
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
    *st.connect_task.lock() = Some(task);
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeCancelConnect(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        st.connect_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(task) = st.connect_task.lock().take() {
            task.abort();
        }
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
    let mut cfg = st.config.lock();
    if cfg.remove_saved_peer(&ep) {
        u8::from(cfg.save().is_ok())
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeDisconnect(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(st) = STATE.get() {
        st.connect_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(task) = st.connect_task.lock().take() {
            task.abort();
        }
        if let Some(ev_task) = st.event_task.lock().take() {
            ev_task.abort();
        }
        if let Some(client) = st.client.lock().take() {
            client.disconnect();
        }
        *st.client_peer.lock() = None;
        st.platform.clear_gamepad(0);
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
    let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) else {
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
    client.set_resolution(req);
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetCodec(
    _env: JNIEnv,
    _class: JClass,
    is_hevc: jboolean,
) {
    if let Some(st) = STATE.get() {
        let codec = if is_hevc != 0 {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        if let Some(client) = st.client.lock().clone() {
            client.set_video_codec(codec);
        }
        let mut cfg = st.config.lock();
        cfg.video_codec = codec;
        let _ = cfg.save();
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
        if let Some(client) = st.client.lock().clone() {
            client.set_fps(clamped);
        }
        let mut cfg = st.config.lock();
        cfg.default_fps = clamped;
        let _ = cfg.save();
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
        if let Some(client) = st.client.lock().clone() {
            client.set_bitrate(clamped);
        }
        let mut cfg = st.config.lock();
        cfg.default_bitrate_kbps = clamped;
        let _ = cfg.save();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetShowCursor(
    _env: JNIEnv,
    _class: JClass,
    show: jboolean,
) {
    if let Some(st) = STATE.get() {
        if let Some(client) = st.client.lock().clone() {
            client.set_show_remote_cursor(show != 0);
        }
        let mut cfg = st.config.lock();
        cfg.remote_cursor_mode = show != 0;
        let _ = cfg.save();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetAudioEnabled(
    _env: JNIEnv,
    _class: JClass,
    enabled: jboolean,
) {
    if let Some(st) = STATE.get() {
        if let Some(client) = st.client.lock().clone() {
            client.set_audio_enabled(enabled != 0);
        }
        let mut cfg = st.config.lock();
        cfg.enable_audio = enabled != 0;
        let _ = cfg.save();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetAudioVolume(
    _env: JNIEnv,
    _class: JClass,
    volume: jfloat,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.set_audio_volume(volume.clamp(0.0, 1.5));
    }
}

#[no_mangle]
pub extern "system" fn Java_com_lanremote_app_bridge_NativeBridge_nativeSetPrivacy(
    _env: JNIEnv,
    _class: JClass,
    enabled: jboolean,
    block_local_input: jboolean,
) {
    if let Some(client) = STATE.get().and_then(|s| s.client.lock().clone()) {
        client.set_privacy_blackout(enabled != 0, block_local_input != 0);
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
    if let Some(client) = st.client.lock().clone() {
        client.send_gamepad_state(gp);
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
