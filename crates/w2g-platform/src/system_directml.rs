//! The locked static ORT DirectML provider calls one C entry point. Satisfy
//! that reference in the modern host so even an absent DLL/export cannot stop
//! the Windows loader before the CLI starts. ORT already handles a failed
//! device creation by trying the CPU; do not create a second provider policy.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{E_NOTIMPL, FARPROC, FreeLibrary};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::core::{GUID, HRESULT};

// directml.h: ID3D12Device*, DML_CREATE_DEVICE_FLAGS, DML_FEATURE_LEVEL,
// REFIID, void**. COM interface pointers are opaque throughout this adapter.
type CreateDevice =
    unsafe extern "system" fn(*mut c_void, i32, i32, *const GUID, *mut *mut c_void) -> HRESULT;

// SAFETY: The host's /INCLUDE directive references this project-specific
// unique symbol. The retained pointer keeps the ABI adapter in the link.
#[unsafe(export_name = "w2g_system_directml_entry")]
static ENTRY: CreateDevice = create_device;

// SAFETY: This symbol deliberately implements the C ABI referenced by ORT's
// DML provider. It is compiled only for the Windows system-runtime feature.
// The packaged modern PE must have no ordinary or delayed DirectML import.
#[unsafe(export_name = "DMLCreateDevice1")]
unsafe extern "system" fn create_device(
    device: *mut c_void,
    flags: i32,
    level: i32,
    iid: *const GUID,
    result: *mut *mut c_void,
) -> HRESULT {
    static CREATE: OnceLock<Option<CreateDevice>> = OnceLock::new();
    // SAFETY: Forward the arguments received from ORT, without changing ownership.
    unsafe {
        dispatch(
            *CREATE.get_or_init(system_create_device),
            device,
            flags,
            level,
            iid,
            result,
        )
    }
}

unsafe fn dispatch(
    create: Option<CreateDevice>,
    device: *mut c_void,
    flags: i32,
    level: i32,
    iid: *const GUID,
    result: *mut *mut c_void,
) -> HRESULT {
    match create {
        // SAFETY: The arguments come from the caller of DMLCreateDevice1.
        // The system function uses the identical signature and ownership.
        Some(create) => unsafe { create(device, flags, level, iid, result) },
        None => {
            if !result.is_null() {
                // SAFETY: The C caller supplied a writable optional COM out pointer.
                unsafe { result.write(ptr::null_mut()) };
            }
            E_NOTIMPL
        }
    }
}

fn system_path() -> Option<Vec<u16>> {
    // Use the OS-reported absolute path, not PATH, SystemRoot or the program
    // directory. Also constrain resolution of the system DLL's dependencies.
    let mut directory = vec![0u16; 260];
    loop {
        let capacity = u32::try_from(directory.len()).ok()?;
        // SAFETY: The buffer has capacity writable UTF-16 code units.
        let length = unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), capacity) };
        if length == 0 {
            return None;
        }
        if length < capacity {
            directory.truncate(length as usize);
            break;
        }
        // When too small, Windows returns the required count including NUL.
        directory.resize(length as usize, 0);
    }
    if !directory.ends_with(&[u16::from(b'\\')]) {
        directory.push(u16::from(b'\\'));
    }
    directory.extend("DirectML.dll\0".encode_utf16());
    Some(directory)
}

fn system_export(name: &CStr) -> FARPROC {
    let path = system_path()?;
    // SAFETY: Absolute NUL-terminated UTF-16 path and no file handle.
    let module =
        unsafe { LoadLibraryExW(path.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return None;
    }
    // SAFETY: We own a loader reference and pass an exact NUL-terminated ABI name.
    let proc = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
    if proc.is_none() {
        // SAFETY: No function pointer or object escaped this failed lookup.
        unsafe { FreeLibrary(module) };
    }
    // Keep this single successful loader reference until process exit. Both
    // the cached function pointer and any returned COM objects need the DLL.
    proc
}

fn system_create_device() -> Option<CreateDevice> {
    let proc = system_export(c"DMLCreateDevice1")?;
    // SAFETY: The named system export has the CreateDevice ABI in directml.h.
    Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDevice>(proc) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    #[test]
    fn resolved_export_belongs_to_the_system_runtime() {
        let path = system_path().expect("OS system directory");
        let expected = PathBuf::from(OsString::from_wide(&path[..path.len() - 1]));
        if !expected.exists() {
            assert!(system_create_device().is_none());
            eprintln!("System DirectML absent: no positive export-path evidence on this OS");
            return;
        }
        let proc = system_create_device().expect("DMLCreateDevice1 on the modern Windows CI image");
        let mut module = ptr::null_mut();
        // SAFETY: GetModuleHandleExW takes a code address for FROM_ADDRESS.
        // system_create_device retains its load, so no new reference is needed.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                proc as *const () as *const u16,
                &raw mut module,
            )
        };
        assert_ne!(found, 0);
        let mut actual = vec![0u16; 32_768];
        // SAFETY: Valid module and writable buffer of the given capacity.
        let n = unsafe { GetModuleFileNameW(module, actual.as_mut_ptr(), actual.len() as u32) }
            as usize;
        assert!(n > 0 && n < actual.len());
        let actual = PathBuf::from(OsString::from_wide(&actual[..n]));
        assert_eq!(
            actual.canonicalize().unwrap(),
            expected.canonicalize().unwrap()
        );
    }

    #[test]
    fn absent_entry_produces_failed_hresult_and_clears_output() {
        assert!(system_export(c"W2GNoSuchDirectMLEntryPoint").is_none());
        let mut out = ptr::dangling_mut::<c_void>();
        // SAFETY: There is no device function to call; out is writable.
        let hr = unsafe { dispatch(None, ptr::null_mut(), 0, 0, ptr::null(), &raw mut out) };
        assert!(hr < 0);
        assert!(out.is_null());
    }
}
