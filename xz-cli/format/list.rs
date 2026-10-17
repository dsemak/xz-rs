//! Output of `xz --list`, ported from upstream `list.c`.
//!
//! Like upstream `xz` in the C locale, numbers are written without thousands separators.

use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use xz_core::file_info::{BlockDetails, BlockInfo, FileInfo, StreamInfo};
use xz_core::options::FilterType;

use crate::config::CliConfig;
use crate::error::{DiagnosticCause, Error, IoErrorNoCode, Result};
use crate::utils::bytes::{format_size, round_up_to_mib};

/// Check names indexed by Check ID, as upstream `xz` shows them.
const CHECK_NAMES: [&str; 16] = [
    "None",
    "CRC32",
    "Unknown-2",
    "Unknown-3",
    "CRC64",
    "Unknown-5",
    "Unknown-6",
    "Unknown-7",
    "Unknown-8",
    "Unknown-9",
    "SHA-256",
    "Unknown-11",
    "Unknown-12",
    "Unknown-13",
    "Unknown-14",
    "Unknown-15",
];

/// Oldest XZ Utils version that decompresses any `.xz` file, in the format of
/// `LZMA_VERSION`.
const MIN_VERSION_ANY: u32 = 50_000_002;

/// Oldest XZ Utils version that decompresses empty Blocks that use LZMA2 (5.0.2).
const MIN_VERSION_EMPTY_LZMA2: u32 = 50_000_022;

/// Oldest XZ Utils version that supports the ARM64 filter (5.4.0).
const MIN_VERSION_ARM64: u32 = 50_040_002;

/// Oldest XZ Utils version that supports the RISC-V filter (5.6.0).
const MIN_VERSION_RISCV: u32 = 50_060_002;

/// Separator line before the totals of `xz --list` without `--verbose`.
const TOTALS_SEPARATOR: &str =
    "-------------------------------------------------------------------------------";

/// Returns the name of the integrity check with the given ID.
fn check_name(check_id: u32) -> &'static str {
    usize::try_from(check_id)
        .ok()
        .and_then(|id| CHECK_NAMES.get(id))
        .copied()
        .unwrap_or_default()
}

/// Returns the names of the integrity checks in the bitmask `checks`, separated by `sep`.
///
/// Like upstream, "None" is returned for an empty mask, which happens with the totals of
/// `--robot` if no file could be listed.
fn check_names(checks: u32, sep: &str) -> String {
    let checks = if checks == 0 { 1 } else { checks };
    (0u32..)
        .zip(CHECK_NAMES)
        .filter(|&(id, _)| checks & (1 << id) != 0)
        .map(|(_, name)| name)
        .collect::<Vec<_>>()
        .join(sep)
}

/// Returns the compression ratio with three decimals, or "---" if it is undefined or
/// greater than 9.999, like upstream `get_ratio()`.
#[allow(clippy::cast_precision_loss)]
fn format_ratio(compressed: u64, uncompressed: u64) -> String {
    if uncompressed == 0 {
        return "---".to_string();
    }

    let ratio = compressed as f64 / uncompressed as f64;
    if ratio > 9.999 {
        "---".to_string()
    } else {
        format!("{ratio:.3}")
    }
}

/// Formats an XZ Utils version number in the format of `LZMA_VERSION` like upstream
/// `xz_ver_to_str()`.
fn format_version(version: u32) -> String {
    let major = version / 10_000_000;
    let minor = version / 10_000 % 1000;
    let patch = version / 10 % 1000;
    let stability = match version % 10 {
        0 => "alpha",
        1 => "beta",
        _ => "",
    };
    format!("{major}.{minor}.{patch}{stability}")
}

