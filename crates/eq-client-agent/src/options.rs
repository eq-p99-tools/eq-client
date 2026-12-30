//! Shared agent arguments and the private-session gate for both hosts.
//!
//! Flatten [`AgentOptions`] into the host CLI. Check each final client
//! configuration before connecting, arming control or opening a recording.

use crate::{CampFilter, CombatRole, ConColor, GoalDirective, GoalSource, GroupMemberObs};
use eq_network::client::{ClientConfig, ServerProtocol};
use std::{
    net::{IpAddr, SocketAddr},
    num::NonZeroU64,
    path::PathBuf,
};

/// Source of decisions for one or more locally controlled characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyChoice {
    /// Built-in deterministic melee policy.
    Heuristic,
    /// Local inference service on a numeric loopback address.
    Ipc(SocketAddr),
}

fn policy(value: &str) -> Result<PolicyChoice, &'static str> {
    if value == "heuristic" {
        return Ok(PolicyChoice::Heuristic);
    }
    value
        .strip_prefix("ipc://")
        .and_then(|s| s.parse::<SocketAddr>().ok())
        .filter(|addr| addr.ip().is_loopback() && addr.port() != 0)
        .map(PolicyChoice::Ipc)
        .ok_or("expected heuristic or ipc:// with a loopback address and nonzero port")
}

/// Both hosts accept this argument group. No agent behavior is enabled by default.
#[derive(Clone, Debug, Default, PartialEq, clap::Args)]
pub struct AgentOptions {
    /// Use `heuristic` or `ipc://127.0.0.1:PORT` on a private test session.
    #[arg(long, value_parser = policy)]
    policy: Option<PolicyChoice>,
    /// Arm without waiting for explicit graphical handback.
    #[arg(long, requires = "policy")]
    policy_autostart: bool,
    /// Record local trajectories at this path.
    #[arg(long)]
    record_trajectories: Option<PathBuf>,
    /// Retain names and chat in the private recording.
    #[arg(long, requires = "record_trajectories")]
    record_debug_text: bool,
    /// Request camp after this many seconds without the IPC service.
    #[arg(long, requires = "policy")]
    disconnect_camp_secs: Option<NonZeroU64>,
    /// Choose `idle`, `hold-camp:x,y,z,radius,role`, `assist:name,role`,
    /// `follow:name,distance` or `move-to:x,y,z,stop_radius`.
    /// Radii and follow distance must be at least 3 units to allow room to stop.
    #[arg(long, value_parser = initial_goal)]
    goal: Option<InitialGoal>,
    /// Permit neutral camp opponents subject to the other filters.
    #[arg(long)]
    camp_allow_neutral: bool,
    /// Highest permitted camp difficulty, from gray through red.
    #[arg(long, value_parser = color)]
    camp_max_con: Option<ConColor>,
    /// Restrict camp opponents to these names. Repeat for additional names.
    #[arg(long, value_parser = name)]
    camp_allow_name: Vec<String>,
    /// Exclude a camp opponent by name, even if included above. Repeatable.
    #[arg(long, value_parser = name)]
    camp_exclude_name: Vec<String>,
    /// Rest below this percentage of health when safe, in ma-headless also
    /// of mana. Defaults to 50.
    #[arg(long)]
    rest_below: Option<u8>,
    /// Resume at this percentage of both. Defaults to 90.
    #[arg(long)]
    rest_until: Option<u8>,
}

/// Settings accepted for one private session. The graphical host starts
/// disarmed unless explicitly requested. Recording alone grants no control.
#[derive(Clone)]
pub struct LocalAgentOptions {
    /// Source of policy decisions, absent for recording alone.
    pub policy: Option<PolicyChoice>,
    /// Whether the operator requested unattended control at launch.
    pub policy_autostart: bool,
    /// Optional output path for trajectory recording.
    pub record_trajectories: Option<PathBuf>,
    /// Whether the operator explicitly opted in to identifiable text.
    pub record_debug_text: bool,
    /// Optional IPC outage threshold before a camp request.
    pub disconnect_camp_secs: Option<NonZeroU64>,
    goal: InitialGoal,
    scope: Option<(u64, String)>,
    below: u8,
    until: u8,
}

