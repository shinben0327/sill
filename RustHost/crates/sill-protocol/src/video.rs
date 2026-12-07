//! Video payloads: kind 0's parameter sets and kind 1's access units.
//!
//! The device decodes HEVC the way VideoToolbox hands it over on the Mac: parameter sets (VPS,
//! SPS, PPS) in their own message, then each access unit as NAL units prefixed by their length in
//! `nal_length_size` bytes (hvcC style, normally 4). Encoders on Linux emit Annex B (start codes),
//! so [`AccessUnit::from_annex_b`] converts, pulling parameter sets out as it goes.
//!
//! Mirrors `ParameterSets` in `Sources/StreamProtocol/StreamMessage.swift`.

/// HEVC NAL unit types this module cares about (ITU-T H.265 Table 7-1).
pub mod nal_type {
    /// Video parameter set.
    pub const VPS: u8 = 32;
    /// Sequence parameter set.
    pub const SPS: u8 = 33;
    /// Picture parameter set.
    pub const PPS: u8 = 34;
    /// Access unit delimiter.
    pub const AUD: u8 = 35;
    /// First IRAP type (BLA_W_LP); IRAP pictures are 16..=23.
    pub const IRAP_FIRST: u8 = 16;
    /// Last IRAP type (reserved IRAP VCL 23).
    pub const IRAP_LAST: u8 = 23;
}

/// The type of an HEVC NAL unit from its first header byte.
pub fn hevc_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| (b >> 1) & 0x3F)
}

/// Kind 0: VPS/SPS/PPS and the NAL length-prefix size (`ParameterSets`).
///
/// Wire layout: `nal_length_size` (u8), `count` (u8), then per set: length (u16 BE) and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterSets {
    /// Bytes of the length prefix before each NAL unit in kind 1 frames (normally 4).
    pub nal_length_size: u8,
    /// The parameter sets in order: VPS, SPS, PPS.
    pub sets: Vec<Vec<u8>>,
}

impl ParameterSets {
    /// The payload of a kind 0 message. `None` if a set is longer than 65,535 bytes or there are
    /// more than 255 sets (never true of a real stream).
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut out = vec![self.nal_length_size, u8::try_from(self.sets.len()).ok()?];
        for set in &self.sets {
            out.extend_from_slice(&u16::try_from(set.len()).ok()?.to_be_bytes());
            out.extend_from_slice(set);
        }
        Some(out)
    }

    /// Parses a kind 0 payload.
    pub fn decode(bytes: &[u8]) -> Option<ParameterSets> {
        let (&nal_length_size, rest) = bytes.split_first()?;
        let (&count, mut rest) = rest.split_first()?;
        let mut sets = Vec::with_capacity(count.into());
        for _ in 0..count {
            let len = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
            let set = rest.get(2..2 + len)?;
            sets.push(set.to_vec());
            rest = &rest[2 + len..];
        }
        Some(ParameterSets { nal_length_size, sets })
    }
}

/// Rebuilds an Annex B access unit from what goes on the wire (a device does the same with
/// VideoToolbox's length-prefixed input): the parameter sets, if any, then the frame's NAL units,
/// each after a 4-byte start code. Frames with another length-prefix size are not rebuilt.
pub fn to_annex_b(unit: &AccessUnit) -> Vec<u8> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut out = Vec::with_capacity(unit.frame.len() + 64);
    for set in unit.parameter_sets.iter().flat_map(|p| &p.sets) {
        out.extend_from_slice(&START);
        out.extend_from_slice(set);
    }
    let mut rest = unit.frame.as_slice();
    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
        let len = usize::try_from(u32::from_be_bytes(*len)).unwrap_or(usize::MAX);
        let Some(nal) = tail.get(..len) else { break };
        out.extend_from_slice(&START);
        out.extend_from_slice(nal);
        rest = &tail[len..];
    }
    out
}

/// One encoded picture, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    /// Parameter sets carried in-band with this picture, if any (encoders repeat them before
    /// keyframes). The host sends a kind 0 when these differ from what the device last got.
    pub parameter_sets: Option<ParameterSets>,
    /// Kind 1 payload: every non-parameter-set NAL unit, each prefixed by its u32 BE length.
    pub frame: Vec<u8>,
    /// Whether the picture is an IRAP (IDR/CRA/BLA) picture, sent with the header's keyframe flag.
    pub is_keyframe: bool,
}

