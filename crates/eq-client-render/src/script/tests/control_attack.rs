//! The direct control bridge must refuse impossible toggles before the
//! ordinary input owner can act, and again if posture changes on that frame.
use super::*;
use eq_client_core::{Death, PostureState};

fn seated() -> WorldEvent {
    WorldEvent::Posture {
        spawn_id: 9,
        posture: PostureState::Sitting,
    }
}

#[test]
fn attack_discovery_and_requests_agree_on_posture_death_and_unchanged_off() {
    for change in ["seated", "dead", "unchanged"] {
        let (mut app, rx, revision) = combat_app(true);
        observe_agent(&mut app);
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        let mut action = json!({"kind":"attack_on","spawn_id":42,"revision":revision});
        let reason = match change {
            "seated" => {
                session::news(&mut online, [seated()]);
                "not_standing"
            }
            "dead" => {
                session::news(
                    &mut online,
                    [WorldEvent::Death(Death {
                        spawn_id: 9,
                        killer_id: 42,
                        corpse_id: 9,
                        bind_zone_id: 0,
                        killing_blow: None,
                        corpse_name: None,
                    })],
                );
                "character_unavailable"
            }
            _ => {
                action = json!({"kind":"attack_off"});
                "attack_unchanged"
            }
        };
        let session = lifecycle::snapshot(&online, None, None);
        let current = session["capabilities"].as_array().unwrap();
        assert!(!current.contains(&action["kind"]), "{change}");
        assert_eq!(
            request(&mut app, 1, direct(action)).code,
            reason,
            "{change}"
        );
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn sitting_after_authorization_withdraws_the_armed_attack() {
    let (mut app, rx, revision) = combat_app(true);
    observe_agent(&mut app);
    app.add_systems(
        Update,
        (|mut online: ResMut<OnlineState>| {
            session::news(&mut online, [seated()]);
        })
        .before(crate::combat::input),
    );
    let action = direct(json!({"kind":"attack_on","spawn_id":42,"revision":revision}));
    assert_eq!(request(&mut app, 1, action).code, "start_queued");
    frame(&mut app, 30);
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
    assert!(!app.world().resource::<OnlineState>().world().attack().on());
    assert!(rx.try_recv().is_err());
}