/// Formats the value of a Check field like upstream: CRC32 and CRC64 (and all other 4- and
/// 8-byte checks) as little-endian integers, other checks byte by byte, and "---" if there
/// is no check.
fn format_check_value(check: &[u8]) -> String {
    if let Ok(bytes) = <[u8; 4]>::try_from(check) {
        format!("{:08x}", u32::from_le_bytes(bytes))
    } else if let Ok(bytes) = <[u8; 8]>::try_from(check) {
        format!("{:016x}", u64::from_le_bytes(bytes))
    } else if check.is_empty() {
        "---".to_string()
    } else {
        check.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Returns `name` with each non-printable character replaced by `?`, like upstream
/// `tuklib_mask_nonprint()` does in a UTF-8 locale.
///
/// Control characters are non-printable, and so is each byte of an invalid UTF-8 sequence,
/// except that an incomplete sequence at the end is masked as one character.
pub(crate) fn mask_nonprint(name: &Path) -> String {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(name.as_os_str());
    #[cfg(not(unix))]
    let lossy = name.to_string_lossy();
    #[cfg(not(unix))]
    let bytes = lossy.as_bytes();

    let mut masked = String::with_capacity(bytes.len());
    let mut chunks = bytes.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        masked.extend(
            chunk
                .valid()
                .chars()
                .map(|c| if c.is_control() { '?' } else { c }),
        );

        // An invalid part of more than one byte is a truncated sequence, which is an
        // incomplete character only at the end.
        let invalid = chunk.invalid().len();
        let masks = if chunks.peek().is_none() {
            invalid.min(1)
        } else {
            invalid
        };
        masked.extend(std::iter::repeat_n('?', masks));
    }
    masked
}

/// Information about one `.xz` file being listed, like upstream `xz_file_info`.
struct ListedFile<'a> {
    /// Masked name of the file.
    name: &'a str,
    /// The information read from the Indexes of the file.
    info: &'a FileInfo,
    /// The streams of the file.
    streams: Vec<StreamInfo>,
    /// Total amount of Stream Padding.
    stream_padding: u64,
    /// Highest memory usage of decoding a Block so far, which is known only once the Block
    /// Headers have been read.
    memusage_max: u64,
    /// Whether all Block Headers so far store both the Compressed Size and the Uncompressed
    /// Size.
    all_have_sizes: bool,
    /// Oldest XZ Utils version that decompresses the Blocks so far.
    min_version: u32,
}

impl<'a> ListedFile<'a> {
    fn new(name: &'a str, info: &'a FileInfo) -> Self {
        let streams = info.streams();
        let stream_padding = streams.iter().map(|stream| stream.padding).sum();
        Self {
            name,
            info,
            streams,
            stream_padding,
            memusage_max: 0,
            all_have_sizes: true,
            min_version: MIN_VERSION_ANY,
        }
    }

    /// Updates the file-wide information with the details of `block`.
    fn add_block_details(&mut self, block: &BlockInfo, details: &BlockDetails) {
        let header = &details.header;
        self.all_have_sizes &= header.has_compressed_size && header.uncompressed_size.is_some();
        self.memusage_max = self.memusage_max.max(header.decoder_memusage);

        let uses = |filter: FilterType| header.filter_ids.contains(&(filter as u64));
        if uses(FilterType::RiscV) {
            self.min_version = self.min_version.max(MIN_VERSION_RISCV);
        }
        if uses(FilterType::Arm64) {
            self.min_version = self.min_version.max(MIN_VERSION_ARM64);
        }
        // XZ Utils 5.0.0 doesn't decompress empty LZMA2 streams.
        if header.filter_ids.last() == Some(&(FilterType::Lzma2 as u64))
            && block.uncompressed_size == 0
        {
            self.min_version = self.min_version.max(MIN_VERSION_EMPTY_LZMA2);
        }
    }
}

/// Totals of the files that have been listed successfully.
#[derive(Debug, Clone, Copy)]
struct Totals {
    files: u64,
    streams: u64,
    blocks: u64,
    compressed_size: u64,
    uncompressed_size: u64,
    stream_padding: u64,
    memusage_max: u64,
    checks: u32,
    min_version: u32,
    all_have_sizes: bool,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            files: 0,
            streams: 0,
            blocks: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            stream_padding: 0,
            memusage_max: 0,
            checks: 0,
            min_version: MIN_VERSION_ANY,
            all_have_sizes: true,
        }
    }
}

