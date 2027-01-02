//! No clients connect in these tests. All account fields are synthetic.
#[path = "host/combat_step_tests.rs"]
mod combat_step;

#[path = "tests/attack.rs"]
mod attack;
#[path = "tests/breath.rs"]
mod breath;
#[path = "tests/casting.rs"]
mod cast_tests;
#[path = "tests/events_tests.rs"]
mod events_tests;
use super::*;
use crate::config::Args;
use clap::Parser;
use eq_client_core::{Capability, PlayerState, WorldPosition};
use std::sync::mpsc::{self, Receiver};

#[path = "host/group_tests.rs"]
mod group;

fn field(key: &str) -> Option<String> {
    Some(
        match key {
            "EQ_PROTOCOL" => "eqemu",
            "EQ_LOGIN_HOST" => "127.0.0.1",
            "EQ_LOGIN_PORT" => "5998",
            "EQ_SERVER" => "Test",
            "EQ_CHARACTER" | "EQ_CHARACTER_1" => "Tester",
            "EQ_CHARACTER_2" => "Friend",
            "EQ_ACCOUNT" | "EQ_ACCOUNT_1" => "example",
            "EQ_ACCOUNT_2" => "other",
            "EQ_PASSWORD" | "EQ_PASSWORD_1" | "EQ_PASSWORD_2" => "unused",
            _ => return None,
        }
        .to_owned(),
    )
}

pub(super) fn args(extra: &[&str]) -> Args {
    Args::try_parse_from(std::iter::once("test").chain(extra.iter().copied())).unwrap()
}

#[test]
fn decision_log_is_opt_in_and_only_for_the_builtin_policy() {
    assert!(args(&[]).decision_timings.is_none());
    let parse = |policy| {
        args(&[
            "--eq-dir",
            ".",
            "--decision-timings",
            "timings.csv",
            "--policy",
            policy,
        ])
    };
    assert!(parse("heuristic").clients(field).is_ok());
    assert_eq!(
        parse("ipc://127.0.0.1:7777").clients(field).err(),
        Some("--decision-timings requires the heuristic policy")
    );
}

#[test]
fn timing_path_is_opt_in_and_requires_an_ipc_policy() {
    assert!(args(&[]).ipc_timings.is_none());
    let parse = |policy| {
        args(&[
            "--eq-dir",
            ".",
            "--ipc-timings",
            "log.csv",
            "--policy",
            policy,
        ])
    };
    let ipc = parse("ipc://127.0.0.1:7777");
    assert_eq!(
        ipc.ipc_timings.as_deref(),
        Some(std::path::Path::new("log.csv"))
    );
    assert!(ipc.clients(field).is_ok());
    assert_eq!(
        parse("heuristic").clients(field).err(),
        Some("--ipc-timings requires an IPC policy")
    );
}

#[test]
fn only_explicit_private_sessions_can_construct_a_client() {
    assert!(args(&[]).clients(field).is_ok());
    for key in [
        "EQ_PROTOCOL",
        "EQ_LOGIN_HOST",
        "EQ_LOGIN_PORT",
        "EQ_SERVER",
        "EQ_CHARACTER",
        "EQ_ACCOUNT",
        "EQ_PASSWORD",
    ] {
        assert!(
            args(&[])
                .clients(|name| if name == key { None } else { field(name) })
                .is_err()
        );
    }
    for (name, value) in [
        ("EQ_PROTOCOL", "other"),
        ("EQ_LOGIN_HOST", "192.0.2.2"),
        ("EQ_LOGIN_HOST", "invalid.example"),
        ("EQ_LOGIN_PORT", "0"),
    ] {
        assert!(
            args(&[])
                .clients(|key| if key == name {
                    Some(value.into())
                } else {
                    field(key)
                })
                .is_err()
        );
    }
    assert!(args(&["--policy", "heuristic"]).clients(field).is_err());
    assert!(Args::try_parse_from(["test", "--sessions", "33"]).is_err());
}

#[test]
fn neither_autostart_nor_recording_can_authorize_an_external_login() {
    for flags in [
        &["--policy", "heuristic", "--policy-autostart"][..],
        &["--record-trajectories", "example.eqtraj"][..],
        &["--cast-gem", "1@self"][..],
    ] {
        let args = args(&[&["--eq-dir", "fixture"][..], flags].concat());
        assert!(args.clients(field).is_ok());
        for endpoint in ["192.0.2.2", "invalid.example"] {
            assert!(
                args.clients(|name| match name {
                    "EQ_LOGIN_HOST" => Some(endpoint.into()),
                    _ => field(name),
                })
                .is_err()
            );
        }
    }
}

