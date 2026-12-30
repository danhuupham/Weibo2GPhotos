//! Physical adapter discovery and owned Dawn devices for the pinned native WebGPU provider.
//! No OS enumeration indices are persisted or passed to the inference runtime.

#![deny(unsafe_code)]

#[cfg(feature = "dawn")]
#[allow(unsafe_code)]
mod ffi;

#[cfg(feature = "dawn")]
mod native;
#[cfg(feature = "dawn")]
pub use native::{NativeDevice, adapters, open};

#[cfg(all(windows, feature = "dawn"))]
pub use ffi::load_verified_libraries;
