//! One operator-specified private test character, never selected over control.
use clap::Parser;
use eq_network::client::{Client, ClientConfig, ClientIdentity, ServerProtocol};
use std::path::PathBuf;
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Args {
    /// Enable one private `EQEmu` session. Requires `EQ_AGENT_CONTROL=1`.
    #[arg(long, required = true)]
    pub local_test: bool,
    /// New private directory for the same local exchange used by ma-agent.
    #[arg(long)]
    pub script_control: PathBuf,
    /// Read spell data and prepare static collision from the selected installation.
    #[arg(long)]
    pub eq_dir: Option<PathBuf>,
    /// Allow guarded movement requests on supported dry static terrain.
    #[arg(long, requires = "eq_dir")]
    pub allow_movement: bool,
    /// Time before requesting normal camp once, measured from world admission.
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub seconds: u64,
}

type Checked<T> = Result<T, &'static str>;

impl Args {
    pub fn client(&self, read: impl Fn(&str) -> Option<String>) -> Checked<Client> {
        if !self.local_test
            || read("EQ_AGENT_CONTROL").as_deref() != Some("1")
            || read("EQ_PROTOCOL").as_deref() != Some("eqemu")
        {
            return Err("requires --local-test, EQ_AGENT_CONTROL=1 and EQ_PROTOCOL=eqemu");
        }
        let field = |key| {
            read(key)
                .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                .ok_or("missing or invalid test session configuration")
        };
        let host = field("EQ_LOGIN_HOST")?;
        let port = field("EQ_LOGIN_PORT")?
            .parse::<u16>()
            .ok()
            .filter(|n| *n != 0)
            .ok_or("invalid login port")?;
        let server = field("EQ_SERVER")?;
        let character = field("EQ_CHARACTER")?;
        let user = field("EQ_ACCOUNT")?;
        let password = Zeroizing::new(field("EQ_PASSWORD")?);
        let mut config = ClientConfig::for_protocol(
            ServerProtocol::EqEmu,
            user,
            password.as_str(),
            server,
            character,
        );
        config.host = host;
        config.port = port;
        // Enforce the SDK's local endpoint checks including every handoff.
        config.local_only = true;
        #[cfg(target_os = "linux")]
        let hostname = computer_name();
        #[cfg(not(target_os = "linux"))]
        let hostname = identity_field(
            read("COMPUTERNAME").or_else(|| read("HOSTNAME")),
            "EQCLIENT",
        );
        let identity = ClientIdentity::new(
            hostname,
            identity_field(read("USERNAME").or_else(|| read("USER")), "PLAYER"),
        );
        Client::new(config, identity).map_err(|_| "invalid private test session")
    }
}

fn identity_field(value: Option<String>, fallback: &str) -> String {
    let field: String = value
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(15)
        .collect();
    if field.trim().is_empty() {
        fallback.into()
    } else {
        field
    }
}

// Match the normal client's Linux identity when HOSTNAME is not exported.
#[cfg(target_os = "linux")]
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
fn computer_name() -> String {
    let name = nix::unistd::gethostname().ok();
    short_name(
        name.as_deref()
            .map(std::ffi::OsStr::to_string_lossy)
            .as_deref(),
    )
}