#[test]
fn multiple_sessions_use_distinct_slots_and_goals_without_unsuffixed_fallback() {
    use eq_client_agent::{CombatRole, GoalDirective};
    let input = args(&[
        "--sessions",
        "2",
        "--policy",
        "heuristic",
        "--eq-dir",
        "fixture",
        "--goal",
        "idle",
        "--session-goal",
        "2=hold-camp:0,0,0,20,main-tank",
    ]);
    let clients = input.clients(field).unwrap();
    assert_eq!(clients.len(), 2);
    assert_eq!(
        clients[0].options.goal_source(7, &[]).unwrap().active(),
        &GoalDirective::Idle
    );
    assert!(matches!(
        clients[1].options.goal_source(7, &[]).unwrap().active(),
        GoalDirective::HoldCamp {
            role: CombatRole::MainTank,
            ..
        }
    ));
    for (key, value) in [
        ("EQ_ACCOUNT_2", Some("ExAmPle")),
        ("EQ_CHARACTER_2", Some("Tester")),
        ("EQ_PASSWORD_2", None),
    ] {
        assert!(
            input
                .clients(|name| if name == key {
                    value.map(str::to_owned)
                } else {
                    field(name)
                })
                .is_err()
        );
    }
}

#[test]
fn camp_filters_apply_to_the_final_camp_slots_only() {
    use eq_client_agent::GoalDirective;
    let launch = |goals: &[&str]| {
        let mut flags = vec![
            "--sessions",
            "2",
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--camp-allow-neutral",
            "--camp-max-con",
            "blue",
            "--camp-allow-name",
            "one",
            "--camp-exclude-name",
            "two",
        ];
        flags.extend_from_slice(goals);
        args(&flags).clients(field)
    };
    for goals in [
        &[
            "--goal",
            "hold-camp:0,0,0,20,main-tank",
            "--session-goal",
            "2=assist:Tester,melee-dps",
        ][..],
        &["--session-goal", "1=hold-camp:0,0,0,20,main-tank"],
    ] {
        let clients = launch(goals).unwrap();
        let source = clients[0].options.goal_source(7, &[]).unwrap();
        let GoalDirective::HoldCamp { filter, .. } = source.active() else {
            panic!("missing camp");
        };
        assert!(filter.allow_neutral);
        assert!(filter.max_con_color.is_some());
        assert_eq!(filter.allowed_names, ["one"]);
        assert_eq!(filter.excluded_names, ["two"]);
    }
    assert!(
        launch(&[
            "--goal",
            "hold-camp:0,0,0,20,solo",
            "--session-goal",
            "1=idle",
            "--session-goal",
            "2=idle"
        ])
        .is_err()
    );
}

pub(crate) fn entered(id: u64) -> ClientEvent {
    ClientEvent::World(WorldEvent::Entered {
        capabilities: vec![
            eq_client_core::Capability::Camping,
            eq_client_core::Capability::Posture,
        ],
        choices: vec![],
        session_id: id,
        zone: "qeytoqrg".into(),
        player: Box::new(player(9)),
        far_clip: None,
        zone_id: 0,
        server: eq_network_game::server_rules::Server::EqEmu,
    })
}

fn player(spawn_id: u16) -> PlayerState {
    PlayerState {
        name: "Example".into(),
        titanium_environment: None,
        titanium_profile_type: None,
        titanium_profile_expansions: None,
        titanium_aa_game_master: None,
        base_attributes: None,
        deity: None,
        class: Some(1),
        spawn_id,
        race: 1,
        gender: 0,
        level: 1,
        position: WorldPosition::default(),
        mana: 0,
        endurance: Some(0),
        skills: None,
        practice_points: None,
        languages: None,
        intoxication: None,
        disciplines: None,
        spell_refresh_ms: None,
        memorized_spells: [None; 8],
        size: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        hp_percent: Some(100),
        appearance: eq_client_core::appearance::Appearance::default(),
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        posture: None,
    }
}

fn check_camp(sent: &Receiver<ClientCommand>) {
    check_camp_in(sent, 7);
}

