use serde::{Deserialize, Serialize};

/// Authentication modes supported by a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthCapability {
    PinApproval,
    UnattendedPassword,
}

/// Client-supplied credentials during the auth handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthCredentials {
    Pin {
        code: String,
        client_name: String,
    },
    Password {
        password: String,
        client_name: String,
    },
}

/// Machine-readable reason for auth rejection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthFailureReason {
    InvalidPin,
    InvalidPassword,
    UserRejected,
    RateLimited { retry_after_secs: u64 },
    MethodDisabled,
    ProtocolMismatch,
    InternalError(String),
}
