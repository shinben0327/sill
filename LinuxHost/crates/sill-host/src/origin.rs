//! Where a connection comes from, and which door admits it (`OriginPolicy` on the Mac).
//!
//! - **loopback**: this machine.
//! - **vpn**: arrived on a tunnel interface (`tailscale0`, `wg0`, `tun0`…).
//! - **lan**: link-local, on one of this machine's own LAN prefixes, or a private address.
//! - **internet**: anything else.
//!
//! The home door (Bonjour) takes loopback and LAN; the remote door takes loopback, LAN and VPN,
//! and the internet only when "internet" is on. A refused connection is dropped before any TLS
//! byte is sent.

use std::net::IpAddr;

/// A connection's origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// This machine.
    Loopback,
    /// The local network.
    Lan,
    /// A VPN tunnel.
    Vpn,
    /// The internet.
    Internet,
}

impl Origin {
    /// How the log says it.
    pub fn words(self) -> &'static str {
        match self {
            Origin::Loopback => "on this machine",
            Origin::Lan => "on the local network",
            Origin::Vpn => "through the VPN",
            Origin::Internet => "over the internet",
        }
    }
}

/// What kind of interface a name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceKind {
    /// `lo`.
    Loopback,
    /// A tunnel: Tailscale, WireGuard, OpenVPN, ZeroTier, PPP.
    Tunnel,
    /// Ethernet, Wi-Fi, bridges, anything else.
    Lan,
}

/// The kind of interface `name` is, by the names Linux and the common VPNs use.
pub fn interface_kind(name: &str) -> InterfaceKind {
    if name == "lo" {
        InterfaceKind::Loopback
    } else if [
        "tailscale",
        "tun",
        "tap",
        "wg",
        "ppp",
        "zt",
        "ipsec",
        "nordlynx",
        "proton",
        "mullvad",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        InterfaceKind::Tunnel
    } else {
        InterfaceKind::Lan
    }
}

/// One local address: its interface and prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAddress {
    /// The interface's name.
    pub interface: String,
    /// The address.
    pub ip: IpAddr,
    /// Its prefix length.
    pub prefix: u8,
}

/// This machine's addresses at one moment.
#[derive(Debug, Clone, Default)]
pub struct Interfaces {
    /// Every address of every interface that is up.
    pub addresses: Vec<LocalAddress>,
}

impl Interfaces {
    /// Reads the current addresses.
    pub fn read() -> Interfaces {
        let addresses = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .map(|i| {
                let prefix = match &i.addr {
                    if_addrs::IfAddr::V4(a) => a.prefixlen,
                    if_addrs::IfAddr::V6(a) => a.prefixlen,
                };
                LocalAddress {
                    interface: i.name.clone(),
                    ip: i.ip(),
                    prefix,
                }
            })
            .collect();
        Interfaces { addresses }
    }

    /// The interface that owns `ip`, if it is one of ours.
    pub fn owner(&self, ip: IpAddr) -> Option<&str> {
        let ip = unmapped(ip);
        self.addresses
            .iter()
            .find(|a| a.ip == ip)
            .map(|a| a.interface.as_str())
    }

    /// The addresses on tunnel interfaces that a device can dial (not link-local), in a stable
    /// order: IPv4 first.
    pub fn vpn_addresses(&self) -> Vec<&LocalAddress> {
        let mut out: Vec<&LocalAddress> = self
            .addresses
            .iter()
            .filter(|a| {
                interface_kind(&a.interface) == InterfaceKind::Tunnel && !is_link_local(a.ip)
            })
            .collect();
        out.sort_by_key(|a| (a.ip.is_ipv6(), a.ip));
        out
    }
}

/// `::ffff:a.b.c.d` as `a.b.c.d`.
pub fn unmapped(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00 || is_link_local(ip),
    }
}

fn in_prefix(network: IpAddr, bits: u8, address: IpAddr) -> bool {
    match (network, address) {
        (IpAddr::V4(n), IpAddr::V4(a)) => {
            let mask = u32::MAX
                .checked_shl(32 - u32::from(bits.min(32)))
                .unwrap_or(0);
            u32::from(n) & mask == u32::from(a) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(a)) => {
            let mask = u128::MAX
                .checked_shl(128 - u32::from(bits.min(128)))
                .unwrap_or(0);
            u128::from(n) & mask == u128::from(a) & mask
        }
        _ => false,
    }
}

