//! Command line options of the xzdec and lzmadec utilities.

use std::collections::BTreeMap;
use std::path::PathBuf;

use xz_cli::{
    exit_success, parse_xzdec_args, write_stdout, CliConfig, OperationMode, XzdecCommand,
};
use xz_pipeline::config::DecodeMode;
use xz_pipeline::LiblzmaVersion;

/// A small single-format decompressor: `xzdec` or `lzmadec`.
///
/// The two programs differ only in the format and the texts naming it.
pub struct Tool {
    /// Name shown by `--version`, and in messages when `argv[0]` is missing
    pub name: &'static str,
    /// The only format this program decodes
    pub format: DecodeMode,
    /// Format name in the help text, which is also the filename suffix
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
    /// Parses the process arguments for `tool`, using `program` in messages.
    ///
    /// Handles `--help`, `--version` and invalid options itself and exits.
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

    /// Builds the pipeline configuration for decompressing `format` to stdout.
    pub fn config(&self, format: DecodeMode) -> CliConfig {
        CliConfig {
            mode: OperationMode::Cat,
            force: false,
            keep: true,
            stdout: true,
            verbose: false,
            very_verbose: false,
            quiet: self.quiet,
            // xzdec has no warnings; `run` maps the pipeline's warnings to xzdec's diagnostics.
            no_warn: false,
            level: None,
            threads: None,
            force_mt: false,
            compression_memory_limit: None,
            memory_limit: None,
            mt_memory_limit: None,
            extreme: false,
            format,
            check: xz_pipeline::options::IntegrityCheck::Crc64,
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
            // Output always goes to stdout, where neither applies.
            sparse: false,
            synchronous: false,
            // Unlike xz, xzdec reads compressed data from a terminal too.
            refuse_terminal: false,
            // xzdec has no format sniffing: input too short for an `.xz` header is reported as
            // truncated, and any `.lzma` header the decoder accepts is accepted.
            leave_format_to_decoder: true,
        }
    }

    /// Files given on the command line.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}

/// Returns the `--help` text of `tool` invoked as `program`.
///
/// The bug-report and home page lines are left out on purpose, as in `xz --help`.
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

/// Returns the `--version` text of `tool`, in the same shape as `xz --version`.
///
/// The first line names xz-rs rather than XZ Utils on purpose.
fn version(tool: &Tool) -> String {
    format!(
        "{} (xz-rs) {}\nliblzma {LiblzmaVersion}\n",
        tool.name,
        env!("CARGO_PKG_VERSION")
    )
}

/// Prints `text` to stdout and exits with 0, or with 1 if the write fails.
///
/// The write error is reported unless `quiet` is 2 or more (see [`exit_success`]).
fn print_and_exit(program: &str, text: &str, quiet: u8) -> ! {
    exit_success(program, write_stdout(text.as_bytes()).err(), quiet < 2)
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

    /// Test that files are decompressed to stdout with no memory usage limit.
    #[test]
    fn config_sets_cat_mode_and_stdout() {
        let config = opts(&["input.xz"], 0).config(DecodeMode::Xz);
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert!(config.keep);
        assert!(!config.verbose);
        assert_eq!(config.memory_limit, None);
        assert!(!config.refuse_terminal);
        assert!(config.leave_format_to_decoder);
        assert_eq!(config.format, DecodeMode::Xz);
    }

    /// Test that only the tool's own format is decompressed.
    #[test]
    fn config_uses_format_of_tool() {
        let config = opts(&["input.lzma"], 0).config(DecodeMode::Lzma);
        assert_eq!(config.format, DecodeMode::Lzma);
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.leave_format_to_decoder);
    }

    /// Test that the quiet level is taken from the options.
    #[test]
    fn config_uses_quiet_level() {
        assert_eq!(opts(&[], 2).config(DecodeMode::Xz).quiet, 2);
    }

    /// Test that help names the program as invoked and the tool's format, and the version
    /// names the tool.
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
