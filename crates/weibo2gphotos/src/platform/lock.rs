//! Single-instance process locks with readable holder metadata.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use w2g_core::config::{Settings, resolve_lock_path_with_root};
use w2g_core::datetime::local_now;
use w2g_core::logging::log_debug;
use w2g_core::paths::resolve_path;
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
#[cfg(windows)]
use windows_sys::Win32::System::IO::OVERLAPPED;

/// Byte offset locked by [`ProcessLock`].
///
/// Locking a single byte at 64 KiB via Windows `LockFileEx` keeps offset-0
/// holder metadata (`pid=...`) readable by probing processes without contention.
#[cfg(windows)]
pub const LOCK_OFFSET: u64 = 64 * 1024;

/// Human-readable resource label for Google Photos search-and-trash/archive locks.
pub const GPHOTOS_MAINT_RESOURCE: &str = "Google Photos search job";

static HELD_PATHS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Error raised when locking fails due to OS I/O or contention with another holder.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("Lock I/O error for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{0}")]
    Contended(String),
}

/// Extract the numeric PID from a lock holder line, or `None` when absent/malformed.
#[must_use]
pub fn parse_holder_pid(holder: &str) -> Option<u32> {
    for token in holder.split_whitespace() {
        if let Some(raw) = token.strip_prefix("pid=") {
            return raw.parse::<u32>().ok();
        }
    }
    None
}

/// Return the single-instance lock path next to `settings.db_path`.
#[must_use]
pub fn resolve_lock_path(settings: &Settings) -> PathBuf {
    settings
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".weibo2gphotos.lock")
}

fn sibling_dir_lock_path(dir: &Path, fallback_name: &str) -> PathBuf {
    let resolved = resolve_path(dir);
    let parent = resolved
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let lock_name = match resolved
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
    {
        Some(name) if name.starts_with('.') => format!("{name}.lock"),
        Some(name) => format!(".{name}.lock"),
        None => fallback_name.to_owned(),
    };
    parent.join(lock_name)
}

/// Return the OS lock path guarding Google Photos maintenance jobs under `app_home`.
#[must_use]
pub fn resolve_gphotos_maint_lock_path(app_home: &Path) -> PathBuf {
    app_home.join(".gphotos_maint.lock")
}

/// Return the sibling OS lock path guarding `config.toml` read-modify-write.
#[must_use]
pub fn resolve_config_lock_path(config_path: &Path) -> PathBuf {
    sibling_dir_lock_path(config_path, ".config.toml.lock")
}

/// Acquire the short-lived sibling lock around a `config.toml` read-modify-write.
///
/// [`ProcessLock::acquire`] already retries a few times before reporting contention.
pub fn acquire_config_lock(config_path: &Path) -> Result<ProcessLock, LockError> {
    let mut lock =
        ProcessLock::for_resource(resolve_config_lock_path(config_path), "config.toml update");
    lock.acquire()?;
    Ok(lock)
}

/// Fail-fast DB run lock next to `db_path` resolved under `app_home`.
pub fn acquire_run_lock_for_db(db_path: &Path, app_home: &Path) -> Result<ProcessLock, LockError> {
    let mut lock = ProcessLock::new(resolve_lock_path_with_root(db_path, app_home));
    lock.acquire()?;
    Ok(lock)
}

