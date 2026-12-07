//! Identities: base64url, the SPKI fingerprint that pins a key, the Mac ID, the self-signed
//! certificate each side presents, and kind 18's signature.
//!
//! Trust is the key itself: a P-256 key per host install and per device install, pinned as the
//! SHA-256 of its `SubjectPublicKeyInfo`. Names, dates and chains in certificates mean nothing.
//! Mirrors `Sources/StreamProtocol/RemoteIdentity.swift` and `SignedMacInfo` in `Remote.swift`.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use p256::ecdsa::signature::{Signer as _, Verifier as _};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A 32-byte SHA-256 SPKI fingerprint.
pub type Fingerprint = [u8; 32];

/// base64url without padding (RFC 4648 §5), as `Base64URL` writes it.
pub mod base64url {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;

    /// Encodes without padding.
    pub fn encode(bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(bytes)
    }

    /// Decodes canonical base64url only: no padding, no `+` or `/`, no impossible length, and no
    /// non-zero trailing bits (the text must be exactly what [`encode`] would write).
    pub fn decode(text: &str) -> Option<Vec<u8>> {
        if !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || text.len() % 4 == 1
        {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        (encode(&bytes) == text).then_some(bytes)
    }
}

/// Minimal DER writer for the few structures here (`DER` in RemoteIdentity.swift).
mod der {
    pub const EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]; // 1.2.840.10045.2.1
    pub const PRIME256V1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]; // 1.2.840.10045.3.1.7
    pub const ECDSA_WITH_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]; // 1.2.840.10045.4.3.2
    pub const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03]; // 2.5.4.3

    fn length(n: usize) -> Vec<u8> {
        if n < 0x80 {
            #[allow(clippy::cast_possible_truncation)]
            return vec![n as u8];
        }
        let bytes: Vec<u8> = n
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        #[allow(clippy::cast_possible_truncation)]
        let mut out = vec![0x80 | bytes.len() as u8];
        out.extend(bytes);
        out
    }

    pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend(length(content.len()));
        out.extend_from_slice(content);
        out
    }

    pub fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }

    pub fn set(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x31, &parts.concat())
    }

    pub fn oid(bytes: &[u8]) -> Vec<u8> {
        tlv(0x06, bytes)
    }

    pub fn bit_string(bytes: &[u8]) -> Vec<u8> {
        tlv(0x03, &[&[0x00], bytes].concat())
    }

    pub fn integer(raw: &[u8]) -> Vec<u8> {
        let mut b: Vec<u8> = if raw.is_empty() {
            vec![0]
        } else {
            raw.to_vec()
        };
        while b.len() > 1 && b[0] == 0 && b[1] & 0x80 == 0 {
            b.remove(0);
        }
        if b[0] & 0x80 != 0 {
            b.insert(0, 0);
        }
        tlv(0x02, &b)
    }
}

/// `SubjectPublicKeyInfo` for an uncompressed P-256 point (65 bytes, `04 ‖ X ‖ Y`): 91 bytes.
pub fn spki_der(point: &[u8; 65]) -> Vec<u8> {
    let algorithm = der::sequence(&[&der::oid(der::EC_PUBLIC_KEY), &der::oid(der::PRIME256V1)]);
    der::sequence(&[&algorithm, &der::bit_string(point)])
}

/// The pin: SHA-256 of [`spki_der`].
pub fn fingerprint_of_point(point: &[u8; 65]) -> Fingerprint {
    Sha256::digest(spki_der(point)).into()
}

/// The fingerprint of a DER `SubjectPublicKeyInfo`, if it holds a P-256 key (what a TLS verifier
/// sees in the peer's certificate). `None` for any other key type, which is never trusted.
pub fn fingerprint_of_spki(spki: &[u8]) -> Option<Fingerprint> {
    use p256::elliptic_curve::sec1::ToEncodedPoint as _;
    use p256::pkcs8::DecodePublicKey as _;
    let key = p256::PublicKey::from_public_key_der(spki).ok()?;
    let point: [u8; 65] = key.to_encoded_point(false).as_bytes().try_into().ok()?;
    Some(fingerprint_of_point(&point))
}

