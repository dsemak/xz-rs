//! The `--verbose` progress indicator for compression, decompression and testing.
//!
//! On a terminal, each file name is printed before processing, the progress line refreshes
//! every second, and the final statistics fill the same columns. Elsewhere the statistics
//! go on their own line after the file name. If processing fails midway, the statistics so
//! far are printed before each line of the error and again after it.
//!
//! `SIGINFO`, `SIGUSR1` or `SIGALRM` print the progress once, even without `--verbose` (see
//! [`FileProgress::update`]). The output format matches XZ Utils, since scripts and users
//! rely on it.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::{Duration, Instant};

use xz_pipeline::config::StreamSummary;
use xz_pipeline::pipeline::FailedCoder;

use crate::config::{CliConfig, OperationMode};
use crate::signals;
use crate::utils::bytes::{format_size, format_size_in_mib};
use crate::utils::nonprint::mask_nonprint;
use crate::utils::numeric::format_fixed;

/// Name of standard input in the messages.
const STDIN_NAME: &str = "(stdin)";

/// Interval between progress line refreshes on a terminal.
const UPDATE_INTERVAL_MILLIS: u64 = 1000;

/// Progress indicator state shared across all processed files.
#[derive(Debug)]
pub(crate) struct ProgressIndicator {
    /// Whether the indicator is enabled (`--verbose`).
    enabled: bool,
    /// Whether stderr is a terminal, so progress is shown in refreshing columns.
    automatic: bool,
    /// Whether compressing (as opposed to decompressing or testing).
    compress: bool,
    /// Number of files to process, if known in advance.
    files_total: Option<usize>,
    /// Number of files started so far.
    files_pos: usize,
    /// Whether any file name has been printed yet.
    first_filename_printed: bool,
}

impl ProgressIndicator {
    /// Creates the indicator for `files_total` files (`None` if unknown).
    pub(crate) fn new(config: &CliConfig, files_total: Option<usize>) -> Self {
        let enabled = config.verbose;
        Self {
            enabled,
            automatic: enabled && io::stderr().is_terminal(),
            compress: config.mode == OperationMode::Compress,
            files_total,
            files_pos: 0,
            first_filename_printed: false,
        }
    }

    /// Starts tracking `path` (standard input if `is_stdin`).
    ///
    /// # Returns
    ///
    /// The file's [`FileProgress`] and the header to print now, if any.
    pub(crate) fn start_file(
        &mut self,
        path: &Path,
        is_stdin: bool,
    ) -> (FileProgress, Option<String>) {
        self.files_pos += 1;
        let name = if is_stdin {
            STDIN_NAME.to_string()
        } else {
            mask_nonprint(path)
        };

        // No header when standard input is the only input.
        let header = (self.files_total != Some(1) || !is_stdin).then(|| match self.files_total {
            Some(total) => format!("{name} ({}/{total})", self.files_pos),
            None => format!("{name} ({})", self.files_pos),
        });

        let mut progress = FileProgress {
            name,
            header,
            separated: self.first_filename_printed,
            header_shown: false,
            enabled: self.enabled,
            automatic: self.automatic,
            compress: self.compress,
            expected_in_size: 0,
            start: None,
            stopped_before: Duration::ZERO,
            next_update: None,
            active: false,
            failed: None,
            coder: None,
        };
        let header = if self.automatic {
            progress.take_header()
        } else {
            None
        };
        self.first_filename_printed |= progress.header_shown;
        (progress, header)
    }

    /// Records whether the file's name got printed during processing (see
    /// [`FileProgress::update`]), so the next header is separated by a blank line.
    pub(crate) fn end_file(&mut self, progress: &FileProgress) {
        self.first_filename_printed |= progress.header_shown;
    }
}

