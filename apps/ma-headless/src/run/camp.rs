//! One plan per managed group. Each slot receives an ordinary v1 directive.
mod pull;
use crate::host::Host;
use eq_client_agent::{AgentOptions, GoalDirective, GoalSource};
use eq_client_core::WorldPosition;
use eq_client_movement::driver::{point_arrived, point_height_allowance};
pub(crate) use pull::Sight;
pub(crate) use pull::{Pull, Retreat, Swings};
use serde::Deserialize;
use std::time::{Duration, Instant};

fn arrival_radius(radius: f32) -> f32 {
    (radius / 3.).max(3.)
}

struct CampOffset {
    flat: f32,
    height: f32,
}

impl CampOffset {
    fn inside(&self, radius: f32) -> bool {
        point_arrived(self.flat, self.height, radius, point_height_allowance())
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    zone: String,
    anchor: [f32; 3],
    radius: f32,
    #[serde(default = "watch_distance")]
    watch_distance: f32,
    #[serde(default = "longest_wait")]
    longest_wait_secs: u32,
    escape: Option<Exit>,
    roles: Vec<Role>,
    #[serde(default)]
    heal_below: Option<Vec<u8>>,
    spawns: Vec<Spawn>,
    #[serde(default = "essential")]
    essential_roles: Vec<Role>,
    #[serde(default)]
    pub(crate) players: Vec<String>,
    #[serde(default)]
    pub(super) tank_player: Option<String>,
    pub(crate) healer_player: Option<String>,
    pub(crate) puller_player: Option<String>,
    #[serde(default)]
    pub(crate) essential_players: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Role {
    MainTank,
    Puller,
    MeleeDps,
    Healer,
}

// Only a guard post or an actual transfer is an escape.
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Exit {
    Guards {
        point: [f32; 3],
        #[serde(default = "reach")]
        max_distance: f32,
    },
    ZoneLine {
        point: [f32; 3],
        zone: String,
        gather: [f32; 3],
        #[serde(default = "reach")]
        max_distance: f32,
    },
}
fn reach() -> f32 {
    300.
}
impl Exit {
    fn route(&self) -> ([f32; 3], f32) {
        match self {
            Self::Guards {
                point,
                max_distance,
            }
            | Self::ZoneLine {
                point,
                max_distance,
                ..
            } => (*point, *max_distance),
        }
    }
    fn valid(&self, from: &str) -> bool {
        let (point, limit) = self.route();
        point.into_iter().all(f32::is_finite)
            && limit.is_finite()
            && limit > 0.
            && match self {
                Self::Guards { .. } => true,
                Self::ZoneLine { zone, gather, .. } => {
                    !zone.eq_ignore_ascii_case(from)
                        && eq_client_core::zones::number(zone).is_some()
                        && gather.iter().all(|v| v.is_finite())
                }
            }
    }
}

fn watch_distance() -> f32 {
    100.
}

fn longest_wait() -> u32 {
    180
}

fn essential() -> Vec<Role> {
    vec![Role::Healer]
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    position: [f32; 3],
    radius: f32,
    names: Vec<String>,
    #[serde(default)]
    hard: bool,
}

impl Plan {
    pub(super) fn escape_zone(&self) -> Option<&str> {
        match &self.escape {
            Some(Exit::ZoneLine { zone, .. }) => Some(zone),
            _ => None,
        }
    }

    pub(crate) fn is_healer_player(&self, name: &str) -> bool {
        self.healer_player
            .as_ref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    }

    pub(crate) fn healer(&self, slot: u32) -> bool {
        self.roles.get(slot as usize - 1) == Some(&Role::Healer)
    }

    pub(crate) fn heal_limits(&self) -> Vec<u8> {
        self.heal_below.clone().unwrap_or_else(|| {
            self.roles
                .iter()
                .map(|role| match role {
                    Role::MainTank => crate::host::TANK_LIMIT,
                    Role::Healer => 60,
                    Role::MeleeDps | Role::Puller => 50,
                })
                .collect()
        })
    }

    pub(crate) fn essential(&self, index: usize) -> bool {
        self.roles
            .get(index)
            .is_some_and(|role| *role != Role::Puller && self.essential_roles.contains(role))
    }

    pub fn read(path: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|_| "cannot read camp plan")?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let plan: Self = serde_json::from_slice(bytes).map_err(|e| {
            // Keep the migration hint for removed fields, but never echo
            // plan values (including a malformed player list).
            let message = e.to_string();
            if ["respawn_sec", "respawn_secs"]
                .iter()
                .any(|field| message.starts_with(&format!("unknown field `{field}`")))
            {
                return "invalid camp plan: remove respawn_sec or respawn_secs from spawns"
                    .to_owned();
            }
            format!(
                "invalid camp plan at line {}, column {}",
                e.line(),
                e.column()
            )
        })?;
        Self::validate(plan).map_err(String::from)
    }

    fn validate(plan: Self) -> Result<Self, &'static str> {
        if !plan.watch_distance.is_finite() || plan.watch_distance < 80. {
            return Err("expected a watching distance of at least 80 units");
        }
        if plan.longest_wait_secs == 0 {
            return Err("expected a positive longest wait");
        }
        if eq_client_core::zones::number(&plan.zone).is_none() {
            return Err("expected a known zone short name");
        }
        let finite = |p: [f32; 3]| p.into_iter().all(f32::is_finite);
        if !finite(plan.anchor) || !plan.radius.is_finite() || plan.radius < 3. {
            return Err("expected finite camp points and an anchor radius of at least 3");
        }
        if plan
            .escape
            .as_ref()
            .is_some_and(|exit| !exit.valid(&plan.zone))
        {
            return Err(
                "expected a guard post or a zone line to another zone with a gathering point",
            );
        }
        if plan.spawns.is_empty()
            || plan.spawns.iter().any(|spawn| {
                !finite(spawn.position)
                    || !spawn.radius.is_finite()
                    || spawn.radius <= 0.
                    || spawn.names.is_empty()
                    || spawn
                        .names
                        .iter()
                        .any(|n| n.trim().is_empty() || n.chars().any(char::is_control))
            })
        {
            return Err("expected spawns with finite positions, names and positive radii");
        }
        let count = |role| plan.roles.iter().filter(|r| **r == role).count();
        if count(Role::Healer) + usize::from(plan.healer_player.is_some()) > 1
            || plan.heal_below.as_ref().is_some_and(|limits| {
                limits.len() != plan.roles.len() || limits.iter().any(|n| !(1..=100).contains(n))
            })
        {
            return Err("expected at most one healer and one heal percentage per slot");
        }
        let people = [&plan.tank_player, &plan.healer_player, &plan.puller_player];
        for (i, role) in people.iter().enumerate() {
            let Some(name) = role else { continue };
            if ![&plan.players, &plan.essential_players]
                .iter()
                .all(|list| list.iter().any(|n| n.eq_ignore_ascii_case(name)))
                || people[..i]
                    .iter()
                    .any(|n| n.as_ref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
            {
                return Err("player roles need distinct names in players and essential_players");
            }
        }
        if count(Role::MainTank) + usize::from(plan.tank_player.is_some()) != 1
            || count(Role::Puller) + usize::from(plan.puller_player.is_some()) != 1
            || count(Role::MeleeDps) == 0
        {
            return Err(
                "expected one main-tank or tank_player, one puller or puller_player and at least one melee-dps",
            );
        }
        Ok(plan)
    }

    // Compile once, before login, using the normal validation, filters and
    // rest thresholds. The puller fights as melee DPS while at the anchor.
    pub fn slots(
        &self,
        sessions: u32,
        options: &AgentOptions,
    ) -> Result<Vec<AgentOptions>, &'static str> {
        if self.roles.len() != sessions as usize {
            return Err("camp plan needs one role per session in slot order");
        }
        let [x, y, z] = self.anchor;
        self.roles
            .iter()
            .map(|role| {
                let job = match role {
                    Role::MainTank => "main-tank",
                    Role::Puller | Role::MeleeDps | Role::Healer => "melee-dps",
                };
                options
                    .clone()
                    .with_goal(&format!("hold-camp:{x},{y},{z},{},{job}", self.radius))
            })
            .collect()
    }

