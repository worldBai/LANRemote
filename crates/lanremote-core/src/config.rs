use anyhow::{Context, Result};
use directories::ProjectDirs;
use lanremote_platform::GpuPreference;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn default_true() -> bool {
    true
}

fn default_sensitivity() -> f32 {
    1.0
}

const VAULT_KEY_FILE: &str = "vault.key";
const VAULT_PREFIX: &str = "v1";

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
}

fn peer_matches(peer: &SavedPeer, endpoint: &str, fingerprint: Option<&str>) -> bool {
    if peer.endpoint == endpoint {
        return true;
    }
    if let (Some(pf), Some(fp)) = (peer.fingerprint.as_deref(), fingerprint) {
        if !pf.is_empty() && !fp.is_empty() && pf == fp {
            return true;
        }
    }
    false
}

fn set_owner_only_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn set_owner_only_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        set_owner_only_dir(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    set_owner_only_file(&tmp);
    fs::rename(&tmp, path)?;
    set_owner_only_file(path);
    Ok(())
}

fn load_or_create_vault_key(dir: &Path) -> Result<[u8; 32]> {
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

fn xor_keystream(key: &[u8; 32], nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut block_idx: u64 = 0;
    for chunk in data.chunks(32) {
        let mut h = Sha256::new();
        h.update(key);
        h.update(b"enc");
        h.update(nonce);
        h.update(block_idx.to_le_bytes());
        let ks = h.finalize();
        for (&b, &k) in chunk.iter().zip(ks.iter()) {
            out.push(b ^ k);
        }
        block_idx += 1;
    }
    out
}

fn compute_mac(key: &[u8; 32], nonce: &[u8; 16], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(key);
    h.update(b"mac");
    h.update(nonce);
    h.update(ciphertext);
    let digest = h.finalize();
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&digest);
    tag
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
    let key = load_or_create_vault_key(dir)?;
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = xor_keystream(&key, &nonce, plaintext.as_bytes());
    let tag = compute_mac(&key, &nonce, &ct);
    Ok(format!(
        "{VAULT_PREFIX}:{}:{}:{}",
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
    if parts.next()? != VAULT_PREFIX {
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
    let expected = compute_mac(&key, &nonce, &ct_bytes);
    if !constant_time_eq_bytes(&expected, &tag_bytes) {
        return None;
    }
    let pt = xor_keystream(&key, &nonce, &ct_bytes);
    String::from_utf8(pt).ok()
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
    #[serde(default)]
    pub dark_mode: Option<bool>,
    #[serde(default)]
    pub language: AppLanguage,
    #[serde(default)]
    pub gpu_preference: GpuPreference,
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
            default_bitrate_kbps: 12_000,
            dark_mode: Some(true),
            language: AppLanguage::ZhHans,
            gpu_preference: GpuPreference::PreferIntegrated,
            video_codec: lanremote_protocol::VideoCodec::H264AnnexB,
            enable_audio: true,
            enable_gamepad: true,
            fps_mouse_sensitivity: 1.0,
            remote_cursor_mode: false,
            sync_host_resolution: true,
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
            if fingerprint.as_ref().is_some_and(|fp| !fp.is_empty()) {
                existing.fingerprint = fingerprint;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_password_encrypt_decrypt_roundtrip_and_tamper_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let secret = "S3cr3t!密码#2026";
        let enc = encrypt_peer_password_in_dir(tmp.path(), secret).unwrap();
        assert!(enc.starts_with("v1:"));
        assert!(!enc.contains(secret));
        assert_eq!(
            decrypt_peer_password_in_dir(tmp.path(), &enc).as_deref(),
            Some(secret)
        );

        // Tampering any byte of ciphertext/tag must fail MAC check.
        let mut tampered = enc.clone();
        let last = if tampered.ends_with('0') { '1' } else { '0' };
        tampered.pop();
        tampered.push(last);
        assert_eq!(decrypt_peer_password_in_dir(tmp.path(), &tampered), None);
        assert_eq!(decrypt_peer_password_in_dir(tmp.path(), "v1:demo"), None);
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
        });
        cfg.saved_peers.push(SavedPeer {
            name: "mac-b".into(),
            endpoint: "192.168.1.102:29480".into(),
            os: "macos".into(),
            fingerprint: Some("fp-b".into()),
            saved_password_enc: None,
        });

        assert!(cfg.remove_saved_peer(" 10.0.2.2:29489 "));
        assert_eq!(cfg.saved_peers.len(), 1);
        assert_eq!(cfg.saved_peers[0].endpoint, "192.168.1.102:29480");
        assert!(!cfg.remove_saved_peer("10.0.2.2:29489"));
    }
}
