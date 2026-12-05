use super::*;

fn running() -> (App, mpsc::Receiver<ClientCommand>) {
    let (mut app, receiver) = app();
    report_posture(&mut app, eq_client_core::PostureState::Standing);
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .reset_all();
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::NumLock);
    app.update();
    let ClientCommand::Step(Stamped {
        stamp,
        command: StepCommand::Move(request),
    }) = receiver.try_recv().expect("autorun sends a move")
    else {
        panic!("expected the autorun move");
    };
    accept(&mut app, &stamp.on(request));
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .reset_all();
    (app, receiver)
}

fn slash(app: &mut App, command: &str) {
    app.world_mut().resource_scope(
        |world, mut online: Mut<online::OnlineState>| {
            crate::chat::submit_game_command(
                command,
                &mut online,
                world.resource::<crate::outbox::Outbox>(),
                &Settings::default(),
            )
            .unwrap();
        },
    );
}

#[test]
fn typed_sit_stops_autorun_before_the_posture_answer() {
    let (mut app, receiver) = running();
    slash(&mut app, "/sit");
    assert!(matches!(
        receiver.try_recv().unwrap(),
        ClientCommand::Posture(Stamped {
            command: PostureCommand::Set {
                posture: Posture::Sitting,
                ..
            },
            ..
        })
    ));
    // The worker has not replied yet. The accepted local request must stop
    // the latch without predicting the character's observed posture.
    app.update();
    assert!(!app.world().resource::<Controls>().choices.autorun);
    let world = app.world().resource::<online::OnlineState>().world();
    assert_eq!(world.posture(7), Some(eq_client_core::PostureState::Standing));
}
