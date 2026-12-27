//! Check the status written by a running windowless host.
use super::{Rig, player};
use eq_client_script::control::{nearby_cases, play::testing};
use eq_network::client::{ClientEvent, ConnectionStage};

#[test]
fn windowless_nearby_pages_track_movement_replacement_and_overflow() {
    let mut rig = Rig::new();
    rig.host
        .receive(ClientEvent::World(testing::entry(player(9), true)), rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    nearby_cases::compare(|event| {
        rig.host.receive(ClientEvent::World(event), rig.now);
        rig.poll()
    });
    assert!(rig.sent.try_recv().is_err());
}
