//! Fetches the latest signed `ProtonnCord-Setup.exe` from GitHub Releases so
//! running any copy of the setup program always installs the latest release.
//!
//! Only releases signed by `release.pub` (matching `native/host/src/update.rs`)
//! are accepted: `update.json` names the version, exact byte size, and SHA-256
//! of `ProtonnCord-Setup.exe`, and `update.json.sig` is the Ed25519 signature
//! over `update.json`.

use crate::payload::Payload;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
    WINHTTP_PROTOCOL_FLAG_HTTP2, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};

const SITE: &str = "github.com";
const RELEASES: &str = "/ProtonDev-sys/protonncord-phoenix/releases";
const KEY: &str = include_str!("../../../release.pub");
const SETUP: &str = "ProtonnCord-Setup.exe";
const AGENT: &str = "ProtonnCord-Setup";
const LARGEST_SETUP: u64 = 64 << 20;
const MANIFEST_TIMEOUT_MS: i32 = 5_000;
const DOWNLOAD_TIMEOUT_MS: i32 = 30_000;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Release {
    version: String,
    size: u64,
    sha256: String,
}

/// A verified newer setup executable downloaded from the latest release.
pub struct Downloaded {
    pub version: String,
    pub bytes: Vec<u8>,
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    (text.len() % 2 == 0 && text.is_ascii())
        .then(|| {
            (0..text.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
                .collect()
        })
        .flatten()
}

fn key(text: &str) -> Option<VerifyingKey> {
    VerifyingKey::from_bytes(&unhex(text)?.try_into().ok()?).ok()
}

/// Parses a `major.minor.patch` version triple for numeric comparison.
pub fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.').map(|part| {
        (!part.is_empty() && part.len() <= 6 && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    });
    let triple = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(triple)
}

fn signed(manifest: &[u8], signature: &[u8], verifying: &VerifyingKey) -> Result<Release, String> {
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(unhex)
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or("the release signature is invalid")?;
    verifying
        .verify_strict(manifest, &signature)
        .map_err(|_| "the release was not signed with the release key")?;
    let release: Release = serde_json::from_slice(manifest)
        .map_err(|error| format!("the release manifest is invalid: {error}"))?;
    let hashed = unhex(&release.sha256).is_some_and(|hash| hash.len() == 32);
    if version(&release.version).is_none()
        || !hashed
        || release.size == 0
        || release.size > LARGEST_SETUP
    {
        return Err("the release manifest has invalid fields".into());
    }
    Ok(release)
}

enum Source {
    Site,
    Folder(PathBuf),
}

impl Source {
    fn get(
        &self,
        name: &str,
        of: Option<&str>,
        largest: u64,
        timeout_ms: i32,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::Folder(folder) => {
                let bytes = fs::read(folder.join(name))
                    .map_err(|error| format!("cannot read {name}: {error}"))?;
                if bytes.len() as u64 > largest {
                    Err(format!("{name} is too large"))
                } else {
                    Ok(bytes)
                }
            }
            Self::Site => {
                let path = match of {
                    Some(version) => format!("{RELEASES}/download/v{version}/{name}"),
                    None => format!("{RELEASES}/latest/download/{name}"),
                };
                match https_get(SITE, &path, largest as usize, timeout_ms)? {
                    (200, bytes) => Ok(bytes),
                    (status, _) => Err(format!("{name} was not served (HTTP {status})")),
                }
            }
        }
    }
}

fn fetch_from(
    source: &Source,
    verifying: &VerifyingKey,
    embedded_version: Option<&str>,
) -> Result<Option<Downloaded>, String> {
    let manifest = source.get("update.json", None, 4096, MANIFEST_TIMEOUT_MS)?;
    let signature = source.get("update.json.sig", None, 4096, MANIFEST_TIMEOUT_MS)?;
    let release = signed(&manifest, &signature, verifying)?;
    if let Some(current) = embedded_version
        && version(&release.version) <= version(current)
    {
        return Ok(None);
    }
    let expected = unhex(&release.sha256).expect("checked in signed()");
    let bytes = source.get(SETUP, Some(&release.version), release.size, DOWNLOAD_TIMEOUT_MS)?;
    if bytes.len() as u64 != release.size || Sha256::digest(&bytes).as_slice() != expected {
        return Err("the downloaded setup program did not match its signed hash".into());
    }
    let unpacked = Payload::unpack(&bytes)?
        .ok_or("the downloaded setup program carries no payload")?;
    if unpacked.version != release.version {
        return Err("the downloaded setup program's payload version mismatched its manifest".into());
    }
    Ok(Some(Downloaded {
        version: release.version,
        bytes,
    }))
}

