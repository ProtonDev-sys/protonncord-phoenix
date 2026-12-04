//! Phoenix owns its DPAPI-sealed file and lock. The Electron vault and its
//! Local State files are read through the host, which hands over only the
//! files the user approved, and never written.

use crate::{onekey, state::State, webauthn};
use base64::{Engine, engine::general_purpose::STANDARD};
use protoncord_phoenix_api::{Desktop, Devices};
use protonncord_pcem as pcem;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
#[cfg(test)]
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
#[cfg(test)]
use {std::ptr, zeroize::Zeroize};
use zeroize::Zeroizing;

const MAX_VAULT: u64 = 16 * 1024 * 1024;
const MAX_LOCAL_STATE: u64 = 16 * 1024 * 1024;
const MAX_QUARANTINE: u64 = 8 * 1024 * 1024;
const STORE_MAGIC: &[u8] = b"PCEM-PHOENIX\x01";
const BAD_IMPORT: &str = "The old Secure Messaging vault could not be read";
const BAD_STATE: &str = "Phoenix Secure Messaging state could not be read";
pub(super) const VAULT_IN_USE: &str = "Another Secure Messaging instance has this vault open";
pub(super) const VAULT_UNAVAILABLE: &str = "Windows could not unlock this account’s Secure Messaging vault";
const WRITE_FAILED: &str = "Phoenix Secure Messaging state could not be saved";
const NO_VAULT: &str = "The old Secure Messaging vault was not found";
type Result<T> = std::result::Result<T, &'static str>;

/// How the old client's vault is reached from inside the sandbox.
pub struct Outside<'a> {
    /// A file's bytes if it is no larger than the limit, `None` when there
    /// is no such file.
    pub read: &'a dyn Fn(&Path, u64) -> std::result::Result<Option<Vec<u8>>, ()>,
    /// The security keys and OneKey, when the host offers them.
    pub devices: Option<Devices>,
    pub windows: Windows,
}

/// Windows' data protection for the user's account, which seals this
/// plugin's vault and the old client's keys. Windows refuses a program in
/// the sandbox, so the host asks it for the plugin.
#[derive(Clone, Copy)]
pub enum Windows {
    Host(Desktop),
    /// Windows asked directly, where the tests run.
    #[cfg(test)]
    Direct,
}

impl Windows {
    fn seal(self, data: &[u8], entropy: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        match self {
            Self::Host(desktop) => desktop.protect(data, entropy).ok().map(Zeroizing::new),
            #[cfg(test)]
            Self::Direct => dpapi(data, true, (!entropy.is_empty()).then_some(entropy)),
        }
    }

    fn open(self, sealed: &[u8], entropy: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        match self {
            Self::Host(desktop) => desktop.unprotect(sealed, entropy).ok().map(Zeroizing::new),
            #[cfg(test)]
            Self::Direct => dpapi(sealed, false, (!entropy.is_empty()).then_some(entropy)),
        }
    }
}

#[cfg(test)]
struct DpapiBuffer(CRYPT_INTEGER_BLOB);
#[cfg(test)]
impl Drop for DpapiBuffer {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            unsafe {
                std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                LocalFree(self.0.pbData.cast());
            }
        }
    }
}

#[cfg(test)]
fn dpapi(data: &[u8], protect: bool, entropy: Option<&[u8]>) -> Option<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().ok()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = DpapiBuffer(CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    });
    let entropy = entropy.map(|value| CRYPT_INTEGER_BLOB {
        cbData: value.len() as u32,
        pbData: value.as_ptr().cast_mut(),
    });
    let entropy = entropy.as_ref().map_or(ptr::null(), ptr::from_ref);
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        }
    };
    if ok == 0 || output.0.pbData.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) };
    Some(Zeroizing::new(bytes.to_vec()))
}

fn read(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(bytes))
}

pub struct Vault {
    path: PathBuf,
    entropy: String,
    windows: Windows,
    _lock: File,
}

