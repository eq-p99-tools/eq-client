//! Decoded-event unit tests only. No captured player gem sequence is bundled.
use super::*;
use crate::host::casting::ResultOfCast;
use eq_client_core::{
    CastAnswer, CastCommand, CastProducerKey, CastProducerOutcome, SpellEffect, SpellUpdate,
    stamp::Admitted,
};

#[test]
fn fixed_cast_excludes_recording_and_policy_before_login() {
    for extra in [
        ["--record-trajectories", "unused.eqtraj"],
        ["--policy", "heuristic"],
        ["--sessions", "2"],
    ] {
        let mut flags = vec!["--eq-dir", ".", "--cast-gem", "8@42"];
        flags.extend(extra);
        assert!(args(&flags).clients(field).is_err());
    }
    for bad in ["0@self", "9@self", "1@0", "2", "2@65536"] {
        assert!(Args::try_parse_from(["test", "--eq-dir", ".", "--cast-gem", bad]).is_err());
    }
}

fn queued() -> (Rig, u64) {
    queued_at("2@self", 9)
}

fn queued_at(press: &str, target: u16) -> (Rig, u64) {
    let launch = args(&["--eq-dir", ".", "--cast-gem", press])
        .clients(field)
        .unwrap()
        .remove(0);
    let mut rig = Rig::for_slot(1, launch.options, 4);
    rig.host.arm_cast(launch.cast_gem);
    rig.host.motion.spells = spells::Spells::example();
    let mut event = entered(7);
    let ClientEvent::World(WorldEvent::Entered {
        player,
        capabilities,
        ..
    }) = &mut event
    else {
        unreachable!()
    };
    capabilities.push(Capability::Casting);
    player.memorized_spells[1] = Some(73);
    rig.receive(event);
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![attack::spawn(
        42,
    )])));
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.tick(0);
    let ClientCommand::Casting(cmd) = rig.sent.try_recv().unwrap() else {
        panic!("no gem press")
    };
    assert_eq!(cmd.stamp.session_id, 7);
    let CastCommand::Spell {
        gem: 1,
        request_id,
        spell_id: 73,
        target_id,
    } = cmd.command
    else {
        panic!("wrong gem")
    };
    assert_eq!(target_id, target);
    assert!(rig.host.world.casting().holds_actions());
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    (rig, request_id)
}

fn pending() -> WorldEvent {
    pending_gem(1, 73)
}

fn pending_gem(gem: u8, spell_id: u32) -> WorldEvent {
    WorldEvent::CastAnswer(Admitted {
        session_id: 7,
        event: CastAnswer::Pending {
            spell_id: Some(spell_id),
            gem: Some(gem),
        },
    })
}

fn sent() -> Rig {
    let (mut rig, _) = queued();
    rig.receive(ClientEvent::World(pending()));
    rig
}

#[track_caller]
fn land_heal(rig: &mut Rig) {
    let ClientCommand::Casting(cmd) = rig.sent.try_recv().expect("expected a heal") else {
        panic!("expected a gem press")
    };
    assert_eq!(cmd.stamp.session_id, 7);
    let CastCommand::Spell {
        gem: 1,
        request_id,
        spell_id: 73,
        target_id: 42,
    } = cmd.command
    else {
        panic!("wrong heal or patient")
    };
    rig.receive(ClientEvent::World(pending()));
    rig.receive(ClientEvent::World(WorldEvent::CastAnswer(Admitted {
        session_id: 7,
        event: CastAnswer::ProducerSettled {
            producer: CastProducerKey::Gem { request_id },
            outcome: CastProducerOutcome::StatePublished,
        },
    })));
    rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Began {
        caster_id: 9,
        spell_id: 73,
        duration_ms: 1000,
    })));
    rig.now += Duration::from_secs(1);
    rig.host
        .apply(&effect(9, 42, 73, 4), rig.now, &mut rig.output);
    assert!(rig.host.cast.is_none());
    rig.receive(ClientEvent::World(WorldEvent::Spell(
        SpellUpdate::BarRefresh {
            slot: 1,
            spell_id: 73,
            reduction_ms: 0,
        },
    )));
    assert!(!rig.host.world.casting().holds_item_use());
}

fn after_heal() -> Rig {
    heal_recording(None)
}

#[test]
fn class_rows_bind_the_patient_and_separate_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.eqtraj");
    let log = dir.path().join("run.eqtraj.slot-1.class-actions-v1.jsonl");
    let mut rig = heal_recording(Some(path.clone()));
    // A reader can recover complete rows before shutdown, without a footer.
    rig.host.journal.wait_for_prefix();
    let prefix = std::fs::read_to_string(&log).unwrap();
    assert!(prefix.contains("Landed") && !prefix.contains("closed"));
    rig.host.finish_actions(rig.now).unwrap();
    let lines = std::fs::read_to_string(&log).unwrap();
    let rows: Vec<serde_json::Value> = lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let header = &rows[0]["event"];
    assert_eq!(header["recording"], "run.eqtraj");
    assert_eq!(header["header"], "class actions log");
    assert_eq!(header["version"], 1);
    assert_eq!(header["client_commit"], env!("CLASS_LOG_COMMIT"));
    assert_eq!(
        header["observation_revision"],
        eq_client_agent::OBSERVATION_REVISION
    );
    assert_eq!(rows.last().unwrap()["event"]["closed"], true);
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r["slot"], 1);
        assert_eq!(r["admission_id"], 7);
        assert_eq!(r["sequence"], i + 1);
        assert!(r.get("tick_ms").is_some() && r.get("tick_id").is_some() && r["at_ms"].is_number());
        assert!(r["event"]["source"].is_string());
    }
    let inputs = rows
        .iter()
        .find_map(|r| r["event"]["gems"].as_array())
        .unwrap();
    assert_eq!(inputs.len(), 8);
    assert_eq!(inputs[1]["purpose"], "heal");
    let start = rows
        .iter()
        .find(|r| r["event"]["action"] == "cast_gem")
        .unwrap();
    let cast = &start["event"];
    assert_eq!(cast["caster"]["spawn_id"], 9);
    assert_eq!(cast["caster"]["incarnation"], 7);
    assert_eq!(cast["target"]["spawn_id"], 42);
    assert_eq!(cast["list"], "member");
    let place = usize::try_from(cast["place"].as_u64().unwrap()).unwrap();
    assert_eq!(cast["bindings"][place], cast["target"]);
    assert!(cast["target"]["incarnation"].is_number());
    assert!(cast["target"]["member"].is_number());
    assert_ne!(cast["target"]["member"], cast["caster"]["member"]);
    let end = rows
        .iter()
        .find(|r| r["event"]["cast_result"] == "Landed")
        .unwrap();
    assert_eq!(end["event"]["cast_id"], cast["cast_id"]);
    assert!(end["at_ms"].as_u64() > start["at_ms"].as_u64());
    assert!(!lines.contains("Guest") && !lines.contains("Example"));
    // The next run says so before it signs in or creates its recording.
    let mut other = Rig::new(8, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    other.host.options.record_trajectories = Some(path.clone());
    other.receive(entered(7));
    assert_eq!(other.host.outcome(), Err("cannot start class log"));
    let args = args(&[
        "--eq-dir",
        "fixture",
        "--record-trajectories",
        path.to_str().unwrap(),
    ]);
    let clients = args.clients(field).unwrap();
    assert_eq!(
        crate::run::run(&args, clients).unwrap_err(),
        "a class actions log already exists for this recording"
    );
    assert!(!path.exists());
    assert_eq!(std::fs::read_to_string(log).unwrap(), lines);
}

