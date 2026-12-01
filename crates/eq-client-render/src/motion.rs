//! Calibrated P99 input; no movement is generated without a session grant.
#[cfg(test)]
mod belongings_tests;
#[cfg(test)]
mod boat_pace_tests;
mod boats;
#[cfg(test)]
mod carrier_floor_tests;
#[cfg(test)]
mod carrier_walls;
#[cfg(test)]
mod chase_turn_tests;
#[cfg(test)]
mod latency_tests;
#[cfg(test)]
mod release_animation_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod rider_animation_tests;
#[cfg(test)]
mod teleport_camera_tests;
pub(crate) use boats::sweep_depth;
mod follow;
mod frame_swim;
mod ground;
#[cfg(test)]
mod ground_tests;
mod headroom;
mod key_turn;
#[cfg(test)]
mod key_turn_tests;
mod melee;
mod owned_swim;
mod pad;
mod placement;
pub(super) mod pose;
mod shoreline;
mod surface;
#[cfg(test)]
mod surface_cost_tests;
#[cfg(test)]
mod surface_tail_tests;
#[cfg(test)]
mod surface_tests;
mod translation;
#[cfg(test)]
mod turn_tests;

struct SurfaceRollback {
    wet: eq_client_core::movement::water::WetVelocity,
    airborne: Option<eq_client_core::movement::AirborneController>,
    hop: Option<std::time::Instant>,
    hop_applied: Option<std::time::Instant>,
    water_jump: Option<std::time::Instant>,
}

struct WaterEntryRollback {
    airborne: Option<AirborneController>,
    wet: eq_client_core::movement::water::WetVelocity,
}

use super::{
    Collision, OrbitCamera, Player, PlayerBody,
    camera::{MouseAim, MouseLook},
    camera_relative_direction,
    keys::{Act, KeyMap},
    online,
};
use bevy::prelude::*;
use eq_client_assets::{
    falls::{FallCost, FallLanding},
    regions::ZoneLine,
    ui::InstalledClient,
};
use eq_client_core::PostureCommand;
use eq_client_core::ZoningCommand;
use eq_client_core::hazards::HazardCommand;
use eq_client_core::movement::MotionCommand;
use eq_client_core::{
    Capability, ClientCommand, DiagonalAlong, DiagonalRates, GroundedDiagonal, HeadingUpdate,
    JumpPosture, MovementMode, MovementRequest, Pace, Posture, StepCommand, StrafeSide, Support,
    hazards::Hazard,
    movement::{
        AirborneController, CollisionWorld, Landing, PROVISIONAL_PHYSICS, VerticalPhysics, frame,
        frame::{SentYaw, arc},
        swim_speed,
    },
    qol::{Fix, Settings},
    stamp::Stamp,
    world::ClientWorld,
    world_position,
};
use std::time::{Duration, Instant};

/// `/follow` asked, for [`input`] to start following the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FollowAsked;

impl FollowAsked {
    /// Whether a typed line is `/follow`, by the official parser's prefix
    /// rule (program read R6: `/fo` and longer).
    pub(crate) fn typed(input: &str) -> bool {
        input
            .strip_prefix('/')
            .and_then(|command| command.split_whitespace().next())
            .is_some_and(|name| crate::contacts::abbreviates(name, "follow", 2))
    }
}

/// An observed controller floor sweep, retained without recomputing its basis.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CarrierFloor {
    pub admission: u64,
    pub queried: Instant,
    pub feet: Vec3,
    pub current: Option<u16>,
    pub support: Option<(
        eq_client_core::movement::CarrierSample,
        eq_client_core::WorldPosition,
    )>,
}

/// What the session grants: the speeds and rates, and a grant still
/// coming into force.
pub(super) struct GrantedControls {
    pub speed: Option<f32>,
    pub backward_speed: Option<f32>,
    pub walk_speed: Option<f32>,
    pub strafe_speed: Option<f32>,
    /// The strafe speed with walking selected, where it is slower than
    /// [`Self::strafe_speed`].
    pub strafe_walk_speed: Option<f32>,
    /// Backing up in water, before the water's share applies; the session's
    /// grant (`MotionGrant::swim_backward_units_per_second`).
    pub swim_backward_speed: Option<f32>,
    /// Swimming as the program moves it, where the session's grant reads
    /// it (`MotionGrant::swim`): the inputs and the zone's water set.
    pub swim: Option<eq_client_core::movement::SwimCalibration>,
    diagonal_rates: DiagonalRates,
    /// The share of the jump speed a jump starts with, as the session
    /// grants it: the health and weight factor.
    jump_factor: f32,
    /// The latest grant applied in place and when it arrived, while the
    /// speeds above are still the lower of each across it (`grant`); it
    /// applies whole from the first span that starts after it arrived.
    straddle: Option<(Instant, eq_client_core::world::MotionGrant)>,
}

impl Default for GrantedControls {
    fn default() -> Self {
        Self {
            speed: None,
            backward_speed: None,
            walk_speed: None,
            strafe_speed: None,
            strafe_walk_speed: None,
            swim_backward_speed: None,
            swim: None,
            diagonal_rates: DiagonalRates::default(),
            jump_factor: 1.0,
            straddle: None,
        }
    }
}

impl GrantedControls {
    /// The strafe speed at `pace`: walking has its own where the session
    /// grants one, and strafes at the running speed otherwise.
    fn strafe(&self, pace: Pace) -> Option<f32> {
        self.strafe_speed.map(|rate| match pace {
            Pace::Walk => self.strafe_walk_speed.unwrap_or(rate),
            Pace::Run => rate,
        })
    }
}

/// What the player has chosen and may do: the pace, autorun, the posture
/// last seen, a stun, and the movement options.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent movement states.
pub(super) struct ChoiceControls {
    pub walking: bool,
    /// Running forward by itself: on and off by the autorun key; a forward
    /// or back key or a posture change turns it off, while turning,
    /// strafing, jumping and attacking leave it on (Titanium program read
    /// N6 of 11-01; the Mac-era client's is unread, and other ways the
    /// program sets it, such as following, are not in this client:
    /// recording checklist 6.359).
    autorun: bool,
    /// The player's posture as last seen, so a change turns autorun off.
    posture: Option<eq_client_core::PostureState>,
    /// The world's count of the player's posture changes as last seen.
    posture_changes: u32,
    /// Admission and revision last used to withdraw voluntary input.
    stun_revision: Option<(u64, u64)>,
    /// Emission permission, separate from actual held-key/autorun intent.
    stunned: bool,
    /// The actual stun also blocks jump and flight's voluntary height changes.
    stun_active: bool,
    /// Explicit departures; the session checks the same choices independently.
    movement_options: eq_client_core::movement::MovementOptions,
}

impl ChoiceControls {
    /// The pace selected.
    const fn pace(&self) -> Pace {
        if self.walking { Pace::Walk } else { Pace::Run }
    }
}

/// The turn in hand: where the player faces, what the keys and the mouse
/// have turned since the last sample, and how the last yaw sent was chosen.
#[derive(Default)]
pub(super) struct TurnControls {
    /// Actual frame-observed keyboard facing, independent of queued translation.
    key_facing: Option<key_turn::Facing>,
    restore_key_facing: bool,
    sent_yaw: SentYaw,
    /// Where the player faces while the heading sent still turns toward it;
    /// None once the two match.
    facing: Option<f32>,
    /// Owned horizontal mouse input waiting for a movement sample, in heading units.
    mouse_turn: f32,
    /// Whether a turn key turns left (else right) and when it was first
    /// held, which the turn ramp counts from; None while neither or both
    /// are held.
    turn_held: Option<(bool, Instant)>,
    /// Turn completed between samples, retained after the key is released.
    released_turn: f32,
    /// Latest immediately displayed Titanium mouse heading awaiting a sample.
    mouse_heading: Option<f32>,
}

/// Jumping, falling and headroom.
#[derive(Default)]
pub(super) struct VerticalControls {
    /// Vertical momentum, present only when the session accepts falls; without it,
    /// stepping off a ledge stops at the edge.
    pub airborne: Option<eq_client_core::movement::AirborneController>,
    /// When a jump was pressed since the last sample; only where falls are simulated.
    pub jump: Option<Instant>,
    /// When the latest jump started; it outlasts a reset, so a new
    /// admission cannot hurry the next.
    last_jump: Option<Instant>,
    /// What the jump that just took off costs in endurance, for
    /// [`spend_endurance`] to show.
    endurance_spent: Option<u32>,
    /// A jump from standing still crouching first, as both installed
    /// clients do.
    crouch: Option<Crouch>,
    /// That crouch sends no posture: it began while the player held a Feign
    /// Death standing (Move While Feigned, 6.454), whose feign the crouch's
    /// duck and stand would end. It keeps its wait (6.600).
    quiet_crouch: bool,
    headroom: headroom::State,
    /// The latest resolved own move failed the strict room test; a route
    /// can stop instead of continuing to push at the same ceiling.
    pub headroom_refused: bool,
    /// That refusal was standing and armed an admission-local automatic Duck.
    pub(crate) headroom_retry: bool,
    /// The cost of a landing the session's queue had no room to tell; it
    /// goes before the next sample.
    unreported: Option<FallCost>,
    /// The admission and the climb a step last told to the session
    /// (`ClimbReach`), so it goes again at each admission and whenever the
    /// body's climb changes.
    climb_sent: Option<(u64, f32)>,
}

/// The water: the surface, the shoreline, the wet body and the swim
/// frames.
#[derive(Default)]
pub(super) struct WaterControls {
    /// Both sides of the conversion, until the proposed entry is accepted.
    water_entry_rollback: Option<WaterEntryRollback>,
    shoreline: shoreline::Control,
    surface: surface::Control,
    surface_rollback: Option<SurfaceRollback>,
    /// When the last jump in water began its up stroke (read R39 B).
    water_jump: Option<Instant>,
    /// When the next surface hop may come (actor +0x6c, read R33b 3).
    surface_hop: Option<Instant>,
    /// A real shoreline hop, distinct from its attempted-probe cooldown.
    surface_hop_applied: Option<Instant>,
    /// The wet body's velocity between samples (0x4bfe0f; reads R33 and
    /// R41). A correction, placement or admission starts it at rest.
    wet: eq_client_core::movement::water::WetVelocity,
    /// Matched worker state and the actual physical call ledger.
    swim_owner: owned_swim::Owner,
    floor_swim: frame_swim::Control,
}

/// The lift or boat under the player.
#[derive(Default)]
pub(super) struct CarrierControls {
    /// The lift the last sample sent stood on, that sample's stamp and the
    /// height it put the model at: the next pass carries the feet by the
    /// lift's own rise since then, and the model is drawn on the floor.
    riding: Option<(u8, Instant, f32)>,
    boat: Option<boats::Riding>,
    /// A queued endpoint never becomes the next physics/display basis until
    /// its exact movement result accepts it.
    boat_pending: Option<(Instant, Option<boats::Riding>)>,
    /// The last actual controller floor query, distinct from the accepted link.
    carrier_floor: Option<CarrierFloor>,
    visual_boat: Option<boats::DisplayFrame>,
}

/// The samples sent: the one that waits for its answer, when one was last
/// sent and accepted, and why the latest frame sent none.
pub(super) struct SampleControls {
    pending: Option<Pending>,
    pub last_accepted: Instant,
    moving: bool,
    /// Seconds of play the latest sample sent covers: the model shows it
    /// over that long once the session accepts it.
    sent_span: f32,
    boundary: BoundaryTracker,
    placement: placement::Check,
    taps: TapBuffer,
    /// The latest submitted sample is an ordinary own ground step. Display
    /// catch-up never grants movement or changes the sample's timing.
    release_sample: bool,
    /// Why the movement guard refused the latest sample, until one is sent.
    pub refused: Option<String>,
    /// A script-owned proposal refused before it could step off an unsafe edge.
    pub(crate) script_drop_refused: Option<(std::sync::Arc<()>, Instant, &'static str)>,
    /// What the samples sent lately asked of the controller and moved.
    pub recent: RecentMotion,
    /// The latest sample's request stamp, and when the session last answered
    /// one; both outlast a reset, so a walk that stops can say how long ago.
    pub last_sent: Option<Instant>,
    pub last_answer: Option<Instant>,
    /// Why the latest frame sent no sample; None when it sent one.
    pub held: Option<Held>,
}

impl Default for SampleControls {
    fn default() -> Self {
        Self {
            pending: None,
            last_accepted: Instant::now(),
            moving: false,
            sent_span: 0.1,
            boundary: BoundaryTracker::default(),
            placement: placement::Check::default(),
            taps: TapBuffer::default(),
            release_sample: false,
            refused: None,
            script_drop_refused: None,
            recent: RecentMotion::default(),
            last_sent: None,
            last_answer: None,
            held: None,
        }
    }
}

/// What is drawn between samples: the playback, the poses, the preview,
/// and what a withdrawn one restores.
#[derive(Default)]
pub(super) struct DisplayControls {
    visual: Option<VisualMotion>,
    /// Display-only history waiting for this sample's presentation segment.
    sample_pose: Option<pose::Path>,
    drawn_pose: Option<pose::Snapshot>,
    /// A submitted, collision-checked dry-ground endpoint may be shown before
    /// its local worker result. It never changes the observed world position.
    preview: Option<Preview>,
    /// A withdrawn preview must return to the current observed placement.
    restore_preview: bool,
    /// A transported server chase frame retires the previous mouse-display basis.
    pub(super) server_chase_placed: bool,
    /// Accepted catch-up restores translation alone on interruption. Rotation
    /// keeps the existing playback and authority rules.
    restore_translation: bool,
    /// World-space placement prepared before input, applied when a root exists.
    restored_translation: Option<Vec3>,
}

/// Switches and clocks that only tests set.
#[cfg(test)]
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent movement states.
pub(super) struct TestControls {
    suppress_key_facing: bool,
    /// Private timing probes compare the unchanged accepted-only path in the
    /// same binary. This switch is absent from production builds.
    suppress_submitted_preview: bool,
    suppress_ground: bool,
    melee: MeleeObservations,
    sampling: TestSampling,
    /// Deterministic elapsed time for command-equivalence fixtures only.
    suppress_release_catchup: bool,
    suppress_surface: bool,
    /// Deterministic frame clock for the command-parity fixture only.
    now: Option<Instant>,
    suppress_floor_swim: bool,
}

/// The movement system's state between frames, in groups by what each part
/// serves.
#[derive(Resource, Default)]
pub(super) struct Controls {
    /// What the session grants: the speeds and rates, and a grant still
    /// coming into force.
    pub granted: GrantedControls,
    /// What the player has chosen and may do: the pace, autorun, the posture
    /// last seen, a stun, and the movement options.
    pub choices: ChoiceControls,
    /// The turn in hand: where the player faces, what the keys and the mouse
    /// have turned since the last sample, and how the last yaw sent was chosen.
    turn: TurnControls,
    /// Jumping, falling and headroom.
    pub vertical: VerticalControls,
    /// The water: the surface, the shoreline, the wet body and the swim
    /// frames.
    water: WaterControls,
    /// The lift or boat under the player.
    carrier: CarrierControls,
    /// The samples sent: the one that waits for its answer, when one was last
    /// sent and accepted, and why the latest frame sent none.
    pub sample: SampleControls,
    /// What is drawn between samples: the playback, the poses, the preview,
    /// and what a withdrawn one restores.
    pub(super) display: DisplayControls,
    pad: Option<pad::PendingPad>,
    pad_landing: Option<Landing>,
    /// The group member the player follows on foot (`/follow`).
    following: Option<follow::Following>,
    /// Opt-in melee positioning; every reset discards its target and approach.
    melee: melee::Assist,
    ground: ground::Control,
    /// Switches and clocks that only tests set.
    #[cfg(test)]
    test: TestControls,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PendingKind {
    Move,
    Crossing,
}

#[derive(Clone, Copy)]
struct Pending {
    session_id: u64,
    created: Instant,
    kind: PendingKind,
}

#[derive(Clone, Copy)]
struct Preview {
    session_id: u64,
    created: Instant,
    position: eq_client_core::WorldPosition,
}

/// Whether local liquid checks have a worker position on which to base a sample.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum LiquidBasis {
    Observed,
    Pending,
    Unconfirmed,
}

const MOVE_RESULT_WAIT: Duration = Duration::from_millis(250);

/// How far a jump from standing still has come: with no forward input,
/// Titanium (0x4acb42-0x4acb50) and the Mac-era client both crouch before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Crouch {
    /// Crouched; it stands up and jumps at this time.
    Until(Instant),
    /// Stood up: the jump waiting for the next sample goes as it is.
    Over,
}

/// Why a frame sent no movement sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// The session took movement away, or never granted it.
    Withdrawn,
    /// A sample is out and its answer has not come back.
    Waiting,
    /// Too soon after the last answer, or a landing's damage or a zone
    /// crossing went first.
    Gate,
    /// Nothing asked to move: no direction, turn, fall or jump.
    NoSpeed,
    /// The player's body, the camera or the zone's collision is missing.
    NoBody,
    /// A fresh server placement is below the installed collision floor.
    PlacementBlocked,
    /// The session's queue refused the sample.
    Refused,
}

/// The level displacement each sample sent over the last second asked of the
/// controller, and what it moved, so a walk that stops can say which.
#[derive(Default)]
pub(super) struct RecentMotion(std::collections::VecDeque<(Instant, Vec3, Vec3)>);

/// What the samples sent over the last second asked and moved, as level
/// distances.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MotionSummary {
    pub samples: usize,
    /// The distance asked, summed sample by sample.
    pub asked: f32,
    /// The distance moved, summed sample by sample.
    pub moved: f32,
    /// How far the samples moved altogether, start to end.
    pub net: f32,
}

impl RecentMotion {
    const SPAN: Duration = Duration::from_secs(1);

    fn record(&mut self, now: Instant, asked: Vec3, moved: Vec3) {
        self.0.push_back((now, asked, moved));
        while self
            .0
            .front()
            .is_some_and(|(at, ..)| now.duration_since(*at) > Self::SPAN)
        {
            self.0.pop_front();
        }
    }

    /// The samples sent within the second before `now`.
    pub fn last_second(&self, now: Instant) -> MotionSummary {
        let level = |v: Vec3| Vec2::new(v.x, v.z).length();
        let (mut summary, mut net) = (MotionSummary::default(), Vec3::ZERO);
        for (_, asked, moved) in self
            .0
            .iter()
            .filter(|(at, ..)| now.saturating_duration_since(*at) <= Self::SPAN)
        {
            summary.samples += 1;
            summary.asked += level(*asked);
            summary.moved += level(*moved);
            net += *moved;
        }
        summary.net = level(net);
        summary
    }
}

/// Trigger once on entry, never merely because admission places us on a line.
#[derive(Default)]
struct BoundaryTracker {
    initialized: bool,
    current: Option<ZoneLine>,
}
impl BoundaryTracker {
    fn observe(&mut self, next: Option<ZoneLine>) -> Option<eq_client_core::ZoneLineDestination> {
        let entered = self.initialized && next != self.current;
        self.initialized = true;
        self.current = next;
        if !entered {
            return None;
        }
        Some(match next? {
            ZoneLine::Reference(number) => eq_client_core::ZoneLineDestination::Reference(number),
            ZoneLine::Absolute {
                zone_id,
                position: [x, y, z],
                heading,
            } => eq_client_core::ZoneLineDestination::Absolute {
                zone_id,
                position: eq_client_core::WorldPosition { x, y, z, heading },
            },
        })
    }
}
impl Controls {
    fn melee_input(&self, side: f32) -> melee::OrbitInput {
        melee::OrbitInput {
            side,
            strafe: if self.choices.walking {
                self.granted.strafe_walk_speed.or(self.granted.strafe_speed)
            } else {
                self.granted.strafe_speed
            }
            .unwrap_or(0.)
            .min(self.granted.speed.unwrap_or(0.).max(0.)),
            walking: self.choices.walking,
            ..Default::default()
        }
    }

    pub(crate) fn melee_camera_locked(&self, world: &ClientWorld) -> bool {
        self.melee.camera_locked(world, self.now())
    }

    pub(crate) fn melee_status(&self) -> (&'static str, &'static str, Option<u16>) {
        let (state, reason) = self.melee.status();
        (state, reason, self.melee.target_id())
    }

    pub(crate) fn melee_report(&self) -> serde_json::Value {
        let (state, reason, target) = self.melee_status();
        serde_json::json!({"state":state,"reason":reason,"target_id":target,
            "admission_id":self.melee.admission_id(), "motion_proposed":self.melee.proposed(),
            "radius":self.melee.radius(),"facing_owner":self.melee.owns_facing_name()})
    }

