use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const BACKOFF_STEPS_MS: [u64; 5] = [250, 500, 1_000, 2_000, 4_000];
pub const DEFAULT_RECONNECT_WINDOW: Duration = Duration::from_secs(30);
pub const RECONNECT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
/// Dedicated QUIC ApplicationClose code signaling an intentional host-initiated disconnect/shutdown.
pub const APP_CLOSE_HOST_GOODBYE: u32 = 2;

/// Non-retriable authentication or TLS security error raised during connection establishment.
#[derive(Debug, thiserror::Error)]
pub enum FatalConnectError {
    #[error("{0}")]
    AuthRejected(String),
    #[error("{0}")]
    SecurityMismatch(String),
}

/// Rate-limit rejection carrying the host's exact `retry_after_secs` cooldown hint.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RateLimitedConnectError {
    pub retry_after_secs: u64,
    pub message: String,
}

/// Return the host's requested rate-limit wait duration if `err` was caused by IP rate limiting.
pub fn rate_limit_retry_after(err: &anyhow::Error) -> Option<Duration> {
    err.downcast_ref::<RateLimitedConnectError>()
        .map(|rl| Duration::from_secs(rl.retry_after_secs.max(1)))
}

/// Return true if `err` represents an auth rejection or TLS certificate/crypto failure that must never auto-retry.
pub fn is_fatal_connect_error(err: &anyhow::Error) -> bool {
    if err.downcast_ref::<FatalConnectError>().is_some() {
        return true;
    }
    if let Some(quinn::ConnectionError::TransportError(te)) =
        err.downcast_ref::<quinn::ConnectionError>()
    {
        // RFC 9000 section 20.1: 0x0100..=0x01ff is TLS CRYPTO_ERROR (cert/fingerprint/ALPN failure).
        if (u64::from(te.code) & 0xFF00) == 0x0100 {
            return true;
        }
    }
    false
}

/// Structured root cause classifying why a client session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisconnectReason {
    /// Local user clicked disconnect or closed the session viewport.
    LocalUserInitiated,
    /// Host sent an explicit `ControlMessage::Goodbye` or `APP_CLOSE_HOST_GOODBYE`.
    RemoteGoodbye,
    /// Unexpected QUIC idle timeout, reset, or control stream EOF caused by network drop.
    TransportLost,
}

impl DisconnectReason {
    /// Enforce security redline: never auto-reconnect after remote emergency exit or local close.
    pub fn allows_auto_reconnect(self, is_unattended_password: bool) -> bool {
        matches!(self, Self::TransportLost) && is_unattended_password
    }
}

/// Exponential backoff scheduler with bounded 30-second window and ±15% jitter.
#[derive(Debug, Clone)]
pub struct ReconnectTracker {
    started_at: Instant,
    window: Duration,
    attempt: u32,
}

impl Default for ReconnectTracker {
    fn default() -> Self {
        Self::new(DEFAULT_RECONNECT_WINDOW)
    }
}

impl ReconnectTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            started_at: Instant::now(),
            window,
            attempt: 0,
        }
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn remaining(&self) -> Duration {
        self.window.saturating_sub(self.started_at.elapsed())
    }

    pub fn remaining_secs(&self) -> u32 {
        self.remaining().as_secs_f32().ceil().max(0.0) as u32
    }

    pub fn is_expired(&self) -> bool {
        self.started_at.elapsed() >= self.window
    }

    /// Compute the next backoff delay (with ±15% jitter) or `None` once the 30s budget expires.
    pub fn next_delay(&mut self) -> Option<Duration> {
        let rem = self.remaining();
        if rem.is_zero() {
            return None;
        }
        let idx = (self.attempt as usize).min(BACKOFF_STEPS_MS.len() - 1);
        let base_ms = BACKOFF_STEPS_MS[idx];
        self.attempt = self.attempt.saturating_add(1);

        // Deterministic-safe ±15% jitter using OsRng byte so multiple drops don't synchronize.
        let rand_byte = rand::random::<u8>() as i64;
        let factor_permille = 850 + (rand_byte * 300) / 255;
        let jittered_ms = ((base_ms as i64 * factor_permille) / 1000).max(100) as u64;
        Some(Duration::from_millis(jittered_ms).min(rem))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transport_lost_with_unattended_password_allows_auto_reconnect() {
        assert!(DisconnectReason::TransportLost.allows_auto_reconnect(true));
        assert!(!DisconnectReason::TransportLost.allows_auto_reconnect(false));
        assert!(!DisconnectReason::RemoteGoodbye.allows_auto_reconnect(true));
        assert!(!DisconnectReason::LocalUserInitiated.allows_auto_reconnect(true));
    }

    #[test]
    fn backoff_progresses_with_jitter_and_stops_when_window_expires() {
        let mut tracker = ReconnectTracker::new(Duration::from_secs(30));
        let d1 = tracker.next_delay().unwrap();
        assert!(d1 >= Duration::from_millis(210) && d1 <= Duration::from_millis(290));
        let d2 = tracker.next_delay().unwrap();
        assert!(d2 >= Duration::from_millis(420) && d2 <= Duration::from_millis(580));
        let d3 = tracker.next_delay().unwrap();
        assert!(d3 >= Duration::from_millis(840) && d3 <= Duration::from_millis(1160));
        assert_eq!(tracker.attempt(), 3);

        let mut expired = ReconnectTracker::new(Duration::ZERO);
        assert!(expired.is_expired());
        assert_eq!(expired.next_delay(), None);
    }
}
