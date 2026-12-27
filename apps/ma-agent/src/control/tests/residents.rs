//! Private directories and typed receipts. No client process, account or real clock.
use super::{Client, Control, TempDir, json, tempdir};
use crate::{Mode, Options, control::Tick};
use clap::Parser;
use ma_agent::policy::population::{Phase, Population};
use std::{cell::Cell, fs, io, path::PathBuf, time::Duration};

struct Hosts {
    root: TempDir,
    clients: Vec<Client>,
}

impl Hosts {
    fn new(count: usize) -> Self {
        let clients = (0..count)
            .map(|i| {
                let mut client = Client::new();
                client.status["instance"] = json!(format!("test{i}"));
                let agent = &mut client.status["agent"];
                agent["player_active"] = json!(false);
                agent["player_input_revision"] = json!(0);
                agent["player"]["hp_percent"] = json!(99);
                client.publish();
                client
            })
            .collect();
        Self {
            root: tempdir().unwrap(),
            clients,
        }
    }

    fn registry(&self) -> PathBuf {
        self.root.path().join("population")
    }

    fn args(&self, quota: u16) -> Vec<String> {
        let mut args = vec![
            "ma-agent".into(),
            "residents".into(),
            "--private-registry".into(),
            self.registry().display().to_string(),
            "--seconds".into(),
            "12".into(),
            "--quota".into(),
            quota.to_string(),
        ];
        for (index, client) in self.clients.iter().enumerate() {
            args.extend([
                "--resident".into(),
                format!("{}:scout:{}", index + 2, client.root.path().display()),
            ]);
        }
        args
    }

    fn drive(
        &mut self,
        args: Vec<String>,
        mut poll: impl FnMut(usize, &mut Client, Duration),
    ) -> io::Result<()> {
        let Some(Mode::Residents(options)) = Options::try_parse_from(args).unwrap().command else {
            panic!("no mode")
        };
        let elapsed = Cell::new(Duration::ZERO);
        options.drive(
            Duration::ZERO,
            &mut Tick {
                now: &|| elapsed.get(),
                pause: &mut |delay| {
                    elapsed.set(elapsed.get() + delay);
                    assert!(elapsed.get() < Duration::from_secs(24));
                    for (i, client) in self.clients.iter_mut().enumerate() {
                        poll(i, client, elapsed.get());
                        client.publish();
                    }
                    true
                },
            },
        )
    }
}

fn pulse(client: &mut Client) {
    client.status["revision"] = json!(client.status["revision"].as_u64().unwrap() + 1);
    if client.status["run"]["phase"] == "running" {
        client.status["run"]["phase"] = json!("completed");
    }
    client.respond();
}

#[test]
fn six_private_clients_get_one_paced_turn_each_and_every_receipt_settles() {
    let mut hosts = Hosts::new(6);
    let mut order = Vec::new();
    hosts
        .drive(hosts.args(1), |i, c, now| {
            let last = c.status["last_processed_id"].clone();
            pulse(c);
            if c.status["last_processed_id"] != last {
                order.push((i, now));
                assert_eq!(c.request()["action"]["kind"], "face");
                assert_eq!(c.request()["expected_world"], c.status["world"]);
            }
        })
        .unwrap();
    assert_eq!(order.len(), 6);
    assert!(
        order
            .windows(2)
            .all(|p| p[1].1.saturating_sub(p[0].1) >= Duration::from_secs(1)),
        "{order:?}"
    );
    let loaded = Population::open(&hosts.registry()).unwrap();
    for (i, c) in hosts.clients.iter().enumerate() {
        assert_eq!(c.request()["id"], 9);
        assert_eq!(c.status["run"]["phase"], "completed");
        let status = loaded.status(i as u64 + 2).unwrap();
        assert_eq!(status.phase, Phase::Offline);
        assert_eq!(status.actions, 1);
        assert!(status.pending.is_none());
        assert!(!status.paused);
    }
}

#[test]
fn lost_receipt_survives_reopen_and_does_not_block_healthy_neighbours() {
    let mut hosts = Hosts::new(2);
    let args = hosts.args(1);
    let mut seen = false;
    assert!(
        hosts
            .drive(args.clone(), |i, c, _| {
                if i == 1 && c.inbox().exists() {
                    seen = true;
                    return;
                }
                pulse(c);
            })
            .is_err()
    );
    assert!(seen);
    let loaded = Population::open(&hosts.registry()).unwrap();
    let pending = loaded.status(3).unwrap();
    assert_eq!(pending.phase, Phase::Interrupted);
    assert!(pending.paused && pending.pending.is_some());
    assert_eq!(pending.actions, 1);
    assert_eq!(loaded.status(2).unwrap().phase, Phase::Offline);
    assert_eq!(hosts.clients[0].status["run"]["phase"], "completed");
    drop(loaded);
    // The operator can resume pauses, but cannot convert an unresolved turn into permission.
    let mut restart = args;
    restart.push("--resume-paused".into());
    assert!(hosts.drive(restart, |_, c, _| pulse(c)).is_err());
    for client in &hosts.clients {
        assert_eq!(client.request()["id"], 9);
    }
    let loaded = Population::open(&hosts.registry()).unwrap();
    assert_eq!(loaded.status(3).unwrap().pending, pending.pending);
}

