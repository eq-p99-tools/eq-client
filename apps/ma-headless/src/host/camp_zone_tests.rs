//! Synthetic zone entries through the headless host.
use super::*;

fn entry(id: u64, name: &str, number: u16) -> ClientEvent {
    let mut event = entered(id);
    let ClientEvent::World(WorldEvent::Entered { zone, zone_id, .. }) = &mut event else {
        unreachable!()
    };
    name.clone_into(zone);
    *zone_id = number;
    event
}

#[test]
fn shared_camp_reports_different_zones_without_printing_server_text() {
    let clients = args(&[
        "--policy",
        "heuristic",
        "--eq-dir",
        "fixture",
        "--sessions",
        "2",
        "--goal",
        "hold-camp:0,20,4,40,solo",
    ])
    .clients(field)
    .unwrap();
    let mut slots = clients
        .into_iter()
        .map(|c| Rig::for_slot(c.slot, c.options, 2));
    let mut first = slots.next().unwrap();
    let mut second = slots.next().unwrap();
    first.receive(entry(7, "Qeynos", 1));
    second.receive(entry(7, "qeytoqrg", 4));

    // Both hosts already reported their first admission to their own output.
    assert!(first.output.camps.entered(&first.host).is_none());
    let mut report = CampZones::default();
    assert_eq!(
        report.entered(&first.host).unwrap(),
        "slot 1 entered qeynos (hold-camp launch)"
    );
    assert_eq!(
        report.entered(&second.host).unwrap(),
        "slot 2 entered qeytoqrg (hold-camp launch), slot 1 entered qeynos with the same camp coordinates"
    );
    assert!(report.entered(&second.host).is_none());

    second.receive(ClientEvent::Progress(ConnectionStage::Ready));
    second.tick(0);
    second.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
    second.receive(entry(8, "private\nmessage", 900));
    assert_eq!(
        report.entered(&second.host).unwrap(),
        "slot 2 entered unlisted zone 900 (hold-camp launch), slot 1 entered qeynos with the same camp coordinates"
    );
    assert!(second.output.camps.entered(&second.host).is_none());
}

#[test]
fn ordinary_admissions_have_no_camp_notice() {
    let mut rig = Rig::new(2, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    rig.ready(7);
    assert!(CampZones::default().entered(&rig.host).is_none());
}