#[test]
fn a_press_on_a_target_that_is_gone_keeps_the_rest_of_the_log() {
    use eq_client_core::{abilities::SkillCommand, stamp::Stamp, targets::TargetState};
    let dir = tempfile::tempdir().unwrap();
    let mut rig = heal_recording(Some(dir.path().join("run")));
    rig.host.queue.record_skills();
    let press = SkillCommand::Use {
        ability: eq_client_agent::Ability::Kick,
        target: Some(TargetState {
            spawn_id: Some(77),
            revision: 1,
            available: true,
        }),
        in_liquid: false,
    };
    let stamp = Stamp {
        session_id: 7,
        created: rig.now,
    };
    rig.host
        .queue
        .deliver(&rig.host.world, ClientCommand::Skill(stamp.on(press)))
        .unwrap();
    rig.tick(0);
    rig.host.finish_actions(rig.now).unwrap();
    let lines =
        std::fs::read_to_string(dir.path().join("run.slot-1.class-actions-v1.jsonl")).unwrap();
    let press: serde_json::Value = lines
        .lines()
        .find(|line| line.contains("use_ability"))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap();
    let target = &press["event"]["target"];
    assert_eq!(target["spawn_id"], 77);
    assert_eq!(target["source"], "unknown");
    assert!(target["incarnation"].is_null() && target["member"].is_null());
    assert!(lines.lines().last().unwrap().contains("closed"));
}

#[test]
fn a_self_buff_must_be_seen_before_its_absence_proves_wear_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(8, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    rig.host.options.record_trajectories = Some(dir.path().join("run"));
    rig.host.motion.spells = spells::Spells::heal();
    let mut cache = zone::cache::tests::ready_zone();
    for update in zone::cache::tests::entry() {
        rig.host.apply(&update, rig.now, &mut rig.output);
    }
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 95,
    }));
    rig.receive(ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
        session_id: 7,
        event: eq_client_core::control::ControlAnswer::Stun {
            revision: 0,
            state: eq_client_core::control::StunState::Clear,
        },
    })));
    let me = (9, 0);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(50);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.decide(rig.now, None, &mut rig.output);
    let tick = rig.host.journal.tick.unwrap();
    assert_eq!(tick, (1, 50));
    rig.host.record_start(88, 2, 74, me, rig.now);
    rig.host.landed(me, 74, rig.now);
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(Vec::new())));
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(vec![Some(
        eq_client_core::Buff {
            spell_id: 74,
            caster_level: 1,
            effect_type: 2,
            bard_modifier: 10,
            duration_ticks: 5,
            counters: 0,
            caster_id: 9,
        },
    )])));
    rig.now += Duration::from_secs(2);
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(Vec::new())));
    rig.host.record_start(89, 2, 74, me, rig.now);
    rig.host.landed(me, 74, rig.now);
    rig.host.finish_actions(rig.now).unwrap();
    let lines =
        std::fs::read_to_string(dir.path().join("run.slot-1.class-actions-v1.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let ends: Vec<_> = rows
        .iter()
        .filter(|r| r["event"]["effect_end"].is_string())
        .collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["event"]["effect_end"], "worn_off");
    assert_eq!(ends[0]["event"]["source"], "seen");
    assert_eq!(ends[0]["event"]["end_ms"], 2050);
    assert_eq!(ends[0]["tick_id"], tick.0);
    assert_eq!(ends[0]["tick_ms"], tick.1);
    assert_eq!(ends[1]["event"]["effect_end"], "unknown");
    assert!(ends[1]["event"]["end_ms"].is_null());
    assert_ne!(ends[0]["event"]["cast_id"], ends[1]["event"]["cast_id"]);
    for end in ends {
        assert!(rows.iter().any(|r| r["event"]["effect_start"] == true
            && r["event"]["cast_id"] == end["event"]["cast_id"]));
    }
}

fn heal_recording(path: Option<std::path::PathBuf>) -> Rig {
    heal_with_capabilities(path, true)
}

