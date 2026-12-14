//! Minimal RIFF/WAVE writer: the one encode path with zero external
//! dependencies (used for screenshots of decoded audio, tone generation and
//! tests where spawning ffmpeg would be overkill).

use std::io::{self, Write};
use std::path::Path;

use crate::job::AudioCodec;

/// Write interleaved 16-bit PCM samples as a canonical 44-byte-header WAV.
pub fn write_wav(path: &Path, sample_rate: u32, channels: u16, samples: &[i16]) -> io::Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * channels as u32 * 2;
    let block_align = channels * 2;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);

    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVE")?;

    f.write_all(b"fmt ")?;
    f.write_all(&16u32.to_le_bytes())?; // PCM chunk size
    f.write_all(&1u16.to_le_bytes())?; // format = PCM
    f.write_all(&channels.to_le_bytes())?;
    f.write_all(&sample_rate.to_le_bytes())?;
    f.write_all(&byte_rate.to_le_bytes())?;
    f.write_all(&block_align.to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?; // bits per sample

    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for s in samples {
        f.write_all(&s.to_le_bytes())?;
    }
    f.flush()?;
    Ok(())
}

/// Convert interleaved f32 (-1.0..1.0) to i16 with saturation, ready for
/// [`write_wav`].
///
/// Scaled by 32768 (not 32767) so the range is symmetric: -1.0 maps to
/// `i16::MIN` exactly and +1.0 saturates at `i16::MAX` rather than wrapping
/// to -32768.
pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| {
            let v = (s * 32768.0).round();
            v.clamp(i16::MIN as f32, i16::MAX as f32) as i16
        })
        .collect()
}

/// `AudioCodec` -> WAV-related extension, used when auto-naming outputs.
pub fn extension_for(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Aac => "m4a",
        AudioCodec::Opus => "opus",
        AudioCodec::Mp3 => "mp3",
        AudioCodec::Flac => "flac",
        AudioCodec::PcmS16 | AudioCodec::Copy | AudioCodec::None => "wav",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_canonical_wav_header() {
        let path = std::env::temp_dir().join("pot-encode-wav-test.wav");
        let samples: Vec<i16> = (0..1000).map(|i| (i * 30 - 15000) as i16).collect();
        write_wav(&path, 44_100, 2, &samples).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        // PCM, 2 channels, 44100 Hz, 16-bit.
        assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 1);
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
        assert_eq!(
            u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
            44_100
        );
        assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 16);
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            (samples.len() * 2) as u32
        );
        // RIFF size field = file length - 8.
        let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        assert_eq!(riff_size as usize, bytes.len() - 8);
        // Sample payloads match.
        for (i, s) in samples.iter().enumerate().take(10) {
            let off = 44 + i * 2;
            assert_eq!(i16::from_le_bytes([bytes[off], bytes[off + 1]]), *s);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn f32_conversion_saturates_instead_of_wrapping() {
        let out = f32_to_i16(&[0.0, 1.0, -1.0, 2.0, -2.0, 0.5]);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], i16::MAX);
        assert_eq!(out[2], i16::MIN);
        assert_eq!(out[3], i16::MAX, "over-range clamps, never wraps");
        assert_eq!(out[4], i16::MIN);
        assert!((out[5] as f32 - (0.5 * 32767.0)).abs() < 2.0);
    }

    #[test]
    fn extensions_follow_codec() {
        assert_eq!(extension_for(AudioCodec::Aac), "m4a");
        assert_eq!(extension_for(AudioCodec::Opus), "opus");
        assert_eq!(extension_for(AudioCodec::PcmS16), "wav");
    }
}
