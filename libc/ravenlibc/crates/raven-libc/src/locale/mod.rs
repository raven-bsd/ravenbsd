// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<locale.h>`, `<langinfo.h>`, GNU gettext and XSI catalogs over `raven-libc-locale`.
//!
//! The process locale state and the intern table are shell statics; the per-thread selection
//! lives in the thread control block. `setlocale("")` resolves `LC_ALL`, `LC_*` and `LANG` and
//! loads the installed category data; an uninstalled name is rejected.

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::ops::{Deref, DerefMut};
use core::ptr;
#[cfg(test)]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::misc::{
    LC_ALL, LC_COLLATE, LC_CTYPE, LC_MESSAGES, LC_MONETARY, LC_NUMERIC, LC_TIME,
};
use raven_libc_abi::structs::Lconv;
use raven_libc_locale::LConvData;
use raven_libc_locale::collate::Collation;
use raven_libc_locale::data::{self, CategoryData, CtypeData, MessagesData, NumericData, TimeData};
use raven_libc_locale::gettext::Gettext;
use raven_libc_locale::langinfo::{CategorySource, nl_langinfo_loaded};
use raven_libc_locale::locale::{EnvSource, Locale, LocaleState, LocaleValidator, NameTable};

#[cfg(target_os = "none")]
use crate::ffi::platform;

const GLOBAL_SENTINEL: usize = usize::MAX;

struct ProcessEnv;

impl EnvSource for ProcessEnv {
    fn get(&self, name: &[u8]) -> Option<&[u8]> {
        #[cfg(target_os = "none")]
        {
            crate::stdlib::env_support::get(name)
        }
        #[cfg(not(target_os = "none"))]
        {
            host_env_get(name)
        }
    }
}

/// The empty environment used by the gettext domain and catalog path lookups.
pub(super) struct EmptyEnv;

impl EnvSource for EmptyEnv {
    fn get(&self, _name: &[u8]) -> Option<&[u8]> {
        None
    }
}

const CTYPE: usize = LC_CTYPE as usize;
const NUMERIC: usize = LC_NUMERIC as usize;
const TIME_CAT: usize = LC_TIME as usize;
const COLLATE: usize = LC_COLLATE as usize;
const MONETARY: usize = LC_MONETARY as usize;
const MESSAGES: usize = LC_MESSAGES as usize;

struct LockedState {
    lock: AtomicBool,
    state: UnsafeCell<Option<LocaleState>>,
}

// SAFETY: the spin word serialises every access.
unsafe impl Sync for LockedState {}

impl LockedState {
    const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            state: UnsafeCell::new(None),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut LocaleState) -> T) -> T {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the spin word gives exclusive access for the duration of the closure.
        let slot = unsafe { &mut *self.state.get() };
        if slot.is_none() {
            *slot = Some(LocaleState::new());
        }
        let result = match slot.as_mut() {
            Some(state) => f(state),
            None => {
                let mut temporary = LocaleState::new();
                f(&mut temporary)
            }
        };
        self.lock.store(false, Ordering::Release);
        result
    }
}

/// A small spin-locked map for the process-lifetime locale caches.
struct LockedMap<V> {
    lock: AtomicBool,
    map: UnsafeCell<BTreeMap<Vec<u8>, V>>,
}

// SAFETY: the spin word serialises every access to the map.
unsafe impl<V> Sync for LockedMap<V> {}

impl<V> LockedMap<V> {
    const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            map: UnsafeCell::new(BTreeMap::new()),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut BTreeMap<Vec<u8>, V>) -> T) -> T {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the spin word gives exclusive access for the duration of the closure.
        let map = unsafe { &mut *self.map.get() };
        let result = f(map);
        self.lock.store(false, Ordering::Release);
        result
    }
}

static STATE: LockedState = LockedState::new();
static DATA: LockedMap<&'static CategoryData> = LockedMap::new();
static LCONVS: LockedMap<&'static Lconv> = LockedMap::new();
static FALLBACK_SLOT: SyncCell<usize> = SyncCell(UnsafeCell::new(0));

/// The host build's environment table (the target reads the real `environ`).
#[cfg(not(target_os = "none"))]
static HOST_ENV: LockedMap<&'static [u8]> = LockedMap::new();

