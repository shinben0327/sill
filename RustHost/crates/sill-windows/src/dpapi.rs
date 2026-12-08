//! The store's secrets sealed with DPAPI (`CryptProtectData`), bound to this Windows user's login
//! as the Mac's keychain item is to its user: another user, or the disk read elsewhere, gets
//! nothing ([`sill_core::store::Sealer`]).

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use anyhow::{Context as _, Result};
use sill_core::store::Sealer;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

/// DPAPI, this user's.
#[derive(Debug, Default, Clone, Copy)]
pub struct Dpapi;

/// A blob DPAPI reads.
fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB { cbData: u32::try_from(bytes.len())?, pbData: bytes.as_ptr().cast_mut() })
}

/// Copies out and frees a blob DPAPI made.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI made `out`: `cbData` bytes at `pbData`, which LocalFree releases after.
    unsafe {
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        bytes
    }
}

impl Sealer for Dpapi {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let input = blob(plain)?;
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points at `plain`, alive for the call; DPAPI fills `out`.
        unsafe { CryptProtectData(&raw const input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &raw mut out) }
            .context("DPAPI would not seal")?;
        Ok(take(out))
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let input = blob(sealed)?;
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `seal`.
        unsafe {
            CryptUnprotectData(&raw const input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &raw mut out)
        }
        .context("DPAPI would not unseal (sealed by another Windows user?)")?;
        Ok(take(out))
    }
}
