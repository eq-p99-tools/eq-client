use super::*;
use crate::host::{tests::entered, zone::Zone};
use eq_client_assets::regions::Liquid;
use eq_client_core::{
    PostureState, WorldEvent, WorldPosition, WorldUpdate,
    doors::{Door, DoorUpdate},
    world::{Link, NoSpells},
    zones::{WeatherOdds, ZoneDescription},
};
use eq_client_movement::fixtures::solid_box;
use eq_network::client::ClientEvent;
use glam::Vec3;
use std::time::Instant;

fn resident(assets: Arc<ZoneAssets>) -> Scene {
    Arc::new(OnceLock::from(Some(Resident(assets))))
}

fn wet_zone() -> Arc<ZoneAssets> {
    let zone = eq_client_assets::ZoneAsset {
        collision: vec![[[-120., 0., -120.], [0., 0., 120.], [120., 0., -120.]]],
        regions: ZoneRegions::test_liquid_surface(0., Liquid::Water),
        ..Default::default()
    };
    zone_assets(zone)
}

fn zone_assets(zone: eq_client_assets::ZoneAsset) -> Arc<ZoneAssets> {
    let client = InstalledClient::Titanium;
    let (requests, _rx) = sync_channel(1);
    Arc::new(ZoneAssets {
        client,
        collision: build_collision(&zone).unwrap(),
        models: BTreeMap::from([(
            "GATE".into(),
            solid_box(Vec3::new(-1., -1., -1.), Vec3::new(1., 7., 1.)),
        )]),
        regions: zone.regions,
        settings: clearance::settings(
            client,
            ZoneScale {
                classic_reduced: false,
            },
        ),
        meshes: OnceLock::new(),
        cancel_mesh: Arc::default(),
        parameters: String::new(),
        requests,
        definitions: Mutex::new(BTreeMap::from([(
            "HUM",
            Arc::new(OnceLock::from(DefinitionRadius::for_testing(3.))),
        )])),
    })
}

pub(in crate::host) fn entry() -> [WorldUpdate; 4] {
    let ClientEvent::World(mut event) = entered(7) else {
        unreachable!()
    };
    let WorldEvent::Entered {
        player, zone_id, ..
    } = &mut event
    else {
        unreachable!()
    };
    *zone_id = 4;
    player.size = 6.;
    player.position.z = 4.;
    player.posture = Some(PostureState::Standing);
    let header = ZoneDescription {
        long_name: "Test".into(),
        zone_type: 0,
        gravity: 0.4,
        safe_point: [0.; 3],
        max_z: 1000.,
        underworld: -100.,
        min_clip: 50.,
        max_clip: 800.,
        experience_multiplier: 1.,
        weather: [WeatherOdds::default(); 4],
        music: None,
        sky_lock: None,
        graveyard_minutes: None,
        classic_model_scale_flag: Some(0),
    };
    [
        WorldUpdate::Game(event),
        WorldUpdate::Connection(Link::Connected),
        WorldUpdate::Game(WorldEvent::ZoneDescription(header)),
        WorldUpdate::Game(WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        }),
    ]
}

pub(in crate::host) fn route_zone(enclosed: bool) -> ZoneCache {
    let assets = zone_assets(eq_client_assets::ZoneAsset {
        collision: eq_client_movement::fixtures::route_scene(enclosed),
        regions: eq_client_assets::regions::ZoneRegions::test_region_above(-100.),
        ..Default::default()
    });
    cached_zone(assets)
}

pub(in crate::host) fn withdrawal_zone() -> ZoneCache {
    meshed_zone(eq_client_movement::fixtures::route_scene(false))
}

pub(in crate::host) fn meshed_zone(collision: Vec<[[f32; 3]; 3]>) -> ZoneCache {
    let area = eq_client_assets::ZoneAsset {
        collision,
        regions: ZoneRegions::test_region_above(-100.),
        ..Default::default()
    };
    let triangles = collision_triangles(&area);
    let assets = zone_assets(area);
    load_mesh(None, "arena", &triangles, &assets).unwrap();
    cached_zone(assets)
}