/// Replace the host build's environment table. Values are copied and kept for the process.
#[cfg(not(target_os = "none"))]
pub(crate) fn install_environment(entries: &[(&[u8], &[u8])]) {
    HOST_ENV.with(|map| {
        map.clear();
        for (name, value) in entries {
            let copied: &'static [u8] = Box::leak(value.to_vec().into_boxed_slice());
            map.insert(name.to_vec(), copied);
        }
    });
}

#[cfg(not(target_os = "none"))]
fn host_env_get(name: &[u8]) -> Option<&'static [u8]> {
    HOST_ENV.with(|map| map.get(name).copied())
}

/// A host file provider `(locale name, category file) -> bytes`.
#[cfg(not(target_os = "none"))]
type DataProvider = fn(&[u8], &[u8]) -> Option<Vec<u8>>;
#[cfg(not(target_os = "none"))]
static DATA_PROVIDER: AtomicUsize = AtomicUsize::new(0);

/// Install the host build's installed-locale file provider.
///
/// # Safety
/// The provider must return the bytes of the named installed category file, or `None`.
#[cfg(not(target_os = "none"))]
pub(crate) unsafe fn install_data_provider(provider: DataProvider) {
    DATA_PROVIDER.store(provider as usize, Ordering::Release);
}

#[cfg(not(target_os = "none"))]
type SlotProvider = unsafe fn() -> *mut usize;
#[cfg(not(target_os = "none"))]
static SLOT_PROVIDER: AtomicUsize = AtomicUsize::new(0);

/// Install the host build's per-thread locale slot provider.
///
/// # Safety
/// The provider must return the calling thread's live `usize` slot for as long as the process
/// runs. It is called on every locale lookup and must not allocate, take locks or call libc.
#[cfg(not(target_os = "none"))]
pub(crate) unsafe fn install_thread_slot(provider: SlotProvider) {
    SLOT_PROVIDER.store(provider as usize, Ordering::Release);
}

/// The calling thread's current locale pointer (`0` selects the process global locale).
fn thread_slot() -> *mut usize {
    #[cfg(target_os = "none")]
    {
        if raven_libc_tls::errno::thread_control_block_ready() {
            let tp = raven_libc_sys::tp::thread_pointer() as usize;
            if tp != 0 {
                let pthread = raven_libc_tls::tcb::tp_to_pthread(tp);
                if pthread != 0 {
                    // SAFETY: the thread pointer addresses the live TCB; `locale_ptr` is a live
                    // `usize` field of the calling thread's own block.
                    return unsafe {
                        (pthread as *mut u8)
                            .add(core::mem::offset_of!(raven_libc_tls::Pthread, locale_ptr))
                            .cast::<usize>()
                    };
                }
            }
        }
        FALLBACK_SLOT.0.get()
    }
    #[cfg(not(target_os = "none"))]
    {
        let provider = SLOT_PROVIDER.load(Ordering::Acquire);
        if provider != 0 {
            // SAFETY: `install_thread_slot` stores only a `SlotProvider`.
            let provider: SlotProvider = unsafe { core::mem::transmute(provider) };
            // SAFETY: the provider contract returns the calling thread's live slot.
            let slot = unsafe { provider() };
            if !slot.is_null() {
                return slot;
            }
        }
        FALLBACK_SLOT.0.get()
    }
}

/// The calling thread's selected locale pointer, `0` for `LC_GLOBAL_LOCALE`.
fn current_pointer() -> usize {
    // SAFETY: `thread_slot` returns the calling thread's live, writable slot.
    unsafe { *thread_slot() }
}

static LOCALE_BUF: SyncCell<[u8; 512]> = SyncCell(UnsafeCell::new([0; 512]));
static RETURN_BUF: SyncCell<Vec<u8>> = SyncCell(UnsafeCell::new(Vec::new()));

struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: the cells are process-global scratch for the single-threaded C return contracts; the
// per-thread locale selection itself lives in the thread control block, not here.
unsafe impl<T> Sync for SyncCell<T> {}

/// Copy `bytes` into the shell's C-string return buffer for the domain setters.
///
/// `textdomain` and the domain setters return strings the caller must not free; C allows the
/// next domain call to overwrite them. Translation results do not use this buffer: they point
/// into the catalog data that owns them, as NetBSD `dcngettext` does. The locale crate returns
/// slices without a terminator, so the copy adds it.
fn c_string(bytes: &[u8]) -> *mut c_char {
    // SAFETY: callers hold the gettext lock for the duration of the copy.
    let buffer = unsafe { &mut *RETURN_BUF.0.get() };
    buffer.clear();
    buffer.extend_from_slice(bytes);
    buffer.push(0);
    buffer.as_mut_ptr().cast::<c_char>()
}