fn check_camp_in(sent: &Receiver<ClientCommand>, admission: u64) {
    let ClientCommand::Posture(sit) = sent.try_recv().unwrap() else {
        panic!("missing sit");
    };
    assert_eq!(sit.stamp.session_id, admission);
    assert!(matches!(
        sit.command,
        PostureCommand::Set {
            spawn_id: 9,
            posture: Posture::Sitting
        }
    ));
    let ClientCommand::Leave(leave) = sent.try_recv().unwrap() else {
        panic!("missing camp");
    };
    assert_eq!(leave.stamp, sit.stamp);
    assert!(matches!(leave.command, LeaveCommand::Camp));
    assert!(sent.try_recv().is_err());
}

struct Rig {
    host: Host,
    now: Instant,
    sent: Receiver<ClientCommand>,
    output: Output,
}

pub(super) fn offline_slot(slot: u32) -> crate::session::Session {
    let options = args(&[]).clients(field).unwrap().remove(0).options;
    crate::session::Session::offline(Rig::for_slot(slot, options, 4).host)
}

impl Rig {
    fn new(capacity: usize, extra: &[&str]) -> Self {
        let options = args(extra).clients(field).unwrap().remove(0).options;
        Self::for_slot(1, options, capacity)
    }
    fn for_slot(slot: u32, options: LocalAgentOptions, capacity: usize) -> Self {
        let (tx, sent) = mpsc::sync_channel(capacity);
        let now = Instant::now();
        Self {
            host: Host::new(slot, options, Duration::from_secs(20), tx, Wake::new(), now),
            sent,
            now,
            output: Output::default(),
        }
    }
    fn receive(&mut self, event: ClientEvent) {
        self.host.receive(event, self.now, &mut self.output);
    }
    fn ready(&mut self, id: u64) {
        self.receive(entered(id));
        self.receive(ClientEvent::Progress(ConnectionStage::Ready));
    }
    fn tick(&mut self, secs: u64) {
        self.host
            .prepare(None, self.now + Duration::from_secs(secs), &mut self.output);
    }
}

#[test]
fn missing_geometry_and_unresolved_party_goals_leave_six_workers_idle() {
    let roster = args(&[
        "--sessions",
        "6",
        "--policy",
        "heuristic",
        "--eq-dir",
        "fixture",
        "--goal",
        "assist:Leader,melee-dps",
        "--session-goal",
        "1=hold-camp:0,0,0,20,main-tank",
    ])
    .clients(|name| {
        if let Some((field, index)) = name.rsplit_once('_')
            && let Some(slot) = index.parse::<usize>().ok().and_then(|i| i.checked_sub(1))
        {
            let character = ["Leader", "Two", "Three", "Four", "Five", "Six"].get(slot)?;
            return match field {
                "EQ_ACCOUNT" => Some(format!("example{index}")),
                "EQ_CHARACTER" => Some((*character).into()),
                "EQ_PASSWORD" => Some("unused".into()),
                _ => None,
            };
        }
        field(name)
    })
    .unwrap();
    let mut rigs: Vec<_> = roster
        .into_iter()
        .map(|launch| Rig::for_slot(launch.slot, launch.options, 2))
        .collect();
    assert_eq!(rigs.len(), 6);
    for rig in &mut rigs {
        rig.ready(7);
        rig.tick(0);
        let leader = rig.host.slot == 1;
        assert_eq!(rig.host.controller.as_ref().unwrap().armed(), leader);
        assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
        assert_eq!(rig.host.gap, leader.then_some(ObservationGap::Navigation));
        rig.host.advance(rig.now);
        assert!(rig.sent.try_recv().is_err());
    }
    rigs[0].tick(20);
    check_camp(&rigs[0].sent);
    assert_eq!(rigs[0].host.paused["Navigation"], Duration::from_secs(20));
    rigs[0].tick(35);
    assert_eq!(rigs[0].host.paused["Navigation"], Duration::from_secs(20));
    assert!(rigs[1..].iter().all(|peer| peer.sent.try_recv().is_err()));
}

