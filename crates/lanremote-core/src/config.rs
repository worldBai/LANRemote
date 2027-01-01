use anyhow::{Context, Result};
use directories::ProjectDirs;
use lanremote_platform::{DisconnectHotkey, GpuPreference, NvencConfig, PrivacyDisplayMode};
use parking_lot::Mutex;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn default_true() -> bool {
    true
}

fn default_sensitivity() -> f32 {
    1.0
}

const VAULT_KEY_FILE: &str = "vault.key";
const VAULT_PREFIX_V1: &str = "v1";
const VAULT_PREFIX_V2: &str = "v2";
static VAULT_KEY_LOCK: Mutex<()> = Mutex::new(());

/// UI display language persisted in `config.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppLanguage {
    #[default]
    ZhHans,
    En,
    ZhHant,
}

/// Saved peer entry for quick reconnection across routed LAN subnets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPeer {
    pub name: String,
    pub endpoint: String,
    pub os: String,
    pub fingerprint: Option<String>,
    /// Authenticated-encrypted unattended password (bound to local `vault.key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_password_enc: Option<String>,
    /// Optional unicast hardware MAC address (`"aa:bb:cc:dd:ee:ff"`) for Wake-on-LAN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_addr: Option<String>,
}

fn non_empty_fp(fp: Option<&str>) -> Option<&str> {
    fp.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
}

fn is_valid_hex_fp(fp: &str) -> bool {
    fp.len() >= 16 && fp.len() <= 64 && fp.bytes().all(|b| b.is_ascii_hexdigit())
}

fn fps_match(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if is_valid_hex_fp(a) && is_valid_hex_fp(b) {
        let al = a.to_ascii_lowercase();
        let bl = b.to_ascii_lowercase();
        return al.starts_with(&bl) || bl.starts_with(&al);
    }
    false
}

fn peer_matches(peer: &SavedPeer, endpoint: &str, fingerprint: Option<&str>) -> bool {
    if let (Some(pf), Some(fp)) = (non_empty_fp(peer.fingerprint.as_deref()), non_empty_fp(fingerprint)) {
        // When both fingerprints are known, require them to match even if DHCP reused the IP.
        return fps_match(pf, fp);
    }
    peer.endpoint.trim().eq_ignore_ascii_case(endpoint.trim())
}

#[cfg(any(target_os = "windows", test))]
fn format_windows_owner_only_sddl(user_sid: &str, is_dir: bool) -> String {
    if is_dir {
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user_sid})")
    } else {
        format!("D:P(A;;FA;;;SY)(A;;FA;;;{user_sid})")
    }
}

#[cfg(target_os = "windows")]
mod win_acl {
    use super::format_windows_owner_only_sddl;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        _attributes: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_info_class: u32,
            token_info: *mut c_void,
            token_info_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            security_descriptor: *mut c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            object_name: *mut u16,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }

    pub fn apply_owner_only_acl(path: &Path, is_dir: bool) {
        unsafe {
            let mut token: *mut c_void = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null()
            {
                return;
            }

            let mut needed = 0u32;
            let _ = GetTokenInformation(token, TOKEN_USER, null_mut(), 0, &mut needed);
            if needed == 0 {
                CloseHandle(token);
                return;
            }
            let buf_words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
            let mut buf = vec![0u64; buf_words];
            if GetTokenInformation(
                token,
                TOKEN_USER,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) == 0
                || (needed as usize) < std::mem::size_of::<SidAndAttributes>()
            {
                CloseHandle(token);
                return;
            }
            let user = &*(buf.as_ptr().cast::<SidAndAttributes>());
            let mut sid_ptr: *mut u16 = null_mut();
            if ConvertSidToStringSidW(user.sid, &mut sid_ptr) == 0 || sid_ptr.is_null() {
                CloseHandle(token);
                return;
            }
            let mut sid_len = 0usize;
            while *sid_ptr.add(sid_len) != 0 {
                sid_len += 1;
            }
            let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr, sid_len));
            LocalFree(sid_ptr.cast());
            CloseHandle(token);

            let sddl = format_windows_owner_only_sddl(&sid_str, is_dir);
            let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sd: *mut c_void = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
                || sd.is_null()
            {
                return;
            }

            let mut dacl_present = 0i32;
            let mut dacl_defaulted = 0i32;
            let mut dacl: *mut c_void = null_mut();
            if GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) != 0
                && dacl_present != 0
            {
                let mut path_w: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let status = SetNamedSecurityInfoW(
                    path_w.as_mut_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    dacl,
                    null_mut(),
                );
                if status != 0 {
                    tracing::warn!(
                        "SetNamedSecurityInfoW failed for {}: error {status}",
                        path.display()
                    );
                }
            }
            LocalFree(sd);
        }
    }
}