impl AccessUnit {
    /// Converts one Annex B access unit (NAL units behind 3- or 4-byte start codes) into the
    /// device's form. Access unit delimiters are dropped; VPS/SPS/PPS go to `parameter_sets`
    /// (only when all three are present). `None` when no picture NAL unit remains.
    pub fn from_annex_b(annex_b: &[u8]) -> Option<AccessUnit> {
        let mut vps = None;
        let mut sps = None;
        let mut pps = None;
        let mut frame = Vec::with_capacity(annex_b.len());
        let mut is_keyframe = false;
        for nal in split_annex_b(annex_b) {
            match hevc_nal_type(nal)? {
                nal_type::VPS => vps = Some(nal.to_vec()),
                nal_type::SPS => sps = Some(nal.to_vec()),
                nal_type::PPS => pps = Some(nal.to_vec()),
                nal_type::AUD => {}
                t => {
                    if (nal_type::IRAP_FIRST..=nal_type::IRAP_LAST).contains(&t) {
                        is_keyframe = true;
                    }
                    let len = u32::try_from(nal.len()).ok()?;
                    frame.extend_from_slice(&len.to_be_bytes());
                    frame.extend_from_slice(nal);
                }
            }
        }
        if frame.is_empty() {
            return None;
        }
        let parameter_sets = match (vps, sps, pps) {
            (Some(v), Some(s), Some(p)) => Some(ParameterSets { nal_length_size: 4, sets: vec![v, s, p] }),
            _ => None,
        };
        Some(AccessUnit { parameter_sets, frame, is_keyframe })
    }
}

/// The NAL units of an Annex B byte stream, without their start codes. Trailing zero bytes of a
/// NAL unit (`trailing_zero_8bits`) are trimmed.
pub fn split_annex_b(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(stream.len(), |&next| next - 3);
        while end > start && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            out.push(&stream[start..end]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(t: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![t << 1, 1];
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn parameter_sets_round_trip_and_layout() {
        let ps = ParameterSets { nal_length_size: 4, sets: vec![vec![0x40, 1], vec![0x42, 1, 2], vec![0x44]] };
        let bytes = ps.encode().unwrap();
        assert_eq!(bytes[..4], [4, 3, 0, 2]);
        assert_eq!(ParameterSets::decode(&bytes), Some(ps));
        assert_eq!(ParameterSets::decode(&[4, 1, 0, 9, 1]), None, "truncated set");
        assert_eq!(ParameterSets::decode(&[4]), None);
    }

    #[test]
    fn annex_b_to_length_prefixed_with_parameter_sets_and_keyframe() {
        let mut stream = Vec::new();
        for (code, unit) in [
            (&[0, 0, 0, 1][..], nal(nal_type::AUD, &[0x50])),
            (&[0, 0, 0, 1][..], nal(nal_type::VPS, &[1, 2])),
            (&[0, 0, 1][..], nal(nal_type::SPS, &[3])),
            (&[0, 0, 1][..], nal(nal_type::PPS, &[4])),
            (&[0, 0, 0, 1][..], nal(19, &[5, 6, 7])), // IDR_W_RADL
        ] {
            stream.extend_from_slice(code);
            stream.extend_from_slice(&unit);
        }
        stream.push(0); // trailing zero byte
        let au = AccessUnit::from_annex_b(&stream).unwrap();
        assert!(au.is_keyframe);
        assert_eq!(AccessUnit::from_annex_b(&to_annex_b(&au)).as_ref(), Some(&au), "round trip");
        let ps = au.parameter_sets.unwrap();
        assert_eq!(ps.sets, vec![nal(nal_type::VPS, &[1, 2]), nal(nal_type::SPS, &[3]), nal(nal_type::PPS, &[4])]);
        assert_eq!(au.frame, [&[0, 0, 0, 5][..], &nal(19, &[5, 6, 7])].concat());
    }

    #[test]
    fn delta_frame_has_no_parameter_sets_and_is_not_a_keyframe() {
        let stream = [&[0, 0, 0, 1][..], &nal(1, &[9])].concat(); // TRAIL_R
        let au = AccessUnit::from_annex_b(&stream).unwrap();
        assert!(!au.is_keyframe);
        assert!(au.parameter_sets.is_none());
        assert!(AccessUnit::from_annex_b(&[0, 0, 1, nal_type::AUD << 1, 1]).is_none());
    }
}
