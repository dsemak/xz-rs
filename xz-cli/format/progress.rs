//! The progress indicator of `--verbose` when compressing, decompressing and testing, like
//! upstream `message.c`.
//!
//! Like upstream, the name of each file is shown before it is processed if standard error is
//! a terminal, and once a file has been processed, its final statistics are shown: in the
//! columns of the progress indicator on a terminal, and otherwise on a line of their own
//! after the name of the file. If processing fails after data has been processed, the
//! statistics so far are shown before the error and again after it.
//!
//! Upstream also updates the progress indicator on a terminal every second, and shows it on
//! request with `SIGINFO`, `SIGUSR1` or `SIGALRM`, which isn't done here.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::Instant;

use xz_core::config::StreamSummary;

use crate::config::{CliConfig, OperationMode};
use crate::format::list::mask_nonprint;
use crate::utils::bytes::format_size;

/// Name of standard input in the messages.
const STDIN_NAME: &str = "(stdin)";

/// The progress indicator over the files processed, like the state of upstream `message.c`.
#[derive(Debug)]
pub(crate) struct ProgressIndicator {
    /// Whether the progress indicator is shown, which is with `--verbose`.
    enabled: bool,
    /// Whether standard error is a terminal, on which the progress indicator is shown in
    /// columns, like upstream `progress_automatic`.
    automatic: bool,
    /// Whether the input is compressed rather than decompressed or tested.
    compress: bool,
    /// Number of files to process, or `None` if it isn't known in advance.
    files_total: Option<usize>,
    /// Number of files whose processing has started.
    files_pos: usize,
    /// Whether the name of a file has been shown already.
    first_filename_printed: bool,
}

impl ProgressIndicator {
    /// Creates the progress indicator of `config` over `files_total` files, or an unknown
    /// number of files if `None`.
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

    /// Starts showing the progress of processing `path`, or standard input if `is_stdin`,
    /// like upstream `message_filename()`.
    ///
    /// Returns the [`FileProgress`] of the file, and the lines that show the name of the
    /// file before it is processed, if any.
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

        // Like upstream, the name isn't shown if standard input is the only input.
        let header = (self.automatic && (self.files_total != Some(1) || !is_stdin)).then(|| {
            // An empty line separates the files.
            let separator = if self.first_filename_printed {
                "\n"
            } else {
                ""
            };
            self.first_filename_printed = true;
            match self.files_total {
                Some(total) => format!("{separator}{name} ({}/{total})", self.files_pos),
                None => format!("{separator}{name} ({})", self.files_pos),
            }
        });

        let progress = FileProgress {
            name,
            enabled: self.enabled,
            automatic: self.automatic,
            compress: self.compress,
            expected_in_size: 0,
            start: None,
            end: None,
        };
        (progress, header)
    }
}

/// The final statistics of processing a file, recorded by [`FileProgress::finish`].
#[derive(Debug)]
pub(crate) struct ProgressEnd {
    /// The statistics to show.
    pub(crate) message: String,
    /// Whether processing has finished successfully. Otherwise, the statistics are shown
    /// before the error that ended processing, if it is reported, and again after it.
    pub(crate) finished: bool,
    /// Number of warnings about the file that precede the statistics.
    pub(crate) warnings_before: usize,
}

/// The progress of processing one file, started by [`ProgressIndicator::start_file`].
#[derive(Debug)]
pub(crate) struct FileProgress {
    /// Masked name of the file.
    name: String,
    /// See [`ProgressIndicator::enabled`].
    enabled: bool,
    /// See [`ProgressIndicator::automatic`].
    automatic: bool,
    /// See [`ProgressIndicator::compress`].
    compress: bool,
    /// Size of the input, or zero if it isn't known.
    expected_in_size: u64,
    /// When processing the data started, or `None` if it hasn't started.
    start: Option<Instant>,
    /// The final statistics, once processing has ended.
    end: Option<ProgressEnd>,
}

impl FileProgress {
    /// Returns the progress of a file that is never shown.
    pub(crate) fn disabled() -> Self {
        Self {
            name: String::new(),
            enabled: false,
            automatic: false,
            compress: false,
            expected_in_size: 0,
            start: None,
            end: None,
        }
    }