fn ipc_peers() -> ([Rig; 2], Vec<AgentStepInput>) {
    use eq_client_core::{
        control::{ControlAnswer, StunState},
        stamp::Admitted,
    };
    use zone::cache::tests::{entry, ready_zone};
    let mut cache = ready_zone();
    let options = args(&["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"])
        .clients(field)
        .unwrap()
        .remove(0)
        .options;
    let mut peers = [1, 2].map(|slot| Rig::for_slot(slot, options.clone(), 4));
    let mut rows = Vec::new();
    for rig in &mut peers {
        if rig.host.slot == 1 {
            rig.host.connected();
        } else {
            // This slot launches after the shared IPC link is already up.
            rig.host.attach(Some(&cache), true);
        }
        for update in entry() {
            rig.host.apply(&update, rig.now, &mut rig.output);
        }
        rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 95,
        }));
        rig.receive(ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
            session_id: 7,
            event: ControlAnswer::Stun {
                revision: 0,
                state: StunState::Clear,
            },
        })));
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.now += Duration::from_millis(50);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        let row = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
        assert!(row.episode_reset && row.recurrent_reset);
        assert_eq!(row.agent_id, rig.host.slot);
        rows.push(row);
    }
    assert_ne!(rows[0].session_id, rows[1].session_id);
    (peers, rows)
}

