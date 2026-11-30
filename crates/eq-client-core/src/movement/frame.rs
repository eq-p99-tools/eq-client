//! What a movement frame decides apart from its geometry: whether the
//! frame runs at all, whose the movement keys are, what the player's posture
//! allows, who steers, the heading the mouse holds, what the autorun latch
//! is after this frame's presses, whether the player may swim and jump,
//! whether they or melee positioning move them in a fight, whether the
//! frame tries clear surface motion, and whether the ground frame runs it.
//! Each decision takes plain facts and
//! returns a verdict, so the renderer's input system gathers the facts and
//! applies the result, and the rules are tested here without a renderer.
use crate::{PostureState, world::ClientWorld};

/// Whether a movement frame runs, decided before any key is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// HP control skips the whole movement and report pass, even swimming,
    /// turning and passive reports.
    Unconscious,
    /// There is no world to move in: the client is offline or disconnected,
    /// the player is dead, or an arrival aboard holds them until the session
    /// places them.
    Withdrawn,
    /// A pad's floor step owns the frame, ahead of the ordinary input and
    /// cadence gates.
    Pad,
    /// The frame goes on to its ordinary gates.
    Open,
}

/// What [`entry`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryFacts {
    /// The world says the player is unconscious.
    pub unconscious: bool,
    /// The client plays online at all.
    pub online: bool,
    /// The session is connected.
    pub connected: bool,
    /// The player is dead.
    pub dead: bool,
    /// An arrival aboard holds the player until the session places them.
    pub arrival_held: bool,
    /// A pad arrival is in progress.
    pub on_pad: bool,
}

impl EntryFacts {
    /// The world's facts, with whether the client plays online and whether a
    /// pad arrival is in progress.
    #[must_use]
    pub fn of(world: &ClientWorld, online: bool, on_pad: bool) -> Self {
        Self {
            unconscious: world.is_unconscious(),
            online,
            connected: world.connected(),
            dead: world.is_dead(),
            arrival_held: world.arrival_held(),
            on_pad,
        }
    }
}

/// Decides whether a movement frame runs. Unconsciousness comes first: it
/// holds even where the world would otherwise be withdrawn, so the received
/// calibration is kept for the ordinary wake. A withdrawn world comes before
/// a pad, whose step needs the session.
#[must_use]
pub const fn entry(facts: EntryFacts) -> Entry {
    if facts.unconscious {
        Entry::Unconscious
    } else if !facts.online || !facts.connected || facts.dead || facts.arrival_held {
        Entry::Withdrawn
    } else if facts.on_pad {
        Entry::Pad
    } else {
        Entry::Open
    }
}

/// What [`keys`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeysFacts {
    /// The window has the keyboard and no text field owns it.
    pub native: bool,
    /// A script's routed walk holds its own acts while the window has the
    /// keyboard, even where a text field owns the native keys.
    pub script_walk: bool,
    /// No text field owns the keys, whether or not the window has them.
    pub automatic: bool,
    /// The camera is detached from the player.
    pub detached: bool,
    /// The player is stunned.
    pub stunned: bool,
    /// The server has granted a ground speed.
    pub granted: bool,
}

/// Whose the movement keys are this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    /// The movement keys are the player's, or a script's walk's.
    pub focused: bool,
    /// Automatic melee positioning may move the player. It runs in an
    /// unfocused window too, so it asks only that no text field own the keys.
    pub melee: bool,
}

/// Decides whose the movement keys are. A detached camera, a stun or a
/// missing ground speed takes them from everyone.
#[must_use]
pub const fn keys(facts: KeysFacts) -> Keys {
    let free = !facts.detached && !facts.stunned && facts.granted;
    Keys {
        focused: (facts.native || facts.script_walk) && free,
        melee: facts.automatic && free,
    }
}

/// What [`posture`] decides from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostureFacts {
    /// The player's posture, when the world knows it.
    pub posture: Option<PostureState>,
    /// The posture the last frame saw.
    pub seen: Option<PostureState>,
    /// The world's count of the player's posture changes.
    pub changes: u32,
    /// The count the last frame saw.
    pub seen_changes: u32,
    /// The program holds a lying player still.
    pub holds_lying_still: bool,
    /// The program moves a ducking player ducked.
    pub moves_ducked: bool,
}

impl PostureFacts {
    /// The world's facts, with the posture and the count of changes the last
    /// frame saw.
    #[must_use]
    pub fn of(world: &ClientWorld, seen: Option<PostureState>, seen_changes: u32) -> Self {
        Self {
            posture: world
                .player()
                .and_then(|player| world.posture(player.spawn_id)),
            seen,
            changes: world.player_posture_changes(),
            seen_changes,
            holds_lying_still: world.generation().lying().holds_still,
            moves_ducked: world.generation().ducking().moves_ducked,
        }
    }
}

/// What the player's posture allows a movement frame.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent answer about the posture"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Posture {
    /// The player stands, or the world doesn't know their posture.
    pub standing: bool,
    /// The player lies where the program holds a lying player still: the
    /// keys neither move nor turn them, nor jump.
    pub lying: bool,
    /// The player ducks where the program moves a ducking player ducked.
    pub ducked: bool,
    /// The posture changed since the last frame, theirs or the server's, or
    /// a known posture became unknown.
    pub changed: bool,
    /// The posture lets autorun stay latched: standing or unknown, lying
    /// where the program holds a lying player still, or ducking where the
    /// program moves a ducking player.
    pub may_latch: bool,
}

/// Decides what the player's posture allows. A change is counted by the
/// world, so one that came and went between two frames still shows.
#[must_use]
pub const fn posture(facts: PostureFacts) -> Posture {
    let standing = matches!(facts.posture, None | Some(PostureState::Standing));
    let lying = facts.holds_lying_still && matches!(facts.posture, Some(PostureState::Lying));
    let ducked = facts.moves_ducked && matches!(facts.posture, Some(PostureState::Ducking));
    Posture {
        standing,
        lying,
        ducked,
        changed: facts.changes != facts.seen_changes
            || (facts.seen.is_some() && facts.posture.is_none()),
        may_latch: standing || lying || ducked,
    }
}

/// What [`steering`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SteeringFacts {
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The player lies where the program holds them still
    /// ([`Posture::lying`]).
    pub lying: bool,
    /// The view is first person.
    pub first_person: bool,
    /// A running script names a facing.
    pub script_faces: bool,
    /// A running script names a heading it wants to be guided to.
    pub script_guides: bool,
    /// A running script holds a turn key.
    pub script_turns: bool,
    /// The look button is held.
    pub look_held: bool,
    /// The player follows someone, who owns the heading.
    pub following: bool,
    /// The mouse aim was interrupted this frame.
    pub aim_interrupted: bool,
}

/// Who steers the player this frame.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent answer about who steers"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steering {
    /// The script's facing is taken.
    pub script_facing: bool,
    /// The script's guidance is taken.
    pub script_guidance: bool,
    /// The script's turn keys turn the player.
    pub script_turn: bool,
    /// The mouse may turn the player.
    pub mouse: bool,
}

/// Decides who steers. A lying player is turned by no script, and by the
/// mouse in the chase views only. A script's facing or turn keys and a
/// follow each take the heading from the mouse, and a held look takes it
/// from a script's guidance unless the script also names a facing.
#[must_use]
pub const fn steering(facts: SteeringFacts) -> Steering {
    let script_facing = facts.focused && facts.script_faces && !facts.lying;
    let script_turn = facts.script_turns && !facts.lying;
    // Mouse look turns a lying player in the chase views only.
    let held_in_view = facts.lying && facts.first_person;
    Steering {
        script_facing,
        script_guidance: facts.focused
            && facts.script_guides
            && !facts.lying
            && (script_facing || !facts.look_held),
        script_turn,
        mouse: facts.focused
            && !script_facing
            && !script_turn
            && !facts.following
            && !held_in_view
            && !facts.aim_interrupted,
    }
}

