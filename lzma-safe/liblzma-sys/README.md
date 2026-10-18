liblzma-sys
===========

Low-level FFI bindings to `liblzma` (XZ Utils) that power the higher level
`lzma-safe` crate. The build script is designed to be reproducible, offline,
and security-conscious while remaining convenient for day-to-day development.

What you get
------------

- **System-first linking:** `pkg-config` is used when available and the probed
  version passes our safety gate.
- **Vendored fallback:** A vendored copy of XZ Utils (`./xz`) is built when
  patches are present, the system copy is missing, or the caller forces it.
- **Pre-generated bindings:** `src/lzma_bindings.rs` ships in-tree for
  environments without `bindgen`; they can be regenerated with a helper script.
- **Security checks:** Known-bad CVEs/commits are blocked by default.
- **Workflow helpers:** Scripts automate binding regeneration, updating
  `xz/`, and smoke-testing the major build permutations.

Feature flags
-------------

- `pkg-config` *(default)* – allow `build.rs` to probe for a system liblzma via
  `pkg-config`.
- `bindgen` *(default in this repo)* – generate bindings at build time instead
  of using the pre-generated `src/lzma_bindings.rs`.

Environment variables
---------------------

- `LZMA_INCLUDE_DIR` – extra include directory passed to bindgen/clang
  invocations.
- `LIBLZMA_STATIC` – set to force the final link step to prefer
  `-l:static=lzma`.
- `LIBLZMA_SYS_FORCE_LOCAL` – disable system detection and always build the
  vendored copy (handy when shipping patched sources).
- `LIBLZMA_SYS_ALLOW_UNSAFE` – override the CVE guard rails. Use only when
  applying out-of-tree fixes to a vulnerable upstream release.

The two `LIBLZMA_SYS_*` switches are off when unset, empty, or `0`; any other
value turns them on.

Build flow in a nutshell
------------------------

1. **Detect patches:** Any `.patch`/`.diff` file in `patches/` makes the build
   pick the vendored lib unconditionally (see "Working with patches").
2. **Choose liblzma implementation:**
   - With `pkg-config` enabled and no patches, probe the system library.
   - Reject versions covering known CVEs.
   - The system library must include the lzip decoder (`lzma_lzip_decoder`),
     which XZ Utils builds unless configured with `--disable-lzip-decoder`.
   - If probing fails (or we are forced local) build `xz/` with the bundled
     `cc` configuration.
3. **Version hardening:** Vendored builds parse `xz/src/liblzma/api/lzma/version.h`
   and ensure the version/commit is not in the deny-list.
4. **Binding generation:** When the `bindgen` feature is active, regenerate
   bindings using the include paths discovered above; otherwise
   `src/lzma_bindings.rs` is used verbatim.

Vendored builds export `DEP_LZMA_ROOT` (the build output directory) and
`DEP_LZMA_INCLUDE` (the liblzma API headers that were compiled) to the build
scripts of dependent crates.

Tracked CVEs
------------

- **GHSA-5qpq-xqfv-j9pg** – invalid memory access when the `.lzma`, `.lz`,
  automatic or MicroLZMA decoder is reinitialized after a memory allocation
  failure, in 5.0.0 through 5.8.3; fixed in 5.8.4 / backports.
- **CVE-2026-34743** – `lzma_index_append()` buffer overflow after decoding an
  Index without Records, in 5.0.0 through 5.8.2; fixed in 5.8.3 / backports.
- **CVE-2025-31115** – multithreaded decoder use-after-free in 5.3.3alpha through
  5.8.0; fixed in 5.8.1 / backports.
- **CVE-2024-3094** – supply-chain backdoor in the 5.6.0/5.6.1 release tarballs.
- **CVE-2024-47611** – Windows argument injection in command-line tools (not a
  lib issue but documented for awareness).
- **CVE-2022-1271** – `xzgrep` command injection (scripts live in the vendored
  tree).

Scripts
-------

The `scripts/` directory contains small helpers to keep common workflows tidy:

- `generate-bindings.sh` – regenerates `src/lzma_bindings.rs` from the headers
  currently in use. Respects `LZMA_INCLUDE_DIR` and formats output with
  `rustfmt` when available.
- `update-vendored.sh` – checks out a specific XZ tag/commit in `./xz`, updates
  the build metadata in `Cargo.toml`, and refreshes the bindings. Usage:
  `./scripts/update-vendored.sh [--tag vX.Y.Z | --commit <sha>]`.
- `check-builds.sh` – runs `cargo check` across the four main build modes:
  system default, forced vendored, `bindgen`-only, and pre-generated bindings.

Working with patches
--------------------

Drop `.diff` or `.patch` files into the `patches/` directory. At build time the
`xz/src/` directory, the only part of the checkout that is compiled, is copied
into Cargo's `OUT_DIR` and the patches are applied there in sorted order with
`patch -p1` from the copy's root (paths look like `a/src/liblzma/...`). The
vendored sources are never modified and every rebuild starts from a pristine
tree; a patch that touches files outside `src/` fails the build. Because
patches force the vendored build path, the compiled library and the generated
bindings always reflect your modifications. Adding, removing, or editing a
patch triggers a rebuild. Keep the `patches/` directory itself in place: if it
is missing when the build script runs, Cargo is not told to watch it and
patches added later are only picked up once the build script reruns for
another reason (e.g. after `cargo clean -p liblzma-sys`).

Updating XZ Utils
-----------------

1. Decide which upstream git tag or commit to use.
2. Run `./scripts/update-vendored.sh --tag v5.8.4` (or `--commit <sha>`).
3. Inspect the diff (vendored sources, bindings, `Cargo.toml`).
4. Update the top-level workspace crates if desired, then run
   `./scripts/check-builds.sh` for sanity.

Generating bindings manually
----------------------------

When the `bindgen` feature is disabled you can still refresh the pre-generated
file to match the vendored headers:

```bash
LZMA_INCLUDE_DIR=/opt/liblzma/include \
  ./scripts/generate-bindings.sh
```

The output overwrites `src/lzma_bindings.rs` so remember to review the diff.

Testing build permutations
--------------------------

To exercise all supported configurations:

```bash
./scripts/check-builds.sh
```

This performs:

- `cargo check`
- `LIBLZMA_SYS_FORCE_LOCAL=1 cargo check`
- `cargo check --no-default-features --features bindgen`
- `cargo check --no-default-features`

Licensing
---------

- Crate glue code: MIT OR Apache-2.0.
- Vendored XZ sources: upstream licenses located under `xz/`.
