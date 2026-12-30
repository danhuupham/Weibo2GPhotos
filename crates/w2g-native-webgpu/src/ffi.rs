//! Private, typed ownership boundary around bridge.cpp. No system or Rust object layouts cross it.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;

unsafe extern "C" {
    fn w2g_dawn_scan() -> *mut c_void;
    fn w2g_dawn_count(scan: *const c_void) -> usize;
    fn w2g_dawn_info(
        scan: *const c_void,
        index: usize,
        vendor: *mut u32,
        device: *mut u32,
        slot: *mut *const c_char,
    ) -> *const c_char;
    fn w2g_dawn_open(scan: *const c_void, index: usize) -> *mut c_void;
    fn w2g_dawn_instance(device: *const c_void) -> usize;
    fn w2g_dawn_device(device: *const c_void) -> usize;
    fn w2g_dawn_identity(device: *const c_void, vendor: *mut u32, model: *mut u32)
    -> *const c_char;
    fn w2g_dawn_drop_scan(scan: *mut c_void);
    fn w2g_dawn_drop_device(device: *mut c_void);
}

pub(super) struct AdapterInfo {
    pub(super) vendor: u32,
    pub(super) model: u32,
    pub(super) name: String,
    pub(super) slot: String,
}

pub(super) struct Snapshot(NonNull<c_void>);

impl Snapshot {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: no arguments; the bridge returns a new owned snapshot or null.
        NonNull::new(unsafe { w2g_dawn_scan() }).map(Self)
    }

    pub(super) fn len(&self) -> usize {
        // SAFETY: this snapshot is live and immutable until its destructor.
        unsafe { w2g_dawn_count(self.0.as_ptr()) }
    }

    pub(super) fn info(&self, i: usize) -> Option<AdapterInfo> {
        let (mut vendor, mut device, mut slot) = (0, 0, std::ptr::null());
        // SAFETY: live snapshot, initialized writable outputs, out-of-range is null.
        let p = unsafe {
            w2g_dawn_info(
                self.0.as_ptr(),
                i,
                &raw mut vendor,
                &raw mut device,
                &raw mut slot,
            )
        };
        if p.is_null() || slot.is_null() {
            return None;
        }
        // SAFETY: the bridge returns the entry's NUL-terminated std::string, kept
        // alive by our immutable snapshot until the bytes have been copied.
        let name = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        // SAFETY: the same live entry owns this NUL-terminated OS locator.
        let slot = unsafe { CStr::from_ptr(slot) }
            .to_str()
            .unwrap_or_default()
            .to_owned();
        Some(AdapterInfo {
            vendor,
            model: device,
            name,
            slot,
        })
    }

    pub(super) fn open(&self, i: usize) -> Option<Device> {
        // SAFETY: the bridge bounds-checks i, creates a new RAII pair or returns null.
        NonNull::new(unsafe { w2g_dawn_open(self.0.as_ptr(), i) }).map(Device)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: Snapshot is sole owner and Drop runs once.
        unsafe { w2g_dawn_drop_scan(self.0.as_ptr()) }
    }
}

pub(super) struct Device(NonNull<c_void>);

// SAFETY: the held resources are ref-counted Dawn native handles; devices are
// created with ImplicitDeviceSynchronization required by ONNX Runtime. The wrapper
// does not expose mutable GPU operations and releases each reference exactly once.
unsafe impl Send for Device {}

impl Device {
    pub(super) fn identity(&self) -> (u32, u32, &str) {
        let (mut vendor, mut model) = (0, 0);
        // SAFETY: this Device owns a live bridge record; the two output slots
        // are valid and disjoint. Values were obtained from the created WGPUDevice.
        let slot = unsafe { w2g_dawn_identity(self.0.as_ptr(), &raw mut vendor, &raw mut model) };
        // SAFETY: the non-null NUL-terminated slot is owned by this live Device.
        let slot = unsafe { CStr::from_ptr(slot) }.to_str().unwrap_or_default();
        (vendor, model, slot)
    }
    pub(super) fn handles(&self) -> (usize, usize) {
        // SAFETY: the wrapper owns both handles until dropped; the caller's ORT
        // session retains its own references, in addition to this owner.
        unsafe {
            (
                w2g_dawn_instance(self.0.as_ptr()),
                w2g_dawn_device(self.0.as_ptr()),
            )
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: matched to w2g_dawn_open, exactly once, after the ORT session.
        unsafe { w2g_dawn_drop_device(self.0.as_ptr()) }
    }
}

#[cfg(windows)]
#[path = "windows_loader.rs"]
mod windows_loader;
#[cfg(windows)]
pub use windows_loader::load_verified_libraries;
