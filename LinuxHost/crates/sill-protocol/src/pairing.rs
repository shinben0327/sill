//! Pairing: the 12-digit code, the proofs both sides exchange, the Bonjour recognition tag and
//! the pairing link a QR code carries.
//!
//! Mirrors `Sources/StreamProtocol/Pairing.swift` (`PairingCode`, `PairingProof`,
//! `RecognitionTag`, `HomeDoorTXT`, `PairLink`). The known-answer tests below are the ones in
//! `Tests/checks/protocol/main.swift`, so this module and the Swift one agree byte for byte.
//!
//! The exchange (docs/home-pairing-plan.md §3): each side takes the other's fingerprint from the
//! TLS session, never from a message, so a relay in the middle makes the device's proof bind the
//! relay's key and the host refuses it.
//!
//! - QR path: the key is the link's 16-byte secret.
//! - Typed path: K = PBKDF2-HMAC-SHA256(the 12 ASCII digits, `"sill-pair-v1" ‖ fp_host`,
//!   600,000 rounds, 32 bytes).
//! - proof_D = HMAC-SHA256(K, `"sill-pair-v1 device" ‖ 0x00 ‖ fp_device ‖ fp_host`)
//! - proof_M = HMAC-SHA256(K, `"sill-pair-v1 mac" ‖ 0x00 ‖ fp_host ‖ fp_device`)

use hmac::Hmac;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use subtle::ConstantTimeEq as _;

use crate::identity::{base64url, mac_id};

type HmacSha256 = Hmac<Sha256>;

/// The 12-digit typed code: 11 uniformly random digits and a Damm check digit (`PairingCode`).
pub mod code {
    use super::{OsRng, RngCore};

    /// Digits in a code.
    pub const LENGTH: usize = 12;

    /// Damm's quasigroup of order 10.
    const TABLE: [[u8; 10]; 10] = [
        [0, 3, 1, 7, 5, 9, 8, 6, 4, 2],
        [7, 0, 9, 2, 1, 5, 4, 8, 6, 3],
        [4, 2, 0, 6, 8, 7, 1, 3, 5, 9],
        [1, 7, 5, 0, 9, 8, 3, 4, 2, 6],
        [6, 1, 2, 3, 0, 4, 5, 9, 7, 8],
        [3, 6, 7, 4, 2, 0, 9, 5, 8, 1],
        [5, 8, 6, 9, 7, 2, 0, 1, 3, 4],
        [8, 9, 4, 5, 3, 6, 2, 0, 1, 7],
        [9, 4, 3, 8, 6, 1, 7, 2, 0, 5],
        [2, 5, 8, 1, 4, 3, 6, 7, 9, 0],
    ];

    /// The check digit for `digits` (each 0–9).
    pub fn check_digit(digits: &[u8]) -> u8 {
        digits
            .iter()
            .fold(0, |interim, &d| TABLE[usize::from(interim)][usize::from(d)])
    }

    /// A fresh code: 11 random digits by rejection sampling (a byte of 250 or more is drawn again,
    /// so every digit is equally likely), then the check digit.
    pub fn generate() -> String {
        let mut digits = Vec::with_capacity(LENGTH);
        while digits.len() < LENGTH - 1 {
            let mut bytes = [0u8; 16];
            OsRng.fill_bytes(&mut bytes);
            for b in bytes {
                if b < 250 && digits.len() < LENGTH - 1 {
                    digits.push(b % 10);
                }
            }
        }
        digits.push(check_digit(&digits));
        digits.iter().map(|d| char::from(b'0' + d)).collect()
    }

