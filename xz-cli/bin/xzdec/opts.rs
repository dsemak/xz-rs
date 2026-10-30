//! Command line options of the xzdec and lzmadec utilities.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process;

use xz_cli::{
    format_option_error, parse_xzdec_args, write_stdout, CliConfig, Error, IoErrorNoCode,
    OperationMode, XzdecCommand,
};
use xz_core::config::DecodeMode;
use xz_core::LiblzmaVersion;

/// A small decompressor built from the code of `xzdec`, which decompresses one file format.
///
/// Like upstream, which builds `lzmadec` from the source of `xzdec`, the programs differ
/// only in the file format and in the texts naming it.
pub struct Tool {
    /// Name of the program in its version, and in its messages if the arguments of the
    /// process lack it
    pub name: &'static str,
    /// The only file format that is decompressed
    pub format: DecodeMode,
    /// Name of the file format in the help text, which is also its filename suffix
    pub format_name: &'static str,
}

/// Command line options of a small decompressor (see [`Tool`])
#[derive(Debug)]
pub struct XzDecOpts {
    /// Files to decompress
    files: Vec<PathBuf>,
    /// Number of `-q`, the second of which suppresses errors
    pub quiet: u8,
}

impl XzDecOpts {
    /// Parses the arguments of the process as the options of `tool` named `program` in
    /// messages, like upstream, printing the help text or the version, or reporting an invalid
    /// option, and exiting if they ask for it.
    pub fn parse_for(tool: &Tool, program: &str) -> Self {
        let args = parse_xzdec_args(program);
        let text = match args.command {
            XzdecCommand::Decompress(files) => {
                return Self {
                    files,
                    quiet: args.quiet,
                }
            }
            XzdecCommand::Help => help(tool, program),
            XzdecCommand::Version => version(tool),
        };
        print_and_exit(program, &text, args.quiet)
    }

    /// Build CLI configuration from the parsed options for decompressing `format`
    pub fn config(&self, format: DecodeMode) -> CliConfig {
        CliConfig {
            mode: OperationMode::Cat,
            force: false,
            keep: true,
            stdout: true,
            verbose: false,
            very_verbose: false,
            quiet: self.quiet,
            // Upstream xzdec has no warnings; main() reports those of the shared pipeline the
            // way upstream does.
            no_warn: false,
            level: None,
            threads: None,
            force_mt: false,
            compression_memory_limit: None,
            // Like upstream, the memory usage is not limited.
            memory_limit: None,
            mt_memory_limit: None,
            extreme: false,
            // Like upstream, only one format is decompressed.
            format,
            check: xz_core::options::IntegrityCheck::Crc64,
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
            // Always writes to stdout; sparse output and synchronizing are not applicable.
            sparse: false,
            synchronous: false,
            // Unlike xz, upstream xzdec reads compressed data from a terminal too.
            refuse_terminal: false,
            // Like upstream, the format is recognized by the decoder, which reports input too
            // short to hold an `.xz` stream header as truncated and accepts every `.lzma`
            // header that it can decode.
            leave_format_to_decoder: true,
        }
    }

    /// Files supplied on the command line
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}

/// Returns the text of `--help` of `tool` named `program`, like that of upstream without the
/// addresses for reporting bugs and of the home page of XZ Utils, which `xz --help` omits too.
fn help(tool: &Tool, program: &str) -> String {
    format!(
        "Usage: {program} [OPTION]... [FILE]...\n\
         Decompress files in the .{} format to standard output.\n\
         \n  \
         -d, --decompress   (ignored, only decompression is supported)\n  \
         -k, --keep         (ignored, files are never deleted)\n  \
         -c, --stdout       (ignored, output is always written to standard output)\n  \
         -q, --quiet        specify *twice* to suppress errors\n  \
         -Q, --no-warn      (ignored, the exit status 2 is never used)\n  \
         -h, --help         display this help and exit\n  \
         -V, --version      display the version number and exit\n\
         \n\
         With no FILE, or when FILE is -, read standard input.\n",
        tool.format_name
    )
}

/// Returns the text of `--version` of `tool`: the versions of this implementation and of
/// liblzma, like `xz --version`.
fn version(tool: &Tool) -> String {
    format!(
        "{} (xz-rs) {}\nliblzma {LiblzmaVersion}\n",
        tool.name,
        env!("CARGO_PKG_VERSION")
    )
}

/// Prints `text` to stdout and exits `program` with status 0, or with status 1 if writing
/// fails, which is reported unless the quiet level `quiet` suppresses errors, like upstream
/// `tuklib_exit()`.
///
/// Unlike `tuklib_exit()`, which also closes stdout and stderr, an error that only closing
/// them would report is not detected, since the standard library never closes them.
fn print_and_exit(program: &str, text: &str, quiet: u8) -> ! {
    let Err(source) = write_stdout(text.as_bytes()) else {
        process::exit(0);
    };
    if quiet < 2 {
        let error = Error::WriteOutput {
            source: IoErrorNoCode::new(source),
        };
        eprintln!("{}", format_option_error(program, &error));
    }
    process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the options to decompress `files` after `quiet` times `-q`.
    fn opts(files: &[&str], quiet: u8) -> XzDecOpts {
        XzDecOpts {
            files: files.iter().map(PathBuf::from).collect(),
            quiet,
        }
    }

    /// Test that the files are decompressed to stdout without a memory usage limit, which
    /// upstream xzdec doesn't support.
    #[test]
    fn config_sets_cat_mode_and_stdout() {
        let config = opts(&["input.xz"], 0).config(DecodeMode::Xz);
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert!(config.keep);
        assert!(!config.verbose);
        assert_eq!(config.memory_limit, None);
        // Like upstream xzdec, compressed data is read from a terminal too.
        assert!(!config.refuse_terminal);
        assert!(config.leave_format_to_decoder);
        assert_eq!(config.format, DecodeMode::Xz);
    }

    /// Test that only the format of the tool is decompressed, like upstream `lzmadec`
    #[test]
    fn config_uses_format_of_tool() {
        let config = opts(&["input.lzma"], 0).config(DecodeMode::Lzma);
        assert_eq!(config.format, DecodeMode::Lzma);
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.leave_format_to_decoder);
    }

    /// Test that the quiet level is that of the options
    #[test]
    fn config_uses_quiet_level() {
        assert_eq!(opts(&[], 2).config(DecodeMode::Xz).quiet, 2);
    }

    /// Test that, like upstream, the help text names the program as invoked and the format of
    /// the tool, and the version names the tool.
    #[test]
    fn help_and_version_name_tool() {
        let tool = Tool {
            name: "lzmadec",
            format: DecodeMode::Lzma,
            format_name: "lzma",
        };
        let text = help(&tool, "./lz");
        assert!(text.starts_with(
            "Usage: ./lz [OPTION]... [FILE]...\n\
             Decompress files in the .lzma format to standard output.\n\n"
        ));
        assert!(text.ends_with("\n\nWith no FILE, or when FILE is -, read standard input.\n"));
        assert_eq!(
            version(&tool),
            format!(
                "lzmadec (xz-rs) {}\nliblzma {LiblzmaVersion}\n",
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}
