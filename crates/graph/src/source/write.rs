//! Atomic text writes.
//!
//! [`GraphSource::write_text`](crate::source::GraphSource::write_text) is the crate's only write
//! path. It replaces a file's bytes in one step: write the text to a temporary file in the target's
//! directory, fsync it, copy an existing target's permissions onto the temporary file, rename it
//! over the target, then fsync the parent directory.
//!
//! A reader therefore sees either the old bytes or the new bytes, never a mixture, and a crash
//! before the rename leaves the old file intact. Checked edits can exchange files instead of
//! overwriting them, retaining the displaced file if it cannot be verified as the edit's base.
//!
//! This layer provides no locking, no write intents, and no index update after the write; those are
//! separate decisions in ADR-0004.

use std::fs;
use std::io::{self, Write};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::discovery::{JOURNALS_DIR, PAGES_DIR};
use super::error::SourceError;
use super::file;

/// Directory, under the graph root, that receives a deleted page file.
///
/// Logseq parks a deleted page here instead of unlinking it, so the file is still the page's only
/// copy and a user can restore it by hand.
const RECYCLE_DIR: &str = "logseq/.recycle";

/// Name prefix of every temporary file this module creates.
///
/// The name is hidden and carries no page-file extension, so a leftover from a crashed process is
/// neither discovered as a page nor mistakable for the target file it was meant to become: it never
/// shares the target's name, and the next write always creates a fresh name instead of reusing one.
const TEMP_PREFIX: &str = ".logseq-graph-tmp-";

/// Serial that keeps temporary names unique when two writes land in the same nanosecond.
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(0);

/// Replace the bytes of `path` with `text`, atomically.
///
/// `text` is written exactly as given: a byte order mark, original line endings, and a missing
/// final newline all survive, because `PageDocument::to_source` already produced them and this
/// layer converts nothing.
pub(crate) fn write_text(path: &Path, text: &str) -> Result<(), SourceError> {
    write_text_with_sync(path, text, sync_directory)
}

pub(super) fn write_text_checked(
    path: &Path,
    text: &str,
    fingerprint: u64,
) -> Result<(), SourceError> {
    write_text_inner(path, text, Some(fingerprint), sync_directory, || Ok(()))
}

/// [`write_text`] with the directory-sync step supplied by the caller.
///
/// The engine's tests use this to fail only the step after the rename; production always passes
/// [`sync_directory`]. The rename itself stays real, so a test cannot accidentally describe a
/// different file state than the one the error names.
fn write_text_with_sync(
    path: &Path,
    text: &str,
    sync: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
) -> Result<(), SourceError> {
    write_text_inner(path, text, None, sync, || Ok(()))
}

fn write_text_inner(
    path: &Path,
    text: &str,
    fingerprint: Option<u64>,
    sync: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
    before_replace: impl FnOnce() -> io::Result<()>,
) -> Result<(), SourceError> {
    let Some(parent) = path.parent() else {
        return Err(SourceError::Io {
            path: path.to_owned(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path has no parent directory",
            ),
        });
    };

    let mut temp_path = temp_path(parent);
    if fingerprint.is_some() {
        temp_path.set_extension("recovery");
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|source| SourceError::Io {
            path: temp_path.clone(),
            source,
        })?;
    // EFS needs the file closed, and encrypting before the write keeps the text off the disk in
    // plaintext.
    #[cfg(windows)]
    let file = {
        drop(file);
        match logseq_graph_windows_replace::encrypt_like(path, &temp_path)
            .and_then(|()| fs::OpenOptions::new().write(true).open(&temp_path))
        {
            Ok(file) => file,
            Err(source) => {
                drop(fs::remove_file(&temp_path));
                return Err(SourceError::Io {
                    path: temp_path,
                    source,
                });
            }
        }
    };
    let mut file = file;
    let outcome = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|source| SourceError::Io {
            path: temp_path.clone(),
            source,
        });
    drop(file);
    let outcome =
        outcome.and_then(|()| commit(&temp_path, path, fingerprint, sync, before_replace));
    if outcome.is_err()
        && !matches!(
            outcome,
            Err(SourceError::ReplacementConflict { .. }
                | SourceError::ReplacementInterrupted { .. })
        )
    {
        drop(fs::remove_file(&temp_path));
    }
    outcome
}