/// The fingerprint of the key in a DER X.509 certificate (what each side pins of the other's
/// leaf certificate), if the certificate parses and holds a P-256 key.
pub fn fingerprint_of_certificate(der: &[u8]) -> Option<Fingerprint> {
    use x509_cert::der::{Decode as _, Encode as _};
    let cert = x509_cert::Certificate::from_der(der).ok()?;
    let spki = cert.tbs_certificate.subject_public_key_info.to_der().ok()?;
    fingerprint_of_spki(&spki)
}

/// The Mac ID: Crockford base32 of the fingerprint's first 10 bytes, 16 characters
/// (`MacID.make`). The Linux host has one too: the device calls every host's ID a Mac ID.
pub mod mac_id {
    /// Crockford's alphabet (no I, L, O, U).
    pub const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

    /// The 16-character ID of `fingerprint`; empty if it has fewer than 10 bytes.
    pub fn make(fingerprint: &[u8]) -> String {
        let Some(bytes) = fingerprint.get(..10) else {
            return String::new();
        };
        let mut out = String::with_capacity(16);
        let (mut buffer, mut bits) = (0u32, 0u32);
        for &b in bytes {
            buffer = (buffer << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
            }
            buffer &= (1 << bits) - 1;
        }
        out
    }

    /// Whether `text` is 16 characters of the alphabet (upper case only).
    pub fn is_well_formed(text: &str) -> bool {
        text.len() == 16 && text.bytes().all(|b| ALPHABET.contains(&b))
    }
}

/// A host's or device's identity: its P-256 key and the fingerprint that pins it.
#[derive(Clone)]
pub struct Identity {
    key: SigningKey,
    point: [u8; 65],
    fingerprint: Fingerprint,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("mac_id", &self.mac_id())
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// A new random identity.
    pub fn generate() -> Identity {
        Identity::from_signing_key(SigningKey::random(&mut OsRng))
    }

    /// The identity for an existing key.
    pub fn from_signing_key(key: SigningKey) -> Identity {
        let encoded = VerifyingKey::from(&key).to_encoded_point(false);
        let point: [u8; 65] = encoded
            .as_bytes()
            .try_into()
            .expect("an uncompressed P-256 point is 65 bytes");
        let fingerprint = fingerprint_of_point(&point);
        Identity {
            key,
            point,
            fingerprint,
        }
    }

    /// Loads a PKCS#8 DER private key.
    pub fn from_pkcs8_der(der: &[u8]) -> Option<Identity> {
        use p256::pkcs8::DecodePrivateKey as _;
        SigningKey::from_pkcs8_der(der)
            .ok()
            .map(Identity::from_signing_key)
    }

    /// The private key as PKCS#8 DER, for storage (keep it 0600).
    pub fn to_pkcs8_der(&self) -> Vec<u8> {
        use p256::pkcs8::EncodePrivateKey as _;
        self.key
            .to_pkcs8_der()
            .expect("a P-256 key encodes as PKCS#8")
            .as_bytes()
            .to_vec()
    }

    /// The uncompressed public point (65 bytes, X9.63).
    pub fn public_point(&self) -> &[u8; 65] {
        &self.point
    }

    /// The SPKI fingerprint that pins this identity.
    pub fn fingerprint(&self) -> &Fingerprint {
        &self.fingerprint
    }

    /// The Mac ID of this identity.
    pub fn mac_id(&self) -> String {
        mac_id::make(&self.fingerprint)
    }

