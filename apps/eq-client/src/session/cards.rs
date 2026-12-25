//! Local facts for the P99 login record. Never log the addresses.
use std::net::Ipv4Addr;

/// Linux host names may have a domain and need not be exported in the
/// environment. `Client::new` does the uppercasing on all systems.
#[cfg(any(target_os = "linux", test))]
fn short_name(name: Option<&str>) -> String {
    let label = name
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default();
    let clean: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .skip_while(|c| *c == '-')
        .take(15)
        .collect();
    let short = clean.trim_end_matches('-');
    if short.is_empty() || short.eq_ignore_ascii_case("localhost") {
        "EQCLIENT".into()
    } else {
        short.into()
    }
}

#[cfg(target_os = "linux")]
pub(super) fn computer_name() -> String {
    let name = nix::unistd::gethostname().ok();
    short_name(
        name.as_deref()
            .map(std::ffi::OsStr::to_string_lossy)
            .as_deref(),
    )
}

#[cfg(not(target_os = "linux"))]
pub(super) fn computer_name() -> String {
    let name = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME"));
    super::identity_field(name.ok(), "EQCLIENT")
}

/// A labelled departure `physical-login-addresses`. Include only active
/// physical Ethernet and Wi-Fi cards, even if a software adapter has an IP.
pub(super) fn login_ipv4() -> Vec<Ipv4Addr> {
    with_loopback(card_addresses())
}

fn with_loopback(cards: Option<Vec<Ipv4Addr>>) -> Vec<Ipv4Addr> {
    let mut addresses = cards.unwrap_or_default();
    addresses.retain(|ip| !ip.is_unspecified() && !ip.is_loopback());
    // A virtual switch can own the only LAN address. Without an address
    // on a card, leave the connection fallback to the SDK.
    if !addresses.is_empty() {
        addresses.push(Ipv4Addr::LOCALHOST);
    }
    addresses
}

// MSFT_NetAdapter exposes the Windows hardware and operational flags
// without a raw pointer to MIB_IF_ROW2. Never guess from adapter names.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, serde::Deserialize)]
struct Adapter {
    #[serde(rename = "InterfaceIndex")]
    index: u32,
    #[serde(rename = "HardwareInterface")]
    hardware: bool,
    #[serde(rename = "Virtual")]
    virtual_device: bool,
    #[serde(rename = "InterfaceType")]
    kind: u32,
    #[serde(rename = "InterfaceOperationalStatus")]
    status: u32,
}

#[cfg(any(windows, test))]
impl Adapter {
    fn eligible(self) -> bool {
        // IfOperStatusUp, IF_TYPE_ETHERNET_CSMACD and IF_TYPE_IEEE80211.
        self.index != 0
            && self.hardware
            && !self.virtual_device
            && self.status == 1
            && matches!(self.kind, 6 | 71)
    }
}

#[cfg(windows)]
fn card_addresses() -> Option<Vec<Ipv4Addr>> {
    #[derive(serde::Deserialize)]
    struct Address {
        #[serde(rename = "IPAddress")]
        address: String,
    }
    let connection = wmi::WMIConnection::with_namespace_path(r"ROOT\StandardCimv2").ok()?;
    let adapters: Vec<Adapter> = connection
        .raw_query(
            "SELECT InterfaceIndex, HardwareInterface, Virtual, InterfaceType, \
                    InterfaceOperationalStatus FROM MSFT_NetAdapter",
        )
        .ok()?;
    let mut result = Vec::new();
    for adapter in adapters.into_iter().filter(|a| a.eligible()) {
        let query = format!(
            "SELECT IPAddress FROM MSFT_NetIPAddress WHERE AddressFamily = 2 AND InterfaceIndex = {}",
            adapter.index
        );
        let rows: Vec<Address> = connection.raw_query(query).ok()?;
        for row in rows {
            result.push(row.address.parse().ok()?);
        }
    }
    Some(result)
}

