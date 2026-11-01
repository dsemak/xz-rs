//! Build script for liblzma-sys
//!
//! This build script handles both system and vendored builds of liblzma,
//! with security checks for known vulnerabilities and support for patches.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "build/config.rs"]
mod config;

use config::{Target, Threading};

/// Feature macros required for liblzma functionality
///
/// These macros ensure that the corresponding source files expose
/// the functionality required by the safe wrapper (easy presets, filters,
/// integrity checks, etc.). Without them the build would succeed but calls
/// like `lzma_easy_encoder` would report `LZMA_OPTIONS_ERROR` because the
/// encoder paths remain disabled.
const LIBLZMA_FEATURE_MACROS: &[&str] = &[
    // Integrity checks
    "HAVE_CHECK_CRC32",
    "HAVE_CHECK_CRC64",
    "HAVE_CHECK_SHA256",
    // Decoder support
    "HAVE_DECODERS",
    "HAVE_DECODER_LZMA1",
    "HAVE_DECODER_LZMA2",
    "HAVE_DECODER_DELTA",
    "HAVE_DECODER_ARM",
    "HAVE_DECODER_ARM64",
    "HAVE_DECODER_ARMTHUMB",
    "HAVE_DECODER_IA64",
    "HAVE_DECODER_POWERPC",
    "HAVE_DECODER_SPARC",
    "HAVE_DECODER_X86",
    "HAVE_DECODER_RISCV",
    "HAVE_LZIP_DECODER",
    // Encoder support (required by the safe API)
    "HAVE_ENCODERS",
    "HAVE_ENCODER_LZMA1",
    "HAVE_ENCODER_LZMA2",
    "HAVE_ENCODER_DELTA",
    "HAVE_ENCODER_ARM",
    "HAVE_ENCODER_ARM64",
    "HAVE_ENCODER_ARMTHUMB",
    "HAVE_ENCODER_IA64",
    "HAVE_ENCODER_POWERPC",
    "HAVE_ENCODER_SPARC",
    "HAVE_ENCODER_X86",
    "HAVE_ENCODER_RISCV",
    // Match finders used by the default presets
    "HAVE_MF_BT2",
    "HAVE_MF_BT3",
    "HAVE_MF_BT4",
    "HAVE_MF_HC3",
    "HAVE_MF_HC4",
];

/// Represents the stability level of a liblzma version
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stability {
    Alpha,
    Beta,
    Stable,
}

impl Stability {
    /// Parse a stability token from the version header
    fn from_token(token: &str) -> Result<Self, String> {
        match token {
            "LZMA_VERSION_STABILITY_ALPHA" => Ok(Stability::Alpha),
            "LZMA_VERSION_STABILITY_BETA" => Ok(Stability::Beta),
            "LZMA_VERSION_STABILITY_STABLE" => Ok(Stability::Stable),
            other => Err(format!("unrecognized stability token: {other}")),
        }
    }

    /// Get the string suffix for this stability level
    fn suffix(self) -> &'static str {
        match self {
            Stability::Alpha => "alpha",
            Stability::Beta => "beta",
            Stability::Stable => "",
        }
    }

    /// Get a numeric ordinal for version comparison
    fn ordinal(self) -> u32 {
        match self {
            Stability::Alpha => 0,
            Stability::Beta => 1,
            Stability::Stable => 2,
        }
    }
}

/// Represents a semantic version with stability information
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Version {
    major: u32,
    minor: u32,
    patch: u32,
    stability: Stability,
}

impl Version {
    /// Create a new version
    const fn new(major: u32, minor: u32, patch: u32, stability: Stability) -> Self {
        Version {
            major,
            minor,
            patch,
            stability,
        }
    }

