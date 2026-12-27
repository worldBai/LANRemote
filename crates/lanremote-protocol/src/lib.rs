pub mod audio;
pub mod auth;
pub mod clipboard;
pub mod framing;
pub mod messages;
pub mod video;

pub use audio::{
    decode_ima_adpcm_stereo, encode_ima_adpcm_stereo, pack_audio_datagram, unpack_audio_datagram,
    AudioCodec, AUDIO_CHANNELS, AUDIO_DGRAM_HEADER_LEN, AUDIO_DGRAM_TAG, AUDIO_FRAME_SAMPLES,
    AUDIO_SAMPLE_RATE,
};
pub use auth::{AuthCapability, AuthCredentials, AuthFailureReason};
pub use clipboard::{
    ClipboardMessage, FileEntryMeta, FileStreamAck, FileStreamFooter, FileStreamHeader,
};
pub use framing::{
    read_frame, read_frame_with_limit, write_frame, ProtocolError, MAX_CONTROL_FRAME_BYTES,
};
pub use messages::{
    gamepad_buttons, ControlMessage, DisplayDescriptor, GamepadState, HostInfo, InputEvent,
    KeyEvent, Modifiers, MouseButton, ResolutionMode, ResolutionRequest, StreamKind,
    DGRAM_TAG_MOUSE_MOVE, DGRAM_TAG_PING, DGRAM_TAG_PONG, GAMEPAD_DGRAM_LEN, GAMEPAD_DGRAM_TAG,
    MOUSE_MOVE_SEQ_DGRAM_TAG, MOUSE_REL_DGRAM_TAG,
};
pub use video::{
    read_video_frame, write_video_frame, VideoCodec, VideoFrameHeader, MAX_VIDEO_PAYLOAD_BYTES,
};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u16 = 1;

/// Default UDP port for QUIC listener and mDNS advertisement.
pub const DEFAULT_PORT: u16 = 29480;

/// mDNS service type for LAN auto-discovery.
pub const MDNS_SERVICE_TYPE: &str = "_lanremote._udp.local.";

/// Round dimension down to an even number and clamp to H.264-safe bounds.
pub fn sanitize_dimension(val: u32, min_val: u32, max_val: u32) -> u32 {
    let clamped = val.clamp(min_val, max_val);
    let even = clamped & !1;
    even.max(min_val & !1)
}

/// Sanitize a requested (width, height) pair for hardware H.264 encoding.
pub fn sanitize_resolution(width: u32, height: u32) -> (u32, u32) {
    if height > width {
        (
            sanitize_dimension(width, 240, 2160),
            sanitize_dimension(height, 320, 3840),
        )
    } else {
        (
            sanitize_dimension(width, 320, 3840),
            sanitize_dimension(height, 240, 2160),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_resolution_clamps_and_evens() {
        assert_eq!(sanitize_resolution(100, 100), (320, 240));
        assert_eq!(sanitize_resolution(1921, 1081), (1920, 1080));
        assert_eq!(sanitize_resolution(5000, 3000), (3840, 2160));
        assert_eq!(sanitize_resolution(1280, 720), (1280, 720));
        assert_eq!(sanitize_resolution(1080, 2400), (1080, 2400));
        assert_eq!(sanitize_resolution(3000, 5000), (2160, 3840));
    }

    #[tokio::test]
    async fn control_message_framing_roundtrip() {
        let msgs = vec![
            ControlMessage::Ping { ts_us: 123_456 },
            ControlMessage::SetResolution(ResolutionRequest {
                mode: ResolutionMode::Custom {
                    width: 1280,
                    height: 720,
                    apply_host_mode: true,
                },
            }),
            ControlMessage::SetPrivacyBlackout {
                enabled: true,
                block_local_input: true,
            },
            ControlMessage::Input(InputEvent::MouseMove {
                norm_x: 0.42,
                norm_y: 0.84,
            }),
            ControlMessage::Clipboard(ClipboardMessage::Text {
                origin_id: "node-a".into(),
                text: "hello 局域网".into(),
            }),
            ControlMessage::SetAudioEnabled { enabled: true },
            ControlMessage::SetShowCursor { show: true },
            ControlMessage::SetCodec {
                codec: VideoCodec::H265AnnexB,
            },
            ControlMessage::GamepadStatus {
                supported: false,
                active_controllers: 0,
                message: "uinput permission denied".into(),
            },
            ControlMessage::Input(InputEvent::MouseMoveRelative { dx: 12.5, dy: -4.25 }),
            ControlMessage::Input(InputEvent::MouseButtonRelative {
                button: MouseButton::Left,
                pressed: true,
            }),
        ];

        let (mut writer, mut reader) = tokio::io::duplex(64 * 1024);
        for msg in &msgs {
            write_frame(&mut writer, msg).await.unwrap();
        }
        for expected in &msgs {
            let decoded: ControlMessage = read_frame(&mut reader).await.unwrap();
            assert_eq!(
                postcard::to_stdvec(&decoded).unwrap(),
                postcard::to_stdvec(expected).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn video_frame_roundtrip() {
        let header = VideoFrameHeader {
            seq: 9,
            pts_us: 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::H264AnnexB,
            is_keyframe: true,
            payload_len: 5,
        };
        let payload = vec![0x00, 0x00, 0x00, 0x01, 0x67];
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        write_video_frame(&mut writer, &header, &payload)
            .await
            .unwrap();
        let (got_hdr, got_payload) = read_video_frame(&mut reader).await.unwrap();
        assert_eq!(got_hdr, header);
        assert_eq!(got_payload, payload);
    }

    #[tokio::test]
    async fn video_frame_h265_roundtrip() {
        let header = VideoFrameHeader {
            seq: 42,
            pts_us: 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::H265AnnexB,
            is_keyframe: true,
            payload_len: 5,
        };
        assert_eq!(header.encode()[20], 3);
        let payload = vec![0x00, 0x00, 0x00, 0x01, 0x40];
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        write_video_frame(&mut writer, &header, &payload)
            .await
            .unwrap();
        let (got_hdr, got_payload) = read_video_frame(&mut reader).await.unwrap();
        assert_eq!(got_hdr, header);
        assert_eq!(got_payload, payload);
    }

    #[test]
    fn gamepad_datagram_roundtrip() {
        let st = GamepadState {
            index: 1,
            buttons: gamepad_buttons::A | gamepad_buttons::RB | gamepad_buttons::DPAD_UP,
            left_trigger: 128,
            right_trigger: 255,
            left_stick_x: -12345,
            left_stick_y: 23456,
            right_stick_x: 32767,
            right_stick_y: -32768,
        };
        let dgram = st.to_datagram();
        assert_eq!(dgram.len(), GAMEPAD_DGRAM_LEN);
        assert_eq!(GamepadState::from_datagram(&dgram), Some(st));
        assert_eq!(GamepadState::from_datagram(&dgram[..5]), None);
    }

    #[test]
    fn stream_kind_input_roundtrip() {
        assert_eq!(StreamKind::Input as u8, 4);
        assert_eq!(StreamKind::from_byte(4).unwrap(), StreamKind::Input);
    }

    #[tokio::test]
    async fn oversize_frame_rejected() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        tokio::io::AsyncWriteExt::write_u32(&mut writer, (MAX_CONTROL_FRAME_BYTES + 1) as u32)
            .await
            .unwrap();
        let err = read_frame::<_, ControlMessage>(&mut reader)
            .await
            .unwrap_err();
        assert!(matches!(err, ProtocolError::FrameTooLarge { .. }));
    }
}
