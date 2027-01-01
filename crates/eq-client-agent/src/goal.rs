//! Goal selection and combat eligibility from facts observed in one admission.
//! Apply these rules before publishing observations and again when checking
//! an action against the current world.

use crate::{
    ActorKind, ActorObs, CampFilter, GoalDirective, GroupMemberObs, Hostility, PostureKind,
    TargetAction,
};
use eq_network_game::combat::Consideration;
use std::{collections::BTreeMap, time::Duration};

mod chase;
mod water;
pub(crate) use chase::{Chases, fleeing, weak};

#[derive(Debug, Default, PartialEq, Eq)]
enum PullMode {
    #[default]
    Camp,
    Watch,
    Returning,
    Retreat,
}

/// Veto targets for one member. A returning puller ignores held attackers.
/// During a group retreat, every escaping member ignores all attackers.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PullHold {
    mode: PullMode,
    held: std::collections::BTreeSet<(u16, u64)>,
    follows_tank: bool,
}

impl PullHold {
    /// Bind the coordinator's list using this client's own spawn revisions.
    pub fn new(returning: bool, held: impl IntoIterator<Item = (u16, u64)>) -> Self {
        Self {
            mode: if returning {
                PullMode::Returning
            } else {
                PullMode::Camp
            },
            held: held.into_iter().collect(),
            follows_tank: false,
        }
    }

    /// During escape the veto includes new arrivals and personal attackers.
    pub fn retreat() -> Self {
        Self {
            mode: PullMode::Retreat,
            ..Self::default()
        }
    }

    /// While the tank lives, the others at camp leave a creature alone until
    /// it fights the group. Otherwise each would open its own fight.
    #[must_use]
    pub fn follow_tank(mut self, alive: bool) -> Self {
        self.follows_tank = alive;
        self
    }

    /// Stand by for an incoming pull without authorizing a target.
    #[must_use]
    pub fn watch_incoming(mut self, watching: bool) -> Self {
        if watching && self.mode == PullMode::Camp {
            self.mode = PullMode::Watch;
        }
        self
    }

    /// The incoming pull requires standing by instead of resting.
    pub(crate) fn watching(&self) -> bool {
        self.mode == PullMode::Watch
    }

    pub(crate) fn veto(&self, id: u16, revision: u64, hitting_me: bool) -> bool {
        self.mode == PullMode::Retreat
            || (self.mode == PullMode::Returning || !hitting_me)
                && self.held.contains(&(id, revision))
    }

    pub(crate) fn lists(&self, key: (u16, u64)) -> bool {
        self.mode == PullMode::Retreat || self.held.contains(&key)
    }

    pub(crate) fn holds(&self, actor: &ActorObs) -> bool {
        self.veto(actor.spawn_id, actor.revision, actor.combat.is_hitting_me)
    }
}

/// A player-selected objective and an optional automatic recovery period.
#[derive(Debug)]
pub struct GoalSource {
    // Populated only for a puller's camp decision, never sent to the policy.
    pub(crate) pull_candidates: Option<Vec<(u16, u64)>>,
    tag_filter: Option<CampFilter>,
    pub(crate) hold: PullHold,
    pub(crate) overflow: usize,
    pub(crate) chases: Chases,
    base: GoalDirective,
    rest: Option<GoalDirective>,
    pub(crate) mana: Option<u8>,
    pub(crate) health_rest: bool,
    below: u8,
    until: u8,
}

impl GoalSource {
    /// The selected objective to resume after automatic rest.
    pub fn base(&self) -> &GoalDirective {
        &self.base
    }

    /// Health percentage at which automatic rest ends.
    pub fn rest_until(&self) -> u8 {
        self.until
    }

    /// Start with a resolved directive. Automatic rest defaults to 50% and 90%.
    pub fn new(base: GoalDirective) -> Self {
        Self {
            pull_candidates: None,
            tag_filter: None,
            hold: PullHold::default(),
            base,
            rest: None,
            mana: None,
            health_rest: false,
            overflow: 0,
            chases: Chases::default(),
            below: 50,
            until: 90,
        }
    }

    /// Configure the low and high thresholds before the first decision.
    /// Returns no source unless the thresholds are ordered percentages.
    pub fn with_rest(mut self, below: u8, until: u8) -> Option<Self> {
        if below >= until || until > 100 {
            return None;
        }
        self.below = below;
        self.until = until;
        self.rest = None;
        Some(self)
    }

    /// A manual change immediately replaces any automatic rest.
    pub fn set_goal(&mut self, goal: GoalDirective) {
        self.tag_filter = None;
        self.hold = PullHold::default();
        self.chases = Chases::default();
        self.base = goal;
        self.rest = None;
    }