pub(crate) fn set_owner_only_permissions(path: &Path, is_dir: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
    #[cfg(target_os = "windows")]
    {
        win_acl::apply_owner_only_acl(path, is_dir);
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = (path, is_dir);
    }
}

fn set_owner_only_dir(dir: &Path) {
    set_owner_only_permissions(dir, true);
}

fn set_owner_only_file(path: &Path) {
    set_owner_only_permissions(path, false);
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        set_owner_only_dir(parent);
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
    let write_res = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to write {}", tmp.display()));
    }
    set_owner_only_file(&tmp);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("failed to rename into {}", path.display()));
    }
    set_owner_only_file(path);
    Ok(())
}

fn load_or_create_vault_key(dir: &Path) -> Result<[u8; 32]> {
    let _guard = VAULT_KEY_LOCK.lock();
    let key_path = dir.join(VAULT_KEY_FILE);
    if key_path.exists() {
        let raw = fs::read(&key_path)
            .with_context(|| format!("failed to read {}", key_path.display()))?;
        if raw.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&raw);
            return Ok(key);
        }
    }
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    write_atomic_private(&key_path, &key)?;
    Ok(key)
}

/// RFC 2104 HMAC-SHA256.
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn xor_keystream(key: &[u8; 32], nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (block_idx, chunk) in (0_u64..).zip(data.chunks(32)) {
        let mut h = Sha256::new();
        h.update(key);
        h.update(b"enc");
        h.update(nonce);
        h.update(block_idx.to_le_bytes());
        let ks = h.finalize();
        for (&b, &k) in chunk.iter().zip(ks.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn compute_legacy_mac_v1(key: &[u8; 32], nonce: &[u8; 16], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(key);
    h.update(b"mac");
    h.update(nonce);
    h.update(ciphertext);
    h.finalize().into()
}

fn compute_mac_v2(mac_key: &[u8; 32], nonce: &[u8; 16], ciphertext: &[u8]) -> [u8; 32] {
    let mut msg = Vec::with_capacity(nonce.len() + ciphertext.len());
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(ciphertext);
    hmac_sha256(mac_key, &msg)
}

fn derive_v2_keys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let enc_key = hmac_sha256(master, b"lanremote-vault-enc-v2");
    let mac_key = hmac_sha256(master, b"lanremote-vault-mac-v2");
    (enc_key, mac_key)
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn encrypt_peer_password_in_dir(dir: &Path, plaintext: &str) -> Result<String> {
    let master = load_or_create_vault_key(dir)?;
    let (enc_key, mac_key) = derive_v2_keys(&master);
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = xor_keystream(&enc_key, &nonce, plaintext.as_bytes());
    let tag = compute_mac_v2(&mac_key, &nonce, &ct);
    Ok(format!(
        "{VAULT_PREFIX_V2}:{}:{}:{}",
        hex::encode(nonce),
        hex::encode(ct),
        hex::encode(tag)
    ))
}

pub fn encrypt_peer_password(plaintext: &str) -> Result<String> {
    encrypt_peer_password_in_dir(&AppConfig::config_dir(), plaintext)
}

pub fn decrypt_peer_password_in_dir(dir: &Path, encoded: &str) -> Option<String> {
    let mut parts = encoded.split(':');
    let version = parts.next()?;
    if version != VAULT_PREFIX_V2 && version != VAULT_PREFIX_V1 {
        return None;
    }
    let nonce_bytes = hex::decode(parts.next()?).ok()?;
    let ct_bytes = hex::decode(parts.next()?).ok()?;
    let tag_bytes = hex::decode(parts.next()?).ok()?;
    if parts.next().is_some() || nonce_bytes.len() != 16 || tag_bytes.len() != 32 {
        return None;
    }
    let key_raw = fs::read(dir.join(VAULT_KEY_FILE)).ok()?;
    if key_raw.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&key_raw);
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&nonce_bytes);
    if version == VAULT_PREFIX_V2 {
        let (enc_key, mac_key) = derive_v2_keys(&key);
        let expected = compute_mac_v2(&mac_key, &nonce, &ct_bytes);
        if !constant_time_eq_bytes(&expected, &tag_bytes) {
            return None;
        }
        let pt = xor_keystream(&enc_key, &nonce, &ct_bytes);
        String::from_utf8(pt).ok()
    } else {
        let expected = compute_legacy_mac_v1(&key, &nonce, &ct_bytes);
        if !constant_time_eq_bytes(&expected, &tag_bytes) {
            return None;
        }
        let pt = xor_keystream(&key, &nonce, &ct_bytes);
        String::from_utf8(pt).ok()
    }
}

pub fn decrypt_peer_password(encoded: &str) -> Option<String> {
    decrypt_peer_password_in_dir(&AppConfig::config_dir(), encoded)
}

/// Persistent application configuration stored under the OS config directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub listen_port: u16,
    pub enable_pin_auth: bool,
    /// Optional Argon2id PHC hash string for unattended password access.
    pub unattended_password_hash: Option<String>,
    pub auto_privacy_on_connect: bool,
    pub clipboard_auto_sync_mb: u64,
    pub receive_dir: PathBuf,
    pub default_fps: u32,
    pub default_bitrate_kbps: u32,
    #[serde(default = "default_true")]
    pub auto_bitrate: bool,
    #[serde(default)]
    pub dark_mode: Option<bool>,
    #[serde(default)]
    pub language: AppLanguage,
    #[serde(default)]
    pub gpu_preference: GpuPreference,
    #[serde(default)]
    pub nvenc: NvencConfig,
    #[serde(default)]
    pub video_codec: lanremote_protocol::VideoCodec,
    #[serde(default = "default_true")]
    pub enable_audio: bool,
    #[serde(default = "default_true")]
    pub enable_gamepad: bool,
    #[serde(default = "default_sensitivity")]
    pub fps_mouse_sensitivity: f32,
    #[serde(default)]
    pub remote_cursor_mode: bool,
    #[serde(default = "default_true")]
    pub sync_host_resolution: bool,
    #[serde(default)]
    pub disconnect_hotkey: DisconnectHotkey,
    #[serde(default)]
    pub privacy_display_mode: PrivacyDisplayMode,
    #[serde(default)]
    pub saved_peers: Vec<SavedPeer>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = hostname::get()
            .ok()
            .and_then(|s| s.into_string().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "LANRemote-Device".to_string());
        let receive_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("LANRemote")))
            .unwrap_or_else(|| PathBuf::from("LANRemoteDownloads"));
        Self {
            device_id: Uuid::new_v4().to_string(),
            device_name: host,
            listen_port: lanremote_protocol::DEFAULT_PORT,
            enable_pin_auth: true,
            unattended_password_hash: None,
            auto_privacy_on_connect: false,
            clipboard_auto_sync_mb: 50,
            receive_dir,
            default_fps: 60,
            default_bitrate_kbps: 20_000,
            auto_bitrate: true,
            dark_mode: Some(true),
            language: AppLanguage::ZhHans,
            gpu_preference: GpuPreference::PreferIntegrated,
            nvenc: NvencConfig::default(),
            video_codec: lanremote_protocol::VideoCodec::H264AnnexB,
            enable_audio: true,
            enable_gamepad: true,
            fps_mouse_sensitivity: 1.0,
            remote_cursor_mode: false,
            sync_host_resolution: true,
            disconnect_hotkey: DisconnectHotkey::default(),
            privacy_display_mode: PrivacyDisplayMode::Hint,
            saved_peers: Vec::new(),
        }
    }
}

