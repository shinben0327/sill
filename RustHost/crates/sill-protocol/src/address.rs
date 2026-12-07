//! The strict parser for every address Sill takes from a person or a link (`AddressParser`): a
//! pairing link's `a`, the host's address name, an address a person types.
//!
//! Strict because the system is lenient in ways that dial the wrong machine: `inet_aton` reads
//! `"1.2.3"` as 1.2.0.3, `"100.1"` as 100.0.0.1 and `"0x64.0x65.1.2"` as 100.101.1.2, so anything
//! it would take as a number and is not four plain decimal octets is refused, never treated as a
//! name.
//!
//! Its tests are the Swift checks' table (`Tests/checks/protocol`), case for case.

use std::net::Ipv6Addr;

/// What a parsed host is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressKind {
    /// Four decimal octets.
    Ipv4,
    /// An IPv6 address, compressed and lower-case.
    Ipv6,
    /// A host name (RFC 1123), as typed.
    Name,
}

/// An address that parsed (`ParsedAddress`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAddress {
    /// `"100.101.102.103"`, `"fd7a:115c:a1e0::1234"` (no brackets) or `"mac-mini.tail1234.ts.net"`.
    pub host: String,
    /// `None`: the host's remote port applies.
    pub port: Option<u16>,
    /// What `host` is.
    pub kind: AddressKind,
}

impl ParsedAddress {
    /// `"host"` or `"host:port"`, an IPv6 address in brackets: the form a pairing link's `a`
    /// carries and a person types back in.
    pub fn text(&self) -> String {
        let host = if self.kind == AddressKind::Ipv6 { format!("[{}]", self.host) } else { self.host.clone() };
        match self.port {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    }

    fn with_port(self, port: u16) -> ParsedAddress {
        ParsedAddress { port: Some(port), ..self }
    }
}

/// Why an input was refused (`AddressParser.Failure`); a device words each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    /// Nothing but whitespace.
    #[error("no address")]
    Empty,
    /// Whitespace inside, or a character no address has.
    #[error("not an address")]
    Malformed,
    /// `"fe80::1%en0"`: a zone only means something on the network it was copied from.
    #[error("an address with a zone (%) only works on the network it came from")]
    Zone,
    /// A dotted number that is not four decimal octets 0–255 without leading zeros, or anything
    /// else `inet_aton` would read as an IPv4 address.
    #[error("not an IPv4 address (four numbers 0–255)")]
    Ipv4,
    /// Brackets around something that is not an IPv6 address, or colons that are not one.
    #[error("not an IPv6 address")]
    Ipv6,
    /// Not a host name under RFC 1123.
    #[error("not a host name")]
    Name,
    /// A port outside 1–65535, or not decimal digits.
    #[error("the port must be a number from 1 to 65535")]
    Port,
    /// A `sill://` link, which the caller hands to the pair link parser.
    #[error("a pairing link, not an address")]
    PairingLink,
}

/// Parses `raw` (`AddressParser.parse`). The ends are trimmed first; whitespace anywhere else
/// refuses it.
///
/// # Errors
///
/// Why it is not an address.
pub fn parse(raw: &str) -> Result<ParsedAddress, AddressError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(AddressError::Empty);
    }
    if s.to_ascii_lowercase().starts_with("sill:") {
        return Err(AddressError::PairingLink);
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AddressError::Malformed);
    }
    if s.contains('%') {
        return Err(AddressError::Zone);
    }

    if let Some(inner) = s.strip_prefix('[') {
        // "[v6]" or "[v6]:port".
        let (host, rest) = inner.split_once(']').ok_or(AddressError::Ipv6)?;
        let port = if rest.is_empty() { None } else { Some(rest.strip_prefix(':').ok_or(AddressError::Malformed)?) };
        let v6 = ipv6(host).ok_or(AddressError::Ipv6)?;
        return match port {
            Some(p) => Ok(v6.with_port(parse_port(p).ok_or(AddressError::Port)?)),
            None => Ok(v6),
        };
    }
    match s.matches(':').count() {
        // Two or more colons and no brackets: a bare IPv6 address, never an address and a port,
        // so "fd7a::1:7455" is the address fd7a::1:7455.
        0 => host_only(s),
        1 => {
            let (host, port) = s.split_once(':').unwrap_or((s, ""));
            let host = host_only(host)?;
            Ok(host.with_port(parse_port(port).ok_or(AddressError::Port)?))
        }
        _ => ipv6(s).ok_or(AddressError::Ipv6),
    }
}

