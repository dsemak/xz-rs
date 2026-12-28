use std::num::NonZeroU64;

use xz_core::options::{Compression, FilterConfig, FilterOptions, LzmaOptions};

use super::*;
use crate::error::format_option_error;
use crate::BlockListEntry;

const MIB: u64 = 1 << 20;

/// Parses the command line arguments `args` of `invocation` with the environment variables
/// `env`.
fn parse_env(invocation: Invocation, args: &[&str], env: &[(&str, &str)]) -> Result<XzArgs, Exit> {
    let args = args.iter().map(OsString::from).collect();
    parse_args(invocation, invocation.program_name(), args, |name| {
        env.iter()
            .find(|(var, _)| *var == name)
            .map(|(_, value)| OsString::from(value))
    })
}

/// Parses the command line arguments `args` of `xz` without environment variables.
fn parse(args: &[&str]) -> Result<XzArgs, Exit> {
    parse_env(Invocation::Xz, args, &[])
}

/// Returns the configuration of `xz` for the command line arguments `args`.
fn config(args: &[&str]) -> CliConfig {
    match parse(args) {
        Ok(parsed) => parsed.config,
        Err(exit) => panic!("{args:?} was refused: {exit:?}"),
    }
}

/// Returns what `xz` prints to stderr for the command line arguments `args` of
/// `invocation` with the environment variables `env`, which must make it exit early with an
/// error, and the quiet level that applies to the message.
///
/// The message of `getopt_long()` depends on whether `env` sets `POSIXLY_CORRECT`, rather
/// than on the environment of the tests.
fn failure_env(invocation: Invocation, args: &[&str], env: &[(&str, &str)]) -> (String, u8) {
    let program = invocation.program_name();
    let posixly_correct = env.iter().any(|&(name, _)| name == "POSIXLY_CORRECT");
    match parse_env(invocation, args, env) {
        Ok(parsed) => panic!("{args:?} was accepted: {:?}", parsed.config),
        Err(Exit::Print { text, .. }) => panic!("{args:?} printed {text:?}"),
        Err(Exit::Usage { error, quiet }) => {
            let error = error.map_or_else(String::new, |error| {
                let message = error.message_with(posixly_correct);
                format!("{program}: {}", String::from_utf8_lossy(&message))
            });
            (error, quiet)
        }
        Err(Exit::Invalid { error, quiet }) => (format_option_error(program, &*error), quiet),
    }
}

/// Returns the message of the error that `xz` reports for the command line arguments
/// `args`.
fn error(args: &[&str]) -> String {
    failure_env(Invocation::Xz, args, &[]).0
}

/// Returns the text that `xz` prints to stdout for the command line arguments `args` of
/// `invocation`, which must make it exit early.
fn printed(invocation: Invocation, args: &[&str]) -> String {
    match parse_env(invocation, args, &[]) {
        Err(Exit::Print { text, .. }) => text,
        Ok(parsed) => panic!("{args:?} was accepted: {:?}", parsed.config),
        Err(exit) => panic!("{args:?} failed: {exit:?}"),
    }
}

/// Returns the message of `getopt_long()` of the platform: `bsd` on macOS and the BSDs and
/// `gnu` elsewhere.
fn getopt_message(bsd: &str, gnu: &str) -> String {
    let message = if getopt::BSD_MESSAGES { bsd } else { gnu };
    format!("xz: {message}")
}

/// Returns the filter types of `filters`.
fn filter_types(filters: &[FilterConfig]) -> Vec<FilterType> {
    filters.iter().map(|filter| filter.filter_type).collect()
}

/// Returns the dictionary size of the LZMA filter `filter`.
fn dict_size(filter: &FilterConfig) -> u32 {
    match &filter.options {
        Some(FilterOptions::Lzma(options)) => options.dict_size,
        other => panic!("not LZMA options: {other:?}"),
    }
}

/// Returns the dictionary size of the preset `level`.
fn preset_dict_size(level: u32) -> u32 {
    let preset = Compression::try_from(level).unwrap();
    let options = xz_core::options::lzma1::Lzma1Options::from_preset(preset).unwrap();
    LzmaOptions::from(&options).dict_size
}

