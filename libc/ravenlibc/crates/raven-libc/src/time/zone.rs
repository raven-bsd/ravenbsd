// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The process time-zone cache and the POSIX `tzname`/`timezone`/`daylight` data symbols.
//!
//! `raven-libc-time` owns the TZif/POSIX parser and the reentrant cache; the shell reads
//! `TZ`, reloads the cache and publishes the C globals. One lock serialises the lazy load,
//! `tzset`'s reload and every reader, so a conversion always sees one zone snapshot and no
//! reload can replace the state under it (FreeBSD `contrib/tzcode/localtime.c`
//! `localtime_tzset`/`tzset_unlocked`: the lock is taken around `tzset_unlocked` and the
//! conversion, not only around the result buffer).

use core::cell::UnsafeCell;
use core::ffi::c_char;

use raven_libc_time::TzCache;

use crate::ffi::lock::SpinLock;

use super::sys::ShellTime;

/// The abbreviation used by `gmtime` and by a `strftime` on a gmtime result.
static GMT_BYTES: [u8; 4] = *b"GMT\0";

/// The one process cache and the lock that guards every access to it.
struct CacheCell {
    lock: SpinLock,
    cache: UnsafeCell<Option<TzCache>>,
}

// SAFETY: `lock` is the only way to reach `cache`; every initialisation, reload and conversion
// holds it for the whole access, so no two threads alias the `TzCache`.
unsafe impl Sync for CacheCell {}

static CACHE: CacheCell = CacheCell {
    lock: SpinLock::new(),
    cache: UnsafeCell::new(None),
};

/// Releases the cache lock on every return path, including a panic inside the closure.
struct CacheGuard;

impl Drop for CacheGuard {
    fn drop(&mut self) {
        CACHE.lock.release();
    }
}

fn lock_cache() -> CacheGuard {
    CACHE.lock.acquire();
    CacheGuard
}

/// Run `f` with the initialised cache while holding the process cache lock.
fn with_locked<R>(f: impl FnOnce(&mut TzCache) -> R) -> R {
    let _guard = lock_cache();
    // SAFETY: `_guard` holds the lock and no other reference to the cell escapes it.
    let slot = unsafe { &mut *CACHE.cache.get() };
    f(slot.get_or_insert_with(TzCache::new))
}

fn c_string(name: &[u8]) -> *mut c_char {
    if name.is_empty() {
        GMT_BYTES.as_ptr().cast_mut().cast::<c_char>()
    } else {
        name.as_ptr().cast_mut().cast::<c_char>()
    }
}

fn publish(cache: &TzCache) {
    let names = cache.tzname();
    let standard = names.first().copied().unwrap_or(b"GMT");
    let daylight_name = names.get(1).copied().unwrap_or(standard);
    super::tzname::publish([c_string(standard), c_string(daylight_name)]);
    super::timezone::publish(cache.timezone());
    super::daylight::publish(cache.daylight());
}

/// Reload the cache unconditionally for `tzset`.
pub(crate) fn reload() {
    with_locked(|cache| {
        let tz = crate::stdlib::env_support::get(b"TZ");
        cache.reload(&ShellTime, tz, 0);
        publish(cache);
    });
}

/// Reload the cache when `TZ` changed since the last load. The caller holds the cache lock.
fn ensure(cache: &mut TzCache) {
    let tz = crate::stdlib::env_support::get(b"TZ");
    if cache.needs_reload(tz, 0) {
        cache.reload(&ShellTime, tz, 0);
        publish(cache);
    }
}

/// Run `f` with the current cache after the lazy `TZ` check, holding the cache lock so a
/// concurrent `tzset` cannot replace the zone while the conversion uses it.
pub(crate) fn with_cache<R>(f: impl FnOnce(&TzCache) -> R) -> R {
    with_locked(|cache| {
        ensure(cache);
        f(cache)
    })
}

/// The `tm_zone` pointer for the current zone and DST state.
pub(crate) fn abbreviation(cache: &TzCache, isdst: bool) -> *mut c_char {
    let names = cache.tzname();
    let index = if isdst { 1 } else { 0 };
    c_string(names.get(index).copied().unwrap_or(b"GMT"))
}

/// The `GMT` pointer used by `gmtime` results.
pub(crate) fn gmt_pointer() -> *mut c_char {
    GMT_BYTES.as_ptr().cast_mut().cast::<c_char>()
}
