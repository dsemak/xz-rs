//! The progress indicator of `--verbose` when compressing, decompressing and testing, like
//! upstream `message.c`.
//!
//! Like upstream, the name of each file is shown before it is processed if standard error is
//! a terminal, where the progress indicator then shows the progress of the file every second
//! while it is processed, and once a file has been processed, its final statistics are shown:
//! in the columns of the progress indicator on a terminal, and otherwise on a line of their
//! own after the name of the file. If processing fails after data has been processed, the
//! statistics so far are shown before each line of the error and again after it.
//!
//! Like upstream, the progress of the file being processed is also shown once each time
//! `SIGINFO`, `SIGUSR1` or `SIGALRM` requests it, even without `--verbose` (see
//! [`FileProgress::update`]).

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::{Duration, Instant};

use xz_core::config::StreamSummary;
use xz_core::pipeline::FailedCoder;

use crate::config::{CliConfig, OperationMode};
use crate::signals;
use crate::utils::bytes::{format_size, format_size_in_mib};
use crate::utils::nonprint::mask_nonprint;
use crate::utils::numeric::format_fixed;

/// Name of standard input in the messages.
const STDIN_NAME: &str = "(stdin)";

/// Number of milliseconds after which the progress indicator on a terminal is updated, like
/// upstream does with `alarm(1)`.
const UPDATE_INTERVAL_MILLIS: u64 = 1000;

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

    /// Records whether the name of the file whose progress is `progress` has been shown,
    /// like upstream `first_filename_printed`, once the file has been processed, as its name
    /// may be shown while it is processed (see [`FileProgress::update`]).
    pub(crate) fn end_file(&mut self, progress: &FileProgress) {
        self.first_filename_printed |= progress.header_shown;
    }
}

/// A message that shows the progress of a file while it is processed (see
/// [`FileProgress::update`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProgressUpdate {
    /// The name of the file to show first on a line of its own, if it hasn't been shown.
    pub(crate) header: Option<String>,
    /// The progress in the columns of the progress indicator, ending with a carriage return.
    pub(crate) line: String,
    /// Whether the line is left unterminated on the terminal, which the next message of the
    /// progress indicator replaces, rather than ended with a newline.
    pub(crate) unterminated: bool,
}

/// The progress of processing one file, started by [`ProgressIndicator::start_file`].
pub(crate) struct FileProgress {
    /// Masked name of the file.
    name: String,
    /// The name of the file and its number among the files, which is shown on a line of its
    /// own, or `None` if it is never shown.
    header: Option<String>,
    /// Whether the name of another file has been shown already, in which case an empty line
    /// precedes the name of this one, like upstream `first_filename_printed`.
    separated: bool,
    /// Whether the name of the file has been shown, like upstream `current_filename_printed`.
    header_shown: bool,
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
    /// The time during which the process had been stopped when processing the data started
    /// (see [`signals::stopped_time`]).
    stopped_before: Duration,
    /// The number of milliseconds after the start of processing, including the time during
    /// which the process has been stopped, after which the progress indicator on a terminal is
    /// updated next, or `None` if it isn't updated automatically.
    next_update: Option<u64>,
    /// Whether the progress has been shown on the terminal without ending the line, like
    /// upstream `progress_active`.
    active: bool,
    /// The position at which processing has stopped, once it has failed.
    failed: Option<StreamSummary>,
    /// The coder of processing that has failed (see [`Self::record_failed_coder`]).
    coder: Option<Box<dyn FailedCoder>>,
}

impl FileProgress {
    /// Returns the progress of a file that is never shown.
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

    /// Records that processing the data of the input, whose size is `in_size` or zero if it
    /// isn't known, starts now, like upstream `message_progress_start()`.
    ///
    /// Like upstream, the progress indicator on a terminal is first updated after a second,
    /// and a request to show the progress that hasn't been taken yet is discarded then.
    pub(crate) fn start(&mut self, in_size: u64) {
        self.expected_in_size = in_size;
        self.start = Some(Instant::now());
        self.stopped_before = signals::stopped_time();
        if self.automatic {
            signals::discard_progress_request();
            self.next_update = Some(UPDATE_INTERVAL_MILLIS);
        }
    }