/// Test that each program starts with the defaults of its name and accepts all the options
/// of `xz`, which override them like upstream.
#[test]
fn programs_accept_all_options() {
    use DecodeMode::{Auto, Lzma, Xz};
    use OperationMode::{Compress, Decompress, Test};

    for (invocation, args, mode, format, stdout) in [
        (Invocation::Xz, &[][..], Compress, Auto, false),
        (Invocation::Unxz, &[], Decompress, Auto, false),
        (Invocation::Xzcat, &[], Decompress, Auto, true),
        (Invocation::Lzma, &[], Compress, Lzma, false),
        (Invocation::Unlzma, &[], Decompress, Lzma, false),
        (Invocation::Lzcat, &[], Decompress, Lzma, true),
        (Invocation::Unxz, &["-z"], Compress, Auto, false),
        (Invocation::Unxz, &["-t", "-F", "xz"], Test, Xz, false),
        (Invocation::Xzcat, &["--compress"], Compress, Auto, true),
        (
            Invocation::Lzma,
            &["-d", "--format=auto"],
            Decompress,
            Auto,
            false,
        ),
        (Invocation::Unlzma, &["-c"], Decompress, Lzma, true),
        (Invocation::Lzcat, &["-zF", "xz"], Compress, Xz, true),
    ] {
        let parsed = parse_env(invocation, args, &[]).unwrap().config;
        assert_eq!(
            (parsed.mode, parsed.format, parsed.stdout),
            (mode, format, stdout),
            "{invocation:?} {args:?}"
        );
    }

    let parsed = parse_env(
        Invocation::Unxz,
        &["-Qkf", "-S", ".foo", "--single-stream", "--ignore-check"],
        &[],
    )
    .unwrap()
    .config;
    assert!(parsed.no_warn && parsed.keep && parsed.force && parsed.ignore_check);
    assert!(parsed.single_stream);
    assert_eq!(parsed.suffix.as_deref(), Some(OsStr::new(".foo")));

    let parsed = parse_env(Invocation::Lzcat, &["-9e", "-T2", "-M", "1MiB"], &[])
        .unwrap()
        .config;
    assert_eq!((parsed.level, parsed.extreme), (Some(9), true));
    assert_eq!(parsed.threads, Some(2));
    assert_eq!(parsed.memory_limit, Some(MIB));
}

/// Test that the program is selected by the full names of the programs in the file name it
/// is invoked with, in the order of upstream, and that the name of each program selects it.
#[test]
fn name_selects_program() {
    use Invocation::{Lzcat, Lzma, Unlzma, Unxz, Xz, Xzcat};

    for (name, invocation) in [
        ("xz", Xz),
        ("unxz", Unxz),
        ("xzcat", Xzcat),
        ("lzma", Lzma),
        ("unlzma", Unlzma),
        ("lzcat", Lzcat),
        ("/usr/bin/unxz", Unxz),
        ("./my-xzcat-1", Xzcat),
        ("xz.unxz", Unxz),
        ("lzcat2", Lzcat),
        ("x-lzma-y", Lzma),
        ("unxzcat", Xzcat),
        ("unlzcat", Lzcat),
        ("unxz-lzma", Unxz),
        ("lzma.unlzma", Unlzma),
        ("XZCAT", Xz),
        ("unzx", Xz),
        ("xzcat/xz", Xz),
        ("bin/lzcat/", Xz),
        ("", Xz),
    ] {
        assert_eq!(Invocation::from_name(name), invocation, "{name:?}");
    }
    for invocation in [Xz, Unxz, Xzcat, Lzma, Unlzma, Lzcat] {
        assert_eq!(Invocation::from_name(invocation.program_name()), invocation);
    }
}

/// Test that the help names the program as it is invoked.
#[test]
fn help_names_program() {
    let args = vec![OsString::from("--help")];
    match parse_args(Invocation::Unxz, "/usr/bin/unxz", args, |_| None) {
        Err(Exit::Print { text, .. }) => {
            assert!(
                text.starts_with("Usage: /usr/bin/unxz [OPTION]... [FILE]...\n"),
                "{text}"
            );
        }
        other => panic!("--help didn't print: {other:?}"),
    }
}

/// Test that the aliases of the long options are accepted like upstream.
#[test]
fn long_option_aliases() {
    let parsed = parse_env(
        Invocation::Xzcat,
        &[
            "--uncompress",
            "--to-stdout",
            "--memlimit",
            "512K",
            "file.xz",
        ],
        &[],
    )
    .unwrap();
    assert_eq!(parsed.files, [PathBuf::from("file.xz")]);
    assert_eq!(parsed.config.mode, OperationMode::Decompress);
    assert!(parsed.config.stdout);
    assert_eq!(parsed.config.memory_limit, Some(512 << 10));
    assert_eq!(config(&["--memory=1M"]).memory_limit, Some(MIB));
}

/// Test that, like upstream, the last of `-z`, `-d`, `-t` and `-l` sets the operation mode.
#[test]
fn last_operation_mode_wins() {
    use OperationMode::{Compress, Decompress, List, Test};

    for (args, mode) in [
        (&["-dt"][..], Test),
        (&["-td"], Decompress),
        (&["-z", "-d"], Decompress),
        (&["-d", "-z"], Compress),
        (&["-l", "-t", "--decompress"], Decompress),
        (&["-t", "--list"], List),
        (&["--uncompress", "--test", "--compress"], Compress),
    ] {
        assert_eq!(config(args).mode, mode, "{args:?}");
    }
}

/// Test that flags may be repeated like upstream.
#[test]
fn flags_may_be_repeated() {
    let parsed = config(&[
        "-c", "-c", "-kk", "-ff", "--keep", "-QQ", "--robot", "--robot",
    ]);
    assert!(parsed.stdout && parsed.keep && parsed.force && parsed.no_warn && parsed.robot);
    let parsed = config(&["--no-sync", "--no-sync", "--no-sparse", "--no-sparse"]);
    assert!(!parsed.synchronous && !parsed.sparse);
}