    /// Parse a version string (e.g., "5.4.1", "5.6.0alpha", "5.4.1-123-g456")
    #[cfg(feature = "pkg-config")]
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty version string".to_string());
        }

        // Split off any git suffix (e.g., "5.4.1-123-g456" -> "5.4.1")
        let core = trimmed.split('-').next().unwrap_or(trimmed);

        // Extract stability suffix
        let (body, stability) = if let Some(body) = core.strip_suffix("alpha") {
            (body, Stability::Alpha)
        } else if let Some(body) = core.strip_suffix("beta") {
            (body, Stability::Beta)
        } else {
            (core, Stability::Stable)
        };

        // Find the numeric portion (major.minor.patch)
        let numeric_len = body
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(body.len());
        let numeric = &body[..numeric_len];

        // Parse version components
        let mut parts = numeric.split('.');
        let major = parts
            .next()
            .ok_or_else(|| format!("invalid liblzma version: {raw}"))?
            .parse()
            .map_err(|_| format!("invalid major component in version: {raw}"))?;
        let minor = parts
            .next()
            .ok_or_else(|| format!("invalid liblzma version: {raw}"))?
            .parse()
            .map_err(|_| format!("invalid minor component in version: {raw}"))?;
        let patch = parts
            .next()
            .ok_or_else(|| format!("invalid liblzma version: {raw}"))?
            .parse()
            .map_err(|_| format!("invalid patch component in version: {raw}"))?;

        if parts.next().is_some() {
            return Err(format!("unexpected extra data in version: {raw}"));
        }

        Ok(Version::new(major, minor, patch, stability))
    }

    /// Convert to a numeric ordinal for comparison
    /// Format: MMMMMMMMNNNNPPPS where M=major, N=minor, P=patch, S=stability
    fn ordinal(self) -> u32 {
        self.major * 10_000_000 + self.minor * 10_000 + self.patch * 10 + self.stability.ordinal()
    }

    /// Format version as a display string
    fn display(self) -> String {
        let mut base = format!("{}.{}.{}", self.major, self.minor, self.patch);
        let suffix = self.stability.suffix();
        if !suffix.is_empty() {
            base.push_str(suffix);
        }
        base
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.ordinal().cmp(&other.ordinal())
    }
}

/// Complete version information including git metadata
struct VersionInfo {
    version: Version,
    commit_suffix: Option<String>,
    git_commit: Option<String>,
}

/// Information about a system-installed liblzma
struct SystemLibrary {
    include_paths: Vec<String>,
}

/// Information about a vendored liblzma build
struct VendoredBuild {
    include_paths: Vec<String>,
}

/// Information about a known vulnerable commit
struct VulnerableCommit {
    prefix: &'static str,
    cve: &'static str,
    note: &'static str,
}

/// Known vulnerable git commits that should be avoided
///
/// The prefixes are commit hashes (`git rev-parse vX.Y.Z^{commit}`), not tag
/// object hashes, because they are compared against `git rev-parse HEAD`.
const VULNERABLE_COMMITS: &[VulnerableCommit] = &[
    VulnerableCommit {
        prefix: "2d7d862e3ffa",
        cve: "CVE-2024-3094",
        note: "xz 5.6.0 release tarball shipped with a backdoor; avoid building from this commit",
    },
    VulnerableCommit {
        prefix: "fd1b975b7851",
        cve: "CVE-2024-3094",
        note: "xz 5.6.1 release tarball shipped with a backdoor; avoid building from this commit",
    },
];

fn main() {
    // Set up cargo rebuild triggers
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=lzma.h");
    println!("cargo:rerun-if-env-changed=LIBLZMA_SYS_ALLOW_UNSAFE");
    println!("cargo:rerun-if-env-changed=LIBLZMA_SYS_FORCE_LOCAL");

    if let Err(err) = run() {
        panic!("{err}");
    }
}

