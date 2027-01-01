//! Private, user-authored Markdown. Never include the text or its path in diagnostics.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use w2g_core::paths::write_bytes_atomic;

const FILE_NAME: &str = "personal-workflow.md";
/// Maximum UTF-8 size, including an optional byte order mark on import.
pub const MAX_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    #[error("Select a regular Markdown (.md) file using an absolute path, not a link.")]
    InvalidPath,
    #[error("Use nonempty UTF-8 Markdown without null characters.")]
    InvalidText,
    #[error("The personal workflow cannot exceed 32 KiB.")]
    TooLarge,
    #[error("Cannot read the personal workflow. Check file access.")]
    Read,
    #[error("Cannot save the personal workflow. Check app home permissions and try again.")]
    Write,
    #[error("The saved workflow changed. Review the latest version before saving again.")]
    Conflict,
}

/// Join only the trusted home. Canonicalizing the leaf would hide a symlink.
#[must_use]
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE_NAME)
}

/// Validate both editor drafts and files before they reach an agent.
pub fn validate(text: &str) -> Result<(), WorkflowError> {
    if text.len() > MAX_BYTES {
        return Err(WorkflowError::TooLarge);
    }
    if text.trim_start_matches('\u{feff}').trim().is_empty() || text.contains('\0') {
        return Err(WorkflowError::InvalidText);
    }
    Ok(())
}

// Check the opened handle, not just a pre-open path that can change underneath us.
fn regular_file(options: &mut OpenOptions, path: &Path) -> std::io::Result<File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    if !meta.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Load a saved workflow or a selected import. Only an absent file means no note.
pub fn load(path: &Path) -> Result<Option<String>, WorkflowError> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err(WorkflowError::InvalidPath);
    }
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(WorkflowError::Read),
        Ok(meta) if !meta.is_file() => return Err(WorkflowError::InvalidPath),
        Ok(_) => {}
    }
    let file = regular_file(File::options().read(true), path).map_err(|_| WorkflowError::Read)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| WorkflowError::Read)?;
    if bytes.len() > MAX_BYTES {
        return Err(WorkflowError::TooLarge);
    }
    let mut text = String::from_utf8(bytes).map_err(|_| WorkflowError::InvalidText)?;
    validate(&text)?;
    let bom_bytes = text.len() - text.trim_start_matches('\u{feff}').len();
    text.drain(..bom_bytes);
    Ok(Some(text))
}

/// Commit an edited draft only if the last loaded home copy is still current.
pub fn save(home_file: &Path, expected: Option<&str>, text: &str) -> Result<(), WorkflowError> {
    if !home_file.is_absolute() || home_file.file_name() != Some(FILE_NAME.as_ref()) {
        return Err(WorkflowError::InvalidPath);
    }
    validate(text)?;
    let home = home_file.parent().ok_or(WorkflowError::InvalidPath)?;
    std::fs::create_dir_all(home).map_err(|_| WorkflowError::Write)?;
    // The note itself is atomically replaced, so serialize editors on a stable sibling.
    let lock = regular_file(
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
        &home.join(".personal-workflow.md.lock"),
    )
    .map_err(|_| WorkflowError::Write)?;
    lock.try_lock().map_err(|_| WorkflowError::Write)?;
    // Pasting a BOM into the editor must not cause a false conflict on the next save.
    if load(home_file)?.as_deref() != expected.map(|s| s.trim_start_matches('\u{feff}')) {
        return Err(WorkflowError::Conflict);
    }
    write_bytes_atomic(home_file, text.trim_start_matches('\u{feff}').as_bytes())
        .map_err(|_| WorkflowError::Write)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn import_is_a_snapshot_and_saving_detects_stale_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.MD");
        let target = path(&dir.path().join("home"));
        let original = "\u{feff}# First\r\n\r\n* \u{4e2d}\r\n";
        fs::write(&source, original).unwrap();
        let draft = load(&source).unwrap().unwrap();
        assert_eq!(draft, &original[3..]);
        assert_eq!(load(&target).unwrap(), None);
        assert!(!target.parent().unwrap().exists());
        assert_eq!(save(&source, None, "new"), Err(WorkflowError::InvalidPath));
        save(&target, None, &draft).unwrap();
        assert_eq!(save(&target, None, "other"), Err(WorkflowError::Conflict));
        save(&target, Some(&draft), "revised").unwrap();
        assert_eq!(
            save(&target, Some(&draft), "stale"),
            Err(WorkflowError::Conflict)
        );
        assert_eq!(load(&target).unwrap().as_deref(), Some("revised"));
        assert_eq!(fs::read_to_string(source).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(target.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        fs::remove_file(&target).unwrap();
        assert_eq!(
            save(&target, Some("revised"), "stale"),
            Err(WorkflowError::Conflict)
        );
        assert!(!target.exists());
    }

    #[test]
    fn validation_is_byte_bounded_and_never_overwrites_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let target = path(dir.path());
        let full = "\u{00e9}".repeat(MAX_BYTES / 2);
        save(&target, None, &full).unwrap();
        assert_eq!(load(&target).unwrap().as_deref(), Some(full.as_str()));
        for invalid in ["", "\u{feff} \n", "note\0", &format!("{full}!")] {
            assert!(save(&target, Some(&full), invalid).is_err());
            assert_eq!(fs::read_to_string(&target).unwrap(), full);
        }
        fs::write(&target, format!("{full}\u{00e9}")).unwrap();
        assert_eq!(load(&target), Err(WorkflowError::TooLarge));
        fs::write(&target, [0xff]).unwrap();
        assert_eq!(load(&target), Err(WorkflowError::InvalidText));
        assert!(save(&target, None, "other").is_err());
        assert_eq!(fs::read(&target).unwrap(), [0xff]);
    }

    #[test]
    fn pasted_byte_order_mark_does_not_conflict_with_the_next_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        let pasted = "\u{feff}first";
        save(&file, None, pasted).unwrap();
        assert_eq!(load(&file).unwrap().as_deref(), Some("first"));
        save(&file, Some(pasted), "second").unwrap();
        assert_eq!(load(&file).unwrap().as_deref(), Some("second"));
    }

    #[test]
    fn competing_saves_cannot_both_replace_the_same_revision() {
        let dir = tempfile::tempdir().unwrap();
        let target = path(dir.path());
        save(&target, None, "initial").unwrap();
        let barrier = std::sync::Barrier::new(2);
        let attempt = |text| {
            barrier.wait();
            save(&target, Some("initial"), text).is_ok()
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| attempt("first"));
            let second = attempt("second");
            assert_ne!(first.join().unwrap(), second);
            let winner = if second { "second" } else { "first" };
            assert_eq!(load(&target).unwrap().as_deref(), Some(winner));
        });
    }

    #[cfg(unix)]
    #[test]
    fn never_read_or_replace_a_symlinked_note() {
        let dir = tempfile::tempdir().unwrap();
        let target = path(dir.path());
        let other = dir.path().join("other.md");
        fs::write(&other, "unrelated").unwrap();
        std::os::unix::fs::symlink(&other, &target).unwrap();
        assert_eq!(load(&target), Err(WorkflowError::InvalidPath));
        assert!(save(&target, None, "new").is_err());
        assert!(target.is_symlink());
        assert_eq!(fs::read_to_string(other).unwrap(), "unrelated");
    }
}