/// Test that `-v` and `-q` raise and lower the verbosity in command line order like upstream,
/// from silent to debugging, so that they cancel out.
#[test]
fn verbosity_counts_verbose_and_quiet() {
    for (args, quiet, verbose, very_verbose) in [
        (&[][..], 0, false, false),
        (&["-v"], 0, true, false),
        (&["-vv"], 0, true, true),
        (&["-vvv", "--verbose"], 0, true, true),
        (&["-q"], 1, false, false),
        (&["-qq"], 2, false, false),
        (&["-qqq", "--quiet"], 2, false, false),
        (&["-qv"], 0, false, false),
        (&["-vq"], 0, false, false),
        (&["-qqqv"], 1, false, false),
        (&["-vvvvq"], 0, true, false),
        (&["-qqqqvv"], 0, false, false),
        (&["-vv", "-q", "-q", "-q"], 1, false, false),
    ] {
        let parsed = config(args);
        assert_eq!(
            (parsed.quiet, parsed.verbose, parsed.very_verbose),
            (quiet, verbose, very_verbose),
            "{args:?}"
        );
    }
}

/// Test that the presets may be given more than once, the last one being used like in
/// upstream, and that `--fast` and `--best` are `-0` and `-9`.
#[test]
fn last_preset_wins() {
    for (args, level, extreme) in [
        (&[][..], None, false),
        (&["-1"], Some(1), false),
        (&["-1", "-9"], Some(9), false),
        (&["-9", "-1", "-9"], Some(9), false),
        (&["-5e"], Some(5), true),
        (&["-e", "-3", "--extreme", "-e"], Some(3), true),
        (&["-dc9"], Some(9), false),
        (&["--best", "--fast"], Some(0), false),
        (&["--fast", "--best"], Some(9), false),
    ] {
        let parsed = config(args);
        assert_eq!((parsed.level, parsed.extreme), (level, extreme), "{args:?}");
        assert!(parsed.filters.is_empty(), "{args:?}");
    }
}

/// Test that the filter options build the filter chain in command line order, that a filter
/// option resets the preset and a later preset forgets the chain, and that `--filters`
/// replaces the chain, like upstream.
#[test]
fn filter_options_build_chain_in_order() {
    let parsed = config(&["-9", "--x86", "--delta=dist=4", "--lzma2=preset=1", "-e"]);
    assert_eq!((parsed.level, parsed.extreme), (None, true));
    assert!(parsed.filters.is_empty());

    let parsed = config(&[
        "-9e",
        "--x86=start=16",
        "--delta=dist=4",
        "--lzma2=preset=1",
    ]);
    assert_eq!((parsed.level, parsed.extreme), (None, false));
    assert_eq!(
        filter_types(&parsed.filters),
        [FilterType::X86, FilterType::Delta, FilterType::Lzma2]
    );
    assert_eq!(dict_size(&parsed.filters[2]), preset_dict_size(1));

    for (args, expected) in [
        (
            &["--powerpc", "--ia64", "--arm", "--lzma2"][..],
            &[
                FilterType::PowerPc,
                FilterType::Ia64,
                FilterType::Arm,
                FilterType::Lzma2,
            ][..],
        ),
        (
            &["--armthumb", "--sparc", "--riscv", "--lzma1"],
            &[
                FilterType::ArmThumb,
                FilterType::Sparc,
                FilterType::RiscV,
                FilterType::Lzma1,
            ],
        ),
        (
            &["--x86", "--filters=delta lzma2", "--arm64", "--lzma2"],
            &[FilterType::Arm64, FilterType::Lzma2],
        ),
        (
            &["--x86", "--filters=delta lzma2"],
            &[FilterType::Delta, FilterType::Lzma2],
        ),
    ] {
        assert_eq!(filter_types(&config(args).filters), expected, "{args:?}");
    }
}

/// Test that the filter options take their options only after `=` like upstream, so that
/// the next argument is a file.
#[test]
fn filter_options_require_equals() {
    let parsed = parse(&["--lzma2", "dict=1MiB", "--x86="]).unwrap();
    assert_eq!(parsed.files, [PathBuf::from("dict=1MiB")]);
    assert_eq!(
        filter_types(&parsed.config.filters),
        [FilterType::Lzma2, FilterType::X86]
    );
    assert_eq!(dict_size(&parsed.config.filters[0]), preset_dict_size(6));
}

/// Test that `--filters` and `--filters1` to `--filters9` set the chains.
#[test]
fn filter_chain_strings() {
    let parsed = config(&[
        "--filters=delta:dist=4 lzma2:dict=64KiB,nice=32,mode=fast",
        "--filters3=x86--lzma2:preset=1",
    ]);
    assert_eq!(
        filter_types(&parsed.filters),
        [FilterType::Delta, FilterType::Lzma2]
    );
    assert_eq!(dict_size(&parsed.filters[1]), 64 << 10);
    assert_eq!(
        parsed.block_filters.keys().copied().collect::<Vec<_>>(),
        [3]
    );
    assert_eq!(
        filter_types(&parsed.block_filters[&3]),
        [FilterType::X86, FilterType::Lzma2]
    );
}

