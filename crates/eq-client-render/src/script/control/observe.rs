//! The graphical host also needs an active script admission. Nearby spawns
//! are candidates. Scene clicks still check the actor, view and hit at input time.
use crate::online::OnlineState;
use serde_json::Value;

pub(super) fn snapshot_with_actors(online: &OnlineState, actors: &mut Vec<(u16, u64)>) -> Value {
    if online.script_world().is_none() {
        actors.clear();
        return Value::Null;
    }
    eq_client_script::control::observe::snapshot(online.world(), online.connection_revision, actors)
}

#[cfg(test)]
fn snapshot(online: &OnlineState) -> Value {
    snapshot_with_actors(online, &mut Vec::new())
}

#[cfg(test)]
mod tests {
    use super::{OnlineState, snapshot};
    use crate::online::testing as session;
    use eq_client_core::WorldPosition;
    use eq_client_core::{
        WorldEvent,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
    };
    use serde_json::json;

    #[test]
    fn observation_requires_admission_and_ignores_placeholder_health() {
        let mut online = OnlineState::new(true);
        assert!(snapshot(&online).is_null());
        let mut player = session::player(7);
        player.hp_percent = Some(1);
        player.position.heading = 256.0;
        session::admit(&mut online, 1, player);
        assert_eq!(
            snapshot(&online),
            json!({
                "version": 1,
                "connection_revision": online.connection_revision,
                "player": {
                    "position": {"x": 0.0, "y": 0.0, "z": 0.0},
                    "heading": 256.0,
                    "hp_percent": null
                },
                "target": null,
                "group": null,
                "perception": {
                    "admission_id":1, "mana":0, "endurance":0,
                    "group_hp_percent":[], "selection_revision":null,
                    "buffs":null, "buffs_truncated":false,
                    "ground":[], "ground_truncated":false
                },
                "inventory":{
                    "admission_id":1, "worker_revision":online.world().worker_inventory().revision(),
                    "inventory_capability":true, "moves_pending":false,
                    "received":false,"stale":false,"predicted":false,
                    "correction_pending":false,"bandage_stock_pending":false,
                    "ground_drop_projected":false,"cursor_coins":null,"contents":null
                },
                "group_invitation": null,
                "nearby": [],
                "nearby_more": [],
                "nearby_truncated": false
            })
        );
        session::news(
            &mut online,
            [WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 84,
            }],
        );
        assert_eq!(snapshot(&online)["player"]["hp_percent"], 84);
        session::connect(&mut online, false);
        assert!(snapshot(&online).is_null());
    }

    #[test]
    fn nearby_omits_hidden_actors_and_self_before_taking_twelve_by_distance_then_id() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let mut invisible = session::pet(8, 99);
        invisible.invisible = true;
        let mut controller = session::pet(9, 99);
        controller.body_type = Some(65);
        let mut actors = vec![session::pet(7, 99), invisible, controller];
        for id in 10..24 {
            let mut actor = session::pet(id, 99);
            actor.position.x = f32::from((25 - id) / 2);
            actors.push(actor);
        }
        session::spawns(&mut online, actors);
        let status = snapshot(&online);
        let ids: Vec<_> = status["nearby"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| candidate["spawn_id"].as_u64().unwrap())
            .collect();
        assert_eq!(ids, [22, 23, 20, 21, 18, 19, 16, 17, 14, 15, 12, 13]);
        assert_eq!(status["nearby_more"].as_array().unwrap().len(), 2);
        assert_eq!(status["nearby_more"][0]["spawn_id"], 10);
        assert_eq!(status["nearby_more"][1]["spawn_id"], 11);
        assert_eq!(status["nearby_truncated"], false);
    }

    #[test]
    fn target_and_candidate_share_a_click_revision_until_replacement() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let mut npc = session::pet(42, 99);
        npc.pet_owner = None;
        npc.name = "#a_hill_giant000".into();
        npc.position.x = 3.0;
        npc.position.z = 4.0;
        session::spawn_entry(&mut online, 42, npc);
        session::news(
            &mut online,
            [
                WorldEvent::TargetAnswer(Admitted {
                    session_id: 1,
                    event: TargetAnswer::Changed {
                        request_id: 0,
                        state: TargetState {
                            revision: 901,
                            spawn_id: Some(42),
                            available: true,
                        },
                    },
                }),
                WorldEvent::HealthPercent {
                    spawn_id: 42,
                    percent: 30,
                },
            ],
        );
        let revision = online.world().spawn(42).unwrap().revision;
        let status = snapshot(&online);
        assert_eq!(status["perception"]["selection_revision"], 901);
        assert_eq!(
            status["nearby"],
            json!([{
                "spawn_id": 42, "revision": revision, "name": "a hill giant",
                "kind": "npc", "distance": 5.0,
                "position": {"x": 3.0, "y": 0.0, "z": 4.0}
            }])
        );
        assert_eq!(
            status["target"],
            json!({"spawn_id": 42, "revision": revision, "hp_percent": 30})
        );
        session::news(
            &mut online,
            [WorldEvent::Position {
                spawn_id: 42,
                position: WorldPosition {
                    x: 8.0,
                    ..WorldPosition::default()
                },
                velocity: [0.0; 3],
                forward: 0.0,
                turn: 0.0,
            }],
        );
        let moved = snapshot(&online);
        assert_eq!(moved["nearby"][0]["distance"], 8.0);
        assert_eq!(moved["nearby"][0]["revision"], revision);
        assert_eq!(moved["target"], status["target"]);
        session::spawns(&mut online, vec![session::pet(42, 99)]);
        let replaced = snapshot(&online);
        assert_ne!(replaced["nearby"][0]["revision"], revision);
        assert!(replaced["target"].is_null());
        assert!(replaced["perception"]["selection_revision"].is_null());
    }

    #[test]
    fn group_health_needs_a_report_for_one_current_member() {
        use eq_client_core::{SpawnKind, group::GroupUpdate};
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let hp = |state: &OnlineState| snapshot(state)["perception"]["group_hp_percent"].clone();
        session::news(
            &mut online,
            [WorldEvent::Group(GroupUpdate::Members {
                leader: String::new(),
                members: vec!["Example".into(), "Ivy".into(), "Rin".into()],
            })],
        );
        assert_eq!(hp(&online), json!([null, null]));
        let member = |id| {
            let mut actor = session::pet(id, 99);
            actor.kind = SpawnKind::Player;
            actor.pet_owner = None;
            actor.name = "Rin".into();
            actor.hp_percent = Some(1);
            actor
        };
        session::spawns(&mut online, vec![member(5)]);
        assert_eq!(hp(&online), json!([null, null]));
        session::news(
            &mut online,
            [WorldEvent::HealthPercent {
                spawn_id: 5,
                percent: 1,
            }],
        );
        assert_eq!(hp(&online), json!([null, 1]));
        session::spawns(&mut online, vec![member(6)]);
        assert_eq!(hp(&online), json!([null, null]));
        session::news(&mut online, [WorldEvent::Despawn(6)]);
        assert_eq!(hp(&online), json!([null, 1]));
        session::spawns(&mut online, vec![member(5)]);
        assert_eq!(hp(&online), json!([null, null]));
        session::news(
            &mut online,
            [WorldEvent::HealthPercent {
                spawn_id: 5,
                percent: 30,
            }],
        );
        assert_eq!(hp(&online), json!([null, 30]));
        session::news(&mut online, [WorldEvent::Despawn(5)]);
        assert_eq!(hp(&online), json!([null, null]));
    }

    #[test]
    fn received_slots_and_resources_survive_projection_without_a_duration_guess() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let buff = eq_client_core::Buff {
            spell_id: 42,
            caster_level: 1,
            effect_type: 2,
            bard_modifier: 10,
            duration_ticks: 100,
            counters: 0,
            caster_id: 7,
        };
        session::news(
            &mut online,
            [
                WorldEvent::Resources {
                    mana: 25,
                    endurance: 80,
                },
                WorldEvent::BuffSnapshot(vec![None, Some(buff.clone())]),
            ],
        );
        let view = snapshot(&online);
        let facts = &view["perception"];
        assert_eq!(facts["mana"], 25);
        assert_eq!(facts["endurance"], 80);
        assert_eq!(facts["buffs"], json!([{"slot":1, "spell_id":42}]));
        session::news(
            &mut online,
            [WorldEvent::BuffSnapshot(vec![Some(buff); 33])],
        );
        let view = snapshot(&online);
        let facts = &view["perception"];
        assert_eq!(facts["buffs"].as_array().unwrap().len(), 32);
        assert_eq!(facts["buffs_truncated"], true);
        session::news(&mut online, [WorldEvent::BuffSnapshot(Vec::new())]);
        let view = snapshot(&online);
        assert_eq!(view["perception"]["buffs"], json!([]));
        assert_eq!(view["perception"]["buffs_truncated"], false);
    }

    #[test]
    fn nearby_ground_items_expire_on_replacement_even_at_the_same_position() {
        use eq_client_core::ground::{GroundObject, ObjectUpdate, Objects};
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let item = |drop_id, x, model: &str| {
            WorldEvent::Objects(ObjectUpdate::Spawn(GroundObject {
                drop_id,
                model: model.into(),
                position: WorldPosition {
                    x,
                    ..WorldPosition::default()
                },
                object_type: 0,
            }))
        };
        let ground = |state: &OnlineState| snapshot(state)["perception"]["ground"].clone();
        session::news(
            &mut online,
            [
                item(3, 1.0, "STATUE"),
                item(4, Objects::USE_DISTANCE + 1.0, "IT63_ACTORDEF"),
                item(8, 2.0, "IT63_ACTORDEF"),
                item(7, 2.0, "IT63_ACTORDEF"),
            ],
        );
        let before = ground(&online);
        assert_eq!(before.as_array().unwrap().len(), 2);
        assert_eq!(before[0]["drop_id"], 7);
        assert_eq!(before[1]["drop_id"], 8);
        session::news(
            &mut online,
            [WorldEvent::Objects(ObjectUpdate::Remove {
                drop_id: 7,
                taken_by: None,
            })],
        );
        assert_eq!(ground(&online), json!([before[1]]));
        session::news(&mut online, [item(7, 2.0, "IT63_ACTORDEF")]);
        let after = ground(&online);
        assert_ne!(after[0]["revision"], before[0]["revision"]);
        assert_eq!(after[1], before[1]);
        session::news(
            &mut online,
            (10..=21).map(|id| item(id, 1.0, "IT63_ACTORDEF")),
        );
        let view = snapshot(&online);
        let facts = &view["perception"];
        assert_eq!(facts["ground"].as_array().unwrap().len(), 12);
        assert_eq!(facts["ground"][11]["drop_id"], 21);
        assert_eq!(facts["ground_truncated"], true);
        let projection = eq_client_script::control::observe::Perception::read(facts, 1, 0).unwrap();
        assert_eq!(&projection.json(), facts);
    }

    #[test]
    fn a_group_observation_uses_the_roster_even_without_nearby_spawns() {
        use eq_client_core::group::GroupUpdate;
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let mut update = |event| {
            session::news(&mut online, [WorldEvent::Group(event)]);
            let result = snapshot(&online);
            assert_eq!(result["nearby"], json!([]));
            result["group"].clone()
        };
        assert!(
            update(GroupUpdate::Inviting {
                player: "Rin".into()
            })
            .is_null()
        );
        let roster = update(GroupUpdate::Members {
            leader: String::new(),
            members: vec!["Example".into(), "Rin".into(), "rin".into(), "Ivy".into()],
        });
        assert_eq!(
            roster,
            json!({"members":["Rin","Ivy"], "truncated":false, "leader":null})
        );
        let own = update(GroupUpdate::Leader {
            name: "EXAMPLE".into(),
        });
        assert_eq!(own["leader"], json!({"kind":"self"}));
        let changed = update(GroupUpdate::Leader { name: "Ivy".into() });
        assert_eq!(changed["leader"], json!({"kind":"other", "name":"Ivy"}));
        let left = update(GroupUpdate::Left {
            member: "Ivy".into(),
        });
        assert_eq!(
            left,
            json!({"members":["Rin"], "truncated":false, "leader":null})
        );
        assert!(update(GroupUpdate::Disbanded).is_null());
    }

    #[test]
    fn extra_group_names_do_not_silently_turn_into_a_complete_roster() {
        use eq_client_core::group::GroupUpdate;
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        session::news(
            &mut online,
            [WorldEvent::Group(GroupUpdate::Members {
                leader: "Six".into(),
                members: ["One", "Two", "Three", "Four", "Five", "Six"]
                    .map(str::to_owned)
                    .to_vec(),
            })],
        );
        assert_eq!(
            snapshot(&online)["group"],
            json!({
                "members":["One","Two","Three","Four","Five"], "truncated":true,
                "leader":{"kind":"other", "name":"Six"}
            })
        );
    }
}