#[derive(Clone, Debug, PartialEq)]
enum InitialGoal {
    Fixed(GoalDirective),
    Assist(String, CombatRole),
    Follow(String, f32),
}

fn color(text: &str) -> Result<ConColor, &'static str> {
    match text.to_ascii_lowercase().as_str() {
        "gray" => Ok(ConColor::Gray),
        "green" => Ok(ConColor::Green),
        "light-blue" | "lightblue" | "light_blue" => Ok(ConColor::LightBlue),
        "blue" => Ok(ConColor::Blue),
        "white" => Ok(ConColor::White),
        "yellow" => Ok(ConColor::Yellow),
        "red" => Ok(ConColor::Red),
        _ => Err("unknown camp difficulty"),
    }
}

fn role(text: &str) -> Result<CombatRole, &'static str> {
    match text.to_ascii_lowercase().as_str() {
        "solo" => Ok(CombatRole::Solo),
        "main-tank" | "maintank" | "main_tank" => Ok(CombatRole::MainTank),
        "melee-dps" | "meleedps" | "melee_dps" => Ok(CombatRole::MeleeDps),
        _ => Err("expected solo, main-tank or melee-dps"),
    }
}

fn name(text: &str) -> Result<String, &'static str> {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err("expected a nonempty name");
    }
    Ok(text.trim().to_owned())
}

fn coordinate(text: &str) -> Result<f32, &'static str> {
    text.parse::<f32>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or("expected a finite coordinate")
}

fn distance(text: &str) -> Result<f32, &'static str> {
    let n = coordinate(text)?;
    if n >= 3. {
        Ok(n)
    } else {
        Err("distance must be at least 3 units so a running character has room to stop")
    }
}

fn initial_goal(text: &str) -> Result<InitialGoal, &'static str> {
    let fixed = InitialGoal::Fixed;
    if text == "idle" {
        return Ok(fixed(GoalDirective::Idle));
    }
    let (kind, params) = text
        .split_once(':')
        .ok_or("expected a goal with parameters")?;
    let params: Vec<_> = params.split(',').map(str::trim).collect();
    match (kind, params.as_slice()) {
        ("hold-camp", [x, y, z, r, job]) => Ok(fixed(GoalDirective::HoldCamp {
            x: coordinate(x)?,
            y: coordinate(y)?,
            z: coordinate(z)?,
            radius: distance(r)?,
            role: role(job)?,
            filter: CampFilter::default(),
        })),
        ("move-to", [x, y, z, r]) => Ok(fixed(GoalDirective::MoveTo {
            x: coordinate(x)?,
            y: coordinate(y)?,
            z: coordinate(z)?,
            stop_radius: distance(r)?,
        })),
        ("assist", [who, job]) => Ok(InitialGoal::Assist(name(who)?, role(job)?)),
        ("follow", [who, r]) => Ok(InitialGoal::Follow(name(who)?, distance(r)?)),
        _ => Err("unknown goal or incorrect number of parameters"),
    }
}

// Mirror the SDK's private client::is_local check for literal login endpoints.
// Its local_only transport gate checks the actual peer on every handoff.
fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || matches!(v4.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

fn local_login(protocol: ServerProtocol, host: &str, port: u16) -> Result<(), &'static str> {
    match protocol {
        ServerProtocol::EqEmu => {}
        ServerProtocol::Project1999
        | ServerProtocol::Quarm
        | ServerProtocol::Takp
        | ServerProtocol::EqEmuRof2 => return Err("agents require local EQEmu"),
    }
    if port == 0 || !host.parse::<IpAddr>().is_ok_and(local) {
        return Err("agents require a private numeric login address and nonzero port");
    }
    Ok(())
}

