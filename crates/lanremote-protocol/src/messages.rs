use crate::auth::{AuthCapability, AuthCredentials, AuthFailureReason};
use crate::clipboard::ClipboardMessage;
use crate::framing::ProtocolError;
use crate::video::VideoCodec;
use serde::{Deserialize, Serialize};

/// Multiplexed QUIC stream discriminator sent as the first byte of every stream.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamKind {
    Control = 1,
    VideoGop = 2,
    FileTransfer = 3,
    Input = 4,
}

impl StreamKind {
    pub fn from_byte(b: u8) -> Result<Self, ProtocolError> {
        match b {
            1 => Ok(Self::Control),
            2 => Ok(Self::VideoGop),
            3 => Ok(Self::FileTransfer),
            4 => Ok(Self::Input),
            other => Err(ProtocolError::InvalidStreamKind(other)),
        }
    }
}

/// Metadata describing the host machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub device_id: String,
    pub device_name: String,
    pub os: String,
    pub protocol_version: u16,
    pub encoder_name: String,
}

/// Metadata describing a display attached to the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayDescriptor {
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
    pub refresh_hz: u32,
    pub is_primary: bool,
}

/// Resolution scaling mode requested by the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionMode {
    /// Legacy wire variant kept at index 0 for postcard discriminant compatibility.
    #[deprecated(note = "adaptive resolution was removed; use Native or Custom")]
    Adaptive {
        width: u32,
        height: u32,
        apply_host_mode: bool,
    },
    /// Stream at the host display's native resolution.
    Native,
    /// Stream at a user-specified custom resolution.
    Custom {
        width: u32,
        height: u32,
        apply_host_mode: bool,
    },
}

/// Wrapper for resolution update requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolutionRequest {
    pub mode: ResolutionMode,
}

/// Mouse button identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Modifier flags packed into a single byte for input events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// Keyboard press/release event with platform-friendly key identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    /// Logical key name (e.g., "A", "Enter", "ArrowLeft").
    pub logical_key: String,
    /// Platform virtual keycode when mapped by the client.
    pub vk_code: u16,
    pub pressed: bool,
    pub modifiers: Modifiers,
}

/// Unreliable QUIC datagram tag for latency probe ping (`[0x01][ts_us:u64 BE]`).
pub const DGRAM_TAG_PING: u8 = 0x01;
/// Unreliable QUIC datagram tag for latency probe pong (`[0x02][ts_us:u64 BE]`).
pub const DGRAM_TAG_PONG: u8 = 0x02;
/// Unreliable QUIC datagram tag for legacy absolute mouse move (`[0x03][norm_x:f32 BE][norm_y:f32 BE]`).
pub const DGRAM_TAG_MOUSE_MOVE: u8 = 0x03;
/// Unreliable QUIC datagram tag for relative FPS mouse deltas (`[0x05][dx:f32 BE][dy:f32 BE]`).
pub const MOUSE_REL_DGRAM_TAG: u8 = 0x05;
/// Unreliable QUIC datagram tag for sequenced absolute mouse moves (`[0x07][seq:u32 BE][norm_x:f32 BE][norm_y:f32 BE]`).
pub const MOUSE_MOVE_SEQ_DGRAM_TAG: u8 = 0x07;
/// Unreliable QUIC datagram tag for compact Xbox-360-style gamepad state.
pub const GAMEPAD_DGRAM_TAG: u8 = 0x06;
/// Fixed wire length of a gamepad state datagram in bytes.
pub const GAMEPAD_DGRAM_LEN: usize = 14;

/// Xbox-360-style gamepad button bitmask constants.
pub mod gamepad_buttons {
    pub const A: u16 = 1 << 0;
    pub const B: u16 = 1 << 1;
    pub const X: u16 = 1 << 2;
    pub const Y: u16 = 1 << 3;
    pub const LB: u16 = 1 << 4;
    pub const RB: u16 = 1 << 5;
    pub const BACK: u16 = 1 << 6;
    pub const START: u16 = 1 << 7;
    pub const GUIDE: u16 = 1 << 8;
    pub const L3: u16 = 1 << 9;
    pub const R3: u16 = 1 << 10;
    pub const DPAD_UP: u16 = 1 << 11;
    pub const DPAD_DOWN: u16 = 1 << 12;
    pub const DPAD_LEFT: u16 = 1 << 13;
    pub const DPAD_RIGHT: u16 = 1 << 14;
}