fn current_locale() -> Locale {
    let pointer = current_pointer();
    if pointer == 0 || pointer == GLOBAL_SENTINEL {
        STATE.with(|state| state.global())
    } else {
        // SAFETY: every non-sentinel slot value came from `Box::into_raw` in `newlocale` or
        // `duplocale`. POSIX forbids freeing a locale object while a thread has it selected, so
        // the object is live for as long as the slot keeps the pointer.
        unsafe { *(pointer as *const Locale) }
    }
}

fn current_table() -> &'static NameTable {
    STATE.with(|state| {
        // SAFETY: the table lives in STATE for the process lifetime; the pointer is only used
        // while the state outlives the returned borrow (the shell is process-global).
        unsafe { &*(state.table() as *const NameTable) }
    })
}

fn locale_name(loc: &Locale, category: usize) -> &'static [u8] {
    match loc.cat.get(category) {
        Some(id) => current_table().name(*id),
        None => b"",
    }
}

/// The validated category data for `name`, cached for the process lifetime.
fn category_data(category: usize, name: &[u8]) -> Option<&'static CategoryData> {
    if category > MESSAGES || name.is_empty() {
        return None;
    }
    let mut key = Vec::with_capacity(name.len().saturating_add(1));
    key.push(category as u8);
    key.extend_from_slice(name);
    DATA.with(|map| {
        if let Some(value) = map.get(&key) {
            return Some(*value);
        }
        let parsed = load_category(category, name)?;
        let value: &'static CategoryData = Box::leak(Box::new(parsed));
        map.insert(key, value);
        Some(value)
    })
}

fn load_category(category: usize, name: &[u8]) -> Option<CategoryData> {
    if name == b"C" || name == b"POSIX" {
        return Some(data::builtin(category, false));
    }
    if name == b"C.UTF-8" {
        return Some(data::builtin(category, true));
    }
    let file = data::CATEGORY_FILES.get(category)?;
    let bytes = read_installed(name, file)?;
    data::parse_category(category, name, &bytes).ok()
}

fn read_installed(name: &[u8], file: &[u8]) -> Option<Vec<u8>> {
    #[cfg(not(target_os = "none"))]
    {
        let provider = DATA_PROVIDER.load(Ordering::Acquire);
        if provider == 0 {
            return None;
        }
        // SAFETY: `install_data_provider` stores only a `DataProvider`.
        let provider: DataProvider = unsafe { core::mem::transmute(provider) };
        // The provider contract returns the named category bytes.
        (provider)(name, file)
    }
    #[cfg(target_os = "none")]
    {
        let mut path = Vec::with_capacity(name.len().saturating_add(file.len()).saturating_add(20));
        path.extend_from_slice(b"/usr/share/locale/");
        path.extend_from_slice(name);
        path.push(b'/');
        path.extend_from_slice(file);
        ShellFiles::read_all(&path, 1 << 20)
    }
}

struct InstalledData;

impl LocaleValidator for InstalledData {
    fn available(&self, category: usize, name: &[u8]) -> bool {
        category_data(category, name).is_some()
    }
}

/// `MB_CUR_MAX` of the active `LC_CTYPE` locale.
pub(crate) fn mb_cur_max() -> usize {
    let loc = current_locale();
    match category_data(CTYPE, locale_name(&loc, CTYPE)) {
        Some(CategoryData::Ctype(data)) => data.mb_cur_max,
        _ => 1,
    }
}

/// The collation table of `loc`, or `None` when the data is not installed.
pub(crate) fn collation_for(loc: &Locale) -> Option<&'static Collation> {
    match category_data(COLLATE, locale_name(loc, COLLATE))? {
        CategoryData::Collate(table) => Some(table),
        _ => None,
    }
}

/// The calling thread's collation table.
pub(crate) fn current_collation() -> Option<&'static Collation> {
    collation_for(&current_locale())
}

