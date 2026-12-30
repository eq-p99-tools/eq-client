//! Actor projection over one immutable world. The host owns one evidence
//! store per admission and resolves collision radii from loaded model data.
//! No terrain queries, file reads or rendering are performed here.

use crate::{
    ActorCombatObs, ActorKind, ActorObs, AssistSelection, GoalDirective, Hostility, LatestVictims,
    MAX_NEARBY_ACTORS, PostureKind, TargetEvidence,
};
use eq_client_core::{
    PostureState, SpawnKind, WorldPosition, entities,
    services::Service,
    world::{ClientWorld, Spawn},
};
use eq_network_game::{
    abilities::{self, Body},
    combat::Consideration,
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// A loading model may yet provide a usable radius. A failed model cannot.
#[derive(Clone, Copy, Debug)]
pub enum ModelRadius {
    /// Collision definition or scale has not arrived.
    Pending,
    /// Loading finished without a usable model.
    Unavailable,
    /// Scaled horizontal collision radius.
    Known(f32),
}

impl From<Option<f32>> for ModelRadius {
    fn from(value: Option<f32>) -> Self {
        value.map_or(Self::Pending, Self::Known)
    }
}

/// A missing required fact. Never substitute model size or melee reach for
/// the collision radius, or infer an unobserved standing posture.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ActorGap {
    /// A living actor has no representable reported posture.
    Posture,
    /// Invalid position, heading, motion or body dimensions.
    Geometry,
    /// The selected model's collision radius is unavailable.
    Radius,
    /// A safe merchant or pet classification is unavailable.
    OwnershipOrClass,
    /// The actor cannot be identified for camp name filtering.
    Name,
}

/// Host-only diagnostics accompany the policy-visible fields. Incomplete
/// actors do not consume slots, and a missing target is never a clear receipt.
#[derive(Debug, Default)]
pub struct ObservedActors {
    /// Reconciled visible target, independent of the nearby limit.
    pub target: Option<ActorObs>,
    /// Priority-selected visible actors, ordered by 3D distance then spawn ID.
    pub nearby: Vec<ActorObs>,
    /// Counts of visible actors that could not be represented.
    pub omissions: BTreeMap<ActorGap, usize>,
    /// Missing fact for the selected visible actor, if any.
    pub target_gap: Option<ActorGap>,
    /// Visible NPCs attacking self or group missing from both output fields.
    pub unlisted_threats: usize,
    /// Complete attackers beyond the nearby limit, including a separate target.
    pub overflow: usize,
    /// Attackers with missing evidence, independent of list capacity.
    pub incomplete_threats: usize,
    /// Includes attackers omitted from the nearby list and selected target.
    pub under_attack: bool,
    /// Evidence for reward accounting over all visible actors. None means
    /// incomplete NPC data precludes a negative answer.
    pub goal_has_live_target: Option<bool>,
}

/// Retain the full server reply, not the displayed or estimated level color.
#[derive(Debug)]
pub struct ActorEvidence {
    admission: u64,
    replies: BTreeMap<u16, (u64, Consideration)>,
    /// Record only received swings and confirmed victim switches.
    pub victims: LatestVictims,
}

impl ActorEvidence {
    /// Create on entry, replacing the previous store on every admission.
    pub fn new(admission: u64) -> Self {
        Self {
            admission,
            replies: BTreeMap::new(),
            victims: LatestVictims::new(admission),
        }
    }

    /// Call immediately after applying each consideration. Supply the
    /// admission, spawn ID and revision captured at request submission only
    /// for a correlated reply. An ambiguous response invalidates prior evidence.
    pub fn considered(
        &mut self,
        world: &ClientWorld,
        request: Option<(u64, u16, u64)>,
        reply: Consideration,
    ) {
        let id = reply.target_id;
        self.replies.remove(&id);
        if world.in_world()
            && world.session_id() == Some(self.admission)
            && let Some(actor) = world.spawn(id)
            && request == Some((self.admission, id, actor.revision))
            && world.considered(id) == Some(reply.color)
        {
            self.replies.insert(id, (actor.revision, reply));
        }
    }