    pub(crate) fn melee_admission(&self) -> Option<u64> {
        self.melee.admission_id()
    }
    pub(crate) fn melee_proposed(&self) -> bool {
        self.melee.proposed()
    }
    pub(crate) fn melee_facing_owner(&self) -> &'static str {
        self.melee.owns_facing_name()
    }
    #[cfg_attr(
        not(test),
        allow(
            clippy::unused_self,
            reason = "the injected test clock is per controller"
        )
    )]
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test.now {
            return now;
        }
        Instant::now()
    }

    fn has_translation_playhead(&self) -> bool {
        self.display
            .visual
            .as_ref()
            .is_some_and(|visual| visual.translation.is_some())
    }

    fn refuse_key_facing(&mut self) {
        if self.turn.key_facing.take().is_some() {
            self.turn.restore_key_facing = true;
            self.turn.released_turn = 0.;
            self.turn.facing = None;
        }
    }

    fn yield_key_facing(&mut self, drawn: Transform) {
        if self.turn.key_facing.take().is_some() {
            // A new orientation owner starts from the actual drawn yaw;
            // old keyboard samples must not resume their heading playback.
            // During keyboard ownership the queue is left untouched so
            // translation's existing compatibility checks stay intact.
            let rotation = self.carrier.visual_boat.map_or(drawn.rotation, |frame| {
                boats::to_local(frame.pose, drawn).rotation
            });
            if let Some(visual) = self.display.visual.as_mut() {
                visual.face(rotation);
            }
        }
    }

    /// Starts only the exact endpoint already accepted by the local command
    /// queue and collision sweep. The worker remains authoritative for the
    /// simulation, permission checks and the next movement sample's basis.
    fn preview_sample(
        &mut self,
        session_id: Option<u64>,
        created: Instant,
        from: Transform,
        position: eq_client_core::WorldPosition,
    ) {
        #[cfg(test)]
        if self.test.suppress_submitted_preview {
            return;
        }
        let Some(session_id) = session_id else { return };
        // Only a matching worker result can retire the immediately shown
        // mouse heading. Doing so while queuing a preview restores old yaw.
        let mouse_heading = self.turn.mouse_heading;
        let pose = self.display.sample_pose.take();
        self.display_in_frame(from, position, self.turn.facing, pose);
        self.turn.mouse_heading = mouse_heading;
        self.display.preview = Some(Preview {
            session_id,
            created,
            position,
        });
    }

    /// A matching result settles the preview once. Acceptance cannot replay
    /// its distance; a refusal or changed endpoint replaces it with the
    /// worker's observed placement, never a second provisional segment.
    pub(super) fn reconcile_preview(
        &mut self,
        session_id: Option<u64>,
        created: Instant,
        position: eq_client_core::WorldPosition,
        refused: bool,
    ) -> bool {
        let changed = self.display.preview.is_some_and(|preview| {
            Some(preview.session_id) == session_id
                && preview.created == created
                && preview.position != position
        });
        if self.is_pending_move(session_id, created) && (refused || changed) {
            // Boat motion has no submitted translation preview, but its
            // held-facing preview must also yield to a genuine local refusal.
            self.refuse_key_facing();
        }
        let Some(preview) = self
            .display
            .preview
            .filter(|preview| Some(preview.session_id) == session_id && preview.created == created)
        else {
            return false;
        };
        self.display.preview = None;
        // A local translation refusal never withdraws the player's mouse
        // orientation. Only its matching accepted heading retires that
        // preview; a genuine server placement still resets the controls.
        if !refused
            && self
                .turn
                .mouse_heading
                .is_some_and(|heading| arc(heading, position.heading) == 0.0)
        {
            self.turn.mouse_heading = None;
        }
        if refused || preview.position != position {
            self.display.visual = Some(VisualMotion::at(position));
            self.display.drawn_pose = None;
            self.display.sample_pose = None;
        }
        true
    }

    fn restore_observed_preview(&mut self, world: &ClientWorld) {
        if std::mem::take(&mut self.display.restore_preview) {
            self.display.preview = None;
            self.display.visual = world
                .player()
                .map(|player| VisualMotion::at(player.position));
        }
    }

    fn translation_basis(&self, position: Vec3) -> Vec3 {
        self.carrier.visual_boat.map_or(position, |frame| {
            if let Some(riding) = self.carrier.boat.filter(|riding| {
                riding.sample.spawn_id == frame.sample.spawn_id
                    && riding.sample.incarnation == frame.sample.incarnation
            }) {
                Vec3::from_array(eq_client_core::render_position(
                    eq_client_core::movement::carrier_local(riding.pose, riding.position),
                ))
            } else {
                boats::to_local(frame.pose, Transform::from_translation(position)).translation
            }
        })
    }

    fn prepare_translation_restore(&mut self, world: &ClientWorld) {
        if self.display.restore_translation
            && let Some(player) = world.player()
        {
            let position = Vec3::from_array(eq_client_core::render_position(player.position));
            let basis = self.translation_basis(position);
            self.display.restore_translation = false;
            self.display.restored_translation = Some(position);
            if let Some(visual) = self.display.visual.as_mut() {
                // Clear the interrupted path before input can append a fresh
                // legal step. Present must not discard that step a second time.
                visual.translation = Some(translation::Playhead::at(basis));
            }
        }
    }

    fn apply_translation_restore(&mut self, transform: &mut Transform) {
        if let Some(position) = self.display.restored_translation.take() {
            transform.translation = position;
        }
    }

    fn present_key_facing(
        &mut self,
        world: &ClientWorld,
        transform: &mut Transform,
    ) -> Option<bool> {
        let now = self.now();
        let carrier = self.carrier.visual_boat;
        let keyboard = self.turn.key_facing.as_mut().map(|facing| {
            facing.carry(carrier);
            (facing.heading, facing.follow)
        });
        let heading = if let Some((heading, _)) = keyboard {
            self.turn.restore_key_facing = false;
            Some(heading)
        } else if std::mem::take(&mut self.turn.restore_key_facing) {
            world.player().map(|player| {
                self.carrier
                    .boat
                    .and_then(|riding| riding.carried(world.carriers(), now))
                    .map_or(player.position.heading, |riding| riding.position.heading)
            })
        } else {
            None
        };
        if let Some(heading) = heading {
            transform.rotation = Quat::from_rotation_y(eq_client_core::render_heading(heading));
            if keyboard.is_none() {
                // A refused prediction restores the accepted orientation.
                let rotation = carrier.map_or(transform.rotation, |frame| {
                    boats::to_local(frame.pose, *transform).rotation
                });
                if let Some(visual) = self.display.visual.as_mut() {
                    visual.face(rotation);
                }
            }
        }
        keyboard.map(|(_, follow)| follow)
    }

    fn advance_display(&mut self, seconds: f32, transform: &mut Transform) -> bool {
        let Some(visual) = self.display.visual.as_mut() else {
            return false;
        };
        visual.advance(seconds, transform);
        let follow_heading = visual.follow_heading;
        let pose = visual.drawn_pose();
        if visual.finished() {
            self.display.visual = None;
        }
        self.display.drawn_pose = pose;
        follow_heading
    }

    /// Queues a locally accepted sample without changing the simulation
    /// position. Samples play in order over their own spans. A dry-ground
    /// submission may already be playing through `preview_sample`; its exact
    /// result is settled by `reconcile_preview` rather than queued twice.
    /// No playback advances beyond its submitted, collision-checked endpoint.
    /// A sample accepted while the last still plays waits its turn; when
    /// none is left the model stands at the newest endpoint. Display only;
    /// inferred, recording checklist 6.340 (the official client moves its
    /// own player every frame).
    ///
    /// The model shows where the player faces, which the heading sent may
    /// still be turning toward. A facing change beyond what the turn keys
    /// turn in the sample's span is the player facing a new way at once, so
    /// it shows at once while the positions still play.
    pub fn display_sample(&mut self, from: Transform, position: eq_client_core::WorldPosition) {
        let pose = self
            .display
            .sample_pose
            .take()
            .filter(|_| self.sample.refused.is_none());
        self.display_in_frame(from, position, self.turn.facing, pose);
    }

    /// Plays accepted rider motion in the boat frame; carry is applied only
    /// when drawing. Pending and refused endpoints never enter this queue.
    pub(super) fn display_carrier_sample(
        &mut self,
        from: Transform,
        position: eq_client_core::WorldPosition,
        carriers: &eq_client_core::movement::Carriers,
    ) {
        let now = self.now();
        let carried = self.carrier.boat.and_then(|riding| {
            riding
                .carried(carriers, now)
                .map(|carried| (riding, carried))
        });
        if let Some(frame) = self.carrier.visual_boat
            && carried.is_none_or(|(_, riding)| {
                riding.sample.spawn_id != frame.sample.spawn_id
                    || riding.sample.incarnation != frame.sample.incarnation
            })
        {
            if let Some(visual) = self.display.visual.as_mut() {
                visual.map(|transform| boats::to_world(frame.pose, transform));
            }
            self.carrier.visual_boat = None;
        }
        if let Some((riding, carried)) = carried {
            if self.carrier.visual_boat.is_none()
                && let Some(visual) = self.display.visual.as_mut()
            {
                visual.map(|transform| boats::to_local(carried.pose, transform));
            }
            let drawn_pose = self
                .carrier
                .visual_boat
                .map_or(carried.pose, |frame| frame.pose);
            let from = Transform {
                // The drawn root still belongs to the last displayed frame.
                // Converting its position with the newer sample's pose invents
                // deck travel whenever an idle display queue is restarted.
                // Rotation retains the existing sample clock and basis.
                translation: boats::to_local(drawn_pose, from).translation,
                ..boats::to_local(carried.pose, from)
            };
            let local = eq_client_core::movement::carrier_local(riding.pose, position);
            let facing = self
                .turn
                .facing
                .map(|heading| (heading - carried.pose.heading).rem_euclid(512.0));
            self.carrier.visual_boat = Some(boats::DisplayFrame {
                sample: carried.sample,
                pose: carried.pose,
            });
            self.display_in_frame(from, local, facing, None);
        } else {
            self.display_sample(from, position);
        }
    }

    fn display_in_frame(
        &mut self,
        mut from: Transform,
        position: eq_client_core::WorldPosition,
        facing: Option<f32>,
        pose: Option<pose::Path>,
    ) {
        if let Some(position) = self.display.restored_translation {
            from.translation = self.translation_basis(position);
        }
        if self
            .turn
            .mouse_heading
            .is_some_and(|heading| arc(heading, position.heading) == 0.0)
        {
            self.turn.mouse_heading = None;
        }
        let rotation = Quat::from_rotation_y(eq_client_core::render_heading(
            facing.unwrap_or(position.heading),
        ));
        let to = Transform::from_translation(Vec3::from_array(eq_client_core::render_position(
            position,
        )))
        .with_rotation(rotation);
        let span = self.sample.sent_span;
        // Measured from the facing the last sample asked for, which the
        // model shows once that sample has played: a turn key's sample can
        // arrive before then.
        let asked = self
            .display
            .visual
            .as_ref()
            .map_or(from.rotation, |visual| visual.last().rotation);
        let limit = TURN_RATE * span / 512.0 * std::f32::consts::TAU;
        // A turn key turns at most the limit in a span; the 1% margin keeps
        // rounding in the angle between two rotations from making that a snap.
        let snap = match self.turn.sent_yaw {
            SentYaw::Ordinary | SentYaw::KeyboardRate => {
                asked.angle_between(rotation) > limit * 1.01
            }
            SentYaw::MouseRate => false,
            SentYaw::MouseSnapshot => true,
        };
        let segment = Segment {
            to,
            span,
            snap,
            follow_heading: self.turn.sent_yaw != SentYaw::Ordinary,
            pose,
        };
        match self
            .display
            .visual
            .as_mut()
            .filter(|visual| !visual.finished())
        {
            Some(visual) => {
                // A new way shows at once, though the samples before it are
                // still playing their positions.
                if snap {
                    visual.face(rotation);
                }
                if let Some(playhead) = visual.translation.as_mut() {
                    playhead.push(&segment);
                }
                visual.queue.push_back(segment);
            }
            None => self.display.visual = Some(VisualMotion::start(from, segment)),
        }
    }
    /// Selects a granted locomotion mode without modifying its timing budget.
    fn intent(
        &self,
        keys: &ButtonInput<KeyCode>,
        map: &KeyMap,
        scripted: &[Act],
        focused: bool,
        (yaw, heading): (f32, f32),
        look: Option<&MouseLook>,
    ) -> MotionInput {
        let focused = focused && !self.choices.stunned;
        let looking = look.filter(|look| focused && look.held);
        let looking_ahead = looking.is_some_and(|look| look.left);
        // A complete tap can arrive between render frames. Preserve its press edge
        // for this one sample without mutating Bevy's shared held-key state.
        let keys = sample_keys(keys, map);
        let held = map.holding(&keys, scripted);
        let turn = if focused {
            let turning =
                |act| scripted.contains(&act) || (looking.is_none() && map.held(&keys, act));
            f32::from(turning(Act::TurnLeft)) - f32::from(turning(Act::TurnRight))
        } else {
            0.0
        };
        let mut intent = movement_input(
            held,
            (
                focused,
                looking_ahead,
                self.choices.autorun && !self.choices.stunned,
            ),
            yaw,
            heading,
            self.granted.speed.unwrap_or(0.0),
            self.granted.backward_speed,
            turn,
        );
        if self.choices.walking && intent.mode == MovementMode::Forward {
            intent.mode = MovementMode::Walk;
            intent.speed = self.granted.walk_speed.unwrap_or(0.0);
        }
        // Only physical turn bindings change meaning while looking.
        let sideways = |replace_turn| {
            let strafing =
                |strafe, turn| held.held(strafe) || (replace_turn && map.held(&keys, turn));
            f32::from(strafing(Act::StrafeRight, Act::TurnRight))
                - f32::from(strafing(Act::StrafeLeft, Act::TurnLeft))
        };
        let diagonal_available =
            self.granted.diagonal_rates.run.is_some() || self.granted.diagonal_rates.walk.is_some();
        if diagonal_available
            && focused
            && turn == 0.0
            && !self.choices.movement_options.fly
            && !self.choices.stun_active
        {
            intent.diagonal =
                self.diagonal(&intent, heading, looking_ahead, sideways(looking.is_some()));
        }
        // Retain the existing cardinal choice as the collision/fall fallback.
        let sideways =
            sideways(looking.is_some() && (!looking_ahead || self.choices.movement_options.fly));
        let (ahead, behind) = (held.held(Act::Forward), held.held(Act::Back));
        let longitudinal_key = if diagonal_available {
            ahead != behind
        } else {
            ahead || behind
        };
        if focused && sideways != 0.0 {
            let radians = eq_client_core::render_heading(heading);
            let right = Vec3::new(radians.sin(), 0.0, radians.cos()).cross(Vec3::Y) * sideways;
            let strafe = self.granted.strafe(self.choices.pace());
            if self.choices.movement_options.fly
                && intent.direction != Vec3::ZERO
                && (longitudinal_key || looking_ahead || self.choices.autorun)
            {
                if let Some(diagonal) = self.diagonal(&intent, heading, looking_ahead, sideways) {
                    intent.direction = diagonal.velocity / diagonal.longitudinal;
                } else if let Some(rate) = strafe
                    && intent.speed > 0.0
                {
                    intent.direction += right * (rate / intent.speed);
                }
            } else if !longitudinal_key {
                intent.preserve_facing = true;
                if let Some(rate) = strafe {
                    intent.mode = MovementMode::Strafe(self.choices.pace());
                    intent.speed = rate;
                    intent.direction = right;
                } else {
                    intent.mode = MovementMode::Forward;
                    intent.direction = Vec3::ZERO;
                }
            }
        }
        let run_factor = if intent.mode == MovementMode::Forward {
            self.choices.movement_options.run_speed_multiplier.factor()
        } else {
            1.0
        };
        intent.speed *= run_factor;
        if self.choices.movement_options.fly && focused {
            intent.direction.y = if self.choices.stun_active {
                0.0
            } else {
                held.axis(Act::Duck, Act::Jump)
            };
            intent.direction = intent.direction.normalize_or_zero();
            // Run boost changes only horizontal speed, including during flight.
            intent.direction.y /= run_factor;
        }
        intent
    }

    /// Composes granted longitudinal and lateral ground motion as independent components.
    fn diagonal(
        &self,
        intent: &MotionInput,
        heading: f32,
        looking_ahead: bool,
        sideways: f32,
    ) -> Option<DiagonalIntent> {
        if sideways == 0.0 || intent.direction == Vec3::ZERO || intent.speed <= 0.0 {
            return None;
        }
        let radians = eq_client_core::render_heading(heading);
        let facing = Vec3::new(radians.sin(), 0.0, radians.cos());
        // The mouse's forward path follows the camera in this client. It
        // can use the body-relative budget once those headings agree.
        if !(intent.preserve_facing || looking_ahead && intent.direction.abs_diff_eq(facing, 1e-5))
        {
            return None;
        }
        let along = match intent.mode {
            MovementMode::Forward => DiagonalAlong::Run,
            MovementMode::Walk => DiagonalAlong::Walk,
            MovementMode::Backward => DiagonalAlong::Backward {
                walking: self.choices.walking,
            },
            _ => return None,
        };
        let side = if sideways < 0.0 {
            StrafeSide::Left
        } else {
            StrafeSide::Right
        };
        let request = GroundedDiagonal { along, side };
        let lateral = self.granted.diagonal_rates.for_mode(request)?;
        let longitudinal = if along == DiagonalAlong::Run {
            intent.speed * self.choices.movement_options.run_speed_multiplier.factor()
        } else {
            intent.speed
        };
        let velocity = intent.direction * longitudinal + facing.cross(Vec3::Y) * sideways * lateral;
        Some(DiagonalIntent {
            request,
            longitudinal,
            lateral,
            velocity,
        })
    }
    /// Whether autorun is latched, for tests elsewhere in the crate.
    #[cfg(test)]
    pub(crate) const fn autorun(&self) -> bool {
        self.choices.autorun
    }

    /// Latches autorun, for tests elsewhere in the crate.
    #[cfg(test)]
    pub(crate) const fn set_autorun(&mut self, on: bool) {
        self.choices.autorun = on;
    }

    /// Starts motion afresh, as an admission, a zone or a server's
    /// correction does. The walk toggle is the player's and stays as they
    /// left it, as walking is never faster than running. Across a zone line
    /// that is read: Titanium's zone-in reset (0x4a861d) doesn't write the
    /// run flag (read R28b). Whether it is kept across a new login is
    /// unread, as the two setup routines that set it to running (0x4a4ea7,
    /// 0x4a7eb7) aren't placed yet (recording checklist 6.363). Autorun ends:
    /// the online reset of every admission and zoning calls this, as
    /// Titanium's zone setup clears the autorun latch on every zone-in (read
    /// R26; 0x4a861d), and a grant or a server's move that keeps it restores
    /// it around the call.
    pub fn reset(&mut self, speed: Option<f32>) {
        self.water.shoreline.reset();
        let mut ground = std::mem::take(&mut self.ground);
        let native = ground.active();
        ground.retire();
        let restore_preview =
            self.display.restore_preview || self.display.preview.is_some() || native;
        let restore_translation = self.display.restore_translation
            || self.display.restored_translation.is_some()
            || self.has_translation_playhead()
            || native;
        *self = Self {
            granted: GrantedControls {
                speed,
                ..GrantedControls::default()
            },
            display: DisplayControls {
                restore_preview,
                server_chase_placed: self.display.server_chase_placed,
                restore_translation,
                ..DisplayControls::default()
            },
            sample: SampleControls {
                last_sent: self.sample.last_sent,
                last_answer: self.sample.last_answer,
                placement: self.sample.placement,
                // A grant or correction resets prediction, but the same
                // worker can still consume a move that was already queued.
                pending: self
                    .sample
                    .pending
                    .filter(|pending| pending.kind == PendingKind::Move),
                #[cfg(test)]
                last_accepted: self.now(),
                ..SampleControls::default()
            },
            vertical: VerticalControls {
                last_jump: self.vertical.last_jump,
                ..VerticalControls::default()
            },
            water: WaterControls {
                shoreline: std::mem::take(&mut self.water.shoreline),
                ..WaterControls::default()
            },
            choices: ChoiceControls {
                walking: self.choices.walking,
                stun_revision: self.choices.stun_revision,
                movement_options: self.choices.movement_options,
                ..ChoiceControls::default()
            },
            // A correction or a server's move keeps following, which then
            // ends by its own rules; a new admission ends it in `input`.
            following: self.following.take(),
            ground,
            #[cfg(test)]
            test: TestControls {
                suppress_release_catchup: self.test.suppress_release_catchup,
                suppress_surface: self.test.suppress_surface,
                suppress_floor_swim: self.test.suppress_floor_swim,
                now: self.test.now,
                ..TestControls::default()
            },
            ..Self::default()
        };
    }

    /// A same-zone landing ends the old move and probes collision afresh.
    /// Input goes on as after any server's move: the program's same-zone
    /// warp touches no input (read R18, 0x48aaa6).
    pub(super) fn same_zone_landed(&mut self) {
        self.rebase();
        self.sample.pending = None;
        self.sample.placement = placement::Check::default();
    }

    /// A local pad assigns the origin but leaves the actual velocities in
    /// place (0x48aaa6, read6.654). Its first physics step, not this reset,
    /// may clear vertical speed using the separately cached arrival floor.
    /// [R] This move also keeps fall-start (actor +0x4c); landing at
    /// 0x48b6c5 clears it. A below-soles first step keeps the old peak (H2).
    pub(super) fn local_pad_landed(&mut self) {
        let airborne = self.vertical.airborne.take();
        let wet = self.water.wet;
        self.same_zone_landed();
        self.vertical.airborne = airborne;
        self.water.wet = wet;
    }

    /// A control transition never revokes calibrated speed or existing
    /// vertical momentum. Remember revisions so start/expiry in one frame
    /// still discard pending taps, facing and a crouched jump. Native input
    /// collection (0x4a1d74) leaves actual autorun/held intent in place while
    /// permission is blocked; fresh samples may resume after expiry.
    fn observe_stun(&mut self, world: &ClientWorld) -> bool {
        let revision = world.session_id().zip(world.stun_revision());
        let changed = revision != self.choices.stun_revision;
        self.choices.stun_revision = revision;
        let stunned = world.is_stunned();
        self.choices.stun_active = stunned;
        self.choices.stunned = stunned && !self.choices.movement_options.walk_while_stunned;
        if stunned || (changed && revision.is_some()) {
            self.turn.restore_key_facing |= self.turn.key_facing.take().is_some();
            self.water.shoreline.reset();
            self.sample.taps = TapBuffer::default();
            self.vertical.jump = None;
            self.vertical.crouch = None;
            self.turn.facing = None;
            self.turn.mouse_turn = 0.0;
            self.turn.turn_held = None;
            self.turn.released_turn = 0.0;
            self.turn.mouse_heading = None;
        }
        if changed && revision.is_some() {
            self.sample.moving = false;
            self.display.restore_preview |= self.ground.active();
            self.display.restore_translation |=
                self.has_translation_playhead() || self.ground.active();
            self.ground.retire();
            self.display.restore_preview |= self.display.preview.take().is_some();
        }
        self.choices.stunned
    }

    /// A permission change cannot bank displacement or carry a jump/fall into flight.
    fn choose_movement(&mut self, options: eq_client_core::movement::MovementOptions) {
        let previous = std::mem::replace(&mut self.choices.movement_options, options);
        if previous.same_permissions(options) {
            return;
        }
        self.turn.restore_key_facing |= self.turn.key_facing.take().is_some();
        self.display.restore_preview |= self.ground.active();
        self.display.restore_translation |= self.has_translation_playhead() || self.ground.active();
        self.ground.retire();
        self.display.restore_preview |= self.display.preview.take().is_some();
        self.water.shoreline.reset();
        if previous.fly != options.fly {
            self.vertical.airborne = self
                .vertical
                .airborne
                .as_ref()
                .map(|_| AirborneController::default());
            self.clear_poses();
        }
        self.sample.taps = TapBuffer::default();
        self.vertical.jump = None;
        self.vertical.crouch = None;
        self.turn.facing = None;
        self.turn.mouse_turn = 0.0;
        self.turn.turn_held = None;
        self.turn.released_turn = 0.0;
        self.turn.mouse_heading = None;
        self.sample.moving = false;
        // The session schedules its paced stop when the permission changes.
        // Resume with a fresh local sample window.
        self.sample.last_accepted = self.now();
    }

    /// Stops prediction without revoking the session's calibration. A pending
    /// proposal still owns the movement slot until its result or its admission ends.
    fn pause_prediction(&mut self) {
        self.turn.restore_key_facing |= self.turn.key_facing.take().is_some();
        self.restore_surface_trial();
        self.water.surface.pause();
        self.display.restore_preview |= self.ground.active();
        self.display.restore_translation |= self.has_translation_playhead() || self.ground.active();
        self.ground.retire();
        self.display.restore_preview |= self.display.preview.take().is_some();
        self.water.shoreline.reset();
        self.sample.moving = false;
        self.display.visual = None;
        self.clear_poses();
        self.sample.taps = TapBuffer::default();
        self.vertical.jump = None;
        self.turn.mouse_turn = 0.0;
        self.turn.turn_held = None;
        self.turn.released_turn = 0.0;
        if self.vertical.crouch == Some(Crouch::Over) {
            self.vertical.crouch = None;
        }
        self.sample.last_accepted = self.now();
    }

    /// A full queue sent nothing and can be retried with a fresh bounded sample.
    /// Other refusals invalidate the admission/capability as before.
    fn send_failed(&mut self, reason: crate::outbox::Refusal) {
        self.restore_surface_trial();
        if reason == crate::outbox::Refusal::Busy {
            self.pause_prediction();
        } else {
            self.reset(None);
        }
    }

    fn restore_surface_trial(&mut self) {
        if let Some(before) = self.water.surface_rollback.take() {
            self.water.wet = before.wet;
            self.vertical.airborne = before.airborne;
            self.water.surface_hop = before.hop;
            self.water.surface_hop_applied = before.hop_applied;
            self.water.water_jump = before.water_jump;
        }
    }
    /// Continuous motion covers the time since the previous sample went
    /// out, its round trip included, up to the longest sample the session
    /// admits; a fresh start covers at most 0.1 s so an idle gap never
    /// becomes a jump.
    fn span(&self, elapsed: Duration) -> f32 {
        #[cfg(test)]
        if let Some(span) = self.test.sampling.span {
            return span;
        }
        elapsed.as_secs_f32().min(self.span_limit().as_secs_f32())
    }

    fn span_limit(&self) -> Duration {
        if self.sample.moving && !self.ground.cold_handback {
            MAX_CYCLE_DURATION
        } else {
            START_CYCLE_DURATION
        }
    }
    /// Takes the session's word on how the player may move. A new speed
    /// for a player already granted, at a speed or rooted at none, only
    /// replaces the speeds, as the program reads its speed modifier live
    /// (read R7, 0x4a1d74): held keys, taps, a queued or crouched jump,
    /// autorun and a jump or fall under way all go on, the sideways carry in
    /// the air limited to the lower run speed. The sample under way when
    /// it arrives takes the lower of each earlier and new speed, and the
    /// new ones apply from the next (`settle`). A root keeps the autorun latch
    /// where the generation's program does (`root`). Anything else starts
    /// motion afresh.
    pub fn grant(
        &mut self,
        grant: eq_client_core::world::MotionGrant,
        root: eq_client_core::RootRules,
    ) {
        if self.ground.active() {
            self.display.restore_translation = true;
            self.display.restore_preview = true;
            self.ground.retire();
        }
        // Rooted is granted too, at no speed: the program zeroes the speed
        // once and blocks nothing else, so input goes on and the player
        // turns (reads R18, R22).
        let granted =
            |speed: Option<f32>| speed.is_some_and(|value| value.is_finite() && value >= 0.0);
        let rooted = |speed: Option<f32>| speed == Some(0.0);
        if granted(self.granted.speed) && granted(grant.units_per_second) {
            let latest = self
                .granted
                .straddle
                .map_or_else(|| self.speeds(), |(_, latest)| latest);
            // Titanium keeps the autorun latch through a root, so the player
            // runs again by themselves once it ends (read R22 b); the
            // Mac-era program is unread and drops it, as before.
            if rooted(grant.units_per_second)
                && !rooted(latest.units_per_second)
                && !root.keeps_autorun
            {
                self.choices.autorun = false;
            }
            // The session bounds the sample under way span by span: the
            // earlier speeds up to the change, these after. The client
            // builds a sample over its whole span at once, so that sample
            // takes the lower of each speed, and this grant applies whole
            // from the first span that starts after it arrived (`settle`).
            // It arrives after the session's stamp, so this is never faster.
            let lower = lower_speeds(self.speeds(), grant);
            self.set_speeds(lower);
            // On the controller's clock, which a span's start is measured
            // on (`settle`).
            self.granted.straddle = Some((self.now(), grant));
            if let (Some(airborne), Some(speed)) =
                (self.vertical.airborne.as_mut(), lower.units_per_second)
            {
                airborne.limit_drift(speed);
            }
            if !grant.falls {
                self.vertical.airborne = None;
            } else if self.vertical.airborne.is_none() {
                self.vertical.airborne = Some(AirborneController::default());
            }
            return;
        }
        // A withdrawal or a first grant clears intent, including death and
        // zoning.
        let autorun = self.choices.autorun
            && self
                .granted
                .speed
                .is_some_and(|value| value.is_finite() && value > 0.0)
            && grant
                .units_per_second
                .is_some_and(|value| value.is_finite() && value > 0.0);
        let in_flight = self
            .vertical
            .airborne
            .take()
            .filter(|airborne| airborne.peak().is_some());
        let unreported = self.vertical.unreported;
        let pad = self.pad.take();
        let pad_landing = self.pad_landing;
        // Following outlasts a change of speed, and a withdrawal while the
        // session places the player; a root ends it in `input`.
        let reset = self.water.swim_owner.untouched_reset(self.water.wet);
        let floor_reset = self.water.floor_swim.untouched_reset(self.water.wet);
        self.reset(grant.units_per_second);
        self.water.swim_owner = reset;
        self.water.floor_swim = floor_reset;
        self.pad = pad;
        self.pad_landing = pad_landing;
        self.choices.autorun = autorun;
        self.set_speeds(grant);
        if grant.falls {
            // A speed recalibration may withdraw input anywhere in the jump
            // or fall. Keep the vertical history and any unsent cost, and
            // release lateral drift. Placement and lifecycle events reset it.
            let mut airborne = in_flight.unwrap_or_default();
            airborne.limit_drift(0.0);
            self.vertical.airborne = Some(airborne);
            self.vertical.unreported = unreported;
        }
    }

    /// The speeds in force, as a grant.
    fn speeds(&self) -> eq_client_core::world::MotionGrant {
        eq_client_core::world::MotionGrant {
            units_per_second: self.granted.speed,
            backward_units_per_second: self.granted.backward_speed,
            walk_units_per_second: self.granted.walk_speed,
            strafe_units_per_second: self.granted.strafe_speed,
            strafe_walk_units_per_second: self.granted.strafe_walk_speed,
            swim_backward_units_per_second: self.granted.swim_backward_speed,
            swim: self.granted.swim,
            diagonal: self.granted.diagonal_rates,
            falls: self.vertical.airborne.is_some(),
            jump_factor: self.granted.jump_factor,
        }
    }

    /// The elapsed time available to the next sample, ending `now`.
    fn next_elapsed(&self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.sample.last_accepted);
        self.sample.last_sent.map_or(elapsed, |sent| {
            now.saturating_duration_since(sent).max(elapsed)
        })
    }

    /// The time the next sample covers, ending `now`.
    fn next_span(&self, now: Instant) -> f32 {
        self.span(self.next_elapsed(now))
    }

    /// Keeps the part of a key turn that ended before the next sample.
    fn observe_turn(&mut self, turning: f32, now: Instant, cap: f32, owned: bool) {
        if !owned {
            self.turn.turn_held = None;
            self.turn.released_turn = 0.0;
            return;
        }
        if let Some((left, since)) = self.turn.turn_held {
            if turning != 0.0 && left == (turning > 0.0) {
                return;
            }
            let held =
                now.saturating_duration_since(since).as_secs_f32() + 1.0 / TURN_STEPS_PER_SECOND;
            let sign = if left { 1.0 } else { -1.0 };
            // The last answer can predate an in-flight request. Count only
            // time after that request, never the turn it already consumed.
            let span = self.sample.last_sent.map_or_else(
                || self.next_span(now),
                |sent| self.span(now.saturating_duration_since(sent)),
            );
            self.turn.released_turn += sign * ramped_turn(held - span, held, cap);
        }
        self.turn.turn_held = (turning != 0.0).then_some((turning > 0.0, now));
    }

    /// Applies a grant made in place whole once the next sample's span
    /// starts at or after its arrival, so no part of that sample ran under
    /// the earlier speeds. The span's start only moves later as time goes
    /// on, so settling on a frame that sends nothing is never early.
    fn settle(&mut self, now: Instant) {
        let Some((arrived, grant)) = self.granted.straddle else {
            return;
        };
        // Keep the boundary in clock units: a float round trip can move it
        // before an equal grant/send stamp, or after a grant inside the span.
        let span = self.next_elapsed(now).min(self.span_limit());
        let start = now.checked_sub(span);
        if start.is_some_and(|start| start >= arrived) {
            self.set_speeds(grant);
            self.granted.straddle = None;
        }
    }

    /// Whether the player moved in the latest pass: the emotes' stand-in
    /// for the program's own spawn speed (+0x48, recording checklist 6.488).
    pub(crate) const fn moving(&self) -> bool {
        self.sample.moving
    }

    /// How fast the player's water step moves it across, in units a
    /// second, where the water step runs (a grant with swim inputs); none
    /// otherwise.
    pub(crate) fn wet_speed(&self) -> Option<f32> {
        self.granted.swim.map(|_| {
            let ([x, z], _) = self.water.wet.units_per_second();
            x.hypot(z)
        })
    }

    /// The speeds of a grant, and nothing else.
    fn set_speeds(&mut self, grant: eq_client_core::world::MotionGrant) {
        if self.granted.swim != grant.swim {
            // A queued endpoint still belongs to its ordinary result slot,
            // but old calibration cannot commit a continuation snapshot.
            self.water.surface = surface::Control::default();
        }
        self.granted.speed = grant.units_per_second;
        self.granted.backward_speed = grant.backward_units_per_second;
        self.granted.walk_speed = grant.walk_units_per_second;
        self.granted.strafe_speed = grant.strafe_units_per_second;
        self.granted.strafe_walk_speed = grant.strafe_walk_units_per_second;
        self.granted.swim_backward_speed = grant.swim_backward_units_per_second;
        self.granted.swim = grant.swim;
        self.granted.diagonal_rates = grant.diagonal;
        self.granted.jump_factor = if grant.jump_factor.is_finite() {
            grant.jump_factor.clamp(0.0, 1.0)
        } else {
            1.0
        };
    }

    /// A server's move: prediction starts afresh where it put the player,
    /// and the speeds in force stay, as the session grants them again at
    /// once (the speeds do not depend on where the player stands). The
    /// program's handler of a server update to the player's own spawn, and
    /// its same-zone warp, touch no input: autorun, the held keys, the jump
    /// request and the crouch go on driving from the new place on the next
    /// frame (read R18, 0x451aba, 0x48aaa6). Only the heading and vertical
    /// momentum are the server's.
    pub(super) fn rebase(&mut self) {
        let autorun = self.choices.autorun;
        let jump = self.vertical.jump;
        let crouch = self.vertical.crouch.take();
        let taps = std::mem::take(&mut self.sample.taps);
        let turn_held = self.turn.turn_held;
        let released_turn = self.turn.released_turn;
        let speeds = self.speeds();
        let straddle = self.granted.straddle;
        // A same-admission placement resets prediction, not the provenance
        // of an observed automatic Duck. Its destination still decides return.
        let headroom = std::mem::take(&mut self.vertical.headroom);
        self.reset(None);
        self.vertical.headroom = headroom;
        self.set_speeds(speeds);
        self.granted.straddle = straddle;
        (
            self.choices.autorun,
            self.vertical.jump,
            self.vertical.crouch,
            self.sample.taps,
            self.turn.turn_held,
        ) = (autorun, jump, crouch, taps, turn_held);
        self.turn.released_turn = released_turn;
        // Falls go on from the new place, with no momentum carried.
        if speeds.falls {
            self.vertical.airborne = Some(AirborneController::default());
        }
    }

    fn finish(&mut self) {
        let now = self.now();
        self.sample.pending = None;
        self.sample.last_accepted = now;
        self.sample.last_answer = Some(now);
    }

    pub(super) fn moved(&mut self, session_id: Option<u64>, created: Instant) -> bool {
        if self.is_pending_move(session_id, created) {
            self.ground.cold_handback = false;
            self.finish();
            return true;
        }
        false
    }

    pub(super) fn swim_reset_observed(
        &mut self,
        session: u64,
        position: eq_client_core::WorldPosition,
    ) {
        self.water.swim_owner.reset_observed(session, position);
        self.water.floor_swim.reset(session, position);
    }

    pub(super) fn swim_receipt(
        &mut self,
        session: u64,
        position: eq_client_core::WorldPosition,
        created: Option<Instant>,
        basis: Option<eq_client_core::movement::SwimBasis>,
    ) {
        self.water
            .floor_swim
            .receipt(session, position, created, basis, self.water.wet);
        self.water
            .swim_owner
            .receipt(session, position, created, basis, &mut self.water.wet);
    }

    pub(super) fn floor_swim_result(
        &mut self,
        session: Option<u64>,
        created: Instant,
        position: eq_client_core::WorldPosition,
        refused: Option<&str>,
    ) -> bool {
        let Some(wet) =
            self.water
                .floor_swim
                .resolved(session, created, position, refused.is_some())
        else {
            return false;
        };
        self.water.wet = wet;
        let (horizontal, _) = wet.units_per_second();
        self.sample.moving = horizontal[0].hypot(horizontal[1]) > 0.001;
        if refused.is_some() {
            self.display.sample_pose = None;
        } else {
            self.sample.last_accepted = self.now();
        }
        self.sample.last_answer = Some(self.now());
        self.sample.refused = refused.map(str::to_owned);
        true
    }

    pub(super) fn resolve_swim(&mut self, session: Option<u64>, created: Instant, refused: bool) {
        self.water
            .swim_owner
            .resolved(session, created, refused, &mut self.water.wet);
    }

    /// Native current-state receipts retire observation identities only.
    /// Their already drawn distance never becomes a playback segment.
    pub(super) fn ground_result(
        &mut self,
        session: Option<u64>,
        created: Instant,
        position: eq_client_core::WorldPosition,
        refused: Option<&str>,
    ) -> bool {
        let received = self.now();
        if !self
            .ground
            .reconcile(session, created, position, refused.is_some(), received)
        {
            return false;
        }
        self.sample.last_answer = Some(self.now());
        self.sample.refused = refused.map(str::to_owned);
        if refused.is_some() {
            self.refuse_key_facing();
        }
        if refused.is_none()
            && self
                .turn
                .mouse_heading
                .is_some_and(|heading| arc(heading, position.heading) == 0.)
        {
            self.turn.mouse_heading = None;
        }
        if let Some(restore) = self.ground.restore.take() {
            self.display.restored_translation =
                Some(Vec3::from_array(eq_client_core::render_position(restore)));
            self.display.visual = Some(VisualMotion::at(restore));
            self.display.preview = None;
            self.clear_poses();
            self.sample.moving = false;
        }
        true
    }

    pub(super) fn refuse_move(&mut self, world: &ClientWorld, created: Instant, reason: &str) {
        let native = world.player().is_some_and(|player| {
            self.ground_result(world.session_id(), created, player.position, Some(reason))
        });
        if !native {
            self.move_refused(world.session_id(), created, reason);
        }
    }

    /// Settles only the matching proposed carrier link. A rejection retains
    /// the previously accepted frame, which the carrier may still carry.
    pub(super) fn resolve_carrier(&mut self, created: Instant, refused: bool) {
        if self
            .carrier
            .boat_pending
            .is_some_and(|(at, _)| at == created)
        {
            let (_, proposed) = self
                .carrier
                .boat_pending
                .take()
                .expect("matching carrier proposal");
            if !refused {
                self.carrier.boat = proposed;
            }
        }
    }

    /// The boat the drawn player stands on and the pose it was last drawn
    /// at, which the player's drawn root moved with.
    pub(crate) fn drawn_carrier(
        &self,
    ) -> Option<(
        eq_client_core::movement::CarrierSample,
        eq_client_core::WorldPosition,
    )> {
        self.carrier
            .visual_boat
            .map(|frame| (frame.sample, frame.pose))
    }

    /// The lift the latest movement sample stood on. Its vertical travel
    /// does not make the drawn player walk across its deck.
    pub(crate) fn drawn_lift(&self) -> Option<u8> {
        self.carrier.riding.map(|(door, _, _)| door)
    }

    pub(crate) fn surface_report(&self) -> serde_json::Value {
        serde_json::json!({"active":self.water.surface.active(),"tracked":self.water.surface.prior().is_some(),
            "pending_local_result":self.water.surface.pending(),"last_decline":self.water.surface.last_decline.map(|r|format!("{r:?}")),
            "physical_pieces":self.water.surface.pieces,"numeric_tails":self.water.surface.tails,"owner_checks":self.water.surface.checks,
            "frame":self.water.surface.prior().and_then(|c|c.velocity().frame_phase()).map(|p|serde_json::json!({"remaining_seconds":p.remaining_seconds,"at_boundary":p.at_boundary}))})
    }

    /// Whether a jump in water strokes up this frame, given whether the jump
    /// key is `held` now. The program strokes up for 500 ms from a jump
    /// request in water (0x4ac9f3-0x4acbac, read R39 B); a key still held
    /// when that runs out starts another. The rate is this client's: the
    /// program adds 0.5 to vz each frame under the water's damping, here the
    /// stroke takes a unit up within the swim budget (both inferred,
    /// recording checklist 6.480).
    fn water_jump(&mut self, held: bool, now: Instant) -> bool {
        if self
            .water
            .water_jump
            .is_some_and(|since| now.saturating_duration_since(since) < WATER_JUMP)
        {
            return true;
        }
        self.water.water_jump = held.then_some(now);
        held
    }

    /// Keeps the existing carrier display queue in its received world frame.
    fn carry_display(
        &mut self,
        carriers: &eq_client_core::movement::Carriers,
        advanced_in_boat: bool,
        transform: &mut Transform,
    ) {
        if let Some(frame) = self.carrier.visual_boat {
            if let Some(report) = carriers
                .latest(frame.sample.spawn_id)
                .filter(|report| report.sample().incarnation == frame.sample.incarnation)
            {
                let pose = report.pose(self.now());
                // advance() above writes local coordinates. With no remaining
                // segment, recover the shown local point from its last frame.
                if !advanced_in_boat {
                    *transform = boats::to_local(frame.pose, *transform);
                }
                *transform = boats::to_world(pose, *transform);
                self.carrier.visual_boat = Some(boats::DisplayFrame {
                    sample: report.sample(),
                    pose,
                });
            } else {
                if let Some(visual) = self.display.visual.as_mut() {
                    visual.map(|transform| boats::to_world(frame.pose, transform));
                }
                if advanced_in_boat {
                    *transform = boats::to_world(frame.pose, *transform);
                }
                self.carrier.visual_boat = None;
            }
        }
    }

    /// Accepted local carrier basis, for explicit script diagnostics.
    pub(crate) fn carrier_support(
        &self,
    ) -> Option<(
        eq_client_core::movement::CarrierSample,
        eq_client_core::WorldPosition,
        eq_client_core::WorldPosition,
    )> {
        self.ground
            .carrier()
            .or(self.carrier.boat)
            .map(|riding| (riding.sample, riding.pose, riding.position))
    }

    /// The last floor sweep's own feet, result and time, for diagnostics.
    pub(crate) fn carrier_floor(&self) -> Option<&CarrierFloor> {
        self.carrier.carrier_floor.as_ref()
    }

    fn probe_carrier_floor(
        &mut self,
        collision: &CollisionWorld,
        world: &ClientWorld,
        feet: Vec3,
        current: Option<u16>,
        now: Instant,
    ) -> Option<(
        eq_client_core::movement::CarrierSample,
        eq_client_core::WorldPosition,
    )> {
        let support = boats::under(collision, world.carriers(), feet, current, now);
        self.carrier.carrier_floor = world.session_id().map(|admission| CarrierFloor {
            admission,
            queried: now,
            feet,
            current,
            support,
        });
        support
    }

    pub(super) fn crossing_resolved(&mut self) {
        if self
            .sample
            .pending
            .is_some_and(|pending| pending.kind == PendingKind::Crossing)
        {
            self.finish();
        }
    }

    pub(super) fn move_refused(&mut self, session_id: Option<u64>, created: Instant, reason: &str) {
        if self.is_pending_move(session_id, created) {
            self.resolve_swim(session_id, created, true);
            self.refuse_key_facing();
            self.water.surface.refuse(session_id, created);
            self.display.restore_preview |= self.display.preview.take().is_some();
            self.resolve_carrier(created, true);
            self.finish();
            self.resolve_water_entry(true);
            self.sample.refused = Some(reason.to_owned());
        }
    }

    fn is_pending_move(&self, session_id: Option<u64>, created: Instant) -> bool {
        self.sample.pending.is_some_and(|pending| {
            pending.kind == PendingKind::Move
                && Some(pending.session_id) == session_id
                && pending.created == created
        })
    }

    /// A local result keeps the conversion or restores both preceding owners.
    pub(super) fn resolve_water_entry(&mut self, refused: bool) {
        self.water.shoreline.resolved(refused);
        if let Some(previous) = self.water.water_entry_rollback.take()
            && refused
        {
            self.vertical.airborne = previous.airborne;
            self.water.wet = previous.wet;
        }
    }

    pub(super) fn resolve_surface(
        &mut self,
        session: Option<u64>,
        created: Instant,
        position: eq_client_core::WorldPosition,
        refused: bool,
    ) {
        if let Some(transfer) = self
            .water
            .surface
            .resolved(session, created, position, refused)
        {
            self.water.wet = transfer.velocity;
            if let Some(air) = self.vertical.airborne.as_mut() {
                if transfer.medium == eq_client_core::movement::SurfaceRegion::Air {
                    let ([x, z], y) = transfer.velocity.units_per_second();
                    if let Some(peak) = transfer.dry_peak {
                        air.carry_surface_exit(y, Vec3::new(x, 0., z), transfer.feet.y, peak);
                    }
                } else {
                    air.reset();
                }
            }
        }
    }

    fn wait_for(&mut self, session_id: Option<u64>, created: Instant, kind: PendingKind) {
        if matches!(kind, PendingKind::Move) {
            self.water.swim_owner.invalidate_reset("submitted_motion");
            self.water.floor_swim.invalidate_reset();
        }
        self.sample.pending = session_id.map(|session_id| Pending {
            session_id,
            created,
            kind,
        });
    }

    /// Whether a movement or crossing request still owns the slot.
    pub fn waiting(&self) -> bool {
        self.sample.pending.is_some()
            || self.water.floor_swim.pending()
            || self.ground.active() && !self.ground.settled()
    }

    pub(super) fn liquid_basis(&self, session_id: Option<u64>, now: Instant) -> LiquidBasis {
        if let Some(basis) = self.ground.basis(session_id, now) {
            return basis;
        }
        match self
            .sample
            .pending
            .filter(|pending| Some(pending.session_id) == session_id)
        {
            None => LiquidBasis::Observed,
            Some(pending) if now.saturating_duration_since(pending.created) >= MOVE_RESULT_WAIT => {
                LiquidBasis::Unconfirmed
            }
            Some(_) => LiquidBasis::Pending,
        }
    }

    /// Velocity at the point currently drawn, never the newest simulated
    /// endpoint. A carrier or lift retains its own presentation precedence.
    pub(crate) fn drawn_pose(&self) -> Option<pose::Snapshot> {
        (!self.choices.movement_options.fly
            && self.carrier.boat.is_none()
            && self.carrier.visual_boat.is_none()
            && self.carrier.riding.is_none())
        .then_some(self.display.drawn_pose)
        .flatten()
    }

    fn clear_poses(&mut self) {
        self.display.sample_pose = None;
        self.display.drawn_pose = None;
        if let Some(visual) = self.display.visual.as_mut() {
            visual.pose = None;
            for segment in &mut visual.queue {
                segment.pose = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_pose(&mut self, pose: Option<pose::Snapshot>) {
        self.display.drawn_pose = pose;
    }
}

#[cfg(test)]
#[derive(Default)]
struct TestSampling {
    span: Option<f32>,
    proposal_path: Option<f64>,
    motion_intent: Option<(MovementMode, Vec3, f32, f32, bool)>,
}

#[cfg(test)]
#[derive(Default)]
struct MeleeObservations {
    decisions: u64,
    proposals: u64,
}

/// Longest span one proposal may cover; the session admits up to 0.25 s per sample.
const MAX_CYCLE_DURATION: Duration = Duration::from_millis(250);
const MAX_CYCLE: f32 = MAX_CYCLE_DURATION.as_secs_f32();
const START_CYCLE_DURATION: Duration = Duration::from_millis(100);

/// The lower of each speed of two grants, as the sample that straddles a
/// change made in place may ask (`Controls::grant`). A mode either grant
/// lacks is not available; a speed a grant leaves to another (strafing
/// walked, backing up in water) is compared as that one.
fn lower_speeds(
    earlier: eq_client_core::world::MotionGrant,
    grant: eq_client_core::world::MotionGrant,
) -> eq_client_core::world::MotionGrant {
    let lower = |a: Option<f32>, b: Option<f32>| a.zip(b).map(|(a, b)| a.min(b));
    eq_client_core::world::MotionGrant {
        units_per_second: lower(earlier.units_per_second, grant.units_per_second),
        backward_units_per_second: lower(
            earlier.backward_units_per_second,
            grant.backward_units_per_second,
        ),
        walk_units_per_second: lower(earlier.walk_units_per_second, grant.walk_units_per_second),
        strafe_units_per_second: lower(
            earlier.strafe_units_per_second,
            grant.strafe_units_per_second,
        ),
        strafe_walk_units_per_second: lower(
            earlier
                .strafe_walk_units_per_second
                .or(earlier.strafe_units_per_second),
            grant
                .strafe_walk_units_per_second
                .or(grant.strafe_units_per_second),
        ),
        swim_backward_units_per_second: lower(
            earlier
                .swim_backward_units_per_second
                .or(earlier.units_per_second),
            grant
                .swim_backward_units_per_second
                .or(grant.units_per_second),
        ),
        // The lower inputs, in the later grant's water: a zone's set
        // changes only with the zone, which starts afresh.
        swim: earlier.swim.zip(grant.swim).map(|(a, b)| {
            eq_client_core::movement::SwimCalibration {
                forward: a.forward.min(b.forward),
                walk: a.walk.min(b.walk),
                strafe: a.strafe.min(b.strafe),
                backward: a.backward.min(b.backward),
                set: b.set,
                slower: b.slower,
            }
        }),
        diagonal: DiagonalRates {
            run: lower(earlier.diagonal.run, grant.diagonal.run),
            walk: lower(earlier.diagonal.walk, grant.diagonal.walk),
        },
        falls: grant.falls,
        jump_factor: earlier.jump_factor.min(grant.jump_factor),
    }
}

/// How fast the heading sent follows the way the player faces, in heading
/// units a second: the turn keys' fastest rate.
const TURN_RATE: f32 = 240.0;

/// What one step of the turn ramp adds to the turn keys' rate, in heading
/// units a second (0x4a1d74).
const TURN_STEP: f32 = 20.0;

/// How often the turn ramp steps. The program steps it once a frame with no
/// time scale (R49-24 c, R49-24b), so this is the frame rate taken for its
/// once-a-frame steps, 60 a second (inferred, recording checklist 6.416).
const TURN_STEPS_PER_SECOND: f32 = eq_client_assets::falls::PROGRAM_FRAME_RATE;

/// The most steps the turn ramp takes for the controlled spawn's `race`
/// (0x4a1d74, read R49-24b): 8 for races 216 and 472 (0x47bfd0), 3 for race
/// 141, else 12 (240 units a second). Walking or running doesn't change it.
fn turn_cap(race: u32) -> f32 {
    match race {
        216 | 472 => 8.0,
        141 => 3.0,
        _ => 12.0,
    }
}

/// How far the turn keys turn between `from` and `to` seconds after one was
/// first held, in heading units: the ramp's first step turns at 20 units a
/// second, each later step 20 more, up to the cap. It applies standing and
/// going forward or back, which keep the facing; camera-relative movement
/// faces its own direction and takes no ramp.
pub(crate) fn ramped_turn(from: f32, to: f32, cap: f32) -> f32 {
    let turned = |seconds: f32| {
        let seconds = seconds.max(0.0);
        let full = (cap - 1.0) / TURN_STEPS_PER_SECOND;
        let rising = seconds.min(full);
        let steps = (rising * TURN_STEPS_PER_SECOND).floor();
        let ramp = TURN_STEP * steps * (steps + 1.0) / (2.0 * TURN_STEPS_PER_SECOND)
            + TURN_STEP * (steps + 1.0) * (rising - steps / TURN_STEPS_PER_SECOND);
        ramp + TURN_STEP * cap * (seconds - full).max(0.0)
    };
    (turned(to) - turned(from)).max(0.0)
}

/// Where the wire has no heading snapshot intent, keep mouse turning inside
/// the existing rate representation.
const MOUSE_WIRE_RATE: f32 = 511.0;

/// Holds short press edges across the send throttle, never across focus loss or expiry.
#[derive(Default)]
struct TapBuffer(Vec<(KeyCode, Instant)>);

impl TapBuffer {
    fn observe(
        &mut self,
        keys: &ButtonInput<KeyCode>,
        movement: &[KeyCode],
        focused: bool,
        now: Instant,
    ) {
        if !focused {
            self.0.clear();
            return;
        }
        self.0
            .retain(|(_, time)| now.saturating_duration_since(*time) < Duration::from_millis(250));
        for &key in movement {
            if keys.just_pressed(key) {
                self.0.retain(|(pending, _)| *pending != key);
                self.0.push((key, now));
            }
        }
    }

    fn sample(&self, keys: &ButtonInput<KeyCode>) -> ButtonInput<KeyCode> {
        let mut sampled = keys.clone();
        for &(key, _) in &self.0 {
            sampled.press(key);
        }
        sampled
    }

    fn take(&mut self, keys: &ButtonInput<KeyCode>) -> ButtonInput<KeyCode> {
        let sampled = self.sample(keys);
        self.0.clear();
        sampled
    }
}

/// Includes fresh tap edges without modifying the shared keyboard state.
fn sample_keys(keys: &ButtonInput<KeyCode>, map: &KeyMap) -> ButtonInput<KeyCode> {
    let mut sampled = keys.clone();
    for key in map.movement_keys() {
        if keys.just_pressed(key) {
            sampled.press(key);
        }
    }
    sampled
}

/// How long a jump in water strokes up (0x4acbac, read R39 B).
const WATER_JUMP: Duration = Duration::from_millis(500);

/// How often a swimmer looking up may hop (0x48a793 re-arms actor +0x6c
/// 1500 ms on, read R33b 3).
const SURFACE_HOP_INTERVAL: Duration = Duration::from_millis(1500);

/// The hop's rise: actor +0xc0, the jump strength, times 3.0 ([0x640e24],
/// read R33b 3), in units a tick. That +0xc0 is the 1.65 the jump scales
/// by 1.35 (`eq_client_assets::falls`) is inferred (checklist 6.483c).
const SURFACE_HOP_RISE: f32 = 1.65 * 3.0;

/// The hop's push along the heading, in units a tick (0x489c83(0.5), read
/// R33b 3).
const SURFACE_HOP_PUSH: f32 = 0.5;

/// Seconds in one program tick: velocities a tick to units a second.
const PROGRAM_TICK_SECONDS: f32 = 0.05;

/// Whether the point the program's hop test samples is dry: ahead of the
/// origin along the heading by the origin's height above the soles, one
/// unit below the origin (0x48a026, read R33b 3). Dry is no mapped water
/// or lava there.
fn surface_hop_ground(
    world: &eq_client_core::movement::CollisionWorld,
    feet: Vec3,
    feet_offset: f32,
    facing: Vec3,
) -> bool {
    let origin = feet + Vec3::Y * feet_offset;
    world
        .liquid_at(origin + facing * feet_offset - Vec3::Y)
        .is_none()
}

/// A swim stroke along `direction`, pitched by the character's look pitch,
/// and whether it is a forward stroke looking up (the shoreline boost's
/// cue). The program keeps the full horizontal input and adds sin(pitch) x
/// speed upward (0x4bfe0f, read R39 C); here the stroke is one unit long
/// so the session's three-axis swim budget holds it, never faster than the
/// program on any axis (inferred, recording checklist 6.390).
fn swim_stroke(
    direction: Vec3,
    mode: MovementMode,
    keys: (&KeyMap, &ButtonInput<KeyCode>, &[Act]),
    view: (&OrbitCamera, Option<&MouseLook>),
    autorun: bool,
) -> (Vec3, bool) {
    match stroke_pitch(direction, mode, keys, view, autorun) {
        Some((pitch, forward_up)) => (
            (direction * pitch.cos() + Vec3::Y * pitch.sin()).normalize_or_zero(),
            forward_up,
        ),
        None => (direction, false),
    }
}

/// The look pitch a swim stroke along `direction` takes, signed for a
/// backing stroke, and whether it is a forward stroke looking up; None for
/// no vertical input: a strafe, no longitudinal input, or a level look.
/// The program's vertical input is the forward speed (signed, so backing
/// reverses it) times sin(pitch) (0x4bfe0f, read R39 C).
fn stroke_pitch(
    direction: Vec3,
    mode: MovementMode,
    (map, keys, scripted): (&KeyMap, &ButtonInput<KeyCode>, &[Act]),
    (camera, look): (&OrbitCamera, Option<&MouseLook>),
    autorun: bool,
) -> Option<(f32, bool)> {
    let keys = sample_keys(keys, map);
    let held = map.holding(&keys, scripted);
    let camera_forward = held.held(Act::CameraForward);
    let camera_back = held.held(Act::CameraBack);
    let longitudinal = mode == MovementMode::Backward
        || held.held(Act::Forward) != held.held(Act::Back)
        || autorun
        || camera_forward != camera_back
        || look.is_some_and(|look| look.held && look.left);
    // The character's look pitch, which the look keys move in every view
    // and the mouse only in first person; a chase view's mouse look and
    // camera keys move only the camera (reads R13 d, R33, R39 A).
    let pitch = camera.look_pitch();
    if pitch == 0.0
        || !longitudinal
        || matches!(mode, MovementMode::Strafe(_))
        || direction == Vec3::ZERO
    {
        return None;
    }
    let backing = mode == MovementMode::Backward || camera_back && !camera_forward;
    let pitch = if backing { -pitch } else { pitch };
    Some((pitch, !backing && pitch > 0.0))
}

/// Both owners use the ordinary calibrated wet input, including the
/// existing walking/ducking share of a strafe. Turning changes the input
/// axes, not this rate or the frame clock.
fn wet_stroke_rate(
    swim: eq_client_core::movement::SwimCalibration,
    mode: MovementMode,
    speed: f32,
    walking: bool,
    strafe_speed: Option<f32>,
) -> f32 {
    match mode {
        MovementMode::Backward => swim.backward,
        MovementMode::Strafe(_) => {
            swim.strafe * (speed / strafe_speed.unwrap_or(speed).max(f32::EPSILON))
        }
        _ if walking => swim.walk,
        _ => swim.forward,
    }
}

/// The mouse's look and aim, and the spell names a root is read by.
type Pointing<'w> = (
    Option<Res<'w, MouseLook>>,
    Option<Res<'w, MouseAim>>,
    Option<Res<'w, crate::spellbook::SpellNames>>,
);

/// The input system's optional settings: the movement sync choice, the
/// session last told to wait, and the lifts a rider can be carried by.
type InputExtras<'w, 's> = (
    Option<Res<'w, crate::options::MovementSync>>,
    Local<'s, Option<u64>>,
    Option<Res<'w, crate::doors::LiftReach>>,
    Option<Res<'w, crate::combat::CombatState>>,
    Option<Res<'w, crate::confirm::Asked>>,
    Local<'s, melee::InputTrace>,
);

/// A script run that fails can no longer steer, so the autorun latch goes
/// with the keys it held, and the character stops rather than running on
/// unattended. It comes off even when the player latched it themselves,
/// before or during the run. A run the player stops, or one that completes,
/// leaves the latch as it is. This acts once, when a run's status first
/// reads Failed: the status is copied every frame while the finished run
/// stays loaded, and a latch the player sets again afterwards stays on.
/// This is this client's rule for its scripts; the program has none.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(super) fn stop_autorun_after_failed_script(
    status: Option<Res<crate::script::RunStatus>>,
    mut seen: Local<Option<(std::sync::Arc<()>, crate::script::Phase)>>,
    mut controls: ResMut<Controls>,
) {
    let Some(status) = status else {
        return;
    };
    let phase = status.phase();
    if seen
        .as_ref()
        .is_some_and(|(run, seen)| std::sync::Arc::ptr_eq(run, status.run()) && *seen == phase)
    {
        return;
    }
    *seen = Some((status.run().clone(), phase));
    if phase == crate::script::Phase::Failed {
        controls.choices.autorun = false;
    }
}

