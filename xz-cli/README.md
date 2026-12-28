# xz-cli

`xz`, `xzdec`, `lzmainfo`, `xzgrep`, `xzdiff`, `xzless`, `xzmore` and all their aliases, in Rust.
They follow [XZ Utils](https://tukaani.org/xz/) 5.8.5
([official repository](https://github.com/tukaani-project/xz)) and use its liblzma for the
actual compression.

```bash
cargo install --locked xz-cli
```

You'll need a C compiler. For prebuilt programs and an overview of the whole project, see the
[main README](https://github.com/dsemak/xz-rs#readme).

## Building

From the repository root:

```bash
cargo build --release -p xz-cli
```

This puts 23 programs in `target/release`. To try one without installing anything:

```bash
echo hello | ./target/release/xz | ./target/release/xz -dc
```

## Good to know

- Options, exit codes and messages follow the originals, so the upstream man pages apply. Copies
  are in [`man/man1`](https://github.com/dsemak/xz-rs/tree/main/man/man1): run
  `man -M "$PWD/man" xz` from the repository root.
- `xz` looks at the name it was started under. A link to it called `unxz` decompresses, and one
  called `xzcat` decompresses to standard output.
- `xz --version` prints `xz (xz-rs)` and this project's version. Scripts that need the
  compatible XZ Utils version can get it from `xz --robot --version`.
- `xzgrep`, `xzdiff`, `xzless` and `xzmore` are programs here, not shell scripts. They still run
  the system's `grep`, `diff`, `cmp`, `less` and `more`, and call the `xz` installed next to
  them, or the one in `PATH` if there is none.
- `xzgrep` and `xzdiff` also read gzip, bzip2 and other formats, provided the matching
  decompressor is installed.
- The tests run on Linux, macOS and Windows, but there are prebuilt programs only for Linux and macOS.
  On Windows, build from source.

The `xz_cli` library exists to share code between the programs. Don't depend on it from
elsewhere; use [`xz-pipeline`](https://crates.io/crates/xz-pipeline) for that.

## Tests and benchmarks

```bash
cargo test -p xz-cli
```

Some tests compare the output with other programs, such as `less` and `gzip`, and are skipped
when those aren't installed.

The benchmarks run these tools against the XZ Utils found in `PATH`. Build the release binaries
first:

```bash
cargo build --release -p xz-cli
```

```bash
cargo bench -p xz-cli
```

## License

[MIT](LICENSE). The man pages come from XZ Utils and are under the BSD Zero Clause License.