/// The collation table of a `locale_t` argument (`NULL` and `LC_GLOBAL_LOCALE` mean current).
///
/// # Safety
/// `locale` is NULL, `LC_GLOBAL_LOCALE` or a live locale object from this module.
pub(crate) unsafe fn collation_for_object(locale: *mut c_void) -> Option<&'static Collation> {
    if locale.is_null() || locale as usize == GLOBAL_SENTINEL {
        return current_collation();
    }
    // SAFETY: the caller passes a live object from `newlocale`/`duplocale`.
    let loc = unsafe { *(locale.cast::<Locale>()) };
    collation_for(&loc)
}

/// `setlocale`.
///
/// # Safety
/// `name` is NULL or a NUL-terminated locale name.
pub(crate) unsafe extern "C" fn setlocale_impl(cat: c_int, name: *const c_char) -> *mut c_char {
    if !(0..=LC_ALL).contains(&cat) {
        return crate::ffi::ret::null(Errno(22));
    }
    let name = if name.is_null() {
        None
    } else {
        // SAFETY: the caller's C string contract.
        Some(unsafe { crate::ffi::cstr::slice(name) })
    };
    let result = STATE.with(|state| {
        state
            .setlocale_checked(cat as usize, name, &ProcessEnv, &InstalledData)
            .map(<[u8]>::to_vec)
    });
    match result {
        Some(bytes) => {
            // The returned pointer is valid until the next `setlocale`; the caller must not free
            // it. The shell buffer has room for the LC_ALL composite.
            // SAFETY: the buffer is only written here under the C return-value contract.
            let buffer = unsafe { &mut *LOCALE_BUF.0.get() };
            let copied = bytes.len().min(buffer.len().saturating_sub(1));
            if let (Some(dst), Some(src)) = (buffer.get_mut(..copied), bytes.get(..copied)) {
                dst.copy_from_slice(src);
            }
            if let Some(term) = buffer.get_mut(copied) {
                *term = 0;
            }
            buffer.as_mut_ptr().cast::<c_char>()
        }
        None => crate::ffi::ret::null(Errno(22)),
    }
}

/// `newlocale`.
///
/// # Safety
/// `name` is NUL terminated; `base` is NULL, `LC_GLOBAL_LOCALE` or a locale from this libc.
pub(crate) unsafe extern "C" fn newlocale_impl(
    mask: c_int,
    name: *const c_char,
    base: *mut c_void,
) -> *mut c_void {
    // FreeBSD `newlocale` treats a NULL name as `C`; an empty name selects the environment.
    let name: &[u8] = if name.is_null() {
        b"C"
    } else {
        // SAFETY: the name is NUL terminated.
        unsafe { crate::ffi::cstr::slice(name) }
    };
    let base_locale = if base.is_null() {
        None
    } else if base as usize == GLOBAL_SENTINEL {
        Some(STATE.with(|state| state.global()))
    } else {
        // SAFETY: non-sentinel base objects are Box<Locale> from this module.
        Some(unsafe { *(base.cast::<Locale>()) })
    };
    let mask = u32::try_from(mask).unwrap_or(u32::MAX);
    let value = STATE.with(|state| {
        state.newlocale_checked(mask, name, base_locale, &ProcessEnv, &InstalledData)
    });
    match value {
        Ok(locale) => Box::into_raw(Box::new(locale)).cast::<c_void>(),
        Err(_) => crate::ffi::ret::null(Errno(22)),
    }
}

/// `uselocale`.
///
/// A NULL `locale` is a query of the calling thread's selection and never changes it; the return
/// value is `LC_GLOBAL_LOCALE` when the thread selects the process locale.
///
/// # Safety
/// `locale` is `LC_GLOBAL_LOCALE`, NULL or a live locale object.
pub(crate) unsafe extern "C" fn uselocale_impl(locale: *mut c_void) -> *mut c_void {
    let slot = thread_slot();
    // SAFETY: `slot` is the calling thread's live slot.
    let old = unsafe { *slot };
    if !locale.is_null() {
        let new = if locale as usize == GLOBAL_SENTINEL {
            0
        } else {
            locale as usize
        };
        // SAFETY: as above; the store only touches this thread's slot.
        unsafe { *slot = new };
    }
    if old == 0 || old == GLOBAL_SENTINEL {
        GLOBAL_SENTINEL as *mut c_void
    } else {
        old as *mut c_void
    }
}