/// Test that invalid values are reported like upstream, which reports the first invalid
/// option on the command line, whatever the kinds of the options.
#[test]
fn first_invalid_option_is_reported() {
    let not_integer = "xz: foo: Value is not a non-negative decimal integer";
    let not_pairs = "xz: foo: Options must be 'name=value' pairs separated with commas";
    for (args, expected) in [
        (&["-T", "foo", "--lzma2=foo"][..], not_integer),
        (&["--lzma2=foo", "-T", "foo"], not_pairs),
        (&["-M", "foo", "--x86=start=foo"], not_integer),
        (&["-M", "foo", "-M", "1MiB", "-T", "bar"], not_integer),
        (
            &["--format=bar", "--lzma2=foo"],
            "xz: bar: Unknown file format type",
        ),
        (&["--lzma2=foo", "--format=bar"], not_pairs),
        (
            &["-C", "bar", "-F", "lzma"],
            "xz: bar: Unsupported integrity check type",
        ),
        (
            &["-S", "a/b", "--filters=foo"],
            "xz: a/b: Invalid filename suffix",
        ),
        (&["--flush-timeout=foo", "--block-size=bar"], not_integer),
        (
            &["--x86", "--x86", "--x86", "--x86", "--lzma2"],
            "xz: Maximum number of filters is four",
        ),
        (
            &["--filters=lzma2:foo=1"],
            "xz: Error in --filters=FILTERS option:\nxz: lzma2:foo=1\nxz:       ^\n\
             xz: Unknown option name",
        ),
        (
            &["--filters9=lzma1"],
            "xz: Error in --filters9=FILTERS option:\nxz: lzma1\nxz: ^\n\
             xz: This filter cannot be used in the .xz format",
        ),
        (
            &["-M", "1X"],
            "xz: X: Invalid multiplier suffix\n\
             xz: Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).",
        ),
        (
            &["--memlimit=101%"],
            "xz: Value of the option 'memlimit%' must be in the range [1, 100]",
        ),
        (
            &["-T", "16385"],
            "xz: Value of the option 'threads' must be in the range [0, 16384]",
        ),
    ] {
        assert_eq!(error(args), expected, "{args:?}");
    }
}

/// Test that the values that upstream `str_to_uint64()` and `parse_memlimit()` accept set
/// the limits, the last option that sets a limit winning.
#[test]
fn memory_usage_limits() {
    let parsed = config(&[
        "--memlimit-compress=48MiB",
        "--memlimit-decompress=5MiB",
        "--memlimit-mt-decompress=3MiB",
        "--no-adjust",
    ]);
    assert_eq!(
        (
            parsed.compression_memory_limit,
            parsed.memory_limit,
            parsed.mt_memory_limit
        ),
        (Some(48 * MIB), Some(5 * MIB), Some(3 * MIB))
    );
    assert!(parsed.no_adjust);

    for (args, expected) in [
        (&["-M", "1MiB"][..], Some(MIB)),
        (&["--memlimit", "2M", "--memory=1GB"], Some(1 << 30)),
        (&["--memlimit-compress=1MiB", "-M", "max"], Some(u64::MAX)),
        (&["-M", "max", "--memlimit-compress=0"], Some(0)),
        (&["--memo", "1K"], Some(1024)),
    ] {
        assert_eq!(config(args).compression_memory_limit, expected, "{args:?}");
    }
    let total = xz_core::options::total_ram();
    assert_eq!(config(&["-M", "50%"]).memory_limit, Some(total / 2));
}

/// Test that the last `-T` wins and that `+1` forces the multi-threaded encoder.
#[test]
fn last_number_of_threads_wins() {
    for (args, threads, force_mt) in [
        (&["-T2", "-T1"][..], Some(1), false),
        (&["-T", "+1"], Some(1), true),
        (&["-T+1", "--threads=0"], Some(0), false),
        (&["--threads", "max"], Some(16384), false),
    ] {
        let parsed = config(args);
        assert_eq!(
            (parsed.threads, parsed.force_mt),
            (threads, force_mt),
            "{args:?}"
        );
    }
}

/// Test that the last value of the block and flush options is used, that `--block-list` is
/// ignored unless compressing to `.xz`, and that its chains must be set.
#[test]
fn block_and_flush_options() {
    let entry = |chain, size| BlockListEntry {
        chain,
        size: NonZeroU64::new(size).unwrap(),
    };
    let parsed = config(&[
        "--block-size=5",
        "--block-list=1:5",
        "--flush-timeout=0",
        "--block-size=1MiB",
        "--block-list=0:5,7,0",
        "--flush-timeout=50",
    ]);
    assert_eq!(parsed.block_size, NonZeroU64::new(MIB));
    assert_eq!(
        parsed.block_list,
        [entry(0, 5), entry(0, 7), entry(0, u64::MAX)]
    );
    assert_eq!(parsed.flush_timeout, Some(Duration::from_millis(50)));

    let parsed = config(&["--block-size=0", "--flush-timeout=0"]);
    assert_eq!((parsed.block_size, parsed.flush_timeout), (None, None));

    for args in [
        &["-d", "--block-list=5"][..],
        &["-t", "--block-list=5"],
        &["-F", "lzma", "--block-list=1:5"],
    ] {
        assert!(config(args).block_list.is_empty(), "{args:?}");
    }

    assert_eq!(
        error(&["--block-list=3:5,0:6,2:7", "--filters3=lzma2"]),
        "xz: filter chain 2 used by --block-list but not specified with --filters2="
    );
    let parsed = config(&[
        "--block-list=3:5,0:6,2:7",
        "--filters3=1",
        "--filters2=lzma2",
    ]);
    let chains: Vec<u32> = parsed.block_list.iter().map(|entry| entry.chain).collect();
    assert_eq!(chains, [3, 0, 2]);
}