/// Produces at most one in-flight proposal; renderer stalls never accumulate distance.
#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
#[expect(
    clippy::match_same_arms,
    reason = "each RoF2 arm stays its own until a read of its program replaces it (6.489)"
)]
pub(super) fn input(
    keys: crate::keys::Keys,
    time: Option<Res<Time>>,
    navigation: Res<super::navigation::NavigationKeys>,
    online: Res<online::OnlineState>,
    collision: Res<Collision>,
    outbox: ResMut<crate::outbox::Outbox>,
    options: Res<crate::options::OptionsState>,
    (movement_sync, mut told_wait, lifts, combat, asked, mut input_trace): InputExtras,
    mut controls: ResMut<Controls>,
    players: Query<(&PlayerBody, &Transform), With<Player>>,
    cameras: Query<(&OrbitCamera, Has<crate::camera::FreeCamera>)>,
    (settings, messages, mut chat, hud): (
        Res<crate::ViewerSettings>,
        Res<crate::hud::messages::Messages>,
        ResMut<crate::chat::ChatState>,
        Option<Res<crate::hud::HudState>>,
    ),
    (look, aim, spells): Pointing,
) {
    let trace_melee = options.options.qol.on(Fix::MeleePositioning);
    controls.melee.begin_frame();
    let (sequence, elapsed, gap) = input_trace.entered(controls.now());
    trace!(target: "eq_client_render::motion::melee", input_sequence = sequence,
        input_elapsed_seconds = elapsed, input_gap_seconds = ?gap,
        option_enabled = trace_melee,
        attack_requested = combat
            .as_deref()
            .is_some_and(|combat| combat.requested_in(online.world().session_id())),
        input_owned = keys.focused(), pending_sample = controls.sample.pending.is_some(),
        ground_active = controls.ground.active(), script_active = keys.script_active(),
        "Melee positioning input entry");
    let client = settings.0.installed_client;
    // The program's speed-modifier routine ends following once a root
    // stops the player (R6, 0x411076); a server's move does not.
    if let Some(following) = controls.following.as_ref()
        && spells.as_deref().is_some_and(|spells| {
            crate::speed::rooted(
                online.world(),
                spells,
                crate::speed::ignores_roots(&options.options.qol, online.world()),
            )
        })
    {
        chat.history.push(crate::chat::system_line(follow::ended(
            follow::End::Stopped,
            following.name(),
            &messages,
        )));
        controls.following = None;
    }
    if chat.follow_asked.take().is_some() {
        let can_move = controls.granted.speed.is_some_and(|speed| speed > 0.0);
        match follow::start(online.world(), can_move, &messages) {
            Ok(following) => {
                follow::started(&following, &messages, &mut chat);
                controls.choices.autorun = false;
                controls.following = Some(following);
            }
            Err(Some(said)) => chat.history.push(crate::chat::system_line(said)),
            Err(None) => (),
        }
    }
    if controls
        .following
        .as_ref()
        .is_some_and(|following| !following.here(online.world()))
    {
        controls.following = None;
    }
    match frame::entry(frame::EntryFacts::of(
        online.world(),
        online.enabled,
        controls.pad.is_some(),
    )) {
        // HP control skips the whole movement/report pass (0x4ac9xx), even
        // swimming, turning or passive reports; stun/feign departures do not
        // bypass it. Keep the received calibration for ordinary wake recovery.
        frame::Entry::Unconscious => {
            controls.following = None;
            controls.reset(None);
            if let Some(grant) = online.world().motion() {
                controls.grant(grant, online.world().generation().root());
            }
            controls.sample.held = Some(Held::Gate);
            return;
        }
        // An arrival aboard holds the player until the session places them
        // (read R36 §3): no frames run in the program meanwhile.
        frame::Entry::Withdrawn => {
            if trace_melee {
                melee::held("world_or_arrival_unavailable");
            }
            controls.following = None;
            *told_wait = None;
            controls.reset(None);
            controls.sample.held = Some(Held::Withdrawn);
            return;
        }
        // The pad floor step precedes ordinary input/cadence gates and uses
        // the unmodified collision world, even with no voluntary input.
        frame::Entry::Pad => {
            if trace_melee {
                melee::held("pad_motion");
            }
            if let (Some(world), Ok((body, _))) = (collision.0.as_ref(), players.single()) {
                controls.prepare_pad(world, body.feet_offset);
                controls.submit_pad(&outbox, online.world());
            }
            if let Some(notice) = controls.take_pad_notice() {
                chat.history.push(crate::chat::system_line(notice));
            }
            controls.sample.held = Some(Held::Waiting);
            return;
        }
        frame::Entry::Open => (),
    }
    if let Some(fall) = controls.pad_landing.take()
        && let (Some(world), Ok((body, _)), Some(player)) = (
            collision.0.as_ref(),
            players.single(),
            online.world().player(),
        )
    {
        let feet = Vec3::from_array(eq_client_core::render_position(player.position))
            - Vec3::Y * body.feet_offset;
        controls.vertical.unreported = observe_landing(
            fall,
            client,
            world,
            feet,
            online.world(),
            &outbox,
            &options.options.qol,
            &messages,
            &mut chat,
        );
    }
    let detached = cameras.single().is_ok_and(|(_, free)| free);
    let session_id = online.world().session_id();
    controls.sample.pending = controls
        .sample
        .pending
        .filter(|pending| Some(pending.session_id) == session_id);
    let wanted = eq_client_core::movement::offered_options(&options.options.qol, online.world());
    let Some(movement) = movement_sync
        .as_ref()
        .map_or(Some(wanted), |sync| sync.usable(session_id, wanted))
    else {
        if trace_melee {
            melee::held("movement_policy_pending");
        }
        // Say why once for this wait, including when the queue keeps retrying.
        if *told_wait != session_id {
            chat.history.push(crate::chat::system_line(
                "Movement paused while your movement settings are applied.",
            ));
            *told_wait = session_id;
        }
        controls.pause_prediction();
        controls.turn.mouse_heading = None;
        controls.sample.held = Some(Held::Gate);
        return;
    };
    *told_wait = None;
    controls.choose_movement(movement);
    let flying = controls.choices.movement_options.fly;
    let stunned = controls.observe_stun(online.world());
    if detached {
        controls.choices.autorun = false;
        controls.sample.taps = TapBuffer::default();
        controls.vertical.jump = None;
        controls.turn.facing = None;
    }
    if controls.granted.speed.is_none() && controls.vertical.airborne.is_none() {
        if trace_melee {
            melee::held("movement_grant_unavailable");
        }
        controls.turn.restore_key_facing |= controls.turn.key_facing.take().is_some();
        controls.turn.mouse_heading = None;
        controls.sample.held = Some(Held::Withdrawn);
        return;
    }
    let native_focused = keys.focused();
    let frame::Keys {
        focused,
        melee: melee_available,
    } = frame::keys(frame::KeysFacts {
        native: native_focused,
        script_walk: keys.script_walk_available(),
        automatic: keys.automatic_input_available(),
        detached,
        stunned,
        granted: controls.granted.speed.is_some(),
    });
    let melee_requested = trace_melee
        && combat
            .as_deref()
            .is_some_and(|combat| combat.requested_in(session_id));
    let melee_enabled = melee_requested
        && [
            Capability::GameplayDepartures,
            Capability::Moving,
            Capability::Combat,
        ]
        .into_iter()
        .all(|capability| online.world().can(capability));
    // Where the program holds a lying player still (read R19 c), the keys
    // neither move nor turn them, nor jump; mouse look turns them in the
    // chase views only.
    let posture_facts = frame::PostureFacts::of(
        online.world(),
        controls.choices.posture,
        controls.choices.posture_changes,
    );
    let posture = posture_facts.posture;
    let frame::Posture {
        standing,
        lying,
        ducked: moves_ducked,
        changed: posture_changed,
        may_latch,
    } = frame::posture(posture_facts);
    let first_person = cameras
        .single()
        .is_ok_and(|(camera, _)| camera.is_first_person());
    if lying {
        controls.turn.facing = None;
    }
    let scripted = keys.scripted();
    let offered_facing = keys.scripted_facing();
    let offered_guidance = focused.then(|| keys.scripted_guidance()).flatten();
    // Following owns the heading, so a mouse turn meanwhile is not kept for
    // the sample after it ends.
    let steering = frame::steering(frame::SteeringFacts {
        focused,
        lying,
        first_person,
        script_faces: offered_facing.is_some(),
        script_guides: offered_guidance.is_some(),
        script_turns: scripted.contains(&Act::TurnLeft) || scripted.contains(&Act::TurnRight),
        look_held: look.as_ref().is_some_and(|look| look.held),
        following: controls.following.is_some(),
        aim_interrupted: aim.as_ref().is_some_and(|aim| aim.interrupted),
    });
    let scripted_facing = offered_facing.filter(|_| steering.script_facing);
    let script_guidance = offered_guidance.filter(|_| steering.script_guidance);
    let mouse_allowed = steering.mouse;
    let heading_snapshots = online.world().generation().supports_heading_snapshots();
    let mouse_aim = aim
        .as_ref()
        .and_then(|aim| aim.horizontal)
        .filter(|_| mouse_allowed);
    controls.turn.mouse_heading = frame::mouse_heading(frame::MouseHeadingFacts {
        snapshots: heading_snapshots,
        allowed: mouse_allowed,
        aim: aim.as_ref().and_then(|aim| aim.heading),
        kept: controls.turn.mouse_heading,
        player: online
            .world()
            .player()
            .map(|player| player.position.heading),
    });
    controls.turn.mouse_turn = frame::mouse_turn(
        controls.turn.mouse_turn,
        mouse_aim.filter(|_| !heading_snapshots),
        MOUSE_WIRE_RATE * MAX_CYCLE,
    );
    if focused && keys.pressed(Act::Walk) && controls.granted.walk_speed.is_some() {
        controls.choices.walking = !controls.choices.walking;
    }
    // Every change of the player's posture, theirs or the server's, turns
    // autorun off (read R19, 0x483556). Autorun pressed while sitting never
    // stands them (read R19c): the latch is dropped the same frame, so
    // nothing runs then or after they stand. A lying player's latch may stay
    // set and moves nothing while they lie (read R19 c); the stand clears it.
    // Titanium moves a ducking player ducked (read R23): its can-move test
    // passes them and its autorun key is gated only on can-act (reads R19 c,
    // R19c), so autorun pressed while ducked runs them ducked, and the duck
    // itself, a posture change, still ends it. Mac also moves ducked
    // (0x53f337, read 2026-11-24); neither generation stands here.
    // A lone standing the session reports at zone entry is the posture the
    // player enters with, not a change (read R24): the world counts only a
    // known posture changing, or a first one other than standing. Where the
    // program's entry stand changes the posture, the session reports the
    // posture before it and then the stand, so the count moves even when
    // both land between two frames, and autorun ends as the program's latch
    // clear does (R19).
    // A zone change resets the controls, and autorun with them
    // ([`Controls::reset`]): every admission and every zoning goes through
    // the online reset. Titanium's zone setup clears the latch on every
    // zone-in, whatever the posture (read R26), which that reset matches.
    // The Mac-era program is unread, and the same reset applies there as
    // before. Whether a movement key still held sets its bit again after the
    // clear is unread; held keys go on as before (inferred, 6.460). A known
    // posture becoming unknown also counts as a change here.
    controls.choices.posture_changes = posture_facts.changes;
    controls.choices.posture = posture;
    controls.choices.autorun = frame::autorun(
        controls.choices.autorun,
        frame::AutorunFacts {
            focused,
            toggled: keys.pressed(Act::Autorun),
            stepped: keys.pressed(Act::Forward) || keys.pressed(Act::Back),
            posture_changed,
            may_latch,
        },
    );
    let now = controls.now();
    controls.restore_surface_trial();
    controls.settle(now);
    controls.melee.observe(
        online.world(),
        trace_melee,
        combat
            .as_deref()
            .filter(|combat| combat.requested_in(session_id))
            .map(crate::combat::CombatState::positioning_intent),
        now,
    );
    let locked_camera = controls.melee.camera_locked(online.world(), now);
    if locked_camera && !look.as_ref().is_some_and(|look| look.held && look.left) {
        controls.turn.mouse_heading = None;
        controls.turn.mouse_turn = 0.;
    }
    let frame::Water {
        enabled: water_enabled,
        keeps_shoreline,
    } = frame::water(frame::WaterFacts {
        read: match client {
            InstalledClient::Titanium => true,
            // RoF2's water is not read yet.
            InstalledClient::EqMac | InstalledClient::Rof2 => false,
        },
        flying,
        offered: online.world().can(Capability::Swimming),
        focused,
        stunned: controls.choices.stun_active,
    });
    if !keeps_shoreline {
        controls.water.shoreline.reset();
    }
    // The player's own moves meet lava as the Titanium program's do and
    // swim it (R49-26; Adam's "always enter lava, as original"): held keys,
    // a script's held keys and strokes, autorun, and the falls they make.
    // Following and a script's route keep this client's guard against it,
    // a labelled safety, not the program's rule (review K1).
    // A body already in lava keeps swimming it whatever moves it, so a
    // follow or route started there carries it out instead of dropping it
    // through the lava onto its floor; the guard only keeps them from going
    // in (review L2). The view shares the world's geometry and obstacles,
    // so taking it costs a few reference counts (review L1).
    let in_lava = collision
        .0
        .as_ref()
        .zip(online.world().player())
        .is_some_and(|(world, player)| {
            // The origin, where the program reads deep liquid (R40).
            let origin = Vec3::from_array(eq_client_core::render_position(player.position));
            world.liquid_at(origin) == Some(eq_client_core::movement::Liquid::Lava)
        });
    let own_world = frame::own_moves(in_lava, controls.following.is_some(), keys.script_routing())
        .then(|| collision.0.as_ref().and_then(CollisionWorld::own_moves))
        .flatten();
    let moving_world = own_world.as_ref().or(collision.0.as_ref());
    let swimming = water_enabled
        && moving_world
            .zip(players.single().ok())
            .zip(online.world().player())
            .is_some_and(|((world, (body, _)), player)| {
                let origin = Vec3::from_array(eq_client_core::render_position(player.position));
                world.in_swimmable_water(origin - Vec3::Y * body.feet_offset, body.height)
            });
    if controls
        .vertical
        .headroom
        .observe(online.world(), online.placement_revision(), swimming)
    {
        controls.vertical.headroom_retry = false;
        controls.vertical.headroom_refused = false;
    }
    if let (Some(world), Ok((body, _))) = (collision.0.as_ref(), players.single()) {
        match controls.vertical.headroom.drive(
            client,
            online.world(),
            world,
            body,
            crate::posture::on_mount(online.world(), spells.as_deref()),
            &outbox,
            now,
            None,
            None,
        ) {
            Ok(true) => {
                controls.sample.held = Some(Held::Waiting);
                return;
            }
            Err(reason) => {
                controls.send_failed(reason);
                controls.sample.held = Some(Held::Refused);
                return;
            }
            Ok(false) => {
                controls.vertical.headroom_retry &=
                    controls.vertical.headroom.recovering(online.world());
            }
        }
    } else {
        controls.vertical.headroom.clear();
    }
    let shoreline_active = controls.water.shoreline.active();
    if swimming || shoreline_active {
        controls.vertical.jump = None;
        controls.vertical.crouch = None;
    }
    // Held until the next sample; jumps rise and fall like falls, so only
    // where the session takes both, and no sooner after the last than the
    // installed client allows. A rooted player's jump is refused where the
    // generation's program refuses it (read R22 c): the press is dropped.
    // Nor does a seated player or a looter jump, and nothing stands them for
    // it: the jump waits on the can-move flag, which only standing and
    // ducking pass (read R19 c; the Mac-era client inferred, 6.600).
    match frame::jump(frame::JumpFacts {
        focused,
        pressed: keys.pressed(Act::Jump),
        flying,
        swimming,
        shoreline: shoreline_active,
        stunned: online.world().is_stunned(),
        lying,
        posture,
        only_standing_or_ducking: online
            .world()
            .generation()
            .jump_gate()
            .only_standing_or_ducking,
        rooted: controls.granted.speed == Some(0.0),
        root_jumps: online.world().generation().root().jumps,
        airborne: controls.vertical.airborne.is_some(),
        crouching: controls.vertical.crouch.is_some(),
        offered: online.world().can(Capability::Jumping),
        too_soon: jump_too_soon(client, controls.vertical.last_jump, now),
        too_tired: too_tired_to_jump(
            online.world().vitals().endurance,
            hud.as_ref()
                .and_then(|hud| hud.resource_estimate)
                .map(|(_, endurance)| endurance),
        ),
    }) {
        frame::Jump::None => {}
        frame::Jump::TooSoon => debug!("Jump refused: too soon after the last"),
        frame::Jump::TooTired => chat.history.push(crate::chat::system_line(
            messages.said_text(TOO_TIRED_TO_JUMP, "You are too tired to jump."),
        )),
        frame::Jump::Launch => controls.vertical.jump = Some(now),
    }
    // A completed wind-up hands the jump to the normal launch path. That
    // path makes one tested stand decision; a refused stand does not cancel
    // the jump or cause a second posture attempt.
    if let Some(Crouch::Until(due)) = controls.vertical.crouch.filter(|crouch| match crouch {
        Crouch::Until(due) => now >= *due,
        Crouch::Over => false,
    }) {
        controls.vertical.crouch = None;
        controls.vertical.jump = (!detached).then_some(due);
        controls.vertical.crouch = Some(Crouch::Over);
    }
    let map = &*keys.map;
    let mut keyboard = navigation.sample(&keys.input);
    if !native_focused {
        keyboard.reset_all();
    }
    // The turn keys ramp up from the frame one is first held, and start
    // over when the way changes or both are let go.
    let turn_keys = frame::turn_keys(frame::TurnKeysFacts {
        focused,
        lying,
        camera_locked: locked_camera,
        look_held: look.as_deref().is_some_and(|look| look.held),
    });
    let turning = if turn_keys.read {
        let held = |act| scripted.contains(&act) || map.held(&keyboard, act);
        f32::from(held(Act::TurnLeft)) - f32::from(held(Act::TurnRight))
    } else {
        0.0
    };
    let cap = turn_cap(online.world().player().map_or(0, |player| player.race));
    controls.observe_turn(turning, now, cap, turn_keys.turns);
    // Poll actual held input before the worker/sample gates. Position remains
    // on its ordinary path; facing consumes only frames with a held turn.
    let mut movement_keys = map.movement_keys();
    if flying {
        movement_keys.extend(
            [Act::Jump, Act::Duck]
                .into_iter()
                .flat_map(|act| map.keys(act)),
        );
    }
    controls
        .sample
        .taps
        .observe(&keyboard, &movement_keys, focused, now);
    // Decide ownership before native ground can retain an idle frame. Observe
    // buffered taps without consuming them or giving them a physical duration.
    let ownership_keys = controls.sample.taps.sample(&keyboard);
    let orbit_side = if focused {
        melee::side(map, &ownership_keys, scripted)
    } else {
        0.
    };
    let break_lock = frame::breaks_hold(
        controls.choices.autorun,
        focused,
        melee::breaks(map, &ownership_keys, scripted)
            || look.as_ref().is_some_and(|look| look.held && look.left),
    );
    if break_lock {
        controls.melee.release("forward_or_back");
    }
    let orbit_active = controls.melee.active();
    let look_held = look.as_ref().is_some_and(|look| look.held);
    let manual = frame::manual(frame::ManualFacts {
        broke_hold: break_lock,
        script_active: keys.script_active(),
        script_orbit_keys: keys.script_orbit_keys(),
        orbiting: orbit_active,
        focused,
        requested: crate::keys::movement::requested(
            map,
            &ownership_keys,
            scripted,
            !locked_camera && look_held,
        ),
        stance_key: [Act::Jump, Act::Duck]
            .into_iter()
            .any(|act| map.holding(&ownership_keys, scripted).held(act)),
        free_camera: !locked_camera,
        look_held,
        aiming: mouse_aim.is_some_and(|yaw| yaw != 0.),
        mouse_turning: controls.turn.mouse_turn != 0.,
        heading_off: controls.turn.mouse_heading.is_some_and(|heading| {
            online
                .world()
                .player()
                .is_some_and(|player| arc(player.position.heading, heading) != 0.)
        }),
        released_turn: controls.turn.released_turn != 0.,
        walk_pressed: keys.pressed(Act::Walk),
        script_faces: scripted_facing.is_some(),
    });
    let casting_holds = online.world().casting().holds_actions();
    let question_open = asked
        .as_deref()
        .is_some_and(|asked| asked.question().is_some() || asked.has_pending_answer());
    // While orbit owns lateral input, a paused cast or modal question must not
    // replay that same input as manual strafe through the ordinary controller.
    let orbit_input_paused =
        frame::orbit_input_paused(orbit_active, manual, casting_holds || question_open);
    let melee_context = frame::MeleeContextFacts {
        enabled: melee_enabled,
        rooted: controls.granted.speed == Some(0.),
        state: frame::MeleeStateFacts {
            standing,
            stunned,
            flying,
            swimming,
            camping: online.world().camp().is_some(),
            casting: casting_holds,
            asked: question_open,
            jumping: controls.vertical.jump.is_some(),
            crouching: controls.vertical.crouch.is_some(),
            riding: controls.carrier.riding.is_some(),
            boating: controls.carrier.boat.is_some() || controls.carrier.visual_boat.is_some(),
            airborne: controls
                .vertical
                .airborne
                .as_ref()
                .is_some_and(|airborne| airborne.velocity() != 0. || airborne.peak().is_some()),
        },
    };
    let context_holds = frame::melee_context_holds(melee_context);
    let melee_turn = frame::melee_turn(
        manual,
        melee_available,
        controls.following.is_some(),
        melee_context,
    );
    match melee_turn {
        frame::MeleeTurn::Yields => {
            controls.melee.yield_input(now);
            controls.melee.suspend("input_owner");
        }
        frame::MeleeTurn::Held => controls.melee.suspend("context"),
        frame::MeleeTurn::Free => controls.melee.resume(now),
    }
    let melee_free = melee_turn == frame::MeleeTurn::Free;
    let orbit_eligible = orbit_active && melee_free && controls.melee.ready(now);
    let observed_side = if focused {
        melee::side(map, &keyboard, scripted)
    } else {
        0.
    };
    controls
        .melee
        .observe_orbit(observed_side, now, orbit_eligible);
    let melee_waiting = orbit_active
        && melee_free
        && controls.melee.ready(now)
        && !controls.melee.native_idle(online.world(), orbit_side, now);

    let guidance = script_guidance
        .as_ref()
        .map(|(goal, run)| (*goal, key_turn::Source::Script(run.clone())))
        .or_else(|| {
            if manual || context_holds || !focused || controls.following.is_some() {
                return None;
            }
            let player = online.world().player()?;
            let (body, _) = players.single().ok()?;
            let goal_body = melee::Body {
                position: player.position,
                height: body.height,
                offset: body.feet_offset,
                seconds: controls.next_span(now),
                speeds: (
                    controls.granted.speed.unwrap_or(0.),
                    controls
                        .granted
                        .walk_speed
                        .or(controls.granted.speed)
                        .unwrap_or(0.),
                ),
                walking: controls.choices.walking,
            };
            let goal = controls.melee.facing_goal(
                online.world(),
                &goal_body,
                controls.melee_input(orbit_side),
                now,
            )?;
            Some((
                goal,
                key_turn::Source::Melee {
                    admission: online.world().session_id()?,
                    attack: combat
                        .as_deref()
                        .map_or(0, crate::combat::CombatState::positioning_intent),
                    choice: online.world().next_target_request(),
                },
            ))
        });
    let frame_turns = match online.world().generation() {
        eq_client_core::GameDialect::Titanium => time.is_some(),
        eq_client_core::GameDialect::EqMac | eq_client_core::GameDialect::Rof2 => false,
    };
    #[cfg(test)]
    let frame_turns = frame_turns && !controls.test.suppress_key_facing;
    let mut guided_script_turn = false;
    if let (true, Some(player), Ok((_, drawn)), Ok((camera, _))) = (
        frame_turns || guidance.is_some(),
        online.world().player(),
        players.single(),
        cameras.single(),
    ) {
        let mut physical = keyboard.clone();
        physical.clear();
        let intent = controls.intent(
            &physical,
            map,
            scripted,
            focused,
            (camera.yaw, player.position.heading),
            look.as_deref(),
        );
        let owner = frame::TurnOwnerFacts {
            focused,
            stunned: controls.choices.stun_active,
            placed: moving_world.is_some(),
            following: controls.following.is_some(),
            mouse_heads: controls.turn.mouse_heading.is_some(),
        };
        let own = frame::owns_key_turn(frame::KeyTurnFacts {
            owner,
            lying,
            melee_faces: controls.melee.owns_facing(),
            script_faces: scripted_facing.is_some(),
            free: intent.preserve_facing || intent.direction == Vec3::ZERO,
        });
        if let Some((goal, source)) = guidance.as_ref().filter(|_| frame::follows_guidance(owner)) {
            let carrier = controls.carrier.visual_boat.and_then(|frame| {
                online
                    .world()
                    .carriers()
                    .latest(frame.sample.spawn_id)
                    .filter(|report| report.sample().incarnation == frame.sample.incarnation)
                    .map(|report| boats::DisplayFrame {
                        sample: report.sample(),
                        pose: report.pose(now),
                    })
            });
            let restoring = controls.turn.restore_key_facing;
            if controls
                .turn
                .key_facing
                .as_ref()
                .is_none_or(|facing| facing.source.as_ref() != Some(source))
            {
                controls.yield_key_facing(*drawn);
                let forward = drawn.rotation * Vec3::Z;
                let heading = if std::mem::take(&mut controls.turn.restore_key_facing) {
                    controls
                        .carrier
                        .boat
                        .and_then(|riding| riding.carried(online.world().carriers(), now))
                        .map_or(player.position.heading, |riding| riding.position.heading)
                } else {
                    eq_client_core::world_heading(forward.x.atan2(forward.z))
                };
                controls.turn.key_facing = Some(key_turn::Facing::new(heading, now, carrier));
            }
            let facing = controls
                .turn
                .key_facing
                .as_mut()
                .expect("guidance facing owner");
            facing.source = Some(source.clone());
            facing.carry(carrier);
            facing.guide(
                now,
                if restoring {
                    Duration::ZERO
                } else {
                    time.as_deref().map_or(Duration::ZERO, Time::delta)
                },
                *goal,
                cap,
            );
            guided_script_turn = matches!(source, key_turn::Source::Script(_));
            controls.turn.facing = None;
            controls.turn.released_turn = 0.;
        } else if own {
            if controls
                .turn
                .key_facing
                .as_ref()
                .is_some_and(|facing| facing.source.is_some())
            {
                controls.yield_key_facing(*drawn);
                controls.turn.released_turn = 0.;
            }
            let carrier = controls.carrier.visual_boat.and_then(|frame| {
                online
                    .world()
                    .carriers()
                    .latest(frame.sample.spawn_id)
                    .filter(|report| report.sample().incarnation == frame.sample.incarnation)
                    .map(|report| boats::DisplayFrame {
                        sample: report.sample(),
                        pose: report.pose(now),
                    })
            });
            let accepted_heading = controls
                .carrier
                .boat
                .and_then(|riding| riding.carried(online.world().carriers(), now))
                .map_or(player.position.heading, |riding| riding.position.heading);
            if controls.turn.key_facing.is_none() && intent.turn != 0. {
                let forward = drawn.rotation * Vec3::Z;
                let heading = if std::mem::take(&mut controls.turn.restore_key_facing) {
                    accepted_heading
                } else {
                    eq_client_core::world_heading(forward.x.atan2(forward.z))
                };
                controls.turn.key_facing = Some(key_turn::Facing::new(heading, now, carrier));
            }
            let turn = controls
                .turn
                .turn_held
                .filter(|_| intent.turn != 0.)
                .map(|(_, since)| (intent.turn, since));
            let remaining = if let Some(facing) = controls.turn.key_facing.as_mut() {
                facing.carry(carrier);
                facing.observe(
                    now,
                    time.as_deref().map_or(Duration::ZERO, Time::delta),
                    turn,
                    cap,
                );
                if turn.is_none() {
                    // A final ordinary sample reports the actual held-facing
                    // remainder, excluding the key-up frame's old inclusive step.
                    Some(arc(accepted_heading, facing.heading))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(remaining) = remaining {
                controls.turn.released_turn = remaining;
            }
        } else {
            controls.yield_key_facing(*drawn);
        }
    }
    if focused
        && !controls.choices.stun_active
        && (swimming || shoreline_active)
        && let (Some(player), Ok((camera, _))) = (online.world().player(), cameras.single())
    {
        let heading = controls
            .turn
            .mouse_heading
            .or(scripted_facing)
            .or(controls.turn.facing)
            .unwrap_or(player.position.heading);
        let yaw = if controls.turn.mouse_heading.is_some() {
            crate::camera::behind(eq_client_core::render_heading(heading))
        } else {
            camera.yaw
        };
        let intent = controls.intent(
            &keyboard,
            map,
            scripted,
            focused,
            (yaw, heading),
            look.as_deref(),
        );
        let (stroke, forward_up) = swim_stroke(
            intent.direction,
            intent.mode,
            (map, &keyboard, scripted),
            (camera, look.as_deref()),
            controls.choices.autorun,
        );
        controls.water.shoreline.observe(now, stroke, forward_up);
    }
    // Read held intent before the pending/sample gates. This only selects a
    // display clock: it does not consume taps, end `moving`, or send a stop.
    controls.prepare_translation_restore(online.world());
    let release_safe = frame::release_safe(frame::ReleaseFacts {
        drawn: controls.display.visual.is_some(),
        own_step: controls.sample.release_sample,
        focused,
        stunned: controls.choices.stun_active,
        standing,
        flying,
        swimming,
        shoreline: shoreline_active,
        following: controls.following.is_some(),
        melee_driving: controls.melee.driving(),
        script_routing: keys.script_routing(),
        riding: controls.carrier.riding.is_some(),
        boating: controls.carrier.boat.is_some() || controls.carrier.visual_boat.is_some(),
        jumping: controls.vertical.jump.is_some(),
        crouching: controls.vertical.crouch.is_some(),
        script_faces: scripted_facing.is_some(),
        mouse_turns: mouse_aim.is_some_and(|yaw| yaw != 0.0),
        aim_acquired: aim.as_ref().is_some_and(|aim| aim.acquired),
        airborne: controls
            .vertical
            .airborne
            .as_ref()
            .is_some_and(|airborne| airborne.velocity() != 0.0 || airborne.peak().is_some()),
    });
    #[cfg(test)]
    let release_safe = release_safe && !controls.test.suppress_release_catchup;
    let released = frame::released(frame::ReleasedFacts {
        safe: release_safe,
        turning: controls.turn.mouse_turn != 0.0 || controls.turn.released_turn != 0.0,
        idle: online
            .world()
            .player()
            .zip(cameras.single().ok())
            .is_some_and(|(player, (camera, _))| {
                let intent = controls.intent(
                    &keyboard,
                    map,
                    scripted,
                    focused,
                    (camera.yaw, player.position.heading),
                    look.as_deref(),
                );
                intent.direction == Vec3::ZERO && intent.turn == 0.0
            }),
        ordinary_ground: moving_world
            .zip(players.single().ok())
            .zip(online.world().player())
            .is_some_and(|((world, (body, _)), player)| {
                let feet = Vec3::from_array(eq_client_core::render_position(player.position))
                    - Vec3::Y * body.feet_offset;
                frame::ordinary_ground(world.liquid_contact(feet, body.height))
            }),
    });
    if let Some(visual) = controls.display.visual.as_mut() {
        visual.release_translation(released);
    }
    let held_surface = map.holding(&keyboard, scripted);
    let surface_input = frame::surface_input(frame::SurfaceKeysFacts {
        autorun: controls.choices.autorun,
        mouse_run: look.as_ref().is_some_and(|look| look.held && look.left),
        travel: [
            Act::Forward,
            Act::Back,
            Act::StrafeLeft,
            Act::StrafeRight,
            Act::CameraForward,
            Act::CameraBack,
            Act::CameraLeft,
            Act::CameraRight,
        ]
        .into_iter()
        .any(|act| held_surface.held(act)),
        jump: held_surface.held(Act::Jump),
        duck: held_surface.held(Act::Duck),
    });
    if !frame::surface_continues(frame::SurfaceRunFacts {
        water: water_enabled,
        focused,
        standing,
        stunned: controls.choices.stun_active,
        input: surface_input,
    }) {
        controls.water.surface.pause();
    }
    if let (Some(time), Some(world), Some(player), Ok((body, _)), Ok((camera, _))) = (
        time.as_deref(),
        moving_world,
        online.world().player(),
        players.single(),
        cameras.single(),
    ) {
        let feet = Vec3::from_array(eq_client_core::render_position(player.position))
            - Vec3::Y * body.feet_offset;
        if frame::out_of_swim(world.liquid_contact(feet, body.height)) {
            controls.water.floor_swim.invalidate_reset();
        }
        let mut physical = keyboard.clone();
        physical.clear();
        let facing = controls
            .turn
            .mouse_heading
            .or(controls.turn.key_facing.as_ref().map(|f| f.heading))
            .or(controls.turn.facing)
            .or(controls.water.floor_swim.heading())
            .unwrap_or(player.position.heading);
        let yaw = controls.turn.mouse_heading.map_or(camera.yaw, |heading| {
            crate::camera::behind(eq_client_core::render_heading(heading))
        });
        let intent = controls.intent(
            &physical,
            map,
            scripted,
            focused,
            (yaw, facing),
            look.as_deref(),
        );
        let pitch = stroke_pitch(
            intent.direction,
            intent.mode,
            (map, &physical, scripted),
            (camera, look.as_deref()),
            controls.choices.autorun,
        )
        .map_or(0.0, |(pitch, _)| pitch);
        let held = map.holding(&physical, scripted);
        let placement_blocked = controls.sample.placement.holds(
            online.server_placement(),
            player.position,
            world,
            body,
            &mut chat,
            now,
        );
        let at_line = online
            .regions
            .zone_line_at(eq_client_core::render_position(player.position))
            .is_some();
        if swimming && !at_line {
            controls.sample.boundary.observe(None);
        }
        let between_frame_tap = movement_keys
            .iter()
            .any(|key| keyboard.just_pressed(*key) && !keyboard.pressed(*key));
        // Losing keyboard ownership stops new input. The established wet
        // controller still observes idle frames and the body's passive sink.
        let passive = frame::passive_swim(frame::PassiveSwimFacts {
            detached,
            stunned,
            granted: controls.granted.speed.is_some(),
            active: controls.water.floor_swim.active(),
            idle: intent.direction == Vec3::ZERO && intent.turn == 0.,
        });
        let eligible = frame::swim_frame(frame::SwimFrameFacts {
            read: match online.world().generation() {
                eq_client_core::GameDialect::Titanium => true,
                eq_client_core::GameDialect::EqMac | eq_client_core::GameDialect::Rof2 => false,
            },
            focused,
            passive,
            tapped_between: between_frame_tap,
            at_line,
            jumping: controls.vertical.jump.is_some(),
            crouching: controls.vertical.crouch.is_some(),
            supported: frame_swim::supports(&controls, &intent, facing, pitch),
            standing,
            swimming,
            flying,
            placement_blocked,
            pad: controls.pad.is_some(),
            riding: controls.carrier.riding.is_some(),
            boating: controls.carrier.boat.is_some() || controls.carrier.visual_boat.is_some(),
            stunned: controls.choices.stun_active,
            shoreline: shoreline_active,
            straddling: controls
                .granted
                .straddle
                .is_some_and(|(_, latest)| controls.speeds() != latest),
            following: controls.following.is_some(),
            script_routing: keys.script_routing(),
            // A scripted face uses the achieved, rate-limited heading above.
            // Keep replaying those frames from the established wet state.
            script_faces: scripted_facing.is_some()
                && !(controls.water.floor_swim.active() && guided_script_turn),
            jump_key: held.held(Act::Jump),
            duck_key: held.held(Act::Duck),
            water_jump: controls.water.water_jump.is_some(),
            surface_hop: controls.water.surface_hop_applied.is_some(),
            ground_frame: controls.ground.current.is_some(),
            fly_option: controls.choices.movement_options.fly,
        });
        #[cfg(test)]
        let eligible = eligible && !controls.test.suppress_floor_swim;
        if frame_swim::input(
            &mut controls,
            frame_swim::Context {
                world,
                online: &online,
                outbox: &outbox,
                now,
                delta: time.delta(),
                height: body.height,
                offset: body.feet_offset,
                eligible,
                facing,
                pitch,
                body_pitch: camera.look_pitch(),
            },
            intent,
        ) {
            return;
        }
    } else if controls.water.floor_swim.active() || controls.water.floor_swim.pending() {
        controls.water.floor_swim.unavailable(now);
        if controls.water.floor_swim.pending() {
            return;
        }
    }
    // A completed-frame producer runs before the legacy future-endpoint gates.
    // Its input sample deliberately excludes the tap buffer and press-only
    // edges: no duration is invented for a tap absent from an observed frame.
    if let (Ok((body, drawn)), Ok((camera, _)), Some(world), Some(player)) = (
        players.single(),
        cameras.single(),
        moving_world,
        online.world().player(),
    ) {
        let mut physical = keyboard.clone();
        physical.clear();
        let heading = controls
            .ground
            .current
            .map_or(player.position.heading, |frame| frame.facing);
        let heading = controls
            .turn
            .mouse_heading
            .or_else(|| {
                controls
                    .turn
                    .key_facing
                    .as_ref()
                    .map(|facing| facing.heading)
            })
            .or(controls.turn.facing)
            .unwrap_or(heading);
        let yaw = controls.turn.mouse_heading.map_or(camera.yaw, |heading| {
            crate::camera::behind(eq_client_core::render_heading(heading))
        });
        let intent = controls.intent(
            &physical,
            map,
            scripted,
            focused && !orbit_input_paused,
            (yaw, heading),
            look.as_deref(),
        );
        let eligible = frame::ground_frame(frame::GroundFrameFacts {
            melee_waiting,
            timed: time.is_some(),
            read: client.owns_ground_frames()
                && match online.world().generation() {
                    eq_client_core::GameDialect::Titanium => true,
                    eq_client_core::GameDialect::EqMac | eq_client_core::GameDialect::Rof2 => false,
                },
            focused,
            standing,
            lying,
            flying,
            swimming,
            shoreline: shoreline_active,
            stunned: controls.choices.stun_active,
            straddling: controls.granted.straddle.is_some(),
            following: controls.following.is_some(),
            script_routing: keys.script_routing(),
            script_keys: !scripted.is_empty(),
            script_faces: scripted_facing.is_some(),
            unreported: controls.vertical.unreported.is_some(),
            jumping: controls.vertical.jump.is_some(),
            crouching: controls.vertical.crouch.is_some(),
            pad: controls.pad.is_some(),
            riding: controls.carrier.riding.is_some(),
            boating: controls.carrier.boat.is_some()
                || controls.carrier.boat_pending.is_some()
                || controls.carrier.visual_boat.is_some(),
            airborne: controls
                .vertical
                .airborne
                .as_ref()
                .is_some_and(|airborne| airborne.velocity() != 0. || airborne.peak().is_some()),
            normal_speed: controls.choices.movement_options.run_speed_multiplier
                == eq_client_core::movement::RunSpeedMultiplier::NORMAL,
        });
        #[cfg(test)]
        let eligible = eligible && !controls.test.suppress_ground;
        let first_span = time
            .as_deref()
            .map_or(Duration::ZERO, Time::delta)
            .min(now.saturating_duration_since(controls.sample.last_accepted));
        let mouse_heading = controls.turn.mouse_heading;
        let feet = controls
            .ground
            .current
            .map_or(drawn.translation - Vec3::Y * body.feet_offset, |frame| {
                frame.motion.feet()
            });
        let raised = raised_walk(world, feet, body.height, posture);
        let physics = walking(
            physics(client, online.world().zone_gravity()),
            client,
            body,
            player.race,
            (raised, false),
        );
        let walking_world = carrier_walking_world(world, client, body.feet_offset, false, false);
        if ground::input(
            &mut controls,
            ground::Context {
                client,
                online: &online,
                world: walking_world.as_ref().unwrap_or(world),
                body,
                drawn,
                outbox: &outbox,
                now,
                first_span,
                physics,
                eligible,
                mouse_heading,
                headroom: ground::Headroom::new(
                    client,
                    online.world(),
                    body,
                    crate::posture::on_mount(online.world(), spells.as_deref()),
                    raised,
                ),
            },
            intent,
        ) {
            if trace_melee {
                melee::held(if melee_waiting {
                    "native_ground_handoff"
                } else if manual {
                    "native_ground_manual"
                } else {
                    "native_ground"
                });
            }
            controls.water.swim_owner.invalidate_reset("ground_owner");
            controls.water.floor_swim.invalidate_reset();
            return;
        }
    }
    if controls.sample.pending.is_some() {
        if trace_melee {
            melee::held("pending_sample");
        }
        if controls.liquid_basis(session_id, now) == LiquidBasis::Unconfirmed {
            controls.pause_prediction();
        }
        controls.sample.held = Some(Held::Waiting);
        return;
    }
    let elapsed = now.duration_since(controls.sample.last_accepted);
    if elapsed < START_CYCLE_DURATION {
        if trace_melee {
            melee::held("sample_gate");
        }
        controls.sample.held = Some(Held::Gate);
        return;
    }
    // A landing's damage goes before the next sample; a queue with no room
    // for it has none for the sample either.
    if let Some(cost) = controls.vertical.unreported.take() {
        controls.vertical.unreported =
            report_fall(&outbox, online.world(), &options.options.qol, cost);
        if controls.vertical.unreported.is_some() {
            if trace_melee {
                melee::held("fall_report_pending");
            }
            controls.pause_prediction();
            controls.sample.held = Some(Held::Gate);
            return;
        }
    }
    let (Ok((body, drawn)), Ok((camera, _)), Some(world), Some(accepted)) = (
        players.single(),
        cameras.single(),
        moving_world,
        online.world().player(),
    ) else {
        if trace_melee {
            melee::held("body_or_collision_unavailable");
        }
        controls.sample.held = Some(Held::NoBody);
        return;
    };
    // Only the shape changes while ducked. Keep the existing liquid probes,
    // feet offset and body component unchanged, including the standing shape.
    let ducked_world = (posture == Some(eq_client_core::PostureState::Ducking)).then(|| {
        world
            .clone()
            .with_collision_height(crate::posture::movement_height(
                client,
                online.world(),
                body,
                posture,
            ))
    });
    let world = ducked_world.as_ref().unwrap_or(world);
    let placement_blocked = match client {
        InstalledClient::Titanium => true,
        // Titanium's, inferred for RoF2 (6.489).
        InstalledClient::Rof2 => true,
        InstalledClient::EqMac => false,
    } && !flying
        && controls.vertical.airborne.is_some()
        && controls.sample.placement.holds(
            online.server_placement(),
            accepted.position,
            world,
            body,
            &mut chat,
            now,
        );
    if placement_blocked && controls.granted.speed.is_none() {
        // A fall grant still needs the geometry guard. Readiness reports
        // the withdrawn movement grant before the placement hold.
        controls.vertical.jump = None;
        controls.sample.held = Some(Held::Withdrawn);
        return;
    }
    let carried = frame::follows_carriers(placement_blocked, flying, swimming);
    let boat = if carried {
        controls
            .carrier
            .boat
            .and_then(|riding| riding.carried(online.world().carriers(), now))
    } else {
        None
    };
    if boat.is_none() {
        controls.carrier.boat = None;
    }
    let linked = boat.map(|riding| riding.sample.spawn_id);
    let carried_position = boat.map_or(accepted.position, |riding| riding.position);
    let origin = Vec3::from_array(eq_client_core::render_position(carried_position));
    let feet = origin - Vec3::Y * body.feet_offset;
    // The lift the last sample stood on has carried the feet by its own rise
    // since, however long the frame took, as the program's floor sweep
    // stands its rider on it each frame; one that sank leaves them to fall
    // at once (read R1).
    let ride = if carried {
        ride(
            lifts.as_deref(),
            online.world().doors(),
            controls.carrier.riding.map(|(door, at, _)| (door, at)),
            now,
        )
    } else {
        Ride::default()
    };
    let (origin, feet) = (origin + Vec3::Y * ride.rise, feet + Vec3::Y * ride.rise);
    let surface_world = if frame::walks_on_liquid(
        carried,
        options.options.qol.on(Fix::JesusMode),
        online.world().can(Capability::GameplayDepartures),
    ) {
        world.with_liquid_support(feet, body.height)
    } else {
        None
    };
    let world = surface_world.as_ref().unwrap_or(world);
    // A door that moved into the body, such as a lift landing around a
    // player beside it, does not hold them in (recording checklist 6.439).
    let released_world = if frame::releases_doors(placement_blocked, flying) {
        world.releasing_overlapped_doors(feet, body.height)
    } else {
        None
    };
    let world = released_world.as_ref().unwrap_or(world);
    if !placement_blocked && let Some(player) = online.world().player() {
        let position = player.position;
        let boundary = online
            .regions
            .zone_line_at(eq_client_core::render_position(position));
        if let Some(destination) = controls.sample.boundary.observe(boundary) {
            if let Err(reason) = outbox.post(online.world(), |stamp| {
                ClientCommand::Zoning(stamp.on(ZoningCommand::CrossLine {
                    destination,
                    position,
                }))
            }) {
                controls.send_failed(reason);
                controls.sample.held = Some(Held::Refused);
            } else {
                controls.wait_for(session_id, now, PendingKind::Crossing);
                controls.sample.held = Some(Held::Gate);
            }
            return;
        }
    }
    let current_heading = carried_position.heading;
    let wet = controls.water.wet;
    controls
        .water
        .swim_owner
        .observe_state(accepted.position, wet);
    controls.water.swim_owner.physical_frame(swimming);
    // The clock runs from the previous sample's request stamp (which is
    // never after its answer came), so each sample covers the time since
    // the last one, its round trip included, and never more than the time
    // between the two stamps; a fresh start covers at most a tenth of a
    // second.
    let since_sent = controls.sample.last_sent.map_or(elapsed, |sent| {
        now.saturating_duration_since(sent).max(elapsed)
    });
    let span = if swimming {
        controls
            .water
            .swim_owner
            .span(now, controls.span(since_sent))
    } else {
        controls.span(since_sent)
    };
    let mouse_limit = MOUSE_WIRE_RATE * span;
    let mouse_step = controls.turn.mouse_turn.clamp(-mouse_limit, mouse_limit);
    let mouse_snapshot = controls
        .turn
        .mouse_heading
        .filter(|heading| arc(current_heading, *heading) != 0.0);
    let mouse_steering = mouse_aim.is_some() || mouse_snapshot.is_some();
    // The ground integrator suppresses new lateral acceleration during
    // active yaw. A completed turn may still await its position sample.
    let active_mouse_yaw =
        mouse_step != 0.0 || heading_snapshots && mouse_aim.is_some_and(|yaw| yaw != 0.0);
    let mut heading_update = if mouse_snapshot.is_some() {
        HeadingUpdate::Snapshot
    } else {
        HeadingUpdate::Rate
    };
    let steered_heading = mouse_snapshot.unwrap_or_else(|| {
        if mouse_step == 0.0 {
            current_heading
        } else {
            (current_heading + mouse_step).rem_euclid(512.0)
        }
    });
    if mouse_snapshot.is_none() {
        controls.turn.mouse_heading = None;
    }
    // Guidance already advanced the normal per-frame turn owner. Sampling
    // consumes its achieved facing, never the desired waypoint heading.
    if mouse_steering {
        controls.turn.facing = None;
    }
    let shown = controls
        .turn
        .key_facing
        .as_ref()
        .map(|facing| facing.heading)
        .or(controls.turn.facing)
        .unwrap_or(steered_heading);
    let yaw = if mouse_steering {
        crate::camera::behind(eq_client_core::render_heading(steered_heading))
    } else {
        camera.yaw
    };
    let sampled = controls.sample.taps.take(&keyboard);
    let mut intent = controls.intent(
        &sampled,
        map,
        scripted,
        focused && !orbit_input_paused,
        (yaw, shown),
        look.as_deref(),
    );
    // Following turns and goes by itself until a movement key moves the
    // player; it then ends, and the keys move them this sample. A stun
    // holds the player where they are, and following goes on after it.
    let follow_turn = frame::follow_turn(
        controls.following.is_some(),
        stunned,
        focused && follow::moves(map, &sampled, scripted),
    );
    let follow_step = if follow_turn == frame::FollowTurn::Idle {
        None
    } else {
        let speeds = (
            controls.granted.speed.unwrap_or(0.0),
            controls
                .granted
                .walk_speed
                .or(controls.granted.speed)
                .unwrap_or(0.0),
        );
        let bodies = follow::Bodies {
            own: accepted.position,
            own_height: body.feet_offset,
            speeds,
        };
        // Only an absolute heading on the wire takes the program's turn; a
        // paced one turns no faster than the turn keys.
        let turn_limit = (!heading_snapshots).then_some(TURN_RATE * span);
        let result = if follow_turn == frame::FollowTurn::Ends {
            Err(follow::End::Stopped)
        } else {
            controls
                .following
                .as_mut()
                .map_or(Err(follow::End::Stopped), |following| {
                    following.step(online.world(), &bodies, (span, turn_limit, now))
                })
        };
        match result {
            Ok(step) => {
                let radians = eq_client_core::render_heading(step.heading);
                let ahead = Vec3::new(radians.sin(), 0.0, radians.cos());
                let (mode, speed) = match (step.run, controls.granted.walk_speed) {
                    (false, Some(walk)) => (MovementMode::Walk, walk),
                    _ => (MovementMode::Forward, controls.granted.speed.unwrap_or(0.0)),
                };
                intent = MotionInput {
                    mode,
                    speed,
                    direction: if step.forward { ahead } else { Vec3::ZERO },
                    turn: 0.0,
                    preserve_facing: true,
                    diagonal: None,
                };
                if heading_snapshots {
                    heading_update = HeadingUpdate::Snapshot;
                }
                Some(step)
            }
            Err(end) => {
                if let Some(following) = controls.following.take() {
                    chat.history.push(crate::chat::system_line(follow::ended(
                        end,
                        following.name(),
                        &messages,
                    )));
                }
                // The program's end leaves the player running.
                controls.choices.walking = false;
                None
            }
        }
    };
    let steering = match frame::melee_steering(frame::MeleeSteeringFacts {
        on: melee_enabled && controls.melee.active(),
        manual,
        available: melee_available,
        following: controls.following.is_some(),
        state: frame::MeleeStateFacts {
            standing,
            stunned,
            flying,
            swimming,
            camping: online.world().camp().is_some(),
            casting: online.world().casting().holds_actions(),
            asked: asked
                .as_deref()
                .is_some_and(|asked| asked.question().is_some() || asked.has_pending_answer()),
            jumping: controls.vertical.jump.is_some(),
            crouching: controls.vertical.crouch.is_some(),
            riding: controls.carrier.riding.is_some(),
            boating: controls.carrier.boat.is_some() || controls.carrier.visual_boat.is_some(),
            airborne: controls
                .vertical
                .airborne
                .as_ref()
                .is_some_and(|airborne| airborne.velocity() != 0. || airborne.peak().is_some()),
        },
        placement_blocked,
        refused: controls.sample.refused.is_some(),
    }) {
        frame::MeleeSteering::Off => {
            if trace_melee {
                trace!(target: "eq_client_render::motion::melee", reason = "attack_or_provider_unavailable", forward = false,
                attack_requested = combat.as_deref().is_some_and(|combat| combat.requested_in(session_id)),
                moving = online.world().can(Capability::Moving), combat = online.world().can(Capability::Combat),
                departures = online.world().can(Capability::GameplayDepartures), "Melee positioning held");
            }
            None
        }
        frame::MeleeSteering::Yields => {
            trace!(target: "eq_client_render::motion::melee", reason = "input_owner", forward = false,
            manual, focused, input_owned = keys.focused(), detached, stunned, following = controls.following.is_some(),
            movement = follow::moves(map, &sampled, scripted), autorun = controls.choices.autorun,
            rmb = look.as_ref().is_some_and(|look| look.held), mouse_snapshot = mouse_snapshot.is_some(),
            mouse_yaw = active_mouse_yaw, released_turn = controls.turn.released_turn,
            scripted_facing = scripted_facing.is_some(), script = keys.script_active(), walk_toggle = keys.pressed(Act::Walk),
            stance_key = [Act::Jump, Act::Duck].into_iter().any(|act| map.holding(&sampled, scripted).held(act)),
            "Melee positioning held");
            controls.melee.yield_input(now);
            None
        }
        frame::MeleeSteering::Held => {
            trace!(target: "eq_client_render::motion::melee", reason = "context", forward = false,
            standing, stunned, flying, swimming, placement_blocked, refused = controls.sample.refused.is_some(),
            camp = online.world().camp().is_some(), casting = online.world().casting().holds_actions(),
            question = asked.as_deref().is_some_and(|asked| asked.question().is_some() || asked.has_pending_answer()),
            rider = controls.carrier.riding.is_some(), boat = controls.carrier.boat.is_some(), display_boat = controls.carrier.visual_boat.is_some(),
            jump = controls.vertical.jump.is_some(), crouch = controls.vertical.crouch.is_some(),
            airborne_velocity = ?controls.vertical.airborne.as_ref().map(AirborneController::velocity),
            airborne_peak = ?controls.vertical.airborne.as_ref().and_then(AirborneController::peak),
            "Melee positioning held");
            controls.melee.suspend("context");
            None
        }
        frame::MeleeSteering::Steers => {
            let body = melee::Body {
                position: accepted.position,
                height: body.height,
                offset: body.feet_offset,
                seconds: span,
                speeds: (
                    controls.granted.speed.unwrap_or(0.),
                    controls
                        .granted
                        .walk_speed
                        .or(controls.granted.speed)
                        .unwrap_or(0.),
                ),
                walking: controls.choices.walking,
            };
            #[cfg(test)]
            {
                controls.test.melee.decisions += 1;
            }
            let orbit_input = melee::OrbitInput {
                observed_seconds: Some(controls.melee.orbit_seconds(now, span)),
                side: orbit_side,
                strafe: if controls.choices.walking {
                    controls
                        .granted
                        .strafe_walk_speed
                        .or(controls.granted.strafe_speed)
                } else {
                    controls.granted.strafe_speed
                }
                .unwrap_or(0.)
                .min(controls.granted.speed.unwrap_or(0.).max(0.)),
                walking: controls.choices.walking,
                turn_budget: Some(
                    if [
                        Act::StrafeLeft,
                        Act::StrafeRight,
                        Act::CameraLeft,
                        Act::CameraRight,
                    ]
                    .into_iter()
                    .any(|act| map.holding(&ownership_keys, scripted).held(act))
                    {
                        TURN_RATE.min(cap * TURN_STEP) * span
                    } else {
                        controls.turn.turn_held.map_or(0., |(_, since)| {
                            let held = now.saturating_duration_since(since).as_secs_f32()
                                + 1. / TURN_STEPS_PER_SECOND;
                            ramped_turn(held - span, held, cap).min(TURN_RATE * span)
                        })
                    },
                ),
            };
            let turn_budget = controls
                .turn
                .key_facing
                .as_ref()
                .filter(|facing| matches!(facing.source, Some(key_turn::Source::Melee { .. })))
                .map_or(0., |facing| {
                    arc(accepted.position.heading, facing.heading).abs()
                });
            controls.melee.steer(
                online.world(),
                world,
                &online.regions,
                &body,
                melee::OrbitInput {
                    turn_budget: Some(
                        orbit_input
                            .turn_budget
                            .unwrap_or(turn_budget)
                            .min(turn_budget),
                    ),
                    ..orbit_input
                },
                now,
            )
        }
    };
    let melee_orbit = steering
        .as_ref()
        .and_then(|steering| steering.orbit.as_ref());
    let melee_step = steering.as_ref().map(|steering| steering.follow);
    if let Some(step) = melee_step {
        let achieved = controls
            .turn
            .key_facing
            .as_ref()
            .filter(|facing| matches!(facing.source, Some(key_turn::Source::Melee { .. })))
            .map_or(step.heading, |facing| facing.heading);
        let radians = eq_client_core::render_heading(achieved);
        intent = MotionInput {
            mode: if !step.run && controls.granted.walk_speed.is_some() {
                MovementMode::Walk
            } else {
                MovementMode::Forward
            },
            speed: if step.run {
                controls.granted.speed
            } else {
                controls.granted.walk_speed.or(controls.granted.speed)
            }
            .unwrap_or(0.),
            direction: if step.forward {
                Vec3::new(radians.sin(), 0., radians.cos())
            } else {
                Vec3::ZERO
            },
            turn: 0.,
            preserve_facing: true,
            diagonal: None,
        };
        if heading_snapshots {
            heading_update = HeadingUpdate::Snapshot;
        }
    }
    if let Some(orbit) = melee_orbit {
        intent = MotionInput {
            mode: orbit.motion.mode,
            speed: orbit.motion.speed,
            direction: orbit.motion.direction,
            turn: 0.,
            preserve_facing: true,
            diagonal: None,
        };
    }
    let follow_step = follow_step.or(melee_step);
    let follow_heading = follow_step.map(|step| step.heading);
    if follow_heading.is_some()
        && !controls
            .turn
            .key_facing
            .as_ref()
            .is_some_and(|facing| matches!(facing.source, Some(key_turn::Source::Melee { .. })))
        && let Ok((_, drawn)) = players.single()
    {
        controls.yield_key_facing(*drawn);
    }
    if placement_blocked {
        // Keep the turn inputs and ordinary sample timing. Translation,
        // jumps and gravity cannot start from the suspect received XYZ.
        intent.direction = Vec3::ZERO;
        intent.diagonal = None;
        controls.vertical.jump = None;
    }
    // A sitting player stands to move only where Allow Auto-Stand is on; off,
    // the program does not move them (0x4a1d74), so they stay put.
    if !options.options.allow_auto_stand
        && online
            .world()
            .player()
            .and_then(|player| online.world().posture(player.spawn_id))
            == Some(eq_client_core::PostureState::Sitting)
    {
        intent.direction = Vec3::ZERO;
        intent.diagonal = None;
    }
    if lying {
        intent.direction = Vec3::ZERO;
        intent.diagonal = None;
        intent.turn = 0.0;
        controls.vertical.jump = None;
    }
    // Ducking halves a strafe (the Titanium speeds read; the R5 audit's S1).
    // Where the generation moves a ducking player ducked, the session's grant
    // already carries the ducked speeds, the strafe halved on the selected
    // base and a diagonal's sideways rates as standing (reads R23, R28 and
    // R28b),
    // so it isn't halved again here. Elsewhere the session stands them to move,
    // and the step it stands them on is halved as before.
    if matches!(intent.mode, MovementMode::Strafe(_))
        && !online.world().generation().ducking().moves_ducked
        && online
            .world()
            .player()
            .and_then(|player| online.world().posture(player.spawn_id))
            == Some(eq_client_core::PostureState::Ducking)
    {
        intent.speed *= 0.5;
    }
    let MotionInput {
        mode,
        mut speed,
        mut direction,
        mut turn,
        mut preserve_facing,
        diagonal,
    } = intent;
    #[cfg(test)]
    {
        controls.test.sampling.motion_intent =
            Some((mode, direction, speed, turn, preserve_facing));
    }
    let surface_before_wet = controls.water.wet;
    let surface_before_airborne = controls.vertical.airborne.clone();
    let surface_before_hop = controls.water.surface_hop;
    let surface_before_hop_applied = controls.water.surface_hop_applied;
    let surface_before_water_jump = controls.water.water_jump;
    let mut surface_plan = None;
    let surface_eligible = frame::surface_eligible(frame::SurfaceFacts {
        water: water_enabled,
        focused,
        standing,
        input: surface_input,
        stunned,
        placement_blocked,
        flying,
        travelling: matches!(
            mode,
            MovementMode::Forward
                | MovementMode::Backward
                | MovementMode::Walk
                | MovementMode::Strafe(_)
        ) && direction != Vec3::ZERO,
        following: follow_step.is_some() || controls.following.is_some(),
        script_routing: keys.script_routing(),
        jumping: controls.vertical.jump.is_some(),
        crouching: controls.vertical.crouch.is_some(),
        boating: controls.carrier.boat.is_some() || controls.carrier.visual_boat.is_some(),
        riding: controls.carrier.riding.is_some(),
        shoreline: controls.water.shoreline.active(),
        water_jump_recent: controls
            .water
            .water_jump
            .is_some_and(|at| now.saturating_duration_since(at) < WATER_JUMP),
        hop_recent: controls
            .water
            .surface_hop_applied
            .is_some_and(|at| now.saturating_duration_since(at) < SURFACE_HOP_INTERVAL),
        normal_speed: controls.choices.movement_options.run_speed_multiplier
            == eq_client_core::movement::RunSpeedMultiplier::NORMAL,
        walks_on_water: options.options.qol.on(Fix::JesusMode)
            && online.world().can(Capability::GameplayDepartures),
    });
    #[cfg(test)]
    let surface_eligible = surface_eligible && !controls.test.suppress_surface;
    if surface_eligible && let Some(swim) = controls.granted.swim {
        let radians = eq_client_core::render_heading(current_heading);
        let ahead = Vec3::new(radians.sin(), 0., radians.cos());
        let pitch = stroke_pitch(
            direction,
            mode,
            (map, &sampled, scripted),
            (camera, look.as_deref()),
            controls.choices.autorun,
        )
        .map_or(0., |(pitch, _)| pitch);
        if swimming && pitch > 0. && surface_hop_ground(world, feet, body.feet_offset, ahead) {
            controls
                .water
                .surface
                .declined(eq_client_core::movement::SurfaceDecline::Contact);
        } else {
            let rate = wet_stroke_rate(
                swim,
                mode,
                speed,
                controls.choices.walking,
                controls.granted.strafe_speed,
            );
            let flat = Vec2::new(direction.x, direction.z).normalize_or_zero() * rate;
            let seed = controls.water.wet;
            let mut ordinary_seed = seed;
            ordinary_seed.clamp(swim.caps());
            // Take the actual snapshot as is. If ordinary ownership still
            // owes its next-stroke clamp, let that unchanged path do it.
            let set = swim.set_for(world.wet_kind(feet, body.height));
            let trial = if controls.water.surface.prior().is_none() && ordinary_seed != seed {
                Err(eq_client_core::movement::SurfaceDecline::Context)
            } else {
                eq_client_core::movement::SurfaceClock::plan(
                    controls.water.surface.prior(),
                    world,
                    feet,
                    seed,
                    eq_client_core::movement::SurfaceStroke {
                        set,
                        input: eq_client_core::movement::water::WetInput {
                            horizontal: [flat.x, flat.y],
                            vertical: rate * pitch.sin(),
                            jump: false,
                        },
                        seconds: span,
                        height: body.height,
                    },
                )
            };
            match trial {
                Ok(plan) => {
                    if plan.active {
                        controls.water.surface_rollback = Some(SurfaceRollback {
                            wet: surface_before_wet,
                            airborne: surface_before_airborne.clone(),
                            hop: surface_before_hop,
                            hop_applied: controls.water.surface_hop_applied,
                            water_jump: surface_before_water_jump,
                        });
                    }
                    surface_plan = Some(plan);
                }
                Err(reason) => {
                    if reason == eq_client_core::movement::SurfaceDecline::Context {
                        let change = controls.water.surface.prior().map_or(
                            Some("the ordinary velocity still owes its water clamp"),
                            |prior| prior.context_change(world, feet, body.height, set),
                        );
                        debug!(
                            target: "eq_client_render::motion::swim",
                            ?change,
                            "Surface clock declined a stroke for its context"
                        );
                    }
                    controls.water.surface.declined(reason);
                }
            }
        }
    } else {
        controls.water.surface.pause();
    }
    // The program's wet step for this sample, where the grant reads the
    // generation's water: the travel it gives, before collision.
    let mut wet_travel = None;
    let mut swim_capture = None;
    let mut native_wet_input = None;
    if swimming && let Some(swim) = controls.granted.swim {
        // Residual water travel has no facing input of its own. Keep the
        // turn keys' facing when no horizontal stroke was requested.
        preserve_facing |= Vec2::new(direction.x, direction.z) == Vec2::ZERO;
        let caps = swim.caps();
        // The water leaves a strafe as on land, so its input keeps the
        // walking and ducking shares the grant gave the strafe (R28, R33).
        let input = wet_stroke_rate(
            swim,
            mode,
            speed,
            controls.choices.walking,
            controls.granted.strafe_speed,
        );
        let mut horizontal = Vec3::ZERO;
        let mut vertical = 0.0;
        let mut jump = false;
        if controls.choices.stun_active || !(focused || follow_step.is_some()) {
            turn = 0.0;
            controls.water.water_jump = None;
        } else {
            horizontal = Vec3::new(direction.x, 0.0, direction.z).normalize_or_zero() * input;
            if focused {
                if let Some((pitch, _)) = stroke_pitch(
                    direction,
                    mode,
                    (map, &sampled, scripted),
                    (camera, look.as_deref()),
                    controls.choices.autorun,
                ) {
                    vertical = input * pitch.sin();
                }
                // A jump in water pushes up for half a second (read R39 B),
                // before the frame's step (read R41 b).
                let jumping = map.holding(&sampled, scripted).held(Act::Jump);
                jump = controls.water_jump(jumping, now);
            }
        }
        controls.water.wet.clamp(caps);
        // A swimmer stroking with the look up hops toward dry ground just
        // ahead, at most once in 1500 ms: the jump strength times 3 added
        // to the rise and half a unit a tick along the heading, before the
        // frame's step (0x4a1d74 to 0x48a793, read R33b 3). The test runs
        // on the stroke's pitch; the program reads its input record's
        // pitch (+0x2c), taken as the same (inferred, checklist 6.483c).
        if vertical > 0.0 && controls.water.surface_hop.is_none_or(|ready| now >= ready) {
            controls.water.surface_hop = Some(now + SURFACE_HOP_INTERVAL);
            let heading = eq_client_core::render_heading(current_heading);
            let facing = Vec3::new(heading.sin(), 0.0, heading.cos());
            if surface_hop_ground(world, feet, body.feet_offset, facing) {
                controls.water.surface_hop_applied = Some(now);
                let ([x, z], y) = controls.water.wet.units_per_second();
                let push = facing * SURFACE_HOP_PUSH / PROGRAM_TICK_SECONDS;
                let lift = SURFACE_HOP_RISE * controls.granted.jump_factor / PROGRAM_TICK_SECONDS;
                controls.water.wet =
                    eq_client_core::movement::water::WetVelocity::from_units_per_second(
                        [x + push.x, z + push.z],
                        y + lift,
                    );
            }
        }
        let input = eq_client_core::movement::water::WetInput {
            horizontal: [horizontal.x, horizontal.z],
            vertical,
            jump,
        };
        native_wet_input = Some(input);
        // Observe resolved input before the integrator replaces direction
        // with residual travel. Special impulses/entry/surface keep the old path.
        let ordinary = follow_step.is_none()
            && !controls.choices.stun_active
            && controls.water.surface_hop_applied == surface_before_hop_applied
            && controls.granted.straddle.is_none()
            && !controls.choices.movement_options.fly;
        swim_capture = controls.water.swim_owner.begin(
            session_id,
            accepted.position,
            ordinary
                .then(|| owned_swim::observed(mode, horizontal, shown))
                .flatten(),
        );
        // The program steps the wet set only while the origin is in the
        // water and the dry one from the next frame (read R33): the sample
        // ends at the frame whose travel takes the origin out, and the fall
        // that follows carries the velocity it left with.
        // Each frame takes the set of the liquid at the origin, so a body
        // crossing from one kind into another changes set on the next whole
        // frame with its velocity kept (read R49-26).
        let mut travel = Vec3::ZERO;
        let mut left = span;
        while left > 0.0 {
            let piece = left.min(eq_client_core::movement::water::WET_FRAME_SECONDS);
            let kind = world.wet_kind(feet + travel, body.height);
            let set = swim.set_for(kind);
            if let Some(capture) = swim_capture.as_mut() {
                capture.applied(kind, piece);
            }
            controls
                .water
                .swim_owner
                .invalidate_reset("wet_model_advanced");
            controls.water.floor_swim.invalidate_reset();
            let (across, up) = controls.water.wet.advance(set, input, piece);
            travel += Vec3::new(across[0], up, across[1]);
            left -= piece;
            if !world.origin_in_liquid(feet + travel, body.height) {
                break;
            }
        }
        if let Some(step) = follow_step {
            // Stop within one frame of reach, as on land.
            let reach = step.beyond + caps.horizontal / 60.0;
            let flat = Vec3::new(travel.x, 0.0, travel.z);
            if flat.length() > reach {
                travel = flat.normalize_or_zero() * reach + Vec3::Y * travel.y;
            }
        }
        direction = Vec3::new(travel.x, 0.0, travel.z).normalize_or_zero();
        speed = caps.horizontal;
        wet_travel = Some(travel);
    } else if swimming {
        // Titanium backs up in water only by the buffs' modifier (0x4a2bd8;
        // read R13 b), so not at all without one; the grant carries it. A
        // ducking player backs up on the land rule there (R23), which their
        // grant carries too.
        speed = swim_speed(
            controls
                .granted
                .swim_backward_speed
                .filter(|_| mode == MovementMode::Backward)
                .or(controls.granted.speed)
                .unwrap_or(0.0),
        );
        // Focus gates manual strokes; following supplies its own horizontal
        // input, as it does on land. A stun still stops every water stroke.
        if controls.choices.stun_active || !(focused || follow_step.is_some()) {
            direction = Vec3::ZERO;
            turn = 0.0;
        } else if focused {
            direction = swim_stroke(
                direction,
                mode,
                (map, &sampled, scripted),
                (camera, look.as_deref()),
                controls.choices.autorun,
            )
            .0;
            // A jump in water is an up stroke (read R39 B), held within the
            // same three-axis budget as every stroke.
            let jumping = map.holding(&sampled, scripted).held(Act::Jump);
            if controls.water_jump(jumping, now) {
                direction = (direction + Vec3::Y).normalize_or_zero();
            }
        }
    } else {
        controls.water.water_jump = None;
    }
    if let Some(step) = follow_step.filter(|_| wet_travel.is_none() && melee_orbit.is_none()) {
        // Stop within one frame of reach at the selected movement rate.
        // Water selects its ordinary swim rate above, so it shares this
        // limit rather than replacing an already limited land speed.
        let margin = if melee_step.is_some() {
            0.
        } else {
            speed / 60.0
        };
        speed = speed.min((step.beyond + margin) / span.max(f32::EPSILON));
    }
    if melee_step.is_some() {
        speed = speed.min(controls.granted.speed.unwrap_or(0.0).max(0.0));
    }
    // A ducking body, or one with its origin in liquid, is swept at its
    // origin (L = 0, 0x489a32), so only the floor sweep's climb holds; else
    // the walk climbs edges (6.482).
    let raised = raised_walk(world, feet, body.height, posture);
    // The origin is out of the water and the soles still in it.
    let leaving_water = raised && water_enabled && world.in_liquid(feet);
    let physics = walking(
        physics(client, online.world().zone_gravity()),
        client,
        body,
        online.world().player().map_or(0, |player| player.race),
        (raised, leaving_water),
    );
    // A hurt or burdened player jumps at the share of the speed the session
    // grants, as the program launches its jumps (0x4193c5).
    let physics = VerticalPhysics {
        jump_speed: physics.jump_speed * controls.granted.jump_factor,
        ..physics
    };
    // The session's guard counts a grounded climb by the body's own reach a
    // step, where the program's is read; it hears it at each admission and
    // whenever it changes, before any sample that climbs by it.
    if !placement_blocked
        && controls.vertical.airborne.is_some()
        && client.falls().is_some()
        && let Some(session) = online.world().session_id()
        && controls.vertical.climb_sent != Some((session, physics.reach()))
    {
        let per_step = physics.reach();
        if let Err(reason) = outbox.post(online.world(), |stamp| {
            ClientCommand::Motion(stamp.on(MotionCommand::ClimbReach { per_step }))
        }) {
            controls.send_failed(reason);
            controls.sample.held = Some(Held::Refused);
            return;
        }
        controls.vertical.climb_sent = Some((session, per_step));
    }
    // A jump or fall keeps going after the keys are released, and a player
    // who may fall starts to where no ground is under them, as the server
    // can leave them after a move it makes (a `#goto` into the air).
    let airborne = frame::airborne(
        frame::AirborneFacts {
            placement_blocked,
            flying,
            swimming,
            sinking: ride.sinking,
        },
        controls.vertical.airborne.as_ref(),
        world,
        feet,
        physics.ground_tolerance,
    );
    // So does a heading sent that still turns toward the facing.
    // A wet body drifts and sinks with no input (0x4bfe0f, gravity in
    // water: reads R33 and R41 e), until it rests on the bottom.
    let drifting = wet_travel.is_some_and(|travel| {
        travel.length_squared() > 1e-10
            && (Vec2::new(travel.x, travel.z).length_squared() > 1e-8
                || travel.y > 0.0
                || world.support(feet).is_none())
    });
    if frame::idles(frame::IdleFacts {
        moves: direction != Vec3::ZERO,
        turns: turn != 0.0,
        release_turns: controls.turn.released_turn != 0.0,
        moving: controls.sample.moving,
        airborne,
        drifting,
        shoreline: shoreline_active,
        jumping: controls.vertical.jump.is_some(),
        facing_pending: controls.turn.facing.is_some(),
        // Reached is the old test as it stood, so a heading that is no
        // number still counts as pending.
        key_facing_pending: !controls.turn.key_facing.as_ref().is_none_or(|facing| {
            facing.source.is_none() || arc(current_heading, facing.heading).abs() <= f32::EPSILON
        }),
        mouse_turns: mouse_step != 0.0 || mouse_snapshot.is_some(),
        diagonal: diagonal.is_some(),
        follow_turning: follow_heading.is_some_and(|heading| arc(current_heading, heading) != 0.0),
    }) {
        // Preserve idle return at its unchanged origin. Native zero-delta
        // call frequency is unread; it is not a reason to remove this host
        // behavior. A move or jump above never takes this idle branch.
        if !placement_blocked && !flying {
            match controls.vertical.headroom.drive(
                client,
                online.world(),
                world,
                body,
                crate::posture::on_mount(online.world(), spells.as_deref()),
                &outbox,
                now,
                Some(origin),
                Some(headroom::StandingPath {
                    displacement: Vec3::ZERO,
                    seconds: span,
                    diagonal: false,
                    lift: headroom::walking_lift(
                        client,
                        online.world(),
                        body,
                        linked.is_none()
                            && raised_walk(
                                world,
                                feet,
                                body.height,
                                Some(eq_client_core::PostureState::Standing),
                            ),
                    ),
                }),
            ) {
                Ok(true) => {
                    controls.sample.held = Some(Held::Waiting);
                    return;
                }
                Err(reason) => {
                    controls.send_failed(reason);
                    controls.sample.held = Some(Held::Refused);
                    return;
                }
                Ok(false) => (),
            }
        }
        // Even without voluntary input, refresh the ordinary floor sweep's
        // carrier link and submit its world pose through the existing gate.
        if !placement_blocked
            && !flying
            && !swimming
            && let Some((sample, pose)) =
                controls.probe_carrier_floor(world, online.world(), feet, linked, now)
        {
            let position = world_position(origin.to_array(), current_heading);
            let sent = outbox.post(online.world(), |stamp| {
                ClientCommand::Step(
                    Stamp {
                        session_id: stamp.session_id,
                        created: now,
                    }
                    .on(StepCommand::Move(
                        MovementRequest::new(MovementMode::Forward, position)
                            .supported_by(Support::Spawn(sample)),
                    )),
                )
            });
            if let Err(reason) = sent {
                controls.send_failed(reason);
                controls.sample.held = Some(Held::Refused);
                return;
            }
            controls.sample.last_sent = Some(now);
            controls.sample.sent_span = span;
            controls.carrier.boat_pending = Some((
                now,
                Some(boats::Riding {
                    sample,
                    pose,
                    position,
                }),
            ));
            controls.carrier.riding = None;
            controls.sample.held = None;
            controls.wait_for(session_id, now, PendingKind::Move);
            return;
        }
        // A lift rising under a still player stands them on its new floor, as
        // the program's forced floor sweep does (0x4368b3, read R1).
        if !placement_blocked
            && !flying
            && !swimming
            && let Some((door, raised)) = ride.carried.map(|door| (door, feet)).or_else(|| {
                lifts
                    .as_deref()
                    .and_then(|lifts| lift_under(world, lifts, feet))
            })
        {
            let position = world_position(
                (raised + Vec3::Y * body.feet_offset).to_array(),
                current_heading,
            );
            let mut created = now;
            let sent = outbox.post(online.world(), |stamp| {
                created = stamp.created;
                ClientCommand::Step(
                    stamp.on(StepCommand::Move(
                        MovementRequest::new(MovementMode::Forward, position)
                            .supported_by(Support::Door(door)),
                    )),
                )
            });
            if let Err(reason) = sent {
                controls.send_failed(reason);
                controls.sample.held = Some(Held::Refused);
                return;
            }
            controls.sample.last_sent = Some(created);
            controls.sample.sent_span = span;
            controls.carrier.riding = Some((door, created, raised.y + body.feet_offset));
            controls.sample.held = None;
            controls.wait_for(session_id, created, PendingKind::Move);
            return;
        }
        controls.sample.held = Some(if placement_blocked {
            Held::PlacementBlocked
        } else {
            Held::NoSpeed
        });
        return;
    }
    let mut delta = wet_travel.unwrap_or(direction * speed * span);
    let jump = controls.vertical.jump.take().is_some();
    let crouched = controls.vertical.crouch == Some(Crouch::Over);
    if crouched {
        controls.vertical.crouch = None;
    }
    // Where the installed client crouches before a jump from standing still,
    // that jump ducks now and goes once the crouch is over; backing up
    // cancels it. The jump a finished crouch hands on goes as it is. A
    // strafe-only jump counts as moving and goes at once: the read covered
    // the forward input only (inferred, recording checklist 6.417).
    let mut jump = match client.standing_jump_crouch().filter(|_| !crouched) {
        Some(_) if jump && mode == MovementMode::Backward => {
            debug!("Jump cancelled: backing up");
            false
        }
        Some(crouch) if jump && direction == Vec3::ZERO && !airborne => {
            // While a feign is held standing the crouch waits as ever but
            // reports no duck or stand, so the jump keeps the feign (6.600).
            controls.vertical.quiet_crouch = online.world().feign_held();
            if !controls.vertical.quiet_crouch
                && let Err(reason) = post_posture(&outbox, online.world(), Posture::Ducking)
            {
                controls.send_failed(reason);
                controls.sample.held = Some(Held::Refused);
                return;
            }
            controls.vertical.crouch = Some(Crouch::Until(now + crouch));
            controls.sample.held = Some(Held::NoSpeed);
            return;
        }
        _ => jump,
    };
    let previous_airborne = controls.vertical.airborne.clone();
    let mut shore = if !placement_blocked
        && water_enabled
        && focused
        && let Some((grant, sampled)) = controls.granted.speed.zip(controls.sample.last_sent)
    {
        let limit = if controls.sample.moving {
            Duration::from_secs_f32(MAX_CYCLE)
        } else {
            Duration::from_millis(100)
        };
        controls.water.shoreline.plan(
            shoreline::Body {
                world,
                feet,
                height: body.height,
                feet_offset: body.feet_offset,
                heading: current_heading,
                gravity: physics.gravity,
                grant,
            },
            sampled,
            limit,
        )
    } else {
        None
    };
    let launch = frame::launches(
        frame::LaunchFacts {
            jump,
            placement_blocked,
            flying,
            swimming,
            shoreline: shore.is_some(),
        },
        controls.vertical.airborne.as_ref(),
        world,
        feet,
        (physics, body.height),
    );
    let jump_posture = if launch {
        crate::posture::jump_posture(online.world(), &outbox)
    } else {
        JumpPosture::Keep
    };
    // Only an eligible launch can try the stand. A granted stand uses the
    // standing shape now; a refused stand keeps the ducked shape and jump.
    // Passive motion, including a falling body's ineligible jump press,
    // cannot change the shape through this path.
    let jumping_world = (jump_posture == JumpPosture::StandIfDucked)
        .then(|| world.clone().with_collision_height(body.height));
    let world = jumping_world.as_ref().unwrap_or(world);
    let walking_world = carrier_walking_world(world, client, body.feet_offset, flying, swimming);
    let world = walking_world.as_ref().unwrap_or(world);
    // Probe the same pose and walking collision world as the actual step.
    let script_drop_policy = keys.script_drop_policy();
    let script_drop_refusal = frame::script_drop_refusal(
        frame::ScriptDropFacts {
            flying,
            swimming,
            placement_blocked,
            moves: delta.with_y(0.0).length_squared() > 1e-12,
            steers_in_air: physics.steers_in_air,
        },
        previous_airborne.as_ref(),
        script_drop_policy.map(|(_, allowed)| allowed),
        |allowed| {
            crate::script::drops::input(
                world,
                online.world(),
                client,
                previous_airborne.as_ref(),
                crate::script::drops::Probe {
                    feet,
                    delta,
                    seconds: span,
                    height: body.height,
                    jump,
                    physics,
                },
                allowed,
            )
            .map(|_| ())
        },
    );
    let script_drop_blocked = script_drop_refusal.is_some();
    if let Some(((identity, _), reason)) = script_drop_policy.zip(script_drop_refusal) {
        controls.sample.script_drop_refused = Some((std::sync::Arc::clone(identity), now, reason));
    }
    if script_drop_blocked {
        // Keep the ordinary standing sample/authority path, with no authored
        // displacement or alternate shoreline/diagonal proposal this frame.
        delta = Vec3::ZERO;
        direction = Vec3::ZERO;
        speed = 0.0;
        jump = false;
        shore = None;
    }
    let diagonal_heading = mouse_snapshot.unwrap_or(current_heading);
    // A combined input keeps one body heading and both signed component
    // budgets. Run the usual sweep on a copy before selecting that sample.
    // A slide that spends one component on the other or a ledge that needs
    // a Fall sample uses the ordinary cardinal path from the original state.
    // A ducking player the generation moves ducked goes diagonally too, the
    // grant's diagonal rates being the standing ones (read R28).
    let combined = diagonal
        .filter(|_| {
            frame::combines_diagonal(frame::DiagonalFacts {
                drop_blocked: script_drop_blocked,
                standing,
                moves_ducked,
                jump,
                airborne,
                swimming,
                shore: shore.is_some(),
                facing_pending: controls.turn.facing.is_some(),
                // A diagonal's component budgets use the accepted body
                // heading. Keep the existing cardinal path while that
                // rate-limited heading catches the stopped keyboard facing.
                key_facing_behind: controls
                    .turn
                    .key_facing
                    .as_ref()
                    .is_some_and(|facing| arc(current_heading, facing.heading) != 0.),
                mouse_yaw: active_mouse_yaw,
                supported: world.support(feet).is_some(),
            })
        })
        .and_then(|intent| {
            let displacement = intent.velocity * span;
            // A combined proposal may reach an edge the cardinal fallback
            // does not. It must satisfy the same consent before selection.
            if let Some((_, allowed)) = keys.script_drop_policy()
                && crate::script::drops::input(
                    world,
                    online.world(),
                    client,
                    previous_airborne.as_ref(),
                    crate::script::drops::Probe {
                        feet,
                        delta: displacement,
                        seconds: span,
                        height: body.height,
                        jump: false,
                        physics,
                    },
                    allowed,
                )
                .is_err()
            {
                return None;
            }
            let mut trial = previous_airborne.clone();
            let landing = if let Some(controller) = trial.as_mut() {
                let landed = fall_step_with_water(
                    controller,
                    world,
                    physics,
                    client.falls().map(|_| physics.reach()),
                    feet,
                    displacement,
                    span,
                    body.height,
                    false,
                    water_enabled,
                );
                if water_enabled && world.in_swimmable_water(landed, body.height) {
                    return None;
                }
                if controller.velocity() != 0.0
                    || controller.peak().is_some()
                    || controller.take_landing().is_some()
                {
                    return None;
                }
                // Airborne combined momentum is outside this grounded
                // budget. Keep any subsequent Fall inside its normal grant.
                let fall_speed = controls.granted.speed.unwrap_or(0.0)
                    * controls
                        .choices
                        .movement_options
                        .run_speed_multiplier
                        .factor();
                controller.limit_drift(fall_speed);
                landed
            } else {
                world.step(feet, displacement, body.height)
            };
            let resolved = world_position(
                (landing + Vec3::Y * body.feet_offset).to_array(),
                diagonal_heading,
            );
            (world.support(landing).is_some()
                && intent.request.admits_with_heading(
                    carried_position,
                    resolved,
                    heading_update,
                    intent.longitudinal,
                    intent.lateral,
                    span,
                ))
            .then_some((landing, trial, intent.request, displacement))
        });
    let mut poses = pose::Path::default();
    let (mut landing, mut mode, mut jumped) = if placement_blocked {
        (feet, MovementMode::Forward, false)
    } else if let Some(plan) = &shore {
        (plan.feet, MovementMode::Shoreline(plan.trace), false)
    } else if swimming && wet_travel.is_some() {
        let moved = world.wet_step(feet, delta, body.height);
        // A body that couldn't sink keeps its velocity but a fast fall
        // (0x48acef; read R41 c).
        if delta.y < 0.0 {
            controls.water.wet.floor_blocked(feet.y - moved.y);
        }
        (moved, MovementMode::Swim, false)
    } else if swimming {
        (
            world.swim_step(feet, delta, body.height),
            MovementMode::Swim,
            false,
        )
    } else if let Some((landing, trial, request, displacement)) = combined {
        controls.vertical.airborne = trial;
        delta = displacement;
        (landing, MovementMode::GroundedDiagonal(request), false)
    } else {
        match controls.vertical.airborne.as_mut() {
            _ if flying => (world.fly_step(feet, delta, body.height), mode, false),
            Some(airborne) => {
                // Consume only this frame's grounded launch. Its arc may
                // hit a ceiling immediately and have no upward speed left.
                let _ = airborne.take_jump();
                let landing = fall_step_observed(
                    airborne,
                    world,
                    physics,
                    client.falls().map(|_| physics.reach()),
                    feet,
                    delta,
                    span,
                    body.height,
                    jump,
                    water_enabled,
                    Some(&mut poses),
                );
                let falling = airborne.velocity() < 0.0
                    || feet.y - landing.y > eq_client_core::movement::MAX_GROUNDED_STEP;
                let jumped = airborne.take_jump();
                (
                    landing,
                    if falling { MovementMode::Fall } else { mode },
                    jumped,
                )
            }
            None => (world.step(feet, delta, body.height), mode, false),
        }
    };
    let surface_clipped = surface_plan.as_ref().is_some_and(|plan| {
        plan.active
            && (shore.is_some()
                || stop_at_zone_line(
                    &online.regions,
                    origin,
                    plan.feet + Vec3::Y * body.feet_offset,
                ) != plan.feet + Vec3::Y * body.feet_offset)
    });
    if surface_clipped {
        controls.water.surface_rollback = None;
        surface_plan = None;
        controls
            .water
            .surface
            .declined(eq_client_core::movement::SurfaceDecline::Region);
    }
    let mut surface_selected = surface_plan.as_ref().is_some_and(|p| p.active);
    if let Some(plan) = surface_plan.as_ref().filter(|p| p.active) {
        // Both plans were disposable. Keep the ordinary accepted raw state
        // until the exact local result settles this continuation once.
        controls.water.wet = surface_before_wet;
        controls
            .vertical
            .airborne
            .clone_from(&surface_before_airborne);
        controls.water.surface_hop = surface_before_hop;
        if let Some(before) = controls.water.surface_rollback.as_ref() {
            controls.water.surface_hop_applied = before.hop_applied;
        }
        controls.water.water_jump = surface_before_water_jump;
        landing = plan.feet;
        mode = if plan.wet {
            MovementMode::Swim
        } else {
            MovementMode::Fall
        };
        jumped = false;
        delta = landing - feet;
    }
    // Body/floor resolution precedes the strict candidate room test. The
    // swimmer exemption is retained from the old draft pending H1's full
    // Kedge entry/retreat check; it is not a native water rule. Fly and a
    // held server placement also keep their existing paths.
    let refused = frame::probes_headroom(flying, swimming, placement_blocked)
        .then(|| {
            headroom::refused_probe(
                client,
                world,
                (
                    body,
                    crate::posture::stand_height(client, online.world(), body),
                ),
                (feet, landing),
                (
                    posture == Some(eq_client_core::PostureState::Ducking)
                        && jump_posture != JumpPosture::StandIfDucked,
                    crate::posture::on_mount(online.world(), spells.as_deref()),
                ),
                {
                    let stand = crate::posture::stand_height(client, online.world(), body);
                    // Native 0x489a32 leaves a linked boat's probe at the
                    // ordinary origin. Native frames share these exact terms.
                    let lift = headroom::walking_lift(
                        client,
                        online.world(),
                        body,
                        raised && linked.is_none(),
                    );
                    (
                        crate::posture::headroom_probe(client, online.world(), stand),
                        lift,
                        span,
                    )
                },
            )
        })
        .flatten();
    controls.vertical.headroom_refused = refused.is_some();
    controls.vertical.headroom_retry = false;
    let landing = if let Some(refused) = refused {
        trace!(?client, ?posture, session = ?session_id, floor = ?refused.floor,
            ceiling = ?refused.ceiling, stand = refused.stand, room = refused.room,
            origin = ?refused.origin, candidate = ?refused.candidate, "Movement headroom refused");
        controls.vertical.airborne.clone_from(&previous_airborne);
        // A refused endpoint cannot own an unsubmitted surface frame.
        controls.restore_surface_trial();
        controls.water.surface.pause();
        surface_plan = None;
        surface_selected = false;
        poses = pose::Path::default();
        shore = None;
        mode = MovementMode::Forward;
        feet
    } else {
        landing
    };
    // The server charges the jump's endurance; the arc travels in position
    // updates. A refused movement candidate does not cancel an otherwise
    // eligible launch's command or endurance (the accepted jump bridge).
    if jumped
        && let Err(reason) = outbox.post(online.world(), |stamp| {
            ClientCommand::Posture(stamp.on(PostureCommand::Jump {
                posture: jump_posture,
            }))
        })
    {
        controls.vertical.airborne = previous_airborne;
        controls.send_failed(reason);
        controls.sample.held = Some(Held::Refused);
        return;
    }
    if jumped {
        controls.vertical.last_jump = Some(now);
        // The program takes the jump's endurance off at take-off; the
        // server's next report replaces it.
        controls.vertical.endurance_spent = hud
            .as_ref()
            .and_then(|hud| hud.resource_estimate)
            .map(|(_, endurance)| jump_endurance(endurance));
    }
    let tests_duck_step = match client {
        InstalledClient::EqMac => false,
        InstalledClient::Titanium | InstalledClient::Rof2 => true,
    };
    if frame::arms_auto_duck(
        frame::AutoDuckFacts {
            allowed: options.options.allow_auto_duck,
            refused: refused.is_some(),
            jumped,
            moves: Vec3::new(delta.x, 0.0, delta.z) != Vec3::ZERO,
            tests_step: tests_duck_step,
            ducking: posture == Some(eq_client_core::PostureState::Ducking),
        },
        || {
            headroom::duck_step_passes(
                client,
                online.world(),
                world,
                body,
                feet,
                delta,
                span,
                previous_airborne.as_ref(),
                crate::posture::on_mount(online.world(), spells.as_deref()),
            )
        },
    ) {
        let effective_posture = if jump_posture == JumpPosture::StandIfDucked {
            Some(eq_client_core::PostureState::Standing)
        } else {
            posture
        };
        controls.vertical.headroom_retry = controls.vertical.headroom.refused(
            client,
            online.world(),
            effective_posture,
            options.options.allow_auto_stand,
            now,
        );
        if controls.vertical.headroom_retry {
            // The current grant is still standing here. Retain its observed
            // rate envelope before Duck replaces it with half-walk rates.
            // This extends posture queries only; the worker remains the sole
            // authority for every subsequent movement speed and sample.
            let factor = controls
                .choices
                .movement_options
                .run_speed_multiplier
                .factor();
            let grant = online.world().motion().unwrap_or_else(|| controls.speeds());
            let rate = [
                grant.units_per_second.map(|rate| rate * factor),
                grant.walk_units_per_second.map(|rate| rate * factor),
                grant.backward_units_per_second,
                grant.strafe_units_per_second,
                grant.strafe_walk_units_per_second,
                Some(speed),
            ]
            .into_iter()
            .flatten()
            .filter(|rate| rate.is_finite() && *rate >= 0.0)
            .fold(0.0_f32, f32::max);
            controls.vertical.headroom.remember_standing_rate(rate);
        }
    }
    let position = if placement_blocked {
        origin
    } else {
        stop_at_zone_line(
            &online.regions,
            origin,
            landing + Vec3::Y * body.feet_offset,
        )
    };
    if let Some(plan) = shore.as_mut()
        && position.distance_squared(landing + Vec3::Y * body.feet_offset) > 1e-8
    {
        plan.finish();
        mode = MovementMode::Shoreline(plan.trace);
    }
    let entering = !placement_blocked
        && !surface_selected
        && water_enabled
        && !swimming
        && world.in_swimmable_water(position - Vec3::Y * body.feet_offset, body.height);
    // The turn keys turn at their own rate. Camera-relative movement faces
    // its direction unless mouse-look is steering the body. The sent heading
    // follows the facing within the same sample budget as the position.
    let facing = if let Some(orbit) = melee_orbit {
        // Use the bearing of the actual bounded chord. The look-ahead can
        // already face beyond it when the held strafe interval was shorter.
        orbit.heading
    } else if let Some(facing) = controls
        .turn
        .key_facing
        .as_ref()
        .filter(|facing| facing.source.is_some() && !mouse_steering)
    {
        facing.heading
    } else if let Some(heading) = follow_heading {
        heading
    } else if let Some(facing) = controls
        .turn
        .key_facing
        .as_ref()
        .filter(|_| !mouse_steering)
    {
        facing.heading
    } else if matches!(mode, MovementMode::GroundedDiagonal(_)) {
        diagonal_heading
    } else if mouse_steering {
        steered_heading
    } else if Vec2::new(direction.x, direction.z) == Vec2::ZERO || preserve_facing {
        let cap = turn_cap(online.world().player().map_or(0, |player| player.race));
        // The frame a key goes down already turns at the first step.
        let held = controls.turn.turn_held.map_or(0.0, |(_, since)| {
            now.saturating_duration_since(since).as_secs_f32() + 1.0 / TURN_STEPS_PER_SECOND
        });
        (shown + controls.turn.released_turn + turn * ramped_turn(held - span, held, cap))
            .rem_euclid(512.0)
    } else {
        eq_client_core::world_heading(direction.x.atan2(direction.z))
    };
    let guided = controls
        .turn
        .key_facing
        .as_ref()
        .is_some_and(|facing| facing.source.is_some());
    let heading = if frame::heading_snaps(mouse_steering, follow_heading.is_some(), guided) {
        facing
    } else {
        turn_toward(current_heading, facing, TURN_RATE * span)
    };
    trace_proposal(mode, delta, position - origin, heading, facing);
    if melee_step.is_some()
        && let Some(reason) = melee::transition_reason(
            world,
            &online.regions,
            origin,
            position,
            body.height,
            body.feet_offset,
        )
    {
        // This disposable assist proposal sent nothing. Keep ordinary manual
        // crossing, boarding and authoritative corrections on their own path.
        controls.vertical.airborne = previous_airborne;
        controls.melee.suspend(reason);
        melee::held(reason);
        controls.sample.held = Some(Held::NoSpeed);
        return;
    }
    if melee_step.is_some() {
        #[cfg(test)]
        {
            controls.test.melee.proposals += 1;
        }
        trace!(target: "eq_client_render::motion::melee", sample_seconds = span,
            elapsed_since_send = since_sent.as_secs_f64(), granted_run_speed = ?controls.granted.speed,
            selected_speed = speed, requested_horizontal = delta.with_y(0.0).length(),
            resolved_horizontal = (position - origin).with_y(0.0).length(), "Melee positioning proposal");
    }
    trace_contact(world, feet, delta, position - origin, body.height);
    let position_sent = if placement_blocked {
        eq_client_core::WorldPosition {
            heading,
            ..accepted.position
        }
    } else {
        world_position(position.to_array(), heading)
    };
    // The sample names the lift that carried the origin, or the one under
    // the landing; only the one under the landing carries the next pass.
    let (support, under) = request_support(ride, world, lifts.as_deref(), landing);
    let sample_state = frame::SampleStateFacts {
        placement_blocked,
        flying,
        swimming,
        surface: surface_selected,
    };
    let boat_under = if frame::probes_carrier_floor(sample_state) {
        controls.probe_carrier_floor(world, online.world(), landing, linked, now)
    } else {
        None
    };
    // The sample that walks off still removes the carrying motion from its
    // own budget. Only the floor under the landing carries the next pass.
    let boat_sample = boat
        .map(|riding| riding.sample)
        .or(boat_under.map(|(sample, _)| sample));
    let vertical_speed = match frame::vertical_speed(sample_state, shore.is_some()) {
        frame::VerticalSpeed::Surface => surface_plan
            .as_ref()
            .filter(|p| !p.wet)
            .map(|p| p.clock.velocity().units_per_second().1),
        frame::VerticalSpeed::Unsent => None,
        frame::VerticalSpeed::Own => own_vertical_speed(controls.vertical.airborne.as_ref()),
    };
    let sample = frame::SampleFacts {
        state: sample_state,
        entering,
        shoreline: shore.is_some(),
        boat: boat_sample.is_some(),
        lift: support.is_some(),
    };
    let dry_pose = frame::dry_pose(sample);
    // Retain only the path that reached this exact, unclipped endpoint.
    // Actor origins and collision feet differ by the existing model offset.
    if dry_pose && position == landing + Vec3::Y * body.feet_offset {
        poses.origins(body.feet_offset, origin, position, span);
    } else {
        poses.clear_positions();
    }
    let history = poses.history(carried_position, position_sent);
    let landing_wet = world.in_swimmable_water(landing, body.height);
    let swim_controls = swim_capture
        .filter(|_| frame::owned_swim(sample, mode == MovementMode::Swim, landing_wet))
        .and_then(|capture| capture.finish(heading));
    let owned_swim = swim_controls.is_some();
    if swimming {
        trace!(target: "eq_client_render::motion::swim", basis = ?accepted.position,
            proposed = ?position_sent, dt = span, ?mode, input_ledger = ?swim_controls,
            raw_renderer_delta = ?delta, resolved_renderer_delta = ?(position - origin),
            native_renderer_input = ?native_wet_input, control_eq_heading = shown,
            physical_sample_time = ?now,
            body_look_pitch = camera.look_pitch(),
            verdict = "proposed", "Ordinary swim proposal before local worker validation");
    }
    let mut owned_request = None;
    let mut created = now;
    let sent = outbox.post(online.world(), |stamp| {
        // Shoreline physics already ended at the observed frame. Its next
        // request must budget from that same tick, even if planning was slow.
        created = if frame::budgets_from_now(surface_selected, boat_sample.is_some(), owned_swim) {
            now
        } else {
            shore.as_ref().map_or(stamp.created, |plan| plan.created)
        };
        let request = Stamp {
            session_id: stamp.session_id,
            created,
        }
        .on(MovementRequest {
            mode,
            position: position_sent,
            heading: heading_update,
            support: boat_sample
                .map(Support::Spawn)
                .or(support.map(Support::Door)),
            vertical_speed,
            history,
        });
        match swim_controls {
            Some(controls) => {
                owned_request = Some(request.clone());
                ClientCommand::Step(request.map(|request| StepCommand::Swim {
                    request,
                    controls: Box::new(controls),
                }))
            }
            None => ClientCommand::Step(request.map(StepCommand::Move)),
        }
    });
    if let Err(reason) = sent {
        controls.vertical.airborne = if surface_selected {
            surface_before_airborne.clone()
        } else {
            previous_airborne
        };
        if surface_selected || owned_swim {
            controls.water.wet = surface_before_wet;
        }
        controls.send_failed(reason);
        controls.sample.held = Some(Held::Refused);
        return;
    }
    if melee_step.is_some() {
        controls.melee.submitted();
    }
    #[cfg(test)]
    {
        controls.test.sampling.proposal_path = Some(if surface_selected {
            surface_plan.as_ref().expect("selected surface plan").path
        } else if !poses.test_steps.is_empty() {
            poses
                .test_steps
                .iter()
                .map(|(from, to)| (*to - *from).as_dvec3().length())
                .sum()
        } else {
            (landing - feet).as_dvec3().length()
        });
    }
    controls.water.surface_rollback = None;
    if let Some(request) = owned_request {
        controls
            .water
            .swim_owner
            .submitted(request, accepted.position, span, surface_before_wet);
    }
    // Native return tests the successful move's candidate, not its retained
    // origin before the sweep (0x48bd31..0x48be35). A higher next floor can
    // fail 2S+r even when the approach origin passed it. Queue after the
    // move succeeds; a jump has already made its one stand decision.
    if frame::automatic_return(frame::ReturnFacts {
        flying,
        placement_blocked,
        jumped,
        refused: refused.is_some(),
        ducking: posture == Some(eq_client_core::PostureState::Ducking),
    }) && let Err(reason) = controls.vertical.headroom.drive(
        client,
        online.world(),
        world,
        body,
        crate::posture::on_mount(online.world(), spells.as_deref()),
        &outbox,
        now,
        Some(position),
        Some(headroom::StandingPath {
            displacement: delta,
            seconds: span,
            diagonal: matches!(mode, MovementMode::GroundedDiagonal(_)),
            lift: headroom::walking_lift(
                client,
                online.world(),
                body,
                linked.is_none()
                    && raised_walk(
                        world,
                        landing,
                        body.height,
                        Some(eq_client_core::PostureState::Standing),
                    ),
            ),
        }),
    ) {
        // Keep the submitted move and retry posture on a later candidate.
        debug!(?reason, "Automatic return could not be queued");
    }
    controls.water.shoreline.sent(mode, shore, created);
    if entering {
        controls.water.water_entry_rollback = Some(WaterEntryRollback {
            airborne: previous_airborne,
            wet: surface_before_wet,
        });
    }
    // The velocity the body enters water with: the fall's own, where it
    // falls, so a wall that stopped the move doesn't stop it (the program
    // keeps it and damps it, read R33). This sample's travel elsewhere.
    let entry_velocity = controls
        .vertical
        .airborne
        .as_ref()
        .filter(|airborne| airborne.velocity() != 0.0 || airborne.drift() != Vec3::ZERO)
        .map(|airborne| (airborne.drift(), airborne.velocity()));
    if frame::water_ends_fall(
        sample_state,
        entering,
        matches!(mode, MovementMode::Shoreline(_)),
    ) && let Some(airborne) = controls.vertical.airborne.as_mut()
    {
        airborne.reset();
    }
    match frame::wet_carry(sample_state, entering, wet_travel.is_some(), landing_wet) {
        frame::WetCarry::Enters => {
            // The program keeps the velocity a body enters water with and damps
            // it (read R33): a falling body brings its fall's velocity in, so a
            // wall that stopped the move doesn't stop it; otherwise this
            // sample's travel. The next stroke holds it to the water's caps,
            // where the program would damp it down instead (recording
            // checklists 6.483 and 6.483b).
            let moved = (position - origin) / span.max(f32::EPSILON);
            let (across, up) = entry_velocity.unwrap_or((moved, moved.y));
            controls.water.wet =
                eq_client_core::movement::water::WetVelocity::from_units_per_second(
                    [across.x, across.z],
                    up,
                );
        }
        frame::WetCarry::Leaves => {
            // The origin left the water: the program's next step is ordinary
            // falling, carrying the wet velocity on with no input (read R33).
            let ([x, z], y) = controls.water.wet.units_per_second();
            if let Some(airborne) = controls.vertical.airborne.as_mut() {
                airborne.carry_from_water(y, Vec3::new(x, 0.0, z), landing.y);
            }
            controls.water.wet = eq_client_core::movement::water::WetVelocity::default();
        }
        frame::WetCarry::Keeps => {}
    }
    controls.sample.recent.record(now, delta, position - origin);
    // The host's movement session budgets each sample from the previous
    // request's stamp to this one's, so the next span runs from the stamp.
    controls.sample.last_sent = Some(created);
    if let Some(mut plan) = surface_plan {
        // Passive whole-wet tracking must match the untouched ordinary API
        // state exactly; its command and follow-up remain the old path.
        if (surface_selected || plan.clock.ordinary_velocity(controls.water.wet))
            && let Some(id) = session_id
        {
            controls.water.surface.sent(
                id,
                created,
                position_sent,
                body.feet_offset,
                plan,
                surface_selected,
            );
        } else {
            debug!(
                target: "eq_client_render::motion::swim",
                "Surface clock declined: the ordinary wet velocity left its passive track"
            );
            controls
                .water
                .surface
                .declined(eq_client_core::movement::SurfaceDecline::Context);
        }
    }
    controls.sample.sent_span = span;
    controls.display.sample_pose = dry_pose.then_some(poses);
    controls.carrier.riding = under.map(|door| (door, created, position.y));
    controls.carrier.boat_pending = Some((
        created,
        boat_under.map(|(sample, pose)| boats::Riding {
            sample,
            pose,
            position: position_sent,
        }),
    ));
    debug!(target: "eq_client_render::motion::boats", support = ?boat_sample, linked = ?controls.carrier.boat, "Carrier floor sweep");
    controls.turn.sent_yaw = frame::sent_yaw(frame::SentYawFacts {
        mouse_snapshot: mouse_snapshot.is_some(),
        mouse_aim: mouse_aim.is_some(),
        following: follow_heading.is_some(),
        heading_snapshots,
        diagonal: matches!(mode, MovementMode::GroundedDiagonal(_)),
        in_place: Vec2::new(direction.x, direction.z) == Vec2::ZERO || preserve_facing,
        turning: turn != 0.0 || controls.turn.released_turn != 0.0,
    });
    controls.turn.mouse_turn -= mouse_step;
    controls.turn.released_turn = 0.0;
    controls.sample.held = placement_blocked.then_some(Held::PlacementBlocked);
    // A landing's damage follows the sample that lands.
    if !placement_blocked
        && let Some(fall) = controls
            .vertical
            .airborne
            .as_mut()
            .and_then(AirborneController::take_landing)
    {
        controls.vertical.unreported = observe_landing(
            fall,
            client,
            world,
            position - Vec3::Y * body.feet_offset,
            online.world(),
            &outbox,
            &options.options.qol,
            &messages,
            &mut chat,
        );
    }
    controls.sample.moving = frame::sample_moves(
        position.distance_squared(origin) > 0.000_001,
        mouse_snapshot.is_some(),
        (heading - current_heading).abs() > f32::EPSILON,
    );
    // Until the heading sent reaches the facing, the model shows the facing.
    controls.turn.facing = (arc(heading, facing).abs() > 0.01).then_some(facing);
    controls.wait_for(session_id, created, PendingKind::Move);
    // First-frame feedback uses the same resolved endpoint as the queued
    // request. Keep special transport/support frames on their existing
    // accepted-only path; none of their custody or physics is predicted here.
    let preview_eligible = frame::previews(frame::PreviewFacts {
        sample,
        boating: controls.carrier.visual_boat.is_some() || controls.carrier.boat.is_some(),
        riding: controls.carrier.riding.is_some(),
        grounded: matches!(
            mode,
            MovementMode::Forward
                | MovementMode::Backward
                | MovementMode::Walk
                | MovementMode::Strafe(_)
                | MovementMode::GroundedDiagonal(_)
        ),
    });
    controls.sample.release_sample = frame::own_ground_step(
        preview_eligible,
        follow_heading.is_some(),
        keys.script_routing(),
    );
    if preview_eligible {
        controls.preview_sample(session_id, created, *drawn, position_sent);
    }
}

/// How the lift the last sample stood on moved the feet since that sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Ride {
    /// The lift that carried them, when it rose.
    carried: Option<u8>,
    /// How far it raised them.
    rise: f32,
    /// Whether it sank away from under them, so they fall at once.
    sinking: bool,
}

/// How far the lift a rider stood on at `riding`'s stamp has carried their
/// `feet` by `now`: its own rise over the gap, exact however long the gap
/// ([`eq_client_core::doors::titanium::Lifts::rise`]); or that it sank. The
/// program tests nothing above the rider as it carries them: the lift only
/// resets their floor, and their own downward floor sweep stands them on it
/// (read R1d, 0x4368b3 and 0x48a0fc).
fn ride(
    reach: Option<&crate::doors::LiftReach>,
    doors: &eq_client_core::doors::DoorTable,
    riding: Option<(u8, Instant)>,
    now: Instant,
) -> Ride {
    let Some((door, since)) =
        riding.filter(|(door, _)| reach.is_some_and(|reach| reach.0.contains_key(door)))
    else {
        return Ride::default();
    };
    let lifts = doors.lifts();
    let rise = lifts.rise(door, since, now);
    if rise > 0.0 {
        Ride {
            carried: Some(door),
            rise,
            sinking: false,
        }
    } else {
        Ride {
            sinking: lifts.sinks(door, since, now),
            ..Ride::default()
        }
    }
}

/// The lift a sample names, and the one that carries the next pass. The
/// sample names the lift that carried its origin this pass, even when the
/// step lands off it, or else the one under its landing; the session still
/// checks the rider's reach. Only the lift under the landing carries the
/// next pass, so a rider who stepped off is not raised beside it.
fn request_support(
    ride: Ride,
    world: &eq_client_core::movement::CollisionWorld,
    lifts: Option<&crate::doors::LiftReach>,
    landing: Vec3,
) -> (Option<u8>, Option<u8>) {
    let under = lifts.and_then(|lifts| lift_support(world, lifts, landing));
    (ride.carried.or(under), under)
}

/// The rideable lift whose floor holds the feet up, when they stand within
/// its reach ([`crate::doors::LiftReach`]).
fn lift_support(
    world: &eq_client_core::movement::CollisionWorld,
    lifts: &crate::doors::LiftReach,
    feet: Vec3,
) -> Option<u8> {
    let door = world.ground_door(feet, 0.05, 0.05)?;
    let (center, reach) = lifts.0.get(&door)?;
    (center.distance(feet) <= *reach).then_some(door)
}

/// A rideable lift that rose into the still feet: the door, and the feet
/// stood on its new floor, as the program's own floor sweep stands a rider
/// on the risen floor with nothing tested above them (read R1d).
fn lift_under(
    world: &eq_client_core::movement::CollisionWorld,
    lifts: &crate::doors::LiftReach,
    feet: Vec3,
) -> Option<(u8, Vec3)> {
    let rise = eq_client_core::movement::MAX_GROUNDED_STEP;
    let door = world.ground_door(feet, rise, 0.05)?;
    let (center, reach) = lifts.0.get(&door)?;
    if center.distance(feet) > *reach {
        return None;
    }
    let floor = world.ground(feet, rise, 0.05)?;
    if floor <= feet.y + 0.001 {
        return None;
    }
    Some((door, Vec3::new(feet.x, floor, feet.z)))
}

/// Our own vertical speed for a sample, as the programs send their actor's
/// (6.617): the jump's or fall's at that moment, in world units a second,
/// up positive, while the body is in the air; none on the ground and on
/// the sample that lands, which sends 0. It is the body's own, so a rider's
/// carries none of the boat's. A body in the air with no vertical speed,
/// as one the ground tolerance holds, sends none too. Flight, the water and
/// the shoreline's samples send their own or none, not this.
fn own_vertical_speed(airborne: Option<&AirborneController>) -> Option<f32> {
    airborne
        .filter(|airborne| airborne.peak().is_some())
        .map(AirborneController::velocity)
        .filter(|speed| *speed != 0.0 && speed.is_finite())
}

/// Walks like a grounded step but keeps going past ledges and falls under gravity,
/// in the 50 ms slices the airborne controller steps; `jump` starts a jump
/// in the first slice when the character stands on the ground. Each slice may
/// climb, so the sample stops before its total rise passes what the session's
/// movement guard accepts: `climb` (the body's reach a step, which the session
/// has heard) in each program step the sample has spanned, or one riser a
/// sample where none is told, or one riser for a sample that ends falling
/// (the guard's fall rule); and while a jump rises, as far as the jump's
/// speed less gravity carries it in the sample (the guard's own rule after
/// the session's jump notice). A larger climb takes several accepted
/// samples instead of one that would be refused and retried forever.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fall_step(
    airborne: &mut eq_client_core::movement::AirborneController,
    world: &eq_client_core::movement::CollisionWorld,
    physics: VerticalPhysics,
    climb: Option<f32>,
    feet: Vec3,
    delta: Vec3,
    span: f32,
    height: f32,
    jump: bool,
) -> Vec3 {
    fall_step_with_water(
        airborne, world, physics, climb, feet, delta, span, height, jump, false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fall_step_with_water(
    airborne: &mut AirborneController,
    world: &CollisionWorld,
    physics: VerticalPhysics,
    climb: Option<f32>,
    feet: Vec3,
    delta: Vec3,
    span: f32,
    height: f32,
    jump: bool,
    water_enabled: bool,
) -> Vec3 {
    fall_step_observed(
        airborne,
        world,
        physics,
        climb,
        feet,
        delta,
        span,
        height,
        jump,
        water_enabled,
        None,
    )
}

/// Observes the same accepted slices without changing their physics or commands.
#[allow(clippy::too_many_arguments)]
fn fall_step_observed(
    airborne: &mut AirborneController,
    world: &CollisionWorld,
    physics: VerticalPhysics,
    climb: Option<f32>,
    feet: Vec3,
    delta: Vec3,
    span: f32,
    height: f32,
    jump: bool,
    water_enabled: bool,
    mut poses: Option<&mut pose::Path>,
) -> Vec3 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // At most five slices.
    let slices = (span / 0.05).ceil().clamp(1.0, 5.0) as u8;
    let slice = f32::from(slices);
    let mut position = feet;
    let start = airborne.velocity().max(0.0);
    let mut rising = start;
    if let Some(path) = poses.as_deref_mut() {
        path.position(
            0.0,
            feet,
            airborne.velocity() != 0.0 || world.support(feet).is_none(),
        );
    }
    for index in 0..slices {
        let mut trial = airborne.clone();
        let step = eq_client_core::movement::MotionStep {
            horizontal: delta / slice,
            jump: jump && index == 0,
            seconds: span / slice,
            height,
        };
        let next = if water_enabled {
            trial.step_into_water(world, position, physics, step)
        } else {
            trial.step(world, position, physics, step)
        };
        // A jump that started in this slice rises from its own speed.
        if index == 0 && trial.velocity() > start {
            rising = physics.jump_speed.max(start);
        }
        let elapsed = span / slice * f32::from(index + 1);
        let riser = eq_client_core::movement::MAX_GROUNDED_STEP;
        let reach = match climb {
            Some(per_step) if trial.velocity() >= 0.0 => eq_client_core::movement::climb_reach(
                per_step,
                eq_client_core::movement::program_steps(elapsed),
            ),
            _ => riser,
        };
        let allowed = reach + jump_rise(rising, physics.gravity, elapsed);
        if next.y - feet.y > allowed {
            break;
        }
        if let Some(poses) = poses.as_deref_mut() {
            poses.position(
                elapsed,
                next,
                step.jump
                    || trial.velocity() != 0.0
                    || world.support(position).is_none()
                    || world.support(next).is_none(),
            );
            #[cfg(test)]
            poses.test_steps.push((position, next));
            let horizontal = Vec2::new(next.x - position.x, next.z - position.z)
                / step.seconds.max(f32::EPSILON);
            // Observe the launch speed before this slice's gravity. Reading
            // only trial.velocity() can miss L03 in a long movement sample.
            let vertical = if step.jump && airborne.can_launch(world, position, physics, height) {
                physics.jump_speed
            } else {
                airborne.velocity()
            };
            poses.push(
                elapsed - step.seconds,
                pose::Snapshot {
                    horizontal,
                    vertical,
                },
            );
            poses.push(
                elapsed,
                pose::Snapshot {
                    horizontal,
                    vertical: trial.velocity(),
                },
            );
        }
        *airborne = trial;
        position = next;
        if water_enabled && world.in_swimmable_water(position, height) {
            break;
        }
    }
    position
}

/// How far a body rising at `speed` climbs in `seconds` under `gravity`,
/// and no farther than the top: the rise the session's movement guard
/// grants after a jump notice. The controller's air factor only slows the
/// rise, so the body climbs no farther than this.
fn jump_rise(speed: f32, gravity: f32, seconds: f32) -> f32 {
    let seconds = if gravity > 0.0 {
        seconds.min(speed / gravity)
    } else {
        seconds
    };
    (speed * seconds - gravity * seconds * seconds / 2.0).max(0.0)
}

/// How the installed client's player falls: its program's physics under
/// the zone header's gravity once it comes, or the provisional ones until
/// they are read for it. A walking step keeps the feet on the floor only
/// within the program's on-ground tolerance and falls past it, so a steep
/// face goes down at the walk's own pace as a run of short falls, each
/// landing by the program's rule (R-s). This client steps once each 50 ms,
/// the program one step per update, so how often those short falls land
/// waits on the update-rate question for the owner. A body climbs a riser
/// a step until [`climbing`] gives it its own reach.
pub(super) fn physics(client: InstalledClient, zone_gravity: Option<f32>) -> VerticalPhysics {
    client.falls().map_or(PROVISIONAL_PHYSICS, |falls| {
        let gravity = zone_gravity.map_or(falls.gravity, |per_step| falls.zone_gravity(per_step));
        VerticalPhysics {
            gravity,
            terminal_speed: falls.terminal_under(gravity),
            jump_speed: falls.jump_speed,
            air_factor: falls.air_factor,
            frames_per_step: falls.frames_per_step,
            ground_tolerance: falls.ground_tolerance,
            climb: eq_client_core::movement::MAX_GROUNDED_STEP,
            edge_climb: None,
            airborne_clear: 0.0,
            steers_in_air: false,
        }
    })
}

/// `physics` for the player's own body: a step climbs onto a floor up to
/// its reach, the program's floor sweep from the origin, which stands the
/// body's feet offset above the feet (read for TAKP; for Titanium that the
/// origin stands there is inferred, 6.347). Unchanged where the
/// generation's falls are unread.
pub(super) fn climbing(
    physics: VerticalPhysics,
    client: InstalledClient,
    body: &PlayerBody,
) -> VerticalPhysics {
    client.falls().map_or(physics, |falls| VerticalPhysics {
        climb: falls.climb_per_step(body.feet_offset, body.size),
        ..physics
    })
}

/// `physics` for the player's own walking body: [`climbing`] for the floor
/// sweep, which a falling, alighting or placed body keeps, and for the walk
/// on the ground the climb the generation's horizontal move gives an edge it
/// runs into (`ClientFalls::walk_climb`), by the body's `race`, unless
/// `raised` is false ([`raised_walk`]). The session's guard hears the higher
/// of the two (`VerticalPhysics::reach`, sent as `ClimbReach`), so the walk
/// and the guard read one climb.
pub(super) fn walking(
    physics: VerticalPhysics,
    client: InstalledClient,
    body: &PlayerBody,
    race: u32,
    (raised, leaving_water): (bool, bool),
) -> VerticalPhysics {
    let physics = climbing(physics, client, body);
    client.falls().map_or(physics, |falls| {
        let edge_climb = falls.walk_climb(eq_client_assets::falls::EdgeBody {
            race,
            stand_height: body.feet_offset,
            size: body.size,
            lifted: raised,
        });
        VerticalPhysics {
            edge_climb: Some(edge_climb),
            // A raised jump or fall passes over an edge its floor sweep
            // reaches and lands on it (R42, 6.484); where the walk climbs
            // edges at all. A body whose origin has just left the water,
            // the soles still in it, passes over what its walk would climb:
            // the program's sweep has no lower test, and a swimmer pops out
            // over a rim that way (inferred, recording checklist 6.483b).
            airborne_clear: match (raised && falls.edge_lift.is_some(), leaving_water) {
                (true, true) => edge_climb.max(physics.climb),
                (true, false) => physics.climb,
                (false, _) => 0.0,
            },
            ..physics
        }
    })
}

pub(super) fn carrier_walking_world(
    world: &CollisionWorld,
    client: InstalledClient,
    feet_offset: f32,
    flying: bool,
    swimming: bool,
) -> Option<CollisionWorld> {
    let titanium = match client {
        InstalledClient::Titanium => true,
        InstalledClient::EqMac | InstalledClient::Rof2 => false,
    };
    (titanium && !flying && !swimming).then(|| world.clone().with_titanium_walking(feet_offset))
}

/// Whether the player's walk is swept raised over the origin, so it climbs
/// edges ([`walking`]): not while ducking or in posture 120 (0x78), nor in
/// deep liquid, where the program sweeps at the origin itself (L = 0 in
/// 0x489a32 for +0xad of 5 or more: the origin's region is water or lava,
/// every liquid kind; reads R33, R40 and R49-26; its dry hazard levels 3 and
/// 4 are under it). Feet wading with the origin dry climb, as a swimmer
/// whose origin has just left the water does.
pub(super) fn raised_walk(
    world: &eq_client_core::movement::CollisionWorld,
    feet: Vec3,
    height: f32,
    posture: Option<eq_client_core::PostureState>,
) -> bool {
    use eq_client_core::PostureState;
    let swept_at_origin = matches!(
        posture,
        Some(PostureState::Ducking | PostureState::Unknown(0x78))
    );
    !swept_at_origin && !world.origin_in_liquid(feet, height)
}

/// Asks the session to change the player's stance.
fn post_posture(
    outbox: &crate::outbox::Outbox,
    world: &ClientWorld,
    posture: Posture,
) -> Result<(), crate::outbox::Refusal> {
    let spawn_id = world.player().map(|player| player.spawn_id);
    let spawn_id = spawn_id.ok_or(crate::outbox::Refusal::NotAdmitted)?;
    outbox.post(world, |stamp| {
        ClientCommand::Posture(stamp.on(PostureCommand::Set { spawn_id, posture }))
    })
}

/// Whether a jump now comes no later after the last take-off than the
/// installed client's spacing, which the programs refuse (they take a jump
/// only when more than the spacing has passed).
/// The official line for a jump refused as too tired, by `eqstr_us.txt`
/// number.
const TOO_TIRED_TO_JUMP: u32 = 12362;

/// Whether the program refuses a jump as too tired: endurance at or under 50
/// and at or under a tenth of the maximum (Titanium 0x4a2796-0x4a27f4, after
/// the spacing check). The maximum is the client's own estimate; without one
/// the rule can't be worked out, so the jump goes as before (inferred,
/// recording checklist 6.415).
fn too_tired_to_jump(endurance: Option<u32>, maximum: Option<u32>) -> bool {
    endurance
        .zip(maximum)
        .is_some_and(|(now, maximum)| now <= 50 && now <= maximum / 10)
}

/// What a jump costs in endurance at take-off: a tenth of the maximum, at
/// most 50 (Titanium 0x4acb38). The maximum is the client's own estimate, as
/// for [`too_tired_to_jump`] (inferred, recording checklist 6.415); without
/// one, nothing is taken off and the server's report shows the cost.
fn jump_endurance(maximum: u32) -> u32 {
    (maximum / 10).min(50)
}

/// Shows the endurance a jump that just took off costs, as [`input`] left it
/// (see [`jump_endurance`]).
pub(super) fn spend_endurance(
    mut controls: ResMut<Controls>,
    mut online: ResMut<online::OnlineState>,
) {
    if let Some(cost) = controls.vertical.endurance_spent {
        controls.vertical.endurance_spent = None;
        online.spend_endurance(cost);
    }
}

fn jump_too_soon(client: InstalledClient, last: Option<Instant>, now: Instant) -> bool {
    client
        .jump_spacing()
        .zip(last)
        .is_some_and(|(spacing, last)| now.saturating_duration_since(last) <= spacing)
}

/// Use the same landing hooks for ordinary steps and the pad's first step.
#[allow(
    clippy::too_many_arguments,
    reason = "the two landing paths share their existing report context"
)]
fn observe_landing(
    fall: Landing,
    client: InstalledClient,
    collision: &CollisionWorld,
    feet: Vec3,
    world: &ClientWorld,
    outbox: &crate::outbox::Outbox,
    qol: &Settings,
    messages: &crate::hud::messages::Messages,
    chat: &mut crate::chat::ChatState,
) -> Option<FallCost> {
    let reports_damage =
        qol.on(Fix::TakeEnvironmentalDamage) && world.can(Capability::EnvironmentalDamage);
    if let Some(cost) = landing_cost(client, collision, feet, fall, world) {
        debug!(fall_distance = fall.fall_distance, impact_speed = fall.impact_speed,
            carried_weight = ?world.fall_weight(), damage = cost.damage, safe_fall = cost.safe_fall, "Landing");
        if reports_damage {
            say_fall(client, cost, world, messages, chat);
        }
        report_fall(outbox, world, qol, cost)
    } else {
        if reports_damage {
            chat.history.push(crate::chat::system_line(
                "Fall damage could not be reported because carried weight is unknown.",
            ));
        }
        None
    }
}