    /// Pin one pull target without losing the plan's ordinary eligibility
    /// rules when consideration arrives between a decision and its reply.
    pub fn tag_from_camp(&mut self, spawn_id: u16, revision: u64) {
        let GoalDirective::HoldCamp { filter, .. } = &self.base else {
            return;
        };
        let filter = filter.clone();
        self.set_goal(GoalDirective::EngageTarget {
            spawn_id,
            revision,
            role: crate::CombatRole::Solo,
        });
        self.tag_filter = Some(filter);
    }

    /// Current directive, including any automatic rest.
    pub fn active(&self) -> &GoalDirective {
        self.rest.as_ref().unwrap_or(&self.base)
    }

    /// Update after projecting the latest victims for all relevant actors,
    /// before limiting the observation to its nearby actors. Supply any
    /// independent combat evidence from the host in `in_combat`.
    pub fn update(&mut self, hp_pct: u8, in_combat: bool, actors: &[ActorObs]) -> &GoalDirective {
        // Even the returning puller must never sit down under blows.
        let under_attack = actors.iter().any(|a| a.combat.is_hitting_me);
        let mut free = actors.iter().filter(|a| !self.hold.holds(a));
        let defending = free.any(|a| a.combat.hitting_group_member.is_some());
        self.update_combat(hp_pct, in_combat || defending, under_attack)
    }

    /// Use combat evidence collected before truncating the actor list.
    pub(crate) fn update_combat(
        &mut self,
        hp_pct: u8,
        in_combat: bool,
        under_attack: bool,
    ) -> &GoalDirective {
        self.health_rest = !under_attack
            && hp_pct < self.until
            && (self.health_rest || (!in_combat && hp_pct < self.below));
        let lowest = hp_pct.min(self.mana.unwrap_or(100));
        if under_attack || self.hold.mode == PullMode::Watch || lowest >= self.until {
            self.rest = None;
        } else if self.rest.is_none()
            && lowest < self.below
            && matches!(
                self.base,
                GoalDirective::HoldCamp { .. } | GoalDirective::AssistMember { .. }
            )
            && !in_combat
        {
            self.rest = Some(GoalDirective::Rest {
                target_hp_pct: self.until,
            });
        }
        self.active()
    }
}

impl CampFilter {
    /// A puller may walk out to consider an unknown NPC. A known
    /// consideration must already meet the camp's restrictions.
    pub fn permits_pull(&self, actor: &ActorObs) -> bool {
        actor.kind == ActorKind::Npc
            && !actor.is_group_member
            && actor.hostility != Hostility::Friendly
            && !actor.combat.is_hitting_me
            && actor.combat.hitting_group_member.is_none()
            && self.permits_name(&actor.name)
            && (!actor.con_known || actor.attackable && self.matches(actor))
    }

    /// Check the name before walking out to consider a prospective pull.
    pub fn permits_name(&self, name: &str) -> bool {
        let named = |candidate: &String| candidate.eq_ignore_ascii_case(name);
        !self.excluded_names.iter().any(named)
            && (self.allowed_names.is_empty() || self.allowed_names.iter().any(named))
    }

    /// Apply camp restrictions independently of distance. A color ceiling
    /// requires a recognized consideration result. Exclusions take priority.
    pub fn matches(&self, actor: &ActorObs) -> bool {
        (self.allow_neutral || actor.hostility != Hostility::Neutral)
            && self.permits_name(&actor.name)
            && self.max_con_color.is_none_or(|limit| {
                actor.con_known && actor.con_color.is_some_and(|color| color.at_most(limit))
            })
    }
}

/// A confirmed assist result for a current group member in this admission.
#[derive(Clone, Copy, Debug)]
pub struct AssistSelection {
    /// Member spawn ID and revision.
    pub member: (u16, u64),
    /// Selected actor's spawn ID and revision.
    pub target: (u16, u64),
}

/// Host observations that must be checked before names are removed for recording.
#[derive(Clone, Copy, Debug)]
pub struct TargetEvidence {
    /// The actor's class identifies a merchant.
    pub merchant: bool,
    /// The actor is a pet of any player.
    pub player_pet: bool,
    /// Revision at consideration and the corresponding server reply.
    pub considered: Option<(u64, Consideration)>,
    /// A current, roster-checked assist selection, if known.
    pub assisted: Option<AssistSelection>,
}

impl TargetEvidence {
    fn eligible(&self, actor: &ActorObs) -> bool {
        actor.kind == ActorKind::Npc
            && actor.posture != PostureKind::Dead
            && !self.merchant
            && !self.player_pet
    }

