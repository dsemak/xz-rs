//! Shared configuration primitives and types for XZ stream processing.

/// Decoder format selection and processing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeMode {
    /// Detect `.xz`, `.lzma` or `.lz` input from its first bytes and use the decoder of that
    /// format.
    ///
    /// `.xz` input is decoded like in [`Self::Xz`] and may use threads; `.lzma` and `.lz`
    /// input is always decoded single-threaded.
    Auto,

    /// Accept only `.xz` input. Supports multi-threaded decoding.
    Xz,

    /// Accept only legacy `.lzma` input. Single-threaded only.
    Lzma,

    /// Accept only `.lz` input. Single-threaded only.
    ///
    /// Concatenated members are decoded unless only the first stream is requested, and data
    /// after the last member is ignored, as `xz` does.
    Lzip,

    /// Process raw LZMA1 filter streams with explicitly supplied filter options.
    ///
    /// This mode has no container metadata, so the caller must configure the filter chain
    /// out-of-band and threading is not supported.
    Raw,
}

/// Policy controlling how decompression handles input that isn't in the selected format.
///
/// The policy applies to every [`DecodeMode`] except [`DecodeMode::Raw`], which has no
/// header to recognize. Empty input is never in a recognized format, but the decoder may
/// report it differently under [`UnknownInputPolicy::Decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownInputPolicy {
    /// Return a format error when the input doesn't look like a supported container.
    Error,
    /// Leave recognizing the format to the decoder, as `xzdec` and `lzmadec` do. The decoder
    /// reports unrecognized input as it reads it (e.g. input too short for an `.xz` header
    /// as truncated) and accepts every `.lzma` header it can decode.
    Decode,
    /// Copy the original input to the output unchanged.
    Passthrough,
}

/// Whether decompression decoded the input or passed it through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecompressionStatus {
    /// Input was decoded as a supported compressed stream.
    Decompressed,
    /// Input was copied to the output unchanged.
    Passthrough,
}

/// Encoder container format selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeFormat {
    /// XZ container format (default).
    Xz,
    /// Legacy `.lzma` (`LZMA_Alone`) container format.
    Lzma,
    /// Raw LZMA1 filter stream without any container wrapper.
    Raw,
}

/// Byte counts of a finished compression or decompression.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamSummary {
    /// Total number of bytes read from the input source.
    pub bytes_read: u64,

    /// Total number of bytes written to the output destination.
    pub bytes_written: u64,
}

impl StreamSummary {
    /// Creates a summary with the given byte counts.
    pub(crate) const fn new(bytes_read: u64, bytes_written: u64) -> Self {
        Self {
            bytes_read,
            bytes_written,
        }
    }

    /// Returns `bytes_written / bytes_read`: below 1.0 means the data shrank, above 1.0 that
    /// it grew.
    #[allow(clippy::cast_precision_loss)]
    pub fn compression_ratio(&self) -> f64 {
        if self.bytes_read == 0 {
            if self.bytes_written == 0 {
                0.0
            } else {
                f64::INFINITY
            }
        } else {
            self.bytes_written as f64 / self.bytes_read as f64
        }
    }

    /// Returns the space saved as a percentage; negative if the output is larger than the
    /// input.
    pub fn space_saved_percent(&self) -> f64 {
        if self.bytes_read == 0 {
            0.0
        } else {
            let ratio = self.compression_ratio();
            (1.0 - ratio) * 100.0
        }
    }
}

/// Result of a completed decompression operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecompressionOutcome {
    /// Total number of bytes read from the input source.
    pub bytes_read: u64,

    /// Total number of bytes written to the output destination.
    pub bytes_written: u64,

    /// Whether the pipeline decoded compressed data or passed the input through.
    pub status: DecompressionStatus,
}

impl DecompressionOutcome {
    /// Creates an outcome from a stream summary and a status.
    pub(crate) const fn new(summary: StreamSummary, status: DecompressionStatus) -> Self {
        Self {
            bytes_read: summary.bytes_read,
            bytes_written: summary.bytes_written,
            status,
        }
    }

    /// Returns `bytes_written / bytes_read`.
    #[allow(clippy::cast_precision_loss)]
    pub fn compression_ratio(&self) -> f64 {
        if self.bytes_read == 0 {
            if self.bytes_written == 0 {
                0.0
            } else {
                f64::INFINITY
            }
        } else {
            self.bytes_written as f64 / self.bytes_read as f64
        }
    }

    /// Returns the space saved as a percentage; negative if the output is larger.
    pub fn space_saved_percent(&self) -> f64 {
        if self.bytes_read == 0 {
            0.0
        } else {
            let ratio = self.compression_ratio();
            (1.0 - ratio) * 100.0
        }
    }
}
