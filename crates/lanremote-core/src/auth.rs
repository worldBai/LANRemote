use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use lanremote_protocol::{AuthCapability, AuthCredentials, AuthFailureReason};
use parking_lot::Mutex;
use rand::Rng;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const MAX_FAILED_ATTEMPTS: u32 = 5;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(30);

/// Pending interactive approval request displayed on the host UI.
#[derive(Debug)]
pub struct PendingApproval {
    pub id: String,
    pub client_name: String,
    pub client_ip: String,
    pub respond: oneshot::Sender<bool>,
}

struct AuthState {
    pin: String,
    pin_enabled: bool,
    password_hash: Option<String>,
    failures: HashMap<IpAddr, (u32, Instant)>,
}

/// Manages 6-digit rotating PIN, Argon2id unattended passwords, and rate limiting.
pub struct AuthManager {
    state: Mutex<AuthState>,
    auto_approve_pin: bool,
}

impl AuthManager {
    pub fn new(pin_enabled: bool, password_hash: Option<String>, auto_approve_pin: bool) -> Self {
        Self {
            state: Mutex::new(AuthState {
                pin: generate_pin(),
                pin_enabled,
                password_hash,
                failures: HashMap::new(),
            }),
            auto_approve_pin,
        }
    }

    pub fn current_pin(&self) -> String {
        self.state.lock().pin.clone()
    }

    pub fn refresh_pin(&self) -> String {
        let new_pin = generate_pin();
        self.state.lock().pin = new_pin.clone();
        new_pin
    }

    pub fn set_pin_for_test(&self, pin: &str) {
        self.state.lock().pin = pin.to_string();
    }

    pub fn set_password(&self, plaintext: Option<&str>) -> Result<Option<String>, argon2::password_hash::Error> {
        let hash = match plaintext {
            Some(p) if !p.is_empty() => Some(hash_password(p)?),
            _ => None,
        };
        self.state.lock().password_hash = hash.clone();
        Ok(hash)
    }

    pub fn capabilities(&self) -> Vec<AuthCapability> {
        let st = self.state.lock();
        let mut caps = Vec::new();
        if st.pin_enabled {
            caps.push(AuthCapability::PinApproval);
        }
        if st.password_hash.is_some() {
            caps.push(AuthCapability::UnattendedPassword);
        }
        caps
    }

    pub fn auto_approve_pin(&self) -> bool {
        self.auto_approve_pin
    }

    pub fn has_password(&self) -> bool {
        self.state.lock().password_hash.is_some()
    }

    pub fn is_pin_enabled(&self) -> bool {
        self.state.lock().pin_enabled
    }

    pub fn check_rate_limit(&self, ip: IpAddr) -> Result<(), AuthFailureReason> {
        let mut st = self.state.lock();
        if st.failures.len() > 256 {
            st.failures
                .retain(|_, (_, since)| since.elapsed() < RATE_LIMIT_WINDOW);
        }
        if let Some((count, since)) = st.failures.get(&ip).copied() {
            let elapsed = since.elapsed();
            if count >= MAX_FAILED_ATTEMPTS && elapsed < RATE_LIMIT_WINDOW {
                return Err(AuthFailureReason::RateLimited {
                    retry_after_secs: (RATE_LIMIT_WINDOW - elapsed).as_secs().max(1),
                });
            }
            if elapsed >= RATE_LIMIT_WINDOW {
                st.failures.remove(&ip);
            }
        }
        Ok(())
    }

    /// Reserve an auth attempt slot atomically before running expensive verification.
    /// Increments the failure counter upfront so parallel attempts cannot bypass rate limiting;
    /// callers clear it on success.
    fn reserve_attempt(&self, ip: IpAddr) -> Result<(bool, String, Option<String>), AuthFailureReason> {
        let mut st = self.state.lock();
        if st.failures.len() > 256 {
            st.failures
                .retain(|_, (_, since)| since.elapsed() < RATE_LIMIT_WINDOW);
        }
        if let Some((count, since)) = st.failures.get(&ip).copied() {
            let elapsed = since.elapsed();
            if count >= MAX_FAILED_ATTEMPTS && elapsed < RATE_LIMIT_WINDOW {
                return Err(AuthFailureReason::RateLimited {
                    retry_after_secs: (RATE_LIMIT_WINDOW - elapsed).as_secs().max(1),
                });
            }
            if elapsed >= RATE_LIMIT_WINDOW {
                st.failures.remove(&ip);
            }
        }
        let entry = st.failures.entry(ip).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        // Anchor lockout window to the most recent failure so staggered guesses get a full lockout.
        entry.1 = Instant::now();
        Ok((st.pin_enabled, st.pin.clone(), st.password_hash.clone()))
    }

