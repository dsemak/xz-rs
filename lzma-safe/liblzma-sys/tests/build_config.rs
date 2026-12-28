//! Target-specific configuration chosen by the build script
//!
//! Only the host target is actually compiled, so the choices for other
//! targets are checked here against what XZ Utils' build scripts select.

use std::ffi::OsStr;

#[allow(dead_code)]
#[path = "../build/config.rs"]
mod config;

use config::{Target, Threading};

/// Build a target description from `target_os`, `target_vendor`,
/// `target_arch` and a comma-separated `target_family` list
fn target(os: &str, vendor: &str, arch: &str, families: &str) -> Target {
    Target {
        os: os.to_string(),
        vendor: vendor.to_string(),
        arch: arch.to_string(),
        families: families.split(',').map(ToString::to_string).collect(),
        ..Target::default()
    }
}

fn linux() -> Target {
    target("linux", "unknown", "x86_64", "unix")
}

fn android() -> Target {
    target("android", "unknown", "aarch64", "unix")
}

fn macos() -> Target {
    target("macos", "apple", "aarch64", "unix")
}

fn windows() -> Target {
    target("windows", "pc", "x86_64", "windows")
}

fn emscripten() -> Target {
    target("emscripten", "unknown", "wasm32", "unix,wasm")
}

/// Test that an unset, empty or `0` switch is off.
#[test]
fn flag_is_off_when_unset_empty_or_zero() {
    assert!(!config::flag_enabled(None));
    assert!(!config::flag_enabled(Some(OsStr::new(""))));
    assert!(!config::flag_enabled(Some(OsStr::new("0"))));
}

/// Test that any other switch value is on.
#[test]
fn flag_is_on_for_other_values() {
    for value in ["1", "yes", "00", "true"] {
        assert!(config::flag_enabled(Some(OsStr::new(value))), "{value}");
    }
}

/// Test that Windows, including MinGW, uses native threads and no libpthread.
#[test]
fn windows_uses_native_threads_without_libpthread() {
    let windows = windows();
    assert_eq!(windows.threading(), Threading::Vista);
    assert!(!windows.links_libpthread());

    let mingw = Target {
        env: "gnu".to_string(),
        ..windows
    };
    assert_eq!(mingw.threading(), Threading::Vista);
}

/// Test that Unix targets use POSIX threads.
#[test]
fn unix_uses_posix_threads() {
    for unix in [
        linux(),
        macos(),
        target("freebsd", "unknown", "x86_64", "unix"),
    ] {
        assert_eq!(unix.threading(), Threading::Posix, "{}", unix.os);
        assert!(unix.links_libpthread(), "{}", unix.os);
    }
}

/// Test that Android, whose libc has the pthread API, doesn't link libpthread.
#[test]
fn android_does_not_link_libpthread() {
    let android = android();
    assert_eq!(android.threading(), Threading::Posix);
    assert!(!android.links_libpthread());
}

/// Test that Emscripten gets threads only with atomics.
#[test]
fn emscripten_needs_atomics_for_threads() {
    let plain = emscripten();
    assert_eq!(plain.threading(), Threading::None);
    assert!(!plain.links_libpthread());

    let atomics = Target {
        features: vec!["atomics".to_string(), "bulk-memory".to_string()],
        ..emscripten()
    };
    assert_eq!(atomics.threading(), Threading::Posix);
}

/// Test that targets with neither Unix nor Windows family have no threads.
#[test]
fn targets_without_an_os_family_have_no_threads() {
    let wasi = target("wasi", "unknown", "wasm32", "wasm");
    assert_eq!(wasi.threading(), Threading::None);

    let bare = target("none", "unknown", "aarch64", "");
    assert_eq!(bare.threading(), Threading::None);
}

/// Test that systems with `pthread_condattr_setclock()` use it with POSIX threads.
#[test]
fn clocks_use_condattr_setclock_with_posix_threads() {
    let all: &[&str] = &[
        "HAVE_CLOCK_GETTIME",
        "HAVE_CLOCK_MONOTONIC",
        "HAVE_PTHREAD_CONDATTR_SETCLOCK",
    ];
    for os in [
        "linux",
        "android",
        "freebsd",
        "netbsd",
        "openbsd",
        "dragonfly",
        "solaris",
        "illumos",
        "aix",
        "hurd",
        "haiku",
        "nto",
        "fuchsia",
        "cygwin",
    ] {
        let candidate = target(os, "unknown", "x86_64", "unix");
        assert_eq!(candidate.clock_macros(), all, "{os}");
    }

    let atomics = Target {
        features: vec!["atomics".to_string()],
        ..emscripten()
    };
    assert_eq!(atomics.clock_macros(), all);
}

/// Test that the other systems with `clock_gettime()` don't get `HAVE_PTHREAD_CONDATTR_SETCLOCK`.
#[test]
fn clocks_have_no_condattr_setclock_elsewhere() {
    let clock_gettime: &[&str] = &["HAVE_CLOCK_GETTIME", "HAVE_CLOCK_MONOTONIC"];
    for candidate in [
        macos(),
        target("ios", "apple", "aarch64", "unix"),
        target("l4re", "unknown", "x86_64", "unix"),
        target("redox", "unknown", "x86_64", "unix"),
        // Without threads there are no condition variables.
        emscripten(),
    ] {
        assert_eq!(candidate.clock_macros(), clock_gettime, "{}", candidate.os);
    }
}

