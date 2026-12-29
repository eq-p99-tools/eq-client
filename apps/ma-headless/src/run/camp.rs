//! One plan per managed group. Only the anchor crosses the v1 policy boundary.
use crate::host::Host;
use eq_client_agent::AgentOptions;
use serde::Deserialize;
use std::time::Instant;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    zone: String,
    anchor: [f32; 3],
    radius: f32,
    escape: [f32; 3],
    roles: Vec<Role>,
    spawns: Vec<Spawn>,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Role {
    MainTank,
    Puller,
    MeleeDps,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    position: [f32; 3],
    radius: f32,
    names: Vec<String>,
    respawn_secs: u32,
}

impl Plan {
    pub fn read(path: &str) -> Result<Self, &'static str> {
        let bytes = std::fs::read(path).map_err(|_| "cannot read camp plan")?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let plan: Self =
            serde_json::from_slice(bytes).map_err(|_| "invalid camp plan JSON or fields")?;
        if eq_client_core::zones::number(&plan.zone).is_none() {
            return Err("expected a known zone short name");
        }
        let finite = |p: [f32; 3]| p.into_iter().all(f32::is_finite);
        if !finite(plan.anchor)
            || !finite(plan.escape)
            || !plan.radius.is_finite()
            || plan.radius < 3.
        {
            return Err("expected finite camp points and an anchor radius of at least 3");
        }
        if plan.spawns.is_empty()
            || plan.spawns.iter().any(|spawn| {
                !finite(spawn.position)
                    || !spawn.radius.is_finite()
                    || spawn.radius <= 0.
                    || spawn.respawn_secs == 0
                    || spawn.names.is_empty()
                    || spawn
                        .names
                        .iter()
                        .any(|n| n.trim().is_empty() || n.chars().any(char::is_control))
            })
        {
            return Err(
                "expected spawns with finite positions, names, positive radii and respawn times",
            );
        }
        let count = |role| plan.roles.iter().filter(|r| **r == role).count();
        if count(Role::MainTank) != 1 || count(Role::Puller) != 1 || count(Role::MeleeDps) == 0 {
            return Err("expected one main-tank, one puller and at least one melee-dps");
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
                    Role::Puller | Role::MeleeDps => "melee-dps",
                };
                options
                    .clone()
                    .with_goal(&format!("hold-camp:{x},{y},{z},{},{job}", self.radius))
            })
            .collect()
    }

    // Read every slot after the event drain and before any decision. A
    // transfer must never apply the anchor to a different zone. End through
    // the ordinary group shutdown path, including defense while camping.
    pub fn coordinate<'a>(
        &self,
        hosts: impl Iterator<Item = &'a Host>,
        now: Instant,
    ) -> Result<Orders, String> {
        let mut orders = Orders::default();
        for host in hosts {
            if let Some((zone, bound)) = host.camp_member(now) {
                if !self.zone.eq_ignore_ascii_case(zone) {
                    let label = host.zone_label().unwrap_or_else(|| "unknown zone".into());
                    return Err(format!(
                        "group outside the camp plan zone (slot {} in {label})",
                        host.slot
                    ));
                }
                orders.hold[host.slot as usize - 1] = !bound;
            }
        }
        Ok(orders)
    }
}

/// Managed groups have at most six slots. A new admission needs a fresh
/// directive. Leaving the phase alone preserves automatic rest and pursuit.
#[derive(Default)]
pub(crate) struct Orders {
    hold: [bool; 6],
}

impl Orders {
    pub fn starts_hold(&self, slot: u32) -> bool {
        self.hold[slot as usize - 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn camp_plan_rejects_incomplete_or_ambiguous_assignments_before_login() {
        let example = include_str!("../../examples/camp.json");
        let valid: Value = serde_json::from_str(example).unwrap();
        for (field, invalid) in [
            ("/zone", json!("no_such_zone")),
            ("/escape", json!([1, 2])),
            ("/anchor/0", json!(1e80)),
            ("/radius", json!(2.99)),
            ("/radius", json!(1e80)),
            ("/spawns/0/respawn_secs", json!(0)),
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
        let typo = example.replace("respawn_secs", "respawn_sec");
        assert!(Plan::parse(typo.as_bytes()).is_err());
        let extra = example.replace("\"radius\": 30", "\"radius\": 30, \"extra\": 1");
        assert!(Plan::parse(extra.as_bytes()).is_err());
    }
}
