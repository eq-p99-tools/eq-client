//! One explicit attack toggle. As in graphical `combat::input`, only a stop
//! triggered by world state may wait for space on the command queue.
use super::{Host, Outcome, Stamp};
use eq_client_core::{ClientCommand, combat::CombatCommand};
use eq_client_script::control::play;
use serde_json::{Value, json};
use std::{sync::mpsc::TrySendError, time::Instant};

fn toggle(stamp: Stamp, enabled: bool) -> ClientCommand {
    ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled }))
}

impl Host {
    pub(super) fn attack_status(&self, available: bool) -> Value {
        let casting = self.world.casting();
        let gems = (0..8)
            .filter_map(|slot| {
                self.world
                    .gem(slot)
                    .map(|spell| json!({"gem":slot+1,"spell_id":spell,"wait_ms":null}))
            })
            .collect::<Vec<_>>();
        json!({"can_attack":available,"attack_on":self.world.attack().on(),
            "off_pending":self.world.attack_off_waits(),
            "can_cast":false,"can_interrupt":false,"cast_held":casting.holds_item_use(),
            "pending_spell":casting.pending,"gems":gems,
            "active":null,"last_landing":null,"interruption_revision":null})
    }

    pub(super) fn attack(
        &mut self,
        enabled: bool,
        observed: Option<(u16, u64)>,
        requested: Option<(u16, u64)>,
        stamp: Stamp,
    ) -> Outcome {
        if enabled && requested != observed {
            return Err("target_changed");
        }
        play::attack(&self.world, enabled)?;
        if enabled && requested != play::target(&self.world) {
            return Err("target_changed");
        }
        let command = toggle(stamp, enabled);
        self.check(&command)?;
        self.commands
            .try_send(command)
            .map_err(|_| "command_unavailable")?;
        self.world.attack_sent(enabled);
        if enabled {
            self.world.attack_meant();
        }
        self.wake.wake();
        Ok(())
    }

    pub(super) fn tick_attack(&mut self, now: Instant) {
        self.world.end_attack();
        if !self.world.attack_off_waits() {
            return;
        }
        let Some(admission) = self.world.session_id() else {
            self.world.attack_off_void();
            return;
        };
        let stop = toggle(
            Stamp {
                session_id: admission,
                created: now,
            },
            false,
        );
        if self.check(&stop).is_err() {
            self.world.attack_off_void();
            return;
        }
        match self.commands.try_send(stop) {
            Ok(()) => {
                self.world.attack_off_left();
                self.wake.wake();
            }
            Err(TrySendError::Full(_)) => (),
            Err(TrySendError::Disconnected(_)) => self.world.attack_off_void(),
        }
    }
}
