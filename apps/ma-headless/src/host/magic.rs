//! One observed gem press or stop. The SDK owns casting and reports
//! producer settlement separately from the spell updates received in game.
mod catalog;
use super::{Host, Outcome, Stamp};
use catalog::Catalog;
use eq_client_core::{
    CastAnswer, CastCommand, CastProducerKey, CastProducerOutcome, ClientCommand, PostureState,
    WorldEvent, WorldUpdate,
    world::{CastNews, SpellCatalog},
};
use eq_client_script::control::{play, protocol::Combat};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default)]
pub(super) struct Observed {
    ready: [Option<u32>; 8],
    selection: Option<u64>,
    interrupt: Option<(u16, u64)>,
}

impl Observed {
    pub(super) fn can_cast(self) -> bool {
        self.ready.iter().any(Option::is_some)
    }
    pub(super) fn can_interrupt(self) -> bool {
        self.interrupt.is_some()
    }
}

#[derive(Default)]
pub(super) struct Magic {
    pub(super) catalog: Catalog,
    began: u64,
    interruption: u64,
    stopped: Option<u64>,
    producer: Option<(u64, u64)>,
}

impl Host {
    /// Read once, before starting the session worker.
    pub(crate) fn load_spells(&mut self, directory: &Path) {
        self.magic.catalog = Catalog::load(directory);
    }

    pub(super) fn spell_update(&mut self, update: &WorldUpdate, news: Option<CastNews>) {
        // Consecutive begins of the same spell can share a receive instant.
        // The next status revision is newer than every published reference.
        match news {
            Some(CastNews::Began) => self.magic.began = self.revision + 1,
            Some(CastNews::Interrupted) => self.magic.interruption = self.revision + 1,
            _ => {}
        }
        let WorldUpdate::Game(WorldEvent::CastAnswer(answer)) = update else {
            return;
        };
        let CastAnswer::ProducerSettled {
            producer: CastProducerKey::Gem { request_id },
            outcome,
        } = &answer.event
        else {
            return;
        };
        let Some((producer, run)) = self.magic.producer else {
            return;
        };
        if producer != *request_id || self.world.session_id() != Some(answer.session_id) {
            return;
        }
        self.magic.producer = None;
        if self.run["id"] != run {
            return;
        }
        match outcome {
            CastProducerOutcome::Refused { .. } => {
                self.run["phase"] = json!("failed");
                self.run["evidence"] = json!("worker_refusal");
            }
            CastProducerOutcome::Unconfirmed => {
                self.run["uncertain"] = json!(true);
                self.run["evidence"] = json!("unconfirmed");
            }
            CastProducerOutcome::StatePublished | CastProducerOutcome::NoCastWait => {}
        }
    }

    fn gem_wait(&self, gem: u8, spell: u32, now: Instant) -> Option<Duration> {
        let data = &self.magic.catalog;
        let row = data.spell(spell)?;
        data.timing(spell)?;
        self.world
            .casting()
            .gem_cast_wait(gem, spell, row.linked_timer, now)
    }

