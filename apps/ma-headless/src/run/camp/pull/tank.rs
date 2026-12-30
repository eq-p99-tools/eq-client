//! A separate watch per observer. Only group speech and visible actions
//! can release a person's hold. Losing sight never supplies an answer.
use super::{Key, Plan, distance};
use crate::host::Host;
use eq_client_agent::observed_roster;
use eq_client_core::PostureState;
use std::time::{Duration, Instant};

pub(super) const FROZEN: Duration = Duration::from_secs(8);
const IDLE: Duration = Duration::from_secs(180);

#[derive(Default)]
pub(super) struct Watch {
    people: Vec<Person>,
    tank: Option<(usize, Key)>,
    // None outside combat. During a fight, did this observer see a tank swing?
    fight: Option<bool>,
    unanswered: bool,
}

#[derive(Default)]
struct Person {
    last: Option<(Key, [f32; 3], Option<PostureState>)>,
    active: Option<Instant>,
    away: bool,
}

impl Watch {
    pub(super) fn observe(&mut self, plan: &Plan, host: &mut Host, now: Instant, pulling: bool) {
        host.ask_tank(None, now, IDLE);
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
            let Some(row) = roster.iter().find(|m| m.name.eq_ignore_ascii_case(name)) else {
                // A group departure ends the hold. An unbound roster row
                // below only means we cannot see this person right now.
                *person = Person::default();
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
                person.last = None;
                continue;
            };
            let posture = host.pull_world(now).and_then(|w| w.posture(key.0));
            let changed =
                person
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
            let (spoke, away) = host.person_speech(key);
            person.active.get_or_insert(now);
            if changed || swung || spoke {
                person.active = Some(now);
            }
            if let Some(value) = away {
                person.away = value;
            } else if changed || swung {
                person.away = false;
            }
            if !plan.is_tank_player(name) {
                continue;
            }
            self.tank = Some((i, key));
            if fighting {
                *self.fight.get_or_insert(false) |= swung;
            } else if self.fight.take() == Some(false) {
                self.unanswered = true;
            }
            if swung || changed || away == Some(false) {
                self.unanswered = false;
                host.tank_answered();
            }
            if pulling && self.unanswered && !fighting && !person.away {
                host.ask_tank(Some(key), now, IDLE);
            }
        }
        if self.tank.is_none() {
            self.fight = None;
        }
    }

    pub(super) fn ready(&mut self, host: &mut Host, now: Instant) -> bool {
        if self.people.iter().any(|p| p.away) {
            return false;
        }
        let Some((tank, key)) = self.tank else {
            return true;
        };
        if self.people[tank]
            .active
            .is_some_and(|last| now.saturating_duration_since(last) >= IDLE)
        {
            self.unanswered = true;
        }
        host.ask_tank(self.unanswered.then_some(key), now, IDLE);
        !self.unanswered
    }
}
