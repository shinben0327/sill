//! Which of this machine's addresses a device away from home can dial, in dial order
//! (`AddressList`, `Reachability` and `RouterAddress` on the Mac; docs/remote-access-plan.md §4.8).
//!
//! [`build`] decides, purely, from facts read elsewhere:
//!
//! - **Shown**, in this order: a tunnel's MagicDNS name, each tunnel's routable IPv4 (100.64/10
//!   only on a tunnel: on a LAN interface it is carrier NAT), each tunnel's stable IPv6 (Tailscale's
//!   fd7a:115c:a1e0::/48), then the primary Wi-Fi or Ethernet interface's IPv4 (kind `lan`). With
//!   the internet switch on, then the address name (with its own port), the router's public IPv4
//!   and one stable global IPv6. At most [`MAX_COUNT`].
//! - **Hidden**: loopback and link-local addresses, temporary and deprecated IPv6, LAN IPv6
//!   (unique-local or global, except the one stable global the internet switch adds), container
//!   and virtual-machine bridges.
//!
//! On a Mac a tunnel's `via` is its network service's name; Linux has no such names, so it comes
//! from the interface: `Tailscale` for `tailscale0`, `WireGuard (wg0)`, `ZeroTier (zt…)`, or
//! `VPN (tun0)`.
//!
//! What it reads, and how ([`Snapshot::read`] and the rest):
//!
//! - The addresses from `getifaddrs`, with IPv6 flags from `/proc/net/if_inet6`; the primary
//!   interface and gateway from the main table's default route in `/proc/net/route` (a Tailscale
//!   exit node routes through its own table, so the LAN stays primary).
//! - **The MagicDNS name** ([`magic_dns`]): tailscaled's own answer through its local API socket
//!   (read-only, open to every local user), which knows a machine renamed in the admin console;
//!   without it the Mac's guess, the host name in the tailnet's `*.ts.net` search domain, kept
//!   only when it resolves to the tunnel's own address within [`LOOKUP_BUDGET`].
//! - **The router's public IPv4** ([`router_address`]), only with the internet switch on: a
//!   NAT-PMP "external address" request to the gateway (RFC 6886 §3.2). It creates no mapping.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use sill_protocol::address::ParsedAddress;
use sill_protocol::identity::MacAddress;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::origin::{interface_kind, InterfaceKind};

/// The most addresses kind 18 carries.
pub const MAX_COUNT: usize = 12;
/// How long a name may take to resolve, and tailscaled to answer.
pub const LOOKUP_BUDGET: Duration = Duration::from_secs(2);
/// `MacAddress.kind` values.
pub mod kind {
    /// Through a VPN.
    pub const VPN: &str = "vpn";
    /// The local network.
    pub const LAN: &str = "lan";
    /// The internet.
    pub const INTERNET: &str = "internet";
}

/// One address of this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// Its interface.
    pub interface: String,
    /// The address.
    pub ip: IpAddr,
    /// IPv6 only: a privacy (temporary) address, which changes every day or so.
    pub temporary: bool,
    /// IPv6 only: on its way out.
    pub deprecated: bool,
}

impl Address {
    fn usable_v6(&self) -> bool {
        matches!(self.ip, IpAddr::V6(v6) if !v6.is_loopback() && !is_link_local_v6(v6) && !self.temporary && !self.deprecated)
    }
}

/// The network as it is at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Every address of every interface.
    pub addresses: Vec<Address>,
    /// The interface of the main table's default IPv4 route.
    pub primary: Option<String>,
    /// That route's gateway, which NAT-PMP asks.
    pub gateway: Option<Ipv4Addr>,
}

/// Everything [`build`] decides from.
#[derive(Debug, Clone, Default)]
pub struct Input {
    /// The network.
    pub snapshot: Snapshot,
    /// Interface → its MagicDNS name ([`magic_dns`]).
    pub magic_dns: HashMap<String, String>,
    /// The internet switch.
    pub internet: bool,
    /// The address name the person set (a dynamic DNS name, maybe with its own port).
    pub address_name: Option<ParsedAddress>,
    /// The router's public IPv4, when NAT-PMP gave one.
    pub router: Option<Ipv4Addr>,
}