fn heal_with_capabilities(path: Option<std::path::PathBuf>, can_stop: bool) -> Rig {
    let mut rig = Rig::new(8, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    rig.host.options.record_trajectories = path;
    let mut event = entered(7);
    let ClientEvent::World(WorldEvent::Entered {
        player,
        capabilities,
        ..
    }) = &mut event
    else {
        unreachable!()
    };
    capabilities.extend([Capability::Casting, Capability::Abilities]);
    if can_stop {
        capabilities.push(Capability::StoppingCasts);
    }
    player.class = Some(2);
    player.mana = 100;
    player.posture = Some(eq_client_core::PostureState::Standing);
    player.memorized_spells[1] = Some(73);
    player.memorized_spells[2] = Some(75);
    rig.host.motion.spells = spells::Spells::heal();
    rig.receive(event);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.host.configure_healer(vec![60], None);
    add_wounded_guest(&mut rig);
    rig.host.bind(rig.now, &mut rig.output, Some(Phase::Hold));
    rig.tick(0);
    land_heal(&mut rig);

    rig
}

fn buffed_party() -> Rig {
    let mut rig = after_heal();
    rig.now += Duration::from_secs(5);
    for id in [9, 42] {
        rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
            spawn_id: id,
            percent: 100,
        }));
    }
    for (cost, send) in [("91", false), ("90", true)] {
        rig.host.motion.spells = spells::Spells::test_spells(&[
            &[(9, "100"), (19, "5"), (20, "25"), (83, "1"), (105, "1")],
            &[
                (0, "75"),
                (9, "100"),
                (16, "3"),
                (17, "10"),
                (19, cost),
                (20, "25"),
                (83, "1"),
                (86, "69"),
                (105, "1"),
            ],
        ]);
        assert!(rig.host.preparing_buffs(rig.now));
        rig.tick(0);
        let cast = rig.sent.try_iter().find_map(|c| match c {
            ClientCommand::Casting(cmd) => Some(cmd.command),
            _ => None,
        });
        assert_eq!(
            matches!(
                cast,
                Some(CastCommand::Spell {
                    spell_id: 75,
                    target_id: 9,
                    ..
                })
            ),
            send
        );
    }
    for id in [9, 42] {
        rig.host
            .apply(&effect(9, id, 75, 4), rig.now, &mut rig.output);
        assert_eq!(rig.host.preparing_buffs(rig.now), id == 9);
    }
    rig
}

#[test]
fn the_cleric_reserves_two_heals_and_moves_on_only_after_a_buff_lands() {
    let mut rig = buffed_party();
    rig.now += Duration::from_secs(65);
    assert!(rig.host.preparing_buffs(rig.now));
}

#[test]
fn a_returning_guest_does_not_inherit_the_previous_lifes_buff_timer() {
    let mut rig = buffed_party();
    rig.receive(ClientEvent::World(WorldEvent::Death(
        eq_client_core::Death {
            spawn_id: 42,
            killer_id: 77,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        },
    )));
    assert!(!rig.host.preparing_buffs(rig.now));
    rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
    add_wounded_guest(&mut rig);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 100,
    }));
    assert!(rig.host.preparing_buffs(rig.now));
    rig.host
        .apply(&effect(9, 42, 75, 4), rig.now, &mut rig.output);
    assert!(!rig.host.preparing_buffs(rig.now));
}

#[test]
fn the_cleric_renews_a_self_buff_after_seeing_it_disappear() {
    let mut rig = buffed_party();
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(Vec::new())));
    assert!(!rig.host.preparing_buffs(rig.now));
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(vec![Some(
        eq_client_core::Buff {
            spell_id: 75,
            caster_id: 9,
            caster_level: 1,
            effect_type: 2,
            bard_modifier: 10,
            duration_ticks: 10,
            counters: 0,
        },
    )])));
    assert!(!rig.host.preparing_buffs(rig.now));
    rig.receive(ClientEvent::World(WorldEvent::BuffSnapshot(Vec::new())));
    assert!(rig.host.preparing_buffs(rig.now));
}

#[test]
fn root_waits_for_a_second_attacker_and_only_a_landing_parks_it() {
    use eq_client_core::combat::{Damage, DamageOutcome};
    let mut rig = root_cleric();
    for id in [47, 48] {
        let mut npc = attack::spawn(id);
        npc.class = Some(1);
        npc.level = 20;
        npc.hp_percent = Some(100);
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![npc])));
        rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
            source_id: id,
            target_id: 9,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Miss,
            push: None,
        })));
        assert_eq!(rig.host.root_add(rig.now).is_some(), id == 48);
    }
    rig.tick(0);
    assert!(rig.sent.try_iter().any(|c|matches!(c,ClientCommand::Casting(cmd) if matches!(cmd.command,CastCommand::Spell{target_id:48,spell_id:75,..}))));
    for flag in [0, 4] {
        rig.host
            .apply(&effect(9, 48, 75, flag), rig.now, &mut rig.output);
        assert_eq!(rig.host.roots.active.len(), usize::from(flag == 4));
    }
    rig.host.update_roots(rig.now + Duration::from_secs(65));
    assert_eq!(rig.host.roots.active.len(), 0);
}

#[test]
fn a_swing_after_root_ends_protection_even_if_the_spell_is_still_active() {
    use eq_client_core::combat::{Damage, DamageOutcome};
    let mut rig = root_cleric();
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![attack::spawn(
        47,
    )])));
    let swing = |target_id| {
        ClientEvent::World(WorldEvent::Damage(Damage {
            source_id: 47,
            target_id,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Miss,
            push: None,
        }))
    };
    rig.receive(swing(9));
    rig.host
        .apply(&effect(9, 47, 75, 4), rig.now, &mut rig.output);
    assert_eq!(rig.host.roots.quiet().count(), 1);
    rig.receive(swing(9));
    for seconds in [0, 20] {
        rig.host
            .update_roots(rig.now + Duration::from_secs(seconds));
        assert_eq!(rig.host.roots.quiet().count(), 0);
        assert_eq!(rig.host.roots.active.len(), 1);
    }
}

#[test]
fn a_root_on_a_player_does_not_use_up_the_clerics_root() {
    let mut rig = root_cleric();
    let mut player = attack::spawn(47);
    player.kind = eq_client_core::SpawnKind::Player;
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![player])));
    assert!(rig.host.world.spawn(47).is_some());
    rig.host
        .apply(&effect(9, 47, 75, 4), rig.now, &mut rig.output);
    assert!(rig.host.roots.active.is_empty());
}

#[test]
fn a_healer_cures_a_group_member_only_after_a_visible_landing() {
    use eq_client_core::combat::{Damage, DamageOutcome, SPELL_DAMAGE_KIND};
    let mut rig = after_heal();
    rig.now += Duration::from_secs(4);
    let mut caster = attack::spawn(47);
    caster.level = 6;
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![caster])));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 100,
    }));
    rig.host
        .apply(&effect(47, 42, 74, 0), rig.now, &mut rig.output);
    rig.tick(0);
    assert!(
        rig.sent.try_recv().is_err(),
        "an animation alone can resist"
    );
    let landing = |spell_id| {
        ClientEvent::World(WorldEvent::Damage(Damage {
            source_id: 47,
            target_id: 42,
            kind: SPELL_DAMAGE_KIND,
            spell_id: Some(spell_id),
            outcome: DamageOutcome::Landed,
            push: None,
        }))
    };
    rig.receive(landing(74));
    rig.receive(landing(75));
    rig.tick(0);
    assert!(
        rig.sent.try_recv().is_err(),
        "another cure cleared the blind"
    );
    rig.receive(landing(74));
    rig.tick(0);
    let ClientCommand::Casting(cmd) = rig.sent.try_recv().expect("cure after observed blind")
    else {
        panic!("expected a cure")
    };
    assert!(matches!(
        cmd.command,
        CastCommand::Spell {
            gem: 2,
            spell_id: 75,
            target_id: 42,
            ..
        }
    ));
}

