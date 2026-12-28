//! Filter chains and their conversion to the form liblzma takes.

/// Single element of an encoder filter chain.
#[derive(Debug, Clone)]
pub struct FilterConfig {
    /// Which filter to apply.
    pub filter_type: FilterType,

    /// Optional filter-specific configuration.
    pub options: Option<FilterOptions>,
}

/// Filter-specific configuration payloads.
#[derive(Debug, Clone)]
pub enum FilterOptions {
    /// Options for LZMA1/LZMA2 filters.
    Lzma(LzmaOptions),

    /// Options for BCJ filters.
    Bcj(BcjOptions),

    /// Options for the delta filter.
    Delta(DeltaOptions),
}

/// Filter identifiers mirroring the constants in liblzma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum FilterType {
    /// `LZMA_FILTER_LZMA1`.
    Lzma1 = 0x4000_0000_0000_0001,

    /// `LZMA_FILTER_LZMA1EXT`.
    Lzma1Ext = 0x4000_0000_0000_0002,

    /// `LZMA_FILTER_LZMA2`.
    Lzma2 = 0x21,

    /// `LZMA_FILTER_X86`.
    X86 = 0x04,

    /// `LZMA_FILTER_POWERPC`.
    PowerPc = 0x05,

    /// `LZMA_FILTER_IA64`.
    Ia64 = 0x06,

    /// `LZMA_FILTER_ARM`.
    Arm = 0x07,

    /// `LZMA_FILTER_ARMTHUMB`.
    ArmThumb = 0x08,

    /// `LZMA_FILTER_ARM64`.
    Arm64 = 0x0A,

    /// `LZMA_FILTER_SPARC`.
    Sparc = 0x09,

    /// `LZMA_FILTER_RISCV`.
    RiscV = 0x0B,

    /// `LZMA_FILTER_DELTA`.
    Delta = 0x03,
}

impl FilterType {
    /// Every filter type, used to look up a filter ID.
    const ALL: [Self; 12] = [
        Self::Lzma1,
        Self::Lzma1Ext,
        Self::Lzma2,
        Self::X86,
        Self::PowerPc,
        Self::Ia64,
        Self::Arm,
        Self::ArmThumb,
        Self::Arm64,
        Self::Sparc,
        Self::RiscV,
        Self::Delta,
    ];

    /// Returns the numeric filter ID as expected by liblzma.
    fn to_lzma_id(self) -> u64 {
        self as u64
    }

    /// Returns the filter type with the numeric filter ID `id`, if it is known.
    fn from_lzma_id(id: u64) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|filter_type| filter_type.to_lzma_id() == id)
    }
}

impl FilterConfig {
    /// Converts a filter of a chain that liblzma has set up.
    ///
    /// # Returns
    ///
    /// The filter, or `None` if its filter ID isn't known.
    ///
    /// # Safety
    ///
    /// The options of `filter` must be NULL or point to the options structure of the filter
    /// type of its filter ID.
    pub(crate) unsafe fn from_raw(filter: &liblzma_sys::lzma_filter) -> Option<Self> {
        let filter_type = FilterType::from_lzma_id(filter.id)?;
        if filter.options.is_null() {
            return Some(Self {
                filter_type,
                options: None,
            });
        }

        // SAFETY: The caller guarantees that the options are of this filter type.
        let options = unsafe {
            match filter_type {
                FilterType::Lzma1 | FilterType::Lzma1Ext | FilterType::Lzma2 => {
                    let raw = &*filter.options.cast::<liblzma_sys::lzma_options_lzma>();
                    FilterOptions::Lzma(LzmaOptions::from_raw(raw))
                }
                FilterType::Delta => {
                    let raw = &*filter.options.cast::<liblzma_sys::lzma_options_delta>();
                    FilterOptions::Delta(DeltaOptions { distance: raw.dist })
                }
                FilterType::X86
                | FilterType::PowerPc
                | FilterType::Ia64
                | FilterType::Arm
                | FilterType::ArmThumb
                | FilterType::Arm64
                | FilterType::Sparc
                | FilterType::RiscV => {
                    let raw = &*filter.options.cast::<liblzma_sys::lzma_options_bcj>();
                    FilterOptions::Bcj(BcjOptions {
                        start_offset: raw.start_offset,
                    })
                }
            }
        };
        Some(Self {
            filter_type,
            options: Some(options),
        })
    }
}

