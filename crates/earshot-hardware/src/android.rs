//! The Android reads (T10.4k): the text of `/proc/meminfo` and the logical core count. Every rule
//! that turns them into facts is in `lib.rs` ([`crate::parse_meminfo`], [`crate::phone_hardware`])
//! and tested on the host; this file only does the reading. No `unsafe`, std only.

use std::io::Read;

use crate::{Hardware, phone_hardware};

/// The most of `/proc/meminfo` read (the file is about 1.5 KB; `MemTotal` and `MemAvailable` are
/// its first and third lines). A line cut at the limit loses its unit and so reads as unknown.
const MEMINFO_LIMIT: u64 = 64 * 1024;

pub(crate) fn read() -> Hardware {
    let cores = std::thread::available_parallelism()
        .ok()
        .map(std::num::NonZeroUsize::get);
    phone_hardware(meminfo().as_deref(), cores)
}

pub(crate) fn available_memory() -> Option<u64> {
    crate::parse_meminfo(&meminfo()?).available
}

/// The text of `/proc/meminfo`, invalid UTF-8 replaced rather than refused; `None` when it cannot
/// be opened or read.
fn meminfo() -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open("/proc/meminfo")
        .ok()?
        .take(MEMINFO_LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
