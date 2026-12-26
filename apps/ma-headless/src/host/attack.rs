//! One explicit attack toggle. As in graphical `combat::input`, only a stop
//! triggered by world state may wait for space on the command queue.
use super::{Host, Outcome, Stamp, observe};
use eq_client_core::{Capability, ClientCommand, PostureState, combat::CombatCommand};
use serde_json::{Value, json};
use std::{sync::mpsc::TrySendError, time::Instant};

fn toggle(stamp: Stamp, enabled: bool) -> ClientCommand {
    ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled }))
}

impl Host {
    pub(super) fn attack_status(&self, capabilities: &mut Vec<&'static str>) -> Value {
        let available = !self.moving()
            && self.pending.is_none()
            && self.camping.is_none()
            && !self.world.is_dead()
            && !self.world.attack_off_waits()
            && self.world.can(Capability::Combat);
        if available {
            capabilities.extend(["attack_on", "attack_off"]);
        }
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
        if self.world.attack_off_waits() {
            return Err("attack_off_pending");
        }
        let command = toggle(stamp, enabled);
        self.check(&command)?;
        if enabled {
            let actor = observed.ok_or("target_changed")?;
            if requested != Some(actor) || observe::target(&self.world) != Some(actor) {
                return Err("target_changed");
            }
            if self.world.is_player(actor.0) {
                return Err("self_attack");
            }
            let player = self.world.player().ok_or("character_unavailable")?;
            if self
                .world
                .posture(player.spawn_id)
                .is_some_and(|posture| posture != PostureState::Standing)
            {
                return Err("not_standing");
            }
        }
        if self.world.attack().on() == enabled {
            return Err("attack_unchanged");
        }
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
