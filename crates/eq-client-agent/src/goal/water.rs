//! Water permissions follow the bound objective, even for a learned policy.
use crate::{GoalDirective as Goal, LocomotionIntent as Motion};

impl Goal {
    pub(crate) fn permits_crossing(&self, intent: &Motion) -> bool {
        match (self, intent) {
            (
                Self::FollowMember {
                    member_spawn_id,
                    member_revision,
                    ..
                },
                Motion::StickTarget {
                    spawn_id,
                    revision,
                    behind: false,
                    ..
                },
            ) => (member_spawn_id, member_revision) == (spawn_id, revision),
            (
                Self::MoveTo { x, y, z, .. } | Self::HoldCamp { x, y, z, .. },
                Motion::NavigateTo {
                    x: tx,
                    y: ty,
                    z: tz,
                    ..
                },
            ) => (x, y, z) == (tx, ty, tz),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_bound_destination_or_member_can_authorize_a_crossing() {
        let follow = Goal::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 5.,
        };
        let stick = |revision| Motion::StickTarget {
            spawn_id: 8,
            revision,
            desired_range: 5.,
            behind: false,
        };
        let point = Goal::MoveTo {
            x: 1.,
            y: 2.,
            z: 3.,
            stop_radius: 2.,
        };
        let walk = |z| Motion::NavigateTo {
            x: 1.,
            y: 2.,
            z,
            stop_radius: 2.,
        };
        assert!(follow.permits_crossing(&stick(3)));
        assert!(!follow.permits_crossing(&stick(4)));
        assert!(point.permits_crossing(&walk(3.)));
        assert!(!point.permits_crossing(&walk(4.)));
        let camp = Goal::HoldCamp {
            x: 1.,
            y: 2.,
            z: 3.,
            radius: 10.,
            role: crate::CombatRole::Solo,
            filter: crate::CampFilter::default(),
        };
        assert!(camp.permits_crossing(&walk(3.)));
        assert!(!camp.permits_crossing(&walk(4.)));
        assert!(!camp.permits_crossing(&stick(3)));
        for goal in [
            Goal::Idle,
            Goal::Rest { target_hp_pct: 80 },
            Goal::EngageTarget {
                spawn_id: 8,
                revision: 3,
                role: crate::CombatRole::Solo,
            },
        ] {
            assert!(!goal.permits_crossing(&walk(3.)));
            assert!(!goal.permits_crossing(&stick(3)));
        }
    }
}