#[test]
fn pause_summary_splits_changed_causes_and_stops_on_recovery_and_close() {
    let ([mut rig, peer], _) = ipc_peers();
    rig.host
        .interrupt(ObservationGap::Events(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(17);
    rig.host
        .interrupt(ObservationGap::Events(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(26);
    rig.host
        .interrupt(ObservationGap::UnlistedThreats(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(57);
    assert!(rig.host.decide(rig.now, None, &mut rig.output).is_some());
    assert_eq!(rig.host.gap, None);
    rig.now += Duration::from_secs(1);
    rig.host
        .interrupt(ObservationGap::Events(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(71);
    rig.host.close(rig.now, &mut rig.output);
    rig.host
        .close(rig.now + Duration::from_secs(30), &mut rig.output);
    assert_eq!(
        rig.host.pause_summary(),
        "slot 1 spent 171 ms paused for missing observation evidence, Events 114 ms, UnlistedThreats 57 ms"
    );
    assert_eq!(
        peer.host.pause_summary(),
        "slot 2 spent 0 ms paused for missing observation evidence"
    );
}

#[test]
fn death_ends_a_pause_before_the_next_admission() {
    use eq_client_core::{ZoningAnswer, stamp::Admitted};
    let ([mut rig, _], _) = ipc_peers();
    rig.host
        .interrupt(ObservationGap::Events(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(47);
    rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
        session_id: 7,
        event: ZoningAnswer::DeathBind,
    })));
    assert!(rig.host.world.is_dead());
    rig.host
        .interrupt(ObservationGap::Events(1), rig.now, &mut rig.output);
    rig.now += Duration::from_millis(53);
    assert!(rig.host.gap.is_none());
    assert_eq!(rig.host.paused["Events"], Duration::from_millis(47));
    rig.now += Duration::from_secs(3);
    rig.ready(8);
    rig.host.close(rig.now, &mut rig.output);
    assert_eq!(rig.host.paused["Events"], Duration::from_millis(47));
}

#[test]
fn terminal_row_survives_fast_respawn_and_backpressure_but_not_reconnection() {
    use eq_client_core::{ZoningAnswer, movement::MotionAnswer, stamp::Admitted};
    let (mut peers, rows) = ipc_peers();
    for (rig, step) in peers.iter_mut().zip(rows) {
        let position = WorldPosition {
            y: 2.,
            ..rig.host.world.player().unwrap().position
        };
        rig.receive(ClientEvent::World(WorldEvent::MotionAnswer(Admitted {
            session_id: 7,
            event: MotionAnswer::Sent {
                created: rig.now,
                position,
                refused: None,
            },
        })));
        rig.now += Duration::from_millis(25);
        rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
            session_id: 7,
            event: ZoningAnswer::DeathBind,
        })));
        assert!(rig.host.world.is_dead());
        let stale = AgentActionReply {
            agent_id: step.agent_id,
            session_id: step.session_id,
            control_epoch: step.control_epoch,
            tick_id: step.tick_id,
            policy_version: 1,
            intent: eq_client_agent::AgentIntent::default(),
        };
        assert!(!rig.host.apply_reply(rig.now, stale, &mut rig.output));
        if step.agent_id == 1 {
            rig.ready(8);
            assert_eq!(rig.host.admission, Some(8));
        }
        rig.now += Duration::from_millis(75);
        let notice = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
        assert!(notice.is_terminal() && notice.prev_tick_fallback);
        assert!((notice.obs.self_state.pos[1] - 2.).abs() < 1e-4);
        assert_eq!(notice.tick_id, step.tick_id + 1);
        assert_eq!(notice.episode_id, step.episode_id);
        assert_eq!(notice.control_epoch, step.control_epoch);
        rig.host.send_failed(&notice);
        rig.now += Duration::from_millis(100);
        if step.agent_id == 1 {
            assert_eq!(
                rig.host.decide(rig.now, None, &mut rig.output),
                Some(notice)
            );
        } else {
            rig.host.disconnected(rig.now);
            rig.host.connected();
        }
        rig.now += Duration::from_millis(100);
        assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn motion_wakes_early_and_refuses_a_step_past_the_last_accepted_reply() {
    use eq_client_agent::{AgentIntent, LocomotionIntent};
    let (mut peers, rows) = ipc_peers();
    for (rig, step) in peers.iter_mut().zip(rows) {
        let intent = AgentIntent {
            locomotion: LocomotionIntent::Steer {
                forward: 1.,
                strafe: 0.,
                turn: 0.,
            },
            ..AgentIntent::default()
        };
        let reply = AgentActionReply {
            agent_id: step.agent_id,
            session_id: step.session_id,
            control_epoch: step.control_epoch,
            tick_id: step.tick_id,
            policy_version: 1,
            intent,
        };
        let accepted = rig.now + Duration::from_millis(15);
        assert!(rig.host.apply_reply(accepted, reply, &mut rig.output));
        let at = |ms| accepted + Duration::from_millis(ms);
        assert_eq!(rig.host.motion_wake(at(249), Some(at(299))), Some(at(280)));
        let (now, next) = if rig.host.slot == 1 {
            (at(250), Some(at(300)))
        } else {
            assert_eq!(rig.host.motion_wake(at(279), None), Some(at(280)));
            (at(280), None)
        };
        let agent = rig.host.controller.as_mut().unwrap();
        assert!(matches!(agent.motion(now), LocomotionIntent::Steer { .. }));
        assert_eq!(rig.host.motion_wake(now, next), None);
        assert_eq!(
            rig.host.controller.as_mut().unwrap().motion(now),
            &LocomotionIntent::Idle
        );
        assert_eq!(rig.host.motion_wake(now, None), None);
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn late_ipc_reply_is_reported_as_dropped_even_with_matching_ids() {
    let ([mut rig, _], rows) = ipc_peers();
    let step = &rows[0];
    let reply = AgentActionReply {
        agent_id: step.agent_id,
        session_id: step.session_id,
        control_epoch: step.control_epoch,
        tick_id: step.tick_id,
        policy_version: 1,
        intent: eq_client_agent::AgentIntent::default(),
    };
    assert!(
        !rig.host
            .apply_reply(rig.now + Duration::from_millis(81), reply, &mut rig.output)
    );
}

#[test]
fn run_report_follows_levels_and_death_until_an_outgoing_hit() {
    use eq_client_core::{
        ZoningAnswer,
        combat::{Damage, DamageOutcome},
        stamp::Admitted,
    };
    let mut rig = Rig::new(8, &[]);
    rig.ready(7);
    for event in [
        WorldEvent::Experience(320),
        WorldEvent::Level {
            current: 2,
            previous: 1,
            experience: 4,
        },
        WorldEvent::Experience(4),
        WorldEvent::Level {
            current: 1,
            previous: 2,
            experience: 100,
        },
        WorldEvent::Experience(105),
        WorldEvent::ZoningAnswer(Admitted {
            session_id: 7,
            event: ZoningAnswer::DeathBind,
        }),
    ] {
        rig.receive(ClientEvent::World(event));
    }
    rig.now += Duration::from_secs(3);
    rig.ready(8);
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![attack::spawn(
        42,
    )])));
    for (source_id, target_id, outcome) in [
        (42, 9, DamageOutcome::Hit(1)),
        (9, 42, DamageOutcome::Miss),
        (9, 42, DamageOutcome::Hit(8)),
    ] {
        rig.now += Duration::from_secs(1);
        rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
            source_id,
            target_id,
            kind: 4,
            spell_id: None,
            outcome,
            push: None,
        })));
    }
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
    rig.host.close(rig.now, &mut rig.output);
    let report = rig.output.scores.report();
    assert_eq!(report["duration_ms"], 6000);
    let slot = &report["slots"][0];
    assert_eq!(slot["kills"], 1);
    assert_eq!(slot["experience_rises"], 19);
    assert_eq!(slot["deaths"][0]["next_blow_ms"], 6000);
}