/// The answers to a cast that needs more mana than we have.
pub(super) fn refuse_for_mana(rig: &mut Rig, request_id: u64, gem: u8, spell_id: u32) {
    rig.receive(ClientEvent::World(pending_gem(gem, spell_id)));
    rig.receive(ClientEvent::World(WorldEvent::CastAnswer(Admitted {
        session_id: 7,
        event: CastAnswer::ProducerSettled {
            producer: CastProducerKey::Gem { request_id },
            outcome: CastProducerOutcome::StatePublished,
        },
    })));
    // The session takes its own marker back before it passes the answer on.
    rig.receive(ClientEvent::World(WorldEvent::CastAnswer(Admitted {
        session_id: 7,
        event: CastAnswer::Pending {
            spell_id: None,
            gem: None,
        },
    })));
    rig.receive(ClientEvent::World(WorldEvent::Spell(
        SpellUpdate::Interrupted {
            caster_id: 9,
            message_id: 199,
            caster_name: None,
        },
    )));
}

/// The server turns down the heal at 27 mana.
fn refused_heal() -> Rig {
    let mut rig = after_heal();
    // Without this the run ends first, and nobody heals for that reason.
    rig.host.until = Some(rig.now + Duration::from_secs(300));
    // The file says 25. The server refuses the cast at 27 and needs 28.
    rig.host.motion.spells = spells::Spells::test_spells(&[&[
        (9, "100"),
        (19, "25"),
        (20, "25"),
        (83, "1"),
        (105, "1"),
    ]]);
    rig.now += Duration::from_secs(4);
    rig.receive(ClientEvent::World(WorldEvent::Mana(27)));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 30,
    }));
    rig.tick(0);
    let ClientCommand::Casting(cmd) = rig.sent.try_recv().unwrap() else {
        panic!("expected a heal");
    };
    let CastCommand::Spell {
        request_id,
        spell_id: 73,
        ..
    } = cmd.command
    else {
        panic!("wrong spell");
    };
    refuse_for_mana(&mut rig, request_id, 1, 73);
    assert!(rig.host.cast.is_none());
    rig
}

fn casts(rig: &mut Rig) -> bool {
    rig.tick(0);
    rig.sent
        .try_iter()
        .any(|c| matches!(c, ClientCommand::Casting(_)))
}

#[test]
fn a_refused_heal_waits_for_more_mana_even_after_the_retry_and_recast() {
    let mut rig = refused_heal();
    for mana in [27, 26, 27] {
        rig.now += Duration::from_secs(5);
        rig.receive(ClientEvent::World(WorldEvent::Mana(mana)));
        assert!(!casts(&mut rig));
    }
    rig.now += Duration::from_secs(1);
    rig.receive(ClientEvent::World(WorldEvent::Mana(28)));
    rig.tick(0);
    land_heal(&mut rig);
}

#[test]
fn a_refused_heal_is_tried_again_when_mana_cannot_rise_any_more() {
    // Full, or standing on a server that restores mana only to the seated.
    let mut rig = refused_heal();
    let refused = rig.now;
    rig.now = refused + Duration::from_secs(29);
    assert!(!casts(&mut rig));
    rig.now = refused + Duration::from_secs(30);
    assert!(casts(&mut rig));
}

#[test]
fn a_healer_uses_the_same_gem_twice_in_one_admission() {
    let mut rig = after_heal();
    // The healer's one-second retry has passed, but the gem is still cooling down.
    rig.now += Duration::from_secs(2);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 30,
    }));
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    rig.now += Duration::from_secs(2);
    rig.tick(0);
    land_heal(&mut rig);
}

#[test]
fn a_healer_who_walked_out_to_a_hurt_puller_heals_them() {
    let mut rig = after_heal();
    rig.now += Duration::from_secs(4);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 20,
    }));
    let at = rig.host.world.player().unwrap().position;
    let beside = Phase::WalkOut([at.x, at.y, at.z]);
    rig.host.bind(rig.now, &mut rig.output, Some(beside));
    rig.tick(0);
    land_heal(&mut rig);
}

fn effect(caster_id: u16, target_id: u16, spell_id: u16, effect_flag: u8) -> WorldUpdate {
    WorldUpdate::Game(WorldEvent::SpellEffect(SpellEffect {
        target_id,
        caster_id,
        spell_id,
        effect_flag,
        caster_level: 1,
        instrument_modifier: 0,
        spell_level: 0,
        push: None,
    }))
}

#[test]
fn only_the_sent_casts_success_on_the_requested_target_lands_once() {
    let (mut rig, _) = queued();
    let now = rig.now;
    let success = effect(9, 9, 73, 4);
    assert_eq!(rig.host.cast_update(Some(&success), now), None);
    rig.receive(ClientEvent::World(pending()));
    for update in [
        effect(8, 9, 73, 4),
        effect(9, 8, 73, 4),
        effect(9, 9, 72, 4),
        effect(9, 9, 73, 0),
        WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::BarRefresh {
            slot: 1,
            spell_id: 73,
            reduction_ms: 0,
        })),
    ] {
        assert_eq!(rig.host.cast_update(Some(&update), now), None);
    }
    assert_eq!(
        rig.host.cast_update(Some(&success), now),
        Some(ResultOfCast::Landed)
    );
    assert_eq!(rig.host.cast_update(Some(&success), now), None);
    assert_eq!(
        rig.host.cast_update(None, now + Duration::from_secs(20)),
        None
    );
}

