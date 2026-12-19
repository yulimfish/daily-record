//! 2-bit block-adaptive ADPCM decoder for `0x5A32` (`Long 8kHz`) WAV segments.

use std::borrow::Cow;

pub const BLOCK_SAMPLES: usize = 256;
pub const BLOCK_BYTES: usize = 68;
pub const WAV_FORMAT_ADPCM2: u16 = 0x5A32;
pub const ADPCM2_RATE_HZ: u32 = 8_000;
pub const ADPCM2_BYTES_PER_SEC: u32 = 2_125;

pub const fn adpcm2_bytes_per_sec(rate_hz: u32) -> u32 {
    (rate_hz * BLOCK_BYTES as u32) / BLOCK_SAMPLES as u32
}

#[rustfmt::skip]
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
    50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230,
    253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
    1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327,
    3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487,
    12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const INDEX_TABLE_2BIT: [i32; 2] = [-1, 4];

pub fn decode_block(block: &[u8; BLOCK_BYTES], out: &mut [i16; BLOCK_SAMPLES]) {
    let mut predictor = i32::from(i16::from_le_bytes([block[0], block[1]]));
    let mut step_index = usize::from(block[2]).min(88);
    out[0] = predictor as i16;

    for (i, slot) in out.iter_mut().enumerate().skip(1) {
        let code = (block[4 + (i >> 2)] >> ((i & 3) * 2)) & 0x03;
        let step = STEP_TABLE[step_index];
        let mag = usize::from(code & 1);
        let mut delta = if mag == 0 { step >> 1 } else { (step * 7) >> 2 };
        if code & 2 != 0 {
            delta = -delta;
        }
        predictor = (predictor + delta).clamp(-32768, 32767);
        step_index = (step_index as i32 + INDEX_TABLE_2BIT[mag]).clamp(0, 88) as usize;
        *slot = predictor as i16;
    }
}

pub fn is_adpcm2_wav(wav: &[u8]) -> bool {
    wav.len() >= 44 + BLOCK_BYTES
        && u16::from_le_bytes([wav[20], wav[21]]) == WAV_FORMAT_ADPCM2
}

/// If `wav` is `0x5A32` 2-bit ADPCM (`8 kHz` or `16 kHz`), decodes it into a
/// standard 16-bit PCM WAV at the same sample rate. Otherwise returns unchanged.
pub fn decode_if_adpcm2(wav: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    if wav.len() < 44 {
        return Err("WAV too short".to_string());
    }
    let fmt_tag = u16::from_le_bytes([wav[20], wav[21]]);
    if fmt_tag != WAV_FORMAT_ADPCM2 {
        return Ok(Cow::Borrowed(wav));
    }
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    if !matches!(sample_rate, 8_000 | 16_000) {
        return Err("unsupported ADPCM2 sample rate".to_string());
    }
    let data = &wav[44..];
    if data.is_empty() || data.len() % BLOCK_BYTES != 0 {
        return Err("invalid ADPCM2 data length".to_string());
    }
    let blocks = data.len() / BLOCK_BYTES;
    let pcm_bytes = blocks * BLOCK_SAMPLES * 2;
    let mut out = Vec::with_capacity(44 + pcm_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + pcm_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm_bytes as u32).to_le_bytes());

    let mut samples = [0i16; BLOCK_SAMPLES];
    for chunk in data.chunks_exact(BLOCK_BYTES) {
        let block: &[u8; BLOCK_BYTES] = chunk.try_into().map_err(|_| "bad block")?;
        decode_block(block, &mut samples);
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
    }
    Ok(Cow::Owned(out))
}
