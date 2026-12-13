//! Windows file replacement with an explicit backup of the displaced file.

#![cfg(windows)]

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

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

/// Replace `target` with `candidate` and keep the displaced file at `backup`, on the same volume.
///
/// Neither step overwrites an existing name: the target moves to the fresh `backup` path, then the
/// candidate moves to the target only if nothing has been created there since. `ReplaceFileW` is
/// not used because, when the second step fails, it moves the backup back over the target, which
/// destroys a file another writer created in between (`ERROR_UNABLE_TO_MOVE_REPLACEMENT`).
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
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
        }
        wide.push(0);
        Ok(wide)
    }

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
