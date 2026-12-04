//! `protoncord.secrets` v1: Windows DPAPI protection wrapped in a versioned
//! authenticated envelope bound to the plugin ID and a caller-supplied purpose
//! string.
//!
//! DPAPI wraps bytes for the current Windows user without showing UI, but
//! `CryptUnprotectData` can tolerate certain corrupt or trailing inputs. To
//! enforce `PC_DENIED` on any tampering, each sealed payload carries:
//! - an inner authenticated envelope inside DPAPI containing a fresh 256-bit
//!   CSPRNG MAC key, magic, version, length, and HMAC-SHA256 over the entropy
//!   and plaintext; and
//! - an outer authenticated envelope (`PCSE` + version + HMAC-SHA256 tag over
//!   the header, entropy, and exact DPAPI blob bytes) keyed by that sealed MAC
//!   key.
//!
//! Output buffers allocated by Windows are zeroized before `LocalFree`, and
//! temporary host copies are held in `Zeroizing`.

use protoncord_phoenix_api::{
    BUFFER_TOO_SMALL, DENIED, ERROR, INVALID_ARGUMENT, OK, Status,
};
use std::{ptr, slice, sync::OnceLock};
use subtle::ConstantTimeEq;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG, BCRYPT_HASH_HANDLE,
        BCRYPT_SHA256_ALGORITHM, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCreateHash,
        BCryptDestroyHash, BCryptFinishHash, BCryptGenRandom, BCryptHashData,
        BCryptOpenAlgorithmProvider, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
        CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};

const ENTROPY_DOMAIN: &[u8] = b"ProtonnCord/plugin-secrets/v1";
const INNER_TAG_DOMAIN: &[u8] = b"ProtonnCord/plugin-secrets/inner/v1";
const OUTER_TAG_DOMAIN: &[u8] = b"ProtonnCord/plugin-secrets/outer/v1";
const OUTER_MAGIC: [u8; 4] = *b"PCSE";
const INNER_MAGIC: [u8; 4] = *b"PCS1";
const ENVELOPE_VERSION: u32 = 1;
const MAC_KEY_LEN: usize = 32;
const TAG_LEN: usize = 32;
/// `OUTER_MAGIC` (4) + `version` (4) + `outer_tag` (32).
const OUTER_HEADER_LEN: usize = 4 + 4 + TAG_LEN;
/// `INNER_MAGIC` (4) + `version` (4) + `plaintext_len` (4) + `mac_key` (32) + `inner_tag` (32).
const INNER_HEADER_LEN: usize = 4 + 4 + 4 + MAC_KEY_LEN + TAG_LEN;

const MAX_PURPOSE_LEN: usize = 256;
const MAX_SECRET_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_CIPHERTEXT_BYTES: usize = MAX_SECRET_BYTES * 2;
static EMPTY_BYTE: u8 = 0;

struct HmacSha256Alg(BCRYPT_ALG_HANDLE);

// SAFETY: CNG algorithm provider handles opened with
// `BCryptOpenAlgorithmProvider` are thread-safe for concurrent
// `BCryptCreateHash` calls and live for the process lifetime.
unsafe impl Send for HmacSha256Alg {}
unsafe impl Sync for HmacSha256Alg {}

static HMAC_SHA256_ALG: OnceLock<Result<HmacSha256Alg, ()>> = OnceLock::new();

fn hmac_sha256_alg() -> Result<BCRYPT_ALG_HANDLE, ()> {
    HMAC_SHA256_ALG
        .get_or_init(|| {
            let mut handle: BCRYPT_ALG_HANDLE = ptr::null_mut();
            // SAFETY: BCRYPT_SHA256_ALGORITHM is a NUL-terminated UTF-16 string.
            let status = unsafe {
                BCryptOpenAlgorithmProvider(
                    &mut handle,
                    BCRYPT_SHA256_ALGORITHM,
                    ptr::null(),
                    BCRYPT_ALG_HANDLE_HMAC_FLAG,
                )
            };
            if status >= 0 && !handle.is_null() {
                Ok(HmacSha256Alg(handle))
            } else {
                Err(())
            }
        })
        .as_ref()
        .map(|alg| alg.0)
        .map_err(|&()| ())
}

struct HashHandle(BCRYPT_HASH_HANDLE);

impl Drop for HashHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle was allocated by `BCryptCreateHash`.
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
}

