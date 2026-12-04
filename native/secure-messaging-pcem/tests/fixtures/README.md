# Regenerate the PCEM fixtures

`ts-vectors.json` contains synthetic identities and messages produced in the old ProtonnCord checkout. The seed bytes are public fixtures. Use the old checkout's installed `tsx` to run this fixture generator. Copy the fenced source to a temporary file under its `scripts/` directory. Pass `generate <path-to-ts-vectors.json>` to regenerate the TypeScript vectors and `verify-rust <path-to-rust-vector.json>` to check Rust output with TypeScript.

`PCEM_RUST_VECTOR` can point to a separate output file when running `cargo xtask test` to capture a fresh Rust vector. The checked-in `rust-vector.json` passed the old client's verifier and decryptor.

```typescript
import assert from "node:assert/strict";
import { createHash, createPrivateKey, hkdfSync } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { Aes128Gcm, CipherSuite, DhkemX25519HkdfSha256, HkdfSha256 } from "@hpke/core";
import {
    createKeyAnnouncement, decryptMessage, encryptMessage, formatFingerprint, publicIdentity, verifyKeyAnnouncement,
} from "../src/equicordplugins/secureMessaging.desktop/crypto";
import {
    canonicalEncryptedEnvelope, envelopeHeader, serializeEncryptedEnvelope,
    type PrivateIdentity, type PublicIdentity, type UnsignedEncryptedEnvelope,
} from "../src/equicordplugins/secureMessaging.desktop/protocol";
import {
    deriveOneKeyBindingPublicKey, deriveOneKeyPrivateIdentity, oneKeyDeterministicProfileInput,
} from "../src/equicordplugins/secureMessaging.desktop/oneKeyVault";

const channel = "1250000000000000001";
const aliceId = "1250000000000000002";
const bobId = "1250000000000000003";
const time = 1_780_000_000_000;
const plaintext = "PCEM text — Olá 🌍\n<@" + bobId + ">";
const oneKey = Buffer.from(Array.from({ length: 32 }, (_, i) => i));
const bobRoot = Buffer.alloc(32, 0x42);
const suite = new CipherSuite({ kem: new DhkemX25519HkdfSha256(), kdf: new HkdfSha256(), aead: new Aes128Gcm() });
const encode = (bytes: ArrayBuffer | Uint8Array) => Buffer.from(new Uint8Array(bytes)).toString("base64url");

// The current encryptor issues v3 only. Issue v1/v2 with the old client's
// canonical serializer, header, and signature input for each version.
async function older(version: 1 | 2, identity: PrivateIdentity, publicKeys: PublicIdentity[]): Promise<string> {
    const base = {
        v: version, t: "m" as const,
        i: version === 1 ? "ea016acc-4da6-4746-a1d0-5a9048ec756f" : encode(crypto.getRandomValues(new Uint8Array(16))),
        c: channel, s: aliceId, d: time, q: version, k: publicKeys[0].fingerprint,
        r: publicKeys.map(key => ({ u: key.userId, e: "", x: "" })),
    };
    const header = envelopeHeader(base);
    const contentKey = crypto.getRandomValues(new Uint8Array(32));
    const nonce = crypto.getRandomValues(new Uint8Array(12));
    const r = await Promise.all(publicKeys.map(async peer => {
        const context = Buffer.concat([
            Buffer.from("ProtonnCord/SecureMessaging/v1/HPKE-wrap\0"),
            header,
            Buffer.from("\0" + peer.userId),
        ]);
        const recipientPublicKey = await suite.kem.deserializePublicKey(Buffer.from(peer.hpkePublicKey, "base64url"));
        const wrapped = await suite.seal({ recipientPublicKey, info: context }, contentKey, context);
        return { u: peer.userId, e: encode(wrapped.enc), x: encode(wrapped.ct) };
    }));
    const key = await crypto.subtle.importKey("raw", contentKey, "AES-GCM", false, ["encrypt"]);
    const x = encode(await crypto.subtle.encrypt(
        { name: "AES-GCM", iv: nonce, additionalData: header }, key, new TextEncoder().encode(plaintext),
    ));
    const unsigned: UnsignedEncryptedEnvelope = { ...base, r, n: encode(nonce), x };
    const signer = await crypto.subtle.importKey("pkcs8", Buffer.from(identity.signingPrivateKey, "base64url"), "Ed25519", false, ["sign"]);
    const z = encode(await crypto.subtle.sign("Ed25519", signer, canonicalEncryptedEnvelope(unsigned)));
    return serializeEncryptedEnvelope({ ...unsigned, z });
}

async function main() {
    const profileInput = oneKeyDeterministicProfileInput();
    const binding = deriveOneKeyBindingPublicKey(oneKey, Buffer.from(profileInput, "base64url"));
    const rootFingerprint = createHash("sha256")
        .update("ProtonnCord/SecureMessaging/security-key-vault-root/v1\0localhost\0-8\0")
        .update(Buffer.from(binding, "base64url")).digest("base64url");
    const vaultKey = Buffer.from(hkdfSync("sha256", oneKey, Buffer.from(rootFingerprint, "base64url"),
        "ProtonnCord/SecureMessaging/security-key-vault-onekey-key/v1", 32));
    const alice = deriveOneKeyPrivateIdentity(vaultKey, aliceId, time);
    const bob = deriveOneKeyPrivateIdentity(bobRoot, bobId, time);
    const pubAlice = await publicIdentity(alice, aliceId);
    const pubBob = await publicIdentity(bob, bobId);
    const decrypt = (content: string) => decryptMessage({
        channelId: channel, content, discordAuthorId: aliceId, identity: bob, localUserId: bobId, senderIdentity: pubAlice,
    });
    const [mode, output] = process.argv.slice(2);
    if (mode === "verify-rust") {
        const rust = JSON.parse(readFileSync(output, "utf8"));
        assert.deepEqual(await verifyKeyAnnouncement(rust.announcement, aliceId), pubAlice);
        const decrypted = await decrypt(rust.message);
        assert.equal(decrypted.plaintext, plaintext);
        assert.deepEqual(decrypted.envelope.m, [bobId]);
        assert.equal(decrypted.envelope.q, 4);
        console.log("TypeScript verified Rust PCEK1 and decrypted Rust PCEM3.");
        return;
    }
    assert.equal(mode, "generate");
    const message3 = await encryptMessage({
        channelId: channel, counter: 3, identity: alice, mentionedUserIds: [bobId],
        now: time, plaintext, recipients: [pubBob], senderUserId: aliceId,
    });
    const messages = [await older(1, alice, [pubAlice, pubBob]), await older(2, alice, [pubAlice, pubBob]), message3];
    for (const message of messages) assert.equal((await decrypt(message)).plaintext, plaintext);
    const fixture = {
        channel, aliceId, bobId, time, plaintext, alice, bob, pubAlice, pubBob,
        profileInput, binding, rootFingerprint, vaultKey: encode(vaultKey), oneKey: encode(oneKey),
        formatted: formatFingerprint(pubAlice.fingerprint),
        announcement: await createKeyAnnouncement(alice, aliceId), messages,
    };
    writeFileSync(output, JSON.stringify(fixture, null, 2) + "\n");
    console.log("Exported synthetic TypeScript PCEK1, PCEM1/2/3 and OneKey inputs.");
}

void main();
```
