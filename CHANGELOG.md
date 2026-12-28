# Changelog

## 0.1.1

The first release.

- `xz`, `xzdec`, `lzmainfo`, `xzgrep`, `xzdiff`, `xzless`, `xzmore` and their aliases, following
  XZ Utils 5.8.5, with man pages.
- `xz-pipeline`: compress and decompress between any reader and writer, blocking or with Tokio.
- `lzma-safe`: safe bindings to liblzma. It uses the `liblzma-sys` crate, which compiles liblzma 5.8.5
  and links it statically.

Prebuilt programs are available for Linux (glibc 2.35 or newer) and macOS (11 or newer), on x86-64
and ARM64.
