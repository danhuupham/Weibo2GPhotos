//! Windows `HKCU\...\Run` startup registration management.

use std::io;
use std::path::{Path, PathBuf};

/// Registry subkey under `HKEY_CURRENT_USER` controlling per-user login startup items.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Value name under [`RUN_SUBKEY`] for `Weibo2GPhotos`.
pub const RUN_VALUE_NAME: &str = "Weibo2GPhotos";

fn preferred_startup_launcher(exe_path: &Path) -> PathBuf {
    let is_cli_exe = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("weibo2gphotos.exe"));
    if is_cli_exe {
        let studio = exe_path.with_file_name("weibo2gphotos-studio.exe");
        if studio.is_file() {
            return studio;
        }
    }
    exe_path.to_path_buf()
}

fn sanitize_quoted_dir_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return if raw.is_empty() {
            ".".to_owned()
        } else if raw.starts_with('/') {
            "/.".to_owned()
        } else {
            r"\.".to_owned()
        };
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!(r"{trimmed}\.");
    }
    trimmed.to_owned()
}

/// Format the quoted command line registered for run-at-login with an explicit `--home` path.
#[must_use]
pub fn format_startup_command_with_home(exe_path: &Path, app_home: &Path) -> String {
    let launcher = preferred_startup_launcher(exe_path);
    let safe_home = sanitize_quoted_dir_arg(app_home);
    format!(
        "\"{}\" --home \"{safe_home}\" --minimized",
        launcher.display()
    )
}

/// Return `true` when `Weibo2GPhotos` is currently registered to run at Windows login.
#[must_use]
pub fn is_run_at_login_enabled() -> bool {
    #[cfg(windows)]
    return is_run_at_login_enabled_at(RUN_SUBKEY, RUN_VALUE_NAME);
    #[cfg(not(windows))]
    false
}

/// Enable or disable the Windows run-at-login registry entry for `exe_path` and `app_home`.
pub fn set_run_at_login_with_home(
    enabled: bool,
    exe_path: &Path,
    app_home: &Path,
) -> io::Result<()> {
    #[cfg(windows)]
    return set_run_at_login_at_with_home(RUN_SUBKEY, RUN_VALUE_NAME, enabled, exe_path, app_home);
    #[cfg(not(windows))]
    {
        let _ = (exe_path, app_home);
        if enabled {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Run at login requires Windows",
            ))
        } else {
            Ok(())
        }
    }
}

/// Parameterized helper for testing registry reads against an isolated subkey.
#[doc(hidden)]
#[must_use]
#[cfg(windows)]
pub fn is_run_at_login_enabled_at(subkey: &str, value_name: &str) -> bool {
    read_startup_command_at(subkey, value_name).is_some_and(|cmd| !cmd.trim().is_empty())
}

#[cfg(windows)]
fn validate_startup_path<'a>(path: &'a Path, label: &str) -> io::Result<&'a str> {
    let text = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} path is not valid UTF-8"),
        )
    })?;
    if text.contains('"') || text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} path must not contain quotes or NUL characters"),
        ));
    }
    Ok(text)
}

/// Parameterized helper to read a `REG_SZ` string value under `HKCU`.
#[doc(hidden)]
#[must_use]
#[cfg(windows)]
pub fn read_startup_command_at(subkey: &str, value_name: &str) -> Option<String> {
    win32::read_string_value(subkey, value_name)
}

/// Parameterized helper for testing `--home` registry writes/deletes against an isolated subkey.
#[doc(hidden)]
#[cfg(windows)]
pub fn set_run_at_login_at_with_home(
    subkey: &str,
    value_name: &str,
    enabled: bool,
    exe_path: &Path,
    app_home: &Path,
) -> io::Result<()> {
    if enabled {
        let launcher = preferred_startup_launcher(exe_path);
        validate_startup_path(&launcher, "startup launcher")?;
        validate_startup_path(app_home, "app home")?;
        let cmd = format_startup_command_with_home(exe_path, app_home);
        win32::write_string_value(subkey, value_name, &cmd)
    } else {
        win32::delete_value(subkey, value_name)
    }
}

/// Delete an empty registry subkey under `HKCU` (used to clean up isolated test keys).
#[doc(hidden)]
#[cfg(windows)]
pub fn delete_registry_subkey_at(subkey: &str) -> io::Result<()> {
    win32::delete_subkey(subkey)
}

#[cfg(windows)]
mod win32 {
    use std::io;

    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, RegType};
    use winreg::types::FromRegValue;

    pub(super) fn read_string_value(subkey: &str, value_name: &str) -> Option<String> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(subkey, KEY_READ)
            .ok()?;
        let raw = key.get_raw_value(value_name).ok()?;
        if raw.vtype != RegType::REG_SZ {
            return None;
        }
        if raw.bytes.is_empty() {
            return Some(String::new());
        }
        String::from_reg_value(&raw).ok()
    }

    pub(super) fn write_string_value(
        subkey: &str,
        value_name: &str,
        value: &str,
    ) -> io::Result<()> {
        let (key, _) =
            RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(subkey, KEY_SET_VALUE)?;
        key.set_value(value_name, &value)
    }

    pub(super) fn delete_value(subkey: &str, value_name: &str) -> io::Result<()> {
        let key =
            match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(subkey, KEY_SET_VALUE) {
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
        match key.delete_value(value_name) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub(super) fn delete_subkey(subkey: &str) -> io::Result<()> {
        match RegKey::predef(HKEY_CURRENT_USER).delete_subkey(subkey) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::delete_registry_subkey_at;

    struct RegistryKeyGuard(String);

    impl Drop for RegistryKeyGuard {
        fn drop(&mut self) {
            let _ = delete_registry_subkey_at(&self.0);
        }
    }

    #[test]
    fn read_string_value_ignores_reg_expand_sz() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE, RegType};
        use winreg::{RegKey, RegValue};

        use super::read_startup_command_at;

        static EXPAND_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

        let seq = EXPAND_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let subkey = format!(
            r"Software\Weibo2GPhotosTest-expand-{}-{seq}",
            std::process::id()
        );
        let _cleanup = RegistryKeyGuard(subkey.clone());
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey_with_flags(&subkey, KEY_SET_VALUE)
            .expect("create subkey");
        let wide_val: Vec<u16> = r"%LOCALAPPDATA%\weibo2gphotos.exe"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let bytes: Vec<u8> = wide_val.iter().flat_map(|u| u.to_le_bytes()).collect();
        key.set_raw_value(
            "ExpandVal",
            &RegValue {
                bytes: std::borrow::Cow::Owned(bytes),
                vtype: RegType::REG_EXPAND_SZ,
            },
        )
        .expect("set REG_EXPAND_SZ value");
        drop(key);

        assert_eq!(read_startup_command_at(&subkey, "ExpandVal"), None);
    }
}
