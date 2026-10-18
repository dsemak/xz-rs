//! Fitting compression settings to the memory usage limit like upstream `xz` does.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use lzma_safe::encoder::options::{raw_decoder_memusage, raw_encoder_memusage};

use super::{
    lzma1, Compression, CompressionOptions, FilterConfig, FilterOptions, FilterType, LzmaOptions,
};
use crate::config::EncodeFormat;
use crate::error::{BackendError, Error, Result};

/// One mebibyte, the step in which the dictionary size is reduced.
const MIB: u32 = 1 << 20;

/// Amount of physical memory assumed if liblzma cannot determine it, like the default of
/// upstream's `--enable-assume-ram` configure option.
const ASSUME_RAM: u64 = 128 << 20;

/// Amount of memory that upstream `xz` keeps free below a resource limit for itself, the
/// allocation overhead and, in the address space, the code.
const RESOURCE_LIMIT_MARGIN: u64 = 64 << 20;

/// A change made to the compression settings to keep the memory usage of the encoder within
/// the limit set with [`CompressionOptions::with_memlimit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemlimitAdjustment {
    /// The number of threads of the multi-threaded encoder was reduced, which doesn't change
    /// the compressed output.
    Threads {
        /// Original number of threads
        from: u32,
        /// Reduced number of threads
        to: u32,
        /// The limit that was met, which is that of multi-threaded coding (see
        /// [`default_mt_memlimit`]) if the number of threads is chosen automatically and no
        /// limit is set
        limit: u64,
    },

    /// The number of threads chosen automatically was reduced to one, but the multi-threaded
    /// encoder still exceeds the default limit of multi-threaded coding (see
    /// [`default_mt_memlimit`]). That limit is only used to reduce the number of threads, so
    /// the encoder is used anyway.
    SoftLimitExceeded {
        /// Original number of threads
        from: u32,
        /// Memory usage of the encoder with one thread in bytes
        required: u64,
        /// The default limit of multi-threaded coding in bytes
        limit: u64,
    },

    /// The single-threaded encoder is used instead of the multi-threaded one, which changes
    /// the compressed output.
    SingleThreaded,

    /// The dictionary size of the LZMA1 or LZMA2 filter was reduced.
    DictSize {
        /// Number of the filter chain of the filter, where 0 is the default chain and the
        /// others are those set with [`CompressionOptions::with_block_filters`]
        chain: u32,
        /// The adjusted filter, [`FilterType::Lzma1`] or [`FilterType::Lzma2`]
        filter: FilterType,
        /// Original dictionary size in bytes
        from: u32,
        /// Reduced dictionary size in bytes, a multiple of one mebibyte
        to: u32,
    },
}

/// Memory usage of the encoder and of the decoder with the compression settings before they
/// are fitted to the memory usage limit, which upstream `xz -vv` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Number of threads of the multi-threaded `.xz` encoder, or `None` if the
    /// single-threaded encoder is used
    pub threads: Option<u32>,
    /// Highest memory usage of the encoder with one of the filter chains, in bytes
    pub encoder: u64,
    /// Highest memory usage of the decoder with one of the filter chains, in bytes, or
    /// `None` if liblzma can't calculate it
    pub decoder: Option<u64>,
}

/// Settings of the `.xz` encoder fitted to the memory usage limit.
pub(super) struct XzSetup {
    /// Number of threads of the multi-threaded encoder, or `None` for the single-threaded one
    pub(super) threads: Option<u32>,
    /// Filter chains of the Blocks by number (see [`CompressionOptions::block_chains`]),
    /// whose dictionary sizes have been reduced for the single-threaded encoder if needed
    pub(super) chains: BTreeMap<u32, Vec<FilterConfig>>,
    /// Changes made to the settings
    adjustments: Vec<MemlimitAdjustment>,
}

impl CompressionOptions {
    /// Returns the changes made to the settings to meet the memory usage limit (see
    /// [`Self::with_memlimit`]) when the encoder is built.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemlimitTooLow`] if the limit cannot be met.
    ///
    /// Returns other errors if the options are invalid, as building the encoder would, such
    /// as [`BackendError::OptionsError`] if the multi-threaded `.xz` encoder doesn't support
    /// them.
    pub fn memlimit_adjustments(&self) -> Result<Vec<MemlimitAdjustment>> {
        match self.format {
            EncodeFormat::Xz => self.xz_setup().map(|setup| setup.adjustments),
            EncodeFormat::Lzma => {
                let (_, adjustment) =
                    self.fit_lzma1_to_memlimit(self.alone_lzma1_options()?, true)?;
                Ok(adjustment.into_iter().collect())
            }
            EncodeFormat::Raw => {
                self.fit_raw_filters_to_memlimit(self.raw_filters()?)?;
                Ok(Vec::new())
            }
        }
    }

