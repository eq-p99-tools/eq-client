mod assist_tests;
mod attack;
mod events_tests;
mod magic;
mod motion;
mod nearby;
mod party;
mod play;
mod social_tests;
mod target;
use super::{Host, config::Args};
use clap::Parser;
use eq_client_core::{
    CampStatus, ClientCommand, LeaveCommand, PlayerState, Posture, PostureCommand, WorldEvent,
    WorldPosition,
};
use eq_client_script::control::files::{self, Writer};
use eq_network::client::{ClientEvent, ConnectionStage, Wake};
use serde_json::{Value, json};
use std::{
    fs,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

#[test]
fn opt_in_needs_explicit_local_scope_and_an_operator_selected_character() {
    assert!(Args::try_parse_from(["test", "--script-control", "missing"]).is_err());
    let args =
        Args::try_parse_from(["test", "--local-test", "--script-control", "private"]).unwrap();
    assert!(args.eq_dir.is_none());
    for missing in [
        "EQ_AGENT_CONTROL",
        "EQ_PROTOCOL",
        "EQ_LOGIN_HOST",
        "EQ_LOGIN_PORT",
        "EQ_SERVER",
        "EQ_CHARACTER",
        "EQ_ACCOUNT",
        "EQ_PASSWORD",
    ] {
        assert!(
            args.client(|key| if key == missing {
                None
            } else {
                Some(
                    match key {
                        "EQ_PROTOCOL" => "eqemu",
                        "EQ_LOGIN_HOST" => "127.0.0.1",
                        _ => "1",
                    }
                    .to_owned(),
                )
            })
            .is_err()
        );
    }
    assert!(
        args.client(|key| match key {
            "EQ_AGENT_CONTROL" => Some("1".into()),
            "EQ_PROTOCOL" => Some("other".into()),
            _ => panic!("unexpected access to session details"),
        })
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

struct Rig {
    host: Host,
    root: tempfile::TempDir,
    files: Writer,
    sent: Receiver<ClientCommand>,
    now: Instant,
}

impl Rig {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("control");
        files::prepare(&path).unwrap();
        assert!(files::prepare(&path).is_err());
        let (tx, sent) = mpsc::sync_channel(8);
        let host = Host::new(Duration::from_secs(20), tx, Wake::new());
        Self {
            host,
            root,
            files: Writer::new(&path),
            sent,
            now: Instant::now(),
        }
    }

    fn read(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.path().join("control/status.json")).unwrap())
            .unwrap()
    }

    fn poll(&mut self) -> Value {
        self.host.exchange(&self.files, || self.now).unwrap();
        self.read()
    }

    fn request(&mut self, doc: &Value) -> Value {
        fs::write(
            self.root.path().join("control/request.json"),
            doc.to_string(),
        )
        .unwrap();
        self.poll();
        self.poll()
    }

    fn ready(&mut self) -> Value {
        self.host.receive(entered(7), self.now);
        assert!(self.poll()["agent"].is_null());
        self.host
            .receive(ClientEvent::Progress(ConnectionStage::Ready), self.now);
        self.poll()
    }

    fn event(&mut self, camp: CampStatus) {
        self.host
            .receive(ClientEvent::World(WorldEvent::Camp(camp)), self.now);
    }
}

fn camp(status: &Value, id: u64) -> Value {
    json!({"version":1, "op":"act","id":id, "instance":status["instance"],
           "observed_revision":status["revision"], "expected_world":status["world"],
           "action":{"kind":"camp"}})
}