impl AgentOptions {
    /// Replace the common goal for one headless session. The same parser
    /// and camp filter validation apply to every member of a batch.
    ///
    /// # Errors
    /// Rejects an invalid goal expression.
    pub fn with_goal(mut self, text: &str) -> Result<Self, &'static str> {
        self.goal = Some(initial_goal(text)?);
        Ok(self)
    }

    /// Apply shared camp filters only to slots that hold camp. Without a
    /// camper, leave the filters in place for normal launch validation.
    pub fn scope_camp_filters(slots: &mut [Self]) {
        let holds_camp = |slot: &Self| {
            matches!(
                slot.goal,
                Some(InitialGoal::Fixed(GoalDirective::HoldCamp { .. }))
            )
        };
        if slots.iter().any(holds_camp) {
            for slot in slots.iter_mut().filter(|slot| !holds_camp(slot)) {
                slot.camp_allow_neutral = false;
                slot.camp_max_con = None;
                slot.camp_allow_name.clear();
                slot.camp_exclude_name.clear();
            }
        }
    }

    /// Whether the launch supplied any agent option, including an orphan goal.
    #[must_use]
    pub fn requested(&self) -> bool {
        self != &Self::default()
    }

    /// Check the resolved preset before presenting a graphical login screen.
    /// Always call [`Self::graphical`] on the actual session as well.
    ///
    /// # Errors
    /// Rejects incomplete options and nonlocal agent endpoints.
    pub fn check_graphical_login(
        &self,
        protocol: ServerProtocol,
        host: &str,
        port: u16,
    ) -> Result<(), &'static str> {
        if self.requested() {
            self.require_source()?;
            local_login(protocol, host, port)?;
            self.clone().settings()?;
        }
        Ok(())
    }

    fn require_source(&self) -> Result<(), &'static str> {
        if self.policy.is_none() && self.record_trajectories.is_none() {
            return Err("agent goals require a policy or a trajectory recording");
        }
        Ok(())
    }

    /// Check a graphical launch. With no agent or recording options this
    /// leaves the ordinary client configuration untouched.
    ///
    /// # Errors
    /// Refuses orphan goal arguments and unsafe or inconsistent launches.
    pub fn graphical(
        self,
        config: &mut ClientConfig,
    ) -> Result<Option<LocalAgentOptions>, &'static str> {
        if !self.requested() {
            return Ok(None);
        }
        self.require_source()?;
        self.headless(config).map(Some)
    }

    /// Apply the mandatory private-session lock, including for a headless
    /// client with no policy. Pass this configuration directly to the SDK.
    ///
    /// # Errors
    /// Refuses unsupported protocols, public or unresolved addresses, bad
    /// thresholds, misplaced camp filters and incompatible IPC settings.
    pub fn headless(self, config: &mut ClientConfig) -> Result<LocalAgentOptions, &'static str> {
        let settings = self.settings()?;
        local_login(config.protocol, &config.host, config.port)?;
        config.local_only = true;
        Ok(settings)
    }

    fn settings(self) -> Result<LocalAgentOptions, &'static str> {
        if self.disconnect_camp_secs.is_some() && !matches!(self.policy, Some(PolicyChoice::Ipc(_)))
        {
            return Err("disconnect camp requires an IPC policy");
        }
        let mut goal = self.goal.unwrap_or(InitialGoal::Fixed(GoalDirective::Idle));
        let camp = CampFilter {
            allow_neutral: self.camp_allow_neutral,
            max_con_color: self.camp_max_con,
            allowed_names: self.camp_allow_name,
            excluded_names: self.camp_exclude_name,
        };
        if let InitialGoal::Fixed(GoalDirective::HoldCamp { filter, .. }) = &mut goal {
            *filter = camp;
        } else if camp != CampFilter::default() {
            return Err("camp filters require a hold-camp goal");
        }
        let below = self.rest_below.unwrap_or(50);
        let until = self.rest_until.unwrap_or(90);
        GoalSource::new(GoalDirective::Idle)
            .with_rest(below, until)
            .ok_or("invalid rest thresholds")?;
        Ok(LocalAgentOptions {
            policy: self.policy,
            policy_autostart: self.policy_autostart,
            record_trajectories: self.record_trajectories,
            record_debug_text: self.record_debug_text,
            disconnect_camp_secs: self.disconnect_camp_secs,
            goal,
            scope: None,
            below,
            until,
        })
    }
}

