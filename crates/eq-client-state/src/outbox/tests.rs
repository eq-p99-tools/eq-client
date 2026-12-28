use super::*;
use eq_client_core::{OutboundChat, Posture};
use std::sync::mpsc::{Receiver, sync_channel};

fn admitted() -> ClientWorld {
    let mut world = ClientWorld::default();
    crate::testing::enter(&mut world, 4, crate::testing::player(7));
    world
}

fn observe(outbox: &mut Outbox) -> Receiver<(Issuer, ClientCommand, bool)> {
    let (tx, rx) = sync_channel(8);
    outbox.set_observer(Some(Arc::new(move |world, command, issuer, queued| {
        assert_eq!(world.session_id(), Some(4));
        assert!(!world.casting().holds_actions());
        tx.try_send((issuer, command.clone(), queued)).unwrap();
    })));
    rx
}

fn say() -> ClientCommand {
    ClientCommand::SendChat(OutboundChat::Say("Hail".into()))
}

#[test]
fn reports_normalized_commands_once_including_refusals() {
    let world = admitted();
    let (tx, rx) = sync_channel(1);
    let mut outbox = Outbox::new(Some(tx));
    let seen = observe(&mut outbox);
    outbox.check_command(&world, &say()).unwrap();
    assert!(seen.try_recv().is_err());
    outbox.send(&world, say()).unwrap();
    assert_eq!(seen.try_recv().unwrap(), (Issuer::Player, say(), true));
    assert!(!outbox.tell(&world, say()));
    assert_eq!(seen.try_recv().unwrap(), (Issuer::Automatic, say(), false));
    assert_eq!(rx.try_recv().unwrap(), say());

    let scoped = outbox.for_script(Some(4));
    scoped.send(&world, say()).unwrap();
    let command = rx.try_recv().unwrap();
    assert_eq!(command.session_id(), Some(4));
    assert_eq!(
        seen.try_recv().unwrap(),
        (Issuer::Script(Some(4)), command, true)
    );
    drop(rx);
    assert_eq!(outbox.send(&world, say()), Err(Refusal::Ended));
    assert_eq!(seen.try_recv().unwrap(), (Issuer::Player, say(), false));
    assert_eq!(outbox.take_refused(), [Refusal::Ended]);
    outbox.set_observer(None);
    assert!(!outbox.tell(&world, say()));
    assert!(seen.try_recv().is_err());
}

#[test]
fn followups_and_unbound_scripts_are_never_direct_player_input() {
    let world = admitted();
    let (tx, rx) = sync_channel(1);
    let mut outbox = Outbox::new(Some(tx));
    let seen = observe(&mut outbox);
    outbox.for_script(None).send(&world, say()).unwrap();
    assert_eq!(rx.try_recv().unwrap(), say());
    assert_eq!(
        seen.try_recv().unwrap(),
        (Issuer::Script(None), say(), true)
    );
    let script = outbox.for_script(Some(3));
    assert_eq!(
        script.automatic().try_post(&world, |_| say()),
        Err(Refusal::Away)
    );
    assert!(matches!(
        seen.try_recv(),
        Ok((Issuer::Automatic, ClientCommand::Chat(_), false))
    ));
    assert_eq!(
        outbox.take_refused(),
        [] as [eq_client_core::outbox::Refusal; 0]
    );
    outbox.automatic().post(&world, |_| say()).unwrap();
    assert_eq!(seen.try_recv().unwrap(), (Issuer::Automatic, say(), true));
    assert_eq!(rx.try_recv().unwrap(), say());
}

struct Block;
impl PostureCheck for Block {
    fn allows(&self, _: &ClientWorld, _: Posture) -> bool {
        false
    }
}

#[test]
fn silent_posture_block_is_never_an_enqueued_player_action() {
    let world = admitted();
    let (tx, rx) = sync_channel(1);
    let mut outbox = Outbox::new(Some(tx));
    let seen = observe(&mut outbox);
    outbox.set_posture_check(Block);
    outbox
        .post(&world, |stamp| {
            ClientCommand::Posture(stamp.on(PostureCommand::Set {
                spawn_id: 7,
                posture: Posture::Sitting,
            }))
        })
        .unwrap();
    assert!(matches!(
        seen.try_recv(),
        Ok((Issuer::Player, ClientCommand::Posture(_), false))
    ));
    assert!(!outbox.sent_sit());
    assert_eq!(
        outbox.take_refused(),
        [] as [eq_client_core::outbox::Refusal; 0]
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn unobserved_dispatch_keeps_checks_and_the_original_observer() {
    let world = admitted();
    let (tx, rx) = sync_channel(1);
    let mut outbox = Outbox::new(Some(tx));
    let seen = observe(&mut outbox);
    let stale = outbox.for_request(Stamp::now(3)).without_observer();
    assert_eq!(stale.stamp(&world), Err(Refusal::Away));
    assert_eq!(stale.send(&world, say()), Err(Refusal::Away));
    let own = outbox.without_observer();
    own.send(&world, say()).unwrap();
    assert_eq!(rx.try_recv().unwrap(), say());
    assert!(seen.try_recv().is_err());
    assert!(outbox.tell(&world, say()));
    assert_eq!(seen.try_recv().unwrap(), (Issuer::Automatic, say(), true));
}

#[test]
fn observed_cast_precedes_projection_and_uses_shared_readiness() {
    let world = admitted();
    let (tx, rx) = sync_channel(1);
    let mut outbox = Outbox::new(Some(tx));
    let seen = observe(&mut outbox);
    let own = outbox.without_observer();
    let command = ClientCommand::Casting(Stamp::now(4).on(CastCommand::Spell {
        request_id: world.reserve_cast_producer_id().unwrap(),
        gem: 0,
        spell_id: 1,
        target_id: 7,
    }));
    outbox.set_spell_ready(false);
    assert!(!own.readiness(&world).spell_data);
    assert_eq!(own.send(&world, command.clone()), Err(Refusal::SpellData));
    assert!(seen.try_recv().is_err());
    outbox.set_spell_ready(true);
    outbox.send(&world, command).unwrap();
    assert_eq!(
        seen.try_recv().unwrap(),
        (Issuer::Player, rx.try_recv().unwrap(), true)
    );
    assert!(world.casting().holds_actions());
}