    /// Project carried EQ coordinates at the simulation instant and use the
    /// elapsed host time for victim evidence. Supply the current admission's
    /// confirmed assist and a lookup for the current model instance's scaled collision radius.
    /// Returns None without an actionable admission or a usable player body.
    pub fn actors<R: Into<ModelRadius>>(
        &self,
        world: &ClientWorld,
        now: (Instant, Duration),
        goal: &GoalDirective,
        assisted: Option<AssistSelection>,
        radius: impl Fn(&Spawn) -> R,
    ) -> Option<ObservedActors> {
        self.actors_with_roster(
            world,
            now,
            (goal, assisted, &crate::PullHold::default()),
            &crate::observed_roster(world),
            radius,
            |_, _| {},
        )
    }

    /// Reuse the roster already projected for this observation.
    pub(crate) fn actors_with_roster<R: Into<ModelRadius>>(
        &self,
        world: &ClientWorld,
        (instant, elapsed): (Instant, Duration),
        (goal, assisted, hold): (&GoalDirective, Option<AssistSelection>, &crate::PullHold),
        roster: &[crate::GroupMemberObs],
        radius: impl Fn(&Spawn) -> R,
        mut on_actor: impl FnMut(&mut ActorObs, TargetEvidence),
    ) -> Option<ObservedActors> {
        if !world.in_world() || world.session_id() != Some(self.admission) {
            return None;
        }
        let me = world.player()?;
        let from = me.position;
        let group: Vec<_> = roster
            .iter()
            .filter_map(|member| member.spawn_id.zip(member.revision))
            .collect();
        let view = View {
            instant,
            world,
            from,
            own: player_body(me)?,
            goal,
            assisted: assisted.filter(|a| group.contains(&a.member)),
            evidence: self,
        };
        let selected = world.target_intent().and_then(|target| target.spawn_id);
        let mut out = ObservedActors::default();
        let (mut unknown, mut authorized) = (false, false);
        let mut complete_threats = 0_usize;
        for spawn in world.spawns().values() {
            let state = &spawn.state;
            let id = state.spawn_id;
            if id == 0
                || id == me.spawn_id
                || spawn.revision == 0
                || state.invisible
                || !world.can_see(state)
            {
                continue;
            }
            let Some(kind) = actor_kind(world.displayed_spawn_kind(state)) else {
                continue;
            };
            let npc = kind == ActorKind::Npc;
            let victim = self
                .victims
                .victim(self.admission, elapsed, id, spawn.revision)
                .filter(|_| npc);
            let hitting_me = victim.is_some_and(|(other, _)| other == me.spawn_id);
            let hitting_group = victim.filter(|key| group.contains(key)).map(|key| key.0);
            let vetoed = hold.veto(id, spawn.revision, hitting_me);
            let threat = !vetoed && (hitting_me || hitting_group.is_some());
            out.under_attack |= hitting_me;
            out.unlisted_threats += usize::from(threat);
            // The client refuses these as new targets, even with a model.
            // Preserve observed attacks above and an existing server selection.
            if world.hides_by_body(state)
                || (npc
                    && selected != Some(id)
                    && (world.refuses_target(state) || !eq_client_core::races::drawn(state.race)))
            {
                continue;
            }
            let model = match radius(spawn).into() {
                ModelRadius::Unavailable if npc && selected != Some(id) => continue,
                ModelRadius::Pending | ModelRadius::Unavailable => None,
                ModelRadius::Known(value) => Some(value),
            };
            match view.actor(
                spawn,
                kind,
                model,
                hitting_me,
                hitting_group,
                group.contains(&(id, spawn.revision)),
            ) {
                Ok((mut actor, facts)) => {
                    on_actor(&mut actor, facts);
                    // The same projection is used to validate a live reply.
                    // Pursuit can grant permission even outside the camp.
                    actor.combat.goal_authorized &= !vetoed;
                    authorized |= actor.combat.goal_authorized;
                    if selected == Some(id) {
                        out.target = Some(actor.clone());
                    }
                    complete_threats += usize::from(threat);
                    out.insert(actor, selected, hold);
                }
                Err(reason) => {
                    unknown |= npc && !vetoed && view.omission_matters(spawn, threat);
                    *out.omissions.entry(reason).or_default() += 1;
                    if selected == Some(id) {
                        out.target_gap = Some(reason);
                    }
                }
            }
        }
        out.goal_has_live_target = (authorized || !unknown).then_some(authorized);
        out.finish(complete_threats, hold);
        Some(out)
    }
}