/// Test that Windows and unknown systems get no clock macros.
#[test]
fn clocks_have_no_macro_on_windows_or_unknown_systems() {
    assert!(windows().clock_macros().is_empty());
    assert!(target("vxworks", "wrs", "x86_64", "unix")
        .clock_macros()
        .is_empty());
}

/// Test that RAM is detected with `sysconf()` where it exists.
#[test]
fn physmem_uses_sysconf_where_available() {
    for os in [
        "linux",
        "android",
        "freebsd",
        "netbsd",
        "openbsd",
        "dragonfly",
        "solaris",
        "illumos",
        "haiku",
        "hurd",
        "fuchsia",
        "emscripten",
    ] {
        let candidate = target(os, "unknown", "x86_64", "unix");
        assert_eq!(
            candidate.physmem_method(),
            Some("TUKLIB_PHYSMEM_SYSCONF"),
            "{os}"
        );
    }
    assert_eq!(macos().physmem_method(), Some("TUKLIB_PHYSMEM_SYSCONF"));
}

/// Test that AIX uses its own RAM detection.
#[test]
fn physmem_on_aix_uses_its_own_method() {
    let aix = target("aix", "ibm", "powerpc64", "unix");
    assert_eq!(aix.physmem_method(), Some("TUKLIB_PHYSMEM_AIX"));
}

/// Test that no RAM detection macro is set where tuklib handles the OS or no method exists.
#[test]
fn physmem_has_no_method_where_tuklib_detects_the_os_or_none_exists() {
    // Windows, Cygwin and QNX are detected by tuklib itself; Redox and
    // VxWorks lack `_SC_PHYS_PAGES`.
    for candidate in [
        windows(),
        target("cygwin", "pc", "x86_64", "unix"),
        target("nto", "pc", "x86_64", "unix"),
        target("redox", "unknown", "x86_64", "unix"),
        target("vxworks", "wrs", "x86_64", "unix"),
    ] {
        assert_eq!(candidate.physmem_method(), None, "{}", candidate.os);
    }
}

/// Test that CPU cores are detected in the order the configure script probes them.
#[test]
fn cpucores_follows_upstream_preference() {
    assert_eq!(
        linux().cpucores_method(),
        Some("TUKLIB_CPUCORES_SCHED_GETAFFINITY")
    );
    assert_eq!(
        android().cpucores_method(),
        Some("TUKLIB_CPUCORES_SCHED_GETAFFINITY")
    );
    assert_eq!(
        target("freebsd", "unknown", "x86_64", "unix").cpucores_method(),
        Some("TUKLIB_CPUCORES_CPUSET")
    );
    for candidate in [
        macos(),
        target("ios", "apple", "aarch64", "unix"),
        target("netbsd", "unknown", "x86_64", "unix"),
        target("openbsd", "unknown", "x86_64", "unix"),
        target("dragonfly", "unknown", "x86_64", "unix"),
    ] {
        assert_eq!(
            candidate.cpucores_method(),
            Some("TUKLIB_CPUCORES_SYSCTL"),
            "{}",
            candidate.os
        );
    }
    for os in ["solaris", "illumos", "haiku", "nto", "redox", "aix"] {
        assert_eq!(
            target(os, "unknown", "x86_64", "unix").cpucores_method(),
            Some("TUKLIB_CPUCORES_SYSCONF"),
            "{os}"
        );
    }
}

/// Test that no CPU core detection macro is set where tuklib handles the OS or no method exists.
#[test]
fn cpucores_has_no_method_where_tuklib_detects_the_os_or_none_exists() {
    for candidate in [
        windows(),
        target("cygwin", "pc", "x86_64", "unix"),
        target("vxworks", "wrs", "x86_64", "unix"),
    ] {
        assert_eq!(candidate.cpucores_method(), None, "{}", candidate.os);
    }
}

/// Test the run-time ARM64 CRC32 detection selected for each OS.
#[test]
fn arm64_crc32_detection_matches_upstream_probes() {
    let getauxval: &[&str] = &["HAVE_GETAUXVAL", "HAVE_HWCAP_CRC32"];
    assert_eq!(android().arm64_crc32_detection(), getauxval);
    assert_eq!(
        target("linux", "unknown", "aarch64", "unix").arm64_crc32_detection(),
        getauxval
    );
    assert_eq!(
        target("freebsd", "unknown", "aarch64", "unix").arm64_crc32_detection(),
        ["HAVE_ELF_AUX_INFO"]
    );
    assert_eq!(macos().arm64_crc32_detection(), ["HAVE_SYSCTLBYNAME"]);
    assert!(windows().arm64_crc32_detection().is_empty());
    assert!(target("openbsd", "unknown", "aarch64", "unix")
        .arm64_crc32_detection()
        .is_empty());
}