/// Main build logic
fn run() -> Result<(), String> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set by Cargo"));
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set by Cargo"));
    let allow_unsafe = env_flag("LIBLZMA_SYS_ALLOW_UNSAFE");
    let force_local = env_flag("LIBLZMA_SYS_FORCE_LOCAL");

    // Cargo treats a missing path as permanently stale, so only watch the
    // directories that exist. Directories are scanned recursively. The
    // `patches` directory ships with the crate; if it is deleted, patches
    // added to a recreated directory are not noticed until the build script
    // reruns for another reason.
    for watched in ["patches", "xz/src"] {
        if manifest_dir.join(watched).exists() {
            println!("cargo:rerun-if-changed={watched}");
        }
    }

    let patches = PatchSet::discover(&manifest_dir.join("patches"))?;

    // Try system liblzma first, unless patches are present or forced local build
    let system = if !patches.is_empty() {
        println!("cargo:warning=patches detected; forcing vendored liblzma build");
        None
    } else if force_local {
        None
    } else {
        let system = try_system_liblzma(allow_unsafe)?;
        if system.is_none() {
            println!(
                "cargo:warning=pkg-config did not yield a safe liblzma; trying vendored sources"
            );
        }
        system
    };

    // Fall back to vendored build if system library wasn't suitable. The
    // system include path list may legitimately be empty (e.g. headers in
    // /usr/include), so it cannot be used to detect a missing library.
    #[cfg_attr(not(feature = "bindgen"), allow(unused_variables))]
    let (include_paths, use_system_headers) = match system {
        Some(system) => (system.include_paths, true),
        None => {
            let vendored = build_vendored_liblzma(&out_dir, &manifest_dir, &patches, allow_unsafe)?;
            (vendored.include_paths, false)
        }
    };

    // Generate bindings if the feature is enabled
    #[cfg(feature = "bindgen")]
    generate_bindings(&out_dir, &include_paths, use_system_headers);

    Ok(())
}

/// Read a boolean switch from the environment (see [`config::flag_enabled`])
fn env_flag(name: &str) -> bool {
    config::flag_enabled(env::var_os(name).as_deref())
}

/// Attempt to use system-installed liblzma via pkg-config
#[cfg(feature = "pkg-config")]
fn try_system_liblzma(allow_unsafe: bool) -> Result<Option<SystemLibrary>, String> {
    let library = match pkg_config::Config::new().probe("liblzma") {
        Ok(info) => info,
        Err(err) => {
            println!("cargo:warning=pkg-config probe for liblzma failed: {err}");
            return Ok(None);
        }
    };

    // Verify the system library version is safe
    match library.version.as_str() {
        version_str if !version_str.is_empty() => {
            let version = Version::parse(version_str)?;
            if let Err(err) = ensure_version_safe(&version, allow_unsafe, "system liblzma") {
                println!("cargo:warning={err}; falling back to vendored liblzma");
                return Ok(None);
            }
        }
        _ => {
            println!("cargo:warning=pkg-config returned liblzma without version information; skipping CVE check");
        }
    }

    // Export include paths for cargo
    for path in &library.include_paths {
        println!("cargo:include={}", path.display());
    }

    let include_paths = library
        .include_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    Ok(Some(SystemLibrary { include_paths }))
}

/// Stub implementation when pkg-config feature is disabled
#[cfg(not(feature = "pkg-config"))]
fn try_system_liblzma(_allow_unsafe: bool) -> Result<Option<SystemLibrary>, String> {
    println!("cargo:warning=pkg-config feature disabled; skipping system liblzma detection");
    Ok(None)
}

/// Apply patches and validate version information
///
/// Returns the root of the XZ Utils tree to build from. Without patches this
/// is the vendored checkout itself. With patches, the checkout's `src/`
/// directory (the only part that is compiled) is copied to `OUT_DIR` and
/// patched there, so the source tree is never modified and every build
/// starts from pristine sources.
fn prepare_vendored_sources(
    out_dir: &Path,
    manifest_dir: &Path,
    patches: &PatchSet,
    allow_unsafe: bool,
) -> Result<(PathBuf, VersionInfo), String> {
    let vendored_dir = manifest_dir.join("xz");
    let staged_dir = out_dir.join("xz");

    // Drop the copy left by an earlier build, patched or not.
    if staged_dir.exists() {
        fs::remove_dir_all(&staged_dir).map_err(|err| {
            format!(
                "unable to remove stale patched sources at {}: {err}",
                staged_dir.display()
            )
        })?;
    }

    let xz_root = if patches.is_empty() {
        vendored_dir.clone()
    } else {
        copy_source_tree(&vendored_dir.join("src"), &staged_dir.join("src"))?;
        patches.apply(&staged_dir)?;
        staged_dir
    };

    // Read and validate version information
    let version_info = read_vendored_version(&xz_root, &vendored_dir)?;
    ensure_version_safe(&version_info.version, allow_unsafe, "vendored liblzma")?;
    ensure_commit_safe(version_info.git_commit.as_deref(), allow_unsafe)?;

    Ok((xz_root, version_info))
}