/// Error in a filter chain given to [`parse_filter_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterChainError {
    /// liblzma's description of the error
    pub message: String,
    /// Position of the error in the filter chain string in bytes
    pub position: usize,
}

impl std::fmt::Display for FilterChainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FilterChainError {}

/// Parses a filter chain or a preset in the syntax of `xz --filters`, such as
/// `x86 lzma2:preset=9e,dict=32MiB` or `6e`, with `lzma_str_to_filters`.
///
/// # Parameters
///
/// - `input`: The filter chain string. Like a C string, it ends at the first NUL, if any.
/// - `all_filters`: Also accept LZMA1, which can't be used in `.xz` files.
///
/// # Errors
///
/// Returns the [`FilterChainError`] reported by liblzma if the string is invalid.
pub fn parse_filter_chain(
    input: &str,
    all_filters: bool,
) -> std::result::Result<Vec<FilterConfig>, FilterChainError> {
    let input = input.split('\0').next().unwrap_or_default();
    // Can't fail: the NUL characters have been cut off above.
    let input = std::ffi::CString::new(input).unwrap_or_default();
    crate::ffi::lzma_str_to_filters(&input, all_filters)
        .map_err(|(message, position)| FilterChainError { message, position })
}

/// Lists the filters the encoder supports and their options, one per line, as
/// `xz --filters-help` does (e.g. `delta:dist=<1-256>`).
///
/// # Errors
///
/// Returns [`crate::Error::MemError`] if memory allocation fails.
pub fn encoder_filters_help() -> crate::Result<String> {
    crate::ffi::lzma_str_list_encoder_filters()
}

/// Describes the filter chain `configs` as `xz -vv` shows it, e.g.
/// `--x86 --lzma2=dict=8MiB,lc=3,...`.
///
/// # Errors
///
/// Returns the liblzma error if the chain is empty or can't be described, or if memory
/// allocation fails.
pub fn encoder_filters_string(configs: &[FilterConfig]) -> crate::Result<String> {
    crate::ffi::lzma_str_from_encoder_filters(&prepare_filters(configs))
}

/// Compression mode offered by liblzma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum CompressionMode {
    /// Faster compression, lower ratio (`LZMA_MODE_FAST`).
    Fast = 1,
    /// Better ratio, slower (`LZMA_MODE_NORMAL`).
    Normal = 2,
}

impl From<CompressionMode> for liblzma_sys::lzma_mode {
    fn from(mode: CompressionMode) -> Self {
        match mode {
            CompressionMode::Fast => liblzma_sys::lzma_mode_LZMA_MODE_FAST,
            CompressionMode::Normal => liblzma_sys::lzma_mode_LZMA_MODE_NORMAL,
        }
    }
}

/// Match finder algorithms supported by liblzma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MatchFinder {
    /// Hash chain with 2-/3-byte hashing (`LZMA_MF_HC3`).
    Hc3 = 0x03,
    /// Hash chain with 2-/3-/4-byte hashing (`LZMA_MF_HC4`).
    Hc4 = 0x04,
    /// Binary tree with 2-byte hashing (`LZMA_MF_BT2`).
    Bt2 = 0x12,
    /// Binary tree with 2-/3-byte hashing (`LZMA_MF_BT3`).
    Bt3 = 0x13,
    /// Binary tree with 2-/3-/4-byte hashing (`LZMA_MF_BT4`).
    Bt4 = 0x14,
}

