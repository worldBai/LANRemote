/// Sample rate for low-latency stereo audio streaming (Hz).
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Stereo channel count.
pub const AUDIO_CHANNELS: usize = 2;
/// Samples per channel per 5 ms packet (48000 / 200 = 240).
pub const AUDIO_FRAME_SAMPLES: usize = 240;
/// Unreliable QUIC datagram tag for audio packets.
pub const AUDIO_DGRAM_TAG: u8 = 0x04;
/// Wire header bytes: `[tag:1][codec:1][seq:4 BE][frames:2 BE]`.
pub const AUDIO_DGRAM_HEADER_LEN: usize = 8;

/// Audio wire codec carried inside `AUDIO_DGRAM_TAG` datagrams.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Pcm16 = 0,
    ImaAdpcm = 1,
}

impl AudioCodec {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Pcm16),
            1 => Some(Self::ImaAdpcm),
            _ => None,
        }
    }
}

const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

fn ima_encode_sample(sample: i16, predictor: &mut i32, step_index: &mut i32) -> u8 {
    let step = IMA_STEP_TABLE[*step_index as usize];
    let mut diff = sample as i32 - *predictor;
    let mut code: u8 = 0;
    if diff < 0 {
        code = 8;
        diff = -diff;
    }
    let mut delta = step >> 3;
    if diff >= step {
        code |= 4;
        diff -= step;
        delta += step;
    }
    if diff >= (step >> 1) {
        code |= 2;
        diff -= step >> 1;
        delta += step >> 1;
    }
    if diff >= (step >> 2) {
        code |= 1;
        delta += step >> 2;
    }
    if (code & 8) != 0 {
        *predictor -= delta;
    } else {
        *predictor += delta;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *step_index = (*step_index + IMA_INDEX_TABLE[code as usize] as i32).clamp(0, 88);
    code
}

fn ima_decode_sample(code: u8, predictor: &mut i32, step_index: &mut i32) -> i16 {
    let step = IMA_STEP_TABLE[*step_index as usize];
    let mut delta = step >> 3;
    if (code & 4) != 0 {
        delta += step;
    }
    if (code & 2) != 0 {
        delta += step >> 1;
    }
    if (code & 1) != 0 {
        delta += step >> 2;
    }
    if (code & 8) != 0 {
        *predictor -= delta;
    } else {
        *predictor += delta;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *step_index = (*step_index + IMA_INDEX_TABLE[(code & 0x0F) as usize] as i32).clamp(0, 88);
    *predictor as i16
}

/// Encode a stateless stereo IMA-ADPCM payload directly into `out`.
fn encode_ima_adpcm_stereo_into(pcm_i16: &[i16], frames: usize, out: &mut Vec<u8>) {
    if frames == 0 {
        return;
    }
    let mut pred_l = pcm_i16[0] as i32;
    let mut idx_l: i32 = 0;
    let mut pred_r = pcm_i16[1] as i32;
    let mut idx_r: i32 = 0;

    out.reserve(8 + frames.saturating_sub(1));
    out.extend_from_slice(&(pred_l as i16).to_le_bytes());
    out.push(idx_l as u8);
    out.push(0);
    out.extend_from_slice(&(pred_r as i16).to_le_bytes());
    out.push(idx_r as u8);
    out.push(0);

    for i in 1..frames {
        let nl = ima_encode_sample(pcm_i16[i * 2], &mut pred_l, &mut idx_l);
        let nr = ima_encode_sample(pcm_i16[i * 2 + 1], &mut pred_r, &mut idx_r);
        out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
    }
}

/// Stateless per-packet stereo IMA-ADPCM encoder so dropped UDP packets never desync state.
///
/// Format: 8-byte header (`L pred:i16, L idx:u8, pad:u8, R pred:i16, R idx:u8, pad:u8`)
/// followed by 1 byte per stereo frame (`low nibble = L, high nibble = R`) for frames `1..N`.
pub fn encode_ima_adpcm_stereo(pcm_i16: &[i16]) -> Vec<u8> {
    let frames = pcm_i16.len() / AUDIO_CHANNELS;
    if frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(8 + frames.saturating_sub(1));
    encode_ima_adpcm_stereo_into(pcm_i16, frames, &mut out);
    out
}

/// Decode a stateless stereo IMA-ADPCM payload produced by `encode_ima_adpcm_stereo`.
pub fn decode_ima_adpcm_stereo(data: &[u8], frames: usize) -> Option<Vec<i16>> {
    if frames == 0 {
        return Some(Vec::new());
    }
    let expected = 8 + frames.saturating_sub(1);
    if data.len() < expected {
        return None;
    }
    let mut pred_l = i16::from_le_bytes([data[0], data[1]]) as i32;
    let mut idx_l = (data[2] as i32).clamp(0, 88);
    let mut pred_r = i16::from_le_bytes([data[4], data[5]]) as i32;
    let mut idx_r = (data[6] as i32).clamp(0, 88);

    let mut out = Vec::with_capacity(frames * AUDIO_CHANNELS);
    out.push(pred_l as i16);
    out.push(pred_r as i16);

    for i in 1..frames {
        let b = data[8 + i - 1];
        let sl = ima_decode_sample(b & 0x0F, &mut pred_l, &mut idx_l);
        let sr = ima_decode_sample((b >> 4) & 0x0F, &mut pred_r, &mut idx_r);
        out.push(sl);
        out.push(sr);
    }
    Some(out)
}

/// Pack stereo i16 PCM into a QUIC audio datagram.
/// Prefers lossless `Pcm16` when it fits `max_datagram_bytes`, otherwise uses `ImaAdpcm`,
/// clamping frame count so the returned packet never exceeds `max_datagram_bytes`.
pub fn pack_audio_datagram(seq: u32, pcm_i16: &[i16], max_datagram_bytes: usize) -> Vec<u8> {
    let frames = (pcm_i16.len() / AUDIO_CHANNELS).min(u16::MAX as usize);
    if frames == 0 {
        return Vec::new();
    }
    let pcm_bytes = frames * AUDIO_CHANNELS * 2;
    if AUDIO_DGRAM_HEADER_LEN + pcm_bytes <= max_datagram_bytes {
        let mut out = Vec::with_capacity(AUDIO_DGRAM_HEADER_LEN + pcm_bytes);
        out.push(AUDIO_DGRAM_TAG);
        out.push(AudioCodec::Pcm16 as u8);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&(frames as u16).to_be_bytes());
        for &s in &pcm_i16[..frames * AUDIO_CHANNELS] {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    } else {
        // Need 8-byte header + 8-byte ADPCM state + (fit_frames - 1) nibble bytes.
        let Some(body_budget) = max_datagram_bytes.checked_sub(AUDIO_DGRAM_HEADER_LEN + 8) else {
            return Vec::new();
        };
        let fit_frames = frames.min(1 + body_budget);
        let mut out = Vec::with_capacity(AUDIO_DGRAM_HEADER_LEN + 8 + fit_frames.saturating_sub(1));
        out.push(AUDIO_DGRAM_TAG);
        out.push(AudioCodec::ImaAdpcm as u8);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&(fit_frames as u16).to_be_bytes());
        encode_ima_adpcm_stereo_into(&pcm_i16[..fit_frames * AUDIO_CHANNELS], fit_frames, &mut out);
        out
    }
}

/// Unpack a QUIC audio datagram into `(seq, codec, interleaved_stereo_pcm_i16)`.
pub fn unpack_audio_datagram(pkt: &[u8]) -> Option<(u32, AudioCodec, Vec<i16>)> {
    if pkt.len() < AUDIO_DGRAM_HEADER_LEN || pkt[0] != AUDIO_DGRAM_TAG {
        return None;
    }
    let codec = AudioCodec::from_byte(pkt[1])?;
    let seq = u32::from_be_bytes([pkt[2], pkt[3], pkt[4], pkt[5]]);
    let frames = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let body = &pkt[AUDIO_DGRAM_HEADER_LEN..];

    match codec {
        AudioCodec::Pcm16 => {
            let need = frames * AUDIO_CHANNELS * 2;
            if body.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(frames * AUDIO_CHANNELS);
            for chunk in body[..need].as_chunks::<2>().0 {
                out.push(i16::from_le_bytes(*chunk));
            }
            Some((seq, codec, out))
        }
        AudioCodec::ImaAdpcm => {
            let pcm = decode_ima_adpcm_stereo(body, frames)?;
            Some((seq, codec, pcm))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_sine_stereo(frames: usize) -> Vec<i16> {
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 16000.0) as i16;
            let r = ((t * 880.0 * std::f32::consts::TAU).sin() * 12000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }
        pcm
    }

    #[test]
    fn pcm16_audio_datagram_lossless_roundtrip() {
        let src = test_sine_stereo(AUDIO_FRAME_SAMPLES);
        let pkt = pack_audio_datagram(42, &src, 1200);
        assert_eq!(pkt.len(), AUDIO_DGRAM_HEADER_LEN + src.len() * 2);
        let (seq, codec, dst) = unpack_audio_datagram(&pkt).unwrap();
        assert_eq!(seq, 42);
        assert_eq!(codec, AudioCodec::Pcm16);
        assert_eq!(dst, src);
    }

    #[test]
    fn ima_adpcm_audio_datagram_compact_and_accurate() {
        let src = test_sine_stereo(AUDIO_FRAME_SAMPLES);
        // Force IMA-ADPCM by passing a tight MTU below 968 bytes.
        let pkt = pack_audio_datagram(7, &src, 512);
        assert!(pkt.len() <= 260, "expected compact ADPCM packet, got {}", pkt.len());
        let (seq, codec, dst) = unpack_audio_datagram(&pkt).unwrap();
        assert_eq!(seq, 7);
        assert_eq!(codec, AudioCodec::ImaAdpcm);
        assert_eq!(dst.len(), src.len());

        let mut sig_sq = 0.0f64;
        let mut err_sq = 0.0f64;
        for (&a, &b) in src.iter().zip(dst.iter()) {
            let d = (a as f64) - (b as f64);
            sig_sq += (a as f64) * (a as f64);
            err_sq += d * d;
        }
        let snr_db = 10.0 * (sig_sq / err_sq.max(1e-9)).log10();
        assert!(snr_db > 20.0, "expected ADPCM SNR > 20 dB, got {snr_db:.2} dB");
    }

    #[test]
    fn malformed_audio_datagram_rejected() {
        assert!(unpack_audio_datagram(&[]).is_none());
        assert!(unpack_audio_datagram(&[0x03, 0, 0, 0, 0, 0, 0, 1]).is_none());
        assert!(unpack_audio_datagram(&[AUDIO_DGRAM_TAG, 99, 0, 0, 0, 0, 0, 1]).is_none());
        assert!(unpack_audio_datagram(&[AUDIO_DGRAM_TAG, 0, 0, 0, 0, 1, 0, 10]).is_none());
        assert!(unpack_audio_datagram(&[AUDIO_DGRAM_TAG, 1, 0, 0, 0, 1, 0, 10]).is_none());
    }
}
