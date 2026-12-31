//! The live scene behind the login screens: the character last played runs down
//! a creature. Our own scene. The official client shows a picture.
//!
//! The login screen opens on the client's emblem. The scene is read after it
//! has drawn, off the frame, from the player's own installation, and shows
//! once its character is dressed. It goes when the login screens do, and
//! no login waits for it. The painted lake stays when the player turns the
//! scene off or it fails. The installed picture backs up the painting.
use crate::{
    background::Background,
    character::{self, Acting, AnimatedCharacter, Corpse, PreparedCharacter},
    login::{self, FrontEnd, Screen},
    online::OnlineState,
    options::OptionsState,
    programs::Programs,
    select_preview::{History, LastPlayed, Look},
    zone::{self, Scene},
};
use bevy::{ecs::system::SystemParam, prelude::*, time::Real};
use eq_client_assets::{
    ZoneLayout,
    characters::{CharacterArchives, CharacterAsset},
    items::{ActorItems, ItemModels},
    zone_source,
};
use eq_client_core::{
    login_chase::{
        Act, Actor, CREATURES, Chase, Clear, SPOTS, Size, Spot, Stranger, creature, shows, spots,
        stranger, weapons_from,
    },
    movement::CollisionWorld,
    outfit::{Appearance, TextureSlot},
    qol::Fix,
    world::Motion,
};
use eq_client_state::ViewerSettings;
use eq_client_world::{
    daylight::{StagedSky, StagedZone},
    scene::SceneEntity,
    staged::{Staged, Stages},
    zone::SceneSource,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
mod tests;

/// How many frames the login screen draws before the scene is read.
const FIRST_FRAMES: u8 = 2;
/// The opening shows the painting at full brightness for at least a second.
const MINIMUM_COVER: Duration = Duration::from_secs(1);
/// Give the logo time to settle before sliding aside on the still lake.
const LAKE_HOLD: Duration = Duration::from_secs(2);
/// A slow first picture gives way to the still lake for this visit.
pub(super) const FALLBACK_AFTER: Duration = Duration::from_secs(15);
/// Fade the whole title together, taking at least twenty frames even under load.
pub(crate) const FADE_SECONDS: f32 = 1.0;
pub(crate) const MAX_FADE_STEP: f32 = 0.05;
/// The sky and fog can request fresh pipelines a few frames after the ground.
const BUILT_FRAMES: u8 = 6;
/// How many spots to try before keeping the painting.
const TRIES: usize = 4;

/// The frames a second the scene is held to once it has shown it can keep
/// up. The scene is a backdrop: it need not work the computer at the game's
/// own rate.
const HELD_FPS: u32 = 30;
/// Frames let pass before the rate is judged, as the scene's first ones hold
/// the driver's own work.
const UNJUDGED: u32 = 30;
/// Frames the rate is judged by.
const JUDGED: u32 = 90;

/// The servers' animation numbers for what the actors do.
const ONE_HAND_SWING: u16 = 5;
const BARE_HAND_SWING: u16 = 8;
const STRUCK: u16 = 12;

/// The centred painting holds up the reveal while the login form keeps working.
/// The lake stays behind the form when the player turns the scene off.
#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpeningCover {
    Centre,
    Lake,
}

/// The bundled pictures failed to decode. Their bytes cannot change this run.
#[derive(Resource)]
pub(crate) struct CoverUnavailable;

/// Whether the live scene is what stands behind the login screens, and what
/// it is made of.
#[derive(Resource, Default)]
pub(crate) struct LoginScene {
    /// A login screen is up that the scene can stand behind ([`watch`]).
    wanted: bool,
    launch: Launch,
    phase: Phase,
    /// First real clock sample after the centred cover had a frame to draw.
    covered_since: Option<Duration>,
    /// A separate clock for the minimum. Upload and compilation time
    /// still count toward the fallback deadline.
    displayed: Option<Duration>,
    /// Short diagnostic window after the reveal, never sampled during play.
    reveal: Reveal,
    /// Seconds of the opening fade left once the live scene is visible.
    fade: f32,
    /// The scene could not be shown or kept up with, so this run doesn't
    /// try again.
    given_up: bool,
    /// How many places were left because no other creature could come.
    spent: usize,
    /// The latest load's number; an older load's result is dropped.
    job: u64,
    loading: Background<Result<Loaded, String>>,
    /// Set for a load nobody waits for any more, which then stops early.
    stop: Arc<AtomicBool>,
    pace: Pace,
    /// The part of the window the login form leaves clear, once known.
    clear: Clear,
}

/// Whether a run asked for the scene, for the picture it takes.
#[derive(SystemParam)]
pub(crate) struct Asked<'w> {
    scene: Option<Res<'w, LoginScene>>,
    settings: Option<Res<'w, ViewerSettings>>,
}

impl Asked<'_> {
    /// Whether the scene asked for may still come.
    pub(crate) fn unsettled(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|run| run.0.login_scene.is_some())
            && self
                .scene
                .as_ref()
                .is_some_and(|scene| !scene.settled() || scene.fading())
    }
}

/// The login that the launch began, if it did.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Launch {
    /// None, or it needs the player or has ended.
    #[default]
    Over,
    UnderWay,
    /// Still under way, for longer than the painting may stay without a word.
    Overdue,
}

