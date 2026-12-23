//! ProtonnCord Secure Messaging wire protocol. Field order is part of the
//! signed encoding. The compact formats take their author and channel from
//! Discord, and authenticate both even though neither appears on the wire.

pub mod attachment;
pub mod forward;

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, aead::AesGcm128, kdf::HkdfSha256,
    kem::X25519HkdfSha256,
};
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

pub const ANNOUNCEMENT: &str = "PCEK1:";
pub const MESSAGE: &str = "PCEM3:";
const PREVIOUS: &str = "PCEM2:";
const LEGACY: &str = "PCEM1:";
pub const MAX_TEXT: usize = 2000;
pub const MAX_RECIPIENTS: usize = 24;
pub const MAX_COUNTER: u64 = (1 << 53) - 1;
const PKCS8: [u8; 16] = [
    0x30, 0x2e, 2, 1, 0, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 4, 0x22, 4, 0x20,
];
const SPKI: [u8; 12] = [0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0];
const FINGERPRINT: &[u8] = b"ProtonnCord/SecureMessaging/v1/fingerprint\0";
const HPKE_INFO: &[u8] = b"ProtonnCord/SecureMessaging/v1/HPKE-wrap\0";
type Dhkem = X25519HkdfSha256;
type HpkePublic = <Dhkem as Kem>::PublicKey;
type HpkePrivate = <Dhkem as Kem>::PrivateKey;
type HpkeEncapped = <Dhkem as Kem>::EncappedKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Format,
    Context,
    Authentication,
    NotRecipient,
    TooLong,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Format => "invalid PCEM fields or encoding",
            Self::Context => "PCEM author or conversation does not match",
            Self::Authentication => "PCEM authentication failed",
            Self::NotRecipient => "this account is not a PCEM recipient",
            Self::TooLong => "encrypted text exceeds Discord's 2,000-character limit",
        })
    }
}

impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;

pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode(value: &str) -> Result<Vec<u8>> {
    if value.is_empty() {
        return Err(Error::Format);
    }
    URL_SAFE_NO_PAD.decode(value).map_err(|_| Error::Format)
}