/// The addresses, in dial order (`AddressList.build`).
pub fn build(input: &Input) -> Vec<MacAddress> {
    let mut out: Vec<MacAddress> = Vec::new();
    let mut add = |host: String, port: Option<u16>, kind: &str, via: String| {
        let seen = out.iter().any(|a| a.host.eq_ignore_ascii_case(&host) && a.port == port);
        if out.len() < MAX_COUNT && !seen {
            out.push(MacAddress { host, port, kind: kind.into(), via });
        }
    };
    let tunnels = tunnels(&input.snapshot);
    for (interface, via) in &tunnels {
        if let Some(name) = input.magic_dns.get(interface) {
            add(name.clone(), None, kind::VPN, via.clone());
        }
    }
    for (interface, via) in &tunnels {
        for a in input.snapshot.addresses.iter().filter(|a| &a.interface == interface) {
            if let IpAddr::V4(v4) = a.ip {
                if routable_v4(v4, true) {
                    add(v4.to_string(), None, kind::VPN, via.clone());
                }
            }
        }
    }
    for (interface, via) in &tunnels {
        for a in input.snapshot.addresses.iter().filter(|a| &a.interface == interface && a.usable_v6()) {
            add(a.ip.to_string(), None, kind::VPN, via.clone());
        }
    }
    if let Some((interface, v4)) = lan_address(&input.snapshot) {
        add(v4.to_string(), None, kind::LAN, lan_via(&interface));
    }
    if input.internet {
        if let Some(name) = &input.address_name {
            add(name.host.clone(), name.port, kind::INTERNET, "Address name".into());
        }
        if let Some(router) = input.router {
            add(router.to_string(), None, kind::INTERNET, "Router".into());
        }
        if let Some(v6) = stable_global_v6(&input.snapshot) {
            add(v6.to_string(), None, kind::INTERNET, "IPv6".into());
        }
    }
    out
}

/// The tunnels that have an address a device can dial, with their `via`, by `via`.
fn tunnels(snapshot: &Snapshot) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for a in &snapshot.addresses {
        let dialable = match a.ip {
            IpAddr::V4(v4) => routable_v4(v4, true),
            IpAddr::V6(_) => a.usable_v6(),
        };
        if interface_kind(&a.interface) == InterfaceKind::Tunnel
            && dialable
            && !out.iter().any(|(i, _)| i == &a.interface)
        {
            out.push((a.interface.clone(), tunnel_via(&a.interface)));
        }
    }
    out.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    out
}

/// What a tunnel is called, from its interface's name.
pub fn tunnel_via(interface: &str) -> String {
    if interface.to_ascii_lowercase().starts_with("tailscale") {
        "Tailscale".into()
    } else if interface.starts_with("wg") {
        format!("WireGuard ({interface})")
    } else if interface.starts_with("zt") {
        format!("ZeroTier ({interface})")
    } else {
        format!("VPN ({interface})")
    }
}

/// What a LAN interface is called: Wi-Fi (`wl…`), Ethernet (`en…`, `eth…`) or its name.
pub fn lan_via(interface: &str) -> String {
    if interface.starts_with("wl") {
        "Wi-Fi".into()
    } else if interface.starts_with("en") || interface.starts_with("eth") {
        "Ethernet".into()
    } else {
        interface.into()
    }
}

/// A container or virtual-machine bridge, never the network a device is on.
pub fn is_virtual_bridge(interface: &str) -> bool {
    // Linux's, and Windows' Hyper-V switches ("vEthernet (WSL)", "vEthernet (Default Switch)").
    ["docker", "br-", "virbr", "veth", "lxcbr", "lxdbr", "mpqemubr", "vmnet", "vboxnet", "podman", "cni", "incusbr"]
        .iter()
        .any(|p| interface.starts_with(p))
        || interface.starts_with("vEthernet")
}