pub(in crate::host) fn deep_water() -> ZoneCache {
    cached_zone(zone_assets(eq_client_assets::ZoneAsset {
        collision: vec![[[-120., -60., -120.], [0., -60., 120.], [120., -60., -120.]]],
        regions: ZoneRegions::test_liquid_surface(0., Liquid::Water),
        ..Default::default()
    }))
}

pub(in crate::host) fn ready_zone() -> ZoneCache {
    cached_zone(wet_zone())
}

fn cached_zone(assets: Arc<ZoneAssets>) -> ZoneCache {
    let mut cache = ZoneCache::new(PathBuf::new());
    cache
        .zones
        .insert(("qeytoqrg".into(), false), resident(assets));
    cache
}

fn admission(now: Instant, gate: bool) -> ClientWorld {
    let mut world = ClientWorld::default();
    for update in entry() {
        world.apply(&update, now, &NoSpells);
    }
    if gate {
        let door = Door {
            id: 4,
            model: "GATE".into(),
            position: WorldPosition {
                y: 5.,
                ..WorldPosition::default()
            },
            incline: 0,
            size: 100,
            open_type: 0,
            state_at_spawn: 0,
            invert_state: 0,
            parameter: 0,
            action: None,
        };
        world.apply(
            &WorldUpdate::Game(WorldEvent::Doors(DoorUpdate::Spawn(vec![door]))),
            now,
            &NoSpells,
        );
    }
    world
}

#[test]
fn six_sessions_share_the_zone_but_only_see_their_own_doors() {
    let now = Instant::now();
    let mut cache = ZoneCache::new(PathBuf::new());
    let assets = wet_zone();
    cache
        .zones
        .insert(("qeytoqrg".into(), false), resident(assets.clone()));
    let mut zones: [Zone; 6] = std::array::from_fn(|_| Zone::default());
    for (i, zone) in zones.iter_mut().enumerate() {
        // Intentionally use the same session and spawn number in every worker.
        let with_gate = i % 2 == 0;
        let world = admission(now, with_gate);
        assert!(world.in_world());
        assert_eq!(world.classic_model_scale_flag(), Some(0));
        assert_eq!(world.zone(), "qeytoqrg");
        assert_eq!(world.posture(9), Some(PostureState::Standing));
        assert_eq!(eq_client_core::races::model(1, 0), Some("HUM"));
        assert!(assets.regions.body_kind_at([0., 4., 0.]).is_some());
        let scene = zone.sample(&mut cache, &world, now).unwrap();
        assert!(Arc::ptr_eq(&assets, &scene.assets));
        assert_eq!(zone.obstacles.contains_key(&4), with_gate);
        assert!(scene.collision.in_liquid(-Vec3::Y));
        assert!(!scene.collision.in_liquid(Vec3::Y));
        let hit = scene.collision.ray_distance(Vec3::Y * 3., Vec3::X, 10.);
        assert_eq!(hit.is_some(), with_gate);
    }
    assert_eq!(cache.zones.len(), 1);
    let after = zones[0]
        .sample(&mut cache, &admission(now, false), now)
        .unwrap();
    assert!(
        after
            .collision
            .ray_distance(Vec3::Y * 3., Vec3::X, 10.)
            .is_none()
    );
    assert!(zones[2].obstacles.contains_key(&4));
}

fn floor() -> eq_client_assets::ZoneAsset {
    eq_client_assets::ZoneAsset {
        collision: vec![
            [[-15., 0., -15.], [-15., 0., 15.], [15., 0., 15.]],
            [[-15., 0., -15.], [15., 0., 15.], [15., 0., -15.]],
        ],
        ..eq_client_assets::ZoneAsset::default()
    }
}

