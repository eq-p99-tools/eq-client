use super::*;
use crate::ConfirmationKind;
use eq_client_core::combat::{Damage, DamageOutcome};

fn toggle(scene: &mut Scene, tick: u64, enabled: bool) -> Vec<Stage> {
    let obs = scene.view();
    let mut intent = AgentIntent::default();
    intent.combat.auto_attack = Some(enabled);
    let mut frame = scene.state.frame(
        &mut scene.world,
        &mut scene.owner,
        &scene.queue,
        scene.context,
        scene.epoch,
        &mut scene.motion,
    );
    scene
        .arbiter
        .dispatch(tick, &obs, &obs, intent, &mut frame)
        .unwrap()
        .into_iter()
        .map(|result| {
            assert_eq!(result.origin_tick_id, tick);
            assert_eq!(result.head, ActionHead::AutoAttack);
            result.stage
        })
        .collect()
}

#[test]
fn local_attack_changes_settle_once_without_a_server_echo() {
    let mut s = Scene::new();
    let request_id = s.world.next_target_request();
    s.world.select_target(Some(42));
    s.apply(WorldEvent::TargetAnswer(Admitted {
        session_id: 2,
        event: TargetAnswer::Sent {
            request_id,
            state: TargetState {
                revision: 1,
                spawn_id: Some(42),
                available: true,
            },
        },
    }))
    .unwrap();
    s.apply(WorldEvent::Damage(Damage {
        source_id: 42,
        target_id: 7,
        kind: 0,
        spell_id: None,
        outcome: DamageOutcome::Hit(9),
        push: None,
    }))
    .unwrap();
    for (seq, enabled) in [(1, true), (2, false)] {
        assert_eq!(
            toggle(&mut s, 10 + seq, enabled),
            [
                Stage::Sent { command_seq: seq },
                Stage::Confirmed(ConfirmationKind::AttackChanged),
            ]
        );
        assert_eq!(s.world.attack().on(), enabled);
    }
    assert_eq!(
        s.arbiter.expire(Instant::now(), Duration::ZERO),
        [] as [crate::ActionOutcome; 0]
    );
}

#[test]
fn a_redundant_stop_has_no_change_or_timeout_and_a_refusal_never_confirms() {
    let mut s = Scene::new();
    assert_eq!(toggle(&mut s, 3, false), [Stage::Sent { command_seq: 1 }]);
    assert_eq!(
        s.arbiter.expire(Instant::now(), Duration::ZERO),
        [] as [crate::ActionOutcome; 0]
    );
    s.world.attack_sent(true);
    s.queue.busy = true;
    assert_eq!(toggle(&mut s, 4, false), [Stage::Rejected(Why::QueueFull)]);
    assert!(s.world.attack().on());
}