pub fn decode_fixed<const N: usize>(value: &str) -> Result<[u8; N]> {
    if value.len() != (N * 8).div_ceil(6) {
        return Err(Error::Format);
    }
    let mut bytes = [0; N];
    if URL_SAFE_NO_PAD.decode_slice(value, &mut bytes).ok() == Some(N) {
        Ok(bytes)
    } else {
        Err(Error::Format)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn timestamp(value: u64) -> bool {
    (1_700_000_000_000..=9_999_999_999_999).contains(&value)
}

pub fn snowflake(value: &str) -> bool {
    (17..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("PCEM wire values are JSON strings, integers and arrays")
}

fn parse<T: serde::de::DeserializeOwned>(body: &str) -> Result<T> {
    serde_json::from_str(body).map_err(|_| Error::Format)
}

/// Compatible with the private identity in Electron's vault.
#[derive(Clone, Deserialize, Serialize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Identity {
    pub created_at: u64,
    signing_private_key: String,
    signing_public_key: String,
    hpke_private_key: String,
    hpke_public_key: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicIdentity {
    pub user_id: String,
    pub signing_public_key: String,
    pub hpke_public_key: String,
    pub fingerprint: String,
}

impl Identity {
    fn from_seeds(created_at: u64, signing_seed: &[u8; 32], hpke_seed: &[u8; 32]) -> Result<Self> {
        if !timestamp(created_at) {
            return Err(Error::Format);
        }
        let signing = SigningKey::from_bytes(signing_seed);
        let hpke = HpkePrivate::from_bytes(hpke_seed).map_err(|_| Error::Format)?;
        let mut der = Zeroizing::new([0; 48]);
        der[..16].copy_from_slice(&PKCS8);
        der[16..].copy_from_slice(signing_seed);
        Ok(Self {
            created_at,
            signing_private_key: encode(&*der),
            signing_public_key: encode(signing.verifying_key().as_bytes()),
            hpke_private_key: encode(hpke_seed),
            hpke_public_key: encode(Dhkem::sk_to_pk(&hpke).to_bytes()),
        })
    }

    pub fn generate(created_at: u64) -> Result<Self> {
        let mut rng = StdRng::from_os_rng();
        let signing = Zeroizing::new(rng.random::<[u8; 32]>());
        let hpke = Zeroizing::new(rng.random::<[u8; 32]>());
        Self::from_seeds(created_at, &signing, &hpke)
    }

    pub fn from_onekey(root: &[u8; 32], user: &str, created_at: u64) -> Result<Self> {
        if !snowflake(user) {
            return Err(Error::Format);
        }
        let hkdf = Hkdf::<Sha256>::new(
            Some(b"ProtonnCord/SecureMessaging/OneKey/identity-root/v1"),
            root,
        );
        let mut signing = Zeroizing::new([0; 32]);
        let mut hpke = Zeroizing::new([0; 32]);
        for (algorithm, seed) in [("ed25519", &mut *signing), ("x25519", &mut *hpke)] {
            let info =
                format!("ProtonnCord/SecureMessaging/OneKey/discord-user/{algorithm}/v1\0{user}");
            hkdf.expand(info.as_bytes(), seed)
                .map_err(|_| Error::Format)?;
        }
        Self::from_seeds(created_at, &signing, &hpke)
    }

    fn signing(&self) -> Result<SigningKey> {
        let der = Zeroizing::new(decode_fixed::<48>(&self.signing_private_key)?);
        let seed = der.strip_prefix(&PKCS8).ok_or(Error::Format)?;
        Ok(SigningKey::from_bytes(
            seed.try_into().map_err(|_| Error::Format)?,
        ))
    }

    fn hpke(&self) -> Result<HpkePrivate> {
        let bytes = Zeroizing::new(decode_fixed::<32>(&self.hpke_private_key)?);
        HpkePrivate::from_bytes(&*bytes).map_err(|_| Error::Format)
    }

    pub fn validate(&self) -> Result<()> {
        if !timestamp(self.created_at)
            || self.signing()?.verifying_key().as_bytes()
                != &decode_fixed::<32>(&self.signing_public_key)?
            || Dhkem::sk_to_pk(&self.hpke()?).to_bytes().as_slice()
                != decode_fixed::<32>(&self.hpke_public_key)?
        {
            return Err(Error::Format);
        }
        Ok(())
    }

    pub fn public(&self, user: &str) -> Result<PublicIdentity> {
        PublicIdentity::new(user, &self.signing_public_key, &self.hpke_public_key)
    }

    /// The public key messages to this identity are sealed to.
    pub fn encryption_key(&self) -> &str {
        &self.hpke_public_key
    }
}

impl PublicIdentity {
    fn new(user: &str, signing: &str, hpke: &str) -> Result<Self> {
        if !snowflake(user) {
            return Err(Error::Format);
        }
        let signing_bytes = decode_fixed::<32>(signing)?;
        let encryption_bytes = decode_fixed::<32>(hpke)?;
        let mut hash = Sha256::new();
        for part in [
            FINGERPRINT,
            user.as_bytes(),
            b"\0",
            &signing_bytes,
            &encryption_bytes,
        ] {
            hash.update(part);
        }
        Ok(Self {
            user_id: user.to_owned(),
            signing_public_key: signing.to_owned(),
            hpke_public_key: hpke.to_owned(),
            fingerprint: encode(hash.finalize()),
        })
    }

    pub fn validate(&self) -> Result<()> {
        if Self::new(
            &self.user_id,
            &self.signing_public_key,
            &self.hpke_public_key,
        )?
        .fingerprint
            != self.fingerprint
        {
            return Err(Error::Authentication);
        }
        Ok(())
    }
}

pub fn display_fingerprint(value: &str) -> Result<String> {
    Ok(decode_fixed::<32>(value)?
        .chunks_exact(2)
        .map(|pair| format!("{:02X}{:02X}", pair[0], pair[1]))
        .collect::<Vec<_>>()
        .join(" "))
}

pub fn onekey_profile_input() -> [u8; 32] {
    Sha256::digest(b"ProtonnCord/SecureMessaging/OneKey/CKV/profile-input/v1").into()
}

pub fn onekey_vault_key(secret: &[u8; 32]) -> (String, String, Zeroizing<[u8; 32]>) {
    let mut seed = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(&onekey_profile_input()), secret)
        .expand(
            b"ProtonnCord/SecureMessaging/onekey-profile-binding/v1",
            &mut *seed,
        )
        .expect("32-byte HKDF expansion");
    let mut spki = SPKI.to_vec();
    spki.extend(SigningKey::from_bytes(&seed).verifying_key().as_bytes());
    let fingerprint = vault_root_fingerprint(-8, &spki);
    let key =
        derive_vault_key(secret, &fingerprint, "onekey").expect("valid derived OneKey profile");
    (encode(spki), fingerprint, key)
}

pub fn vault_root_fingerprint(algorithm: i32, spki: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"ProtonnCord/SecureMessaging/security-key-vault-root/v1\0");
    hash.update(format!("localhost\0{algorithm}\0"));
    hash.update(spki);
    encode(hash.finalize())
}

pub fn derive_vault_key(
    secret: &[u8; 32],
    fingerprint: &str,
    provider: &str,
) -> Result<Zeroizing<[u8; 32]>> {
    let info: &[u8] = match provider {
        "onekey" => b"ProtonnCord/SecureMessaging/security-key-vault-onekey-key/v1",
        "prf" => b"ProtonnCord/SecureMessaging/security-key-vault-key/v1",
        "large_blob" => b"ProtonnCord/SecureMessaging/security-key-vault-large-blob-key/v1",
        _ => return Err(Error::Format),
    };
    let salt = decode_fixed::<32>(fingerprint)?;
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(&salt), secret)
        .expand(info, &mut *key)
        .map_err(|_| Error::Format)?;
    Ok(key)
}