/// Checks for a newer signed release of `ProtonnCord-Setup.exe`.
///
/// Returns `Ok(Some(_))` if the latest published release is strictly newer than
/// `embedded_version` (or if `embedded_version` is `None`, i.e., a thin bootstrapper),
/// `Ok(None)` if already at or ahead of the latest release, or `Err(_)` if offline
/// or verification fails.
pub fn fetch(embedded_version: Option<&str>) -> Result<Option<Downloaded>, String> {
    if std::env::var_os("PROTONCORD_OFFLINE").is_some() {
        return Ok(None);
    }
    let (source, verifying) = if let (Some(folder), Some(test_key)) = (
        std::env::var_os("PROTONCORD_UPDATE_FROM"),
        std::env::var("PROTONCORD_UPDATE_KEY").ok(),
    ) {
        let verifying = key(&test_key).ok_or("PROTONCORD_UPDATE_KEY is not a valid key")?;
        (Source::Folder(folder.into()), verifying)
    } else {
        let verifying = key(KEY).ok_or("built-in release key is invalid")?;
        (Source::Site, verifying)
    };
    fetch_from(&source, &verifying, embedded_version)
}

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: WinHTTP handle owned by this guard.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn last_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn https_get(
    host_name: &str,
    path: &str,
    max_response: usize,
    receive_timeout_ms: i32,
) -> Result<(u32, Vec<u8>), String> {
    // SAFETY: every pointer passed to WinHTTP is live for the call and handles are
    // closed via RAII `Handle`.
    unsafe {
        let agent = wide(AGENT);
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        if session.0.is_null() {
            return Err(last_error("cannot open WinHTTP session"));
        }
        let mut h2 = WINHTTP_PROTOCOL_FLAG_HTTP2;
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
            (&raw mut h2).cast(),
            size_of::<u32>() as u32,
        );
        let host = wide(host_name);
        let connection = Handle(WinHttpConnect(session.0, host.as_ptr(), 443, 0));
        if connection.0.is_null() {
            return Err(last_error("cannot connect to GitHub"));
        }
        let (verb, object) = (wide("GET"), wide(path));
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            object.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(last_error("cannot open HTTP request"));
        }
        let connect_ms = receive_timeout_ms.min(5_000);
        if WinHttpSetTimeouts(
            request.0,
            connect_ms,
            connect_ms,
            receive_timeout_ms,
            receive_timeout_ms,
        ) == 0
        {
            return Err(last_error("cannot set HTTP timeouts"));
        }
        // WinHTTP follows HTTPS->HTTPS redirects (needed for GitHub Releases CDN)
        // and refuses HTTPS->HTTP downgrades.
        let mut off = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        if WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&raw mut off).cast(),
            size_of::<u32>() as u32,
        ) == 0
        {
            return Err(last_error("cannot disable cookies and auth"));
        }
        if WinHttpSendRequest(request.0, null(), 0, null_mut(), 0, 0, 0) == 0 {
            return Err(last_error("cannot send HTTP request"));
        }
        if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(last_error("no HTTP response"));
        }
        let mut status = 0u32;
        let mut status_len = size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut status_len,
            null_mut(),
        ) == 0
        {
            return Err(last_error("cannot read HTTP status"));
        }
        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err(last_error("cannot query response bytes"));
            }
            if available == 0 {
                break;
            }
            let remaining = max_response
                .checked_sub(body.len())
                .ok_or("response exceeded size limit")?;
            if remaining == 0 {
                return Err("response exceeded size limit".into());
            }
            let to_read = (available as usize).min(remaining).min(64 * 1024);
            let start = body.len();
            body.resize(start + to_read, 0);
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr().cast(),
                to_read as u32,
                &mut read,
            ) == 0
            {
                return Err(last_error("cannot read response bytes"));
            }
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok((status, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn make_release(folder: &std::path::Path, ver: &str, key: &SigningKey) -> Vec<u8> {
        let payload = Payload {
            version: ver.into(),
            files: vec![("runtime/host.dll".into(), b"dll".to_vec())],
        };
        let mut setup = b"MZstub".to_vec();
        setup.extend(payload.pack().unwrap());
        let manifest = format!(
            "{{\"version\":\"{ver}\",\"size\":{},\"sha256\":\"{}\"}}",
            setup.len(),
            hex(&Sha256::digest(&setup))
        );
        let sig = hex(&key.sign(manifest.as_bytes()).to_bytes());
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("update.json"), manifest).unwrap();
        fs::write(folder.join("update.json.sig"), sig).unwrap();
        fs::write(folder.join(SETUP), &setup).unwrap();
        setup
    }

    #[test]
    fn built_in_release_key_parses() {
        assert!(key(KEY).is_some());
    }

    #[test]
    fn fetches_newer_signed_release_and_skips_same_or_older() {
        let dir = std::env::temp_dir().join(format!("pc-latest-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let verifying = signing.verifying_key();
        let expected = make_release(&dir, "0.4.0", &signing);
        let source = Source::Folder(dir.clone());

        // Older embedded version -> downloads newer 0.4.0.
        let newer = fetch_from(&source, &verifying, Some("0.3.0")).unwrap().unwrap();
        assert_eq!(newer.version, "0.4.0");
        assert_eq!(newer.bytes, expected);

        // Thin bootstrapper (no embedded payload) -> downloads latest 0.4.0.
        let thin = fetch_from(&source, &verifying, None).unwrap().unwrap();
        assert_eq!(thin.version, "0.4.0");

        // Same or newer embedded version -> skips download.
        assert!(fetch_from(&source, &verifying, Some("0.4.0")).unwrap().is_none());
        assert!(fetch_from(&source, &verifying, Some("0.5.0")).unwrap().is_none());

        // Wrong signing key -> rejected.
        let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key();
        assert!(fetch_from(&source, &other, Some("0.3.0")).is_err());

        // Tampered setup bytes -> rejected.
        let mut tampered = expected.clone();
        tampered[0] ^= 0xff;
        fs::write(dir.join(SETUP), &tampered).unwrap();
        assert!(fetch_from(&source, &verifying, Some("0.3.0")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