/// A progress message produced while a file is processed (see [`FileProgress::update`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProgressUpdate {
    /// File name line to print first, if not printed yet.
    pub(crate) header: Option<String>,
    /// Progress columns, ending with a carriage return.
    pub(crate) line: String,
    /// Whether the line is left open on the terminal for the next message to overwrite,
    /// instead of being ended with a newline.
    pub(crate) unterminated: bool,
}

/// The progress of processing one file, started by [`ProgressIndicator::start_file`].
pub(crate) struct FileProgress {
    /// Masked name of the file.
    name: String,
    /// File name with its `(n/total)` counter, or `None` if never shown.
    header: Option<String>,
    /// Whether an earlier file name was printed, so a blank line goes before this one.
    separated: bool,
    /// Whether this file's name has been printed.
    header_shown: bool,
    /// See [`ProgressIndicator::enabled`].
    enabled: bool,
    /// See [`ProgressIndicator::automatic`].
    automatic: bool,
    /// See [`ProgressIndicator::compress`].
    compress: bool,
    /// Input size, or zero if unknown.
    expected_in_size: u64,
    /// When processing started, if it has.
    start: Option<Instant>,
    /// [`signals::stopped_time`] at the start, to subtract later stops.
    stopped_before: Duration,
    /// Milliseconds since start (stopped time included) when the next automatic refresh is
    /// due; `None` if there are no automatic refreshes.
    next_update: Option<u64>,
    /// Whether a progress line is currently left open on the terminal.
    active: bool,
    /// Position where processing stopped, once it has failed.
    failed: Option<StreamSummary>,
    /// Coder of the failed processing (see [`Self::record_failed_coder`]).
    coder: Option<Box<dyn FailedCoder>>,
}

impl FileProgress {
    /// Returns a progress tracker that never shows anything.
    pub(crate) fn disabled() -> Self {
        Self {
            name: String::new(),
            header: None,
            separated: false,
            header_shown: false,
            enabled: false,
            automatic: false,
            compress: false,
            expected_in_size: 0,
            start: None,
            stopped_before: Duration::ZERO,
            next_update: None,
            active: false,
            failed: None,
            coder: None,
        }
    }

    /// Marks the start of processing an input of `in_size` bytes (zero if unknown).
    ///
    /// On a terminal the first refresh is due after a second, and any pending progress
    /// request is dropped since the automatic refresh covers it.
    pub(crate) fn start(&mut self, in_size: u64) {
        self.expected_in_size = in_size;
        self.start = Some(Instant::now());
        self.stopped_before = signals::stopped_time();
        if self.automatic {
            signals::discard_progress_request();
            self.next_update = Some(UPDATE_INTERVAL_MILLIS);
        }
    }

    /// Returns the file name line if it hasn't been printed yet, and marks it printed.
    fn take_header(&mut self) -> Option<String> {
        if self.header_shown {
            return None;
        }
        let header = self.header.as_deref()?;
        self.header_shown = true;
        Some(if self.separated {
            format!("\n{header}")
        } else {
            header.to_string()
        })
    }

    /// Returns a progress message for `position` if one is due. Called after each coder step.
    ///
    /// A message is due when a signal requested it (see [`signals::take_progress_request`];
    /// this works even without `--verbose`) or, on a terminal with `--verbose`, a second after
    /// the start or the last refresh. Nothing is shown before processing starts.
    ///
    /// The file name comes first unless already printed. Sizes are in MiB or larger. On a
    /// terminal with `--verbose` the line is left open, and [`Self::interim_statistics`]
    /// closes it before the next message.
    pub(crate) fn update(&mut self, position: StreamSummary) -> Option<ProgressUpdate> {
        let start = self.start?;
        // The refresh schedule counts stopped time, like an `alarm(1)` timer would.
        let since_start = millis(start.elapsed());
        if !signals::take_progress_request() {
            let next = self.next_update?;
            if since_start < next {
                return None;
            }
        }
        if self.automatic {
            self.next_update = Some(since_start.saturating_add(UPDATE_INTERVAL_MILLIS));
        }
        let elapsed = self.elapsed_millis(start);
        Some(self.update_after(position, elapsed))
    }