/// What a landing with the feet here costs the player: nothing in water or
/// lava (`EQEmu` ignores a fall reported there, `Client::Handle_OP_EnvDamage`,
/// and the Mac-era program's liquids slow a fall to nothing), else the
/// installed client's rule. Until a client's rule is read, its fall costs the
/// inferred [`CollisionWorld::landing_damage`], and Safe Fall is announced,
/// as both programs announce it, wherever the player has the skill and the
/// fall did damage for it to lessen (Titanium: recording checklist item
/// 6.148). The rank of the ability that raises Safe Fall is not in what the
/// sessions decode, so it counts as none (unsure).
pub(super) fn landing_cost(
    client: InstalledClient,
    collision: &CollisionWorld,
    feet: Vec3,
    landing: Landing,
    world: &ClientWorld,
) -> Option<FallCost> {
    if collision.in_liquid(feet) {
        return Some(FallCost::default());
    }
    let skill = safe_fall(world);
    Some(match client.falls() {
        Some(falls) => {
            let zone = eq_client_core::zones::number(world.zone()).unwrap_or(0);
            let Some(carried_weight) = world.fall_weight() else {
                return falls.landing_cost_without_weight(landing.impact_speed, zone);
            };
            let landing = FallLanding {
                impact_speed: landing.impact_speed,
                carried_weight,
                safe_fall: skill,
                safe_fall_ranks: 0,
                zone,
            };
            let mut cost = falls.landing_cost(landing);
            if cost.safe_fall && world.worker_inventory().ground_drop_projected() {
                // Extra mass can make an otherwise harmless landing eligible
                // for Safe Fall. Award the notice only when even zero weight
                // would have used the skill and the upper bound still uses it.
                cost.safe_fall = falls
                    .landing_cost(FallLanding {
                        carried_weight: 0.0,
                        ..landing
                    })
                    .safe_fall;
            }
            cost
        }
        None => FallCost {
            damage: collision.landing_damage(feet, landing, skill),
            safe_fall: skill > 0 && collision.landing_damage(feet, landing, 0) > 0,
        },
    })
}

