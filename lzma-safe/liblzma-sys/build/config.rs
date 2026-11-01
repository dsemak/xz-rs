//! Target-specific configuration of the vendored liblzma build
//!
//! XZ Utils' configure and CMake scripts probe the build host for threading
//! support, for the clock functions and for the methods used to detect RAM,
//! CPU cores and CPU features. The vendored build has no configure step, so
//! this module picks the same settings from the target description Cargo
//! provides.
//!
//! The selection logic does not read the environment itself, so it can be
//! tested for targets other than the host (see `tests/build_config.rs`).

use std::env;
use std::ffi::OsStr;

/// Threading implementation compiled into the vendored liblzma
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Threading {
    /// POSIX threads (`MYTHREAD_POSIX`)
    Posix,
    /// Native Windows Vista+ threads (`MYTHREAD_VISTA`)
    Vista,
    /// No threading; the multithreaded coders are left out of the build
    None,
}

/// The parts of the Rust target description that affect the liblzma build
#[derive(Debug, Clone, Default)]
pub struct Target {
    /// `target_os`, e.g. `linux` or `macos`
    pub os: String,
    /// `target_vendor`, e.g. `apple` or `pc`
    pub vendor: String,
    /// `target_arch`, e.g. `x86_64` or `aarch64`
    pub arch: String,
    /// `target_env`, e.g. `gnu` or `msvc`
    pub env: String,
    /// `target_family` values; some targets (e.g. Emscripten) have several
    pub families: Vec<String>,
    /// Enabled `target_feature` values
    pub features: Vec<String>,
}

impl Target {
    /// Describe the target Cargo is building for
    pub fn from_env() -> Self {
        let var = |name: &str| env::var(name).unwrap_or_default();
        let list = |name: &str| split_list(&var(name));

        Target {
            os: var("CARGO_CFG_TARGET_OS"),
            vendor: var("CARGO_CFG_TARGET_VENDOR"),
            arch: var("CARGO_CFG_TARGET_ARCH"),
            env: var("CARGO_CFG_TARGET_ENV"),
            families: list("CARGO_CFG_TARGET_FAMILY"),
            features: list("CARGO_CFG_TARGET_FEATURE"),
        }
    }

    /// Check whether the target belongs to the given family (`unix`, `windows`, ...)
    pub fn has_family(&self, family: &str) -> bool {
        self.families.iter().any(|candidate| candidate == family)
    }

    /// Check whether the given target feature is enabled
    pub fn has_feature(&self, feature: &str) -> bool {
        self.features.iter().any(|candidate| candidate == feature)
    }

    /// Check whether the target is one of Apple's operating systems
    fn is_apple(&self) -> bool {
        self.vendor == "apple"
    }

    /// Check whether the target is a BSD other than Apple's
    fn is_bsd(&self) -> bool {
        matches!(
            self.os.as_str(),
            "freebsd" | "dragonfly" | "netbsd" | "openbsd"
        )
    }

    /// Select the threading implementation
    ///
    /// Like upstream's CMake build, native Windows threads are preferred
    /// over POSIX threads when both could be available. Emscripten only
    /// supports threads when atomics (and thus shared memory) are enabled;
    /// objects built with `-pthread` cannot be linked otherwise.
    pub fn threading(&self) -> Threading {
        if self.has_family("windows") {
            Threading::Vista
        } else if self.os == "emscripten" && !self.has_feature("atomics") {
            Threading::None
        } else if self.has_family("unix") {
            Threading::Posix
        } else {
            Threading::None
        }
    }

    /// Check whether the pthread API lives in a separate `libpthread`
    ///
    /// Bionic provides the pthread API in libc and ships no libpthread.
    pub fn links_libpthread(&self) -> bool {
        self.threading() == Threading::Posix && self.os != "android"
    }