    /// Why typed input is not a code.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Problem {
        /// Not 12 ASCII digits.
        Length,
        /// The check digit does not match.
        Typo,
    }

    /// `input` as a code: spaces, no-break spaces and hyphens removed, exactly 12 ASCII digits,
    /// check digit valid.
    pub fn check(input: &str) -> Result<String, Problem> {
        let kept: String = input
            .chars()
            .filter(|&c| c != ' ' && c != '-' && c != '\u{00A0}')
            .collect();
        if kept.len() != LENGTH || !kept.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Problem::Length);
        }
        let digits: Vec<u8> = kept.bytes().map(|b| b - b'0').collect();
        if check_digit(&digits) != 0 {
            return Err(Problem::Typo);
        }
        Ok(kept)
    }

    /// `"4829 1355 7208"`.
    pub fn grouped(code: &str) -> String {
        code.as_bytes()
            .chunks(4)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The keys and proofs of one pairing exchange (`PairingProof`).
pub mod proof {
    use super::{HmacSha256, Sha256};
    use hmac::Mac as _;

    /// PBKDF2 rounds for the typed path.
    pub const ROUNDS: u32 = 600_000;
    const LABEL: &str = "sill-pair-v1";

    /// The typed path's key. `None` unless `code` is 12 ASCII digits.
    pub fn code_key(code: &str, host_fingerprint: &[u8]) -> Option<[u8; 32]> {
        if code.len() != super::code::LENGTH || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let salt = [LABEL.as_bytes(), host_fingerprint].concat();
        let mut out = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(code.as_bytes(), &salt, ROUNDS, &mut out);
        Some(out)
    }

    fn message(role: &str, first: &[u8], second: &[u8]) -> Vec<u8> {
        [format!("{LABEL} {role}").as_bytes(), &[0], first, second].concat()
    }

    fn hmac(key: &[u8], message: &[u8]) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
        mac.update(message);
        mac
    }

    /// proof_D, which the device sends in kind 19.
    pub fn device_proof(
        key: &[u8],
        device_fingerprint: &[u8],
        host_fingerprint: &[u8],
    ) -> [u8; 32] {
        hmac(
            key,
            &message("device", device_fingerprint, host_fingerprint),
        )
        .finalize()
        .into_bytes()
        .into()
    }

    /// proof_M, which the host sends in kind 20.
    pub fn host_proof(key: &[u8], host_fingerprint: &[u8], device_fingerprint: &[u8]) -> [u8; 32] {
        hmac(key, &message("mac", host_fingerprint, device_fingerprint))
            .finalize()
            .into_bytes()
            .into()
    }

    /// The host's check of proof_D, in constant time.
    pub fn is_valid_device_proof(
        proof: &[u8],
        key: &[u8],
        device_fingerprint: &[u8],
        host_fingerprint: &[u8],
    ) -> bool {
        hmac(
            key,
            &message("device", device_fingerprint, host_fingerprint),
        )
        .verify_slice(proof)
        .is_ok()
    }

    /// The device's check of proof_M, in constant time.
    pub fn is_valid_host_proof(
        proof: &[u8],
        key: &[u8],
        host_fingerprint: &[u8],
        device_fingerprint: &[u8],
    ) -> bool {
        hmac(key, &message("mac", host_fingerprint, device_fingerprint))
            .verify_slice(proof)
            .is_ok()
    }
}

/// The Bonjour TXT record's `r`: lets a device recognise a saved host whatever its Bonjour name,
/// without broadcasting a stable identifier (`RecognitionTag`). base64url of
/// `p ‖ HMAC-SHA256(recognition_key, "sill-tag-v1" ‖ p)[..6]`, `p` six fresh random bytes.
pub mod recognition_tag {
    use super::{base64url, HmacSha256, OsRng, RngCore};
    use hmac::Mac as _;
    use subtle::ConstantTimeEq as _;

    /// The TXT key.
    pub const TXT_KEY: &str = "r";
    const LABEL: &str = "sill-tag-v1";

    fn mac(key: &[u8], nonce: &[u8]) -> [u8; 6] {
        let mut m = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
        m.update(LABEL.as_bytes());
        m.update(nonce);
        let full = m.finalize().into_bytes();
        let mut out = [0u8; 6];
        out.copy_from_slice(&full[..6]);
        out
    }

    /// A tag for `key`; `nonce` only for known-answer tests (a fresh one is drawn otherwise).
    pub fn make(key: &[u8], nonce: Option<[u8; 6]>) -> String {
        let p = nonce.unwrap_or_else(|| {
            let mut p = [0u8; 6];
            OsRng.fill_bytes(&mut p);
            p
        });
        base64url::encode(&[&p[..], &mac(key, &p)].concat())
    }