/// Says in the chat what a landing that hurt did, in the installed client's
/// lines where its program's are read: the damage, then, on a fall the
/// player lives through, the second line.
fn say_fall(
    client: InstalledClient,
    cost: FallCost,
    world: &ClientWorld,
    messages: &crate::hud::messages::Messages,
    chat: &mut crate::chat::ChatState,
) {
    let Some(falls) = client.falls().filter(|_| cost.damage > 0) else {
        return;
    };
    if let Some(line) = falls.damage_line {
        chat.history.push(crate::chat::system_line(
            messages.said(line, &[cost.damage.to_string()]),
        ));
    }
    let survived = world
        .hit_points()
        .is_some_and(|(current, _)| i64::from(current) - i64::from(cost.damage) > -10);
    if let Some(line) = falls.survived_line.filter(|_| survived) {
        chat.history
            .push(crate::chat::system_line(messages.said(line, &[])));
    }
}

/// Tells the server what a landing cost the player, where the session
/// reports the world's damage and the player takes it
/// ([`Fix::TakeEnvironmentalDamage`]): Safe Fall's use first, where it was
/// used, then the damage. A landing that cost nothing sends nothing. Gives
/// the cost back when the session's queue has no room for it, to tell again
/// before the next sample.
fn report_fall(
    outbox: &crate::outbox::Outbox,
    world: &ClientWorld,
    qol: &Settings,
    cost: FallCost,
) -> Option<FallCost> {
    let stamp = outbox.peek(world)?;
    let wanted = (cost.damage > 0 || cost.safe_fall)
        && qol.on(Fix::TakeEnvironmentalDamage)
        && world.can(Capability::EnvironmentalDamage);
    let told = wanted
        && outbox.tell(
            world,
            ClientCommand::Hazard(stamp.on(HazardCommand::Environmental {
                hazard: Hazard::Falling,
                amount: cost.damage,
                safe_fall: cost.safe_fall,
            })),
        );
    debug!(
        damage = cost.damage,
        safe_fall = cost.safe_fall,
        told,
        "Fall damage"
    );
    (wanted && !told).then_some(cost)
}

