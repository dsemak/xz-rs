//! Fitting compression settings to the memory usage limit like upstream `xz` does.

use std::num::NonZeroU64;

use lzma_safe::encoder::options::raw_encoder_memusage;

use super::{
    lzma1, Compression, CompressionOptions, FilterConfig, FilterOptions, FilterType, LzmaOptions,
};
use crate::config::EncodeFormat;
use crate::error::{BackendError, Error, Result};
use crate::threading::Threading;

/// One mebibyte, the step in which the dictionary size is reduced.
const MIB: u32 = 1 << 20;

/// Amount of physical memory assumed if liblzma cannot determine it, like the default of
/// upstream's `--enable-assume-ram` configure option.
const ASSUME_RAM: u64 = 128 << 20;

/// A change made to the compression settings to keep the memory usage of the encoder within
/// the limit set with [`CompressionOptions::with_memlimit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemlimitAdjustment {
    /// The single-threaded encoder is used instead of the multi-threaded one, which changes
    /// the compressed output.
    SingleThreaded,

    /// The dictionary size of the LZMA1 or LZMA2 filter was reduced.
    DictSize {
        /// The adjusted filter, [`FilterType::Lzma1`] or [`FilterType::Lzma2`]
        filter: FilterType,
        /// Original dictionary size in bytes
        from: u32,
        /// Reduced dictionary size in bytes, a multiple of one mebibyte
        to: u32,
    },
}

