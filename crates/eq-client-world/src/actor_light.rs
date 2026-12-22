//! Characters lit as the engine lights its models: by the zone's ambient, its
//! sun and the three lights strongest where each stands, the zone's lamps and
//! those people carry alike (`docs/zone-lighting.md`).
//!
//! Many characters share a mesh and a material, so neither can hold one
//! character's light. Each drawn part carries it as its [`MeshTag`] instead:
//! which rows of one small picture, [`LIGHTS`], hold its lights. A character's
//! material has that picture as its emissive texture, which an unlit material
//! never shows, and Bevy's shader is edited to add the lights up. A part without a
//! tag is drawn as its texture is.
use crate::{
    character::AnimatedCharacter,
    entities::NearbyEntities,
    lighting::{self, SceneLights},
    scene::Player,
    shader_edits::Edit,
    zone_light::{BaseInputs, PassLight},
};
use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    image::ImageSampler,
    mesh::MeshTag,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

/// The picture that holds the lights: 32-bit floats, a byte to each channel.
/// Its first two rows are what every character takes, the ambient, then the sun
/// and the way toward it; each later row is a light.
pub const LIGHTS: Handle<Image> = uuid_handle!("0f3a4b52-6c1d-4e0e-9a57-3f1c62b7d845");

/// Floats in a row: two vectors.
const ROW: usize = 8;
/// As many as ten bits of a tag can name.
const ROWS: usize = 1 << SLOT;
/// The rows before the first light. A slot that names one of them is empty.
const HEAD: usize = 2;
/// Bits of a tag for each light.
const SLOT: u32 = 10;
/// Set on a part the zone lights.
const LIT: u32 = 1 << 31;

pub(crate) const EDITS: [Edit; 2] = [
    Edit {
        shader: "bevy_pbr/render/pbr.wesl",
        theirs: "        out.color = pbr_input.material.base_color;
    }",
        ours: "        out.color = actor_lit(in, pbr_input.material);
    }",
    },
    Edit {
        shader: "bevy_pbr/render/pbr.wesl",
        theirs: "@fragment
fn fragment(",
        ours: "@if(!PREPASS_PIPELINE && !MESHLET_MESH_MATERIAL_PASS) {
// Two vectors of the picture of lights (actor_light.rs), a byte to each channel.
fn actor_floats(in: VertexOutput, row: u32, vector: u32) -> vec4<f32> {
    var floats: vec4<f32>;
    for (var i = 0u; i < 4u; i += 1u) {
        let at = vec2<u32>(vector * 4u + i, row);
@if(BINDLESS) {
        let slot = package::render::mesh_bindings::mesh[in.instance_index]
            .material_and_lightmap_bind_group_slot & 0xffffu;
        let texel = textureLoad(bevy_render::bindless::bindless_textures_2d[
            package::render::pbr_bindings::material_indices[slot].emissive_texture], at, 0);
} @else {
        let texel = textureLoad(package::render::pbr_bindings::emissive_texture, at, 0);
}
        floats[i] = bitcast<f32>(pack4x8unorm(texel));
    }
    return floats;
}

// A character's light: the ambient, the sun and up to three lights, which
// together multiply the texture in the display's own values.
fn actor_lit(in: VertexOutput, material: pbr_types::StandardMaterial) -> vec4<f32> {
    let tag = package::render::mesh_bindings::mesh[in.instance_index].tag;
    if tag == 0u || (material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_EMISSIVE_TEXTURE_BIT) == 0u {
        return material.base_color;
    }
    let normal = normalize(in.world_normal);
    var light = actor_floats(in, 0u, 0u).rgb;
    light += actor_floats(in, 1u, 0u).rgb * max(dot(normal, actor_floats(in, 1u, 1u).xyz), 0.0);
    for (var slot = 0u; slot < 3u; slot += 1u) {
        let row = (tag >> (slot * 10u)) & 1023u;
        if row >= 2u {
            let lamp = actor_floats(in, row, 0u);
            let way = lamp.xyz - in.world_position.xyz;
            let squared = max(dot(way, way), 0.0001);
            light += actor_floats(in, row, 1u).rgb * min(lamp.w / squared, 2.0)
                * max(dot(normal, way) / sqrt(squared), 0.0);
        }
    }
    let linear = material.base_color.rgb;
    let seen = select(1.055 * pow(linear, vec3(1.0 / 2.4)) - 0.055, linear * 12.92,
        linear <= vec3(0.0031308)) * saturate(light);
    return vec4<f32>(select(pow((seen + 0.055) / 1.055, vec3(2.4)), seen / 12.92,
        seen <= vec3(0.04045)), material.base_color.a);
}
}

@fragment
fn fragment(",
    },
];

