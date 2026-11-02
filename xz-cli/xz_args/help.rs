//! Texts that the options of `xz` print before exiting: the help, the version and the
//! memory usage limits.
//!
//! Deliberately unlike upstream, the help doesn't say where to report bugs or name the home
//! page of XZ Utils, which are for XZ Utils rather than this implementation, and the version
//! names this implementation (see [`version`]). The help and the version of `xzdec`,
//! `lzmadec`, `lzmainfo` and the scripts differ from upstream in the same way.

use xz_core::options::{default_mt_memlimit, total_ram};
use xz_core::{cpu_threads, LiblzmaVersion};

use crate::args::Limits;
use crate::utils::bytes::round_up_to_mib;
use crate::utils::numeric::format_int;

/// Text of `--help` after the usage line, like that of upstream `xz`, without the addresses
/// for reporting bugs and of the home page of XZ Utils.
const HELP: &str = r"Compress or decompress FILEs in the .xz format.

Mandatory arguments to long options are mandatory for short options too.

  -z, --compress      force compression
  -d, --decompress    force decompression
  -t, --test          test compressed file integrity
  -l, --list          list information about .xz files
  -k, --keep          keep (don't delete) input files
  -f, --force         force overwrite of output file and (de)compress links
  -c, --stdout        write to standard output and don't delete input files
  -0 ... -9           compression preset; default is 6; take compressor *and*
                      decompressor memory usage into account before using 7-9!
  -e, --extreme       try to improve compression ratio by using more CPU time;
                      does not affect decompressor memory requirements
  -T, --threads=NUM   use at most NUM threads; the default is 0 which uses as
                      many threads as there are processor cores
  -q, --quiet         suppress warnings; specify twice to suppress errors too
  -v, --verbose       be verbose; specify twice for even more verbose
  -h, --help          display this short help and exit
  -H, --long-help     display the long help (lists also the advanced options)
  -V, --version       display the version number and exit

With no FILE, or when FILE is -, read standard input.
";

/// Text of `--long-help` after the usage line, like that of upstream `xz`, without the
/// addresses for reporting bugs and of the home page of XZ Utils.
const LONG_HELP: &str = r"Compress or decompress FILEs in the .xz format.

Mandatory arguments to long options are mandatory for short options too.

 Operation mode:

  -z, --compress      force compression
  -d, --decompress    force decompression
  -t, --test          test compressed file integrity
  -l, --list          list information about .xz files

 Operation modifiers:

  -k, --keep          keep (don't delete) input files
  -f, --force         force overwrite of output file and (de)compress links
  -c, --stdout        write to standard output and don't delete input files
      --no-sync       don't synchronize the output file to the storage device
                      before removing the input file
      --single-stream decompress only the first stream, and silently ignore
                      possible remaining input data
      --no-sparse     do not create sparse files when decompressing
  -S, --suffix=.SUF   use the suffix '.SUF' on compressed files
      --files[=FILE]  read filenames to process from FILE; if FILE is omitted,
                      filenames are read from the standard input; filenames
                      must be terminated with the newline character
      --files0[=FILE] like --files but use the null character as terminator

 Basic file format and compression options:

  -F, --format=FORMAT file format to encode or decode; possible values are
                      'auto' (default), 'xz', 'lzma', 'lzip', and 'raw'
  -C, --check=NAME    integrity check type: 'none' (use with caution), 'crc32',
                      'crc64' (default), or 'sha256'
      --ignore-check  don't verify the integrity check when decompressing
  -0 ... -9           compression preset; default is 6; take compressor *and*
                      decompressor memory usage into account before using 7-9!
  -e, --extreme       try to improve compression ratio by using more CPU time;
                      does not affect decompressor memory requirements
  -T, --threads=NUM   use at most NUM threads; the default is 0 which uses as
                      many threads as there are processor cores
      --block-size=SIZE
                      start a new .xz block after every SIZE bytes of input;
                      use this to set the block size for threaded compression
      --block-list=BLOCKS
                      start a new .xz block after the given comma-separated
                      intervals of uncompressed data; optionally, specify a
                      filter chain number (0-9) followed by a ':' before the
                      uncompressed data size
      --flush-timeout=NUM
                      when compressing, if more than NUM milliseconds has
                      passed since the previous flush and reading more input
                      would block, all pending data is flushed out
      --memlimit-compress=LIMIT
      --memlimit-decompress=LIMIT
      --memlimit-mt-decompress=LIMIT
  -M, --memlimit=LIMIT
                      set memory usage limit for compression, decompression,
                      threaded decompression, or all of these; LIMIT is in
                      bytes, % of RAM, or 0 for defaults
      --no-adjust     if compression settings exceed the memory usage limit,
                      give an error instead of adjusting the settings downwards

 Custom filter chain for compression (an alternative to using presets):

  --filters=FILTERS   set the filter chain using the liblzma filter string
                      syntax; use --filters-help for more information
  --filters1=FILTERS ... --filters9=FILTERS
                      set additional filter chains using the liblzma filter
                      string syntax to use with --block-list
  --filters-help      display more information about the liblzma filter string
                      syntax and exit

  --lzma1[=OPTS]
  --lzma2[=OPTS]      LZMA1 or LZMA2; OPTS is a comma-separated list of zero or
                      more of the following options (valid values; default):
                        preset=PRE  reset options to a preset (0-9[e])
                        dict=NUM    dictionary size (4KiB - 1536MiB; 8MiB)
                        lc=NUM      number of literal context bits (0-4; 3)
                        lp=NUM      number of literal position bits (0-4; 0)
                        pb=NUM      number of position bits (0-4; 2)
                        mode=MODE   compression mode (fast, normal; normal)
                        nice=NUM    nice length of a match (2-273; 64)
                        mf=NAME     match finder (hc3, hc4, bt2, bt3, bt4; bt4)
                        depth=NUM   maximum search depth; 0=automatic (default)

  --x86[=OPTS]        x86 BCJ filter (32-bit and 64-bit)
  --arm[=OPTS]        ARM BCJ filter
  --armthumb[=OPTS]   ARM-Thumb BCJ filter
  --arm64[=OPTS]      ARM64 BCJ filter
  --powerpc[=OPTS]    PowerPC BCJ filter (big endian only)
  --ia64[=OPTS]       IA-64 (Itanium) BCJ filter
  --sparc[=OPTS]      SPARC BCJ filter
  --riscv[=OPTS]      RISC-V BCJ filter
                      Valid OPTS for all BCJ filters:
                        start=NUM   start offset for conversions (default=0)

  --delta[=OPTS]      Delta filter; valid OPTS (valid values; default):
                        dist=NUM    distance between bytes being subtracted
                                    from each other (1-256; 1)

 Other options:

  -q, --quiet         suppress warnings; specify twice to suppress errors too
  -v, --verbose       be verbose; specify twice for even more verbose
  -Q, --no-warn       make warnings not affect the exit status
      --robot         use machine-parsable messages (useful for scripts)

      --info-memory   display the total amount of RAM and the currently active
                      memory usage limits, and exit
  -h, --help          display the short help (lists only the basic options)
  -H, --long-help     display this long help and exit
  -V, --version       display the version number and exit

With no FILE, or when FILE is -, read standard input.
";

/// Returns the text of `--help`, or of `--long-help` if `long` is `true`, of the program
/// `program`.
pub(super) fn help(program: &str, long: bool) -> String {
    let options = if long { LONG_HELP } else { HELP };
    format!("Usage: {program} [OPTION]... [FILE]...\n{options}")
}

/// Returns the text of `--version`: the versions of this implementation and of liblzma, or
/// if `robot` is `true`, the version numbers of upstream `xz` and of liblzma.
///
/// Upstream prints as its version number the `LZMA_VERSION` of the liblzma headers that it is
/// built with, which is its own version. This implementation follows the behaviour of the XZ
/// Utils release whose headers it is built with, so it prints their version number too, which
/// scripts that require a minimum version of `xz` compare like that of upstream.
///
/// Without `robot`, the first line deliberately names this implementation and its own version
/// number, `xz (xz-rs) VERSION`, where upstream prints `xz (XZ Utils) 5.8.4`.
pub(super) fn version(robot: bool) -> String {
    if robot {
        format!(
            "XZ_VERSION={}\nLIBLZMA_VERSION={}\n",
            LiblzmaVersion::HEADER_NUMBER,
            LiblzmaVersion::number()
        )
    } else {
        format!(
            "xz (xz-rs) {}\nliblzma {LiblzmaVersion}\n",
            env!("CARGO_PKG_VERSION")
        )
    }
}

/// Returns the text of `--info-memory` like upstream `xz` prints it: the amount of physical
/// memory, the number of processor threads and the memory usage limits `limits` set by the
/// options before `--info-memory`, or if `robot` is `true`, these numbers separated by tabs.
///
/// Like upstream, an unset limit is zero, the limit for multi-threaded decompression is at
/// most that for decompression, and the default for `-T0` is the default of multi-threaded
/// coding (see [`default_mt_memlimit`]).
pub(super) fn info_memory(limits: &Limits, robot: bool) -> String {
    let ram = total_ram();
    let threads = cpu_threads();
    let mt_default = default_mt_memlimit();
    let compress = limits.compress.unwrap_or(0);
    let decompress = limits.decompress.unwrap_or(0);
    let mt_decompress = match limits.mt_decompress {
        Some(0) | None => mt_default,
        Some(limit) => limit,
    };
    let mt_decompress = match decompress {
        0 => mt_decompress,
        decompress => mt_decompress.min(decompress),
    };
    if robot {
        return format!(
            "{ram}\t{compress}\t{decompress}\t{mt_decompress}\t{mt_default}\t{threads}\n"
        );
    }

    let labels = [
        "Amount of physical memory (RAM):",
        "Number of processor threads:",
        "Compression:",
        "Decompression:",
        "Multi-threaded decompression:",
        "Default for -T0:",
    ];
    let width = labels.iter().map(|label| label.len()).max().unwrap_or(0);
    let row = |label: &str, value: String| format!("  {label:<width$}  {value}\n");
    let size = |bytes: u64| match bytes {
        0 | u64::MAX => "Disabled".to_string(),
        bytes => format!(
            "{} MiB ({} B)",
            format_int(round_up_to_mib(bytes)),
            format_int(bytes)
        ),
    };

    let mut text = String::from("Hardware information:\n");
    text.push_str(&row(labels[0], size(ram)));
    text.push_str(&row(labels[1], threads.to_string()));
    text.push_str("\nMemory usage limits:\n");
    text.push_str(&row(labels[2], size(compress)));
    text.push_str(&row(labels[3], size(decompress)));
    text.push_str(&row(labels[4], size(mt_decompress)));
    text.push_str(&row(labels[5], size(mt_default)));
    text
}
