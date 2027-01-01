use lanremote_core::AppLanguage;
use lanremote_platform::{GpuPreference, NvencPreset};

/// Complete static UI localization table for Simplified Chinese, English, and Traditional Chinese.
pub struct Strings {
    pub window_title: &'static str,
    pub brand_subtitle: &'static str,
    pub tray_tooltip: &'static str,
    pub tray_show_window: &'static str,
    pub tray_quit: &'static str,

    // Navigation & sidebar
    pub nav_devices: &'static str,
    pub nav_host: &'static str,
    pub nav_settings: &'static str,
    pub switch_to_light: &'static str,
    pub switch_to_dark: &'static str,
    pub host_stopped_short: &'static str,
    pub pin_copy_hint: &'static str,
    pub toast_pin_copied: &'static str,
    pub toast_pin_refreshed: &'static str,
    pub toast_addr_copied: &'static str,
    pub toast_peer_removed: &'static str,
    pub toast_pwd_updated: &'static str,
    pub toast_pwd_cleared: &'static str,
    pub toast_pwd_set_failed: &'static str,
    pub toast_peer_pwd_cleared: &'static str,

    // Devices tab
    pub devices_title: &'static str,
    pub devices_subtitle: &'static str,
    pub direct_connect_hint: &'static str,
    pub btn_direct_connect: &'static str,
    pub saved_peers_title: &'static str,
    pub saved_peers_empty: &'static str,
    pub btn_connect: &'static str,
    pub tooltip_remove_peer: &'static str,
    pub peer_pwd_saved_badge: &'static str,
    pub tooltip_peer_auth: &'static str,
    pub wake_host: &'static str,
    pub edit_mac: &'static str,
    pub mac_dialog_title: &'static str,
    pub mac_input_hint: &'static str,
    pub wol_sent_toast: &'static str,
    pub wol_online_toast: &'static str,
    pub mac_saved_toast: &'static str,
    pub invalid_mac_toast: &'static str,
    pub mdns_title: &'static str,
    pub mdns_scanning: &'static str,
    pub mdns_empty_title: &'static str,
    pub mdns_empty_sub: &'static str,

    // Host tab
    pub host_title: &'static str,
    pub host_subtitle: &'static str,
    pub host_creds_title: &'static str,
    pub host_running_pill: &'static str,
    pub host_stopped_pill: &'static str,
    pub host_pin_label: &'static str,
    pub host_addr_label: &'static str,
    pub tooltip_refresh_pin: &'static str,
    pub tooltip_copy_pin: &'static str,
    pub tooltip_copy_addr: &'static str,
    pub host_current_client: &'static str,
    pub btn_unblank_now: &'static str,
    pub host_security_title: &'static str,
    pub host_pwd_enabled: &'static str,
    pub host_pin_only: &'static str,
    pub host_pwd_label: &'static str,
    pub host_pwd_hint: &'static str,
    pub host_pwd_hint_saved: &'static str,
    pub btn_save_pwd: &'static str,
    pub btn_clear: &'static str,
    pub host_auto_privacy_title: &'static str,
    pub host_auto_privacy_sub: &'static str,
    pub host_perms_title: &'static str,
    pub perm_screen_rec: &'static str,
    pub perm_accessibility: &'static str,
    pub perm_granted: &'static str,
    pub perm_denied: &'static str,
    pub btn_open_settings: &'static str,

    // Settings tab
    pub settings_title: &'static str,
    pub settings_subtitle: &'static str,
    pub settings_video_title: &'static str,
    pub settings_fps: &'static str,
    pub auto_bitrate_label: &'static str,
    pub auto_bitrate_desc: &'static str,
    pub max_bitrate_label: &'static str,
    pub settings_bitrate: &'static str,
    pub settings_codec: &'static str,
    pub settings_gpu_strategy: &'static str,
    pub gpu_pref_igpu: &'static str,
    pub gpu_pref_dgpu: &'static str,
    pub gpu_pref_auto: &'static str,
    pub gpu_pref_cpu: &'static str,
    pub gpu_tag_igpu: &'static str,
    pub gpu_tag_dgpu: &'static str,
    pub gpu_tag_active: &'static str,
    pub settings_nvenc_title: &'static str,
    pub settings_nvenc_preset_title: &'static str,
    pub settings_nvenc_preset_sub: &'static str,
    pub nvenc_preset_p1: &'static str,
    pub nvenc_preset_p2: &'static str,
    pub nvenc_preset_p4: &'static str,
    pub nvenc_preset_p6: &'static str,
    pub settings_gaming_title: &'static str,
    pub settings_audio_title: &'static str,
    pub settings_audio_sub: &'static str,
    pub settings_fps_sens: &'static str,
    pub settings_remote_cursor_title: &'static str,
    pub settings_remote_cursor_sub: &'static str,
    pub settings_gamepad_title: &'static str,
    pub settings_gamepad_sub: &'static str,
    pub settings_network_title: &'static str,
    pub settings_port: &'static str,
    pub btn_apply_restart: &'static str,
    pub settings_clip_threshold: &'static str,
    pub settings_recv_dir: &'static str,
    pub btn_open_dir: &'static str,
    pub settings_shortcuts_title: &'static str,
    pub settings_privacy_mode: &'static str,
    pub settings_privacy_mode_sub: &'static str,
    pub privacy_mode_hint: &'static str,
    pub privacy_mode_full_black: &'static str,
    pub toast_privacy_mode_set: &'static str,
    pub settings_disconnect_hotkey: &'static str,
    pub settings_disconnect_hotkey_sub: &'static str,
    pub btn_edit_hotkey: &'static str,
    pub btn_reset_hotkey: &'static str,
    pub hotkey_recording_hint: &'static str,
    pub hotkey_need_modifier: &'static str,
    pub hotkey_no_mac_cmd: &'static str,
    pub toast_hotkey_updated: &'static str,
    pub toast_hotkey_reset: &'static str,
    pub settings_appearance_title: &'static str,
    pub settings_language: &'static str,
    pub settings_theme: &'static str,
    pub theme_dark: &'static str,
    pub theme_light: &'static str,
    pub autostart_label: &'static str,
    pub autostart_desc: &'static str,

    // Connect dialog & approval modal
    pub connect_to: &'static str,
    pub tab_pin: &'static str,
    pub tab_password: &'static str,
    pub input_pin_hint: &'static str,
    pub input_pwd_hint: &'static str,
    pub remember_pwd_label: &'static str,
    pub btn_forget_pwd: &'static str,
    pub connecting_saved_pwd: &'static str,
    pub btn_connecting: &'static str,
    pub btn_establish_connect: &'static str,
    pub btn_cancel: &'static str,
    pub err_bad_addr: &'static str,
    pub err_empty_pin: &'static str,
    pub err_empty_pwd: &'static str,
    pub approval_title: &'static str,
    pub approval_desc: &'static str,
    pub btn_allow: &'static str,
    pub btn_reject: &'static str,
    pub tooltip_close: &'static str,