    /// Builds the [`Self::update`] message for `position` after `elapsed` milliseconds.
    fn update_after(&mut self, position: StreamSummary, elapsed: u64) -> ProgressUpdate {
        let header = self.take_header();
        let (compressed, uncompressed) = self.sizes(position);
        let line = columns(
            &progress_percentage(position.bytes_read, self.expected_in_size)
                .unwrap_or_else(|| "--- %".to_string()),
            &progress_sizes(compressed, uncompressed, false),
            &progress_speed(uncompressed, elapsed).unwrap_or_default(),
            &progress_time(elapsed).unwrap_or_default(),
            &progress_remaining(position.bytes_read, self.expected_in_size, elapsed)
                .unwrap_or_default(),
        );
        self.active = self.automatic;
        ProgressUpdate {
            header,
            line: format!("{line}\r"),
            unterminated: self.automatic,
        }
    }

    /// Returns the (compressed, uncompressed) sizes at `position`.
    fn sizes(&self, position: StreamSummary) -> (u64, u64) {
        if self.compress {
            (position.bytes_written, position.bytes_read)
        } else {
            (position.bytes_read, position.bytes_written)
        }
    }

    /// Returns milliseconds since `start`, excluding time stopped by `SIGTSTP`.
    fn elapsed_millis(&self, start: Instant) -> u64 {
        let stopped = signals::stopped_time().saturating_sub(self.stopped_before);
        millis(start.elapsed().saturating_sub(stopped))
    }

    /// Marks the end of processing at `position`, successful if `finished`.
    ///
    /// # Returns
    ///
    /// The final statistics if `finished`. On failure `position` is kept for
    /// [`Self::failure_statistics`], since the statistics are printed around the error.
    pub(crate) fn finish(&mut self, position: StreamSummary, finished: bool) -> Option<String> {
        if finished {
            return self.statistics(position, true);
        }
        self.failed = Some(position);
        None
    }

    /// Records the failing coder, whose live position [`Self::failure_statistics`] then
    /// prefers over the one recorded by [`Self::finish`].
    pub(crate) fn record_failed_coder(&mut self, coder: Box<dyn FailedCoder>) {
        self.coder = Some(coder);
    }

    /// Returns the statistics to print before a message during processing, if any (see
    /// [`Self::statistics`]).
    pub(crate) fn interim_statistics(&mut self, position: StreamSummary) -> Option<String> {
        self.statistics(position, false)
    }

    /// Returns the statistics to print around a failure (see [`Self::finish`]), if any.
    ///
    /// The position is re-read from the recorded coder each time, because threaded coders
    /// may still advance it. Repeated calls print only if both input was consumed and output
    /// produced (see [`Self::statistics`]).
    pub(crate) fn failure_statistics(&mut self) -> Option<String> {
        let recorded = self.failed?;
        let position = self
            .coder
            .as_mut()
            .map_or(recorded, |coder| coder.position());
        self.statistics(position, false)
    }

