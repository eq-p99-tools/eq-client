//! Validate the complete roster before launching any session worker.
use crate::group::Group;
use crate::run::camp::Plan;
use clap::Parser;
use eq_client_agent::{AgentOptions, LocalAgentOptions, PolicyChoice};
use eq_network::client::{Client, ClientConfig, ClientIdentity, ServerProtocol};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Args {
    /// Accepted for older invocations. All configurations are private-only.
    #[arg(long = "local-test", hide = true)]
    _local_test: bool,
    /// Number of sessions. For multiple sessions, suffix account,
    /// password and character variables with _1, _2, and so on.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=32))]
    pub sessions: u32,
    /// Form one group of 2 to 6 sessions with slot 1 as leader.
    #[arg(long, conflicts_with = "group_leader", requires_all = ["policy", "eq_dir"])]
    pub group: bool,
    /// Give the managed group a shared anchor and per-slot roles from JSON.
    #[arg(long, value_name = "FILE", requires = "group", conflicts_with_all = ["group_leader", "goal", "session_goal"], value_parser = Plan::read)]
    pub camp_plan: Option<Plan>,
    /// Have 1 to 5 sessions accept invitations only from this external leader.
    #[arg(long, value_name = "NAME", requires_all = ["policy", "eq_dir"])]
    group_leader: Option<String>,
    /// Override a session's common goal, e.g. 2=assist:Leader,melee-dps.
    #[arg(long, value_name = "SLOT=GOAL")]
    session_goal: Vec<String>,
    /// Local installation for geometry. Required for decisions and recordings.
    #[arg(long)]
    pub eq_dir: Option<PathBuf>,
    /// One fixed gem press on admission, e.g. 1@self or 2@123 (zone spawn ID).
    #[arg(long, requires = "eq_dir", value_name = "GEM@TARGET")]
    cast_gem: Option<crate::host::Gem>,
    /// Write payload-free per-batch IPC timings to a new CSV file on shutdown.
    #[arg(long, value_name = "FILE", requires = "policy")]
    pub ipc_timings: Option<PathBuf>,
    /// Log built-in decisions through queue acceptance to a new CSV on shutdown.
    #[arg(long, value_name = "FILE", requires = "policy")]
    pub decision_timings: Option<PathBuf>,
    /// Write final per-slot and group scores to a new JSON file, even without recording.
    #[arg(long, value_name = "FILE")]
    pub run_report: Option<PathBuf>,
    /// Seconds from first admission or requested group formation until seated camp.
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub seconds: u64,
    #[command(flatten)]
    agent: AgentOptions,
}

type Checked<T> = Result<T, &'static str>;

pub(crate) struct Launch {
    pub slot: u32,
    pub client: Client,
    pub options: LocalAgentOptions,
    pub group: Option<Group>,
    pub cast_gem: Option<crate::host::Gem>,
}

// A roster name must be one goal parameter and one named invitation argument.
fn group_name(text: &str) -> Checked<&str> {
    let name = text.trim();
    if name.is_empty()
        || name.len() >= 64
        || name.contains(',')
        || name.contains(char::is_whitespace)
        || text.contains(char::is_control)
    {
        return Err("invalid group character name");
    }
    Ok(name)
}

fn check_people(plan: &crate::run::camp::Plan, mut names: BTreeSet<String>) -> Checked<()> {
    if names.len() + plan.players.len() > 6 {
        return Err("a camp group holds at most six agents and people");
    }
    for name in &plan.players {
        if group_name(name)? != name || !names.insert(name.to_ascii_lowercase()) {
            return Err("expected distinct agent and player names");
        }
    }
    let mut essential = BTreeSet::new();
    for name in &plan.essential_players {
        if !plan.players.iter().any(|p| p.eq_ignore_ascii_case(name))
            || !essential.insert(name.to_ascii_lowercase())
        {
            return Err("essential_players must be a distinct subset of players");
        }
    }
    Ok(())
}

impl Args {
    fn configure_group(&self, clients: &mut [Launch], roster: &[String], external: Option<&str>) {
        for launch in clients {
            let mut group = Group::new(launch.slot, roster, external);
            if let Some(plan) = &self.camp_plan {
                group.people = crate::group::People::new(plan);
                if !plan.players.is_empty() {
                    // Debug text includes chat and unredacted roster names.
                    launch.options.record_debug_text = false;
                }
            }
            launch.group = Some(group);
        }
    }

    fn goals(&self) -> Checked<BTreeMap<u32, AgentOptions>> {
        let mut settings = BTreeMap::new();
        for entry in &self.session_goal {
            let (slot, goal) = entry.split_once('=').ok_or("expected SLOT=GOAL")?;
            let id = slot
                .parse::<u32>()
                .ok()
                .filter(|id| (1..=self.sessions).contains(id))
                .ok_or("session goal slot out of range")?;
            if settings
                .insert(id, self.agent.clone().with_goal(goal)?)
                .is_some()
            {
                return Err("duplicate session goal");
            }
        }
        Ok(settings)
    }