/// How far the scene has come.
#[derive(Default)]
enum Phase {
    /// Off the login screens.
    #[default]
    Away,
    /// Frames drawn and the character whose option allowed the scene.
    Opening(u8, Option<Box<Hunter>>),
    /// The player turned the live scene off, or it could not run.
    Lake,
    /// The installed login picture if the art or installation is unavailable.
    Picture,
    Loading,
    /// The read failed before the minimum time on the painting had elapsed.
    FallingBack,
    /// In place behind the loading art until its character is dressed and all of
    /// it can be drawn.
    Dressing(Dressing, Box<Stage>),
    Shown(Box<Stage>),
}

/// How long the scene has stood behind the loading art, in frames.
#[derive(Clone, Copy, Debug, Default)]
struct Dressing {
    frames: u16,
    /// How many of the last had every graphics program.
    built: u8,
}

impl Dressing {
    /// Counts a frame. Gives whether the scene can show now.
    fn frame(&mut self, dressed: bool, unbuilt: usize) -> bool {
        self.frames = self.frames.saturating_add(1);
        self.built = if dressed && unbuilt == 0 {
            self.built.saturating_add(1)
        } else {
            0
        };
        self.built >= BUILT_FRAMES
    }
}

#[derive(Default)]
struct Reveal {
    /// The form itself can request another pipeline on its first draw.
    form: Option<Dressing>,
    elapsed: f32,
    frames: u32,
    previous: crate::programs::Missing,
}

impl Reveal {
    fn advance(&mut self, delta: f32, fade: &mut f32, missing: crate::programs::Missing) {
        if let Some(form) = &mut self.form {
            if !form.frame(true, missing.total()) {
                if missing != self.previous {
                    info!(?missing, "Preparing the login controls behind the painting");
                    self.previous = missing;
                }
                return;
            }
            info!(frames = form.frames, ?missing, "Login fade starting");
            self.form = None;
        }
        self.elapsed += delta;
        if *fade > 0.0 {
            self.frames += 1;
            *fade = (*fade - delta.min(MAX_FADE_STEP)).max(0.0);
            if *fade == 0.0 {
                info!(
                    frames = self.frames,
                    seconds = self.elapsed,
                    ?missing,
                    "Login fade complete"
                );
            }
        }
        if missing != self.previous || self.elapsed >= 4.0 {
            info!(seconds = self.elapsed, ?missing, "Login scene after reveal");
            self.previous = missing;
        }
    }
}

/// The scene in place.
struct Stage {
    chase: Chase,
    hunter: Entity,
    quarry: Entity,
    /// How far under each one's root its soles hang.
    feet: [f32; 2],
    hunter_height: f32,
    hunter_race: u32,
    /// The creature running, in [`CREATURES`].
    creature: usize,
    zone: String,
    looks: StagedZone,
    /// The creature has lain long enough.
    over: bool,
    /// How many creatures in a row found no way in.
    refused: usize,
    /// The next creature, read while this one runs.
    next: Background<Option<Cast>>,
    /// The next was asked for already: a read that fails isn't tried again.
    asked: bool,
    ready: Option<Cast>,
}

/// A creature read and ready to draw.
struct Cast {
    creature: usize,
    model: PreparedCharacter,
    scale: f32,
    /// How far it reaches to any side of its middle, in model units.
    across: f32,
    /// How far the walking model extends back along its heading.
    behind: f32,
    /// None once the scene's own load carries its assets.
    staged: Option<Staged>,
}

impl Cast {
    /// The size of a chase of this creature by someone this tall.
    fn chased_by(&self, hunter: f32) -> Size {
        Size {
            hunter,
            quarry: self.model.height() * self.scale,
            across: self.across * self.scale,
            behind: self.behind * self.scale,
        }
    }
}

/// What a load brings the frame thread.
struct Loaded {
    entry: zone::PreparedEntry,
    look: Look,
    chase: Chase,
    cast: Cast,
    zone: String,
    looks: StagedZone,
}

impl LoginScene {
    /// Whether the scene is on screen, so the login screens draw over it
    /// rather than on black.
    pub(crate) const fn shown(&self) -> bool {
        matches!(self.phase, Phase::Shown(_))
    }

    /// Only a scene that is on its way gets the opening cover. A script or
    /// screenshot without a scene, for instance, stays Away.
    pub(crate) const fn opening(&self) -> bool {
        matches!(
            self.phase,
            Phase::Opening(..) | Phase::Loading | Phase::FallingBack | Phase::Dressing(..)
        )
    }

    pub(crate) const fn lake(&self) -> bool {
        matches!(self.phase, Phase::Lake)
    }

    /// Whether the painting stands in for the login form while the login
    /// that the launch began is under way. Runs without the painting keep
    /// the form, and so does a login that takes too long: it says what is
    /// happening and how to stop.
    /// labelled departure `automatic-login-picture`
    pub(crate) const fn holds_launch(&self) -> bool {
        matches!(self.launch, Launch::UnderWay) && (self.opening() || self.lake())
    }

    /// Time since the scene could first draw, for the fade.
    pub(crate) fn fade_elapsed(&self) -> f32 {
        if self.shown() {
            FADE_SECONDS - self.fade
        } else {
            0.0
        }
    }

    pub(crate) fn fading(&self) -> bool {
        self.fade > 0.0
    }

    /// Whether what stands behind the login screens will stay: the scene, or
    /// the picture for good.
    pub(crate) const fn settled(&self) -> bool {
        self.shown()
            || (self.given_up && !self.opening())
            || matches!(self.phase, Phase::Lake | Phase::Picture)
    }

