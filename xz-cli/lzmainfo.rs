//! Program of `lzmainfo`, which shows the information stored in the headers of `.lzma` files.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::process;

use xz_core::{BackendError, Lzma1Properties, LZMA_ALONE_HEADER_SIZE};

use crate::error::IoErrorNoCode;
use crate::io::write_stdout;
use crate::signals::restore_default_sigpipe;
use crate::utils::getopt::{self, Arg, HasArg, LongOption, Parser};
use crate::utils::nonprint::{init_locale, mask_nonprint};
use crate::utils::progname::progname;

/// Name of the program if the arguments of the process lack it.
const PROGRAM_NAME: &str = "lzmainfo";

/// Name of standard input in the messages.
const STDIN_NAME: &str = "(stdin)";

/// The options of `lzmainfo`, which has only long ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    /// `--help`
    Help,
    /// `--version`
    Version,
}

/// The long options of `lzmainfo`, like those of upstream.
const LONG_OPTIONS: &[LongOption<Opt>] = &[
    LongOption {
        name: "help",
        has_arg: HasArg::No,
        id: Opt::Help,
    },
    LongOption {
        name: "version",
        has_arg: HasArg::No,
        id: Opt::Version,
    },
];

/// Runs `lzmainfo` with the command line arguments and the environment of this process, like
/// upstream `lzmainfo`, and exits with status 1 if it fails.
///
/// For each `.lzma` file, and for standard input if no file or `-` is given, the uncompressed
/// size and the LZMA1 options stored in its header are printed. Like upstream, the output is
/// surrounded by empty lines only when files are given, and the name of the file is printed
/// before its information only for files other than standard input.
pub fn lzmainfo_main() {
    // Like upstream, the locale is selected first, which decides what is masked in messages.
    init_locale();
    // Like upstream, the messages are prefixed with the name the program is invoked with.
    let name = progname(PROGRAM_NAME);
    let program = name.as_str();
    // Like upstream, signals are not handled, so a closed pipe on stdout terminates lzmainfo.
    restore_default_sigpipe();

    let args = std::env::args_os().skip(1).collect();
    let stop_at_operand = std::env::var_os("POSIXLY_CORRECT").is_some();
    let mut out = Output::new();
    let files = match parse_args(args, stop_at_operand) {
        Ok(Command::Show(files)) => files,
        Ok(Command::Help) => {
            out.print(&help(program));
            out.finish(program, true);
        }
        Ok(Command::Version) => {
            out.print(&version());
            out.finish(program, true);
        }
        Err(error) => {
            // Like `getopt_long()`, the names in the message are printed as given, even if
            // they aren't valid UTF-8, after the name it uses for the program. A failure to
            // report the error can't be reported.
            let message = [
                &getopt::program_name(program),
                b": ".as_slice(),
                &error.message(),
                b"\n",
            ]
            .concat();
            let _ = io::stderr().write_all(&message);
            process::exit(1);
        }
    };

    let mut succeeded = true;
    if files.is_empty() {
        succeeded &= show_stdin(program, &mut out);
    } else {
        out.print("\n");
        for file in &files {
            if file == "-" {
                succeeded &= show_stdin(program, &mut out);
                continue;
            }
            match File::open(file) {
                Ok(mut input) => {
                    succeeded &= show(program, &mut input, Some(file), &mut out);
                    out.print("\n");
                }
                Err(err) => {
                    report_error(program, file, IoErrorNoCode::new(err));
                    succeeded = false;
                }
            }
        }
    }
    out.finish(program, succeeded);
}

/// What the command line of `lzmainfo` asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    /// Show the information of the files, or of standard input if there are none
    Show(Vec<OsString>),
    /// Print the help text
    Help,
    /// Print the version
    Version,
}