#[derive(Deserialize, Serialize)]
struct UnsignedAnnouncement {
    v: u8,
    t: String,
    u: String,
    d: u64,
    s: String,
    e: String,
}

#[derive(Deserialize, Serialize)]
struct Announcement {
    #[serde(flatten)]
    fields: UnsignedAnnouncement,
    z: String,
}

fn parse_announcement(text: &str) -> Result<Announcement> {
    let body = text.strip_prefix(ANNOUNCEMENT).ok_or(Error::Format)?;
    let announcement: Announcement = parse(body)?;
    let fields = &announcement.fields;
    if fields.v != 1
        || fields.t != "k"
        || !timestamp(fields.d)
        || !snowflake(&fields.u)
        || json(&announcement) != body
    {
        return Err(Error::Format);
    }
    decode_fixed::<32>(&fields.s)?;
    decode_fixed::<32>(&fields.e)?;
    decode_fixed::<64>(&announcement.z)?;
    Ok(announcement)
}

fn verify(signature: &str, key: &str, bytes: &[u8]) -> Result<()> {
    let key =
        VerifyingKey::from_bytes(&decode_fixed::<32>(key)?).map_err(|_| Error::Authentication)?;
    key.verify_strict(
        bytes,
        &Signature::from_bytes(&decode_fixed::<64>(signature)?),
    )
    .map_err(|_| Error::Authentication)
}