    /// The frames a second the scene is held to, once it is known to keep up.
    pub(crate) fn frame_cap(&self) -> Option<u32> {
        (self.shown() && self.pace.verdict() == Some(true)).then_some(HELD_FPS)
    }

    const fn stage(&mut self) -> Option<&mut Stage> {
        match &mut self.phase {
            Phase::Dressing(_, stage) | Phase::Shown(stage) => Some(stage),
            _ => None,
        }
    }

    pub(crate) fn monitoring(&self) -> bool {
        matches!(self.phase, Phase::Dressing(..)) || (self.shown() && self.reveal.elapsed < 4.0)
    }

    /// Count rendered frames through the longer hold, even if the scene
    /// is still loading when the server list arrives.
    pub(crate) fn held(&self) -> bool {
        self.displayed.is_some_and(|time| time >= LAKE_HOLD)
    }

    /// The first cover frame starts the timeout. Keep counting while
    /// the lake is behind the list, even if the scene is still loading.
    fn covered(&mut self, readiness: &Readiness, clock: &Time<Real>) -> Option<Duration> {
        let Ok((place, painting)) = readiness.cover.single() else {
            self.covered_since = None;
            self.displayed = None;
            return None;
        };
        let now = clock.elapsed();
        let elapsed = now.saturating_sub(*self.covered_since.get_or_insert(now));
        // The 15-second ceiling includes the native window. The short
        // holds count completed frames only after the handoff.
        #[cfg(windows)]
        if readiness.first.is_some() {
            return Some(elapsed);
        }
        if *place == OpeningCover::Centre && !self.held() {
            let displayed = if readiness.programs.is_some() {
                painting.displayed()
            } else {
                // Headless hosts have no render callbacks.
                Some(elapsed)
            };
            if self.displayed.is_none() && displayed.is_some() {
                info!(?elapsed, "Login painting ready, starting the centred hold");
            }
            self.displayed = displayed;
        }
        Some(elapsed)
    }

    /// Only a matching job can still deliver a scene. Bevy's task propagates
    /// a worker panic or cancellation when polled. Abandon that job along
    /// with any other failed read, without catching errors raising the scene.
    fn poll_load(&mut self) -> Option<Result<Loaded, String>> {
        let job = Some(self.job);
        if !self.loading.pending(job) {
            return Some(Err("the scene read was dropped".to_owned()));
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.loading.poll(job)))
            .unwrap_or_else(|_| Some(Err("the scene read stopped unexpectedly".to_owned())))
    }

    /// Drops the scene and whatever was being read for it. Gives whether a
    /// scene was in place.
    fn strike(&mut self, phase: Phase) -> bool {
        let placed = self.stage().is_some();
        self.phase = phase;
        self.covered_since = None;
        self.displayed = None;
        self.reveal = Reveal::default();
        self.fade = 0.0;
        self.loading.clear();
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.pace = Pace::default();
        placed
    }

    /// A failed scene stays off for this run, including a return from
    /// character select before the next scene update.
    fn open(&mut self, wanting: &mut Wanting) {
        self.phase = if self.given_up {
            Phase::Lake
        } else {
            wanting.opening(0)
        };
    }

    /// Leaves a place no other creature can come to for another, with the
    /// picture between them; for the picture alone after a few.
    fn move_on(&mut self, wanting: &mut Wanting) -> bool {
        self.spent += 1;
        if self.spent >= TRIES {
            return self.give_up("no other creature could come");
        }
        info!("No other creature could come: the login scene moves on");
        self.strike(wanting.opening(FIRST_FRAMES))
    }

    /// Keep the lake on this and subsequent visits after a scene failure.
    fn give_up(&mut self, why: &str) -> bool {
        info!("The login screen keeps the lake: {why}");
        self.given_up = true;
        if matches!(self.phase, Phase::Loading) {
            // Keep the original clock running even if the read failed at once.
            self.phase = Phase::FallingBack;
            return false;
        }
        self.strike(Phase::Lake)
    }
}

/// Whether the computer keeps up with the scene, judged once by how many of
/// its frames came late, so one stall doesn't decide.
#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    frames: u32,
    late: u32,
}

impl Pace {
    /// Counts a frame that took `seconds`, under the player's own `cap`.
    fn frame(&mut self, seconds: f32, cap: Option<u32>) {
        if self.frames >= UNJUDGED + JUDGED {
            return;
        }
        self.frames += 1;
        // A frame at the rate itself isn't late, nor one the player's own
        // cap held back.
        let rate = cap.map_or(HELD_FPS, |cap| cap.min(HELD_FPS)).max(1);
        let rate = f32::from(u16::try_from(rate).unwrap_or(u16::MAX));
        if self.frames > UNJUDGED && seconds > 1.1 / rate {
            self.late += 1;
        }
    }

    /// Whether it keeps up; None before enough frames were seen.
    const fn verdict(self) -> Option<bool> {
        if self.frames < UNJUDGED + JUDGED {
            None
        } else {
            Some(self.late * 2 <= JUDGED)
        }
    }
}

/// Who is shown running.
#[derive(Clone, Debug)]
struct Hunter {
    look: Look,
    gender: u32,
    /// Someone who has played, in their own gear.
    played: bool,
}