/// Parses the arguments `args` of `lzmainfo` like `getopt_long()`, where the options end at
/// the first operand if `stop_at_operand` is `true`.
///
/// Like upstream, the first `--help` or `--version` is acted upon without parsing the rest.
///
/// # Errors
///
/// Returns the first invalid use of options.
fn parse_args(args: Vec<OsString>, stop_at_operand: bool) -> Result<Command, getopt::Error> {
    let mut files = Vec::new();
    for arg in Parser::new(&[], LONG_OPTIONS, args, stop_at_operand) {
        match arg? {
            Arg::Option(Opt::Help, _) => return Ok(Command::Help),
            Arg::Option(Opt::Version, _) => return Ok(Command::Version),
            Arg::Operand(file) => files.push(file),
        }
    }
    Ok(Command::Show(files))
}

/// Returns the text of `--help` of the program `program`, like that of upstream without the
/// addresses for reporting bugs and of the home page of XZ Utils, which `xz --help` omits too.
fn help(program: &str) -> String {
    format!(
        "Usage: {program} [--help] [--version] [FILE]...\n\
         Show information stored in the .lzma file header.\n\
         With no FILE, or when FILE is -, read standard input.\n"
    )
}

/// Returns the text of `--version`.
fn version() -> String {
    format!("{PROGRAM_NAME} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"))
}

/// Shows the information of standard input, like [`show`].
fn show_stdin(program: &str, out: &mut Output) -> bool {
    show(program, &mut io::stdin(), None, out)
}

/// Shows the information stored in the header of the `.lzma` file `input` named `name`, or
/// of standard input if `name` is `None`, or reports why it can't be shown.
///
/// Returns `true` if the information has been shown.
fn show(program: &str, input: &mut impl Read, name: Option<&OsStr>, out: &mut Output) -> bool {
    let display_name = name.unwrap_or(OsStr::new(STDIN_NAME));
    let mut header = [0_u8; LZMA_ALONE_HEADER_SIZE];
    match read_header(input, &mut header) {
        Ok(true) => {}
        Ok(false) => {
            report_error(
                program,
                display_name,
                "File is too small to be a .lzma file",
            );
            return false;
        }
        Err(err) => {
            report_error(program, display_name, IoErrorNoCode::new(err));
            return false;
        }
    }

    let [p0, p1, p2, p3, p4, size @ ..] = header;
    let props = match Lzma1Properties::decode(&[p0, p1, p2, p3, p4]) {
        Ok(props) => props,
        Err(BackendError::OptionsError) => {
            report_error(program, display_name, "Not a .lzma file");
            return false;
        }
        Err(BackendError::MemError) => {
            eprintln!("{program}: {}", IoErrorNoCode::new(out_of_memory()));
            out.finish(program, false);
        }
        Err(_) => {
            eprintln!("{program}: Internal error (bug)");
            out.finish(program, false);
        }
    };
    let uncompressed_size = u64::from_le_bytes(size);

    if let Some(name) = name {
        out.print(&format!("{}\n", mask_nonprint(name)));
    }
    out.print(&info(uncompressed_size, &props));
    true
}

/// Returns the information of an `.lzma` file whose header stores the uncompressed size
/// `uncompressed_size`, or `u64::MAX` if it is unknown, and the LZMA1 options `props`.
///
/// Like upstream, which keeps the output of LZMA Utils for scripts that parse it, the sizes
/// are in MB that are MiB, rounded to the nearest, and the dictionary size is shown as the
/// power of two that it rounds down to.
fn info(uncompressed_size: u64, props: &Lzma1Properties) -> String {
    let uncompressed = if uncompressed_size == u64::MAX {
        "Unknown".to_owned()
    } else {
        format!(
            "{} MB ({uncompressed_size} bytes)",
            (uncompressed_size / 1024 + 512) / 1024
        )
    };
    format!(
        "Uncompressed size:             {uncompressed}\n\
         Dictionary size:               {} MB (2^{} bytes)\n\
         Literal context bits (lc):     {}\n\
         Literal pos bits (lp):         {}\n\
         Number of pos bits (pb):       {}\n",
        (props.dict_size / 1024 + 512) / 1024,
        props.dict_size.checked_ilog2().unwrap_or(0),
        props.lc,
        props.lp,
        props.pb,
    )
}