#[test]
fn caster_lines_distinguish_failure_reasons_and_ignore_other_casters() {
    for (id, result) in [
        (173, ResultOfCast::Fizzled),
        (199, ResultOfCast::NoMana),
        (100, ResultOfCast::OutOfRange),
        (108, ResultOfCast::NoLineOfSight),
        (180, ResultOfCast::Fizzled),
        (214, ResultOfCast::Refused("server")),
        (263, ResultOfCast::NoEffect),
        (268, ResultOfCast::NoEffect),
        (271, ResultOfCast::NoEffect),
    ] {
        let mut rig = sent();
        let line = |string_id| WorldUpdate::ServerMessage {
            string_id,
            arguments: vec![],
            message_type: None,
        };
        assert_eq!(rig.host.cast_update(Some(&line(1218)), rig.now), None);
        assert_eq!(rig.host.cast_update(Some(&line(id)), rig.now), Some(result));
        assert_eq!(rig.host.cast_update(Some(&line(id)), rig.now), None);
    }
}

#[test]
fn only_a_resist_naming_our_spell_ends_the_cast() {
    let mut rig = sent();
    let line = |name: Option<&str>| WorldUpdate::ServerMessage {
        string_id: 425,
        arguments: name.into_iter().map(Into::into).collect(),
        message_type: None,
    };
    let now = rig.now;
    for name in [None, Some(""), Some("Weapon Proc")] {
        assert_eq!(rig.host.cast_update(Some(&line(name)), now), None);
    }
    let ours = line(Some("Example"));
    assert_eq!(
        rig.host.cast_update(Some(&ours), now),
        Some(ResultOfCast::Resisted)
    );
    assert_eq!(rig.host.cast_update(Some(&ours), now), None);
}

fn under_attack(can_stop: bool) -> Rig {
    use eq_client_core::combat::{Damage, DamageOutcome};
    let mut rig = heal_with_capabilities(None, can_stop);
    rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Slot {
        slot: 3,
        spell_id: 74,
        mode: 1,
    })));
    rig.now += Duration::from_secs(4);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 100,
    }));
    rig.tick(0);
    let mut enemy = attack::spawn(47);
    enemy.class = Some(1);
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![enemy])));
    let enemy = (47, rig.host.world.spawn(47).unwrap().revision);
    assert_eq!(
        rig.host.cast_gem(3, enemy, rig.now),
        Err("invalid recipient")
    );
    let swing = ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 47,
        target_id: 42,
        kind: 1,
        spell_id: None,
        outcome: DamageOutcome::Hit(5),
        push: None,
    }));
    rig.receive(swing);
    rig
}

#[test]
fn a_harmful_gem_only_goes_to_a_current_attacker() {
    use eq_client_core::control::Charm;
    let mut rig = under_attack(true);
    let key = |id| (id, rig.host.world.spawn(id).unwrap().revision);
    let (enemy, guest) = (key(47), key(42));
    let refused = Err("invalid recipient");
    for wrong in [guest, (9, 0), (47, enemy.1 + 1)] {
        assert_eq!(rig.host.cast_gem(3, wrong, rig.now), refused);
    }
    // The heal may not go to the attacker either.
    assert_eq!(rig.host.cast_gem(1, enemy, rig.now), refused);
    for (charmed, result) in [(true, refused), (false, Ok(()))] {
        rig.receive(ClientEvent::World(WorldEvent::Charm(Charm {
            owner_id: Some(42),
            pet_id: 47,
            charmed,
        })));
        assert_eq!(rig.host.cast_gem(3, enemy, rig.now), result);
    }
    let ClientCommand::Casting(cmd) = rig.sent.try_recv().unwrap() else {
        panic!("no gem press")
    };
    assert!(matches!(
        cmd.command,
        CastCommand::Spell {
            gem: 3,
            spell_id: 74,
            target_id: 47,
            ..
        }
    ));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn harmful_group_casts_need_a_way_to_stop() {
    let mut rig = under_attack(false);
    let enemy = (47, rig.host.world.spawn(47).unwrap().revision);
    assert_eq!(
        rig.host.cast_gem(3, enemy, rig.now),
        Err("cannot stop cast")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_charm_before_the_gem_leaves_a_full_queue_still_stops_it() {
    let mut rig = under_attack(true);
    let (tx, sent) = mpsc::sync_channel(1);
    rig.host.queue = queue::Queue::new(tx, Wake::new());
    let enemy = (47, rig.host.world.spawn(47).unwrap().revision);
    rig.host.cast_gem(3, enemy, rig.now).unwrap();
    rig.receive(ClientEvent::World(WorldEvent::Charm(
        eq_client_core::control::Charm {
            owner_id: Some(42),
            pet_id: 47,
            charmed: true,
        },
    )));
    assert!(matches!(sent.try_recv(), Ok(ClientCommand::Casting(cmd))
        if matches!(cmd.command, CastCommand::Spell { .. })));
    assert_eq!(rig.host.cast_update(None, rig.now), None);
    assert!(matches!(sent.try_recv(), Ok(ClientCommand::Casting(cmd))
        if matches!(cmd.command, CastCommand::Stop)));
}

#[test]
fn charming_the_target_stops_a_harmful_cast_once_and_waits_for_confirmation() {
    use eq_client_core::control::Charm;
    let mut rig = under_attack(true);
    let enemy = (47, rig.host.world.spawn(47).unwrap().revision);
    rig.host.cast_gem(3, enemy, rig.now).unwrap();
    assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Casting(_))));
    rig.receive(ClientEvent::World(WorldEvent::CastAnswer(Admitted {
        session_id: 7,
        event: CastAnswer::Pending {
            spell_id: Some(74),
            gem: Some(3),
        },
    })));
    rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Began {
        caster_id: 9,
        spell_id: 74,
        duration_ms: 1000,
    })));
    let charm = |pet_id, charmed| {
        ClientEvent::World(WorldEvent::Charm(Charm {
            owner_id: Some(42),
            pet_id,
            charmed,
        }))
    };
    rig.receive(charm(48, true));
    rig.receive(charm(47, false));
    assert!(rig.sent.try_recv().is_err());
    rig.receive(charm(47, true));
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Casting(cmd))
        if cmd.stamp.session_id == 7 && matches!(cmd.command, CastCommand::Stop))
    );
    rig.receive(charm(47, true));
    assert!(rig.sent.try_recv().is_err());
    let interrupt = WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Interrupted {
        caster_id: 9,
        message_id: 439,
        caster_name: None,
    }));
    assert_eq!(
        rig.host.cast_update(Some(&interrupt), rig.now),
        Some(ResultOfCast::Interrupted)
    );
}

