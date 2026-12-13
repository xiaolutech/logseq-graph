//! Windows file replacement with an explicit backup of the displaced file.

#![cfg(windows)]

use std::ffi::OsString;
use std::fs::{self, FileTimes};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorControl, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    EncryptFileW, FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
    MoveFileExW, SetFileAttributesW, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_WRITE_ATTRIBUTES, WIN32_FIND_STREAM_DATA,
};

/// Whether the operation installed the replacement and captured the old file.
#[derive(Debug)]
pub enum Outcome {
    /// The replacement is live and the old file is at the backup path.
    Replaced,
    /// The old file moved to the backup path, but installing the replacement failed.
    ///
    /// The replacement is still at its own path, and whatever another writer created at the
    /// target in the meantime is untouched.
    BackupOnly(io::Error),
}

/// Encrypt the empty, closed `candidate` with EFS if `page` exists and is encrypted, so the
/// replacement's content is never written to disk in plaintext.
pub fn encrypt_like(page: &Path, candidate: &Path) -> io::Result<()> {
    match fs::metadata(page) {
        Ok(metadata) if is_encrypted(&metadata) => encrypt(candidate),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_encrypted(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED != 0
}

/// Replace `target` with `candidate` and keep the displaced file at `backup`, on the same volume.
///
/// The candidate first takes the target's DACL, attributes, named streams and creation time, as
/// `ReplaceFileW` would give it. An encrypted target needs a candidate already encrypted by
/// [`encrypt_like`]; a plaintext one is refused. Neither step after that overwrites an existing
/// name: the target moves to the fresh `backup` path, then the candidate moves to the target only
/// if nothing has been created there since. `ReplaceFileW` is not used because, when the second
/// step fails, it moves the backup back over the target, which destroys a file another writer
/// created in between (`ERROR_UNABLE_TO_MOVE_REPLACEMENT`).
///
/// An error leaves every name as it was.
pub fn replace_with_backup(target: &Path, candidate: &Path, backup: &Path) -> io::Result<Outcome> {
    replace_with_backup_then(target, candidate, backup, || {})
}

fn replace_with_backup_then(
    target: &Path,
    candidate: &Path,
    backup: &Path,
    after_backup: impl FnOnce(),
) -> io::Result<Outcome> {
    copy_metadata(target, candidate)?;
    move_new(target, backup)?;
    after_backup();
    Ok(match move_new(candidate, target) {
        Ok(()) => Outcome::Replaced,
        Err(error) => Outcome::BackupOnly(error),
    })
}

/// Rename `from` to `to`, failing instead of replacing an existing `to`.
#[allow(unsafe_code)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let from = wide(from)?;
    let to = wide(to)?;
    // SAFETY: Both pointers refer to live, NUL-terminated UTF-16 buffers for the duration of the
    // call. No flags are passed, so an existing destination makes the call fail.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Attributes `ReplaceFileW` carries from the replaced file to its replacement.
const KEPT_ATTRIBUTES: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

/// Give `to` the DACL, attributes, named streams and creation time of `from`.
fn copy_metadata(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::metadata(from)?;
    if is_encrypted(&metadata) && !is_encrypted(&fs::metadata(to)?) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the page is encrypted but its replacement was written in plaintext",
        ));
    }
    // A read-only file refuses new streams, so its attributes are set last.
    set_attributes(to, FILE_ATTRIBUTE_NORMAL)?;
    for name in streams(from)? {
        fs::write(with_stream(to, &name), fs::read(with_stream(from, &name))?)?;
    }
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .open(to)?
        .set_times(FileTimes::new().set_created(metadata.created()?))?;
    copy_dacl(from, to)?;
    let attributes = metadata.file_attributes() & KEPT_ATTRIBUTES;
    set_attributes(
        to,
        if attributes == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            attributes
        },
    )
}

fn with_stream(path: &Path, name: &OsString) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(name);
    path.into()
}

