//! A second camp requires positive evidence that the first ended before logout.
use super::{
    CAMP_PHASE_TIMEOUT, CampStatus, ClientCommand, Host, Instant, Outcome, Posture, PostureCommand,
    Sender, WorldEvent, WorldUpdate,
};
use eq_client_core::{CampEnd, PostureState, combat::DamageOutcome};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CampPhase {
    Running,
    First,
    Stood,
    AwaitHit,
    Recover,
    StandingUp,
    Retry,
    Second,
    LoggingOut,
}

impl CampPhase {
    pub(super) fn waiting_for_reply(self) -> bool {
        matches!(
            self,
            Self::First | Self::Stood | Self::AwaitHit | Self::Second | Self::LoggingOut
        )
    }
}

impl Host {
    pub(super) fn camp_update(&mut self, update: &WorldUpdate, now: Instant) -> Outcome {
        use CampPhase::{AwaitHit, First, LoggingOut, Recover, Stood};
        const FAILED: &str = "camp refused or interrupted";
        let WorldUpdate::Game(event) = update else {
            return Ok(());
        };
        if self.camp_deadline.is_some_and(|end| now >= end) && self.phase.waiting_for_reply() {
            return Err("camp reply timed out");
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
                First | Stood,
                WorldEvent::Posture {
                    spawn_id,
                    posture: PostureState::Standing,
                },
            ) if self.world.is_player(*spawn_id) => Stood,
            (Stood, WorldEvent::Camp(CampStatus::Abandoned { by: CampEnd::Other })) => AwaitHit,
            (
                First | Stood,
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
            (Stood, _) => First,
            _ => return Ok(()),
        };
        if self.phase == Recover {
            self.camp_deadline = Some(now + CAMP_PHASE_TIMEOUT);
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
            self.phase = CampPhase::Retry;
            return false;
        }
        if self.phase == CampPhase::Recover
            && let Some(stamp) = self.queue.peek(&self.world)
        {
            let stand = ClientCommand::Posture(stamp.on(PostureCommand::Set {
                spawn_id: player.spawn_id,
                posture: Posture::Standing,
            }));
            if self.queue.deliver(&self.world, stand).is_ok() {
                self.phase = CampPhase::StandingUp;
            } else {
                self.fail("cannot stand after camp interruption");
            }
        }
        true
    }
}
