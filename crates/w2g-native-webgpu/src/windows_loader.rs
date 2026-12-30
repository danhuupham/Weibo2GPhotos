//! Safe entry to load the two already verified binaries by absolute path, never via PATH.
use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

unsafe extern "C" {
    fn w2g_load_verified_dawn(dxc: *const u16, dawn: *const u16) -> u32;
}

fn wide(path: &OsStr) -> io::Result<Vec<u16>> {
    let mut data: Vec<_> = path.encode_wide().collect();
    if data.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in native runtime path",
        ));
    }
    data.push(0);
    Ok(data)
}

/// Load verified DXC and Dawn with restricted dependencies. Files must be held against writes
/// by the caller. The mapped modules have process lifetime, like ONNX Runtime itself.
///
/// # Errors
/// Returns an error for a relative path, an already-loaded conflicting module or a loader error.
pub fn load_verified_libraries(directory: &Path) -> io::Result<()> {
    if !directory.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected absolute WebGPU runtime path",
        ));
    }
    let dxc = wide(directory.join("dxcompiler.dll").as_os_str())?;
    let dawn = wide(directory.join("webgpu_dawn.dll").as_os_str())?;
    // SAFETY: both arguments point to NUL-terminated live UTF-16 absolute paths.
    // The C++ function consumes the strings synchronously and returns a Win32 error code.
    let error = unsafe { w2g_load_verified_dawn(dxc.as_ptr(), dawn.as_ptr()) };
    if error == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(i32::from_ne_bytes(
            error.to_ne_bytes(),
        )))
    }
}
