//! How the session lets the player move, as the world keeps it: the
//! calibrated grant, the speed inputs it asked the host for and took, and
//! the movement worker's last word on the options. [`Moving`] owns them.
use super::MotionGrant;
use crate::{SpeedInputAcceptance, movement::MovementOptions};

/// What the world keeps of the admission's own movement.
#[derive(Default)]
pub(super) struct Moving {
    /// How the session lets the player move, once it says.
    grant: Option<MotionGrant>,
    /// Latest session request for host-owned movement inputs.
    speed_input_revision: Option<u64>,
    /// The session's receipt for ready inputs of that revision.
    accepted_speed_inputs: Option<SpeedInputAcceptance>,
    /// Latest local worker policy feedback, never a server movement ACK.
    options_result: Option<(u64, Result<MovementOptions, String>)>,
}

impl Moving {
    /// How the session lets the player move, once it says.
    pub(super) const fn grant(&self) -> Option<MotionGrant> {
        self.grant
    }

    /// Latest session request for host-owned movement inputs.
    pub(super) const fn speed_input_revision(&self) -> Option<u64> {
        self.speed_input_revision
    }

    /// The session's receipt for ready inputs of the current revision.
    pub(super) const fn accepted_speed_inputs(&self) -> Option<SpeedInputAcceptance> {
        self.accepted_speed_inputs
    }

    /// Latest feedback from the local movement worker.
    pub(super) const fn options_result(&self) -> Option<&(u64, Result<MovementOptions, String>)> {
        self.options_result.as_ref()
    }

    /// The session granted calibrated motion, or withdrew it: a grant of no
    /// speed withdraws the receipt of the inputs too.
    pub(super) const fn granted(&mut self, grant: MotionGrant) {
        if grant.units_per_second.is_none() {
            self.accepted_speed_inputs = None;
        }
        self.grant = Some(grant);
    }

    /// The session asked for the host's inputs anew: the last receipt is
    /// done with.
    pub(super) const fn speed_inputs_required(&mut self, revision: u64) {
        self.speed_input_revision = Some(revision);
        self.accepted_speed_inputs = None;
    }

    /// The session took the host's inputs. Whether they were of the
    /// revision it last asked for: a receipt of another changes nothing.
    pub(super) fn speed_inputs_accepted(&mut self, accepted: SpeedInputAcceptance) -> bool {
        let current = self.speed_input_revision == Some(accepted.revision);
        if current {
            self.accepted_speed_inputs = Some(accepted);
        }
        current
    }

    /// The movement worker answered a request to change the options.
    pub(super) fn options_answered(
        &mut self,
        request_id: u64,
        result: Result<MovementOptions, String>,
    ) {
        self.options_result = Some((request_id, result));
    }

    /// The player can no longer move until the session says so again. A
    /// refused transfer resumes this same admission, so a suspended one
    /// keeps the inputs' revision (`resumable`) and later input changes can
    /// still be reported.
    pub(super) fn suspend(&mut self, resumable: bool) {
        *self = Self {
            speed_input_revision: self.speed_input_revision.filter(|_| resumable),
            ..Self::default()
        };
    }
}
