//! Resolve a HUD goal against the current admission on the input frame.
//! Selecting a goal never issues commands or changes who owns control.

use crate::{CampFilter, CombatRole, GoalDirective, GoalSource, observed_roster};
use eq_client_core::{
    PostureState, SpawnKind,
    services::Service,
    targeting,
    world::{ClientWorld, Spawn},
};

/// Manual objectives available in the agent HUD.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoalChoice {
    /// Defend the player's current position.
    HoldCampHere,
    /// Assist the selected party member.
    AssistCurrentTarget,
    /// Follow the selected party member.
    FollowCurrentTarget,
    /// Engage the selected NPC subject to normal combat checks.
    EngageCurrentTarget,
    /// Recover to the configured health threshold.
    Rest,
    /// Stop pursuing an objective.
    Idle,
}

impl GoalChoice {
    /// Button order for the graphical host.
    pub const ALL: [Self; 6] = [
        Self::HoldCampHere,
        Self::AssistCurrentTarget,
        Self::FollowCurrentTarget,
        Self::EngageCurrentTarget,
        Self::Rest,
        Self::Idle,
    ];

    /// Button text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::HoldCampHere => "Hold Camp Here",
            Self::AssistCurrentTarget => "Assist Current Target",
            Self::FollowCurrentTarget => "Follow Current Target",
            Self::EngageCurrentTarget => "Engage Current Target",
            Self::Rest => "Rest",
            Self::Idle => "Idle",
        }
    }
}

/// Retain one selector per character across goal changes. Only settings
/// survive a change. Actor bindings always come from the current world.
pub struct GoalSelector {
    role: CombatRole,
    radius: f32,
    filter: CampFilter,
    distance: f32,
    until: u8,
}

impl GoalSelector {
    /// Seed from the underlying objective even during automatic rest.
    /// Without overrides use a solo role, 30-unit radius and 5-unit follow distance.
    #[must_use]
    pub fn new(source: &GoalSource) -> Self {
        let mut settings = Self {
            role: CombatRole::Solo,
            radius: 30.,
            filter: CampFilter::default(),
            distance: 5.,
            until: source.rest_until(),
        };
        match source.base() {
            GoalDirective::HoldCamp {
                role,
                radius,
                filter,
                ..
            } => {
                settings.role = *role;
                settings.radius = *radius;
                settings.filter.clone_from(filter);
            }
            GoalDirective::AssistMember { role, .. } | GoalDirective::EngageTarget { role, .. } => {
                settings.role = *role;
            }
            GoalDirective::FollowMember { distance, .. } => settings.distance = *distance,
            GoalDirective::Rest { target_hp_pct } => settings.until = *target_hp_pct,
            GoalDirective::Idle | GoalDirective::MoveTo { .. } => {}
        }
        settings
    }

    /// Resolve on the button press, even if a preview succeeded earlier.
    /// Apply a successful result with [`GoalSource::set_goal`] in this same
    /// admission. An unassessed NPC may need consideration before combat.
    ///
    /// # Errors
    /// Returns a short display reason for missing, invalid or changed
    /// selections. Idle remains available when the character leaves play.
    pub fn resolve(
        &self,
        choice: GoalChoice,
        world: &ClientWorld,
    ) -> Result<GoalDirective, &'static str> {
        if choice != GoalChoice::Idle && !world.in_world() {
            return Err("Wait until your character is in the world.");
        }
        let role = self.role;
        match choice {
            GoalChoice::Idle => Ok(GoalDirective::Idle),
            GoalChoice::Rest if (1..=100).contains(&self.until) => Ok(GoalDirective::Rest {
                target_hp_pct: self.until,
            }),
            GoalChoice::Rest => Err("Choose a health threshold between 1 and 100."),
            GoalChoice::HoldCampHere => {
                let p = world
                    .player()
                    .ok_or("Wait for your character's position.")?
                    .position;
                if ![p.x, p.y, p.z, self.radius].into_iter().all(f32::is_finite)
                    || self.radius <= 0.
                {
                    return Err("Camp needs a valid position and positive radius.");
                }
                Ok(GoalDirective::HoldCamp {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    radius: self.radius,
                    role,
                    filter: self.filter.clone(),
                })
            }
            GoalChoice::AssistCurrentTarget | GoalChoice::FollowCurrentTarget => {
                let (member_spawn_id, member_revision) = selected_member(world)?;
                if choice == GoalChoice::AssistCurrentTarget {
                    Ok(GoalDirective::AssistMember {
                        member_spawn_id,
                        member_revision,
                        role,
                    })
                } else if self.distance.is_finite() && self.distance > 0. {
                    Ok(GoalDirective::FollowMember {
                        member_spawn_id,
                        member_revision,
                        distance: self.distance,
                    })
                } else {
                    Err("Choose a positive follow distance.")
                }
            }
            GoalChoice::EngageCurrentTarget => {
                let spawn = selected(world)?;
                let s = &spawn.state;
                if s.kind != SpawnKind::Npc
                    || s.class.is_none()
                    || matches!(
                        Service::of(s),
                        Some(Service::Merchant | Service::AdventureMerchant)
                    )
                    || s.pet_owner.is_some_and(|owner| {
                        world.is_player(owner)
                            || world
                                .spawn(owner)
                                .is_none_or(|p| p.state.kind != SpawnKind::Npc)
                    })
                {
                    return Err("Select a living NPC other than a merchant or player pet.");
                }
                Ok(GoalDirective::EngageTarget {
                    spawn_id: s.spawn_id,
                    revision: spawn.revision,
                    role,
                })
            }
        }
    }
}