impl From<LastPlayed> for Hunter {
    fn from(played: LastPlayed) -> Self {
        Self {
            look: played.look,
            gender: played.gender,
            played: true,
        }
    }
}

impl From<Stranger> for Hunter {
    /// Nobody has played yet: someone unarmoured, with a plain weapon.
    fn from(stranger: Stranger) -> Self {
        let mut appearance = Appearance {
            face: stranger.face,
            ..Appearance::default()
        };
        appearance.materials[TextureSlot::Primary as usize] = stranger.weapon;
        Self {
            look: Look {
                race: stranger.race,
                appearance,
            },
            gender: stranger.gender,
            played: false,
        }
    }
}

/// What a load reads from.
#[derive(Clone)]
struct Source {
    directory: PathBuf,
    packs: Vec<String>,
    client: eq_client_assets::ui::InstalledClient,
    /// This load's own, so nothing of them stays while the scene runs.
    archives: CharacterArchives,
    first_creature: Option<usize>,
    stages: Stages,
    stop: Arc<AtomicBool>,
    clear: Clear,
}

/// The version of a zone the spots were picked in.
const PICTURED: ZoneLayout = ZoneLayout::Classic;

/// Refuses a zone installed only as its newer version, where a spot's ground
/// is somewhere else.
fn pictured(directory: &Path, zone: &str) -> Result<(), String> {
    let source = zone_source(directory, zone, PICTURED).map_err(|error| error.to_string())?;
    if source.is_eqg() {
        return Err("only the newer version of the zone is installed".to_owned());
    }
    Ok(())
}

impl Source {
    fn scene(&self) -> SceneSource<'_> {
        SceneSource {
            texture_cache: None,
            read_ahead: None,
            directory: &self.directory,
            packs: &self.packs,
            layout: PICTURED,
            archives: &self.archives,
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn scale(&self, race: u32, gender: u32) -> f32 {
        eq_client_world::drawn::Drawn::by(self.client, None, (race, gender, 0.0)).scale
    }

    /// Reads the scene at the first spot that has it all and room to run; the
    /// `asked` one alone where a run names it.
    fn load(&self, hunter: &Hunter, asked: Option<Spot>, seed: u64) -> Result<Loaded, String> {
        let mut why = "no place to run".to_owned();
        let start = std::time::Instant::now();
        let hunter = &self.armed(hunter.clone());
        let armed = start.elapsed();
        let others = spots(seed).filter(|_| asked.is_none()).take(TRIES).copied();
        for spot in asked.into_iter().chain(others) {
            if self.stopped() {
                return Err("no longer wanted".to_owned());
            }
            match self.place(hunter, spot, seed) {
                Ok(loaded) => {
                    info!(?armed, total=?start.elapsed(), "Login scene read");
                    return Ok(loaded);
                }
                Err(error) => {
                    info!(spot.zone, "No login scene here: {error}");
                    why = error;
                }
            }
        }
        Err(why)
    }

    /// Gives a stranger the first weapon the installation has a model for. A
    /// character who has played keeps their own.
    fn armed(&self, mut hunter: Hunter) -> Hunter {
        if hunter.played {
            return hunter;
        }
        let models = ItemModels::open(&self.directory).ok();
        let mut actors = ActorItems::open(&self.directory).ok().flatten();
        let held = &mut hunter.look.appearance.materials[TextureSlot::Primary as usize];
        let found = weapons_from(*held).find(|weapon| {
            let name = format!("IT{weapon}");
            models.as_ref().is_some_and(|models| models.contains(&name))
                || (actors.as_mut())
                    .is_some_and(|actors| matches!(actors.model(&name), Ok(Some(_))))
        });
        *held = found.unwrap_or(*held);
        hunter
    }

    fn place(&self, hunter: &Hunter, spot: Spot, seed: u64) -> Result<Loaded, String> {
        let zone = spot.zone;
        let start = std::time::Instant::now();
        pictured(&self.directory, zone)?;
        let race = hunter.look.race;
        let gender = u8::try_from(hunter.gender).unwrap_or(0);
        let mut entry = zone::Entry::preview(zone, (race, gender), self.scene())?;
        entry.scale = self.scale(race, hunter.gender);
        if self.stopped() {
            return Err("no longer wanted".to_owned());
        }
        let preview = start.elapsed();
        let mut staged = self.stages.stage();
        let mut cast = self
            .cast((zone, race), seed, None, &mut staged)
            .ok_or("no creature to run down")?;
        let actors = start.elapsed();
        cast.staged = None;
        let height = entry.body.height * entry.scale;
        let mut entry = entry.prepare(zone::Preparing::default(), staged);
        if entry.character.is_none() {
            return Err("the character can't be drawn".to_owned());
        }
        // Zone files are read round here; the chase says where they stand.
        entry.placed.translation = Vec3::from_array(spot.at) + Vec3::Y * entry.body.feet_offset;
        let size = cast.chased_by(height);
        let chase = entry
            .collision
            .0
            .as_ref()
            .and_then(|ground| Chase::new(ground, &spot, seed, size, self.clear))
            .ok_or("no room to run")?;
        info!(
            ?preview,
            creature = ?actors.saturating_sub(preview),
            preparation = ?start.elapsed().saturating_sub(actors),
            "Login scene preparation"
        );
        Ok(Loaded {
            entry,
            look: hunter.look,
            chase,
            cast,
            zone: zone.to_owned(),
            looks: StagedZone {
                sky: spot.sky,
                clip: spot.clip,
            },
        })
    }

    /// Reads a creature other than `last` that shows well in this zone beside a
    /// hunter of this race, past those the installation has no model, run or
    /// fall for.
    fn cast(
        &self,
        (zone, hunter): (&str, u32),
        seed: u64,
        last: Option<usize>,
        staged: &mut Staged,
    ) -> Option<Cast> {
        candidates(zone, hunter, seed, last, self.first_creature).find_map(|index| {
            if self.stopped() {
                return None;
            }
            let creature = CREATURES[index];
            let model = eq_client_core::races::model(creature.race, creature.gender)?;
            let asset = self
                .scene()
                .character(zone, model)
                .inspect_err(|error| debug!(creature.name, "Not in the login scene: {error}"))
                .ok()
                .filter(can_act)?;
            let (across, behind) = dimensions(&asset);
            Some(Cast {
                creature: index,
                across,
                behind,
                model: character::prepare(asset, staged)?,
                scale: self.scale(creature.race, creature.gender),
                staged: None,
            })
        })
    }
}

/// A named demo picks just that creature, even for a pairing the random
/// scene avoids. Missing models or clips never substitute a different one.
fn candidates(
    zone: &str,
    hunter: u32,
    seed: u64,
    last: Option<usize>,
    named: Option<usize>,
) -> impl Iterator<Item = usize> {
    let first = creature(seed, last);
    (0..CREATURES.len())
        .map(move |step| (first + step) % CREATURES.len())
        .filter(move |&index| match named {
            Some(asked) => index == asked,
            None => Some(index) != last && shows(&CREATURES[index], zone, hunter),
        })
}

/// Whether a model has the clips the scene needs: a run or a walk, and a fall.
fn can_act(asset: &CharacterAsset) -> bool {
    ["L02", "L01"]
        .iter()
        .any(|clip| asset.clip_moves_body(clip))
        && asset.clip_seconds("D05").is_some()
}

/// Room for an entrance on either side, and room behind for the hunter.
/// Measure both in model units once, when the creature is read.
fn dimensions(asset: &CharacterAsset) -> (f32, f32) {
    let clip = if asset.clip_moves_body("L01") {
        "L01"
    } else {
        "L02"
    };
    let joints = asset.joints(clip, 0.0, true);
    let across = [Vec3::X, Vec3::Z]
        .into_iter()
        .filter_map(|axis| asset.extent(&joints, axis))
        .fold(0.0, |most, (behind, ahead)| ahead.max(-behind).max(most));
    // The root faces +Z after the model turn. Sample a stride along that
    // heading in model space so a wide stance or a long snout adds no gap.
    let forward = Quat::from_rotation_y(-eq_client_core::model_yaw()) * Vec3::Z;
    let quarter = asset.clip_seconds(clip).unwrap_or_default() / 4.0;
    let behind = (0..4_u8)
        .filter_map(|step| {
            let pose = asset.joints(clip, f32::from(step) * quarter, true);
            asset.extent(&pose, forward)
        })
        .fold(0.0_f32, |most, (back, _)| most.max(-back));
    (across, behind)
}

/// A number no run repeats.
fn seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::hash::RandomState::new().build_hasher().finish()
}