    /// Returns the name of the file to show on a line of its own if it hasn't been shown
    /// yet, like upstream `print_filename()`, and records that it has been shown.
    fn take_header(&mut self) -> Option<String> {
        if self.header_shown {
            return None;
        }
        let header = self.header.as_deref()?;
        self.header_shown = true;
        // An empty line separates the files.
        Some(if self.separated {
            format!("\n{header}")
        } else {
            header.to_string()
        })
    }

    /// Returns the message that shows the progress once `position` has been processed while
    /// the data is processed, if it is shown now, like upstream `message_progress_update()`
    /// shows it after each step of the coder: once each time a signal has requested it (see
    /// [`signals::take_progress_request`]), and with `--verbose` on a terminal, a second after
    /// processing has started or the progress has last been shown. Nothing is shown if
    /// processing the data hasn't started.
    ///
    /// Like upstream, the progress requested by a signal is shown also without `--verbose`.
    /// The name of the file comes first, unless it has been shown already or standard input
    /// is the only input. The sizes are shown in MiB or larger units. With `--verbose` on a
    /// terminal, the line is left unterminated, so that the next message of the progress
    /// indicator replaces it, and the statistics then precede the next message (see
    /// [`Self::interim_statistics`]).
    pub(crate) fn update(&mut self, position: StreamSummary) -> Option<ProgressUpdate> {
        let start = self.start?;
        // Like the timer of upstream `alarm(1)`, which runs on while the process is stopped,
        // the time after which an update is due includes the time the process is stopped.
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

    /// Returns the message of [`Self::update`] once `position` has been processed in
    /// `elapsed` milliseconds.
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

    /// Returns the compressed and the uncompressed size once `position` has been processed.
    fn sizes(&self, position: StreamSummary) -> (u64, u64) {
        if self.compress {
            (position.bytes_written, position.bytes_read)
        } else {
            (position.bytes_read, position.bytes_written)
        }
    }

    /// Returns the number of milliseconds since `start`, leaving out the time during which
    /// the process has been stopped by `SIGTSTP` like upstream `mytime_get_elapsed()`.
    fn elapsed_millis(&self, start: Instant) -> u64 {
        let stopped = signals::stopped_time().saturating_sub(self.stopped_before);
        millis(start.elapsed().saturating_sub(stopped))
    }

    /// Records that processing the data has ended once `position` has been processed,
    /// successfully if `finished`, like upstream `message_progress_end()`.
    ///
    /// `position` holds the input processed by the coder and the output it produced. See
    /// [`Self::statistics`] for when nothing is shown.
    ///
    /// # Returns
    ///
    /// The final statistics to show right away if processing has finished. Otherwise
    /// `position` is kept for [`Self::failure_statistics`], as the statistics are shown
    /// before each line of the error that ended processing, if it is reported, and again
    /// after it.
    pub(crate) fn finish(&mut self, position: StreamSummary, finished: bool) -> Option<String> {
        if finished {
            return self.statistics(position, true);
        }
        self.failed = Some(position);
        None
    }

    /// Records the coder of processing that is failing, whose position
    /// [`Self::failure_statistics`] then shows instead of the one recorded by
    /// [`Self::finish`].
    pub(crate) fn record_failed_coder(&mut self, coder: Box<dyn FailedCoder>) {
        self.coder = Some(coder);
    }

    /// Returns the statistics once `position` has been processed that upstream shows before a
    /// message while the data is processed, like `progress_flush(false)`, if any are shown
    /// (see [`Self::statistics`]).
    pub(crate) fn interim_statistics(&mut self, position: StreamSummary) -> Option<String> {
        self.statistics(position, false)
    }

    /// Returns the statistics of processing that has failed (see [`Self::finish`]) to show
    /// now, if any are shown.
    ///
    /// Like upstream, which calls `lzma_get_progress()` each time it shows them, the position
    /// is that of the coder, if it has been recorded (see [`Self::record_failed_coder`]),
    /// which the threads of the multi-threaded coders can still advance. As after the first
    /// statistics nothing is left on the terminal, they are shown again only if both input
    /// has been consumed and output produced (see [`Self::statistics`]).
    pub(crate) fn failure_statistics(&mut self) -> Option<String> {
        let recorded = self.failed?;
        let position = self
            .coder
            .as_mut()
            .map_or(recorded, |coder| coder.position());
        self.statistics(position, false)
    }

    /// Returns the statistics of processing the data once `position` has been processed,
    /// like upstream `progress_flush()` shows them once processing has `finished`, or
    /// before and after the error that ends it otherwise.
    ///
    /// Nothing is shown unless the progress indicator is enabled and processing the data
    /// has started, nor if it has failed before both input has been consumed and output
    /// produced, unless the progress has been left on the terminal (see [`Self::update`]),
    /// whose line this ends.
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

/// Returns the columns of the progress indicator, like upstream prints them with
/// `"\r %*s %*s   %*s %10s   %10s"`.
fn columns(percentage: &str, sizes: &str, speed: &str, time: &str, remaining: &str) -> String {
    format!("\r {percentage:>6} {sizes:>35}   {speed:>9} {time:>10}   {remaining:>10}")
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
    Some(format!("{} %", format_fixed(percentage, 1)))
}

/// Returns the compressed and uncompressed sizes and the compression ratio like upstream
/// `progress_sizes()`, which shows the sizes in MiB or larger units unless they are the
/// `final_sizes` of the statistics.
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
    Some(format!(
        "{} {}iB/s",
        format_fixed(speed, precision),
        UNITS[unit]
    ))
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

    /// Moves the start of processing of `progress` back by `millis` milliseconds, as if it
    /// had been processing the data for that long.
    fn advance(progress: &mut FileProgress, millis: u64) {
        let start = progress.start.unwrap();
        progress.start = Some(start.checked_sub(Duration::from_millis(millis)).unwrap());
    }

    /// A coder whose position advances each time it is asked for, like that of the
    /// multi-threaded coders, whose threads go on after processing has failed.
    struct AdvancingCoder(Vec<StreamSummary>);

    impl FailedCoder for AdvancingCoder {
        fn position(&mut self) -> StreamSummary {
            self.0.remove(0)
        }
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

    /// Test that, like upstream, the statistics after a failure are shown only if both input
    /// has been consumed and output produced, and that a ratio above 9.999 or without output
    /// is shown as `> 9.999`.
    #[test]
    fn statistics_without_output_like_upstream() {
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

    /// Test that the final statistics are returned once processing has finished, and that
    /// once it has failed, the statistics at the position at which it has stopped are shown
    /// each time they are asked for, like upstream shows them before each line of the error
    /// and after it.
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

    /// Test that, like upstream, which calls `lzma_get_progress()` each time it shows the
    /// statistics of processing that has failed, they show the position of the coder each
    /// time, which the threads of the multi-threaded decoder can have advanced since
    /// processing stopped, e.g. while xz waited for input when a signal aborted reading it.
    #[test]
    fn failure_statistics_show_position_of_coder_like_upstream() {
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

    /// Test that the final statistics are shown in the columns of the progress indicator
    /// like upstream when standard error is a terminal.
    #[test]
    fn final_statistics_on_terminal_like_upstream() {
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

    /// Test that the progress requested by a signal is shown like upstream
    /// `message_progress_update()` shows it without `--verbose` or when standard error isn't
    /// a terminal: after the name of the file, unless it has been shown already, with the
    /// sizes in MiB, on a line of its own.
    #[test]
    fn update_like_upstream() {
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

        // The name is shown only once, and nothing is left on the terminal, so the
        // statistics before an error are shown only if data has been both consumed and
        // produced.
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

    /// Test that, like upstream, the progress requested by a signal is left unterminated on
    /// a terminal with `--verbose`, after which the statistics before the next message end
    /// the line, even if no output has been produced yet.
    #[test]
    fn update_on_terminal_like_upstream() {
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

    /// Test that, like upstream, the progress indicator on a terminal is updated a second
    /// after processing has started and then a second after each update, and that it isn't
    /// updated automatically otherwise. Half a second is left between the times at which the
    /// progress is checked and those at which it is due.
    #[test]
    fn automatic_updates_like_upstream() {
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

    /// Test that, like upstream, an empty line separates the name of a file shown while it is
    /// processed from the name of a file shown before it.
    #[test]
    fn file_name_shown_on_request_like_upstream() {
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