    fn reply(&self, actor: &ActorObs) -> Option<Consideration> {
        self.considered
            .filter(|(revision, c)| (c.target_id, *revision) == (actor.spawn_id, actor.revision))
            .map(|(_, c)| c)
    }
}

// Use the faction values documented on the SDK's Consideration::faction.
// These are received values, not the server's internal faction ordering.
fn disposition(reply: Option<Consideration>, defending: bool) -> Hostility {
    match reply.map(|c| c.faction) {
        Some(1..=4) => Hostility::Friendly,
        Some(5 | 8) => Hostility::Neutral,
        Some(6 | 7) => Hostility::Hostile,
        _ if defending => Hostility::Hostile,
        _ => Hostility::Unknown,
    }
}

impl GoalDirective {
    fn deliberate(&self, identity: (u16, u64), assisted: Option<AssistSelection>) -> bool {
        match self {
            Self::EngageTarget {
                spawn_id, revision, ..
            } => identity == (*spawn_id, *revision),
            Self::AssistMember {
                member_spawn_id,
                member_revision,
                ..
            } => assisted.is_some_and(|a| {
                a.member == (*member_spawn_id, *member_revision) && a.target == identity
            }),
            _ => false,
        }
    }

    fn within_camp(&self, [px, py, pz]: [f32; 3]) -> bool {
        let Self::HoldCamp {
            x, y, z, radius, ..
        } = self
        else {
            return false;
        };
        radius.is_finite() && (px - x).hypot(py - y).hypot(pz - z) <= *radius
    }

    /// A missing model or posture can only make a negative verdict uncertain
    /// if this NPC could be in scope. Missing coordinates and names cannot
    /// establish that an NPC is outside the camp or excluded by name.
    pub fn omission_matters(
        &self,
        identity: (u16, u64),
        pos: [f32; 3],
        name: Option<&str>,
        assisted: Option<AssistSelection>,
        defending: bool,
    ) -> bool {
        if self.deliberate(identity, assisted) {
            return true;
        }
        if defending {
            return !matches!(self, Self::EngageTarget { .. });
        }
        matches!(self, Self::HoldCamp { filter, .. }
            if name.is_none_or(|n| filter.permits_name(n))
                && (!pos.into_iter().all(f32::is_finite) || self.within_camp(pos)))
    }

    /// Propose a consideration for an unassessed camp or deliberate target.
    /// The host still checks outstanding requests and the target revision.
    pub fn consider_candidate(
        &self,
        actor: &ActorObs,
        facts: TargetEvidence,
    ) -> Option<TargetAction> {
        if !facts.eligible(actor) || facts.reply(actor).is_some() {
            return None;
        }
        let in_camp = matches!(self, Self::HoldCamp { filter, .. }
            if self.within_camp(actor.pos) && filter.permits_name(&actor.name));
        (in_camp || self.deliberate((actor.spawn_id, actor.revision), facts.assisted)).then_some(
            TargetAction::Consider {
                spawn_id: actor.spawn_id,
                revision: actor.revision,
            },
        )
    }

    /// Replace both verdicts from current evidence. Project victims first.
    /// The return value indicates a live target authorized for this goal.
    pub fn assess(&self, actor: &mut ActorObs, facts: TargetEvidence) -> bool {
        let reply = facts.reply(actor);
        let deliberate = self.deliberate((actor.spawn_id, actor.revision), facts.assisted);
        let defending = actor.combat.is_hitting_me || actor.combat.hitting_group_member.is_some();
        actor.con_known = reply.is_some();
        actor.con_color = reply.map(|c| c.color);
        actor.hostility = disposition(reply, defending);
        let camp_neutral = matches!(self, Self::HoldCamp { filter, .. }
            if filter.allow_neutral && filter.permits_name(&actor.name));
        let neutral = actor.hostility == Hostility::Neutral && (deliberate || camp_neutral);
        actor.attackable = facts.eligible(actor)
            && actor.hostility != Hostility::Friendly
            && (defending || actor.hostility == Hostility::Hostile || neutral);
        actor.combat.goal_authorized = actor.attackable
            && match self {
                Self::HoldCamp { filter, .. } => {
                    defending || self.within_camp(actor.pos) && filter.matches(actor)
                }
                Self::EngageTarget { .. } => deliberate,
                Self::AssistMember { .. } => defending || deliberate,
                Self::Idle
                | Self::Rest { .. }
                | Self::FollowMember { .. }
                | Self::MoveTo { .. } => defending,
            };
        actor.combat.goal_authorized
    }
}