impl Totals {
    /// Adds the information about `file` to the totals.
    ///
    /// Returns `None`, leaving the totals unchanged, if a count or a size would not fit in
    /// 64 bits, which upstream refuses since XZ Utils 5.8.4 (`update_totals()` checks each of
    /// these totals): the Index of each file can claim an uncompressed size of up to
    /// `LZMA_VLI_MAX` without the data being read.
    fn add(&mut self, file: &ListedFile<'_>) -> Option<()> {
        *self = Self {
            files: self.files.checked_add(1)?,
            streams: self.streams.checked_add(file.info.stream_count())?,
            blocks: self.blocks.checked_add(file.info.block_count())?,
            compressed_size: self.compressed_size.checked_add(file.info.file_size())?,
            uncompressed_size: self
                .uncompressed_size
                .checked_add(file.info.uncompressed_size())?,
            stream_padding: self.stream_padding.checked_add(file.stream_padding)?,
            memusage_max: self.memusage_max.max(file.memusage_max),
            checks: self.checks | file.info.checks(),
            min_version: self.min_version.max(file.min_version),
            all_have_sizes: self.all_have_sizes && file.all_have_sizes,
        };
        Some(())
    }
}

/// How much `xz --list` shows about each file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    /// One line per file (without `--verbose`).
    Basic,
    /// Also the streams and blocks of each file (`--verbose`).
    Verbose,
    /// Also the Block Headers and Check fields (`--verbose --verbose`).
    Detailed,
}

/// Writes the output of `xz --list` for a sequence of files to `out`, like upstream
/// `list.c` and the filename lines of `message.c` do.
pub(crate) struct Lister<W: Write> {
    out: W,
    robot: bool,
    detail: Detail,
    /// Number of files to list, or `None` if it isn't known as they are named in a list
    /// given with `--files` or `--files0`.
    files_total: Option<usize>,
    /// Number of files started so far.
    files_pos: usize,
    /// Whether a filename line has been written.
    filename_written: bool,
    /// Whether the column headings of the output without `--verbose` have been written.
    headings_written: bool,
    totals: Totals,
}

impl<W: Write> Lister<W> {
    /// Creates a lister of `files_total` files, or of an unknown number of files if `None`,
    /// with the verbosity and output format of `config`.
    pub(crate) fn new(out: W, config: &CliConfig, files_total: Option<usize>) -> Self {
        let detail = if config.very_verbose {
            Detail::Detailed
        } else if config.verbose {
            Detail::Verbose
        } else {
            Detail::Basic
        };
        Self {
            out,
            robot: config.robot,
            detail,
            files_total,
            files_pos: 0,
            filename_written: false,
            headings_written: false,
            totals: Totals::default(),
        }
    }

    /// Writes one line of output.
    fn line(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        writeln!(self.out, "{args}").map_err(write_error)
    }

    /// Starts listing the next file, `name`, or standard input if `None`.
    ///
    /// Like upstream, with `--verbose` and without `--robot` the name of the file and its
    /// position are written before the file is opened, unless standard input is the only
    /// input.
    ///
    /// # Errors
    ///
    /// Returns an error if writing to the output fails.
    pub(crate) fn start_file(&mut self, name: Option<&Path>) -> Result<()> {
        self.files_pos += 1;
        if self.robot
            || self.detail == Detail::Basic
            || (self.files_total == Some(1) && name.is_none())
        {
            return Ok(());
        }

        // Like upstream, consecutive files are separated by an empty line.
        if std::mem::replace(&mut self.filename_written, true) {
            self.line(format_args!(""))?;
        }
        let name = name.map_or_else(|| "(stdin)".to_string(), mask_nonprint);
        let pos = self.files_pos;
        match self.files_total {
            Some(total) => self.line(format_args!("{name} ({pos}/{total})")),
            None => self.line(format_args!("{name} ({pos})")),
        }
    }