impl From<MatchFinder> for liblzma_sys::lzma_match_finder {
    fn from(mf: MatchFinder) -> Self {
        match mf {
            MatchFinder::Hc3 => liblzma_sys::lzma_match_finder_LZMA_MF_HC3,
            MatchFinder::Hc4 => liblzma_sys::lzma_match_finder_LZMA_MF_HC4,
            MatchFinder::Bt2 => liblzma_sys::lzma_match_finder_LZMA_MF_BT2,
            MatchFinder::Bt3 => liblzma_sys::lzma_match_finder_LZMA_MF_BT3,
            MatchFinder::Bt4 => liblzma_sys::lzma_match_finder_LZMA_MF_BT4,
        }
    }
}

/// Parameters for the LZMA1/LZMA2 filters exposed via liblzma.
#[derive(Debug, Clone)]
pub struct LzmaOptions {
    /// Dictionary size in bytes.
    pub dict_size: u32,

    /// Literal context bits.
    pub lc: u32,

    /// Literal position bits.
    pub lp: u32,

    /// Position bits used for match distances.
    pub pb: u32,

    /// Compression mode (`Fast` or `Normal`).
    pub mode: CompressionMode,

    /// Upper bound for search length when looking for matches.
    pub nice_len: u32,

    /// Match finder algorithm.
    pub mf: MatchFinder,

    /// Maximum search depth; 0 lets liblzma decide.
    pub depth: u32,

    /// Optional preset dictionary bytes.
    pub preset_dict: Option<Vec<u8>>,

    /// Extra flags used only by the LZMA1EXT format.
    pub ext_flags: u32,

    /// Uncompressed size low bits (LZMA1EXT).
    pub ext_size_low: u32,

    /// Uncompressed size high bits (LZMA1EXT).
    pub ext_size_high: u32,
}

impl LzmaOptions {
    /// Default dictionary size (8 MiB).
    const LZMA_DICT_SIZE_DEFAULT: u32 = 1 << 23;
    /// Default number of literal context bits.
    const LZMA_LC_DEFAULT: u32 = 3;
    /// Default number of literal position bits.
    const LZMA_LP_DEFAULT: u32 = 0;
    /// Default number of position bits.
    const LZMA_PB_DEFAULT: u32 = 2;
}

impl Default for LzmaOptions {
    fn default() -> Self {
        Self {
            dict_size: Self::LZMA_DICT_SIZE_DEFAULT,
            lc: Self::LZMA_LC_DEFAULT,
            lp: Self::LZMA_LP_DEFAULT,
            pb: Self::LZMA_PB_DEFAULT,
            mode: CompressionMode::Normal,
            nice_len: 64,
            mf: MatchFinder::Hc4,
            depth: 0, // 0 means automatic depth selection by liblzma
            preset_dict: None,
            ext_flags: 0,
            ext_size_low: 0,
            ext_size_high: 0,
        }
    }
}

impl From<&super::Lzma1Options> for LzmaOptions {
    fn from(options: &super::Lzma1Options) -> Self {
        Self::from_raw(options.as_raw())
    }
}

impl LzmaOptions {
    /// Converts the options of liblzma, without the preset dictionary and the options of
    /// LZMA1EXT.
    fn from_raw(raw: &liblzma_sys::lzma_options_lzma) -> Self {
        let mode = match raw.mode {
            liblzma_sys::lzma_mode_LZMA_MODE_FAST => CompressionMode::Fast,
            _ => CompressionMode::Normal,
        };
        let mf = match raw.mf {
            liblzma_sys::lzma_match_finder_LZMA_MF_HC3 => MatchFinder::Hc3,
            liblzma_sys::lzma_match_finder_LZMA_MF_BT2 => MatchFinder::Bt2,
            liblzma_sys::lzma_match_finder_LZMA_MF_BT3 => MatchFinder::Bt3,
            liblzma_sys::lzma_match_finder_LZMA_MF_BT4 => MatchFinder::Bt4,
            _ => MatchFinder::Hc4,
        };

        Self {
            dict_size: raw.dict_size,
            lc: raw.lc,
            lp: raw.lp,
            pb: raw.pb,
            mode,
            nice_len: raw.nice_len,
            mf,
            depth: raw.depth,
            preset_dict: None,
            ext_flags: 0,
            ext_size_low: 0,
            ext_size_high: 0,
        }
    }
}

