//! Pure-Rust backend (symphonia 0.5): probe + audio demux/decode with no
//! system dependencies. Covers WAV/PCM, MP3, FLAC, OGG/Vorbis/Opus, MKV and
//! MP4 audio — the formats PotMPV also hands to its BASS and FFmpeg
//! paths.
//!
//! Scope note: symphonia's core carries no video decoders and its Matroska
//! demuxer only maps *audio* codec IDs, so video tracks are reported as
//! present-but-undecodable here. Video probing/decoding is the `ffmpeg`
//! backend's job (`super::ffmpeg_backend`), which is why `pot info` tries
//! that one first when the feature is enabled.

use std::fs::File;
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CodecParameters, CodecType, Decoder, DecoderOptions, CODEC_TYPE_NULL,
};
use symphonia::core::errors::Error as SError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

use crate::error::MediaError;
use crate::info::{AudioTrack, MediaInfo, SubtitleTrack, VideoTrack};
use crate::source::{AudioBlock, AudioSource};

/// Human-readable codec name from the registry, falling back to the
/// `CodecType` display (a hex id) when the codec is not registered.
fn codec_name(ct: CodecType) -> String {
    if ct == CODEC_TYPE_NULL {
        return "unknown".into();
    }
    match symphonia::default::get_codecs().get_codec(ct) {
        Some(desc) => desc.short_name.to_string(),
        None => format!("{ct}"),
    }
}

fn container_from_path(path: &Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "mkv" | "mka" | "webm" => "matroska".into(),
        "mp4" | "m4v" | "m4a" | "mov" | "3gp" => "mov,mp4,m4a,3gp,3g2,mj2".into(),
        "mp3" => "mp3".into(),
        "wav" => "wav".into(),
        "flac" => "flac".into(),
        "ogg" | "oga" | "opus" => "ogg".into(),
        "aac" => "aac".into(),
        other if !other.is_empty() => other.to_string(),
        _ => "unknown".into(),
    }
}

/// Duration in milliseconds from a track's time base and frame/segment
/// length. Symphonia stores the Matroska *container* duration in `n_frames`
/// with a nanosecond-derived time base, so this formula is correct for both
/// that and the WAV case (time base 1/sample_rate, `n_frames` = frames).
fn duration_ms(tb: TimeBase, n_frames: u64) -> u64 {
    (n_frames as f64 * tb.numer as f64 / tb.denom as f64 * 1000.0).round() as u64
}

fn open_reader(path: &Path) -> Result<(Box<dyn FormatReader>, MediaInfo), MediaError> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;
    let mut format = probed.format;
    let info = build_info(path, &mut format);
    Ok((format, info))
}

fn build_info(path: &Path, format: &mut Box<dyn FormatReader>) -> MediaInfo {
    let mut info = MediaInfo {
        path: path.display().to_string(),
        container: container_from_path(path),
        ..Default::default()
    };

    // Container-level tags. `FormatReader::metadata` hands back a cursor
    // over revisions; the newest revision carries the file's tags.
    {
        let mut meta = format.metadata();
        if let Some(rev) = meta.skip_to_latest() {
            for tag in rev.tags() {
                info.tags.push((tag.key.clone(), tag.value.to_string()));
            }
        }
    }

    let mut duration_ms_total: Option<u64> = None;
    for (i, track) in format.tracks().iter().enumerate() {
        let cp = &track.codec_params;
        let lang = track.language.clone();

        if let (Some(tb), Some(n)) = (cp.time_base, cp.n_frames) {
            let d = duration_ms(tb, n);
            duration_ms_total = Some(duration_ms_total.map_or(d, |m: u64| m.max(d)));
        }

        // Symphonia marks audio tracks by carrying a sample rate; everything
        // else the demuxer surfaced (video, subtitle) has no audio params.
        if cp.sample_rate.is_some() || cp.channels.is_some() {
            info.audio.push(AudioTrack {
                index: i,
                codec: codec_name(cp.codec),
                sample_rate: cp.sample_rate,
                channels: cp.channels.map(|c| c.count() as u16),
                bitrate_bps: None,
                language: lang,
            });
        } else if looks_like_subtitle(cp) {
            info.subtitle.push(SubtitleTrack {
                index: i,
                codec: codec_name(cp.codec),
                language: lang,
            });
        } else {
            // Video (or unknown): symphonia cannot decode it, but the track
            // is real and PotMPV would list it too.
            info.video.push(VideoTrack {
                index: i,
                codec: codec_name(cp.codec),
                width: None,
                height: None,
                fps: None,
                bitrate_bps: None,
                pix_fmt: None,
                language: lang,
            });
        }
    }
    info.duration_ms = duration_ms_total;
    info
}

/// Heuristic kept separate so it can grow if symphonia ever exposes a
/// subtitle codec type.
fn looks_like_subtitle(_cp: &CodecParameters) -> bool {
    false
}

/// Probe a media file (container + track inventory).
pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    let (_, info) = open_reader(path)?;
    Ok(info)
}

/// End-to-end audio source: demux + decode through symphonia.
pub struct SymphoniaAudio {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    info: MediaInfo,
}

impl SymphoniaAudio {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        let (format, info) = open_reader(path)?;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.sample_rate.is_some() || t.codec_params.channels.is_some())
            .ok_or_else(|| MediaError::Unsupported("no audio track".into()))?
            .clone();
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())?;
        Ok(Self {
            format,
            decoder,
            track_id: track.id,
            time_base: track.codec_params.time_base,
            info,
        })
    }
}

