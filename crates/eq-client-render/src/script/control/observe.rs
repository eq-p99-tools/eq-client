//! A bounded status view for direct play. Nearby spawns are candidates.
//! Scene clicks still check the current actor, view and hit at input time.

use super::super::sight::kind_word;
use crate::online::OnlineState;
use eq_client_core::{WorldPosition, entities, world::ClientWorld};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Use the same admission boundary as commands. Positions are native EQ
/// coordinates at the actor origin, with 512 heading units per revolution.
pub(super) fn snapshot(online: &OnlineState) -> Value {
    let world = online.world();
    let (Some(_), Some(player)) = (online.script_world(), world.player()) else {
        return Value::Null;
    };
    let from = player.position;
    // Like the script report, take the nearest twelve without relying on
    // the draw radius. Exclude hidden body types before applying the cap.
    let ids = entities::nearby(
        world
            .spawns()
            .values()
            .map(|actor| &actor.state)
            .filter(|state| !world.hides_by_body(state)),
        player.spawn_id,
        from,
        &BTreeSet::new(),
        f32::MAX,
        12,
    );
    let nearby: Vec<_> = ids
        .into_iter()
        .filter_map(|id| {
            let actor = world.spawn(id)?;
            let to = actor.state.position;
            Some(json!({
                "spawn_id": id,
                "revision": actor.revision,
                "name": entities::display_name(&actor.state.name),
                "kind": kind_word(world.displayed_spawn_kind(&actor.state)),
                "distance": (to.x - from.x).hypot(to.y - from.y).hypot(to.z - from.z),
                "position": position(to)
            }))
        })
        .collect();
    json!({
        "version": 1,
        "connection_revision": online.connection_revision,
        "player": {
            "position": position(from),
            "heading": from.heading,
            "hp_percent": world.observed_player_health()
        },
        "inventory": eq_client_script::control::packs::Snapshot::capture(world).map(|packs|packs.json()),
        "target": target(world),
        "group": group(world),
        "group_invitation": world.group_invitation().zip(world.group_invitation_id())
            .map(|(inviter,id)| json!({"id": id.get(), "inviter": inviter})),
        "nearby": nearby
    })
}

/// Roster news can precede both the leader's name and nearby spawns.
/// Keep the player's own name out of the observation even when leading.
fn group(world: &ClientWorld) -> Option<Value> {
    const OTHER_MEMBERS: usize = 5;
    let roster = world.group()?;
    let leader = roster
        .leader
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(|name| {
            if world.leads_group() {
                json!({"kind": "self"})
            } else {
                json!({"kind": "other", "name": name})
            }
        });
    let members = roster
        .members
        .iter()
        .take(OTHER_MEMBERS)
        .collect::<Vec<_>>();
    Some(json!({
        "members": members,
        "truncated": roster.members.len() > OTHER_MEMBERS,
        "leader": leader
    }))
}

fn position(point: WorldPosition) -> Value {
    json!({"x": point.x, "y": point.y, "z": point.z})
}

fn target(world: &ClientWorld) -> Option<Value> {
    let id = world.target_intent()?.spawn_id?;
    let actor = world.spawn(id)?;
    if actor.state.invisible || world.hides_by_body(&actor.state) {
        return None;
    }
    let hp = if world.is_player(id) {
        world.observed_player_health()
    } else {
        world.health(id)
    };
    // A click addresses the actor revision, not the selection receipt.
    Some(json!({"spawn_id": id, "revision": actor.revision, "hp_percent": hp}))
}

#[cfg(test)]
mod tests {
    use super::{OnlineState, WorldPosition, json, snapshot};
    use crate::online::testing as session;
    use eq_client_core::{
        WorldEvent,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
    };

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
                "inventory":{
                    "admission_id":1, "worker_revision":online.world().worker_inventory().revision(),
                    "inventory_capability":true, "moves_pending":false,
                    "received":false,"stale":false,"predicted":false,
                    "correction_pending":false,"bandage_stock_pending":false,
                    "ground_drop_projected":false,"cursor_coins":null,"contents":null
                },
                "group_invitation": null,
                "nearby": []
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