fn selected(world: &ClientWorld) -> Result<&Spawn, &'static str> {
    // TargetState::revision belongs to the selection. A directive pins
    // the spawn revision, which can change independently on replacement.
    let id = world
        .target_intent()
        .and_then(|s| s.spawn_id)
        .filter(|&id| id != 0 && !world.is_player(id))
        .ok_or("Select another character and wait for the target to settle.")?;
    let spawn = world.spawn(id).ok_or("Select a current target.")?;
    let s = &spawn.state;
    let p = s.position;
    if spawn.revision == 0
        || s.invisible
        || world.hides_by_body(s)
        || !world.interacts_with(s)
        || targeting::unavailable(world, false, id).is_some()
        || spawn.is_corpse()
        || !matches!(
            spawn.posture.or(s.posture),
            Some(PostureState::Standing | PostureState::Ducking | PostureState::Sitting)
        )
        || ![p.x, p.y, p.z].into_iter().all(f32::is_finite)
    {
        return Err("Select a visible, living target.");
    }
    Ok(spawn)
}

fn selected_member(world: &ClientWorld) -> Result<(u16, u64), &'static str> {
    let spawn = selected(world)?;
    let id = spawn.state.spawn_id;
    let members = observed_roster(world);
    let mut matching = members.iter().filter(|m| m.spawn_id == Some(id));
    if spawn.state.kind != SpawnKind::Player
        || !matching
            .next()
            .is_some_and(|m| m.revision == Some(spawn.revision))
        || matching.next().is_some()
    {
        return Err("Select one living group member in this zone.");
    }
    Ok((id, spawn.revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actors::tests::{admitted, npc};
    use eq_client_core::{
        WorldEvent, WorldUpdate,
        group::GroupUpdate,
        services::MERCHANT_CLASS,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::NoSpells,
    };
    use std::time::Instant;

    fn game(world: &mut ClientWorld, event: WorldEvent) {
        world.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
    }

    fn selected_world(spawn: eq_client_core::SpawnState) -> ClientWorld {
        let mut w = admitted();
        let id = spawn.spawn_id;
        game(&mut w, WorldEvent::Spawns(vec![spawn]));
        game(
            &mut w,
            WorldEvent::TargetAnswer(Admitted {
                session_id: 1,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision: 900,
                        spawn_id: Some(id),
                        available: true,
                    },
                },
            }),
        );
        w
    }

    #[test]
    fn camp_and_role_survive_automatic_rest_and_manual_changes() {
        let filter = CampFilter {
            allow_neutral: true,
            max_con_color: Some(crate::ConColor::Blue),
            allowed_names: vec!["Rat".into()],
            excluded_names: vec!["Guard".into()],
        };
        let role = CombatRole::MainTank;
        let mut goals = GoalSource::new(GoalDirective::HoldCamp {
            x: 21.,
            y: 22.,
            z: 23.,
            radius: 17.,
            role,
            filter: filter.clone(),
        })
        .with_rest(45, 78)
        .unwrap();
        let rest = GoalDirective::Rest { target_hp_pct: 78 };
        assert_eq!(goals.update(44, false, &[]), &rest);
        let selector = GoalSelector::new(&goals);
        let w = selected_world(npc(42));
        let engage = selector
            .resolve(GoalChoice::EngageCurrentTarget, &w)
            .unwrap();
        assert_eq!(
            engage,
            GoalDirective::EngageTarget {
                spawn_id: 42,
                revision: w.spawn(42).unwrap().revision,
                role
            }
        );
        goals.set_goal(engage);
        assert_eq!(selector.resolve(GoalChoice::Rest, &w), Ok(rest));
        goals.set_goal(selector.resolve(GoalChoice::Idle, &w).unwrap());
        assert_eq!(
            selector.resolve(GoalChoice::HoldCampHere, &w),
            Ok(GoalDirective::HoldCamp {
                x: 0.,
                y: 0.,
                z: 0.,
                radius: 17.,
                role,
                filter,
            })
        );
        assert_eq!(goals.active(), &GoalDirective::Idle);
    }

    #[test]
    fn member_actions_bind_the_selected_player_only_while_unique_and_present() {
        let role = CombatRole::MeleeDps;
        let assist = GoalSelector::new(&GoalSource::new(GoalDirective::EngageTarget {
            spawn_id: 77,
            revision: 8,
            role,
        }));
        let follow = GoalSelector::new(&GoalSource::new(GoalDirective::FollowMember {
            member_spawn_id: 99,
            member_revision: 77,
            distance: 12.,
        }));
        let mut friend = npc(22);
        friend.kind = SpawnKind::Player;
        friend.name = "Friend".into();
        let mut w = selected_world(friend.clone());
        assert!(assist.resolve(GoalChoice::AssistCurrentTarget, &w).is_err());
        game(
            &mut w,
            WorldEvent::Group(GroupUpdate::Members {
                leader: "Friend".into(),
                members: vec!["Friend".into()],
            }),
        );
        let member_revision = w.spawn(22).unwrap().revision;
        game(
            &mut w,
            WorldEvent::HealthPercent {
                spawn_id: 22,
                percent: 0,
            },
        );
        assert_eq!(
            assist.resolve(GoalChoice::AssistCurrentTarget, &w),
            Ok(GoalDirective::AssistMember {
                member_spawn_id: 22,
                member_revision,
                role,
            })
        );
        assert_eq!(
            follow.resolve(GoalChoice::FollowCurrentTarget, &w),
            Ok(GoalDirective::FollowMember {
                member_spawn_id: 22,
                member_revision,
                distance: 12.,
            })
        );
        assert!(assist.resolve(GoalChoice::EngageCurrentTarget, &w).is_err());
        friend.spawn_id = 23;
        game(&mut w, WorldEvent::Spawns(vec![friend]));
        assert!(assist.resolve(GoalChoice::AssistCurrentTarget, &w).is_err());
        assert!(follow.resolve(GoalChoice::FollowCurrentTarget, &w).is_err());
    }

    #[test]
    fn local_choice_and_reused_spawn_never_redirect_an_engage_request() {
        let selector = GoalSelector::new(&GoalSource::new(GoalDirective::Idle));
        let engage = |world: &ClientWorld| selector.resolve(GoalChoice::EngageCurrentTarget, world);
        let mut w = admitted();
        game(&mut w, WorldEvent::Spawns(vec![npc(42)]));
        w.select_target(Some(42));
        assert!(engage(&w).is_err());
        let mut w = selected_world(npc(42));
        assert!(engage(&w).is_ok());
        game(
            &mut w,
            WorldEvent::HealthPercent {
                spawn_id: 42,
                percent: 0,
            },
        );
        assert!(engage(&w).is_ok());
        game(&mut w, WorldEvent::Spawns(vec![npc(42)]));
        assert!(engage(&w).is_err());
        let mut merchant = npc(42);
        merchant.class = Some(MERCHANT_CLASS);
        let mut pet = npc(42);
        pet.pet_owner = Some(7);
        let mut corpse = npc(42);
        corpse.kind = SpawnKind::NpcCorpse;
        let mut hidden = npc(42);
        hidden.invisible = true;
        for invalid in [merchant, pet, corpse, hidden] {
            assert!(engage(&selected_world(invalid)).is_err());
        }
    }

    #[test]
    fn only_idle_survives_departure_and_invalid_camp_settings_do_not_expand_scope() {
        let selector = GoalSelector::new(&GoalSource::new(GoalDirective::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: f32::INFINITY,
            role: CombatRole::Solo,
            filter: CampFilter::default(),
        }));
        assert!(
            selector
                .resolve(GoalChoice::HoldCampHere, &admitted())
                .is_err()
        );
        let away = ClientWorld::default();
        for choice in GoalChoice::ALL {
            assert_ne!(choice.label(), "");
            assert_eq!(
                selector.resolve(choice, &away).is_ok(),
                choice == GoalChoice::Idle
            );
        }
    }
}
