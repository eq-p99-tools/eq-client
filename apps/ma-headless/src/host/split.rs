//! One attempt on the return leg. Only observed swings count as a return.
use super::{Duration, Host, Instant, Sender, WorldEvent, WorldUpdate};
use eq_client_agent::{Ability, CombatRequest, PostureChoice};
use serde_json::json;

type Key = (u16, u64);
#[derive(Default)]
pub(super) struct Split {
    tried: bool,
    waiting: Option<Instant>,
    before: Vec<Key>,
    left: Vec<Key>,
    near: Vec<Key>,
    stood: Option<Instant>,
    failed: bool,
    requested: bool,
}

impl Host {
    fn near_monk(&self, (id, revision): Key) -> Option<bool> {
        let me = self.world.player()?.position;
        let spawn = self.world.spawn(id)?;
        if spawn.revision != revision || spawn.is_corpse() {
            return None;
        }
        let p = spawn.state.position;
        Some((p.x - me.x).hypot(p.y - me.y) <= 40.)
    }

    pub(crate) fn consider_split(&mut self, home: bool, outside: bool, now: Instant) {
        if !home {
            self.split.tried = false;
            return;
        }
        if self.split.tried
            || self.split.waiting.is_some()
            || !outside
            || self.retreat.called()
            || self.gap.is_some()
            || self.camp_due(now)
            || self.world.attack().on()
            || !self
                .controller
                .as_ref()
                .is_some_and(eq_client_agent::AgentController::armed)
            || self.world.player().is_none_or(|p| p.class != Some(7))
        {
            return;
        }
        let mut before: Vec<_> = self
            .camp_threats(now)
            .filter(|&(_, victim)| self.world.is_player(victim))
            .filter_map(|(id, _)| Some((id, self.world.spawn(id)?.revision)))
            .collect();
        before.sort_unstable();
        before.dedup();
        if !(2..=3).contains(&before.len())
            || !self.split_command(CombatRequest::Ability(Ability::FeignDeath, None), now)
        {
            return;
        }
        self.action_row(
            json!({"feign":"attempt","at_ms":self.ms(now),"before":before,"source":"seen"}),
        );
        let near = before
            .iter()
            .copied()
            .filter(|&key| self.near_monk(key) == Some(true))
            .collect();
        self.split = Split {
            near,
            tried: true,
            waiting: Some(now),
            before,
            ..Split::default()
        };
    }

    fn split_command(&mut self, request: CombatRequest, now: Instant) -> bool {
        let Some(ctx) = self.commands(now) else {
            return false;
        };
        let Ok(cmd) = ctx.command(&self.world, request) else {
            return false;
        };
        self.queue.sample(&self.world, &self.motion, now);
        if self.queue.deliver(&self.world, cmd.clone()).is_err() {
            return false;
        }
        if let Some(agent) = &mut self.controller {
            agent.external_sent(&self.world, &cmd);
        }
        true
    }

    pub(super) fn split_event(&mut self, update: &WorldUpdate, now: Instant) {
        // EQEmu Client::Handle_OP_FeignDeath broadcasts STRING_FEIGNFAILED
        // with the monk's name. Lying or a skill timer alone proves no roll.
        if self.split.waiting.is_some() {
            if let WorldUpdate::ServerMessage {
                string_id: 1456,
                arguments,
                ..
            } = update
                && self.world.player().is_some_and(|p| {
                    arguments
                        .first()
                        .is_some_and(|n| n.text.eq_ignore_ascii_case(&p.name))
                })
            {
                self.split.failed = true;
                self.action_row(json!({"feign":"failed","at_ms":self.ms(now),"source":"own"}));
            }
            if matches!(update, WorldUpdate::Game(WorldEvent::FeignHeld(false))) {
                self.split.waiting = None;
                self.split.stood = Some(now);
                let (stayed, unknown): (Vec<_>, Vec<_>) = self
                    .split
                    .before
                    .iter()
                    .filter(|k| !self.split.left.contains(k))
                    .copied()
                    .partition(|&key| self.near_monk(key) == Some(true));
                self.action_row(json!({
                    "feign":"stood","at_ms":self.ms(now),"source":"own",
                    "stayed":stayed,"unknown":unknown,"positions_source":"seen",
                    "roll":if self.split.failed{"failed"}else{"unknown"}
                }));
            }
        } else if self
            .split
            .stood
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(15))
            && let WorldUpdate::Game(WorldEvent::Damage(hit)) = update
            && self.world.is_player(hit.target_id)
            && let Some(key) = eq_client_agent::melee_opponent(&self.world, hit)
            && self.split.before.contains(&key)
        {
            self.split.before.retain(|k| *k != key);
            self.action_row(
                json!({"feign":"attacked_again","actor":key,"at_ms":self.ms(now),"source":"seen"}),
            );
        }
    }

    pub(super) fn splitting(&self) -> bool {
        self.split.waiting.is_some()
    }

    pub(super) fn split_tick(&mut self, now: Instant) {
        let Some(start) = self.split.waiting else {
            return;
        };
        let age = now.saturating_duration_since(start);
        if !self.world.feign_held() {
            if age >= Duration::from_secs(2) {
                self.action_row(
                    json!({"feign":"no_hold","at_ms":self.ms(now),"source":"estimate"}),
                );
                self.split.waiting = None;
            }
            return;
        }
        for key in self.split.before.clone() {
            if !self.split.left.contains(&key)
                && let Some(near) = self.near_monk(key)
            {
                if near {
                    if !self.split.near.contains(&key) {
                        self.split.near.push(key);
                    }
                } else if self.split.near.contains(&key) {
                    self.split.left.push(key);
                    self.action_row(json!({"feign":"moved_away","actor":key,"at_ms":self.ms(now),"source":"seen"}));
                }
            }
        }
        let enough = self.split.left.len() + 1 >= self.split.before.len();
        if !self.split.requested
            && (enough
                || self.split.failed
                || self.retreat.called()
                || self.camp_due(now)
                || age >= Duration::from_secs(6))
        {
            self.split.requested =
                self.split_command(CombatRequest::Posture(PostureChoice::Stand), now);
        }
        if age >= Duration::from_secs(9) {
            self.split.waiting = None;
            self.action_row(
                json!({"feign":"stand_unconfirmed","at_ms":self.ms(now),"source":"unknown"}),
            );
        }
    }
}