/// Recursively copy a directory of the XZ Utils source tree
fn copy_source_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to)
        .map_err(|err| format!("unable to create directory {}: {err}", to.display()))?;

    for entry in
        fs::read_dir(from).map_err(|err| format!("failed to read {}: {err}", from.display()))?
    {
        let entry =
            entry.map_err(|err| format!("failed to access entry in {}: {err}", from.display()))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_source_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(|err| {
                format!(
                    "unable to copy {} to {}: {err}",
                    source.display(),
                    target.display()
                )
            })?;
        }
    }

    Ok(())
}

/// Configure cargo linking for static liblzma
fn configure_linking(out_dir: &Path) {
    println!("cargo:rustc-link-lib=static=lzma");
    println!("cargo:rustc-link-search=native={}", out_dir.display());
}

/// Get the size of `size_t` for the target platform
fn get_sizeof_size_t() -> String {
    env::var("CARGO_CFG_TARGET_POINTER_WIDTH")
        .ok()
        .and_then(|width| match width.as_str() {
            "16" => Some("2".to_string()),
            "32" => Some("4".to_string()),
            "64" => Some("8".to_string()),
            "128" => Some("16".to_string()),
            _ => None,
        })
        .unwrap_or_else(|| std::mem::size_of::<usize>().to_string())
}

/// Configure `cc::Build` with feature macros and basic settings
fn configure_build_features(build: &mut cc::Build) {
    // Enable encoder/decoder support since we bypass liblzma's configure step
    for flag in LIBLZMA_FEATURE_MACROS {
        build.define(flag, "1");
    }

    build.define("ASSUME_RAM", "128");
}

/// Add source files to the build
fn add_source_files(build: &mut cc::Build, xz_root: &Path, target: &Target) -> Result<(), String> {
    let liblzma_src = xz_root.join("src/liblzma");
    for source in collect_liblzma_sources(&liblzma_src, target.threading())? {
        build.file(source);
    }

    if target.arch == "x86" && target.env != "msvc" {
        let check_dir = liblzma_src.join("check");
        build
            .file(check_dir.join("crc32_x86.S"))
            .file(check_dir.join("crc64_x86.S"));
    }

    let xz_common = xz_root.join("src/common");
    build
        .file(xz_common.join("tuklib_physmem.c"))
        .file(xz_common.join("tuklib_cpucores.c"));

    Ok(())
}

/// Configure target-specific settings
fn configure_target_specific(build: &mut cc::Build, target: &Target) {
    match target.threading() {
        Threading::Posix => {
            build.define("MYTHREAD_POSIX", "1");
            build.flag_if_supported("-pthread");
        }
        Threading::Vista => {
            build.define("MYTHREAD_VISTA", "1");
        }
        Threading::None => {}
    }

    for clock in target.clock_macros() {
        build.define(clock, "1");
    }

    if target.links_libpthread() {
        println!("cargo:rustc-link-lib=pthread");
    }
}

/// Select how tuklib detects the amount of RAM and the number of CPU cores
///
/// Upstream's configure and CMake scripts probe for these methods. Without
/// any `TUKLIB_PHYSMEM_*` / `TUKLIB_CPUCORES_*` macro, `lzma_physmem()` and
/// `lzma_cputhreads()` silently return 0.
fn configure_hardware_detection(build: &mut cc::Build, target: &Target) {
    let physmem = target.physmem_method();
    let cpucores = target.cpucores_method();

    for method in physmem.into_iter().chain(cpucores) {
        build.define(method, "1");
    }

    if cpucores == Some("TUKLIB_CPUCORES_SYSCTL") {
        build.define("HAVE_SYS_PARAM_H", "1");
    }

    // Keep tuklib symbols out of the global namespace, like upstream does.
    build.define("TUKLIB_SYMBOL_PREFIX", "lzma_");
}

