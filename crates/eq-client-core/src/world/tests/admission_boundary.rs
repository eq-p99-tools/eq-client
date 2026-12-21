use super::*;
use crate::boats::{ControlState, Vessel};
use eq_network_game::{
    boats::BoatAnswer, hazards::HazardAnswer, inspection::InspectionAnswer, popups::PopupAnswer,
    stamp::Admitted, vision::SightAnswer,
};
use std::time::Duration;

const VESSEL: Vessel = Vessel {
    spawn_id: 8,
    incarnation: 4,
};

/// One answer from each group whose answers said nothing of an earlier
/// admission's before the groups shared one check.
fn once_silent(session_id: u64) -> [WorldEvent; 5] {
    [
        WorldEvent::HazardAnswer(Admitted {
            session_id,
            event: HazardAnswer::LiquidRevision { revision: 9 },
        }),
        WorldEvent::PopupAnswer(Admitted {
            session_id,
            event: PopupAnswer::Closed { serial: 1 },
        }),
        WorldEvent::InspectionAnswer(Admitted {
            session_id,
            event: InspectionAnswer::Refused {
                reason: "too far away".into(),
            },
        }),
        WorldEvent::BoatAnswer(Admitted {
            session_id,
            event: BoatAnswer::ControlState {
                state: ControlState::Acquired(VESSEL),
            },
        }),
        WorldEvent::SightAnswer(Admitted {
            session_id,
            event: SightAnswer::Observer {
                sees_invisible: true,
            },
        }),
    ]
}

#[test]
fn an_earlier_admissions_answer_is_marked_ignored_in_every_group() {
    let mut world = admitted();
    for event in once_silent(0) {
        let changes = game(&mut world, event.clone());
        assert!(changes.ignored, "{event:?}");
        assert!(changes.notices.is_empty(), "{event:?}");
    }
    assert_eq!(world.boat_control(), ControlState::Unknown);
    for event in once_silent(1) {
        assert!(!game(&mut world, event.clone()).ignored, "{event:?}");
    }
    assert_eq!(world.boat_control(), ControlState::Acquired(VESSEL));
}

/// What applying `event` leaves for the session's gap file.
fn left(world: &mut ClientWorld, event: WorldEvent) -> Option<(&'static str, String)> {
    let update = WorldUpdate::Game(event);
    let changes = world.apply(&update, Instant::now(), &NoSpells);
    world
        .left(&update, &changes)
        .map(|(name, kind)| (name, kind.key()))
}

#[test]
fn news_dropped_in_the_wrong_phase_is_left_for_the_gap_file_with_its_reason() {
    let mut world = admitted();
    let popup = |session_id| once_silent(session_id)[1].clone();
    assert_eq!(left(&mut world, popup(1)), None);
    let late = "dropped:it was for an earlier zone entry, or nothing waited for it";
    assert_eq!(
        left(&mut world, popup(0)),
        Some(("PopupAnswer", late.to_owned()))
    );
    // News the client does not show yet is still counted as before.
    assert_eq!(
        left(&mut world, WorldEvent::Spun),
        Some(("Spun", "unshown".to_owned()))
    );
    let marquee = || {
        WorldEvent::Marquee(crate::Marquee {
            message_type: 0,
            priority: 510,
            fade_in: Duration::ZERO,
            fade_out: Duration::ZERO,
            duration: Duration::from_secs(1),
            text: "Tester says hello".into(),
        })
    };
    assert_eq!(left(&mut world, marquee()), None);
    game(
        &mut world,
        WorldEvent::ZoneTransfer(ZoneOffer {
            zone_id: 2,
            instance_id: 0,
            position: WorldPosition::default(),
            reason: 0,
            to_bind: false,
            solicited: true,
        }),
    );
    assert_eq!(
        left(&mut world, marquee()),
        Some(("Marquee", "dropped:it came during a zone change".to_owned()))
    );
    let mut world = admitted();
    connection(&mut world, false, false);
    // These said nothing of being dropped while disconnected.
    for event in &once_silent(1)[1..4] {
        let (_, kind) = left(&mut world, event.clone()).unwrap();
        assert_eq!(kind, "dropped:it came while not connected", "{event:?}");
    }
}
