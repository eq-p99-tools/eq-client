//! Shared, receipt-ordered deltas between policy observations. Only the
//! world can establish a death or a new admission. Worker submissions are
//! never evidence that an NPC changed victim.

use crate::{AgentEvent, ChatChannel, FeedbackKind, LatestVictims};
use eq_client_core::{
    SpawnKind, WorldEvent, WorldUpdate,
    chat::{ChannelName, ChatLine, Source},
    combat::{DAMAGE_SHIELD_KINDS, Damage, DamageOutcome, SPELL_DAMAGE_KIND},
    tongues::{self, Hearing},
    world::{Changes, ClientWorld, Notice, Party, Reset},
};
use std::time::Duration;

/// How a group signal was understood. Independent of the v1 chat event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalOrigin {
    /// An exact phrase in the fixed vocabulary.
    Phrase,
    /// An interpretation of free text.
    Interpreted,
}

const LIMIT: usize = 256;

/// One character on one connection. Drain once per observation. Do not
/// carry this across a new login, even if it reuses an admission number.
#[derive(Default)]
pub struct EventRing {
    entries: Vec<AgentEvent>,
    missed: usize,
    awaiting_respawn: bool,
}

impl EventRing {
    pub(crate) fn missed(&self) -> usize {
        self.missed
    }

    /// Append one update immediately after applying it to the world. Supply
    /// the same elapsed time base and victim store used by actor observations.
    /// Keep recording through death and the subsequent transfer.
    pub fn record(
        &mut self,
        world: &ClientWorld,
        update: &WorldUpdate,
        changes: &Changes,
        elapsed: Duration,
        victims: &mut LatestVictims,
    ) {
        if matches!(
            changes.reset,
            Some(Reset::Camped | Reset::Lost { ended: true, .. })
        ) {
            *self = Self::default();
            return;
        }
        let Some(admission) = world.session_id() else {
            return;
        };
        if changes.entered {
            *victims = LatestVictims::new(admission);
            self.push(AgentEvent::ZoneChanged {
                zone: world.zone().to_owned(),
                admission_id: admission,
            });
            if std::mem::take(&mut self.awaiting_respawn) {
                self.push(AgentEvent::SelfRespawned {
                    zone: world.zone().to_owned(),
                });
            }
        } else if changes.reset == Some(Reset::Died) {
            self.awaiting_respawn = true;
            self.push(AgentEvent::SelfDied);
        } else if world.in_world() && !changes.ignored() {
            match update {
                WorldUpdate::Game(WorldEvent::Death(death)) => {
                    if let Ok(spawn_id) = u16::try_from(death.spawn_id)
                        && spawn_id != 0
                        && changes.notices.iter().any(|n| {
                            matches!(
                                n,
                                Notice::Slain {
                                    victim: Party::Named(_),
                                    ..
                                }
                            )
                        })
                    {
                        // ClientWorld clears selection before returning. On a
                        // death, this bit reports the pre-update selection.
                        self.push(AgentEvent::ActorDied {
                            spawn_id,
                            was_target: changes.attack_ended,
                        });
                    }
                }
                WorldUpdate::Game(WorldEvent::Damage(_)) => {
                    for hit in &changes.damage {
                        if let Some(event) = combat(world, hit, admission, elapsed, victims) {
                            self.push(event);
                        }
                    }
                }
                WorldUpdate::Game(WorldEvent::TargetOfTarget(Some(id))) if world.is_player(*id) => {
                    switch_to_self(world, admission, elapsed, victims, *id);
                }
                WorldUpdate::Chat(line) => {
                    if let Some(event) = displayed_chat(world, line) {
                        self.push(event);
                    }
                }
                _ => {}
            }
            for notice in &changes.notices {
                if let Some(kind) = feedback(notice) {
                    self.push(AgentEvent::ActionFeedback(kind));
                }
            }
        }
    }

    fn push(&mut self, event: AgentEvent) {
        if self.entries.len() == LIMIT {
            self.missed = self.missed.saturating_add(1);
        } else {
            self.entries.push(event);
        }
    }