/// Create `path` with `text`, refusing to replace an existing file.
///
/// Unlike [`write_text`] this never substitutes bytes for a file that is already there: the open is
/// `create_new`, so a file created by another process between the caller's check and this open is a
/// [`SourceError::AlreadyExists`] instead of a page losing its content. A missing parent directory is
/// created, which is what lets the first page of an empty graph be created; the parents this creates
/// are included in the directory fsync, so the new entry survives a crash.
///
/// The bytes are written exactly as given and are fsynced before the call returns, like
/// [`write_text`]. No temporary file is needed here: the file did not exist, so there is no previous
/// state to make atomic against.
pub(crate) fn create_text(path: &Path, text: &str) -> Result<(), SourceError> {
    create_text_with_sync(path, text, |file| file.sync_all(), sync_directory)
}

pub(super) fn install_new_text(path: &Path, text: &str) -> Result<(), SourceError> {
    let parent = path.parent().ok_or_else(|| SourceError::Io {
        path: path.to_owned(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path has no parent directory",
        ),
    })?;
    let temp = temp_path(parent);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|source| SourceError::Io {
            path: temp.clone(),
            source,
        })?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let installed = written
        .map_err(|source| SourceError::Io {
            path: temp.clone(),
            source,
        })
        .and_then(|()| {
            fs::hard_link(&temp, path).map_err(|source| {
                if source.kind() == io::ErrorKind::AlreadyExists {
                    SourceError::AlreadyExists {
                        path: path.to_owned(),
                    }
                } else {
                    SourceError::Io {
                        path: path.to_owned(),
                        source,
                    }
                }
            })
        });
    let cleanup = remove_text(&temp);
    installed?;
    let synced = sync_directory(Some(parent));
    cleanup
        .and(synced)
        .map_err(|error| after_commit(path, error))
}

/// [`create_text`] with the file and directory sync steps supplied by the caller.
///
/// The production wrapper passes the real syncs. The test-only entry point can fail either one while
/// keeping the `create_new` open and the cleanup real, so the reported state is derived from what is
/// actually on disk.
fn create_text_with_sync(
    path: &Path,
    text: &str,
    sync_file: impl FnOnce(&fs::File) -> io::Result<()>,
    sync_dir: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
) -> Result<(), SourceError> {
    let Some(parent) = path.parent() else {
        return Err(SourceError::Io {
            path: path.to_owned(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path has no parent directory",
            ),
        });
    };

    fs::create_dir_all(parent).map_err(|source| SourceError::Io {
        path: parent.to_owned(),
        source,
    })?;

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| match source.kind() {
            io::ErrorKind::AlreadyExists => SourceError::AlreadyExists {
                path: path.to_owned(),
            },
            _ => SourceError::Io {
                path: path.to_owned(),
                source,
            },
        })?;

    let result = (|| -> io::Result<()> {
        file.write_all(text.as_bytes())?;
        sync_file(&file)
    })();
    if let Err(source) = result {
        if let Err(cleanup) = fs::remove_file(path) {
            return Err(SourceError::Committed {
                path: path.to_owned(),
                step: path.to_owned(),
                source: io::Error::new(
                    cleanup.kind(),
                    format!(
                        "the create failed ({source}) and the partial file could not be removed: \
                         {cleanup}"
                    ),
                ),
            });
        }
        return Err(SourceError::Io {
            path: path.to_owned(),
            source,
        });
    }

    sync_dir(Some(parent)).map_err(|error| match error {
        SourceError::Io { path: step, source } => SourceError::Committed {
            path: path.to_owned(),
            step,
            source,
        },
        other => other,
    })
}

