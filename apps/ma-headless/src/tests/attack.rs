//! A dead or vanished target ends an attack even when the worker queue is busy.
use super::*;
use eq_client_core::{
    Death, SpawnKind, SpawnState,
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
};

pub(super) fn spawn(spawn_id: u16) -> SpawnState {
    SpawnState {
        body_type: None,
        class: None,
        spawn_id,
        name: "a_rat".into(),
        kind: SpawnKind::Npc,
        race: 1,
        gender: 0,
        position: WorldPosition::default(),
        velocity: [0.0; 3],
        forward: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        size: 0.0,
        invisible: false,
        appearance: eq_client_core::appearance::Appearance::default(),
        level: 0,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: None,
        posture: None,
    }
}

#[test]
fn selected_death_or_removal_retries_only_the_automatic_stop() {
    for end in [
        WorldEvent::Despawn(5),
        WorldEvent::Death(Death {
            spawn_id: 5,
            killer_id: 9,
            corpse_id: 5,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    ] {
        let mut rig = Rig::new(1, &[]);
        let mut event = entered(7);
        if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut event {
            capabilities.extend([Capability::Combat, Capability::Targeting]);
        }
        rig.receive(event);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![
            spawn(5),
            spawn(6),
        ])));
        rig.receive(ClientEvent::World(WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    spawn_id: Some(5),
                    revision: 1,
                    available: true,
                },
            },
        })));
        rig.tick(0);
        let host = &mut rig.host;
        let stamp = host.queue.peek(&host.world).unwrap();
        host.queue
            .deliver(
                &host.world,
                ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: true })),
            )
            .unwrap();
        host.world.attack_sent(true);
        rig.receive(ClientEvent::World(WorldEvent::Despawn(6)));
        rig.tick(1);
        assert!(rig.host.world.attack().on());
        assert!(!rig.host.world.attack_off_waits());
        rig.receive(ClientEvent::World(end));
        rig.tick(2);
        assert!(rig.host.world.attack_off_waits());
        let ClientCommand::Combat(on) = rig.sent.try_recv().unwrap() else {
            panic!("expected attack");
        };
        assert_eq!(on.command, CombatCommand::AutoAttack { enabled: true });
        rig.tick(3);
        let ClientCommand::Combat(off) = rig.sent.try_recv().unwrap() else {
            panic!("expected automatic stop");
        };
        assert_eq!(off.stamp.session_id, 7);
        assert_eq!(off.command, CombatCommand::AutoAttack { enabled: false });
        rig.tick(4);
        assert!(!rig.host.world.attack().on());
        assert!(!rig.host.world.attack_off_waits());
        assert!(rig.sent.try_recv().is_err());
    }
}