/// An IPv4 address or a name, without a port.
fn host_only(h: &str) -> Result<ParsedAddress, AddressError> {
    if h.is_empty() {
        return Err(AddressError::Malformed);
    }
    let body = h.strip_suffix('.').unwrap_or(h);
    let labels: Vec<&str> = body.split('.').collect();
    let all_numeric = labels.iter().all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
    if all_numeric {
        // Exactly four decimal octets, each 0–255 without a leading zero, and no trailing dot.
        let octet =
            |l: &&str| (*l == "0" || !l.starts_with('0')) && l.len() <= 3 && l.parse::<u16>().is_ok_and(|v| v <= 255);
        if h.ends_with('.') || labels.len() != 4 || !labels.iter().all(octet) {
            return Err(AddressError::Ipv4);
        }
        return Ok(ParsedAddress { host: h.to_owned(), port: None, kind: AddressKind::Ipv4 });
    }
    // Whatever inet_aton would take as an IPv4 address and is not the plain form above: the
    // system would dial the number, not a name.
    if inet_aton_accepts(h) {
        return Err(AddressError::Ipv4);
    }
    if !is_name(body) {
        return Err(AddressError::Name);
    }
    Ok(ParsedAddress { host: h.to_owned(), port: None, kind: AddressKind::Name })
}

/// An RFC 1123 host name without its optional trailing dot: labels of 1–63 ASCII letters, digits
/// and hyphens, a hyphen at neither end of a label, at most 253 characters. One label is enough
/// (`"localhost"`, a MagicDNS short name).
fn is_name(body: &str) -> bool {
    !body.is_empty()
        && body.len() <= 253
        && body.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// A bare IPv6 address (no brackets, no zone): compressed and lower-case, or IPv4 for an
/// IPv4-mapped one (`::ffff:a.b.c.d`), which is how the system would dial it anyway.
fn ipv6(h: &str) -> Option<ParsedAddress> {
    if h.is_empty() || h.contains('%') {
        return None;
    }
    let address: Ipv6Addr = h.parse().ok()?;
    if let Some(v4) = address.to_ipv4_mapped() {
        return Some(ParsedAddress { host: v4.to_string(), port: None, kind: AddressKind::Ipv4 });
    }
    Some(ParsedAddress { host: address.to_string(), port: None, kind: AddressKind::Ipv6 })
}

/// What glibc's `inet_aton` takes: one to four parts separated by dots, each decimal, octal
/// (a leading 0) or hexadecimal (0x), the last filling the bytes the others left.
fn inet_aton_accepts(h: &str) -> bool {
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() > 4 {
        return false;
    }
    let mut values = Vec::with_capacity(parts.len());
    for part in &parts {
        if !part.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            return false;
        }
        let (digits, radix) = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (hex, 16)
        } else if part.len() > 1 && part.starts_with('0') {
            (&part[1..], 8)
        } else {
            (*part, 10)
        };
        match u64::from_str_radix(digits, radix) {
            Ok(v) if v <= 0xffff_ffff && !digits.starts_with('+') => values.push(v),
            _ => return false,
        }
    }
    let (last, leading) = values.split_last().unwrap_or((&0, &[]));
    // The bits the last part fills: 32 alone, 24 after one byte, 16 after two, 8 after three.
    let room = 32 - 8 * leading.len().min(3);
    leading.iter().all(|v| *v <= 0xff) && *last < (1u64 << room)
}