/// The primary Wi-Fi or Ethernet interface and its IPv4: the default route's when that is a LAN
/// interface, else the first LAN interface (by name) with a routable IPv4 that is not a bridge.
pub fn lan_address(snapshot: &Snapshot) -> Option<(String, Ipv4Addr)> {
    let mut lans: Vec<(&str, Ipv4Addr)> = snapshot
        .addresses
        .iter()
        .filter(|a| interface_kind(&a.interface) == InterfaceKind::Lan)
        .filter_map(|a| match a.ip {
            IpAddr::V4(v4) if routable_v4(v4, false) => Some((a.interface.as_str(), v4)),
            _ => None,
        })
        .collect();
    lans.sort_by_key(|(interface, _)| *interface);
    let pick = lans
        .iter()
        .find(|(interface, _)| Some(*interface) == snapshot.primary.as_deref())
        .or_else(|| lans.iter().find(|(interface, _)| !is_virtual_bridge(interface)))?;
    Some((pick.0.to_owned(), pick.1))
}

/// One stable global IPv6 (2000::/3) on a LAN interface, the primary one first.
fn stable_global_v6(snapshot: &Snapshot) -> Option<Ipv6Addr> {
    let mut lans: Vec<&Address> = snapshot
        .addresses
        .iter()
        .filter(|a| interface_kind(&a.interface) == InterfaceKind::Lan && !is_virtual_bridge(&a.interface))
        .filter(|a| a.usable_v6())
        .collect();
    lans.sort_by_key(|a| (Some(a.interface.as_str()) != snapshot.primary.as_deref(), a.interface.clone()));
    lans.into_iter().find_map(|a| match a.ip {
        IpAddr::V6(v6) if v6.segments()[0] & 0xe000 == 0x2000 => Some(v6),
        _ => None,
    })
}

/// Not loopback, link-local or unspecified; 100.64/10 (carrier NAT) only on a tunnel.
pub fn routable_v4(v4: Ipv4Addr, on_tunnel: bool) -> bool {
    !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() && (on_tunnel || !is_carrier_nat(v4))
}

fn is_carrier_nat(v4: Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    a == 100 && (64..128).contains(&b)
}

fn is_link_local_v6(v6: Ipv6Addr) -> bool {
    v6.segments()[0] & 0xffc0 == 0xfe80
}

// MARK: Reading the system

/// `IFA_F_TEMPORARY`, as `/proc/net/if_inet6` shows it.
const IFA_F_TEMPORARY: u8 = 0x01;
/// `IFA_F_DEPRECATED`.
const IFA_F_DEPRECATED: u8 = 0x20;

/// `/proc/net/if_inet6`: interface and address → flags.
pub fn parse_if_inet6(text: &str) -> HashMap<(String, Ipv6Addr), u8> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let [hex, _index, _prefix, _scope, flags, name] = f.as_slice() else { return None };
            let ip = Ipv6Addr::from(u128::from_str_radix(hex, 16).ok()?);
            Some((((*name).to_owned(), ip), u8::from_str_radix(flags, 16).ok()?))
        })
        .collect()
}

/// `/proc/net/route`: the default route with the lowest metric, as (interface, gateway).
pub fn parse_default_route(text: &str) -> Option<(String, Ipv4Addr)> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let (name, destination, gateway, flags, metric, mask) =
                (f.first()?, f.get(1)?, f.get(2)?, f.get(3)?, f.get(6)?, f.get(7)?);
            let up = u16::from_str_radix(flags, 16).ok()? & 0x1 != 0;
            if !up || *destination != "00000000" || *mask != "00000000" {
                return None;
            }
            // The kernel prints the address in host order, which is little-endian here.
            let gateway = Ipv4Addr::from(u32::from_str_radix(gateway, 16).ok()?.swap_bytes());
            Some((metric.parse::<u32>().ok()?, (*name).to_owned(), gateway))
        })
        .min_by_key(|(metric, ..)| *metric)
        .map(|(_, name, gateway)| (name, gateway))
}

