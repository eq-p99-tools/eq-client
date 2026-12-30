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

pub(in crate::host) fn ready_zone() -> ZoneCache {
    cached_zone(wet_zone())
}

fn cached_zone(assets: Arc<ZoneAssets>) -> ZoneCache {
    let mut cache = ZoneCache::new(PathBuf::new());
    cache.zones.insert(
        ("qeytoqrg".into(), false),
        Arc::new(OnceLock::from(Some(assets))),
    );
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
    cache.zones.insert(
        ("qeytoqrg".into(), false),
        Arc::new(OnceLock::from(Some(assets.clone()))),
    );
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
    cache.zones.insert(
        ("qeytoqrg".into(), true),
        Arc::new(OnceLock::from(Some(reduced))),
    );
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