    /// Consume the interval once, preserving receive order across zone
    /// boundaries. A gap invalidates the entire interval for decisions.
    ///
    /// # Errors
    /// Returns the count of events beyond capacity. Resume with a fresh
    /// observation. Latest-victim evidence continues updating during a gap.
    pub fn drain(&mut self) -> Result<Vec<AgentEvent>, usize> {
        let missed = std::mem::take(&mut self.missed);
        if missed == 0 {
            Ok(std::mem::take(&mut self.entries))
        } else {
            self.entries.clear();
            Err(missed)
        }
    }
}

// Only a typed refusal or an official string ID can report a failure.
// Never parse an incoming player's text or arbitrary substrings.
fn feedback(notice: &Notice) -> Option<FeedbackKind> {
    match notice {
        Notice::AbilityRefused {
            string_id: Some(124),
            ..
        }
        | Notice::ServerString { id: 124, .. } => Some(FeedbackKind::TooFarAway),
        Notice::ServerString { id: 0xae, .. } => Some(FeedbackKind::Stunned),
        Notice::AbilityRefused { reason, .. } if reason == "Ability recovery time not yet met." => {
            Some(FeedbackKind::AbilityNotReady)
        }
        Notice::AbilityRefused { reason, .. } if reason == "You must stand to forage" => {
            Some(FeedbackKind::NotStanding)
        }
        _ => None,
    }
}

fn visible(world: &ClientWorld, id: u16) -> Option<u16> {
    (id != 0
        && (world.is_player(id)
            || world.spawn(id).is_some_and(|s| {
                !s.state.invisible && !world.hides_by_body(&s.state) && world.can_see(&s.state)
            })))
    .then_some(id)
}

fn npc_revision(world: &ClientWorld, id: u16) -> Option<u64> {
    let spawn = world.spawn(id)?;
    (!world.is_player(id) && world.displayed_spawn_kind(&spawn.state) == SpawnKind::Npc)
        .then_some(spawn.revision)
}

fn classify_strike(hit: &Damage) -> Option<(i32, bool)> {
    let damage = match hit.outcome {
        DamageOutcome::Hit(n) => i32::try_from(n).ok()?,
        DamageOutcome::Tapped(_) | DamageOutcome::Landed | DamageOutcome::Other(_) => return None,
        _ => 0,
    };
    // EQEmu applies SkillDamageTypes (common/eq_constants.h) before sending
    // OP_Damage. The SDK preserves that byte. Punches arrive as 4, all
    // kicks as 30 and both piercing skills as 36.
    let is_melee =
        hit.spell_id.is_none() && matches!(hit.kind, 0 | 1 | 4 | 8 | 10 | 21 | 23 | 30 | 36 | 74);
    Some((damage, is_melee))
}

/// An observed fight involving another character can claim a planned pull
/// target. Both endpoints must be visible, just as for a combat event.
pub fn other_fight(world: &ClientWorld, hit: &Damage) -> Option<(u16, u64)> {
    let (damage, melee) = classify_strike(hit)?;
    let source = visible(world, hit.source_id)?;
    let target = visible(world, hit.target_id)?;
    if world.is_player(source) || world.is_player(target) || (!melee && damage == 0) {
        return None;
    }
    [target, source]
        .into_iter()
        .find_map(|id| npc_revision(world, id).map(|revision| (id, revision)))
}

/// Prefer the tank's most recently observed melee opponent, then an NPC
/// attacking the tank. Both iterators use this observer's live bindings.
/// Supply swings newest first. This is evidence, never attack permission.
pub fn tank_opponent(
    tank: u16,
    mut swings: impl Iterator<Item = (u16, (u16, u64))>,
    attackers: impl Iterator<Item = ((u16, u64), u16)>,
) -> Option<(u16, u64)> {
    swings
        .find_map(|(from, target)| (from == tank).then_some(target))
        .or_else(|| {
            attackers
                .filter_map(|(actor, victim)| (victim == tank).then_some(actor))
                .min()
        })
}

/// True for a locally visible melee swing, including misses between other actors.
pub fn observed_melee(world: &ClientWorld, hit: &Damage) -> bool {
    matches!(classify_strike(hit), Some((_, true)))
        && visible(world, hit.source_id).is_some()
        && visible(world, hit.target_id).is_some()
}