#[test]
fn a_begin_is_not_a_landing_and_only_our_interrupt_counts() {
    let mut rig = sent();
    rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Began {
        caster_id: 9,
        spell_id: 73,
        duration_ms: 2000,
    })));
    let interrupt = |caster_id| {
        WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Interrupted {
            caster_id,
            message_id: 439,
            caster_name: None,
        }))
    };
    let now = rig.now + Duration::from_secs(1);
    assert_eq!(rig.host.cast_update(Some(&interrupt(10)), now), None);
    assert_eq!(
        rig.host.cast_update(Some(&interrupt(9)), now),
        Some(ResultOfCast::Interrupted)
    );
    assert_eq!(rig.host.cast_update(Some(&effect(9, 9, 73, 4)), now), None);
}

// The server applies the damage, and with it the death, before it sends the
// action that says the spell landed.
#[test]
fn a_spell_that_kills_its_target_lands() {
    for corpse in [true, false] {
        let (mut rig, _) = queued_at("2@42", 42);
        rig.receive(ClientEvent::World(pending()));
        rig.receive(ClientEvent::World(WorldEvent::Death(
            eq_client_core::Death {
                spawn_id: 42,
                killer_id: 9,
                corpse_id: 42,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            },
        )));
        if !corpse {
            rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
        }
        rig.tick(1);
        assert_eq!(
            rig.host.cast_update(Some(&effect(9, 42, 73, 4)), rig.now),
            Some(ResultOfCast::Landed)
        );
    }
}

#[test]
fn another_spawn_under_the_targets_id_ends_the_attempt() {
    let (mut rig, _) = queued_at("2@42", 42);
    rig.receive(ClientEvent::World(pending()));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![attack::spawn(
        42,
    )])));
    assert!(rig.host.cast.is_none());
}

#[test]
fn a_real_host_tick_retires_the_attempt_on_silence_or_transfer() {
    let mut silent = sent();
    silent.tick(6);
    assert!(silent.host.cast.is_none());
    let mut transfer = sent();
    transfer.host.apply(
        &WorldUpdate::Connection(Link::Zoning),
        transfer.now,
        &mut transfer.output,
    );
    assert!(transfer.host.cast.is_none());
    assert!(transfer.sent.try_recv().is_err());
}

#[test]
fn missing_reply_expires_once_even_if_a_begin_repeats() {
    for begun in [false, true] {
        let mut rig = sent();
        let begin = WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 9,
            spell_id: 73,
            duration_ms: 2000,
        }));
        let deadline = rig.now + Duration::from_secs(if begun { 7 } else { 6 });
        if begun {
            for second in [0, 3] {
                assert_eq!(
                    rig.host
                        .cast_update(Some(&begin), rig.now + Duration::from_secs(second)),
                    None
                );
            }
        }
        assert_eq!(
            rig.host.cast_update(
                None,
                deadline.checked_sub(Duration::from_millis(1)).unwrap()
            ),
            None
        );
        assert_eq!(
            rig.host.cast_update(None, deadline),
            Some(ResultOfCast::TimedOut)
        );
        assert_eq!(rig.host.cast_update(None, deadline), None);
    }
}

#[test]
fn an_enqueue_is_not_a_server_refusal_and_old_producers_cannot_settle_it() {
    let (mut rig, request) = queued();
    let refused = |session_id, request_id| {
        WorldUpdate::Game(WorldEvent::CastAnswer(Admitted {
            session_id,
            event: CastAnswer::ProducerSettled {
                producer: CastProducerKey::Gem { request_id },
                outcome: CastProducerOutcome::Refused {
                    reason: "local".into(),
                },
            },
        }))
    };
    assert_eq!(
        rig.host.cast_update(Some(&refused(6, request)), rig.now),
        None
    );
    assert_eq!(
        rig.host
            .cast_update(Some(&refused(7, request + 1)), rig.now),
        None
    );
    assert_eq!(
        rig.host.cast_update(Some(&refused(7, request)), rig.now),
        Some(ResultOfCast::Refused("session"))
    );
}

#[test]
fn missing_admission_and_empty_gem_have_separate_refusals() {
    let launch = args(&["--eq-dir", ".", "--cast-gem", "1@self"])
        .clients(field)
        .unwrap()
        .remove(0);
    let gem = launch.cast_gem.unwrap();
    let mut rig = Rig::for_slot(1, launch.options, 4);
    assert_eq!(rig.host.press(gem, rig.now).unwrap_err(), "no admission");
    rig.receive(entered(7));
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    assert_eq!(rig.host.press(gem, rig.now).unwrap_err(), "empty gem");
}

fn rebound() -> Rig {
    use eq_client_core::{SpellBook, ZoningAnswer};
    let mut rig = after_heal();
    rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
        session_id: 7,
        event: ZoningAnswer::DeathBind,
    })));
    let mut event = entered(8);
    let ClientEvent::World(WorldEvent::Entered {
        player,
        capabilities,
        ..
    }) = &mut event
    else {
        unreachable!()
    };
    capabilities.extend([
        Capability::Casting,
        Capability::Spellbook,
        Capability::Talking,
    ]);
    player.class = Some(2);
    player.mana = 100;
    player.posture = Some(eq_client_core::PostureState::Standing);
    rig.receive(event);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    let mut book = SpellBook::default();
    for spell_id in [73, 75] {
        book.apply(&SpellUpdate::Slot {
            slot: spell_id,
            spell_id,
            mode: 0,
        });
    }
    rig.receive(ClientEvent::World(WorldEvent::SpellBook(book)));
    add_wounded_guest(&mut rig);
    rig.host.bind(rig.now, &mut rig.output, Some(Phase::Hold));
    rig
}

#[test]
fn after_death_the_healer_waits_for_each_gem_before_healing_and_reporting_ready() {
    use eq_client_core::{BookActionStatus, SpellbookCommand};
    let mut rig = rebound();
    rig.host.mana.percent = Some(100);
    assert!(!rig.host.group_line(rig.now, false));
    for (gem, spell_id) in [(1, 73), (2, 75)] {
        rig.tick(0);
        assert!(
            matches!(rig.sent.try_recv(), Ok(ClientCommand::Spellbook(cmd))
            if cmd.stamp.session_id == 8 && matches!(cmd.command, SpellbookCommand::Memorize {gem: g, spell_id: id, ..} if g == gem && id == spell_id))
        );
        rig.receive(ClientEvent::World(WorldEvent::BookAction(
            BookActionStatus::Submitted,
        )));
        rig.tick(0);
        assert!(rig.sent.try_recv().is_err());
        rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Slot {
            slot: gem.into(),
            spell_id,
            mode: 1,
        })));
        rig.receive(ClientEvent::World(WorldEvent::BookAction(
            BookActionStatus::Confirmed,
        )));
    }
    rig.now += Duration::from_secs(5);
    rig.tick(0);
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Casting(c)) if matches!(c.command, CastCommand::Spell {gem: 1, target_id: 42,..}))
    );
    rig.host.mana.percent = Some(100);
    assert!(rig.host.group_line(rig.now, false));
}

