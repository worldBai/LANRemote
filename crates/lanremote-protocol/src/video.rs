use crate::framing::ProtocolError;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum single video packet payload (32 MiB).
pub const MAX_VIDEO_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

/// Supported wire video codecs.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoCodec {
    #[default]
    H264AnnexB = 1,
    RgbaLz4 = 2,
    H265AnnexB = 3,
}

impl VideoCodec {
    pub fn from_byte(b: u8) -> Result<Self, ProtocolError> {
        match b {
            1 => Ok(Self::H264AnnexB),
            2 => Ok(Self::RgbaLz4),
            3 => Ok(Self::H265AnnexB),
            other => Err(ProtocolError::InvalidVideoCodec(other)),
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::H264AnnexB => "HW H.264",
            Self::RgbaLz4 => "RGBA+LZ4",
            Self::H265AnnexB => "HW H.265",
        }
    }
}

/// Fixed-size binary header preceding every encoded frame inside a `VideoGop` stream.
/// Layout (26 bytes, big-endian):
/// seq (8) | pts_us (8) | width (2) | height (2) | codec (1) | flags (1) | payload_len (4)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub seq: u64,
    pub pts_us: u64,
    pub width: u16,
    pub height: u16,
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub payload_len: u32,
}

impl VideoFrameHeader {
    pub const WIRE_SIZE: usize = 26;

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..8].copy_from_slice(&self.seq.to_be_bytes());
        out[8..16].copy_from_slice(&self.pts_us.to_be_bytes());
        out[16..18].copy_from_slice(&self.width.to_be_bytes());
        out[18..20].copy_from_slice(&self.height.to_be_bytes());
        out[20] = self.codec as u8;
        out[21] = if self.is_keyframe { 1 } else { 0 };
        out[22..26].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    pub fn decode(buf: &[u8; Self::WIRE_SIZE]) -> Result<Self, ProtocolError> {
        let seq = u64::from_be_bytes(buf[0..8].try_into().unwrap());
        let pts_us = u64::from_be_bytes(buf[8..16].try_into().unwrap());
        let width = u16::from_be_bytes(buf[16..18].try_into().unwrap());
        let height = u16::from_be_bytes(buf[18..20].try_into().unwrap());
        let codec = VideoCodec::from_byte(buf[20])?;
        let is_keyframe = buf[21] & 1 != 0;
        let payload_len = u32::from_be_bytes(buf[22..26].try_into().unwrap());
        if payload_len as usize > MAX_VIDEO_PAYLOAD_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                len: payload_len as usize,
                max: MAX_VIDEO_PAYLOAD_BYTES,
            });
        }
        Ok(Self {
            seq,
            pts_us,
            width,
            height,
            codec,
            is_keyframe,
            payload_len,
        })
    }
}

/// Write a video frame header and encoded payload bytes to a QUIC uni stream.
pub async fn write_video_frame<W>(
    writer: &mut W,
    header: &VideoFrameHeader,
    payload: &[u8],
) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
{
    if payload.len() > MAX_VIDEO_PAYLOAD_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max: MAX_VIDEO_PAYLOAD_BYTES,
        });
    }
    let mut hdr = *header;
    hdr.payload_len = payload.len() as u32;
    let raw_hdr = hdr.encode();
    writer.write_all(&raw_hdr).await?;
    writer.write_all(payload).await?;
    Ok(())
}

/// Read a single video frame header and its payload bytes from a QUIC uni stream.
pub async fn read_video_frame<R>(
    reader: &mut R,
) -> Result<(VideoFrameHeader, Vec<u8>), ProtocolError>
where
    R: AsyncRead + Unpin,
{
    let mut raw = [0u8; VideoFrameHeader::WIRE_SIZE];
    match reader.read_exact(&mut raw).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::UnexpectedEof);
        }
        Err(e) => return Err(ProtocolError::Io(e)),
    }
    let header = VideoFrameHeader::decode(&raw)?;
    let len = header.payload_len as usize;
    let mut payload = Vec::with_capacity(len.min(2 * 1024 * 1024));
    match reader.take(len as u64).read_to_end(&mut payload).await {
        Ok(n) if n == len => {}
        Ok(_) => return Err(ProtocolError::UnexpectedEof),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::UnexpectedEof);
        }
        Err(e) => return Err(ProtocolError::Io(e)),
    }
    Ok((header, payload))
}
