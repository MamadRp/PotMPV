//! Backend-agnostic source traits.
//!
//! PotMPV splits this across its demuxer classes (CBaseDemuxer and
//! subclasses visible in RTTI) and decoder services (AUIOpenCodec*).
//! Here one trait drives audio end-to-end and one drives video; each backend
//! (symphonia / ffmpeg) implements them.
use crate::error::MediaError;
use crate::info::MediaInfo;

/// One decoded block of interleaved f32 audio.
#[derive(Debug, Clone)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub sample_rate: u32,
    pub pts_ms: Option<u64>,
}

impl AudioBlock {
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }
}

pub trait AudioSource {
    fn info(&self) -> &MediaInfo;
    /// Next decoded audio block; None at end of stream.
    fn next_block(&mut self) -> Result<Option<AudioBlock>, MediaError>;
    fn seek_ms(&mut self, ms: u64) -> Result<(), MediaError>;
}

/// Raw decoded video frame in a defined layout.
#[derive(Debug, Clone)]
pub enum FrameData {
    /// Planar YUV 4:2:0 with explicit strides (GPU-decoder friendly layout,
    /// matches what DXVA/VAAPI/NVDEC hand over in the original).
    Yuv420 {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
        stride_y: usize,
        stride_u: usize,
        stride_v: usize,
    },
    /// Packed RGB24, stride = width * 3.
    Rgb24(Vec<u8>),
    /// Packed BGRA words (0xAARRGGBB on little-endian). This is the layout
    /// FFmpeg's swscale emits for `-pix_fmt bgra`; the GPU uploader consumes
    /// it without a per-pixel conversion.
    Bgra32(Vec<u32>),
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_ms: u64,
    pub data: FrameData,
}

pub trait VideoSource {
    fn info(&self) -> &MediaInfo;
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError>;
    fn seek_ms(&mut self, ms: u64) -> Result<(), MediaError>;
}
