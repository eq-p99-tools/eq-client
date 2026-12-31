//! Only the new admission's spellbook and gem updates can restore a dead caster.
use super::{ClientCommand, Host, Instant, Sender, WorldEvent, WorldUpdate};
use eq_client_core::{BookActionStatus, MemorizationInputs, SpellbookCommand};
use std::time::Duration;

const MAX_ATTEMPTS: u8 = 3;

#[derive(Default)]
pub(super) struct Recovery {
    wanted: [Option<u32>; 8],
    request: Option<(usize, Instant)>,
    retry: Option<Instant>,
    refusals: [u8; 8],
    lost_heal: bool,
}

impl Recovery {
    pub(super) fn pending(&self) -> bool {
        self.wanted.iter().any(Option::is_some)
    }

    pub(super) fn preparing(&self) -> bool {
        self.request.is_some()
    }

    pub(super) fn died(&mut self, slot: u32, gems: [Option<u32>; 8]) {
        // A second death during preparation must not lose the remaining gems.
        for (wanted, gem) in self.wanted.iter_mut().zip(gems) {
            *wanted = gem.or(*wanted);
        }
        if self.pending() {
            eprintln!("slot {slot} died, waiting for bind to restore spells");
        }
    }

    pub(super) fn observe(&mut self, slot: u32, update: &WorldUpdate, entered: bool, now: Instant) {
        if entered {
            self.request = None;
            self.retry = None;
            self.refusals.fill(0);
        } else if let Some((index, _)) = self.request
            && let WorldUpdate::Game(WorldEvent::BookAction(status)) = update
            && matches!(
                status,
                BookActionStatus::Cancelled(_) | BookActionStatus::Rejected(_)
            )
        {
            self.request = None;
            // eq-network's spellbook::refused identifies a level loss by
            // the server string number, independent of the displayed text.
            let level = matches!(status, BookActionStatus::Rejected(reason)
                if reason.starts_with(&format!("server line {} (", eq_network_game::spells::LEVEL_REFUSAL)));
            self.refusals[index] += 1;
            if level || self.refusals[index] >= MAX_ATTEMPTS {
                self.refusals[index] = MAX_ATTEMPTS;
                self.retry = None;
                eprintln!("slot {slot} skipping gem {} after {status:?}", index + 1);
            } else {
                self.retry = Some(now + Duration::from_secs(5));
            }
        }
    }
}

impl Host {
    pub(crate) fn lost_heal(&self) -> bool {
        self.recovery.lost_heal
    }

    pub(crate) fn restoring_spells(&self) -> bool {
        self.recovery.pending()
    }

    fn finish_recovery(&mut self) {
        self.recovery = Recovery::default();
        if self.healer.is_some() && !self.has_heal() {
            self.recovery.lost_heal = true;
            return;
        }
        self.signals.restored();
        eprintln!("slot {} spells restored after bind", self.slot);
    }

    pub(super) fn restore_gems(&mut self, now: Instant) {
        if !self.recovery.pending() || self.pull_world(now).is_none() {
            return;
        }
        let Some(stamp) = self.queue.peek(&self.world) else {
            return;
        };
        let under_attack = self.under_attack(now);
        let recovery = &mut self.recovery;
        let gems = self.world.gems();
        if let Some((index, deadline)) = recovery.request {
            if gems[index] == recovery.wanted[index] {
                recovery.request = None;
                eprintln!("slot {} confirmed gem {}", self.slot, index + 1);
            } else if now >= deadline {
                // Silence is not permission to send a duplicate.
                recovery.request = None;
                eprintln!("slot {} spell recovery timed out, ending run", self.slot);
                self.end_group_run(now);
                return;
            } else {
                if self.world.memorization_progress().is_some()
                    && matches!(
                        self.world.book_action_status(),
                        Some(BookActionStatus::Preparing)
                    )
                {
                    let _ = self.queue.deliver(
                        &self.world,
                        ClientCommand::Spellbook(stamp.on(SpellbookCommand::Poll)),
                    );
                }
                return;
            }
        }
        let Some((gem, spell_id)) = (0u8..8).find_map(|gem| {
            let i = usize::from(gem);
            let spell = recovery.wanted[i]?;
            (recovery.refusals[i] < MAX_ATTEMPTS && gems[i] != Some(spell)).then_some((gem, spell))
        }) else {
            self.finish_recovery();
            return;
        };
        if recovery.retry.is_some_and(|at| now < at)
            || self.world.book_request_pending()
            || self.world.is_stunned()
            || self.world.is_unconscious()
            || self.world.attack().on()
            || self.world.casting().holds_item_use()
            || !self.motion.at_rest()
            || under_attack
            || self.retreat.called()
        {
            return;
        }
        let Some(book) = self.world.spell_book() else {
            return;
        };
        if gems[usize::from(gem)].is_some() || book.check_memorize(gem, spell_id).is_err() {
            eprintln!(
                "slot {} cannot restore gem from current spellbook, ending run",
                self.slot
            );
            self.end_group_run(now);
            return;
        }
        let spell_level = self
            .world
            .player()
            .and_then(|p| p.class)
            .and_then(|id| usize::try_from(id.checked_sub(1)?).ok())
            .and_then(|i| {
                self.motion
                    .spells
                    .definition(spell_id)?
                    .class_levels
                    .get(i)
                    .copied()
                    .flatten()
            });
        let command = SpellbookCommand::Memorize {
            gem,
            spell_id,
            preparation: Some(MemorizationInputs {
                spell_level,
                bard: None,
            }),
        };
        if self
            .queue
            .deliver(&self.world, ClientCommand::Spellbook(stamp.on(command)))
            .is_ok()
        {
            recovery.request = Some((usize::from(gem), now + Duration::from_secs(45)));
            eprintln!("slot {} memorizing gem {} after bind", self.slot, gem + 1);
        } else {
            recovery.retry = Some(now + Duration::from_secs(5));
            eprintln!("slot {} cannot queue gem {}", self.slot, gem + 1);
        }
    }
}