pub fn announce(identity: &Identity, user: &str) -> Result<String> {
    let public = identity.public(user)?;
    let fields = UnsignedAnnouncement {
        v: 1,
        t: "k".to_owned(),
        u: public.user_id,
        d: identity.created_at,
        s: public.signing_public_key,
        e: public.hpke_public_key,
    };
    let z = encode(
        identity
            .signing()?
            .sign(json(&fields).as_bytes())
            .to_bytes(),
    );
    Ok(format!(
        "{ANNOUNCEMENT}{}",
        json(&Announcement { fields, z })
    ))
}

pub fn verify_announcement(text: &str, author: &str) -> Result<(PublicIdentity, u64)> {
    let announcement = parse_announcement(text)?;
    let fields = &announcement.fields;
    if fields.u != author {
        return Err(Error::Context);
    }
    verify(&announcement.z, &fields.s, json(fields).as_bytes())?;
    Ok((PublicIdentity::new(author, &fields.s, &fields.e)?, fields.d))
}

#[derive(Deserialize, Serialize)]
struct Recipient {
    u: String,
    e: String,
    x: String,
}

impl From<(String, String, String)> for Recipient {
    fn from((u, e, x): (String, String, String)) -> Self {
        Self { u, e, x }
    }
}

#[derive(Deserialize, Serialize)]
struct HeaderFields {
    v: u8,
    t: String,
    i: String,
    c: String,
    s: String,
    d: u64,
    q: u64,
    k: String,
}

#[derive(Deserialize, Serialize)]
struct UnsignedEnvelope {
    #[serde(flatten)]
    fields: HeaderFields,
    r: Vec<Recipient>,
    #[serde(skip_serializing_if = "Option::is_none")]
    m: Option<Vec<String>>,
    n: String,
    x: String,
}

#[derive(Deserialize, Serialize)]
pub struct Envelope {
    #[serde(flatten)]
    body: UnsignedEnvelope,
    z: String,
}

type WrappedRecipients = Vec<(String, String, String)>;

