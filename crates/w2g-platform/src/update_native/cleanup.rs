//! Private, bounded portable-update cleanup channel and exact-object deletion.
use super::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_LISTENING, GENERIC_ALL, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_INFO, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_ID_INFO, FileDispositionInfo,
    FileIdInfo, GetFileInformationByHandleEx, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_NOWAIT,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const POLL: Duration = Duration::from_millis(50);

fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "update cleanup pipe timed out")
}

/// Only the local interactive token's user may connect. This DACL belongs to
/// our single pipe instance, not a system-wide policy or the installation.
fn create_pipe(name: &OsStr) -> io::Result<File> {
    let mut token = null_mut();
    // SAFETY: query-only access to this process; the output owns a token handle.
    checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
    // SAFETY: successful OpenProcessToken returned one owned token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut bytes = 0;
    let handle = token.as_raw_handle().cast();
    // SAFETY: sizing call intentionally supplies no data buffer.
    let ok = unsafe { GetTokenInformation(handle, TokenUser, null_mut(), 0, &raw mut bytes) };
    if ok != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || bytes < size_of::<TOKEN_USER>() as u32
        || bytes > 65_536
    {
        return Err(io::Error::other("cannot determine cleanup pipe user"));
    }
    let mut user = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
    // SAFETY: initialized aligned allocation of at least the queried byte count.
    checked(unsafe {
        GetTokenInformation(
            handle,
            TokenUser,
            user.as_mut_ptr().cast(),
            bytes,
            &raw mut bytes,
        )
    })?;
    // SAFETY: TokenUser returned TOKEN_USER and its SID in the still-live allocation.
    let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: the token query returned a valid SID in the live user buffer.
    let sid_bytes = unsafe { GetLengthSid(sid) } as usize;
    if sid_bytes == 0 || sid_bytes > 256 {
        return Err(io::Error::other("invalid cleanup pipe user SID"));
    }
    let acl_bytes =
        size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_bytes;
    let mut acl_words = vec![0_u32; acl_bytes.div_ceil(size_of::<u32>())];
    let acl = acl_words.as_mut_ptr().cast::<ACL>();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    // SAFETY: the ACL, SID and descriptor all remain alive through CreateNamedPipeW.
    unsafe {
        checked(InitializeAcl(
            acl,
            (acl_words.len() * size_of::<u32>()) as u32,
            ACL_REVISION,
        ))?;
        checked(AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, sid))?;
        checked(InitializeSecurityDescriptor(
            (&raw mut descriptor).cast(),
            1,
        ))?;
        checked(SetSecurityDescriptorDacl(
            (&raw mut descriptor).cast(),
            1,
            acl,
            0,
        ))?;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: (&raw mut descriptor).cast(),
        bInheritHandle: 0,
    };
    let name = wide(name)?;
    // SAFETY: local byte pipe, first instance only, finite buffers, owner DACL.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            &raw const attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ownership of a successful noninheritable pipe handle transfers to File.
    Ok(unsafe { File::from_raw_handle(pipe.cast()) })
}

/// Single-use local server. It never opens a caller-specified deletion path.
pub struct CleanupPipe(File);

impl CleanupPipe {
    pub fn create(name: &OsStr) -> io::Result<Self> {
        create_pipe(name).map(Self)
    }

    /// Await only the process that owns the already verified Shell launch.
    pub fn connect(&self, client: &Process, wait: Duration) -> io::Result<()> {
        let end = Instant::now() + wait;
        let pipe = self.0.as_raw_handle().cast();
        loop {
            if client.exited(0)? {
                return Err(io::Error::other("cleanup client exited"));
            }
            // SAFETY: PIPE_NOWAIT returns immediately with a connection status.
            let ok = unsafe { ConnectNamedPipe(pipe, null_mut()) };
            let error = io::Error::last_os_error();
            if ok != 0 || error.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) {
                let mut pid = 0;
                // SAFETY: the handle is a connected pipe and the output is writable.
                checked(unsafe { GetNamedPipeClientProcessId(pipe, &raw mut pid) })?;
                if pid != client.id() || client.exited(0)? {
                    return Err(io::Error::other("wrong cleanup client"));
                }
                return Ok(());
            }
            if error.raw_os_error() != Some(ERROR_PIPE_LISTENING as i32) {
                return Err(error);
            }
            if Instant::now() >= end {
                return Err(timeout());
            }
            std::thread::sleep(POLL);
        }
    }

    /// The protocol has a small, fixed frame, below the pipe buffer size.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.0).write_all(bytes)
    }

    pub fn receive(&self, bytes: &mut [u8], wait: Duration) -> io::Result<()> {
        read_pipe_exact(&self.0, bytes, wait)
    }
}