/// `duplocale`.
///
/// # Safety
/// `locale` is `LC_GLOBAL_LOCALE` or a locale object.
pub(crate) unsafe extern "C" fn duplocale_impl(locale: *mut c_void) -> *mut c_void {
    let value = if locale as usize == GLOBAL_SENTINEL || locale.is_null() {
        STATE.with(|state| state.global())
    } else {
        // SAFETY: non-sentinel objects are Box<Locale> from this module.
        unsafe { *(locale.cast::<Locale>()) }
    };
    Box::into_raw(Box::new(value)).cast::<c_void>()
}

/// `freelocale`.
///
/// FreeBSD's `freelocale` only drops the caller's reference. It never repairs or clears another
/// thread's selection, so freeing one thread's object leaves every other thread's locale live.
///
/// # Safety
/// `locale` is a locale object from `newlocale`/`duplocale`, not `LC_GLOBAL_LOCALE`.
pub(crate) unsafe extern "C" fn freelocale_impl(locale: *mut c_void) {
    if locale.is_null() || locale as usize == GLOBAL_SENTINEL {
        return;
    }
    // SAFETY: the pointer came from `Box::into_raw` in this module.
    drop(unsafe { Box::from_raw(locale.cast::<Locale>()) });
}

/// `localeconv`.
pub(crate) extern "C" fn localeconv_impl() -> *mut Lconv {
    lconv_for(&current_locale()) as *const Lconv as *mut Lconv
}

static FALLBACK_LCONV: Lconv = Lconv::ZERO;

fn lconv_for(loc: &Locale) -> &'static Lconv {
    let numeric = locale_name(loc, NUMERIC);
    let monetary = locale_name(loc, MONETARY);
    let mut key = Vec::with_capacity(
        numeric
            .len()
            .saturating_add(monetary.len())
            .saturating_add(1),
    );
    key.extend_from_slice(numeric);
    key.push(0);
    key.extend_from_slice(monetary);
    LCONVS.with(|map| {
        if let Some(value) = map.get(&key) {
            return *value;
        }
        let Some(CategoryData::Numeric(numeric_data)) = category_data(NUMERIC, numeric) else {
            return &FALLBACK_LCONV;
        };
        let Some(CategoryData::Monetary(monetary_data)) = category_data(MONETARY, monetary) else {
            return &FALLBACK_LCONV;
        };
        let mut target = Box::new(Lconv::ZERO);
        write_lconv(&mut target, &monetary_data.lconv(numeric_data));
        let value: &'static Lconv = Box::leak(target);
        map.insert(key, value);
        value
    })
}

fn write_lconv(target: &mut Lconv, data: &LConvData) {
    let pointers = [
        data.decimal_point,
        data.thousands_sep,
        data.grouping,
        data.int_curr_symbol,
        data.currency_symbol,
        data.mon_decimal_point,
        data.mon_thousands_sep,
        data.mon_grouping,
        data.positive_sign,
        data.negative_sign,
    ];
    for (index, value) in pointers.iter().enumerate() {
        if let Some(slot) = target.bytes.get_mut(index) {
            *slot = value.as_ptr() as u64;
        }
    }
    let chars = [
        data.int_frac_digits,
        data.frac_digits,
        data.p_cs_precedes,
        data.p_sep_by_space,
        data.n_cs_precedes,
        data.n_sep_by_space,
        data.p_sign_posn,
        data.n_sign_posn,
        data.int_p_cs_precedes,
        data.int_p_sep_by_space,
        data.int_n_cs_precedes,
        data.int_n_sep_by_space,
        data.int_p_sign_posn,
        data.int_n_sign_posn,
    ];
    let raw = target.bytes.as_mut_ptr().cast::<u8>();
    for (index, value) in chars.iter().enumerate() {
        // SAFETY: `struct lconv` is 96 bytes, ten pointers followed by fourteen chars; the
        // index is bounded by the array and 80 + 14 <= 96.
        unsafe { *raw.add(80usize.saturating_add(index)) = *value as u8 };
    }
}

/// The selected category data of one locale object.
struct SelectedData<'a> {
    loc: &'a Locale,
}

