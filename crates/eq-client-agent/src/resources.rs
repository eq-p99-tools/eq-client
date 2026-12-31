//! Own resources and current group membership. Use the same simulation instant
//! for movement, ability recovery and buff estimates. All facts are local to
//! the current admission. Neither a name nor a zone-entry HP byte grants authority.

use crate::{
    Ability, AbilityState, GroupMemberObs, MELEE_ABILITIES, PendingInviteObs, PostureKind, SelfObs,
    SelfStatusObs,
};
use eq_client_core::{
    Capability, FULL_TURN, PostureState, SpawnKind, WorldPosition,
    bind_wound::{BANDAGE, BandageInput},
    inventory::InventorySlot,
    world::{ClientWorld, Spawn},
};
use std::time::{Duration, Instant};

const BUFF_LIMIT: usize = 32;
pub(crate) const GROUP_LIMIT: usize = 5;

/// A required field has no honest v1 representation yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceGap {
    /// Outside an admission or missing the player.
    Player,
    /// Missing level or class.
    Profile,
    /// Invalid position, velocity or heading.
    Motion,
    /// No current HP report beyond the entry placeholder.
    Health,
    /// Unreported posture or one that v1 cannot express.
    Posture,
}

/// Parts of the next observation plus host diagnostics. Only the first three
/// fields are wire data. A missing buff snapshot is distinct from an empty one.
#[derive(Debug)]
pub struct ObservedResources {
    /// Current player state. Buff tuples are (spell ID, estimated remaining
    /// milliseconds), saturating at `u32::MAX`, also used for unknown or permanent.
    pub self_state: SelfObs,
    /// Other members, including members with no unambiguous local spawn.
    pub group: Vec<GroupMemberObs>,
    /// Currently displayed invitation and its generation.
    pub pending_invite: Option<PendingInviteObs>,
    /// The active generation supplied a stun interpretation.
    pub stun_known: bool,
    /// The server supplied the buff table.
    pub buff_snapshot_received: bool,
    /// More effects were observed than the bounded projection retained.
    pub buffs_truncated: bool,
}

/// Returns the unique visible player matching a current roster member. Count
/// duplicates before visibility filtering, as `observed_group_health` does.
pub(crate) fn unique_player<'a>(world: &'a ClientWorld, name: &str) -> Option<&'a Spawn> {
    let mut matches = world
        .spawns()
        .values()
        .filter(|s| s.state.kind == SpawnKind::Player && s.state.name.eq_ignore_ascii_case(name));
    let s = matches.next()?;
    (matches.next().is_none()
        && s.revision != 0
        && s.state.spawn_id != 0
        && !world.is_player(s.state.spawn_id)
        && !s.state.invisible
        && world.can_see(&s.state)
        && !world.hides_by_body(&s.state))
    .then_some(s)
}

fn xyz(position: WorldPosition) -> Option<[f32; 3]> {
    let p = [position.x, position.y, position.z];
    p.into_iter().all(f32::is_finite).then_some(p)
}

/// Roster slots are assigned before sorting. A missing, hidden or ambiguous
/// spawn leaves the roster row present without issuing an actor binding.
pub fn observed_roster(world: &ClientWorld) -> Vec<GroupMemberObs> {
    roster_at(world, None)
}

fn roster_at(world: &ClientWorld, now: Option<Instant>) -> Vec<GroupMemberObs> {
    let Some(group) = world.group() else {
        return Vec::new();
    };
    let from = world.player().and_then(|p| xyz(p.position));
    let mut rows = Vec::with_capacity(GROUP_LIMIT);
    for (index, name) in group.members.iter().take(GROUP_LIMIT).enumerate() {
        let Ok(roster_index) = u8::try_from(index) else {
            continue;
        };
        let actor = unique_player(world, name);
        let pos = actor.and_then(|s| {
            xyz(now.map_or(s.state.position, |at| s.carried(world.generation(), at)))
        });
        let distance = pos
            .zip(from)
            .map(|([x, y, z], [a, b, c])| (x - a).hypot(y - b).hypot(z - c))
            .filter(|v| v.is_finite());
        rows.push(GroupMemberObs {
            roster_index,
            name: name.clone(),
            spawn_id: actor.map(|s| s.state.spawn_id),
            revision: actor.map(|s| s.revision),
            class_id: actor.and_then(|s| s.state.class).filter(|c| *c != 0),
            hp_pct: actor.and_then(|_| world.observed_group_health(index)),
            pos,
            distance,
            is_leader: group
                .leader
                .as_ref()
                .is_some_and(|n| n.eq_ignore_ascii_case(name)),
        });
    }
    rows.sort_unstable_by_key(|m| {
        (
            !m.is_leader,
            m.spawn_id.is_none(),
            m.spawn_id,
            m.roster_index,
        )
    });
    rows
}

