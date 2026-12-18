//! At-rest encryption for sensitive persisted state (`config.json`, `session.json`, `queue.json`).
//!
//! Uses Windows DPAPI (`DataProtectionProvider` with `"LOCAL=user"` scope) so
//! credentials, auth keys, and queue state are encrypted with keys bound to the
//! signed-in Windows user account. Any legacy plaintext JSON files are read once
//! and transparently upgraded to encrypted storage on load.

use std::io;

pub const ENCRYPTED_MAGIC: &[u8; 6] = b"TGUE1\0";

#[cfg(windows)]
pub fn protect_bytes(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Security::Cryptography::DataProtection::DataProtectionProvider;
    use windows::core::{Array, h};

    if plaintext.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot encrypt empty payload",
        ));
    }

    let provider = DataProtectionProvider::CreateOverloadExplicit(h!("LOCAL=user"))
        .map_err(|e| io::Error::other(format!("DPAPI provider init failed: {e}")))?;
    let input = CryptographicBuffer::CreateFromByteArray(plaintext)
        .map_err(|e| io::Error::other(format!("DPAPI input buffer failed: {e}")))?;
    let protected = provider
        .ProtectAsync(&input)
        .map_err(|e| io::Error::other(format!("DPAPI ProtectAsync failed: {e}")))?
        .join()
        .map_err(|e| io::Error::other(format!("DPAPI encryption failed: {e}")))?;

    let mut out = Array::<u8>::new();
    CryptographicBuffer::CopyToByteArray(&protected, &mut out)
        .map_err(|e| io::Error::other(format!("DPAPI buffer copy failed: {e}")))?;

    let mut result = Vec::with_capacity(ENCRYPTED_MAGIC.len() + out.len());
    result.extend_from_slice(ENCRYPTED_MAGIC);
    result.extend_from_slice(out.as_slice());
    Ok(result)
}

#[cfg(not(windows))]
pub fn protect_bytes(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            "at-rest DPAPI encryption is only supported on Windows; persisting state unencrypted"
        );
    }
    Ok(plaintext.to_vec())
}

/// Best-effort in-memory scrubbing for sensitive byte buffers under `#![forbid(unsafe_code)]`.
pub fn scrub_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes);
}

/// Best-effort in-memory scrubbing for sensitive strings under `#![forbid(unsafe_code)]`.
pub fn scrub_string(secret: &mut String) {
    let mut owned = std::mem::take(secret).into_bytes();
    scrub_bytes(&mut owned);
}

/// Decrypts `stored` if prefixed with [`ENCRYPTED_MAGIC`], returning
/// `(plaintext, was_encrypted)`. Legacy plaintext JSON is returned as-is with
/// `was_encrypted == false` so callers can re-encrypt it cleanly.
pub fn unprotect_bytes(stored: &[u8]) -> io::Result<(Vec<u8>, bool)> {
    if !stored.starts_with(ENCRYPTED_MAGIC) {
        return Ok((stored.to_vec(), false));
    }

    let payload = &stored[ENCRYPTED_MAGIC.len()..];
    if payload.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "encrypted state file is empty",
        ));
    }

    #[cfg(windows)]
    {
        use windows::Security::Cryptography::CryptographicBuffer;
        use windows::Security::Cryptography::DataProtection::DataProtectionProvider;
        use windows::core::Array;

        let provider = DataProtectionProvider::new()
            .map_err(|e| io::Error::other(format!("DPAPI provider init failed: {e}")))?;
        let input = CryptographicBuffer::CreateFromByteArray(payload)
            .map_err(|e| io::Error::other(format!("DPAPI input buffer failed: {e}")))?;
        let unprotected = provider
            .UnprotectAsync(&input)
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("DPAPI decryption failed: {e}"),
                )
            })?
            .join()
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("DPAPI decryption failed: {e}"),
                )
            })?;

        let mut out = Array::<u8>::new();
        CryptographicBuffer::CopyToByteArray(&unprotected, &mut out)
            .map_err(|e| io::Error::other(format!("DPAPI buffer copy failed: {e}")))?;

        Ok((out.as_slice().to_vec(), true))
    }

    #[cfg(not(windows))]
    {
        let _ = payload;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot decrypt Windows DPAPI file on this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_encrypted_payload() {
        let secret = br#"{"api_id":12345,"api_hash":"0123456789abcdef0123456789abcdef"}"#;
        let encrypted = protect_bytes(secret).expect("protect");
        #[cfg(windows)]
        {
            assert!(encrypted.starts_with(ENCRYPTED_MAGIC));
            assert!(!encrypted.windows(8).any(|w| w == b"01234567"));
        }
        let (decrypted, was_encrypted) = unprotect_bytes(&encrypted).expect("unprotect");
        assert_eq!(decrypted, secret);
        #[cfg(windows)]
        assert!(was_encrypted);
    }

    #[test]
    fn rejects_tampered_ciphertext() {
        let secret = br#"{"session":"sensitive"}"#;
        let mut encrypted = protect_bytes(secret).expect("protect");
        #[cfg(windows)]
        {
            let last = encrypted.len() - 1;
            encrypted[last] ^= 0xFF;
            assert!(unprotect_bytes(&encrypted).is_err());
        }
    }

    #[test]
    fn detects_legacy_plaintext_for_migration() {
        let legacy = br#"{"api_id":42,"api_hash":"abcdef0123456789"}"#;
        let (plain, was_encrypted) = unprotect_bytes(legacy).expect("legacy");
        assert!(!was_encrypted);
        assert_eq!(plain, legacy);
    }
}