    /// Select the macros that describe the clocks available to liblzma
    ///
    /// Upstream checks for `clock_gettime()` and `CLOCK_MONOTONIC` on every
    /// target, and for `pthread_condattr_setclock()` when POSIX threads are
    /// used. With all three, the condition variables of the multithreaded
    /// coders time out by the monotonic clock, so changing the system time
    /// does not affect them. With only the first two, `CLOCK_REALTIME` is
    /// used, as on Apple's systems. `HAVE_CLOCK_GETTIME` also adds a clock
    /// ID to every condition variable, which changes the memory usage that
    /// the multithreaded encoder reports. Windows needs no macro because
    /// its native threads do not use them.
    ///
    /// The lists follow the C libraries' declarations and the clock that
    /// Rust's standard library selects for its own condition variables.
    /// Android relies on the minimum API level of Rust's supported NDK
    /// being at least 21, where bionic introduced
    /// `pthread_condattr_setclock()`. L4Re and Redox stay on
    /// `CLOCK_REALTIME`, as in the standard library, until their support is
    /// confirmed.
    pub fn clock_macros(&self) -> &'static [&'static str] {
        const CLOCK_GETTIME: &[&str] = &["HAVE_CLOCK_GETTIME", "HAVE_CLOCK_MONOTONIC"];
        const CONDATTR_SETCLOCK: &[&str] = &[
            "HAVE_CLOCK_GETTIME",
            "HAVE_CLOCK_MONOTONIC",
            "HAVE_PTHREAD_CONDATTR_SETCLOCK",
        ];

        let has_condattr_setclock = self.is_bsd()
            || matches!(
                self.os.as_str(),
                "linux"
                    | "android"
                    | "solaris"
                    | "illumos"
                    | "aix"
                    | "hurd"
                    | "haiku"
                    | "nto"
                    | "fuchsia"
                    | "emscripten"
                    | "cygwin"
            );
        let has_clock_gettime = has_condattr_setclock
            || self.is_apple()
            || matches!(self.os.as_str(), "l4re" | "redox");

        if has_condattr_setclock && self.threading() == Threading::Posix {
            CONDATTR_SETCLOCK
        } else if has_clock_gettime {
            CLOCK_GETTIME
        } else {
            &[]
        }
    }

    /// Select how tuklib detects the amount of RAM (`TUKLIB_PHYSMEM_*`)
    ///
    /// Upstream tries the AIX method first and then `sysconf()`, which every
    /// listed system provides. Windows, Cygwin and QNX need no macro because
    /// tuklib detects them itself. Other targets get no macro and keep
    /// reporting 0, as an upstream build without a detected method would.
    pub fn physmem_method(&self) -> Option<&'static str> {
        if self.os == "aix" {
            return Some("TUKLIB_PHYSMEM_AIX");
        }

        let has_sysconf = self.is_apple()
            || self.is_bsd()
            || matches!(
                self.os.as_str(),
                "linux"
                    | "android"
                    | "l4re"
                    | "solaris"
                    | "illumos"
                    | "haiku"
                    | "hurd"
                    | "fuchsia"
                    | "emscripten"
            );
        has_sysconf.then_some("TUKLIB_PHYSMEM_SYSCONF")
    }

    /// Select how tuklib detects the number of CPU cores (`TUKLIB_CPUCORES_*`)
    ///
    /// The order matches upstream's probes: `sched_getaffinity()` honours
    /// CPU affinity masks, FreeBSD's cpuset is preferred over its
    /// `sysctl()`, `sysctl()` is used on Apple and the remaining BSDs, and
    /// `sysconf()` everywhere else it is known to exist. Windows and Cygwin
    /// need no macro because tuklib detects them itself.
    pub fn cpucores_method(&self) -> Option<&'static str> {
        if matches!(self.os.as_str(), "linux" | "android") {
            Some("TUKLIB_CPUCORES_SCHED_GETAFFINITY")
        } else if self.os == "freebsd" {
            Some("TUKLIB_CPUCORES_CPUSET")
        } else if self.is_apple() || self.is_bsd() {
            Some("TUKLIB_CPUCORES_SYSCTL")
        } else if matches!(
            self.os.as_str(),
            "aix"
                | "l4re"
                | "solaris"
                | "illumos"
                | "haiku"
                | "hurd"
                | "fuchsia"
                | "emscripten"
                | "nto"
                | "redox"
        ) {
            Some("TUKLIB_CPUCORES_SYSCONF")
        } else {
            None
        }
    }

    /// Select the macros that enable run-time detection of ARM64 CRC32
    /// support
    ///
    /// Without them only the generic CRC code is built, unless the compiler
    /// already assumes the instructions (`__ARM_FEATURE_CRC32`). Since XZ
    /// Utils 5.8.2, `getauxval()` is only used if `<sys/auxv.h>` also
    /// declares `HWCAP_CRC32`, which glibc 2.24+, musl and Bionic do. Older
    /// releases used `HWCAP_CRC32` under `HAVE_GETAUXVAL` alone, so they
    /// needed the same declaration.
    /// Windows is handled by liblzma itself. OpenBSD gained `elf_aux_info()`
    /// only in 7.6, so it is left without detection to keep older releases
    /// building.
    pub fn arm64_crc32_detection(&self) -> &'static [&'static str] {
        if matches!(self.os.as_str(), "linux" | "android") {
            &["HAVE_GETAUXVAL", "HAVE_HWCAP_CRC32"]
        } else if self.os == "freebsd" {
            &["HAVE_ELF_AUX_INFO"]
        } else if self.is_apple() {
            &["HAVE_SYSCTLBYNAME"]
        } else {
            &[]
        }
    }
}

/// Interpret the value of a boolean environment switch
///
/// Unset, empty and `0` values are treated as false so that `VAR=0` or
/// `VAR=` do not accidentally turn the switch on.
pub fn flag_enabled(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

/// Split one of Cargo's comma-separated `CARGO_CFG_*` lists
fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .filter(|item| !item.is_empty())
        .map(ToString::to_string)
        .collect()
}
