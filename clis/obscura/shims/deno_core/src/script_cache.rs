//! Compiled scripts kept across runs.
//!
//! With `OBSCURA_SCRIPT_CACHE_DIR` set, a script or module of 16 KiB or more
//! is compiled from the stencil SpiderMonkey encoded for it on an earlier run,
//! where there is one, instead of from its source. Each run writes back
//! its stencils once the runtime is dropped, with the functions the page
//! called compiled too, so the next run skips their parse as well.
//!
//! An entry is keyed by the source's kind, URL and text. One from another
//! engine build fails to decode, and the source is compiled as if there were
//! none; the next write replaces it. The engine trusts what it decodes, so
//! the directory must be one only this command writes.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use crate::ffi::smc_cache_encode;

/// Below this, compiling costs less than reading the file.
const MIN_SOURCE_BYTES: usize = 16 * 1024;

/// A cached stencil to compile from (empty for none), and the slot the shim
/// tracks the compiled script in (-1 for none).
pub(crate) struct Lookup {
    pub bytes: Vec<u8>,
    pub slot: i32,
}

thread_local! {
    /// By slot: the entry's file, and the length of what was read from it.
    static ENTRIES: RefCell<Vec<(PathBuf, usize)>> = const { RefCell::new(Vec::new()) };
}

fn directory() -> Option<PathBuf> {
    std::env::var_os("OBSCURA_SCRIPT_CACHE_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn lookup(kind: &str, url: &str, source: &str) -> Lookup {
    let none = Lookup { bytes: Vec::new(), slot: -1 };
    if source.len() < MIN_SOURCE_BYTES {
        return none;
    }
    let Some(directory) = directory() else { return none };
    // ponytail: SipHash of the source, which changes with the Rust toolchain;
    // a toolchain bump costs one run of misses.
    let mut hasher = DefaultHasher::new();
    (kind, url, source).hash(&mut hasher);
    let path = directory.join(format!("{:016x}-{}.stencil", hasher.finish(), source.len()));
    let bytes = std::fs::read(&path).unwrap_or_default();
    ENTRIES.with_borrow_mut(|entries| {
        entries.push((path, bytes.len()));
        Lookup { bytes, slot: (entries.len() - 1) as i32 }
    })
}

/// Writes back every tracked script's stencil that changed, once: the shim
/// stops collecting functions for them here.
pub(crate) fn flush() {
    let entries = ENTRIES.take();
    let Some(directory) = directory() else { return };
    if entries.is_empty() || std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    for (slot, (path, read_len)) in entries.into_iter().enumerate() {
        let (mut bytes, mut len) = (std::ptr::null(), 0);
        // SAFETY: the shim's buffer stays valid until the next call.
        if !unsafe { smc_cache_encode(slot as u32, &mut bytes, &mut len) } || len == read_len {
            // ponytail: an equal length is taken as nothing new compiled.
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        // Write aside, then rename, so a concurrent run never reads half.
        let partial = path.with_extension(format!("{}.partial", std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos())));
        if std::fs::write(&partial, bytes).is_err() || std::fs::rename(&partial, &path).is_err() {
            let _ = std::fs::remove_file(&partial);
        }
    }
}
