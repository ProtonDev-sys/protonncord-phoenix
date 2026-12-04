//! A read-only WebAuthn assertion for an existing old-client vault. The host
//! asks the security key; what it answers is checked here against the key
//! the old vault recorded, so a wrong answer unlocks nothing.

use protoncord_phoenix_api::{Devices, SecurityKeyRequest};
use protonncord_pcem as pcem;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use sha2::{Digest, Sha256};
use spki::SubjectPublicKeyInfoRef;
use std::time::Duration;
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "Windows WebAuthn cannot unlock this security key";
const MISMATCH: &str = "The security key assertion did not match the old vault";
/// The old client served its vault page from here.
const RELYING_PARTY: &str = "localhost";

pub fn read_secret(
    devices: Devices,
    credential: &[u8],
    spki: &[u8],
    algorithm: i32,
    prf_salt: Option<[u8; 32]>,
    root: &str,
) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    let spki = SubjectPublicKeyInfoRef::try_from(spki).map_err(|_| MISMATCH)?;
    let public_key = spki.subject_public_key.as_bytes().ok_or(MISMATCH)?;
    let verifier: &dyn signature::VerificationAlgorithm = match algorithm {
        -8 => &signature::ED25519,
        -7 => &signature::ECDSA_P256_SHA256_ASN1,
        -257 => &signature::RSA_PKCS1_2048_8192_SHA256,
        _ => return Err(MISMATCH),
    };
    let mut challenge = [0; 32];
    SystemRandom::new()
        .fill(&mut challenge)
        .map_err(|_| UNAVAILABLE)?;
    let json = serde_json::json!({
        "type": "webauthn.get",
        "challenge": pcem::encode(challenge),
        "origin": "http://localhost",
        "crossOrigin": false
    })
    .to_string();
    // The host leaves WebAuthn's standard PRF salt domain separation on.
    let answer = devices
        .security_key(&SecurityKeyRequest {
            relying_party: RELYING_PARTY,
            client_data: &json,
            credential,
            hmac_salt: prf_salt.as_ref(),
            // A key that plugs in, with the user's PIN or fingerprint.
            attachment: 2,
            user_verification: 1,
            timeout: Duration::from_secs(120),
        })
        .map_err(|_| UNAVAILABLE)?;
    let auth = answer.authenticator_data.as_slice();
    if answer.credential != credential
        || !(37..=4096).contains(&auth.len())
        || !(32..=1024).contains(&answer.signature.len())
        || auth[..32] != Sha256::digest(RELYING_PARTY.as_bytes())[..]
        || auth[32] & 5 != 5
    {
        return Err(MISMATCH);
    }
    let signed = [auth, &Sha256::digest(json.as_bytes())].concat();
    signature::UnparsedPublicKey::new(verifier, public_key)
        .verify(&signed, &answer.signature)
        .map_err(|_| MISMATCH)?;
    secret(&answer.secret, prf_salt.is_some(), root)
}

/// The vault's seed from what the key kept: the PRF's output itself, or the
/// large blob the old client wrote for this vault.
fn secret(kept: &[u8], prf: bool, root: &str) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    if prf {
        return <[u8; 32]>::try_from(kept).map(Zeroizing::new).map_err(|_| UNAVAILABLE);
    }
    let blob: &[u8; 70] = kept.try_into().map_err(|_| UNAVAILABLE)?;
    let expected = pcem::decode_fixed::<32>(root).map_err(|_| MISMATCH)?;
    if &blob[..6] == b"PCVLB1" && blob[6..38] == expected {
        Ok(Zeroizing::new(blob[38..].try_into().expect("32-byte large blob seed")))
    } else {
        Err(MISMATCH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_vaults_blob_or_a_whole_prf_output_is_a_seed() {
        let root = pcem::encode([7u8; 32]);
        let mut blob = b"PCVLB1".to_vec();
        blob.extend([7u8; 32]);
        blob.extend([9u8; 32]);
        assert_eq!(*secret(&blob, false, &root).unwrap(), [9u8; 32]);
        blob[6] ^= 1;
        assert_eq!(secret(&blob, false, &root).err(), Some(MISMATCH));
        assert_eq!(secret(&blob[..69], false, &root).err(), Some(UNAVAILABLE));
        assert_eq!(*secret(&[3u8; 32], true, &root).unwrap(), [3u8; 32]);
        assert_eq!(secret(&[3u8; 31], true, &root).err(), Some(UNAVAILABLE));
    }
}