/// Connect to a single local updater pipe. Identification-only QoS prevents
/// the pipe server from impersonating the Studio client.
pub fn cleanup_client(name: &Path, wait: Duration) -> io::Result<File> {
    let end = Instant::now() + wait;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
        {
            Ok(pipe) => return Ok(pipe),
            Err(error) if matches!(error.raw_os_error(), Some(code) if code == ERROR_FILE_NOT_FOUND as i32 || code == ERROR_PIPE_BUSY as i32) =>
            {
                if Instant::now() >= end {
                    return Err(timeout());
                }
                std::thread::sleep(POLL);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Only read bytes actually reported available; a silent peer cannot block a
/// UI or helper thread indefinitely. The caller supplies a bounded frame.
pub fn read_pipe_exact(pipe: &File, mut bytes: &mut [u8], wait: Duration) -> io::Result<()> {
    let end = Instant::now() + wait;
    while !bytes.is_empty() {
        if Instant::now() >= end {
            return Err(timeout());
        }
        let mut available = 0;
        // SAFETY: no read buffer, only the initialized available-byte counter.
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
        if available > 0 {
            let n = bytes.len().min(available as usize);
            let count = (&*pipe).read(&mut bytes[..n])?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "cleanup pipe closed",
                ));
            }
            bytes = &mut bytes[count..];
        } else {
            std::thread::sleep(POLL);
        }
    }
    Ok(())
}

/// Filesystem identity, not a path or hash alone. The link count prevents
/// cleanup of a multiply named object rather than a private recovery copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    volume: u64,
    file_id: [u8; 16],
    links: u32,
}

pub fn file_identity(file: &File) -> io::Result<FileIdentity> {
    let mut id = FILE_ID_INFO::default();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let handle = file.as_raw_handle().cast();
    // SAFETY: initialized output objects have their exact native sizes.
    unsafe {
        checked(GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        ))?;
        checked(GetFileInformationByHandle(handle, &raw mut info))?;
    }
    Ok(FileIdentity {
        volume: id.VolumeSerialNumber,
        file_id: id.FileId.Identifier,
        links: info.nNumberOfLinks,
    })
}