#[test]
fn a_second_zone_load_reuses_the_graphical_navmesh_cache() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ma-mesh-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let triangles = collision_triangles(&floor());
    // Eviction while a builder holds the assets must leave neither
    // a partial result nor a file for the next visit to pick up.
    let old = zone_assets(floor());
    let mut zones = cached_zone(old.clone());
    zones.finish_frame(&[]);
    for name in ["later", "latest"] {
        zones
            .zones
            .insert((name.into(), false), resident(wet_zone()));
        zones.finish_frame(&[]);
    }
    assert!(old.cancel_mesh.load(Ordering::Relaxed));
    assert!(load_mesh(Some(&path), "arena", &triangles, &old).is_err());
    assert!(old.meshes.get().is_none());
    assert!(std::fs::read_dir(&path).unwrap().next().is_none());
    let first = zone_assets(floor());
    let second = zone_assets(floor());
    let built = load_mesh(Some(&path), "arena", &triangles, &first);
    // Escape preparation loads both scales before the server supplies the flag.
    let reduced = || {
        let mut assets = zone_assets(floor());
        Arc::get_mut(&mut assets).unwrap().settings = clearance::settings(
            assets.client,
            ZoneScale {
                classic_reduced: true,
            },
        );
        load_mesh(Some(&path), "arena", &triangles, &assets)
    };
    assert_eq!(reduced(), Ok("built and cached"));
    let cached = load_mesh(Some(&path), "arena", &triangles, &second);
    assert_eq!(reduced(), Ok("cache"));
    let visible = cache::load(
        &path,
        "arena",
        &triangles,
        Some(&first.collision),
        &first.settings,
    );
    std::fs::remove_dir_all(&path).unwrap();
    assert_eq!(built, Ok("built and cached"));
    assert_eq!(cached, Ok("cache"));
    assert!(visible.unwrap().polygon_count() > 0);
    for scene in [first, second] {
        let mesh = scene
            .meshes
            .get()
            .unwrap()
            .as_ref()
            .unwrap()
            .for_height(6.)
            .unwrap();
        assert!(mesh.locate(Vec3::ZERO).is_some());
    }
}

#[test]
fn navmesh_runs_without_disk_but_never_publishes_an_empty_floor() {
    let scene = zone_assets(floor());
    assert_eq!(
        load_mesh(None, "arena", &collision_triangles(&floor()), &scene),
        Ok("built, cache unavailable")
    );
    assert!(scene.meshes.get().is_some());
    let empty = zone_assets(floor());
    assert!(load_mesh(None, "arena", &[], &empty).is_err());
    assert!(empty.meshes.get().is_none());
}

#[test]
fn escape_waits_for_a_real_mesh_and_reuses_it_for_the_first_arrival() {
    let normal = zone_assets(floor());
    let reduced = zone_assets(floor());
    for scene in [&normal, &reduced] {
        load_mesh(None, "arena", &collision_triangles(&floor()), scene).unwrap();
    }
    let mut cache = cached_zone(normal.clone());
    cache
        .zones
        .insert(("qeytoqrg".into(), true), resident(reduced));
    cache.prepare_escape("Qeytoqrg").unwrap();
    let first = cache.get(&admission(Instant::now(), false)).unwrap();
    assert!(Arc::ptr_eq(&first, &normal));
    assert!(first.meshes.get().unwrap().is_some());
    let failed = zone_assets(floor());
    assert!(failed.meshes.set(None).is_ok());
    assert!(cached_zone(failed).prepare_escape("qeytoqrg").is_err());
}

#[test]
fn pending_model_can_finish_without_a_collision_definition() {
    let zone = wet_zone();
    let loading = Arc::new(OnceLock::new());
    eq_client_core::locks::lock(&zone.definitions).insert("TEST", loading.clone());
    assert!(matches!(zone.resolve("TEST"), Model::Pending));
    assert!(loading.set(None).is_ok());
    assert!(matches!(zone.resolve("TEST"), Model::Missing));
    assert!(matches!(zone.resolve("HUM"), Model::Ready(_)));
}

