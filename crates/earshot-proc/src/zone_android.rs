//! This phone's UTC offset at an instant (T10.4, the owner 2026-11-29: phone meetings store the
//! device's offset, as T14.67's desktop does): bionic's `localtime_r` over the zone Android set
//! for the process, read from its `tm_gmtoff`. Android only; every other line of the rule is the
//! crate's host-tested `offset_minutes`.
//!
//! The declarations are by hand (std only, no `libc` crate), compiled only for 64-bit Android
//! (arm64-v8a is the one ABI Earshot builds; any other Android target answers `None`): `time_t`
//! is 64 bits there, and `struct tm` is bionic's (`<time.h>`): nine `int`s, then `long tm_gmtoff`
//! and `const char* tm_zone`, its layout pinned below.

use std::ffi::{c_char, c_int, c_long};

/// bionic's `struct tm` (`<time.h>`, LP64).
#[repr(C)]
struct Tm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
    tm_gmtoff: c_long,
    tm_zone: *const c_char,
}

// bionic's LP64 layout: nine 4-byte `int`s (36 bytes), padding to 40, the 8-byte `long` at 40,
// the 8-byte pointer at 48, 56 in all.
const _: () = assert!(std::mem::size_of::<Tm>() == 56);
const _: () = assert!(std::mem::offset_of!(Tm, tm_gmtoff) == 40);
const _: () = assert!(std::mem::offset_of!(Tm, tm_zone) == 48);

unsafe extern "C" {
    /// `tzset` (`<time.h>`): reads the zone Android set (`persist.sys.timezone`).
    fn tzset();
    /// `localtime_r` (`<time.h>`): the local time of `*t` into `*out`; null on failure.
    fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
}

/// The local zone's offset from UTC at `unix_s`, in seconds east of UTC; `None` when bionic
/// cannot say.
pub(crate) fn gmtoff_at(unix_s: i64) -> Option<i64> {
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    // SAFETY: `tzset` takes nothing and only updates libc's own zone state (thread-safe in
    // bionic, behind its lock). `localtime_r` reads one `time_t` from a live local and writes
    // one `struct tm` into `tm`, which has bionic's layout above and outlives the call; it keeps
    // neither pointer (`tm_zone` points at libc's static zone names and is never read here).
    let filled = unsafe {
        tzset();
        localtime_r(&raw const unix_s, &raw mut tm)
    };
    // `long` is 64 bits on the 64-bit ABIs Earshot builds.
    (!filled.is_null()).then_some(tm.tm_gmtoff)
}