/// Has a material draw the light of the character that wears it.
pub fn takes_light(material: &mut StandardMaterial) {
    material.emissive_texture = Some(LIGHTS);
}

/// Has every one of a model's materials draw its character's light.
///
/// # Panics
///
/// When a material isn't in the store.
pub fn take_light<'a>(
    primitives: impl IntoIterator<Item = &'a (Handle<Mesh>, Handle<StandardMaterial>)>,
    materials: &mut impl crate::staged::Store<StandardMaterial>,
) {
    for (_, material) in primitives {
        takes_light(&mut materials.get_mut(material.id()).expect("its own material"));
    }
}

/// Registers the lights' picture and what keeps it.
///
/// # Panics
///
/// When the app keeps no images yet.
pub fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<Assets<Image>>()
        .insert(LIGHTS.id(), picture(vec![0.0; ROW * ROWS]))
        .expect("a fixed id is always free");
    app.add_systems(
        Update,
        update
            .in_set(eq_client_state::Stage::Present)
            .after(crate::character::animate),
    );
}

fn picture(floats: Vec<f32>) -> Image {
    let size = |size: usize| u32::try_from(size).expect("a small picture");
    let mut image = Image::new(
        Extent3d {
            width: size(ROW),
            height: size(ROWS),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        floats.into_iter().flat_map(f32::to_le_bytes).collect(),
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::nearest();
    image
}

/// The rows of the picture for a zone's light and the lights in it.
fn rows(inputs: BaseInputs, lights: &[PassLight]) -> Vec<f32> {
    let vector = |[x, y, z]: [f32; 3], w: f32| [x, y, z, w];
    let ambient = std::array::from_fn(|channel| inputs.ambient[channel] + inputs.special[channel]);
    let (sun, toward) = inputs
        .sun
        .map_or(([0.0; 3], [0.0; 3]), |sun| (sun.rgb, sun.toward));
    let mut rows = Vec::with_capacity(ROW * ROWS);
    rows.extend([
        vector(ambient, 0.0),
        [0.0; 4],
        vector(sun, 0.0),
        vector(toward, 0.0),
    ]);
    rows.extend(lights.iter().flat_map(|light| {
        [
            vector(light.position, light.strength()),
            vector(light.rgb, 0.0),
        ]
    }));
    let mut rows = rows.concat();
    rows.resize(ROW * ROWS, 0.0);
    rows
}

/// The tag of a character standing at `at`: the three lights strongest there,
/// by radius over squared distance, however far they are (0x1000bb70).
fn tag(at: Vec3, lights: &[PassLight]) -> u32 {
    lighting::ranked(at.to_array(), lights)
        .enumerate()
        .fold(LIT, |tag, (slot, light)| {
            let row = u32::try_from(light + HEAD).expect("at most ten bits");
            tag | row << (u32::try_from(slot).expect("three slots") * SLOT)
        })
}

/// Whose light is worked out: the characters in the zone, not the figures the
/// windows and character select draw.
type Characters<'w, 's> = (
    Query<'w, 's, Entity, With<Player>>,
    Query<'w, 's, (&'static AnimatedCharacter, &'static Transform)>,
);

/// Lights the characters of a zone the zone light colours by vertex, and draws
/// those of any other by their textures alone.
pub fn update(
    mut commands: Commands,
    scene: Option<Res<SceneLights>>,
    nearby: Res<NearbyEntities>,
    (own, characters): Characters,
    children: Query<&Children>,
    mut drawn: Query<Option<&mut MeshTag>, With<Mesh3d>>,
    (mut images, mut written): (ResMut<Assets<Image>>, Local<Vec<f32>>),
) {
    let light = scene.as_ref().and_then(|scene| scene.actors());
    if let Some((inputs, lights)) = &light {
        let rows = rows(*inputs, lights);
        if *written != rows {
            if let Some(mut image) = images.get_mut(LIGHTS.id()) {
                *image = picture(rows.clone());
            }
            *written = rows;
        }
    }
    for root in own.iter().chain(nearby.rendered.values().copied()) {
        let Ok((character, transform)) = characters.get(root) else {
            continue;
        };
        let tag = light
            .as_ref()
            .map_or(0, |(_, lights)| tag(transform.translation, lights));
        let held = character
            .held
            .iter()
            .flatten()
            .filter_map(|held| children.get(held.entity).ok())
            .flatten()
            .copied();
        for part in character.parts.iter().map(|part| part.entity).chain(held) {
            match drawn.get_mut(part) {
                Ok(Some(mut kept)) if kept.value != tag => kept.value = tag,
                Ok(None) if tag != 0 => {
                    commands.entity(part).insert(MeshTag::new(tag));
                }
                _ => {}
            }
        }
    }
}

/// The most lights a tag can name.
pub(crate) const MOST: usize = ROWS - HEAD;

#[cfg(test)]
mod tests;
