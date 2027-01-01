//! Narrow Win32 operations for the portable updater. Activation is a normal Shell
//! "open" of the verified executable, not CreateProcess or "runas".
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    GENERIC_READ, HANDLE, RtlNtStatusToDosError, STATUS_SUCCESS, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{
    GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

mod cleanup;
pub use cleanup::{
    CleanupPipe, FileIdentity, cleanup_client, delete_verified_file, file_identity, read_pipe_exact,
};

fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut result: Vec<_> = s.encode_wide().collect();
    if result.contains(&0) {
        return Err(io::Error::other(
            "embedded NUL in a Windows path or argument",
        ));
    }
    result.push(0);
    Ok(result)
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A real, non-inheritable process handle. It remains bound to this process
/// even if its numeric PID is later recycled.
pub struct Process(OwnedHandle);

impl Process {
    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle().cast()
    }

    /// PID of the process bound to this handle.
    pub fn id(&self) -> u32 {
        // SAFETY: self owns the live process handle.
        unsafe { GetProcessId(self.raw()) }
    }

    /// Wait only for normal exit; never terminate or signal the process.
    pub fn exited(&self, timeout_ms: u32) -> io::Result<bool> {
        // SAFETY: self owns a live synchronizable process handle.
        match unsafe { WaitForSingleObject(self.raw(), timeout_ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Only a successful exit after the arm handshake qualifies as orderly.
    /// The caller observes the process handle signaled before checking this.
    pub fn exited_successfully(&self) -> io::Result<bool> {
        let mut code = u32::MAX;
        // SAFETY: the process has query access and code is a writable DWORD.
        checked(unsafe {
            windows_sys::Win32::System::Threading::GetExitCodeProcess(self.raw(), &raw mut code)
        })?;
        Ok(code == 0)
    }

    /// Full native path of the executable currently mapped in this process.
    pub fn image(&self) -> io::Result<PathBuf> {
        let mut buffer = vec![0u16; 32_768];
        let mut count = buffer.len() as u32;
        // SAFETY: size in/out describes the live, writable UTF-16 buffer.
        checked(unsafe {
            QueryFullProcessImageNameW(self.raw(), 0, buffer.as_mut_ptr(), &raw mut count)
        })?;
        Ok(PathBuf::from(OsString::from_wide(
            &buffer[..count as usize],
        )))
    }
}

/// Resolve the process that created the private stdin pipe. A terminal, a
/// file of JSON, or a pipe created by another executable is not an app parent.
pub fn pipe_creator(pipe: &impl AsRawHandle) -> io::Result<Process> {
    let mut pid = 0;
    // SAFETY: handle borrowed from the live stream and pid is writable.
    checked(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle().cast(), &raw mut pid) })?;
    // SAFETY: requests query and wait permissions only, no implicit escalation.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a non-null successful OpenProcess result is owned by this caller.
    Ok(Process(unsafe { OwnedHandle::from_raw_handle(raw.cast()) }))
}

/// Non-blocking availability for the single-byte arm protocol.
pub fn pipe_has_data(pipe: &impl AsRawHandle) -> io::Result<bool> {
    let mut available = 0;
    // SAFETY: only an availability count is requested; no destination buffer.
    checked(unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle().cast(),
            null_mut(),
            0,
            null_mut(),
            &raw mut available,
            null_mut(),
        )
    })?;
    Ok(available != 0)
}

/// Rename-capable verified source handle. Opened synchronously, not with
/// FILE_FLAG_OVERLAPPED; only this type can enter the native rename call.
pub struct RenameImage(File);

impl std::ops::Deref for RenameImage {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl std::borrow::Borrow<File> for RenameImage {
    fn borrow(&self) -> &File {
        &self.0
    }
}

/// Open a specific ordinary file with rights to rename that exact object.
/// Deny other data writes and deletes (including alternate hard-link names).
/// Never follow a reparse point, even when it appears after a path preflight.
pub fn open_rename_image(path: &Path) -> io::Result<RenameImage> {
    let file = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("invalid update image"));
    }
    Ok(RenameImage(file))
}

/// Pin the destination directory identity against renames while committing.
/// With normal directory traversal rights (not privilege/elevation) the
/// kernel can resolve the replacement basename relative to this handle.
pub fn open_install_directory(path: &Path) -> io::Result<File> {
    let dir = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("invalid update installation directory"));
    }
    Ok(dir)
}

