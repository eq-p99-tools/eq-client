//! A camp that ends before its logout went out may be tried again until the
//! camp deadline. A logout already sent may not.
use super::{
    CampStatus, ClientCommand, Host, Instant, Outcome, Posture, PostureCommand, Refusal, Sender,
    WorldEvent, WorldUpdate,
};
use eq_client_core::{CampEnd, PostureState};
use std::time::Duration;

/// How long to stay up after an interruption. The hit behind it may be read
/// a moment later, and one without a fight must not repeat every frame.
const STAY_UP: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CampPhase {
    Running,
    // Before the first sit, the ordinary movement slot still owns a step.
    Stopping,
    // Neither sit nor camp has reached the queue yet.
    Blocked(Refusal),
    // No command from the old admission may be retried before Ready.
    Transferring,
    Preparing,
    StandRequested,
    Recover,
    StandingUp,
    LoggingOut,
}

impl CampPhase {
    pub(super) fn waiting_for_reply(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::StandRequested | Self::LoggingOut
        )
    }
}

impl Host {
    pub(super) fn sit_refused(&mut self, reason: Refusal) -> Outcome {
        if self.phase != CampPhase::Blocked(reason) {
            let detail = match reason {
                Refusal::Away => "local posture check did not clear sitting",
                _ => reason.text(),
            };
            eprintln!("slot {} sit blocked: {reason:?} ({detail})", self.slot);
        }
        // With a current stamp and player, Away means the local posture
        // check did not allow sitting. Check again on the next sample.
        match reason {
            Refusal::Unconscious | Refusal::Away | Refusal::Busy => {
                self.phase = CampPhase::Blocked(reason);
                Ok(())
            }
            _ => Err("sit command refused"),
        }
    }

    pub(super) fn await_admission(&mut self, reset: Option<super::Reset>, now: Instant) {
        use super::Reset;
        if !matches!(reset, Some(Reset::Died | Reset::Zoning { .. })) {
            return;
        }
        if reset == Some(Reset::Died) && self.queue.group_managed {
            self.retreat.own_death(&self.world, now);
        }
        // LoggingOut means the SDK already sent the final logout.
        if self.phase != CampPhase::LoggingOut {
            self.phase = CampPhase::Transferring;
            self.reply_deadline = None;
            self.camp_again = None;
        }
    }

    /// The run clock ends fighting and starts no more camps. A camp already
    /// submitted keeps its own reply window, so a logout on its way counts.
    pub(super) fn shutdown_timeout(&self, now: Instant) -> Option<&'static str> {
        if self.phase.waiting_for_reply() {
            return (now >= self.reply_deadline?).then_some("camp reply timed out");
        }
        if now < self.camp_deadline? {
            return None;
        }
        Some(match self.phase {
            _ if self.world.is_dead() => "still waiting for bind after death at camp deadline",
            _ if self.world.is_unconscious() => "still unconscious at camp deadline",
            CampPhase::Stopping => "movement did not stop before camp deadline",
            CampPhase::Blocked(Refusal::Busy) => "sit queue still full at camp deadline",
            CampPhase::Blocked(_) => "sit unavailable at camp deadline",
            _ => "fight continued until camp deadline",
        })
    }

    // A hit on a peer must interrupt our own preparation too. Never
    // submit a second stand while the first is still in the SDK queue, or
    // give up a camp that the clock would not let us repeat.
    pub(super) fn help_while_camping(&mut self, now: Instant, fighting: bool) {
        if self.phase != CampPhase::Preparing
            || self.options.policy.is_none()
            || self.camp_deadline.is_some_and(|end| now >= end)
            || !(fighting || self.under_attack(now))
            || self.world.is_stunned()
        {
            return;
        }
        self.queue.sample(&self.world, &self.motion, now);
        if self.stand() {
            self.phase = CampPhase::StandRequested;
        }
    }

    pub(super) fn camp_update(&mut self, update: &WorldUpdate, now: Instant) -> Outcome {
        use CampPhase::{LoggingOut, Preparing, Recover, StandRequested, StandingUp};
        let WorldUpdate::Game(WorldEvent::Camp(status)) = update else {
            return Ok(());
        };
        if let Some(reason) = self.shutdown_timeout(now) {
            return Err(reason);
        }
        // Do not ask what ended the camp or wait for the hit. The stand, the
        // end of the camp and the damage can arrive in any order.
        self.phase = match (self.phase, status) {
            // The old camp can be abandoned after a transfer begins. One that
            // reached the session after the death is refused there.
            (CampPhase::Transferring, CampStatus::Abandoned { .. } | CampStatus::Rejected(_)) => {
                return Ok(());
            }
            // Our own stand is still on its way.
            (StandRequested, CampStatus::Abandoned { by }) if *by != CampEnd::Stunned => StandingUp,
            (Preparing | StandRequested, CampStatus::Abandoned { .. }) => Recover,
            (phase, CampStatus::LoggingOut) if phase.waiting_for_reply() => LoggingOut,
            (phase, CampStatus::Rejected(_) | CampStatus::Abandoned { .. }) => {
                eprintln!(
                    "slot {} camp {} failed in {phase:?}: {status:?}",
                    self.slot, self.camps
                );
                return Err("camp refused or interrupted");
            }
            _ => return Ok(()),
        };
        if matches!(self.phase, Recover | StandingUp) {
            self.reply_deadline = None;
            self.camp_again = Some(now + STAY_UP);
            eprintln!(
                "slot {} camp {} interrupted: {status:?}",
                self.slot, self.camps
            );
        }
        Ok(())
    }

    /// A hit already stood the player. A stun can leave them seated.
    pub(super) fn recovering(&mut self) -> bool {
        if !matches!(self.phase, CampPhase::Recover | CampPhase::StandingUp) {
            return false;
        }
        if self.world.is_stunned() {
            return true;
        }
        let Some(player) = self.world.player() else {
            return true;
        };
        if self.world.posture(player.spawn_id) == Some(PostureState::Standing) {
            self.phase = CampPhase::Running;
            return false;
        }
        if self.phase == CampPhase::Recover && self.stand() {
            self.phase = CampPhase::StandingUp;
        }
        true
    }

    fn stand(&mut self) -> bool {
        if self.world.is_unconscious() {
            return false;
        }
        let (Some(stamp), Some(player)) = (self.queue.peek(&self.world), self.world.player())
        else {
            return false;
        };
        let stand = ClientCommand::Posture(stamp.on(PostureCommand::Set {
            spawn_id: player.spawn_id,
            posture: Posture::Standing,
        }));
        if let Err(reason) = self.queue.deliver(&self.world, stand) {
            eprintln!(
                "slot {} stand command refused: {reason:?} ({reason})",
                self.slot
            );
            self.fail("cannot stand after camp interruption");
            return false;
        }
        true
    }
}