fn parse_port(p: &str) -> Option<u16> {
    if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    p.parse::<u16>().ok().filter(|v| *v >= 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use AddressError as F;
    use AddressKind::{Ipv4, Ipv6, Name};

    fn ok(input: &str, host: &str, port: Option<u16>, kind: AddressKind) {
        assert_eq!(
            parse(input),
            Ok(ParsedAddress { host: host.into(), port, kind }),
            "{input:?} parses as {kind:?} {host} {port:?}"
        );
    }

    fn bad(input: &str, why: AddressError) {
        assert_eq!(parse(input), Err(why), "{input:?} is refused as {why:?}");
    }

    #[test]
    fn the_swift_table_trimming_and_brackets() {
        ok(" 100.1.1.1 ", "100.1.1.1", None, Ipv4);
        ok("\t100.101.102.103\n", "100.101.102.103", None, Ipv4);
        bad("100.1 .1.1", F::Malformed);
        bad("mac mini.local", F::Malformed);
        bad("mac\tmini", F::Malformed);
        bad("", F::Empty);
        bad("   ", F::Empty);
        ok("[fd7a:115c:a1e0::1234]", "fd7a:115c:a1e0::1234", None, Ipv6);
        ok("[fd7a:115c:a1e0::1234]:7455", "fd7a:115c:a1e0::1234", Some(7455), Ipv6);
        ok("[FD7A:115C:A1E0:0:0:0:0:1234]:17455", "fd7a:115c:a1e0::1234", Some(17455), Ipv6);
        ok("[::1]:51234", "::1", Some(51234), Ipv6);
        bad("[1.2.3.4]", F::Ipv6);
        bad("[::1", F::Ipv6);
        bad("[::1]x", F::Malformed);
        bad("[::1]:", F::Port);
        bad("[::1]:99999", F::Port);
        ok("fd7a::1:7455", "fd7a::1:7455", None, Ipv6);
        ok("::1", "::1", None, Ipv6);
        ok("2001:db8::20", "2001:db8::20", None, Ipv6);
        bad("2001:db8:::20", F::Ipv6);
        bad("gg::1", F::Ipv6);
        bad("fe80::1%en0", F::Zone);
        bad("[fe80::1%en0]:7455", F::Zone);
        bad("fe80::1%25en0", F::Zone);
        ok("::ffff:1.2.3.4", "1.2.3.4", None, Ipv4);
        ok("[::ffff:100.101.102.103]:7455", "100.101.102.103", Some(7455), Ipv4);
        ok("::ffff:0102:0304", "1.2.3.4", None, Ipv4);
    }

    #[test]
    fn the_swift_table_numbers_names_ports_and_links() {
        ok("100.101.102.103", "100.101.102.103", None, Ipv4);
        ok("100.101.102.103:7455", "100.101.102.103", Some(7455), Ipv4);
        ok("0.0.0.0", "0.0.0.0", None, Ipv4);
        ok("255.255.255.255", "255.255.255.255", None, Ipv4);
        for number in ["1.2.3", "100.1", "0x64.0x65.1.2", "0x7f000001", "4294967295", "256.1.1.1", "01.2.3.4"] {
            bad(number, F::Ipv4);
        }
        for number in ["017.0.0.1", "1.2.3.4.5", "1.2.3.4."] {
            bad(number, F::Ipv4);
        }
        bad("1.2.3.4:0", F::Port);
        ok("mac-mini.tail1234.ts.net", "mac-mini.tail1234.ts.net", None, Name);
        ok("home.example.net:17455", "home.example.net", Some(17455), Name);
        ok("localhost", "localhost", None, Name);
        ok("mac-mini", "mac-mini", None, Name);
        ok("home.example.net.", "home.example.net.", None, Name);
        ok("1e100.net", "1e100.net", None, Name);
        ok("123.example", "123.example", None, Name);
        for name in ["-bad.example", "bad-.example", "a..b", "under_score.example", "exämple.com"] {
            bad(name, F::Name);
        }
        let label63 = format!("{}.net", "a".repeat(63));
        ok(&label63, &label63, None, Name);
        bad(&format!("{}.net", "a".repeat(64)), F::Name);
        let long253 = format!("{}.d", vec!["abc"; 63].join("."));
        assert_eq!(long253.len(), 253);
        ok(&long253, &long253, None, Name);
        bad(&format!("{long253}e"), F::Name);
        ok("host:1", "host", Some(1), Name);
        ok("host:65535", "host", Some(65535), Name);
        for port in ["host:0", "host:65536", "host:+80", "host:80a", "host:", "http://1.2.3.4"] {
            bad(port, F::Port);
        }
        bad(":7455", F::Malformed);
        bad("sill://pair?v=1", F::PairingLink);
        bad("SILL://PAIR?v=1", F::PairingLink);
    }

    #[test]
    fn text_round_trips() {
        let v6 = ParsedAddress { host: "fd7a::1".into(), port: Some(7455), kind: Ipv6 };
        assert_eq!(v6.text(), "[fd7a::1]:7455");
        assert_eq!(ParsedAddress { host: "100.1.2.3".into(), port: None, kind: Ipv4 }.text(), "100.1.2.3");
        for text in ["[fd7a:115c:a1e0::1234]:7455", "100.101.102.103", "home.example.net:17455", "[::1]"] {
            assert_eq!(parse(text).unwrap().text(), text);
        }
    }

    #[test]
    fn inet_aton_s_forms() {
        for yes in ["1", "1.2", "1.2.3", "0x7f.1", "0377.0.0.1", "1.0xffffff", "4294967295"] {
            assert!(inet_aton_accepts(yes), "{yes}");
        }
        for no in ["1.", "x1", "08", "0x", "1.2.3.4.5", "256.1", "1.2.65536", "4294967296", "1e100"] {
            assert!(!inet_aton_accepts(no), "{no}");
        }
    }
}
