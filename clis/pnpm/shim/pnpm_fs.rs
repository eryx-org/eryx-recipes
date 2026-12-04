//! In-guest replacement for pnpm's `pnpm_fs` import module.
//!
//! Upstream asks its Node.js supervisor for what WASI preview 1 lacks. On
//! wasip3 wasi-libc reaches the filesystem directly, and eryx's sandbox is
//! one process and one user with no permission bits, so most of these are
//! plain opens or constants.
//!
//! Every function answers with an errno, `0` for success.

use std::{ffi::CString, fs, io, path::Path};

const ENOENT: i32 = libc::ENOENT;

unsafe fn bytes<'path>(pointer: *const u8, length: usize) -> &'path [u8] {
    // SAFETY: the caller passes a path slice that is live for the call.
    unsafe { std::slice::from_raw_parts(pointer, length) }
}

/// The path, or `EILSEQ`: a WASI path is a string, so one that isn't UTF-8
/// names nothing.
unsafe fn path<'path>(pointer: *const u8, length: usize) -> Result<&'path Path, i32> {
    // SAFETY: as in `bytes`.
    std::str::from_utf8(unsafe { bytes(pointer, length) }).map(Path::new).map_err(|_| libc::EILSEQ)
}

fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(libc::EIO)
}

unsafe fn open(pointer: *const u8, length: usize, flags: i32, output: *mut u32) -> i32 {
    // SAFETY: as in `bytes`.
    let Ok(path) = CString::new(unsafe { bytes(pointer, length) }) else { return libc::EINVAL };
    // SAFETY: `path` is a live NUL-terminated string.
    let descriptor = unsafe { libc::open(path.as_ptr(), flags, 0o666) };
    if descriptor < 0 {
        return errno(&io::Error::last_os_error());
    }
    // SAFETY: the caller passes a live, writable `u32`.
    unsafe { *output = descriptor as u32 };
    0
}

/// Type bits plus the permissions a umask of 022 would give: WASI reports no
/// permission bits of its own.
fn mode(metadata: &fs::Metadata) -> u32 {
    if metadata.is_dir() {
        0o040_755
    } else if metadata.is_symlink() {
        0o120_777
    } else {
        0o100_644
    }
}

pub unsafe fn create_new(path: *const u8, length: usize, _mode: u32, output: *mut u32) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { open(path, length, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, output) }
}

pub unsafe fn open_nofollow(path: *const u8, length: usize, output: *mut u32) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { open(path, length, libc::O_RDONLY | libc::O_NOFOLLOW, output) }
}

pub unsafe fn open_directory_nofollow_beneath(
    path: *const u8,
    length: usize,
    _template: *const u8,
    _template_length: usize,
    output: *mut u32,
) -> i32 {
    // ponytail: refuses a symlink only at the last component, not at every
    // one below `template`. Walk the components if symlinked stores matter.
    // SAFETY: forwarded from the caller.
    unsafe { open(path, length, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW, output) }
}

pub unsafe fn grant_directory_mode_beneath(
    _path: *const u8,
    _length: usize,
    _template: *const u8,
    _template_length: usize,
    _extra: u32,
) -> i32 {
    0
}

pub unsafe fn open_lock(path: *const u8, length: usize, output: *mut u32) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { open(path, length, libc::O_CREAT | libc::O_RDWR, output) }
}

// ponytail: every lease is granted. One pnpm per sandbox makes that true
// across processes; it does not exclude two holders inside this process.
pub unsafe fn try_lock(_descriptor: i32, _exclusive: u32) -> i32 {
    0
}

pub unsafe fn sqlite_register(_path: *const u8, _length: usize, _registered: u32) -> i32 {
    0
}

pub unsafe fn check_owner(_descriptor: i32) -> i32 {
    0
}

pub unsafe fn path_access_executable(path: *const u8, length: usize) -> i32 {
    // SAFETY: forwarded from the caller.
    match unsafe { self::path(path, length) } {
        Ok(path) if path.exists() => 0,
        Ok(_) => ENOENT,
        Err(errno) => errno,
    }
}

pub unsafe fn fchmod(_descriptor: i32, _mode: u32) -> i32 {
    0
}

pub unsafe fn fmode(descriptor: i32, output: *mut u32) -> i32 {
    use std::{mem::ManuallyDrop, os::fd::FromRawFd as _};

    // SAFETY: the caller keeps the descriptor open for the whole call, and
    // `ManuallyDrop` keeps this borrowed `File` from closing it. (wasi-libc
    // has no `dup`, so the descriptor can't be cloned instead.)
    let file = ManuallyDrop::new(unsafe { fs::File::from_raw_fd(descriptor) });
    match file.metadata() {
        Ok(metadata) => {
            // SAFETY: the caller passes a live, writable `u32`.
            unsafe { *output = mode(&metadata) };
            0
        }
        Err(error) => errno(&error),
    }
}

pub unsafe fn lmode(path: *const u8, length: usize, output: *mut u32) -> i32 {
    // SAFETY: forwarded from the caller.
    let path = match unsafe { self::path(path, length) } {
        Ok(path) => path,
        Err(errno) => return errno,
    };
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            // SAFETY: the caller passes a live, writable `u32`.
            unsafe { *output = mode(&metadata) };
            0
        }
        Err(error) => errno(&error),
    }
}

pub unsafe fn umask() -> u32 {
    0o022
}

pub unsafe fn uid() -> u32 {
    0
}

pub unsafe fn secure_directory(path: *const u8, length: usize) -> i32 {
    // SAFETY: forwarded from the caller.
    let path = match unsafe { self::path(path, length) } {
        Ok(path) => path,
        Err(errno) => return errno,
    };
    match fs::create_dir_all(path) {
        Ok(()) => 0,
        Err(error) => errno(&error),
    }
}