    /// Returns the default filter chain before it is fitted to the memory usage limit: LZMA1
    /// with the options set with [`Self::with_lzma1_options`] or those of the preset in the
    /// `.lzma` format, and otherwise the custom chain (see [`Self::with_filters`]) or LZMA2
    /// with the options of the preset.
    ///
    /// # Errors
    ///
    /// Returns the error of the preset if it isn't supported.
    pub fn default_filters(&self) -> Result<Vec<FilterConfig>> {
        match self.format {
            EncodeFormat::Xz if self.filters.is_empty() => preset_filters(self.level),
            EncodeFormat::Xz => Ok(self.filters.clone()),
            EncodeFormat::Lzma => Ok(vec![FilterConfig {
                filter_type: FilterType::Lzma1,
                options: Some(FilterOptions::Lzma(LzmaOptions::from(
                    &self.alone_lzma1_options()?,
                ))),
            }]),
            EncodeFormat::Raw => self.raw_filters(),
        }
    }

    /// Returns the memory usage of the encoder and of the decoder with the filter chains of
    /// the Blocks (see [`Self::with_block_list`]), or with the default chain, before the
    /// settings are fitted to the memory usage limit.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::OptionsError`] if liblzma can't calculate the memory usage of
    /// the encoder, as it rejects the options, and the other errors of building the encoder
    /// with invalid options.
    pub fn memory_usage(&self) -> Result<MemoryUsage> {
        let chains = match self.format {
            EncodeFormat::Xz => self.block_chains()?,
            EncodeFormat::Lzma | EncodeFormat::Raw => {
                BTreeMap::from([(0, self.default_filters()?)])
            }
        };
        let threads = match self.format {
            EncodeFormat::Xz => {
                let threads = self.threads.count();
                self.uses_mt_encoder(threads).then_some(threads)
            }
            EncodeFormat::Lzma | EncodeFormat::Raw => None,
        };
        let encoder = match threads {
            Some(threads) => self.mt_memusage(threads, &chains)?,
            None => chains.values().try_fold(0, |highest, filters| {
                let memusage = raw_encoder_memusage(filters)
                    .ok_or(Error::Backend(BackendError::OptionsError))?;
                Ok::<_, Error>(highest.max(memusage))
            })?,
        };
        let decoder = chains.values().try_fold(0, |highest, filters| {
            raw_decoder_memusage(filters).map(|memusage| highest.max(memusage))
        });
        Ok(MemoryUsage {
            threads,
            encoder,
            decoder,
        })
    }

    /// Returns `true` if the multi-threaded `.xz` encoder is used with `threads` threads: with
    /// more than one thread, with an automatic number of threads, or if it is forced (see
    /// [`Self::with_force_mt`]), unless the encoder must be able to flush (see
    /// [`Self::with_flush_on_timeout`]).
    fn uses_mt_encoder(&self, threads: u32) -> bool {
        (threads > 1 || self.threads.is_automatic() || self.force_mt) && !self.flush_on_timeout
    }

    /// Returns the settings of the `.xz` encoder fitted to the memory usage limit.
    ///
    /// The multi-threaded encoder is used with more than one thread, with an automatic
    /// number of threads, or if it is forced (see [`Self::with_force_mt`]), unless the
    /// encoder must be able to flush (see [`Self::with_flush_on_timeout`]). A Block size or
    /// timeout alone doesn't select it.
    ///
    /// Like upstream, the number of threads is reduced until the multi-threaded encoder
    /// with each filter chain of the Blocks meets the limit, and the dictionary size is
    /// reduced separately for each filter chain that doesn't meet it.
    pub(super) fn xz_setup(&self) -> Result<XzSetup> {
        let threads = self.threads.count();
        let mut chains = self.block_chains()?;
        let mut adjustments = Vec::new();

        if self.uses_mt_encoder(threads) {
            match self.fit_threads_to_memlimit(threads, &chains)? {
                Some((threads, adjustment)) => {
                    return Ok(XzSetup {
                        threads: Some(threads),
                        chains,
                        adjustments: adjustment.into_iter().collect(),
                    });
                }
                None => adjustments.push(MemlimitAdjustment::SingleThreaded),
            }
        }

        let limit = self.limit();
        let too_low = |required, adjustments: &[MemlimitAdjustment]| Error::MemlimitTooLow {
            required,
            limit,
            adjustments: adjustments.to_vec(),
        };
        // Without adjusting, upstream reports the highest memory usage of the chains.
        if !self.auto_adjust {
            let required = chains
                .values()
                .filter_map(|filters| raw_encoder_memusage(filters));
            if let Some(required) = required.max().filter(|&required| required > limit) {
                return Err(too_low(required, &adjustments));
            }
        }
        for (&chain, filters) in &mut chains {
            match fit_filters_to_memlimit(chain, filters, limit, self.auto_adjust) {
                Ok(adjustment) => adjustments.extend(adjustment),
                Err(Error::MemlimitTooLow { required, .. }) => {
                    return Err(too_low(required, &adjustments));
                }
                Err(err) => return Err(err),
            }
        }

        Ok(XzSetup {
            threads: None,
            chains,
            adjustments,
        })
    }