/// Test that, like upstream, the integrity check is used only in the `.xz` format, that
/// `alone` is the `.lzma` format, and that `lzip` is accepted for decompression.
#[test]
fn integrity_check_and_format() {
    for (args, format, check) in [
        (
            &["-C", "sha256"][..],
            DecodeMode::Auto,
            IntegrityCheck::Sha256,
        ),
        (
            &["-F", "xz", "-C", "crc32"],
            DecodeMode::Xz,
            IntegrityCheck::Crc32,
        ),
        (
            &["-C", "sha256", "-F", "lzma"],
            DecodeMode::Lzma,
            IntegrityCheck::None,
        ),
        (
            &["-F", "alone", "-C", "crc64"],
            DecodeMode::Lzma,
            IntegrityCheck::None,
        ),
        (
            &["-F", "raw", "-C", "sha256", "-c"],
            DecodeMode::Raw,
            IntegrityCheck::None,
        ),
        (
            &["-d", "-F", "lzip", "-C", "sha256"],
            DecodeMode::Lzip,
            IntegrityCheck::None,
        ),
        (
            &["-F", "lzip", "-t"],
            DecodeMode::Lzip,
            IntegrityCheck::None,
        ),
        (
            &["-F", "raw", "-F", "auto"],
            DecodeMode::Auto,
            IntegrityCheck::Crc64,
        ),
    ] {
        let parsed = config(args);
        assert_eq!((parsed.format, parsed.check), (format, check), "{args:?}");
    }
}

/// Test that operands are file names in order, and that `--` ends the options.
#[test]
fn operands_are_files() {
    let parsed = parse(&["a", "-d", "-", "b", "--", "-c", "--"]).unwrap();
    assert_eq!(parsed.files, ["a", "-", "b", "-c", "--"].map(PathBuf::from));
    assert!(!parsed.config.stdout);
}

/// Test that `--single-stream` implies `--keep` like upstream since 5.7.1alpha.
#[test]
fn single_stream_implies_keep() {
    assert!(!config(&["-d"]).keep);
    let parsed = config(&["-d", "--single-stream"]);
    assert!(parsed.single_stream && parsed.keep);
}

/// Test that only one list of input file names may be given, and that it is opened when
/// its option is parsed.
#[test]
fn file_lists() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("list");
    std::fs::write(&list, b"").unwrap();
    let files = format!("--files={}", list.display());
    let files0 = format!("--files0={}", list.display());

    assert!(parse(&[&files]).unwrap().file_list.is_some());
    assert!(parse(&["--files0"]).unwrap().file_list.is_some());
    for args in [[&*files, "--files0"], [&*files0, &*files]] {
        assert_eq!(
            error(&args),
            "xz: Only one file can be specified with '--files' or '--files0'.",
            "{args:?}"
        );
    }
    let missing = dir.path().join("missing");
    assert_eq!(
        error(&[&format!("--files={}", missing.display()), "-T", "x"]),
        format!("xz: {}: No such file or directory", missing.display())
    );
}

/// Test that, like upstream, the lzip format is refused for compression, before the other
/// checks of the options.
#[test]
fn lzip_format_cannot_compress() {
    let refused = "xz: Compression of lzip files (.lz) is not supported";
    for args in [
        &["--format=lzip"][..],
        &["-F", "lzip", "-c", "file"],
        &["-d", "-F", "lzip", "-z"],
        &["-F", "raw", "--block-list=1", "-F", "lzip", "file"],
    ] {
        assert_eq!(error(args), refused, "{args:?}");
    }
    assert_eq!(
        failure_env(Invocation::Lzma, &["-F", "lzip"], &[]).0,
        "lzma: Compression of lzip files (.lz) is not supported"
    );
    assert_eq!(config(&["-d", "-F", "lzip"]).format, DecodeMode::Lzip);
}

/// Test that the raw format needs `--suffix` unless writing to stdout.
#[test]
fn raw_format_requires_suffix() {
    let refused = "xz: With --format=raw, --suffix=.SUF is required unless writing to stdout";
    assert_eq!(error(&["-F", "raw", "file"]), refused);
    assert_eq!(error(&["-d", "-F", "raw", "file", "-"]), refused);
    for args in [
        &["-F", "raw"][..],
        &["-F", "raw", "-", "-"],
        &["-F", "raw", "-c", "file"],
        &["-F", "raw", "-S", ".raw", "file"],
        &["-F", "raw", "-t", "file"],
    ] {
        assert!(parse(args).is_ok(), "{args:?}");
    }
}

