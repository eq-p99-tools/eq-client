//! Actual applied ordinary water calls, sealed before the final pose is sent.
use super::{
    Duration, Instant, MovementMode, MovementRequest, Pace, StrafeSide, Vec2, Vec3, trace,
};
use eq_client_core::movement::{
    SwimBasis, SwimControl, SwimControls, SwimInput,
    water::{WetKind, WetVelocity},
};
use eq_client_core::stamp::Stamped;

/// The ordinary swim's link to the worker: the basis its calls start from,
/// the observed reset that may give one, and the request it waits on.
#[derive(Default)]
pub struct Owner {
    basis: Option<(u64, eq_client_core::WorldPosition, SwimBasis)>,
    reset: Option<(u64, eq_client_core::WorldPosition)>,
    pending: Option<Pending>,
    result: Option<(u64, Instant, bool)>,
}

struct Pending {
    session: u64,
    request: Stamped<MovementRequest>,
    basis: eq_client_core::WorldPosition,
    seconds: f32,
    before: WetVelocity,
}

impl Owner {
    /// Gives up the basis and the reset.
    pub fn withdraw(&mut self) {
        self.basis = None;
        self.reset = None;
    }
    /// The sample span, cut to the time since the basis started.
    pub fn span(&self, now: Instant, span: f32) -> f32 {
        self.basis.map_or(span, |(_, _, basis)| {
            span.min(
                now.saturating_duration_since(basis.started_at())
                    .as_secs_f32(),
            )
        })
    }
    /// Called once a physics frame: a frame out of the water drops the basis.
    pub fn physical_frame(&mut self, swimming: bool) {
        // Input passes can return without consuming any physics while a grant
        // is pending. Keep only the actual observed, still untouched reset.
        if !swimming {
            self.basis = None;
        }
    }

    /// Drops the observed reset when the body has moved off it or the water
    /// moves it.
    pub fn observe_state(&mut self, position: eq_client_core::WorldPosition, wet: WetVelocity) {
        if self.reset.is_some_and(|(_, at)| at != position) || wet != WetVelocity::default() {
            self.invalidate_reset("position_or_model_changed");
        }
    }

    /// A fresh owner that keeps the observed reset only while the body is at
    /// rest in the water.
    #[must_use]
    pub fn untouched_reset(&self, wet: WetVelocity) -> Self {
        Self {
            reset: self.reset.filter(|_| wet == WetVelocity::default()),
            ..Self::default()
        }
    }

    /// Drops the observed reset, with the reason for the log.
    pub fn invalidate_reset(&mut self, reason: &'static str) {
        if self.reset.take().is_some() {
            trace!(target: "eq_client_render::motion::swim", reason,
                verdict = "reset_witness_invalidated", "Observed swim reset was consumed");
        }
    }
    /// Starts over from a placement or admission that put this session's
    /// body at `position`.
    pub fn reset_observed(&mut self, session: u64, position: eq_client_core::WorldPosition) {
        trace!(target: "eq_client_render::motion::swim", session, ?position,
            verdict = "reset_observed", "Observed actual placement or admission");
        *self = Self {
            reset: Some((session, position)),
            ..Self::default()
        };
    }

    /// Takes the worker's receipt: the basis of an untouched reset, or the
    /// basis to go on from after the matching local result. Nothing else gives
    /// a basis.
    pub fn receipt(
        &mut self,
        session: u64,
        position: eq_client_core::WorldPosition,
        created: Option<Instant>,
        basis: Option<SwimBasis>,
        wet: &mut WetVelocity,
    ) {
        if created.is_none()
            && basis.is_some_and(SwimBasis::is_reset)
            && self.reset == Some((session, position))
            && *wet == WetVelocity::default()
        {
            // This marker was recorded at the actual admission/correction,
            // not inferred from a blocked or unchanged endpoint.
            self.basis = basis.map(|basis| (session, position, basis));
            trace!(target: "eq_client_render::motion::swim", session, ?position, ?basis,
                verdict = "reset_receipt_accepted", "Matched untouched real swim reset");
        } else if let Some(created) = created {
            if let Some((seen, at, accepted)) = self.result
                && (seen, at) == (session, created)
            {
                self.result = None;
                trace!(target: "eq_client_render::motion::swim", ?position,
                    verdict = if accepted && basis.is_some() { "owned_replay_retained" } else { "continuity_unavailable" },
                    "Ordinary swim continuity after the matching local result");
                self.basis = basis
                    .filter(|_| accepted)
                    .map(|basis| (session, position, basis));
            }
        } else if basis.is_none() {
            self.basis = None;
        }
        if created.is_none() && self.basis.is_none() {
            trace!(target: "eq_client_render::motion::swim", session, ?position, ?basis,
                observed = ?self.reset, untouched_wet = (*wet == WetVelocity::default()),
                verdict = "reset_receipt_unmatched", "No new swim anchor inferred");
        }
    }