fn check_camp(sent: &Receiver<ClientCommand>) {
    let ClientCommand::Posture(sit) = sent.try_recv().unwrap() else {
        panic!("missing sit");
    };
    assert_eq!(sit.stamp.session_id, 7);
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

#[test]
fn admission_exposes_state_then_one_camp_awaits_the_actual_logout_reply() {
    let mut rig = Rig::new();
    assert_eq!(rig.poll()["session"]["phase"], "login");
    let start = rig.ready();
    assert_eq!(start["world"], json!({"admission_id":7,"zone":"qeytoqrg"}));
    assert_eq!(
        start["agent"]["player"]["position"],
        json!({"x":0.0,"y":0.0,"z":0.0})
    );
    assert_eq!(start["agent"]["player_active"], false);
    assert_eq!(start["session"]["capabilities"], json!(["camp"]));
    let request = camp(&start, 1);
    let pending = rig.request(&request);
    assert_eq!(pending["session"]["phase"], "camping");
    assert_eq!(pending["last_request"]["outcome"], "accepted");
    assert_eq!(pending["run"]["expected_world"], start["world"]);
    check_camp(&rig.sent);
    rig.event(CampStatus::Preparing);
    rig.event(CampStatus::LoggingOut);
    assert_eq!(rig.request(&request)["run"]["phase"], "running");
    assert!(rig.sent.try_recv().is_err());
    assert!(rig.host.finished().is_err());
    rig.event(CampStatus::Camped);
    assert!(rig.host.finished().is_ok());
    rig.host.close(&rig.files).unwrap();
    let closed = rig.read();
    assert_eq!(closed["client_state"], "closed");
    assert_eq!(closed["run"]["phase"], "completed");
    assert_eq!(
        closed["session"]["camp"],
        json!({"admission_id":7, "destination":"desktop", "evidence":"logout_reply"})
    );
    assert!(closed["agent"].is_null());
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

#[test]
fn stale_foreign_and_gui_requests_do_not_control_the_session() {
    let mut rig = Rig::new();
    let start = rig.ready();
    let mut wrong = camp(&start, 1);
    wrong["instance"] = json!("other");
    assert_eq!(rig.request(&wrong)["last_processed_id"], 0);
    let mut stale = camp(&start, 1);
    stale["expected_world"]["admission_id"] = json!(6);
    assert_eq!(rig.request(&stale)["last_request"]["code"], "world_changed");
    let gui = json!({"version":1,"id":2,"instance":start["instance"],
        "op":"start","source":"open inventory"});
    assert_eq!(
        rig.request(&gui)["last_request"]["code"],
        "unsupported_headless_operation"
    );
    let mut unsupported = camp(&start, 3);
    unsupported["action"] = json!({"kind":"face","heading":0});
    assert_eq!(
        rig.request(&unsupported)["last_request"]["code"],
        "unsupported_headless_action"
    );
    rig.now += Duration::from_secs(3);
    assert_eq!(
        rig.request(&camp(&start, 4))["last_request"]["code"],
        "observation_expired"
    );
    rig.host.receive(entered(8), rig.now);
    assert!(rig.poll()["world"].is_null());
    assert!(rig.host.tick(rig.now).unwrap().is_err());
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_local_close_refusal_or_missing_reply_cannot_confirm_logout() {
    for (event, evidence) in [
        (
            CampStatus::ClosedWithoutReply,
            json!("local_deadline_without_reply"),
        ),
        (
            CampStatus::ServerClosedWithoutReply,
            json!("server_closed_without_reply"),
        ),
        (CampStatus::Rejected("private text".into()), Value::Null),
    ] {
        let mut rig = Rig::new();
        let start = rig.ready();
        rig.request(&camp(&start, 1));
        check_camp(&rig.sent);
        rig.event(event);
        assert!(rig.host.finished().is_err());
        rig.host.close(&rig.files).unwrap();
        let closed = rig.read();
        assert_eq!(closed["session"]["camp"]["evidence"], evidence);
        assert_eq!(closed["run"]["phase"], "failed");
        assert!(!closed.to_string().contains("private text"));
    }
}

#[test]
fn finite_session_requests_one_normal_camp_then_fails_without_a_reply() {
    let mut rig = Rig::new();
    rig.ready();
    assert!(rig.host.tick(rig.now + Duration::from_secs(19)).is_none());
    assert!(rig.sent.try_recv().is_err());
    assert!(rig.host.tick(rig.now + Duration::from_secs(20)).is_none());
    check_camp(&rig.sent);
    assert!(
        rig.host
            .tick(rig.now + Duration::from_secs(80))
            .unwrap()
            .is_err()
    );
    assert!(rig.sent.try_recv().is_err());
    assert!(rig.poll()["session"]["camp"].is_null());
}
#[test]
fn missing_camp_capability_does_not_even_queue_the_sit() {
    use eq_client_core::Capability;
    for missing in [Capability::Camping, Capability::Posture] {
        let mut rig = Rig::new();
        let mut event = entered(7);
        if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut event {
            capabilities.retain(|c| *c != missing);
        }
        rig.host.receive(event, rig.now);
        rig.host
            .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
        let start = rig.poll();
        assert_eq!(start["session"]["capabilities"], json!([]));
        assert_eq!(
            rig.request(&camp(&start, 1))["last_request"]["code"],
            "command_unavailable"
        );
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn complete_explicit_environment_can_construct_a_client_without_logging_in() {
    let args =
        Args::try_parse_from(["test", "--local-test", "--script-control", "private"]).unwrap();
    let read = |name: &str| {
        Some(
            match name {
                "EQ_PROTOCOL" => "eqemu",
                "EQ_AGENT_CONTROL" => "1",
                "EQ_LOGIN_HOST" => "127.0.0.1",
                "EQ_LOGIN_PORT" => "5998",
                "EQ_SERVER" => "Test",
                "EQ_CHARACTER" => "Tester",
                "EQ_ACCOUNT" => "example",
                "EQ_PASSWORD" => "unused",
                _ => return None,
            }
            .to_owned(),
        )
    };
    assert!(args.client(read).is_ok());
}

#[test]
fn a_closed_command_channel_does_not_leave_an_accepted_camp_run() {
    let mut rig = Rig::new();
    let start = rig.ready();
    let (_, unused) = mpsc::sync_channel(1);
    rig.sent = unused;
    let result = rig.request(&camp(&start, 1));
    assert_eq!(result["last_request"]["outcome"], "rejected");
    assert_eq!(result["run"], Value::Null);
    assert_eq!(result["session"]["phase"], "disconnected");
    assert!(rig.host.finished().is_err());
}

#[test]
fn a_slow_file_exchange_cannot_keep_an_old_request_fresh() {
    let mut rig = Rig::new();
    let start = rig.ready();
    let request = camp(&start, 1);
    fs::write(
        rig.root.path().join("control/request.json"),
        request.to_string(),
    )
    .unwrap();
    let now = rig.now;
    let mut clock = [now, now + Duration::from_secs(3)].into_iter();
    rig.host
        .exchange(&rig.files, || clock.next().unwrap())
        .unwrap();
    rig.now += Duration::from_secs(3);
    assert_eq!(rig.poll()["last_request"]["code"], "observation_expired");
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn worker_exit_exposes_only_the_evidence_for_the_departing_session() {
    for confirmed in [false, true] {
        let mut rig = Rig::new();
        let start = rig.ready();
        rig.request(&camp(&start, 1));
        check_camp(&rig.sent);
        let (sender, events) = mpsc::sync_channel(1);
        if confirmed {
            sender
                .send(ClientEvent::World(WorldEvent::Camp(CampStatus::Camped)))
                .unwrap();
        }
        drop(sender);
        let outcome = super::drive(&mut rig.host, &rig.files, &events);
        assert_eq!(outcome.is_ok(), confirmed);
        rig.host.close(&rig.files).unwrap();
        let final_status = rig.read();
        assert_eq!(final_status["session"]["phase"], "disconnected");
        assert_eq!(final_status["session"]["capabilities"], json!([]));
        assert_eq!(
            final_status["run"]["phase"],
            if confirmed { "completed" } else { "failed" }
        );
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn saying_uses_only_this_admission_and_never_replays_an_old_request() {
    use eq_client_core::{Capability, OutboundChat};
    use eq_network_game::chat::ChatCommand;
    let mut rig = Rig::new();
    let mut entry = entered(7);
    if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut entry {
        capabilities.push(Capability::Talking);
    }
    rig.host.receive(entry, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    let start = rig.poll();
    let mut doc = camp(&start, 1);
    doc["action"] = json!({"kind":"say","text":"Hail, traveler!"});
    let reply = rig.request(&doc);
    assert_eq!(reply["last_request"]["outcome"], "accepted");
    assert_eq!(reply["run"]["phase"], "completed");
    assert_eq!(reply["run"]["evidence"], "local_queue");
    assert!(!reply.to_string().contains("Hail, traveler!"));
    let ClientCommand::Chat(message) = rig.sent.try_recv().unwrap() else {
        panic!("expected chat")
    };
    assert_eq!(message.stamp.session_id, 7);
    assert!(
        matches!(message.command,ChatCommand::InAdmission { message:OutboundChat::Say(ref text),..} if text=="Hail, traveler!")
    );
    rig.request(&doc);
    doc["id"] = json!(2);
    doc["expected_world"]["admission_id"] = json!(8);
    assert_eq!(rig.request(&doc)["last_request"]["code"], "world_changed");
    assert!(rig.sent.try_recv().is_err());
    let mut other = Rig::new();
    let mut unavailable = camp(&other.ready(), 1);
    unavailable["action"] = doc["action"].clone();
    assert_eq!(
        other.request(&unavailable)["last_request"]["code"],
        "command_unavailable"
    );
    assert!(other.sent.try_recv().is_err());
}

#[test]
fn read_only_pack_status_waits_for_received_contents_and_hides_stale_slots() {
    use eq_client_core::inventory::InventoryUpdate;
    let mut rig = Rig::new();
    let before = rig.ready();
    let unknown = &before["agent"]["inventory"];
    assert_eq!(unknown["admission_id"], 7);
    assert_eq!(unknown["received"], false);
    assert!(unknown["contents"].is_null());
    assert_eq!(unknown["inventory_capability"], false);
    rig.host.receive(
        ClientEvent::World(WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![]))),
        rig.now,
    );
    let reported = rig.poll();
    let inventory = &reported["agent"]["inventory"];
    assert_eq!(inventory["received"], true);
    assert_eq!(inventory["predicted"], false);
    assert_eq!(inventory["moves_pending"], false);
    assert_eq!(inventory["contents"]["packs"].as_array().unwrap().len(), 8);
    assert_eq!(inventory["contents"]["cursor_item"], false);
    assert_eq!(inventory["cursor_coins"], Value::Null);
    assert!(reported.to_string().len() + 16 * 1024 < files::MAX_STATUS_BYTES);
    rig.host.receive(
        ClientEvent::World(WorldEvent::Inventory(InventoryUpdate::Invalidated)),
        rig.now,
    );
    let stale = rig.poll();
    assert_eq!(stale["agent"]["inventory"]["stale"], true);
    assert!(stale["agent"]["inventory"]["contents"].is_null());
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn zone_load_is_explicit_and_does_not_survive_the_connection() {
    let mut bare = Rig::new();
    assert_eq!(bare.ready()["session"]["zone"]["state"], "disabled");
    let mut rig = Rig::new();
    rig.host.enable_zone(rig.root.path().to_owned());
    assert_eq!(rig.poll()["session"]["zone"]["state"], "waiting");
    rig.host.receive(entered(7), rig.now);
    assert_eq!(rig.poll()["session"]["zone"]["state"], "waiting");
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    assert_eq!(rig.poll()["session"]["zone"]["state"], "loading");
    rig.host.receive(entered(8), rig.now);
    rig.host.close(&rig.files).unwrap();
    let last = rig.read();
    assert_eq!(last["session"]["phase"], "disconnected");
    assert_eq!(last["session"]["zone"]["state"], "disabled");
    assert_eq!(last["session"]["capabilities"], json!([]));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn movement_needs_opt_in_and_cannot_fall_back_to_an_unprepared_zone() {
    let args = [
        "client",
        "--local-test",
        "--script-control",
        "private",
        "--allow-movement",
    ];
    assert!(Args::try_parse_from(args).is_err());
    let mut rig = Rig::new();
    let start = rig.ready();
    assert_eq!(start["session"]["movement"]["state"], "disabled");
    let mut request = camp(&start, 1);
    request["action"] = json!({"kind":"move","direction":"forward","duration_ms":300});
    let result = rig.request(&request);
    assert_eq!(result["last_request"]["outcome"], "rejected");
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_partial_camp_is_uncertain_and_never_replays_the_sit() {
    let mut rig = Rig::new();
    let (tx, rx) = mpsc::sync_channel(1);
    rig.host = Host::new(Duration::from_secs(20), tx, Wake::new());
    let doc = camp(&rig.ready(), 1);
    let result = rig.request(&doc);
    assert_eq!(result["run"]["evidence"], "partial_submission");
    assert_eq!(result["run"]["uncertain"], true);
    assert_eq!(result["run"]["phase"], "failed");
    assert_eq!(result["last_request"]["run_id"], 1);
    assert!(matches!(rx.try_recv(), Ok(ClientCommand::Posture(_))));
    rig.request(&doc);
    assert!(rx.try_recv().is_err());
    assert!(rig.host.finished().is_err());
}