    // Read every slot after the event drain and before any decision. A
    // transfer must never apply the anchor to a different zone. The pull
    // coordinator retires transferred slots before this consistency check.
    pub fn coordinate<'a>(
        &self,
        hosts: impl Iterator<Item = &'a Host>,
        now: Instant,
    ) -> Result<Orders, String> {
        let mut orders = Orders::default();
        for host in hosts {
            if let Some(member) = host.camp_member(now) {
                if !self.zone.eq_ignore_ascii_case(member.zone) && !host.retreat.across() {
                    let label = host.zone_label().unwrap_or_else(|| "unknown zone".into());
                    return Err(format!(
                        "group outside the camp plan zone (slot {} in {label})",
                        host.slot
                    ));
                }
                let (next, progress) = if let Some(phase) = host.retreat.phase() {
                    (phase, None)
                } else {
                    self.phase(&member, now)
                };
                let slot = host.slot as usize - 1;
                orders.progress[slot] = progress;
                if member.phase != Some(next) {
                    orders.changes[slot] = Some(next);
                }
            }
        }
        Ok(orders)
    }

    // Use the walker's horizontal and height limits for members.
    // Opponents still use the three-dimensional combat radius.
    fn offset(&self, at: WorldPosition) -> CampOffset {
        let [x, y, z] = self.anchor;
        let (_, flat) = eq_client_movement::pursuit::guide(
            eq_client_core::render_position(at).into(),
            WorldPosition {
                x,
                y,
                z,
                heading: 0.,
            },
        );
        CampOffset {
            flat,
            height: at.z - z,
        }
    }

    fn at_camp(&self, at: WorldPosition) -> bool {
        self.offset(at).inside(self.radius)
    }

    fn sees_at_camp(&self, at: WorldPosition) -> bool {
        // Only another member's last reported position can lag or round
        // past the edge where that member stopped walking.
        const REPORT_ALLOWANCE: f32 = 2.;
        self.offset(at).inside(self.radius + REPORT_ALLOWANCE)
    }

    fn phase(&self, member: &Member<'_>, now: Instant) -> (Phase, Option<Progress>) {
        // Hold can pursue a fleeing attacker after its last swing expires.
        if member.fighting {
            return (Phase::Hold, None);
        }
        let offset = self.offset(member.position);
        if member.phase != Some(Phase::Return) {
            // Leave a resting member alone until displaced beyond the full circle.
            return if offset.inside(self.radius) {
                (Phase::Hold, None)
            } else {
                (Phase::Return, None)
            };
        }
        if offset.inside(arrival_radius(self.radius)) {
            return (Phase::Hold, None);
        }
        // Only count quiet time inside the full circle.
        if !offset.inside(self.radius) {
            return (Phase::Return, None);
        }
        // Track the distance still limiting arrival. A change of floor
        // can bring us closer even if the horizontal gap stays the same.
        let gap = offset
            .flat
            .max(offset.height.abs() - point_height_allowance());
        let progress = match member.progress {
            Some(previous) if gap + 0.5 > previous.best => previous,
            _ => Progress {
                best: gap,
                since: now,
            },
        };
        if now.saturating_duration_since(progress.since) >= Duration::from_secs(5) {
            return (Phase::Hold, None);
        }
        (Phase::Return, Some(progress))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Progress {
    best: f32,
    since: Instant,
}

pub(crate) struct Member<'a> {
    pub zone: &'a str,
    pub position: WorldPosition,
    pub phase: Option<Phase>,
    pub progress: Option<Progress>,
    pub fighting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Phase {
    Escape([f32; 3]),
    Defend([f32; 3]),
    Gather([f32; 3]),
    Hold,
    Return,
    WalkOut([f32; 3]),
    Aim(u16, u64),
    Tag(u16, u64),
    Assist(u16, u64),
    Cover(u16, u64),
}

impl Phase {
    // Start from the launch plan on either transition so that arriving
    // restores this slot's role, filters and recovery thresholds.
    pub fn goal(self, mut launch: GoalSource) -> GoalSource {
        match self {
            Self::Defend(center) => {
                let mut goal = launch.base().clone();
                if let GoalDirective::HoldCamp { x, y, z, .. } = &mut goal {
                    [*x, *y, *z] = center;
                }
                launch.set_goal(goal);
            }
            Self::Escape([x, y, z]) | Self::Gather([x, y, z]) => {
                launch.set_goal(GoalDirective::MoveTo {
                    x,
                    y,
                    z,
                    stop_radius: 3.,
                });
            }
            Self::WalkOut([x, y, z]) => launch.set_goal(GoalDirective::MoveTo {
                x,
                y,
                z,
                stop_radius: 5.,
            }),
            Self::Tag(id, revision) | Self::Aim(id, revision) => launch.tag_from_camp(id, revision),
            Self::Cover(spawn_id, revision) => launch.set_goal(GoalDirective::EngageTarget {
                spawn_id,
                revision,
                role: eq_client_agent::CombatRole::MainTank,
            }),
            Self::Assist(member_spawn_id, member_revision) => {
                launch.set_goal(GoalDirective::AssistMember {
                    member_spawn_id,
                    member_revision,
                    role: eq_client_agent::CombatRole::MeleeDps,
                });
            }
            Self::Hold | Self::Return => {}
        }
        if self == Self::Return
            && let GoalDirective::HoldCamp {
                x, y, z, radius, ..
            } = *launch.base()
        {
            launch.set_goal(GoalDirective::MoveTo {
                x,
                y,
                z,
                stop_radius: arrival_radius(radius),
            });
        }
        launch
    }
}

/// Managed groups have at most six slots. A new admission needs a fresh
/// directive. Leaving the phase alone preserves automatic rest and pursuit.
#[derive(Default)]
pub(crate) struct Orders {
    changes: [Option<Phase>; 6],
    progress: [Option<Progress>; 6],
}

impl Orders {
    pub fn progress(&self, slot: u32) -> Option<Progress> {
        self.progress[slot as usize - 1]
    }

    pub fn change(&self, slot: u32) -> Option<Phase> {
        self.changes[slot as usize - 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn return_watch_has_one_deadline_and_stays_outside_aggro_range() {
        let mut json: Value =
            serde_json::from_slice(include_bytes!("../../examples/camp.json")).unwrap();
        let parse = |value: &Value| Plan::parse(&serde_json::to_vec(value).unwrap());
        assert_eq!(parse(&json).unwrap().watch_distance, 100.);
        assert_eq!(parse(&json).unwrap().longest_wait_secs, 180);
        json["watch_distance"] = json!(79);
        assert!(parse(&json).is_err());
        json["watch_distance"] = json!(80);
        assert_eq!(parse(&json).unwrap().watch_distance, 80.);
        json["longest_wait_secs"] = json!(150);
        assert_eq!(parse(&json).unwrap().longest_wait_secs, 150);
        json["longest_wait_secs"] = json!(0);
        assert!(parse(&json).is_err());
    }

    #[test]
    fn healer_is_essential_by_default_and_limits_follow_slot_order() {
        let mut json: Value =
            serde_json::from_slice(include_bytes!("../../examples/camp.json")).unwrap();
        json["roles"] = json!(["main-tank", "puller", "healer", "melee-dps"]);
        let parse = |value: &Value| Plan::parse(&serde_json::to_vec(value).unwrap());
        let plan = parse(&json).unwrap();
        assert!(plan.healer(3));
        assert!(plan.essential(2));
        assert!(!plan.essential(3));
        assert_eq!(plan.heal_limits(), [70, 50, 60, 50]);
        json["heal_below"] = json!([75, 40, 50, 60]);
        assert_eq!(parse(&json).unwrap().heal_limits(), [75, 40, 50, 60]);
        json["heal_below"] = json!([50, 50, 50]);
        assert!(parse(&json).is_err());
        json["heal_below"] = json!([50, 50, 101, 50]);
        assert!(parse(&json).is_err());
    }

    #[test]
    fn a_return_waits_for_pursuit_then_ends_at_the_walkers_arrival_boundary() {
        let plan = Plan::parse(include_bytes!("../../examples/camp.json")).unwrap();
        let now = Instant::now();
        let phase = |member: &Member<'_>| plan.phase(member, now).0;
        let mut member = Member {
            zone: &plan.zone,
            position: WorldPosition {
                x: 1.,
                y: 82.,
                z: 4.,
                heading: 0.,
            },
            phase: Some(Phase::Hold),
            progress: None,
            fighting: true,
        };
        assert_eq!(phase(&member), Phase::Hold);
        member.fighting = false;
        assert_eq!(phase(&member), Phase::Return);
        member.phase = Some(Phase::Return);
        member.fighting = true;
        assert_eq!(phase(&member), Phase::Hold);
        member.fighting = false;
        member.position.y = 32.;
        assert_eq!(phase(&member), Phase::Return);
        member.position.y = 12.1;
        assert_eq!(phase(&member), Phase::Return);
        member.position.y = 12.;
        member.position.z = 8.;
        assert_eq!(phase(&member), Phase::Hold);
        member.position.z = 50.;
        assert_eq!(phase(&member), Phase::Return);
    }

    #[test]
    fn a_small_camp_still_leaves_three_units_to_stop() {
        let mut plan = Plan::parse(include_bytes!("../../examples/camp.json")).unwrap();
        plan.radius = 6.;
        let mut member = Member {
            zone: &plan.zone,
            position: WorldPosition {
                x: 1.,
                y: 5.1,
                z: 4.,
                heading: 0.,
            },
            phase: Some(Phase::Return),
            progress: None,
            fighting: false,
        };
        let now = Instant::now();
        assert_eq!(plan.phase(&member, now).0, Phase::Return);
        member.position.y = 5.;
        assert_eq!(plan.phase(&member, now).0, Phase::Hold);
    }

    #[test]
    fn one_tank_and_an_essential_person_when_named() {
        let mut plan: Value =
            serde_json::from_str(include_str!("../../examples/camp.json")).unwrap();
        let valid = |p: &Value| Plan::parse(p.to_string().as_bytes()).is_ok();
        plan["tank_player"] = json!("guest");
        plan["players"] = json!(["Guest"]);
        plan["essential_players"] = json!(["Guest"]);
        assert!(!valid(&plan));
        plan["roles"][1] = json!("melee-dps");
        assert!(valid(&plan));
        for field in ["players", "essential_players"] {
            plan[field] = json!([]);
            assert!(!valid(&plan));
            plan[field] = json!(["Guest"]);
        }
    }

    #[test]
    fn player_jobs_need_distinct_essential_people_and_no_agent_in_the_same_role() {
        let mut p: Value = serde_json::from_str(include_str!("../../examples/camp.json")).unwrap();
        let valid = |v: &Value| Plan::parse(v.to_string().as_bytes()).is_ok();
        p["players"] = json!(["Guest", "Visitor"]);
        p["essential_players"] = p["players"].clone();
        p["healer_player"] = json!("guest");
        p["puller_player"] = json!("Visitor");
        assert!(!valid(&p));
        p["roles"][0] = json!("melee-dps");
        assert!(valid(&p));
        p["roles"][0] = json!("healer");
        assert!(!valid(&p));
        p["roles"][0] = json!("melee-dps");
        p["essential_players"] = json!(["Guest"]);
        assert!(!valid(&p));
        p["puller_player"] = json!("GUEST");
        assert!(!valid(&p));
    }

    #[test]
    fn malformed_player_lists_do_not_echo_the_private_value() {
        let mut plan: Value =
            serde_json::from_str(include_str!("../../examples/camp.json")).unwrap();
        for field in ["players", "essential_players"] {
            plan[field] = json!("PrivateExample");
            let reason = Plan::parse(plan.to_string().as_bytes()).err().unwrap();
            assert!(!reason.contains("PrivateExample"));
            plan[field] = json!([]);
        }
    }

    #[test]
    fn camp_plan_rejects_incomplete_or_ambiguous_assignments_before_login() {
        let example = include_str!("../../examples/camp.json");
        let valid: Value = serde_json::from_str(example).unwrap();
        for (field, invalid) in [
            ("/zone", json!("no_such_zone")),
            ("/escape", json!([1, 2, 3])),
            ("/escape", json!({"kind":"guards"})),
            (
                "/escape",
                json!({"kind":"guards","point":[1,2,3],"names":["a_guard"]}),
            ),
            (
                "/escape",
                json!({"kind":"zone-line","point":[1,2,3],"zone":"qeytoqrg","gather":[1,2,3]}),
            ),
            (
                "/escape",
                json!({"kind":"guards","point":[1,2,3],"max_distance":0}),
            ),
            ("/anchor/0", json!(1e80)),
            ("/radius", json!(2.99)),
            ("/radius", json!(1e80)),
            ("/spawns/0/position/1", json!(-1e80)),
            ("/spawns/0/names", json!([])),
            ("/spawns/0/names/1", json!("  ")),
            ("/spawns/0/names/0", json!("a\nb")),
            ("/spawns/0/radius", json!(-1)),
            ("/spawns", json!([])),
            ("/roles/0", json!("main-tank")),
            ("/roles/1", json!("melee-dps")),
            ("/roles/2", json!("puller")),
            ("/roles", json!(["puller", "main-tank"])),
        ] {
            let mut plan = valid.clone();
            *plan.pointer_mut(field).unwrap() = invalid;
            assert!(Plan::parse(plan.to_string().as_bytes()).is_err(), "{field}");
        }
        for field in ["respawn_secs", "respawn_sec"] {
            let mut old = valid.clone();
            old["spawns"][0][field] = json!(640);
            assert!(
                Plan::parse(old.to_string().as_bytes())
                    .err()
                    .is_some_and(|reason| reason.contains(field))
            );
        }
        let extra = example.replace("\"radius\": 30", "\"radius\": 30, \"extra\": 1");
        assert!(Plan::parse(extra.as_bytes()).is_err());
    }
}