/// Remove the verified single-link regular file using ordinary Windows
/// disposition, never POSIX unlink or a pathname-based deletion. A read
/// guard permitting SHARE_DELETE must remain alive until this completes.
pub fn delete_verified_file(
    path: &Path,
    identity: FileIdentity,
    helper: &Process,
) -> io::Result<()> {
    // The destructive boundary itself needs the real, successfully exited
    // helper handle, even if the caller has already waited for it.
    if !helper.exited(0)? || !helper.exited_successfully()? {
        return Err(io::Error::other(
            "recovery helper has not exited successfully",
        ));
    }
    let file = open_rename_image(path)?;
    if identity.links != 1 || file_identity(&file)? != identity {
        return Err(io::Error::other("recovery copy identity changed"));
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: verified non-reparse file handle has DELETE access. Ordinary
    // Windows disposition still refuses mapped, locked or inaccessible files.
    checked(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn read_guard(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(
                FILE_SHARE_READ | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
            )
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap()
    }

    // Child is the same disposable Rust test harness. No command interpreter,
    // external app or real user state is involved in these exit controls.
    #[test]
    fn cleanup_exit_fixture_child() {
        if let Ok(code) = std::env::var("W2G_CLEANUP_UNIT_EXIT_CODE") {
            if std::env::var_os("W2G_CLEANUP_UNIT_WAIT").is_some() {
                let mut close = [0];
                std::io::stdin().read_exact(&mut close).unwrap();
            }
            std::process::exit(code.parse().unwrap());
        }
    }

    fn child_process(code: i32, wait: bool) -> (std::process::Child, Process) {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "update_native::cleanup::tests::cleanup_exit_fixture_child",
            ])
            .env("W2G_CLEANUP_UNIT_EXIT_CODE", code.to_string())
            .stdin(std::process::Stdio::piped());
        if wait {
            command.env("W2G_CLEANUP_UNIT_WAIT", "1");
        }
        let child = command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // SAFETY: the child owns a real process handle, so its PID cannot be
        // recycled while we acquire our separate query/wait handle.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                child.id(),
            )
        };
        assert!(!handle.is_null());
        // SAFETY: transfer ownership of the successfully opened process handle.
        let process = Process(unsafe { OwnedHandle::from_raw_handle(handle.cast()) });
        (child, process)
    }

    fn exited_process(code: i32) -> Process {
        let (mut child, process) = child_process(code, false);
        assert!(process.exited(5000).unwrap());
        assert_eq!(child.wait().unwrap().code(), Some(code));
        process
    }

    #[test]
    fn cleanup_deletes_only_the_verified_single_link_file() {
        let temp = tempfile::tempdir().unwrap();
        let previous = temp.path().join("previous.exe");
        let unrelated = temp.path().join("unrelated");
        fs::write(&previous, b"old").unwrap();
        fs::write(&unrelated, b"sentinel").unwrap();
        let guard = read_guard(&previous);
        let identity = file_identity(&guard).unwrap();
        assert!(delete_verified_file(&previous, identity, &self_process()).is_err());
        let failed_helper = exited_process(7);
        assert!(delete_verified_file(&previous, identity, &failed_helper).is_err());
        assert_eq!(fs::read(&previous).unwrap(), b"old");
        let helper = exited_process(0);
        delete_verified_file(&previous, identity, &helper).unwrap();
        drop(guard);
        assert!(!previous.try_exists().unwrap());
        assert_eq!(fs::read(&unrelated).unwrap(), b"sentinel");
    }

    #[test]
    fn cleanup_refuses_replacement_hardlink_and_locked_object() {
        let temp = tempfile::tempdir().unwrap();
        let previous = temp.path().join("previous.exe");
        let moved = temp.path().join("moved.exe");
        let helper = exited_process(0);
        fs::write(&previous, b"old").unwrap();
        let guard = read_guard(&previous);
        let identity = file_identity(&guard).unwrap();
        fs::rename(&previous, &moved).unwrap();
        fs::write(&previous, b"replacement").unwrap();
        assert!(delete_verified_file(&previous, identity, &helper).is_err());
        assert_eq!(fs::read(&previous).unwrap(), b"replacement");
        drop(guard);
        fs::hard_link(&moved, temp.path().join("alias.exe")).unwrap();
        let guard = read_guard(&moved);
        assert!(delete_verified_file(&moved, file_identity(&guard).unwrap(), &helper).is_err());
        drop(guard);
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&previous)
            .unwrap();
        assert!(delete_verified_file(&previous, file_identity(&locked).unwrap(), &helper).is_err());
        assert_eq!(fs::read(&moved).unwrap(), b"old");
        assert_eq!(fs::read(&previous).unwrap(), b"replacement");
    }

    fn self_process() -> Process {
        let pid = std::process::id();
        // SAFETY: query/wait access to the current process, not a pseudo handle.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        assert!(!handle.is_null());
        // SAFETY: successful OpenProcess returned a separately owned handle.
        Process(unsafe { OwnedHandle::from_raw_handle(handle.cast()) })
    }

    #[test]
    fn cleanup_pipe_is_one_instance_with_live_process_auth_and_bounded_absence() {
        let temp = tempfile::tempdir().unwrap();
        let unique = temp.path().file_name().unwrap().to_string_lossy();
        let name = PathBuf::from(format!(
            r"\\.\pipe\w2g-cleanup-test-{}-{unique}",
            std::process::id()
        ));
        let pipe = CleanupPipe::create(name.as_os_str()).unwrap();
        assert!(CleanupPipe::create(name.as_os_str()).is_err());
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            let client = cleanup_client(&client_name, Duration::from_secs(2)).unwrap();
            let server = pipe_creator(&client).unwrap();
            assert_eq!(server.id(), std::process::id());
            let mut bytes = [0; 3];
            read_pipe_exact(&client, &mut bytes, Duration::from_secs(2)).unwrap();
            assert_eq!(&bytes, b"w2g");
            (&client).write_all(b"C").unwrap();
        });
        pipe.connect(&self_process(), Duration::from_secs(2))
            .unwrap();
        pipe.send(b"w2g").unwrap();
        let mut ack = [0];
        pipe.receive(&mut ack, Duration::from_secs(2)).unwrap();
        assert_eq!(ack, [b'C']);
        client.join().unwrap();
        drop(pipe);
        let absent = CleanupPipe::create(name.as_os_str()).unwrap();
        assert_eq!(
            absent
                .connect(&self_process(), Duration::from_millis(100))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        drop(absent);

        // A real but different live test process is the expected client.
        // Connecting from this parent must not authenticate as that process.
        let wrong = CleanupPipe::create(name.as_os_str()).unwrap();
        let (mut child, expected) = child_process(0, true);
        let client = cleanup_client(&name, Duration::from_secs(2)).unwrap();
        assert_eq!(
            wrong
                .connect(&expected, Duration::from_secs(2))
                .unwrap_err()
                .to_string(),
            "wrong cleanup client"
        );
        drop(client);
        drop(wrong);
        child.stdin.take().unwrap().write_all(b"Q").unwrap();
        assert!(child.wait().unwrap().success());

        // A connected but silent peer is also bounded, not only an absent peer.
        let silent = CleanupPipe::create(name.as_os_str()).unwrap();
        let client = cleanup_client(&name, Duration::from_secs(2)).unwrap();
        silent
            .connect(&self_process(), Duration::from_secs(2))
            .unwrap();
        let mut commit = [0];
        assert_eq!(
            read_pipe_exact(&client, &mut commit, Duration::from_millis(100))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }
}