impl Snapshot {
    /// Reads the network now.
    pub fn read() -> Snapshot {
        let flags = std::fs::read_to_string("/proc/net/if_inet6").map(|t| parse_if_inet6(&t)).unwrap_or_default();
        let addresses = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .map(|i| {
                let ip = i.ip();
                let f = match ip {
                    IpAddr::V6(v6) => flags.get(&(i.name.clone(), v6)).copied().unwrap_or(0),
                    IpAddr::V4(_) => 0,
                };
                Address {
                    interface: i.name,
                    ip,
                    temporary: f & IFA_F_TEMPORARY != 0,
                    deprecated: f & IFA_F_DEPRECATED != 0,
                }
            })
            .collect();
        let route = std::fs::read_to_string("/proc/net/route").ok().and_then(|t| parse_default_route(&t));
        Snapshot {
            addresses,
            primary: route.as_ref().map(|r| r.0.clone()),
            gateway: route.map(|r| r.1).filter(|g| !g.is_unspecified()),
        }
    }

    /// The addresses of `interface`.
    pub fn on(&self, interface: &str) -> impl Iterator<Item = IpAddr> + '_ {
        let interface = interface.to_owned();
        self.addresses.iter().filter(move |a| a.interface == interface).map(|a| a.ip)
    }
}

/// Wakes `changed` (from a thread of its own) whenever an address comes or goes, until its
/// receiver is dropped. Linux tells through netlink, so nothing polls.
pub fn watch(changed: tokio::sync::mpsc::Sender<()>) {
    let spawned = std::thread::Builder::new().name("sill-addresses".into()).spawn(move || {
        let Ok(mut notifier) = if_addrs::IfChangeNotifier::new() else {
            tracing::warn!("addresses: no change notifications; kind 18 follows the network only when a device joins");
            return;
        };
        while !changed.is_closed() {
            match notifier.wait(Some(Duration::from_secs(1))) {
                // A full channel already holds a wake-up.
                Ok(news) if !news.is_empty() => drop(changed.try_send(())),
                // The timeout, a chance to see whether the receiver is gone.
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    tracing::warn!("addresses: change notifications stopped: {e}");
                    return;
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("addresses: no watcher thread: {e}");
    }
}

// MARK: MagicDNS

/// This machine's MagicDNS name and Tailscale addresses, from tailscaled's status JSON: only
/// while MagicDNS is on in the tailnet.
pub fn tailscale_name(status: &serde_json::Value) -> Option<(String, Vec<IpAddr>)> {
    if status.pointer("/CurrentTailnet/MagicDNSEnabled").and_then(serde_json::Value::as_bool) == Some(false) {
        return None;
    }
    let me = status.get("Self")?;
    let name = me.get("DNSName")?.as_str()?.trim_end_matches('.').to_ascii_lowercase();
    let ips =
        me.get("TailscaleIPs")?.as_array()?.iter().filter_map(|v| v.as_str()?.parse().ok()).collect::<Vec<IpAddr>>();
    sill_protocol::address::parse(&name).ok().filter(|p| p.port.is_none())?;
    Some((name, ips))
}

/// The body of an HTTP/1.0 answer when its status is 200.
pub fn http_ok_body(answer: &[u8]) -> Option<&[u8]> {
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let status = answer[..end].split(|b| *b == b'\n').next()?;
    let status = std::str::from_utf8(status).ok()?;
    status.split_whitespace().nth(1).filter(|code| *code == "200")?;
    Some(&answer[end + 4..])
}

/// tailscaled's status, through its local API socket.
async fn tailscale_status() -> Option<serde_json::Value> {
    let ask = async {
        let mut socket = crate::os::tailscale_local_api().await?;
        socket
            .write_all(b"GET /localapi/v0/status?peers=false HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n")
            .await
            .ok()?;
        let mut answer = Vec::new();
        socket.take(1 << 20).read_to_end(&mut answer).await.ok()?;
        serde_json::from_slice(http_ok_body(&answer)?).ok()
    };
    tokio::time::timeout(LOOKUP_BUDGET, ask).await.ok().flatten()
}

/// The Mac's guess at a tunnel's MagicDNS name: the host name, lower-case, in the tailnet's
/// domain (the first search domain under `ts.net`).
pub fn guess_name(host_name: &str, search_domains: &[String]) -> Option<String> {
    let host = host_name.trim().to_ascii_lowercase();
    let domain =
        search_domains.iter().map(|d| d.trim_end_matches('.').to_ascii_lowercase()).find(|d| d.ends_with(".ts.net"))?;
    let name = format!("{host}.{domain}");
    (!host.is_empty() && sill_protocol::address::parse(&name).is_ok()).then_some(name)
}

/// `search` domains from `resolv.conf` text.
pub fn search_domains(resolv_conf: &str) -> Vec<String> {
    resolv_conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("search"))
        .flat_map(|rest| rest.split_whitespace().map(str::to_owned))
        .collect()
}

/// Whether `name` resolves, within the budget, to one of `ours`.
async fn resolves_to(name: &str, ours: &[IpAddr]) -> bool {
    let lookup = tokio::net::lookup_host((name, 0));
    match tokio::time::timeout(LOOKUP_BUDGET, lookup).await {
        Ok(Ok(found)) => found.map(|a: SocketAddr| a.ip()).any(|ip| ours.contains(&ip)),
        _ => false,
    }
}

/// Each Tailscale interface's MagicDNS name: tailscaled's own, else the guess when it resolves
/// to the interface's address.
pub async fn magic_dns(snapshot: &Snapshot) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let interfaces: Vec<String> = tunnels(snapshot)
        .into_iter()
        .map(|(interface, _)| interface)
        .filter(|i| i.to_ascii_lowercase().starts_with("tailscale"))
        .collect();
    if interfaces.is_empty() {
        return out;
    }
    if let Some((name, ips)) = tailscale_status().await.as_ref().and_then(tailscale_name) {
        if let Some(interface) = interfaces.iter().find(|i| snapshot.on(i).any(|ip| ips.contains(&ip))) {
            out.insert(interface.clone(), name);
            return out;
        }
    }
    let host_name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let domains = search_domains(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default());
    let Some(name) = guess_name(&host_name, &domains) else { return out };
    for interface in interfaces {
        let ours: Vec<IpAddr> = snapshot.on(&interface).collect();
        if resolves_to(&name, &ours).await {
            out.insert(interface, name);
            break;
        }
    }
    out
}

// MARK: The router

/// What the router said about the public address (`RouterAddress`'s results).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Router {
    /// Not asked (the internet switch is off).
    Off,
    /// The public IPv4.
    Address(Ipv4Addr),
    /// The router's own outside address is carrier NAT (100.64/10): the internet cannot reach it.
    CarrierNat,
    /// A private outside address: a second router in front of this one.
    DoubleNat,
    /// No NAT-PMP answer (many routers speak only UPnP, or neither).
    NoAnswer,
}