/// What says whom the scene shows, and where it is read from.
#[derive(SystemParam)]
pub(crate) struct Wanting<'w> {
    settings: Res<'w, ViewerSettings>,
    options: Option<Res<'w, OptionsState>>,
    history: ResMut<'w, History>,
}

impl Wanting<'_> {
    /// The character last played, and the options they play with, which
    /// decide before the cover is drawn. Keep the look for the delayed read.
    fn opening(&mut self, frames: u8) -> Phase {
        let root = self.settings.0.settings_directory.as_ref();
        let played = self.history.last_played(root);
        let options = self
            .options
            .as_ref()
            .map_or_else(Default::default, |options| {
                options.of(played.as_ref().map(|played| &played.profile))
            });
        if options.qol.on(Fix::LiveLoginScene) {
            Phase::Opening(frames, played.map(|played| Box::new(Hunter::from(played))))
        } else {
            Phase::Lake
        }
    }
}

/// Comparison runs keep the original skin pieces, even on a skin with a
/// blank picture, unless they explicitly ask for the live scene.
pub(crate) const fn comparison(run: &crate::ViewerConfig) -> bool {
    run.login_scene.is_none() && (run.screenshot.is_some() || run.script.is_some())
}

/// Notes whether one of the login screens is up that the scene can stand behind.
pub(crate) fn watch(
    mut live: ResMut<LoginScene>,
    (front, online): (Res<FrontEnd>, Res<OnlineState>),
    settings: Res<ViewerSettings>,
) {
    let wanted = login::up(&front, &online) && !comparison(&settings.0);
    let launching = wanted && front.launching(&online);
    if live.wanted != wanted {
        live.wanted = wanted;
    }
    if launching != (live.launch != Launch::Over) {
        live.launch = if launching {
            Launch::UnderWay
        } else {
            Launch::Over
        };
    }
}

/// Character select can return to login during input, after the scene has
/// already run for this frame but before the login screen draws.
#[derive(SystemParam)]
pub(crate) struct ReturnToLogin<'w> {
    live: ResMut<'w, LoginScene>,
    wanting: Wanting<'w>,
    unavailable: Option<Res<'w, CoverUnavailable>>,
}