#[derive(Debug)]
struct Contact {
    revision: u64,
    victim: Option<(u16, u64)>,
    at: Duration,
    /// A switch changes the current target immediately, but each victim
    /// still needs a full quiet window after the last swing at them.
    attacked: BTreeMap<(u16, u64), Duration>,
}

const SWING_MEMORY: Duration = Duration::from_secs(5);

impl Contact {
    fn live_npc(&self, world: &eq_client_core::world::ClientWorld, id: u16) -> bool {
        world.spawn(id).is_some_and(|spawn| {
            spawn.revision == self.revision
                && world.displayed_spawn_kind(&spawn.state) == eq_client_core::SpawnKind::Npc
        })
    }

    fn current_victim(&self, now: Duration) -> Option<(u16, u64)> {
        self.victim.filter(|_| {
            now.checked_sub(self.at)
                .is_some_and(|age| age < SWING_MEMORY)
        })
    }
}

/// Each NPC's current victim and recent attacks, scoped to one admission.
#[derive(Debug)]
pub struct LatestVictims {
    admission: u64,
    contacts: BTreeMap<u16, Contact>,
    dealt: BTreeMap<u16, (u64, Duration)>,
    untracked_attack: Option<Duration>,
}

impl LatestVictims {
    /// Create an empty tracker on each new admission.
    pub fn new(admission: u64) -> Self {
        Self {
            admission,
            contacts: BTreeMap::new(),
            dealt: BTreeMap::new(),
            untracked_attack: None,
        }
    }

    // An incoming attack without a melee victim binding interrupts rest
    // for the same window. It can never identify or authorize an attacker.
    pub(crate) fn interrupt_rest(&mut self, admission: u64, at: Duration) {
        if self.admission == admission {
            self.untracked_attack = Some(at.max(self.untracked_attack.unwrap_or_default()));
        }
    }

    pub(crate) fn rest_interrupted(&self, now: Duration) -> bool {
        self.untracked_attack
            .and_then(|at| now.checked_sub(at))
            .is_some_and(|age| age < SWING_MEMORY)
    }

    /// Use the same admission, spawn revisions and expiry as the observation.
    /// Only compare recent contacts, without projecting a scene at every step.
    pub(crate) fn under_attack(
        &self,
        world: &eq_client_core::world::ClientWorld,
        now: Duration,
    ) -> bool {
        if !world.in_world() || world.session_id() != Some(self.admission) {
            return false;
        }
        let Some(me) = world.player() else {
            return false;
        };
        self.rest_interrupted(now)
            || self.contacts.iter().any(|(&id, contact)| {
                contact
                    .attacked
                    .get(&(me.spawn_id, self.admission))
                    .and_then(|at| now.checked_sub(*at))
                    .is_some_and(|age| age < SWING_MEMORY)
                    && contact.live_npc(world, id)
            })
    }

    // Damage without an attacker can interrupt rest, but it cannot turn a
    // member back from the walk home. Match the victim in the observation.
    pub(crate) fn group_attacked(
        &self,
        world: &eq_client_core::world::ClientWorld,
        now: Duration,
        hold: &PullHold,
    ) -> bool {
        self.group_attackers(world, now)
            .any(|(id, revision, victim)| !hold.veto(id, revision, world.is_player(victim)))
    }

