//! A turn ends at the same point and heading as its last moving sample.
use super::handover::Play;
use crate::bench::{BenchScript, floor};
use eq_client_core::WorldPosition;
use eq_client_core::movement::{CollisionWorld, keys::Act};
use eq_network_game::movement::{TITANIUM_FLAGS, TITANIUM_UPDATE_COUNTER, UpdateGate};
use std::time::Duration;

#[test]
fn rest_heading_preserves_the_body_value_across_a_full_turn() {
    use crate::rest_heading;

    assert_eq!(rest_heading(0., 512.).to_bits(), 0_f32.to_bits());
    assert_eq!(rest_heading(512., 0.).to_bits(), 512_f32.to_bits());
    assert_eq!(rest_heading(0., 511.).to_bits(), 511_f32.to_bits());
}

fn advance(play: &mut Play, millis: u64) {
    let end = play.bench.now + Duration::from_millis(millis);
    while play.bench.now < end {
        play.frames(1);
        let now = play.bench.now;
        play.session.report_history(now, false, |_| Ok(())).unwrap();
        play.session.tick_sample(now, |_| Ok(())).unwrap();
    }
}

fn check_turn(frame: u64, delay: u64, walk: bool, scripted: bool) {
    let note = format!("{frame} ms frames, {delay} ms delay, walk {walk}, scripted {scripted}");
    let mut play = Play::new(CollisionWorld::new(floor(10.)).unwrap(), 13., frame, delay);
    play.session = play
        .session
        .with_gate(Some(UpdateGate::Flagged {
            pack: |sample| sample.packet(),
            rule: TITANIUM_FLAGS,
        }))
        .with_counter(TITANIUM_UPDATE_COUNTER)
        .with_history(true);
    if walk {
        play.bench.hold(&[Act::Forward]);
        advance(&mut play, 1000);
        play.bench.release();
        advance(&mut play, 1500);
    }
    let start = play.session.position();
    if scripted {
        play.bench.script = BenchScript {
            active: true,
            steers: true,
            guides: Some((start.heading + 100.) % 512.),
            ..BenchScript::default()
        };
        advance(&mut play, 1500);
        play.bench.script = BenchScript::default();
    } else {
        play.bench.hold(&[Act::TurnLeft]);
        advance(&mut play, 350);
        play.bench.release();
    }

    // Allow the last turn, its stop and a full update tick to pass.
    advance(&mut play, 2000);
    let rest = play.session.position();
    assert_ne!(rest.heading.to_bits(), start.heading.to_bits(), "{note}");
    assert_eq!(
        rest,
        WorldPosition {
            heading: rest.heading,
            ..start
        },
        "{note}"
    );
    assert!(!play.session.stop_pending(), "{note}");

    // The session should now send its own idle updates without any more
    // movement samples from the host.
    let sampled = play.session.sampled();
    let mut last = play.bench.now;
    let mut reports = 0;
    let end = last + Duration::from_secs(6);
    while play.bench.now < end {
        play.frames(1);
        let now = play.bench.now;
        if play.session.report_history(now, false, |_| Ok(())).unwrap() {
            reports += 1;
        }
        assert!(now - last <= TITANIUM_FLAGS.tick + play.frame, "{note}");
        if play
            .session
            .tick_sample(now, |sample| {
                assert_eq!(sample.position, rest, "{note}");
                assert_eq!(sample.delta_heading, 0, "{note}");
                Ok(())
            })
            .unwrap()
        {
            last = now;
        }
    }
    assert!(reports >= 2, "{note}: {reports} history reports");
    assert_eq!(play.session.sampled(), sampled, "{note}");
    assert!(play.refused.is_empty(), "{note}: {:?}", play.refused);
}

#[test]
fn idle_updates_resume_after_releasing_a_turn_key() {
    for frame in [8, 16, 33, 95] {
        for delay in [5, 80] {
            check_turn(frame, delay, false, false);
            check_turn(frame, delay, true, false);
        }
    }
}

#[test]
fn idle_updates_resume_after_a_script_finishes_turning() {
    for frame in [8, 16, 33, 95] {
        for delay in [5, 80] {
            check_turn(frame, delay, false, true);
            check_turn(frame, delay, true, true);
        }
    }
}