fn fill_random(output: &mut [u8]) -> Result<(), ()> {
    // SAFETY: `output` is writable for `output.len()` bytes.
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            output.as_mut_ptr(),
            u32::try_from(output.len()).map_err(|_| ())?,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status >= 0 { Ok(()) } else { Err(()) }
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Result<Zeroizing<[u8; TAG_LEN]>, ()> {
    let alg = hmac_sha256_alg()?;
    let mut raw_hash: BCRYPT_HASH_HANDLE = ptr::null_mut();
    // SAFETY: Windows 7+ allocates the hash object when pbHashObject is NULL.
    let status = unsafe {
        BCryptCreateHash(
            alg,
            &mut raw_hash,
            ptr::null_mut(),
            0,
            key.as_ptr(),
            u32::try_from(key.len()).map_err(|_| ())?,
            0,
        )
    };
    if status < 0 || raw_hash.is_null() {
        return Err(());
    }
    let hash = HashHandle(raw_hash);
    for part in parts {
        if part.is_empty() {
            continue;
        }
        // SAFETY: `part` is readable for `part.len()` bytes.
        let status = unsafe {
            BCryptHashData(
                hash.0,
                part.as_ptr(),
                u32::try_from(part.len()).map_err(|_| ())?,
                0,
            )
        };
        if status < 0 {
            return Err(());
        }
    }
    let mut tag = Zeroizing::new([0u8; TAG_LEN]);
    // SAFETY: SHA-256 produces exactly 32 bytes.
    let status = unsafe { BCryptFinishHash(hash.0, tag.as_mut_ptr(), TAG_LEN as u32, 0) };
    if status >= 0 { Ok(tag) } else { Err(()) }
}

fn constant_time_eq(left: &[u8; TAG_LEN], right: &[u8; TAG_LEN]) -> bool {
    bool::from(left.as_slice().ct_eq(right.as_slice()))
}

pub(super) fn valid_purpose(purpose: &str) -> bool {
    !purpose.is_empty() && purpose.len() <= MAX_PURPOSE_LEN && !purpose.bytes().any(|b| b == 0)
}

/// Unambiguously binds DPAPI entropy and envelope MACs to `(plugin_id, purpose)`
/// with length prefixes so two distinct pairs can never share entropy.
fn build_entropy(plugin_id: &str, purpose: &str) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(
        ENTROPY_DOMAIN.len() + 8 + plugin_id.len() + purpose.len(),
    ));
    out.extend_from_slice(ENTROPY_DOMAIN);
    out.extend_from_slice(&(plugin_id.len() as u32).to_le_bytes());
    out.extend_from_slice(plugin_id.as_bytes());
    out.extend_from_slice(&(purpose.len() as u32).to_le_bytes());
    out.extend_from_slice(purpose.as_bytes());
    out
}

fn input_blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    let pointer = if bytes.is_empty() {
        (&raw const EMPTY_BYTE).cast_mut()
    } else {
        bytes.as_ptr().cast_mut()
    };
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: pointer,
    }
}

