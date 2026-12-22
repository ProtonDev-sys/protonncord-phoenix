//! `release-key` and `release`: what a published version is made of.
//!
//! An installed ProtonnCord updates itself from the repository's latest
//! release, and installs only what was signed with the release key: the
//! host is built with the public half (`release.pub`, in the repository)
//! and the private half stays on the publisher's PC, outside it.

use crate::{
    files::{self, Result},
    install,
};
use ed25519_dalek::{Signer, SigningKey};
use protoncord_installer::install as installer;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

/// The private key: in the user's profile, never in the repository.
fn private_path() -> Result<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is not set")?;
    Ok(PathBuf::from(profile).join(".protonncord").join("release.key"))
}

fn public_path() -> PathBuf {
    files::root().join("release.pub")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    (text.len() % 2 == 0 && text.is_ascii())
        .then(|| (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok()).collect())
        .flatten()
}

fn random() -> Result<[u8; 32]> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        // RtlGenRandom, by the name it is exported under.
        fn SystemFunction036(buffer: *mut u8, length: u32) -> u8;
    }
    let mut bytes = [0u8; 32];
    // SAFETY: the buffer is writable for the length given.
    if unsafe { SystemFunction036(bytes.as_mut_ptr(), bytes.len() as u32) } == 0 {
        return Err("Windows gave no random bytes".into());
    }
    Ok(bytes)
}

fn private_key() -> Result<SigningKey> {
    let path = private_path()?;
    let text = fs::read_to_string(&path)
        .map_err(|_| format!("there is no release key at {}. Make one with cargo xtask release-key.", path.display()))?;
    let bytes: [u8; 32] = unhex(&text)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("{} does not hold a release key", path.display()))?;
    Ok(SigningKey::from_bytes(&bytes))
}

/// Makes the release key if there is none, and writes its public half
/// where the host is built from. A key that exists is never replaced:
/// installed copies trust only the one they were built with.
pub fn key() -> Result {
    let path = private_path()?;
    let key = if path.is_file() {
        private_key()?
    } else {
        let key = SigningKey::from_bytes(&random()?);
        fs::create_dir_all(path.parent().expect("a folder")).map_err(|error| error.to_string())?;
        fs::write(&path, hex(&key.to_bytes())).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        println!("Made a release key: {}", path.display());
        println!("Keep a copy of it somewhere safe. Without it no update can be published to installed copies.");
        key
    };
    let public = hex(key.verifying_key().as_bytes());
    if fs::read_to_string(public_path()).ok().as_deref().map(str::trim) != Some(public.as_str()) {
        fs::write(public_path(), format!("{public}\n")).map_err(|error| error.to_string())?;
        println!("Wrote its public half to {}", public_path().display());
    }
    println!("Release key: {public}");
    Ok(())
}

/// Makes what a release publishes, in `target\dist`: the setup program,
/// `update.json` saying which version it is and what it must hash to, and
/// `update.json.sig`, the release key's signature of that file.
pub fn release() -> Result {
    let key = private_key()?;
    let public = fs::read_to_string(public_path()).unwrap_or_default();
    if unhex(&public).as_deref() != Some(key.verifying_key().as_bytes()) {
        return Err(format!(
            "{} is not the public half of the release key: installed copies would refuse this release",
            public_path().display()
        ));
    }
    let setup = install::package()?;
    let bytes = fs::read(&setup).map_err(|error| error.to_string())?;
    let version = install::version();
    let manifest =
        format!("{{\"version\":\"{version}\",\"size\":{},\"sha256\":\"{}\"}}\n", bytes.len(), hex(&Sha256::digest(&bytes)));
    let signature = format!("{}\n", hex(&key.sign(manifest.as_bytes()).to_bytes()));
    // Use the consumer's exact validation rules, including the setup size
    // limit, before a build can be published by the scheduled task.
    let verifying = protoncord_update::key(protoncord_update::KEY).ok_or("invalid built-in release key")?;
    let release = protoncord_update::signed(manifest.as_bytes(), signature.as_bytes(), &verifying)?;
    if !release.matches(&bytes) {
        return Err("packaged installer disagrees with the signed manifest".into());
    }
    let dist = setup.parent().expect("a folder");
    fs::write(dist.join("update.json"), &manifest).map_err(|error| error.to_string())?;
    fs::write(dist.join("update.json.sig"), &signature).map_err(|error| error.to_string())?;
    println!("Signed update.json for {version}. Publish all three files as release v{version}:");
    println!(
        "  gh release create v{version} \"{}\" \"{}\" \"{}\" --title \"ProtonnCord {version}\" --notes \"\"",
        setup.display(),
        dist.join("update.json").display(),
        dist.join("update.json.sig").display()
    );
    Ok(())
}

/// A release in `folder` for a test of updating: `update.json` for
/// `version`, signed with a key that is the test's own, and `setup` as the
/// setup program. Returns the key's public half, which the test's Phoenix
/// is told to trust instead of the release key.
pub fn for_a_test(folder: &std::path::Path, version: &str, setup: &[u8]) -> Result<String> {
    let key = SigningKey::from_bytes(&random()?);
    let manifest = format!("{{\"version\":\"{version}\",\"size\":{},\"sha256\":\"{}\"}}", setup.len(), hex(&Sha256::digest(setup)));
    fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    for (name, bytes) in [
        ("update.json", manifest.as_bytes().to_vec()),
        ("update.json.sig", hex(&key.sign(manifest.as_bytes()).to_bytes()).into_bytes()),
        (installer::SETUP, setup.to_vec()),
    ] {
        fs::write(folder.join(name), bytes).map_err(|error| error.to_string())?;
    }
    Ok(hex(key.verifying_key().as_bytes()))
}