    /// Returns the statistics at `position`: final if `finished`, otherwise interim.
    ///
    /// Nothing is returned if the indicator is disabled or processing hasn't started. Interim
    /// statistics also need both input consumed and output produced, unless a progress line
    /// is open on the terminal, which this then closes.
    fn statistics(&mut self, position: StreamSummary, finished: bool) -> Option<String> {
        let start = self.start.filter(|_| self.enabled)?;
        let in_pos = position.bytes_read;
        let (compressed, uncompressed) = self.sizes(position);
        if !finished && !self.active && (compressed == 0 || uncompressed == 0) {
            return None;
        }
        self.active = false;

        let elapsed = self.elapsed_millis(start);
        let percentage = progress_percentage(in_pos, self.expected_in_size);
        let sizes = progress_sizes(compressed, uncompressed, true);
        let speed = progress_speed(uncompressed, elapsed);
        let time = progress_time(elapsed);

        if self.automatic {
            let percentage = if finished {
                "100 %".to_string()
            } else {
                percentage.unwrap_or_else(|| "--- %".to_string())
            };
            let remaining = if finished {
                None
            } else {
                progress_remaining(in_pos, self.expected_in_size, elapsed)
            };
            return Some(columns(
                &percentage,
                &sizes,
                &speed.unwrap_or_default(),
                &time.unwrap_or_default(),
                &remaining.unwrap_or_default(),
            ));
        }

        let mut line = format!("{}: ", self.name);
        if let Some(percentage) = percentage.filter(|_| !finished) {
            line.push_str(&percentage);
            line.push_str(", ");
        }
        line.push_str(&sizes);
        for field in [speed, time].into_iter().flatten() {
            line.push_str(", ");
            line.push_str(&field);
        }
        Some(line)
    }
}

/// Returns `duration` in whole milliseconds, saturating at [`u64::MAX`].
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Formats the progress indicator columns.
fn columns(percentage: &str, sizes: &str, speed: &str, time: &str, remaining: &str) -> String {
    format!("\r {percentage:>6} {sizes:>35}   {speed:>9} {time:>10}   {remaining:>10}")
}

/// Returns the completion percentage, or `None` if the input size is unknown.
#[allow(clippy::cast_precision_loss)]
fn progress_percentage(in_pos: u64, expected_in_size: u64) -> Option<String> {
    if expected_in_size == 0 || in_pos > expected_in_size {
        return None;
    }

    // Scale to 99.9 so that 100 % appears only once processing has finished.
    let percentage = in_pos as f64 / expected_in_size as f64 * 99.9;
    Some(format!("{} %", format_fixed(percentage, 1)))
}

/// Formats both sizes and the ratio. Sizes are in MiB or larger unless `final_sizes`.
#[allow(clippy::cast_precision_loss)]
fn progress_sizes(compressed: u64, uncompressed: u64, final_sizes: bool) -> String {
    let format = |size| {
        if final_sizes {
            format_size(size, false)
        } else {
            format_size_in_mib(size)
        }
    };
    let sizes = format!("{} / {}", format(compressed), format(uncompressed));

    // A ratio that can't be calculated is shown like a very bad one.
    let ratio = if uncompressed > 0 {
        compressed as f64 / uncompressed as f64
    } else {
        16.0
    };
    if ratio > 9.999 {
        format!("{sizes} > {}", format_fixed(9.999, 3))
    } else {
        format!("{sizes} = {}", format_fixed(ratio, 3))
    }
}

/// Formats the uncompressed throughput, or `None` during the first three seconds or at
/// 1000 GiB/s and above.
#[allow(clippy::cast_precision_loss)]
fn progress_speed(uncompressed: u64, elapsed: u64) -> Option<String> {
    const UNITS: [char; 3] = ['K', 'M', 'G'];

    if elapsed < 3000 {
        return None;
    }

    let mut speed = uncompressed as f64 / (elapsed as f64 * (1024.0 / 1000.0));
    let mut unit = 0;
    while speed > 999.0 {
        speed /= 1024.0;
        unit += 1;
        if unit == UNITS.len() {
            return None;
        }
    }

    let precision = if speed > 9.9 { 0 } else { 1 };
    Some(format!(
        "{} {}iB/s",
        format_fixed(speed, precision),
        UNITS[unit]
    ))
}

/// Formats elapsed time as `M:SS` or `H:MM:SS`, or `None` below one second or above 9999
/// hours.
fn progress_time(mseconds: u64) -> Option<String> {
    let seconds = mseconds / 1000;
    if seconds == 0 || seconds > ((9999 * 60) + 59) * 60 + 59 {
        return None;
    }

    let (minutes, seconds) = (seconds / 60, seconds % 60);
    Some(if minutes >= 60 {
        format!("{}:{:02}:{seconds:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}:{seconds:02}")
    })
}

