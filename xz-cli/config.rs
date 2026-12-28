//! Configuration types and constants for XZ CLI operations.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::num::NonZeroU64;
use std::time::Duration;

use xz_pipeline::config::DecodeMode;
use xz_pipeline::options::{BlockListEntry, FilterConfig, IntegrityCheck};

/// Default buffer size for file I/O operations
pub const DEFAULT_BUFFER_SIZE: usize = 512 * 1024;

/// File extension for XZ compressed files
pub const XZ_EXTENSION: &str = "xz";

/// File extension for LZMA compressed files
pub const LZMA_EXTENSION: &str = "lzma";

/// Represents different modes of operation for CLI utilities
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationMode {
    /// Decompress and output to stdout (like cat)
    Cat,
    /// Compress input data
    Compress,
    /// Decompress input data
    Decompress,
    /// List information about compressed files
    List,
    /// Test integrity without extracting
    Test,
}

/// Configuration for CLI operations
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct CliConfig {
    /// Operation mode
    pub mode: OperationMode,
    /// Force overwrite existing files
    pub force: bool,
    /// Keep input files after processing
    pub keep: bool,
    /// Output to stdout
    pub stdout: bool,
    /// Verbose output
    pub verbose: bool,
    /// `--verbose` given twice; `--list` then also shows per-block details
    pub very_verbose: bool,
    /// Quiet mode level (0 = normal, 1 = suppress warnings, 2+ = suppress errors too)
    pub quiet: u8,
    /// Don't let warnings affect the exit status. They are still reported.
    pub no_warn: bool,
    /// Preset level (0-9), used unless `filters` is set
    pub level: Option<u32>,
    /// Number of threads (`--threads`); zero means one per processor
    pub threads: Option<u32>,
    /// Use the multi-threaded `.xz` encoder even with one thread (`--threads=+1`)
    pub force_mt: bool,
    /// Memory limit for compression
    pub compression_memory_limit: Option<u64>,
    /// Memory limit for decompression
    pub memory_limit: Option<u64>,
    /// Memory limit for multi-threaded decompression (`--memlimit-mt-decompress`); it only
    /// limits the thread count. `None` or zero means the default.
    pub mt_memory_limit: Option<u64>,
    /// Use the extreme variant of the preset
    pub extreme: bool,
    /// File format to use
    pub format: DecodeMode,
    /// Integrity check type
    pub check: IntegrityCheck,
    /// Default filter chain from filter options or `--filters`; empty to use the preset.
    /// Used for compression and for decompressing raw data.
    pub filters: Vec<FilterConfig>,
    /// Chains from `--filters1`..`--filters9` for `--block-list`, by number
    pub block_filters: BTreeMap<u32, Vec<FilterConfig>>,
    /// Size of the Blocks of `.xz` output (`--block-size`), or `None` for the default
    pub block_size: Option<NonZeroU64>,
    /// `--block-list` entries; a size of [`NonZeroU64::MAX`] means the rest of the input.
    /// Empty if not given or ignored.
    pub block_list: Vec<BlockListEntry>,
    /// Flush pending output after this much input idle time (`--flush-timeout`); `None`
    /// disables it
    pub flush_timeout: Option<Duration>,
    /// Machine-readable output
    pub robot: bool,
    /// Custom suffix for compressed files
    pub suffix: Option<OsString>,
    /// Decompress only the first stream
    pub single_stream: bool,
    /// Skip integrity check verification
    pub ignore_check: bool,
    /// Don't adjust settings to fit the memory limit (`--no-adjust`)
    pub no_adjust: bool,
    /// Enable sparse output when decompressing to a regular file
    pub sparse: bool,
    /// Sync the output file and its directory before removing the input file (no effect
    /// when the input is kept)
    pub synchronous: bool,
    /// Refuse to read compressed data from, or write it to, a terminal
    pub refuse_terminal: bool,
    /// Let the decoder detect the input format instead of checking it first, as `xzdec`
    /// and `lzmadec` do (see [`xz_pipeline::UnknownInputPolicy::Decode`])
    pub leave_format_to_decoder: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            mode: OperationMode::Compress,
            force: false,
            keep: false,
            stdout: false,
            verbose: false,
            very_verbose: false,
            quiet: 0,
            no_warn: false,
            level: None,
            threads: None,
            force_mt: false,
            compression_memory_limit: None,
            memory_limit: None,
            mt_memory_limit: None,
            extreme: false,
            format: DecodeMode::Auto,
            check: IntegrityCheck::Crc64,
            filters: Vec::new(),
            block_filters: BTreeMap::new(),
            block_size: None,
            block_list: Vec::new(),
            flush_timeout: None,
            robot: false,
            suffix: None,
            single_stream: false,
            ignore_check: false,
            no_adjust: false,
            sparse: true,
            synchronous: true,
            refuse_terminal: true,
            leave_format_to_decoder: false,
        }
    }
}

impl CliConfig {
    /// Returns `true` if named input files can't be processed: raw data written to files
    /// needs `--suffix` to derive the output name.
    ///
    /// Standard input is still fine, since its output goes to stdout (see
    /// [`crate::Error::RawFormatRequiresSuffix`]).
    pub fn raw_format_requires_suffix(&self) -> bool {
        self.format == DecodeMode::Raw
            && matches!(
                self.mode,
                OperationMode::Compress | OperationMode::Decompress
            )
            && !self.stdout
            && self.suffix.is_none()
    }
}
