//! A separate watch per observer. Only group speech and visible actions
//! can release a person's hold. Losing sight never supplies an answer.
use super::{Key, Plan, distance};
use crate::host::{Host, Wait};
use eq_client_agent::observed_roster;
use eq_client_core::PostureState;
use std::time::{Duration, Instant};

pub(super) const FROZEN: Duration = Duration::from_secs(8);
const IDLE: Duration = Duration::from_secs(180);
// People say they leave while they still fight, walk back or sit down.
const SETTLED: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Watch {
    people: Vec<Person>,
    healer: Option<usize>,
    tank: Option<(usize, Key)>,
    // None outside combat. During a fight, did this observer see a tank swing?
    fight: Option<bool>,
    unanswered: bool,
}

#[derive(Default)]
struct Person {
    last: Option<(Key, [f32; 3], Option<PostureState>)>,
    active: Option<Instant>,
    low: Option<Instant>,
    ready: Option<Instant>,
    rejoined: bool,
    // Since the call, or the last stir that still belonged to leaving.
    away: Option<Instant>,
}

impl Person {
    fn observe(
        &mut self,
        host: &mut Host,
        key: Key,
        pos: [f32; 3],
        now: Instant,
        healer: bool,
        pulling: bool,
    ) -> (bool, bool) {
        let posture = host.pull_world(now).and_then(|w| w.posture(key.0));
        let changed = self
            .last
            .replace((key, pos, posture))
            .is_some_and(|(id, old, pose)| {
                id == key
                    && (pos
                        .into_iter()
                        .zip(old)
                        .any(|(a, b)| (a - b).abs() > f32::EPSILON)
                        || posture != pose)
            });
        let swung = host.swings.seen.iter().any(|(from, _)| *from == key);

        let reply = host.person_speech(key);
        let spoke = reply.is_some();
        let caster = reply.as_ref().is_some_and(|r| r.caster);
        let away = reply.as_ref().and_then(|r| r.away);
        if let Some((low, at)) = reply.and_then(|r| r.mana)
            && (healer || caster)
        {
            if low {
                self.low.get_or_insert(at);
                self.ready = None;
            } else {
                self.low = None;
                self.ready = Some(at);
                // The five-minute limit is for unanswered prompts. A new
                // hard pull may need a fresh answer after this one expires.
                if healer {
                    host.healer_answered();
                }
                self.rejoined = false;
            }
        }
        if pulling
            && let Some(since) = self.low
            && now.saturating_duration_since(since) >= Duration::from_secs(90)
        {
            host.ask_after_low(key, since, now, IDLE);
        }
        self.active.get_or_insert(now);
        if changed || swung || spoke {
            self.active = Some(now);
        }
        if let Some(value) = away {
            self.away = value.then_some(now);
        } else if swung || changed && posture != Some(PostureState::Sitting) {
            self.stirred(now);
        }

        (swung, swung || changed || away == Some(false))
    }

    // Only a stir after a quiet while means that the person is back.
    fn stirred(&mut self, now: Instant) {
        self.away = self
            .away
            .filter(|&since| now.saturating_duration_since(since) < SETTLED)
            .map(|_| now);
    }
}

impl Watch {
    pub(super) fn observe(&mut self, plan: &Plan, host: &mut Host, now: Instant, pulling: bool) {
        host.ask_tank(None, now, IDLE);
        host.healer_question(None, now);
        self.healer = None;
        if plan.essential_players.is_empty() {
            return;
        }
        self.people
            .resize_with(plan.essential_players.len(), Person::default);
        self.tank = None;
        let Some(world) = host.pull_world(now) else {
            self.fight = None;
            return;
        };
        let roster = observed_roster(world);
        let fighting = host.camp_threats(now).any(|(id, _)| {
            world
                .spawn(id)
                .is_some_and(|s| distance(plan, s.state.position) <= plan.radius)
        });
        for (i, name) in plan.essential_players.iter().enumerate() {
            let person = &mut self.people[i];
            let healer = plan.is_healer_player(name);
            let Some(row) = roster.iter().find(|m| m.name.eq_ignore_ascii_case(name)) else {
                // A group departure ends the hold. An unbound roster row
                // below only means we cannot see this person right now.
                *person = Person {
                    rejoined: healer && (person.active.is_some() || person.rejoined),
                    ..Person::default()
                };
                if plan.is_tank_player(name) {
                    self.unanswered = false;
                    host.tank_answered();
                }
                continue;
            };
            let Some((key, pos)) = row
                .spawn_id
                .zip(row.revision)
                .zip(row.pos)
                .filter(|_| row.hp_pct != Some(0))
            else {
                if healer && person.active.is_some() {
                    person.rejoined = true;
                    person.ready = None;
                }
                person.last = None;
                continue;
            };
            if healer {
                self.healer = Some(i);
                if person.last.is_some_and(|(old, _, _)| old != key) {
                    person.rejoined = true;
                    person.ready = None;
                }
            }
            let (swung, answered) = person.observe(host, key, pos, now, healer, pulling);
            if !plan.is_tank_player(name) {
                continue;
            }
            self.tank = Some((i, key));
            if fighting {
                *self.fight.get_or_insert(false) |= swung;
            } else if self.fight.take() == Some(false) {
                self.unanswered = true;
            }
            if answered {
                self.unanswered = false;
                host.tank_answered();
            }
            if pulling && self.unanswered && !fighting && person.away.is_none() {
                host.ask_tank(Some(key), now, IDLE);
            }
        }
        if self.tank.is_none() {
            self.fight = None;
        }
    }

    pub(super) fn healer_available(&self) -> bool {
        self.healer.is_some_and(|i| {
            let p = &self.people[i];
            !p.rejoined && p.low.is_none() && p.away.is_none()
        })
    }

    pub(super) fn healer_ready(&self, host: &mut Host, now: Instant, hard: bool) -> bool {
        let Some(i) = self.healer else { return true };
        let p = &self.people[i];
        let idle = p
            .active
            .is_some_and(|last| now.saturating_duration_since(last) >= IDLE);
        let stale = hard
            && p.ready
                .is_none_or(|at| now.saturating_duration_since(at) > Duration::from_secs(120));
        if idle || stale || p.rejoined {
            let spacing = if hard { Duration::from_secs(300) } else { IDLE };
            host.healer_question(p.last.map(|(key, ..)| (key, spacing)), now);
            return false;
        }
        true
    }

    pub(super) fn wait(&mut self, host: &mut Host, plan: &Plan, now: Instant) -> Option<Wait> {
        for (p, name) in self.people.iter().zip(&plan.essential_players) {
            if p.away.is_some() {
                return Some(host.member_wait("away", name));
            }
            if p.low.is_some() {
                return Some(host.member_wait("low_mana", name));
            }
        }
        let (tank, key) = self.tank?;
        if self.people[tank]
            .active
            .is_some_and(|last| now.saturating_duration_since(last) >= IDLE)
        {
            self.unanswered = true;
        }
        host.ask_tank(self.unanswered.then_some(key), now, IDLE);
        self.unanswered.then(|| Wait::actor("tank_reply", key.0))
    }
}
