use super::*;

fn open(home: &Path, exe: &str) -> Result<StudioWorkspace, WorkflowError> {
    StudioWorkspace::open(
        home,
        &home.join(exe),
        &home.join("cfg.toml"),
        &home.join("db"),
    )
}

#[test]
fn studio_reads_legacy_and_only_refreshes_its_generated_header_if_the_binary_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let note = "Prefer Vietnamese names.\r\n## Personal instructions\nSynthetic only.\n";
    fs::write(home.join(LEGACY_FILE), note).unwrap();
    let first = open(home, "Old Dana's --home portable").unwrap();
    assert_eq!(first.instructions(), note);
    assert_eq!(
        first.directory(),
        fs::canonicalize(directory(home)).unwrap()
    );
    let second = open(home, "new exe").unwrap();
    assert_eq!(second.instructions(), note);
    let file = load_directory(second.directory()).unwrap().unwrap();
    assert!(file.contains("new exe") && !file.contains("Old Dana") && file.ends_with(note));
    for term in [
        "new exe",
        "--home",
        "cfg.toml",
        "--db",
        "skills guide --brief",
    ] {
        assert!(second.session_context().contains(term), "missing: {term}");
    }
    assert!(!second.session_context().contains("Vietnamese"));
    assert_eq!(fs::read(home.join(LEGACY_FILE)).unwrap(), note.as_bytes());
    assert!(!home.join("db").exists() && !home.join("cfg.toml").exists());
}

#[test]
fn arbitrary_user_file_is_untouched_until_a_save_and_changed_notes_do_not_get_clobbered() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = directory(tmp.path());
    fs::create_dir(&dir).unwrap();
    let file = dir.join(FILE_NAME);
    let note = "\u{feff}# Private\r\n\r\n## Personal instructions\r\n\r\nFixture.\r\n";
    fs::write(&file, note).unwrap();
    let mut first = open(tmp.path(), "exe1").unwrap();
    let mut second = open(tmp.path(), "exe2").unwrap();
    assert_eq!(fs::read(&file).unwrap(), note.as_bytes());
    assert_eq!(first.instructions(), note.trim_start_matches('\u{feff}'));
    first.save("Ưu tiên tên tiếng Việt.").unwrap();
    assert_eq!(second.save("stale"), Err(WorkflowError::Conflict));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "\u{feff}Ưu tiên tên tiếng Việt."
    );
    fs::write(&file, "External edit").unwrap();
    assert_eq!(
        first.save("overwrites outside editor"),
        Err(WorkflowError::Conflict)
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "External edit");
}

#[test]
fn simultaneous_studio_saves_commit_exactly_one_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let a = open(tmp.path(), "exe").unwrap();
    let b = a.clone();
    let barrier = std::sync::Barrier::new(2);
    let save = |mut workspace: StudioWorkspace, new_text: &str| {
        barrier.wait();
        workspace.save(new_text)
    };
    let (one, two) = std::thread::scope(|scope| {
        let one = scope.spawn(|| save(a, "Alpha"));
        let two = scope.spawn(|| save(b, "Beta"));
        (one.join().unwrap(), two.join().unwrap())
    });
    assert!(matches!(
        (one, two),
        (Ok(()), Err(WorkflowError::Conflict)) | (Err(WorkflowError::Conflict), Ok(()))
    ));
    assert!(matches!(
        open(tmp.path(), "exe").unwrap().instructions(),
        "Alpha" | "Beta"
    ));
}

#[test]
fn fresh_panel_can_save_clear_and_reopen_preference_without_its_old_text() {
    let tmp = tempfile::tempdir().unwrap();
    let mut workspace = open(tmp.path(), "portable").unwrap();
    assert!(workspace.instructions().is_empty());
    workspace.save("Names in Vietnamese").unwrap();
    assert_eq!(
        open(tmp.path(), "portable").unwrap().instructions(),
        "Names in Vietnamese"
    );
    workspace.save("").unwrap();
    assert!(
        open(tmp.path(), "portable")
            .unwrap()
            .instructions()
            .is_empty()
    );
    assert!(
        !load_current(tmp.path())
            .unwrap()
            .unwrap()
            .contains("Names in Vietnamese")
    );
}

#[test]
fn invalid_or_raced_instruction_cannot_change_acknowledged_saved_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut workspace = open(tmp.path(), "portable").unwrap();
    let path = workspace.directory().join(FILE_NAME);
    let saved = fs::read(&path).unwrap();
    assert_eq!(workspace.save("bad\0text"), Err(WorkflowError::InvalidText));
    assert_eq!(
        workspace.save(&"x".repeat(MAX_BYTES)),
        Err(WorkflowError::TooLarge)
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    // Even a change to only the UTF-8 BOM is someone else's edit.
    fs::write(&path, [b"\xef\xbb\xbf".as_slice(), &saved].concat()).unwrap();
    assert_eq!(workspace.save("stale"), Err(WorkflowError::Conflict));
    fs::remove_file(&path).unwrap();
    assert_eq!(workspace.save("stale"), Err(WorkflowError::Conflict));
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn save_refuses_a_linked_workspace_lock_or_note_including_after_open() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let mut workspace = open(tmp.path(), "portable").unwrap();
    let dir = workspace.directory().to_owned();
    let unrelated = tmp.path().join("unrelated.md");
    fs::write(&unrelated, "untouched").unwrap();
    let lock = dir.join(".instructions.lock");
    symlink(&unrelated, &lock).unwrap();
    assert_eq!(workspace.save("no"), Err(WorkflowError::Write));
    fs::remove_file(lock).unwrap();
    fs::remove_file(dir.join(FILE_NAME)).unwrap();
    symlink(&unrelated, dir.join(FILE_NAME)).unwrap();
    assert_eq!(workspace.save("no"), Err(WorkflowError::InvalidPath));
    fs::rename(&dir, tmp.path().join("moved-workspace")).unwrap();
    symlink(tmp.path(), &dir).unwrap();
    assert_eq!(workspace.save("no"), Err(WorkflowError::InvalidPath));
    assert_eq!(fs::read_to_string(&unrelated).unwrap(), "untouched");
}