/// Test that options that `getopt_long()` rejects are reported with its message, and that
/// `-r`, which upstream accepts but doesn't handle, fails without one.
#[test]
fn usage_errors_are_reported_like_getopt_long() {
    for (args, bsd, gnu) in [
        (
            &["--bogus"][..],
            "unrecognized option `--bogus'",
            "unrecognized option '--bogus'",
        ),
        (
            &["--bogus=1", "-T", "x"],
            "unrecognized option `--bogus=1'",
            "unrecognized option '--bogus=1'",
        ),
        (&["-kZ"], "invalid option -- Z", "invalid option -- 'Z'"),
        (
            &["-T"],
            "option requires an argument -- T",
            "option requires an argument -- 'T'",
        ),
        (
            &["--memo"],
            "option `--memo' requires an argument",
            "option '--memory' requires an argument",
        ),
        (
            &["--kee=1"],
            "option `--kee' doesn't allow an argument",
            "option '--keep' doesn't allow an argument",
        ),
        (
            &["--fil=x"],
            "option `--fil' is ambiguous",
            "option '--fil=x' is ambiguous; possibilities: '--files' '--files0' '--filters' \
             '--filters1' '--filters2' '--filters3' '--filters4' '--filters5' '--filters6' \
             '--filters7' '--filters8' '--filters9' '--filters-help'",
        ),
        (
            &["--ver"],
            "option `--ver' is ambiguous",
            "option '--ver' is ambiguous; possibilities: '--verbose' '--version'",
        ),
    ] {
        assert_eq!(error(args), getopt_message(bsd, gnu), "{args:?}");
    }
    assert_eq!(error(&["-r"]), "");

    // Unambiguous abbreviations and aliases are accepted.
    let parsed = config(&["--decomp", "--to-std", "--x=start=4", "--un"]);
    assert_eq!(parsed.mode, OperationMode::Decompress);
    assert!(parsed.stdout);
    assert_eq!(filter_types(&parsed.filters), [FilterType::X86]);
}

/// Test that, like upstream, an error is reported with the verbosity set by the options
/// before it.
#[test]
fn errors_use_verbosity_of_options_before_them() {
    for (args, quiet) in [
        (&["--bogus", "-q"][..], 0),
        (&["-q", "--bogus"], 1),
        (&["-qq", "-Z"], 2),
        (&["-qqv", "-T"], 1),
        (&["-T", "x", "-qq"], 0),
        (&["-qq", "-T", "x"], 2),
        (&["-qqqv", "--lzma2=foo"], 1),
    ] {
        assert_eq!(failure_env(Invocation::Xz, args, &[]).1, quiet, "{args:?}");
    }
}

/// Test that the help, the version and the memory usage limits are printed as soon as their
/// option is read, so that the options after it don't matter, and that the help names the
/// program.
#[test]
fn texts_are_printed_at_their_option() {
    let help = printed(Invocation::Unxz, &["--help", "-T", "x"]);
    assert!(
        help.starts_with("Usage: unxz [OPTION]... [FILE]...\n"),
        "{help}"
    );
    assert!(help.ends_with("With no FILE, or when FILE is -, read standard input.\n"));
    assert!(!help.contains("--long-help     display this long help"));

    let long_help = printed(Invocation::Lzcat, &["-H", "--version"]);
    assert!(long_help.starts_with("Usage: lzcat [OPTION]... [FILE]...\n"));
    assert!(long_help.contains("--info-memory   display the total amount of RAM"));

    let version = printed(Invocation::Xz, &["-V", "--help"]);
    assert!(version.starts_with("xz (xz-rs) "), "{version}");
    let robot = printed(Invocation::Xz, &["--robot", "-V"]);
    // Like upstream, the version number is that of the liblzma headers, here of the XZ
    // Utils 5.x release whose behaviour is followed.
    let headers = xz_core::LiblzmaVersion::HEADER_NUMBER;
    assert_eq!(headers / 10_000_000, 5);
    assert_eq!(
        robot,
        format!(
            "XZ_VERSION={headers}\nLIBLZMA_VERSION={}\n",
            xz_core::LiblzmaVersion::number()
        )
    );

    let memory = printed(Invocation::Xz, &["-M", "1MiB", "--info-memory", "-M", "x"]);
    assert!(memory.contains("\n  Compression:                      1 MiB (1048576 B)\n"));
    let robot = printed(
        Invocation::Xz,
        &["--memlimit-decompress=2MiB", "--robot", "--info-memory"],
    );
    let fields: Vec<&str> = robot.trim_end().split('\t').collect();
    assert_eq!(fields.len(), 6, "{robot}");
    assert_eq!(fields[1..4], ["0", "2097152", "2097152"]);

    assert_eq!(
        error(&["-T", "x", "--help"]),
        "xz: x: Value is not a non-negative decimal integer"
    );
}

/// Test that, unlike those of upstream, the help and the long help end before where to report
/// bugs and the home page of XZ Utils, and that the version names this implementation.
#[test]
fn help_and_version_name_this_implementation() {
    use Invocation::{Lzcat, Lzma, Unlzma, Unxz, Xz, Xzcat};

    let end = "\n\nWith no FILE, or when FILE is -, read standard input.\n";
    for invocation in [Xz, Unxz, Xzcat, Lzma, Unlzma, Lzcat] {
        for option in ["--help", "--long-help"] {
            let help = printed(invocation, &[option]);
            assert!(help.ends_with(end), "{invocation:?} {option}: {help}");
        }
    }
    assert_eq!(
        printed(Xz, &["--version"]),
        format!(
            "xz (xz-rs) {}\nliblzma {}\n",
            env!("CARGO_PKG_VERSION"),
            xz_core::LiblzmaVersion
        )
    );
}