/// Configure architecture-specific feature to enable optimizations
fn configure_cpu_features(build: &mut cc::Build, target: &Target) {
    if target.env != "msvc" {
        build.define("HAVE_FUNC_ATTRIBUTE_CONSTRUCTOR", "1");
    }

    match target.arch.as_str() {
        "x86_64" | "x86" => {
            build.define("TUKLIB_FAST_UNALIGNED_ACCESS", "1");
            build.define("HAVE___BUILTIN_BSWAPXX", "1");
            build.define("HAVE___BUILTIN_ASSUME_ALIGNED", "1");
            build.define("HAVE_USABLE_CLMUL", "1");

            if target.env != "msvc" {
                // GCC and Clang ship <cpuid.h>; __get_cpuid() checks that
                // CPUID exists and preserves EBX under PIC. MSVC uses the
                // __cpuid() intrinsic instead.
                build.define("HAVE_CPUID_H", "1");
            }

            if target.arch == "x86" && target.env != "msvc" {
                build.define("HAVE_CRC_X86_ASM", "1");
            }
        }
        "aarch64" => {
            build.define("TUKLIB_FAST_UNALIGNED_ACCESS", "1");
            build.define("HAVE___BUILTIN_BSWAPXX", "1");
            build.define("HAVE___BUILTIN_ASSUME_ALIGNED", "1");
            build.define("HAVE_ARM64_CRC32", "1");

            for detection in target.arm64_crc32_detection() {
                build.define(detection, "1");
            }
        }
        "loongarch64" => {
            build.define("TUKLIB_FAST_UNALIGNED_ACCESS", "1");
            build.define("HAVE___BUILTIN_BSWAPXX", "1");
            build.define("HAVE___BUILTIN_ASSUME_ALIGNED", "1");
            build.define("HAVE_LOONGARCH_CRC32", "1");
        }
        _ => {}
    }
}

/// Add include directories to the build
fn add_include_directories(build: &mut cc::Build, xz_root: &Path) {
    build
        .include(xz_root.join("src/common"))
        .include(xz_root.join("src/liblzma/api"))
        .include(xz_root.join("src/liblzma/common"))
        .include(xz_root.join("src/liblzma/lz"))
        .include(xz_root.join("src/liblzma/lzma"))
        .include(xz_root.join("src/liblzma/rangecoder"))
        .include(xz_root.join("src/liblzma/check"))
        .include(xz_root.join("src/liblzma/simple"))
        .include(xz_root.join("src/liblzma/delta"));
}

/// Configure package information and compiler flags
fn configure_package_info(build: &mut cc::Build, version_info: &VersionInfo, sizeof_size_t: &str) {
    let package_version = format!("\"{}\"", version_display(version_info));

    build
        .define("PACKAGE_NAME", "\"XZ Utils\"")
        .define("PACKAGE_VERSION", package_version.as_str())
        .define("LZMA_API_STATIC", "1")
        .define("SIZEOF_SIZE_T", sizeof_size_t)
        .define("HAVE_STDBOOL_H", "1")
        .define("HAVE__BOOL", "1")
        .define("HAVE_STDINT_H", "1")
        .define("_GNU_SOURCE", "1")
        .flag_if_supported("-std=c99")
        .warnings(false);
}

/// Build liblzma from vendored sources
fn build_vendored_liblzma(
    out_dir: &Path,
    manifest_dir: &Path,
    patches: &PatchSet,
    allow_unsafe: bool,
) -> Result<VendoredBuild, String> {
    let (xz_root, version_info) =
        prepare_vendored_sources(out_dir, manifest_dir, patches, allow_unsafe)?;

    configure_linking(out_dir);

    let sizeof_size_t = get_sizeof_size_t();
    let target = Target::from_env();
    let mut build = cc::Build::new();

    configure_build_features(&mut build);
    add_source_files(&mut build, &xz_root, &target)?;
    configure_target_specific(&mut build, &target);
    configure_hardware_detection(&mut build, &target);
    configure_cpu_features(&mut build, &target);
    add_include_directories(&mut build, &xz_root);
    configure_package_info(&mut build, &version_info, &sizeof_size_t);

    match build.try_compile("lzma") {
        Ok(()) => {}
        Err(err) => return Err(format!("failed to build vendored liblzma: {err}")),
    }

    // Exported to dependents as DEP_LZMA_ROOT and DEP_LZMA_INCLUDE.
    let api_dir = xz_root.join("src/liblzma/api");
    println!("cargo:root={}", out_dir.display());
    println!("cargo:include={}", api_dir.display());

    Ok(VendoredBuild {
        include_paths: vec![api_dir.to_string_lossy().to_string()],
    })
}

