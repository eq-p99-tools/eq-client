//! This machine's weekly account for a Titanium world that is owed one
//! (eq-network's `sysinfo`), as the official client gives it on Windows.
//!
//! The session asks for it from its own thread, only when a report is due:
//! the processor and memory are read then, and the display and adapter come
//! from the snapshot the window keeps ([`DisplaySnapshot`]), so nothing here
//! calls the windowing or graphics libraries. All platforms use the
//! Windows 11 profile. The program's 32-bit limits are inferred from
//! matching Windows measurements. Other platforms supply their own
//! processor and adapter descriptions where available.
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    Machine, SysInfo, WindowsVersion,
    machine::{Display, DisplaySnapshot},
};
use std::path::PathBuf;

#[cfg(any(
    test,
    all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64"))
))]
mod brand;

#[cfg(windows)]
mod platform {
    /// The adapter's name, which on Windows is the driver's own string, as
    /// the official client sends it.
    pub(super) fn adapter_name(name: &str) -> &str {
        name
    }
}

#[cfg(not(windows))]
mod platform {
    /// The adapter's name without the details Mesa adds in brackets after
    /// it, such as `(RADV NAVI21)`, which no Windows driver sends. A
    /// bracket inside a word, as in `Intel(R)`, is part of the name.
    pub(super) fn adapter_name(name: &str) -> &str {
        name.split_once(" (").map_or(name, |(card, _)| card)
    }
}

/// Two different cards returned this same Direct3D 9 estimate in
/// windowed 32-bit programs on Windows 11. Using it as a ceiling for
/// Titanium is inferred. It does not measure the card's installed RAM.
const TEXTURE_MEMORY: u32 = 0xfff0_0000;

/// The three format checks (A4R4G4B4, DXT1, DXT3), the official engine's
/// Direct3D 9 capability answers, which every adapter of the last twenty
/// years gives; not a fact this client measures (6.293).
const FORMATS: [u8; 3] = [1, 1, 1];

/// The colour depth, 32 in every record watched (both captures).
const COLOR_DEPTH: u32 = 32;

/// The host's machine, for the session's weekly report.
#[derive(Debug)]
pub struct HostMachine {
    /// The installed client, whose own files hold the official stamp.
    client: InstalledClient,
    install: PathBuf,
    /// This client's settings directory, where its own stamp is kept.
    settings: Option<PathBuf>,
    display: DisplaySnapshot,
    #[cfg(windows)]
    cards: Option<super::cards::Reader>,
}

impl HostMachine {
    /// The machine for a session of `client`'s generation on `install`,
    /// keeping its stamp in `settings`, with the window's `display`.
    pub const fn new(
        client: InstalledClient,
        install: PathBuf,
        settings: Option<PathBuf>,
        display: DisplaySnapshot,
        #[cfg(windows)] cards: Option<super::cards::Reader>,
    ) -> Self {
        Self {
            client,
            install,
            settings,
            display,
            #[cfg(windows)]
            cards,
        }
    }
}

impl Machine for HostMachine {
    /// The login list is independent of the weekly report date.
    fn login_ipv4(&self) -> Vec<std::net::Ipv4Addr> {
        #[cfg(windows)]
        return self
            .cards
            .as_ref()
            .map_or_else(Vec::new, super::cards::Reader::login_ipv4);
        #[cfg(not(windows))]
        super::cards::login_ipv4()
    }

    /// This client's own stamp where it has one, else the installed
    /// client's (`eqclient.ini`, then `defaults.ini`), else none.
    fn last_reported(&self) -> u64 {
        self.settings
            .as_deref()
            .and_then(eq_client_assets::ui::own_last_sysinfo_date)
            .or_else(|| self.client.settings(&self.install).last_sysinfo_date())
            .unwrap_or(0)
    }

    fn measure(&self) -> SysInfo {
        let (cpu, total_mb) = processor_and_memory();
        account(&cpu, total_mb, &self.display.get())
    }
}

/// The machine's current measurements for the weekly report.
fn account(cpu: &str, total_mb: u32, display: &Display) -> SysInfo {
    let (desktop_width, desktop_height, refresh_hz) = display.desktop;
    let (screen_width, screen_height) = display.window;
    let windows = WindowsVersion::Windows11;
    SysInfo {
        windows,
        cpu: cpu.to_owned(),
        physical_mb: windows.physical_mb(total_mb),
        virtual_mb: WindowsVersion::VIRTUAL_MB,
        color_depth: COLOR_DEPTH,
        desktop_width,
        desktop_height,
        screen_width,
        screen_height,
        refresh_hz,
        texture_memory: TEXTURE_MEMORY,
        formats: FORMATS,
        // The renderer's adapter name, cut to its field by the record.
        adapter: platform::adapter_name(&display.adapter).to_owned(),
        device: String::new(),
    }
}