/// Classifies a connection from `remote` that arrived on our address `local`
/// (`OriginPolicy.classify`).
pub fn classify(remote: IpAddr, local: IpAddr, interfaces: &Interfaces) -> Origin {
    let remote = unmapped(remote);
    if remote.is_loopback() {
        return Origin::Loopback;
    }
    let arrival = interfaces.owner(local);
    if arrival.map(interface_kind) == Some(InterfaceKind::Tunnel) {
        return Origin::Vpn;
    }
    if is_link_local(remote) {
        return Origin::Lan;
    }
    let on_link = interfaces.addresses.iter().any(|a| {
        let candidate = match arrival {
            Some(name) => a.interface == name,
            None => interface_kind(&a.interface) == InterfaceKind::Lan,
        };
        candidate
            && interface_kind(&a.interface) == InterfaceKind::Lan
            && in_prefix(a.ip, a.prefix, remote)
    });
    if on_link || is_private(remote) {
        Origin::Lan
    } else {
        Origin::Internet
    }
}

/// Whether `remote` is this machine (loopback or one of our own addresses).
pub fn is_this_host(remote: IpAddr, interfaces: &Interfaces) -> bool {
    let remote = unmapped(remote);
    remote.is_loopback() || interfaces.owner(remote).is_some()
}

/// Whether the home door admits `origin` (`OriginPolicy.homeAdmits`).
pub fn home_admits(origin: Origin) -> bool {
    matches!(origin, Origin::Loopback | Origin::Lan)
}

/// Whether the remote door admits `origin` (`OriginPolicy.remoteAdmits`).
pub fn remote_admits(origin: Origin, internet: bool) -> bool {
    match origin {
        Origin::Loopback | Origin::Lan | Origin::Vpn => true,
        Origin::Internet => internet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn here() -> Interfaces {
        let a = |interface: &str, addr: &str, prefix| LocalAddress {
            interface: interface.into(),
            ip: ip(addr),
            prefix,
        };
        Interfaces {
            addresses: vec![
                a("lo", "127.0.0.1", 8),
                a("wlp2s0", "192.168.1.20", 24),
                a("wlp2s0", "2001:db8:1:2::1", 64),
                a("tailscale0", "100.64.0.7", 32),
                a("tailscale0", "fd7a:115c:a1e0::7", 128),
                a("tailscale0", "fe80::1", 64),
            ],
        }
    }

    #[test]
    fn classifies_like_the_mac() {
        let i = here();
        assert_eq!(
            classify(ip("127.0.0.1"), ip("127.0.0.1"), &i),
            Origin::Loopback
        );
        assert_eq!(
            classify(ip("::ffff:192.168.1.50"), ip("192.168.1.20"), &i),
            Origin::Lan
        );
        assert_eq!(
            classify(
                ip("2001:db8:1:2::77"),
                ip("2001:db8:1:2::1"),
                &i
            ),
            Origin::Lan
        );
        assert_eq!(
            classify(ip("100.101.102.103"), ip("100.64.0.7"), &i),
            Origin::Vpn
        );
        assert_eq!(
            classify(ip("fd7a:115c:a1e0::9"), ip("fd7a:115c:a1e0::7"), &i),
            Origin::Vpn
        );
        assert_eq!(
            classify(ip("8.8.8.8"), ip("192.168.1.20"), &i),
            Origin::Internet
        );
        assert_eq!(
            classify(ip("10.0.0.9"), ip("192.168.1.20"), &i),
            Origin::Lan,
            "private"
        );
        assert!(home_admits(Origin::Lan) && !home_admits(Origin::Vpn));
        assert!(remote_admits(Origin::Vpn, false) && !remote_admits(Origin::Internet, false));
        assert!(is_this_host(ip("192.168.1.20"), &i));
        assert_eq!(
            i.vpn_addresses()
                .iter()
                .map(|a| a.ip.to_string())
                .collect::<Vec<_>>(),
            ["100.64.0.7", "fd7a:115c:a1e0::7"]
        );
    }
}