#[test]
fn rebinding_effective_config_and_db_does_not_open_either_file() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let exe = home.join("portable");
    let mut original = open(home, "portable").unwrap();
    original.save("Preserve this preference").unwrap();
    let config = home.join("other.toml");
    let db = home.join("other.sqlite3");
    fs::write(&config, "not config").unwrap();
    fs::write(&db, "not sqlite").unwrap();
    let next = StudioWorkspace::open(home, &exe, &config, &db).unwrap();
    assert_eq!(next.instructions(), "Preserve this preference");
    let effective = load_directory(next.directory()).unwrap().unwrap();
    assert!(effective.contains("other.sqlite3") && effective.contains("other.toml"));
    assert!(!effective.contains("cfg.toml"));
    assert_eq!(fs::read_to_string(db).unwrap(), "not sqlite");
    assert_eq!(fs::read_to_string(config).unwrap(), "not config");
}

#[test]
fn a_custom_cli_wrapper_inside_an_old_starter_belongs_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = directory(home);
    fs::create_dir(&dir).unwrap();
    // A real editor may customize both invocations but leave the rest of
    // the starter intact. It did not opt into having this script rewritten.
    let text = starter_text("my-custom-library-wrapper --extra", "'workspace'");
    for custom in [text.clone(), text.replace('\n', "\r\n")] {
        fs::write(dir.join(FILE_NAME), &custom).unwrap();
        let workspace = open(home, "new executable").unwrap();
        assert_eq!(workspace.instructions(), custom);
        assert_eq!(fs::read(dir.join(FILE_NAME)).unwrap(), custom.as_bytes());
    }
}

#[test]
fn initial_prompt_contains_only_latest_scoped_preferences_and_current_cli_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("scoped");
    fs::create_dir(&home).unwrap();
    fs::write(tmp.path().join("AGENTS.md"), "Unrelated parent fixture").unwrap();
    fs::write(home.join(LEGACY_FILE), "Old legacy fixture").unwrap();
    let mut old = open(&home, "old binary").unwrap();
    old.save("Tên tiếng Việt, giữ nguyên dấu.").unwrap();
    let workspace = open(&home, "current binary").unwrap();
    let request = "Find an album, do not create one";
    let prompt = workspace.first_prompt(request);
    let note = "Tên tiếng Việt, giữ nguyên dấu.";
    assert_eq!(prompt.matches(note).count(), 1);
    assert!(prompt.ends_with(&format!("User request:\n{request}")));
    for expected in [
        "current binary",
        "--home",
        "cfg.toml",
        "--db",
        "skills guide --brief",
        "preferences only",
    ] {
        assert!(prompt.contains(expected), "missing: {expected}");
    }
    for unrelated in [
        "Unrelated parent fixture",
        "Old legacy fixture",
        "old binary",
        "## Personal instructions",
    ] {
        assert!(!prompt.contains(unrelated));
    }
}

#[test]
fn edited_windows_line_endings_do_not_expose_stale_managed_paths_as_preferences() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let old_exe = home.join("old portable.exe");
    let old_config = home.join("old config.toml");
    let old_db = home.join("old state.sqlite3");
    setup(home, &directory(home), &old_exe, &old_config, &old_db).unwrap();
    let path = directory(home).join(FILE_NAME);
    // Windows editors commonly convert the entire document to CRLF and may
    // also add a UTF-8 BOM. Keep the mixed-line-ending note byte-for-byte.
    let user_note = "Tên tiếng Việt.\r\n## Personal instructions\nÔn tập.\r\n";
    let original = fs::read_to_string(&path).unwrap();
    let note = format!("\u{feff}{}{user_note}", original.replace('\n', "\r\n"));
    fs::write(&path, &note).unwrap();
    let unchanged = StudioWorkspace::open(home, &old_exe, &old_config, &old_db).unwrap();
    assert_eq!(unchanged.instructions(), user_note);
    assert_eq!(fs::read_to_string(&path).unwrap(), note);
    let moved = StudioWorkspace::open(
        home,
        &home.join("new portable.exe"),
        &home.join("new config.toml"),
        &home.join("new state.sqlite3"),
    )
    .unwrap();
    assert_eq!(moved.instructions(), user_note);
    let prompt = moved.first_prompt("Find the requested album.");
    for stale in ["old portable.exe", "old config.toml", "old state.sqlite3"] {
        assert!(!prompt.contains(stale));
    }
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with('\u{feff}'));
    assert!(saved.ends_with(user_note));
}