    fn check_cast(&self, grouped: bool) -> Checked<()> {
        if self.cast_gem.is_some()
            && (self.sessions != 1
                || grouped
                || self.agent.requested()
                || !self.session_goal.is_empty())
        {
            return Err("--cast-gem needs one unrecorded session without a policy or goal");
        }
        Ok(())
    }

    fn check_policy(&self, slot: u32, requested: bool, options: &LocalAgentOptions) -> Checked<()> {
        if self.decision_timings.is_some()
            && !matches!(options.policy, Some(PolicyChoice::Heuristic))
        {
            return Err("--decision-timings requires the heuristic policy");
        }
        if self.ipc_timings.is_some() && !matches!(options.policy, Some(PolicyChoice::Ipc(_))) {
            return Err("--ipc-timings requires an IPC policy");
        }
        if self
            .camp_plan
            .as_ref()
            .is_some_and(|plan| plan.healer(slot))
            && !matches!(options.policy, Some(PolicyChoice::Heuristic))
        {
            return Err("a camp healer needs the built-in heuristic policy");
        }
        if requested && options.policy.is_none() && options.record_trajectories.is_none() {
            return Err("session goals require a policy or recording");
        }
        Ok(())
    }

    pub fn clients(&self, read: impl Fn(&str) -> Option<String>) -> Checked<Vec<Launch>> {
        if read("EQ_PROTOCOL").as_deref() != Some("eqemu") {
            return Err("requires EQ_PROTOCOL=eqemu");
        }
        if self.group && !(2..=6).contains(&self.sessions) {
            return Err("--group requires 2 to 6 sessions");
        }
        let external = self.group_leader.as_deref().map(group_name).transpose()?;
        if external.is_some() && self.sessions > 5 {
            return Err("--group-leader requires 1 to 5 sessions");
        }
        let grouped = self.group || external.is_some();
        self.check_cast(grouped)?;
        let mut goals = self.goals()?;
        if self.eq_dir.is_none() && (self.agent.requested() || !goals.is_empty()) {
            return Err("policy and recording require --eq-dir for zone geometry");
        }
        let mut slots = if let Some(plan) = &self.camp_plan {
            plan.slots(self.sessions, &self.agent)?
        } else {
            (1..=self.sessions)
                .map(|slot| goals.remove(&slot).unwrap_or_else(|| self.agent.clone()))
                .collect()
        };
        AgentOptions::scope_camp_filters(&mut slots);
        let field = |key: &str| {
            read(key)
                .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                .ok_or("missing or invalid private session configuration")
        };
        let host = field("EQ_LOGIN_HOST")?;
        let port = field("EQ_LOGIN_PORT")?
            .parse::<u16>()
            .map_err(|_| "invalid login port")?;
        let server = field("EQ_SERVER")?;
        let mut accounts = BTreeSet::new();
        let mut characters = BTreeSet::new();
        if let Some(name) = external {
            characters.insert(name.to_ascii_lowercase());
        }
        let mut roster = Vec::new();
        let mut clients = Vec::new();
        for (slot, args) in (1..=self.sessions).zip(slots) {
            let value = |key: &str| {
                if self.sessions == 1 {
                    field(key)
                } else {
                    field(&format!("{key}_{slot}"))
                }
            };
            let character = value("EQ_CHARACTER")?;
            let character = if grouped {
                let name = group_name(&character)?.to_owned();
                roster.push(name.clone());
                name
            } else {
                character
            };
            let user = value("EQ_ACCOUNT")?;
            if !accounts.insert(user.to_ascii_lowercase())
                || !characters.insert(character.to_ascii_lowercase())
            {
                return Err("each session requires a distinct account and character");
            }
            let password = Zeroizing::new(value("EQ_PASSWORD")?);
            let mut config = ClientConfig::for_protocol(
                ServerProtocol::EqEmu,
                user,
                password.as_str(),
                server.clone(),
                character,
            );
            config.host.clone_from(&host);
            config.port = port;
            let requested = args.requested();
            let options = args.headless(&mut config)?;
            self.check_policy(slot, requested, &options)?;
            let client =
                Client::new(config, identity(&read)).map_err(|_| "invalid private test session")?;
            clients.push(Launch {
                slot,
                client,
                options,
                group: None,
                cast_gem: self.cast_gem,
            });
        }
        if grouped {
            if let Some(plan) = &self.camp_plan {
                check_people(plan, characters)?;
            }
            self.configure_group(&mut clients, &roster, external);
        }
        Ok(clients)
    }
}

fn identity(read: &impl Fn(&str) -> Option<String>) -> ClientIdentity {
    #[cfg(target_os = "linux")]
    let hostname = computer_name();
    #[cfg(not(target_os = "linux"))]
    let hostname = identity_field(
        read("COMPUTERNAME").or_else(|| read("HOSTNAME")),
        "EQCLIENT",
    );
    ClientIdentity::new(
        hostname,
        identity_field(read("USERNAME").or_else(|| read("USER")), "PLAYER"),
    )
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