/// Move a page file into the graph's recycle bin, answering where it landed.
///
/// `relative_path` is a graph-relative page path: its first component is `pages` or `journals`, and
/// the file keeps its own name behind that directory's name as a prefix, so `pages/Some Note.md`
/// lands as `logseq/.recycle/pages_Some Note.md` and a journal cannot collide with a page of the
/// same file name. A file that is already in the bin is not overwritten: the second one takes a
/// millisecond stamp, `pages_Some Note.<millis>.md`.
///
/// The move is a single [`fs::rename`] inside one file system, not a copy: a rename is atomic, while
/// a copy that fails halfway would leave the page in two places and one of them short. The recycle
/// directory is created when the graph has none, and both the directory it was moved out of and the
/// one it moved into are fsynced, so the move survives a crash.
///
/// A path whose first component is neither `pages` nor `journals` is
/// [`SourceError::InvalidPageName`] rather than a file this layer invents a prefix for.
pub(crate) fn move_to_recycle(
    graph_root: &Path,
    relative_path: &Path,
) -> Result<PathBuf, SourceError> {
    let invalid = |reason: String| SourceError::InvalidPageName {
        path: graph_root.join(relative_path),
        reason,
    };

    let mut components = relative_path.components();
    let dir = match components.next() {
        Some(Component::Normal(name)) if name.to_str() == Some(PAGES_DIR) => PAGES_DIR,
        Some(Component::Normal(name)) if name.to_str() == Some(JOURNALS_DIR) => JOURNALS_DIR,
        _ => {
            return Err(invalid(format!(
                "only files under `{PAGES_DIR}` or `{JOURNALS_DIR}` can be recycled"
            )))
        }
    };
    if !components.all(|component| matches!(component, Component::Normal(_))) {
        return Err(invalid(
            "the path must be a plain graph-relative path".to_owned(),
        ));
    }
    let Some(file_name) = relative_path.file_name() else {
        return Err(invalid("the path names no file".to_owned()));
    };
    let file_name = file_name.to_string_lossy();

    let source_path = graph_root.join(relative_path);
    let parent = file::directory_within(
        graph_root,
        source_path
            .parent()
            .ok_or_else(|| invalid("the path names no file".to_owned()))?,
    )?;
    let source_path = parent.join(
        relative_path
            .file_name()
            .ok_or_else(|| invalid("the path names no file".to_owned()))?,
    );
    let recycle = file::directory_within(graph_root, &graph_root.join(RECYCLE_DIR))?;
    fs::create_dir_all(&recycle).map_err(|source| SourceError::Io {
        path: recycle.clone(),
        source,
    })?;

    let stem = file_name.strip_suffix(".md").unwrap_or(&file_name);
    let mut target = recycle.join(format!("{dir}_{file_name}"));
    if target.symlink_metadata().is_ok() {
        // The clock is the tie-breaker; adding to it instead of retrying is only for a frozen clock
        // that hands back a name already in the bin.
        let mut millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        loop {
            target = recycle.join(format!("{dir}_{stem}.{millis}.md"));
            if target.symlink_metadata().is_err() {
                break;
            }
            millis += 1;
        }
    }

    fs::rename(&source_path, &target).map_err(|source| SourceError::Io {
        path: source_path.clone(),
        source,
    })?;
    let target_in_graph = graph_root.join(relative_path);
    sync_directory(Some(&recycle)).map_err(|error| after_commit(&target, error))?;
    sync_directory(
        relative_path
            .parent()
            .map(|parent| graph_root.join(parent))
            .as_deref(),
    )
    .map_err(|error| after_commit(&target_in_graph, error))?;
    Ok(target)
}