impl ObservedActors {
    fn finish(&mut self, complete_threats: usize, hold: &crate::PullHold) {
        // The selection priority never changes the order on the wire.
        self.nearby.sort_unstable_by(distance_order);
        self.overflow = complete_threats.saturating_sub(MAX_NEARBY_ACTORS);
        self.incomplete_threats = self.unlisted_threats - complete_threats;
        self.unlisted_threats -= self.shown_threats(hold);
    }

    pub(crate) fn threatened(&self, hold: &crate::PullHold) -> bool {
        self.unlisted_threats != 0 || self.shown_threats(hold) != 0
    }

    fn shown_threats(&self, hold: &crate::PullHold) -> usize {
        let shown = self.nearby.iter().chain(
            self.target
                .iter()
                .filter(|target| !self.nearby.iter().any(|a| a.spawn_id == target.spawn_id)),
        );
        shown.filter(|a| attacking(a) && !hold.holds(a)).count()
    }

    fn insert(&mut self, actor: ActorObs, selected: Option<u16>, hold: &crate::PullHold) {
        let rank = |a: &ActorObs| {
            if attacking(a) && !hold.holds(a) {
                0
            } else if selected == Some(a.spawn_id) {
                1
            } else if a.kind == ActorKind::PlayerCorpse {
                3
            } else {
                2
            }
        };
        let place = self.nearby.partition_point(|a| {
            rank(a)
                .cmp(&rank(&actor))
                .then_with(|| distance_order(a, &actor))
                .is_lt()
        });
        if place < MAX_NEARBY_ACTORS {
            self.nearby.insert(place, actor);
            self.nearby.truncate(MAX_NEARBY_ACTORS);
        }
    }
}

fn player_body(me: &eq_client_core::PlayerState) -> Option<Body> {
    let size = if me.size == 0.0 {
        abilities::player_size(me.race)
    } else {
        me.size
    };
    (size.is_finite() && size > 0.0 && valid_position(me.position)).then_some(Body {
        race: me.race,
        size,
        x: me.position.x,
        y: me.position.y,
    })
}

fn attacking(a: &ActorObs) -> bool {
    a.combat.is_hitting_me || a.combat.hitting_group_member.is_some()
}

fn distance_order(a: &ActorObs, b: &ActorObs) -> std::cmp::Ordering {
    a.distance
        .total_cmp(&b.distance)
        .then(a.spawn_id.cmp(&b.spawn_id))
}

struct View<'a> {
    instant: Instant,
    world: &'a ClientWorld,
    from: WorldPosition,
    own: Body,
    goal: &'a GoalDirective,
    assisted: Option<AssistSelection>,
    evidence: &'a ActorEvidence,
}

/// The velocity between a spawn's reports, in EQ units per second. A server
/// may report only a forward input, which the client turns into motion over
/// its next steps. Take the pace this settles at, not the slower first step.
fn pace(dialect: eq_client_core::GameDialect, actor: &Spawn) -> [f32; 3] {
    const SETTLED: Duration = Duration::from_secs(1);
    let report = actor.motion_report();
    let [x, y, _] = report.velocity;
    // A report without motion is exactly zero.
    if report.forward.abs() <= 0. || x.abs().max(y.abs()) > 0. {
        return report.velocity;
    }
    actor.carried_since(dialect, SETTLED).velocity
}

/// Whether a spawn's last report has it run. An NPC wanders at its walk and
/// runs once it fights.
#[must_use]
pub fn running(world: &ClientWorld, id: u16) -> bool {
    world.spawn(id).is_some_and(|actor| {
        let [x, y, _] = pace(world.generation(), actor);
        eq_client_core::movement::runs(x.hypot(y), actor.state.walk_speed)
    })
}

fn valid_position(p: WorldPosition) -> bool {
    (0.0..eq_client_core::FULL_TURN).contains(&p.heading)
        && [p.x, p.y, p.z].into_iter().all(f32::is_finite)
}

fn posture(spawn: &Spawn) -> Result<PostureKind, ActorGap> {
    if spawn.is_corpse() {
        return Ok(PostureKind::Dead);
    }
    match spawn.posture.or(spawn.state.posture) {
        Some(PostureState::Standing) => Ok(PostureKind::Standing),
        Some(PostureState::Sitting) => Ok(PostureKind::Sitting),
        Some(PostureState::Ducking) => Ok(PostureKind::Ducking),
        _ => Err(ActorGap::Posture),
    }
}