#[cfg(any(target_os = "linux", test))]
fn linux_card(device: bool, kind: Option<&str>, running: bool, tunnel: bool) -> bool {
    // Linux reports ARPHRD_ETHER for Ethernet and ordinary Wi-Fi.
    device && kind.map(str::trim) == Some("1") && running && !tunnel
}

#[cfg(target_os = "linux")]
fn card_addresses() -> Option<Vec<Ipv4Addr>> {
    use nix::net::if_::InterfaceFlags as Flags;
    let mut result = Vec::new();
    for row in nix::ifaddrs::getifaddrs().ok()? {
        let Some(address) = row.address.as_ref().and_then(|a| a.as_sockaddr_in()) else {
            continue;
        };
        let path = std::path::Path::new("/sys/class/net").join(row.interface_name);
        if linux_card(
            path.join("device").is_dir(),
            std::fs::read_to_string(path.join("type")).ok().as_deref(),
            row.flags.contains(Flags::IFF_UP | Flags::IFF_RUNNING),
            row.flags
                .intersects(Flags::IFF_LOOPBACK | Flags::IFF_POINTOPOINT),
        ) {
            result.push(address.ip());
        }
    }
    Some(result)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn card_addresses() -> Option<Vec<Ipv4Addr>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_uses_the_short_system_name_before_the_sdk_uppercases_it() {
        for (input, wanted) in [
            ("sample-box.home", "sample-box"),
            ("--desk_top-42--", "desktop-42"),
            ("abcdefghijklmnop.example", "abcdefghijklmno"),
            ("abcdefghijklmn-tail", "abcdefghijklmn"),
            ("--a-b-ç-.local", "a-b"),
            ("localhost.localdomain", "EQCLIENT"),
            ("LoCaLhOsT", "EQCLIENT"),
            ("_-.example", "EQCLIENT"),
            ("", "EQCLIENT"),
        ] {
            assert_eq!(short_name(Some(input)), wanted);
        }
        assert_eq!(short_name(None), "EQCLIENT");
    }

    #[test]
    fn windows_requires_connected_hardware_and_ethernet_or_wireless() {
        let card = Adapter {
            index: 3,
            hardware: true,
            virtual_device: false,
            kind: 6,
            status: 1,
        };
        assert!(card.eligible());
        assert!(Adapter { kind: 71, ..card }.eligible());
        for other in [
            Adapter {
                hardware: false,
                ..card
            },
            Adapter {
                virtual_device: true,
                ..card
            },
            Adapter { index: 0, ..card },
            Adapter { status: 2, ..card },
            Adapter { kind: 131, ..card },
            Adapter { kind: 24, ..card },
        ] {
            assert!(!other.eligible());
        }
    }

    #[test]
    fn linux_requires_a_device_and_a_running_non_tunnel_interface() {
        assert!(linux_card(true, Some("1\n"), true, false));
        assert!(!linux_card(false, Some("1"), true, false));
        assert!(!linux_card(true, Some("1"), false, false));
        assert!(!linux_card(true, Some("1"), true, true));
        assert!(!linux_card(true, Some("768"), true, false));
        assert!(!linux_card(true, None, true, false));
    }

    #[test]
    fn failed_or_bridged_enumeration_leaves_the_connection_fallback_to_the_sdk() {
        assert_eq!(with_loopback(None), Vec::<Ipv4Addr>::new());
        assert_eq!(with_loopback(Some(vec![])), Vec::<Ipv4Addr>::new());
        assert_eq!(
            with_loopback(Some(vec![Ipv4Addr::UNSPECIFIED])),
            Vec::<Ipv4Addr>::new()
        );
        assert_eq!(
            with_loopback(Some(vec![Ipv4Addr::LOCALHOST])),
            Vec::<Ipv4Addr>::new()
        );
        let wired = Ipv4Addr::new(192, 0, 2, 1);
        let wifi = Ipv4Addr::new(198, 51, 100, 2);
        assert_eq!(
            with_loopback(Some(vec![wired, wifi])),
            [wired, wifi, Ipv4Addr::LOCALHOST]
        );
    }
}
