//! WMI can wait indefinitely. Overlap the first read with session
//! startup, then give each later world login a new bounded read.
use super::{Adapter, with_loopback};
use std::{
    net::Ipv4Addr,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

type Cards = Vec<Vec<Ipv4Addr>>;
type ReadCards = Arc<dyn Fn() -> Option<Cards> + Send + Sync>;
const WAIT: Duration = Duration::from_secs(2);

pub(in crate::session) struct Reader {
    first: Mutex<Option<mpsc::Receiver<Option<Cards>>>>,
    read_cards: ReadCards,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reader")
    }
}

impl Reader {
    pub(in crate::session) fn start() -> Self {
        Self::spawn(card_addresses)
    }

    fn spawn(read: impl Fn() -> Option<Cards> + Send + Sync + 'static) -> Self {
        let read_cards: ReadCards = Arc::new(read);
        Self {
            first: Mutex::new(Some(Self::begin(read_cards.clone()))),
            read_cards,
        }
    }

    fn begin(read: ReadCards) -> mpsc::Receiver<Option<Cards>> {
        let (send, receive) = mpsc::channel();
        // A failed spawn drops the sender, just like a failed read.
        let _ = std::thread::Builder::new()
            .name("network cards".into())
            .spawn(move || {
                let _ = send.send(read());
            });
        receive
    }

    fn read(&self) -> Option<Cards> {
        // Drop this login's receiver on timeout so a late answer can never
        // reach the next login. The provider guards against overlapping reads.
        let first = eq_client_core::locks::lock(&self.first).take();
        first
            .unwrap_or_else(|| Self::begin(self.read_cards.clone()))
            .recv_timeout(WAIT)
            .ok()
            .flatten()
    }

    pub(in crate::session) fn login_ipv4(&self) -> Vec<Ipv4Addr> {
        with_loopback(
            self.read()
                .map(|cards| cards.into_iter().flatten().collect()),
        )
    }
}

fn card_addresses() -> Option<Cards> {
    // A stalled provider must not accumulate a new blocked thread at each login.
    static READING: Mutex<()> = Mutex::new(());
    #[derive(serde::Deserialize)]
    struct Address {
        #[serde(rename = "IPAddress")]
        address: String,
    }
    let _reading = READING.try_lock().ok()?;
    let connection = wmi::WMIConnection::with_namespace_path(r"ROOT\StandardCimv2").ok()?;
    let adapters: Vec<Adapter> = connection
        .raw_query(
            "SELECT InterfaceIndex, HardwareInterface, Virtual, InterfaceType, \
                    InterfaceOperationalStatus FROM MSFT_NetAdapter",
        )
        .ok()?;
    let mut result = Vec::new();
    let eligible = adapters.into_iter().filter(|a| a.eligible());
    for adapter in eligible {
        let query = format!(
            "SELECT IPAddress FROM MSFT_NetIPAddress WHERE AddressFamily = 2 AND InterfaceIndex = {}",
            adapter.index
        );
        let rows: Vec<Address> = connection.raw_query(query).ok()?;
        let addresses = rows.into_iter().map(|row| row.address.parse().ok());
        result.push(addresses.collect::<Option<Vec<_>>>()?);
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_world_login_gets_its_own_read_even_after_a_failure() {
        let first = Ipv4Addr::new(192, 0, 2, 1);
        let next = Ipv4Addr::new(198, 51, 100, 2);
        let reads = Mutex::new([Some(first), Some(next), None, Some(first)].into_iter());
        let reader = Reader::spawn(move || {
            let result = reads.lock().unwrap().next().unwrap();
            result.map(|address| vec![vec![address]])
        });
        assert_eq!(reader.login_ipv4(), [first, Ipv4Addr::LOCALHOST]);
        assert_eq!(reader.login_ipv4(), [next, Ipv4Addr::LOCALHOST]);
        assert_eq!(reader.login_ipv4(), Vec::<Ipv4Addr>::new());
        assert_eq!(reader.login_ipv4(), [first, Ipv4Addr::LOCALHOST]);
    }

    #[test]
    fn cancelling_before_world_login_discards_the_unfinished_read() {
        let (release, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (done, finished) = mpsc::channel();
        let old = Reader::spawn(move || {
            let _ = blocked.lock().unwrap().recv_timeout(WAIT * 3);
            done.send(()).unwrap();
            Some(vec![vec![Ipv4Addr::new(192, 0, 2, 1)]])
        });
        drop(old);
        let current = Ipv4Addr::new(198, 51, 100, 2);
        let new = Reader::spawn(move || Some(vec![vec![current]]));
        release.send(()).unwrap();
        finished.recv_timeout(WAIT).unwrap();
        assert_eq!(new.login_ipv4(), [current, Ipv4Addr::LOCALHOST]);
    }

    #[test]
    fn a_stalled_card_reader_does_not_hold_login_or_change_a_later_answer() {
        let (release, blocked) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let blocked = Mutex::new(Some(blocked));
        let reader = Reader::spawn(move || {
            // Only the first read stalls. The next read fails, so even
            // after the late result arrives it must use the fallback.
            let blocked = blocked.lock().unwrap().take()?;
            // The longer guard also frees a broken implementation.
            let _ = blocked.recv_timeout(WAIT * 3);
            done.send(()).unwrap();
            Some(vec![vec![Ipv4Addr::new(192, 0, 2, 1)]])
        });
        assert_eq!(reader.login_ipv4(), Vec::<Ipv4Addr>::new());
        release.send(()).unwrap();
        finished.recv_timeout(WAIT).unwrap();
        assert_eq!(reader.login_ipv4(), Vec::<Ipv4Addr>::new());
    }

    #[test]
    fn a_completed_read_preserves_card_order_and_a_failed_read_uses_the_fallback() {
        let first = Ipv4Addr::new(192, 0, 2, 1);
        let second = Ipv4Addr::new(198, 51, 100, 2);
        let reader = Reader::spawn(move || Some(vec![vec![first], vec![], vec![second]]));
        for _ in 0..2 {
            assert_eq!(reader.login_ipv4(), [first, second, Ipv4Addr::LOCALHOST]);
        }
        assert!(!format!("{reader:?}").contains(&first.to_string()));
        assert_eq!(Reader::spawn(|| None).login_ipv4(), Vec::<Ipv4Addr>::new());
    }

    #[test]
    #[ignore = "requires a Windows PC with network cards and WMI"]
    fn count_windows_cards_and_addresses() {
        let start = std::time::Instant::now();
        let cards = Reader::start()
            .read()
            .expect("card read failed or timed out");
        let count = cards
            .iter()
            .flatten()
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
            .count();
        println!(
            "cards={} addresses={count} ms={}",
            cards.len(),
            start.elapsed().as_millis()
        );
    }
}