    // Session HUD & Popover
    pub waiting_first_frame: &'static str,
    pub reconnecting_title: &'static str,
    pub retry_now: &'static str,
    pub reconnected_toast: &'static str,
    pub fps_lock_hint: &'static str,
    pub tooltip_expand_hud: &'static str,
    pub tooltip_collapse_hud: &'static str,
    pub tooltip_more_menu: &'static str,
    pub tooltip_disconnect: &'static str,
    pub tooltip_audio_on: &'static str,
    pub tooltip_audio_off: &'static str,
    pub tooltip_fps_lock: &'static str,
    pub tooltip_privacy_on: &'static str,
    pub tooltip_privacy_off: &'static str,
    pub tooltip_clipboard_drawer: &'static str,
    pub tooltip_fullscreen_enter: &'static str,
    pub tooltip_fullscreen_exit: &'static str,
    pub menu_resolution: &'static str,
    pub menu_codec: &'static str,
    pub menu_res_host: &'static str,
    pub menu_res_controller: &'static str,
    pub menu_res_custom: &'static str,
    pub menu_sync_host_mode: &'static str,
    pub menu_display: &'static str,
    pub menu_audio_vol: &'static str,
    pub menu_remote_cursor: &'static str,
    pub menu_block_local_input: &'static str,
    pub menu_gamepad: &'static str,
    pub menu_hud_mode: &'static str,
    pub hud_floating: &'static str,
    pub hud_docked: &'static str,
    pub hud_collapsed: &'static str,
    pub gp_connected: &'static str,
    pub gp_ready: &'static str,
    pub gp_unsupported: &'static str,
    pub btn_apply: &'static str,
    pub btn_disconnect: &'static str,

    // Clipboard & files drawer
    pub drawer_title: &'static str,
    pub drawer_collapse: &'static str,
    pub drawer_drop_title: &'static str,
    pub drawer_drop_sub: &'static str,
    pub btn_pick_files: &'static str,
    pub btn_recv_dir: &'static str,
    pub section_pending_offers: &'static str,
    pub btn_accept_to_clipboard: &'static str,
    pub section_transfers: &'static str,
    pub transfers_empty: &'static str,
    pub dir_send: &'static str,
    pub dir_recv: &'static str,
}

impl Strings {
    pub fn gpu_pref_label(&self, pref: GpuPreference) -> &'static str {
        match pref {
            GpuPreference::PreferIntegrated => self.gpu_pref_igpu,
            GpuPreference::PreferDiscrete => self.gpu_pref_dgpu,
            GpuPreference::Auto => self.gpu_pref_auto,
            GpuPreference::SoftwareOnly => self.gpu_pref_cpu,
        }
    }

    pub fn nvenc_preset_label(&self, preset: NvencPreset) -> &'static str {
        match preset {
            NvencPreset::UltraLowLatency => self.nvenc_preset_p1,
            NvencPreset::Performance => self.nvenc_preset_p2,
            NvencPreset::Balanced => self.nvenc_preset_p4,
            NvencPreset::Quality => self.nvenc_preset_p6,
        }
    }

    pub fn toast_nvenc_preset_set(&self, lang: AppLanguage, label: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("编码档位已切换为 {label}"),
            AppLanguage::En => format!("Encoder preset set to {label}"),
            AppLanguage::ZhHant => format!("編碼檔位已切換為 {label}"),
        }
    }

    pub fn host_start_failed_msg(&self, lang: AppLanguage, err: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("启动失败: {err}"),
            AppLanguage::En => format!("Failed to start: {err}"),
            AppLanguage::ZhHant => format!("啟動失敗: {err}"),
        }
    }

    pub fn client_connected_msg(&self, lang: AppLanguage, name: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("控制端 {name} 已连接"),
            AppLanguage::En => format!("Client {name} connected"),
            AppLanguage::ZhHant => format!("控制端 {name} 已連線"),
        }
    }

    pub fn client_disconnected_msg(&self, lang: AppLanguage, reason: &str) -> String {
        match (lang, localize_disconnect_reason(lang, reason)) {
            (AppLanguage::ZhHans, Some(r)) => format!("控制端已断开: {r}"),
            (AppLanguage::ZhHans, None) => "控制端已断开".to_string(),
            (AppLanguage::En, Some(r)) => format!("Client disconnected: {r}"),
            (AppLanguage::En, None) => "Client disconnected".to_string(),
            (AppLanguage::ZhHant, Some(r)) => format!("控制端已斷開: {r}"),
            (AppLanguage::ZhHant, None) => "控制端已斷開".to_string(),
        }
    }

    pub fn session_ended_msg(&self, lang: AppLanguage, reason: &str) -> String {
        match (lang, localize_disconnect_reason(lang, reason)) {
            (AppLanguage::ZhHans, Some(r)) => format!("远程会话已结束: {r}"),
            (AppLanguage::ZhHans, None) => "远程会话已结束".to_string(),
            (AppLanguage::En, Some(r)) => format!("Session ended: {r}"),
            (AppLanguage::En, None) => "Session ended".to_string(),
            (AppLanguage::ZhHant, Some(r)) => format!("遠端工作階段已結束: {r}"),
            (AppLanguage::ZhHant, None) => "遠端工作階段已結束".to_string(),
        }
    }

    pub fn offer_summary(&self, lang: AppLanguage, count: usize, mb: f64) -> String {
        match lang {
            AppLanguage::ZhHans => format!("{count} 个项目 · {mb:.1} MB"),
            AppLanguage::En => format!("{count} item(s) · {mb:.1} MB"),
            AppLanguage::ZhHant => format!("{count} 個項目 · {mb:.1} MB"),
        }
    }

    pub fn toast_fps_set(&self, lang: AppLanguage, fps: u32) -> String {
        match lang {
            AppLanguage::ZhHans => format!("默认帧率已设为 {fps} FPS"),
            AppLanguage::En => format!("Default FPS set to {fps}"),
            AppLanguage::ZhHant => format!("預設幀率已設為 {fps} FPS"),
        }
    }

    pub fn toast_bitrate_set(&self, lang: AppLanguage, label: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("默认码率已设为 {label}"),
            AppLanguage::En => format!("Default bitrate set to {label}"),
            AppLanguage::ZhHant => format!("預設碼率已設為 {label}"),
        }
    }

    pub fn toast_codec_set(&self, lang: AppLanguage, label: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("视频编码已设为 {label}"),
            AppLanguage::En => format!("Video codec set to {label}"),
            AppLanguage::ZhHant => format!("視訊編碼已設為 {label}"),
        }
    }

    pub fn toast_gpu_set(&self, lang: AppLanguage, label: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("编解码策略已设为 {label}"),
            AppLanguage::En => format!("Codec GPU strategy: {label}"),
            AppLanguage::ZhHant => format!("編解碼策略已設為 {label}"),
        }
    }

    pub fn toast_port_set(&self, lang: AppLanguage, port: u16) -> String {
        match lang {
            AppLanguage::ZhHans => format!("监听端口已切换至 {port}"),
            AppLanguage::En => format!("Listening port set to {port}"),
            AppLanguage::ZhHant => format!("監聽埠已切換至 {port}"),
        }
    }

    pub fn display_label(&self, lang: AppLanguage, id: u32) -> String {
        match lang {
            AppLanguage::ZhHans => format!("显示器 {id}"),
            AppLanguage::En => format!("Display {id}"),
            AppLanguage::ZhHant => format!("顯示器 {id}"),
        }
    }

    pub fn host_privacy_banner(&self, lang: AppLanguage, hotkey: &str) -> String {
        match lang {
            AppLanguage::ZhHans => format!("隐私熄屏生效中 ({hotkey} 紧急退出)"),
            AppLanguage::En => format!("Privacy blackout active ({hotkey} to exit)"),
            AppLanguage::ZhHant => format!("隱私熄屏生效中 ({hotkey} 緊急退出)"),
        }
    }

    pub fn reconnecting_status(
        &self,
        lang: AppLanguage,
        attempt: u32,
        remaining_secs: u32,
    ) -> String {
        let att = attempt.max(1);
        match lang {
            AppLanguage::ZhHans => format!("第 {att} 次尝试 · 剩余 {remaining_secs} 秒"),
            AppLanguage::En => format!("Attempt #{att} · {remaining_secs}s remaining"),
            AppLanguage::ZhHant => format!("第 {att} 次嘗試 · 剩餘 {remaining_secs} 秒"),
        }
    }
}