fn posture(world: &ClientWorld) -> Option<PostureKind> {
    if world.is_dead() {
        return Some(PostureKind::Dead);
    }
    if world.feign_held() {
        return Some(PostureKind::Feigned);
    }
    let me = world.player()?;
    match world.posture(me.spawn_id).or(me.posture)? {
        PostureState::Standing => Some(PostureKind::Standing),
        PostureState::Ducking => Some(PostureKind::Ducking),
        PostureState::Sitting => Some(PostureKind::Sitting),
        // A lying update alone does not prove feign death.
        _ => None,
    }
}

fn milliseconds(value: Duration) -> u32 {
    u32::try_from(value.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX)
}

fn prerequisites(world: &ClientWorld, ability: Ability, stationary: bool) -> bool {
    let bag = world.worker_inventory();
    let settled = || {
        !world.inventory_moves_pending()
            && bag.moves_settled()
            && !bag.awaiting_correction()
            && !bag.bandage_stock_pending()
    };
    let equipped = |slot, kind| {
        settled()
            && bag
                .items()
                .get(&InventorySlot(slot))
                .is_some_and(|item| item.rules.item_type == kind)
    };
    match ability {
        // The SDK's skill test on an empty table isolates racial Slam.
        Ability::Bash => {
            world.player().is_some_and(|p| ability.known(&[], p.race)) || equipped(14, 8)
        }
        Ability::Backstab => equipped(13, 2),
        Ability::BindWound => {
            stationary
                && settled()
                && world
                    .bandage_input_refusal(BandageInput::DoAbility, false)
                    .is_none()
                && bag.items().iter().any(|(slot, item)| {
                    item.rules.item_type == BANDAGE && (slot.is_equipment() || slot.is_carried())
                })
        }
        _ => true,
    }
}

/// Canonical policy order. Shared recovery comes from the actual client
/// timers. Readiness is local eligibility, never a claim of command success.
pub fn observed_abilities(
    world: &ClientWorld,
    now: Instant,
    velocity: [f32; 3],
) -> Vec<AbilityState> {
    let state = skill_states(world, now, velocity);
    MELEE_ABILITIES.into_iter().map(state).collect()
}

// The fixed rules may use a skill with no version-one action label.
pub(crate) fn skill_states(
    world: &ClientWorld,
    now: Instant,
    velocity: [f32; 3],
) -> impl Fn(Ability) -> AbilityState + '_ {
    let known = world.abilities();
    let stationary = velocity.into_iter().all(|axis| axis == 0.0);
    let usable = world.in_world()
        && world.can(Capability::Abilities)
        && !world.is_stunned()
        && !world.is_unconscious()
        && !world.ability_reply_pending()
        && !world.casting().holds_actions()
        && posture(world) == Some(PostureKind::Standing);
    move |ability| {
        let has_skill = known.contains(&ability);
        let wait = world.ability_wait(ability, now).unwrap_or_default();
        let ready = has_skill
            && usable
            && wait.is_zero()
            && world.ability_offered(ability)
            && prerequisites(world, ability, stationary);
        AbilityState {
            ability,
            has_skill,
            ready,
            remaining_ms: milliseconds(wait),
        }
    }
}

fn buffs(world: &ClientWorld, now: Instant) -> (Vec<(u32, u32)>, bool) {
    let tracker = world.buffs();
    let slots = tracker
        .slots()
        .into_iter()
        .flat_map(|table| table.iter())
        .map(|(&slot, b)| {
            let ms = tracker
                .received_duration(slot, now)
                .and_then(|d| d.estimated_remaining)
                .map_or(u32::MAX, milliseconds);
            (b.spell_id, ms)
        });
    let effects = tracker
        .effects()
        .keys()
        .map(|id| (u32::from(*id), u32::MAX));
    let mut rows: Vec<_> = slots
        .chain(effects)
        .filter(|(id, _)| *id != 0 && *id != u32::MAX)
        .take(BUFF_LIMIT + 1)
        .collect();
    let truncated = rows.len() > BUFF_LIMIT;
    rows.truncate(BUFF_LIMIT);
    (rows, truncated)
}