    // A held attacker still matters for deciding whether to evacuate.
    pub(crate) fn group_attackers<'a>(
        &'a self,
        world: &'a eq_client_core::world::ClientWorld,
        now: Duration,
    ) -> impl Iterator<Item = (u16, u64, u16)> + 'a {
        let me = world
            .player()
            .filter(|_| world.in_world() && world.session_id() == Some(self.admission))
            .map(|p| (p.spawn_id, self.admission));
        let mut roster = None;
        self.contacts.iter().filter_map(move |(&id, contact)| {
            let victim = contact.current_victim(now)?;
            let personal = victim == me?;
            (contact.live_npc(world, id)
                && (personal
                    || roster
                        .get_or_insert_with(|| crate::resources::observed_roster(world))
                        .iter()
                        .any(|member| member.spawn_id.zip(member.revision) == Some(victim))))
            .then_some((id, contact.revision, victim.0))
        })
    }

    /// Record a received melee swing, including a miss. For a confirmed taunt
    /// record the player as the new victim. A button press alone is no evidence.
    /// Supply spawn ID and revision for each actor, or no victim to clear one.
    pub fn record(
        &mut self,
        admission: u64,
        npc: (u16, u64),
        victim: Option<(u16, u64)>,
        at: Duration,
    ) {
        if admission != self.admission || self.contacts.get(&npc.0).is_some_and(|c| at < c.at) {
            return;
        }
        let mut attacked = self
            .contacts
            .remove(&npc.0)
            .filter(|contact| contact.revision == npc.1)
            .map_or_else(BTreeMap::new, |contact| contact.attacked);
        attacked.retain(|_, last| at.saturating_sub(*last) < SWING_MEMORY);
        if let Some(key) = victim {
            attacked.insert(key, at);
        }
        self.contacts.insert(
            npc.0,
            Contact {
                revision: npc.1,
                victim,
                at,
                attacked,
            },
        );
    }

    /// Last known victim of this NPC incarnation, before the five-second
    /// expiry. The caller determines whether the NPC is still alive.
    pub fn victim(
        &self,
        admission: u64,
        now: Duration,
        npc_id: u16,
        revision: u64,
    ) -> Option<(u16, u64)> {
        self.contacts
            .get(&npc_id)
            .filter(|c| admission == self.admission && c.revision == revision)
            .and_then(|c| c.current_victim(now))
    }

    /// Replace the victim fields using current spawn identities and a monotonic
    /// clock. A switch to an outsider clears both group and personal attribution.
    pub fn project(
        &self,
        admission: u64,
        now: Duration,
        actor: &mut ActorObs,
        self_id: u16,
        group: &[GroupMemberObs],
    ) {
        let victim = self
            .victim(admission, now, actor.spawn_id, actor.revision)
            .filter(|_| actor.kind == ActorKind::Npc && actor.posture != PostureKind::Dead);
        actor.combat.is_hitting_me = victim.is_some_and(|(id, _)| id == self_id);
        actor.combat.hitting_group_member = victim
            .filter(|&(id, revision)| {
                id != self_id
                    && group
                        .iter()
                        .any(|m| m.spawn_id == Some(id) && m.revision == Some(revision))
            })
            .map(|(id, _)| id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActorCombatObs, CombatRole, ConColor};

    fn rat() -> ActorObs {
        ActorObs {
            spawn_id: 3,
            revision: 4,
            kind: ActorKind::Npc,
            name: "Rat".into(),
            level: None,
            con_known: false,
            con_color: None,
            hostility: Hostility::Unknown,
            attackable: false,
            hp_pct: None,
            pos: [3.0, 0.0, 4.0],
            vel: [0.0; 3],
            heading: 0.0,
            body_radius: 1.0,
            combat: ActorCombatObs {
                goal_authorized: false,
                in_melee_range: false,
                melee_reach: 2.0,
                is_hitting_me: false,
                hitting_group_member: None,
            },
            distance: 5.0,
            rel_bearing: 0.0,
            target_facing_rel: 0.0,
            posture: PostureKind::Standing,
            is_group_member: false,
        }
    }

    fn camp(filter: CampFilter) -> GoalDirective {
        GoalDirective::HoldCamp {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            radius: 5.0,
            role: CombatRole::Solo,
            filter,
        }
    }

    fn reply(faction: u32) -> TargetEvidence {
        TargetEvidence {
            merchant: false,
            player_pet: false,
            considered: Some((
                4,
                Consideration {
                    target_id: 3,
                    faction,
                    color: ConColor::White,
                    hit_points: None,
                },
            )),
            assisted: None,
        }
    }

    #[test]
    fn untracked_attacks_only_extend_the_current_admissions_quiet_window() {
        let mut evidence = LatestVictims::new(1);
        evidence.interrupt_rest(2, Duration::ZERO);
        assert!(!evidence.rest_interrupted(Duration::ZERO));
        evidence.interrupt_rest(1, Duration::from_secs(2));
        evidence.interrupt_rest(1, Duration::ZERO);
        assert!(evidence.rest_interrupted(Duration::from_secs(6)));
        assert!(!evidence.rest_interrupted(Duration::from_secs(7)));
    }

    #[test]
    fn mana_rest_needs_quiet_and_both_bars_must_recover() {
        let base = camp(CampFilter::default());
        let mut source = GoalSource::new(base.clone());
        let rest = GoalDirective::Rest { target_hp_pct: 90 };
        assert_eq!(source.update(100, false, &[]), &base);
        source.mana = Some(49);
        assert_eq!(source.update(100, true, &[]), &base);
        assert_eq!(source.update(100, false, &[]), &rest);
        let mut rat = rat();
        rat.combat.is_hitting_me = true;
        assert_eq!(source.update(100, false, &[rat]), &base);
        assert_eq!(source.update(10, false, &[]), &rest);
        source.mana = Some(90);
        assert_eq!(source.update(89, false, &[]), &rest);
        source.mana = Some(89);
        assert_eq!(source.update(90, false, &[]), &rest);
        source.mana = None;
        assert_eq!(source.update(90, false, &[]), &base);
    }

    #[test]
    fn rest_requires_quiet_and_resumes_the_original_goal() {
        let base = camp(CampFilter::default());
        let mut source = GoalSource::new(base.clone());
        let mut actor = rat();
        let rest = GoalDirective::Rest { target_hp_pct: 90 };
        assert_eq!(source.update(50, false, &[]), &base);
        assert_eq!(source.update(49, true, &[]), &base);
        actor.combat.hitting_group_member = Some(9);
        assert_eq!(
            source.update(49, false, std::slice::from_ref(&actor)),
            &base
        );
        assert_eq!(source.update(49, false, &[]), &rest);
        assert_eq!(source.base(), &base);
        assert_eq!(source.rest_until(), 90);
        assert_eq!(source.update(89, false, &[]), &rest);
        assert_eq!(source.update(90, false, &[]), &base);
        assert_eq!(source.update(49, false, &[]), &rest);
        actor.combat.hitting_group_member = None;
        actor.combat.is_hitting_me = true;
        assert_eq!(source.update(10, false, &[actor]), &base);
    }

    #[test]
    fn custom_thresholds_apply_to_assisting_and_never_replace_a_manual_goal() {
        let base = GoalDirective::AssistMember {
            member_spawn_id: 8,
            member_revision: 2,
            role: CombatRole::MainTank,
        };
        for (low, high) in [(40, 40), (60, 30), (50, 101)] {
            assert!(GoalSource::new(base.clone()).with_rest(low, high).is_none());
        }
        let mut source = GoalSource::new(base.clone()).with_rest(35, 75).unwrap();
        assert_eq!(source.rest_until(), 75);
        assert_eq!(source.update(35, false, &[]), &base);
        assert_eq!(
            source.update(34, false, &[]),
            &GoalDirective::Rest { target_hp_pct: 75 }
        );
        source.set_goal(GoalDirective::Idle);
        assert_eq!(source.update(5, false, &[]), &GoalDirective::Idle);
    }

    #[test]
    fn protected_actors_and_old_considerations_cannot_authorize_combat() {
        let goal = camp(CampFilter::default());
        let mut actor = rat();
        for code in [6, 7] {
            assert!(goal.assess(&mut actor, reply(code)));
        }
        // Wire code 9 is apprehensive. Neither camp setting asks to pull it.
        for allow_neutral in [false, true] {
            let filter = CampFilter {
                allow_neutral,
                ..CampFilter::default()
            };
            assert!(!camp(filter).assess(&mut actor, reply(9)));
            assert!(!actor.attackable);
        }
        actor.combat.is_hitting_me = true;
        assert!(goal.assess(&mut actor, reply(9)));
        actor.combat.is_hitting_me = false;
        actor.revision = 5;
        assert!(!goal.assess(&mut actor, reply(6)));
        assert!(!actor.con_known && !actor.attackable);
        actor.revision = 4;
        actor.combat.is_hitting_me = true;
        for code in 1..=4 {
            assert!(!goal.assess(&mut actor, reply(code)));
            assert!(!actor.attackable);
        }
        for facts in [
            TargetEvidence {
                merchant: true,
                ..reply(6)
            },
            TargetEvidence {
                player_pet: true,
                ..reply(6)
            },
        ] {
            assert!(!goal.assess(&mut actor, facts));
        }
        for kind in [
            ActorKind::Player,
            ActorKind::NpcCorpse,
            ActorKind::PlayerCorpse,
        ] {
            actor.kind = kind;
            assert!(!goal.assess(&mut actor, reply(6)));
        }
        actor.kind = ActorKind::Npc;
        actor.posture = PostureKind::Dead;
        assert!(!goal.assess(&mut actor, reply(6)));
    }

    #[test]
    fn camp_filters_and_three_dimensional_radius_constrain_authorization() {
        let mut actor = rat();
        let filter = CampFilter {
            allow_neutral: true,
            max_con_color: Some(ConColor::White),
            allowed_names: vec!["rAT".into(), "Bat".into()],
            excluded_names: vec!["BAT".into()],
        };
        let goal = camp(filter);
        for code in [5, 8] {
            assert!(!camp(CampFilter::default()).assess(&mut actor, reply(code)));
            assert!(goal.assess(&mut actor, reply(code)));
        }
        for color in [ConColor::Yellow, ConColor::Other(3)] {
            let mut facts = reply(6);
            facts.considered.as_mut().unwrap().1.color = color;
            assert!(!goal.assess(&mut actor, facts));
            assert!(actor.attackable);
        }
        for name in ["bat", "Guard"] {
            actor.name = name.into();
            assert!(!goal.assess(&mut actor, reply(6)));
        }
        actor.name = "Rat".into();
        actor.pos[2] = 4.1;
        assert!(!goal.assess(&mut actor, reply(6)));
        actor.combat.hitting_group_member = Some(8);
        assert!(goal.assess(&mut actor, reply(6)));
    }

    #[test]
    fn missing_actor_facts_only_block_goals_the_actor_could_affect() {
        let key = (3, 4);
        let goal = camp(CampFilter {
            excluded_names: vec!["Guard".into()],
            ..CampFilter::default()
        });
        let far = [0.0, 0.0, 6.0];
        assert!(!goal.omission_matters(key, far, None, None, false));
        assert!(goal.omission_matters(key, [f32::NAN; 3], None, None, false));
        assert!(goal.omission_matters(key, rat().pos, None, None, false));
        assert!(!goal.omission_matters(key, rat().pos, Some("GUARD"), None, false));
        assert!(goal.omission_matters(key, far, Some("Guard"), None, true));
        let engage = GoalDirective::EngageTarget {
            spawn_id: 3,
            revision: 4,
            role: CombatRole::Solo,
        };
        assert!(engage.omission_matters(key, far, None, None, false));
        assert!(!engage.omission_matters((3, 5), far, None, None, true));
        assert!(!GoalDirective::Idle.omission_matters(key, far, None, None, false));
        assert!(GoalDirective::Idle.omission_matters(key, far, None, None, true));
    }

    #[test]
    fn defense_bypasses_every_camp_filter_but_never_overrides_protection() {
        let goal = camp(CampFilter {
            allow_neutral: false,
            max_con_color: Some(ConColor::Blue),
            allowed_names: vec!["Bat".into()],
            excluded_names: vec!["Rat".into()],
        });
        let mut actor = rat();
        actor.pos[2] = 40.0;
        assert!(!goal.assess(&mut actor, reply(5)));
        for personal in [true, false] {
            actor.combat.is_hitting_me = personal;
            actor.combat.hitting_group_member = (!personal).then_some(8);
            assert!(goal.assess(&mut actor, reply(5)));
            assert!(goal.assess(&mut actor, reply(6)));
            assert!(!goal.assess(&mut actor, reply(4)));
            assert!(!goal.assess(
                &mut actor,
                TargetEvidence {
                    merchant: true,
                    ..reply(5)
                }
            ));
            assert!(!goal.assess(
                &mut actor,
                TargetEvidence {
                    player_pet: true,
                    ..reply(5)
                }
            ));
            actor.kind = ActorKind::Player;
            assert!(!goal.assess(&mut actor, reply(5)));
            actor.kind = ActorKind::Npc;
        }
    }

    #[test]
    fn deliberate_neutrals_need_current_consideration_and_both_assist_identities() {
        let engage = GoalDirective::EngageTarget {
            spawn_id: 3,
            revision: 4,
            role: CombatRole::Solo,
        };
        let assist = GoalDirective::AssistMember {
            member_spawn_id: 8,
            member_revision: 2,
            role: CombatRole::MeleeDps,
        };
        let mut actor = rat();
        let selected = Some(AssistSelection {
            member: (8, 2),
            target: (3, 4),
        });
        let unknown = TargetEvidence {
            considered: None,
            assisted: selected,
            ..reply(5)
        };
        let consider = Some(TargetAction::Consider {
            spawn_id: 3,
            revision: 4,
        });
        assert_eq!(
            camp(CampFilter::default()).consider_candidate(&actor, unknown),
            consider
        );
        assert_eq!(
            GoalDirective::Idle.consider_candidate(&actor, unknown),
            None
        );
        for goal in [&engage, &assist] {
            assert_eq!(goal.consider_candidate(&actor, unknown), consider);
            assert!(!goal.assess(&mut actor, unknown));
            for code in [5, 8] {
                let facts = TargetEvidence {
                    assisted: selected,
                    ..reply(code)
                };
                assert!(goal.assess(&mut actor, facts));
                assert_eq!(goal.consider_candidate(&actor, facts), None);
                assert!(!goal.assess(
                    &mut actor,
                    TargetEvidence {
                        merchant: true,
                        ..facts
                    }
                ));
                assert!(!goal.assess(
                    &mut actor,
                    TargetEvidence {
                        player_pet: true,
                        ..facts
                    }
                ));
            }
            assert!(!goal.assess(
                &mut actor,
                TargetEvidence {
                    assisted: selected,
                    ..reply(1)
                }
            ));
            actor.revision = 5;
            assert_eq!(goal.consider_candidate(&actor, unknown), None);
            actor.revision = 4;
        }
        for (member, target) in [((8, 3), (3, 4)), ((8, 2), (3, 5))] {
            let facts = TargetEvidence {
                assisted: Some(AssistSelection { member, target }),
                ..reply(5)
            };
            assert!(!assist.assess(&mut actor, facts));
            assert!(!actor.attackable);
        }
    }

    #[test]
    fn assist_pins_both_identities_and_idle_allows_only_defense() {
        let mut actor = rat();
        let assist = GoalDirective::AssistMember {
            member_spawn_id: 8,
            member_revision: 2,
            role: CombatRole::MeleeDps,
        };
        let engage = GoalDirective::EngageTarget {
            spawn_id: 3,
            revision: 4,
            role: CombatRole::Solo,
        };
        for (member, target, expected) in [
            ((8, 2), (3, 4), true),
            ((8, 3), (3, 4), false),
            ((8, 2), (3, 5), false),
        ] {
            let facts = TargetEvidence {
                assisted: Some(AssistSelection { member, target }),
                ..reply(6)
            };
            assert_eq!(assist.assess(&mut actor, facts), expected);
        }
        assert!(engage.assess(&mut actor, reply(6)));
        assert!(!GoalDirective::Idle.assess(&mut actor, reply(6)));
        actor.revision = 5;
        actor.combat.is_hitting_me = true;
        assert!(!engage.assess(&mut actor, reply(6)));
        assert!(assist.assess(&mut actor, reply(6)));
        assert!(GoalDirective::Idle.assess(&mut actor, reply(6)));
    }

    #[test]
    fn a_late_swing_cannot_reopen_a_cleared_or_replaced_contact() {
        let mut victims = LatestVictims::new(1);
        let ms = Duration::from_millis;
        let victim = Some((8, 2));
        victims.record(1, (3, 4), victim, ms(9));
        assert_eq!(victims.victim(1, ms(8), 3, 4), None);
        assert_eq!(victims.victim(2, ms(9), 3, 4), None);
        assert_eq!(victims.victim(1, ms(9), 3, 4), victim);
        victims.record(1, (3, 4), None, ms(10));
        victims.record(1, (3, 4), victim, ms(9));
        assert_eq!(victims.victim(1, ms(10), 3, 4), None);
        victims.record(1, (3, 5), victim, ms(10));
        assert_eq!(victims.victim(1, ms(10), 3, 5), victim);
        let mut actor = rat();
        actor.revision = 5;
        actor.posture = PostureKind::Dead;
        victims.project(1, ms(10), &mut actor, 8, &[]);
        assert!(!actor.combat.is_hitting_me);
    }

    #[test]
    fn only_the_latest_victim_counts_until_switch_taunt_or_expiry() {
        let mut victims = LatestVictims::new(10);
        let mut actor = rat();
        let mut group = [GroupMemberObs {
            roster_index: 0,
            name: String::new(),
            spawn_id: Some(8),
            revision: Some(2),
            class_id: None,
            hp_pct: None,
            pos: None,
            distance: None,
            is_leader: false,
        }];
        let npc = (3, 4);
        let ms = Duration::from_millis;
        victims.record(10, npc, Some((8, 2)), ms(0));
        victims.project(10, ms(4_999), &mut actor, 1, &group);
        assert_eq!(actor.combat.hitting_group_member, Some(8));
        group[0].revision = Some(3);
        victims.project(10, ms(4_999), &mut actor, 1, &group);
        assert_eq!(actor.combat.hitting_group_member, None);
        group[0].revision = Some(2);
        victims.project(10, ms(5_000), &mut actor, 1, &group);
        assert_eq!(actor.combat.hitting_group_member, None);
        victims.record(10, npc, Some((8, 2)), ms(5_100));
        victims.record(10, npc, Some((1, 1)), ms(5_101));
        victims.record(9, npc, Some((8, 2)), ms(5_102));
        victims.project(10, ms(5_102), &mut actor, 1, &group);
        assert!(actor.combat.is_hitting_me);
        assert_eq!(actor.combat.hitting_group_member, None);
        victims.record(10, npc, Some((7, 1)), ms(5_103));
        victims.project(10, ms(5_103), &mut actor, 1, &group);
        assert!(!actor.combat.is_hitting_me);
        assert_eq!(actor.combat.hitting_group_member, None);
        victims.record(10, npc, Some((1, 1)), ms(5_104));
        actor.revision = 5;
        victims.project(10, ms(5_104), &mut actor, 1, &group);
        assert!(!actor.combat.is_hitting_me);
    }
}