#[test]
fn run_report_counts_every_slot_once_in_a_wipe_and_leaves_missing_data_unknown() {
    use eq_client_core::{ZoningAnswer, stamp::Admitted};
    let mut output = Output::default();
    output.scores = crate::run::score::Scores::new(2);
    for id in [1, 2] {
        let mut rig = Rig::for_slot(id, args(&[]).clients(field).unwrap().remove(0).options, 4);
        std::mem::swap(&mut output, &mut rig.output);
        rig.ready(7);
        rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
            session_id: 7,
            event: ZoningAnswer::DeathBind,
        })));
        std::mem::swap(&mut output, &mut rig.output);
    }
    let report = output.scores.report();
    assert_eq!(report["wipes"], 1);
    for slot in report["slots"].as_array().unwrap() {
        assert!(slot["experience_rises"].is_null());
        assert!(slot["deaths"][0]["next_blow_ms"].is_null());
    }
}

#[test]
fn one_ipc_decision_is_bound_to_the_observed_session_and_consumed_once() {
    use eq_client_agent::{AgentIntent, PostureChoice};
    let (mut peers, rows) = ipc_peers();
    let step = &rows[1];
    let mut intent = AgentIntent::default();
    intent.combat.posture = Some(PostureChoice::Sit);
    let reply = AgentActionReply {
        agent_id: step.agent_id,
        session_id: step.session_id,
        control_epoch: step.control_epoch,
        tick_id: step.tick_id,
        policy_version: 1,
        intent,
    };
    for rig in &mut peers {
        for attempt in 0..2 {
            assert_eq!(
                rig.host
                    .apply_reply(rig.now, reply.clone(), &mut rig.output),
                rig.host.slot == step.agent_id && attempt == 0
            );
        }
    }
    for (index, rig) in peers.iter_mut().enumerate() {
        rig.host.close(rig.now, &mut rig.output);
        let scores = rig.output.scores.report();
        assert_eq!(scores["slots"][0]["decisions"], 1);
        assert_eq!(scores["slots"][0]["model_decisions"], index);
    }
    assert!(peers[0].sent.try_recv().is_err());
    let ClientCommand::Posture(sit) = peers[1].sent.try_recv().unwrap() else {
        panic!("expected one seated posture")
    };
    assert_eq!(sit.stamp.session_id, 7);
    assert!(matches!(
        sit.command,
        PostureCommand::Set {
            spawn_id: 9,
            posture: Posture::Sitting
        }
    ));
    assert!(peers[1].sent.try_recv().is_err());
}

#[test]
fn recording_alone_does_not_arm_a_controller() {
    let mut rig = Rig::new(
        2,
        &["--record-trajectories", "unused", "--eq-dir", "fixture"],
    );
    let dir = tempfile::tempdir().unwrap();
    rig.host.options.record_trajectories = Some(dir.path().join("solo.eqtraj"));
    rig.ready(7);
    rig.tick(0);
    assert!(rig.host.goal_bound);
    assert!(!rig.host.controller.as_ref().unwrap().armed());
    assert!(rig.sent.try_recv().is_err());
    rig.host.finish_actions(rig.now).unwrap();
}

#[test]
fn only_a_matching_logout_reply_confirms_a_single_camp() {
    for (status, success) in [
        (CampStatus::Camped, true),
        (CampStatus::ClosedWithoutReply, false),
        (CampStatus::Rejected("test".into()), false),
    ] {
        let mut rig = Rig::new(2, &[]);
        rig.ready(7);
        rig.tick(19);
        assert!(rig.sent.try_recv().is_err());
        rig.tick(20);
        check_camp(&rig.sent);
        rig.tick(21);
        assert!(rig.sent.try_recv().is_err());
        assert!(!rig.host.done());
        for event in [CampStatus::Preparing, CampStatus::LoggingOut, status] {
            rig.receive(ClientEvent::World(WorldEvent::Camp(event)));
        }
        assert!(rig.host.done());
        assert_eq!(rig.host.outcome().is_ok(), success);
    }
}

