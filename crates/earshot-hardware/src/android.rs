//! The Android reads (T10.4k): the text of `/proc/meminfo` and of
//! `/sys/devices/system/cpu/possible`. Every rule that turns them into facts is in `lib.rs`
//! ([`crate::parse_meminfo`], [`crate::count_possible_cpus`], [`crate::phone_hardware`]) and tested
//! on the host; this file only does the reading. No `unsafe`, std only.

use std::io::Read;

use crate::{Hardware, phone_hardware};

/// The most of either file read (`/proc/meminfo` is about 1.5 KB, with `MemTotal` and
/// `MemAvailable` its first and third lines; the cpu list is one short line). A line cut at the
/// limit loses its shape and so reads as unknown.
const READ_LIMIT: u64 = 64 * 1024;

pub(crate) fn read() -> Hardware {
    phone_hardware(
        text("/proc/meminfo").as_deref(),
        text("/sys/devices/system/cpu/possible").as_deref(),
    )
}

pub(crate) fn available_memory() -> Option<u64> {
    crate::parse_meminfo(&text("/proc/meminfo")?).available
}

/// The text of a kernel file, invalid UTF-8 replaced rather than refused; `None` when it cannot
/// be opened or read.
fn text(path: &str) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(READ_LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
