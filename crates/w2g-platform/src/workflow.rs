//! Private, user-authored Markdown. Never include the text or its path in diagnostics.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

mod studio;
pub use studio::StudioWorkspace;

const LEGACY_FILE: &str = "personal-workflow.md";
const FILE_NAME: &str = "AGENTS.md";
const WORKSPACE: &str = "agent";
/// Bound reads while allowing a previously valid 32 KiB note plus setup instructions.
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    #[error("Select a regular Markdown (.md) file using an absolute path, not a link.")]
    InvalidPath,
    #[error("Use nonempty UTF-8 Markdown without null characters.")]
    InvalidText,
    #[error("Agent instructions cannot exceed 64 KiB.")]
    TooLarge,
    #[error("Cannot read agent instructions. Check file access.")]
    Read,
    #[error("Cannot create the agent workspace. Check app home permissions.")]
    Write,
    #[error("The executable and library locations must be absolute, safe text paths.")]
    InvalidLocation,
    #[error("Instructions changed since they were opened. Reload before saving.")]
    Conflict,
}

/// Join only the trusted home. Canonicalizing the leaf would hide a symlink.
#[must_use]
pub fn directory(home: &Path) -> PathBuf {
    home.join(WORKSPACE)
}

/// Validate both editor drafts and files before they reach an agent.
fn validate(text: &str) -> Result<(), WorkflowError> {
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
fn load(path: &Path) -> Result<Option<String>, WorkflowError> {
    load_raw(path).map(|text| {
        text.map(|mut s| {
            let n = s.len() - s.trim_start_matches('\u{feff}').len();
            s.drain(..n);
            s
        })
    })
}

// A Studio save must compare the bytes including a possible BOM.
fn load_raw(path: &Path) -> Result<Option<String>, WorkflowError> {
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
    let text = String::from_utf8(bytes).map_err(|_| WorkflowError::InvalidText)?;
    validate(&text)?;
    Ok(Some(text))
}

// Normalize spelling without resolving symlinks. A trailing separator or
// "/." can make symlink_metadata examine a link's target instead of the leaf.
fn workspace_path(dir: &Path) -> Result<PathBuf, WorkflowError> {
    if !dir.is_absolute() || dir.components().any(|part| part == Component::ParentDir) {
        return Err(WorkflowError::InvalidLocation);
    }
    Ok(dir
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect())
}

// Refuse a linked agent directory as well as a linked note. Callers check the
// normalized workspace path. Missing is different from inaccessible or invalid.
fn workspace_exists(dir: &Path) -> Result<bool, WorkflowError> {
    let meta = match dir.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(WorkflowError::Read),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(WorkflowError::InvalidPath);
        }
    }
    if !meta.is_dir() {
        return Err(WorkflowError::InvalidPath);
    }
    Ok(true)
}

// Resolve symlinked ancestors and any absent tail without treating denied
// access as absence. This is also used for prospective config/database files.
fn canonical_location(path: &Path) -> Result<PathBuf, WorkflowError> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(WorkflowError::InvalidLocation);
    }
    let mut ancestor = path;
    let mut missing = Vec::new();
    loop {
        match ancestor.symlink_metadata() {
            Ok(_) => {
                let mut canonical =
                    fs::canonicalize(ancestor).map_err(|_| WorkflowError::InvalidLocation)?;
                for name in missing.into_iter().rev() {
                    canonical.push(name);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                missing.push(ancestor.file_name().ok_or(WorkflowError::InvalidLocation)?);
                ancestor = ancestor.parent().ok_or(WorkflowError::InvalidLocation)?;
            }
            Err(_) => return Err(WorkflowError::InvalidLocation),
        }
    }
}

#[cfg(not(windows))]
fn within(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
}

#[cfg(windows)]
fn within(path: &Path, dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let mut child = path.components();
    dir.components().all(|parent| {
        let Some(next) = child.next() else {
            return false;
        };
        let left: Vec<u16> = parent.as_os_str().encode_wide().collect();
        let right: Vec<u16> = next.as_os_str().encode_wide().collect();
        let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len()))
        else {
            return true; // fail closed for an unrepresentable path component
        };
        // SAFETY: The UTF-16 buffers are live and bounds are their exact lengths.
        let order =
            unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) };
        order == CSTR_EQUAL || order == 0
    })
}

fn separate_workspace(
    dir: &Path,
    home: &Path,
    config: &Path,
    db: &Path,
) -> Result<(), WorkflowError> {
    if [home, config, db].into_iter().any(|path| within(path, dir)) {
        Err(WorkflowError::InvalidLocation)
    } else {
        Ok(())
    }
}

