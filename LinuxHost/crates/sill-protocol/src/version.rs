//! Version numbers as both sides compare them (`SillVersion`, Compatibility.swift).

use std::cmp::Ordering;
use std::fmt;

/// A dotted version: `"1.4"`, `"v2.0.1"`, `"1.4 (57)"` (text after the numbers is ignored).
/// Trailing zeros do not count, so `1.4` equals `1.4.0`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SillVersion {
    components: Vec<u32>,
}

impl SillVersion {
    /// Parses as Swift does: optional leading `v`/`V`, then ASCII digits and dots (anything after
    /// that is ignored, trailing dots dropped). At most 8 parts of 1–9 digits; `None` otherwise.
    pub fn parse(text: &str) -> Option<SillVersion> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let end = text
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(text.len());
        let prefix = text[..end].trim_end_matches('.');
        if !prefix.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let parts: Vec<&str> = prefix.split('.').collect();
        if parts.len() > 8 {
            return None;
        }
        let mut components = Vec::with_capacity(parts.len());
        for part in parts {
            if !(1..=9).contains(&part.len()) {
                return None;
            }
            components.push(part.parse().ok()?);
        }
        Some(SillVersion::from_components(components))
    }

    /// A version from its numbers.
    pub fn from_components(mut components: Vec<u32>) -> SillVersion {
        while components.last() == Some(&0) {
            components.pop();
        }
        SillVersion { components }
    }

    /// The numbers, trailing zeros removed.
    pub fn components(&self) -> &[u32] {
        &self.components
    }
}

impl Ord for SillVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.components.len().max(other.components.len());
        (0..n)
            .map(|i| {
                let a = self.components.get(i).copied().unwrap_or(0);
                let b = other.components.get(i).copied().unwrap_or(0);
                a.cmp(&b)
            })
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
    }
}

impl PartialOrd for SillVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SillVersion {
    /// At least two parts: `"1.0"`, `"2.0.1"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = self.components.iter().map(u32::to_string).collect();
        while parts.len() < 2 {
            parts.push("0".into());
        }
        f.write_str(&parts.join("."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> SillVersion {
        SillVersion::parse(text).unwrap()
    }

    #[test]
    fn parses_like_swift() {
        assert_eq!(v("1.4").components(), &[1, 4]);
        assert_eq!(v(" v2.0.1 ").components(), &[2, 0, 1]);
        assert_eq!(v("1.4 (57)").components(), &[1, 4]);
        assert_eq!(v("1.4.").components(), &[1, 4]);
        assert_eq!(v("1.0.0"), v("1"));
        assert_eq!(v("0").to_string(), "0.0");
        assert_eq!(v("2.0.1").to_string(), "2.0.1");
        for bad in [
            "",
            "v",
            ".1",
            "1..2",
            "1.2.3.4.5.6.7.8.9",
            "1234567890",
            "١.٢",
        ] {
            assert!(SillVersion::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn orders_numerically() {
        assert!(v("1.10") > v("1.9"));
        assert!(v("1.4") < v("1.4.1"));
        assert_eq!(v("1.4").cmp(&v("1.4.0")), Ordering::Equal);
        assert!(v("0") < v("0.0.1"));
    }
}