/// Options for BCJ (Branch/Call/Jump) filters.
#[derive(Debug, Clone, Default)]
pub struct BcjOptions {
    /// Start offset added to converted branch targets.
    pub start_offset: u32,
}

/// Options for the delta pre-processing filter.
#[derive(Debug, Clone)]
pub struct DeltaOptions {
    /// Distance in bytes to look back when computing the delta.
    pub distance: u32,
}

impl Default for DeltaOptions {
    fn default() -> Self {
        Self { distance: 1 }
    }
}

/// Keeps allocated filter options alive for the duration of an FFI call.
pub(crate) enum OwnedFilterOptions {
    /// LZMA1/2 options and optional preset dictionary.
    Lzma {
        opts: Box<liblzma_sys::lzma_options_lzma>,
        _dict: Option<Box<[u8]>>,
    },
    /// BCJ filter options.
    Bcj(Box<liblzma_sys::lzma_options_bcj>),
    /// Delta filter options.
    Delta(Box<liblzma_sys::lzma_options_delta>),
}

/// Prepared filter chain plus the owned option storage.
pub(crate) struct RawFilters {
    /// The filter chain as expected by liblzma (terminated by `LZMA_VLI_UNKNOWN`).
    pub(crate) filters: Vec<liblzma_sys::lzma_filter>,
    /// Owned option buffers to ensure pointers remain valid.
    _owned: Vec<OwnedFilterOptions>,
}

impl RawFilters {
    /// Pointer to the filter chain for liblzma, valid while `self` is alive.
    pub(crate) fn as_ptr(&self) -> *const liblzma_sys::lzma_filter {
        if self.filters.is_empty() {
            std::ptr::null()
        } else {
            self.filters.as_ptr()
        }
    }
}

/// Calculates the memory usage of a raw encoder with the given filter chain, which is also
/// that of a single-threaded `.xz` or `.lzma` encoder apart from a small constant.
///
/// # Returns
///
/// The memory usage in bytes, or `None` if liblzma rejects the filter chain.
pub fn raw_encoder_memusage(configs: &[FilterConfig]) -> Option<u64> {
    crate::ffi::lzma_raw_encoder_memusage(&prepare_filters(configs))
}

/// Returns the default (and largest recommended) Block size of the multithreaded encoder
/// with the given filter chain.
///
/// # Returns
///
/// The Block size in bytes, or `None` if liblzma rejects the filter chain.
pub fn mt_block_size(configs: &[FilterConfig]) -> Option<u64> {
    crate::ffi::lzma_mt_block_size(&prepare_filters(configs))
}

/// Calculates the memory usage of a raw decoder with the given filter chain.
///
/// # Returns
///
/// The memory usage in bytes, or `None` if liblzma rejects the filter chain.
pub fn raw_decoder_memusage(configs: &[FilterConfig]) -> Option<u64> {
    crate::ffi::lzma_raw_decoder_memusage(&prepare_filters(configs))
}

/// Prepares a single-filter raw LZMA1 chain using already-validated encoder options.
pub(crate) fn prepare_lzma1_filters(
    options: &super::Lzma1Options,
    filter_type: FilterType,
) -> RawFilters {
    debug_assert!(matches!(
        filter_type,
        FilterType::Lzma1 | FilterType::Lzma1Ext
    ));

    let lzma_options = LzmaOptions::from(options);
    let (filter, owned) = create_lzma_filter(filter_type, Some(&lzma_options));

    RawFilters {
        filters: vec![
            filter,
            liblzma_sys::lzma_filter {
                id: u64::MAX,
                options: std::ptr::null_mut(),
            },
        ],
        _owned: vec![owned],
    }
}