#[cfg(test)]
mod pack_tests {
    use super::{OnlineState, snapshot};
    use crate::{inventory::move_testing, online::testing as session, outbox::Outbox};
    use eq_client_core::inventory::{InventorySlot, InventoryUpdate};

    #[test]
    fn pack_observation_separates_queued_moves_and_worker_predictions() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 7, session::player(9));
        let mut items = crate::preview::items();
        items.retain(|item| item.slot != InventorySlot::CURSOR);
        session::inventory(&mut online, InventoryUpdate::Snapshot(items.clone()));
        let bag = InventorySlot(
            eq_client_script::language::Place::numbered(1, None)
                .unwrap()
                .slot(),
        );
        let source = bag.child(0).unwrap();
        let before = snapshot(&online);
        let inventory = &before["inventory"];
        let first = &inventory["contents"]["packs"][0];
        assert_eq!(first["item"]["name"], "Preview backpack");
        assert_eq!(first["cells"][0]["stack_count"], 20);
        assert_eq!(first["cells"][1]["name"], "Preview bandages");
        assert!(first["cells"][2].is_null());
        assert_eq!(first["cells"].as_array().unwrap().len(), 8);
        assert!(!inventory.to_string().contains("bank item"));
        assert!(!inventory.to_string().contains("sword"));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let outbox = Outbox::new(Some(tx));
        let request = move_testing::send(
            &mut online,
            (&outbox, &rx),
            (source, InventorySlot::CURSOR),
            None,
        );
        assert!(!online.world().inventory().items().contains_key(&source));
        let queued = snapshot(&online);
        let pending = &queued["inventory"];
        assert_eq!(pending["moves_pending"], true);
        assert_eq!(pending["predicted"], false);
        assert_eq!(pending["contents"], inventory["contents"]);
        move_testing::answer(&mut online, &request, None);
        let submitted = snapshot(&online);
        let worker = &submitted["inventory"];
        assert_eq!(worker["moves_pending"], false);
        assert_eq!(worker["predicted"], true);
        assert_eq!(worker["contents"]["cursor_item"], true);
        assert!(worker["contents"]["packs"][0]["cells"][0].is_null());
        session::inventory(&mut online, InventoryUpdate::Snapshot(items));
        let corrected = snapshot(&online);
        assert_eq!(corrected["inventory"]["predicted"], false);
        assert_eq!(corrected["inventory"]["contents"], inventory["contents"]);
        assert_ne!(
            corrected["inventory"]["worker_revision"],
            inventory["worker_revision"]
        );
        assert!(rx.try_recv().is_err());
    }
}
