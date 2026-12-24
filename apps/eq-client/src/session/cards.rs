use std::net::Ipv4Addr;

fn short_name(_: Option<&str>) -> String {
    "EQCLIENT".into()
}

#[derive(Clone, Copy)]
struct Adapter {
    index: u32,
    hardware: bool,
    virtual_device: bool,
    kind: u32,
    status: u32,
}

impl Adapter {
    fn eligible(self) -> bool {
        self.index > 0
    }
}

fn linux_card(_device: bool, _running: bool, _tunnel: bool) -> bool {
    false
}

fn with_loopback(_: Option<Vec<Ipv4Addr>>) -> Vec<Ipv4Addr> {
    Vec::new()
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
            Adapter { status: 2, ..card },
            Adapter { kind: 131, ..card },
            Adapter { kind: 24, ..card },
        ] {
            assert!(!other.eligible());
        }
    }

    #[test]
    fn linux_requires_a_device_and_a_running_non_tunnel_interface() {
        assert!(linux_card(true, true, false));
        assert!(!linux_card(false, true, false));
        assert!(!linux_card(true, false, false));
        assert!(!linux_card(true, true, true));
    }

    #[test]
    fn failed_or_bridged_enumeration_leaves_the_connection_fallback_to_the_sdk() {
        assert!(with_loopback(None).is_empty());
        assert!(with_loopback(Some(vec![])).is_empty());
        assert!(with_loopback(Some(vec![Ipv4Addr::UNSPECIFIED])).is_empty());
        let wired = Ipv4Addr::new(192, 0, 2, 1);
        let wifi = Ipv4Addr::new(198, 51, 100, 2);
        assert_eq!(
            with_loopback(Some(vec![wired, wifi])),
            [wired, wifi, Ipv4Addr::LOCALHOST]
        );
    }
}