impl Router {
    /// The address, when there is one to list.
    pub fn address(self) -> Option<Ipv4Addr> {
        match self {
            Router::Address(a) => Some(a),
            _ => None,
        }
    }
}

/// NAT-PMP's port on the gateway.
pub const NAT_PMP_PORT: u16 = 5351;
/// A NAT-PMP external address request: version 0, opcode 0.
pub const NAT_PMP_REQUEST: [u8; 2] = [0, 0];

/// Reads a NAT-PMP external address answer (version 0, opcode 128, result, epoch, address).
pub fn nat_pmp_answer(answer: &[u8]) -> Router {
    let Some(bytes) = answer.get(..12) else { return Router::NoAnswer };
    if bytes[0] != 0 || bytes[1] != 128 || u16::from_be_bytes([bytes[2], bytes[3]]) != 0 {
        return Router::NoAnswer;
    }
    let address = Ipv4Addr::new(bytes[8], bytes[9], bytes[10], bytes[11]);
    if is_carrier_nat(address) {
        Router::CarrierNat
    } else if address.is_private() || address.is_link_local() || address.is_unspecified() {
        Router::DoubleNat
    } else {
        Router::Address(address)
    }
}

/// Asks `gateway` for its public address, retrying as RFC 6886 says (250 ms, doubling), four
/// times in all.
pub async fn router_address(gateway: Ipv4Addr) -> Router {
    let Ok(socket) = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else { return Router::NoAnswer };
    if socket.connect((gateway, NAT_PMP_PORT)).await.is_err() {
        return Router::NoAnswer;
    }
    let mut wait = Duration::from_millis(250);
    let mut buffer = [0u8; 16];
    for _ in 0..4 {
        if socket.send(&NAT_PMP_REQUEST).await.is_err() {
            return Router::NoAnswer;
        }
        match tokio::time::timeout(wait, socket.recv(&mut buffer)).await {
            Ok(Ok(n)) => return nat_pmp_answer(&buffer[..n]),
            // ICMP port unreachable: nothing listens.
            Ok(Err(_)) => return Router::NoAnswer,
            Err(_) => wait *= 2,
        }
    }
    Router::NoAnswer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(interface: &str, ip: &str) -> Address {
        Address { interface: interface.into(), ip: ip.parse().unwrap(), temporary: false, deprecated: false }
    }

    fn hosts(list: &[MacAddress]) -> Vec<String> {
        list.iter()
            .map(|m| format!("{}{}/{}/{}", m.host, m.port.map(|p| format!(":{p}")).unwrap_or_default(), m.kind, m.via))
            .collect()
    }

    /// This machine as `ip addr` showed it: Wi-Fi with a stable and a temporary global IPv6,
    /// Tailscale, a multipass bridge and docker, both down.
    fn laptop() -> Snapshot {
        let mut temporary = a("wlp2s0", "2001:db8:1:2:8005:d362:36ab:ddde");
        temporary.temporary = true;
        Snapshot {
            addresses: vec![
                a("lo", "127.0.0.1"),
                a("lo", "::1"),
                a("wlp2s0", "192.168.1.20"),
                temporary,
                a("wlp2s0", "2001:db8:1:2:1b12:a085:6b39:15ef"),
                a("wlp2s0", "fe80::d50e:7e1b:2454:ad6d"),
                a("tailscale0", "100.64.0.7"),
                a("tailscale0", "fd7a:115c:a1e0::7"),
                a("tailscale0", "fe80::9836:6d9e:42b8:1230"),
                a("mpqemubrzone1", "10.193.184.1"),
                a("docker0", "172.17.0.1"),
            ],
            primary: Some("wlp2s0".into()),
            gateway: Some(Ipv4Addr::new(192, 168, 1, 1)),
        }
    }

    #[test]
    fn tailscale_then_the_wi_fi_and_nothing_else() {
        let mut input = Input { snapshot: laptop(), ..Input::default() };
        assert_eq!(
            hosts(&build(&input)),
            ["100.64.0.7/vpn/Tailscale", "fd7a:115c:a1e0::7/vpn/Tailscale", "192.168.1.20/lan/Wi-Fi"]
        );
        input.magic_dns.insert("tailscale0".into(), "workstation.tail1234.ts.net".into());
        assert_eq!(build(&input)[0].host, "workstation.tail1234.ts.net", "the name first");
        assert_eq!(build(&input).len(), 4);
    }

    #[test]
    fn the_internet_switch_adds_the_name_the_router_and_one_stable_ipv6() {
        let input = Input {
            snapshot: laptop(),
            internet: true,
            address_name: sill_protocol::address::parse("home.example.net:17455").ok(),
            router: Some(Ipv4Addr::new(203, 0, 113, 9)),
            ..Input::default()
        };
        assert_eq!(
            hosts(&build(&input))[3..],
            [
                "home.example.net:17455/internet/Address name",
                "203.0.113.9/internet/Router",
                "2001:db8:1:2:1b12:a085:6b39:15ef/internet/IPv6"
            ],
            "the temporary IPv6 is never listed"
        );
    }

    #[test]
    fn carrier_nat_tunnels_bridges_and_the_cap() {
        // 100.64/10 on a LAN interface is the carrier's, not a VPN's.
        let snapshot = Snapshot {
            addresses: vec![
                a("enp3s0", "100.70.1.2"),
                a("docker0", "172.17.0.1"),
                a("wg0", "10.8.0.2"),
                a("tun0", "10.9.0.3"),
            ],
            primary: None,
            gateway: None,
        };
        let input = Input { snapshot, ..Input::default() };
        assert_eq!(
            hosts(&build(&input)),
            ["10.9.0.3/vpn/VPN (tun0)", "10.8.0.2/vpn/WireGuard (wg0)"],
            "no LAN: bridges and carrier NAT"
        );

        // A default route through a bridge is still the primary; with none, a bridge is never picked.
        let mut snapshot = laptop();
        snapshot.primary = None;
        assert_eq!(lan_address(&snapshot).unwrap().0, "wlp2s0");

        let many = Snapshot {
            addresses: (1..=20).map(|i| a("tun0", &format!("10.0.0.{i}"))).collect(),
            ..Snapshot::default()
        };
        assert_eq!(build(&Input { snapshot: many, ..Input::default() }).len(), MAX_COUNT);
    }

    #[test]
    fn proc_files() {
        let inet6 = "00000000000000000000000000000001 01 80 10 80       lo\n\
                     20010db8000100028005d36236abddde 03 40 00 01  wlp2s0\n\
                     fe80000000000000d50e7e1b2454ad6d 03 40 20 80  wlp2s0\n";
        let flags = parse_if_inet6(inet6);
        assert_eq!(flags[&("wlp2s0".into(), "2001:db8:1:2:8005:d362:36ab:ddde".parse().unwrap())], IFA_F_TEMPORARY);
        assert_eq!(flags.len(), 3);
        let route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                     wlp2s0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                     enp3s0\t00000000\t0100000A\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                     mpqemubrzone1\t00B8C10A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(
            parse_default_route(route),
            Some(("enp3s0".into(), Ipv4Addr::new(10, 0, 0, 1))),
            "the lowest metric"
        );
        assert_eq!(
            parse_default_route(&route.replace("enp3s0\t00000000\t0100000A\t0003\t0\t0\t100", "x\t1\t1\t1\t0\t0\t1")),
            Some(("wlp2s0".into(), Ipv4Addr::new(192, 168, 1, 1)))
        );
    }

    #[test]
    fn magic_dns_from_tailscaled_or_the_guess() {
        let status: serde_json::Value = serde_json::from_str(
            r#"{"Self":{"DNSName":"Workstation.tail1234.ts.net.","TailscaleIPs":["100.64.0.7","fd7a:115c:a1e0::7"]},
                "CurrentTailnet":{"MagicDNSEnabled":true}}"#,
        )
        .unwrap();
        let (name, ips) = tailscale_name(&status).unwrap();
        assert_eq!(name, "workstation.tail1234.ts.net");
        assert_eq!(ips.len(), 2);
        let mut off = status.clone();
        off["CurrentTailnet"]["MagicDNSEnabled"] = false.into();
        assert_eq!(tailscale_name(&off), None, "no name while MagicDNS is off");

        let answer = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
        assert_eq!(http_ok_body(answer), Some(&b"{\"a\":1}"[..]));
        assert_eq!(http_ok_body(b"HTTP/1.0 403 Forbidden\r\n\r\nno"), None);

        let domains = search_domains("nameserver 127.0.0.53\nsearch lan tail1234.ts.net.\n");
        assert_eq!(domains, ["lan", "tail1234.ts.net."]);
        assert_eq!(guess_name("Desk\n", &domains).as_deref(), Some("desk.tail1234.ts.net"));
        assert_eq!(guess_name("box", &["lan".into()]), None, "no tailnet domain");
    }

    #[test]
    fn nat_pmp_answers() {
        let answer = |result: u16, ip: [u8; 4]| {
            let mut b = vec![0, 128];
            b.extend_from_slice(&result.to_be_bytes());
            b.extend_from_slice(&7u32.to_be_bytes());
            b.extend_from_slice(&ip);
            b
        };
        assert_eq!(nat_pmp_answer(&answer(0, [203, 0, 113, 9])), Router::Address(Ipv4Addr::new(203, 0, 113, 9)));
        assert_eq!(nat_pmp_answer(&answer(0, [100, 72, 0, 1])), Router::CarrierNat);
        assert_eq!(nat_pmp_answer(&answer(0, [192, 168, 0, 2])), Router::DoubleNat);
        assert_eq!(nat_pmp_answer(&answer(3, [203, 0, 113, 9])), Router::NoAnswer, "a result code");
        assert_eq!(nat_pmp_answer(&[0, 128, 0]), Router::NoAnswer, "short");
    }
}