    /// A DER ECDSA P-256/SHA-256 signature over `message`.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let signature: Signature = self.key.sign(message);
        signature.to_der().as_bytes().to_vec()
    }

    /// A fresh self-signed X.509 v3 certificate for this key, as `SelfSignedCertificate.make`
    /// builds it: a random 16-hex-character CN and positive random serial, valid from 2026-01-01
    /// to 9999-12-31, signed ECDSA-SHA256. Each call gives a different certificate with the same
    /// fingerprint; peers trust only the fingerprint.
    pub fn self_signed_certificate(&self) -> Vec<u8> {
        let mut cn = [0u8; 8];
        let mut serial = [0u8; 16];
        OsRng.fill_bytes(&mut cn);
        OsRng.fill_bytes(&mut serial);
        serial[0] = (serial[0] & 0x7F) | 0x01; // positive, and no leading zero byte to trim
        let hex: String = cn.iter().fold(String::new(), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        });
        let name = der::sequence(&[&der::set(&[&der::sequence(&[
            &der::oid(der::COMMON_NAME),
            &der::tlv(0x0C, hex.as_bytes()),
        ])])]);
        let algorithm = der::sequence(&[&der::oid(der::ECDSA_WITH_SHA256)]);
        let validity = der::sequence(&[
            &der::tlv(0x17, b"260101000000Z"),
            &der::tlv(0x18, b"99991231235959Z"),
        ]);
        let tbs = der::sequence(&[
            &der::tlv(0xA0, &der::integer(&[2])), // [0] EXPLICIT version: v3
            &der::integer(&serial),
            &algorithm,
            &name, // issuer
            &validity,
            &name, // subject
            &spki_der(&self.point),
        ]);
        let signature = self.sign(&tbs);
        der::sequence(&[&tbs, &algorithm, &der::bit_string(&signature)])
    }
}

/// One way to reach the host from afar (`MacAddress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacAddress {
    /// A name or address: `"host.tail1234.ts.net"`, `"100.101.102.103"`, `"fd7a:115c:a1e0::1"`.
    pub host: String,
    /// `None`: the host's `remote_port`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// `"vpn"`, `"lan"` or `"internet"`.
    pub kind: String,
    /// Where it comes from, as the host names it: `"Tailscale"`, `"Wi‑Fi"`, …
    pub via: String,
}

/// Inside kind 18: who this host is and how to reach it (`MacInfo`). Field order matches the
/// Swift struct so the JSON reads the same; the signature covers the exact bytes either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacInfo {
    /// Always 1.
    pub v: i64,
    /// The host's Mac ID.
    #[serde(rename = "macID")]
    pub mac_id: String,
    /// The host's name.
    pub name: String,
    /// Seconds since 1970; a device takes only a newer one than it has.
    pub issued_at: f64,
    /// The Remote Access switch.
    pub remote_access: bool,
    /// The configured remote port, also while Remote Access is off.
    pub remote_port: u16,
    /// "Allow connections from the internet".
    pub internet: bool,
    /// In dial order; empty while Remote Access is off and no pairing window is open.
    pub addresses: Vec<MacAddress>,
}

/// Kind 18 (`SignedMacInfo`): `info` is the base64 of `MacInfo`'s JSON bytes, `key` the base64 of
/// the signer's X9.63 point, `sig` the base64 of a DER ECDSA signature over those bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedMacInfo {
    /// base64 of MacInfo's JSON bytes.
    pub info: String,
    /// base64 of the public key, X9.63 (65 bytes).
    pub key: String,
    /// base64 of a DER ECDSA P-256 / SHA-256 signature over the `info` bytes.
    pub sig: String,
}

impl SignedMacInfo {
    /// Signs `info` with `identity` (host side).
    pub fn sign(info: &MacInfo, identity: &Identity) -> SignedMacInfo {
        let bytes = serde_json::to_vec(info).expect("MacInfo always encodes");
        SignedMacInfo {
            info: STANDARD.encode(&bytes),
            key: STANDARD.encode(identity.public_point()),
            sig: STANDARD.encode(identity.sign(&bytes)),
        }
    }