impl CategorySource for SelectedData<'_> {
    fn ctype(&self) -> Option<&'static CtypeData> {
        match category_data(CTYPE, locale_name(self.loc, CTYPE))? {
            CategoryData::Ctype(data) => Some(data),
            _ => None,
        }
    }

    fn numeric(&self) -> Option<&'static NumericData> {
        match category_data(NUMERIC, locale_name(self.loc, NUMERIC))? {
            CategoryData::Numeric(data) => Some(data),
            _ => None,
        }
    }

    fn time(&self) -> Option<&'static TimeData> {
        match category_data(TIME_CAT, locale_name(self.loc, TIME_CAT))? {
            CategoryData::Time(data) => Some(data),
            _ => None,
        }
    }

    fn messages(&self) -> Option<&'static MessagesData> {
        match category_data(MESSAGES, locale_name(self.loc, MESSAGES))? {
            CategoryData::Messages(data) => Some(data),
            _ => None,
        }
    }
}

/// `nl_langinfo`.
pub(crate) extern "C" fn nl_langinfo_impl(item: u32) -> *mut c_char {
    let loc = current_locale();
    let source = SelectedData { loc: &loc };
    nl_langinfo_loaded(item, &source)
        .as_ptr()
        .cast_mut()
        .cast::<c_char>()
}

/// `nl_langinfo_l`.
///
/// # Safety
/// `locale` is a locale object.
pub(crate) unsafe extern "C" fn nl_langinfo_l_impl(item: u32, locale: *mut c_void) -> *mut c_char {
    if locale.is_null() || locale as usize == GLOBAL_SENTINEL {
        return nl_langinfo_impl(item);
    }
    // SAFETY: non-sentinel objects are Box<Locale> from this module.
    let loc = unsafe { *(locale.cast::<Locale>()) };
    let source = SelectedData { loc: &loc };
    nl_langinfo_loaded(item, &source)
        .as_ptr()
        .cast_mut()
        .cast::<c_char>()
}

struct ShellFiles;

#[cfg(target_os = "none")]
impl ShellFiles {
    fn read_all(path: &[u8], max: usize) -> Option<Vec<u8>> {
        let fd = platform::global()
            .open(path, raven_libc_abi::fcntl::O_RDONLY as u32, 0)
            .ok()?;
        let mut buffer = alloc::vec![0u8; max];
        let result = platform::global().read(fd, &mut buffer);
        let _ = platform::global().close(fd);
        let length = result.ok()?;
        buffer.truncate(length);
        Some(buffer)
    }
}

impl raven_libc_locale::gettext::FileSource for ShellFiles {
    fn read_all(&self, path: &[u8], max: usize) -> Option<Vec<u8>> {
        #[cfg(target_os = "none")]
        {
            ShellFiles::read_all(path, max)
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = (path, max);
            None
        }
    }
}

/// The synchronized process gettext state.
struct GettextCell {
    lock: AtomicBool,
    state: UnsafeCell<Option<Gettext>>,
}

// SAFETY: the spin word serialises every access to the state.
unsafe impl Sync for GettextCell {}

impl GettextCell {
    const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            state: UnsafeCell::new(None),
        }
    }

    fn acquire(&self) -> GettextGuard<'_> {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the spin word gives exclusive access for the guard's lifetime.
        let slot = unsafe { &mut *self.state.get() };
        let state = slot.get_or_insert_with(Gettext::new);
        GettextGuard { owner: self, state }
    }
}

/// Exclusive access to the process gettext state.
struct GettextGuard<'a> {
    owner: &'a GettextCell,
    state: &'a mut Gettext,
}

impl Deref for GettextGuard<'_> {
    type Target = Gettext;

    fn deref(&self) -> &Self::Target {
        self.state
    }
}

impl DerefMut for GettextGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.state
    }
}

impl Drop for GettextGuard<'_> {
    fn drop(&mut self) {
        self.owner.lock.store(false, Ordering::Release);
    }
}

static GETTEXT: GettextCell = GettextCell::new();

fn gettext_state() -> GettextGuard<'static> {
    GETTEXT.acquire()
}

#[cfg(target_os = "none")]
fn message_locale_name() -> Vec<u8> {
    let loc = current_locale();
    loc.cat
        .get(LC_MESSAGES as usize)
        .map_or_else(Vec::new, |&name| current_table().name(name).to_vec())
}