/// The signed shortest turn from one heading to another, in the wire's 512
/// units to the circle: from -256 up to, but not including, 256.
#[must_use]
pub fn arc(from: f32, to: f32) -> f32 {
    (to - from + 256.0).rem_euclid(512.0) - 256.0
}

/// What [`mouse_heading`] decides from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseHeadingFacts {
    /// The generation reports a heading as a snapshot, not as a turn rate.
    pub snapshots: bool,
    /// The mouse may turn the player ([`Steering::mouse`]).
    pub allowed: bool,
    /// The heading the mouse aim holds, while a look is held.
    pub aim: Option<f32>,
    /// The heading kept from the last frame.
    pub kept: Option<f32>,
    /// The player's heading in the world.
    pub player: Option<f32>,
}

/// The heading the mouse holds after this frame. Acquiring a look turns the
/// player to the existing camera even with no drag, and each later frame
/// keeps that view as its turn baseline. A view within a heading round
/// trip's `f32` resolution of the prior value keeps that exact value, so an
/// aligned view never invents a tiny new sample. Without an aim the kept
/// heading stays.
#[must_use]
pub fn mouse_heading(facts: MouseHeadingFacts) -> Option<f32> {
    if !facts.snapshots || !facts.allowed {
        return None;
    }
    let Some(aim) = facts.aim else {
        return facts.kept;
    };
    Some(
        facts
            .kept
            .or(facts.player)
            .filter(|prior| arc(*prior, aim).abs() <= 512.0 * f32::EPSILON)
            .unwrap_or(aim),
    )
}

/// The mouse's turn owed to the wire after this frame, in heading units: the
/// turn so far and this frame's `yaw` in radians, held within `limit` either
/// way. With no yaw to take, nothing is owed.
#[must_use]
pub fn mouse_turn(owed: f32, yaw: Option<f32>, limit: f32) -> f32 {
    yaw.map_or(0.0, |yaw| {
        (owed + yaw * (512.0 / std::f32::consts::TAU)).clamp(-limit, limit)
    })
}

/// What [`autorun`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutorunFacts {
    /// The movement keys are the player's this frame.
    pub focused: bool,
    /// The autorun key was pressed this frame.
    pub toggled: bool,
    /// Forward or back was pressed this frame.
    pub stepped: bool,
    /// The player's posture changed since the last frame, theirs or the
    /// server's, or a known posture became unknown.
    pub posture_changed: bool,
    /// The posture lets autorun stay latched: standing or unknown, lying
    /// where the program holds a lying player still, or ducking where the
    /// program moves a ducking player.
    pub may_latch: bool,
}

/// The autorun latch after this frame's presses. The key toggles it while
/// the movement keys are the player's; forward, back or any change of
/// posture clears it; and it never stays set in a posture that cannot keep
/// it, so autorun pressed while sitting is dropped the same frame.
#[must_use]
pub const fn autorun(latched: bool, facts: AutorunFacts) -> bool {
    let latched = if facts.focused && facts.toggled {
        !latched
    } else if facts.stepped || facts.posture_changed {
        false
    } else {
        latched
    };
    latched && facts.may_latch
}

/// What a frame knows about the water the player may swim.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaterFacts {
    /// The installed client's water is read.
    pub read: bool,
    /// The player flies.
    pub flying: bool,
    /// The session offers swimming.
    pub offered: bool,
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// A stun holds the player.
    pub stunned: bool,
}

/// What the frame does about water.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Water {
    /// The player may swim: a flier does not, nor does anyone where the
    /// water is unread or the session offers no swimming.
    pub enabled: bool,
    /// The wade at a shoreline goes on. It starts over when the player
    /// cannot swim, when the keys are not theirs, and under a stun.
    pub keeps_shoreline: bool,
}

/// Decides whether the player may swim this frame and whether a wade at a
/// shoreline goes on.
#[must_use]
pub const fn water(facts: WaterFacts) -> Water {
    let enabled = facts.read && !facts.flying && facts.offered;
    Water {
        enabled,
        keeps_shoreline: enabled && facts.focused && !facts.stunned,
    }
}

/// Whether this frame's moves are the player's own, which meet lava as the
/// program's do, and not a follow's or a script route's, which this client
/// keeps out of it. A body already in lava swims it whatever moves it, so
/// a follow or a route started there carries it out.
#[must_use]
pub const fn own_moves(in_lava: bool, following: bool, script_routing: bool) -> bool {
    in_lava || !following && !script_routing
}

/// What a frame knows when the jump key is read.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JumpFacts {
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The jump key was pressed this frame.
    pub pressed: bool,
    /// The player flies.
    pub flying: bool,
    /// The player swims.
    pub swimming: bool,
    /// The player wades at a shoreline.
    pub shoreline: bool,
    /// The world says the player is stunned.
    pub stunned: bool,
    /// The player lies where the program holds a lying player still
    /// ([`Posture::lying`]).
    pub lying: bool,
    /// The player's posture, if the world reports one.
    pub posture: Option<PostureState>,
    /// The generation's jump waits on the can-move flag, which only standing
    /// and ducking pass.
    pub only_standing_or_ducking: bool,
    /// The player is rooted: their granted speed is zero.
    pub rooted: bool,
    /// The generation's program lets a rooted player jump.
    pub root_jumps: bool,
    /// The frame can rise and fall.
    pub airborne: bool,
    /// A jump's wind-up is under way or just ended.
    pub crouching: bool,
    /// The session offers jumping.
    pub offered: bool,
    /// The last jump was too recent for the installed client.
    pub too_soon: bool,
    /// The player's endurance is too low to jump.
    pub too_tired: bool,
}

/// What the jump key does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// Nothing: no press, or one the frame drops without a word.
    None,
    /// The press is dropped: too soon after the last jump.
    TooSoon,
    /// The press is dropped, and the player is told they are too tired.
    TooTired,
    /// The jump starts.
    Launch,
}

/// Decides what a press of the jump key does. A flier, a swimmer, a wader,
/// a stunned, lying, seated or looting player and a rooted one where the
/// program refuses it do not jump, and nothing stands a seated player for
/// it. A press that could jump is still dropped too soon after the last, and
/// after that when the player is too tired.
#[must_use]
pub const fn jump(facts: JumpFacts) -> Jump {
    let seated = facts.only_standing_or_ducking
        && matches!(
            facts.posture,
            Some(PostureState::Sitting | PostureState::Looting)
        );
    let rooted_still = facts.rooted && !facts.root_jumps;
    let may = facts.focused
        && !facts.flying
        && !facts.swimming
        && !facts.shoreline
        && !facts.stunned
        && !facts.lying
        && !seated
        && !rooted_still
        && facts.pressed
        && facts.airborne
        && !facts.crouching
        && facts.offered;
    if !may {
        Jump::None
    } else if facts.too_soon {
        Jump::TooSoon
    } else if facts.too_tired {
        Jump::TooTired
    } else {
        Jump::Launch
    }
}

/// What a frame knows when it reads the turn keys.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnKeysFacts {
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The player lies where the program holds a lying player still
    /// ([`Posture::lying`]).
    pub lying: bool,
    /// Melee positioning locks the camera.
    pub camera_locked: bool,
    /// The look button is held.
    pub look_held: bool,
}