/// Settings of the `.xz` encoder fitted to the memory usage limit.
pub(super) struct XzSetup {
    /// Number of threads of the multi-threaded encoder, or `None` for the single-threaded one
    pub(super) threads: Option<u32>,
    /// Filter chain of the single-threaded encoder, or `None` to use the preset
    pub(super) filters: Option<Vec<FilterConfig>>,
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
                self.fit_lzma1_to_memlimit(self.raw_lzma1_options()?, false)?;
                Ok(Vec::new())
            }
        }
    }

    /// Returns the settings of the `.xz` encoder fitted to the memory usage limit.
    ///
    /// The multi-threaded encoder is used with more than one thread or if it is forced (see
    /// [`Self::with_force_mt`]), unless the encoder must be able to flush (see
    /// [`Self::with_flush_on_timeout`]). A Block size or timeout alone doesn't select it.
    pub(super) fn xz_setup(&self) -> Result<XzSetup> {
        let threads = self.thread_count()?;
        let mut adjustments = Vec::new();

        if (threads > 1 || self.force_mt) && !self.flush_on_timeout {
            match self.fit_threads_to_memlimit(threads)? {
                Some(threads) => {
                    return Ok(XzSetup {
                        threads: Some(threads),
                        filters: None,
                        adjustments,
                    });
                }
                None => adjustments.push(MemlimitAdjustment::SingleThreaded),
            }
        }

        let mut filters = if self.filters.is_empty() {
            preset_filters(self.level)?
        } else {
            self.filters.clone()
        };
        let adjustment = match fit_filters_to_memlimit(&mut filters, self.limit(), self.auto_adjust)
        {
            Err(Error::MemlimitTooLow {
                required, limit, ..
            }) => {
                return Err(Error::MemlimitTooLow {
                    required,
                    limit,
                    adjustments,
                });
            }
            result => result?,
        };
        let filters = if adjustment.is_some() || !self.filters.is_empty() {
            Some(filters)
        } else {
            None
        };
        adjustments.extend(adjustment);

        Ok(XzSetup {
            threads: None,
            filters,
            adjustments,
        })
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
        let adjustment =
            fit_filters_to_memlimit(&mut filters, self.limit(), adjustable && self.auto_adjust)?;
        let options = match adjustment {
            Some(MemlimitAdjustment::DictSize { to, .. }) => options.with_dict_size(to),
            _ => options,
        };
        Ok((options, adjustment))
    }

    /// Reduces the number of threads of the multi-threaded encoder to meet the memory usage
    /// limit.
    ///
    /// # Returns
    ///
    /// The number of threads to use, or `None` if the single-threaded encoder must be used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemlimitTooLow`] if the limit cannot be met even with one thread and
    /// auto-adjusting is disabled, and [`BackendError::OptionsError`] if the memory usage of
    /// the encoder can't be calculated because its options are unsupported.
    fn fit_threads_to_memlimit(&self, mut threads: u32) -> Result<Option<u32>> {
        // Without an explicit limit, the number of threads chosen automatically is limited
        // by a soft limit that never makes the encoder fail or change its output.
        let soft_limit = self.memlimit.is_none()
            && matches!(self.threads, Threading::Auto | Threading::Exact(0));
        let limit = if soft_limit {
            default_mt_memlimit()
        } else {
            self.limit()
        };

        // Like upstream, options whose memory usage can't be calculated, such as a Block size
        // too large for the encoder, are unsupported.
        let mt_memusage = |threads| {
            self.mt_options(threads)
                .memusage()
                .ok_or(Error::Backend(BackendError::OptionsError))
        };
        let mut memusage = mt_memusage(threads)?;
        while memusage > limit && threads > 1 {
            threads -= 1;
            memusage = mt_memusage(threads)?;
        }

        if memusage <= limit || soft_limit {
            Ok(Some(threads))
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
/// physical memory (see [`total_ram`]) like in upstream `xz`.
///
/// Upstream uses it as the limit of the multi-threaded encoder with an automatic number of
/// threads and as the default of `--memlimit-mt-decompress`, the soft limit of the
/// multi-threaded decoder (see [`DecompressionOptions::with_memlimit`]).
///
/// [`DecompressionOptions::with_memlimit`]: super::DecompressionOptions::with_memlimit
pub fn default_mt_memlimit() -> u64 {
    let limit = total_ram() / 4;

    // A too high value may make a 32-bit process run out of address space.
    if cfg!(target_pointer_width = "32") {
        limit.min(1400 << 20)
    } else {
        limit
    }
}

/// Reduces the dictionary size of the LZMA1 or LZMA2 filter in `filters` in steps of one
/// mebibyte until the memory usage of the encoder doesn't exceed `limit`, like upstream `xz`.
///
/// # Returns
///
/// The adjustment, or `None` if the limit is met without one or the memory usage of the
/// filter chain cannot be calculated (in which case initializing the encoder fails).
///
/// # Errors
///
/// Returns [`Error::MemlimitTooLow`] if the limit is exceeded and `auto_adjust` is `false`,
/// the chain has no LZMA1 or LZMA2 filter or even a dictionary of one mebibyte needs too
/// much memory.
fn fit_filters_to_memlimit(
    filters: &mut [FilterConfig],
    limit: u64,
    auto_adjust: bool,
) -> Result<Option<MemlimitAdjustment>> {
    let Some(mut memusage) = raw_encoder_memusage(filters) else {
        return Ok(None);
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
        filter: filters[index].filter_type,
        from,
        to: dict_size,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Returns options for multi-threaded compression at preset level 9 with the given
    /// memory usage limit. The block size makes the encoder multi-threaded even if the host
    /// allows only one thread.
    fn level9_mt(limit: u64) -> CompressionOptions {
        level9(Threading::Exact(2), limit).with_block_size(NonZeroU64::new(64 << 20))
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
        assert!(setup.filters.is_none());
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
        let filters = setup.filters.unwrap();
        assert_eq!(dict_size(&filters), 4 << 20);
        assert!(raw_encoder_memusage(&filters).unwrap() <= LIMIT_50_MIB);
        assert_eq!(
            setup.adjustments,
            [MemlimitAdjustment::DictSize {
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
                    filter: FilterType::Lzma2,
                    from: 64 << 20,
                    to: 4 << 20,
                },
            ]
        );
    }

    /// The number of threads is reduced while that is enough to meet the limit.
    ///
    /// The number of threads is passed directly because the host may cap the requested one.
    #[test]
    fn number_of_threads_is_reduced() {
        let options = CompressionOptions::default().with_level(Compression::Level1);
        let one_thread = options.mt_options(1).memusage().unwrap();
        let two_threads = options.mt_options(2).memusage().unwrap();
        let three_threads = options.mt_options(3).memusage().unwrap();
        assert!(one_thread < two_threads && two_threads < three_threads);

        let options = options
            .with_threads(Threading::Exact(3))
            .with_memlimit(NonZeroU64::new(two_threads));

        assert_eq!(options.fit_threads_to_memlimit(3).unwrap(), Some(2));
    }

    /// With `--no-adjust`, upstream fails instead of changing the compressed output and
    /// reports the memory usage of the multi-threaded encoder with one thread.
    #[test]
    fn no_adjust_fails_when_threads_are_not_enough() {
        let options = level9_mt(10 << 20).with_auto_adjust(false);
        let required = options.mt_options(1).memusage().unwrap();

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
            fit_filters_to_memlimit(&mut filters, MIB.into(), true),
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

    /// The automatic number of threads is limited by a soft limit that never fails.
    #[test]
    fn automatic_threads_never_fail() {
        let options = CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_auto_adjust(false);

        assert!(options.memlimit_adjustments().unwrap().is_empty());
        let threads = options.thread_count().unwrap();
        let fitted = options
            .fit_threads_to_memlimit(threads)
            .unwrap()
            .expect("the soft limit must not switch to single-threaded mode");
        assert!(fitted <= threads);
        if fitted > 1 {
            let memusage = options.mt_options(fitted).memusage().unwrap();
            assert!(memusage <= default_mt_memlimit());
        }
    }
}