/// Bound preflight for the required same-volume rename. Filesystem errors
/// (including missing stable volume identity) do not authorize replacement.
pub fn same_volume(file: &File, dir: &File) -> io::Result<bool> {
    fn volume(file: &File) -> io::Result<u32> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns this handle and info is writable Win32 POD.
        checked(unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &raw mut info) })?;
        Ok(info.dwVolumeSerialNumber)
    }
    Ok(volume(file)? == volume(dir)?)
}

/// Read the owner, group, discretionary permissions and integrity label of a
/// pinned filesystem object. Fail closed when these cannot be read; in-place
/// rename is not allowed to replace an executable with broader permissions.
pub fn image_security(file: &File) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
        LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    };
    const FLAGS: u32 = OWNER_SECURITY_INFORMATION
        | GROUP_SECURITY_INFORMATION
        | DACL_SECURITY_INFORMATION
        | LABEL_SECURITY_INFORMATION;
    // SECURITY_DESCRIPTOR_RELATIVE is DWORD-aligned. A security descriptor is
    // normally tiny, but this bound also accommodates maximum-size ACLs.
    let mut buffer = vec![0_u32; 65_536];
    let mut length = 0;
    // SAFETY: the owned file handle has READ_CONTROL and the initialized DWORD
    // buffer has adequate alignment and the byte capacity passed to Windows.
    checked(unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle().cast(),
            FLAGS,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * size_of::<u32>()) as u32,
            &raw mut length,
        )
    })?;
    Ok(buffer
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .take(length as usize)
        .collect())
}

/// Atomically rename the verified file HANDLE into the pinned directory, not a
/// lookup of the former source path. The ordinary (non-POSIX) replace-if-exists
/// semantics refuse open, read-only or otherwise inaccessible target files.
/// Caller must first confirm matching permissions and keep a separate backup.
pub fn replace_image(image: &RenameImage, directory: &File, basename: &OsStr) -> io::Result<()> {
    if std::path::Path::new(basename).file_name() != Some(basename)
        || basename
            .encode_wide()
            .any(|c| matches!(c, 0 | 47 | 58 | 92))
    {
        return Err(io::Error::other(
            "expected an ordinary replacement filename",
        ));
    }
    let name = wide(basename)?;
    let bytes = size_of::<FILE_RENAME_INFORMATION>() + name.len() * size_of::<u16>();
    // A pointer-aligned initialized buffer accommodates the flexible filename
    // member of the native FILE_RENAME_INFORMATION layout.
    let mut raw = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
    let info = raw.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SetFileInformationByHandle(FileRenameInfo) with a relative directory
    // handle returned ERROR_INVALID_PARAMETER on Windows. NtSetInformationFile
    // is the documented user-mode entrypoint supporting this exact native
    // structure, including RootDirectory. Keep both handles bound to their
    // existing objects, without a second pathname lookup.
    //
    // https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/nf-wdm-zwsetinformationfile
    // https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information
    // SAFETY: the aligned buffer is at least sizeof(FILE_RENAME_INFORMATION) plus the
    // filename capacity. Both borrowed handles remain live for the documented
    // synchronous operation; RenameImage does not permit an overlapped handle.
    let status = unsafe {
        (*info).Anonymous.ReplaceIfExists = 1;
        (*info).RootDirectory = directory.as_raw_handle().cast();
        (*info).FileNameLength = ((name.len() - 1) * size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            image.as_raw_handle().cast(),
            &raw mut status_block,
            info.cast(),
            bytes as u32,
            FileRenameInformation,
        )
    };
    if status == STATUS_SUCCESS {
        Ok(())
    } else {
        // SAFETY: translates a returned NTSTATUS without pointers or side effects.
        Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ))
    }
}

// ShellExecuteEx receives parameters separately from the executable path.
// Use the Windows CRT argv quoting rules, not cmd.exe or PowerShell syntax.
fn parameters(args: &[OsString]) -> io::Result<Vec<u16>> {
    let mut out = Vec::new();
    for arg in args {
        if !out.is_empty() {
            out.push(32);
        }
        out.push(34);
        let mut slashes = 0;
        for c in arg.encode_wide() {
            match c {
                0 => return Err(io::Error::other("embedded NUL in launch arguments")),
                92 => {
                    slashes += 1;
                    continue;
                }
                34 => out.extend(std::iter::repeat_n(92, slashes * 2 + 1)),
                _ => out.extend(std::iter::repeat_n(92, slashes)),
            }
            out.push(c);
            slashes = 0;
        }
        out.extend(std::iter::repeat_n(92, slashes * 2));
        out.push(34);
    }
    out.push(0);
    Ok(out)
}

