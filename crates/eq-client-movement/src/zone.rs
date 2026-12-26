//! Terrain, placed solids, ladders and liquid providers for client movement.
//! Moving doors and lifts are supplied separately.
use eq_client_assets::ZoneAsset;
use glam::Vec3;
use tracing::warn;

/// The zone's water and lava as its regions mark them.
pub struct ZoneLiquids(pub eq_client_assets::regions::ZoneRegions);

impl eq_client_core::movement::Liquids for ZoneLiquids {
    fn body_region(&self, origin: Vec3) -> Option<u8> {
        self.0.body_kind_at(origin.to_array()).map(|kind| kind.0)
    }

    fn surface_water_identity(&self, origin: Vec3) -> Option<usize> {
        self.0.surface_motion_water_identity(origin.to_array())
    }
    fn surface_water_below(
        &self,
        origin: Vec3,
        bottom: f32,
        water: eq_client_core::movement::SurfaceRegion,
        region: usize,
    ) -> Option<f32> {
        use eq_client_assets::regions::RegionKind;
        use eq_client_core::movement::SurfaceRegion;
        let kind = match water {
            SurfaceRegion::Air => return None,
            SurfaceRegion::Water => RegionKind::WATER,
            SurfaceRegion::Water2 => RegionKind::WATER_2,
            SurfaceRegion::Water3 => RegionKind::WATER_3,
        };
        self.0
            .surface_motion_water_below(origin.to_array(), bottom, kind, region)
    }
    fn surface_region(&self, at: Vec3) -> Option<eq_client_core::movement::SurfaceRegion> {
        use eq_client_assets::regions::RegionKind;
        use eq_client_core::movement::SurfaceRegion;
        match self.0.surface_motion_region(at.to_array())? {
            RegionKind::DRY => Some(SurfaceRegion::Air),
            RegionKind::WATER => Some(SurfaceRegion::Water),
            RegionKind::WATER_2 => Some(SurfaceRegion::Water2),
            RegionKind::WATER_3 => Some(SurfaceRegion::Water3),
            _ => None,
        }
    }

    fn surface_segment(
        &self,
        from: Vec3,
        to: Vec3,
        water: eq_client_core::movement::SurfaceRegion,
    ) -> bool {
        use eq_client_assets::regions::RegionKind;
        use eq_client_core::movement::SurfaceRegion;
        let kind = match water {
            SurfaceRegion::Air => return false,
            SurfaceRegion::Water => RegionKind::WATER,
            SurfaceRegion::Water2 => RegionKind::WATER_2,
            SurfaceRegion::Water3 => RegionKind::WATER_3,
        };
        self.0
            .surface_motion_segment(from.to_array(), to.to_array(), kind)
    }

    fn cache_fingerprint(&self) -> Option<u64> {
        Some(self.0.liquid_fingerprint())
    }

    fn liquid_at(&self, point: Vec3) -> Option<eq_client_core::movement::Liquid> {
        self.0.liquid_at(point.to_array()).map(movement_liquid)
    }

    fn region_known(&self, point: Vec3) -> bool {
        self.0.medium_at(point.to_array()).is_some()
    }

    fn wet_kind_at(&self, point: Vec3) -> eq_client_core::movement::water::WetKind {
        if self
            .0
            .kind_at(point.to_array())
            .is_some_and(eq_client_assets::regions::RegionKind::is_slower)
        {
            eq_client_core::movement::water::WetKind::Slower
        } else {
            eq_client_core::movement::water::WetKind::Normal
        }
    }

    fn segment_known(&self, from: Vec3, to: Vec3) -> bool {
        self.0.segment_known(from.to_array(), to.to_array())
    }

    fn passes_through(
        &self,
        from: Vec3,
        to: Vec3,
        liquid: eq_client_core::movement::Liquid,
    ) -> bool {
        self.0
            .passes_through(from.to_array(), to.to_array(), asset_liquid(liquid))
    }

