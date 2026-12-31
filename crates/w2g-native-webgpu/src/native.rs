use std::{collections::BTreeSet, fmt::Write as _, sync::Mutex};

use crate::ffi;
use sha2::{Digest, Sha256};

// OrtDevice::DeviceId is a signed 16-bit identifier; zero is its default context.
// A lease lasts for the entire session and is recyclable after that session drops.
static CONTEXTS: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

/// Own both native handles and the exclusive ONNX Runtime context ID.
pub struct NativeDevice {
    device: ffi::Device,
    id: u16,
    actual_key: Option<String>,
    name: String,
}

impl NativeDevice {
    /// Positive context ID and retained native handles, specific to the SAME pinned Dawn module.
    #[must_use]
    pub fn ort_context(&self) -> (u16, usize, usize) {
        let (instance, device) = self.device.handles();
        (self.id, instance, device)
    }

    /// Identity verified from the allocated native WGPUDevice, not from the user's request.
    #[must_use]
    pub fn effective_key(&self) -> Option<&str> {
        self.actual_key.as_deref()
    }

    /// Hardware name supplied by the selected adapter.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for NativeDevice {
    fn drop(&mut self) {
        CONTEXTS
            .lock()
            .expect("WebGPU context registry poisoned")
            .remove(&self.id);
    }
}

struct Entry {
    index: usize,
    key: Option<String>,
    name: String,
}

// OS paths can contain device serials. Neither store nor report those raw values.
// The versioned key binds BOTH the model and location; old model-only keys fail closed.
fn device_key(vendor: u32, model: u32, slot: &str) -> Option<String> {
    (vendor != 0 && model != 0 && !slot.is_empty()).then(|| {
        let mut key = format!("v1-{vendor:04x}-{model:04x}-");
        for byte in Sha256::digest(slot.as_bytes()) {
            write!(key, "{byte:02x}").expect("writing to a String cannot fail");
        }
        key
    })
}

fn entries(s: &ffi::Snapshot) -> Vec<Entry> {
    (0..s.len())
        .filter_map(|index| {
            let info = s.info(index)?;
            let name: String = info
                .name
                .chars()
                .filter(|c| !c.is_control())
                .take(140)
                .collect();
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            let key = device_key(info.vendor, info.model, &info.slot);
            Some(Entry {
                index,
                key,
                name: name.to_owned(),
            })
        })
        .collect()
}

// Only labels which would otherwise be ambiguous need a stable location hint.
fn display_name(entries: &[Entry], selected: &Entry) -> String {
    if let Some(digest) = selected
        .key
        .as_deref()
        .and_then(|key| key.rsplit('-').next())
        && entries
            .iter()
            .any(|other| other.index != selected.index && other.name == selected.name)
        && let Some(suffix) = digest.get(..12)
    {
        return format!("{} [{suffix}]", selected.name);
    }
    selected.name.clone()
}

fn unique(entries: &[Entry], key: &str) -> bool {
    entries
        .iter()
        .filter(|e| e.key.as_deref() == Some(key))
        .take(2)
        .count()
        == 1
}

/// Return unambiguously selectable GPUs for which Dawn can create a usable device.
/// This does not load a model or perform inference.
///
/// # Errors
/// Returns a bounded diagnostic if the native instance cannot be created.
pub fn adapters() -> Result<Vec<(String, String)>, &'static str> {
    let snapshot = ffi::Snapshot::new().ok_or("could not initialize Dawn")?;
    let entries = entries(&snapshot);
    Ok(entries
        .iter()
        .filter_map(|e| {
            let key = e.key.as_ref()?;
            (unique(&entries, key) && snapshot.open(e.index).is_some())
                .then(|| (key.clone(), display_name(&entries, e)))
        })
        .collect())
}

/// Open the physical device which supplied the selected unique key. For Auto,
/// try each usable device in Dawn's high-performance preference order. Device
/// acquisition and identification share a snapshot: topology changes fail
/// explicitly rather than substituting an index from a previous enumeration.
///
/// # Errors
/// Returns an error for missing, ambiguous, unavailable or uncreatable devices.
pub fn open(key: Option<&str>) -> Result<NativeDevice, &'static str> {
    let snapshot = ffi::Snapshot::new().ok_or("could not initialize Dawn")?;
    let entries = entries(&snapshot);
    if let Some(key) = key
        && !unique(&entries, key)
    {
        return Err("selected physical GPU missing or ambiguous");
    }
    let (e, device) = entries
        .iter()
        .filter(|e| key.is_none_or(|k| e.key.as_deref() == Some(k)))
        .find_map(|e| Some((e, snapshot.open(e.index)?)))
        .ok_or("no usable physical WebGPU device")?;
    let (actual_vendor, actual_model, actual_slot) = device.identity();
    let actual_key = device_key(actual_vendor, actual_model, actual_slot);
    if actual_key != e.key {
        return Err("opened device identity differs from selected hardware");
    }
    // Auto may use an unidentifiable (or ambiguously reported) adapter, but
    // never report such a location as a persistable physical preference.
    let actual_key = actual_key.filter(|k| unique(&entries, k));
    let mut ids = CONTEXTS.lock().expect("WebGPU context registry poisoned");
    let id = (1..=i16::MAX.unsigned_abs())
        .find(|id| !ids.contains(id))
        .ok_or("no available WebGPU context")?;
    ids.insert(id);
    Ok(NativeDevice {
        device,
        actual_key,
        id,
        name: display_name(&entries, e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identical_models_only_bind_at_the_chosen_reported_instance() {
        let model = |slot: &str| device_key(0x10de, 0x2684, slot);
        let entry = |index, slot: &str| Entry {
            index,
            key: model(slot),
            name: "same name".into(),
        };
        let left = model("linux:0000:01:00.0").unwrap();
        let right = model("linux:0000:02:00.0").unwrap();
        assert_ne!(left, right);
        assert!(!left.contains("01:00.0"));
        let cards = [
            entry(0, "linux:0000:02:00.0"),
            entry(1, "linux:0000:01:00.0"),
            entry(2, ""),
        ];
        assert_eq!(display_name(&cards[..1], &cards[0]), "same name");
        assert_ne!(
            display_name(&cards, &cards[0]),
            display_name(&cards, &cards[1])
        );
        assert!(unique(&cards, &left));
        assert!(unique(&cards, &right));
        assert!(!unique(&cards[..1], &left)); // unplugged/moved; do not pick other same-model card
        assert!(model("").is_none()); // no OS instance -> Auto only
        assert!(!unique(&cards, "10de-2684")); // old model-only key cannot silently pick a card
        assert!(!unique(
            &cards,
            &device_key(0x10de, 0x2685, "linux:0000:01:00.0").unwrap()
        ));
        let ambiguous = [
            entry(0, "linux:0000:01:00.0"),
            entry(1, "linux:0000:01:00.0"),
        ];
        assert!(!unique(&ambiguous, &left)); // fail closed on duplicate OS-reported identity
    }
}