#[test]
fn changed_input_or_busy_host_at_final_heartbeat_cannot_receive_a_turn() {
    for case in [
        "active", "released", "busy", "world", "health", "stop", "stale",
    ] {
        let mut hosts = Hosts::new(1);
        let stop = hosts.registry().join("STOP");
        let mut count = 0;
        let result = hosts.drive(hosts.args(2), |_, c, _| {
            count += 1;
            if case == "stale" {
                return;
            }
            pulse(c);
            if count == 2 {
                let agent = &mut c.status["agent"];
                match case {
                    "active" => agent["player_active"] = json!(true),
                    "released" => agent["player_input_revision"] = json!(1),
                    "health" => agent["player"]["hp_percent"] = json!(1),
                    "world" => agent["connection_revision"] = json!(3),
                    "busy" => c.status["run"] = json!({"id":7,"origin":"script","phase":"running"}),
                    "stop" => fs::write(&stop, []).unwrap(),
                    _ => unreachable!(),
                }
            }
        });
        assert!(!hosts.clients[0].inbox().exists(), "{case}");
        let status = Population::open(&hosts.registry())
            .unwrap()
            .status(2)
            .unwrap();
        assert_eq!(status.actions, u16::from(case != "stale"), "{case}");
        assert_eq!(status.phase, Phase::Offline, "{case}");
        assert_eq!(status.paused, case != "stop", "{case}");
        assert!(status.pending.is_none(), "{case}");
        assert_eq!(
            result.is_ok(),
            matches!(case, "active" | "released" | "stop"),
            "{case}"
        );
    }
}

#[test]
fn competing_private_writers_are_excluded_and_aliases_reject_the_roster() {
    let mut hosts = Hosts::new(2);
    let mut aliases = hosts.args(2);
    *aliases.last_mut().unwrap() = format!("3:scout:{}/.", hosts.clients[0].root.path().display());
    assert!(
        hosts
            .drive(aliases, |_, _, _| panic!("duplicate dispatch"))
            .is_err()
    );
    assert!(!hosts.registry().exists());
    let _lock = Control::attach(hosts.clients[0].root.path()).unwrap();
    assert!(hosts.drive(hosts.args(1), |_, c, _| pulse(c)).is_err());
    assert!(!hosts.clients[0].inbox().exists());
    assert_eq!(hosts.clients[1].request()["id"], 9);
    assert!(
        hosts
            .drive(hosts.args(2), |_, _, _| panic!("roster changed"))
            .is_err()
    );
    let mut too_many = Hosts::new(7);
    assert!(
        too_many
            .drive(too_many.args(1), |_, _, _| panic!("too many"))
            .is_err()
    );
}

#[test]
fn a_tap_between_turns_latches_pause_for_only_that_client() {
    let mut hosts = Hosts::new(2);
    hosts
        .drive(hosts.args(2), |i, c, _| {
            pulse(c);
            if i == 1 && c.status["run"]["phase"] == "completed" {
                c.status["agent"]["player_input_revision"] = json!(1);
            }
        })
        .unwrap();
    let loaded = Population::open(&hosts.registry()).unwrap();
    assert!(loaded.status(3).unwrap().paused);
    assert_eq!(loaded.status(3).unwrap().actions, 1);
    assert!(!loaded.status(2).unwrap().paused);
    assert_eq!(loaded.status(2).unwrap().actions, 2);
    assert_eq!(hosts.clients[1].request()["id"], 9);
    assert_eq!(hosts.clients[0].request()["id"], 10);
}

#[test]
fn a_completed_daily_visit_never_reclaims_the_directory_on_restart() {
    let mut hosts = Hosts::new(1);
    hosts.drive(hosts.args(1), |_, c, _| pulse(c)).unwrap();
    let _manual = Control::attach(hosts.clients[0].root.path()).unwrap();
    hosts
        .drive(hosts.args(1), |_, _, _| panic!("same-day poll"))
        .unwrap();
    assert_eq!(hosts.clients[0].request()["id"], 9);
    let loaded = Population::open(&hosts.registry()).unwrap();
    assert!(!loaded.status(2).unwrap().paused);
}