impl ReturnToLogin<'_> {
    /// Choose the same first picture now. The normal scene update owns
    /// the clock and the background read, starting on the next frame.
    pub(crate) fn open(&mut self) {
        if matches!(self.live.phase, Phase::Away)
            && self.unavailable.is_none()
            && !comparison(&self.wanting.settings.0)
        {
            self.live.open(&mut self.wanting);
        }
    }
}

/// What is already on screen when deciding whether to reveal the scene.
#[derive(SystemParam)]
pub(crate) struct Readiness<'w, 's> {
    #[cfg(windows)]
    first: Option<Res<'w, crate::first_paint::Cover>>,
    dressed: Query<'w, 's, &'static AnimatedCharacter>,
    programs: Option<Res<'w, Programs>>,
    cover: Query<'w, 's, (&'static OpeningCover, &'static crate::programs::Painting)>,
    unavailable: Option<Res<'w, CoverUnavailable>>,
}

/// Reads the scene once the login screen has drawn, puts it in place, brings
/// in each next creature, and strikes it all when the login screens go.
pub(crate) fn run(
    mut commands: Commands,
    mut live: ResMut<LoginScene>,
    (front, mut online): (Res<FrontEnd>, ResMut<OnlineState>),
    (mut wanting, clock): (Wanting, Res<Time<Real>>),
    mut scene: Scene,
    ground: Option<Res<crate::Collision>>,
    readiness: Readiness,
) {
    let live = &mut *live;
    if !live.wanted {
        if !matches!(live.phase, Phase::Away) && live.strike(Phase::Away) {
            leave(&mut commands, &front, &mut online, &mut scene);
        }
        return;
    }
    // Artwork can fail to decode on a later visit, even after the live
    // scene has already given up. Keep the installed backup in that case.
    if readiness.unavailable.is_some() {
        if !matches!(live.phase, Phase::Picture) && live.strike(Phase::Picture) {
            leave(&mut commands, &front, &mut online, &mut scene);
        }
        return;
    }
    let covered = live.covered(&readiness, &clock);
    let missing = readiness
        .programs
        .as_deref()
        .map(Programs::missing)
        .unwrap_or_default();
    let expired = covered.is_some_and(|elapsed| elapsed >= FALLBACK_AFTER);
    if expired && live.launch == Launch::UnderWay {
        live.launch = Launch::Overdue;
    }
    if (live.opening() || live.reveal.form.is_some()) && expired {
        info!(
            ?missing,
            "Login opening timed out, keeping the lake for this visit"
        );
        if live.strike(Phase::Lake) {
            leave(&mut commands, &front, &mut online, &mut scene);
        }
        return;
    }
    // A login the launch began keeps the painting until it needs the player.
    let can_slide = !live.holds_launch() && (covered.is_none() || live.held());
    // A ready live scene can still fade in after one second over the
    // login form. A quick server list uses the longer hold above.
    let can_fade = can_slide
        || (!live.holds_launch()
            && front.screen(&online) == Screen::Login
            && live.displayed.is_some_and(|time| time >= MINIMUM_COVER));
    match &mut live.phase {
        Phase::Away => live.open(&mut wanting),
        Phase::Opening(frames, _) if *frames < FIRST_FRAMES => *frames += 1,
        Phase::Opening(_, hunter) => {
            let hunter = hunter.take().map(|hunter| *hunter);
            start(live, &wanting.settings, &scene, hunter);
        }
        Phase::FallingBack if can_slide => {
            live.strike(Phase::Lake);
        }
        Phase::FallingBack | Phase::Lake | Phase::Picture => (),
        Phase::Loading => finish_read(live, &mut commands, &mut online, &mut scene),
        Phase::Dressing(dressing, stage) => {
            let dressed = readiness
                .dressed
                .get(stage.hunter)
                .is_ok_and(|hunter| hunter.dressed.is_some());
            let unbuilt = missing.total();
            if dressing.frame(dressed, unbuilt) && can_fade {
                info!(
                    frames = dressing.frames,
                    unbuilt,
                    ?missing,
                    ?covered,
                    "The login scene is ready to show"
                );
                let Phase::Dressing(_, stage) = std::mem::take(&mut live.phase) else {
                    unreachable!("the phase was just matched")
                };
                live.phase = Phase::Shown(stage);
                if covered.is_some() && readiness.programs.is_some() {
                    live.reveal.form = Some(Dressing::default());
                }
                live.fade = FADE_SECONDS;
            }
        }
        Phase::Shown(_) if live.pace.verdict() == Some(false) => {
            if live.give_up("this computer can't keep up with the scene") {
                leave(&mut commands, &front, &mut online, &mut scene);
            }
        }
        Phase::Shown(_) => {
            if live.reveal.elapsed < 4.0 || live.fade > 0.0 {
                live.reveal
                    .advance(clock.delta_secs(), &mut live.fade, missing);
            }
            if let Some(ground) = ground.as_ref().and_then(|ground| ground.0.as_ref())
                && !next_creature(&mut commands, live, (&wanting.settings, ground), &mut scene)
                && live.move_on(&mut wanting)
            {
                leave(&mut commands, &front, &mut online, &mut scene);
            }
        }
    }
}

