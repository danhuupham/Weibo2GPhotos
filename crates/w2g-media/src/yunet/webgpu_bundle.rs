//! Native ORT's Windows package imports Dawn and uses DXC. The shipped EXE embeds the
//! exact upstream payload, not a downloader. Linux resolves its packaged library via RUNPATH.
#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn prepare_runtime() -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub(super) fn prepare_runtime() -> Result<(), String> {
    use std::sync::OnceLock;
    static READY: OnceLock<Result<(), String>> = OnceLock::new();
    READY
        .get_or_init(|| windows::prepare().map_err(|error| error.to_string()))
        .clone()
}

#[cfg(windows)]
mod windows {
    use super::super::bytes_to_lower_hex;
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::{fs, io, path::Path};

    const PAYLOAD: [(&str, &[u8], &str); 2] = [
        (
            "dxcompiler.dll",
            include_bytes!(concat!(env!("W2G_WEBGPU_RUNTIME_DIR"), "/dxcompiler.dll")),
            "c38231ce775691d23b69771bff3b46c47cd1c54ebb4da926f4f5aec4dea4b314",
        ),
        (
            "webgpu_dawn.dll",
            include_bytes!(concat!(env!("W2G_WEBGPU_RUNTIME_DIR"), "/webgpu_dawn.dll")),
            "e894993b3a840f358862d2d71ecf39cdc4c3cef9e8fccc9777ccfac2fb955525",
        ),
    ];
    const REPARSE_POINT: u32 = 0x400;

    // FILE_READ_ATTRIBUTES + directory/reparse flags, share read/write but not DELETE:
    // keep validated directory components from being renamed while loading the files.
    fn pin_dir(path: &Path) -> io::Result<fs::File> {
        let handle = fs::OpenOptions::new()
            .access_mode(0x80)
            .share_mode(3)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(path)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(io::Error::other("unsafe WebGPU runtime directory"));
        }
        Ok(handle)
    }

    pub(super) fn prepare() -> io::Result<()> {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::other("no absolute local application-data directory"))?;
        let _base_guard = pin_dir(&base)?;
        let parent = base.join("Weibo2GPhotos-WebGPU");
        match fs::create_dir(&parent) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        let _parent_guard = pin_dir(&parent)?;
        let dir = parent.join("ort-1.31-e52287a4");
        if !dir.try_exists()? {
            let stage = tempfile::Builder::new()
                .prefix("preparing-")
                .tempdir_in(&parent)?;
            for (name, contents, digest) in PAYLOAD {
                if bytes_to_lower_hex(&Sha256::digest(contents)) != digest {
                    return Err(io::Error::other(
                        "embedded WebGPU runtime does not match its pin",
                    ));
                }
                fs::write(stage.path().join(name), contents)?;
            }
            // Publish both libraries atomically. Another app may have won this race.
            if let Err(error) = fs::rename(stage.path(), &dir)
                && !dir.try_exists()?
            {
                return Err(error);
            }
        }
        let _dir_guard = pin_dir(&dir)?;
        if fs::read_dir(&dir)?.count() != PAYLOAD.len() {
            return Err(io::Error::other(
                "unexpected WebGPU runtime directory contents",
            ));
        }
        let mut guards = Vec::new();
        for (name, bytes, digest) in PAYLOAD {
            let path = dir.join(name);
            // Hold a deny-write/delete handle across verification and LoadLibraryEx.
            let mut file = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .custom_flags(0x0020_0000)
                .open(&path)?; // FILE_FLAG_OPEN_REPARSE_POINT
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.file_attributes() & REPARSE_POINT != 0
                || meta.len() != bytes.len() as u64
            {
                return Err(io::Error::other("unexpected WebGPU runtime file"));
            }
            let mut hasher = Sha256::new();
            let mut buf = [0; 16384];
            loop {
                let count = file.read(&mut buf)?;
                if count == 0 {
                    break;
                }
                hasher.update(&buf[..count]);
            }
            if bytes_to_lower_hex(&hasher.finalize()) != digest {
                return Err(io::Error::other("WebGPU runtime checksum mismatch"));
            }
            guards.push(file);
        }
        w2g_native_webgpu::load_verified_libraries(&dir)?;
        drop(guards);
        Ok(())
    }
}
