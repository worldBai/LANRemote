use crate::traits::{DecodedFrame, EncodedPacket, FramePixelData, PlatformError, VideoDecoder};
use lanremote_protocol::VideoCodec;

/// Pure-Rust low-CPU fallback encoder using LZ4 compression over RGBA buffers.
#[derive(Debug, Default)]
pub struct RgbaLz4Encoder;

impl RgbaLz4Encoder {
    pub fn new() -> Self {
        Self
    }

    pub fn encode_rgba(
        &mut self,
        width: u32,
        height: u32,
        pts_us: u64,
        rgba: &[u8],
    ) -> Result<EncodedPacket, PlatformError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| PlatformError::Codec("frame dimensions overflow".into()))?;
        if rgba.len() != expected {
            return Err(PlatformError::Codec(format!(
                "rgba length mismatch: got {}, expected {}",
                rgba.len(),
                expected
            )));
        }
        let compressed = lz4_flex::compress_prepend_size(rgba);
        Ok(EncodedPacket {
            width,
            height,
            pts_us,
            codec: VideoCodec::RgbaLz4,
            is_keyframe: true,
            data: compressed,
        })
    }
}

/// Pure-Rust LZ4 decoder matching `RgbaLz4Encoder`.
#[derive(Debug, Default)]
pub struct RgbaLz4Decoder;

impl RgbaLz4Decoder {
    pub fn new() -> Self {
        Self
    }
}

impl VideoDecoder for RgbaLz4Decoder {
    fn decode(
        &mut self,
        codec: VideoCodec,
        width: u32,
        height: u32,
        pts_us: u64,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, PlatformError> {
        if codec != VideoCodec::RgbaLz4 {
            return Err(PlatformError::Codec(format!(
                "RgbaLz4Decoder received unsupported codec {:?}",
                codec
            )));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| PlatformError::Codec("frame dimensions overflow".into()))?;
        const MAX_RGBA_BYTES: usize = 256 * 1024 * 1024;
        if expected == 0 || expected > MAX_RGBA_BYTES {
            return Err(PlatformError::Codec(format!(
                "invalid decoded RGBA size: {expected}"
            )));
        }
        if data.len() < 4 {
            return Err(PlatformError::Codec("lz4 payload truncated".into()));
        }
        let declared = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        if declared != expected {
            return Err(PlatformError::Codec(format!(
                "decompressed size mismatch: declared {declared}, expected {expected}"
            )));
        }
        let rgba = lz4_flex::decompress(&data[4..], expected)
            .map_err(|e| PlatformError::Codec(format!("lz4 decompress failed: {e}")))?;
        if rgba.len() != expected {
            return Err(PlatformError::Codec(format!(
                "decompressed size mismatch: got {}, expected {}",
                rgba.len(),
                expected
            )));
        }
        Ok(Some(DecodedFrame {
            width,
            height,
            pts_us,
            codec,
            data: FramePixelData::CpuRgba(rgba),
        }))
    }

    fn decoder_name(&self) -> &'static str {
        "RGBA+LZ4"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_lz4_roundtrip() {
        let mut enc = RgbaLz4Encoder::new();
        let mut dec = RgbaLz4Decoder::new();
        let width = 64u32;
        let height = 36u32;
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i % 256) as u8;
            px[1] = ((i * 3) % 256) as u8;
            px[2] = 180;
            px[3] = 255;
        }
        let pkt = enc.encode_rgba(width, height, 42, &rgba).unwrap();
        let decoded = dec
            .decode(pkt.codec, pkt.width, pkt.height, pkt.pts_us, &pkt.data)
            .unwrap()
            .unwrap();
        assert_eq!(decoded.width, width);
        assert_eq!(decoded.height, height);
        assert_eq!(decoded.pts_us, 42);
        assert_eq!(decoded.to_rgba().unwrap(), rgba);
    }
}