#[test]
fn only_the_last_cache_reference_cancels_even_when_eviction_beats_publication() {
    let assets = wet_zone();
    let mut cache = ZoneCache::new(PathBuf::new());
    let loading = Arc::new(OnceLock::new());
    cache
        .zones
        .insert(("arrival".into(), false), loading.clone());
    cache
        .zones
        .insert(("arrival".into(), true), loading.clone());
    cache.zones.clear();
    // The worker still owns its publication handle, then gives it up.
    assert!(loading.set(Some(Resident(assets.clone()))).is_ok());
    assert!(!assets.cancel_mesh.load(Ordering::Relaxed));
    drop(loading);
    assert!(assets.cancel_mesh.load(Ordering::Relaxed));

    let replacement = wet_zone();
    let normal = resident(replacement.clone());
    cache
        .zones
        .insert(("arrival".into(), false), normal.clone());
    cache.zones.insert(("arrival".into(), true), normal);
    cache.zones.remove(&("arrival".into(), true));
    assert!(!replacement.cancel_mesh.load(Ordering::Relaxed));
    cache.zones.clear();
    assert!(replacement.cancel_mesh.load(Ordering::Relaxed));
}

#[test]
fn repeated_crossings_reuse_scenes_and_bound_workers_even_with_unfinished_meshes() {
    use crate::host::tests::offline_slot;
    let now = Instant::now();
    let mut sessions = vec![offline_slot(1)];
    let mut cache = ZoneCache::new(PathBuf::new());
    cache.loader = |_, _, _| {
        let mut assets = wet_zone();
        let (tx, rx) = sync_channel(1);
        Arc::get_mut(&mut assets).unwrap().requests = tx;
        Some((assets, rx))
    };
    let mut visit = |cache: &mut ZoneCache, name: &str| {
        let world = &mut sessions[0].host.world;
        for mut update in entry() {
            if let WorldUpdate::Game(WorldEvent::Entered { zone, .. }) = &mut update {
                name.clone_into(zone);
            }
            world.apply(&update, now, &NoSpells);
        }
        cache.get(world);
        cache.finish_frame(&sessions);
        Some(
            cache
                .zones
                .get(&(name.into(), false))?
                .wait()
                .as_ref()?
                .0
                .clone(),
        )
    };
    // Keep two asset references as the mesh builders would. No frame can
    // wait for either worker, even when a new request must be deferred.
    let first = visit(&mut cache, "a").unwrap();
    let second = visit(&mut cache, "b").unwrap();
    for _ in 0..10 {
        assert!(Arc::ptr_eq(&first, &visit(&mut cache, "a").unwrap()));
        assert!(Arc::ptr_eq(&second, &visit(&mut cache, "b").unwrap()));
    }
    let mut held = std::collections::VecDeque::from([first, second]);
    for name in ["c", "d", "e"] {
        held.push_back(visit(&mut cache, name).unwrap());
    }
    assert_eq!(cache.workers.len(), 5);
    assert!(visit(&mut cache, "f").is_none());
    assert_eq!(cache.workers.len(), 5);
    // Only the test waits for exits. Once an old mesh finishes, the next
    // frame can admit the deferred request without reloading a neighbour.
    for i in 0..48 {
        while held.len() >= cache.zones.len() + RETIRING_WORKERS {
            // A real builder can now release its assets without finishing
            // the map. Only the fixture joins the model worker.
            let old = held.pop_front().unwrap();
            let cancelled = old.cancel_mesh.clone();
            drop(old);
            cache.workers.remove(0).join().unwrap();
            assert!(cancelled.load(Ordering::Relaxed));
        }
        let name = if i == 0 {
            "f".into()
        } else {
            format!("zone{i}")
        };
        held.push_back(visit(&mut cache, &name).unwrap());
        assert_eq!(cache.zones.len(), 3);
        assert!(cache.workers.len() <= 5);
    }
    drop(held);
    cache.zones.clear();
    for worker in cache.workers {
        worker.join().unwrap();
    }
}