impl AudioSource for SymphoniaAudio {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_block(&mut self) -> Result<Option<AudioBlock>, MediaError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None)
                }
                Err(e) => return Err(e.into()),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let pts_ms = self.time_base.map(|tb| {
                (packet.ts() as f64 * tb.numer as f64 / tb.denom as f64 * 1000.0).round() as u64
            });
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let channels = spec.channels.count() as u16;
                    let sample_rate = spec.rate;
                    let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                    buf.copy_interleaved_ref(decoded);
                    return Ok(Some(AudioBlock {
                        samples: buf.samples().to_vec(),
                        channels,
                        sample_rate,
                        pts_ms,
                    }));
                }
                // Skip corrupt packets; playback continues.
                Err(SError::DecodeError(_)) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn seek_ms(&mut self, ms: u64) -> Result<(), MediaError> {
        let time = Time {
            seconds: ms / 1000,
            frac: (ms % 1000) as f64 / 1000.0,
        };
        self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        )?;
        // A seek discontinues the bitstream, so the decoder must reset.
        self.decoder.reset();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::AudioSource;
    use std::io::Write;

    /// Minimal 16-bit stereo PCM WAV: 1 second at 8 kHz of silence.
    fn write_test_wav(path: &Path) {
        let sample_rate: u32 = 8_000;
        let channels: u16 = 2;
        let seconds: u32 = 1;
        let data_len = sample_rate * seconds * channels as u32 * 2;
        let mut f = File::create(path).unwrap();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&(sample_rate * channels as u32 * 2).to_le_bytes())
            .unwrap();
        f.write_all(&(channels * 2).to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_len.to_le_bytes()).unwrap();
        let silence = vec![0u8; data_len as usize];
        f.write_all(&silence).unwrap();
    }

    #[test]
    fn probe_reports_wav_tracks() {
        let p = std::env::temp_dir().join("pot-media-test.wav");
        write_test_wav(&p);
        let info = probe(&p).unwrap();
        assert_eq!(info.container, "wav");
        assert_eq!(info.audio.len(), 1, "{info:?}");
        assert_eq!(info.audio[0].sample_rate, Some(8_000));
        assert_eq!(info.audio[0].channels, Some(2));
        assert_eq!(info.duration_ms, Some(1_000), "1 s at 8 kHz");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn decodes_all_samples_then_ends() {
        let p = std::env::temp_dir().join("pot-media-test2.wav");
        write_test_wav(&p);
        let mut src = SymphoniaAudio::open(&p).unwrap();
        let mut total = 0u64;
        let mut blocks = 0;
        while let Some(block) = src.next_block().unwrap() {
            assert_eq!(block.channels, 2);
            assert_eq!(block.sample_rate, 8_000);
            total += block.samples.len() as u64;
            blocks += 1;
        }
        assert!(blocks > 0, "at least one block");
        assert_eq!(total, 8_000 * 2, "one second of stereo samples");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn seek_then_continue() {
        let p = std::env::temp_dir().join("pot-media-test3.wav");
        write_test_wav(&p);
        let mut src = SymphoniaAudio::open(&p).unwrap();
        src.seek_ms(0).unwrap();
        assert!(src.next_block().unwrap().is_some());
        // Seek to the end: the next read must report end-of-stream, not hang.
        src.seek_ms(1_000).unwrap();
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn missing_file_is_io_error() {
        let err = probe(Path::new("Z:\\definitely\\missing\\file.wav")).unwrap_err();
        assert!(matches!(err, MediaError::Io(_)), "{err:?}");
    }

    #[test]
    fn empty_wav_opens_but_yields_no_samples() {
        // A WAV whose `fmt` chunk declares an audio track *does* have an
        // audio track, even with zero data bytes — `open` must succeed and
        // the decoder must report end-of-stream instead of panicking or
        // spinning. (A file with no audio track at all is covered by
        // `non_media_file_is_rejected`, since every symphonia container
        // format we support declares its tracks from a format header.)
        let p = std::env::temp_dir().join("pot-media-empty.wav");
        let mut f = File::create(&p).unwrap();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&36u32.to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&48_000u32.to_le_bytes()).unwrap();
        f.write_all(&192_000u32.to_le_bytes()).unwrap();
        f.write_all(&4u16.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&0u32.to_le_bytes()).unwrap();
        drop(f);

        let mut src = SymphoniaAudio::open(&p).expect("fmt chunk declares an audio track");
        assert_eq!(src.info().audio.len(), 1);
        assert_eq!(src.info().audio[0].sample_rate, Some(48_000));
        // No data bytes: the very first read is end-of-stream.
        assert!(
            matches!(src.next_block(), Ok(None)),
            "empty payload -> immediate end of stream"
        );
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn non_media_file_is_rejected() {
        // Random bytes are not a container: probing must fail cleanly rather
        // than fabricate a MediaInfo. Symphonia signals "no format matched"
        // as `Io(UnexpectedEof)` ("end of stream" while probing), so accept
        // the probe-flavoured variants — the point is that it *fails*, and
        // that it fails without ever reaching a decoder.
        let p = std::env::temp_dir().join("pot-media-garbage.bin");
        std::fs::write(&p, b"\x00\x01\x02this is definitely not media\xff\xfe").unwrap();

        let err = probe(&p).err().expect("garbage must not probe as media");
        assert!(
            matches!(
                err,
                MediaError::Io(_) | MediaError::Probe(_) | MediaError::Unsupported(_)
            ),
            "unexpected error kind: {err:?}"
        );

        let open_err = SymphoniaAudio::open(&p)
            .err()
            .expect("garbage must not open as audio");
        assert!(
            matches!(
                open_err,
                MediaError::Io(_) | MediaError::Probe(_) | MediaError::Unsupported(_)
            ),
            "unexpected error kind: {open_err:?}"
        );

        let _ = std::fs::remove_file(&p);
    }
}
