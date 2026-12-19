//! 2-bit block-adaptive ADPCM codec (`17 kbps` / `2,125 B/s` at 8 kHz).
//!
//! Each block encodes [`BLOCK_SAMPLES`] (256) mono 16-bit PCM samples into
//! [`BLOCK_BYTES`] (68) bytes (~8.2 hours per 60 MiB):
//! - `[0..2]`: initial `predictor: i16` (little-endian, equals `samples[0]`)
//! - `[2]`   : initial `step_index: u8` (`0..=88`)
//! - `[3]`   : reserved (`0`)
//! - `[4..68]`: 256 packed 2-bit codes (4 samples per byte, LSB-first, 64 bytes)

pub const BLOCK_SAMPLES: usize = 256;
pub const BLOCK_BYTES: usize = 68;
pub const WAV_FORMAT_ADPCM2: u16 = 0x5A32;
pub const ADPCM2_RATE_HZ: u32 = 8_000;
pub const ADPCM2_BYTES_PER_SEC: u32 = 2_125;
pub const ADPCM2_16K_RATE_HZ: u32 = 16_000;
pub const ADPCM2_16K_BYTES_PER_SEC: u32 = 4_250;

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

/// Jayant 2-bit step index adaptation: shrink on inner level (0), grow on outer level (1).
const INDEX_TABLE_2BIT: [i32; 2] = [-1, 4];

/// Stateful 2-bit ADPCM encoder (tracks `step_index` smoothly across blocks).
#[derive(Clone, Copy, Debug)]
pub struct Adpcm2Encoder {
    step_index: usize,
}

impl Adpcm2Encoder {
    pub const fn new() -> Self {
        Self { step_index: 0 }
    }

    pub fn reset(&mut self) {
        self.step_index = 0;
    }

    /// Encodes `BLOCK_SAMPLES` (256) PCM16 samples into `BLOCK_BYTES` (68) bytes.
    pub fn encode_block(&mut self, samples: &[i16; BLOCK_SAMPLES], out: &mut [u8; BLOCK_BYTES]) {
        let mut predictor = i32::from(samples[0]);
        let mut step_index = self.step_index.min(88);

        out[0..2].copy_from_slice(&samples[0].to_le_bytes());
        out[2] = step_index as u8;
        out[3] = 0;
        out[4..].fill(0);

        // Slot 0 is padding (predictor already holds samples[0]); slots 1..256 encode samples[1..256].
        for (i, &raw) in samples.iter().enumerate() {
            let code: u8 = if i == 0 {
                0
            } else {
                let sample = i32::from(raw);
                let step = STEP_TABLE[step_index];
                let mut diff = sample - predictor;
                let sign = if diff < 0 {
                    diff = -diff;
                    2u8
                } else {
                    0u8
                };
                // 1 magnitude bit: threshold at 1.0 * step -> inner (0.5*step) or outer (1.75*step)
                let mag = u8::from(diff >= step);
                let mut delta = if mag == 0 {
                    step >> 1
                } else {
                    (step * 7) >> 2
                };
                if sign != 0 {
                    delta = -delta;
                }
                predictor = (predictor + delta).clamp(-32768, 32767);
                step_index =
                    (step_index as i32 + INDEX_TABLE_2BIT[mag as usize]).clamp(0, 88) as usize;
                sign | mag
            };
            let byte_idx = 4 + (i >> 2);
            let shift = (i & 3) * 2;
            out[byte_idx] |= code << shift;
        }
        self.step_index = step_index;
    }
}

/// Decodes one `BLOCK_BYTES` (68) block into `BLOCK_SAMPLES` (256) PCM16 samples.
#[allow(dead_code)]
pub fn decode_block(block: &[u8; BLOCK_BYTES], out: &mut [i16; BLOCK_SAMPLES]) {
    let mut predictor = i32::from(i16::from_le_bytes([block[0], block[1]]));
    let mut step_index = usize::from(block[2]).min(88);
    out[0] = predictor as i16;

    for (i, slot) in out.iter_mut().enumerate().skip(1) {
        let code = (block[4 + (i >> 2)] >> ((i & 3) * 2)) & 0x03;
        let step = STEP_TABLE[step_index];
        let mag = usize::from(code & 1);
        let mut delta = if mag == 0 {
            step >> 1
        } else {
            (step * 7) >> 2
        };
        if code & 2 != 0 {
            delta = -delta;
        }
        predictor = (predictor + delta).clamp(-32768, 32767);
        step_index = (step_index as i32 + INDEX_TABLE_2BIT[mag]).clamp(0, 88) as usize;
        *slot = predictor as i16;
    }
}

/// Builds a 44-byte WAV header for 8 kHz mono 2-bit ADPCM (`0x5A32`).
pub fn adpcm2_wav_header(data_bytes: u32) -> [u8; 44] {
    adpcm2_wav_header_with_rate(ADPCM2_RATE_HZ, data_bytes)
}

/// Builds a 44-byte WAV header for `rate_hz` (`8_000` or `16_000`) mono 2-bit ADPCM (`0x5A32`).
pub fn adpcm2_wav_header_with_rate(rate_hz: u32, data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let riff_size = data_bytes.saturating_add(36);
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&WAV_FORMAT_ADPCM2.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate_hz.to_le_bytes());
    h[28..32].copy_from_slice(&adpcm2_bytes_per_sec(rate_hz).to_le_bytes());
    h[32..34].copy_from_slice(&(BLOCK_BYTES as u16).to_le_bytes());
    h[34..36].copy_from_slice(&2u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_sine_wave_preserves_shape_and_size() {
        let mut enc = Adpcm2Encoder::new();
        let mut pcm_in = [0i16; BLOCK_SAMPLES];
        for (i, s) in pcm_in.iter_mut().enumerate() {
            let phase = (i * 440) % 8000;
            let val = if phase < 4000 {
                -10000 + (phase as i32 * 20000) / 4000
            } else {
                10000 - ((phase - 4000) as i32 * 20000) / 4000
            };
            *s = val as i16;
        }
        let mut block = [0u8; BLOCK_BYTES];
        enc.encode_block(&pcm_in, &mut block);
        // Second block tests steady-state tracking after initial step adaptation.
        enc.encode_block(&pcm_in, &mut block);
        let mut pcm_out = [0i16; BLOCK_SAMPLES];
        decode_block(&block, &mut pcm_out);

        assert_eq!(pcm_out[0], pcm_in[0]);
        let mut err_sq: f64 = 0.0;
        let mut sig_sq: f64 = 0.0;
        for i in 0..BLOCK_SAMPLES {
            let e = f64::from(pcm_in[i]) - f64::from(pcm_out[i]);
            let s = f64::from(pcm_in[i]);
            err_sq += e * e;
            sig_sq += s * s;
        }
        let snr_db = 10.0 * (sig_sq / err_sq.max(1.0)).log10();
        assert!(snr_db > 10.0, "expected >10 dB SNR, got {snr_db:.2} dB");
    }
}