impl View<'_> {
    fn player_pet(&self, owner: Option<u16>) -> Option<bool> {
        match owner {
            None => Some(false),
            Some(id) if self.world.is_player(id) => Some(true),
            Some(id) => match self.world.spawn(id)?.state.kind {
                SpawnKind::Player => Some(true),
                SpawnKind::Npc => Some(false),
                _ => None,
            },
        }
    }

    fn omission_matters(&self, spawn: &Spawn, defending: bool) -> bool {
        let s = &spawn.state;
        let p = spawn.carried(self.world.generation(), self.instant);
        let name = entities::display_name(&s.name);
        let named = !name.is_empty() && !s.name.chars().any(char::is_control);
        !merchant(s)
            && self.player_pet(s.pet_owner) != Some(true)
            && self.goal.omission_matters(
                (s.spawn_id, spawn.revision),
                [p.x, p.y, p.z],
                named.then_some(name.as_str()),
                self.assisted,
                defending,
            )
    }

    fn actor(
        &self,
        spawn: &Spawn,
        kind: ActorKind,
        radius: Option<f32>,
        hitting_me: bool,
        hitting_group: Option<u16>,
        in_group: bool,
    ) -> Result<(ActorObs, TargetEvidence), ActorGap> {
        let s = &spawn.state;
        let p = spawn.carried(self.world.generation(), self.instant);
        let (dx, dy) = (p.x - self.from.x, p.y - self.from.y);
        let distance = dx.hypot(dy).hypot(p.z - self.from.z);
        let vel = pace(self.world.generation(), spawn);
        if !valid_position(p)
            || !distance.is_finite()
            || !vel.into_iter().all(f32::is_finite)
            || !s.size.is_finite()
            || s.size < 0.0
        {
            return Err(ActorGap::Geometry);
        }
        let body = Body {
            race: s.race,
            size: s.size,
            x: p.x,
            y: p.y,
        };
        let melee_reach = abilities::melee_reach(self.own, body);
        if !melee_reach.is_finite() {
            return Err(ActorGap::Geometry);
        }
        let name = entities::display_name(&s.name);
        if name.is_empty() || s.name.chars().any(char::is_control) {
            return Err(ActorGap::Name);
        }
        let mut actor = ActorObs {
            spawn_id: s.spawn_id,
            revision: spawn.revision,
            kind,
            name,
            level: (s.level != 0).then_some(s.level),
            con_known: false,
            con_color: None,
            hostility: Hostility::Unknown,
            attackable: false,
            hp_pct: spawn.health,
            pos: [p.x, p.y, p.z],
            vel,
            heading: p.heading,
            body_radius: radius
                .filter(|r| r.is_finite() && *r > 0.0)
                .ok_or(ActorGap::Radius)?,
            combat: ActorCombatObs {
                goal_authorized: false,
                in_melee_range: abilities::in_melee_range(self.own, body),
                melee_reach,
                is_hitting_me: hitting_me,
                hitting_group_member: hitting_group,
            },
            distance,
            rel_bearing: crate::relative_bearing(dx, dy, self.from.heading),
            target_facing_rel: crate::relative_bearing(-dx, -dy, p.heading),
            posture: posture(spawn)?,
            is_group_member: in_group,
        };
        let player_pet = if kind == ActorKind::Npc {
            if s.class.is_none() {
                return Err(ActorGap::OwnershipOrClass);
            }
            self.player_pet(s.pet_owner)
                .ok_or(ActorGap::OwnershipOrClass)?
        } else {
            false
        };
        let facts = TargetEvidence {
            player_pet,
            merchant: merchant(s),
            considered: self
                .evidence
                .replies
                .get(&s.spawn_id)
                .copied()
                .filter(|(_, c)| self.world.considered(s.spawn_id) == Some(c.color)),
            assisted: self.assisted,
        };
        self.goal.assess(&mut actor, facts);
        Ok((actor, facts))
    }
}