    fn first_outside(
        &self,
        from: Vec3,
        to: Vec3,
        liquid: eq_client_core::movement::Liquid,
    ) -> Option<std::ops::Range<f64>> {
        self.0
            .first_outside(from.to_array(), to.to_array(), asset_liquid(liquid))
    }

    fn line_entry(&self, from: Vec3, to: Vec3) -> Option<Vec3> {
        self.0
            .zone_line_entry(from.to_array(), to.to_array())
            .map(Vec3::from_array)
    }

    fn water_surface_exit(&self, from: Vec3, to: Vec3) -> bool {
        self.0.water_surface_exit(from.to_array(), to.to_array())
    }

    fn liquid_surface(
        &self,
        top: Vec3,
        bottom: f32,
    ) -> Option<(f32, eq_client_core::movement::Liquid)> {
        self.0
            .liquid_surface(top.to_array(), bottom)
            .map(|(surface, liquid)| (surface, movement_liquid(liquid)))
    }

    fn within(&self, low: Vec3, high: Vec3) -> Option<Box<dyn eq_client_core::movement::Liquids>> {
        let regions = self.0.within(low.to_array(), high.to_array())?;
        Some(Box::new(Self(regions)))
    }
}

fn asset_liquid(liquid: eq_client_core::movement::Liquid) -> eq_client_assets::regions::Liquid {
    use eq_client_assets::regions::Liquid;
    match liquid {
        eq_client_core::movement::Liquid::Water => Liquid::Water,
        eq_client_core::movement::Liquid::Lava => Liquid::Lava,
    }
}

/// A liquid the zone's regions mark, as movement knows it.
fn movement_liquid(liquid: eq_client_assets::regions::Liquid) -> eq_client_core::movement::Liquid {
    use eq_client_assets::regions::Liquid;
    match liquid {
        Liquid::Water => eq_client_core::movement::Liquid::Water,
        Liquid::Lava => eq_client_core::movement::Liquid::Lava,
    }
}

/// The zone's collision with its placed objects, without a swim origin.
#[must_use]
pub fn build_collision(zone: &ZoneAsset) -> Option<eq_client_core::movement::CollisionWorld> {
    collision_world(zone, collision_triangles(zone), None)
}

/// The zone's collision triangles with every placed object's: the solids the
/// walker meets, doors aside. A ladder's are smooth.
#[must_use]
pub fn collision_triangles(zone: &ZoneAsset) -> Vec<[[f32; 3]; 3]> {
    let mut triangles = zone.collision.clone();
    for (object, model) in placed(zone) {
        if let Some(ladder) = ladder(object, model) {
            triangles.extend(ladder);
        } else {
            triangles.extend(object_triangles(object, model));
        }
    }
    triangles
}

/// The zone's placed objects, each with its model.
fn placed(
    zone: &ZoneAsset,
) -> impl Iterator<Item = (&eq_client_assets::ZoneObject, &eq_client_assets::ZoneModel)> {
    let model = |index| zone.models.get(index);
    zone.objects
        .iter()
        .filter_map(move |object| Some((object, model(object.model)?)))
}

fn object_triangles(
    object: &eq_client_assets::ZoneObject,
    model: &eq_client_assets::ZoneModel,
) -> impl Iterator<Item = [[f32; 3]; 3]> {
    // Same scale, rotation and translation as the drawn object's matrix.
    let transform = glam::Mat4::from_scale_rotation_translation(
        Vec3::from_array(object.scale),
        glam::Quat::from_array(object.rotation),
        Vec3::from_array(object.translation),
    );
    model.collision.iter().map(move |triangle| {
        triangle.map(|p| transform.transform_point3(Vec3::from_array(p)).to_array())
    })
}

/// The solid of an object that is a ladder, as the program knows one: by the
/// start of its model's name (`eqgame.exe` 0x479295).
fn ladder(
    object: &eq_client_assets::ZoneObject,
    model: &eq_client_assets::ZoneModel,
) -> Option<Vec<[[f32; 3]; 3]>> {
    model
        .name
        .get(..6)
        .filter(|start| start.eq_ignore_ascii_case("LADDER"))?;
    let triangles: Vec<_> = object_triangles(object, model).collect();
    eq_client_core::movement::smooth_ladder(&triangles)
}