    /// Writes the information about the file `name` whose Indexes have been decoded into
    /// `info`, and adds it to the totals if successful.
    ///
    /// With `--verbose --verbose`, the details of each block are read with `block_details`.
    ///
    /// # Errors
    ///
    /// Returns an error if reading the details of a block fails, in which case the output
    /// about the file may be incomplete, or if writing to the output fails. Returns
    /// [`Error::ListTotalsTooLarge`] after writing the information if the totals would not
    /// fit in 64 bits, in which case, like upstream, nothing more should be listed and the
    /// listing should end with [`Self::abort`].
    pub(crate) fn list_file(
        &mut self,
        name: &Path,
        info: &FileInfo,
        block_details: impl FnMut(&BlockInfo) -> Result<BlockDetails>,
    ) -> Result<()> {
        let name = mask_nonprint(name);
        let mut file = ListedFile::new(&name, info);
        if self.robot {
            self.write_robot(&mut file, block_details)?;
        } else if self.detail == Detail::Basic {
            self.write_basic(&file)?;
        } else {
            self.write_verbose(&mut file, block_details)?;
        }
        self.totals
            .add(&file)
            .ok_or_else(|| DiagnosticCause::from(Error::ListTotalsTooLarge))
    }

    /// Writes the line of a file without `--verbose`, like upstream `print_info_basic()`.
    fn write_basic(&mut self, file: &ListedFile<'_>) -> Result<()> {
        if !std::mem::replace(&mut self.headings_written, true) {
            self.line(format_args!(
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename"
            ))?;
        }

        let info = file.info;
        self.line(format_args!(
            "{:>5} {:>7}  {:>11}  {:>11}  {:>5}  {:<7} {}",
            info.stream_count(),
            info.block_count(),
            format_size(info.file_size(), false),
            format_size(info.uncompressed_size(), false),
            format_ratio(info.file_size(), info.uncompressed_size()),
            check_names(info.checks(), ","),
            file.name
        ))
    }

    /// Writes the lines shared by the information about a file and the totals with
    /// `--verbose`, like upstream `print_adv_helper()`.
    fn write_verbose_summary(
        &mut self,
        streams: u64,
        blocks: u64,
        compressed_size: u64,
        uncompressed_size: u64,
        checks: u32,
        stream_padding: u64,
    ) -> Result<()> {
        self.line(format_args!("  Streams:           {streams}"))?;
        self.line(format_args!("  Blocks:            {blocks}"))?;
        self.line(format_args!(
            "  Compressed size:   {}",
            format_size(compressed_size, true)
        ))?;
        self.line(format_args!(
            "  Uncompressed size: {}",
            format_size(uncompressed_size, true)
        ))?;
        self.line(format_args!(
            "  Ratio:             {}",
            format_ratio(compressed_size, uncompressed_size)
        ))?;
        self.line(format_args!(
            "  Check:             {}",
            check_names(checks, ", ")
        ))?;
        self.line(format_args!(
            "  Stream Padding:    {}",
            format_size(stream_padding, true)
        ))
    }

    /// Writes the lines that `--verbose --verbose` adds after the information about a file
    /// or the totals.
    fn write_detailed_summary(
        &mut self,
        memusage_max: u64,
        all_have_sizes: bool,
        min_version: u32,
    ) -> Result<()> {
        self.line(format_args!(
            "  Memory needed:     {} MiB",
            round_up_to_mib(memusage_max)
        ))?;
        self.line(format_args!(
            "  Sizes in headers:  {}",
            if all_have_sizes { "Yes" } else { "No" }
        ))?;
        self.line(format_args!(
            "  Minimum XZ Utils version: {}",
            format_version(min_version)
        ))
    }