fn actor_kind(kind: SpawnKind) -> Option<ActorKind> {
    match kind {
        SpawnKind::Player => Some(ActorKind::Player),
        SpawnKind::Npc => Some(ActorKind::Npc),
        SpawnKind::NpcCorpse => Some(ActorKind::NpcCorpse),
        SpawnKind::PlayerCorpse => Some(ActorKind::PlayerCorpse),
        SpawnKind::Unknown(_) => None,
    }
}
fn merchant(state: &eq_client_core::SpawnState) -> bool {
    matches!(
        Service::of(state),
        Some(Service::Merchant | Service::AdventureMerchant)
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{CombatRole, ConColor};
    use eq_client_core::FULL_TURN;
    use eq_client_core::{
        PlayerState, SpawnState, WorldEvent, WorldUpdate,
        appearance::Appearance,
        listing::Listing,
        names::NameParts,
        server_rules::Server,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::{Link, NoSpells},
    };
    use std::f32::consts::TAU;

    fn game(w: &mut ClientWorld, event: WorldEvent) {
        w.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
    }

    pub(crate) fn admitted() -> ClientWorld {
        admitted_with(vec![], |_| {})
    }

    pub(crate) fn admitted_with(
        capabilities: Vec<eq_client_core::Capability>,
        configure: impl FnOnce(&mut PlayerState),
    ) -> ClientWorld {
        let mut player = PlayerState {
            name: "Example".into(),
            titanium_environment: None,
            titanium_profile_type: None,
            titanium_profile_expansions: None,
            titanium_aa_game_master: None,
            base_attributes: None,
            deity: None,
            class: Some(1),
            spawn_id: 7,
            race: 1,
            gender: 0,
            level: 25,
            position: WorldPosition::default(),
            mana: 0,
            endurance: Some(0),
            skills: None,
            practice_points: None,
            languages: None,
            intoxication: None,
            disciplines: None,
            spell_refresh_ms: None,
            memorized_spells: [None; 8],
            size: 6.0,
            walk_speed: 0.0,
            run_speed: 0.0,
            hp_percent: Some(100),
            appearance: Appearance::default(),
            listing: Listing::default(),
            name_parts: NameParts::default(),
            posture: Some(PostureState::Standing),
        };
        configure(&mut player);
        let mut w = ClientWorld::default();
        game(
            &mut w,
            WorldEvent::Entered {
                capabilities,
                choices: vec![],
                session_id: 1,
                zone: "arena".into(),
                player: Box::new(player),
                far_clip: None,
                server: Server::EqEmu,
                zone_id: 0,
            },
        );
        w.apply(
            &WorldUpdate::Connection(Link::Connected),
            Instant::now(),
            &NoSpells,
        );
        w
    }

    pub(crate) fn npc(spawn_id: u16) -> SpawnState {
        SpawnState {
            body_type: None,
            class: Some(1),
            spawn_id,
            name: "#a_rat000".into(),
            kind: SpawnKind::Npc,
            race: 1,
            gender: 0,
            position: WorldPosition {
                x: -4.0,
                ..WorldPosition::default()
            },
            velocity: [0.0; 3],
            forward: 0.0,
            walk_speed: 0.0,
            run_speed: 0.0,
            size: 6.0,
            invisible: false,
            appearance: Appearance::default(),
            level: 0,
            listing: Listing::default(),
            name_parts: NameParts::default(),
            pet_owner: None,
            hp_percent: None,
            posture: Some(PostureState::Standing),
        }
    }

    #[test]
    fn an_undrawn_race_or_failed_model_cannot_hold_a_camp_open() {
        let goal = GoalDirective::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 40.,
            role: CombatRole::Solo,
            filter: crate::CampFilter::default(),
        };
        for (race, model, expected) in [
            (127, ModelRadius::Pending, Some(false)),
            (240, ModelRadius::Pending, Some(false)),
            (1, ModelRadius::Unavailable, Some(false)),
            (1, ModelRadius::Pending, None),
        ] {
            let mut world = admitted();
            let mut marker = npc(8);
            marker.race = race;
            game(&mut world, WorldEvent::Spawns(vec![marker]));
            let mut evidence = ActorEvidence::new(1);
            let sample = |e: &ActorEvidence| {
                e.actors(
                    &world,
                    (Instant::now(), Duration::ZERO),
                    &goal,
                    None,
                    |_| model,
                )
                .unwrap()
            };
            assert_eq!(sample(&evidence).goal_has_live_target, expected);
            evidence.victims.record(
                1,
                (8, world.spawn(8).unwrap().revision),
                Some((7, 1)),
                Duration::ZERO,
            );
            assert_eq!(sample(&evidence).unlisted_threats, 1);
        }
    }
    #[test]
    fn refused_npcs_do_not_block_camp_or_hide_an_attack() {
        let goal = GoalDirective::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 40.,
            role: CombatRole::Solo,
            filter: crate::CampFilter::default(),
        };
        for body in [11, 60, 65, 67] {
            let mut world = admitted();
            let mut controller = npc(8);
            controller.body_type = Some(body);
            assert!(world.refuses_target(&controller));
            game(&mut world, WorldEvent::Spawns(vec![controller, npc(9)]));
            let mut evidence = ActorEvidence::new(1);
            for radius in [None, Some(2.)] {
                let seen = evidence
                    .actors(&world, (Instant::now(), Duration::ZERO), &goal, None, |s| {
                        if s.state.spawn_id == 8 {
                            radius
                        } else {
                            Some(2.)
                        }
                    })
                    .unwrap();
                assert_eq!(seen.goal_has_live_target, Some(false));
                assert_eq!(seen.nearby.len(), 1);
                assert_eq!(seen.nearby[0].spawn_id, 9);
                assert!(!seen.threatened(&crate::PullHold::default()));
            }
            let revision = world.spawn(8).unwrap().revision;
            evidence
                .victims
                .record(1, (8, revision), Some((7, 1)), Duration::ZERO);
            let seen = evidence
                .actors(
                    &world,
                    (Instant::now(), Duration::ZERO),
                    &goal,
                    None,
                    |_| Some(2.),
                )
                .unwrap();
            assert!(seen.under_attack);
            assert_eq!(seen.unlisted_threats, 1);
        }
    }

    #[test]
    fn a_forward_input_gives_the_pace_the_spawn_is_drawn_at() {
        use eq_client_core::GameDialect::{EqMac, Rof2, Titanium};
        for (dialect, kind, per_input) in [
            (Titanium, SpawnKind::Npc, 23.27),
            (EqMac, SpawnKind::Npc, 23.27),
            (Rof2, SpawnKind::Npc, 23.27),
            (Titanium, SpawnKind::Player, 42.67),
        ] {
            let mut spawn = npc(8);
            spawn.kind = kind;
            spawn.velocity = [0.; 3];
            spawn.forward = 0.5;
            spawn.position.heading = 128.;
            let live = |report: &SpawnState| {
                let mut world = admitted();
                game(&mut world, WorldEvent::Spawns(vec![report.clone()]));
                world.spawn(report.spawn_id).unwrap().clone()
            };
            let observed = |report: &SpawnState| pace(dialect, &live(report));
            let walker = live(&spawn);
            let at = |ms| {
                let carried = walker.carried_since(dialect, Duration::from_millis(ms));
                carried.position.x
            };
            let drawn = at(2000) - at(1000);
            let [x, y, z] = observed(&spawn);
            assert!(
                (x - drawn).abs() < 0.05,
                "{dialect:?} {kind:?}: {x} {drawn}"
            );
            assert!(
                (x - per_input * 0.5).abs() < 0.05,
                "{dialect:?} {kind:?}: {x}"
            );
            assert!(y.abs() < 0.001 && z == 0.);
            // A report with its own velocity already names the pace.
            spawn.velocity = [x, 0., 0.];
            assert_eq!(observed(&spawn), spawn.velocity);
            spawn.velocity = [0.; 3];
            spawn.forward = 0.;
            assert_eq!(observed(&spawn), [0.; 3]);
        }
    }

    #[test]
    fn a_corpse_yields_to_living_actors_only_when_full() {
        let mut w = admitted();
        let mut corpse = npc(8);
        corpse.kind = SpawnKind::PlayerCorpse;
        game(&mut w, WorldEvent::Spawns(vec![corpse]));
        let evidence = ActorEvidence::new(1);
        let sample = |world: &ClientWorld| {
            evidence
                .actors(
                    world,
                    (Instant::now(), Duration::ZERO),
                    &GoalDirective::Idle,
                    None,
                    |_| Some(2.),
                )
                .unwrap()
                .nearby
        };
        assert_eq!(sample(&w)[0].kind, ActorKind::PlayerCorpse);
        game(&mut w, WorldEvent::Spawns((9..=32).map(npc).collect()));
        assert_eq!(
            sample(&w).iter().map(|a| a.spawn_id).collect::<Vec<_>>(),
            (9..=32).collect::<Vec<_>>()
        );
    }

    #[test]
    fn distant_target_displaces_the_last_bystander_but_missing_evidence_still_counts() {
        let mut w = admitted();
        let mut list: Vec<_> = (7..=40).rev().map(npc).collect();
        list[0].position.z = 22.0;
        list[1].position.z = 28.0;
        list[2].position.z = 31.0;
        list.iter_mut().find(|s| s.spawn_id == 8).unwrap().invisible = true;
        game(&mut w, WorldEvent::Spawns(list));
        game(
            &mut w,
            WorldEvent::TargetAnswer(Admitted {
                session_id: 1,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision: 900,
                        spawn_id: Some(40),
                        available: true,
                    },
                },
            }),
        );
        let mut evidence = ActorEvidence::new(1);
        let revision = w.spawn(9).unwrap().revision;
        evidence
            .victims
            .record(1, (9, revision), Some((7, 1)), Duration::ZERO);
        let seen = evidence
            .actors(
                &w,
                (Instant::now(), Duration::ZERO),
                &GoalDirective::Idle,
                None,
                |s| (s.state.spawn_id != 9).then_some(2.0),
            )
            .unwrap();
        let ids: Vec<_> = seen.nearby.iter().map(|a| a.spawn_id).collect();
        assert_eq!(ids, (10..33).chain([40]).collect::<Vec<_>>());
        assert_eq!(seen.omissions[&ActorGap::Radius], 1);
        assert_eq!(seen.unlisted_threats, 1);
        let far = seen.target.unwrap();
        assert_eq!(far.spawn_id, 40);
        assert_eq!(far.revision, w.spawn(40).unwrap().revision);
        assert_eq!(far.level, None);
        assert_eq!(far.hp_pct, None);
        assert_eq!(far.name, "a rat");
        assert!(far.combat.in_melee_range);
        assert!((far.combat.melee_reach - 12.0).abs() < 1e-5);
        let right = std::f32::consts::FRAC_PI_2;
        assert!((far.rel_bearing - right).abs() < 1e-5);
        assert!((far.target_facing_rel + right).abs() < 1e-5);
        let heading = 500.0_f32 / FULL_TURN * TAU;
        assert!(
            (crate::relative_bearing(heading.sin(), heading.cos(), 10.0) - 22.0 / FULL_TURN * TAU)
                .abs()
                < 1e-5
        );
    }

    #[test]
    fn actor_headings_use_the_same_bounds_as_player_headings() {
        let mut world = admitted();
        let mut negative = npc(8);
        negative.position.heading = -0.1;
        let mut wrap = npc(9);
        wrap.position.heading = FULL_TURN;
        let mut valid = npc(10);
        valid.position.heading = FULL_TURN - 0.1;
        game(&mut world, WorldEvent::Spawns(vec![negative, wrap, valid]));
        let seen = ActorEvidence::new(1)
            .actors(
                &world,
                (Instant::now(), Duration::ZERO),
                &GoalDirective::Idle,
                None,
                |_| Some(1.0),
            )
            .unwrap();
        assert_eq!(seen.nearby.len(), 1);
        assert_eq!(seen.nearby[0].spawn_id, 10);
        assert_eq!(seen.omissions[&ActorGap::Geometry], 2);
    }

    #[test]
    fn consideration_and_victim_evidence_cannot_cross_replacement() {
        let mut w = admitted();
        game(&mut w, WorldEvent::Spawns(vec![npc(42)]));
        let mut evidence = ActorEvidence::new(1);
        let revision = w.spawn(42).unwrap().revision;
        let goal = GoalDirective::EngageTarget {
            spawn_id: 42,
            revision,
            role: CombatRole::Solo,
        };
        let reply = Consideration {
            target_id: 42,
            faction: 6,
            color: ConColor::Blue,
            hit_points: None,
        };
        game(&mut w, WorldEvent::Consideration(reply));
        let stamp = Some((1, 42, revision));
        evidence.considered(&w, stamp, reply);
        evidence
            .victims
            .record(1, (42, revision), Some((7, 1)), Duration::ZERO);
        let before = evidence
            .actors(&w, (Instant::now(), Duration::ZERO), &goal, None, |_| {
                Some(1.0)
            })
            .unwrap();
        let first = &before.nearby[0];
        assert!(first.con_known && first.combat.is_hitting_me && first.combat.goal_authorized);
        game(&mut w, WorldEvent::Spawns(vec![npc(42)]));
        game(&mut w, WorldEvent::Consideration(reply));
        evidence.considered(&w, stamp, reply);
        let after = evidence
            .actors(&w, (Instant::now(), Duration::ZERO), &goal, None, |_| {
                Some(1.0)
            })
            .unwrap();
        let next = &after.nearby[0];
        assert_ne!(next.revision, revision);
        assert!(!next.con_known && !next.combat.is_hitting_me && !next.attackable);
    }
}