/// Which of the zone's [`collision_triangles`] are ladders'.
fn ladders(zone: &ZoneAsset) -> Vec<std::ops::Range<u32>> {
    let mut end = zone.collision.len();
    let mut ladders = Vec::new();
    for (object, model) in placed(zone) {
        let start = end;
        let ladder = ladder(object, model);
        end += ladder.as_ref().map_or(model.collision.len(), Vec::len);
        // The collision world counts its triangles in as many bits.
        if ladder.is_some()
            && let (Ok(start), Ok(end)) = (start.try_into(), end.try_into())
        {
            ladders.push(start..end);
        }
    }
    ladders
}

/// One collision world over `triangles`, the zone's [`collision_triangles`],
/// with the zone's liquids as its body regions where `swim_origin` asks for Titanium swimming; None where
/// the triangles build no world.
#[must_use]
pub fn collision_world(
    zone: &ZoneAsset,
    triangles: Vec<[[f32; 3]; 3]>,
    swim_origin: Option<f32>,
) -> Option<eq_client_core::movement::CollisionWorld> {
    attach_zone(
        zone,
        eq_client_core::movement::CollisionWorld::new(triangles),
        swim_origin,
    )
}

/// Ladder ranges and liquid providers depend on more than the triangles.
/// Even a reused index gets this entry's own providers and body origin.
pub fn attach_zone(
    zone: &ZoneAsset,
    index: Result<eq_client_core::movement::CollisionWorld, String>,
    swim_origin: Option<f32>,
) -> Option<eq_client_core::movement::CollisionWorld> {
    let world = index.map(|world| world.with_ladders(ladders(zone)));
    match world {
        Ok(world) if let Some(origin) = swim_origin => {
            let regions = zone.regions.clone().with_titanium_liquids();
            Some(if regions.liquid_region_count() == 0 {
                world.with_body_region_source(ZoneLiquids(regions))
            } else {
                // The player's own moves swim lava too, as the program's
                // do (R49-26); routes this client chooses keep it apart.
                let own = zone.regions.clone().with_titanium_own_liquids();
                world
                    .with_liquids(ZoneLiquids(regions))
                    .with_own_liquids(ZoneLiquids(own))
                    .with_swim_origin(origin)
            })
        }
        // A dry zone has no liquids to guard, but its body reads its region.
        Ok(world) if zone.regions.liquid_region_count() == 0 => {
            Some(world.with_body_region_source(ZoneLiquids(zone.regions.clone())))
        }
        Ok(world) => Some(world.with_liquids(ZoneLiquids(zone.regions.clone()))),
        Err(error) => {
            warn!("Collision unavailable: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_assets::{ZoneModel, ZoneObject};

    #[test]
    fn placed_collision_scales_rotates_and_translates_after_the_terrain() {
        let floor = [[-2.0, 0.0, -2.0], [0.0, 0.0, 2.0], [2.0, 0.0, -2.0]];
        let model = ZoneModel {
            name: "CRATE".into(),
            primitives: Vec::new(),
            materials: Vec::new(),
            collision: vec![[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]],
            no_hit_collision: vec![floor],
            vertex_count: None,
            radius: None,
        };
        let object = ZoneObject {
            model: 0,
            translation: [3., 5., 7.],
            rotation: [0., 1., 0., 0.],
            scale: [2., 3., 4.],
            light: None,
        };
        let zone = ZoneAsset {
            models: vec![model],
            objects: vec![object],
            collision: vec![floor],
            ..ZoneAsset::default()
        };
        let triangles = collision_triangles(&zone);
        assert_eq!(
            triangles,
            vec![floor, [[3., 5., 7.], [1., 5., 7.], [3., 8., 7.]]]
        );
        assert!(collision_world(&zone, triangles, Some(3.)).is_some());
        assert!(build_collision(&ZoneAsset::default()).is_none());
    }
}