impl Envelope {
    pub fn parse(text: &str, channel: &str, author: &str) -> Result<Self> {
        if text.len() > MAX_TEXT || !snowflake(channel) || !snowflake(author) {
            return Err(Error::Format);
        }
        let envelope: Self = if let Some(body) = text.strip_prefix(LEGACY) {
            parse(body)?
        } else {
            let (version, i, d, q, k, r, m, n, x, z) =
                if let Some(body) = text.strip_prefix(MESSAGE) {
                    let (i, d, q, k, r, mentions, n, x, z): (
                        _,
                        _,
                        _,
                        _,
                        WrappedRecipients,
                        Vec<String>,
                        _,
                        _,
                        _,
                    ) = parse(body)?;
                    let ids = mentions
                        .iter()
                        .map(|mention| {
                            mention
                                .strip_prefix("<@")
                                .and_then(|rest| rest.strip_suffix('>'))
                                .filter(|id| snowflake(id))
                                .map(str::to_owned)
                                .ok_or(Error::Format)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    (3, i, d, q, k, r, Some(ids), n, x, z)
                } else if let Some(body) = text.strip_prefix(PREVIOUS) {
                    let (i, d, q, k, r, n, x, z): (_, _, _, _, WrappedRecipients, _, _, _) =
                        parse(body)?;
                    (2, i, d, q, k, r, None, n, x, z)
                } else {
                    return Err(Error::Format);
                };
            Self {
                body: UnsignedEnvelope {
                    fields: HeaderFields {
                        v: version,
                        t: "m".into(),
                        i,
                        c: channel.into(),
                        s: author.into(),
                        d,
                        q,
                        k,
                    },
                    r: r.into_iter().map(Recipient::from).collect(),
                    m,
                    n,
                    x,
                },
                z,
            }
        };
        let f = &envelope.body.fields;
        if f.c != channel || f.s != author {
            return Err(Error::Context);
        }
        if !envelope.valid_fields() || envelope.wire() != text {
            return Err(Error::Format);
        }
        Ok(envelope)
    }

    pub fn id(&self) -> &str {
        &self.body.fields.i
    }
    pub fn fingerprint(&self) -> &str {
        &self.body.fields.k
    }
    pub fn counter(&self) -> u64 {
        self.body.fields.q
    }
    pub fn timestamp(&self) -> u64 {
        self.body.fields.d
    }
    /// The signed recipient list, excluding the sender's own copy. As
    /// with all envelope fields, authenticate before relying on this.
    pub fn recipient_ids(&self) -> impl Iterator<Item = &str> {
        self.body.r.iter()
            .map(|recipient| recipient.u.as_str())
            .filter(|id| *id != self.body.fields.s)
    }

    pub fn mentions(&self) -> &[String] {
        self.body.m.as_deref().unwrap_or_default()
    }

    /// Whether `sender` signed this envelope as `author`'s message in
    /// `channel`. A signature covers both, so an envelope is signed for one
    /// author in one conversation at most, whichever it was found under. The
    /// oldest format names its own on the wire: `parse` compares them.
    pub fn signed_in(&self, channel: &str, author: &str, sender: &PublicIdentity) -> bool {
        let f = &self.body.fields;
        sender.user_id == author
            && self.fingerprint() == sender.fingerprint
            && (f.v != 1 || (f.c == channel && f.s == author))
            && sender.validate().is_ok()
            && verify(&self.z, &sender.signing_public_key, self.body.signed_for(channel, author).as_bytes()).is_ok()
    }

    fn valid_fields(&self) -> bool {
        let f = &self.body.fields;
        let id_valid = match f.v {
            1 => f.i.len() == 36 && uuid::Uuid::parse_str(&f.i).is_ok(),
            2 | 3 => decode_fixed::<16>(&f.i).is_ok(),
            _ => false,
        };
        id_valid
            && f.t == "m"
            && timestamp(f.d)
            && (1..=MAX_COUNTER).contains(&f.q)
            && decode_fixed::<32>(&f.k).is_ok()
            && decode_fixed::<12>(&self.body.n).is_ok()
            && decode(&self.body.x).is_ok_and(|bytes| bytes.len() >= 17)
            && decode_fixed::<64>(&self.z).is_ok()
            && (1..=MAX_RECIPIENTS + 1).contains(&self.body.r.len())
            && self.body.r.windows(2).all(|pair| pair[0].u < pair[1].u)
            && self.body.r.iter().all(|r| {
                snowflake(&r.u)
                    && decode_fixed::<32>(&r.e).is_ok()
                    && decode_fixed::<48>(&r.x).is_ok()
            })
            && match &self.body.m {
                Some(mentions) => {
                    f.v == 3
                        && mentions.len() <= MAX_RECIPIENTS
                        && mentions.windows(2).all(|pair| pair[0] < pair[1])
                        && mentions
                            .iter()
                            .all(|id| self.body.r.iter().any(|r| &r.u == id))
                }
                None => f.v != 3,
            }
    }

    fn wire(&self) -> String {
        let b = &self.body;
        let f = &b.fields;
        match f.v {
            3 => {
                let mentions: Vec<_> = self
                    .mentions()
                    .iter()
                    .map(|id| format!("<@{id}>"))
                    .collect();
                format!(
                    "{MESSAGE}{}",
                    json(&(
                        &f.i,
                        f.d,
                        f.q,
                        &f.k,
                        b.wrapped(),
                        mentions,
                        &b.n,
                        &b.x,
                        &self.z
                    ))
                )
            }
            2 => format!(
                "{PREVIOUS}{}",
                json(&(&f.i, f.d, f.q, &f.k, b.wrapped(), &b.n, &b.x, &self.z))
            ),
            _ => format!("{LEGACY}{}", json(self)),
        }
    }

    pub fn decrypt(
        &self,
        identity: &Identity,
        local: &str,
        sender: &PublicIdentity,
    ) -> Result<String> {
        sender.validate()?;
        if self.body.fields.s != sender.user_id || self.fingerprint() != sender.fingerprint {
            return Err(Error::Context);
        }
        verify(
            &self.z,
            &sender.signing_public_key,
            self.body.signed().as_bytes(),
        )?;
        let recipient = self
            .body
            .r
            .iter()
            .find(|r| r.u == local)
            .ok_or(Error::NotRecipient)?;
        let header = self.body.header();
        let context = hpke_context(header.as_bytes(), local);
        let encapped = HpkeEncapped::from_bytes(&decode_fixed::<32>(&recipient.e)?)
            .map_err(|_| Error::Format)?;
        let mut receiver = hpke::setup_receiver::<AesGcm128, HkdfSha256, Dhkem>(
            &OpModeR::Base,
            &identity.hpke()?,
            &encapped,
            &context,
        )
        .map_err(|_| Error::Authentication)?;
        let key = Zeroizing::new(
            receiver
                .open(&decode_fixed::<48>(&recipient.x)?, &context)
                .map_err(|_| Error::Authentication)?,
        );
        let nonce = decode_fixed::<12>(&self.body.n)?;
        let plaintext = aes_open(&key, &nonce, &decode(&self.body.x)?, header.as_bytes())?;
        // TextDecoder in the old client consumes an initial UTF-8 BOM.
        let text = std::str::from_utf8(&plaintext).map_err(|_| Error::Format)?;
        Ok(text.strip_prefix('\u{feff}').unwrap_or(text).to_owned())
    }
}

impl UnsignedEnvelope {
    fn wrapped(&self) -> Vec<(&str, &str, &str)> {
        self.r
            .iter()
            .map(|r| (r.u.as_str(), r.e.as_str(), r.x.as_str()))
            .collect()
    }

    fn header(&self) -> String {
        let f = &self.fields;
        let ids: Vec<_> = self.r.iter().map(|r| &r.u).collect();
        match &self.m {
            Some(mentions) => json(&(MESSAGE, &f.i, &f.c, &f.s, f.d, f.q, &f.k, ids, mentions)),
            None if f.v == 2 => json(&(PREVIOUS, &f.i, &f.c, &f.s, f.d, f.q, &f.k, ids)),
            None => {
                #[derive(Serialize)]
                struct LegacyHeader<'a> {
                    #[serde(flatten)]
                    fields: &'a HeaderFields,
                    r: Vec<&'a String>,
                }
                json(&LegacyHeader { fields: f, r: ids })
            }
        }
    }

    fn signed(&self) -> String {
        self.signed_for(&self.fields.c, &self.fields.s)
    }

    /// What is signed for `author`'s message in `channel`.
    fn signed_for(&self, channel: &str, author: &str) -> String {
        let f = &self.fields;
        match &self.m {
            Some(mentions) => json(&(
                MESSAGE,
                &f.i,
                channel,
                author,
                f.d,
                f.q,
                &f.k,
                self.wrapped(),
                mentions,
                &self.n,
                &self.x,
            )),
            None if f.v == 2 => json(&(
                PREVIOUS,
                &f.i,
                channel,
                author,
                f.d,
                f.q,
                &f.k,
                self.wrapped(),
                &self.n,
                &self.x,
            )),
            None => json(self),
        }
    }
}

fn hpke_context(header: &[u8], recipient: &str) -> Vec<u8> {
    [HPKE_INFO, header, b"\0", recipient.as_bytes()].concat()
}

pub fn aes_open(
    key: &[u8],
    nonce: &[u8; 12],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| Error::Format)?
        .decrypt(
            &(*nonce).into(),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| Error::Authentication)
}