/// Estimates the remaining time, rounded coarsely, or `None` if no reasonable estimate can
/// be made yet.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn progress_remaining(in_pos: u64, expected_in_size: u64, elapsed: u64) -> Option<String> {
    if expected_in_size == 0 || in_pos > expected_in_size || in_pos < (1 << 19) || elapsed < 8000 {
        return None;
    }

    // Never show zero seconds: output may still be pending.
    let remaining =
        ((expected_in_size - in_pos) as f64 * (elapsed as f64 / 1000.0) / in_pos as f64) as u32;
    let remaining = remaining.max(1);

    Some(if remaining <= 10 {
        format!("{remaining} s")
    } else if remaining <= 50 {
        format!("{} s", remaining.div_ceil(5) * 5)
    } else if remaining <= 590 {
        let remaining = remaining.div_ceil(10) * 10;
        format!("{} min {} s", remaining / 60, remaining % 60)
    } else if remaining <= 59 * 60 {
        format!("{} min", remaining.div_ceil(60))
    } else if remaining <= 9 * 3600 + 50 * 60 {
        let remaining = remaining.div_ceil(600) * 10;
        format!("{} h {} min", remaining / 60, remaining % 60)
    } else if remaining <= 23 * 3600 {
        format!("{} h", remaining.div_ceil(3600))
    } else if remaining <= 9 * 24 * 3600 + 23 * 3600 {
        let remaining = remaining.div_ceil(3600);
        format!("{} d {} h", remaining / 24, remaining % 24)
    } else if remaining <= 999 * 24 * 3600 {
        format!("{} d", remaining.div_ceil(24 * 3600))
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns a started [`FileProgress`] for `name`; terminal mode if `automatic`.
    fn started(name: &str, compress: bool, automatic: bool, in_size: u64) -> FileProgress {
        let mut progress = FileProgress {
            name: name.to_string(),
            header: Some(format!("{name} (1/1)")),
            separated: false,
            header_shown: automatic,
            enabled: true,
            automatic,
            compress,
            expected_in_size: 0,
            start: None,
            stopped_before: Duration::ZERO,
            next_update: None,
            active: false,
            failed: None,
            coder: None,
        };
        progress.start(in_size);
        progress
    }

    /// Pretends `progress` started `millis` milliseconds earlier.
    fn advance(progress: &mut FileProgress, millis: u64) {
        let start = progress.start.unwrap();
        progress.start = Some(start.checked_sub(Duration::from_millis(millis)).unwrap());
    }

    /// A coder whose position advances on each query, as threaded coders' may after a
    /// failure.
    struct AdvancingCoder(Vec<StreamSummary>);

    impl FailedCoder for AdvancingCoder {
        fn position(&mut self) -> StreamSummary {
            self.0.remove(0)
        }
    }

    /// Test non-terminal statistics: sizes are swapped when compressing, and the percentage
    /// appears only before finishing and with a known input size.
    #[test]
    fn final_statistics_off_terminal() {
        let position = StreamSummary {
            bytes_read: 1268,
            bytes_written: 13_893,
        };
        let mut progress = started("plain.xz", false, false, 1268);
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("plain.xz: 1268 B / 13.6 KiB = 0.091")
        );
        assert_eq!(
            progress.statistics(position, false).as_deref(),
            Some("plain.xz: 99.9 %, 1268 B / 13.6 KiB = 0.091")
        );
        let mut progress = started("(stdin)", false, false, 0);
        assert_eq!(
            progress.statistics(position, false).as_deref(),
            Some("(stdin): 1268 B / 13.6 KiB = 0.091")
        );

        let position = StreamSummary {
            bytes_read: 13_893,
            bytes_written: 1276,
        };
        let mut progress = started("plain", true, false, 13_893);
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("plain: 1276 B / 13.6 KiB = 0.092")
        );
    }

    /// Test that failure statistics need both input and output, and that a ratio above 9.999
    /// or without output is shown as `> 9.999`.
    #[test]
    fn statistics_without_output() {
        let mut progress = started("g.xz", false, false, 68);
        let position = StreamSummary {
            bytes_read: 68,
            bytes_written: 3,
        };
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("g.xz: 68 B / 3 B > 9.999")
        );
        let position = StreamSummary {
            bytes_read: 32,
            bytes_written: 0,
        };
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("g.xz: 32 B / 0 B > 9.999")
        );
        assert_eq!(progress.statistics(position, false), None);
    }

    /// Test that nothing is shown before processing the data has started or without
    /// `--verbose`.
    #[test]
    fn nothing_is_shown_unless_started_and_enabled() {
        let position = StreamSummary {
            bytes_read: 1,
            bytes_written: 1,
        };
        let mut progress = started("f", false, false, 1);
        progress.start = None;
        assert_eq!(progress.statistics(position, true), None);
        let mut progress = started("f", false, false, 1);
        progress.enabled = false;
        assert_eq!(progress.statistics(position, true), None);
    }

    /// Test that `finish` returns final statistics on success, and that after a failure the
    /// statistics at the stop position are returned on every request.
    #[test]
    fn final_statistics_are_recorded_at_the_end() {
        let mut progress = started("trunc.xz", false, false, 67);
        let position = StreamSummary {
            bytes_read: 67,
            bytes_written: 13,
        };
        assert_eq!(progress.failure_statistics(), None);
        assert_eq!(progress.finish(position, false), None);
        for _ in 0..3 {
            assert_eq!(
                progress.failure_statistics().as_deref(),
                Some("trunc.xz: 99.9 %, 67 B / 13 B = 5.154")
            );
        }

        let mut progress = started("trunc.xz", false, false, 67);
        assert_eq!(progress.finish(StreamSummary::default(), false), None);
        assert!(progress.failure_statistics().is_none());
        let mut progress = started("trunc.xz", false, false, 67);
        assert!(progress.finish(StreamSummary::default(), true).is_some());
        assert!(progress.failure_statistics().is_none());
    }

    /// Test that failure statistics re-read the coder position each time, since threaded
    /// decoder workers may advance it after processing stopped.
    #[test]
    fn failure_statistics_show_position_of_coder() {
        let mut progress = started("(stdin)", false, false, 0);
        progress.record_failed_coder(Box::new(AdvancingCoder(vec![
            StreamSummary {
                bytes_read: 65_536,
                bytes_written: 167_936,
            },
            StreamSummary {
                bytes_read: 98_304,
                bytes_written: 252_314,
            },
        ])));
        assert_eq!(
            progress.finish(
                StreamSummary {
                    bytes_read: 98_304,
                    bytes_written: 0,
                },
                false
            ),
            None
        );
        assert_eq!(
            progress.failure_statistics().as_deref(),
            Some("(stdin): 64.0 KiB / 164.0 KiB = 0.390")
        );
        assert_eq!(
            progress.failure_statistics().as_deref(),
            Some("(stdin): 96.0 KiB / 246.4 KiB = 0.390")
        );
    }

    /// Test that final statistics on a terminal use the progress columns.
    #[test]
    fn final_statistics_on_terminal() {
        let position = StreamSummary {
            bytes_read: 1268,
            bytes_written: 13_893,
        };
        let mut progress = started("plain.xz", false, true, 1268);
        let (padding, empty_columns) = (" ".repeat(11), " ".repeat(36));
        assert_eq!(
            progress.statistics(position, true),
            Some(format!(
                "\r  100 %{padding}1268 B / 13.6 KiB = 0.091{empty_columns}"
            ))
        );
        assert_eq!(
            progress.statistics(position, false),
            Some(format!(
                "\r 99.9 %{padding}1268 B / 13.6 KiB = 0.091{empty_columns}"
            ))
        );
    }

    /// Test that on a terminal each file name is printed up front, except for standard input
    /// as the only input.
    #[test]
    fn file_names_on_terminal() {
        let config = CliConfig {
            mode: OperationMode::Decompress,
            verbose: true,
            ..CliConfig::default()
        };
        let mut indicator = ProgressIndicator::new(&config, Some(2));
        indicator.automatic = true;
        let (_, header) = indicator.start_file(Path::new("a\nb.xz"), false);
        assert_eq!(header.as_deref(), Some("a?b.xz (1/2)"));
        let (progress, header) = indicator.start_file(Path::new("-"), true);
        assert_eq!(header.as_deref(), Some("\n(stdin) (2/2)"));
        assert_eq!(progress.name, "(stdin)");

        let mut indicator = ProgressIndicator::new(&config, None);
        indicator.automatic = true;
        let (_, header) = indicator.start_file(Path::new("c.xz"), false);
        assert_eq!(header.as_deref(), Some("c.xz (1)"));

        let mut indicator = ProgressIndicator::new(&config, Some(1));
        indicator.automatic = true;
        assert_eq!(indicator.start_file(Path::new(""), true).1, None);

        let mut indicator = ProgressIndicator::new(&config, Some(1));
        indicator.automatic = false;
        assert_eq!(indicator.start_file(Path::new("c.xz"), false).1, None);
    }

    /// Test signal-requested progress without `--verbose` or a terminal: the file name once,
    /// then sizes in MiB on a line of their own.
    #[test]
    fn update_on_signal_request() {
        let mut progress = started("big", true, false, 4 << 20);
        let position = StreamSummary {
            bytes_read: 2 << 20,
            bytes_written: 300_000,
        };
        let line = format!(
            "\r 50.0 %{}0.3 MiB / 2.0 MiB = 0.143   205 KiB/s{}0:10{}10 s\r",
            " ".repeat(11),
            " ".repeat(7),
            " ".repeat(9),
        );
        assert_eq!(
            progress.update_after(position, 10_000),
            ProgressUpdate {
                header: Some("big (1/1)".to_string()),
                line,
                unterminated: false,
            }
        );

        // Nothing is left open on the terminal, so statistics before an error need both input
        // and output.
        let mut progress = started("(stdin)", false, false, 0);
        progress.header = None;
        let position = StreamSummary {
            bytes_read: 840,
            bytes_written: 0,
        };
        let line = format!(
            "\r  --- %{}0.0 MiB / 0.0 MiB > 9.999{}\r",
            " ".repeat(11),
            " ".repeat(36),
        );
        for _ in 0..2 {
            let update = progress.update_after(position, 0);
            assert_eq!((update.header, &update.line), (None, &line));
        }
        assert_eq!(progress.interim_statistics(position), None);

        // Nothing is shown before processing has started.
        progress.start = None;
        assert_eq!(progress.update(position), None);
    }

    /// Test that signal-requested progress stays open on a terminal with `--verbose`, and the
    /// next statistics close it even without output.
    #[test]
    fn update_on_terminal() {
        let mut progress = started("big", false, true, 0);
        let position = StreamSummary {
            bytes_read: 840,
            bytes_written: 0,
        };
        let update = progress.update_after(position, 0);
        assert_eq!(update.header, None);
        assert!(update.unterminated);
        assert_eq!(
            progress.interim_statistics(position),
            Some(format!(
                "\r  --- %{}840 B / 0 B > 9.999{}",
                " ".repeat(17),
                " ".repeat(36)
            ))
        );
        assert_eq!(progress.interim_statistics(position), None);
    }

    /// Test the one-second refresh schedule on a terminal, and no automatic refresh
    /// elsewhere. Checks are spaced half a second from the due times.
    #[test]
    fn automatic_updates() {
        let position = StreamSummary {
            bytes_read: 3 << 20,
            bytes_written: 1 << 20,
        };
        let mut progress = started("big", true, true, 0);
        assert_eq!(progress.update(position), None);
        advance(&mut progress, 500);
        assert_eq!(progress.update(position), None);
        advance(&mut progress, 500);
        let update = progress.update(position).unwrap();
        assert_eq!(update.header, None);
        assert!(update.unterminated);
        assert!(update.line.starts_with("\r  --- %"), "{:?}", update.line);
        assert!(update.line.contains(" 0:0"), "{:?}", update.line);
        assert!(progress.active);
        assert_eq!(progress.update(position), None);
        advance(&mut progress, 500);
        assert_eq!(progress.update(position), None);
        advance(&mut progress, 500);
        assert!(progress.update(position).is_some());

        // Nothing is updated automatically unless standard error is a terminal.
        let mut progress = started("big", true, false, 0);
        advance(&mut progress, 10_000);
        assert_eq!(progress.update(position), None);
        let mut progress = FileProgress::disabled();
        progress.start(0);
        advance(&mut progress, 10_000);
        assert_eq!(progress.update(position), None);
    }

    /// Test that a blank line separates a file name printed during processing from an
    /// earlier one.
    #[test]
    fn file_name_shown_on_request() {
        let config = CliConfig {
            mode: OperationMode::Compress,
            ..CliConfig::default()
        };
        let mut indicator = ProgressIndicator::new(&config, None);
        let position = StreamSummary {
            bytes_read: 1,
            bytes_written: 1,
        };

        let (mut progress, header) = indicator.start_file(Path::new("a"), false);
        assert_eq!(header, None);
        progress.start(0);
        assert_eq!(
            progress.update_after(position, 0).header.as_deref(),
            Some("a (1)")
        );
        indicator.end_file(&progress);

        let (mut progress, _) = indicator.start_file(Path::new("b"), false);
        progress.start(0);
        assert_eq!(
            progress.update_after(position, 0).header.as_deref(),
            Some("\nb (2)")
        );
    }

    /// Test the speed, elapsed time and remaining time formats.
    #[test]
    fn speed_and_times() {
        assert_eq!(progress_speed(1 << 30, 2999), None);
        assert_eq!(progress_speed(3072, 3000).as_deref(), Some("1.0 KiB/s"));
        assert_eq!(progress_speed(30_720, 3000).as_deref(), Some("10 KiB/s"));
        assert_eq!(progress_speed(3 << 30, 3000).as_deref(), Some("1.0 GiB/s"));
        assert_eq!(progress_speed(3 << 40, 3000), None);

        assert_eq!(progress_time(999), None);
        assert_eq!(progress_time(61_000).as_deref(), Some("1:01"));
        assert_eq!(progress_time(3_723_000).as_deref(), Some("1:02:03"));
        assert_eq!(progress_time(36_000_000_000), None);

        let mib = 1 << 20;
        assert_eq!(progress_remaining(mib, 2 * mib, 7999), None);
        assert_eq!(progress_remaining(mib / 4, 2 * mib, 10_000), None);
        assert_eq!(
            progress_remaining(mib, 2 * mib, 8000).as_deref(),
            Some("8 s")
        );
        assert_eq!(
            progress_remaining(mib, 2 * mib, 12_000).as_deref(),
            Some("15 s")
        );
        assert_eq!(
            progress_remaining(mib, 2 * mib, 100_000).as_deref(),
            Some("1 min 40 s")
        );
        assert_eq!(
            progress_remaining(mib, 2 * mib, 1_000_000).as_deref(),
            Some("17 min")
        );
        assert_eq!(
            progress_remaining(mib, 2 * mib, 10_000_000).as_deref(),
            Some("2 h 50 min")
        );
    }
}