#[test]
fn a_bind_stays_across_readmission_until_a_new_profile_replaces_it() {
    let mut slot = crate::host::tests::offline_slot(1);
    let now = Instant::now();
    let mut output = crate::run::Output::default();
    let mut cache = ready_zone();
    let binding = |id| WorldUpdate::Game(WorldEvent::BoundIn { zone_id: id });
    for update in entry() {
        slot.host.apply(&update, now, &mut output);
    }
    slot.host.apply(&binding(1), now, &mut output);
    let old = ("qeynos".to_owned(), false);
    let new = (
        eq_client_core::zones::short_name(2).unwrap().to_owned(),
        false,
    );
    let churn = |cache: &mut ZoneCache, slot: &crate::session::Session, first| {
        for i in first..first + 4 {
            cache
                .zones
                .insert((format!("old{i}"), false), Arc::new(OnceLock::from(None)));
            cache.finish_frame(std::slice::from_ref(slot));
        }
    };
    cache.zones.insert(old.clone(), resident(wet_zone()));
    slot.host.receive(entered(8), now, &mut output);
    assert!(slot.host.world.bound_in().is_none());
    churn(&mut cache, &slot, 0);
    assert!(cache.zones.contains_key(&old));
    slot.host.apply(&binding(2), now, &mut output);
    cache.zones.insert(new.clone(), resident(wet_zone()));
    churn(&mut cache, &slot, 4);
    assert!(!cache.zones.contains_key(&old));
    assert!(cache.zones.contains_key(&new));
}

#[test]
fn frames_keep_each_slots_zone_transfer_and_bind_and_both_escape_scales() {
    use crate::host::tests::{args, offline_slot};
    use crate::run::{Output, camp::Pull, prepare_frame};
    let now = Instant::now();
    let mut sessions = vec![offline_slot(1), offline_slot(2)];
    let mut output = Output::default();
    for session in &mut sessions {
        for update in entry() {
            session.host.apply(&update, now, &mut output);
        }
    }
    let moving = &mut sessions[1].host;
    moving.apply(
        &WorldUpdate::Game(WorldEvent::BoundIn { zone_id: 1 }),
        now,
        &mut output,
    );
    moving.apply(
        &WorldUpdate::Game(WorldEvent::ZoneTransfer(eq_client_core::ZoneOffer {
            zone_id: 2,
            instance_id: 0,
            position: WorldPosition::default(),
            reason: 0,
            to_bind: false,
            solicited: true,
        })),
        now,
        &mut output,
    );
    let mut cache = ready_zone();
    let current = cache.zones[&("qeytoqrg".into(), false)].clone();
    for reduced in [false, true] {
        let assets = zone_assets(floor());
        load_mesh(None, "escape", &collision_triangles(&floor()), &assets).unwrap();
        cache
            .zones
            .insert(("escape".into(), reduced), resident(assets));
    }
    cache.prepare_escape("Escape").unwrap();
    let destination = eq_client_core::zones::short_name(2).unwrap();
    let loading = Arc::new(OnceLock::new());
    cache
        .zones
        .insert((destination.into(), false), loading.clone());
    let bound = resident(wet_zone());
    cache.zones.insert(("qeynos".into(), false), bound.clone());
    let mut cache = Some(cache);
    let options = args(&[]);
    let mut pull = Pull::default();
    for i in 0..32 {
        cache
            .as_mut()
            .unwrap()
            .zones
            .insert((format!("old{i}"), false), Arc::new(OnceLock::from(None)));
        prepare_frame(
            &mut sessions,
            &options,
            &mut pull,
            &mut cache,
            &mut output,
            now,
        )
        .unwrap();
    }
    let zones = &cache.as_ref().unwrap().zones;
    assert!(zones.len() <= 7, "{} zones retained", zones.len());
    assert!(Arc::ptr_eq(&zones[&("qeytoqrg".into(), false)], &current));
    assert!(Arc::ptr_eq(&zones[&(destination.into(), false)], &loading));
    assert!(Arc::ptr_eq(&zones[&("qeynos".into(), false)], &bound));
    for reduced in [false, true] {
        assert!(zones.contains_key(&("escape".into(), reduced)));
    }
    assert!(zones.contains_key(&("old31".into(), false)));
}