/// Windows' data protection as it is, for `desktop.protect` and
/// `desktop.unprotect`: `data` encrypted for the user's account with
/// `entropy`, or decrypted. `None` when Windows will not.
pub(super) fn windows(data: &[u8], entropy: &[u8], protect: bool) -> Option<Zeroizing<Vec<u8>>> {
    let (input, entropy) = (input_blob(data), input_blob(entropy));
    // None at all where there is none: what other programs sealed without
    // any is opened the way they sealed it.
    let entropy = if entropy.cbData == 0 { ptr::null() } else { &raw const entropy };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
    // SAFETY: both blobs stay valid for the call, which shows nothing.
    let done = unsafe {
        if protect {
            CryptProtectData(&input, ptr::null(), entropy, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, ptr::null_mut(), entropy, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
    };
    // SAFETY: Windows filled `output` when the call worked.
    (done != 0).then(|| unsafe { take_and_zeroize(output) })
}

/// Copies a DPAPI-allocated blob into a zeroizing buffer, erases Windows'
/// buffer in place, and frees it with `LocalFree`.
unsafe fn take_and_zeroize(output: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if output.pbData.is_null() {
        return Zeroizing::new(Vec::new());
    }
    let length = output.cbData as usize;
    // SAFETY: DPAPI returned a writable LocalAlloc buffer of `cbData` bytes.
    let raw = unsafe { slice::from_raw_parts_mut(output.pbData, length) };
    let copy = Zeroizing::new(raw.to_vec());
    raw.zeroize();
    // SAFETY: `pbData` was allocated by DPAPI with `LocalAlloc`.
    unsafe { LocalFree(output.pbData.cast()) };
    copy
}

fn write_output(
    bytes: &[u8],
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: callers validate `required` is non-null.
    unsafe { *required = bytes.len() };
    if capacity < bytes.len() || (output.is_null() && !bytes.is_empty()) {
        return BUFFER_TOO_SMALL;
    }
    if !bytes.is_empty() {
        // SAFETY: caller advertised sufficient writable capacity.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
    }
    OK
}

pub(crate) fn protect(
    plugin_id: &str,
    purpose: &str,
    plaintext: &[u8],
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    if required.is_null() || !valid_purpose(purpose) || plaintext.len() > MAX_SECRET_BYTES {
        return INVALID_ARGUMENT;
    }
    let entropy = build_entropy(plugin_id, purpose);
    let mut mac_key = Zeroizing::new([0u8; MAC_KEY_LEN]);
    if fill_random(&mut *mac_key).is_err() {
        return ERROR;
    }
    let plaintext_len_bytes = (plaintext.len() as u32).to_le_bytes();
    let Ok(inner_tag) = hmac_sha256(
        &*mac_key,
        &[INNER_TAG_DOMAIN, &entropy, &plaintext_len_bytes, plaintext],
    ) else {
        return ERROR;
    };

    let mut inner = Zeroizing::new(Vec::with_capacity(INNER_HEADER_LEN + plaintext.len()));
    inner.extend_from_slice(&INNER_MAGIC);
    inner.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    inner.extend_from_slice(&plaintext_len_bytes);
    inner.extend_from_slice(&*mac_key);
    inner.extend_from_slice(&*inner_tag);
    inner.extend_from_slice(plaintext);

    let input = input_blob(&inner);
    let entropy_blob = input_blob(&entropy);
    let mut sealed = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: input and entropy blobs stay valid for the duration of the call.
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            &entropy_blob,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut sealed,
        )
    };
    if ok == 0 {
        return ERROR;
    }
    // SAFETY: `sealed` was populated by a successful `CryptProtectData` call.
    let dpapi_blob = unsafe { take_and_zeroize(sealed) };
    let version_bytes = ENVELOPE_VERSION.to_le_bytes();
    let dpapi_len_bytes = (dpapi_blob.len() as u64).to_le_bytes();
    let Ok(outer_tag) = hmac_sha256(
        &*mac_key,
        &[
            OUTER_TAG_DOMAIN,
            &OUTER_MAGIC,
            &version_bytes,
            &entropy,
            &dpapi_len_bytes,
            &dpapi_blob,
        ],
    ) else {
        return ERROR;
    };

    let mut envelope = Zeroizing::new(Vec::with_capacity(OUTER_HEADER_LEN + dpapi_blob.len()));
    envelope.extend_from_slice(&OUTER_MAGIC);
    envelope.extend_from_slice(&version_bytes);
    envelope.extend_from_slice(&*outer_tag);
    envelope.extend_from_slice(&dpapi_blob);

    write_output(&envelope, output, capacity, required)
}