#[test]
fn missing_camp_capability_does_not_even_queue_the_sit() {
    for missing in [Capability::Camping, Capability::Posture] {
        let mut rig = Rig::new(2, &[]);
        let mut event = entered(7);
        if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut event {
            capabilities.retain(|c| *c != missing);
        }
        rig.receive(event);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        rig.tick(20);
        let reason = if missing == Capability::Camping {
            "camp command refused"
        } else {
            "sit command refused"
        };
        assert_eq!(rig.host.outcome(), Err(reason));
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn camp_retries_a_full_queue_only_before_sit_went_out() {
    for clear in [true, false] {
        let mut rig = Rig::new(2, &[]);
        rig.ready(7);
        rig.host
            .queue
            .sample(&rig.host.world, &rig.host.motion, rig.now);
        let stamp = rig.host.queue.peek(&rig.host.world).unwrap();
        for _ in 0..2 {
            let command = ClientCommand::Posture(stamp.on(PostureCommand::Set {
                spawn_id: 9,
                posture: Posture::Standing,
            }));
            rig.host.queue.deliver(&rig.host.world, command).unwrap();
        }
        rig.tick(20);
        assert!(!rig.host.done());
        if clear {
            assert_eq!(rig.sent.try_iter().count(), 2);
            rig.tick(21);
            check_camp(&rig.sent);
        } else {
            rig.tick(20 + SHUTDOWN_LIMIT.as_secs());
            assert_eq!(
                rig.host.outcome(),
                Err("sit queue still full at camp deadline")
            );
        }
    }
}

#[test]
fn a_partial_or_unconfirmed_camp_cannot_replay_or_stop_a_peer() {
    let mut first = Rig::new(1, &[]);
    let mut second = Rig::new(2, &[]);
    first.ready(7);
    second.ready(7);
    first.tick(20);
    assert!(matches!(
        first.sent.try_recv(),
        Ok(ClientCommand::Posture(_))
    ));
    assert_eq!(
        first.host.outcome(),
        Err("camp submission interrupted after sit")
    );
    first.tick(21);
    assert!(first.sent.try_recv().is_err());
    assert!(!second.host.done() && second.sent.try_recv().is_err());
    second.tick(20);
    check_camp(&second.sent);
    second.tick(80);
    assert!(second.host.done() && second.host.outcome().is_err());
}

#[test]
fn readmission_preserves_the_original_deadline_and_refuses_old_commands() {
    let mut rig = Rig::new(2, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    rig.ready(7);
    rig.tick(1);
    let stale = ClientCommand::Leave(Stamp::now(7).on(LeaveCommand::Camp));
    rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
    rig.now += Duration::from_secs(10);
    rig.ready(8);
    rig.tick(1);
    assert!(rig.host.queue.deliver(&rig.host.world, stale).is_err());
    assert!(rig.sent.try_recv().is_err());
    assert!(!rig.host.done());
    rig.tick(10);
    assert!(
        matches!(rig.sent.try_recv(),Ok(ClientCommand::Posture(request)) if request.stamp.session_id==8)
    );
    assert!(
        matches!(rig.sent.try_recv(),Ok(ClientCommand::Leave(request)) if request.stamp.session_id==8)
    );
}

#[test]
fn ipc_outage_arms_only_the_configured_camp_deadline() {
    let mut rig = Rig::new(
        2,
        &[
            "--policy",
            "ipc://127.0.0.1:5000",
            "--disconnect-camp-secs",
            "3",
            "--eq-dir",
            "fixture",
        ],
    );
    rig.ready(7);
    rig.tick(2);
    assert!(rig.sent.try_recv().is_err());
    rig.host.connected();
    rig.tick(4);
    assert!(rig.sent.try_recv().is_err());
    rig.host.disconnected(rig.now + Duration::from_secs(5));
    rig.tick(7);
    assert!(rig.sent.try_recv().is_err());
    rig.tick(8);
    check_camp(&rig.sent);
}

#[test]
fn pending_logins_wait_for_ready_or_failure_while_earlier_slots_keep_running() {
    let next = crate::run::next_login;
    for timeout in [true, false] {
        let mut launches = args(&["--sessions", "3"])
            .clients(|name| match name {
                "EQ_CHARACTER_3" => Some("Third".into()),
                "EQ_ACCOUNT_3" => Some("another".into()),
                "EQ_PASSWORD_3" => Some("unused".into()),
                _ => field(name),
            })
            .unwrap()
            .into_iter();
        let launch = next(&mut launches, None).unwrap();
        assert_eq!(launch.slot, 1);
        let mut first = Rig::for_slot(launch.slot, launch.options, 2);
        assert!(next(&mut launches, Some(&first.host)).is_none());
        first.receive(entered(7));
        assert!(next(&mut launches, Some(&first.host)).is_none());
        first.now += Duration::from_secs(12);
        first.receive(ClientEvent::Progress(ConnectionStage::Ready));

        let launch = next(&mut launches, Some(&first.host)).unwrap();
        assert_eq!(launch.slot, 2);
        let mut second = Rig::for_slot(launch.slot, launch.options, 2);
        second.receive(if timeout {
            entered(8)
        } else {
            ClientEvent::Progress(ConnectionStage::Ready)
        });
        assert!(next(&mut launches, Some(&second.host)).is_none());

        // The earlier slot's own clock and logout continue during login.
        first.tick(19);
        assert!(first.sent.try_recv().is_err());
        first.tick(20);
        check_camp(&first.sent);
        first.tick(21);
        assert!(first.sent.try_recv().is_err());
        first.now += Duration::from_secs(21);
        for event in [
            CampStatus::Preparing,
            CampStatus::LoggingOut,
            CampStatus::Camped,
        ] {
            first.receive(ClientEvent::World(WorldEvent::Camp(event)));
        }
        assert_eq!(first.host.outcome(), Ok(()));
        second.tick(119);
        assert!(next(&mut launches, Some(&second.host)).is_none());
        if timeout {
            second.tick(120);
            assert_eq!(second.host.outcome(), Err("world entry timed out"));
        } else {
            second.host.fail("worker ended");
        }
        assert!(second.sent.try_recv().is_err());

        let launch = next(&mut launches, Some(&second.host)).unwrap();
        assert_eq!(launch.slot, 3);
        let mut third = Rig::for_slot(launch.slot, launch.options, 2);
        third.tick(119);
        assert!(!third.host.done());
        third.now += Duration::from_secs(119);
        third.ready(7);
        assert!(third.host.login_finished());
        assert!(next(&mut launches, Some(&third.host)).is_none());
        third.tick(19);
        assert!(third.sent.try_recv().is_err());
        third.tick(20);
        check_camp(&third.sent);
    }
}

#[path = "host/camp_zone_tests.rs"]
mod camp_zone_tests;

pub(super) fn healer_with_guest() -> Host {
    let mut rig = Rig::new(8, &[]);
    rig.ready(7);
    add_wounded_guest(&mut rig);
    rig.host
}

fn add_wounded_guest(rig: &mut Rig) {
    rig.host.agents = vec!["Example".into()];
    rig.receive(ClientEvent::World(WorldEvent::Group(
        eq_client_core::group::GroupUpdate::Members {
            leader: "Example".into(),
            members: vec!["Guest".into()],
        },
    )));
    let mut guest = attack::spawn(42);
    guest.kind = eq_client_core::SpawnKind::Player;
    guest.name = "Guest".into();
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![guest])));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 49,
    }));
}