impl Vault {
    pub fn open(root: &Path, user: &str, windows: Windows) -> Result<(Self, Option<State>)> {
        if !pcem::snowflake(user) {
            return Err(BAD_STATE);
        }
        let directory = root.join("pcem").join(user);
        fs::create_dir_all(&directory).map_err(|_| WRITE_FAILED)?;
        let directory = directory.canonicalize().map_err(|_| BAD_STATE)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join("lock"))
            .map_err(|_| BAD_STATE)?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => VAULT_IN_USE,
            fs::TryLockError::Error(_) => BAD_STATE,
        })?;
        let path = directory.join("state.bin");
        let entropy = format!("ProtonnCord/Phoenix/PCEM/state/v1/{user}");
        let state = Self::read_snapshot(&path, user, windows)?;
        Ok((
            Self {
                path,
                entropy,
                windows,
                _lock: lock,
            },
            state,
        ))
    }

    /// Read one atomically published version without taking the writer lock.
    pub(super) fn read_snapshot(path: &Path, user: &str, windows: Windows) -> Result<Option<State>> {
        let entropy = format!("ProtonnCord/Phoenix/PCEM/state/v1/{user}");
        read(path, MAX_VAULT)
            .map_err(|_| BAD_STATE)?
            .map(|sealed| {
                let plaintext = windows.open(&sealed, entropy.as_bytes()).ok_or(VAULT_UNAVAILABLE)?;
                let body = plaintext.strip_prefix(STORE_MAGIC).ok_or(BAD_STATE)?;
                let state: State = serde_json::from_slice(body).map_err(|_| BAD_STATE)?;
                state.validate(user).map_err(|_| BAD_STATE)?;
                Ok(state)
            })
            .transpose()
    }

    pub fn save(&self, state: &State) -> Result<()> {
        let body = Zeroizing::new(serde_json::to_vec(state).map_err(|_| WRITE_FAILED)?);
        let plaintext = Zeroizing::new([STORE_MAGIC, body.as_slice()].concat());
        let sealed = self.windows.seal(&plaintext, self.entropy.as_bytes()).ok_or(WRITE_FAILED)?;
        if sealed.len() as u64 > MAX_VAULT {
            return Err(WRITE_FAILED);
        }
        let temp = self
            .path
            .with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|_| WRITE_FAILED)?;
        let result = (|| {
            file.write_all(&sealed).map_err(|_| WRITE_FAILED)?;
            file.sync_all().map_err(|_| WRITE_FAILED)?;
            drop(file);
            let wide = |path: &Path| {
                path.as_os_str()
                    .encode_wide()
                    .chain([0])
                    .collect::<Vec<_>>()
            };
            if unsafe {
                MoveFileExW(
                    wide(&temp).as_ptr(),
                    wide(&self.path).as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(WRITE_FAILED);
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

#[derive(Deserialize)]
struct LegacyVault {
    version: u8,
    accounts: BTreeMap<String, State>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    algorithm: i32,
    credential_id: String,
    #[serde(default = "prf_provider")]
    provider: String,
    prf_salt: Option<String>,
    public_key_spki: String,
    root_fingerprint: String,
}

fn prf_provider() -> String {
    "prf".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HardwareVault {
    version: u8,
    mode: String,
    nonce: String,
    ciphertext: String,
    tag: String,
    profile: Profile,
    root_fingerprint: String,
}

#[derive(Deserialize)]
struct StoredKind<'a> {
    mode: Option<&'a str>,
}

impl HardwareVault {
    fn unlock(self, devices: Option<Devices>) -> Result<Zeroizing<Vec<u8>>> {
        let devices = devices.ok_or("Secure Messaging is not allowed to use security keys")?;
        let profile = self.profile;
        let spki = pcem::decode(&profile.public_key_spki).map_err(|_| BAD_IMPORT)?;
        let credential = pcem::decode(&profile.credential_id).map_err(|_| BAD_IMPORT)?;
        if self.version != 2
            || self.mode != "security_key"
            || self.root_fingerprint != profile.root_fingerprint
            || !matches!(profile.algorithm, -8 | -7 | -257)
            || !(32..=1024).contains(&spki.len())
            || pcem::vault_root_fingerprint(profile.algorithm, &spki) != self.root_fingerprint
        {
            return Err(BAD_IMPORT);
        }
        let key = match profile.provider.as_str() {
            "onekey"
                if profile.algorithm == -8
                    && credential == pcem::onekey_profile_input()
                    && profile.prf_salt.is_none() =>
            {
                let secret = onekey::cipher(devices, &pcem::onekey_profile_input())?;
                let (binding, root, key) = pcem::onekey_vault_key(&secret);
                if binding != profile.public_key_spki || root != self.root_fingerprint {
                    return Err("This OneKey does not match the old vault");
                }
                key
            }
            "prf" | "large_blob" if (16..=1024).contains(&credential.len()) => {
                let salt = match (profile.provider.as_str(), profile.prf_salt) {
                    ("prf", Some(salt)) => {
                        Some(pcem::decode_fixed::<32>(&salt).map_err(|_| BAD_IMPORT)?)
                    }
                    ("large_blob", None) => None,
                    _ => return Err(BAD_IMPORT),
                };
                let secret = webauthn::read_secret(
                    devices,
                    &credential,
                    &spki,
                    profile.algorithm,
                    salt,
                    &self.root_fingerprint,
                )?;
                pcem::derive_vault_key(&secret, &self.root_fingerprint, &profile.provider)
                    .map_err(|_| BAD_IMPORT)?
            }
            _ => return Err(BAD_IMPORT),
        };
        let aad = serde_json::json!([
            "ProtonnCord/SecureMessaging/security-key-vault/v2",
            2,
            self.root_fingerprint
        ])
        .to_string();
        let mut ciphertext = pcem::decode(&self.ciphertext).map_err(|_| BAD_IMPORT)?;
        ciphertext.extend(pcem::decode_fixed::<16>(&self.tag).map_err(|_| BAD_IMPORT)?);
        pcem::aes_open(
            &*key,
            &pcem::decode_fixed(&self.nonce).map_err(|_| BAD_IMPORT)?,
            &ciphertext,
            aad.as_bytes(),
        )
        .map_err(|_| BAD_IMPORT)
    }
}

#[derive(Deserialize)]
struct LocalState {
    os_crypt: OsCrypt,
}

#[derive(Deserialize)]
struct OsCrypt {
    encrypted_key: String,
}

fn local_key(path: &Path, outside: &Outside<'_>) -> Option<Zeroizing<Vec<u8>>> {
    let bytes = Zeroizing::new((outside.read)(path, MAX_LOCAL_STATE).ok()??);
    let local: LocalState = serde_json::from_slice(&bytes).ok()?;
    let key = STANDARD.decode(local.os_crypt.encrypted_key).ok()?;
    let unwrapped = outside.windows.open(key.strip_prefix(b"DPAPI")?, b"")?;
    (unwrapped.len() == 32).then_some(unwrapped)
}

fn safe_storage(ciphertext: &[u8], local_key: Option<&[u8]>, windows: Windows) -> Option<Zeroizing<Vec<u8>>> {
    if let Some(body) = ciphertext.strip_prefix(b"v10") {
        let (nonce, sealed) = body.split_at_checked(12)?;
        return pcem::aes_open(local_key?, nonce.try_into().ok()?, sealed, b"").ok();
    }
    windows.open(ciphertext, b"")
}

#[derive(Deserialize)]
struct QuarantineEntry {
    pair: String,
    #[serde(rename = "detectedAt")]
    detected_at: u64,
}

#[derive(Deserialize)]
struct Quarantine {
    version: u8,
    #[serde(default)]
    pairs: Vec<String>,
    #[serde(default)]
    entries: Vec<QuarantineEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyVaultStatus {
    NotChecked,
    NotFound,
    ReadySoftware,
    NeedsHardware(String),
    Unreadable,
}

/// Where the old client may have kept its vault, the folder it was told to
/// use before its usual one, with the folders whose Local State may hold
/// the vault's key. Each begins with a variable the host fills in: the
/// plugin is not told where the user's folders are.
const OLD_VAULTS: [&str; 3] = [
    r"%PROTONN_CORD_USER_DATA_DIR%\secure-messaging",
    r"%EQUICORD_USER_DATA_DIR%\secure-messaging",
    r"%APPDATA%\ProtonnCord\secure-messaging",
];
const OLD_APPDATA: &str = "%APPDATA%";
const OLD_DISCORD_DATA: &str = "%DISCORD_USER_DATA_DIR%";

/// The first of the old client's folders that holds a vault.
fn old_vault(outside: &Outside<'_>) -> Option<&'static Path> {
    OLD_VAULTS
        .iter()
        .map(Path::new)
        .find(|folder| !matches!((outside.read)(&folder.join("vault.bin"), MAX_VAULT), Ok(None)))
}

fn unwrap_legacy_files(
    directory: &Path,
    appdata: &Path,
    discord_data: Option<&Path>,
    outside: &Outside<'_>,
) -> Result<(
    Vec<u8>,
    Option<Vec<u8>>,
    Zeroizing<Vec<u8>>,
    Option<Zeroizing<Vec<u8>>>,
)> {
    let ciphertext = (outside.read)(&directory.join("vault.bin"), MAX_VAULT)
        .map_err(|()| BAD_IMPORT)?
        .ok_or(NO_VAULT)?;
    let quarantine =
        (outside.read)(&directory.join("quarantine.bin"), MAX_QUARANTINE).map_err(|()| BAD_IMPORT)?;
    let needs_key = ciphertext.starts_with(b"v10")
        || quarantine
            .as_deref()
            .is_some_and(|bytes| bytes.starts_with(b"v10"));
    let (plaintext, journal) = if needs_key {
        let mut candidates: Vec<_> = discord_data.into_iter().map(Path::to_path_buf).collect();
        candidates.extend(
            [
                "discord",
                "discordcanary",
                "discordptb",
                "discorddevelopment",
                "ProtonnCord",
            ]
            .map(|name| appdata.join(name)),
        );
        let mut checked = BTreeSet::new();
        candidates
            .into_iter()
            .filter(|path| checked.insert(path.clone()))
            .find_map(|path| {
                let key = local_key(&path.join("Local State"), outside)?;
                let plaintext = safe_storage(&ciphertext, Some(&key), outside.windows)?;
                let journal = match &quarantine {
                    Some(bytes) => Some(safe_storage(bytes, Some(&key), outside.windows)?),
                    None => None,
                };
                Some((plaintext, journal))
            })
            .ok_or(BAD_IMPORT)?
    } else {
        let journal = match &quarantine {
            Some(bytes) => Some(safe_storage(bytes, None, outside.windows).ok_or(BAD_IMPORT)?),
            None => None,
        };
        (safe_storage(&ciphertext, None, outside.windows).ok_or(BAD_IMPORT)?, journal)
    };
    Ok((ciphertext, quarantine, plaintext, journal))
}

/// Inspects the old Electron ProtonnCord vault read-only to report whether
/// saved keys exist and whether they can be migrated automatically or require
/// hardware confirmation (OneKey / WebAuthn). Never logs or returns key material.
pub fn legacy_status(user: &str, outside: &Outside<'_>) -> LegacyVaultStatus {
    let Some(directory) = old_vault(outside) else {
        return LegacyVaultStatus::NotFound;
    };
    legacy_status_from(user, directory, Path::new(OLD_APPDATA), Some(Path::new(OLD_DISCORD_DATA)), outside)
}

fn legacy_status_from(
    user: &str,
    directory: &Path,
    appdata: &Path,
    discord_data: Option<&Path>,
    outside: &Outside<'_>,
) -> LegacyVaultStatus {
    let plaintext = match unwrap_legacy_files(directory, appdata, discord_data, outside) {
        Ok((_, _, plaintext, _)) => plaintext,
        Err(NO_VAULT) => return LegacyVaultStatus::NotFound,
        Err(_) => return LegacyVaultStatus::Unreadable,
    };
    let Ok(stored) = serde_json::from_slice::<StoredKind<'_>>(&plaintext) else {
        return LegacyVaultStatus::Unreadable;
    };
    match stored.mode {
        Some("security_key") => match serde_json::from_slice::<HardwareVault>(&plaintext) {
            Ok(hw) => LegacyVaultStatus::NeedsHardware(hw.profile.provider),
            Err(_) => LegacyVaultStatus::Unreadable,
        },
        None => match serde_json::from_slice::<LegacyVault>(&plaintext) {
            Ok(vault) if vault.version == 1 && vault.accounts.contains_key(user) => {
                LegacyVaultStatus::ReadySoftware
            }
            Ok(_) => LegacyVaultStatus::NotFound,
            Err(_) => LegacyVaultStatus::Unreadable,
        },
        _ => LegacyVaultStatus::Unreadable,
    }
}

pub fn import(user: &str, outside: &Outside<'_>) -> Result<State> {
    let directory = old_vault(outside).ok_or(NO_VAULT)?;
    import_from(user, directory, Path::new(OLD_APPDATA), Some(Path::new(OLD_DISCORD_DATA)), outside)
}

fn import_from(
    user: &str,
    directory: &Path,
    appdata: &Path,
    discord_data: Option<&Path>,
    outside: &Outside<'_>,
) -> Result<State> {
    let (ciphertext, quarantine, plaintext, journal) =
        unwrap_legacy_files(directory, appdata, discord_data, outside)?;

    let stored: StoredKind<'_> = serde_json::from_slice(&plaintext).map_err(|_| BAD_IMPORT)?;
    let mut vault: LegacyVault = match stored.mode {
        Some("security_key") => {
            let hardware: HardwareVault =
                serde_json::from_slice(&plaintext).map_err(|_| BAD_IMPORT)?;
            serde_json::from_slice(&hardware.unlock(outside.devices)?).map_err(|_| BAD_IMPORT)?
        }
        None => serde_json::from_slice(&plaintext).map_err(|_| BAD_IMPORT)?,
        _ => return Err(BAD_IMPORT),
    };
    if vault.version != 1 || vault.accounts.len() > 16 {
        return Err(BAD_IMPORT);
    }
    let mut state = vault
        .accounts
        .remove(user)
        .ok_or("The old vault has no identity for this Discord account")?;
    if let Some(journal) = journal {
        apply_quarantine(&mut state, user, &journal)?;
    }
    state.validate(user).map_err(|_| BAD_IMPORT)?;
    // The old client can rotate its vault or complete a quarantine write
    // while the hardware prompt is open. Confirm the read snapshot before
    // applying it, without locking or modifying either legacy file.
    if (outside.read)(&directory.join("vault.bin"), MAX_VAULT)
        .map_err(|()| BAD_IMPORT)?
        .as_deref()
        != Some(&ciphertext)
        || (outside.read)(&directory.join("quarantine.bin"), MAX_QUARANTINE).map_err(|()| BAD_IMPORT)?
            != quarantine
    {
        return Err("The old Secure Messaging vault changed during import. Retry the import");
    }
    Ok(state)
}

fn apply_quarantine(state: &mut State, user: &str, bytes: &[u8]) -> Result<()> {
    let journal: Quarantine = serde_json::from_slice(bytes).map_err(|_| BAD_IMPORT)?;
    let entries = match journal.version {
        1 if journal.entries.is_empty() => journal
            .pairs
            .into_iter()
            .map(|pair| QuarantineEntry {
                pair,
                detected_at: 0,
            })
            .collect(),
        2 if journal.pairs.is_empty() => journal.entries,
        _ => return Err(BAD_IMPORT),
    };
    if entries.len() > 32_000 {
        return Err(BAD_IMPORT);
    }
    for entry in entries {
        let (local, peer) = entry.pair.split_once(':').ok_or(BAD_IMPORT)?;
        if !pcem::snowflake(local)
            || !pcem::snowflake(peer)
            || local == peer
            || entry.detected_at > pcem::MAX_COUNTER
        {
            return Err(BAD_IMPORT);
        }
        if local == user
            && let Some(peer) = state.trusted_peers.get_mut(peer)
        {
            peer.key_changed = true;
            let detected_at = if pcem::timestamp(entry.detected_at) {
                entry.detected_at
            } else {
                pcem::now()
            };
            peer.key_changed_at = Some(
                peer.key_changed_at
                    .map_or(detected_at, |old| old.min(detected_at)),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_plugin_generations_keep_one_writer_and_recover_after_release() {
        let root = tempfile::tempdir().unwrap();
        let user = "100000000000000001";
        let (writer, _) = Vault::open(root.path(), user, Windows::Direct).unwrap();
        let state = State::new(pcem::Identity::generate(pcem::now()).unwrap());
        writer.save(&state).unwrap();
        let snapshot = Vault::read_snapshot(&writer.path, user, Windows::Direct).unwrap().unwrap();
        assert_eq!(snapshot.identity.public(user).unwrap().fingerprint,
                   state.identity.public(user).unwrap().fingerprint);
        assert!(matches!(Vault::open(root.path(), user, Windows::Direct), Err(VAULT_IN_USE)));
        let path = writer.path.clone();
        drop(writer);
        let (next, restored) = Vault::open(root.path(), user, Windows::Direct).unwrap();
        assert!(restored.is_some());
        drop(next);
        fs::write(path, b"damaged test state").unwrap();
        assert!(matches!(Vault::open(root.path(), user, Windows::Direct), Err(VAULT_UNAVAILABLE)));
    }
    use crate::state::Peer;
    use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};

    #[test]
    fn read_only_import_uses_matching_electron_key_and_quarantine() {
        let root = std::env::temp_dir().join(format!("pcem-import-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let result = std::panic::catch_unwind(|| {
            let user = "1250000000000000001";
            let peer = "1250000000000000002";
            let now = pcem::now();
            let mut state = State::new(pcem::Identity::generate(now).unwrap());
            let fingerprint = state.identity.public(user).unwrap().fingerprint;
            state.trusted_peers.insert(
                peer.into(),
                Peer {
                    identity: pcem::Identity::generate(now).unwrap().public(peer).unwrap(),
                    announced_at: now,
                    trusted_at: now,
                    key_changed: false,
                    key_changed_at: None,
                    published_at: None,
                },
            );
            let old = root.join("ProtonnCord/secure-messaging");
            let phoenix = root.join("phoenix");
            fs::create_dir_all(&old).unwrap();
            for (name, key) in [("discord", [6; 32]), ("discordcanary", [7; 32])] {
                let app = root.join(name);
                fs::create_dir(&app).unwrap();
                let bytes = [b"DPAPI".as_slice(), &dpapi(&key, true, None).unwrap()].concat();
                let json =
                    serde_json::json!({ "os_crypt": { "encrypted_key": STANDARD.encode(bytes) } });
                fs::write(app.join("Local State"), json.to_string()).unwrap();
            }
            let seal = |input: &[u8], nonce: [u8; 12]| {
                let sealer = Aes256Gcm::new_from_slice(&[7; 32]).unwrap();
                let sealed = sealer.encrypt(&nonce.into(), input).unwrap();
                [b"v10".as_slice(), &nonce, &sealed].concat()
            };
            let json = serde_json::json!({ "version": 1, "accounts": { (user): state } });
            let sealed = seal(json.to_string().as_bytes(), [9; 12]);
            fs::write(old.join("vault.bin"), &sealed).unwrap();
            let journal = serde_json::json!({ "version": 2, "entries": [{ "pair": format!("{user}:{peer}"), "detectedAt": now }] });
            let journal = seal(journal.to_string().as_bytes(), [10; 12]);
            fs::write(old.join("quarantine.bin"), &journal).unwrap();
            // The files as the host would hand them over, and as it would refuse them.
            let files = Outside { read: &|path, limit| read(path, limit).map_err(|_| ()), devices: None, windows: Windows::Direct };
            let refused = Outside { read: &|_, _| Err(()), devices: None, windows: Windows::Direct };
            let imported = import_from(user, &old, &root, None, &files).unwrap();
            assert_eq!(
                legacy_status_from(user, &old, &root, None, &files),
                LegacyVaultStatus::ReadySoftware
            );
            assert_eq!(
                legacy_status_from("1250000000000000099", &old, &root, None, &files),
                LegacyVaultStatus::NotFound
            );
            assert_eq!(
                legacy_status_from(user, &root.join("absent"), &root, None, &files),
                LegacyVaultStatus::NotFound
            );
            assert_eq!(
                legacy_status_from(user, &old, &root, None, &refused),
                LegacyVaultStatus::Unreadable
            );
            assert!(import_from(user, &old, &root, None, &refused).is_err());
            assert_eq!(
                imported.identity.public(user).unwrap().fingerprint,
                fingerprint
            );
            assert!(imported.trusted_peers[peer].key_changed);
            assert_eq!(imported.trusted_peers[peer].key_changed_at, Some(now));
            let (vault, saved) = Vault::open(&phoenix, user, Windows::Direct).unwrap();
            assert!(saved.is_none());
            assert!(Vault::open(&phoenix, user, Windows::Direct).is_err());
            vault.save(&imported).unwrap();
            drop(vault);
            let (_vault, restored) = Vault::open(&phoenix, user, Windows::Direct).unwrap();
            assert_eq!(
                restored.unwrap().identity.public(user).unwrap().fingerprint,
                fingerprint
            );
            assert_eq!(fs::read(old.join("vault.bin")).unwrap(), sealed);
            assert_eq!(fs::read(old.join("quarantine.bin")).unwrap(), journal);
            assert_eq!(fs::read_dir(&old).unwrap().count(), 2);
        });
        fs::remove_dir_all(root).unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

}