/// Builds an LZMA1, LZMA1EXT or LZMA2 filter entry and the options it points to; `None`
/// gives the defaults.
fn create_lzma_filter(
    filter_type: FilterType,
    user_options: Option<&LzmaOptions>,
) -> (liblzma_sys::lzma_filter, OwnedFilterOptions) {
    use std::os::raw::c_void;

    let mut opts = Box::new(liblzma_sys::lzma_options_lzma {
        dict_size: LzmaOptions::LZMA_DICT_SIZE_DEFAULT,
        preset_dict: std::ptr::null(),
        preset_dict_size: 0,
        lc: LzmaOptions::LZMA_LC_DEFAULT,
        lp: LzmaOptions::LZMA_LP_DEFAULT,
        pb: LzmaOptions::LZMA_PB_DEFAULT,
        mode: liblzma_sys::lzma_mode_LZMA_MODE_NORMAL,
        nice_len: 64,
        mf: liblzma_sys::lzma_match_finder_LZMA_MF_HC4,
        depth: 0,
        ext_flags: 0,
        ext_size_low: 0,
        ext_size_high: 0,
        reserved_int4: 0,
        reserved_int5: 0,
        reserved_int6: 0,
        reserved_int7: 0,
        reserved_int8: 0,
        reserved_enum1: liblzma_sys::lzma_reserved_enum_LZMA_RESERVED_ENUM,
        reserved_enum2: liblzma_sys::lzma_reserved_enum_LZMA_RESERVED_ENUM,
        reserved_enum3: liblzma_sys::lzma_reserved_enum_LZMA_RESERVED_ENUM,
        reserved_enum4: liblzma_sys::lzma_reserved_enum_LZMA_RESERVED_ENUM,
        reserved_ptr1: std::ptr::null_mut(),
        reserved_ptr2: std::ptr::null_mut(),
    });

    // liblzma validates the ranges when the coder is initialized.
    let dict_owned = if let Some(lo) = user_options {
        opts.dict_size = lo.dict_size;
        opts.lc = lo.lc;
        opts.lp = lo.lp;
        opts.pb = lo.pb;
        opts.mode = lo.mode.into();
        opts.nice_len = lo.nice_len;
        opts.mf = lo.mf.into();
        opts.depth = lo.depth;
        opts.ext_flags = lo.ext_flags;
        opts.ext_size_low = lo.ext_size_low;
        opts.ext_size_high = lo.ext_size_high;

        let dict = lo
            .preset_dict
            .as_ref()
            .map(|v| v.clone().into_boxed_slice());
        if let Some(ref d) = dict {
            opts.preset_dict = d.as_ptr();
            #[allow(clippy::cast_possible_truncation)]
            {
                opts.preset_dict_size = d.len() as u32;
            }
        }
        dict
    } else {
        None
    };

    let owned = OwnedFilterOptions::Lzma {
        opts,
        _dict: dict_owned,
    };

    let opt_ptr = match &owned {
        OwnedFilterOptions::Lzma { opts, .. } => std::ptr::addr_of!(**opts) as *mut c_void,
        _ => unreachable!(),
    };

    let filter = liblzma_sys::lzma_filter {
        id: filter_type.to_lzma_id(),
        options: opt_ptr,
    };

    (filter, owned)
}