/// Names (`:name:$DATA`) of the named data streams of `path`.
#[allow(unsafe_code)]
fn streams(path: &Path) -> io::Result<Vec<OsString>> {
    let path = wide(path)?;
    let mut data = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: `path` is NUL-terminated and `data` is the struct the standard info level fills.
    let find = unsafe {
        FindFirstStreamW(
            path.as_ptr(),
            FindStreamInfoStandard,
            (&raw mut data).cast(),
            0,
        )
    };
    if find == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            Ok(Vec::new())
        } else {
            Err(error)
        };
    }
    let mut names = Vec::new();
    let result = loop {
        let length = data
            .cStreamName
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(0);
        let name = &data.cStreamName[..length];
        if name != "::$DATA".encode_utf16().collect::<Vec<_>>() {
            names.push(OsString::from_wide(name));
        }
        // SAFETY: `find` is the live handle `FindFirstStreamW` returned.
        if unsafe { FindNextStreamW(find, (&raw mut data).cast()) } == 0 {
            let error = io::Error::last_os_error();
            break if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
                Ok(names)
            } else {
                Err(error)
            };
        }
    };
    // SAFETY: `find` is live and closed exactly once.
    unsafe { FindClose(find) };
    result
}

/// Copy the DACL of `from`, and whether it inherits from the parent, onto `to`.
#[allow(unsafe_code)]
fn copy_dacl(from: &Path, to: &Path) -> io::Result<()> {
    let from = wide(from)?;
    let to = wide(to)?;
    let mut dacl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: `from` is NUL-terminated; the out pointers are valid, and only the DACL is asked for.
    let error = unsafe {
        GetNamedSecurityInfoW(
            from.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &raw mut dacl,
            null_mut(),
            &raw mut descriptor,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: `descriptor` came from `GetNamedSecurityInfoW` and `dacl` points into it; both stay
    // valid until the `LocalFree` below.
    let result = unsafe {
        if GetSecurityDescriptorControl(descriptor, &raw mut control, &raw mut revision) == 0 {
            Err(io::Error::last_os_error())
        } else {
            let inheritance = if control & SE_DACL_PROTECTED != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            match SetNamedSecurityInfoW(
                to.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inheritance,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            ) {
                0 => Ok(()),
                error => Err(io::Error::from_raw_os_error(error as i32)),
            }
        }
    };
    // SAFETY: `descriptor` was allocated by `GetNamedSecurityInfoW` and is freed once.
    unsafe { LocalFree(descriptor) };
    result
}

/// Encrypt `path` with EFS; it must not be open.
#[allow(unsafe_code)]
fn encrypt(path: &Path) -> io::Result<()> {
    let path = wide(path)?;
    // SAFETY: `path` is a live, NUL-terminated UTF-16 buffer.
    if unsafe { EncryptFileW(path.as_ptr()) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[allow(unsafe_code)]
fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let path = wide(path)?;
    // SAFETY: `path` is a live, NUL-terminated UTF-16 buffer.
    if unsafe { SetFileAttributesW(path.as_ptr(), attributes) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("windows-replace-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replacement_keeps_the_old_file_at_the_backup() {
        let dir = scratch("replaced");
        let (target, candidate, backup) = (dir.join("Page.md"), dir.join("new"), dir.join("old"));
        fs::write(&target, "old").unwrap();
        fs::write(&candidate, "new").unwrap();
        assert!(matches!(
            replace_with_backup(&target, &candidate, &backup).unwrap(),
            Outcome::Replaced
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
        assert!(!candidate.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_page_created_after_the_backup_is_kept() {
        let dir = scratch("created");
        let (target, candidate, backup) = (dir.join("Page.md"), dir.join("new"), dir.join("old"));
        fs::write(&target, "old").unwrap();
        fs::write(&candidate, "new").unwrap();
        let outcome = replace_with_backup_then(&target, &candidate, &backup, || {
            fs::write(&target, "external").unwrap();
        });
        assert!(matches!(outcome.unwrap(), Outcome::BackupOnly(_)));
        assert_eq!(fs::read_to_string(&target).unwrap(), "external");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
        assert_eq!(fs::read_to_string(&candidate).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_existing_backup_is_never_overwritten() {
        let dir = scratch("backup");
        let (target, candidate, backup) = (dir.join("Page.md"), dir.join("new"), dir.join("old"));
        fs::write(&target, "old").unwrap();
        fs::write(&candidate, "new").unwrap();
        fs::write(&backup, "kept").unwrap();
        assert!(replace_with_backup(&target, &candidate, &backup).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "kept");
        assert_eq!(fs::read_to_string(&candidate).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }
}