    /// Checks the filter chain `filters` of the raw encoder against the memory usage limit.
    /// Like upstream, the settings are never adjusted in raw format.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemlimitTooLow`] if the limit is exceeded.
    pub(super) fn fit_raw_filters_to_memlimit(
        &self,
        mut filters: Vec<FilterConfig>,
    ) -> Result<Vec<FilterConfig>> {
        fit_filters_to_memlimit(0, &mut filters, self.limit(), false)?;
        Ok(filters)
    }

    /// Reduces the dictionary size of LZMA1 `options` to meet the memory usage limit if
    /// `adjustable` and auto-adjusting are enabled.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemlimitTooLow`] if the limit cannot be met.
    pub(super) fn fit_lzma1_to_memlimit(
        &self,
        options: lzma1::Lzma1Options,
        adjustable: bool,
    ) -> Result<(lzma1::Lzma1Options, Option<MemlimitAdjustment>)> {
        let mut filters = vec![FilterConfig {
            filter_type: FilterType::Lzma1,
            options: Some(FilterOptions::Lzma(LzmaOptions::from(&options))),
        }];
        let adjustment = fit_filters_to_memlimit(
            0,
            &mut filters,
            self.limit(),
            adjustable && self.auto_adjust,
        )?;
        let options = match adjustment {
            Some(MemlimitAdjustment::DictSize { to, .. }) => options.with_dict_size(to),
            _ => options,
        };
        Ok((options, adjustment))
    }

    /// Reduces the number of threads of the multi-threaded encoder with the filter chains of
    /// the Blocks `chains` to meet the memory usage limit.
    ///
    /// # Returns
    ///
    /// The number of threads to use with the adjustment made to it, if any, or `None` if the
    /// single-threaded encoder must be used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemlimitTooLow`] if the limit cannot be met even with one thread and
    /// auto-adjusting is disabled, and [`BackendError::OptionsError`] if the memory usage of
    /// the encoder can't be calculated because its options are unsupported.
    fn fit_threads_to_memlimit(
        &self,
        threads: u32,
        chains: &BTreeMap<u32, Vec<FilterConfig>>,
    ) -> Result<Option<(u32, Option<MemlimitAdjustment>)>> {
        // Without an explicit limit, the number of threads chosen automatically is limited
        // by a soft limit that never makes the encoder fail or change its output.
        let soft_limit = self.memlimit.is_none() && self.threads.is_automatic();
        let limit = if soft_limit {
            default_mt_memlimit()
        } else {
            self.limit()
        };

        let mut reduced = threads;
        let mut memusage = self.mt_memusage(reduced, chains)?;
        while memusage > limit && reduced > 1 {
            reduced -= 1;
            memusage = self.mt_memusage(reduced, chains)?;
        }

        if memusage <= limit {
            let adjustment = (reduced < threads).then_some(MemlimitAdjustment::Threads {
                from: threads,
                to: reduced,
                limit,
            });
            Ok(Some((reduced, adjustment)))
        } else if soft_limit {
            let adjustment = MemlimitAdjustment::SoftLimitExceeded {
                from: threads,
                required: memusage,
                limit,
            };
            Ok(Some((reduced, Some(adjustment))))
        } else if self.auto_adjust {
            Ok(None)
        } else {
            Err(Error::MemlimitTooLow {
                required: memusage,
                limit,
                adjustments: Vec::new(),
            })
        }
    }

    /// Returns the highest memory usage of the multi-threaded encoder using `threads` threads
    /// with one of the filter chains of the Blocks `chains`.
    ///
    /// # Errors
    ///
    /// Like upstream, options whose memory usage can't be calculated, such as a Block size
    /// too large for the encoder, are unsupported: [`BackendError::OptionsError`].
    pub(super) fn mt_memusage(
        &self,
        threads: u32,
        chains: &BTreeMap<u32, Vec<FilterConfig>>,
    ) -> Result<u64> {
        chains.values().try_fold(0, |highest, filters| {
            let memusage = self
                .mt_options(threads, filters, chains)
                .memusage()
                .ok_or(Error::Backend(BackendError::OptionsError))?;
            Ok(highest.max(memusage))
        })
    }

    /// Returns the explicit memory usage limit, or `u64::MAX` if there is none.
    fn limit(&self) -> u64 {
        self.memlimit.map_or(u64::MAX, NonZeroU64::get)
    }
}