    // Match the ordinary gem click's click timer, class and posture checks.
    // The worker and server own mana consumption and spell results.
    fn cast_target(&self, gem: u8, spell: u32, now: Instant) -> Result<u16, &'static str> {
        let world = &self.world;
        if world.gem(usize::from(gem)) != Some(spell) {
            return Err("gem_changed");
        }
        let player = world.player().ok_or("character_unavailable")?;
        if world.casting().holds_item_use()
            || world.ability_reply_pending()
            || world.book_request_pending()
        {
            return Err("cast_busy");
        }
        if !play::offered(world, "cast")
            || world.is_dead()
            || world.is_unconscious()
            || world.is_stunned()
        {
            return Err("capability_unavailable");
        }
        let data = &self.magic.catalog;
        let definition = data
            .spell(spell)
            .filter(|_| data.ready())
            .ok_or("spell_unavailable")?;
        let aim = data.aim(spell).ok_or("spell_unavailable")?;
        let class = player
            .class
            .and_then(|id| id.checked_sub(1))
            .and_then(|index| usize::try_from(index).ok())
            .ok_or("class_unavailable")?;
        let level = definition
            .class_levels
            .get(class)
            .copied()
            .flatten()
            .ok_or("spell_unavailable")?;
        if level == 0 || level == u8::MAX || player.level < level {
            return Err("class_unavailable");
        }
        let song = definition.class_levels[7].is_some_and(|level| level != u8::MAX && level != 0);
        match world.posture(player.spawn_id) {
            None | Some(PostureState::Standing) => {}
            Some(PostureState::Ducking) if song => {}
            _ => return Err("posture_unavailable"),
        }
        let remaining = self.gem_wait(gem, spell, now).ok_or("spell_unavailable")?;
        if !remaining.is_zero() {
            return Err("gem_recovering");
        }
        let (chosen, _) = play::target(world).ok_or("target_changed")?;
        let target = world
            .cast_target(Some(aim), Some(chosen), false)
            .map_err(|_| "target_unavailable")?;
        // Do not redirect to an unobserved pet or silently switch selection.
        if target != chosen {
            return Err("target_changed");
        }
        Ok(target)
    }

    fn active_cast(&self) -> Option<(u16, u64)> {
        let (spell, _, _) = self.world.casting().cast?;
        (self.magic.began != 0).then_some((spell, self.magic.began))
    }

    fn interruptible(&self) -> Option<(u16, u64)> {
        let active = self.active_cast()?;
        let data = &self.magic.catalog;
        (play::offered(&self.world, "interrupt")
            && !self.world.is_dead()
            && self.magic.stopped != Some(active.1)
            && data.ready()
            && data.aim(u32::from(active.0)).is_some()
            && data.unmounted(&self.world))
        .then_some(active)
    }

    pub(super) fn spell_view(&self, now: Instant, idle: bool) -> Observed {
        if !idle {
            return Observed::default();
        }
        let mut ready = [None; 8];
        for gem in 0_u8..8 {
            let index = usize::from(gem);
            if let Some(spell) = self.world.gem(index)
                && self.cast_target(gem, spell, now).is_ok()
            {
                ready[index] = Some(spell);
            }
        }
        Observed {
            ready,
            selection: self.world.target_intent().map(|s| s.revision),
            interrupt: self.interruptible(),
        }
    }

    pub(super) fn combat_status(&self, now: Instant, idle: bool, observed: Observed) -> Value {
        let world = &self.world;
        let casting = world.casting();
        let gems = (0_u8..8)
            .filter_map(|gem| {
                let spell = world.gem(usize::from(gem))?;
                let wait = self
                    .gem_wait(gem, spell, now)
                    .and_then(|delay| u64::try_from(delay.as_nanos().div_ceil(1_000_000)).ok());
                Some(json!({"gem":gem+1,"spell_id":spell,"wait_ms":wait}))
            })
            .collect::<Vec<_>>();
        let completion = world
            .player()
            .and_then(|p| world.completed_cast_of(p.spawn_id));
        json!({"can_attack":idle && play::can_attack(world),"attack_on":world.attack().on(),
            "off_pending":world.attack_off_waits(),"can_cast":observed.can_cast(),
            "can_interrupt":observed.can_interrupt(),"cast_held":casting.holds_item_use(),
            "pending_spell":casting.pending,"gems":gems,
            "active":self.active_cast().map(|(spell,id)|json!({"spell_id":spell,"cast_revision":id})),
            "last_landing":completion.map(|done|json!({"spell_id":done.spell_id,"count":done.count})),
            "interruption_revision":casting.interrupted.map(|_|self.magic.interruption)})
    }

    pub(super) fn spell_command(
        &mut self,
        combat: Combat,
        seen: Observed,
        target: Option<(u16, u64)>,
        stamp: Stamp,
        run: u64,
    ) -> Outcome {
        match combat {
            Combat::Cast { gem, spell_id } => {
                if target.is_none()
                    || target != play::target(&self.world)
                    || seen.selection != self.world.target_intent().map(|s| s.revision)
                {
                    return Err("target_changed");
                }
                if seen.ready.get(usize::from(gem)) != Some(&Some(spell_id)) {
                    return Err("gem_not_observed");
                }
                let target_id = self.cast_target(gem, spell_id, stamp.created)?;
                let request_id = self
                    .world
                    .reserve_cast_producer_id()
                    .ok_or("command_unavailable")?;
                let command = ClientCommand::Casting(stamp.on(CastCommand::Spell {
                    request_id,
                    gem,
                    spell_id,
                    target_id,
                }));
                self.enqueue(command)?;
                // Only this thread changes the admission and applies replies.
                // Record the local hold after a successful enqueue, before
                // the next world update can settle it.
                let held = self
                    .world
                    .queued_cast_producer(stamp.session_id, CastProducerKey::Gem { request_id });
                debug_assert!(held);
                self.magic.producer = Some((request_id, run));
                Ok(())
            }
            Combat::Interrupt {
                spell_id,
                cast_revision,
            } => {
                let active = Some((spell_id, cast_revision));
                if seen.interrupt != active || self.interruptible() != active {
                    return Err("cast_changed");
                }
                self.enqueue(ClientCommand::Casting(stamp.on(CastCommand::Stop)))?;
                self.magic.stopped = Some(cast_revision);
                Ok(())
            }
            Combat::Attack(_) => Err("unsupported_headless_action"),
        }
    }
}