    /// Whether `tag` was made with `key` (constant time in the compared bytes).
    pub fn matches(tag: &str, key: &[u8]) -> bool {
        let Some(bytes) = base64url::decode(tag) else {
            return false;
        };
        if bytes.len() != 12 {
            return false;
        }
        mac(key, &bytes[..6]).ct_eq(&bytes[6..]).into()
    }
}

/// The TXT record's `p`: how the home door speaks (`HomeDoorTXT`). `"1"`: TLS, paired devices
/// only; `"0"`: TLS, any device. (No `p` means a plain-TCP door, which this host never offers.)
pub mod home_door_txt {
    /// The TXT key.
    pub const KEY: &str = "p";

    /// The value a TLS home door advertises.
    pub fn value(require_pairing: bool) -> &'static str {
        if require_pairing {
            "1"
        } else {
            "0"
        }
    }
}

/// A random 16-byte QR secret and a fresh 32-byte recognition key both come from here.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

/// Whether two byte strings are equal, in constant time (fingerprint comparisons).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// The QR code's content (`PairLink`):
/// `sill://pair?v=1&m=<id>&k=<fp>&s=<secret>&n=<name>&p=<port>&a=<address>…`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairLink {
    /// The host's pin.
    pub fingerprint: [u8; 32],
    /// The QR path's one-time key.
    pub secret: [u8; 16],
    /// The host's name (cleaned, at most 64 characters, `"Mac"` when empty, as Swift does).
    pub name: String,
    /// The remote port.
    pub port: u16,
    /// At most five addresses in dial order, as `ParsedAddress.text` writes them
    /// (`"100.1.2.3"`, `"[fd7a::1]:7456"`, `"host.ts.net"`).
    pub addresses: Vec<String>,
}

impl PairLink {
    /// Most addresses a link carries.
    pub const MAX_ADDRESSES: usize = 5;
    /// Longest name a link carries.
    pub const NAME_LIMIT: usize = 64;

    /// A link, cleaning the name and keeping at most five addresses.
    pub fn new(
        fingerprint: [u8; 32],
        secret: [u8; 16],
        name: &str,
        port: u16,
        addresses: Vec<String>,
    ) -> PairLink {
        let clean = crate::text::label(name, Self::NAME_LIMIT);
        PairLink {
            fingerprint,
            secret,
            name: if clean.is_empty() {
                "Mac".into()
            } else {
                clean
            },
            port,
            addresses: addresses.into_iter().take(Self::MAX_ADDRESSES).collect(),
        }
    }

    /// The link as the QR code carries it. Values are percent-encoded down to RFC 3986's
    /// unreserved characters and `:`.
    pub fn url(&self) -> String {
        let mut items: Vec<(&str, String)> = vec![
            ("v", "1".into()),
            ("m", mac_id::make(&self.fingerprint)),
            ("k", base64url::encode(&self.fingerprint)),
            ("s", base64url::encode(&self.secret)),
            ("n", self.name.clone()),
            ("p", self.port.to_string()),
        ];
        items.extend(self.addresses.iter().map(|a| ("a", a.clone())));
        let query: Vec<String> = items
            .iter()
            .map(|(k, v)| format!("{k}={}", escape(v)))
            .collect();
        format!("sill://pair?{}", query.join("&"))
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':') {
            out.push(char::from(b));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0xF)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest as _;

    fn sha(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }

    #[test]
    fn code_check_vectors() {
        assert_eq!(code::check("4829 1355 7208"), Ok("482913557208".into()));
        assert_eq!(code::check("4829-1355-7208"), Ok("482913557208".into()));
        assert_eq!(
            code::check("4829\u{00A0}1355\u{00A0}7208"),
            Ok("482913557208".into())
        );
        assert_eq!(code::check("4829 1355 720"), Err(code::Problem::Length));
        assert_eq!(code::check("4829 1355 72080"), Err(code::Problem::Length));
        assert_eq!(code::check("4829 1355 72O8"), Err(code::Problem::Length));
        assert_eq!(code::check("٤٨٢٩١٣٥٥٧٢٠٨"), Err(code::Problem::Length));
        assert_eq!(code::check("4829 1355 7209"), Err(code::Problem::Typo));
        assert_eq!(code::check("4829 1355 7280"), Err(code::Problem::Typo));
        assert_eq!(code::grouped("482913557208"), "4829 1355 7208");
        for _ in 0..200 {
            let fresh = code::generate();
            assert_eq!(code::check(&fresh), Ok(fresh.clone()));
        }
    }