/// Returns the filter chain of the given preset.
pub(super) fn preset_filters(level: Compression) -> Result<Vec<FilterConfig>> {
    let options = lzma1::Lzma1Options::from_preset(level)?;
    Ok(vec![FilterConfig {
        filter_type: FilterType::Lzma2,
        options: Some(FilterOptions::Lzma(LzmaOptions::from(&options))),
    }])
}

/// Returns the amount of physical memory, or the amount upstream `xz` assumes by default if it
/// cannot be determined.
///
/// Upstream bases the default memory usage limit of multi-threaded coding on it, as well as
/// memory usage limits given as a percentage, such as `--memlimit=50%`.
pub fn total_ram() -> u64 {
    match lzma_safe::lzma_physmem() {
        0 => ASSUME_RAM,
        physmem => physmem,
    }
}

/// Returns the default memory usage limit of multi-threaded coding, a quarter of the
/// physical memory (see [`total_ram`]) like in upstream `xz`, lowered to stay within the
/// resource limits of the process on Unix like since XZ Utils 5.8.2.
///
/// Upstream uses it as the limit of the multi-threaded encoder with an automatic number of
/// threads and as the default of `--memlimit-mt-decompress`, the soft limit of the
/// multi-threaded decoder (see [`DecompressionOptions::with_memlimit`]).
///
/// [`DecompressionOptions::with_memlimit`]: super::DecompressionOptions::with_memlimit
pub fn default_mt_memlimit() -> u64 {
    let limit = fit_to_resource_limits(total_ram() / 4, &resource_limits());

    // A too high value may make a 32-bit process run out of address space.
    if cfg!(target_pointer_width = "32") {
        limit.min(1400 << 20)
    } else {
        limit
    }
}

/// Lowers `limit` so that it stays [`RESOURCE_LIMIT_MARGIN`] below each of the resource
/// limits `resource_limits`, like upstream `xz`.
///
/// Exceeding a resource limit makes memory allocations fail, which makes liblzma fail
/// instead of using fewer threads. A resource limit that leaves no room at all lowers the
/// limit to one byte rather than to zero, which `--info-memory` treats specially.
fn fit_to_resource_limits(limit: u64, resource_limits: &[u64]) -> u64 {
    resource_limits
        .iter()
        .fold(limit, |limit, &resource_limit| {
            let available = if resource_limit > RESOURCE_LIMIT_MARGIN {
                resource_limit - RESOURCE_LIMIT_MARGIN
            } else {
                1
            };
            limit.min(available)
        })
}

/// Returns the soft limits of the data segment and the address space of the process that
/// are set, which upstream `xz` takes into account in the default memory usage limit of
/// multi-threaded coding (see [`default_mt_memlimit`]).
///
/// Upstream also checks `RLIMIT_VMEM` where it differs from `RLIMIT_AS`, but on all the
/// platforms that define it, it is the same limit. OpenBSD has no `RLIMIT_AS`.
#[cfg(unix)]
// `rlim_t` is `u64` only on some platforms: it is `u32` on 32-bit Linux and `i64` on FreeBSD.
#[allow(clippy::unnecessary_cast)]
fn resource_limits() -> Vec<u64> {
    let resources = [
        libc::RLIMIT_DATA,
        #[cfg(not(target_os = "openbsd"))]
        libc::RLIMIT_AS,
    ];

    // `RLIM_SAVED_CUR` and `RLIM_SAVED_MAX` mean that the limit doesn't fit in `rlim_t`,
    // which is no limit for us. They differ from `RLIM_INFINITY` only on AIX.
    let unlimited = [
        libc::RLIM_INFINITY,
        #[cfg(target_os = "aix")]
        libc::RLIM_SAVED_CUR,
        #[cfg(target_os = "aix")]
        libc::RLIM_SAVED_MAX,
    ];

    resources
        .into_iter()
        .filter_map(|resource| {
            let mut rlimit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `rlimit` is valid for writing.
            let result = unsafe { libc::getrlimit(resource, &mut rlimit) };
            // A limit that is set is never negative, even on FreeBSD, where `rlim_t` is
            // signed.
            (result == 0 && !unlimited.contains(&rlimit.rlim_cur)).then_some(rlimit.rlim_cur as u64)
        })
        .collect()
}

/// Returns the resource limits of the process that upstream `xz` takes into account,
/// none outside Unix.
#[cfg(not(unix))]
fn resource_limits() -> Vec<u64> {
    Vec::new()
}

