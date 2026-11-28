#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

struct Gamma {
    exponent: f32,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> gamma: Gamma;

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let original = textureSample(source, source_sampler, in.uv);
    return vec4(pow(max(original.rgb, vec3(0.0)), vec3(gamma.exponent)), original.a);
}