/// Format version information for display, including commit suffix if present
fn version_display(info: &VersionInfo) -> String {
    if let Some(suffix) = &info.commit_suffix {
        if !suffix.is_empty() {
            return format!("{}{}", info.version.display(), suffix);
        }
    }

    info.version.display()
}

/// Read version information from the vendored liblzma headers
///
/// The version is taken from the tree that is compiled (`xz_root`), while the
/// git commit comes from the vendored checkout (`git_dir`), which is the only
/// copy that carries git metadata.
fn read_vendored_version(xz_root: &Path, git_dir: &Path) -> Result<VersionInfo, String> {
    let header_path = xz_root.join("src/liblzma/api/lzma/version.h");
    let header = fs::read_to_string(&header_path).map_err(|err| {
        let mut message = format!(
            "unable to read liblzma version header at {}: {err}",
            header_path.display()
        );

        if err.kind() == io::ErrorKind::NotFound {
            message.push_str(
                "; ensure the vendored `xz` sources are checked out (run `git submodule update --init --recursive`)",
            );
        }

        message
    })?;

    let version = Version::new(
        parse_define_u32(&header, "LZMA_VERSION_MAJOR")?,
        parse_define_u32(&header, "LZMA_VERSION_MINOR")?,
        parse_define_u32(&header, "LZMA_VERSION_PATCH")?,
        Stability::from_token(&parse_define_token(&header, "LZMA_VERSION_STABILITY")?)?,
    );

    let commit_suffix = parse_define_string(&header, "LZMA_VERSION_COMMIT");
    let git_commit = read_git_commit(git_dir);

    Ok(VersionInfo {
        version,
        commit_suffix,
        git_commit,
    })
}

/// Parse a numeric #define from C header content
fn parse_define_u32(content: &str, name: &str) -> Result<u32, String> {
    let needle = format!("#define {name} ");

    content
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            if let Some(value_part) = trimmed.strip_prefix(&needle) {
                value_part.split_whitespace().next()
            } else {
                None
            }
        })
        .ok_or_else(|| format!("missing definition for {name}"))?
        .parse()
        .map_err(|_| format!("failed to parse numeric value for {name}"))
}

/// Parse a token #define from C header content
fn parse_define_token(content: &str, name: &str) -> Result<String, String> {
    let needle = format!("#define {name} ");

    content
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix(&needle)
                .and_then(|remainder| remainder.split_whitespace().next())
                .map(ToString::to_string)
        })
        .ok_or_else(|| format!("missing token for {name}"))
}

/// Parse a string #define from C header content (returns None if not found)
fn parse_define_string(content: &str, name: &str) -> Option<String> {
    let needle = format!("#define {name} ");

    content.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix(&needle)
            .and_then(|remainder| remainder.split_whitespace().next())
            .map(|token| token.trim_matches('"').to_string())
    })
}

/// Read the current git commit hash from a directory
fn read_git_commit(dir: &Path) -> Option<String> {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let hash = String::from_utf8_lossy(&status.stdout).trim().to_string();
    if hash.is_empty() {
        None
    } else {
        Some(hash)
    }
}