#[test]
fn interrupted_preparation_retries_but_a_silent_request_is_not_repeated() {
    let mut rig = rebound();
    rig.host.until = Some(rig.now + Duration::from_secs(100));
    rig.tick(0);
    assert!(matches!(
        rig.sent.try_recv(),
        Ok(ClientCommand::Spellbook(_))
    ));
    rig.receive(ClientEvent::World(WorldEvent::BookAction(
        eq_client_core::BookActionStatus::Cancelled(String::new()),
    )));
    rig.tick(4);
    assert!(rig.sent.try_recv().is_err());
    rig.tick(5);
    assert!(matches!(
        rig.sent.try_recv(),
        Ok(ClientCommand::Spellbook(_))
    ));
    rig.tick(50);
    assert!(rig.sent.try_recv().is_err());
    assert!(rig.host.camp_due(rig.now + Duration::from_secs(50)));
}

#[test]
fn recovery_skips_a_level_refusal_and_bounds_other_refusals() {
    use eq_client_core::{BookActionStatus, SpellbookCommand};
    for (reason, attempts) in [("server line 12048 (10)", 1), ("Busy", 3)] {
        let mut rig = rebound();
        rig.host.until = Some(rig.now + Duration::from_secs(100));
        for i in 0..attempts {
            rig.tick(i * 5);
            assert!(
                matches!(rig.sent.try_recv(), Ok(ClientCommand::Spellbook(cmd))
                if matches!(cmd.command, SpellbookCommand::Memorize { gem: 1, .. }))
            );
            rig.receive(ClientEvent::World(WorldEvent::BookAction(
                BookActionStatus::Rejected(reason.into()),
            )));
        }
        rig.tick((attempts - 1) * 5);
        assert!(
            matches!(rig.sent.try_recv(), Ok(ClientCommand::Spellbook(cmd))
            if matches!(cmd.command, SpellbookCommand::Memorize { gem: 2, spell_id: 75, .. }))
        );
        rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Slot {
            slot: 2,
            spell_id: 75,
            mode: 1,
        })));
        rig.tick(attempts * 5);
        assert!(!rig.host.restoring_spells());
        // Spell 75 cures blindness. It cannot replace the lost direct heal.
        rig.host.mana.percent = Some(100);
        assert!(!rig.host.group_line(rig.now, false));
        let mut plan: serde_json::Value =
            serde_json::from_str(include_str!("../../examples/camp.json")).unwrap();
        plan["roles"] = serde_json::json!(["healer", "main-tank", "puller"]);
        let mut settings = args(&[]);
        settings.camp_plan = Some(serde_json::from_value(plan).unwrap());
        let now = rig.now + Duration::from_secs(16);
        let options = args(&[]).clients(field).unwrap().remove(0).options;
        let mut puller = Rig::for_slot(3, options, 4);
        puller.ready(9);
        puller.host.until = rig.host.until;
        let mut sessions = vec![
            crate::session::Session::offline(puller.host),
            crate::session::Session::offline(rig.host),
        ];
        assert!(sessions.iter().all(|s| !s.host.camp_due(now)));
        let error = crate::run::prepare_frame(
            &mut sessions,
            &settings,
            &mut crate::run::camp::Pull::default(),
            &mut None,
            &mut rig.output,
            now,
        )
        .unwrap_err();
        assert!(error.contains("no usable heal"));
        assert!(sessions.iter().all(|s| s.host.camp_due(now)));
    }
}

#[test]
fn recovery_keeps_a_heal_when_only_the_cure_was_refused() {
    let mut rig = rebound();
    rig.tick(0);
    rig.receive(ClientEvent::World(WorldEvent::Spell(SpellUpdate::Slot {
        slot: 1,
        spell_id: 73,
        mode: 1,
    })));
    rig.tick(0);
    rig.receive(ClientEvent::World(WorldEvent::BookAction(
        eq_client_core::BookActionStatus::Rejected("server line 12048 (10)".into()),
    )));
    rig.tick(1);
    assert!(!rig.host.restoring_spells());
    assert!(!rig.host.lost_heal());
    rig.host.mana.percent = Some(100);
    assert!(rig.host.group_line(rig.now, false));
}

fn root_cleric() -> Rig {
    let mut rig = Rig::new(
        32,
        &[
            "--eq-dir",
            "fixture",
            "--policy",
            "heuristic",
            "--goal",
            "hold-camp:0,0,4,30,melee-dps",
        ],
    );

    rig.host.motion.spells = spells::Spells::test_spells(&[
        &[(9, "100"), (19, "5"), (20, "25"), (83, "1"), (105, "1")],
        &[
            (0, "75"),
            (9, "100"),
            (16, "3"),
            (17, "10"),
            (19, "10"),
            (86, "99"),
            (105, "1"),
        ],
    ]);
    for mut update in zone::cache::tests::entry() {
        if let WorldUpdate::Game(WorldEvent::Entered {
            player,
            capabilities,
            ..
        }) = &mut update
        {
            capabilities.extend([Capability::Casting, Capability::StoppingCasts]);
            player.class = Some(2);
            player.mana = 100;
            player.memorized_spells[1] = Some(73);
            player.memorized_spells[2] = Some(75);
        }
        rig.host.apply(&update, rig.now, &mut rig.output);
    }
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 95,
    }));
    rig.receive(ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
        session_id: 7,
        event: eq_client_core::control::ControlAnswer::Stun {
            revision: 0,
            state: eq_client_core::control::StunState::Clear,
        },
    })));
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.host.configure_healer(vec![60], None);
    rig.host.bind(rig.now, &mut rig.output, Some(Phase::Hold));
    rig
}

