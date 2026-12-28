# xz-rs

[![CI](https://github.com/dsemak/xz-rs/actions/workflows/rust.yml/badge.svg)](https://github.com/dsemak/xz-rs/actions/workflows/rust.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

The [XZ Utils](https://tukaani.org/xz/) command line tools, rewritten in Rust, plus the
library crates they are built on.

The compression itself is still done by liblzma, the C library from the XZ Utils project.
What's new here is everything around it: safe bindings, a streaming API for Rust programs,
and Rust versions of `xz`, `xzdec`, `xzgrep` and the rest. The tools aim to behave like
XZ Utils 5.8.5, down to exit codes and messages, so existing scripts should keep working.

This is an independent project. It isn't affiliated with or endorsed by the XZ Utils
maintainers, so please report problems with it [here](https://github.com/dsemak/xz-rs/issues)
and not to them.

## Installing the tools

Prebuilt archives for Linux (glibc) and macOS, on x86-64 and ARM64, are attached to each
[release](https://github.com/dsemak/xz-rs/releases). Unpack one and put its `bin` directory
on your `PATH`. The man pages are in `share/man`. The macOS programs aren't notarized, so if macOS
refuses to open them, run `xattr -dr com.apple.quarantine` on the unpacked directory.

Or install them with Cargo:

```bash
cargo install --locked xz-cli
```

This builds from source, so you'll need a recent stable Rust and a C compiler: `build-essential` on
Debian and Ubuntu, the Xcode command line tools on macOS, the Visual Studio Build Tools on Windows.
Cargo doesn't install the man pages.

The programs have the same names as the originals. If `~/.cargo/bin` comes first in your
`PATH`, `xz` will now mean this one.

## Using them

It's the `xz` you already know:

```bash
xz -T0 -9 backup.tar             # writes backup.tar.xz and removes backup.tar
xz -l backup.tar.xz              # sizes, ratio, integrity check
xz -dc backup.tar.xz | tar -xf - # unpack without a temporary file
xzgrep -i error app.log.xz       # search without unpacking
```

| Programs | What they do |
| --- | --- |
| `xz`, `unxz`, `xzcat`, `lzma`, `unlzma`, `lzcat` | Compress and decompress `.xz` and `.lzma`; `.lz` can be decompressed only |
| `xzdec`, `lzmadec` | Small decompressors that write to standard output |
| `lzmainfo` | Shows what's in an `.lzma` header |
| `xzgrep`, `xzdiff`, `xzcmp`, `xzless`, `xzmore` and their `lz*` aliases | Run `grep`, `diff`, `cmp`, `less` or `more` on compressed files |

## Using the crates

| Crate | Use it when |
| --- | --- |
| [`xz-pipeline`](xz-pipeline) | You have a reader and a writer and want to compress from one to the other, blocking or with Tokio. Start here. |
| [`lzma-safe`](lzma-safe) | You want to drive liblzma yourself, buffer by buffer, without writing `unsafe`. |
| [`xz-cli`](xz-cli) | It holds the programs above. Its library part is internal to them. |

For most programs, `xz-pipeline` is all you need:

```toml
[dependencies]
xz-pipeline = "0.1"
```

```rust
use std::fs::File;

use xz_pipeline::{options::CompressionOptions, pipeline::compress};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = File::open("notes.txt")?;
    let output = File::create("notes.txt.xz")?;

    let summary = compress(input, output, &CompressionOptions::default())?;
    println!("{} -> {} bytes", summary.bytes_read, summary.bytes_written);
    Ok(())
}
```

The API documentation is on docs.rs: [`xz-pipeline`](https://docs.rs/xz-pipeline),
[`lzma-safe`](https://docs.rs/lzma-safe). The docs for the main branch are at
[dsemak.github.io/xz-rs](https://dsemak.github.io/xz-rs/).

## Working on it

The tests use files from the XZ Utils sources, which are a git submodule in `third_party/xz`, so
clone with:

```bash
git clone --recurse-submodules https://github.com/dsemak/xz-rs.git
```

Then `cargo build` and `cargo test` work as usual.

liblzma comes from the [`liblzma-sys`](https://crates.io/crates/liblzma-sys) crate, maintained by the
[liblzma-rs](https://github.com/portable-network-archive/liblzma-rs) project. We always compile the
copy bundled with it and link it statically, so the version on your system doesn't matter. Before
updating the crate, check which XZ Utils release it bundles, and move the submodule and the man
pages to the same one.

To publish a release, set the new version in the root `Cargo.toml` (for the workspace and for its
crates under `workspace.dependencies`), add a section to [CHANGELOG.md](CHANGELOG.md) and push a tag
such as `v0.1.1`. The [release workflow](.github/workflows/release.yml) runs the tests, builds the
archives and leaves a draft release to look over and publish. The crates are published by hand with
`cargo publish --workspace`.

## The original project

- [XZ Utils home page](https://tukaani.org/xz/), including its
  [security advisories](https://github.com/tukaani-project/xz/security/advisories)
- [tukaani-project/xz](https://github.com/tukaani-project/xz), the official source repository,
  which is also our submodule
- [The .xz file format](https://tukaani.org/xz/xz-file-format.txt)
- [What happened with the 5.6.0 and 5.6.1 backdoor](https://tukaani.org/xz-backdoor/)

XZ Utils is the work of Lasse Collin and its other
[authors](https://github.com/tukaani-project/xz/blob/master/AUTHORS). None of this would exist
without them.

## License

The Rust code is under the [MIT license](LICENSE). liblzma and the man pages come from XZ Utils
and are under the BSD Zero Clause License; see
[COPYING](https://github.com/tukaani-project/xz/blob/v5.8.5/COPYING) in the upstream repository.