fn counts(world: &ClientWorld) -> Option<(i64, i64)> {
    if !world.hit_points_settled() {
        return None;
    }
    world.titanium_hit_points().or_else(|| {
        world
            .hit_points()
            .map(|(hp, max)| (i64::from(hp), i64::from(max)))
    })
}

/// Capture the active player's resources using measured EQ-axis velocity and
/// the movement owner's stuck flag. The world supplies current endurance but
/// no verified maximum, so a percentage is unavailable.
///
/// # Errors
/// Returns the first missing required fact. Do not replace it with a default.
pub fn observed_resources(
    world: &ClientWorld,
    now: Instant,
    velocity: [f32; 3],
    stuck: bool,
) -> Result<ObservedResources, ResourceGap> {
    let me = world
        .player()
        .filter(|p| {
            p.spawn_id != 0 && world.session_id().is_some() && (world.in_world() || world.is_dead())
        })
        .ok_or(ResourceGap::Player)?;
    let class_id = me
        .class
        .and_then(|c| u8::try_from(c).ok())
        .filter(|id| *id != 0 && me.level != 0)
        .ok_or(ResourceGap::Profile)?;
    let pos = xyz(me.position).ok_or(ResourceGap::Motion)?;
    let heading = me.position.heading;
    if !(0.0..FULL_TURN).contains(&heading) || !velocity.into_iter().all(f32::is_finite) {
        return Err(ResourceGap::Motion);
    }
    let hp_pct = world
        .observed_player_health()
        .filter(|p| *p <= 100)
        .ok_or(ResourceGap::Health)?;
    let hp = counts(world);
    let (buff_ids, buffs_truncated) = buffs(world, now);
    let self_state = SelfObs {
        spawn_id: me.spawn_id,
        level: me.level,
        class_id,
        pos,
        vel: velocity,
        heading,
        posture: posture(world).ok_or(ResourceGap::Posture)?,
        status: SelfStatusObs {
            stunned: world.is_stunned(),
            unconscious: world.is_unconscious(),
            stuck,
        },
        hp_pct,
        hp_cur: hp.map(|(cur, _)| cur),
        hp_max: hp.map(|(_, max)| max),
        endurance_pct: None,
        auto_attack_on: world.attack().on(),
        abilities: observed_abilities(world, now, velocity),
        buff_ids,
    };
    let pending_invite = world
        .group_invitation()
        .zip(world.group_invitation_id())
        .map(|(name, id)| PendingInviteObs {
            invitation_id: id.get(),
            inviter: name.to_owned(),
        });
    Ok(ObservedResources {
        self_state,
        group: roster_at(world, Some(now)),
        pending_invite,
        stun_known: world.stun_state().is_some(),
        buff_snapshot_received: world.buffs().slots().is_some(),
        buffs_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actors::tests::{admitted_with, npc};
    use eq_client_core::{
        Buff, SpawnState, WorldEvent, WorldUpdate,
        group::{GroupUpdate, InvitationId, InvitationKind},
        stamp::Admitted,
        world::NoSpells,
    };
    use eq_network_game::abilities::AbilityAnswer;

    fn game(w: &mut ClientWorld, event: WorldEvent) {
        w.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
    }

    fn admitted(race: u32) -> ClientWorld {
        let mut skills = vec![0; 80];
        for id in [Ability::Kick, Ability::Bash, Ability::Taunt] {
            skills[usize::try_from(id.skill()).unwrap()] = 50;
        }
        admitted_with(vec![Capability::Abilities], |player| {
            player.race = race;
            player.skills = Some(skills);
        })
    }

    fn friend(spawn_id: u16, name: &str) -> SpawnState {
        SpawnState {
            name: name.into(),
            kind: SpawnKind::Player,
            level: 24,
            hp_percent: Some(1),
            ..npc(spawn_id)
        }
    }

    fn percent(w: &mut ClientWorld, spawn_id: u16, percent: u8) {
        game(w, WorldEvent::HealthPercent { spawn_id, percent });
    }

    #[test]
    fn racial_slam_shared_strike_timer_and_posture_use_world_state() {
        let now = Instant::now();
        let human = admitted(1);
        let skills = observed_abilities(&human, now, [0.0; 3]);
        assert_eq!(
            skills.iter().map(|s| s.ability).collect::<Vec<_>>(),
            MELEE_ABILITIES
        );
        assert!(skills[0].ready && skills[1].has_skill && !skills[1].ready);
        assert!(skills[11].has_skill && !skills[11].ready);
        let mut w = admitted(9);
        assert!(observed_abilities(&w, now, [0.0; 3])[1].ready);
        w.apply(
            &WorldUpdate::Game(WorldEvent::AbilityAnswer(Admitted {
                session_id: 1,
                event: AbilityAnswer::Used {
                    ability: Ability::Kick,
                    ready_in: Duration::from_secs(3),
                    string_id: None,
                },
            })),
            now,
            &NoSpells,
        );
        let active = observed_abilities(&w, now + Duration::from_millis(125), [0.0; 3]);
        for skill in &active[..2] {
            assert!(!skill.ready);
            assert_eq!(skill.remaining_ms, 2875);
        }
        assert!(active[9].ready);
        let after = now + Duration::from_secs(3);
        assert!(observed_abilities(&w, after, [0.0; 3])[1].ready);
        percent(&mut w, 7, 86);
        game(
            &mut w,
            WorldEvent::Posture {
                spawn_id: 7,
                posture: PostureState::Sitting,
            },
        );
        let own = observed_resources(&w, after, [0.0; 3], true)
            .unwrap()
            .self_state;
        assert_eq!(own.posture, PostureKind::Sitting);
        assert!(own.status.stuck && !own.abilities[0].ready);
    }

    #[test]
    fn entry_health_is_not_evidence_and_duration_uses_the_observation_clock() {
        let mut w = admitted(1);
        let now = Instant::now();
        assert_eq!(
            observed_resources(&w, now, [0.0; 3], false).unwrap_err(),
            ResourceGap::Health
        );
        percent(&mut w, 7, 88);
        let buff = |spell_id, duration_ticks| {
            Some(Buff {
                spell_id,
                duration_ticks,
                caster_level: 1,
                effect_type: 2,
                bard_modifier: 10,
                counters: 0,
                caster_id: 7,
            })
        };
        w.apply(
            &WorldUpdate::Game(WorldEvent::BuffSnapshot(vec![
                buff(101, 2),
                None,
                buff(109, -1),
            ])),
            now,
            &NoSpells,
        );
        let got = observed_resources(&w, now + Duration::from_secs(1), [0.0; 3], false).unwrap();
        assert!(got.buff_snapshot_received && !got.buffs_truncated);
        let own = got.self_state;
        assert_eq!(own.hp_pct, 88);
        assert_eq!(
            (own.hp_cur, own.hp_max, own.endurance_pct),
            (None, None, None)
        );
        assert_eq!(own.buff_ids, [(101, 11000), (109, u32::MAX)]);
    }

    #[test]
    fn leader_first_then_present_by_id_then_absent_in_roster_order() {
        let mut w = admitted(1);
        percent(&mut w, 7, 85);
        game(
            &mut w,
            WorldEvent::Group(GroupUpdate::Invited {
                inviter: "Leader".into(),
                player: "Example".into(),
                kind: InvitationKind::Initial,
                id: InvitationId::new(8),
            }),
        );
        assert_eq!(
            observed_resources(&w, Instant::now(), [0.0; 3], false)
                .unwrap()
                .pending_invite
                .unwrap()
                .invitation_id,
            8
        );
        game(
            &mut w,
            WorldEvent::Group(GroupUpdate::Members {
                leader: "Leader".into(),
                members: ["Away", "Later", "Earlier", "Leader", "Absent"]
                    .map(str::to_owned)
                    .to_vec(),
            }),
        );
        game(
            &mut w,
            WorldEvent::Spawns(vec![
                friend(22, "Later"),
                friend(16, "Earlier"),
                friend(34, "Leader"),
            ]),
        );
        percent(&mut w, 22, 74);
        let rows = observed_roster(&w);
        assert_eq!(
            rows.iter().map(|m| m.roster_index).collect::<Vec<_>>(),
            [3, 2, 1, 0, 4]
        );
        assert!(rows[0].is_leader && rows[0].revision.is_some());
        assert_eq!(rows[0].hp_pct, None);
        assert_eq!(rows[2].hp_pct, Some(74));
        assert_eq!(rows[3].spawn_id, None);
        let mut duplicate = friend(41, "LATER");
        duplicate.invisible = true;
        game(&mut w, WorldEvent::Spawns(vec![duplicate]));
        let rows = observed_roster(&w);
        let ambiguous = &rows[3];
        assert_eq!(ambiguous.name, "Later");
        assert_eq!(
            (ambiguous.spawn_id, ambiguous.revision, ambiguous.hp_pct),
            (None, None, None)
        );
        assert!(ambiguous.pos.is_none() && ambiguous.class_id.is_none());
    }
}
