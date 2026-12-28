#!/usr/bin/env bash
# Packs the release binaries, man pages and licenses into dist/xz-rs-<version>-<target>.tar.gz.
#
# Usage: package.sh <version> <target> [directory with the binaries]
set -euo pipefail

version="$1"
target="$2"
bin_dir="${3:-target/release}"

cd "$(dirname "${BASH_SOURCE[0]}")/../.."

name="xz-rs-${version}-${target}"
root="dist/${name}"
rm -rf "$root"
mkdir -p "$root/bin" "$root/share/man/man1"

for dir in xz-cli/bin/*/; do
  install -m 755 "${bin_dir}/$(basename "$dir")" "$root/bin/"
done
install -m 644 man/man1/*.1 "$root/share/man/man1/"
install -m 644 README.md CHANGELOG.md LICENSE "$root/"
# liblzma is linked into the binaries, and the man pages are upstream's.
install -m 644 third_party/xz/COPYING "$root/COPYING.xz-utils"
install -m 644 third_party/xz/COPYING.0BSD "$root/"

# Try the packaged programs, not the ones in the build directory.
bin="$PWD/$root/bin"
"$bin/xz" --version | grep -Fx "xz (xz-rs) ${version}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cp README.md "$tmp/sample"
"$bin/xz" -k -T2 "$tmp/sample"
"$bin/xz" -t "$tmp/sample.xz"
"$bin/xzdec" "$tmp/sample.xz" | cmp - README.md
"$bin/xzgrep" -q '^# xz-rs$' "$tmp/sample.xz"
"$bin/xz" --format=lzma -c README.md | "$bin/lzcat" | cmp - README.md

COPYFILE_DISABLE=1 tar -czf "dist/${name}.tar.gz" -C dist "$name"
rm -rf "$root"
echo "dist/${name}.tar.gz"