/// Ask Windows Shell to launch this executable normally with the
/// original argv/cwd. The shell may ask the user or refuse. Never retry with
/// a less restrictive execution mechanism after refusal.
pub fn shell_open(target: &Path, args: &[OsString], cwd: &Path) -> io::Result<Option<Process>> {
    let target = wide(target.as_os_str())?;
    let parameters = parameters(args)?;
    let cwd = wide(cwd.as_os_str())?;
    let open = wide(OsStr::new("open"))?;
    // SAFETY: the helper entrypoint runs on a new thread/process before any COM
    // work. A successful initialization is paired with CoUninitialize below.
    let initialized = unsafe {
        CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if initialized < 0 {
        return Err(io::Error::other(format!(
            "cannot initialize Windows Shell: {initialized:#x}"
        )));
    }
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: target.as_ptr(),
        lpVerb: open.as_ptr(),
        lpParameters: parameters.as_ptr(),
        lpDirectory: cwd.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: all pointers are terminated and remain valid, and cbSize is correct.
    let result = checked(unsafe { ShellExecuteExW(&raw mut request) });
    // SAFETY: paired with successful initialization on this thread.
    unsafe { CoUninitialize() };
    result?;
    if request.hProcess.is_null() {
        return Ok(None);
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transferred an owned handle.
    Ok(Some(Process(unsafe {
        OwnedHandle::from_raw_handle(request.hProcess.cast())
    })))
}

/// A same-volume local backup, preserving data and named streams. Never
/// clobber an existing file (including another updater's recovery image).
pub fn copy_image_new(source: &Path, destination: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::CopyFileW;
    let source = wide(source.as_os_str())?;
    let destination = wide(destination.as_os_str())?;
    // SAFETY: both paths are terminated; fail-if-exists is required.
    checked(unsafe { CopyFileW(source.as_ptr(), destination.as_ptr(), 1) })
}

/// An already-elevated Studio is not eligible: a replacement must not inherit
/// administrator privileges merely because the old app was started as admin.
pub fn running_elevated() -> io::Result<bool> {
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = null_mut();
    // SAFETY: query-only access to this process; token points to a writable handle.
    checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
    // SAFETY: a successful OpenProcessToken returned an owned non-null handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut info = TOKEN_ELEVATION::default();
    let mut count = 0;
    // SAFETY: TokenElevation requests exactly a TOKEN_ELEVATION; both outputs
    // are live until GetTokenInformation returns and token remains open.
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenElevation,
            (&raw mut info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &raw mut count,
        )
    })?;
    if count as usize != size_of::<TOKEN_ELEVATION>() {
        return Err(io::Error::other("unexpected token elevation response"));
    }
    Ok(info.TokenIsElevated != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Read;

    #[test]
    fn verified_handle_rename_refuses_mutation_and_respects_target_lock() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let source = stage.join("candidate.exe");
        let target = temp.path().join("app.exe");
        fs::write(&source, b"verified bytes").unwrap();
        fs::write(&target, b"original").unwrap();

        let directory = open_install_directory(temp.path()).unwrap();
        let image = open_rename_image(&source).unwrap();
        let mut verified = Vec::new();
        (&*image).read_to_end(&mut verified).unwrap();
        assert_eq!(verified, b"verified bytes");
        assert!(same_volume(&image, &directory).unwrap());

        // A pathname-based move after verification could install these
        // substituted bytes. Neither write nor rename is allowed while our
        // actual verified file handle is open.
        assert!(fs::write(&source, b"not verified").is_err());
        assert!(fs::rename(&source, stage.join("moved.exe")).is_err());

        let lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&target)
            .unwrap();
        assert!(replace_image(&image, &directory, OsStr::new("app.exe")).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        drop(lock);

        // The exact object read above becomes the installed file; not a
        // reopen of the now absent staging path.
        replace_image(&image, &directory, OsStr::new("app.exe")).unwrap();
        drop(image);
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), verified);
    }
}