    pub fn verify_credentials(
        &self,
        ip: IpAddr,
        creds: &AuthCredentials,
    ) -> Result<bool, AuthFailureReason> {
        let (pin_enabled, pin, pwd_hash) = self.reserve_attempt(ip)?;
        self.check_credentials_inner(ip, creds, pin_enabled, &pin, pwd_hash.as_deref())
    }

    /// Async verification that offloads Argon2id password verification to `spawn_blocking`.
    pub async fn verify_credentials_async(
        &self,
        ip: IpAddr,
        creds: AuthCredentials,
    ) -> Result<bool, AuthFailureReason> {
        let (pin_enabled, pin, pwd_hash) = self.reserve_attempt(ip)?;
        match creds {
            AuthCredentials::Pin { code, .. } => {
                if !pin_enabled {
                    self.undo_reserved_failure(ip);
                    return Err(AuthFailureReason::MethodDisabled);
                }
                if constant_time_eq(code.trim().as_bytes(), pin.as_bytes()) {
                    self.clear_failures(ip);
                    Ok(!self.auto_approve_pin)
                } else {
                    Err(AuthFailureReason::InvalidPin)
                }
            }
            AuthCredentials::Password { password, .. } => {
                let Some(hash) = pwd_hash else {
                    self.undo_reserved_failure(ip);
                    return Err(AuthFailureReason::MethodDisabled);
                };
                let ok = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
                    .await
                    .unwrap_or(false);
                if ok {
                    self.clear_failures(ip);
                    Ok(false)
                } else {
                    Err(AuthFailureReason::InvalidPassword)
                }
            }
        }
    }

    fn check_credentials_inner(
        &self,
        ip: IpAddr,
        creds: &AuthCredentials,
        pin_enabled: bool,
        pin: &str,
        pwd_hash: Option<&str>,
    ) -> Result<bool, AuthFailureReason> {
        match creds {
            AuthCredentials::Pin { code, .. } => {
                if !pin_enabled {
                    self.undo_reserved_failure(ip);
                    return Err(AuthFailureReason::MethodDisabled);
                }
                if constant_time_eq(code.trim().as_bytes(), pin.as_bytes()) {
                    self.clear_failures(ip);
                    // Returns Ok(true) when host UI approval is still needed.
                    Ok(!self.auto_approve_pin)
                } else {
                    Err(AuthFailureReason::InvalidPin)
                }
            }
            AuthCredentials::Password { password, .. } => {
                let Some(hash) = pwd_hash else {
                    self.undo_reserved_failure(ip);
                    return Err(AuthFailureReason::MethodDisabled);
                };
                if verify_password(password, hash) {
                    self.clear_failures(ip);
                    Ok(false) // Unattended password requires no interactive prompt.
                } else {
                    Err(AuthFailureReason::InvalidPassword)
                }
            }
        }
    }

    fn undo_reserved_failure(&self, ip: IpAddr) {
        let mut st = self.state.lock();
        if let Some((count, _)) = st.failures.get_mut(&ip) {
            if *count <= 1 {
                st.failures.remove(&ip);
            } else {
                *count -= 1;
            }
        }
    }

    fn clear_failures(&self, ip: IpAddr) {
        self.state.lock().failures.remove(&ip);
    }
}

pub fn generate_pin() -> String {
    let n: u32 = rand::rngs::OsRng.gen_range(0..1_000_000);
    format!("{n:06}")
}

pub fn hash_password(password: &str) -> Result<String, argon2::password_hash::Error> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    Ok(argon2.hash_password(password.as_bytes(), &salt)?.to_string())
}

pub fn verify_password(password: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_window_resets_to_latest_failure() {
        let auth = AuthManager::new(true, None, false);
        let ip: IpAddr = "192.168.1.50".parse().unwrap();
        let bad = AuthCredentials::Pin {
            code: "000000".into(),
            client_name: "attacker".into(),
        };
        auth.set_pin_for_test("123456");

        // Simulate first failure 25s ago, then 4 more right now: lockout must still be ~30s.
        for _ in 0..4 {
            assert!(matches!(
                auth.verify_credentials(ip, &bad),
                Err(AuthFailureReason::InvalidPin)
            ));
        }
        if let Some((_, since)) = auth.state.lock().failures.get_mut(&ip) {
            *since = Instant::now() - Duration::from_secs(25);
        }
        assert!(matches!(
            auth.verify_credentials(ip, &bad),
            Err(AuthFailureReason::InvalidPin)
        ));
        match auth.verify_credentials(ip, &bad) {
            Err(AuthFailureReason::RateLimited { retry_after_secs }) => {
                assert!(
                    retry_after_secs >= 25,
                    "expected full lockout window, got {retry_after_secs}s"
                );
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }
}