/// Install a finished read under the painting, or settle on the lake on failure.
fn finish_read(
    live: &mut LoginScene,
    commands: &mut Commands,
    online: &mut OnlineState,
    scene: &mut Scene,
) {
    match live.poll_load() {
        None => (),
        Some(Ok(loaded)) => {
            info!(
                zone = loaded.zone,
                creature = CREATURES[loaded.cast.creature].name,
                "Login scene"
            );
            let stage = raise(commands, loaded, online, scene);
            live.phase = Phase::Dressing(Dressing::default(), Box::new(stage));
        }
        Some(Err(why)) => {
            live.give_up(&why);
        }
    }
}

/// Clears the scene away. In a world its admission has replaced it already,
/// and what stands there now is the player's zone.
fn leave(commands: &mut Commands, front: &FrontEnd, online: &mut OnlineState, scene: &mut Scene) {
    if front.screen(online) != Screen::World {
        scene.leave(commands, &mut online.regions);
    }
}

fn source(
    live: &LoginScene,
    settings: &ViewerSettings,
    stages: Stages,
    first_creature: Option<usize>,
) -> Option<Source> {
    Some(Source {
        directory: settings.0.eq_directory.clone()?,
        packs: settings.0.graphics_packs.clone(),
        client: settings.0.installed_client,
        archives: CharacterArchives::default(),
        first_creature,
        stages,
        stop: Arc::clone(&live.stop),
        clear: live.clear,
    })
}

/// Starts the read after the login screen has drawn.
fn start(live: &mut LoginScene, settings: &ViewerSettings, scene: &Scene, hunter: Option<Hunter>) {
    let Some(source) = source(live, settings, scene.stages(), settings.0.login_creature) else {
        live.phase = Phase::Picture;
        return;
    };
    let seed = seed();
    let asked = (settings.0.login_scene)
        .and_then(|number| SPOTS.get(usize::from(number).checked_sub(1)?).copied());
    let hunter = hunter.unwrap_or_else(|| stranger(seed).into());
    live.job += 1;
    live.loading
        .start(live.job, move || source.load(&hunter, asked, seed));
    live.phase = Phase::Loading;
}

/// Puts what was read in place, behind the loading art.
fn raise(
    commands: &mut Commands,
    loaded: Loaded,
    online: &mut OnlineState,
    scene: &mut Scene,
) -> Stage {
    let Loaded {
        entry,
        look,
        chase,
        cast,
        zone,
        looks,
    } = loaded;
    let hunter_feet = entry.body.feet_offset;
    let hunter_height = entry.body.height * entry.scale;
    let hunter_race = look.race;
    let placed = entry.placed;
    scene.leave(commands, &mut online.regions);
    let hunter = scene.enter(commands, entry, &mut online.regions);
    commands.entity(hunter).insert((look, Acting::default()));
    let (quarry, quarry_feet) = spawn(commands, &cast, placed);
    Stage {
        chase,
        hunter,
        quarry,
        feet: [hunter_feet, quarry_feet],
        hunter_height,
        hunter_race,
        creature: cast.creature,
        zone,
        looks,
        over: false,
        refused: 0,
        next: Background::default(),
        asked: false,
        ready: None,
    }
}

/// Draws a creature, standing at `placed` until the chase says where it is.
/// Gives it and how far under its root its soles hang.
fn spawn(commands: &mut Commands, cast: &Cast, placed: Transform) -> (Entity, f32) {
    let feet = eq_client_core::drawn_feet_offset(cast.scale);
    let quarry = commands
        .spawn((
            SceneEntity,
            Acting::default(),
            Look {
                race: CREATURES[cast.creature].race,
                appearance: Appearance::default(),
            },
            placed.with_scale(Vec3::splat(cast.scale)),
            Visibility::Inherited,
        ))
        .id();
    character::spawn_prepared(commands, quarry, &cast.model, feet / cast.scale);
    (quarry, feet)
}

/// Reads the next creature while this one runs, and brings it in once this
/// one has lain long enough. Until it is read the character stands. Gives
/// false where none could be read or none finds a way in.
fn next_creature(
    commands: &mut Commands,
    live: &mut LoginScene,
    (settings, ground): (&ViewerSettings, &CollisionWorld),
    scene: &mut Scene,
) -> bool {
    let job = live.job;
    let unasked = live
        .stage()
        .is_some_and(|stage| stage.ready.is_none() && !stage.asked);
    let source = unasked
        .then(|| source(live, settings, scene.stages(), None))
        .flatten();
    let Some(stage) = live.stage() else {
        return true;
    };
    if stage.ready.is_none() {
        if let Some(read) = stage.next.poll(Some(job)) {
            stage.ready = read;
        } else if let Some(source) = source {
            stage.asked = true;
            let (zone, last, seed) = (stage.zone.clone(), stage.creature, seed());
            let race = stage.hunter_race;
            stage.next.start(job, move || {
                let mut staged = source.stages.stage();
                let mut cast = source
                    .cast((&zone, race), seed, Some(last), &mut staged)
                    // Only this one can be drawn, so it comes again.
                    .or_else(|| {
                        staged = source.stages.stage();
                        source.cast((&zone, race), seed, None, &mut staged)
                    })?;
                cast.staged = Some(staged);
                Some(cast)
            });
        }
    }
    if !stage.over {
        return true;
    }
    let Some(mut cast) = stage.ready.take() else {
        return stage.next.pending(Some(job));
    };
    stage.asked = false;
    let size = cast.chased_by(stage.hunter_height);
    if !stage.chase.next(ground, seed(), size) {
        // The last one lies on while another is read.
        debug!(zone = %stage.zone, creature = CREATURES[cast.creature].name, "No way in");
        stage.creature = cast.creature;
        stage.refused += 1;
        return stage.refused < CREATURES.len();
    }
    stage.refused = 0;
    if let Some(staged) = cast.staged.take() {
        scene.install(staged);
    }
    commands.entity(stage.quarry).despawn();
    let (quarry, feet) = spawn(commands, &cast, Transform::default());
    stage.quarry = quarry;
    stage.feet[1] = feet;
    stage.creature = cast.creature;
    stage.over = false;
    true
}

