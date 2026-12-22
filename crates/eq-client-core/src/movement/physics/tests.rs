use super::*;
use crate::movement::frame::{
    GroundFrameFacts, SurfaceFacts, SurfaceRunFacts, SwimFrameFacts, ground_frame,
    surface_continues, surface_eligible, swim_frame,
};

/// Walks every combination of `facts` yes or no answers on four threads.
fn every_combination(facts: u32, check: impl Fn(u32) + Sync) {
    let end = 1_u32 << facts;
    std::thread::scope(|scope| {
        for start in 0..4 {
            let check = &check;
            scope.spawn(move || (start..end).step_by(4).for_each(check));
        }
    });
}

/// The keys are the player's: nothing takes them, and no text field or
/// other window has them.
fn takers(bits: u32, first: u32) -> (bool, States) {
    let bit = |n: u32| bits >> (first + n) & 1 == 1;
    let (detached, stunned, granted) = (bit(0), bit(1), bit(2));
    (
        !detached && !stunned && granted,
        States::default()
            .with(State::Detached, detached)
            .with(State::Stunned, stunned)
            .with(State::NoGrant, !granted),
    )
}

#[test]
fn the_table_gives_every_combination_the_swim_frames_answer_it_had_with_the_keys() {
    every_combination(28, |bits| {
        let bit = |n: u32| bits >> n & 1 == 1;
        let (free, states) = takers(bits, 25);
        let facts = SwimFrameFacts {
            focused: free,
            passive: false,
            read: bit(0),
            tapped_between: bit(1),
            at_line: bit(2),
            jumping: bit(3),
            crouching: bit(4),
            supported: bit(5),
            standing: bit(6),
            swimming: bit(7),
            flying: bit(8),
            placement_blocked: bit(9),
            pad: bit(10),
            riding: bit(11),
            boating: bit(12),
            stunned: bit(13),
            shoreline: bit(14),
            straddling: bit(15),
            following: bit(16),
            script_routing: bit(17),
            script_faces: bit(18),
            jump_key: bit(19),
            duck_key: bit(20),
            water_jump: bit(21),
            surface_hop: bit(22),
            ground_frame: bit(23),
            fly_option: bit(24),
        };
        let states = states
            .with(State::SwimUnread, !facts.read)
            .with(State::TappedBetween, facts.tapped_between)
            .with(State::AtZoneLine, facts.at_line)
            .with(State::Jumping, facts.jumping)
            .with(State::Crouching, facts.crouching)
            .with(State::StrokeUnread, !facts.supported)
            .with(State::NotStanding, !facts.standing)
            .with(State::Dry, !facts.swimming)
            .with(State::Flying, facts.flying)
            .with(State::PlacementHeld, facts.placement_blocked)
            .with(State::PadPending, facts.pad)
            .with(State::OnLift, facts.riding)
            .with(State::OnBoat, facts.boating)
            .with(State::StunnedWalker, facts.stunned)
            .with(State::Shoreline, facts.shoreline)
            .with(State::GrantUnapplied, facts.straddling)
            .with(State::Following, facts.following)
            .with(State::ScriptRoute, facts.script_routing)
            .with(State::ScriptTurnsSwimmer, facts.script_faces)
            .with(State::JumpHeld, facts.jump_key)
            .with(State::DuckHeld, facts.duck_key)
            .with(State::WaterJump, facts.water_jump)
            .with(State::SurfaceHop, facts.surface_hop)
            .with(State::GroundFrame, facts.ground_frame)
            .with(State::FlyOption, facts.fly_option);
        assert_eq!(
            states.against(Physics::Swim).is_none(),
            swim_frame(facts),
            "{facts:?}"
        );
    });
}

