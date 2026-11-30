use super::*;
use crate::boats::{ControlState, Vessel};
use eq_network_game::{
    boats::BoatAnswer, hazards::HazardAnswer, inspection::InspectionAnswer, popups::PopupAnswer,
    stamp::Admitted, vision::SightAnswer,
};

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
