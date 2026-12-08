//! What the host advertises on the local network (Bonjour, [`sill_protocol::SERVICE_TYPE`];
//! `NWListener.Service` on the Mac): its TXT record. Each platform registers it its own way (Avahi on Linux).

use sill_protocol::pairing::{home_door_txt, recognition_tag};

/// The TXT record for one registration.
pub fn txt_record(recognition_key: &[u8; 32], require_pairing: bool) -> Vec<Vec<u8>> {
    vec![
        format!("{}={}", recognition_tag::TXT_KEY, recognition_tag::make(recognition_key, None)).into_bytes(),
        format!("{}={}", home_door_txt::KEY, home_door_txt::value(require_pairing)).into_bytes(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_has_a_fresh_matching_tag_and_the_door() {
        let key = [5u8; 32];
        let a = txt_record(&key, true);
        let b = txt_record(&key, false);
        let tag = |t: &[Vec<u8>]| String::from_utf8(t[0][2..].to_vec()).unwrap();
        assert!(recognition_tag::matches(&tag(&a), &key));
        assert_ne!(tag(&a), tag(&b), "a fresh nonce every registration");
        assert_eq!(a[1], b"p=1");
        assert_eq!(b[1], b"p=0");
    }
}