/// `gettext`.
///
/// # Safety
/// `msgid` is NUL terminated.
pub(crate) unsafe extern "C" fn gettext_impl(msgid: *const c_char) -> *mut c_char {
    if msgid.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: the string is NUL terminated.
    let msgid = unsafe { crate::ffi::cstr::slice(msgid) };
    // SAFETY: forwarded C string contracts.
    unsafe { translate(None, msgid, msgid, 1) }
}

/// `dgettext`.
///
/// # Safety
/// `domain` and `msgid` are NUL terminated.
pub(crate) unsafe extern "C" fn dgettext_impl(
    domain: *const c_char,
    msgid: *const c_char,
) -> *mut c_char {
    if domain.is_null() || msgid.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: both strings are NUL terminated.
    let domain = unsafe { crate::ffi::cstr::slice(domain) };
    // SAFETY: as above.
    let msgid = unsafe { crate::ffi::cstr::slice(msgid) };
    // SAFETY: forwarded C string contracts.
    unsafe { translate(Some(domain), msgid, msgid, 1) }
}

/// `dcgettext`.
///
/// # Safety
/// `domain` and `msgid` are NUL terminated.
pub(crate) unsafe extern "C" fn dcgettext_impl(
    domain: *const c_char,
    msgid: *const c_char,
    _category: c_int,
) -> *mut c_char {
    // SAFETY: forwarded contracts.
    unsafe { dgettext_impl(domain, msgid) }
}

/// `ngettext`.
///
/// # Safety
/// `msgid1` and `msgid2` are NUL terminated.
pub(crate) unsafe extern "C" fn ngettext_impl(
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: u64,
) -> *mut c_char {
    // SAFETY: forwarded C string contracts.
    unsafe { translate_pair(None, msgid1, msgid2, n) }
}

/// `dngettext`.
///
/// # Safety
/// `domain`, `msgid1` and `msgid2` are NUL terminated.
pub(crate) unsafe extern "C" fn dngettext_impl(
    domain: *const c_char,
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: u64,
) -> *mut c_char {
    if domain.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: the domain is NUL terminated.
    let domain = unsafe { crate::ffi::cstr::slice(domain) };
    // SAFETY: forwarded C string contracts.
    unsafe { translate_pair(Some(domain), msgid1, msgid2, n) }
}

/// `dcngettext`.
///
/// # Safety
/// `domain`, `msgid1` and `msgid2` are NUL terminated.
pub(crate) unsafe extern "C" fn dcngettext_impl(
    domain: *const c_char,
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: u64,
    _category: c_int,
) -> *mut c_char {
    // SAFETY: forwarded contracts.
    unsafe { dngettext_impl(domain, msgid1, msgid2, n) }
}

unsafe fn translate(domain: Option<&[u8]>, msgid1: &[u8], msgid2: &[u8], n: u64) -> *mut c_char {
    let loc = current_locale();
    // The locale crate returns either the caller's msgid (already NUL terminated) or a slice of
    // the catalog data it retains. Both keep their bytes after the lock is released, matching the
    // NetBSD dcngettext result-ownership contract.
    let pointer = gettext_state()
        .dcngettext(
            &ShellFiles,
            &EmptyEnv,
            domain,
            msgid1,
            msgid2,
            n,
            LC_MESSAGES as usize,
            &loc,
            current_table(),
        )
        .as_ptr();
    pointer.cast_mut().cast::<c_char>()
}

unsafe fn translate_pair(
    domain: Option<&[u8]>,
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: u64,
) -> *mut c_char {
    if msgid1.is_null() || msgid2.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: both strings are NUL terminated.
    let first = unsafe { crate::ffi::cstr::slice(msgid1) };
    // SAFETY: as above.
    let second = unsafe { crate::ffi::cstr::slice(msgid2) };
    // SAFETY: the same contracts.
    unsafe { translate(domain, first, second, n) }
}

/// `textdomain`.
///
/// # Safety
/// `domain` is NULL or NUL terminated.
pub(crate) unsafe extern "C" fn textdomain_impl(domain: *const c_char) -> *mut c_char {
    let value = if domain.is_null() {
        None
    } else {
        // SAFETY: the string is NUL terminated.
        Some(unsafe { crate::ffi::cstr::slice(domain) })
    };
    let mut state = gettext_state();
    let value = state.textdomain(value).map(<[u8]>::to_vec);
    let result = value.as_deref().map_or(ptr::null_mut(), c_string);
    drop(state);
    result
}