    /// Writes the information about a file with `--verbose`, like upstream
    /// `print_info_adv()`.
    fn write_verbose(
        &mut self,
        file: &mut ListedFile<'_>,
        mut block_details: impl FnMut(&BlockInfo) -> Result<BlockDetails>,
    ) -> Result<()> {
        let info = file.info;
        self.write_verbose_summary(
            info.stream_count(),
            info.block_count(),
            info.file_size(),
            info.uncompressed_size(),
            info.checks(),
            file.stream_padding,
        )?;

        self.line(format_args!("  Streams:"))?;
        self.line(format_args!(
            "    {:>6} {:>9} {:>15} {:>15} {:>15} {:>15}  {:>5}  {:<10} {:>7}",
            "Stream",
            "Blocks",
            "CompOffset",
            "UncompOffset",
            "CompSize",
            "UncompSize",
            "Ratio",
            "Check",
            "Padding"
        ))?;
        for stream in &file.streams {
            self.line(format_args!(
                "    {:>6} {:>9} {:>15} {:>15} {:>15} {:>15}  {:>5}  {:<10} {:>7}",
                stream.number,
                stream.block_count,
                stream.compressed_offset,
                stream.uncompressed_offset,
                stream.compressed_size,
                stream.uncompressed_size,
                format_ratio(stream.compressed_size, stream.uncompressed_size),
                check_name(stream.check_id),
                stream.padding
            ))?;
        }

        let detailed = self.detail == Detail::Detailed;
        if info.block_count() > 0 {
            // The Check column is padded only if more columns follow it. The CheckVal column
            // is as wide as the longest Check field in hexadecimal.
            let check_width = if detailed { 10 } else { 1 };
            let check_value_width = file
                .streams
                .iter()
                .map(|stream| 2 * stream.check_size)
                .fold(8, u32::max) as usize;

            let mut headings = format!(
                "    {:>6} {:>9} {:>15} {:>15} {:>15} {:>15}  {:>5}  {:<check_width$}",
                "Stream",
                "Block",
                "CompOffset",
                "UncompOffset",
                "TotalSize",
                "UncompSize",
                "Ratio",
                "Check"
            );
            if detailed {
                headings.push_str(&format!(
                    " {:<check_value_width$}  {:>6}  {:<5} {:>15} {:>11}  {}",
                    "CheckVal", "Header", "Flags", "CompSize", "MemUsage", "Filters"
                ));
            }
            self.line(format_args!("  Blocks:"))?;
            self.line(format_args!("{headings}"))?;

            for block in info.blocks() {
                // The details are read before anything about the block is written.
                let details = if detailed {
                    let details = block_details(&block)?;
                    file.add_block_details(&block, &details);
                    Some(details)
                } else {
                    None
                };

                let mut row = format!(
                    "    {:>6} {:>9} {:>15} {:>15} {:>15} {:>15}  {:>5}  {:<check_width$}",
                    block.stream_number,
                    block.number_in_stream,
                    block.compressed_file_offset,
                    block.uncompressed_file_offset,
                    block.total_size,
                    block.uncompressed_size,
                    format_ratio(block.total_size, block.uncompressed_size),
                    check_name(block.check_id)
                );
                if let Some(details) = details {
                    let header = &details.header;
                    row.push_str(&format!(
                        " {:<check_value_width$}  {:>6}  {:<5} {:>15} {:>7} MiB  {}",
                        format_check_value(&details.check),
                        header.header_size,
                        block_flags(&details),
                        header.compressed_size,
                        round_up_to_mib(header.decoder_memusage),
                        header.filter_chain
                    ));
                }
                self.line(format_args!("{row}"))?;
            }
        }

        if detailed {
            self.write_detailed_summary(file.memusage_max, file.all_have_sizes, file.min_version)?;
        }
        Ok(())
    }

    /// Writes the information about a file with `--robot`, like upstream
    /// `print_info_robot()`.
    fn write_robot(
        &mut self,
        file: &mut ListedFile<'_>,
        mut block_details: impl FnMut(&BlockInfo) -> Result<BlockDetails>,
    ) -> Result<()> {
        let info = file.info;
        self.line(format_args!("name\t{}", file.name))?;
        self.line(format_args!(
            "file\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            info.stream_count(),
            info.block_count(),
            info.file_size(),
            info.uncompressed_size(),
            format_ratio(info.file_size(), info.uncompressed_size()),
            check_names(info.checks(), ","),
            file.stream_padding
        ))?;

        let detailed = self.detail == Detail::Detailed;
        if self.detail >= Detail::Verbose {
            for stream in &file.streams {
                self.line(format_args!(
                    "stream\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    stream.number,
                    stream.block_count,
                    stream.compressed_offset,
                    stream.uncompressed_offset,
                    stream.compressed_size,
                    stream.uncompressed_size,
                    format_ratio(stream.compressed_size, stream.uncompressed_size),
                    check_name(stream.check_id),
                    stream.padding
                ))?;
            }

            for block in info.blocks() {
                let details = if detailed {
                    let details = block_details(&block)?;
                    file.add_block_details(&block, &details);
                    Some(details)
                } else {
                    None
                };

                let mut row = format!(
                    "block\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    block.stream_number,
                    block.number_in_stream,
                    block.number_in_file,
                    block.compressed_file_offset,
                    block.uncompressed_file_offset,
                    block.total_size,
                    block.uncompressed_size,
                    format_ratio(block.total_size, block.uncompressed_size),
                    check_name(block.check_id)
                );
                if let Some(details) = details {
                    let header = &details.header;
                    row.push_str(&format!(
                        "\t{}\t{}\t{}\t{}\t{}\t{}",
                        format_check_value(&details.check),
                        header.header_size,
                        block_flags(&details),
                        header.compressed_size,
                        header.decoder_memusage,
                        header.filter_chain
                    ));
                }
                self.line(format_args!("{row}"))?;
            }
        }

        if detailed {
            self.line(format_args!(
                "summary\t{}\t{}\t{}",
                file.memusage_max,
                if file.all_have_sizes { "yes" } else { "no" },
                file.min_version
            ))?;
        }
        Ok(())
    }