/// Remove the file at `path`.
///
/// The engine calls this to undo a file it created within one call after the index refused to
/// project it: the file did not exist before (`create_new` proved that), so removing it restores
/// the graph to what it was instead of leaving a page file no row describes. The caller decides
/// whether a failed removal matters, so the outcome is returned rather than swallowed here.
pub(crate) fn remove_text(path: &Path) -> Result<(), SourceError> {
    fs::remove_file(path).map_err(|source| SourceError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Install a prepared replacement, leaving cleanup to the caller on failure.
fn commit(
    temp_path: &Path,
    target: &Path,
    fingerprint: Option<u64>,
    sync: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
    before_replace: impl FnOnce() -> io::Result<()>,
) -> Result<(), SourceError> {
    preserve_mode(target, temp_path)?;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let original_link = fingerprint.and_then(|_| fs::read_link(target).ok());

    if let Some(expected) = fingerprint {
        if !file::read_text_if_exists(target)?
            .is_some_and(|text| file::content_fingerprint(&text) == expected)
        {
            return Err(SourceError::ChangedDuringWrite {
                path: target.to_owned(),
            });
        }
    }
    before_replace().map_err(|source| SourceError::Io {
        path: target.to_owned(),
        source,
    })?;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(expected) = fingerprint {
        let candidate = fs::symlink_metadata(temp_path).map_err(|source| SourceError::Io {
            path: temp_path.to_owned(),
            source,
        })?;
        if exchange(temp_path, target)? {
            let metadata = fs::symlink_metadata(temp_path);
            if let Ok(metadata) = &metadata {
                if !metadata.is_file() && !metadata.is_symlink() {
                    return Err(restore_displaced_entry(
                        temp_path, target, &candidate, metadata,
                    ));
                }
            }
            return finish_checked_replacement(
                temp_path,
                target,
                expected,
                original_link.as_deref(),
                &metadata,
                sync,
            );
        }
    }

    #[cfg(windows)]
    if let Some(expected) = fingerprint {
        use logseq_graph_windows_replace::{replace_with_backup, Outcome};

        let recovery = temp_path.with_extension("saved.recovery");
        match replace_with_backup(target, temp_path, &recovery).map_err(|source| {
            SourceError::Io {
                path: target.to_owned(),
                source,
            }
        })? {
            Outcome::Replaced => {
                let metadata = fs::symlink_metadata(&recovery);
                return finish_checked_replacement(
                    &recovery, target, expected, None, &metadata, sync,
                );
            }
            Outcome::BackupOnly(source) => {
                return Err(restore_interrupted_replacement(
                    target, &recovery, expected, source,
                ));
            }
        }
    }

    fs::rename(temp_path, target).map_err(|source| SourceError::Io {
        path: target.to_owned(),
        source,
    })?;
    sync_replacement(target, sync)
}

#[cfg(any(windows, test))]
fn restore_interrupted_replacement(
    target: &Path,
    recovery: &Path,
    expected: u64,
    source: io::Error,
) -> SourceError {
    // Creating the link cannot overwrite a file another writer has already installed.
    match fs::hard_link(recovery, target) {
        Ok(()) => {
            drop(fs::remove_file(recovery));
            SourceError::Io {
                path: target.to_owned(),
                source,
            }
        }
        Err(restore_error)
            if restore_error.kind() == io::ErrorKind::AlreadyExists
                && file::read_text(recovery)
                    .is_ok_and(|text| file::content_fingerprint(&text) == expected)
                && fs::remove_file(recovery).is_ok() =>
        {
            // Another writer's page is live and the displaced copy was only the edit's base.
            SourceError::ChangedDuringWrite {
                path: target.to_owned(),
            }
        }
        Err(restore_error) => SourceError::ReplacementInterrupted {
            path: target.to_owned(),
            recovery: recovery.to_owned(),
            source: io::Error::new(
                source.kind(),
                format!("{source}; restoring the page without overwriting failed: {restore_error}"),
            ),
        },
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exchange(temp_path: &Path, target: &Path) -> Result<bool, SourceError> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    use rustix::io::Errno;

    match renameat_with(CWD, temp_path, CWD, target, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(true),
        Err(error)
            if [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS].contains(&error) =>
        {
            Ok(false)
        }
        Err(error) => Err(SourceError::Io {
            path: target.to_owned(),
            source: error.into(),
        }),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn restore_displaced_entry(
    recovery: &Path,
    target: &Path,
    candidate: &fs::Metadata,
    displaced: &fs::Metadata,
) -> SourceError {
    let interrupted = |source| SourceError::ReplacementInterrupted {
        path: target.to_owned(),
        recovery: recovery.to_owned(),
        source,
    };
    let still_candidate = |path: &Path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.dev() == candidate.dev() && metadata.ino() == candidate.ino()
        })
    };
    let changed = || io::Error::other("the page changed again during replacement");
    if !still_candidate(target) {
        return interrupted(changed());
    }
    match exchange(recovery, target) {
        Ok(true) if still_candidate(recovery) => {
            if displaced.is_dir() {
                SourceError::Io {
                    path: target.to_owned(),
                    source: rustix::io::Errno::ISDIR.into(),
                }
            } else {
                SourceError::ChangedDuringWrite {
                    path: target.to_owned(),
                }
            }
        }
        Ok(true) => interrupted(changed()),
        Ok(false) => interrupted(io::Error::new(
            io::ErrorKind::Unsupported,
            "restoring the displaced entry requires an exchange",
        )),
        Err(SourceError::Io { source, .. }) => interrupted(source),
        Err(error) => interrupted(io::Error::other(error)),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn finish_checked_replacement(
    recovery: &Path,
    target: &Path,
    expected: u64,
    original_link: Option<&Path>,
    metadata: &io::Result<fs::Metadata>,
    sync: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
) -> Result<(), SourceError> {
    let matches_base = metadata.as_ref().is_ok_and(|metadata| {
        if metadata.is_file() {
            file::read_text(recovery).is_ok_and(|text| file::content_fingerprint(&text) == expected)
        } else if metadata.is_symlink() {
            // The link's destination was not replaced and still holds its own bytes.
            fs::read_link(recovery).is_ok_and(|link| Some(link.as_path()) == original_link)
        } else {
            false
        }
    });
    if !matches_base {
        return Err(SourceError::ReplacementConflict {
            path: target.to_owned(),
            recovery: recovery.to_owned(),
            sync_error: sync(target.parent()).err().map(Box::new),
        });
    }
    fs::remove_file(recovery).map_err(|source| SourceError::Committed {
        path: target.to_owned(),
        step: recovery.to_owned(),
        source,
    })?;
    sync_replacement(target, sync)
}

fn sync_replacement(
    target: &Path,
    sync: impl FnOnce(Option<&Path>) -> Result<(), SourceError>,
) -> Result<(), SourceError> {
    sync(target.parent()).map_err(|error| match error {
        SourceError::Io { path, source } => SourceError::Committed {
            path: target.to_owned(),
            step: path,
            source,
        },
        other => other,
    })
}

/// Copy the target's permissions onto the temporary file, so replacing a file keeps its mode.
///
/// A missing target keeps the platform default for a newly created file. A stat that fails for any
/// other reason fails the write, because guessing a mode could silently loosen or tighten an
/// existing file's access. On Windows the only preserved bit is the read-only flag; Unix preserves
/// the full mode.
fn preserve_mode(target: &Path, temp_path: &Path) -> Result<(), SourceError> {
    match fs::metadata(target) {
        Ok(metadata) => {
            let permissions = metadata.permissions();
            fs::set_permissions(temp_path, permissions).map_err(|source| SourceError::Io {
                path: temp_path.to_owned(),
                source,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SourceError::Io {
            path: target.to_owned(),
            source,
        }),
    }
}

/// fsync the target's parent directory so the rename itself survives a crash.
///
/// Only Unix lets a process open a directory and sync it. Windows has no equivalent in `std`, so
/// there the rename reaches disk on the operating system's own schedule; this is a weaker,
/// documented guarantee rather than a simulated one.
#[cfg(unix)]
pub(super) fn sync_directory(parent: Option<&Path>) -> Result<(), SourceError> {
    let Some(parent) = parent else {
        return Ok(());
    };
    let file = fs::File::open(parent).map_err(|source| SourceError::Io {
        path: parent.to_owned(),
        source,
    })?;
    file.sync_all().map_err(|source| SourceError::Io {
        path: parent.to_owned(),
        source,
    })
}

#[cfg(not(unix))]
pub(super) fn sync_directory(_parent: Option<&Path>) -> Result<(), SourceError> {
    Ok(())
}

/// Mark a failed durability step after the target already changed.
pub(crate) fn after_commit(target: &Path, error: SourceError) -> SourceError {
    match error {
        SourceError::Io { path, source } => SourceError::Committed {
            path: target.to_owned(),
            step: path,
            source,
        },
        other => other,
    }
}

/// Build a unique temporary path inside `parent`.
///
/// Uniqueness comes from the process id, the nanosecond clock, and a process-wide serial. The
/// `create_new` open turns a collision into an error rather than a silent overwrite.
fn temp_path(parent: &Path) -> PathBuf {
    let serial = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    parent.join(format!(
        "{TEMP_PREFIX}{}-{nanos}-{serial}",
        std::process::id()
    ))
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn a_checked_write_of_an_encrypted_page_stays_encrypted() {
        use std::os::windows::fs::MetadataExt as _;

        const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x4000;
        let encrypted = |path: &Path| {
            fs::metadata(path).unwrap().file_attributes() & FILE_ATTRIBUTE_ENCRYPTED != 0
        };
        let root = graph_root("encrypted");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Page.md");
        fs::write(&target, "- original\n").unwrap();
        let output = std::process::Command::new("cipher")
            .args(["/e", "/a"])
            // `cipher` rejects the verbatim `\\?\` prefix of a canonical path.
            .arg(target.to_str().unwrap().trim_start_matches(r"\\?\"))
            .output()
            .unwrap();
        assert!(
            encrypted(&target),
            "cipher could not encrypt the page: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        write_text_checked(
            &target,
            "- edited\n",
            file::content_fingerprint("- original\n"),
        )
        .unwrap();
        assert!(encrypted(&target));
        assert_eq!(fs::read_to_string(&target).unwrap(), "- edited\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_replacement_restores_only_a_missing_page() {
        use crate::engine::{WriteError, WriteState};

        let root = graph_root("restore-backup");
        let pages = root.join("pages");
        fs::create_dir_all(&pages).unwrap();
        let target = pages.join("Page.md");
        let recovery = pages.join(".page.recovery");
        let interrupted = || io::Error::other("replacement interrupted");
        let base = file::content_fingerprint("- original\r\n");
        fs::write(&recovery, b"- original\r\n").unwrap();
        let restored = restore_interrupted_replacement(&target, &recovery, base, interrupted());
        assert_eq!(
            WriteError::Source(restored).write_state(),
            WriteState::Unwritten
        );
        assert_eq!(fs::read(&target).unwrap(), b"- original\r\n");
        assert!(!recovery.exists());

        fs::write(&recovery, b"- backed up\r\n").unwrap();
        fs::write(&target, b"- external\n").unwrap();
        let conflict = restore_interrupted_replacement(&target, &recovery, base, interrupted());
        assert!(matches!(
            &conflict,
            SourceError::ReplacementInterrupted { recovery: path, .. } if path == &recovery
        ));
        assert_eq!(
            WriteError::Source(conflict).write_state(),
            WriteState::FileChanged
        );
        assert_eq!(fs::read(&target).unwrap(), b"- external\n");
        assert_eq!(fs::read(&recovery).unwrap(), b"- backed up\r\n");

        fs::write(&recovery, b"- original\r\n").unwrap();
        let changed = restore_interrupted_replacement(&target, &recovery, base, interrupted());
        assert!(matches!(&changed, SourceError::ChangedDuringWrite { .. }));
        assert_eq!(
            WriteError::Source(changed).write_state(),
            WriteState::Unwritten
        );
        assert_eq!(fs::read(&target).unwrap(), b"- external\n");
        assert!(!recovery.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn checked_replacement_retains_an_external_atomic_save_after_the_final_check() {
        use crate::engine::{WriteError, WriteState};

        let root = graph_root("checked-exchange");
        let pages = root.join("pages");
        fs::create_dir_all(&pages).expect("create pages");
        let target = pages.join("Page.md");
        let external = pages.join("external-save");
        fs::write(&target, b"- original\n").expect("write page");
        fs::write(&external, b"- external\r\n").expect("prepare external replacement");
        write_text_checked(
            &target,
            "- current\n",
            file::content_fingerprint("- original\n"),
        )
        .expect("replace an unchanged page");
        assert_eq!(fs::read_dir(&pages).unwrap().count(), 2);

        let error = write_text_inner(
            &target,
            "- local\n",
            Some(file::content_fingerprint("- current\n")),
            sync_directory,
            || fs::rename(&external, &target),
        )
        .expect_err("report the displaced external save");
        let SourceError::ReplacementConflict {
            path,
            recovery,
            sync_error: None,
        } = &error
        else {
            panic!("expected a recoverable replacement conflict, got {error:?}");
        };
        assert_eq!(path, &target);
        assert_eq!(recovery.parent(), Some(pages.as_path()));
        assert_eq!(recovery.extension(), Some(std::ffi::OsStr::new("recovery")));
        assert!(error.to_string().contains(&recovery.display().to_string()));
        assert_eq!(fs::read(recovery).unwrap(), b"- external\r\n");
        assert_eq!(fs::read(&target).unwrap(), b"- local\n");
        assert_eq!(
            WriteError::Source(error).write_state(),
            WriteState::FileChanged
        );
        fs::remove_dir_all(&root).expect("remove test graph");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn checked_replacement_restores_a_directory_displaced_after_the_final_check() {
        let root = graph_root("checked-exchange-directory");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Page.md");
        fs::write(&target, "- base\n").unwrap();

        let error = write_text_inner(
            &target,
            "- local\n",
            Some(file::content_fingerprint("- base\n")),
            sync_directory,
            || {
                fs::remove_file(&target)?;
                fs::create_dir(&target)?;
                fs::write(target.join("kept.txt"), b"external")
            },
        )
        .expect_err("refuse to replace a directory");
        assert!(matches!(
            error,
            SourceError::Io { path, source }
                if path == target && source.kind() == io::ErrorKind::IsADirectory
        ));
        assert_eq!(fs::read(target.join("kept.txt")).unwrap(), b"external");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    use super::*;

    /// A graph root that exists for the duration of one test.
    fn graph_root(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "logseq-graph-recycle-{label}-{}-{serial}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create graph root");
        // `move_to_recycle` answers canonical paths (TMPDIR may be a symlink, as on macOS).
        fs::canonicalize(&root).expect("canonicalize graph root")
    }

    #[test]
    fn the_recycled_name_carries_the_directory_it_came_from() {
        let root = graph_root("prefix");
        fs::create_dir_all(root.join("pages")).expect("create pages");
        fs::write(root.join("pages/Some Note.md"), b"- one\n").expect("write page");

        let recycled = move_to_recycle(&root, Path::new("pages/Some Note.md")).expect("recycle");

        assert_eq!(recycled, root.join("logseq/.recycle/pages_Some Note.md"));
        assert_eq!(
            fs::read(&recycled).expect("read recycled"),
            b"- one\n",
            "the move preserves the bytes"
        );
        assert!(!root.join("pages/Some Note.md").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rename_whose_directory_sync_fails_still_reports_the_new_bytes() {
        let root = graph_root("syndir");
        fs::create_dir_all(root.join("pages")).expect("create pages");
        let target = root.join("pages/Page.md");
        fs::write(&target, b"- old\n").expect("write page");

        let error = write_text_with_sync(&target, "- new\n", |_| {
            Err(SourceError::Io {
                path: target.parent().expect("page has a parent").to_owned(),
                source: io::Error::other("injected directory sync failure"),
            })
        })
        .expect_err("the sync seam fails after the rename");

        assert!(
            matches!(error, SourceError::Committed { .. }),
            "expected Committed, got {error:?}"
        );
        assert_eq!(
            fs::read(&target).expect("read target"),
            b"- new\n",
            "the rename already made the new bytes visible"
        );
        let residues: Vec<_> = fs::read_dir(root.join("pages"))
            .expect("list pages")
            .filter_map(|entry| {
                let name = entry.expect("entry").file_name();
                name.to_string_lossy()
                    .starts_with(TEMP_PREFIX)
                    .then_some(name)
            })
            .collect();
        assert!(residues.is_empty(), "the temporary name is gone");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_create_whose_bytes_cannot_be_synced_leaves_no_target() {
        let root = graph_root("create-sync");
        fs::create_dir_all(root.join("pages")).expect("create pages");
        let target = root.join("pages/Page.md");
        let error = create_text_with_sync(
            &target,
            "- new\n",
            |_| Err(io::Error::other("injected file sync failure")),
            |_| Ok(()),
        )
        .expect_err("the injected create sync fails");

        assert!(
            matches!(error, SourceError::Io { .. }),
            "a create that removed its failed file is still unwritten: {error:?}"
        );
        assert!(!target.exists(), "the failed create leaves no page file");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_create_whose_directory_sync_fails_names_the_target_and_the_step() {
        let root = graph_root("create-syndir");
        fs::create_dir_all(root.join("pages")).expect("create pages");
        let target = root.join("pages/Page.md");
        let parent = target.parent().expect("page has a parent").to_owned();
        let error = create_text_with_sync(
            &target,
            "- new\n",
            |_| Ok(()),
            move |_| {
                Err(SourceError::Io {
                    path: parent,
                    source: io::Error::other("injected directory sync failure"),
                })
            },
        )
        .expect_err("the injected directory sync fails after the create");

        match error {
            SourceError::Committed { path, step, source } => {
                assert_eq!(path, target, "the changed file is the created target");
                assert_eq!(
                    step,
                    target.parent().expect("page has a parent"),
                    "the failed step is the parent directory"
                );
                assert_eq!(source.to_string(), "injected directory sync failure");
            }
            other => panic!("expected Committed, got {other:?}"),
        }
        assert_eq!(
            fs::read(&target).expect("read created file"),
            b"- new\n",
            "the create already made the new bytes visible"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_journal_file_is_prefixed_with_journals_not_pages() {
        let root = graph_root("journal");
        fs::create_dir_all(root.join("journals")).expect("create journals");
        fs::write(root.join("journals/2024-01-02.md"), b"- entry\n").expect("write journal");

        let recycled =
            move_to_recycle(&root, Path::new("journals/2024-01-02.md")).expect("recycle");

        assert_eq!(
            recycled,
            root.join("logseq/.recycle/journals_2024-01-02.md")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_path_outside_pages_and_journals_is_refused_before_anything_moves() {
        let root = graph_root("refused");
        fs::create_dir_all(root.join("logseq")).expect("create logseq");
        fs::write(root.join("logseq/config.edn"), b"{}").expect("write config");

        let error = move_to_recycle(&root, Path::new("logseq/config.edn"))
            .expect_err("a configuration file is not a page");

        assert!(
            matches!(error, SourceError::InvalidPageName { .. }),
            "expected InvalidPageName, got {error:?}"
        );
        assert!(
            root.join("logseq/config.edn").exists(),
            "the refused file stays where it was"
        );
        assert!(
            !root.join("logseq/.recycle").exists(),
            "a refusal creates no recycle directory"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