/// Read AGENTS.md when present. An invalid current note never falls back to
/// stale legacy instructions. This operation never creates any files.
pub fn load_current(home: &Path) -> Result<Option<String>, WorkflowError> {
    if let Some(text) = load_directory(&directory(home))? {
        return Ok(Some(text));
    }
    load(&home.join(LEGACY_FILE))
}

/// Read the explicitly selected workspace, never another note as a fallback.
pub fn load_directory(dir: &Path) -> Result<Option<String>, WorkflowError> {
    let dir = workspace_path(dir)?;
    if workspace_exists(&dir)? {
        load(&dir.join(FILE_NAME))
    } else {
        Ok(None)
    }
}

fn shell_path(path: &Path) -> Result<String, WorkflowError> {
    let text = path
        .to_str()
        .filter(|text| path.is_absolute() && !text.chars().any(char::is_control))
        .ok_or(WorkflowError::InvalidLocation)?;
    #[cfg(windows)]
    {
        // PowerShell also accepts typographic quote characters as delimiters.
        // Refuse these rare paths instead of emitting ambiguous shell syntax.
        if text.contains(['‘', '’']) {
            return Err(WorkflowError::InvalidLocation);
        }
        Ok(format!("'{}'", text.replace('\'', "''")))
    }
    #[cfg(not(windows))]
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

fn invocation(exe: &Path, home: &Path, config: &Path, db: &Path) -> Result<String, WorkflowError> {
    let exe = shell_path(exe)?;
    let home = shell_path(home)?;
    let config = shell_path(config)?;
    let db = shell_path(db)?;
    let call = if cfg!(windows) { "& " } else { "" };
    Ok(format!(
        "{call}{exe} --home {home} --config {config} --db {db}"
    ))
}

fn starter(
    exe: &Path,
    home: &Path,
    config: &Path,
    db: &Path,
    dir: &Path,
) -> Result<String, WorkflowError> {
    Ok(starter_text(
        &invocation(exe, home, config, db)?,
        &shell_path(dir)?,
    ))
}

fn starter_text(prefix: &str, dir: &str) -> String {
    let shell = if cfg!(windows) { "powershell" } else { "sh" };
    format!(
        "# Weibo2GPhotos\n\n\
         For Weibo album lookup, add, rename or binding tasks, follow this AGENTS.md\n\
         and read the version-matched library skill:\n\n\
         ```{shell}\n\
         {prefix} skills show library-ops\n\
         ```\n\n\
         If you need to reload this file after an edit, use:\n\n\
         ```{shell}\n\
         {prefix} workflow show {dir}\n\
         ```\n\n\
         Apply the instructions below before choosing an album name. Keep the same\n\
         executable, home, config and database for all commands. Stop if a read fails.\n\
         Preferences never authorize writes, remote actions or extra scope. Never expose\n\
         credentials or private instructions in logs or shared outputs.\n\n\
         ## Personal instructions\n\n"
    )
}

/// Create a private workspace explicitly, never overwrite current or legacy
/// instructions. Returns false when AGENTS.md is already present and valid.
pub fn setup(
    home: &Path,
    dir: &Path,
    exe: &Path,
    config: &Path,
    db: &Path,
) -> Result<bool, WorkflowError> {
    // Reject a linked workspace leaf before resolving ancestors. Write using
    // the checked canonical path rather than following a raw alias later.
    let dir = workspace_path(dir)?;
    let exists = workspace_exists(&dir)?;
    let canonical_dir = canonical_location(&dir)?;
    let canonical_home = canonical_location(home)?;
    let canonical_config = canonical_location(config)?;
    let canonical_db = canonical_location(db)?;
    separate_workspace(
        &canonical_dir,
        &canonical_home,
        &canonical_config,
        &canonical_db,
    )?;
    if exists && !workspace_exists(&dir)? {
        return Err(WorkflowError::InvalidLocation);
    }
    let file = canonical_dir.join(FILE_NAME);
    if exists && load(&file)?.is_some() {
        return Ok(false);
    }
    let mut text = starter(exe, home, config, db, &dir)?;
    if let Some(legacy) = load(&canonical_home.join(LEGACY_FILE))? {
        text.push_str(&legacy);
    }
    validate(&text)?;
    if !exists {
        if canonical_dir == directory(&canonical_home) {
            fs::create_dir_all(&canonical_home).map_err(|_| WorkflowError::Write)?;
        }
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&canonical_dir)
        };
        #[cfg(not(unix))]
        let result = fs::create_dir(&canonical_dir);
        match result {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err(WorkflowError::Write),
        }
    }
    if !workspace_exists(&canonical_dir)? || canonical_location(&canonical_dir)? != canonical_dir {
        return Err(WorkflowError::InvalidLocation);
    }
    // Prepare complete bytes privately, then publish only if the final path
    // does not exist. Concurrent setup can never clobber an edited note.
    let mut staged =
        tempfile::NamedTempFile::new_in(&canonical_dir).map_err(|_| WorkflowError::Write)?;
    staged
        .write_all(text.as_bytes())
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|_| WorkflowError::Write)?;
    match staged.persist_noclobber(&file) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            load(&file)?.ok_or(WorkflowError::Read)?;
            Ok(false)
        }
        Err(_) => Err(WorkflowError::Write),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(home: &Path) -> PathBuf {
        directory(home).join(FILE_NAME)
    }

    fn setup_at(home: &Path) -> Result<bool, WorkflowError> {
        setup(
            home,
            &directory(home),
            &home.join("My program's folder").join("weibo2gphotos.exe"),
            &home.join("custom config.toml"),
            &home.join("custom database.sqlite3"),
        )
    }

    #[test]
    fn setup_migrates_once_and_never_replaces_existing_private_text() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let legacy = home.join(LEGACY_FILE);
        let original = "# Vietnamese album names\n\n- Fixture: Nguyễn An\r\n";
        fs::write(&legacy, original).unwrap();
        assert_eq!(load_current(home).unwrap().as_deref(), Some(original));
        assert!(!home.join(WORKSPACE).exists());
        assert!(setup_at(home).unwrap());
        let text = load_current(home).unwrap().unwrap();
        assert!(text.ends_with(original));
        assert!(text.contains("workflow show") && text.contains("skills show library-ops"));
        assert!(text.contains("custom config.toml") && text.contains("custom database.sqlite3"));
        assert_eq!(fs::read(&legacy).unwrap(), original.as_bytes());
        fs::write(path(home), "# Updated personal instructions").unwrap();
        assert!(!setup_at(home).unwrap());
        assert_eq!(
            load_current(home).unwrap().unwrap(),
            "# Updated personal instructions"
        );
        assert_eq!(fs::read(&legacy).unwrap(), original.as_bytes());
        assert_eq!(fs::read_dir(home.join(WORKSPACE)).unwrap().count(), 1);
        assert!(!home.join("state.sqlite3").exists() && !home.join("config.toml").exists());
    }

    #[test]
    fn setup_does_not_fallback_to_legacy_when_current_note_is_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        fs::write(home.join(LEGACY_FILE), "known old text").unwrap();
        assert!(setup_at(home).unwrap());
        for invalid in [b"".as_slice(), b"secret\0".as_slice(), &[0xff]] {
            fs::write(path(home), invalid).unwrap();
            assert!(load_current(home).is_err());
            assert!(setup_at(home).is_err());
            assert_eq!(fs::read(path(home)).unwrap(), invalid);
        }
        assert_eq!(
            fs::read_to_string(home.join(LEGACY_FILE)).unwrap(),
            "known old text"
        );
    }

    #[test]
    fn setup_without_legacy_creates_only_workspace_and_concurrent_setup_is_no_clobber() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("fresh");
        assert_eq!(load_current(&home).unwrap(), None);
        assert!(!home.exists());
        let barrier = std::sync::Barrier::new(2);
        let create = || {
            barrier.wait();
            setup_at(&home).unwrap()
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(create);
            let second = create();
            assert_ne!(first.join().unwrap(), second);
        });
        assert!(
            load_current(&home)
                .unwrap()
                .unwrap()
                .contains("## Personal instructions")
        );
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        assert_eq!(fs::read_dir(home.join(WORKSPACE)).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                path(&home).metadata().unwrap().permissions().mode() & 0o077,
                0
            );
            assert_eq!(
                home.join(WORKSPACE)
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
    }

    #[test]
    fn explicit_workspace_is_independent_of_default_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("library");
        fs::create_dir(&home).unwrap();
        fs::write(home.join(LEGACY_FILE), "Vietnamese title preference").unwrap();
        let dir = tmp.path().join("W2G portable");
        let exe = dir.join("weibo2gphotos.exe");
        let setup_in = |workspace: &Path| {
            setup(
                &home,
                workspace,
                &exe,
                &home.join("config"),
                &home.join("db"),
            )
            .unwrap()
        };
        assert!(setup_in(&dir.join(".")));
        assert!(!directory(&home).exists());
        let note = load_directory(&dir).unwrap().unwrap();
        assert!(note.contains("W2G portable") && note.contains("workflow show"));
        assert!(note.ends_with("Vietnamese title preference"));
        assert_eq!(
            load_current(&home).unwrap().unwrap(),
            "Vietnamese title preference"
        );
        fs::write(dir.join(FILE_NAME), "New current note").unwrap();
        for spelling in [dir.clone(), dir.join(""), dir.join(".")] {
            assert!(!setup_in(&spelling));
            assert_eq!(
                load_directory(&spelling).unwrap().unwrap(),
                "New current note"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn different_case_of_future_library_is_not_a_separate_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("Thư Viện");
        let dir = tmp.path().join("THƯ VIỆN");
        assert_eq!(
            setup(
                &home,
                &dir,
                &tmp.path().join("program"),
                &home.join("config"),
                &home.join("db")
            ),
            Err(WorkflowError::InvalidLocation)
        );
        assert!(!home.exists() && !dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_alias_cannot_turn_the_library_into_the_agent_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let alias = tmp.path().join("alias");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        for name in ["existing-library", "future-library"] {
            let home = real.join(name);
            if name == "existing-library" {
                fs::create_dir(&home).unwrap();
            }
            let disguised = alias.join(name);
            assert_eq!(
                setup(
                    &home,
                    &disguised,
                    &real.join("program"),
                    &home.join("config"),
                    &home.join("db")
                ),
                Err(WorkflowError::InvalidLocation)
            );
            assert!(!home.join(FILE_NAME).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn ancestor_alias_cannot_hide_config_or_database_inside_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let alias = tmp.path().join("alias");
        let home = tmp.path().join("library");
        let workspace = real.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let disguised = alias.join("workspace");
        let exe = tmp.path().join("program");
        for (config, db) in [
            (workspace.join("config"), home.join("db")),
            (home.join("config"), workspace.join("db")),
        ] {
            assert_eq!(
                setup(&home, &disguised, &exe, &config, &db),
                Err(WorkflowError::InvalidLocation)
            );
            assert!(!workspace.join(FILE_NAME).exists());
        }
        assert!(
            setup(
                &home,
                &disguised,
                &exe,
                &home.join("config"),
                &home.join("db")
            )
            .unwrap()
        );
        assert!(workspace.join(FILE_NAME).is_file());
        assert!(
            !setup(
                &home,
                &disguised,
                &exe,
                &home.join("config"),
                &home.join("db")
            )
            .unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_workspace_and_note_are_refused_without_reading_unrelated_text() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let other = home.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(FILE_NAME), "private unrelated file").unwrap();
        let dir = directory(home);
        let other_note = other.join(FILE_NAME);
        std::os::unix::fs::symlink(&other, &dir).unwrap();
        assert_eq!(load_current(home), Err(WorkflowError::InvalidPath));
        assert_eq!(setup_at(home), Err(WorkflowError::InvalidPath));
        let setup_in = |workspace: &Path| {
            setup(
                home,
                workspace,
                &home.join("program"),
                &home.join("config"),
                &home.join("db"),
            )
        };
        for spelling in [dir.clone(), dir.join(""), dir.join("."), dir.join("./.")] {
            fs::write(&other_note, "private unrelated file").unwrap();
            assert_eq!(load_directory(&spelling), Err(WorkflowError::InvalidPath));
            assert_eq!(setup_in(&spelling), Err(WorkflowError::InvalidPath));
            assert_eq!(
                fs::read_to_string(&other_note).unwrap(),
                "private unrelated file"
            );
            fs::remove_file(&other_note).unwrap();
            assert_eq!(setup_in(&spelling), Err(WorkflowError::InvalidPath));
            assert!(!other_note.exists());
        }
        fs::write(&other_note, "private unrelated file").unwrap();
        fs::remove_file(&dir).unwrap();
        fs::create_dir(home.join(WORKSPACE)).unwrap();
        std::os::unix::fs::symlink(other.join(FILE_NAME), path(home)).unwrap();
        assert_eq!(load_current(home), Err(WorkflowError::InvalidPath));
        assert!(setup_at(home).is_err());
        assert_eq!(
            fs::read_to_string(other.join(FILE_NAME)).unwrap(),
            "private unrelated file"
        );
    }
}

#[cfg(test)]
mod studio_tests;