pub(crate) fn unprotect(
    plugin_id: &str,
    purpose: &str,
    ciphertext: &[u8],
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    if required.is_null() || !valid_purpose(purpose) {
        return INVALID_ARGUMENT;
    }
    let deny = || {
        // SAFETY: `required` was checked non-null above.
        unsafe { *required = 0 };
        DENIED
    };

    if ciphertext.len() <= OUTER_HEADER_LEN
        || ciphertext.len() > MAX_CIPHERTEXT_BYTES
        || ciphertext[..4] != OUTER_MAGIC
    {
        return deny();
    }
    let outer_version = u32::from_le_bytes(ciphertext[4..8].try_into().unwrap());
    if outer_version != ENVELOPE_VERSION {
        return deny();
    }
    let stored_outer_tag: [u8; TAG_LEN] = ciphertext[8..OUTER_HEADER_LEN].try_into().unwrap();
    let dpapi_blob = &ciphertext[OUTER_HEADER_LEN..];

    let entropy = build_entropy(plugin_id, purpose);
    let input = input_blob(dpapi_blob);
    let entropy_blob = input_blob(&entropy);
    let mut plain = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: input and entropy blobs stay valid for the duration of the call.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            &entropy_blob,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut plain,
        )
    };
    if ok == 0 {
        return deny();
    }
    // SAFETY: `plain` was populated by a successful `CryptUnprotectData` call.
    let inner = unsafe { take_and_zeroize(plain) };
    if inner.len() < INNER_HEADER_LEN || inner[..4] != INNER_MAGIC {
        return deny();
    }
    let inner_version = u32::from_le_bytes(inner[4..8].try_into().unwrap());
    if inner_version != ENVELOPE_VERSION {
        return deny();
    }
    let plaintext_len = u32::from_le_bytes(inner[8..12].try_into().unwrap()) as usize;
    if plaintext_len > MAX_SECRET_BYTES || inner.len() != INNER_HEADER_LEN + plaintext_len {
        return deny();
    }
    let mac_key = &inner[12..12 + MAC_KEY_LEN];
    let stored_inner_tag: [u8; TAG_LEN] = inner[12 + MAC_KEY_LEN..INNER_HEADER_LEN]
        .try_into()
        .unwrap();
    let plaintext = &inner[INNER_HEADER_LEN..];

    let version_bytes = ENVELOPE_VERSION.to_le_bytes();
    let dpapi_len_bytes = (dpapi_blob.len() as u64).to_le_bytes();
    let Ok(expected_outer_tag) = hmac_sha256(
        mac_key,
        &[
            OUTER_TAG_DOMAIN,
            &OUTER_MAGIC,
            &version_bytes,
            &entropy,
            &dpapi_len_bytes,
            dpapi_blob,
        ],
    ) else {
        return ERROR;
    };
    if !constant_time_eq(&stored_outer_tag, &expected_outer_tag) {
        return deny();
    }

    let plaintext_len_bytes = (plaintext_len as u32).to_le_bytes();
    let Ok(expected_inner_tag) = hmac_sha256(
        mac_key,
        &[INNER_TAG_DOMAIN, &entropy, &plaintext_len_bytes, plaintext],
    ) else {
        return ERROR;
    };
    if !constant_time_eq(&stored_inner_tag, &expected_inner_tag) {
        return deny();
    }

    write_output(plaintext, output, capacity, required)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_protect(plugin: &str, purpose: &str, plaintext: &[u8]) -> Result<Vec<u8>, Status> {
        let mut required = 0usize;
        let first = protect(plugin, purpose, plaintext, ptr::null_mut(), 0, &mut required);
        if first != BUFFER_TOO_SMALL && first != OK {
            return Err(first);
        }
        let mut out = vec![0u8; required];
        let status = protect(
            plugin,
            purpose,
            plaintext,
            out.as_mut_ptr(),
            out.len(),
            &mut required,
        );
        if status != OK {
            return Err(status);
        }
        out.truncate(required);
        Ok(out)
    }

    fn call_unprotect(plugin: &str, purpose: &str, ciphertext: &[u8]) -> Result<Vec<u8>, Status> {
        let mut required = 0usize;
        let first = unprotect(
            plugin,
            purpose,
            ciphertext,
            ptr::null_mut(),
            0,
            &mut required,
        );
        if first == OK && required == 0 {
            return Ok(Vec::new());
        }
        if first != BUFFER_TOO_SMALL && first != OK {
            return Err(first);
        }
        let mut out = vec![0u8; required];
        let status = unprotect(
            plugin,
            purpose,
            ciphertext,
            out.as_mut_ptr(),
            out.len(),
            &mut required,
        );
        if status != OK {
            return Err(status);
        }
        out.truncate(required);
        Ok(out)
    }

    fn raw_dpapi_protect(plugin: &str, purpose: &str, raw_inner: &[u8]) -> Vec<u8> {
        let entropy = build_entropy(plugin, purpose);
        let input = input_blob(raw_inner);
        let entropy_blob = input_blob(&entropy);
        let mut sealed = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                &entropy_blob,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut sealed,
            )
        };
        assert_ne!(ok, 0);
        unsafe { take_and_zeroize(sealed) }.to_vec()
    }

    #[test]
    fn dpapi_round_trip_for_binary_and_empty_payloads() {
        let secret = b"\x00protoncord-secret-key-\xff\xfe";
        let sealed = call_protect("protoncord.test", "vault-key", secret).unwrap();
        assert!(!sealed.windows(secret.len()).any(|window| window == secret));
        let opened = call_unprotect("protoncord.test", "vault-key", &sealed).unwrap();
        assert_eq!(opened, secret);

        let empty_sealed = call_protect("protoncord.test", "empty", b"").unwrap();
        assert_eq!(
            call_unprotect("protoncord.test", "empty", &empty_sealed).unwrap(),
            b""
        );
    }

    #[test]
    fn wrong_purpose_wrong_plugin_boundary_collision_and_tampering_fail() {
        let sealed = call_protect("a.b", "c", b"sensitive-payload").unwrap();

        // Wrong purpose fails.
        assert_eq!(call_unprotect("a.b", "other", &sealed), Err(DENIED));
        // Wrong plugin fails.
        assert_eq!(call_unprotect("other.plugin", "c", &sealed), Err(DENIED));
        // Concatenation-ambiguous pair ("a", "b.c") vs ("a.b", "c") must not collide.
        assert_eq!(call_unprotect("a", "b.c", &sealed), Err(DENIED));

        // Invalid purposes are rejected before calling DPAPI.
        assert_eq!(call_protect("a.b", "", b"x"), Err(INVALID_ARGUMENT));
        assert_eq!(call_protect("a.b", "bad\0purpose", b"x"), Err(INVALID_ARGUMENT));
        assert_eq!(
            call_protect("a.b", &"a".repeat(MAX_PURPOSE_LEN + 1), b"x"),
            Err(INVALID_ARGUMENT)
        );
    }

    #[test]
    fn envelope_detects_outer_trailing_truncated_and_raw_dpapi_tampering() {
        let sealed = call_protect("protoncord.tamper", "secret", b"top-secret").unwrap();

        // Flip every critical outer region: magic, version, outer tag, DPAPI header/mid/tail.
        for index in [
            0,
            4,
            8,
            OUTER_HEADER_LEN - 1,
            OUTER_HEADER_LEN,
            OUTER_HEADER_LEN + (sealed.len() - OUTER_HEADER_LEN) / 2,
            sealed.len() - 1,
        ] {
            let mut flipped = sealed.clone();
            flipped[index] ^= 0x01;
            assert_eq!(
                call_unprotect("protoncord.tamper", "secret", &flipped),
                Err(DENIED),
                "tamper at byte {index} was not rejected"
            );
        }

        // Trailing bytes appended to the outer DPAPI blob (where raw CryptUnprotectData
        // can still succeed on Windows) must be rejected with PC_DENIED.
        let mut extended = sealed.clone();
        extended.extend_from_slice(b"trailing-garbage");
        assert_eq!(
            call_unprotect("protoncord.tamper", "secret", &extended),
            Err(DENIED)
        );

        // Truncated outer header, empty ciphertext, oversized extended ciphertext,
        // and truncated DPAPI body must all be rejected with PC_DENIED and required=0.
        for bad in [
            &b""[..],
            &sealed[..10],
            &sealed[..sealed.len() - 1],
        ] {
            let mut required = 999usize;
            assert_eq!(
                unprotect("protoncord.tamper", "secret", bad, ptr::null_mut(), 0, &mut required),
                DENIED
            );
            assert_eq!(required, 0);
        }
        let oversized = vec![0x55u8; MAX_SECRET_BYTES * 2 + 1];
        let mut required = 999usize;
        assert_eq!(
            unprotect(
                "protoncord.tamper",
                "secret",
                &oversized,
                ptr::null_mut(),
                0,
                &mut required,
            ),
            DENIED
        );
        assert_eq!(required, 0);

        // Raw DPAPI blob created with the exact same entropy (lacking our envelope) must fail.
        let raw_dpapi = raw_dpapi_protect("protoncord.tamper", "secret", b"forged-plaintext");
        assert_eq!(
            call_unprotect("protoncord.tamper", "secret", &raw_dpapi),
            Err(DENIED)
        );

        // Crafted valid outer header + valid DPAPI blob whose inner tag is wrong must fail.
        let mac_key = [0x42u8; MAC_KEY_LEN];
        let mut bad_inner = Vec::new();
        bad_inner.extend_from_slice(&INNER_MAGIC);
        bad_inner.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
        bad_inner.extend_from_slice(&3u32.to_le_bytes());
        bad_inner.extend_from_slice(&mac_key);
        bad_inner.extend_from_slice(&[0x99u8; TAG_LEN]); // wrong inner tag
        bad_inner.extend_from_slice(b"abc");
        let dpapi_bad_inner = raw_dpapi_protect("protoncord.tamper", "secret", &bad_inner);
        let entropy = build_entropy("protoncord.tamper", "secret");
        let outer_tag = hmac_sha256(
            &mac_key,
            &[
                OUTER_TAG_DOMAIN,
                &OUTER_MAGIC,
                &ENVELOPE_VERSION.to_le_bytes(),
                &entropy,
                &(dpapi_bad_inner.len() as u64).to_le_bytes(),
                &dpapi_bad_inner,
            ],
        )
        .unwrap();
        let mut forged_outer = Vec::new();
        forged_outer.extend_from_slice(&OUTER_MAGIC);
        forged_outer.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
        forged_outer.extend_from_slice(&*outer_tag);
        forged_outer.extend_from_slice(&dpapi_bad_inner);
        assert_eq!(
            call_unprotect("protoncord.tamper", "secret", &forged_outer),
            Err(DENIED)
        );
    }
}