    /// The `MacInfo` and its signer's fingerprint, when the signature verifies over the exact
    /// bytes and `macID` is the signer's (what a device checks, `verified()`).
    pub fn verified(&self) -> Option<(MacInfo, Fingerprint)> {
        let bytes = STANDARD.decode(&self.info).ok()?;
        let point: [u8; 65] = STANDARD.decode(&self.key).ok()?.try_into().ok()?;
        let signature = Signature::from_der(&STANDARD.decode(&self.sig).ok()?).ok()?;
        let key = VerifyingKey::from_sec1_bytes(&point).ok()?;
        key.verify(&bytes, &signature).ok()?;
        let info: MacInfo = serde_json::from_slice(&bytes).ok()?;
        let fingerprint = fingerprint_of_point(&point);
        (info.mac_id == mac_id::make(&fingerprint)).then_some((info, fingerprint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }

    #[test]
    fn mac_id_vectors_from_tests_checks_protocol() {
        let mut fp = hex::decode("50d858e0985ecc7f6041").unwrap();
        fp.resize(32, 0);
        assert_eq!(mac_id::make(&fp), "A3C5HR4RBV67YR21");
        assert_eq!(mac_id::make(&sha("example")), "A3C5HR4RBV67YR21");
        assert_eq!(mac_id::make(&[0; 32]), "0000000000000000");
        assert_eq!(mac_id::make(&[0xFF; 32]), "ZZZZZZZZZZZZZZZZ");
        assert!(mac_id::is_well_formed("A3C5HR4RBV67YR21"));
        assert!(!mac_id::is_well_formed("A3C5HR4RBV67YR2I"));
        assert!(!mac_id::is_well_formed("a3c5hr4rbv67yr21"));
    }

    #[test]
    fn base64url_rules() {
        assert_eq!(base64url::encode(&[0; 32]).len(), 43);
        assert_eq!(base64url::encode(&[0; 16]).len(), 22);
        for n in 1..=40u8 {
            let bytes: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(base64url::decode(&base64url::encode(&bytes)), Some(bytes));
        }
        for bad in ["AAAA=", "ab+c", "ab/c", "abcde", "AB"] {
            assert_eq!(base64url::decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn spki_is_91_bytes_and_parses_back() {
        let id = Identity::generate();
        let spki = spki_der(id.public_point());
        assert_eq!(spki.len(), 91);
        assert_eq!(fingerprint_of_spki(&spki), Some(*id.fingerprint()));
    }

    #[test]
    fn certificate_holds_the_key_and_changes_each_time() {
        let id = Identity::generate();
        let a = id.self_signed_certificate();
        let b = id.self_signed_certificate();
        assert_ne!(a, b);
        // The SPKI is embedded verbatim in the certificate.
        let spki = spki_der(id.public_point());
        assert!(a.windows(spki.len()).any(|w| w == spki.as_slice()));
        assert_eq!(fingerprint_of_certificate(&a), Some(*id.fingerprint()));
        assert_eq!(fingerprint_of_certificate(&a[..a.len() - 1]), None);
    }

    #[test]
    fn pkcs8_round_trip_keeps_the_fingerprint() {
        let id = Identity::generate();
        let back = Identity::from_pkcs8_der(&id.to_pkcs8_der()).unwrap();
        assert_eq!(back.fingerprint(), id.fingerprint());
    }

    #[test]
    fn signed_mac_info_verifies_and_refuses_tampering() {
        let id = Identity::generate();
        let info = MacInfo {
            v: 1,
            mac_id: id.mac_id(),
            name: "Desk".into(),
            issued_at: 1_796_500_000.5,
            remote_access: true,
            remote_port: 7455,
            internet: false,
            addresses: vec![MacAddress {
                host: "100.1.2.3".into(),
                port: None,
                kind: "vpn".into(),
                via: "Tailscale".into(),
            }],
        };
        let signed = SignedMacInfo::sign(&info, &id);
        let (back, fp) = signed.verified().unwrap();
        assert_eq!(back, info);
        assert_eq!(&fp, id.fingerprint());
        let json = String::from_utf8(STANDARD.decode(&signed.info).unwrap()).unwrap();
        assert!(json.starts_with(r#"{"v":1,"macID":""#), "{json}");
        assert!(json.contains(r#""issuedAt":"#) && !json.contains(r#""port""#));

        let mut tampered = signed.clone();
        let mut bytes = STANDARD.decode(&tampered.info).unwrap();
        bytes[5] ^= 1;
        tampered.info = STANDARD.encode(bytes);
        assert!(tampered.verified().is_none());

        let other = Identity::generate();
        let mut wrong_id = info;
        wrong_id.mac_id = other.mac_id();
        assert!(
            SignedMacInfo::sign(&wrong_id, &id).verified().is_none(),
            "macID must be the signer's"
        );
    }
}