/// Test that `--filters-help` is shown without the introduction if `--robot` is given
/// before it, and that errors in the options before it are reported instead, but not those
/// after it.
#[test]
fn filters_help_follows_command_line_order() {
    let intro = filters_help(false).unwrap();
    let robot = filters_help(true).unwrap();
    for (args, expected) in [
        (&["--filters-help"][..], &intro),
        (&["--filters-help", "--robot"], &intro),
        (&["--robot", "--filters-help"], &robot),
        (&["--filters-help", "--lzma2=foo"], &intro),
        (&["--filters-h", "-T", "foo"], &intro),
    ] {
        assert_eq!(printed(Invocation::Xz, args), *expected, "{args:?}");
    }
    assert_eq!(
        error(&["-M", "foo", "--filters-help"]),
        "xz: foo: Value is not a non-negative decimal integer"
    );
}

/// Test that the options of `XZ_DEFAULTS` and then `XZ_OPT` are parsed before those on the
/// command line, ignoring the operands in them, like upstream.
#[test]
fn environment_options_come_first() {
    for (env, args, level) in [
        (&[("XZ_DEFAULTS", "-9")][..], &[][..], Some(9)),
        (&[("XZ_DEFAULTS", "-9"), ("XZ_OPT", "-1")], &[], Some(1)),
        (&[("XZ_OPT", "-1"), ("XZ_DEFAULTS", "-9")], &["-3"], Some(3)),
        (&[("XZ_OPT", " \t-2\n\x0b\x0c\r")], &[], Some(2)),
        (&[("XZ_OPT", "--lzma2")], &["-e"], None),
        (&[("XZ_OPT", "")], &[], None),
    ] {
        let parsed = parse_env(Invocation::Xz, args, env).unwrap().config;
        assert_eq!(parsed.level, level, "{env:?} {args:?}");
    }

    let parsed = parse_env(
        Invocation::Xz,
        &["file"],
        &[("XZ_OPT", "foo -dc bar -- -baz"), ("XZ_DEFAULTS", "-q x")],
    )
    .unwrap();
    assert_eq!(parsed.files, [PathBuf::from("file")]);
    assert_eq!(parsed.config.mode, OperationMode::Decompress);
    assert!(parsed.config.stdout);
    assert_eq!(parsed.config.quiet, 1);

    let total = xz_core::options::total_ram();
    let parsed = parse_env(
        Invocation::Unxz,
        &["-M", "5MiB"],
        &[
            (
                "XZ_DEFAULTS",
                "--memlimit-compress=70% --memlimit-decompress=50%",
            ),
            ("XZ_OPT", "-M max -T1"),
        ],
    )
    .unwrap()
    .config;
    assert_eq!(parsed.memory_limit, Some(5 * MIB));
    let parsed = parse_env(
        Invocation::Unxz,
        &[],
        &[(
            "XZ_DEFAULTS",
            "--memlimit-compress=70% --memlimit-decompress=50%",
        )],
    )
    .unwrap()
    .config;
    assert_eq!(parsed.memory_limit, Some(total / 2));
    assert_eq!(parsed.mode, OperationMode::Decompress);
}

/// Test that errors in the environment variables are reported like those on the command
/// line, before them, and that `POSIXLY_CORRECT` changes the wording like it does for
/// `getopt_long()`.
#[test]
fn environment_errors_are_reported() {
    for (env, expected) in [
        (
            &[("XZ_OPT", "--bogus")][..],
            getopt_message(
                "unrecognized option `--bogus'",
                "unrecognized option '--bogus'",
            ),
        ),
        (
            &[("XZ_DEFAULTS", "-Z"), ("XZ_OPT", "-T x")],
            getopt_message("invalid option -- Z", "invalid option -- 'Z'"),
        ),
        (
            &[("POSIXLY_CORRECT", ""), ("XZ_OPT", "-Z")],
            getopt_message("illegal option -- Z", "invalid option -- 'Z'"),
        ),
        (
            &[("XZ_DEFAULTS", "-M foo"), ("XZ_OPT", "--bogus")],
            "xz: foo: Value is not a non-negative decimal integer".to_string(),
        ),
        (
            &[("XZ_OPT", "-T")],
            getopt_message(
                "option requires an argument -- T",
                "option requires an argument -- 'T'",
            ),
        ),
    ] {
        assert_eq!(
            failure_env(Invocation::Xz, &["-T", "y"], env).0,
            expected,
            "{env:?}"
        );
    }
    let quiet = failure_env(Invocation::Xz, &["--bogus"], &[("XZ_OPT", "-qq")]).1;
    assert_eq!(quiet, 2);
}