static CONFIG_DIR_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Override the persistent config directory (used by mobile hosts such as Android).
pub fn set_config_dir(dir: PathBuf) {
    let _ = CONFIG_DIR_OVERRIDE.set(dir);
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        if let Some(dir) = CONFIG_DIR_OVERRIDE.get() {
            return dir.clone();
        }
        ProjectDirs::from("com", "lanremote", "LANRemote")
            .map(|p| p.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".lanremote"))
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        // Heal accidental port=0 persisted by older debug/capture builds.
        if cfg.listen_port == 0 {
            cfg.listen_port = lanremote_protocol::DEFAULT_PORT;
        }
        Ok(cfg)
    }

    pub fn load_or_create() -> Result<Self> {
        let path = Self::config_path();
        if path.exists() {
            Self::load_from(&path)
        } else {
            let cfg = Self::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        write_atomic_private(path, json.as_bytes())
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_path())
    }

    pub fn find_saved_password_in_dir(
        &self,
        dir: &Path,
        endpoint: &str,
        fingerprint: Option<&str>,
    ) -> Option<String> {
        self.saved_peers
            .iter()
            .find(|p| peer_matches(p, endpoint, fingerprint))
            .and_then(|p| p.saved_password_enc.as_deref())
            .and_then(|enc| decrypt_peer_password_in_dir(dir, enc))
    }

    pub fn find_saved_password(
        &self,
        endpoint: &str,
        fingerprint: Option<&str>,
    ) -> Option<String> {
        self.find_saved_password_in_dir(&Self::config_dir(), endpoint, fingerprint)
    }

    pub fn has_saved_password(&self, endpoint: &str, fingerprint: Option<&str>) -> bool {
        self.saved_peers
            .iter()
            .find(|p| peer_matches(p, endpoint, fingerprint))
            .and_then(|p| p.saved_password_enc.as_ref())
            .is_some()
    }

    /// Upsert a saved peer entry.
    /// `password_update`:
    /// - `None`: preserve existing saved password
    /// - `Some(Some(pwd))`: encrypt and store `pwd`
    /// - `Some(None)`: clear saved password
    pub fn upsert_saved_peer_in_dir(
        &mut self,
        dir: &Path,
        name: String,
        endpoint: String,
        os: String,
        fingerprint: Option<String>,
        password_update: Option<Option<&str>>,
    ) -> Result<()> {
        let endpoint = endpoint.trim().to_string();
        let fingerprint = non_empty_fp(fingerprint.as_deref()).map(|s| s.to_ascii_lowercase());
        let encrypted_update = match password_update {
            None => None,
            Some(Some(pwd)) if !pwd.is_empty() => {
                Some(Some(encrypt_peer_password_in_dir(dir, pwd)?))
            }
            Some(_) => Some(None),
        };

        if let Some(existing) = self
            .saved_peers
            .iter_mut()
            .find(|p| peer_matches(p, &endpoint, fingerprint.as_deref()))
        {
            if !name.is_empty() {
                existing.name = name;
            }
            existing.endpoint = endpoint;
            if !os.is_empty() && os != "unknown" {
                existing.os = os;
            }
            if let Some(fp) = fingerprint {
                let cur_len = non_empty_fp(existing.fingerprint.as_deref())
                    .map(|s| s.len())
                    .unwrap_or(0);
                if cur_len == 0 || fp.len() >= cur_len {
                    existing.fingerprint = Some(fp);
                }
            }
            if let Some(new_pwd) = encrypted_update {
                existing.saved_password_enc = new_pwd;
            }
        } else {
            self.saved_peers.push(SavedPeer {
                name,
                endpoint,
                os,
                fingerprint,
                saved_password_enc: encrypted_update.flatten(),
                mac_addr: None,
            });
        }
        Ok(())
    }

    pub fn upsert_saved_peer(
        &mut self,
        name: String,
        endpoint: String,
        os: String,
        fingerprint: Option<String>,
        password_update: Option<Option<&str>>,
    ) -> Result<()> {
        self.upsert_saved_peer_in_dir(
            &Self::config_dir(),
            name,
            endpoint,
            os,
            fingerprint,
            password_update,
        )
    }

    pub fn clear_saved_password(&mut self, endpoint: &str, fingerprint: Option<&str>) -> bool {
        if let Some(existing) = self
            .saved_peers
            .iter_mut()
            .find(|p| peer_matches(p, endpoint, fingerprint))
        {
            if existing.saved_password_enc.take().is_some() {
                return true;
            }
        }
        false
    }

    pub fn remove_saved_peer(&mut self, endpoint: &str) -> bool {
        let target = endpoint.trim().to_ascii_lowercase();
        let before = self.saved_peers.len();
        self.saved_peers
            .retain(|p| p.endpoint.trim().to_ascii_lowercase() != target);
        self.saved_peers.len() != before
    }

    pub fn find_saved_mac(&self, endpoint: &str, fingerprint: Option<&str>) -> Option<String> {
        self.saved_peers
            .iter()
            .find(|p| peer_matches(p, endpoint, fingerprint))
            .and_then(|p| p.mac_addr.as_deref())
            .and_then(crate::wol::normalize_mac)
    }

    /// Update or clear a saved peer's Wake-on-LAN MAC address.
    /// Passing `Some("")` or `None` clears any stored MAC; invalid non-empty MAC strings return `Err`.
    pub fn set_saved_peer_mac(
        &mut self,
        endpoint: &str,
        fingerprint: Option<&str>,
        mac_input: Option<&str>,
    ) -> Result<bool> {
        let normalized = match mac_input.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let mac = crate::wol::parse_mac(raw)?;
                Some(crate::wol::format_mac(&mac))
            }
            None => None,
        };
        if let Some(existing) = self
            .saved_peers
            .iter_mut()
            .find(|p| peer_matches(p, endpoint, fingerprint))
        {
            existing.mac_addr = normalized;
            return Ok(true);
        }
        Ok(false)
    }

    /// Opportunistically populate an mDNS-advertised MAC address when the saved peer has none yet.
    /// Never overwrites an existing MAC address so manual wired-NIC WoL overrides on dual-NIC hosts survive.
    pub fn sync_discovered_mac(&mut self, endpoint: &str, fingerprint: Option<&str>, mac: &str) -> bool {
        let Some(norm) = crate::wol::normalize_mac(mac) else {
            return false;
        };
        if let Some(existing) = self
            .saved_peers
            .iter_mut()
            .find(|p| peer_matches(p, endpoint, fingerprint))
        {
            if existing.mac_addr.is_none() {
                existing.mac_addr = Some(norm);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_password_encrypt_decrypt_roundtrip_and_tamper_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let secret = "S3cr3t!密码#2026";
        let enc = encrypt_peer_password_in_dir(tmp.path(), secret).unwrap();
        assert!(enc.starts_with("v2:"));
        assert!(!enc.contains(secret));
        assert_eq!(
            decrypt_peer_password_in_dir(tmp.path(), &enc).as_deref(),
            Some(secret)
        );

        // Legacy v1 ciphertext remains readable for smooth upgrades.
        let key = load_or_create_vault_key(tmp.path()).unwrap();
        let nonce = [7u8; 16];
        let ct = xor_keystream(&key, &nonce, secret.as_bytes());
        let tag = compute_legacy_mac_v1(&key, &nonce, &ct);
        let legacy_v1 = format!("v1:{}:{}:{}", hex::encode(nonce), hex::encode(ct), hex::encode(tag));
        assert_eq!(
            decrypt_peer_password_in_dir(tmp.path(), &legacy_v1).as_deref(),
            Some(secret)
        );

        // Tampering any byte of ciphertext/tag must fail MAC check.
        let mut tampered = enc.clone();
        let last = if tampered.ends_with('0') { '1' } else { '0' };
        tampered.pop();
        tampered.push(last);
        assert_eq!(decrypt_peer_password_in_dir(tmp.path(), &tampered), None);
        assert_eq!(decrypt_peer_password_in_dir(tmp.path(), "v2:demo"), None);
    }

    #[test]
    fn windows_owner_only_sddl_formats_local_and_domain_sids() {
        let domain_sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        assert_eq!(
            format_windows_owner_only_sddl(domain_sid, true),
            format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{domain_sid})")
        );
        assert_eq!(
            format_windows_owner_only_sddl(domain_sid, false),
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{domain_sid})")
        );
        let local_sid = "S-1-5-21-100-200-300-1001";
        assert_eq!(
            format_windows_owner_only_sddl(local_sid, false),
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{local_sid})")
        );
    }

    #[test]
    fn peer_matches_rejects_mismatched_fingerprint_on_same_endpoint() {
        let peer = SavedPeer {
            name: "host".into(),
            endpoint: "192.168.1.100:29480".into(),
            os: "linux".into(),
            fingerprint: Some("aaaa1111bbbb2222".into()),
            saved_password_enc: None,
            mac_addr: None,
        };
        assert!(!peer_matches(&peer, "192.168.1.100:29480", Some("cccc3333dddd4444")));
        assert!(peer_matches(&peer, "192.168.1.200:29480", Some("AAAA1111BBBB2222")));
        assert!(peer_matches(&peer, "192.168.1.100:29480", None));
    }

    #[test]
    fn upsert_saved_peer_preserves_updates_and_clears_password() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();

        cfg.upsert_saved_peer_in_dir(
            tmp.path(),
            "linux-host".into(),
            "192.168.1.100:29480".into(),
            "unknown".into(),
            Some("fp-abc".into()),
            Some(Some("hunter2")),
        )
        .unwrap();
        assert_eq!(
            cfg.find_saved_password_in_dir(tmp.path(), "192.168.1.100:29480", None)
                .as_deref(),
            Some("hunter2")
        );

        // Metadata refresh with `password_update = None` must preserve saved password.
        cfg.upsert_saved_peer_in_dir(
            tmp.path(),
            "linux-host-renamed".into(),
            "192.168.1.101:29480".into(),
            "linux".into(),
            Some("fp-abc".into()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.saved_peers.len(), 1);
        assert_eq!(cfg.saved_peers[0].os, "linux");
        assert_eq!(
            cfg.find_saved_password_in_dir(tmp.path(), "192.168.1.101:29480", Some("fp-abc"))
                .as_deref(),
            Some("hunter2")
        );

        // Clearing password removes it cleanly while keeping peer metadata.
        assert!(cfg.clear_saved_password("192.168.1.101:29480", None));
        assert_eq!(
            cfg.find_saved_password_in_dir(tmp.path(), "192.168.1.101:29480", Some("fp-abc")),
            None
        );
        assert_eq!(cfg.saved_peers.len(), 1);
    }

    #[test]
    fn legacy_config_deserializes_and_heals_zero_port() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let legacy = serde_json::json!({
            "device_id": "id-1",
            "device_name": "mac",
            "listen_port": 0,
            "enable_pin_auth": true,
            "unattended_password_hash": "$argon2id$dummy",
            "auto_privacy_on_connect": true,
            "clipboard_auto_sync_mb": 50,
            "receive_dir": "/tmp/recv",
            "default_fps": 60,
            "default_bitrate_kbps": 12000,
            "saved_peers": [{
                "name": "linux-host",
                "endpoint": "192.168.1.100:29480",
                "os": "linux",
                "fingerprint": "fp-1"
            }]
        });
        fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();
        let cfg = AppConfig::load_from(&path).unwrap();
        assert_eq!(cfg.listen_port, lanremote_protocol::DEFAULT_PORT);
        assert_eq!(cfg.unattended_password_hash.as_deref(), Some("$argon2id$dummy"));
        assert_eq!(cfg.saved_peers[0].saved_password_enc, None);
        assert!(cfg.sync_host_resolution);
        assert_eq!(cfg.disconnect_hotkey, DisconnectHotkey::default());
        assert_eq!(
            cfg.disconnect_hotkey.display_string(),
            "Ctrl + Shift + Alt + Esc"
        );
        assert_eq!(cfg.privacy_display_mode, PrivacyDisplayMode::Hint);
        assert_eq!(cfg.nvenc, NvencConfig::default());
    }

    #[test]
    fn nvenc_config_roundtrips_custom_values_and_ignores_legacy_enabled() {
        let cfg = AppConfig {
            nvenc: NvencConfig {
                preset: lanremote_platform::NvencPreset::Quality,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.nvenc, cfg.nvenc);

        let mut legacy_val = serde_json::to_value(&cfg).unwrap();
        legacy_val["nvenc"] = serde_json::json!({"enabled": false, "preset": "Quality"});
        let legacy_parsed: AppConfig = serde_json::from_value(legacy_val).unwrap();
        assert_eq!(
            legacy_parsed.nvenc.preset,
            lanremote_platform::NvencPreset::Quality
        );
    }

    #[test]
    fn remove_saved_peer_removes_matching_endpoint() {
        let mut cfg = AppConfig::default();
        cfg.saved_peers.push(SavedPeer {
            name: "mac-a".into(),
            endpoint: "10.0.2.2:29489".into(),
            os: "macos".into(),
            fingerprint: None,
            saved_password_enc: None,
            mac_addr: None,
        });
        cfg.saved_peers.push(SavedPeer {
            name: "mac-b".into(),
            endpoint: "192.168.1.102:29480".into(),
            os: "macos".into(),
            fingerprint: Some("fp-b".into()),
            saved_password_enc: None,
            mac_addr: None,
        });

        assert!(cfg.remove_saved_peer(" 10.0.2.2:29489 "));
        assert_eq!(cfg.saved_peers.len(), 1);
        assert_eq!(cfg.saved_peers[0].endpoint, "192.168.1.102:29480");
        assert!(!cfg.remove_saved_peer("10.0.2.2:29489"));

        assert!(cfg
            .set_saved_peer_mac("192.168.1.102:29480", Some("fp-b"), Some("AA-BB-CC-11-22-33"))
            .unwrap());
        assert_eq!(
            cfg.find_saved_mac("192.168.1.102:29480", None).as_deref(),
            Some("aa:bb:cc:11:22:33")
        );
        // Metadata upsert preserves manually configured MAC address.
        let tmp_mac = tempfile::tempdir().unwrap();
        cfg.upsert_saved_peer_in_dir(
            tmp_mac.path(),
            "mac-b-renamed".into(),
            "192.168.1.102:29480".into(),
            "macos".into(),
            Some("fp-b".into()),
            None,
        )
        .unwrap();
        assert_eq!(
            cfg.find_saved_mac("192.168.1.102:29480", Some("fp-b")).as_deref(),
            Some("aa:bb:cc:11:22:33")
        );
        // Automatic mDNS sync must NOT clobber a manually configured MAC address unless cleared first.
        assert!(!cfg.sync_discovered_mac(
            "192.168.1.102:29480",
            Some("fp-b"),
            "00:11:22:33:44:55"
        ));
        assert_eq!(
            cfg.find_saved_mac("192.168.1.102:29480", Some("fp-b")).as_deref(),
            Some("aa:bb:cc:11:22:33")
        );
        cfg.set_saved_peer_mac("192.168.1.102:29480", Some("fp-b"), None)
            .unwrap();
        assert!(cfg.sync_discovered_mac(
            "192.168.1.102:29480",
            Some("fp-b"),
            "00:11:22:33:44:55"
        ));
        assert_eq!(
            cfg.find_saved_mac("192.168.1.102:29480", Some("fp-b")).as_deref(),
            Some("00:11:22:33:44:55")
        );
    }

    #[test]
    fn upsert_saved_peer_ignores_null_fp_and_upgrades_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        let prefix = "0123456789abcdef";
        let full = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        cfg.upsert_saved_peer_in_dir(
            tmp.path(),
            "host".into(),
            "192.168.1.10:29480".into(),
            "linux".into(),
            Some(prefix.into()),
            Some(Some("pw123")),
        )
        .unwrap();
        // "null" or whitespace must not erase an existing pinned fingerprint.
        cfg.upsert_saved_peer_in_dir(
            tmp.path(),
            "host".into(),
            "192.168.1.10:29480".into(),
            "linux".into(),
            Some("null".into()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.saved_peers[0].fingerprint.as_deref(), Some(prefix));

        // 64-char fingerprint matches 16-char prefix without duplicating and upgrades in place.
        cfg.upsert_saved_peer_in_dir(
            tmp.path(),
            "host".into(),
            "192.168.1.10:29480".into(),
            "linux".into(),
            Some(full.into()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.saved_peers.len(), 1);
        assert_eq!(cfg.saved_peers[0].fingerprint.as_deref(), Some(full));
        assert_eq!(
            decrypt_peer_password_in_dir(
                tmp.path(),
                cfg.saved_peers[0].saved_password_enc.as_deref().unwrap()
            )
            .as_deref(),
            Some("pw123")
        );
    }
}
