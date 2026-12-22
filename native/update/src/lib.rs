//! Release format shared by the downloader, installer and launcher.
use ed25519_dalek::Signature;
pub use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

pub const KEY: &str = include_str!("../../../release.pub");
pub const LARGEST_SETUP: u64 = 64 << 20;

/// What `update.json` says of a release.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub version: String,
    /// The setup program's length and SHA-256.
    pub size: u64,
    sha256: String,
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

pub fn key(text: &str) -> Option<VerifyingKey> {
    VerifyingKey::from_bytes(&unhex(text)?.try_into().ok()?).ok()
}

/// A version as three numbers. Anything else is no version: it could not
/// be compared, and its text goes into a file's name.
pub fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.').map(|part| {
        (!part.is_empty() && part.len() <= 6 && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    });
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// The release `manifest` describes, if `signature` is the key's of
/// exactly those bytes.
pub fn signed(manifest: &[u8], signature: &[u8], key: &VerifyingKey) -> Result<Release, String> {
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(unhex)
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or("the release's signature is not one")?;
    key.verify_strict(manifest, &signature)
        .map_err(|_| "the release was not signed with the release key")?;
    let release: Release =
        serde_json::from_slice(manifest).map_err(|error| format!("the release is not described as one is: {error}"))?;
    let hashed = release.sha256.len() == 64 && release.sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
    if version(&release.version).is_none() || !hashed || release.size == 0 || release.size > LARGEST_SETUP {
        return Err("the release is not described as one is".into());
    }
    Ok(release)
}

impl Release {
    pub fn matches(&self, bytes: &[u8]) -> bool {
        bytes.len() as u64 == self.size && self.matches_hash(&Sha256::digest(bytes))
    }

    fn matches_hash(&self, hash: &[u8]) -> bool {
        unhex(&self.sha256).as_deref() == Some(hash)
    }

    /// Return the open file so the caller can keep it read-only through
    /// process creation. Avoid a setup-sized allocation on the launch path.
    pub fn verified_file(&self, path: &Path) -> std::io::Result<File> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // FILE_SHARE_READ only
        }
        let mut file = options.open(path)?;
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "installer does not match the signed release",
            )
        };
        if file.metadata()?.len() != self.size {
            return Err(invalid());
        }
        let mut buffer = vec![0; 64 * 1024];
        let mut hash = Sha256::new();
        let mut total = 0;
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > self.size {
                return Err(invalid());
            }
            hash.update(&buffer[..n]);
        }
        if total != self.size || !self.matches_hash(&hash.finalize()) {
            return Err(invalid());
        }
        Ok(file)
    }
}

pub fn staged_name(release: &str) -> String {
    format!("ProtonnCord-Setup-{release}.exe")
}

/// Preserve installer and version for older launchers. New launchers
/// derive both from the original signed bytes before opening any file.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    pub installer: String,
    pub version: String,
    pub manifest: String,
    pub signature: String,
}

impl Ready {
    pub fn new(manifest: Vec<u8>, signature: Vec<u8>, key: &VerifyingKey) -> Result<(Self, Release), String> {
        let release = signed(&manifest, &signature, key)?;
        let ready = Self {
            installer: staged_name(&release.version),
            version: release.version.clone(),
            manifest: String::from_utf8(manifest).map_err(|e| e.to_string())?,
            signature: String::from_utf8(signature).map_err(|e| e.to_string())?,
        };
        Ok((ready, release))
    }

    pub fn read(path: &Path, key: &VerifyingKey) -> Result<Release, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(32769).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        if bytes.len() > 32768 {
            return Err("oversized update marker".into());
        }
        let marker: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let release = signed(marker.manifest.as_bytes(), marker.signature.as_bytes(), key)?;
        if marker.installer != staged_name(&release.version) || marker.version != release.version {
            return Err("inconsistent update marker".into());
        }
        Ok(release)
    }
}

/// Only use this unverified hint to select a numeric release URL. A
/// publication racing a check cannot mix the latest tag's two assets.
pub fn signature_version(manifest: &[u8]) -> Option<String> {
    let release: Release = serde_json::from_slice(manifest).ok()?;
    version(&release.version)?;
    Some(release.version)
}

/// Held while an update is staged or installed, never while one is fetched.
/// A second launcher waits for an install as long as one may take, not for
/// ever: Discord starts without it.
pub fn update_lock(folder: &Path) -> std::io::Result<File> {
    lock(&folder.join("update.lock"), std::time::Duration::from_secs(125))
}

/// The file at `path`, made if need be, locked until it is closed. An error
/// of kind `TimedOut` when another process keeps it for longer than `limit`.
pub fn lock(path: &Path, limit: std::time::Duration) -> std::io::Result<File> {
    let file = File::options().create(true).truncate(false).read(true).write(true).open(path)?;
    wait_for_lock(file, limit)
}

fn wait_for_lock(lock: File, limit: std::time::Duration) -> std::io::Result<File> {
    use std::{
        fs::TryLockError,
        io,
        time::{Duration, Instant},
    };
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) => {
                let left = limit.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "update lock timed out"));
                }
                std::thread::sleep(left.min(Duration::from_millis(50)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_contention_is_bounded_and_a_later_attempt_can_succeed() {
        let path = std::env::temp_dir().join(format!("protoncord-update-lock-{}", std::process::id()));
        let first = File::create(&path).unwrap();
        first.lock().unwrap();
        let attempt = || wait_for_lock(File::open(&path).unwrap(), std::time::Duration::ZERO);
        assert_eq!(attempt().unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        drop(first);
        drop(attempt().unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_unverified_manifest_can_only_select_a_numeric_signature_tag() {
        let hint = |tag: &str| {
            signature_version(
                serde_json::json!({"version":tag,"size":1,"sha256":"x"})
                    .to_string()
                    .as_bytes(),
            )
        };
        assert_eq!(hint("1.2.3").as_deref(), Some("1.2.3"));
        for bad in ["../v1.2.3", "1.2.3/name", "1.2.3?other", "1.2.-1"] {
            assert_eq!(hint(bad), None);
        }
    }
}