#[cfg(windows)]
fn lock_byte_mode(file: &File, exclusive: bool) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    // SAFETY: `OVERLAPPED` is a plain Win32 POD struct; zero-initialization is valid.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = (LOCK_OFFSET & 0xFFFF_FFFF) as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;
    let flags = if exclusive {
        LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY
    } else {
        LOCKFILE_FAIL_IMMEDIATELY
    };
    // SAFETY: `handle` is a live open file handle borrowed from `file`, and `overlapped` lives for the synchronous call.
    let ok = unsafe { LockFileEx(handle, flags, 0, 1, 0, &raw mut overlapped) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn lock_byte(file: &File) -> io::Result<()> {
    lock_byte_mode(file, true)
}

#[cfg(windows)]
fn lock_byte_shared(file: &File) -> io::Result<()> {
    lock_byte_mode(file, false)
}

#[cfg(windows)]
fn unlock_byte(file: &File) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    // SAFETY: `OVERLAPPED` is a plain Win32 POD struct; zero-initialization is valid.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = (LOCK_OFFSET & 0xFFFF_FFFF) as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;
    // SAFETY: `handle` is a live open file handle borrowed from `file`, and `overlapped` lives for the call.
    let ok = unsafe { UnlockFileEx(handle, 0, 1, 0, &raw mut overlapped) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn lock_byte(file: &File) -> io::Result<()> {
    file.try_lock().map_err(Into::into)
}

#[cfg(not(windows))]
fn lock_byte_shared(file: &File) -> io::Result<()> {
    file.try_lock_shared().map_err(Into::into)
}

#[cfg(not(windows))]
fn unlock_byte(file: &File) -> io::Result<()> {
    file.unlock()
}

/// Holder-file operations needed to rewrite metadata (`set_len` is `File`-inherent).
trait HolderFile: Write + Seek {
    fn truncate_holder(&mut self, len: u64) -> io::Result<()>;
}

impl HolderFile for File {
    fn truncate_holder(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

/// Process lock: a byte-range lock on Windows and an advisory whole-file lock on Linux.
///
/// The OS releases the lock automatically when the process exits or the handle drops,
/// so a crashed run never leaves a stale lock behind. The lock file is never unlinked
/// on release.
#[derive(Debug)]
pub struct ProcessLock {
    path: PathBuf,
    resource: Option<&'static str>,
    #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
    private: bool,
    file: Option<File>,
    held: bool,
}

impl ProcessLock {
    /// Point the lock at `path`; nothing is locked until [`ProcessLock::acquire`] runs.
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: resolve_path(path.as_ref()),
            resource: None,
            #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
            private: false,
            file: None,
            held: false,
        }
    }

    /// Point a resource-scoped lock at `path` with a custom contention label.
    #[must_use]
    pub fn for_resource(path: impl AsRef<Path>, resource: &'static str) -> Self {
        Self {
            path: resolve_path(path.as_ref()),
            resource: Some(resource),
            #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
            private: false,
            file: None,
            held: false,
        }
    }

    /// A Unix Studio lock contains an IPC session token, unlike ordinary run locks.
    #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
    pub(crate) fn new_private_app_lock(path: &Path) -> Self {
        // Resolve the containing directory, never the leaf: open must reject a symlink.
        let parent = resolve_path(path.parent().unwrap_or_else(|| Path::new(".")));
        Self {
            path: path
                .file_name()
                .map_or_else(|| path.to_path_buf(), |name| parent.join(name)),
            resource: Some("Studio or foreground service"),
            private: true,
            file: None,
            held: false,
        }
    }

    fn open_for_acquire(&self) -> io::Result<File> {
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
        if self.private {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let file = opts
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&self.path)?;
            let meta = file.metadata()?;
            // SAFETY: geteuid takes no arguments and does not access memory.
            let owner = unsafe { libc::geteuid() };
            if !meta.is_file() || meta.uid() != owner || meta.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Studio requires a regular app lock file owned by your user with no hardlinks. Choose a private application home.",
                ));
            }
            if meta.mode() & 0o077 != 0 {
                let message = if lock_byte(&file).is_ok() {
                    let _ = unlock_byte(&file);
                    "Studio will not put a session token in an existing public lock. After confirming no Studio, scheduler or watcher is running, rename the unused app lock aside or choose a private application home."
                } else {
                    "An existing app lock is in use and is not private. Stop Studio, the scheduler or the watcher before launching Studio."
                };
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
            return Ok(file);
        }
        opts.open(&self.path)
    }

    /// Return the resolved lock file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return true when this instance currently holds the lock.
    #[must_use]
    pub const fn held(&self) -> bool {
        self.held
    }

    /// Acquire the lock or return [`LockError`] with the current holder details.
    pub fn acquire(&mut self) -> Result<(), LockError> {
        self.acquire_inner(None)
    }

    /// Acquire the lock and write `pid=<pid> <metadata>` into the lock file.
    pub fn acquire_with_metadata(&mut self, metadata: &str) -> Result<(), LockError> {
        self.acquire_inner(Some(metadata))
    }

    /// Overwrite the holder metadata while holding the lock (`pid=<pid> <metadata>`).
    pub fn update_holder(&mut self, metadata: &str) {
        if let Some(ref mut file) = self.file {
            Self::write_holder_to_file(&self.path, file, Some(metadata));
        }
    }

    /// Publish the native app endpoint, failing rather than silently running without IPC.
    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(crate) fn publish_app_endpoint(&mut self, metadata: &str) -> io::Result<()> {
        let file = self.file.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "Studio app lock is not held")
        })?;
        let payload = format!("pid={} {metadata}\n", std::process::id());
        Self::write_holder_payload(file, &payload)
    }

    fn acquire_inner(&mut self, metadata: Option<&str>) -> Result<(), LockError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(source) = fs::create_dir_all(parent)
        {
            return Err(LockError::Io {
                path: parent.to_path_buf(),
                source,
            });
        }

        let held = w2g_core::lock_mutex(&HELD_PATHS);
        if held.contains(&self.path) {
            return Err(LockError::Contended(self.contention_message_with_holder(
                &format!("current process pid={}", std::process::id()),
            )));
        }
        drop(held);

        let mut file = self.open_for_acquire().map_err(|source| LockError::Io {
            path: self.path.clone(),
            source,
        })?;

        let mut locked = false;
        for attempt in 0..=3 {
            if lock_byte(&file).is_ok() {
                locked = true;
                break;
            }
            if attempt < 3 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if !locked {
            drop(file);
            return Err(LockError::Contended(self.contention_message()));
        }

        let mut held = w2g_core::lock_mutex(&HELD_PATHS);
        if held.contains(&self.path) {
            let _ = unlock_byte(&file);
            drop(file);
            return Err(LockError::Contended(self.contention_message_with_holder(
                &format!("current process pid={}", std::process::id()),
            )));
        }
        Self::write_holder_to_file(&self.path, &mut file, metadata);
        held.insert(self.path.clone());
        drop(held);

        self.file = Some(file);
        self.held = true;
        log_debug(
            "lock",
            None,
            &[],
            &format!("Acquired run lock: {}", self.path.display()),
        );
        Ok(())
    }

    /// Release the lock if held; safe to call multiple times. Never unlinks the lock file.
    pub fn release(&mut self) {
        let Some(mut file) = self.file.take() else {
            return;
        };
        self.held = false;
        // Clear holder metadata (the app lock holder carries the IPC session
        // token) so a released lock never leaves secrets behind on disk.
        let _ = Self::write_holder_payload(&mut file, "");
        let _ = unlock_byte(&file);
        drop(file);
        if let Ok(mut held) = HELD_PATHS.lock() {
            held.remove(&self.path);
        }
        log_debug(
            "lock",
            None,
            &[],
            &format!("Released run lock: {}", self.path.display()),
        );
    }

    /// Return true when this or another process currently holds this lock.
    ///
    /// Never creates the lock file or writes holder text.
    #[must_use]
    pub fn probe(&self) -> bool {
        let held = w2g_core::lock_mutex(&HELD_PATHS);
        if held.contains(&self.path) {
            return true;
        }
        drop(held);
        let Ok(file) = OpenOptions::new().read(true).open(&self.path) else {
            return false;
        };
        if lock_byte_shared(&file).is_err() {
            drop(file);
            return true;
        }
        let _ = unlock_byte(&file);
        drop(file);
        false
    }

    fn write_holder_to_file(path: &Path, file: &mut File, metadata: Option<&str>) {
        let payload = if let Some(extra) = metadata.map(str::trim).filter(|m| !m.is_empty()) {
            format!("pid={} {extra}\n", std::process::id())
        } else {
            let stamp = local_now().strftime("%Y-%m-%d %H:%M:%S");
            format!("pid={} started={stamp}\n", std::process::id())
        };
        let ok = Self::write_holder_payload(file, &payload);
        if ok.is_err() {
            log_debug(
                "lock",
                None,
                &[],
                &format!(
                    "Could not write holder details to lock file {}.",
                    path.display()
                ),
            );
        }
    }

    /// Write the holder payload then truncate, so a concurrent probe never sees an empty file.
    fn write_holder_payload(file: &mut impl HolderFile, payload: &str) -> io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        file.write_all(payload.as_bytes())?;
        file.truncate_holder(payload.len() as u64)?;
        file.flush()
    }

    /// Return the diagnostic holder line recorded in the lock file, or empty text.
    #[must_use]
    pub fn read_holder(&self) -> String {
        fs::read_to_string(&self.path).map_or_default(|s| s.trim().to_owned())
    }

    /// Return the numeric PID from the lock holder text, or `None` when absent.
    #[must_use]
    pub fn read_pid(&self) -> Option<u32> {
        parse_holder_pid(&self.read_holder())
    }

    /// Return the diagnostic contention message for the current lock holder.
    #[must_use]
    pub fn contention_message(&self) -> String {
        self.contention_message_with_holder(&self.read_holder())
    }

    fn contention_message_with_holder(&self, holder: &str) -> String {
        // Application locks can contain the local IPC bearer token. Never echo it.
        let redacted;
        let holder = if holder.contains("token=") {
            redacted = holder
                .split_whitespace()
                .filter(|field| !field.starts_with("token="))
                .collect::<Vec<_>>()
                .join(" ");
            redacted.as_str()
        } else {
            holder
        };
        let details = if holder.is_empty() {
            String::new()
        } else {
            format!(" ({holder})")
        };
        if let Some(res) = self.resource {
            format!(
                "Another {res} is already active{details}. \
                 Lock file: {}. Wait for it to finish or stop the holding process.",
                self.path.display()
            )
        } else {
            format!(
                "Another weibo2gphotos run is already active{details}. \
                 Lock file: {}. Stop the other run or wait for it to finish.",
                self.path.display()
            )
        }
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[cfg(all(feature = "gpui-studio", target_os = "linux"))]
    #[test]
    fn private_studio_lock_refuses_public_files_and_link_aliases() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("app.lock");
        let mut lock = ProcessLock::new_private_app_lock(&path);
        lock.acquire_with_metadata("starting").unwrap();
        lock.publish_app_endpoint("port=9 token=synthetic_secret")
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!lock.contention_message().contains("synthetic_secret"));
        lock.release();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let err = lock.acquire().unwrap_err().to_string();
        assert!(err.contains("unused app lock"), "{err}");
        let mut other = ProcessLock::new(&path);
        other.acquire().unwrap();
        let err = lock.acquire().unwrap_err().to_string();
        assert!(
            err.contains("already active") || err.contains("in use"),
            "{err}"
        );
        other.release();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let link = home.path().join("link.lock");
        symlink(&path, &link).unwrap();
        assert!(ProcessLock::new_private_app_lock(&link).acquire().is_err());
        fs::remove_file(&link).unwrap();
        fs::hard_link(&path, link).unwrap();
        assert!(lock.acquire().is_err());
        assert_eq!(fs::read(&path).unwrap(), Vec::<u8>::new());
    }

    struct OrderRecordingWriter {
        inner: Cursor<Vec<u8>>,
        ops: Vec<&'static str>,
        contents_at_truncate: Vec<u8>,
    }

    impl Write for OrderRecordingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.ops.push("write");
            self.inner.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.ops.push("flush");
            self.inner.flush()
        }
    }

    impl Seek for OrderRecordingWriter {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.ops.push("seek");
            self.inner.seek(pos)
        }
    }

    impl HolderFile for OrderRecordingWriter {
        fn truncate_holder(&mut self, len: u64) -> io::Result<()> {
            self.ops.push("set_len");
            // Snapshot the bytes a concurrent probe would see at truncate time.
            self.contents_at_truncate = self.inner.get_ref().clone();
            self.inner.get_mut().truncate(len as usize);
            Ok(())
        }
    }

    #[test]
    fn holder_payload_is_written_before_truncation() {
        let mut writer = OrderRecordingWriter {
            inner: Cursor::new(vec![b'x'; 64]),
            ops: Vec::new(),
            contents_at_truncate: Vec::new(),
        };
        let payload = "pid=42 port=1 token=abc\n";
        ProcessLock::write_holder_payload(&mut writer, payload).unwrap();

        let first_write = writer
            .ops
            .iter()
            .position(|op| *op == "write")
            .expect("write_all issued a write");
        let truncate = writer
            .ops
            .iter()
            .position(|op| *op == "set_len")
            .expect("set_len called");
        assert!(first_write < truncate, "ops: {:?}", writer.ops);
        assert_eq!(writer.ops.first(), Some(&"seek"));
        // Content that differs by order: truncate-first would leave the file empty or
        // still holding the old 'x' bytes here; write-first already shows the payload.
        assert!(
            writer.contents_at_truncate.starts_with(payload.as_bytes()),
            "contents at truncate time: {:?}",
            String::from_utf8_lossy(&writer.contents_at_truncate)
        );
        assert_eq!(writer.inner.get_ref().as_slice(), payload.as_bytes());
    }
}