    /// Takes the basis for one sample's calls. `None` when there is none, when
    /// it is not this session's at this position, or when there is no input.
    pub fn begin(
        &mut self,
        session: Option<u64>,
        position: eq_client_core::WorldPosition,
        input: Option<(SwimInput, f32)>,
    ) -> Option<Capture> {
        // Taking the receipt means an early return or an unsupported physical
        // operation cannot silently omit calls and later resume continuity.
        let (admission, origin, basis) = self.basis.take()?;
        self.reset = None;
        let (input, heading) = input?;
        (session == Some(admission) && origin == position).then_some(Capture {
            basis,
            input,
            heading,
            pieces: Vec::new(),
            until: Duration::ZERO,
            complete: true,
        })
    }

    /// Notes the request sent, with the velocity to return to if it is refused.
    pub fn submitted(
        &mut self,
        request: Stamped<MovementRequest>,
        basis: eq_client_core::WorldPosition,
        seconds: f32,
        before: WetVelocity,
    ) {
        self.pending = Some(Pending {
            session: request.stamp.session_id,
            request,
            basis,
            seconds,
            before,
        });
    }

    /// Takes the local result of the request made at `created`. A refusal puts
    /// the wet velocity back.
    ///
    /// # Panics
    ///
    /// Not in practice: the request is taken only after it was matched.
    pub fn resolved(
        &mut self,
        session: Option<u64>,
        created: Instant,
        refused: bool,
        wet: &mut WetVelocity,
    ) {
        if self.pending.as_ref().is_some_and(|pending| {
            session == Some(pending.session) && pending.request.stamp.created == created
        }) {
            let pending = self.pending.take().expect("matching pending swim");
            trace!(target: "eq_client_render::motion::swim", basis = ?pending.basis,
                proposed = ?pending.request.command.position, dt = pending.seconds, mode = ?pending.request.command.mode,
                created = ?pending.request.stamp.created,
                verdict = if refused { "local_refused" } else { "local_accepted" },
                "Ordinary swim local result; neither packet submission nor server acknowledgment");
            if refused {
                *wet = pending.before;
            }
            self.result = Some((pending.session, created, !refused));
        }
    }
}

/// The water calls one sample applied, kept to be sent with its pose.
pub struct Capture {
    basis: SwimBasis,
    input: SwimInput,
    heading: f32,
    pieces: Vec<SwimControl>,
    until: Duration,
    complete: bool,
}

impl Capture {
    /// Called at the same site and with the same duration/kind as `advance`.
    pub fn applied(&mut self, kind: WetKind, seconds: f32) {
        self.until += Duration::from_secs_f32(seconds);
        match SwimControl::applied(self.until, self.heading, kind, self.input, seconds) {
            Ok(piece) if self.pieces.len() < 64 => self.pieces.push(piece),
            _ => self.complete = false,
        }
    }

    /// The controls to send with the final `pose`, when every call was kept.
    pub fn finish(self, pose: f32) -> Option<SwimControls> {
        self.complete
            .then(|| SwimControls::from_applied(self.basis, self.pieces, pose).ok())
            .flatten()
    }
}

/// Classifies resolved *input*, before water integration changes its direction
/// into travel. Camera-relative forward has the actual input vector's facing;
/// ordinary backward and strafe retain the basis that produced those controls.
pub fn observed(mode: MovementMode, direction: Vec3, facing: f32) -> Option<(SwimInput, f32)> {
    // A genuine backward control remains backward even when its native B is
    // zero. Do not mislabel that observed input as a release.
    if mode == MovementMode::Backward {
        return Some((SwimInput::Backward, facing));
    }
    if Vec2::new(direction.x, direction.z) == Vec2::ZERO {
        return Some((SwimInput::Idle, facing));
    }
    match mode {
        MovementMode::Strafe(pace) => {
            let radians = eq_client_core::render_heading(facing);
            let left = Vec3::new(radians.cos(), 0., -radians.sin());
            let side = if direction.dot(left) > 0. {
                StrafeSide::Left
            } else {
                StrafeSide::Right
            };
            Some((SwimInput::Strafe(side, pace), facing))
        }
        MovementMode::Forward | MovementMode::Walk => Some((
            SwimInput::Forward(if mode == MovementMode::Walk {
                Pace::Walk
            } else {
                Pace::Run
            }),
            eq_client_core::world_heading(direction.x.atan2(direction.z)),
        )),
        _ => None,
    }
}