/// What the turn keys do this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnKeys {
    /// The turn keys are read: the movement keys are the player's, and the
    /// mouse does not hold the look in a view the camera is free in.
    pub read: bool,
    /// A turn may run: the keys are read and the player does not lie where
    /// the program holds a lying player still.
    pub turns: bool,
}

/// Decides whether the turn keys are read and may turn the player. While
/// the look button is held they strafe, unless melee positioning locks the
/// camera.
#[must_use]
pub const fn turn_keys(facts: TurnKeysFacts) -> TurnKeys {
    let read = facts.focused && (facts.camera_locked || !facts.look_held);
    TurnKeys {
        read,
        turns: read && !facts.lying,
    }
}

/// Whether this frame's input takes melee positioning's hold on the player:
/// autorun does whoever holds the keys, and so does `stepping`, a forward or
/// back input by key or by both mouse buttons, while the movement keys are
/// the player's.
#[must_use]
pub const fn breaks_hold(autorun: bool, focused: bool, stepping: bool) -> bool {
    autorun || focused && stepping
}

/// What a frame knows when it decides whether the player moves by hand.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManualFacts {
    /// This frame's input took melee positioning's hold ([`breaks_hold`]).
    pub broke_hold: bool,
    /// A script holds movement keys.
    pub script_active: bool,
    /// The script's keys are only those melee positioning reads as its own.
    pub script_orbit_keys: bool,
    /// Melee positioning holds the player's place.
    pub orbiting: bool,
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// A movement key is held or its tap is still buffered, or the mouse
    /// steers in a view the camera does not lock.
    pub requested: bool,
    /// Jump or duck is held.
    pub stance_key: bool,
    /// Melee positioning does not lock the camera.
    pub free_camera: bool,
    /// The look button is held.
    pub look_held: bool,
    /// The mouse aims off the player's heading.
    pub aiming: bool,
    /// The mouse still owes the wire a turn.
    pub mouse_turning: bool,
    /// The heading the mouse holds is not the player's.
    pub heading_off: bool,
    /// A released turn key still turns the player.
    pub released_turn: bool,
    /// The walk key was pressed this frame.
    pub walk_pressed: bool,
    /// A script faces the player.
    pub script_faces: bool,
}

/// Whether the player moves by hand this frame, which takes the input from
/// melee positioning. Input that broke its hold is by hand, and so are a
/// script's keys unless positioning holds the player and the keys are only
/// its own. With the keys theirs, the player is also by hand on a held or
/// buffered movement key or a turn still running out (neither while
/// positioning holds, where the side keys are its own), on jump or duck, on
/// the mouse steering a free camera, on a press of walk and under a script's
/// facing.
#[must_use]
pub const fn manual(facts: ManualFacts) -> bool {
    let mouse = facts.free_camera
        && (facts.look_held || facts.aiming || facts.mouse_turning || facts.heading_off);
    let free_keys = !facts.orbiting && (facts.requested || facts.released_turn);
    facts.broke_hold
        || facts.script_active && !(facts.orbiting && facts.script_orbit_keys)
        || facts.focused
            && (free_keys || facts.stance_key || mouse || facts.walk_pressed || facts.script_faces)
}

/// What a frame knows of the player's state when melee positioning asks to
/// move them.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeleeStateFacts {
    /// The player stands ([`Posture::standing`]).
    pub standing: bool,
    /// The world says the player is stunned.
    pub stunned: bool,
    /// The player flies.
    pub flying: bool,
    /// The player swims.
    pub swimming: bool,
    /// The player camps.
    pub camping: bool,
    /// A cast holds the player's actions.
    pub casting: bool,
    /// A question waits for the player's answer, or their answer for the
    /// server.
    pub asked: bool,
    /// A jump is under way.
    pub jumping: bool,
    /// A jump's wind-up is under way or just ended.
    pub crouching: bool,
    /// The player rides a lift.
    pub riding: bool,
    /// The player is aboard a boat, by the wire or by sight.
    pub boating: bool,
    /// The player rises or falls, or has not yet landed from a peak.
    pub airborne: bool,
}

/// Whether the player's state holds melee positioning still. It moves only
/// a standing player on the ground who is free to act: not one stunned,
/// flying, swimming, camping, casting, answering a question, jumping,
/// riding or in the air.
#[must_use]
pub const fn melee_state_holds(facts: MeleeStateFacts) -> bool {
    !facts.standing
        || facts.stunned
        || facts.flying
        || facts.swimming
        || facts.camping
        || facts.casting
        || facts.asked
        || facts.jumping
        || facts.crouching
        || facts.riding
        || facts.boating
        || facts.airborne
}

/// What a frame knows when it decides, before it reads a direction, whether
/// melee positioning may keep the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeleeContextFacts {
    /// Melee positioning is on, an attack is asked for in this session, and
    /// the session offers departures, movement and combat.
    pub enabled: bool,
    /// The player is rooted: their granted speed is zero.
    pub rooted: bool,
    /// The player's state.
    pub state: MeleeStateFacts,
}

/// Whether melee positioning is held still this frame: it is off, the
/// player is rooted, or their state holds it ([`melee_state_holds`]).
#[must_use]
pub const fn melee_context_holds(facts: MeleeContextFacts) -> bool {
    !facts.enabled || facts.rooted || melee_state_holds(facts.state)
}

/// Who moves the player in a fight this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeleeTurn {
    /// Someone else owns the input: the player by hand or a follow, or the
    /// session has no positioning to offer. Positioning yields and waits out
    /// its delay before it resumes.
    Yields,
    /// The player's state holds positioning still ([`melee_context_holds`]).
    Held,
    /// Positioning may move the player.
    Free,
}

/// Decides who moves the player in a fight: whether they move by hand
/// ([`manual`]), whether the session has positioning to offer
/// ([`Keys::melee`]), whether a follow is under way, and the player's state.
/// An owner of the input comes before the player's state, so positioning
/// yields to a hand on the keys even where it could not have moved anyway.
#[must_use]
pub const fn melee_turn(
    manual: bool,
    available: bool,
    following: bool,
    context: MeleeContextFacts,
) -> MeleeTurn {
    if manual || !available || following {
        MeleeTurn::Yields
    } else if melee_context_holds(context) {
        MeleeTurn::Held
    } else {
        MeleeTurn::Free
    }
}

/// What a frame knows when melee positioning is about to steer the player,
/// after the frame's own input has been read.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeleeSteeringFacts {
    /// Melee positioning is on ([`MeleeContextFacts::enabled`]) and holds
    /// the player's place.
    pub on: bool,
    /// The player moves by hand ([`manual`]).
    pub manual: bool,
    /// The session has positioning to offer ([`Keys::melee`]).
    pub available: bool,
    /// A follow is under way.
    pub following: bool,
    /// The player's state as it is now, after this frame's jump and
    /// posture.
    pub state: MeleeStateFacts,
    /// A placement the server sent still holds the player.
    pub placement_blocked: bool,
    /// The session refused the last sample and has not taken one since.
    pub refused: bool,
}

/// What melee positioning does about steering the player this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeleeSteering {
    /// Nothing: it is off or does not hold the player's place.
    Off,
    /// Someone else owns the input; it yields and steers nothing.
    Yields,
    /// The player's state, a placement or a refused sample holds it; it is
    /// suspended and steers nothing.
    Held,
    /// It steers the player.
    Steers,
}