/// Check if a version is known to be vulnerable and handle accordingly
fn ensure_version_safe(version: &Version, allow_unsafe: bool, origin: &str) -> Result<(), String> {
    let report = |cve: &str, note: &str| {
        let message = format!(
            "{origin} resolved to liblzma {} which is vulnerable to {cve}: {note}",
            version.display()
        );
        if allow_unsafe {
            println!("cargo:warning={message} (allowed by LIBLZMA_SYS_ALLOW_UNSAFE)");
            Ok(())
        } else {
            Err(message)
        }
    };

    // Check for CVE-2024-3094 (backdoored releases) first, since these
    // releases are also covered by the ranges below
    let bad_2024_a = Version::new(5, 6, 0, Stability::Stable);
    let bad_2024_b = Version::new(5, 6, 1, Stability::Stable);
    if version == &bad_2024_a || version == &bad_2024_b {
        return report(
            "CVE-2024-3094",
            "5.6.0/5.6.1 release artifacts were backdoored; do not use these builds",
        );
    }

    // Check for CVE-2025-31115 (multi-threaded decoder use-after-free)
    let cve_2025_start = Version::new(5, 3, 3, Stability::Alpha);
    let cve_2025_fixed = Version::new(5, 8, 1, Stability::Stable);
    if version >= &cve_2025_start && version < &cve_2025_fixed {
        return report(
            "CVE-2025-31115",
            "multi-threaded decoder use-after-free; upgrade to >= 5.8.1 or apply upstream patch",
        );
    }

    // Check for CVE-2026-34743 (lzma_index_append() buffer overflow)
    let cve_2026_start = Version::new(5, 0, 0, Stability::Stable);
    let cve_2026_fixed = Version::new(5, 8, 3, Stability::Stable);
    if version >= &cve_2026_start && version < &cve_2026_fixed {
        return report(
            "CVE-2026-34743",
            "lzma_index_append() buffer overflow after decoding an empty Index; upgrade to >= 5.8.3 or apply upstream patch",
        );
    }

    // Check for GHSA-5qpq-xqfv-j9pg (invalid memory access when a decoder is
    // reinitialized after a memory allocation failure)
    let ghsa_5qpq_start = Version::new(5, 0, 0, Stability::Stable);
    let ghsa_5qpq_fixed = Version::new(5, 8, 4, Stability::Stable);
    if version >= &ghsa_5qpq_start && version < &ghsa_5qpq_fixed {
        return report(
            "GHSA-5qpq-xqfv-j9pg",
            ".lzma/.lz/auto/MicroLZMA decoder reinitialization after an allocation failure accesses invalid memory; upgrade to >= 5.8.4 or apply upstream patch",
        );
    }

    Ok(())
}

/// Check if a git commit is known to be vulnerable
fn ensure_commit_safe(commit: Option<&str>, allow_unsafe: bool) -> Result<(), String> {
    let Some(hash) = commit else {
        println!(
            "cargo:warning=unable to detect xz git commit; ensure vendored sources are trusted"
        );

        return Ok(());
    };

    for candidate in VULNERABLE_COMMITS {
        if hash.starts_with(candidate.prefix) {
            let message = format!(
                "vendored xz commit {hash} is blacklisted ({}) - {}",
                candidate.cve, candidate.note
            );

            if allow_unsafe {
                println!("cargo:warning={message} (allowed by LIBLZMA_SYS_ALLOW_UNSAFE)");
                return Ok(());
            }

            return Err(message);
        }
    }

    Ok(())
}

/// Manages a set of patch files to apply to vendored sources
struct PatchSet {
    files: Vec<PathBuf>,
}

impl PatchSet {
    /// Discover patch files in the given directory
    fn discover(dir: &Path) -> Result<Self, String> {
        if !dir.exists() {
            return Ok(PatchSet { files: Vec::new() });
        }

        let mut files = Vec::new();
        let entries = fs::read_dir(dir)
            .map_err(|err| format!("unable to read patches directory {}: {err}", dir.display()))?;

        for entry in entries {
            let entry = entry.map_err(|err| format!("error reading patches directory: {err}"))?;
            let path = entry.path();

            if entry
                .file_type()
                .map_err(|err| format!("unable to inspect {}: {err}", path.display()))?
                .is_file()
                && is_patch_file(&path)
            {
                files.push(path);
            }
        }

        // Sort patches to ensure consistent application order
        files.sort();
        Ok(PatchSet { files })
    }

    /// Check if there are no patches to apply
    fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Apply all patches in order to the XZ Utils tree at `xz_dir`
    ///
    /// The tree is expected to be a pristine copy of the checkout's `src/`
    /// directory, so patches may only modify files below it. The `--forward` only serves
    /// to make `patch` fail instead of prompting when a patch looks reversed
    /// or already applied. Patch paths are absolute because `-d` changes the
    /// working directory before `-i` is resolved.
    fn apply(&self, xz_dir: &Path) -> Result<(), String> {
        for patch in &self.files {
            println!("cargo:warning=applying patch {}", patch.display());
            let status = Command::new("patch")
                .args(["--forward", "-p1", "-d"])
                .arg(xz_dir)
                .arg("-i")
                .arg(patch)
                .stdin(Stdio::null())
                .status()
                .map_err(|err| format!("failed to invoke patch for {}: {err}", patch.display()))?;

            if !status.success() {
                return Err(format!(
                    "patch {} failed (patches may only modify files under xz/src)",
                    patch.display()
                ));
            }
        }
        Ok(())
    }
}

