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

    pub fn verify_credentials(
        &self,
        ip: IpAddr,
        creds: &AuthCredentials,
    ) -> Result<bool, AuthFailureReason> {
        self.check_rate_limit(ip)?;
        let (pin_enabled, pin, pwd_hash) = {
            let st = self.state.lock();
            (st.pin_enabled, st.pin.clone(), st.password_hash.clone())
        };

        match creds {
            AuthCredentials::Pin { code, .. } => {
                if !pin_enabled {
                    return Err(AuthFailureReason::MethodDisabled);
                }
                if constant_time_eq(code.trim().as_bytes(), pin.as_bytes()) {
                    self.clear_failures(ip);
                    // Returns Ok(true) when host UI approval is still needed
                    Ok(!self.auto_approve_pin)
                } else {
                    self.record_failure(ip);
                    Err(AuthFailureReason::InvalidPin)
                }
            }
            AuthCredentials::Password { password, .. } => {
                let Some(hash) = pwd_hash else {
                    return Err(AuthFailureReason::MethodDisabled);
                };
                if verify_password(password, &hash) {
                    self.clear_failures(ip);
                    Ok(false) // Unattended password requires no interactive prompt
                } else {
                    self.record_failure(ip);
                    Err(AuthFailureReason::InvalidPassword)
                }
            }
        }
    }

    fn record_failure(&self, ip: IpAddr) {
        let mut st = self.state.lock();
        let entry = st.failures.entry(ip).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= RATE_LIMIT_WINDOW {
            *entry = (1, Instant::now());
        } else {
            entry.0 += 1;
        }
    }

    fn clear_failures(&self, ip: IpAddr) {
        self.state.lock().failures.remove(&ip);
    }
}

pub fn generate_pin() -> String {
    let n: u32 = rand::thread_rng().gen_range(0..1_000_000);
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