#[test]
fn root_tracks_a_runner_after_the_last_swing_but_never_a_passer_by() {
    use eq_client_core::combat::{Damage, DamageOutcome};
    let mut rig = root_cleric();
    let dir = tempfile::tempdir().unwrap();
    rig.host.options.record_trajectories = Some(dir.path().join("root"));
    rig.host
        .open_actions(rig.now, 7, &rig.output.members)
        .unwrap();
    let mut cache = zone::cache::tests::ready_zone();
    for id in [47, 48] {
        let mut mob = attack::spawn(id);
        mob.class = Some(1);
        mob.level = 1;
        mob.size = 6.;
        mob.posture = Some(eq_client_core::PostureState::Standing);
        mob.hp_percent = Some(15);
        mob.position.y = 5.;
        mob.position.z = 3.75;
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![mob])));
    }
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 47,
        target_id: 9,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Miss,
        push: None,
    })));
    let key = |rig: &Rig, id| (id, rig.host.world.spawn(id).unwrap().revision);
    let runner = key(&rig, 47);
    assert!(rig.host.camp_threats(rig.now).any(|(id, _)| id == 47));
    assert!(rig.host.root_add(rig.now).is_none());
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    for step in [50, 6050] {
        rig.now = rig.host.started + Duration::from_millis(step);
        for id in [47, 48] {
            rig.receive(ClientEvent::World(WorldEvent::Position {
                spawn_id: id,
                position: WorldPosition {
                    y: if step == 50 { 6. } else { 18. },
                    z: 3.75,
                    ..WorldPosition::default()
                },
                velocity: [0., 2., 0.],
                forward: 0.,
                turn: 0.,
            }));
        }
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.host.decide(rig.now, None, &mut rig.output);
    }
    assert!(rig.host.camp_threats(rig.now).next().is_none());
    assert_eq!(rig.host.root_add(rig.now), Some((runner, 2)));
    assert_eq!(
        rig.host.cast_gem(2, key(&rig, 48), rig.now),
        Err("invalid recipient")
    );
    rig.now += Duration::from_millis(100);
    rig.tick(0);
    assert!(rig.sent.try_iter().any(|c|matches!(c,ClientCommand::Casting(cmd) if matches!(cmd.command,CastCommand::Spell{target_id:47,spell_id:75,..}))));
    rig.host.finish_actions(rig.now).unwrap();
    let lines =
        std::fs::read_to_string(dir.path().join("root.slot-1.class-actions-v1.jsonl")).unwrap();
    let row = lines
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|row| row["event"]["action"] == "cast_gem")
        .unwrap();
    let cast = &row["event"];
    assert_eq!(cast["list"], "actor");
    assert_eq!(cast["target"]["spawn_id"], 47);
    assert_eq!(cast["place"], 0);
    assert_eq!(cast["bindings"], serde_json::json!([cast["target"]]));
    // The position report can beat the spell landing to this observer.
    rig.now += Duration::from_millis(100);
    rig.receive(ClientEvent::World(WorldEvent::Position {
        spawn_id: 47,
        position: rig.host.world.spawn(47).unwrap().state.position,
        velocity: [0.; 3],
        forward: 0.,
        turn: 0.,
    }));
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.decide(rig.now, None, &mut rig.output);
    rig.host
        .apply(&effect(9, 47, 75, 4), rig.now, &mut rig.output);
    assert_eq!(rig.host.roots.quiet().next(), Some(runner));
}

pub(super) fn buff_costing(cost: &str) -> spells::Spells {
    spells::Spells::test_spells(&[
        &[(9, "100"), (19, "5"), (20, "25"), (83, "1"), (105, "1")],
        &[
            (0, "75"),
            (9, "100"),
            (16, "3"),
            (17, "10"),
            (19, cost),
            (20, "25"),
            (83, "1"),
            (86, "69"),
            (105, "1"),
        ],
    ])
}

/// Only the guest still lacks the buff.
fn guest_lacks_a_buff_costing(cost: &str) -> Rig {
    let mut rig = after_heal();
    rig.now += Duration::from_secs(5);
    for id in [9, 42] {
        rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
            spawn_id: id,
            percent: 100,
        }));
    }
    rig.host.motion.spells = buff_costing(cost);
    rig.host
        .apply(&effect(9, 9, 75, 4), rig.now, &mut rig.output);
    assert!(rig.host.preparing_buffs(rig.now));
    rig
}

#[test]
fn a_buff_that_can_never_land_does_not_hold_the_group_back() {
    // The line, and how long the cleric leaves the guest out.
    for (line, seconds) in [(263, 60), (268, 60), (271, 60), (214, 60)] {
        let mut rig = guest_lacks_a_buff_costing("5");
        rig.tick(0);
        assert!(
            rig.sent
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Casting(_)))
        );
        rig.receive(ClientEvent::World(WorldEvent::CastAnswer(Admitted {
            session_id: 7,
            event: CastAnswer::Pending {
                spell_id: Some(75),
                gem: Some(2),
            },
        })));
        assert!(rig.host.preparing_buffs(rig.now));
        let refusal = WorldUpdate::ServerMessage {
            string_id: line,
            arguments: vec![],
            message_type: None,
        };
        rig.host.apply(&refusal, rig.now, &mut rig.output);
        assert!(!rig.host.preparing_buffs(rig.now), "line {line}");
        rig.now += Duration::from_secs(seconds);
        assert!(rig.host.preparing_buffs(rig.now), "line {line}");
    }
}

#[test]
fn a_cleric_waits_for_buff_mana_only_while_rest_restores_it() {
    let mut rig = guest_lacks_a_buff_costing("91");
    // Rest ends at 90 percent, and nothing promises more while standing.
    for (percent, waits) in [
        (None, true),
        (Some(89), true),
        (Some(90), false),
        (Some(100), false),
    ] {
        rig.host.mana.percent = percent;
        assert_eq!(rig.host.preparing_buffs(rig.now), waits);
    }
    rig.host.motion.spells = buff_costing("90");
    assert!(rig.host.preparing_buffs(rig.now));

    // A buff that the server just refused for mana is no reason to wait.
    let mana = rig.host.world.vitals().mana.unwrap();
    rig.host
        .healer
        .as_mut()
        .unwrap()
        .insufficient_mana(75, mana, rig.now);
    assert!(!rig.host.preparing_buffs(rig.now));
}