#[test]
fn run_report_counts_staggered_deaths_until_a_blow_and_never_reuses_one() {
    use eq_client_core::{
        ZoningAnswer,
        combat::{Damage, DamageOutcome},
        stamp::Admitted,
    };
    for recovered in [false, true] {
        let mut output = Output::default();
        output.scores = crate::run::score::Scores::new(3);
        let mut rigs = [1, 2, 3]
            .map(|id| Rig::for_slot(id, args(&[]).clients(field).unwrap().remove(0).options, 8));
        let start = rigs[2].now;
        for (i, slot) in [0, 1, 2, 2, 0, 1].into_iter().enumerate() {
            let rig = &mut rigs[slot];
            std::mem::swap(&mut output, &mut rig.output);
            rig.now = start + Duration::from_secs(10 * i as u64);
            if i < 3 {
                rig.host.duration = Duration::from_secs(90);
                rig.ready(7);
            }
            let session_id = rig.host.world.session_id().unwrap();
            rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
                session_id,
                event: ZoningAnswer::DeathBind,
            })));
            rig.now += Duration::from_secs(2);
            rig.ready(session_id + 1);
            if i == 0 && recovered {
                rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![attack::spawn(
                    42,
                )])));
                rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
                    source_id: 9,
                    target_id: 42,
                    kind: 4,
                    spell_id: None,
                    outcome: DamageOutcome::Hit(1),
                    push: None,
                })));
            }
            std::mem::swap(&mut output, &mut rig.output);
            let expected = if recovered {
                u64::from(i >= 4)
            } else {
                u64::from(i >= 2) + u64::from(i == 5)
            };
            assert_eq!(output.scores.report()["wipes"], expected, "death {i}");
        }
    }
}