/// Decides whether melee positioning steers the player. Being off comes
/// first, then an owner of the input, then what holds the player; a root
/// does not hold it here, so a rooted player is still turned to face.
#[must_use]
pub const fn melee_steering(facts: MeleeSteeringFacts) -> MeleeSteering {
    if !facts.on {
        MeleeSteering::Off
    } else if facts.manual || !facts.available || facts.following {
        MeleeSteering::Yields
    } else if melee_state_holds(facts.state) || facts.placement_blocked || facts.refused {
        MeleeSteering::Held
    } else {
        MeleeSteering::Steers
    }
}

/// Whether the side keys melee positioning reads are kept from the ordinary
/// controller this frame: while positioning holds the player and they are
/// not moving by hand, a cast that holds actions or an open question
/// (`busy`) must not replay those keys as a strafe.
#[must_use]
pub const fn orbit_input_paused(orbiting: bool, manual: bool, busy: bool) -> bool {
    orbiting && !manual && busy
}

/// What a frame knows of the held input clear surface motion follows.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceKeysFacts {
    /// Autorun is latched.
    pub autorun: bool,
    /// Both mouse buttons are held.
    pub mouse_run: bool,
    /// A forward, back, strafe or camera-relative movement key is held.
    pub travel: bool,
    /// The jump key is held.
    pub jump: bool,
    /// The duck key is held.
    pub duck: bool,
}

/// Whether the held input is one clear surface motion follows: travel by
/// autorun, both mouse buttons or a movement key, with neither jump nor
/// duck held.
#[must_use]
pub const fn surface_input(facts: SurfaceKeysFacts) -> bool {
    (facts.autorun || facts.mouse_run || facts.travel) && !facts.jump && !facts.duck
}

/// What a frame knows when it decides whether a run of surface trials goes
/// on.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceRunFacts {
    /// The player may swim ([`Water::enabled`]).
    pub water: bool,
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The player stands ([`Posture::standing`]).
    pub standing: bool,
    /// A stun holds the player.
    pub stunned: bool,
    /// The held input is one clear surface motion follows
    /// ([`surface_input`]).
    pub input: bool,
}

/// Whether a run of surface trials goes on. It pauses when the player
/// cannot swim, when the keys are not theirs, when they do not stand,
/// while a stun holds them and without input it follows.
#[must_use]
pub const fn surface_continues(facts: SurfaceRunFacts) -> bool {
    facts.water && facts.focused && facts.standing && !facts.stunned && facts.input
}

/// What a frame knows when it decides whether to try clear surface motion.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceFacts {
    /// The player may swim ([`Water::enabled`]).
    pub water: bool,
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The player stands ([`Posture::standing`]).
    pub standing: bool,
    /// The held input is one it follows ([`surface_input`]).
    pub input: bool,
    /// The world says the player is stunned.
    pub stunned: bool,
    /// A placement the server sent still holds the player.
    pub placement_blocked: bool,
    /// The player flies.
    pub flying: bool,
    /// The frame's move is forward, backward, a walk or a strafe, and it has
    /// a direction.
    pub travelling: bool,
    /// A follow moves the player this frame, or one is under way.
    pub following: bool,
    /// A script's route moves the player.
    pub script_routing: bool,
    /// A jump is under way.
    pub jumping: bool,
    /// A jump's wind-up is under way or just ended.
    pub crouching: bool,
    /// The player is aboard a boat, by the wire or by sight.
    pub boating: bool,
    /// The player rides a lift.
    pub riding: bool,
    /// The player wades at a shoreline.
    pub shoreline: bool,
    /// A jump out of the water was too recent.
    pub water_jump_recent: bool,
    /// The last surface hop was too recent.
    pub hop_recent: bool,
    /// The run speed option is at the program's own speed.
    pub normal_speed: bool,
    /// The player walks on water by this client's option, where the session
    /// allows departures.
    pub walks_on_water: bool,
}

/// Whether the frame tries clear surface motion: a standing player who may
/// swim, travelling by their own held input at the program's speed, held
/// by no placement and carried by nothing else, neither too soon after a
/// jump out of the water nor after the last surface hop.
#[must_use]
pub const fn surface_eligible(facts: SurfaceFacts) -> bool {
    facts.water
        && facts.focused
        && facts.standing
        && facts.input
        && !facts.stunned
        && !facts.placement_blocked
        && !facts.flying
        && facts.travelling
        && !facts.following
        && !facts.script_routing
        && !facts.jumping
        && !facts.crouching
        && !facts.boating
        && !facts.riding
        && !facts.shoreline
        && !facts.water_jump_recent
        && !facts.hop_recent
        && facts.normal_speed
        && !facts.walks_on_water
}

/// What a frame knows when it decides whether the ground frame, the read
/// recurrence of ordinary ground movement, runs it.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroundFrameFacts {
    /// Melee positioning waits to move the player.
    pub melee_waiting: bool,
    /// The frame has a clock.
    pub timed: bool,
    /// The installed client's ground frames have a read recurrence, and the
    /// session's generation is the one it was read for.
    pub read: bool,
    /// The movement keys are the player's this frame ([`Keys::focused`]).
    pub focused: bool,
    /// The player stands ([`Posture::standing`]).
    pub standing: bool,
    /// The player lies where the program holds a lying player still
    /// ([`Posture::lying`]).
    pub lying: bool,
    /// The player flies.
    pub flying: bool,
    /// The player swims.
    pub swimming: bool,
    /// The player wades at a shoreline.
    pub shoreline: bool,
    /// A stun holds the player.
    pub stunned: bool,
    /// A speed grant arrived inside the span and is not yet applied whole.
    pub straddling: bool,
    /// A follow is under way.
    pub following: bool,
    /// A script's route moves the player.
    pub script_routing: bool,
    /// A script holds keys.
    pub script_keys: bool,
    /// A script faces the player.
    pub script_faces: bool,
    /// A landing's cost still waits to be told.
    pub unreported: bool,
    /// A jump is under way.
    pub jumping: bool,
    /// A jump's wind-up is under way or just ended.
    pub crouching: bool,
    /// A pad's landing is pending.
    pub pad: bool,
    /// The player rides a lift.
    pub riding: bool,
    /// The player is aboard a boat, by the wire or by sight, or a boat's
    /// endpoint waits for its movement result.
    pub boating: bool,
    /// The player rises or falls, or has not yet landed from a peak.
    pub airborne: bool,
    /// The run speed option is at the program's own speed.
    pub normal_speed: bool,
}