impl LocalAgentOptions {
    /// Health percentage below which this slot starts resting when safe.
    pub fn rest_below(&self) -> u8 {
        self.below
    }

    /// Upper end of this character's automatic recovery band.
    pub fn rest_until(&self) -> u8 {
        self.until
    }

    /// A HUD choice replaces the launch objective. Its spawn pin belongs to
    /// this admission only, even if a new zone uses the same spawn numbers.
    pub fn select(&mut self, goal: GoalDirective) {
        self.goal = InitialGoal::Fixed(goal);
        self.policy_autostart = false;
    }

    fn enter(&mut self, admission: u64, zone: &str) -> bool {
        if let Some((old, prior)) = &self.scope {
            if *old == admission && prior == zone {
                return false;
            }
            if let InitialGoal::Fixed(goal) = &mut self.goal {
                let retain = match goal {
                    GoalDirective::HoldCamp { .. } | GoalDirective::MoveTo { .. } => prior == zone,
                    GoalDirective::Idle | GoalDirective::Rest { .. } => true,
                    GoalDirective::AssistMember { .. }
                    | GoalDirective::FollowMember { .. }
                    | GoalDirective::EngageTarget { .. } => false,
                };
                if !retain {
                    *goal = GoalDirective::Idle;
                }
            }
        }
        self.scope = Some((admission, zone.to_owned()));
        true
    }

