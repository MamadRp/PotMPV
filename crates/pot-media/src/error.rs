//! Media-layer errors.

#[derive(Debug)]
pub enum MediaError {
    Io(std::io::Error),
    /// Container/codec not supported by the active backend.
    Unsupported(String),
    /// Bitstream or decoder failure (corrupt packet, missing reference).
    Decode(String),
    /// Probe/parse failure.
    Probe(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Io(e) => write!(f, "io error: {e}"),
            MediaError::Unsupported(s) => write!(f, "unsupported: {s}"),
            MediaError::Decode(s) => write!(f, "decode error: {s}"),
            MediaError::Probe(s) => write!(f, "probe error: {s}"),
        }
    }
}

impl std::error::Error for MediaError {}

impl From<std::io::Error> for MediaError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            // Clean end-of-stream is normal during playback.
            MediaError::Io(e)
        } else {
            MediaError::Io(e)
        }
    }
}

#[cfg(feature = "symphonia")]
impl From<symphonia::core::errors::Error> for MediaError {
    fn from(e: symphonia::core::errors::Error) -> Self {
        use symphonia::core::errors::Error as S;
        match e {
            S::IoError(io) => MediaError::Io(io),
            S::Unsupported(u) => MediaError::Unsupported(u.to_string()),
            S::DecodeError(d) => MediaError::Decode(d.to_string()),
            S::ResetRequired => MediaError::Decode("stream reset required".into()),
            S::LimitError(l) => MediaError::Probe(l.to_string()),
            other => MediaError::Probe(other.to_string()),
        }
    }
}
