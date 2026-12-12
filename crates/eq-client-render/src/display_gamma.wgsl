#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

struct DisplayGrade {
    exponent: f32,
    exposure: f32,
    saturation: f32,
    balance: mat3x3<f32>,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> grade: DisplayGrade;

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let original = textureSample(source, source_sampler, in.uv);
    // Match the normal view grading order: balance, exposure, saturation.
    let balanced = max(grade.balance * max(original.rgb, vec3(0.0)), vec3(0.0));
    let exposed = balanced * grade.exposure;
    let luminance = dot(exposed, vec3(0.2126, 0.7152, 0.0722));
    let graded = mix(vec3(luminance), exposed, grade.saturation);
    return vec4(pow(graded, vec3(grade.exponent)), original.a);
}
