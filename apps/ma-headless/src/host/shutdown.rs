//! Only a confirmed interruption can authorize another camp.
use super::{
    CampStatus, ClientCommand, Host, Instant, Outcome, Posture, PostureCommand, Sender, WorldEvent,
    WorldUpdate,
};
use eq_client_core::{CampEnd, PostureState, combat::DamageOutcome};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CampPhase {
    Running,
    Preparing,
    StandRequested,
    Stood,
    AwaitHit,
    Recover,
    StandingUp,
    LoggingOut,
}

impl CampPhase {
    pub(super) fn waiting_for_reply(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::StandRequested
                | Self::Stood
                | Self::AwaitHit
                | Self::LoggingOut
        )
    }
}

impl Host {
    /// The run clock ends fighting and starts no more camps. A camp already
    /// submitted keeps its own reply window, so a logout on its way counts.
    pub(super) fn shutdown_timeout(&self, now: Instant) -> Option<&'static str> {
        let (deadline, reason) = if self.phase.waiting_for_reply() {
            (self.reply_deadline, "camp reply timed out")
        } else {
            (self.camp_deadline, "fight continued until camp deadline")
        };
        deadline.is_some_and(|end| now >= end).then_some(reason)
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
        use CampPhase::{AwaitHit, LoggingOut, Preparing, Recover, StandRequested, Stood};
        const FAILED: &str = "camp refused or interrupted";
        let WorldUpdate::Game(event) = update else {
            return Ok(());
        };
        if let Some(reason) = self.shutdown_timeout(now) {
            return Err(reason);
        }
        // eq-network's stand_when_hit emits Standing, Camp::interrupted
        // emits Other, then zone publishes the damage. Other alone can
        // also mean a lost admission. Match the ordered events across drains.
        self.phase = match (self.phase, event) {
            (AwaitHit, WorldEvent::Damage(hit))
                if self.world.is_player(hit.target_id)
                    && matches!(hit.outcome, DamageOutcome::Hit(amount) if amount > 0) =>
            {
                Recover
            }
            (AwaitHit, _) => return Err(FAILED),
            (
                Preparing | Stood | StandRequested,
                WorldEvent::Posture {
                    spawn_id,
                    posture: PostureState::Standing,
                },
            ) if self.world.is_player(*spawn_id) => Stood,
            (
                StandRequested | Stood,
                WorldEvent::Camp(CampStatus::Abandoned {
                    by: CampEnd::Standing,
                }),
            ) => CampPhase::StandingUp,
            (Stood, WorldEvent::Camp(CampStatus::Abandoned { by: CampEnd::Other })) => AwaitHit,
            (
                Preparing | Stood | StandRequested,
                WorldEvent::Camp(CampStatus::Abandoned {
                    by: CampEnd::Stunned,
                }),
            ) => Recover,
            (_, WorldEvent::Camp(CampStatus::Rejected(_) | CampStatus::Abandoned { .. })) => {
                return Err(FAILED);
            }
            (phase, WorldEvent::Camp(CampStatus::LoggingOut)) if phase.waiting_for_reply() => {
                LoggingOut
            }
            (Stood, _) => Preparing,
            _ => return Ok(()),
        };
        if matches!(self.phase, Recover | CampPhase::StandingUp) {
            self.reply_deadline = None;
            eprintln!("slot {} camp {} interrupted", self.slot, self.camps);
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
        let (Some(stamp), Some(player)) = (self.queue.peek(&self.world), self.world.player())
        else {
            return false;
        };
        let stand = ClientCommand::Posture(stamp.on(PostureCommand::Set {
            spawn_id: player.spawn_id,
            posture: Posture::Standing,
        }));
        if self.queue.deliver(&self.world, stand).is_err() {
            self.fail("cannot stand after camp interruption");
            return false;
        }
        true
    }
}
