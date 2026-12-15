//! SHA-1 hashing and Google Photos deduplication keys.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha1::{Digest, Sha1};

/// Calculate the raw 20-byte SHA-1 digest and its standard Base64 encoding.
#[must_use]
pub fn calculate_sha1_hash(data: &[u8]) -> (Vec<u8>, String) {
    let mut hasher = Sha1::new();
    hasher.update(data);
    let digest = hasher.finalize().to_vec();
    let b64 = STANDARD.encode(&digest);
    (digest, b64)
}

/// Encode raw SHA-1 digest bytes as standard Base64 for `X-Goog-Hash: sha1=...`.
#[must_use]
pub fn encode_sha1_base64(hash_bytes: &[u8]) -> String {
    STANDARD.encode(hash_bytes)
}

/// Convert raw SHA-1 digest bytes into a Google Photos deduplication key
/// (unpadded URL-safe Base64 of the raw 20-byte digest).
#[must_use]
pub fn sha1_bytes_to_dedup_key(hash_bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(hash_bytes)
}

/// Decode a Google Photos deduplication key back into its 20-byte SHA-1 digest, if valid.
#[must_use]
pub fn dedup_key_to_sha1_bytes(dedup_key: &str) -> Option<[u8; 20]> {
    let raw = URL_SAFE_NO_PAD.decode(dedup_key.trim()).ok()?;
    <[u8; 20]>::try_from(raw.as_slice()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_dedup_key_and_rejects_invalid_lengths() {
        let digest = *b"0123456789abcdef0120";
        let dk = sha1_bytes_to_dedup_key(&digest);
        assert_eq!(dedup_key_to_sha1_bytes(&dk), Some(digest));
        assert_eq!(dedup_key_to_sha1_bytes(&format!("  {dk}  ")), Some(digest));
        assert_eq!(dedup_key_to_sha1_bytes(""), None);
        assert_eq!(dedup_key_to_sha1_bytes("not-valid!"), None);
        assert_eq!(
            dedup_key_to_sha1_bytes(&URL_SAFE_NO_PAD.encode(b"short")),
            None
        );
    }
}