pub fn strings(lang: AppLanguage) -> &'static Strings {
    match lang {
        AppLanguage::ZhHans => &ZH_HANS,
        AppLanguage::En => &EN,
        AppLanguage::ZhHant => &ZH_HANT,
    }
}

/// Translate known `lanremote-core` Simplified Chinese disconnect/auth/reconnect reasons
/// into the active UI language, omitting unmapped raw Simplified Chinese strings outside `ZhHans`
/// so status banners and toasts never mix scripts.
pub fn localize_disconnect_reason(lang: AppLanguage, reason: &str) -> Option<String> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return None;
    }
    if lang == AppLanguage::ZhHans {
        return Some(trimmed.to_string());
    }

    let is_en = lang == AppLanguage::En;
    let exact = match trimmed {
        "连接已断开" => Some(if is_en { "Connection closed" } else { "連線已斷開" }),
        "控制端主动断开" => Some(if is_en { "Disconnected by client" } else { "控制端主動斷開" }),
        "被控端已退出控制" => Some(if is_en { "Host ended the session" } else { "被控端已退出控制" }),
        "被控端紧急退出" => Some(if is_en { "Host triggered emergency exit" } else { "被控端緊急退出" }),
        "被控端已停止服务" => Some(if is_en { "Host service stopped" } else { "被控端已停止服務" }),
        "已被新的控制端连接接管" => Some(if is_en {
            "Taken over by another client"
        } else {
            "已被新的控制端連線接管"
        }),
        "配对码错误" => Some(if is_en { "Invalid pairing PIN" } else { "配對碼錯誤" }),
        "访问密码错误" => Some(if is_en { "Invalid password" } else { "存取密碼錯誤" }),
        "被控端拒绝了连接请求" => Some(if is_en {
            "Connection rejected by host"
        } else {
            "被控端拒絕了連線請求"
        }),
        "被控端未启用该认证方式" => Some(if is_en {
            "Authentication method disabled on host"
        } else {
            "被控端未啟用該驗證方式"
        }),
        "协议版本不匹配" => Some(if is_en {
            "Protocol version mismatch"
        } else {
            "通訊協定版本不符"
        }),
        "认证失败" => Some(if is_en { "Authentication failed" } else { "驗證失敗" }),
        "等待主机认证响应超时" => Some(if is_en {
            "Timed out waiting for host authentication response"
        } else {
            "等待主機驗證回應逾時"
        }),
        _ => None,
    };
    if let Some(mapped) = exact {
        return Some(mapped.to_string());
    }

    if let Some(hk) = trimmed
        .strip_prefix("被控端通过快捷键 ")
        .and_then(|s| s.strip_suffix(" 退出控制"))
    {
        if hk.is_ascii() {
            return Some(if is_en {
                format!("Host exited via shortcut {hk}")
            } else {
                format!("被控端透過快捷鍵 {hk} 退出控制")
            });
        }
    }
    if let Some(secs) = trimmed
        .strip_prefix("错误次数过多，请 ")
        .and_then(|s| s.strip_suffix(" 秒后重试"))
    {
        if !secs.is_empty() && secs.chars().all(|c| c.is_ascii_digit()) {
            return Some(if is_en {
                format!("Too many attempts, retry in {secs}s")
            } else {
                format!("錯誤次數過多，請 {secs} 秒後重試")
            });
        }
    }
    if let Some(addr) = trimmed
        .strip_prefix("自动重连握手超时 (")
        .and_then(|s| s.strip_suffix(')'))
    {
        if addr.is_ascii() {
            return Some(if is_en {
                format!("Reconnect handshake timed out ({addr})")
            } else {
                format!("自動重連交握逾時 ({addr})")
            });
        }
    }
    if let Some(addr) = trimmed
        .strip_prefix("连接超时 (")
        .and_then(|s| s.strip_suffix(")：请确认远端 LANRemote 已启动且 IP/端口正确"))
    {
        if addr.is_ascii() {
            return Some(if is_en {
                format!("Connection timed out ({addr})")
            } else {
                format!("連線逾時 ({addr})：請確認遠端 LANRemote 已啟動且 IP/埠號正確")
            });
        }
    }
    if let Some(addr) = trimmed
        .strip_prefix("认证握手超时 (")
        .and_then(|s| s.strip_suffix(')'))
    {
        if addr.is_ascii() {
            return Some(if is_en {
                format!("Authentication handshake timed out ({addr})")
            } else {
                format!("驗證交握逾時 ({addr})")
            });
        }
    }
    if let Some(rest) = trimmed.strip_prefix("被控端内部错误: ") {
        let sub = localize_disconnect_reason(lang, rest);
        return Some(match (is_en, sub) {
            (true, Some(d)) => format!("Host internal error: {d}"),
            (true, None) => "Host internal error".to_string(),
            (false, Some(d)) => format!("被控端內部錯誤: {d}"),
            (false, None) => "被控端內部錯誤".to_string(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("屏幕采集启动失败: ") {
        let sub = localize_disconnect_reason(lang, rest);
        return Some(match (is_en, sub) {
            (true, Some(d)) => format!("Screen capture failed to start: {d}"),
            (true, None) => "Screen capture failed to start".to_string(),
            (false, Some(d)) => format!("螢幕擷取啟動失敗: {d}"),
            (false, None) => "螢幕擷取啟動失敗".to_string(),
        });
    }

    trimmed.is_ascii().then(|| trimmed.to_string())
}

static ZH_HANS: Strings = Strings {
    window_title: "LANRemote — 局域网远程控制",
    brand_subtitle: "局域网极速远控",
    tray_tooltip: "LANRemote — 局域网远程控制",
    tray_show_window: "显示主窗口",
    tray_quit: "退出应用",

    nav_devices: "远程设备",
    nav_host: "本机被控",
    nav_settings: "偏好设置",
    switch_to_light: "浅色",
    switch_to_dark: "深色",
    host_stopped_short: "已停止",
    pin_copy_hint: "配对码（点击复制）",
    toast_pin_copied: "已复制配对码",
    toast_pin_refreshed: "已刷新配对码",
    toast_addr_copied: "已复制本机地址",
    toast_peer_removed: "已移除保存设备",
    toast_pwd_updated: "无人值守密码已更新",
    toast_pwd_cleared: "已清除无人值守密码",
    toast_pwd_set_failed: "密码设置失败：",
    toast_peer_pwd_cleared: "已清除该设备的保存密码",

    devices_title: "远程设备",
    devices_subtitle: "选择附近设备，或输入地址直连",
    direct_connect_hint: "输入地址，如 192.168.1.100:29480",
    btn_direct_connect: "直连",
    saved_peers_title: "常用设备",
    saved_peers_empty: "连接过的设备会自动保存在这里",
    btn_connect: "连接",
    tooltip_remove_peer: "移除设备",
    peer_pwd_saved_badge: "已记密码",
    tooltip_peer_auth: "修改密码 / 切换认证方式",
    wake_host: "远程唤醒 (WoL)",
    edit_mac: "设置唤醒 MAC 地址",
    mac_dialog_title: "配置远程唤醒 (WoL)",
    mac_input_hint: "物理网卡 MAC，如 AA:BB:CC:DD:EE:FF（留空清除）",
    wol_sent_toast: "已发送远程唤醒魔术包",
    wol_online_toast: "设备已唤醒并上线",
    mac_saved_toast: "已保存设备 MAC 地址",
    invalid_mac_toast: "MAC 地址格式无效（需为单播网卡地址）",
    mdns_title: "附近设备",
    mdns_scanning: "扫描中",
    mdns_empty_title: "暂未发现附近设备",
    mdns_empty_sub: "若设备不在同一局域网，可在上方输入地址直连",

    host_title: "本机被控",
    host_subtitle: "共享本机屏幕与控制权限",
    host_creds_title: "连接凭证",
    host_running_pill: "运行中",
    host_stopped_pill: "已停止",
    host_pin_label: "临时 6 位配对码",
    host_addr_label: "本机地址",
    tooltip_refresh_pin: "刷新配对码",
    tooltip_copy_pin: "复制配对码",
    tooltip_copy_addr: "复制连接地址",
    host_current_client: "当前控制端",
    btn_unblank_now: "立即亮屏",
    host_security_title: "安全与隐私",
    host_pwd_enabled: "已启用密码直连",
    host_pin_only: "仅配对码确认",
    host_pwd_label: "无人值守密码",
    host_pwd_hint: "输入新访问密码",
    host_pwd_hint_saved: "已设置（重启自动保留，输入可修改）",
    btn_save_pwd: "保存密码",
    btn_clear: "清除",
    host_auto_privacy_title: "被控时自动开启隐私熄屏",
    host_auto_privacy_sub: "被控时自动熄灭本机屏幕以保护隐私",
    host_perms_title: "系统权限",
    perm_screen_rec: "屏幕录制权限",
    perm_accessibility: "键鼠控制权限",
    perm_granted: "已授权",
    perm_denied: "未授权",
    btn_open_settings: "打开设置",

    settings_title: "偏好设置",
    settings_subtitle: "画面、音频、游戏与界面设置",
    settings_video_title: "画面与性能",
    settings_fps: "默认帧率",
    auto_bitrate_label: "自适应码率",
    auto_bitrate_desc: "根据局域网延迟与丢包自动调节码率与帧率，避免拥塞卡顿",
    max_bitrate_label: "码率上限",
    settings_bitrate: "画质码率",
    settings_codec: "视频编码",
    settings_gpu_strategy: "硬件加速",
    gpu_pref_igpu: "核显优先",
    gpu_pref_dgpu: "独显优先",
    gpu_pref_auto: "自动",
    gpu_pref_cpu: "仅 CPU",
    gpu_tag_igpu: "核显",
    gpu_tag_dgpu: "独显",
    gpu_tag_active: "当前使用",
    settings_nvenc_title: "硬件编码与画质档位",
    settings_nvenc_preset_title: "编码档位",
    settings_nvenc_preset_sub: "适用于所有显卡（Apple / NVIDIA / Intel / AMD）与软编；极速延迟最低，均衡/画质更清晰",
    nvenc_preset_p1: "极速 (P1)",
    nvenc_preset_p2: "性能 (P2)",
    nvenc_preset_p4: "均衡 (P4)",
    nvenc_preset_p6: "画质 (P6)",
    settings_gaming_title: "音频与游戏",
    settings_audio_title: "传输远端声音",
    settings_audio_sub: "实时播放被控端系统声音",
    settings_fps_sens: "游戏鼠标灵敏度",
    settings_remote_cursor_title: "远端同步光标",
    settings_remote_cursor_sub: "隐藏本地指针并在画面内合成远端指针，拖动窗口完全贴合",
    settings_gamepad_title: "游戏手柄",
    settings_gamepad_sub: "将本机手柄输入同步到远端（Ctrl+Alt+G 锁定鼠标）",
    settings_network_title: "文件与网络",
    settings_port: "服务端口",
    btn_apply_restart: "应用并重启",
    settings_clip_threshold: "剪切板文件自动同步",
    settings_recv_dir: "文件接收目录",
    btn_open_dir: "打开目录",
    settings_shortcuts_title: "隐私与快捷键",
    settings_privacy_mode: "隐私黑屏样式",
    settings_privacy_mode_sub: "提示模式显示状态卡片与退出按钮；全黑模式完全黑屏（按下方快捷键退出）",
    privacy_mode_hint: "提示",
    privacy_mode_full_black: "全黑",
    toast_privacy_mode_set: "已切换隐私模式为：",
    settings_disconnect_hotkey: "断开被控快捷键",
    settings_disconnect_hotkey_sub: "在 macOS / Windows / Linux 被控时随时按此组合键断开远控（隐私黑屏开/关均生效）",
    btn_edit_hotkey: "修改",
    btn_reset_hotkey: "恢复默认",
    hotkey_recording_hint: "请按下快捷键组合（Esc 取消）",
    hotkey_need_modifier: "请至少搭配 Ctrl / Shift / Alt 中一个修饰键",
    hotkey_no_mac_cmd: "为兼容多平台，请勿使用 Command 键，改用 Ctrl / Shift / Alt",
    toast_hotkey_updated: "已更新断开快捷键：",
    toast_hotkey_reset: "已恢复默认快捷键：",
    settings_appearance_title: "语言与外观",
    settings_language: "界面语言",
    settings_theme: "主题模式",
    theme_dark: "深色",
    theme_light: "浅色",
    autostart_label: "开机自动启动",
    autostart_desc: "登录系统后在后台静默启动并驻留托盘，随时接受局域网远控",

    connect_to: "连接到",
    tab_pin: "6 位配对码",
    tab_password: "无人值守密码",
    input_pin_hint: "输入被控端显示的 6 位配对码",
    input_pwd_hint: "输入被控端访问密码",
    remember_pwd_label: "记住密码，下次直接连接",
    btn_forget_pwd: "清除密码",
    connecting_saved_pwd: "正在使用已保存密码连接…",
    btn_connecting: "连接中...",
    btn_establish_connect: "建立连接",
    btn_cancel: "取消",
    err_bad_addr: "地址格式无效，请输入 IP:端口",
    err_empty_pin: "请输入 6 位配对码",
    err_empty_pwd: "请输入访问密码",
    approval_title: "远程控制请求",
    approval_desc: "请求连接到本机桌面并注入键鼠操作。",
    btn_allow: "允许控制",
    btn_reject: "拒绝",
    tooltip_close: "关闭",

    waiting_first_frame: "正在等待被控端首帧画面…",
    reconnecting_title: "连接中断，正在自动重连…",
    retry_now: "立即重试",
    reconnected_toast: "已自动恢复远程连接",
    fps_lock_hint: "FPS 相对鼠标已锁定 · Ctrl+Alt+G 解锁",
    tooltip_expand_hud: "展开控制栏",
    tooltip_collapse_hud: "收起悬浮栏",
    tooltip_more_menu: "更多设置（分辨率 / 音量 / 手柄 / 布局）",
    tooltip_disconnect: "断开连接",
    tooltip_audio_on: "音频已开启（点击静音）",
    tooltip_audio_off: "音频已静音（点击开启）",
    tooltip_fps_lock: "FPS 相对鼠标模式 (Ctrl+Alt+G)",
    tooltip_privacy_on: "隐私熄屏已开启（点击亮屏）",
    tooltip_privacy_off: "隐私熄屏（点击熄灭被控端屏幕）",
    tooltip_clipboard_drawer: "剪切板与文件传输",
    tooltip_fullscreen_enter: "进入全屏 (Ctrl+Alt+F)",
    tooltip_fullscreen_exit: "退出全屏 (Ctrl+Alt+F)",
    menu_resolution: "分辨率",
    menu_codec: "视频编码",
    menu_res_host: "被控端分辨率",
    menu_res_controller: "控制端分辨率",
    menu_res_custom: "自定义",
    menu_sync_host_mode: "同步主机分辨率",
    menu_display: "显示器",
    menu_audio_vol: "音量",
    menu_remote_cursor: "远端同步光标",
    menu_block_local_input: "熄屏时锁定本地键鼠",
    menu_gamepad: "游戏手柄",
    menu_hud_mode: "控制栏布局",
    hud_floating: "悬浮",
    hud_docked: "顶栏",
    hud_collapsed: "收起",
    gp_connected: "已连接",
    gp_ready: "未连接",
    gp_unsupported: "不可用",
    btn_apply: "应用",
    btn_disconnect: "断开",

    drawer_title: "剪切板与文件",
    drawer_collapse: "收起",
    drawer_drop_title: "拖拽文件到画面即可极速发送",
    drawer_drop_sub: "远端复制文件后，本地可直接粘贴",
    btn_pick_files: "选择文件",
    btn_recv_dir: "接收目录",
    section_pending_offers: "待接收文件",
    btn_accept_to_clipboard: "接收并写入剪切板",
    section_transfers: "传输进度",
    transfers_empty: "暂无传输记录",
    dir_send: "发送",
    dir_recv: "接收",
};

static EN: Strings = Strings {
    window_title: "LANRemote — LAN Remote Desktop",
    brand_subtitle: "Ultra-low latency",
    tray_tooltip: "LANRemote — LAN Remote Desktop",
    tray_show_window: "Show Window",
    tray_quit: "Quit LANRemote",

    nav_devices: "Devices",
    nav_host: "Host",
    nav_settings: "Settings",
    switch_to_light: "Light",
    switch_to_dark: "Dark",
    host_stopped_short: "Stopped",
    pin_copy_hint: "Pairing PIN (click to copy)",
    toast_pin_copied: "PIN copied",
    toast_pin_refreshed: "PIN refreshed",
    toast_addr_copied: "Address copied",
    toast_peer_removed: "Device removed",
    toast_pwd_updated: "Password updated",
    toast_pwd_cleared: "Password cleared",
    toast_pwd_set_failed: "Failed to set password: ",
    toast_peer_pwd_cleared: "Cleared saved password",

    devices_title: "Devices",
    devices_subtitle: "Pick a nearby device or connect by address",
    direct_connect_hint: "Enter address, e.g. 192.168.1.100:29480",
    btn_direct_connect: "Connect",
    saved_peers_title: "Saved Devices",
    saved_peers_empty: "Devices you connect to will appear here.",
    btn_connect: "Connect",
    tooltip_remove_peer: "Remove device",
    peer_pwd_saved_badge: "Saved",
    tooltip_peer_auth: "Edit password / auth mode",
    wake_host: "Wake Host (WoL)",
    edit_mac: "Set Wake-on-LAN MAC",
    mac_dialog_title: "Configure Wake-on-LAN",
    mac_input_hint: "NIC MAC address, e.g. AA:BB:CC:DD:EE:FF (empty to clear)",
    wol_sent_toast: "Wake-on-LAN magic packet sent",
    wol_online_toast: "Host is awake and online",
    mac_saved_toast: "Saved MAC address",
    invalid_mac_toast: "Invalid MAC address (must be a unicast hardware address)",
    mdns_title: "Nearby Devices",
    mdns_scanning: "Scanning",
    mdns_empty_title: "No nearby devices found",
    mdns_empty_sub: "Enter the host address above if it is on another network.",

    host_title: "Host",
    host_subtitle: "Share this screen for remote access",
    host_creds_title: "Credentials",
    host_running_pill: "Running",
    host_stopped_pill: "Stopped",
    host_pin_label: "6-Digit Pairing PIN",
    host_addr_label: "Local Address",
    tooltip_refresh_pin: "Refresh PIN",
    tooltip_copy_pin: "Copy PIN",
    tooltip_copy_addr: "Copy address",
    host_current_client: "Connected client",
    btn_unblank_now: "Restore Screen",
    host_security_title: "Security & Privacy",
    host_pwd_enabled: "Password enabled",
    host_pin_only: "PIN only",
    host_pwd_label: "Unattended Password",
    host_pwd_hint: "Enter new password",
    host_pwd_hint_saved: "Saved (persists on restart; type to change)",
    btn_save_pwd: "Save",
    btn_clear: "Clear",
    host_auto_privacy_title: "Auto privacy blackout on connect",
    host_auto_privacy_sub: "Automatically blank this display while controlled",
    host_perms_title: "Permissions",
    perm_screen_rec: "Screen Recording",
    perm_accessibility: "Input Control",
    perm_granted: "Granted",
    perm_denied: "Missing",
    btn_open_settings: "Open Settings",

    settings_title: "Settings",
    settings_subtitle: "Display, audio, gaming, and appearance",
    settings_video_title: "Display & Performance",
    settings_fps: "Default FPS",
    auto_bitrate_label: "Auto Bitrate",
    auto_bitrate_desc: "Automatically adjust bitrate and FPS on network jitter or packet loss",
    max_bitrate_label: "Max Bitrate",
    settings_bitrate: "Bitrate",
    settings_codec: "Video Codec",
    settings_gpu_strategy: "Hardware Acceleration",
    gpu_pref_igpu: "iGPU First",
    gpu_pref_dgpu: "dGPU First",
    gpu_pref_auto: "Auto",
    gpu_pref_cpu: "CPU Only",
    gpu_tag_igpu: "iGPU",
    gpu_tag_dgpu: "dGPU",
    gpu_tag_active: "Active",
    settings_nvenc_title: "Hardware Encoder Preset",
    settings_nvenc_preset_title: "Encoding Preset",
    settings_nvenc_preset_sub: "Applies to all GPUs (Apple / NVIDIA / Intel / AMD) & CPU; Ultra has lowest latency, Balanced/Quality sharpen detail",
    nvenc_preset_p1: "Ultra (P1)",
    nvenc_preset_p2: "Fast (P2)",
    nvenc_preset_p4: "Balanced (P4)",
    nvenc_preset_p6: "Quality (P6)",
    settings_gaming_title: "Audio & Gaming",
    settings_audio_title: "Remote Audio",
    settings_audio_sub: "Stream remote system sound in real time",
    settings_fps_sens: "FPS Mouse Sensitivity",
    settings_remote_cursor_title: "Synced Remote Cursor",
    settings_remote_cursor_sub: "Hide local cursor and stream host cursor so dragged windows stay locked",
    settings_gamepad_title: "Gamepad",
    settings_gamepad_sub: "Forward local controller input (Ctrl+Alt+G to lock mouse)",
    settings_network_title: "Files & Network",
    settings_port: "Port",
    btn_apply_restart: "Apply & Restart",
    settings_clip_threshold: "Clipboard Auto-Sync",
    settings_recv_dir: "Download Folder",
    btn_open_dir: "Open Folder",
    settings_shortcuts_title: "Privacy & Shortcuts",
    settings_privacy_mode: "Privacy Screen Style",
    settings_privacy_mode_sub: "Hint shows status card and exit button; Full Black hides everything (use shortcut below to exit)",
    privacy_mode_hint: "Hint",
    privacy_mode_full_black: "Full Black",
    toast_privacy_mode_set: "Privacy mode set to: ",
    settings_disconnect_hotkey: "Disconnect Host Shortcut",
    settings_disconnect_hotkey_sub: "Press anytime while controlled on macOS / Windows / Linux (works with or without privacy blackout)",
    btn_edit_hotkey: "Edit",
    btn_reset_hotkey: "Reset",
    hotkey_recording_hint: "Press shortcut (Esc to cancel)",
    hotkey_need_modifier: "Include at least one modifier: Ctrl, Shift, or Alt",
    hotkey_no_mac_cmd: "Avoid Command key for cross-platform compatibility; use Ctrl / Shift / Alt",
    toast_hotkey_updated: "Disconnect shortcut updated: ",
    toast_hotkey_reset: "Shortcut reset to default: ",
    settings_appearance_title: "Language & Appearance",
    settings_language: "Language",
    settings_theme: "Theme",
    theme_dark: "Dark",
    theme_light: "Light",
    autostart_label: "Launch at Login",
    autostart_desc: "Start minimized in the system tray at login for unattended access",

    connect_to: "Connect to",
    tab_pin: "Pairing PIN",
    tab_password: "Password",
    input_pin_hint: "Enter 6-digit pairing PIN",
    input_pwd_hint: "Enter unattended password",
    remember_pwd_label: "Remember password",
    btn_forget_pwd: "Forget",
    connecting_saved_pwd: "Connecting with saved password…",
    btn_connecting: "Connecting...",
    btn_establish_connect: "Connect",
    btn_cancel: "Cancel",
    err_bad_addr: "Invalid address. Use IP:port",
    err_empty_pin: "Please enter the 6-digit PIN",
    err_empty_pwd: "Please enter the password",
    approval_title: "Control Request",
    approval_desc: "Requests access to view this screen and inject input.",
    btn_allow: "Allow",
    btn_reject: "Reject",
    tooltip_close: "Close",

    waiting_first_frame: "Waiting for first video frame…",
    reconnecting_title: "Connection lost, reconnecting…",
    retry_now: "Retry Now",
    reconnected_toast: "Reconnected to remote host",
    fps_lock_hint: "FPS mouse locked · Press Ctrl+Alt+G to unlock",
    tooltip_expand_hud: "Expand toolbar",
    tooltip_collapse_hud: "Collapse toolbar",
    tooltip_more_menu: "More (Resolution / Volume / Gamepad / Layout)",
    tooltip_disconnect: "Disconnect",
    tooltip_audio_on: "Audio on (click to mute)",
    tooltip_audio_off: "Audio muted (click to unmute)",
    tooltip_fps_lock: "FPS relative mouse (Ctrl+Alt+G)",
    tooltip_privacy_on: "Privacy blackout on (click to restore)",
    tooltip_privacy_off: "Privacy blackout (dim host screen)",
    tooltip_clipboard_drawer: "Clipboard & Files",
    tooltip_fullscreen_enter: "Fullscreen (Ctrl+Alt+F)",
    tooltip_fullscreen_exit: "Exit Fullscreen (Ctrl+Alt+F)",
    menu_resolution: "Resolution",
    menu_codec: "Video Codec",
    menu_res_host: "Host Display",
    menu_res_controller: "Client Display",
    menu_res_custom: "Custom",
    menu_sync_host_mode: "Match host resolution",
    menu_display: "Display",
    menu_audio_vol: "Volume",
    menu_remote_cursor: "Synced Remote Cursor",
    menu_block_local_input: "Lock host input while blanked",
    menu_gamepad: "Gamepad",
    menu_hud_mode: "Toolbar Layout",
    hud_floating: "Float",
    hud_docked: "Docked",
    hud_collapsed: "Mini",
    gp_connected: "Connected",
    gp_ready: "Not connected",
    gp_unsupported: "Unavailable",
    btn_apply: "Apply",
    btn_disconnect: "Leave",

    drawer_title: "Clipboard & Files",
    drawer_collapse: "Close",
    drawer_drop_title: "Drop files onto viewport to send",
    drawer_drop_sub: "Remote copied files paste locally",
    btn_pick_files: "Send Files",
    btn_recv_dir: "Open Folder",
    section_pending_offers: "Incoming Offers",
    btn_accept_to_clipboard: "Receive to Clipboard",
    section_transfers: "Transfers",
    transfers_empty: "No transfers yet",
    dir_send: "Send",
    dir_recv: "Recv",
};

static ZH_HANT: Strings = Strings {
    window_title: "LANRemote — 區域網路遠端控制",
    brand_subtitle: "區域網路極速遠控",
    tray_tooltip: "LANRemote — 區域網路遠端控制",
    tray_show_window: "顯示主視窗",
    tray_quit: "結束應用程式",

    nav_devices: "遠端裝置",
    nav_host: "本機被控",
    nav_settings: "偏好設定",
    switch_to_light: "淺色",
    switch_to_dark: "深色",
    host_stopped_short: "已停止",
    pin_copy_hint: "配對碼（點擊複製）",
    toast_pin_copied: "已複製配對碼",
    toast_pin_refreshed: "已重新整理配對碼",
    toast_addr_copied: "已複製本機位址",
    toast_peer_removed: "已移除儲存裝置",
    toast_pwd_updated: "無人值守密碼已更新",
    toast_pwd_cleared: "已清除無人值守密碼",
    toast_pwd_set_failed: "密碼設定失敗：",
    toast_peer_pwd_cleared: "已清除該裝置的儲存密碼",

    devices_title: "遠端裝置",
    devices_subtitle: "選擇附近裝置，或輸入位址直連",
    direct_connect_hint: "輸入位址，如 192.168.1.100:29480",
    btn_direct_connect: "直連",
    saved_peers_title: "常用裝置",
    saved_peers_empty: "連線過的裝置會自動儲存在這裡",
    btn_connect: "連線",
    tooltip_remove_peer: "移除裝置",
    peer_pwd_saved_badge: "已記密碼",
    tooltip_peer_auth: "修改密碼 / 切換驗證方式",
    wake_host: "遠端喚醒 (WoL)",
    edit_mac: "設定喚醒 MAC 位址",
    mac_dialog_title: "設定遠端喚醒 (WoL)",
    mac_input_hint: "實體網卡 MAC，如 AA:BB:CC:DD:EE:FF（留空清除）",
    wol_sent_toast: "已發送遠端喚醒魔術封包",
    wol_online_toast: "裝置已喚醒並上線",
    mac_saved_toast: "已儲存裝置 MAC 位址",
    invalid_mac_toast: "MAC 位址格式無效（需為單播網卡位址）",
    mdns_title: "附近裝置",
    mdns_scanning: "掃描中",
    mdns_empty_title: "暫未發現附近裝置",
    mdns_empty_sub: "若裝置不在同一區網，可在上方輸入位址直連",

    host_title: "本機被控",
    host_subtitle: "分享本機螢幕與控制權限",
    host_creds_title: "連線憑證",
    host_running_pill: "執行中",
    host_stopped_pill: "已停止",
    host_pin_label: "臨時 6 位配對碼",
    host_addr_label: "本機位址",
    tooltip_refresh_pin: "重新整理配對碼",
    tooltip_copy_pin: "複製配對碼",
    tooltip_copy_addr: "複製連線位址",
    host_current_client: "目前控制端",
    btn_unblank_now: "立即亮屏",
    host_security_title: "安全與隱私",
    host_pwd_enabled: "已啟用密碼直連",
    host_pin_only: "僅配對碼確認",
    host_pwd_label: "無人值守密碼",
    host_pwd_hint: "輸入新存取密碼",
    host_pwd_hint_saved: "已設定（重啟自動保留，輸入可修改）",
    btn_save_pwd: "儲存密碼",
    btn_clear: "清除",
    host_auto_privacy_title: "被控時自動開啟隱私熄屏",
    host_auto_privacy_sub: "被控時自動熄滅本機螢幕以保護隱私",
    host_perms_title: "系統權限",
    perm_screen_rec: "螢幕錄製權限",
    perm_accessibility: "鍵鼠控制權限",
    perm_granted: "已授權",
    perm_denied: "未授權",
    btn_open_settings: "開啟設定",

    settings_title: "偏好設定",
    settings_subtitle: "畫面、音訊、遊戲與介面設定",
    settings_video_title: "畫面與效能",
    settings_fps: "預設幀率",
    auto_bitrate_label: "自適應碼率",
    auto_bitrate_desc: "根據區網延遲與掉包自動調節碼率與幀率，避免擁塞卡頓",
    max_bitrate_label: "碼率上限",
    settings_bitrate: "畫質碼率",
    settings_codec: "視訊編碼",
    settings_gpu_strategy: "硬體加速",
    gpu_pref_igpu: "內顯優先",
    gpu_pref_dgpu: "獨顯優先",
    gpu_pref_auto: "自動",
    gpu_pref_cpu: "僅 CPU",
    gpu_tag_igpu: "內顯",
    gpu_tag_dgpu: "獨顯",
    gpu_tag_active: "目前使用",
    settings_nvenc_title: "硬體編碼與畫質檔位",
    settings_nvenc_preset_title: "編碼檔位",
    settings_nvenc_preset_sub: "適用於所有顯示卡（Apple / NVIDIA / Intel / AMD）與軟編；極速延遲最低，均衡/畫質更清晰",
    nvenc_preset_p1: "極速 (P1)",
    nvenc_preset_p2: "效能 (P2)",
    nvenc_preset_p4: "均衡 (P4)",
    nvenc_preset_p6: "畫質 (P6)",
    settings_gaming_title: "音訊與遊戲",
    settings_audio_title: "傳輸遠端聲音",
    settings_audio_sub: "即時播放被控端系統聲音",
    settings_fps_sens: "遊戲滑鼠靈敏度",
    settings_remote_cursor_title: "遠端同步游標",
    settings_remote_cursor_sub: "隱藏本機指標並在畫面內合成遠端指標，拖曳視窗完全貼合",
    settings_gamepad_title: "遊戲手把",
    settings_gamepad_sub: "將本機手把輸入同步至遠端（Ctrl+Alt+G 鎖定滑鼠）",
    settings_network_title: "檔案與網路",
    settings_port: "服務連接埠",
    btn_apply_restart: "套用並重啟",
    settings_clip_threshold: "剪貼簿檔案自動同步",
    settings_recv_dir: "檔案接收目錄",
    btn_open_dir: "開啟目錄",
    settings_shortcuts_title: "隱私與快捷鍵",
    settings_privacy_mode: "隱私黑屏樣式",
    settings_privacy_mode_sub: "提示模式顯示狀態卡片與退出按鈕；全黑模式完全黑屏（按下方快捷鍵退出）",
    privacy_mode_hint: "提示",
    privacy_mode_full_black: "全黑",
    toast_privacy_mode_set: "已切換隱私模式為：",
    settings_disconnect_hotkey: "中斷被控快捷鍵",
    settings_disconnect_hotkey_sub: "在 macOS / Windows / Linux 被控時隨時按此組合鍵中斷遠控（隱私黑屏開/關皆生效）",
    btn_edit_hotkey: "修改",
    btn_reset_hotkey: "恢復預設",
    hotkey_recording_hint: "請按下快捷鍵組合（Esc 取消）",
    hotkey_need_modifier: "請至少搭配 Ctrl / Shift / Alt 中一個修飾鍵",
    hotkey_no_mac_cmd: "為相容多平台，請勿使用 Command 鍵，改用 Ctrl / Shift / Alt",
    toast_hotkey_updated: "已更新中斷快捷鍵：",
    toast_hotkey_reset: "已恢復預設快捷鍵：",
    settings_appearance_title: "語言與外觀",
    settings_language: "介面語言",
    settings_theme: "主題模式",
    theme_dark: "深色",
    theme_light: "淺色",
    autostart_label: "開機自動啟動",
    autostart_desc: "登入系統後在背景靜默啟動並駐留系統匣，隨時接受區網遠控",

    connect_to: "連線到",
    tab_pin: "6 位配對碼",
    tab_password: "無人值守密碼",
    input_pin_hint: "輸入被控端顯示的 6 位配對碼",
    input_pwd_hint: "輸入被控端存取密碼",
    remember_pwd_label: "記住密碼，下次直接連線",
    btn_forget_pwd: "清除密碼",
    connecting_saved_pwd: "正在使用已儲存密碼連線…",
    btn_connecting: "連線中...",
    btn_establish_connect: "建立連線",
    btn_cancel: "取消",
    err_bad_addr: "位址格式無效，請輸入 IP:連接埠",
    err_empty_pin: "請輸入 6 位配對碼",
    err_empty_pwd: "請輸入存取密碼",
    approval_title: "遠端控制請求",
    approval_desc: "請求連線到本機桌面並注入鍵鼠操作。",
    btn_allow: "允許控制",
    btn_reject: "拒絕",
    tooltip_close: "關閉",

    waiting_first_frame: "正在等待被控端首幀畫面…",
    reconnecting_title: "連線中斷，正在自動重連…",
    retry_now: "立即重試",
    reconnected_toast: "已自動恢復遠端連線",
    fps_lock_hint: "FPS 相對滑鼠已鎖定 · Ctrl+Alt+G 解鎖",
    tooltip_expand_hud: "展開控制列",
    tooltip_collapse_hud: "收合懸浮列",
    tooltip_more_menu: "更多設定（解析度 / 音量 / 手把 / 版面）",
    tooltip_disconnect: "斷開連線",
    tooltip_audio_on: "音訊已開啟（點擊靜音）",
    tooltip_audio_off: "音訊已靜音（點擊開啟）",
    tooltip_fps_lock: "FPS 相對滑鼠模式 (Ctrl+Alt+G)",
    tooltip_privacy_on: "隱私熄屏已開啟（點擊亮屏）",
    tooltip_privacy_off: "隱私熄屏（點擊熄滅被控端螢幕）",
    tooltip_clipboard_drawer: "剪貼簿與檔案傳輸",
    tooltip_fullscreen_enter: "進入全螢幕 (Ctrl+Alt+F)",
    tooltip_fullscreen_exit: "退出全螢幕 (Ctrl+Alt+F)",
    menu_resolution: "解析度",
    menu_codec: "視訊編碼",
    menu_res_host: "被控端解析度",
    menu_res_controller: "控制端解析度",
    menu_res_custom: "自訂",
    menu_sync_host_mode: "同步主機解析度",
    menu_display: "顯示器",
    menu_audio_vol: "音量",
    menu_remote_cursor: "遠端同步游標",
    menu_block_local_input: "熄屏時鎖定本機鍵鼠",
    menu_gamepad: "遊戲手把",
    menu_hud_mode: "控制列版面",
    hud_floating: "懸浮",
    hud_docked: "頂列",
    hud_collapsed: "收合",
    gp_connected: "已連線",
    gp_ready: "未連線",
    gp_unsupported: "不可用",
    btn_apply: "套用",
    btn_disconnect: "斷開",

    drawer_title: "剪貼簿與檔案",
    drawer_collapse: "收合",
    drawer_drop_title: "拖曳檔案到畫面即可極速傳送",
    drawer_drop_sub: "遠端複製檔案後，本機可直接貼上",
    btn_pick_files: "選擇檔案",
    btn_recv_dir: "接收目錄",
    section_pending_offers: "待接收檔案",
    btn_accept_to_clipboard: "接收並寫入剪貼簿",
    section_transfers: "傳輸進度",
    transfers_empty: "尚無傳輸記錄",
    dir_send: "傳送",
    dir_recv: "接收",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_languages_provide_distinct_core_labels() {
        let sc = strings(AppLanguage::ZhHans);
        let en = strings(AppLanguage::En);
        let tc = strings(AppLanguage::ZhHant);
        assert_ne!(sc.nav_devices, en.nav_devices);
        assert_ne!(sc.nav_devices, tc.nav_devices);
        assert_ne!(sc.settings_language, tc.settings_language);
        assert!(!sc.window_title.is_empty());
        assert!(!en.window_title.is_empty());
        assert!(!tc.window_title.is_empty());
        assert!(!sc.tray_tooltip.is_empty());
        assert!(!en.tray_tooltip.is_empty());
        assert!(!tc.tray_tooltip.is_empty());
        assert_ne!(sc.tray_show_window, en.tray_show_window);
        assert_ne!(sc.tray_show_window, tc.tray_show_window);
        assert_ne!(sc.tray_quit, en.tray_quit);
        assert_ne!(sc.tray_quit, tc.tray_quit);
        assert_ne!(sc.auto_bitrate_label, en.auto_bitrate_label);
        assert_ne!(sc.auto_bitrate_label, tc.auto_bitrate_label);
        assert_ne!(sc.reconnecting_title, en.reconnecting_title);
        assert_ne!(sc.reconnecting_title, tc.reconnecting_title);
        assert_ne!(sc.wake_host, en.wake_host);
        assert_ne!(sc.wake_host, tc.wake_host);
        assert_ne!(sc.autostart_label, en.autostart_label);
        assert_ne!(sc.autostart_label, tc.autostart_label);
        assert!(sc
            .reconnecting_status(AppLanguage::ZhHans, 2, 24)
            .contains("24"));
        assert!(en
            .reconnecting_status(AppLanguage::En, 2, 24)
            .contains("#2"));
        assert!(tc
            .reconnecting_status(AppLanguage::ZhHant, 2, 24)
            .contains("24"));
    }

    #[test]
    fn disconnect_reason_localization_translates_known_strings_and_strips_unmapped_scripts() {
        let en = strings(AppLanguage::En);
        let tc = strings(AppLanguage::ZhHant);
        let sc = strings(AppLanguage::ZhHans);

        assert_eq!(
            en.session_ended_msg(AppLanguage::En, "访问密码错误"),
            "Session ended: Invalid password"
        );
        assert_eq!(
            tc.session_ended_msg(AppLanguage::ZhHant, "访问密码错误"),
            "遠端工作階段已結束: 存取密碼錯誤"
        );
        assert_eq!(
            en.session_ended_msg(AppLanguage::En, "错误次数过多，请 12 秒后重试"),
            "Session ended: Too many attempts, retry in 12s"
        );
        assert_eq!(
            tc.session_ended_msg(
                AppLanguage::ZhHant,
                "自动重连握手超时 (192.168.1.20:29480)"
            ),
            "遠端工作階段已結束: 自動重連交握逾時 (192.168.1.20:29480)"
        );
        assert_eq!(
            en.client_disconnected_msg(AppLanguage::En, "控制端主动断开"),
            "Client disconnected: Disconnected by client"
        );
        assert_eq!(
            localize_disconnect_reason(AppLanguage::En, "连接已断开").as_deref(),
            Some("Connection closed")
        );
        assert_eq!(
            localize_disconnect_reason(AppLanguage::ZhHant, "等待主机认证响应超时").as_deref(),
            Some("等待主機驗證回應逾時")
        );
        // Pure ASCII transport diagnostics pass through unchanged.
        assert_eq!(
            en.session_ended_msg(AppLanguage::En, "QUIC handshake failed: connection lost"),
            "Session ended: QUIC handshake failed: connection lost"
        );
        // Unmapped non-ASCII Simplified Chinese substrings are omitted outside ZhHans.
        assert_eq!(
            en.session_ended_msg(AppLanguage::En, "未知底层异常：自定义简中文案"),
            "Session ended"
        );
        assert_eq!(
            tc.session_ended_msg(AppLanguage::ZhHant, "未知底层异常：自定义简中文案"),
            "遠端工作階段已結束"
        );
        assert_eq!(
            sc.session_ended_msg(AppLanguage::ZhHans, "未知底层异常：自定义简中文案"),
            "远程会话已结束: 未知底层异常：自定义简中文案"
        );
    }
}