/// The actors as they are drawn, and what they are seen through.
#[derive(SystemParam)]
pub(crate) struct Drawn<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<bevy::window::PrimaryWindow>>,
    cameras: Query<'w, 's, (Entity, &'static Projection), With<crate::OrbitCamera>>,
    scale: Option<Res<'w, UiScale>>,
    sky: Option<ResMut<'w, StagedSky>>,
    actors: Query<'w, 's, (&'static mut Acting, &'static AnimatedCharacter, Has<Corpse>)>,
    placed: Query<'w, 's, &'static mut Transform>,
}

impl Drawn<'_, '_> {
    /// The part of the window the login form leaves clear.
    fn clear(&self) -> Option<Clear> {
        let window = self.windows.single().ok()?;
        let (_, Projection::Perspective(view)) = self.cameras.single().ok()? else {
            return None;
        };
        let scale = self.scale.as_ref().map_or(1.0, |scale| scale.0);
        let (width, height) = (window.width(), window.height());
        let right = login::free_share((width / scale, height / scale));
        (width > 0.0 && height > 0.0).then(|| Clear::left_of(right, width / height, view.fov))
    }
}

/// Moves the actors and the camera, after everything else that would place
/// them, and judges once whether the computer keeps up.
pub(crate) fn play(
    mut commands: Commands,
    mut live: ResMut<LoginScene>,
    (time, clock): (Res<Time>, Res<Time<Real>>),
    (options, ground): (Option<Res<OptionsState>>, Option<Res<crate::Collision>>),
    mut drawn: Drawn,
    real: crate::real_clock::RealClock,
) {
    let live = &mut *live;
    let shown = live.shown();
    let clear = drawn.clear().unwrap_or(live.clear);
    live.clear = clear;
    if let Some(sky) = drawn.sky.as_mut() {
        let over = StagedSky(live.stage().map(|stage| stage.looks));
        sky.set_if_neq(over);
    }
    if shown
        && drawn
            .windows
            .single()
            .is_ok_and(|window| window.physical_width() > 0)
    {
        let cap = options.and_then(|options| options.options.frame_cap());
        live.pace.frame(clock.delta_secs(), cap);
    }
    let Some(ground) = ground.as_ref().and_then(|ground| ground.0.as_ref()) else {
        return;
    };
    let Some(stage) = live.stage() else {
        return;
    };
    stage.chase.draw_in(clear);
    // Behind the loading art they wait at the start.
    let step = if shown {
        time.delta_secs().min(0.1)
    } else {
        0.0
    };
    if let Ok((_, hunter, _)) = drawn.actors.get(stage.hunter) {
        stage
            .chase
            .plant_feet_to_swing(!hunter.asset.has_upper_body());
    }
    let frame = stage.chase.step(step, ground);
    stage.over = frame.over;
    for (entity, actor, feet) in [
        (stage.hunter, frame.hunter, stage.feet[0]),
        (stage.quarry, frame.quarry, stage.feet[1]),
    ] {
        if let Ok(mut transform) = drawn.placed.get_mut(entity) {
            transform.translation = actor.feet + Vec3::Y * feet;
            transform.rotation = Quat::from_rotation_y(actor.yaw);
        }
        let Ok((mut acting, character, fallen)) = drawn.actors.get_mut(entity) else {
            continue;
        };
        if let Some(motion) = motion(actor, character) {
            acting.motion = Some(motion);
        }
        if actor.act == Act::Dead {
            let toward = (frame.hunter.feet - actor.feet).with_y(0.0);
            acting.fall_limit = toward.try_normalize().map(|axis| {
                let room = (stage.hunter_height * 0.25).min(toward.length() * 0.5);
                toward - axis * room
            });
        }
        if actor.act == Act::Dead && !fallen {
            commands.entity(entity).insert(Corpse {
                fell: Some(real.now()),
                ..default()
            });
        }
    }
    if let Ok((camera, _)) = drawn.cameras.single()
        && let Ok(mut transform) = drawn.placed.get_mut(camera)
    {
        *transform = Transform::from_translation(frame.eye).looking_at(frame.look_at, Vec3::Y);
    }
}

/// What an actor's body plays for what it does, if anything besides moving.
fn motion(actor: Actor, character: &AnimatedCharacter) -> Option<Motion> {
    let (action, count) = match actor.act {
        Act::Strikes { count } if character.held[0].is_some() => (ONE_HAND_SWING, count),
        Act::Strikes { count } => (BARE_HAND_SWING, count),
        Act::Struck { count } => (STRUCK, count),
        Act::Moves | Act::Dead => return None,
    };
    Some(Motion {
        action,
        speed: 1.0,
        count: count.into(),
    })
}