/// The Safe Fall the player has learned; none where the profile says nothing
/// of it or marks it unlearned.
fn safe_fall(world: &ClientWorld) -> u32 {
    world
        .player()
        .and_then(|player| player.skills.as_deref())
        .and_then(|skills| skills.get(usize::try_from(eq_client_core::skills::SAFE_FALL).ok()?))
        .copied()
        .filter(|value| *value < crate::skills::RESET)
        .unwrap_or(0)
}

/// One accepted sample waiting to play: where it ends, how many seconds of
/// play it covers, and whether its facing shows at once.
#[derive(Clone, Debug)]
struct Segment {
    to: Transform,
    span: f32,
    snap: bool,
    follow_heading: bool,
    pose: Option<pose::Path>,
}

/// Local samples played in order over their own spans. A marked dry-ground
/// submission may play before its worker result, never beyond its exact
/// collision-checked endpoint; acceptance does not queue it again.
struct VisualMotion {
    from: Transform,
    to: Transform,
    elapsed: f32,
    duration: f32,
    follow_heading: bool,
    pose: Option<pose::Path>,
    /// Samples accepted while an earlier one still plays, oldest first.
    queue: std::collections::VecDeque<Segment>,
    /// Only translation may drain faster after a qualified release. The
    /// ordinary fields above remain the rotation/input timeline.
    translation: Option<translation::Playhead>,
}