pub fn encrypt(
    identity: &Identity,
    sender: &str,
    channel: &str,
    recipients: &[PublicIdentity],
    plaintext: &str,
    mentions: &[String],
    timestamp_ms: u64,
    counter: u64,
) -> Result<String> {
    if plaintext.is_empty()
        || !snowflake(channel)
        || !timestamp(timestamp_ms)
        || recipients.len() > MAX_RECIPIENTS
        || !(1..=MAX_COUNTER).contains(&counter)
    {
        return Err(Error::Format);
    }
    if plaintext.encode_utf16().count() > MAX_TEXT {
        return Err(Error::TooLong);
    }
    let own = identity.public(sender)?;
    let mut selected = BTreeMap::from([(sender, &own)]);
    for recipient in recipients {
        recipient.validate()?;
        if selected
            .insert(&recipient.user_id, recipient)
            .is_some_and(|other| other != recipient)
        {
            return Err(Error::Context);
        }
    }
    let mut mentions = mentions.to_vec();
    mentions.sort_unstable();
    mentions.dedup();
    if mentions.len() > MAX_RECIPIENTS
        || mentions
            .iter()
            .any(|id| !selected.contains_key(id.as_str()))
    {
        return Err(Error::Context);
    }
    let mut rng = StdRng::from_os_rng();
    let mut body = UnsignedEnvelope {
        fields: HeaderFields {
            v: 3,
            t: "m".to_owned(),
            i: encode(rng.random::<[u8; 16]>()),
            c: channel.into(),
            s: sender.into(),
            d: timestamp_ms,
            q: counter,
            k: own.fingerprint.clone(),
        },
        r: selected
            .keys()
            .map(|id| Recipient {
                u: (*id).to_owned(),
                e: String::new(),
                x: String::new(),
            })
            .collect(),
        m: Some(mentions),
        n: String::new(),
        x: String::new(),
    };
    let header = body.header();
    let key = Zeroizing::new(rng.random::<[u8; 32]>());
    let nonce: [u8; 12] = rng.random();
    body.n = encode(nonce);
    body.x = encode(
        Aes256Gcm::new_from_slice(&*key)
            .map_err(|_| Error::Format)?
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: header.as_bytes(),
                },
            )
            .map_err(|_| Error::Authentication)?,
    );
    for (wrapped, recipient) in body.r.iter_mut().zip(selected.values()) {
        let public = HpkePublic::from_bytes(&decode_fixed::<32>(&recipient.hpke_public_key)?)
            .map_err(|_| Error::Format)?;
        let context = hpke_context(header.as_bytes(), &wrapped.u);
        let (encapped, mut sealer) = hpke::setup_sender::<AesGcm128, HkdfSha256, Dhkem, _>(
            &OpModeS::Base,
            &public,
            &context,
            &mut rng,
        )
        .map_err(|_| Error::Authentication)?;
        wrapped.e = encode(encapped.to_bytes());
        wrapped.x = encode(
            sealer
                .seal(&*key, &context)
                .map_err(|_| Error::Authentication)?,
        );
    }
    let z = encode(
        identity
            .signing()?
            .sign(body.signed().as_bytes())
            .to_bytes(),
    );
    let text = Envelope { body, z }.wire();
    if text.len() > MAX_TEXT {
        Err(Error::TooLong)
    } else {
        Ok(text)
    }
}

/// Syntactic validation for the host boundary. The plugin verifies signatures
/// with the trusted identity before decrypting any message.
pub fn is_wire(text: &str) -> bool {
    if text.len() > MAX_TEXT {
        return false;
    }
    if text.starts_with(ANNOUNCEMENT) {
        return parse_announcement(text).is_ok();
    }
    if let Some(body) = text.strip_prefix(LEGACY) {
        let Ok(envelope) = parse::<Envelope>(body) else {
            return false;
        };
        return Envelope::parse(text, &envelope.body.fields.c, &envelope.body.fields.s).is_ok();
    }
    // Compact syntax has no wire channel or author to validate.
    Envelope::parse(text, "10000000000000000", "10000000000000000").is_ok()
}
pub mod upload;