/// Reads the header of an `.lzma` file from `input` into `header`.
///
/// Returns `false` if `input` ends before the header does. Reads interrupted by a signal are
/// retried.
///
/// # Errors
///
/// Returns an error if reading from `input` fails.
fn read_header(input: &mut impl Read, header: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < header.len() {
        match input.read(&mut header[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

/// Returns the error that memory allocation fails with, which upstream reports with
/// `strerror(ENOMEM)`.
fn out_of_memory() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::ENOMEM)
    }
    // Elsewhere, raw OS error codes are not errno values, so the text of the C library of
    // Windows is spelled out.
    #[cfg(not(unix))]
    {
        io::Error::other("Not enough space")
    }
}

/// Reports the error `error` of the file `name` of the program `program`.
fn report_error(program: &str, name: &OsStr, error: impl std::fmt::Display) {
    eprintln!("{program}: {}: {error}", mask_nonprint(name));
}

/// Standard output, buffered like that of the C library that upstream writes to: by lines on
/// a terminal, and otherwise in blocks of the size that the C library chooses for the file,
/// which are written once they are full, so that the output is interleaved with the error
/// messages like that of upstream.
///
/// Like with the C library, nothing more is written once writing has failed, which is
/// reported when the program exits (see [`Output::finish`]).
struct Output {
    /// Output not written yet
    buffer: Vec<u8>,
    /// Whether the output is written as soon as it is printed
    line_buffered: bool,
    /// Size of the blocks in which the output is written if it isn't line buffered
    block_size: usize,
    /// The error that writing failed with, if it has
    error: Option<io::Error>,
}

impl Output {
    /// Creates the buffered standard output.
    fn new() -> Self {
        Self {
            buffer: Vec::new(),
            line_buffered: io::stdout().is_terminal(),
            block_size: stdout_buffer_size(),
            error: None,
        }
    }

    /// Prints `text`, which ends with a newline.
    fn print(&mut self, text: &str) {
        if self.error.is_some() {
            return;
        }
        self.buffer.extend_from_slice(text.as_bytes());
        if self.line_buffered {
            self.flush();
            return;
        }
        // Like the C library, only full blocks are written until the program exits.
        while self.error.is_none() && self.buffer.len() >= self.block_size {
            let rest = self.buffer.split_off(self.block_size);
            self.flush();
            self.buffer = rest;
        }
    }

    /// Writes the buffered output.
    fn flush(&mut self) {
        if let Err(err) = write_stdout(&self.buffer) {
            self.error = Some(err);
        }
        self.buffer.clear();
    }

    /// Writes the buffered output and exits the program `program` with status 0 if
    /// `succeeded` is `true` and the output has been written, or else with status 1.
    ///
    /// Like upstream `tuklib_exit()`, a failure to write is reported only if the program
    /// has succeeded otherwise.
    fn finish(&mut self, program: &str, succeeded: bool) -> ! {
        if self.error.is_none() && !self.buffer.is_empty() {
            self.flush();
        }
        if !succeeded {
            process::exit(1);
        }
        if let Some(err) = self.error.take() {
            eprintln!(
                "{program}: Writing to standard output failed: {}",
                IoErrorNoCode::new(err)
            );
            process::exit(1);
        }
        process::exit(0);
    }
}

/// Returns the size of the buffer that the C library would use for standard output if it
/// isn't a terminal.
///
/// Like glibc, the preferred block size of the file is used if it is smaller than `BUFSIZ`;
/// musl always uses `BUFSIZ`, and the other C libraries use the preferred block size if
/// there is one.
#[cfg(unix)]
fn stdout_buffer_size() -> usize {
    let default = libc::BUFSIZ as usize;
    if cfg!(target_env = "musl") {
        return default;
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is valid for writes of a `struct stat`, which `fstat()` initializes if
    // it succeeds.
    if unsafe { libc::fstat(libc::STDOUT_FILENO, stat.as_mut_ptr()) } != 0 {
        return default;
    }
    // SAFETY: `fstat()` has succeeded.
    let block_size = unsafe { stat.assume_init() }.st_blksize;
    match usize::try_from(block_size) {
        Ok(size) if size > 0 && !(cfg!(target_env = "gnu") && size >= default) => size,
        _ => default,
    }
}

/// Returns the size of the buffer of standard output of the C library of Windows.
#[cfg(not(unix))]
fn stdout_buffer_size() -> usize {
    4096
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the command that the arguments `args` ask for.
    fn parse(args: &[&str], stop_at_operand: bool) -> Result<Command, getopt::Error> {
        parse_args(args.iter().map(OsString::from).collect(), stop_at_operand)
    }

    /// Returns the operands `files` as the command to show their information.
    fn show_files(files: &[&str]) -> Command {
        Command::Show(files.iter().map(OsString::from).collect())
    }

    /// Test that the long options may be abbreviated and that the first of them wins.
    #[test]
    fn first_help_or_version_wins() {
        assert_eq!(parse(&["--he"], false), Ok(Command::Help));
        assert_eq!(parse(&["--v", "--help"], false), Ok(Command::Version));
        assert_eq!(parse(&["a", "--help", "--bogus"], false), Ok(Command::Help));
    }

    /// Test that there are no short options and that `-` is an operand.
    #[test]
    fn short_options_are_invalid() {
        assert_eq!(
            parse(&["-V"], false),
            Err(getopt::Error::InvalidShort(b'V'))
        );
        assert_eq!(
            parse(&["-", "--", "-h"], false),
            Ok(show_files(&["-", "-h"]))
        );
        assert_eq!(
            parse(&["--version=1"], false),
            Err(getopt::Error::ArgumentNotAllowed {
                given: b"version".to_vec(),
                name: "version",
            })
        );
    }

    /// Test that like with `POSIXLY_CORRECT`, the options may end at the first operand.
    #[test]
    fn options_may_end_at_first_operand() {
        assert_eq!(
            parse(&["a", "--help"], true),
            Ok(show_files(&["a", "--help"]))
        );
        assert_eq!(parse(&[], false), Ok(show_files(&[])));
    }

    /// Test that the sizes are rounded to the nearest MiB and that the dictionary size is
    /// shown as the power of two it rounds down to, like upstream.
    #[test]
    fn info_rounds_sizes_like_upstream() {
        let props = Lzma1Properties {
            dict_size: 3 << 20,
            lc: 3,
            lp: 0,
            pb: 2,
        };
        assert_eq!(
            info(526_336, &props),
            "Uncompressed size:             1 MB (526336 bytes)\n\
             Dictionary size:               3 MB (2^21 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n"
        );
        let props = Lzma1Properties {
            dict_size: 0,
            lc: 0,
            lp: 4,
            pb: 4,
        };
        assert_eq!(
            info(u64::MAX, &props),
            "Uncompressed size:             Unknown\n\
             Dictionary size:               0 MB (2^0 bytes)\n\
             Literal context bits (lc):     0\n\
             Literal pos bits (lp):         4\n\
             Number of pos bits (pb):       4\n"
        );
        assert!(info(u64::MAX - 1, &props).starts_with(
            "Uncompressed size:             17592186044416 MB (18446744073709551614 bytes)\n"
        ));
    }

    /// Test that the header is read up to its end, and that a shorter input is reported.
    #[test]
    fn read_header_needs_whole_header() {
        let mut header = [0_u8; LZMA_ALONE_HEADER_SIZE];
        let mut input = io::Cursor::new([7_u8; LZMA_ALONE_HEADER_SIZE + 1]);
        assert!(read_header(&mut input, &mut header).unwrap());
        assert_eq!(header, [7; LZMA_ALONE_HEADER_SIZE]);
        assert_eq!(input.position(), LZMA_ALONE_HEADER_SIZE as u64);

        let mut input = io::Cursor::new([7_u8; LZMA_ALONE_HEADER_SIZE - 1]);
        assert!(!read_header(&mut input, &mut header).unwrap());
    }
}