impl VisualMotion {
    fn at(position: eq_client_core::WorldPosition) -> Self {
        let transform = Transform::from_translation(Vec3::from_array(
            eq_client_core::render_position(position),
        ))
        .with_rotation(Quat::from_rotation_y(eq_client_core::render_heading(
            position.heading,
        )));
        Self::start(
            transform,
            Segment {
                to: transform,
                span: 0.0,
                snap: false,
                follow_heading: false,
                pose: None,
            },
        )
    }

    /// Plays `segment` from where the model is shown now.
    fn start(from: Transform, segment: Segment) -> Self {
        Self {
            from: if segment.snap {
                from.with_rotation(segment.to.rotation)
            } else {
                from
            },
            to: segment.to,
            elapsed: 0.0,
            duration: segment.span,
            follow_heading: segment.follow_heading,
            pose: segment.pose,
            queue: std::collections::VecDeque::new(),
            translation: None,
        }
    }

    /// Faces the model `rotation` from now on, through every sample still
    /// to play.
    fn face(&mut self, rotation: Quat) {
        self.from.rotation = rotation;
        self.to.rotation = rotation;
        for segment in &mut self.queue {
            segment.to.rotation = rotation;
        }
    }

    /// Re-expresses the whole accepted queue when entering or leaving a
    /// carrier frame, preserving its timing and accepted endpoints.
    fn map(&mut self, mut map: impl FnMut(Transform) -> Transform) {
        self.from = map(self.from);
        self.to = map(self.to);
        if let Some(path) = self.pose.as_mut() {
            path.map_positions(|point| map(Transform::from_translation(point)).translation);
        }
        for segment in &mut self.queue {
            segment.to = map(segment.to);
            if let Some(path) = segment.pose.as_mut() {
                path.map_positions(|point| map(Transform::from_translation(point)).translation);
            }
        }
        if let Some(playhead) = self.translation.as_mut() {
            playhead.map(|point| map(Transform::from_translation(point)).translation);
        }
    }