/// Builds a Delta filter entry and the options it points to; `None` gives the defaults.
fn create_delta_filter(
    user_options: Option<&DeltaOptions>,
) -> (liblzma_sys::lzma_filter, OwnedFilterOptions) {
    use std::os::raw::c_void;

    let mut opts = Box::new(liblzma_sys::lzma_options_delta {
        type_: liblzma_sys::lzma_delta_type_LZMA_DELTA_TYPE_BYTE,
        dist: DeltaOptions::default().distance,
        reserved_int1: 0,
        reserved_int2: 0,
        reserved_int3: 0,
        reserved_int4: 0,
        reserved_ptr1: std::ptr::null_mut(),
        reserved_ptr2: std::ptr::null_mut(),
    });

    if let Some(do_) = user_options {
        opts.dist = do_.distance;
    }

    let owned = OwnedFilterOptions::Delta(opts);

    let opt_ptr = match &owned {
        OwnedFilterOptions::Delta(opts) => std::ptr::addr_of!(**opts) as *mut c_void,
        _ => unreachable!(),
    };

    let filter = liblzma_sys::lzma_filter {
        id: FilterType::Delta.to_lzma_id(),
        options: opt_ptr,
    };

    (filter, owned)
}

/// Builds a BCJ filter entry and the options it points to; `None` gives the defaults.
fn create_bcj_filter(
    filter_type: FilterType,
    user_options: Option<&BcjOptions>,
) -> (liblzma_sys::lzma_filter, OwnedFilterOptions) {
    use std::os::raw::c_void;

    let mut opts = Box::new(liblzma_sys::lzma_options_bcj {
        start_offset: BcjOptions::default().start_offset,
    });

    if let Some(bo) = user_options {
        opts.start_offset = bo.start_offset;
    }

    let owned = OwnedFilterOptions::Bcj(opts);

    let opt_ptr = match &owned {
        OwnedFilterOptions::Bcj(opts) => std::ptr::addr_of!(**opts) as *mut c_void,
        _ => unreachable!(),
    };

    let filter = liblzma_sys::lzma_filter {
        id: filter_type.to_lzma_id(),
        options: opt_ptr,
    };

    (filter, owned)
}

/// Builds a filter chain terminated by `LZMA_VLI_UNKNOWN` together with the option buffers
/// it points to, which stay valid as long as the returned `RawFilters` is alive.
///
/// Options of the wrong kind for a filter are ignored and the filter gets its defaults.
pub(crate) fn prepare_filters(configs: &[FilterConfig]) -> RawFilters {
    let mut filters = Vec::with_capacity(configs.len() + 1);
    let mut owned = Vec::with_capacity(configs.len());

    for cfg in configs {
        let (filter, owned_opts) = match (cfg.filter_type, &cfg.options) {
            (FilterType::Lzma1 | FilterType::Lzma1Ext | FilterType::Lzma2, maybe) => {
                let lzma_opts = maybe.as_ref().and_then(|o| match o {
                    FilterOptions::Lzma(lo) => Some(lo),
                    _ => None,
                });
                create_lzma_filter(cfg.filter_type, lzma_opts)
            }

            (FilterType::Delta, maybe) => {
                let delta_opts = maybe.as_ref().and_then(|o| match o {
                    FilterOptions::Delta(do_) => Some(do_),
                    _ => None,
                });
                create_delta_filter(delta_opts)
            }

            (
                FilterType::X86
                | FilterType::PowerPc
                | FilterType::Ia64
                | FilterType::Arm
                | FilterType::ArmThumb
                | FilterType::Arm64
                | FilterType::Sparc
                | FilterType::RiscV,
                maybe,
            ) => {
                let bcj_opts = maybe.as_ref().and_then(|o| match o {
                    FilterOptions::Bcj(bo) => Some(bo),
                    _ => None,
                });
                create_bcj_filter(cfg.filter_type, bcj_opts)
            }
        };

        filters.push(filter);
        owned.push(owned_opts);
    }

    // `LZMA_VLI_UNKNOWN` terminates the chain.
    filters.push(liblzma_sys::lzma_filter {
        id: u64::MAX,
        options: std::ptr::null_mut(),
    });

    RawFilters {
        filters,
        _owned: owned,
    }
}