    /// Records that processing the data of the input, whose size is `in_size` or zero if it
    /// isn't known, starts now, like upstream `message_progress_start()`.
    pub(crate) fn start(&mut self, in_size: u64) {
        self.expected_in_size = in_size;
        self.start = Some(Instant::now());
    }

    /// Records that processing the data has ended once `position` has been processed,
    /// successfully if `finished`, after `warnings_before` warnings about the file, like
    /// upstream `message_progress_end()`.
    ///
    /// `position` holds the input consumed by the coder and the output it produced. See
    /// [`Self::statistics`] for when nothing is shown.
    pub(crate) fn finish(
        &mut self,
        position: StreamSummary,
        finished: bool,
        warnings_before: usize,
    ) {
        self.end = self
            .statistics(position, finished)
            .map(|message| ProgressEnd {
                message,
                finished,
                warnings_before,
            });
    }

    /// Takes the final statistics recorded by [`Self::finish`], if any are shown.
    pub(crate) fn take_end(&mut self) -> Option<ProgressEnd> {
        self.end.take()
    }

    /// Returns the statistics of processing the data once `position` has been processed,
    /// like upstream `progress_flush()` shows them once processing has `finished`, or
    /// before and after the error that ends it otherwise.
    ///
    /// Nothing is shown unless the progress indicator is enabled and processing the data
    /// has started, nor if it has failed before both input has been consumed and output
    /// produced.
    fn statistics(&self, position: StreamSummary, finished: bool) -> Option<String> {
        let start = self.start.filter(|_| self.enabled)?;
        let in_pos = position.bytes_read;
        let (compressed, uncompressed) = if self.compress {
            (position.bytes_written, position.bytes_read)
        } else {
            (position.bytes_read, position.bytes_written)
        };
        if !finished && (compressed == 0 || uncompressed == 0) {
            return None;
        }

        let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let percentage = progress_percentage(in_pos, self.expected_in_size);
        let sizes = progress_sizes(compressed, uncompressed);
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
            return Some(format!(
                "\r {percentage:>6} {sizes:>35}   {:>9} {:>10}   {:>10}",
                speed.unwrap_or_default(),
                time.unwrap_or_default(),
                remaining.unwrap_or_default(),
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

/// Returns the completion percentage of having processed `in_pos` bytes of input of
/// `expected_in_size` bytes like upstream `progress_percentage()`, or `None` if it isn't
/// known.
#[allow(clippy::cast_precision_loss)]
fn progress_percentage(in_pos: u64, expected_in_size: u64) -> Option<String> {
    if expected_in_size == 0 || in_pos > expected_in_size {
        return None;
    }

    // Like upstream, 100 % is never shown before processing has finished.
    let percentage = in_pos as f64 / expected_in_size as f64 * 99.9;
    Some(format!("{percentage:.1} %"))
}

/// Returns the compressed and uncompressed sizes and the compression ratio like upstream
/// `progress_sizes()` shows them in the final statistics.
#[allow(clippy::cast_precision_loss)]
fn progress_sizes(compressed: u64, uncompressed: u64) -> String {
    let sizes = format!(
        "{} / {}",
        format_size(compressed, false),
        format_size(uncompressed, false)
    );

    // A ratio that can't be calculated is shown like a very bad one.
    let ratio = if uncompressed > 0 {
        compressed as f64 / uncompressed as f64
    } else {
        16.0
    };
    if ratio > 9.999 {
        format!("{sizes} > 9.999")
    } else {
        format!("{sizes} = {ratio:.3}")
    }
}

/// Returns the speed of producing or consuming `uncompressed` bytes of uncompressed data in
/// `elapsed` milliseconds like upstream `progress_speed()`, or `None` if it isn't shown:
/// during the first three seconds, or if it is at least 1000 GiB/s.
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
    Some(format!("{speed:.precision$} {}iB/s", UNITS[unit]))
}

/// Returns the elapsed time of `mseconds` milliseconds as `M:SS` or `H:MM:SS` like upstream
/// `progress_time()`, or `None` if it is less than a second or more than 9999 hours.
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

/// Returns the estimated remaining time of processing the input of `expected_in_size`
/// bytes, of which `in_pos` bytes have been processed in `elapsed` milliseconds, like
/// upstream `progress_remaining()`, or `None` if no reasonable estimate can be made.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn progress_remaining(in_pos: u64, expected_in_size: u64, elapsed: u64) -> Option<String> {
    if expected_in_size == 0 || in_pos > expected_in_size || in_pos < (1 << 19) || elapsed < 8000 {
        return None;
    }

    // Like upstream, the estimate is never zero seconds, as output may still be pending.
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

    /// Returns a [`FileProgress`] of `name` that has started processing an input of
    /// `in_size` bytes, in the columns of a terminal if `automatic`.
    fn started(name: &str, compress: bool, automatic: bool, in_size: u64) -> FileProgress {
        let mut progress = FileProgress {
            name: name.to_string(),
            enabled: true,
            automatic,
            compress,
            expected_in_size: 0,
            start: None,
            end: None,
        };
        progress.start(in_size);
        progress
    }

    /// Test that the final statistics are shown like upstream when standard error isn't a
    /// terminal: the sizes are swapped when compressing, and the percentage is shown only if
    /// processing hasn't finished and the size of the input is known.
    #[test]
    fn final_statistics_like_upstream() {
        let position = StreamSummary {
            bytes_read: 1268,
            bytes_written: 13_893,
        };
        let progress = started("plain.xz", false, false, 1268);
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("plain.xz: 1268 B / 13.6 KiB = 0.091")
        );
        assert_eq!(
            progress.statistics(position, false).as_deref(),
            Some("plain.xz: 99.9 %, 1268 B / 13.6 KiB = 0.091")
        );
        let progress = started("(stdin)", false, false, 0);
        assert_eq!(
            progress.statistics(position, false).as_deref(),
            Some("(stdin): 1268 B / 13.6 KiB = 0.091")
        );

        let position = StreamSummary {
            bytes_read: 13_893,
            bytes_written: 1276,
        };
        let progress = started("plain", true, false, 13_893);
        assert_eq!(
            progress.statistics(position, true).as_deref(),
            Some("plain: 1276 B / 13.6 KiB = 0.092")
        );
    }

    /// Test that, like upstream, the statistics after a failure are shown only if both input
    /// has been consumed and output produced, and that a ratio above 9.999 or without output
    /// is shown as `> 9.999`.
    #[test]
    fn statistics_without_output_like_upstream() {
        let progress = started("g.xz", false, false, 68);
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

    /// Test that the final statistics are recorded once processing has ended, together with
    /// whether it has finished and the number of warnings before them, and taken only once.
    #[test]
    fn final_statistics_are_recorded_at_the_end() {
        let mut progress = started("trunc.xz", false, false, 67);
        let position = StreamSummary {
            bytes_read: 67,
            bytes_written: 13,
        };
        progress.finish(position, false, 1);
        let end = progress.take_end().unwrap();
        assert_eq!(end.message, "trunc.xz: 99.9 %, 67 B / 13 B = 5.154");
        assert!(!end.finished);
        assert_eq!(end.warnings_before, 1);
        assert!(progress.take_end().is_none());

        progress.finish(StreamSummary::default(), false, 0);
        assert!(progress.take_end().is_none());
        progress.finish(StreamSummary::default(), true, 0);
        assert!(progress.take_end().is_some_and(|end| end.finished));
    }

    /// Test that the final statistics are shown in the columns of the progress indicator
    /// like upstream when standard error is a terminal.
    #[test]
    fn final_statistics_on_terminal_like_upstream() {
        let position = StreamSummary {
            bytes_read: 1268,
            bytes_written: 13_893,
        };
        let progress = started("plain.xz", false, true, 1268);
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

    /// Test that the name of each file is shown before it is processed on a terminal like
    /// upstream, except for standard input as the only input.
    #[test]
    fn file_names_on_terminal_like_upstream() {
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

    /// Test that the speed, the elapsed time and the remaining time are shown like upstream.
    #[test]
    fn speed_and_times_like_upstream() {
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
