//! Check the graphical bridge's published nearby pages.
use super::{admitted, observe_agent, party_observation};
use crate::online::{OnlineState, testing as session};
use eq_client_script::control::{nearby_cases, play::testing};

#[test]
fn graphical_nearby_pages_track_movement_replacement_and_overflow() {
    let mut app = admitted();
    session::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [testing::entry(session::player(9), true)],
    );
    let now = observe_agent(&mut app);
    let mut revision = 3;
    nearby_cases::compare(|event| {
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [event],
            now,
        );
        revision += 1;
        party_observation(&mut app, revision, now)
    });
}