/// Reduces the dictionary size of the LZMA1 or LZMA2 filter in the filter chain `chain`,
/// `filters`, in steps of one mebibyte until the memory usage of the encoder doesn't exceed
/// `limit`, like upstream `xz`.
///
/// # Returns
///
/// The adjustment, or `None` if the limit is met without one.
///
/// # Errors
///
/// Returns [`BackendError::OptionsError`] if the memory usage of the filter chain cannot be
/// calculated because liblzma doesn't support it, which upstream reports before
/// compressing anything.
///
/// Returns [`Error::MemlimitTooLow`] if the limit is exceeded and `auto_adjust` is `false`,
/// the chain has no LZMA1 or LZMA2 filter or even a dictionary of one mebibyte needs too
/// much memory.
fn fit_filters_to_memlimit(
    chain: u32,
    filters: &mut [FilterConfig],
    limit: u64,
    auto_adjust: bool,
) -> Result<Option<MemlimitAdjustment>> {
    let Some(mut memusage) = raw_encoder_memusage(filters) else {
        return Err(Error::Backend(BackendError::OptionsError));
    };
    if memusage <= limit {
        return Ok(None);
    }

    let too_low = |required| Error::MemlimitTooLow {
        required,
        limit,
        adjustments: Vec::new(),
    };
    if !auto_adjust {
        return Err(too_low(memusage));
    }
    let Some(index) = filters
        .iter()
        .position(|filter| matches!(filter.filter_type, FilterType::Lzma1 | FilterType::Lzma2))
    else {
        return Err(too_low(memusage));
    };

    // A filter without options uses the default ones.
    let filter = &mut filters[index];
    let from = match &filter.options {
        Some(FilterOptions::Lzma(options)) => options.dict_size,
        _ => {
            let options = LzmaOptions::default();
            let dict_size = options.dict_size;
            filter.options = Some(FilterOptions::Lzma(options));
            dict_size
        }
    };

    // Round down to full mebibytes first.
    let mut dict_size = from & !(MIB - 1);
    loop {
        if dict_size < MIB {
            return Err(too_low(memusage));
        }
        if let Some(FilterOptions::Lzma(options)) = &mut filters[index].options {
            options.dict_size = dict_size;
        }
        memusage =
            raw_encoder_memusage(filters).ok_or(Error::Backend(BackendError::OptionsError))?;
        if memusage <= limit {
            break;
        }
        dict_size -= MIB;
    }

    Ok(Some(MemlimitAdjustment::DictSize {
        chain,
        filter: filters[index].filter_type,
        from,
        to: dict_size,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threading::Threading;

    const LIMIT_50_MIB: u64 = 50 << 20;

    /// Returns the dictionary size of the first filter of `filters`.
    fn dict_size(filters: &[FilterConfig]) -> u32 {
        match &filters[0].options {
            Some(FilterOptions::Lzma(options)) => options.dict_size,
            other => panic!("unexpected filter options: {other:?}"),
        }
    }

    /// Returns options for compressing at preset level 9 with the given threading and
    /// memory usage limit.
    fn level9(threads: Threading, limit: u64) -> CompressionOptions {
        CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_threads(threads)
            .with_memlimit(NonZeroU64::new(limit))
    }

    /// Returns the memory usage of the multi-threaded encoder with `options` and `threads`
    /// threads.
    fn mt_memusage(options: &CompressionOptions, threads: u32) -> u64 {
        options
            .mt_memusage(threads, &options.block_chains().unwrap())
            .unwrap()
    }

    /// Returns options for multi-threaded compression with two threads at preset level 9
    /// with the given memory usage limit.
    fn level9_mt(limit: u64) -> CompressionOptions {
        level9(Threading::Exact(2), limit)
    }

    /// Like upstream, an automatic number of threads selects the multi-threaded encoder even
    /// with one thread, as on a host with one processor, whereas one explicit thread selects
    /// it only if it is forced. Flushing still requires the single-threaded encoder.
    #[test]
    fn automatic_threads_use_mt_encoder_with_one_thread() {
        for threads in [Threading::Auto, Threading::Exact(0)] {
            let options = CompressionOptions::default().with_threads(threads);
            assert!(options.uses_mt_encoder(1), "{threads:?}");
            assert!(options.xz_setup().unwrap().threads.is_some(), "{threads:?}");
            let options = options.with_flush_on_timeout(true);
            assert!(!options.uses_mt_encoder(1), "{threads:?}");
        }

        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        assert!(!options.uses_mt_encoder(1));
        assert!(options.with_force_mt(true).uses_mt_encoder(1));
    }

    /// Like upstream, an explicit number of threads is used as is, regardless of the number
    /// of processors of the host, unless the memory usage limit reduces it.
    #[test]
    fn explicit_threads_are_not_limited_by_processors() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(64));
        assert_eq!(options.memory_usage().unwrap().threads, Some(64));
        assert_eq!(options.xz_setup().unwrap().threads, Some(64));
        assert_eq!(options.memlimit_adjustments().unwrap(), []);

        let options = options.with_memlimit(NonZeroU64::new(8 << 30));
        assert_eq!(options.xz_setup().unwrap().threads, Some(49));
        assert_eq!(
            options.memlimit_adjustments().unwrap(),
            [MemlimitAdjustment::Threads {
                from: 64,
                to: 49,
                limit: 8 << 30,
            }]
        );
    }

    /// The default filter chain is the preset, LZMA1 in the `.lzma` format, unless a custom
    /// chain is set.
    #[test]
    fn default_filters_resolve_the_preset() {
        let types = |filters: &[FilterConfig]| -> Vec<FilterType> {
            filters.iter().map(|filter| filter.filter_type).collect()
        };
        let options = CompressionOptions::default().with_level(Compression::Level1);
        let filters = options.default_filters().unwrap();
        assert_eq!(types(&filters), [FilterType::Lzma2]);
        assert_eq!(dict_size(&filters), 1 << 20);

        let filters = options
            .clone()
            .with_format(EncodeFormat::Lzma)
            .default_filters()
            .unwrap();
        assert_eq!(types(&filters), [FilterType::Lzma1]);
        assert_eq!(dict_size(&filters), 1 << 20);

        let filters = options
            .with_filters(lzma2(Compression::Level0, 2 << 20))
            .default_filters()
            .unwrap();
        assert_eq!(types(&filters), [FilterType::Lzma2]);
        assert_eq!(dict_size(&filters), 2 << 20);
    }

    /// The memory usage is that of the settings before they are fitted to the limit, of the
    /// multi-threaded encoder if it is used.
    #[test]
    fn memory_usage_before_adjusting() {
        let preset = preset_filters(Compression::Level9).unwrap();
        let usage = level9(Threading::Exact(1), LIMIT_50_MIB)
            .memory_usage()
            .unwrap();
        assert_eq!(
            usage,
            MemoryUsage {
                threads: None,
                encoder: raw_encoder_memusage(&preset).unwrap(),
                decoder: raw_decoder_memusage(&preset),
            }
        );

        let options = level9(Threading::Exact(1), LIMIT_50_MIB).with_force_mt(true);
        let usage = options.memory_usage().unwrap();
        assert_eq!(usage.threads, Some(1));
        assert_eq!(usage.encoder, mt_memusage(&options, 1));
        assert!(usage.encoder > LIMIT_50_MIB);
    }

    /// Without a limit, nothing is adjusted and the preset is used as is.
    #[test]
    fn no_limit_keeps_single_threaded_preset() {
        let setup = CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_threads(Threading::Exact(1))
            .xz_setup()
            .unwrap();

        assert_eq!(setup.threads, None);
        assert_eq!(setup.chains.len(), 1);
        assert_eq!(dict_size(&setup.chains[&0]), 64 << 20);
        assert!(setup.adjustments.is_empty());
    }

    /// Like upstream `xz -T1 -9 --memlimit-compress=50MiB`, the 64 MiB dictionary is reduced
    /// to 4 MiB.
    #[test]
    fn single_threaded_dictionary_is_reduced() {
        let setup = level9(Threading::Exact(1), LIMIT_50_MIB)
            .xz_setup()
            .unwrap();

        assert_eq!(setup.threads, None);
        let filters = &setup.chains[&0];
        assert_eq!(dict_size(filters), 4 << 20);
        assert!(raw_encoder_memusage(filters).unwrap() <= LIMIT_50_MIB);
        assert_eq!(
            setup.adjustments,
            [MemlimitAdjustment::DictSize {
                chain: 0,
                filter: FilterType::Lzma2,
                from: 64 << 20,
                to: 4 << 20,
            }]
        );
    }

    /// Multi-threaded compression switches to single-threaded mode before the dictionary
    /// size is reduced.
    #[test]
    fn multi_threaded_switches_to_single_threaded() {
        let adjustments = level9_mt(LIMIT_50_MIB).memlimit_adjustments().unwrap();

        assert_eq!(
            adjustments,
            [
                MemlimitAdjustment::SingleThreaded,
                MemlimitAdjustment::DictSize {
                    chain: 0,
                    filter: FilterType::Lzma2,
                    from: 64 << 20,
                    to: 4 << 20,
                },
            ]
        );
    }

    /// The number of threads is reduced while that is enough to meet the limit.
    #[test]
    fn number_of_threads_is_reduced() {
        let options = CompressionOptions::default().with_level(Compression::Level1);
        let one_thread = mt_memusage(&options, 1);
        let two_threads = mt_memusage(&options, 2);
        let three_threads = mt_memusage(&options, 3);
        assert!(one_thread < two_threads && two_threads < three_threads);

        let options = options
            .with_threads(Threading::Exact(3))
            .with_memlimit(NonZeroU64::new(two_threads));

        let chains = options.block_chains().unwrap();
        let adjustment = MemlimitAdjustment::Threads {
            from: 3,
            to: 2,
            limit: two_threads,
        };
        assert_eq!(
            options.fit_threads_to_memlimit(3, &chains).unwrap(),
            Some((2, Some(adjustment)))
        );
    }

    /// With `--no-adjust`, upstream fails instead of changing the compressed output and
    /// reports the memory usage of the multi-threaded encoder with one thread.
    #[test]
    fn no_adjust_fails_when_threads_are_not_enough() {
        let options = level9_mt(10 << 20).with_auto_adjust(false);
        let required = mt_memusage(&options, 1);

        match options.memlimit_adjustments() {
            Err(Error::MemlimitTooLow {
                required: actual,
                limit,
                adjustments,
            }) => {
                assert_eq!(actual, required);
                assert_eq!(limit, 10 << 20);
                assert!(adjustments.is_empty());
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    /// With `--no-adjust`, the dictionary size is not reduced either.
    #[test]
    fn no_adjust_fails_when_single_threaded() {
        let options = level9(Threading::Exact(1), LIMIT_50_MIB).with_auto_adjust(false);
        let required = raw_encoder_memusage(&preset_filters(Compression::Level9).unwrap());

        assert!(matches!(
            options.memlimit_adjustments(),
            Err(Error::MemlimitTooLow { required: actual, .. }) if Some(actual) == required
        ));
    }

    /// If even a dictionary of one mebibyte needs too much memory, the memory usage with it
    /// is reported like upstream does.
    #[test]
    fn too_low_limit_fails() {
        let mut filters = preset_filters(Compression::Level9).unwrap();
        let mut smallest = filters.clone();
        if let Some(FilterOptions::Lzma(options)) = &mut smallest[0].options {
            options.dict_size = MIB;
        }
        let required = raw_encoder_memusage(&smallest).unwrap();

        assert!(matches!(
            fit_filters_to_memlimit(0, &mut filters, MIB.into(), true),
            Err(Error::MemlimitTooLow { required: actual, .. }) if actual == required
        ));
    }

    /// Like upstream, switching to single-threaded mode is reported even if the limit
    /// cannot be met after it.
    #[test]
    fn failure_reports_earlier_adjustments() {
        assert!(matches!(
            level9_mt(MIB.into()).memlimit_adjustments(),
            Err(Error::MemlimitTooLow { adjustments, .. })
                if adjustments == [MemlimitAdjustment::SingleThreaded]
        ));
    }

    /// The `.lzma` format adjusts the LZMA1 dictionary size, and raw format never adjusts.
    #[test]
    fn lzma1_formats() {
        let options = CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_check(super::super::IntegrityCheck::None)
            .with_memlimit(NonZeroU64::new(LIMIT_50_MIB));

        let adjustments = options
            .clone()
            .with_format(EncodeFormat::Lzma)
            .memlimit_adjustments()
            .unwrap();
        assert_eq!(
            adjustments,
            [MemlimitAdjustment::DictSize {
                chain: 0,
                filter: FilterType::Lzma1,
                from: 64 << 20,
                to: 4 << 20,
            }]
        );

        let raw = options
            .with_format(EncodeFormat::Raw)
            .with_lzma1_options(Some(
                lzma1::Lzma1Options::from_preset(Compression::Level9).unwrap(),
            ));
        assert!(matches!(
            raw.memlimit_adjustments(),
            Err(Error::MemlimitTooLow { .. })
        ));
    }

    /// The automatic number of threads is reduced to meet a soft limit. The number of
    /// threads is given explicitly, so many that the encoder exceeds the soft limit of any
    /// host, rather than chosen from the processors of the host.
    #[test]
    fn automatic_threads_are_reduced_to_soft_limit() {
        const THREADS: u32 = 4096;
        let options = CompressionOptions::default()
            .with_level(Compression::Level6)
            .with_auto_adjust(false);
        let chains = options.block_chains().unwrap();
        let limit = default_mt_memlimit();

        let (fitted, adjustment) = options
            .fit_threads_to_memlimit(THREADS, &chains)
            .unwrap()
            .expect("the soft limit must not switch to single-threaded mode");
        assert_eq!(
            adjustment,
            Some(MemlimitAdjustment::Threads {
                from: THREADS,
                to: fitted,
                limit,
            })
        );
        assert!(mt_memusage(&options, fitted) <= limit);
        assert!(mt_memusage(&options, fitted + 1) > limit);
    }

    /// The soft limit never makes the encoder fail: it is used with one thread even if it
    /// still exceeds the limit, as with a Block size so large that any host exceeds it.
    #[test]
    fn soft_limit_never_fails() {
        let options = CompressionOptions::default()
            .with_level(Compression::Level0)
            .with_block_size(NonZeroU64::new(1 << 40))
            .with_auto_adjust(false);
        let chains = options.block_chains().unwrap();

        assert_eq!(
            options.fit_threads_to_memlimit(4, &chains).unwrap(),
            Some((
                1,
                Some(MemlimitAdjustment::SoftLimitExceeded {
                    from: 4,
                    required: mt_memusage(&options, 1),
                    limit: default_mt_memlimit(),
                })
            ))
        );
    }

    /// Like upstream, the default limit of multi-threaded coding stays 64 MiB below each
    /// resource limit, but never drops to zero.
    #[test]
    fn default_limit_fits_resource_limits() {
        const GIB: u64 = 1 << 30;
        assert_eq!(fit_to_resource_limits(4 * GIB, &[]), 4 * GIB);
        assert_eq!(fit_to_resource_limits(4 * GIB, &[8 * GIB]), 4 * GIB);
        assert_eq!(
            fit_to_resource_limits(4 * GIB, &[4 * GIB + RESOURCE_LIMIT_MARGIN]),
            4 * GIB
        );
        assert_eq!(
            fit_to_resource_limits(4 * GIB, &[GIB]),
            GIB - RESOURCE_LIMIT_MARGIN
        );
        assert_eq!(
            fit_to_resource_limits(4 * GIB, &[2 * GIB, GIB, 3 * GIB]),
            GIB - RESOURCE_LIMIT_MARGIN
        );
        assert_eq!(
            fit_to_resource_limits(4 * GIB, &[RESOURCE_LIMIT_MARGIN + 1]),
            1
        );
        assert_eq!(fit_to_resource_limits(4 * GIB, &[RESOURCE_LIMIT_MARGIN]), 1);
        assert_eq!(fit_to_resource_limits(4 * GIB, &[0]), 1);
    }

    /// Returns the LZMA2 filter with the options of `level` and the dictionary size `dict`.
    fn lzma2(level: Compression, dict: u32) -> Vec<FilterConfig> {
        let mut filters = preset_filters(level).unwrap();
        if let Some(FilterOptions::Lzma(options)) = &mut filters[0].options {
            options.dict_size = dict;
        }
        filters
    }

    /// Like upstream, only the filter chains of the Block list are used, the multi-threaded
    /// encoder needs to meet the limit with each of them, and the dictionary size of each
    /// chain that exceeds the limit is reduced separately.
    #[test]
    fn block_filter_chains_are_fitted_separately() {
        let block = |chain| crate::options::BlockListEntry {
            chain,
            size: NonZeroU64::new(1 << 20).unwrap(),
        };
        let options = CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_block_filters(1, lzma2(Compression::Level1, 32 << 20))
            .with_block_filters(2, lzma2(Compression::Level1, 2 << 20))
            .with_block_filters(3, lzma2(Compression::Level1, 48 << 20))
            .with_block_list(vec![block(2), block(1), block(3), block(2)]);

        let chains = options.block_chains().unwrap();
        assert_eq!(chains.keys().copied().collect::<Vec<_>>(), [1, 2, 3]);
        let largest = (1..=3)
            .map(|chain| {
                let single = options.clone().with_block_list(vec![block(chain)]);
                mt_memusage(&single, 2)
            })
            .max()
            .unwrap();
        assert_eq!(mt_memusage(&options, 2), largest);

        let adjustments = options
            .with_threads(Threading::Exact(1))
            .with_memlimit(NonZeroU64::new(LIMIT_50_MIB))
            .memlimit_adjustments()
            .unwrap();
        assert_eq!(
            adjustments,
            [
                MemlimitAdjustment::DictSize {
                    chain: 1,
                    filter: FilterType::Lzma2,
                    from: 32 << 20,
                    to: 5 << 20,
                },
                MemlimitAdjustment::DictSize {
                    chain: 3,
                    filter: FilterType::Lzma2,
                    from: 48 << 20,
                    to: 5 << 20,
                },
            ]
        );
    }

    /// Like upstream, without auto-adjusting the highest memory usage of the filter chains
    /// is reported, and a chain of the Block list that isn't set is an error.
    #[test]
    fn block_filter_chain_errors() {
        let block = |chain| crate::options::BlockListEntry {
            chain,
            size: NonZeroU64::MIN,
        };
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_block_filters(1, lzma2(Compression::Level1, 32 << 20))
            .with_block_filters(2, lzma2(Compression::Level1, 48 << 20));
        let required = raw_encoder_memusage(&lzma2(Compression::Level1, 48 << 20));

        let limited = options
            .clone()
            .with_block_list(vec![block(1), block(2)])
            .with_memlimit(NonZeroU64::new(LIMIT_50_MIB))
            .with_auto_adjust(false);
        assert!(matches!(
            limited.memlimit_adjustments(),
            Err(Error::MemlimitTooLow { required: actual, .. }) if Some(actual) == required
        ));

        let missing = options.with_block_list(vec![block(1), block(4)]);
        assert!(matches!(
            missing.memlimit_adjustments(),
            Err(Error::InvalidOption(message))
                if message == "filter chain 4 is used by the Block list but not set"
        ));
    }
}
