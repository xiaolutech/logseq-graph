//! Windows file replacement with an explicit backup of the displaced file.

#![cfg(windows)]

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
};
use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

/// Whether the operation installed the replacement and captured the old file.
#[derive(Debug)]
pub enum Outcome {
    /// The replacement is live and the old file is at the backup path.
    Replaced,
    /// The platform refused the operation without changing the names.
    Unsupported,
    /// The old file moved to the backup path, but installing the replacement failed.
    BackupOnly(io::Error),
}

/// Replace `target` with `candidate` and keep the displaced file at `backup`, on the same volume.
///
/// The caller must choose a fresh backup path. Some Win32 failures leave the old file at
/// `backup` and the replacement at `candidate`; callers must not retry those as a plain rename.
/// In contrast, `ERROR_UNABLE_TO_MOVE_REPLACEMENT` leaves both original names in place when
/// a backup path is supplied.
#[allow(unsafe_code)]
pub fn replace_with_backup(target: &Path, candidate: &Path, backup: &Path) -> io::Result<Outcome> {
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
        }
        wide.push(0);
        Ok(wide)
    }

    let target = wide(target)?;
    let candidate = wide(candidate)?;
    let backup = wide(backup)?;
    // SAFETY: All path pointers refer to live, NUL-terminated UTF-16 buffers for the duration
    // of the call. Both reserved pointer arguments must be null.
    if unsafe {
        ReplaceFileW(
            target.as_ptr(),
            candidate.as_ptr(),
            backup.as_ptr(),
            0,
            null_mut(),
            null_mut(),
        )
    } != 0
    {
        return Ok(Outcome::Replaced);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION | ERROR_CALL_NOT_IMPLEMENTED) => {
            Ok(Outcome::Unsupported)
        }
        Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => Ok(Outcome::BackupOnly(error)),
        _ => Err(error),
    }
}