/// Whether the ground frame runs this frame: a standing player on the
/// ground at the keys, moved by nothing but their own hands at the
/// program's speed, where the recurrence is read and nothing is in flight
/// between the client and the server that the ordinary path still owes.
#[must_use]
pub const fn ground_frame(facts: GroundFrameFacts) -> bool {
    !facts.melee_waiting
        && facts.timed
        && facts.read
        && facts.focused
        && facts.standing
        && !facts.lying
        && !facts.flying
        && !facts.swimming
        && !facts.shoreline
        && !facts.stunned
        && !facts.straddling
        && !facts.following
        && !facts.script_routing
        && !facts.script_keys
        && !facts.script_faces
        && !facts.unreported
        && !facts.jumping
        && !facts.crouching
        && !facts.pad
        && !facts.riding
        && !facts.boating
        && !facts.airborne
        && facts.normal_speed
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYING: EntryFacts = EntryFacts {
        unconscious: false,
        online: true,
        connected: true,
        dead: false,
        arrival_held: false,
        on_pad: false,
    };

    const QUIET: AutorunFacts = AutorunFacts {
        focused: true,
        toggled: false,
        stepped: false,
        posture_changed: false,
        may_latch: true,
    };

    const AT_THE_KEYS: KeysFacts = KeysFacts {
        native: true,
        script_walk: false,
        automatic: true,
        detached: false,
        stunned: false,
        granted: true,
    };

    const UPRIGHT: PostureFacts = PostureFacts {
        posture: Some(PostureState::Standing),
        seen: Some(PostureState::Standing),
        changes: 3,
        seen_changes: 3,
        holds_lying_still: true,
        moves_ducked: true,
    };

    const BY_HAND: SteeringFacts = SteeringFacts {
        focused: true,
        lying: false,
        first_person: false,
        script_faces: false,
        script_guides: false,
        script_turns: false,
        look_held: false,
        following: false,
        aim_interrupted: false,
    };

    const LOOKING: MouseHeadingFacts = MouseHeadingFacts {
        snapshots: true,
        allowed: true,
        aim: Some(100.0),
        kept: None,
        player: Some(40.0),
    };

    #[test]
    fn the_keys_are_the_players_or_a_scripts_walk() {
        assert_eq!(
            keys(AT_THE_KEYS),
            Keys {
                focused: true,
                melee: true
            }
        );
        let typing_while_a_script_walks = KeysFacts {
            native: false,
            script_walk: true,
            automatic: false,
            ..AT_THE_KEYS
        };
        assert_eq!(
            keys(typing_while_a_script_walks),
            Keys {
                focused: true,
                melee: false
            }
        );
    }

    #[test]
    fn melee_positioning_runs_in_an_unfocused_window() {
        let unfocused = KeysFacts {
            native: false,
            ..AT_THE_KEYS
        };
        assert_eq!(
            keys(unfocused),
            Keys {
                focused: false,
                melee: true
            }
        );
    }

    #[test]
    fn a_detached_camera_a_stun_or_no_ground_speed_takes_the_keys_from_everyone() {
        for facts in [
            KeysFacts {
                detached: true,
                ..AT_THE_KEYS
            },
            KeysFacts {
                stunned: true,
                ..AT_THE_KEYS
            },
            KeysFacts {
                granted: false,
                ..AT_THE_KEYS
            },
        ] {
            let all = KeysFacts {
                script_walk: true,
                ..facts
            };
            assert_eq!(
                keys(all),
                Keys {
                    focused: false,
                    melee: false
                }
            );
        }
    }

    #[test]
    fn a_standing_or_unknown_posture_stands_and_keeps_the_latch() {
        for posture in [Some(PostureState::Standing), None] {
            let known = posture.is_some();
            let verdict = super::posture(PostureFacts {
                posture,
                seen: posture,
                ..UPRIGHT
            });
            assert_eq!(
                verdict,
                Posture {
                    standing: true,
                    lying: false,
                    ducked: false,
                    changed: false,
                    may_latch: true
                },
                "known: {known}"
            );
        }
    }

    #[test]
    fn lying_holds_still_only_where_the_program_holds_a_lying_player() {
        let lying = PostureFacts {
            posture: Some(PostureState::Lying),
            seen: Some(PostureState::Lying),
            ..UPRIGHT
        };
        let held = super::posture(lying);
        assert!(held.lying && held.may_latch && !held.standing);
        let free = super::posture(PostureFacts {
            holds_lying_still: false,
            ..lying
        });
        assert!(!free.lying && !free.may_latch && !free.standing);
    }

    #[test]
    fn ducking_keeps_the_latch_only_where_the_program_moves_ducked() {
        let ducking = PostureFacts {
            posture: Some(PostureState::Ducking),
            seen: Some(PostureState::Ducking),
            ..UPRIGHT
        };
        let moved = super::posture(ducking);
        assert!(moved.ducked && moved.may_latch);
        let held = super::posture(PostureFacts {
            moves_ducked: false,
            ..ducking
        });
        assert!(!held.ducked && !held.may_latch);
        assert!(!super::posture(ducking).standing);
    }

    #[test]
    fn sitting_neither_stands_nor_keeps_the_latch() {
        let verdict = super::posture(PostureFacts {
            posture: Some(PostureState::Sitting),
            seen: Some(PostureState::Sitting),
            ..UPRIGHT
        });
        assert_eq!(
            verdict,
            Posture {
                standing: false,
                lying: false,
                ducked: false,
                changed: false,
                may_latch: false
            }
        );
    }

    #[test]
    fn a_counted_change_or_a_posture_lost_is_a_change() {
        // A sit and a stand between two frames leave the posture as it was.
        assert!(
            super::posture(PostureFacts {
                changes: 5,
                ..UPRIGHT
            })
            .changed
        );
        assert!(
            super::posture(PostureFacts {
                posture: None,
                ..UPRIGHT
            })
            .changed
        );
        // A posture first learned without a counted change is the one the
        // player entered with.
        assert!(
            !super::posture(PostureFacts {
                seen: None,
                ..UPRIGHT
            })
            .changed
        );
    }

    #[test]
    fn the_mouse_steers_a_focused_player_nothing_else_steers() {
        assert_eq!(
            steering(BY_HAND),
            Steering {
                script_facing: false,
                script_guidance: false,
                script_turn: false,
                mouse: true
            }
        );
        for facts in [
            SteeringFacts {
                focused: false,
                ..BY_HAND
            },
            SteeringFacts {
                following: true,
                ..BY_HAND
            },
            SteeringFacts {
                aim_interrupted: true,
                ..BY_HAND
            },
        ] {
            assert!(!steering(facts).mouse);
        }
    }

    #[test]
    fn a_scripts_facing_or_turn_keys_take_the_heading_from_the_mouse() {
        let facing = steering(SteeringFacts {
            script_faces: true,
            ..BY_HAND
        });
        assert!(facing.script_facing && !facing.mouse);
        let turning = steering(SteeringFacts {
            script_turns: true,
            ..BY_HAND
        });
        assert!(turning.script_turn && !turning.mouse);
        // The turn keys are a script's own even while the keys are not the
        // player's; its facing is not.
        let unfocused = steering(SteeringFacts {
            focused: false,
            script_faces: true,
            script_turns: true,
            ..BY_HAND
        });
        assert!(unfocused.script_turn && !unfocused.script_facing);
    }

    #[test]
    fn a_held_look_takes_guidance_unless_the_script_also_faces() {
        let guided = SteeringFacts {
            script_guides: true,
            ..BY_HAND
        };
        assert!(steering(guided).script_guidance);
        let looking = SteeringFacts {
            look_held: true,
            ..guided
        };
        assert!(!steering(looking).script_guidance);
        assert!(
            steering(SteeringFacts {
                script_faces: true,
                ..looking
            })
            .script_guidance
        );
        assert!(
            !steering(SteeringFacts {
                focused: false,
                ..guided
            })
            .script_guidance
        );
    }

    #[test]
    fn a_lying_player_is_turned_by_no_script_and_by_the_mouse_in_chase_views_only() {
        let lying = SteeringFacts {
            lying: true,
            script_faces: true,
            script_guides: true,
            script_turns: true,
            ..BY_HAND
        };
        assert_eq!(
            steering(lying),
            Steering {
                script_facing: false,
                script_guidance: false,
                script_turn: false,
                mouse: true
            }
        );
        assert!(
            !steering(SteeringFacts {
                first_person: true,
                ..lying
            })
            .mouse
        );
    }

    #[test]
    fn an_arc_is_the_shortest_signed_turn() {
        assert!((arc(10.0, 30.0) - 20.0).abs() < f32::EPSILON);
        assert!((arc(30.0, 10.0) + 20.0).abs() < f32::EPSILON);
        assert!((arc(500.0, 10.0) - 22.0).abs() < f32::EPSILON);
        assert!((arc(10.0, 500.0) + 22.0).abs() < f32::EPSILON);
        assert!((arc(0.0, 256.0) + 256.0).abs() < f32::EPSILON);
    }

    #[test]
    fn acquiring_a_look_turns_the_player_to_the_camera() {
        assert_eq!(mouse_heading(LOOKING), Some(100.0));
        // The kept heading, not the player's, is the baseline once there is one.
        assert_eq!(
            mouse_heading(MouseHeadingFacts {
                kept: Some(70.0),
                ..LOOKING
            }),
            Some(100.0)
        );
    }

    #[test]
    fn an_aligned_view_keeps_the_exact_prior_heading() {
        let near = 100.0 + 256.0 * f32::EPSILON;
        assert_eq!(
            mouse_heading(MouseHeadingFacts {
                aim: Some(near),
                kept: Some(100.0),
                ..LOOKING
            }),
            Some(100.0)
        );
        assert_eq!(
            mouse_heading(MouseHeadingFacts {
                aim: Some(near),
                kept: None,
                player: Some(100.0),
                ..LOOKING
            }),
            Some(100.0)
        );
    }

    #[test]
    fn the_kept_heading_stays_without_an_aim_and_goes_when_the_mouse_may_not_turn() {
        let kept = MouseHeadingFacts {
            aim: None,
            kept: Some(70.0),
            ..LOOKING
        };
        assert_eq!(mouse_heading(kept), Some(70.0));
        for facts in [
            MouseHeadingFacts {
                snapshots: false,
                ..kept
            },
            MouseHeadingFacts {
                allowed: false,
                ..kept
            },
            MouseHeadingFacts {
                allowed: false,
                ..LOOKING
            },
        ] {
            assert_eq!(mouse_heading(facts), None);
        }
    }

    #[test]
    fn the_mouse_turn_adds_up_within_its_limit_and_clears_without_a_yaw() {
        let quarter = std::f32::consts::FRAC_PI_2;
        assert!((mouse_turn(0.0, Some(quarter), 200.0) - 128.0).abs() < 1e-3);
        assert!((mouse_turn(100.0, Some(quarter), 200.0) - 200.0).abs() < f32::EPSILON);
        assert!((mouse_turn(-100.0, Some(-quarter), 200.0) + 200.0).abs() < f32::EPSILON);
        assert!(mouse_turn(150.0, None, 200.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_connected_living_player_off_a_pad_moves() {
        assert_eq!(entry(PLAYING), Entry::Open);
    }

    #[test]
    fn unconsciousness_comes_before_every_other_gate() {
        for facts in [
            EntryFacts {
                unconscious: true,
                ..PLAYING
            },
            EntryFacts {
                unconscious: true,
                online: false,
                connected: false,
                dead: true,
                arrival_held: true,
                on_pad: true,
            },
        ] {
            assert_eq!(entry(facts), Entry::Unconscious);
        }
    }

    #[test]
    fn each_missing_world_fact_withdraws_movement_even_on_a_pad() {
        for facts in [
            EntryFacts {
                online: false,
                ..PLAYING
            },
            EntryFacts {
                connected: false,
                ..PLAYING
            },
            EntryFacts {
                dead: true,
                ..PLAYING
            },
            EntryFacts {
                arrival_held: true,
                ..PLAYING
            },
        ] {
            assert_eq!(entry(facts), Entry::Withdrawn);
            assert_eq!(
                entry(EntryFacts {
                    on_pad: true,
                    ..facts
                }),
                Entry::Withdrawn
            );
        }
    }

    #[test]
    fn a_pad_owns_the_frame_of_a_playing_character() {
        assert_eq!(
            entry(EntryFacts {
                on_pad: true,
                ..PLAYING
            }),
            Entry::Pad
        );
    }

    #[test]
    fn the_key_toggles_the_latch_only_while_the_keys_are_the_players() {
        let pressed = AutorunFacts {
            toggled: true,
            ..QUIET
        };
        assert!(autorun(false, pressed));
        assert!(!autorun(true, pressed));
        let unfocused = AutorunFacts {
            focused: false,
            ..pressed
        };
        assert!(!autorun(false, unfocused));
        assert!(autorun(true, unfocused));
    }

    #[test]
    fn forward_back_or_a_posture_change_clears_the_latch() {
        for facts in [
            AutorunFacts {
                stepped: true,
                ..QUIET
            },
            AutorunFacts {
                posture_changed: true,
                ..QUIET
            },
        ] {
            assert!(!autorun(true, facts));
        }
        assert!(autorun(true, QUIET));
        assert!(!autorun(false, QUIET));
    }

    #[test]
    fn the_key_wins_over_a_step_or_a_posture_change_in_its_frame() {
        let facts = AutorunFacts {
            toggled: true,
            stepped: true,
            posture_changed: true,
            ..QUIET
        };
        assert!(autorun(false, facts));
        assert!(!autorun(true, facts));
    }

    #[test]
    fn a_posture_that_cannot_keep_the_latch_drops_it_the_same_frame() {
        let sitting = AutorunFacts {
            may_latch: false,
            ..QUIET
        };
        assert!(!autorun(true, sitting));
        assert!(!autorun(
            false,
            AutorunFacts {
                toggled: true,
                ..sitting
            }
        ));
    }

    const WET: WaterFacts = WaterFacts {
        read: true,
        flying: false,
        offered: true,
        focused: true,
        stunned: false,
    };

    #[test]
    fn a_flier_or_an_unread_or_unoffered_water_does_not_swim() {
        assert_eq!(
            water(WET),
            Water {
                enabled: true,
                keeps_shoreline: true
            }
        );
        for facts in [
            WaterFacts { read: false, ..WET },
            WaterFacts {
                flying: true,
                ..WET
            },
            WaterFacts {
                offered: false,
                ..WET
            },
        ] {
            assert_eq!(
                water(facts),
                Water {
                    enabled: false,
                    keeps_shoreline: false
                },
                "{facts:?}"
            );
        }
    }

    #[test]
    fn a_wade_starts_over_without_the_keys_or_under_a_stun() {
        for facts in [
            WaterFacts {
                focused: false,
                ..WET
            },
            WaterFacts {
                stunned: true,
                ..WET
            },
        ] {
            assert_eq!(
                water(facts),
                Water {
                    enabled: true,
                    keeps_shoreline: false
                },
                "{facts:?}"
            );
        }
    }

    #[test]
    fn a_follow_or_a_route_is_not_the_players_own_move_unless_already_in_lava() {
        assert!(own_moves(false, false, false));
        assert!(!own_moves(false, true, false));
        assert!(!own_moves(false, false, true));
        assert!(own_moves(true, true, true));
    }

    const LEAP: JumpFacts = JumpFacts {
        focused: true,
        pressed: true,
        flying: false,
        swimming: false,
        shoreline: false,
        stunned: false,
        lying: false,
        posture: Some(PostureState::Standing),
        only_standing_or_ducking: true,
        rooted: false,
        root_jumps: false,
        airborne: true,
        crouching: false,
        offered: true,
        too_soon: false,
        too_tired: false,
    };

    #[test]
    fn a_free_press_jumps_and_each_hold_on_the_player_drops_it() {
        assert_eq!(jump(LEAP), Jump::Launch);
        for facts in [
            JumpFacts {
                focused: false,
                ..LEAP
            },
            JumpFacts {
                pressed: false,
                ..LEAP
            },
            JumpFacts {
                flying: true,
                ..LEAP
            },
            JumpFacts {
                swimming: true,
                ..LEAP
            },
            JumpFacts {
                shoreline: true,
                ..LEAP
            },
            JumpFacts {
                stunned: true,
                ..LEAP
            },
            JumpFacts {
                lying: true,
                ..LEAP
            },
            JumpFacts {
                airborne: false,
                ..LEAP
            },
            JumpFacts {
                crouching: true,
                ..LEAP
            },
            JumpFacts {
                offered: false,
                ..LEAP
            },
        ] {
            assert_eq!(jump(facts), Jump::None, "{facts:?}");
        }
    }

    #[test]
    fn a_seated_player_or_a_looter_jumps_only_where_the_gate_is_not_the_can_move_flag() {
        for posture in [PostureState::Sitting, PostureState::Looting] {
            let seated = JumpFacts {
                posture: Some(posture),
                ..LEAP
            };
            assert_eq!(jump(seated), Jump::None, "{posture:?}");
            assert_eq!(
                jump(JumpFacts {
                    only_standing_or_ducking: false,
                    ..seated
                }),
                Jump::Launch,
                "{posture:?}"
            );
        }
        // Ducking passes the flag, and so does a posture the world has not
        // reported.
        for posture in [Some(PostureState::Ducking), None] {
            assert_eq!(jump(JumpFacts { posture, ..LEAP }), Jump::Launch);
        }
    }

    #[test]
    fn a_rooted_player_jumps_only_where_the_program_lets_them() {
        let rooted = JumpFacts {
            rooted: true,
            ..LEAP
        };
        assert_eq!(jump(rooted), Jump::None);
        assert_eq!(
            jump(JumpFacts {
                root_jumps: true,
                ..rooted
            }),
            Jump::Launch
        );
    }

    #[test]
    fn a_press_that_could_jump_is_dropped_too_soon_before_it_is_too_tired() {
        let soon = JumpFacts {
            too_soon: true,
            too_tired: true,
            ..LEAP
        };
        assert_eq!(jump(soon), Jump::TooSoon);
        assert_eq!(
            jump(JumpFacts {
                too_soon: false,
                ..soon
            }),
            Jump::TooTired
        );
        // A press the frame drops anyway says nothing of either.
        assert_eq!(
            jump(JumpFacts {
                swimming: true,
                ..soon
            }),
            Jump::None
        );
    }

    const KEYS_AT_REST: ManualFacts = ManualFacts {
        broke_hold: false,
        script_active: false,
        script_orbit_keys: false,
        orbiting: false,
        focused: true,
        requested: false,
        stance_key: false,
        free_camera: true,
        look_held: false,
        aiming: false,
        mouse_turning: false,
        heading_off: false,
        released_turn: false,
        walk_pressed: false,
        script_faces: false,
    };

    const ON_THEIR_FEET: MeleeStateFacts = MeleeStateFacts {
        standing: true,
        stunned: false,
        flying: false,
        swimming: false,
        camping: false,
        casting: false,
        asked: false,
        jumping: false,
        crouching: false,
        riding: false,
        boating: false,
        airborne: false,
    };

    const IN_A_FIGHT: MeleeContextFacts = MeleeContextFacts {
        enabled: true,
        rooted: false,
        state: ON_THEIR_FEET,
    };

    const POSITIONING: MeleeSteeringFacts = MeleeSteeringFacts {
        on: true,
        manual: false,
        available: true,
        following: false,
        state: ON_THEIR_FEET,
        placement_blocked: false,
        refused: false,
    };

    const HELD_FORWARD: SurfaceKeysFacts = SurfaceKeysFacts {
        autorun: false,
        mouse_run: false,
        travel: true,
        jump: false,
        duck: false,
    };

    const AT_THE_SURFACE: SurfaceFacts = SurfaceFacts {
        water: true,
        focused: true,
        standing: true,
        input: true,
        stunned: false,
        placement_blocked: false,
        flying: false,
        travelling: true,
        following: false,
        script_routing: false,
        jumping: false,
        crouching: false,
        boating: false,
        riding: false,
        shoreline: false,
        water_jump_recent: false,
        hop_recent: false,
        normal_speed: true,
        walks_on_water: false,
    };

    #[test]
    fn autorun_breaks_the_hold_for_anyone_and_a_step_only_with_the_keys() {
        assert!(!breaks_hold(false, true, false));
        assert!(breaks_hold(true, false, false));
        assert!(breaks_hold(false, true, true));
        assert!(!breaks_hold(false, false, true));
    }

    #[test]
    fn keys_at_rest_are_not_by_hand_and_each_input_of_the_players_is() {
        assert!(!manual(KEYS_AT_REST));
        for facts in [
            ManualFacts {
                broke_hold: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                requested: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                released_turn: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                stance_key: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                walk_pressed: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                script_faces: true,
                ..KEYS_AT_REST
            },
        ] {
            assert!(manual(facts), "{facts:?}");
        }
    }

    #[test]
    fn held_keys_and_a_running_turn_stay_positionings_while_it_holds_the_player() {
        let orbiting = ManualFacts {
            orbiting: true,
            ..KEYS_AT_REST
        };
        assert!(!manual(ManualFacts {
            requested: true,
            released_turn: true,
            ..orbiting
        }));
        // Jump, duck, walk and a script's facing are the player's even then.
        for facts in [
            ManualFacts {
                stance_key: true,
                ..orbiting
            },
            ManualFacts {
                walk_pressed: true,
                ..orbiting
            },
            ManualFacts {
                script_faces: true,
                ..orbiting
            },
        ] {
            assert!(manual(facts), "{facts:?}");
        }
    }

    #[test]
    fn a_scripts_keys_are_by_hand_unless_they_are_positionings_own() {
        let script = ManualFacts {
            script_active: true,
            focused: false,
            ..KEYS_AT_REST
        };
        assert!(manual(script));
        assert!(manual(ManualFacts {
            script_orbit_keys: true,
            ..script
        }));
        assert!(manual(ManualFacts {
            orbiting: true,
            ..script
        }));
        assert!(!manual(ManualFacts {
            orbiting: true,
            script_orbit_keys: true,
            ..script
        }));
    }

    #[test]
    fn the_mouse_is_by_hand_only_where_the_camera_is_free() {
        for facts in [
            ManualFacts {
                look_held: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                aiming: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                mouse_turning: true,
                ..KEYS_AT_REST
            },
            ManualFacts {
                heading_off: true,
                ..KEYS_AT_REST
            },
        ] {
            assert!(manual(facts), "{facts:?}");
            assert!(
                !manual(ManualFacts {
                    free_camera: false,
                    ..facts
                }),
                "{facts:?}"
            );
        }
    }

    #[test]
    fn without_the_keys_only_a_broken_hold_or_a_script_is_by_hand() {
        let away = ManualFacts {
            focused: false,
            requested: true,
            stance_key: true,
            look_held: true,
            aiming: true,
            mouse_turning: true,
            heading_off: true,
            released_turn: true,
            walk_pressed: true,
            script_faces: true,
            ..KEYS_AT_REST
        };
        assert!(!manual(away));
        assert!(manual(ManualFacts {
            broke_hold: true,
            ..away
        }));
        assert!(manual(ManualFacts {
            script_active: true,
            ..away
        }));
    }

    #[test]
    fn each_hold_on_the_player_holds_melee_positioning() {
        assert!(!melee_state_holds(ON_THEIR_FEET));
        assert!(!melee_context_holds(IN_A_FIGHT));
        for state in [
            MeleeStateFacts {
                standing: false,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                stunned: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                flying: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                swimming: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                camping: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                casting: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                asked: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                jumping: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                crouching: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                riding: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                boating: true,
                ..ON_THEIR_FEET
            },
            MeleeStateFacts {
                airborne: true,
                ..ON_THEIR_FEET
            },
        ] {
            assert!(melee_state_holds(state), "{state:?}");
            assert!(
                melee_context_holds(MeleeContextFacts {
                    state,
                    ..IN_A_FIGHT
                }),
                "{state:?}"
            );
        }
        assert!(melee_context_holds(MeleeContextFacts {
            enabled: false,
            ..IN_A_FIGHT
        }));
        assert!(melee_context_holds(MeleeContextFacts {
            rooted: true,
            ..IN_A_FIGHT
        }));
    }

    #[test]
    fn positioning_steers_only_when_on_unowned_and_unheld() {
        let casting = MeleeStateFacts {
            casting: true,
            ..ON_THEIR_FEET
        };
        assert_eq!(melee_steering(POSITIONING), MeleeSteering::Steers);
        for facts in [
            MeleeSteeringFacts {
                state: casting,
                ..POSITIONING
            },
            MeleeSteeringFacts {
                placement_blocked: true,
                ..POSITIONING
            },
            MeleeSteeringFacts {
                refused: true,
                ..POSITIONING
            },
        ] {
            assert_eq!(melee_steering(facts), MeleeSteering::Held, "{facts:?}");
            // An owner of the input comes before what holds the player.
            for owned in [
                MeleeSteeringFacts {
                    manual: true,
                    ..facts
                },
                MeleeSteeringFacts {
                    available: false,
                    ..facts
                },
                MeleeSteeringFacts {
                    following: true,
                    ..facts
                },
            ] {
                assert_eq!(melee_steering(owned), MeleeSteering::Yields, "{owned:?}");
                assert_eq!(
                    melee_steering(MeleeSteeringFacts { on: false, ..owned }),
                    MeleeSteering::Off,
                    "{owned:?}"
                );
            }
        }
    }

    #[test]
    fn the_turn_keys_strafe_under_a_held_look_unless_the_camera_is_locked() {
        const AT_REST: TurnKeysFacts = TurnKeysFacts {
            focused: true,
            lying: false,
            camera_locked: false,
            look_held: false,
        };
        let turns = TurnKeys {
            read: true,
            turns: true,
        };
        let none = TurnKeys {
            read: false,
            turns: false,
        };
        let looking = TurnKeysFacts {
            look_held: true,
            ..AT_REST
        };
        assert_eq!(turn_keys(AT_REST), turns);
        assert_eq!(turn_keys(looking), none);
        assert_eq!(
            turn_keys(TurnKeysFacts {
                camera_locked: true,
                ..looking
            }),
            turns
        );
        assert_eq!(
            turn_keys(TurnKeysFacts {
                focused: false,
                camera_locked: true,
                ..AT_REST
            }),
            none
        );
        // A lying player's keys are read but turn nothing.
        assert_eq!(
            turn_keys(TurnKeysFacts {
                lying: true,
                ..AT_REST
            }),
            TurnKeys {
                read: true,
                turns: false,
            }
        );
    }

    #[test]
    fn an_owner_of_the_input_comes_before_the_players_state() {
        let held = MeleeContextFacts {
            rooted: true,
            ..IN_A_FIGHT
        };
        assert_eq!(melee_turn(false, true, false, IN_A_FIGHT), MeleeTurn::Free);
        assert_eq!(melee_turn(false, true, false, held), MeleeTurn::Held);
        for (manual, available, following) in [
            (true, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            for context in [IN_A_FIGHT, held] {
                assert_eq!(
                    melee_turn(manual, available, following, context),
                    MeleeTurn::Yields,
                    "{manual} {available} {following} {context:?}"
                );
            }
        }
    }

    #[test]
    fn a_cast_or_a_question_pauses_positionings_keys_only_while_it_holds_the_player() {
        assert!(orbit_input_paused(true, false, true));
        assert!(!orbit_input_paused(true, false, false));
        assert!(!orbit_input_paused(false, false, true));
        assert!(!orbit_input_paused(true, true, true));
    }

    #[test]
    fn travel_without_jump_or_duck_is_input_the_surface_follows() {
        let none = SurfaceKeysFacts {
            travel: false,
            ..HELD_FORWARD
        };
        assert!(surface_input(HELD_FORWARD));
        assert!(!surface_input(none));
        assert!(surface_input(SurfaceKeysFacts {
            autorun: true,
            ..none
        }));
        assert!(surface_input(SurfaceKeysFacts {
            mouse_run: true,
            ..none
        }));
        assert!(!surface_input(SurfaceKeysFacts {
            jump: true,
            ..HELD_FORWARD
        }));
        assert!(!surface_input(SurfaceKeysFacts {
            duck: true,
            ..HELD_FORWARD
        }));
    }

    #[test]
    fn a_run_of_surface_trials_pauses_on_each_missing_fact() {
        const RUNNING: SurfaceRunFacts = SurfaceRunFacts {
            water: true,
            focused: true,
            standing: true,
            stunned: false,
            input: true,
        };
        assert!(surface_continues(RUNNING));
        for facts in [
            SurfaceRunFacts {
                water: false,
                ..RUNNING
            },
            SurfaceRunFacts {
                focused: false,
                ..RUNNING
            },
            SurfaceRunFacts {
                standing: false,
                ..RUNNING
            },
            SurfaceRunFacts {
                stunned: true,
                ..RUNNING
            },
            SurfaceRunFacts {
                input: false,
                ..RUNNING
            },
        ] {
            assert!(!surface_continues(facts), "{facts:?}");
        }
    }

    #[test]
    fn each_missing_fact_refuses_the_surface_trial() {
        assert!(surface_eligible(AT_THE_SURFACE));
        for facts in [
            SurfaceFacts {
                water: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                focused: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                standing: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                input: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                stunned: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                placement_blocked: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                flying: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                travelling: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                following: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                script_routing: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                jumping: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                crouching: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                boating: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                riding: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                shoreline: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                water_jump_recent: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                hop_recent: true,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                normal_speed: false,
                ..AT_THE_SURFACE
            },
            SurfaceFacts {
                walks_on_water: true,
                ..AT_THE_SURFACE
            },
        ] {
            assert!(!surface_eligible(facts), "{facts:?}");
        }
    }

    const ON_THE_GROUND: GroundFrameFacts = GroundFrameFacts {
        melee_waiting: false,
        timed: true,
        read: true,
        focused: true,
        standing: true,
        lying: false,
        flying: false,
        swimming: false,
        shoreline: false,
        stunned: false,
        straddling: false,
        following: false,
        script_routing: false,
        script_keys: false,
        script_faces: false,
        unreported: false,
        jumping: false,
        crouching: false,
        pad: false,
        riding: false,
        boating: false,
        airborne: false,
        normal_speed: true,
    };

    #[test]
    fn each_missing_fact_keeps_the_frame_off_the_ground_frame() {
        assert!(ground_frame(ON_THE_GROUND));
        for facts in [
            GroundFrameFacts {
                melee_waiting: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                timed: false,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                read: false,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                focused: false,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                standing: false,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                lying: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                flying: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                swimming: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                shoreline: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                stunned: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                straddling: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                following: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                script_routing: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                script_keys: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                script_faces: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                unreported: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                jumping: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                crouching: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                pad: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                riding: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                boating: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                airborne: true,
                ..ON_THE_GROUND
            },
            GroundFrameFacts {
                normal_speed: false,
                ..ON_THE_GROUND
            },
        ] {
            assert!(!ground_frame(facts), "{facts:?}");
        }
    }
}