/// Check if a file appears to be a patch file based on its extension
fn is_patch_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(OsStr::to_str),
        Some("patch" | "diff")
    )
}

fn collect_liblzma_sources(base: &Path, threading: Threading) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    gather_c_sources(base, &mut files)?;

    files.retain(|path| {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let excluded = matches!(
            name,
            "crc32_tablegen.c"
                | "crc64_tablegen.c"
                | "crc_clmul_consts_gen.c"
                | "fastpos_tablegen.c"
                | "price_tablegen.c"
                | "crc32_small.c"
                | "crc64_small.c"
        );
        // The multithreaded coders and their output queue need mythread
        // primitives, so upstream only builds them when threading is enabled.
        let needs_threads = name.ends_with("_mt.c") || name == "outqueue.c";
        let unsupported = needs_threads && threading == Threading::None;
        !excluded && !unsupported
    });

    files.sort();
    Ok(files)
}

fn gather_c_sources(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|err| format!("failed to read {}: {err}", dir.display()))?
    {
        let entry =
            entry.map_err(|err| format!("failed to access entry in {}: {err}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            gather_c_sources(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("c") {
            out.push(path);
        }
    }

    Ok(())
}

/// Cargo rebuild triggers for bindings generated from the vendored headers
///
/// Like `bindgen::CargoCallbacks`, but included files below `OUT_DIR` are
/// not reported: those are the patched copies, which are rewritten on every
/// build, so tracking their timestamps would make Cargo rerun the build
/// script every time. Their originals are tracked via `xz/src` and the
/// patches themselves.
#[cfg(feature = "bindgen")]
#[derive(Debug)]
struct VendoredHeaderCallbacks {
    out_dir: PathBuf,
}

#[cfg(feature = "bindgen")]
impl bindgen::callbacks::ParseCallbacks for VendoredHeaderCallbacks {
    fn include_file(&self, filename: &str) {
        if !Path::new(filename).starts_with(&self.out_dir) {
            println!("cargo:rerun-if-changed={filename}");
        }
    }

    fn read_env_var(&self, key: &str) {
        println!("cargo:rerun-if-env-changed={key}");
    }
}

/// Generate Rust bindings for liblzma using bindgen
#[cfg(feature = "bindgen")]
fn generate_bindings(out_dir: &Path, include_paths: &[String], use_system_headers: bool) {
    // The `lzma.h` shim includes the headers of the vendored checkout, which
    // would bypass patches applied to the copy in OUT_DIR. Vendored builds
    // therefore parse the API header of the tree that was compiled.
    let (header, callbacks): (PathBuf, Box<dyn bindgen::callbacks::ParseCallbacks>) =
        match include_paths.first() {
            Some(api_dir) if !use_system_headers => (
                Path::new(api_dir).join("lzma.h"),
                Box::new(VendoredHeaderCallbacks {
                    out_dir: out_dir.to_path_buf(),
                }),
            ),
            _ => (
                PathBuf::from("lzma.h"),
                Box::new(bindgen::CargoCallbacks::new()),
            ),
        };

    let mut builder = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .parse_callbacks(callbacks)
        // Allow only liblzma symbols
        .allowlist_function("lzma_.*")
        .allowlist_type("lzma_.*")
        .allowlist_var("LZMA_.*")
        .allowlist_item("LZMA_.*")
        // Block problematic types
        .blocklist_type("max_align_t")
        // Configuration
        .size_t_is_usize(true)
        .layout_tests(false)
        // Disable documentation generation to avoid doctest compilation errors
        // from C comments that contain text interpreted as Rust code
        .generate_comments(false);

    // Add system header flag if using pkg-config
    if use_system_headers {
        builder = builder.clang_arg("-DPKG_CONFIG");
    }

    // Add include paths
    for path in include_paths {
        builder = builder.clang_arg(format!("-I{path}"));
    }

    let bindings = builder
        .generate()
        .expect("Unable to generate bindings for liblzma");

    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("Couldn't write bindings.rs to OUT_DIR");
}