    /// Finishes the listing: writes the totals (see [`Self::write_totals`]) and flushes the
    /// output.
    ///
    /// # Errors
    ///
    /// Returns an error if writing to the output fails.
    pub(crate) fn finish(&mut self) -> Result<()> {
        self.write_totals()?;
        self.out.flush().map_err(write_error)
    }

    /// Ends the listing without the totals, like upstream does after a fatal error, and
    /// flushes the output.
    ///
    /// # Errors
    ///
    /// Returns an error if writing to the output fails.
    pub(crate) fn abort(&mut self) -> Result<()> {
        self.out.flush().map_err(write_error)
    }

    /// Writes the totals of the files listed successfully, like upstream `list_totals()`:
    /// always with `--robot`, and otherwise only if more than one file has been listed.
    fn write_totals(&mut self) -> Result<()> {
        let totals = self.totals;
        if self.robot {
            let mut line = format!(
                "totals\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                totals.streams,
                totals.blocks,
                totals.compressed_size,
                totals.uncompressed_size,
                format_ratio(totals.compressed_size, totals.uncompressed_size),
                check_names(totals.checks, ","),
                totals.stream_padding,
                totals.files
            );
            if self.detail == Detail::Detailed {
                line.push_str(&format!(
                    "\t{}\t{}\t{}",
                    totals.memusage_max,
                    if totals.all_have_sizes { "yes" } else { "no" },
                    totals.min_version
                ));
            }
            return self.line(format_args!("{line}"));
        }

        if totals.files <= 1 {
            return Ok(());
        }

        if self.detail == Detail::Basic {
            self.line(format_args!("{TOTALS_SEPARATOR}"))?;
            return self.line(format_args!(
                "{:>5} {:>7}  {:>11}  {:>11}  {:>5}  {:<7} {} files",
                totals.streams,
                totals.blocks,
                format_size(totals.compressed_size, false),
                format_size(totals.uncompressed_size, false),
                format_ratio(totals.compressed_size, totals.uncompressed_size),
                check_names(totals.checks, ","),
                totals.files
            ));
        }

        self.line(format_args!(""))?;
        self.line(format_args!("Totals:"))?;
        self.line(format_args!("  Number of files:   {}", totals.files))?;
        self.write_verbose_summary(
            totals.streams,
            totals.blocks,
            totals.compressed_size,
            totals.uncompressed_size,
            totals.checks,
            totals.stream_padding,
        )?;
        if self.detail == Detail::Detailed {
            self.write_detailed_summary(
                totals.memusage_max,
                totals.all_have_sizes,
                totals.min_version,
            )?;
        }
        Ok(())
    }
}

/// Returns standard output for the output of `--list`, buffered like upstream's stdio: by
/// line if it is a terminal, which keeps it in order with the diagnostics, and fully
/// otherwise, so that like upstream a small output is written all at once at the end.
pub(crate) fn list_output() -> Box<dyn Write> {
    let stdout = io::stdout();
    if stdout.is_terminal() {
        Box::new(stdout)
    } else {
        Box::new(io::BufWriter::new(stdout))
    }
}