#[test]
fn the_table_gives_every_combination_the_ground_frame_answer_it_had_with_the_keys() {
    every_combination(25, |bits| {
        let bit = |n: u32| bits >> n & 1 == 1;
        let (free, states) = takers(bits, 22);
        let facts = GroundFrameFacts {
            focused: free,
            melee_waiting: bit(0),
            timed: bit(1),
            read: bit(2),
            standing: bit(3),
            lying: bit(4),
            flying: bit(5),
            swimming: bit(6),
            shoreline: bit(7),
            stunned: bit(8),
            straddling: bit(9),
            following: bit(10),
            script_routing: bit(11),
            script_keys: bit(12),
            script_faces: bit(13),
            unreported: bit(14),
            jumping: bit(15),
            crouching: bit(16),
            pad: bit(17),
            riding: bit(18),
            boating: bit(19),
            airborne: bit(20),
            normal_speed: bit(21),
        };
        let states = states
            .with(State::MeleeWaiting, facts.melee_waiting)
            .with(State::NotReady, !facts.timed)
            .with(State::GroundUnread, !facts.read)
            .with(State::NotStanding, !facts.standing)
            .with(State::Lying, facts.lying)
            .with(State::Flying, facts.flying)
            .with(State::Swimming, facts.swimming)
            .with(State::Shoreline, facts.shoreline)
            .with(State::StunnedWalker, facts.stunned)
            .with(State::GrantArriving, facts.straddling)
            .with(State::Following, facts.following)
            .with(State::ScriptRoute, facts.script_routing)
            .with(State::ScriptKeys, facts.script_keys)
            .with(State::ScriptFaces, facts.script_faces)
            .with(State::LandingUntold, facts.unreported)
            .with(State::Jumping, facts.jumping)
            .with(State::Crouching, facts.crouching)
            .with(State::PadPending, facts.pad)
            .with(State::OnLift, facts.riding)
            .with(State::OnBoat, facts.boating)
            .with(State::Airborne, facts.airborne)
            .with(State::OtherSpeed, !facts.normal_speed);
        assert_eq!(
            states.against(Physics::Ground).is_none(),
            ground_frame(facts),
            "{facts:?}"
        );
    });
}

#[test]
fn the_table_gives_every_combination_the_surface_trial_answer_it_had_with_the_keys() {
    every_combination(21, |bits| {
        let bit = |n: u32| bits >> n & 1 == 1;
        let (free, states) = takers(bits, 18);
        let facts = SurfaceFacts {
            focused: free,
            water: bit(0),
            standing: bit(1),
            input: bit(2),
            stunned: bit(3),
            placement_blocked: bit(4),
            flying: bit(5),
            travelling: bit(6),
            following: bit(7),
            script_routing: bit(8),
            jumping: bit(9),
            crouching: bit(10),
            boating: bit(11),
            riding: bit(12),
            shoreline: bit(13),
            water_jump_recent: bit(14),
            hop_recent: bit(15),
            normal_speed: bit(16),
            walks_on_water: bit(17),
        };
        let states = states
            .with(State::WaterOff, !facts.water)
            .with(State::NotStanding, !facts.standing)
            .with(State::SurfaceIdle, !facts.input)
            .with(State::Stunned, facts.stunned)
            .with(State::PlacementHeld, facts.placement_blocked)
            .with(State::Flying, facts.flying)
            .with(State::NotTravelling, !facts.travelling)
            .with(State::Following, facts.following)
            .with(State::ScriptRoute, facts.script_routing)
            .with(State::Jumping, facts.jumping)
            .with(State::Crouching, facts.crouching)
            .with(State::OnBoat, facts.boating)
            .with(State::OnLift, facts.riding)
            .with(State::Shoreline, facts.shoreline)
            .with(State::WaterJumpRecent, facts.water_jump_recent)
            .with(State::HopRecent, facts.hop_recent)
            .with(State::OtherSpeed, !facts.normal_speed)
            .with(State::WalksOnWater, facts.walks_on_water);
        assert_eq!(
            states.against(Physics::Surface).is_none(),
            surface_eligible(facts),
            "{facts:?}"
        );
    });
}

#[test]
fn the_table_gives_every_combination_the_surface_run_answer_it_had_with_the_keys() {
    every_combination(7, |bits| {
        let bit = |n: u32| bits >> n & 1 == 1;
        let (free, states) = takers(bits, 4);
        let facts = SurfaceRunFacts {
            focused: free,
            water: bit(0),
            standing: bit(1),
            stunned: bit(2),
            input: bit(3),
        };
        let states = states
            .with(State::WaterOff, !facts.water)
            .with(State::NotStanding, !facts.standing)
            .with(State::StunnedWalker, facts.stunned)
            .with(State::SurfaceIdle, !facts.input);
        assert_eq!(
            states.against(Physics::SurfaceRun).is_none(),
            surface_continues(facts),
            "{facts:?}"
        );
    });
}