    #[test]
    fn proof_vectors() {
        let fp_mac = sha("mac");
        let fp_dev = sha("device");
        assert_eq!(
            hex::encode(fp_mac),
            "348a629f5ceed032c3e8706ec47d9bfafb00fb4250b018dd965435ca50cb836e"
        );
        let k = proof::code_key("482913557208", &fp_mac).unwrap();
        assert_eq!(
            hex::encode(k),
            "e9baf879a1cc4ac8b21554df480b6c1621671319107c91e7cb05d154f649d31d"
        );
        let code_d = proof::device_proof(&k, &fp_dev, &fp_mac);
        let code_m = proof::host_proof(&k, &fp_mac, &fp_dev);
        assert_eq!(
            base64url::encode(&code_d),
            "dk7PZj4vHsAxj--1u9Vg7ehSn8a1tWc0RCG46YpFVO8"
        );
        assert_eq!(
            base64url::encode(&code_m),
            "6BmGWC9XT8J8OY8phhq9bASgoSnoWpRxBeqZtvRrWmk"
        );
        let qr = [0x22u8; 16];
        let qr_d = proof::device_proof(&qr, &fp_dev, &fp_mac);
        let qr_m = proof::host_proof(&qr, &fp_mac, &fp_dev);
        assert_eq!(
            base64url::encode(&qr_d),
            "AyZAJqNTU5nSKEaHx6RZOf0K5dOeygR_8JSrCV_gNOo"
        );
        assert_eq!(
            base64url::encode(&qr_m),
            "XAX-uZPsq_Ax8fvI_sV7Ex0a-ROi19rI-FW-ykPh9TE"
        );
        assert!(proof::is_valid_device_proof(&qr_d, &qr, &fp_dev, &fp_mac));
        let mut flipped = qr_d;
        flipped[5] ^= 1;
        assert!(!proof::is_valid_device_proof(
            &flipped, &qr, &fp_dev, &fp_mac
        ));
        assert!(!proof::is_valid_device_proof(&qr_m, &qr, &fp_dev, &fp_mac));
        assert!(proof::is_valid_host_proof(&code_m, &k, &fp_mac, &fp_dev));
        assert!(proof::code_key("48291355720", &fp_mac).is_none());
    }

    #[test]
    fn recognition_tag_vector() {
        let key = [0x11u8; 32];
        let nonce: [u8; 6] = hex::decode("a1a2a3a4a5a6").unwrap().try_into().unwrap();
        assert_eq!(recognition_tag::make(&key, Some(nonce)), "oaKjpKWmL4V47Ctm");
        assert!(recognition_tag::matches("oaKjpKWmL4V47Ctm", &key));
        assert!(!recognition_tag::matches("oaKjpKWmL4V47Ctn", &key));
        assert!(!recognition_tag::matches("oaKjpKWmL4V47Ct", &key));
        assert!(!recognition_tag::matches("", &key));
        let fresh = recognition_tag::make(&key, None);
        assert_eq!(fresh.len(), 16);
        assert!(recognition_tag::matches(&fresh, &key));
    }

    #[test]
    fn pair_link_url() {
        let link = PairLink::new(
            [7; 32],
            [9; 16],
            "Tom & Jerry",
            7455,
            vec!["100.1.2.3".into(), "[fd7a::1]:7456".into()],
        );
        let url = link.url();
        assert!(url.starts_with("sill://pair?v=1&m="));
        assert!(
            url.contains("&n=Tom%20%26%20Jerry&p=7455&a=100.1.2.3&a=%5Bfd7a::1%5D:7456"),
            "{url}"
        );
        assert!(url.contains(&format!("&k={}", base64url::encode(&[7; 32]))));
        assert_eq!(
            PairLink::new([0; 32], [0; 16], "\u{200B}", 1, vec![]).name,
            "Mac"
        );
    }
}