/// Returns the Block Flags of a block as upstream shows them: `c` if its Block Header stores
/// the Compressed Size and `u` if it stores the Uncompressed Size, or `-` in their place.
fn block_flags(details: &BlockDetails) -> String {
    let header = &details.header;
    let compressed = if header.has_compressed_size { 'c' } else { '-' };
    let uncompressed = if header.uncompressed_size.is_some() {
        'u'
    } else {
        '-'
    };
    format!("{compressed}{uncompressed}")
}

/// Converts a failure to write the output of `--list`.
fn write_error(source: io::Error) -> DiagnosticCause {
    DiagnosticCause::from(Error::WriteOutput {
        source: IoErrorNoCode::new(source),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that the names of the checks in a bitmask are listed in the order of their IDs,
    /// and that an empty mask is shown as "None".
    #[test]
    fn check_names_like_upstream() {
        assert_eq!(check_names(0, ","), "None");
        assert_eq!(check_names(1 << 4, ","), "CRC64");
        assert_eq!(
            check_names(1 << 10 | 1 << 4 | 1, ", "),
            "None, CRC64, SHA-256"
        );
        assert_eq!(check_names(1 << 15 | 1 << 2, ","), "Unknown-2,Unknown-15");
    }

    /// Test that a ratio is shown with three decimals, unless it is undefined or greater
    /// than 9.999.
    #[test]
    fn format_ratio_like_upstream() {
        assert_eq!(format_ratio(1, 0), "---");
        assert_eq!(format_ratio(0, 1), "0.000");
        assert_eq!(format_ratio(1, 3), "0.333");
        assert_eq!(format_ratio(9999, 1000), "9.999");
        assert_eq!(format_ratio(10_000, 1000), "---");
    }

    /// Test that XZ Utils version numbers are shown with their stability.
    #[test]
    fn format_version_like_upstream() {
        assert_eq!(format_version(MIN_VERSION_ANY), "5.0.0");
        assert_eq!(format_version(MIN_VERSION_EMPTY_LZMA2), "5.0.2");
        assert_eq!(format_version(MIN_VERSION_RISCV), "5.6.0");
        assert_eq!(format_version(50_070_000), "5.7.0alpha");
        assert_eq!(format_version(50_070_001), "5.7.0beta");
    }

    /// Test that 4- and 8-byte Check values are shown as little-endian integers and others
    /// byte by byte.
    #[test]
    fn format_check_value_like_upstream() {
        assert_eq!(format_check_value(&[]), "---");
        assert_eq!(format_check_value(&[0x43, 0xa3, 0xa2, 0x15]), "15a2a343");
        assert_eq!(
            format_check_value(&[0xef, 0x2e, 0x88, 0x11, 0x9d, 0x3f, 0x96, 0xca]),
            "ca963f9d11882eef"
        );
        assert_eq!(format_check_value(&[0x8e; 16]), "8e".repeat(16));
    }

    /// Test that control characters and invalid UTF-8 in names are masked.
    #[test]
    fn mask_nonprint_like_upstream() {
        assert_eq!(mask_nonprint(Path::new("a\tb\nc.xz")), "a?b?c.xz");
        assert_eq!(mask_nonprint(Path::new("\u{1b}[0m\u{7f}")), "?[0m?");
        assert_eq!(mask_nonprint(Path::new("h\u{e9}llo")), "h\u{e9}llo");
    }

    /// Test that each byte of an invalid UTF-8 sequence is masked, but an incomplete
    /// sequence at the end as one character.
    #[cfg(unix)]
    #[test]
    fn mask_nonprint_invalid_utf8() {
        use std::os::unix::ffi::OsStrExt;

        let mask = |bytes: &[u8]| mask_nonprint(Path::new(std::ffi::OsStr::from_bytes(bytes)));
        assert_eq!(mask(b"a\xffb"), "a?b");
        assert_eq!(mask(b"a\xe2\x82b"), "a??b");
        assert_eq!(mask(b"a\xe2\x82"), "a?");
    }
}