/// `bindtextdomain`.
///
/// # Safety
/// `domain` is NUL terminated; `dir` is NULL or NUL terminated.
pub(crate) unsafe extern "C" fn bindtextdomain_impl(
    domain: *const c_char,
    dir: *const c_char,
) -> *mut c_char {
    if domain.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: the strings are NUL terminated.
    let domain = unsafe { crate::ffi::cstr::slice(domain) };
    let dir = if dir.is_null() {
        None
    } else {
        // SAFETY: the directory is NUL terminated.
        Some(unsafe { crate::ffi::cstr::slice(dir) })
    };
    let mut state = gettext_state();
    let value = state.bindtextdomain(domain, dir).map(<[u8]>::to_vec);
    let result = value.as_deref().map_or(ptr::null_mut(), c_string);
    drop(state);
    result
}

/// `bind_textdomain_codeset`.
///
/// # Safety
/// `domain` and `codeset` are NUL terminated.
pub(crate) unsafe extern "C" fn bind_textdomain_codeset_impl(
    domain: *const c_char,
    codeset: *const c_char,
) -> *mut c_char {
    if domain.is_null() || codeset.is_null() {
        return crate::ffi::ret::null(Errno(22));
    }
    // SAFETY: the strings are NUL terminated.
    let domain = unsafe { crate::ffi::cstr::slice(domain) };
    // SAFETY: as above.
    let codeset = unsafe { crate::ffi::cstr::slice(codeset) };
    let mut state = gettext_state();
    let value = state
        .bind_textdomain_codeset(domain, Some(codeset))
        .map(<[u8]>::to_vec);
    let result = value.as_deref().map_or(ptr::null_mut(), c_string);
    drop(state);
    result
}

/// Keep the locale name helper reachable for the `catopen` binding.
#[cfg(target_os = "none")]
#[allow(dead_code)]
fn _locale_name() -> Vec<u8> {
    message_locale_name()
}

#[cfg(target_os = "none")]
mod basename;
#[cfg(target_os = "none")]
mod bind_textdomain_codeset;
#[cfg(target_os = "none")]
mod c16rtomb;
#[cfg(target_os = "none")]
mod c32rtomb;
#[cfg(target_os = "none")]
mod c8rtomb;
#[cfg(target_os = "none")]
mod catalog;
#[cfg(target_os = "none")]
mod catclose;
#[cfg(target_os = "none")]
mod catgets;
#[cfg(target_os = "none")]
mod catopen;
#[cfg(target_os = "none")]
mod dirname;
#[cfg(target_os = "none")]
mod dngettext;
#[cfg(target_os = "none")]
mod fmtmsg;
#[cfg(target_os = "none")]
mod freelocale;
#[cfg(target_os = "none")]
mod getlocalename_l;
#[cfg(target_os = "none")]
mod gettext;
#[cfg(target_os = "none")]
mod hcreate;
#[cfg(target_os = "none")]
mod hcreate_r;
#[cfg(target_os = "none")]
mod hdestroy;
#[cfg(target_os = "none")]
mod hdestroy_r;
#[cfg(target_os = "none")]
mod hsearch;
#[cfg(target_os = "none")]
mod hsearch_r;
#[cfg(target_os = "none")]
mod iconv;
#[cfg(target_os = "none")]
mod iconv_close;
#[cfg(target_os = "none")]
mod iconv_open;
#[cfg(target_os = "none")]
mod iconv_support;
#[cfg(target_os = "none")]
mod libgen;
#[cfg(target_os = "none")]
mod mbrtoc16;
#[cfg(target_os = "none")]
mod mbrtoc32;
#[cfg(target_os = "none")]
mod mbrtoc8;
#[cfg(all(
    target_os = "none",
    any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", raven_va_verified_aarch64),
        all(target_arch = "riscv64", raven_va_verified_riscv64)
    )
))]
mod monetary;
#[cfg(target_os = "none")]
mod rpmatch;
#[cfg(target_os = "none")]
mod search;
#[cfg(target_os = "none")]
mod setlocale;
#[cfg(target_os = "none")]
mod trampolines;
#[cfg(target_os = "none")]
mod uchar;
#[cfg(target_os = "none")]
mod umaxabs;

#[cfg(test)]
#[path = "locale_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "gettext_ut.rs"]
mod gettext_stable;