/// Identify the visible NPC in a melee exchange involving this player.
/// Use the same evidence as a combat event, including a missed swing.
pub fn melee_opponent(world: &ClientWorld, hit: &Damage) -> Option<(u16, u64)> {
    let (_, true) = classify_strike(hit)? else {
        return None;
    };
    let id = if world.is_player(hit.source_id) {
        hit.target_id
    } else if world.is_player(hit.target_id) {
        hit.source_id
    } else {
        return None;
    };
    Some((visible(world, id)?, npc_revision(world, id)?))
}

fn combat(
    world: &ClientWorld,
    hit: &Damage,
    admission: u64,
    elapsed: Duration,
    victims: &mut LatestVictims,
) -> Option<AgentEvent> {
    let (damage, is_melee) = classify_strike(hit)?;
    let attacker_id = visible(world, hit.source_id);
    let defender_id = visible(world, hit.target_id);
    if attacker_id.is_none() && defender_id.is_none() {
        return None;
    }
    if is_melee
        && damage > 0
        && world.is_player(hit.source_id)
        && let Some(id) = defender_id
        && let Some(revision) = npc_revision(world, id)
    {
        victims.dealt_hit(admission, (id, revision), elapsed);
    }
    if is_melee
        && let Some(id) = attacker_id
        && let Some(revision) = npc_revision(world, id)
    {
        // Self is identified by admission even before its zone spawn arrives.
        // Any switch to an unresolved victim supersedes the previous victim.
        let victim = defender_id.and_then(|other| {
            if world.is_player(other) {
                Some((other, admission))
            } else {
                world.spawn(other).map(|spawn| (other, spawn.revision))
            }
        });
        victims.record(admission, (id, revision), victim, elapsed);
    } else if world.is_player(hit.target_id)
        && !world.is_player(hit.source_id)
        && (is_melee || (damage > 0 && hit.source_id != 0 && hit.kind <= SPELL_DAMAGE_KIND))
    {
        // A hidden swing or incoming ranged/spell damage can interrupt rest.
        // Environmental records and damage shields are not incoming attacks.
        victims.interrupt_rest(admission, elapsed);
    }
    Some(AgentEvent::CombatHit {
        attacker_id,
        defender_id,
        damage,
        is_melee,
        is_damage_shield: DAMAGE_SHIELD_KINDS.contains(&hit.kind),
    })
}

fn switch_to_self(
    world: &ClientWorld,
    admission: u64,
    elapsed: Duration,
    victims: &mut LatestVictims,
    me: u16,
) {
    // The wire names only the victim. Require a resolved, current selection
    // and a displayed switch from another recent melee victim. Repeated
    // health reports must never extend aggro without another swing.
    if let Some(id) = world.target_intent().and_then(|state| state.spawn_id)
        && visible(world, id).is_some()
        && world.target_of_target_health().is_some()
        && let Some(revision) = npc_revision(world, id)
        && victims
            .victim(admission, elapsed, id, revision)
            .is_some_and(|(other, _)| other != me)
    {
        victims.record(admission, (id, revision), Some((me, admission)), elapsed);
    }
}

