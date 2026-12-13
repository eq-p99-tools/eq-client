//! Script pointer and key events enter the same form and one-flight sender.
use super::{background, frame_at, laid_out};
use crate::{
    outbox::Outbox,
    script::{InputMode, Phase, Program, RunStatus, Script},
    skinned::SkinId,
    windows::{Shown, WindowId},
};
use bevy::prelude::*;
use eq_client_core::{ClientCommand, bazaar::BazaarCommand};
use std::{path::Path, sync::mpsc, time::Instant};

#[test]
fn bazaar_script_pointer_text_enter_and_query_use_normal_input_and_submit_once() {
    let (mut app, _) = background(Vec::new());
    let (sender, received) = mpsc::sync_channel(8);
    app.insert_resource(crate::bazaar::test_online(Instant::now()))
        .insert_resource(Outbox::new(Some(sender)));
    crate::systems::configure_stages(&mut app);
    crate::bazaar::install(&mut app);
    app.world_mut()
        .resource_mut::<Shown>()
        .open(WindowId::BazaarSearch);
    // Establish the admission and ordinary fallback controls before starting
    // the run, as WaitOnline does. Only layout is supplied by the CPU fixture.
    frame_at(&mut app, 0);
    for (id, point, stack) in [
        ("BZR_ItemNameInput", Vec2::new(200.0, 360.0), 10),
        ("BZR_QueryButton", Vec2::new(270.0, 360.0), 11),
    ] {
        let entity = {
            let world = app.world_mut();
            world
                .query::<(Entity, &SkinId)>()
                .iter(world)
                .find_map(|(entity, skin)| {
                    (skin.window == WindowId::BazaarSearch && skin.id == id).then_some(entity)
                })
                .unwrap()
        };
        app.world_mut()
            .entity_mut(entity)
            .insert(laid_out(point, 40.0, stack));
    }
    let program = Program::parse(
        r#"
click("button", "bazaar", "BZR_ItemNameInput")
press("s")
press("s")
press("enter")
press("enter")
click("button", "bazaar", "BZR_QueryButton")
"#,
        Path::new("."),
    )
    .unwrap();
    app.insert_resource(Script::from_program(program).input_mode(InputMode::Background));
    for ms in (10..=2_000).step_by(10) {
        frame_at(&mut app, ms);
    }
    assert_eq!(
        app.world().resource::<RunStatus>().phase(),
        Phase::Completed
    );
    let sent: Vec<_> = received.try_iter().collect();
    assert!(
        matches!(sent.as_slice(),[ClientCommand::Bazaar(request)] if matches!(&request.command,BazaarCommand::Search {criteria} if criteria.name=="ss" && criteria.max_level==Some(70) && criteria.max_platinum.is_none()))
    );
}