/// Compact controller snapshot sent from client to host over QUIC datagram `0x06`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadState {
    pub index: u8,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_stick_x: i16,
    pub left_stick_y: i16,
    pub right_stick_x: i16,
    pub right_stick_y: i16,
}

impl GamepadState {
    /// Encode into a fixed 14-byte unreliable datagram.
    pub fn to_datagram(&self) -> [u8; GAMEPAD_DGRAM_LEN] {
        let mut buf = [0u8; GAMEPAD_DGRAM_LEN];
        buf[0] = GAMEPAD_DGRAM_TAG;
        buf[1] = self.index;
        buf[2..4].copy_from_slice(&self.buttons.to_be_bytes());
        buf[4] = self.left_trigger;
        buf[5] = self.right_trigger;
        buf[6..8].copy_from_slice(&self.left_stick_x.to_be_bytes());
        buf[8..10].copy_from_slice(&self.left_stick_y.to_be_bytes());
        buf[10..12].copy_from_slice(&self.right_stick_x.to_be_bytes());
        buf[12..14].copy_from_slice(&self.right_stick_y.to_be_bytes());
        buf
    }

    /// Decode from a fixed 14-byte unreliable datagram.
    pub fn from_datagram(pkt: &[u8]) -> Option<Self> {
        if pkt.len() != GAMEPAD_DGRAM_LEN || pkt[0] != GAMEPAD_DGRAM_TAG {
            return None;
        }
        Some(Self {
            index: pkt[1],
            buttons: u16::from_be_bytes([pkt[2], pkt[3]]),
            left_trigger: pkt[4],
            right_trigger: pkt[5],
            left_stick_x: i16::from_be_bytes([pkt[6], pkt[7]]),
            left_stick_y: i16::from_be_bytes([pkt[8], pkt[9]]),
            right_stick_x: i16::from_be_bytes([pkt[10], pkt[11]]),
            right_stick_y: i16::from_be_bytes([pkt[12], pkt[13]]),
        })
    }
}

/// Remote input events sent from client to host over the Control stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    MouseMove {
        norm_x: f32,
        norm_y: f32,
    },
    MouseButton {
        norm_x: f32,
        norm_y: f32,
        button: MouseButton,
        pressed: bool,
    },
    MouseWheel {
        dx: f32,
        dy: f32,
    },
    Key(KeyEvent),
    MouseMoveRelative {
        dx: f32,
        dy: f32,
    },
    MouseButtonRelative {
        button: MouseButton,
        pressed: bool,
    },
}

/// All bidirectional control messages carried on `StreamKind::Control`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    AuthHello {
        protocol_version: u16,
        client_id: String,
        client_name: String,
    },
    AuthChallenge {
        nonce: [u8; 16],
        capabilities: Vec<AuthCapability>,
        host_name: String,
    },
    AuthSubmit {
        credentials: AuthCredentials,
    },
    AuthResult {
        ok: bool,
        reason: Option<AuthFailureReason>,
    },
    SessionReady {
        host_info: HostInfo,
        displays: Vec<DisplayDescriptor>,
        active_display_id: u32,
        privacy_active: bool,
        active_width: u32,
        active_height: u32,
    },
    Ping {
        ts_us: u64,
    },
    Pong {
        ts_us: u64,
    },
    SetResolution(ResolutionRequest),
    ResolutionApplied {
        width: u32,
        height: u32,
        host_mode_changed: bool,
    },
    SelectDisplay {
        display_id: u32,
    },
    RequestKeyFrame,
    SetBitrate {
        bitrate_kbps: u32,
    },
    SetFps {
        fps: u32,
    },
    SetPrivacyBlackout {
        enabled: bool,
        block_local_input: bool,
    },
    PrivacyStateChanged {
        enabled: bool,
        brightness_dimmed: bool,
        curtain_active: bool,
    },
    Input(InputEvent),
    Clipboard(ClipboardMessage),
    SetAudioEnabled {
        enabled: bool,
    },
    SetShowCursor {
        show: bool,
    },
    SetCodec {
        codec: VideoCodec,
    },
    GamepadStatus {
        supported: bool,
        active_controllers: u8,
        message: String,
    },
    Goodbye {
        reason: String,
    },
}