/// Keep the CPU brand through its first NUL. The original copies all
/// three brand leaves and keeps spaces on either side of the name.
fn processor_and_memory() -> (String, u32) {
    let Ok(mut system) = sysinfo::System::new() else {
        return (String::new(), 0);
    };
    system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
    let memory = ceil_megabytes(system.total_memory());
    #[cfg(all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64")))]
    if let Some(name) = brand::read() {
        return (name, memory);
    }
    system.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
    let brand = system
        .cpus()
        .first()
        .map(|cpu| cpu.brand().to_owned())
        .unwrap_or_default();
    (brand, memory)
}

/// Round physical memory up once, including any partial megabyte.
fn ceil_megabytes(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(1024 * 1024)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display() -> Display {
        Display {
            desktop: (1920, 1080, 60),
            window: (1280, 720),
            adapter: "Test Adapter".into(),
        }
    }

    #[test]
    fn the_report_uses_the_window_and_the_programs_memory_limits() {
        let record = account("  Test CPU   ", 65_536, &display());
        assert_eq!(record.windows, WindowsVersion::Windows11);
        assert_eq!(record.cpu, "  Test CPU   ");
        // Large machines reach the 32-bit program limits.
        assert_eq!((record.physical_mb, record.virtual_mb), (2048, 2048));
        assert_eq!(record.color_depth, 32);
        assert_eq!((record.desktop_width, record.desktop_height), (1920, 1080));
        assert_eq!((record.screen_width, record.screen_height), (1280, 720));
        assert_eq!(record.refresh_hz, 60);
        assert_eq!(record.texture_memory, 0xfff0_0000);
        assert_eq!(record.formats, [1, 1, 1]);
        assert_eq!(record.adapter, "Test Adapter");
        assert_eq!(record.device, "");
        // Check the host and the SDK together with distinct dimensions.
        let bytes = record.encode().body;
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!((word(88), word(92)), (1280, 720));
        assert_eq!((word(104), word(108), word(112)), (1920, 1080, 60));
        assert!(bytes[25..].starts_with(b"  Test CPU   \0"));
        // Less physical RAM does not shrink the virtual address space.
        let small = account("", 1500, &display());
        assert_eq!((small.physical_mb, small.virtual_mb), (1500, 2048));
    }

    #[cfg(not(windows))]
    #[test]
    fn the_adapter_goes_without_the_details_mesa_adds() {
        for (name, sent) in [
            (
                "AMD Radeon RX 6800 XT (RADV NAVI21)",
                "AMD Radeon RX 6800 XT",
            ),
            (
                "Intel(R) UHD Graphics 620 (KBL GT2)",
                "Intel(R) UHD Graphics 620",
            ),
            ("NVIDIA GeForce RTX 3080", "NVIDIA GeForce RTX 3080"),
            ("", ""),
        ] {
            assert_eq!(platform::adapter_name(name), sent);
        }
    }

    #[test]
    fn memory_is_whole_megabytes_rounded_up() {
        assert_eq!(ceil_megabytes(2_147_483_649), 2049);
        assert_eq!(ceil_megabytes(1_073_741_824), 1024);
        assert_eq!(ceil_megabytes(1), 1);
        assert_eq!(ceil_megabytes(0), 0);
        assert_eq!(ceil_megabytes(u64::MAX), u32::MAX);
    }

    #[test]
    fn our_own_stamp_wins_over_the_installed_clients() {
        let root = std::env::temp_dir().join(format!("eq-machine-{}", std::process::id()));
        let (install, ours) = (root.join("install"), root.join("settings"));
        std::fs::create_dir_all(&install).expect("install");
        let machine = |settings: Option<PathBuf>| {
            HostMachine::new(
                InstalledClient::Titanium,
                install.clone(),
                settings,
                DisplaySnapshot::default(),
                #[cfg(windows)]
                None,
            )
        };
        assert_eq!(machine(Some(ours.clone())).last_reported(), 0);
        std::fs::write(
            install.join("eqclient.ini"),
            "[Defaults]\nLastSysInfoDate=5\n",
        )
        .expect("ini");
        assert_eq!(machine(Some(ours.clone())).last_reported(), 5);
        eq_client_assets::ui::keep_last_sysinfo_date(&ours, 9).expect("ours");
        assert_eq!(machine(Some(ours)).last_reported(), 9);
        assert_eq!(machine(None).last_reported(), 5);
        std::fs::remove_dir_all(&root).expect("cleaned");
    }
}