/// Test that, like `getopt_long()`, the options end at the first operand if
/// `POSIXLY_CORRECT` is set, also in the environment variables.
#[test]
fn posixly_correct_ends_options_at_first_operand() {
    let parsed = parse_env(
        Invocation::Xz,
        &["-c", "file", "-9"],
        &[("POSIXLY_CORRECT", ""), ("XZ_OPT", "x -1")],
    )
    .unwrap();
    assert_eq!(parsed.files, ["file", "-9"].map(PathBuf::from));
    assert_eq!(parsed.config.level, None);
    assert!(parsed.config.stdout);
}

/// Test that the environment is split at whitespace without quoting.
#[test]
fn environment_is_split_at_whitespace() {
    assert_eq!(
        split_environment(OsStr::new(" -9\t'a b'\n\n--x86 ")),
        ["-9", "'a", "b'", "--x86"].map(OsString::from)
    );
    assert!(split_environment(OsStr::new(" \t ")).is_empty());
}

/// Test that, like upstream, the bytes of a suffix that isn't valid UTF-8 are used as they
/// are, and masked when the suffix is refused.
#[cfg(unix)]
#[test]
fn non_unicode_suffix_is_used_as_it_is() {
    use std::os::unix::ffi::OsStrExt;

    let args = |suffix: &[u8]| {
        vec![
            OsString::from("-S"),
            OsStr::from_bytes(suffix).to_owned(),
            OsStr::from_bytes(b"in\xff").to_owned(),
        ]
    };
    let parsed = parse_args(Invocation::Xz, "xz", args(b".\xff"), |_| None).unwrap();
    assert_eq!(
        parsed.config.suffix.as_deref(),
        Some(OsStr::from_bytes(b".\xff"))
    );
    assert_eq!(parsed.files, [PathBuf::from(OsStr::from_bytes(b"in\xff"))]);

    match parse_args(Invocation::Xz, "xz", args(b"\xff\xef\xbf\xbf/"), |_| None) {
        Err(Exit::Invalid { error, .. }) => assert_eq!(
            format_option_error("xz", &*error),
            "xz: ????/: Invalid filename suffix"
        ),
        other => panic!("the suffix was not refused: {other:?}"),
    }
}

/// Test that non-printable characters in the values of options are masked in the messages
/// like upstream does, which in the C locale are also the bytes of non-ASCII characters.
#[test]
fn option_values_are_masked() {
    for (args, message) in [
        (&["-M", "1\n2"][..], "xz: ?2: Invalid multiplier suffix"),
        (&["-M", "5%\u{2}"], "xz: %?: Invalid multiplier suffix"),
        (
            &["-T", "\u{e9}"],
            "xz: ??: Value is not a non-negative decimal integer",
        ),
        (&["--block-size=1\t"], "xz: ?: Invalid multiplier suffix"),
        (
            &["--block-list=,\u{1b}"],
            "xz: ,?: Invalid argument to --block-list",
        ),
        (
            &["--block-list=1:2\u{1}"],
            "xz: ?: Invalid multiplier suffix",
        ),
        (
            &["--flush-timeout=\r"],
            "xz: ?: Value is not a non-negative decimal integer",
        ),
        (&["-F", "x\ny"], "xz: x?y: Unknown file format type"),
        (
            &["-C", "\u{e9}\u{7f}"],
            "xz: ???: Unsupported integrity check type",
        ),
        (&["-S", "\u{1}/"], "xz: ?/: Invalid filename suffix"),
        (
            &["--lzma2=dict=\u{85}"],
            "xz: ??: Value is not a non-negative decimal integer",
        ),
    ] {
        assert_eq!(error(args).lines().next(), Some(message), "{args:?}");
    }
}

/// Test that the bytes of the values of options that aren't valid UTF-8 are masked as they
/// are, and that the error in a filter chain string is shown at its position in the bytes.
#[cfg(unix)]
#[test]
fn non_unicode_option_values_are_masked() {
    use std::os::unix::ffi::OsStrExt;

    let error = |args: &[&[u8]]| {
        let args = args
            .iter()
            .map(|arg| OsStr::from_bytes(arg).to_owned())
            .collect();
        match parse_args(Invocation::Xz, "xz", args, |_| None) {
            Err(Exit::Invalid { error, .. }) => format_option_error("xz", &*error),
            other => panic!("{other:?} was not refused"),
        }
    };
    assert_eq!(
        error(&[b"--lzma2=dict=\xe2\x82b"]),
        "xz: ??b: Value is not a non-negative decimal integer"
    );
    assert_eq!(
        error(&[b"-M", b"1\xe2\x82"]).lines().next(),
        Some("xz: ??: Invalid multiplier suffix")
    );
    assert_eq!(
        error(&[b"-F", b"\xff\xfe"]),
        "xz: ??: Unknown file format type"
    );
    assert_eq!(
        error(&[b"--filters=\xff\xfe lzma2:dict=1\xff"]),
        "xz: Error in --filters=FILTERS option:\n\
         xz: ?? lzma2:dict=1?\n\
         xz: ^\n\
         xz: Unknown filter name"
    );
    assert_eq!(
        error(&[b"--filters=lzma2:dict=\xff\xfe1"]),
        "xz: Error in --filters=FILTERS option:\n\
         xz: lzma2:dict=??1\n\
         xz:            ^\n\
         xz: Value is not a non-negative decimal integer"
    );
}
