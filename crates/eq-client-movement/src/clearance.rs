//! Per-generation navigation clearance used by both hosts.
use eq_client_assets::falls::Headroom;
use eq_client_core::movement::navmesh::Settings;

/// Choose a mesh with room for the current body, including its headroom guard.
#[must_use]
pub fn profile_size(
    body: crate::PlayerBody,
    settings: &Settings,
    headroom: Option<Headroom>,
) -> Option<f32> {
    // What the build tagged its sizes with, for this body.
    let room = headroom.map_or(body.height + settings.lift, |rule| {
        ducked_room(rule, settings, body.feet_offset)
    });
    let required = room + settings.cell_height;
    settings
        .sizes
        .iter()
        .enumerate()
        .find_map(|(index, &size)| {
            (size >= body.size && settings.clearance(index) >= required).then_some(size)
        })
}

/// The heights of the three walker sizes: in each of
/// [`races::SIZE_GROUPS`], the tallest size its races are drawn at, by
/// `EQEmu`'s default sizes (dwarf 4, human 6, ogre 9). A walker's own drawn
/// size picks its mesh.
///
/// [`races::SIZE_GROUPS`]: eq_client_core::races::SIZE_GROUPS
pub fn walker_sizes() -> [f32; 3] {
    eq_client_core::races::walker_sizes(|race| eq_client_core::size_or_default(race, 0.0))
}

/// What a zone's mesh is built with for `client`: the three walker sizes,
/// each needing the room the generation's headroom test asks of it
/// ducked, with S the stand height a size is drawn at (Titanium
/// 0x48bb83, reads R1d and R49-9, with its 0.5 margin; checklist 6.504).
/// A walk ducks where it has no room upright, and a search prefers the ways
/// that have it. The mesh asks one cell height more than the
/// test: a span's headroom is counted in whole cells, so a span the voxel
/// rounding makes look up to a cell taller still never leads a walker to a
/// refused move (reviewer N1). In a zone whose header sets the classic model
/// scale flag, Titanium's S is 1/1.3 smaller, as the test's is (read R49-9f a);
/// Mac follows its own unshrunk model-scale policy. A mesh
/// built before the header is known (a prebuild, a select spot) asks the
/// larger room, which never leads a walker to a refused move either.
pub fn settings(
    client: eq_client_assets::ui::InstalledClient,
    zone: eq_client_assets::scale::ZoneScale,
) -> Settings {
    let sized = Settings {
        steps_over: client
            .falls()
            .and_then(|falls| falls.edge_lift)
            .map_or(0.0, |lift| lift.floor),
        ..Settings::sized(walker_sizes())
    };
    match client.headroom() {
        Some(rule) => {
            let guard = sized.cell_height;
            let stands = eq_client_core::races::walker_sizes(|race| {
                [0, 1]
                    .into_iter()
                    .map(|gender| {
                        eq_client_core::drawn_feet_offset(client.model_scale().drawn_scale(
                            race,
                            gender,
                            eq_client_core::size_or_default(race, 0.0),
                            zone,
                        ))
                    })
                    .fold(0.0_f32, f32::max)
            });
            Settings {
                room: stands.map(|stand| ducked_room(rule, &sized, stand) + guard),
                ..sized
            }
        }
        None => sized,
    }
}

/// The headroom a body that stands `stand` high passes in, ducked where the
/// program has it duck.
fn ducked_room(rule: Headroom, settings: &Settings, stand: f32) -> f32 {
    eq_client_core::movement::ducked_height(
        stand,
        rule.room(stand, true, false),
        eq_client_assets::falls::sphere_radius(stand),
        stand,
    ) + settings.lift
}