/// Apply the listener's language rules before interpreting a group line.
pub fn displayed_chat(world: &ClientWorld, line: &ChatLine) -> Option<AgentEvent> {
    if line.source != Source::Server {
        return None;
    }
    let channel = match line.channel {
        ChannelName::Say => ChatChannel::Say,
        ChannelName::Tell => ChatChannel::Tell,
        ChannelName::Group => ChatChannel::Group,
        _ => return None,
    };
    let sender = line.sender.as_ref().filter(|s| !s.is_empty())?;
    let player = world.player()?;
    // ChatLine at the worker boundary precedes language processing. Keep
    // only the displayed text, never wire bytes, links or the recipient.
    let mut heard = line.clone();
    tongues::hear(
        &mut heard,
        &Hearing {
            player: &player.name,
            own: player.languages.as_deref(),
            game_master: player.appearance.titanium_gm.is_some_and(|flag| flag != 0)
                || player.listing.game_master,
            sender_game_master: world.game_master_in_zone(sender),
            listener_stage: world.listener_garble(),
            letters: tongues::listener_letters(world.generation()),
        },
    );
    Some(AgentEvent::Chat {
        channel,
        sender: sender.clone(),
        text: heard.message.text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actors::tests::{admitted, npc};
    use eq_client_core::{
        Death, ZoningAnswer,
        chat::Message,
        server_rules::Server,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::NoSpells,
    };
    use eq_network_game::abilities::{Ability, AbilityAnswer};
    use std::time::Instant;

    struct Feed {
        world: ClientWorld,
        ring: EventRing,
        victims: LatestVictims,
    }

    impl Feed {
        fn new() -> Self {
            let mut feed = Self {
                world: admitted(),
                ring: EventRing::default(),
                victims: LatestVictims::new(1),
            };
            let mut ally = npc(9);
            ally.kind = SpawnKind::Player;
            feed.game(WorldEvent::Spawns(vec![npc(8), ally]));
            feed
        }

        fn receive(&mut self, update: &WorldUpdate, at: u64) {
            self.receive_at(update, Duration::from_secs(at));
        }

        fn receive_at(&mut self, update: &WorldUpdate, at: Duration) {
            let changes = self.world.apply(update, Instant::now(), &NoSpells);
            self.ring
                .record(&self.world, update, &changes, at, &mut self.victims);
        }

        fn game(&mut self, event: WorldEvent) {
            self.receive(&WorldUpdate::Game(event), 0);
        }

        fn victim(&self, at: u64) -> Option<(u16, u64)> {
            self.victims.victim(
                1,
                Duration::from_secs(at),
                8,
                self.world.spawn(8).unwrap().revision,
            )
        }
    }

    fn strike(target_id: u16, kind: u8, outcome: DamageOutcome) -> WorldEvent {
        WorldEvent::Damage(Damage {
            target_id,
            source_id: 8,
            kind,
            spell_id: None,
            outcome,
            push: None,
        })
    }

    #[test]
    fn punches_alone_refresh_defense_outside_camp() {
        // The player is inside camp, the NPC at x = -4 is two units outside.
        let goal = crate::GoalDirective::HoldCamp {
            x: 38.,
            y: 0.,
            z: 0.,
            radius: 40.,
            role: crate::CombatRole::Solo,
            filter: crate::CampFilter::default(),
        };
        for (first, second, check, amount) in [
            (41_600, 45_600, 46_700, 23_i32),
            (72_700, 76_800, 77_800, 7),
            (72_700, 77_600, 80_600, 0),
        ] {
            let mut feed = Feed::new();
            for (when, damage) in [(first, 7), (second, amount)] {
                // Synthetic Titanium OP_Damage body, target 7, source 8.
                let mut body = [0_u8; 23];
                body[..5].copy_from_slice(&[7, 0, 8, 0, 4]);
                body[7..11].copy_from_slice(&damage.to_le_bytes());
                let hit = eq_network_game::combat::damage(&body).unwrap();
                assert_eq!((hit.kind, hit.spell_id), (4, None));
                let update = WorldUpdate::Game(WorldEvent::Damage(hit));
                feed.receive_at(&update, Duration::from_millis(when));
                assert!(matches!(
                    feed.ring.drain().unwrap().as_slice(),
                    [AgentEvent::CombatHit { is_melee: true, damage: n, .. }] if *n == damage
                ));
            }
            let mut evidence = crate::actors::ActorEvidence::new(1);
            evidence.victims = feed.victims;
            let seen = evidence
                .actors(
                    &feed.world,
                    (Instant::now(), Duration::from_millis(check)),
                    &goal,
                    None,
                    |_| Some(2.),
                )
                .unwrap();
            let npc = seen.nearby.iter().find(|a| a.spawn_id == 8).unwrap();
            assert!(npc.combat.is_hitting_me && npc.combat.goal_authorized);
            assert_eq!(
                evidence
                    .victims
                    .victim(1, Duration::from_millis(second + 5_000), 8, npc.revision),
                None
            );
        }
    }

    #[test]
    fn raw_skill_numbers_cannot_establish_a_melee_victim() {
        let mut feed = Feed::new();
        for kind in [2, 3, 26, 28, 38, 52, 77] {
            feed.game(strike(7, kind, DamageOutcome::Hit(1)));
            assert_eq!(feed.victim(0), None, "damage type {kind}");
        }
    }

    #[test]
    fn only_shield_records_mark_the_return_damage_on_the_wire() {
        let mut feed = Feed::new();
        for kind in DAMAGE_SHIELD_KINDS.chain([4, SPELL_DAMAGE_KIND]) {
            feed.game(strike(9, kind, DamageOutcome::Hit(3)));
            let events = feed.ring.drain().unwrap();
            let [event] = events.as_slice() else {
                panic!("expected one hit for {kind}")
            };
            let bytes = rmp_serde::to_vec_named(event).unwrap();
            let wire: serde_json::Value = rmp_serde::from_slice(&bytes).unwrap();
            let hit = &wire["CombatHit"];
            assert_eq!(hit["attacker_id"], 8);
            assert_eq!(hit["defender_id"], 9);
            assert_eq!(hit["damage"], 3);
            assert_eq!(hit["is_melee"], kind == 4);
            assert_eq!(
                hit.get("is_damage_shield")
                    .and_then(serde_json::Value::as_bool),
                (244..=249).contains(&kind).then_some(true)
            );
            assert_eq!(&rmp_serde::from_slice::<AgentEvent>(&bytes).unwrap(), event);
        }
    }

    #[test]
    fn only_direct_incoming_attacks_interrupt_rest_without_a_melee_binding() {
        let mut feed = Feed::new();
        feed.game(strike(9, 7, DamageOutcome::Hit(9)));
        feed.game(strike(7, 7, DamageOutcome::Miss));
        feed.game(strike(7, 244, DamageOutcome::Hit(9)));
        for (source_id, kind) in [(0, 252), (7, SPELL_DAMAGE_KIND)] {
            feed.game(WorldEvent::Damage(Damage {
                source_id,
                target_id: 7,
                kind,
                spell_id: None,
                outcome: DamageOutcome::Hit(2),
                push: None,
            }));
        }
        assert!(!feed.victims.rest_interrupted(Duration::ZERO));
        feed.game(strike(7, SPELL_DAMAGE_KIND, DamageOutcome::Hit(1)));
        assert!(feed.victims.rest_interrupted(Duration::ZERO));
        assert_eq!(feed.victim(0), None);
    }

    #[test]
    fn only_melee_updates_the_victim_and_selection_survives_in_death_event() {
        let mut feed = Feed::new();
        feed.world.select_target(Some(8));
        feed.game(strike(9, 0, DamageOutcome::Hit(5)));
        let ally = Some((9, feed.world.spawn(9).unwrap().revision));
        assert_eq!(feed.victim(0), ally);
        feed.game(strike(7, 7, DamageOutcome::Hit(2)));
        assert_eq!(feed.victim(0), ally);
        feed.game(strike(7, 30, DamageOutcome::Parry));
        assert_eq!(feed.victim(0), Some((7, 1)));
        feed.game(WorldEvent::Death(Death {
            spawn_id: 8,
            killer_id: 7,
            corpse_id: 8,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }));
        assert_eq!(feed.world.target().selected, None);
        assert!(matches!(
            feed.ring.drain().unwrap().as_slice(),
            [
                AgentEvent::CombatHit {
                    damage: 5,
                    is_melee: true,
                    ..
                },
                AgentEvent::CombatHit {
                    damage: 2,
                    is_melee: false,
                    ..
                },
                AgentEvent::CombatHit {
                    damage: 0,
                    is_melee: true,
                    ..
                },
                AgentEvent::ActorDied {
                    spawn_id: 8,
                    was_target: true
                }
            ]
        ));
        assert_eq!(feed.ring.drain().unwrap(), [] as [AgentEvent; 0]);
    }

    #[test]
    fn taunt_submission_is_not_a_switch_and_repeated_reports_do_not_prolong_one() {
        let mut feed = Feed::new();
        feed.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 4,
                    spawn_id: Some(8),
                    available: true,
                },
            },
        }));
        feed.game(strike(9, 4, DamageOutcome::Miss));
        feed.game(WorldEvent::AbilityAnswer(Admitted {
            session_id: 1,
            event: AbilityAnswer::Used {
                ability: Ability::Taunt,
                ready_in: Duration::from_secs(6),
                string_id: None,
            },
        }));
        assert_eq!(
            feed.victim(0),
            Some((9, feed.world.spawn(9).unwrap().revision))
        );
        let report = WorldUpdate::Game(WorldEvent::TargetOfTarget(Some(7)));
        feed.receive(&report, 1);
        assert_eq!(feed.victim(1), Some((7, 1)));
        feed.receive(&report, 4);
        assert_eq!(feed.victim(6), None);
    }

    #[test]
    fn only_accepted_feedback_and_heard_text_enter_the_delta() {
        let mut feed = Feed::new();
        let mut line = ChatLine {
            channel: ChannelName::Group,
            sender: Some("Rin".into()),
            target: None,
            message: Message {
                message: Some("private".into()),
                message_hex: None,
                text: "Ability recovery time not yet met.".into(),
                item_links: vec![],
            },
            source: Source::Server,
            message_type: None,
            tongue: None,
        };
        feed.receive(&WorldUpdate::Chat(line.clone()), 0);
        line.source = Source::Client;
        feed.receive(&WorldUpdate::Chat(line), 0);
        for session_id in [2, 1] {
            feed.game(WorldEvent::AbilityAnswer(Admitted {
                session_id,
                event: AbilityAnswer::Refused {
                    reason: "Your target is out of reach".into(),
                    string_id: Some(124),
                    arguments: vec![],
                },
            }));
        }
        assert_eq!(
            feed.ring.drain().unwrap(),
            vec![
                AgentEvent::Chat {
                    channel: ChatChannel::Group,
                    sender: "Rin".into(),
                    text: "Ability recovery time not yet met.".into()
                },
                AgentEvent::ActionFeedback(FeedbackKind::TooFarAway)
            ]
        );
    }

    #[test]
    fn unknown_language_only_reaches_the_agent_after_the_listener_stage() {
        let mut feed = Feed::new();
        feed.world = crate::actors::tests::admitted_with(vec![], |player| {
            player.languages = Some(vec![0; tongues::LANGUAGES]);
        });
        feed.game(WorldEvent::Rules(eq_network_game::rules::WorldRules {
            listener_garble: Some(true),
            ..Default::default()
        }));
        let line = ChatLine {
            channel: ChannelName::Say,
            sender: Some("Rin".into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: "A line in an unfamiliar language".into(),
                item_links: vec![],
            },
            source: Source::Server,
            message_type: None,
            tongue: Some(tongues::Heard {
                language: 2,
                skill: 100,
                channel: 8,
                named: false,
            }),
        };
        let mut heard = line.message.clone();
        tongues::listener_stage(
            &mut heard,
            0,
            tongues::Letters::Titanium,
            &mut tongues::Rolls::new(tongues::seed(&line)),
        );
        assert_ne!(heard.text, line.message.text);
        feed.receive(&WorldUpdate::Chat(line), 0);
        assert_eq!(
            feed.ring.drain().unwrap(),
            [AgentEvent::Chat {
                channel: ChatChannel::Say,
                sender: "Rin".into(),
                text: heard.text,
            }]
        );
    }

    #[test]
    fn bind_only_death_is_reported_once_and_respawn_waits_for_admission() {
        let mut feed = Feed::new();
        let player = feed.world.player().unwrap().clone();
        for _ in 0..2 {
            feed.game(WorldEvent::ZoningAnswer(Admitted {
                session_id: 1,
                event: ZoningAnswer::DeathBind,
            }));
        }
        assert_eq!(feed.ring.drain().unwrap(), vec![AgentEvent::SelfDied]);
        feed.game(WorldEvent::Entered {
            capabilities: vec![],
            choices: vec![],
            session_id: 2,
            zone: "arena".into(),
            player: Box::new(player),
            far_clip: None,
            server: Server::EqEmu,
            zone_id: 0,
        });
        assert_eq!(
            feed.ring.drain().unwrap(),
            vec![
                AgentEvent::ZoneChanged {
                    zone: "arena".into(),
                    admission_id: 2
                },
                AgentEvent::SelfRespawned {
                    zone: "arena".into()
                }
            ]
        );
    }

    #[test]
    fn gap_discards_the_interval_but_still_updates_aggro() {
        let mut feed = Feed::new();
        for _ in 0..LIMIT {
            feed.ring
                .push(AgentEvent::ActionFeedback(FeedbackKind::Stunned));
        }
        feed.game(strike(7, 0, DamageOutcome::Miss));
        assert_eq!(feed.ring.drain(), Err(1));
        assert_eq!(feed.victim(0), Some((7, 1)));
        assert!(!feed.victims.rest_interrupted(Duration::ZERO));
        assert_eq!(feed.ring.drain().unwrap(), [] as [AgentEvent; 0]);
    }
}