    fn release_translation(&mut self, released: bool) {
        let flat = |from: Transform, to: Transform| {
            (from.translation.y - to.translation.y).abs() < 0.000_1
                && (from.rotation * Vec3::Z).distance_squared(to.rotation * Vec3::Z) < 1e-8
        };
        let mut prior = self.to;
        let compatible = flat(self.from, self.to)
            && self.pose.as_ref().is_none_or(|path| !path.has_positions())
            && self.queue.iter().all(|segment| {
                let same = flat(prior, segment.to)
                    && segment
                        .pose
                        .as_ref()
                        .is_none_or(|path| !path.has_positions());
                prior = segment.to;
                same
            });
        let released = released && compatible;
        if released && self.translation.is_none() && !self.finished() {
            self.translation = Some(translation::Playhead::from_visual(self));
        }
        if let Some(playhead) = self.translation.as_mut() {
            playhead.release(released);
        }
    }

    /// Where the newest accepted sample ends.
    fn last(&self) -> Transform {
        self.queue.back().map_or(self.to, |segment| segment.to)
    }

    /// Whether everything accepted has played.
    fn finished(&self) -> bool {
        self.queue.is_empty()
            && self.elapsed >= self.duration
            && self
                .translation
                .as_ref()
                .is_none_or(translation::Playhead::finished)
    }

    fn drawn_pose(&self) -> Option<pose::Snapshot> {
        if self
            .translation
            .as_ref()
            .is_some_and(translation::Playhead::rested)
        {
            // The orientation timeline can still be playing after the feet
            // reach the release endpoint. Only a genuine release overrides
            // its velocity: held input or restore can also exhaust a cursor.
            return Some(pose::Snapshot::default());
        }
        self.pose.as_ref().and_then(|pose| pose.at(self.elapsed))
    }

    /// Plays on `seconds`, moving to the next accepted sample as each ends,
    /// with the time left over carried into it.
    fn advance(&mut self, seconds: f32, transform: &mut Transform) {
        self.elapsed += seconds.max(0.0);
        while self.elapsed >= self.duration
            && let Some(next) = self.queue.pop_front()
        {
            self.elapsed -= self.duration;
            let mut from = self.to;
            if next.snap {
                from.rotation = next.to.rotation;
            }
            self.from = from;
            self.to = next.to;
            self.duration = next.span;
            self.follow_heading = next.follow_heading;
            self.pose = next.pose;
        }
        let fraction = (self.elapsed / self.duration.max(0.01)).clamp(0.0, 1.0);
        transform.translation = self
            .pose
            .as_ref()
            .and_then(|path| {
                path.position_at(self.elapsed, self.from.translation, self.to.translation)
            })
            .unwrap_or_else(|| self.from.translation.lerp(self.to.translation, fraction));
        transform.rotation = self.from.rotation.slerp(self.to.rotation, fraction);
        if let Some(playhead) = self.translation.as_mut() {
            transform.translation = playhead.advance(seconds);
        }
    }
}

/// Advances the player and follow camera every rendered frame between movement
/// samples. With `eq_client_render::motion::pace` logging at debug, each
/// frame says how fast the model was shown moving, for a sitting's numbers.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn interpolate(
    time: Res<Time>,
    online: Res<online::OnlineState>,
    mut controls: ResMut<Controls>,
    mut players: Query<(Entity, &mut Transform), With<Player>>,
    mut cameras: Query<(&mut OrbitCamera, Has<crate::camera::FreeCamera>)>,
    mut displayed_mouse: Local<Option<Entity>>,
    real: crate::real_clock::RealClock,
) {
    if std::mem::take(&mut controls.display.server_chase_placed) {
        *displayed_mouse = None;
    }
    controls.restore_observed_preview(online.world());
    controls.prepare_translation_restore(online.world());
    if ground::present(
        &mut controls,
        &mut players,
        &mut cameras,
        &mut displayed_mouse,
        online.world(),
    ) {
        return;
    }
    let preview = controls.turn.mouse_heading;
    if controls.display.visual.is_none()
        && preview.is_none()
        && displayed_mouse.is_none()
        && controls.carrier.riding.is_none()
        && controls.carrier.boat.is_none()
        && controls.carrier.visual_boat.is_none()
        && controls.display.restored_translation.is_none()
        && controls.turn.key_facing.is_none()
        && !controls.turn.restore_key_facing
    {
        return;
    }
    let Ok((entity, mut transform)) = players.single_mut() else {
        *displayed_mouse = None;
        return;
    };
    let had_preview = displayed_mouse.take() == Some(entity);
    controls.apply_translation_restore(&mut transform);
    let pace = controls
        .display
        .visual
        .as_ref()
        .map(|_| (time.delta_secs(), transform.translation));
    let advanced_in_boat =
        controls.display.visual.is_some() && controls.carrier.visual_boat.is_some();
    let follow_heading = controls.advance_display(time.delta_secs(), &mut transform);
    // A rising lift carries the drawn model on its floor between samples,
    // as the program draws its rider; the samples sent are unchanged.
    if let Some((door, at, sent)) = controls.carrier.riding {
        let floor = sent + online.world().doors().lifts().rise(door, at, real.now());
        transform.translation.y = transform.translation.y.max(floor);
    }
    controls.carry_display(online.world().carriers(), advanced_in_boat, &mut transform);
    if let Some(heading) = preview {
        // An older queued pose never overwrites the latest local mouse orientation.
        transform.rotation = Quat::from_rotation_y(eq_client_core::render_heading(heading));
        *displayed_mouse = Some(entity);
    } else if had_preview && let Some(player) = online.world().player() {
        // A withdrawn or interrupted preview must not leave its pose behind.
        let rotation =
            Quat::from_rotation_y(eq_client_core::render_heading(player.position.heading));
        transform.rotation = rotation;
        let visual_rotation = controls.carrier.visual_boat.map_or(rotation, |frame| {
            boats::to_local(frame.pose, Transform::default().with_rotation(rotation)).rotation
        });
        if let Some(visual) = controls.display.visual.as_mut() {
            visual.face(visual_rotation);
        }
    }
    let key_follow = controls.present_key_facing(online.world(), &mut transform);
    // Both measurements are the drawn world-space root. A carrier queue
    // temporarily writes local coordinates until the carry above restores
    // them; measuring there would compare different coordinate frames.
    if let Some((seconds, before)) = pace
        && seconds > 0.0
    {
        let moved = transform.translation - before;
        debug!(
            target: "eq_client_render::motion::pace",
            seconds,
            shown_speed = moved.with_y(0.0).length() / seconds,
            waiting = controls.display.visual.as_ref().map_or(0, |visual| visual.queue.len()),
            "Shown pace"
        );
    }
    for (mut camera, free) in &mut cameras {
        camera.focus = transform.translation;
        let follow = key_follow.unwrap_or(follow_heading || preview.is_some() || had_preview);
        if follow && !free && !controls.melee_camera_locked(online.world()) {
            crate::camera::start_behind(&mut camera, &transform);
        }
    }
}

/// Keeps a crossing inside its boundary until the accepted position triggers a handoff.
fn stop_at_zone_line(
    regions: &eq_client_assets::regions::ZoneRegions,
    start: Vec3,
    end: Vec3,
) -> Vec3 {
    regions
        .zone_line_entry(start.to_array(), end.to_array())
        .map_or(end, Vec3::from_array)
}

/// Logs displacement magnitudes, the heading sent and the facing, without
/// recording the character's world coordinates.
fn trace_proposal(mode: MovementMode, requested: Vec3, resolved: Vec3, heading: f32, facing: f32) {
    debug!(
        ?mode,
        requested_distance = requested.length(),
        resolved_distance = resolved.length(),
        heading,
        facing,
        "Movement proposal after local collision"
    );
}

/// Names what stopped or turned a proposal that resolved short: the
/// obstacle (zone, door id or carrier spawn id) and the contact normal, never
/// the character's world coordinates. Diagnostic only: the sweep is repeated
/// at debug level and changes nothing.
fn trace_contact(
    world: &eq_client_core::movement::CollisionWorld,
    feet: Vec3,
    requested: Vec3,
    resolved: Vec3,
    height: f32,
) {
    if !bevy::log::tracing::enabled!(bevy::log::Level::DEBUG) || !short(requested, resolved) {
        return;
    }
    let contact = world.first_contact(feet, requested, height);
    debug!(
        obstacle = ?contact.map(|contact| contact.obstacle),
        normal = ?contact.map(|contact| contact.normal.to_array()),
        reached = contact.map(|contact| contact.time_of_impact),
        "Movement contact"
    );
}

/// A proposal that resolved to less than 95% of its requested length.
fn short(requested: Vec3, resolved: Vec3) -> bool {
    requested.length_squared() > 1e-8 && resolved.length() < 0.95 * requested.length()
}

/// Input intent remains separate from collision, timing and network submission.
#[derive(Clone, Copy)]
struct MotionInput {
    mode: MovementMode,
    speed: f32,
    direction: Vec3,
    turn: f32,
    preserve_facing: bool,
    diagonal: Option<DiagonalIntent>,
}

#[derive(Clone, Copy)]
struct DiagonalIntent {
    request: GroundedDiagonal,
    longitudinal: f32,
    lateral: f32,
    velocity: Vec3,
}

/// Resolves character-relative arrows and camera-relative actions without mixing
/// modes. `looking_ahead` is the left button held
/// while the right one looks around, which runs the way the camera faces as
/// the camera-relative forward key does (Adam's observation of the official
/// client; inferred, recording checklist 6.341).
fn movement_input(
    held: crate::keys::Holding,
    (focused, looking_ahead, autorun): (bool, bool, bool),
    camera_yaw: f32,
    current_heading: f32,
    speed: f32,
    backward_speed: Option<f32>,
    turn: f32,
) -> MotionInput {
    let (ahead, behind) = (held.held(Act::Forward), held.held(Act::Back));
    let backing = focused && behind && !ahead;
    // Autorun runs on whatever has the keyboard, as held forward does.
    let forward = (focused && ahead && !behind) || (autorun && !backing);
    let heading_radians = eq_client_core::render_heading(current_heading);
    let facing = Vec3::new(heading_radians.sin(), 0.0, heading_radians.cos());
    let (mode, speed, direction) = if backing {
        (
            MovementMode::Backward,
            backward_speed.unwrap_or(0.0),
            -facing,
        )
    } else if forward {
        (MovementMode::Forward, speed, facing)
    } else if focused {
        (
            MovementMode::Forward,
            speed,
            camera_relative_direction(
                held.axis(Act::CameraLeft, Act::CameraRight),
                f32::from(looking_ahead || held.held(Act::CameraForward))
                    - f32::from(held.held(Act::CameraBack)),
                camera_yaw,
            ),
        )
    } else {
        (MovementMode::Forward, speed, Vec3::ZERO)
    };
    // An unavailable backward mode can stop previous motion, but cannot send
    // a backward proposal or inherit the forward speed.
    let (mode, direction) = if speed == 0.0 {
        (MovementMode::Forward, Vec3::ZERO)
    } else {
        (mode, direction)
    };
    MotionInput {
        mode,
        speed,
        direction,
        turn,
        preserve_facing: backing || forward,
        diagonal: None,
    }
}

/// Rotates through the shortest arc without snapping across the heading wrap.
fn turn_toward(current: f32, desired: f32, limit: f32) -> f32 {
    (current + arc(current, desired).clamp(-limit, limit)).rem_euclid(512.0)
}

#[cfg(test)]
pub(super) mod tests;

/// The host's liquid test for an ability press, the one the session's
/// Fishing check takes (read R15c), made at the press from the zone's
/// collision and the player's position then, so no movement pass needs to
/// have run since a zone-in, a revival or while the load inputs are unknown.
#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct Liquid<'w, 's> {
    collision: Option<Res<'w, crate::Collision>>,
    bodies: Query<'w, 's, &'static crate::PlayerBody, With<crate::Player>>,
}

impl Liquid<'_, '_> {
    /// Whether the player's feet stand in a liquid now. With no zone
    /// collision loaded, or no player body yet, the client cannot tell, and
    /// it answers false: the press goes out and the server's own check
    /// decides, rather than a refusal the program would not give on dry
    /// land.
    pub(crate) fn feet_in(&self, world: &ClientWorld) -> bool {
        feet_in_liquid(
            self.collision
                .as_deref()
                .and_then(|collision| collision.0.as_ref()),
            self.bodies.single().ok(),
            world,
        )
    }
}

/// Whether the player's feet stand in a liquid of this collision world.
fn feet_in_liquid(
    collision: Option<&eq_client_core::movement::CollisionWorld>,
    body: Option<&crate::PlayerBody>,
    world: &ClientWorld,
) -> bool {
    collision
        .zip(body)
        .zip(world.player())
        .is_some_and(|((collision, body), player)| {
            let origin = Vec3::from_array(eq_client_core::render_position(player.position));
            collision.in_liquid(origin - Vec3::Y * body.feet_offset)
        })
}

#[cfg(test)]
mod liquid_tests {
    use super::feet_in_liquid;
    use crate::online::{OnlineState, testing};
    use eq_client_assets::regions::{Liquid, ZoneRegions};
    use eq_client_core::movement::CollisionWorld;

    /// A press reads the water from the collision and the player's place
    /// then, so a movement pass that returned early (just zoned in,
    /// revived, or load inputs unknown) does not leave it dry.
    #[test]
    fn a_press_in_water_finds_the_water_without_a_movement_pass() {
        let pool = CollisionWorld::new([[
            [-20.0, -20.0, -20.0],
            [0.0, -20.0, 20.0],
            [20.0, -20.0, -20.0],
        ]])
        .unwrap()
        .with_liquids(crate::scene_collision::ZoneLiquids(
            ZoneRegions::test_liquid_surface(0.0, Liquid::Water).with_titanium_liquids(),
        ));
        let body = crate::PlayerBody {
            feet_offset: 3.0,
            height: 6.0,
            size: 6.0,
        };
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        testing::place(&mut online, crate::world_position([0.0, -5.0, 0.0], 0.0));
        assert!(feet_in_liquid(Some(&pool), Some(&body), online.world()));
        // With no zone collision the client cannot tell: the press goes out.
        assert!(!feet_in_liquid(None, Some(&body), online.world()));
        testing::place(&mut online, crate::world_position([0.0, 10.0, 0.0], 0.0));
        assert!(!feet_in_liquid(Some(&pool), Some(&body), online.world()));
    }
}