    /// Refresh a launch goal before sampling the world. Return a replacement
    /// only on a new admission or a change to the uniquely named group member.
    /// A missing binding suspends decisions until the roster resolves.
    ///
    /// # Errors
    /// The admission, player or unique member is unavailable.
    pub fn refresh(
        &mut self,
        world: &eq_client_core::world::ClientWorld,
        prior: &GoalDirective,
    ) -> Result<Option<GoalSource>, &'static str> {
        let new = self.enter(world.session_id().ok_or("no admission")?, world.zone());
        if !new && matches!(self.goal, InitialGoal::Fixed(_)) {
            return Ok(None);
        }
        let player = world.player().ok_or("missing player")?;
        let source = self.goal_source(player.spawn_id, &crate::observed_roster(world))?;
        Ok((new || source.base() != prior).then_some(source))
    }

    /// Keep the configured recovery thresholds while waiting for the roster.
    #[must_use]
    pub fn waiting_goal(&self) -> GoalSource {
        GoalSource::new(GoalDirective::Idle)
            .with_rest(self.below, self.until)
            .unwrap_or_else(|| GoalSource::new(GoalDirective::Idle))
    }

    /// Resolve the initial directive once against this admission's live,
    /// unredacted roster. Keep the resulting pinned identity across ticks.
    ///
    /// # Errors
    /// A named goal needs one unambiguous in-zone member other than self.
    /// Until the roster is available the caller must leave the goal inactive.
    pub fn goal_source(
        &self,
        player: u16,
        group: &[GroupMemberObs],
    ) -> Result<GoalSource, &'static str> {
        let member = |name: &str| {
            let mut matching = group.iter().filter(|m| m.name.eq_ignore_ascii_case(name));
            let found = matching.next()?;
            let (id, revision) = found.spawn_id.zip(found.revision)?;
            (matching.next().is_none()
                && id != player
                && id != 0
                && group.iter().filter(|m| m.spawn_id == Some(id)).count() == 1)
                .then_some((id, revision))
        };
        let missing = "goal requires one unambiguous live group member";
        let goal = match &self.goal {
            InitialGoal::Fixed(goal) => goal.clone(),
            InitialGoal::Assist(name, role) => {
                let (member_spawn_id, member_revision) = member(name).ok_or(missing)?;
                GoalDirective::AssistMember {
                    member_spawn_id,
                    member_revision,
                    role: *role,
                }
            }
            InitialGoal::Follow(name, distance) => {
                let (member_spawn_id, member_revision) = member(name).ok_or(missing)?;
                GoalDirective::FollowMember {
                    member_spawn_id,
                    member_revision,
                    distance: *distance,
                }
            }
        };
        GoalSource::new(goal)
            .with_rest(self.below, self.until)
            .ok_or("invalid rest thresholds")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        agent: AgentOptions,
    }

    fn parse(args: &[&str]) -> Result<AgentOptions, clap::Error> {
        Cli::try_parse_from(std::iter::once("test").chain(args.iter().copied()))
            .map(|cli| cli.agent)
    }

    fn config(protocol: ServerProtocol) -> ClientConfig {
        ClientConfig::for_protocol(protocol, "", "", "", "")
    }

    fn launch(args: &[&str]) -> LocalAgentOptions {
        parse(args)
            .unwrap()
            .headless(&mut config(ServerProtocol::EqEmu))
            .unwrap()
    }

    #[test]
    fn direct_login_keeps_the_same_zone_in_filters_as_a_fresh_character() {
        use eq_client_core::{
            GameDialect,
            chat_filters::ChatFilters,
            filters::{FilterCategory, FilterMode, encode},
        };
        let mut client = config(ServerProtocol::EqEmu);
        client.host = "127.0.0.1".into();
        client.character = "Example".into();
        AgentOptions::default().headless(&mut client).unwrap();
        let dialect = GameDialect::from(client.protocol);
        let expected = ChatFilters::default().for_session(dialect);
        for category in [
            FilterCategory::PcSpells,
            FilterCategory::NpcSpells,
            FilterCategory::GroupChat,
        ] {
            assert_eq!(client.server_filters.get(category), FilterMode::Show);
        }
        assert_eq!(
            encode(dialect, &client.server_filters).unwrap().body,
            encode(dialect, &expected).unwrap().body
        );
    }

    #[test]
    fn both_hosts_apply_the_same_lock_even_for_recording_alone() {
        let recording = parse(&[
            "--record-trajectories",
            "example.eqtraj",
            "--record-debug-text",
        ])
        .unwrap();
        let policy = parse(&["--policy", "heuristic"]).unwrap();
        for protocol in [
            ServerProtocol::Project1999,
            ServerProtocol::Takp,
            ServerProtocol::Quarm,
            ServerProtocol::EqEmuRof2,
        ] {
            let mut client = config(protocol);
            client.host = "127.0.0.1".into();
            assert!(
                AgentOptions::default()
                    .graphical(&mut client)
                    .unwrap()
                    .is_none()
            );
            assert!(!client.local_only);
            assert!(AgentOptions::default().headless(&mut client).is_err());
            assert!(policy.clone().graphical(&mut client).is_err());
            assert!(recording.clone().graphical(&mut client).is_err());
        }
        let mut client = config(ServerProtocol::EqEmu);
        let options = recording.graphical(&mut client).unwrap().unwrap();
        assert!(client.local_only && options.record_debug_text);
        assert_eq!(options.policy, None);
        assert!(!options.policy_autostart);
    }

    #[test]
    fn guard_matches_the_local_address_classes_of_the_sdk() {
        for (host, accepted) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("10.0.0.1", true),
            ("172.31.255.255", true),
            ("192.168.1.1", true),
            ("169.254.1.2", true),
            ("100.63.255.255", false),
            ("100.64.0.0", true),
            ("100.127.255.255", true),
            ("100.128.0.0", false),
            ("203.0.113.1", false),
            ("0.0.0.0", false),
            ("::", false),
            ("fd00::1", false),
            ("::ffff:127.0.0.1", false),
            ("example.invalid", false),
        ] {
            let mut client = config(ServerProtocol::EqEmu);
            client.host = host.into();
            assert_eq!(
                parse(&["--policy", "heuristic"])
                    .unwrap()
                    .graphical(&mut client)
                    .is_ok(),
                accepted,
                "{host}"
            );
            assert_eq!(client.local_only, accepted);
        }
        let mut client = config(ServerProtocol::EqEmu);
        client.port = 0;
        assert!(AgentOptions::default().headless(&mut client).is_err());
    }

    #[test]
    fn ipc_is_loopback_only_and_optional_switches_require_their_feature() {
        for args in [
            &["--policy", "ipc://192.168.1.2:9"][..],
            &["--policy", "ipc://127.0.0.1:0"],
            &["--policy", "ipc://example.invalid:1234"],
            &["--policy-autostart"],
            &["--record-debug-text"],
            &["--policy", "heuristic", "--disconnect-camp-secs", "0"],
            &["--goal", "move-to:NaN,2,3,3"],
            &["--goal", "follow:Leader,0"],
            &["--goal", "assist:,main-tank"],
            &["--goal", "hold-camp:0,0,0,3,tankish"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        let options = launch(&[
            "--policy",
            "ipc://127.0.0.1:1337",
            "--policy-autostart",
            "--disconnect-camp-secs",
            "20",
        ]);
        assert_eq!(
            options.policy,
            Some(PolicyChoice::Ipc("127.0.0.1:1337".parse().unwrap()))
        );
        assert!(options.policy_autostart);
        assert_eq!(options.disconnect_camp_secs, NonZeroU64::new(20));
    }

    #[test]
    fn camp_parameters_reach_the_goal_source() {
        let options = launch(&[
            "--policy",
            "heuristic",
            "--goal",
            "hold-camp:-1,2,3,10,MainTank",
            "--camp-allow-neutral",
            "--camp-max-con",
            "white",
            "--camp-allow-name",
            "a",
            "--camp-allow-name",
            "b",
            "--camp-exclude-name",
            "b",
            "--rest-below",
            "35",
            "--rest-until",
            "75",
        ]);
        assert!(!options.policy_autostart && !options.record_debug_text);
        let mut source = options.goal_source(1, &[]).unwrap();
        let GoalDirective::HoldCamp { role, filter, .. } = source.active() else {
            panic!("camp expected")
        };
        assert_eq!(*role, CombatRole::MainTank);
        assert_eq!(filter.max_con_color, Some(ConColor::White));
        assert!(filter.allow_neutral);
        assert_eq!(filter.allowed_names, ["a", "b"]);
        assert_eq!(filter.excluded_names, ["b"]);
        assert!(matches!(
            source.update(35, false, &[]),
            GoalDirective::HoldCamp { .. }
        ));
        assert_eq!(
            source.update(34, false, &[]),
            &GoalDirective::Rest { target_hp_pct: 75 }
        );
        assert!(matches!(
            source.update(75, false, &[]),
            GoalDirective::HoldCamp { .. }
        ));
        for args in [
            &["--rest-below", "90", "--rest-until", "90"][..],
            &["--rest-until", "101"],
            &["--goal", "idle", "--camp-allow-neutral"],
            &["--policy", "heuristic", "--disconnect-camp-secs", "10"],
        ] {
            assert!(
                parse(args)
                    .unwrap()
                    .headless(&mut config(ServerProtocol::EqEmu))
                    .is_err()
            );
        }
        let destination = launch(&["--goal", "move-to:-1.5,0,2,3"]);
        assert_eq!(
            destination.goal_source(1, &[]).unwrap().active(),
            &GoalDirective::MoveTo {
                x: -1.5,
                y: 0.,
                z: 2.,
                stop_radius: 3.
            }
        );
    }

    #[test]
    fn goals_leave_room_to_stop() {
        for goal in [
            "move-to:0,0,0,0.5",
            "hold-camp:0,0,0,2.99,solo",
            "follow:Rin,2",
        ] {
            let Err(error) = parse(&["--goal", goal]) else {
                panic!("accepted {goal}");
            };
            assert!(error.to_string().contains("at least 3 units"), "{error}");
        }
        for goal in ["hold-camp:0,0,0,3,solo", "follow:Rin,3"] {
            assert!(parse(&["--goal", goal]).is_ok());
        }
    }

    #[test]
    fn admission_changes_drop_hud_pins_and_zone_changes_drop_points() {
        let mut options = launch(&["--goal", "hold-camp:0,0,0,20,solo"]);
        assert!(options.enter(7, "a"));
        assert!(!options.enter(7, "a"));
        assert!(options.enter(8, "a"));
        assert!(matches!(
            options.goal_source(1, &[]).unwrap().base(),
            GoalDirective::HoldCamp { .. }
        ));
        assert!(options.enter(9, "b"));
        assert_eq!(
            options.goal_source(1, &[]).unwrap().base(),
            &GoalDirective::Idle
        );
        options.select(GoalDirective::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 5.,
        });
        assert!(options.enter(10, "b"));
        assert_eq!(
            options.goal_source(1, &[]).unwrap().base(),
            &GoalDirective::Idle
        );
    }

    #[test]
    fn member_names_resolve_once_to_a_unique_in_zone_identity() {
        let obs: crate::AgentObservation =
            serde_json::from_str(include_str!("../fixtures/v1/observation_group.json")).unwrap();
        let mut group = obs.group;
        group[0].name = "Leader".into();
        for (goal, expected) in [
            (
                "assist:leader,melee-dps",
                GoalDirective::AssistMember {
                    member_spawn_id: 8,
                    member_revision: 3,
                    role: CombatRole::MeleeDps,
                },
            ),
            (
                "follow:LEADER,5",
                GoalDirective::FollowMember {
                    member_spawn_id: 8,
                    member_revision: 3,
                    distance: 5.,
                },
            ),
        ] {
            let options = launch(&["--goal", goal]);
            let pinned = options.goal_source(20, &group).unwrap();
            assert_eq!(pinned.active(), &expected);
            let mut injured = group.clone();
            injured[0].hp_pct = Some(0);
            assert_eq!(
                options.goal_source(20, &injured).unwrap().active(),
                &expected
            );
            assert!(options.goal_source(20, &[]).is_err());
            assert!(options.goal_source(8, &group).is_err());
            let mut changed = group.clone();
            changed[0].revision = None;
            assert!(options.goal_source(20, &changed).is_err());
            changed[0].revision = Some(4);
            assert_ne!(
                options.goal_source(20, &changed).unwrap().active(),
                &expected
            );
            assert_eq!(pinned.active(), &expected);
            changed[1].name = "leader".into();
            assert!(options.goal_source(20, &changed).is_err());
        }
    }

    #[test]
    fn refresh_waits_for_a_unique_member_and_rebinds_only_when_the_pin_changes() {
        use crate::actors::tests::{admitted, npc};
        use eq_client_core::{
            SpawnKind, WorldEvent, WorldUpdate, group::GroupUpdate, world::NoSpells,
        };
        use std::time::Instant;

        let mut options = launch(&["--goal", "follow:rin,5"]);
        let mut w = admitted();
        let waiting = options.waiting_goal();
        assert!(options.refresh(&w, waiting.base()).is_err());
        let mut member = npc(22);
        member.kind = SpawnKind::Player;
        member.name = "Rin".into();
        let now = Instant::now();
        let roster = WorldUpdate::Game(WorldEvent::Group(GroupUpdate::Members {
            leader: member.name.clone(),
            members: vec![member.name.clone()],
        }));
        w.apply(&roster, now, &NoSpells);
        assert!(options.refresh(&w, waiting.base()).is_err());
        let spawn = WorldUpdate::Game(WorldEvent::Spawns(vec![member]));
        w.apply(&spawn, now, &NoSpells);
        let first = options.refresh(&w, waiting.base()).unwrap().unwrap();
        let bound = |revision| GoalDirective::FollowMember {
            member_spawn_id: 22,
            member_revision: revision,
            distance: 5.,
        };
        assert_eq!(first.base(), &bound(w.spawn(22).unwrap().revision));
        assert!(options.refresh(&w, first.base()).unwrap().is_none());
        w.apply(&WorldUpdate::Game(WorldEvent::Despawn(22)), now, &NoSpells);
        assert!(options.refresh(&w, first.base()).is_err());
        w.apply(&spawn, now, &NoSpells);
        let second = options.refresh(&w, first.base()).unwrap().unwrap();
        assert_ne!(first.base(), second.base());
        assert_eq!(second.base(), &bound(w.spawn(22).unwrap().revision));
        assert!(options.refresh(&w, second.base()).unwrap().is_none());
    }
}
