struct Globals {
    viewport: vec2<f32>,
    scale: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> globals: Globals;

@group(0) @binding(1)
var atlas_tex: texture_2d<f32>;

@group(0) @binding(2)
var atlas_sampler: sampler;

struct QuadInstance {
    @location(0) rect: vec4<f32>,         // x, y, w, h (logical px)
    @location(1) bg_color: vec4<f32>,     // rgba
    @location(2) border_color: vec4<f32>, // rgba
    @location(3) params: vec4<f32>,       // radius, border_width, shadow_blur, mode (0=quad, 1=glyph, 2=shadow)
    @location(4) uv_rect: vec4<f32>,      // u0, v0, u1, v1
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) bg_color: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec2<f32>,
    @location(6) uv_rect: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: QuadInstance) -> VertexOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let corner = corners[vid];

    // Expand quad slightly for SDF AA / shadow blur (0 pad for 1:1 pixel glyphs & images)
    var pad = 1.0;
    if (inst.params.w > 0.5 && inst.params.w < 1.5) || (inst.params.w > 2.5 && inst.params.w < 3.5) {
        pad = 0.0;
    } else if inst.params.w > 1.5 && inst.params.w < 2.5 {
        pad = inst.params.z + 2.0;
    }
    let pos = inst.rect.xy - vec2<f32>(pad, pad) + corner * (inst.rect.zw + vec2<f32>(pad * 2.0, pad * 2.0));
    var world = pos;
    // Glyphs and text decoration lines share the CSS transform origin.
    if (inst.params.w == 1.0 || inst.params.w == -1.0) && inst.border_color.w != 1.0 {
        let origin = inst.border_color.xy;
        let p = pos - origin;
        let s = inst.border_color.z;
        let c = inst.border_color.w;
        world = origin + vec2<f32>(c*p.x - s*p.y, s*p.x + c*p.y);
    }
    let ndc_x = (world.x / globals.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (world.y / globals.viewport.y) * 2.0;

    var out: VertexOut;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.local_pos = pos - (inst.rect.xy + inst.rect.zw * 0.5);
    out.size = inst.rect.zw;
    out.bg_color = inst.bg_color;
    out.border_color = inst.border_color;
    out.params = inst.params;
    out.uv = mix(inst.uv_rect.xy, inst.uv_rect.zw, corner);
    out.uv_rect = inst.uv_rect;
    return out;
}

fn sdf_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let mode = in.params.w;

    // Mode 1: Text glyph from R8/RGBA8 atlas
    if mode > 0.5 && mode < 1.5 {
        let alpha = textureSampleLevel(atlas_tex, atlas_sampler, in.uv, 0.0).a;
        return vec4<f32>(in.bg_color.rgb, in.bg_color.a * alpha);
    }

    let half_size = in.size * 0.5;
    let radius = in.params.x;
    let dist = sdf_rounded_box(in.local_pos, half_size, radius);

    // Mode 2: Soft box shadow
    if mode > 1.5 && mode < 2.5 {
        let blur = max(in.params.z, 1.0);
        var alpha = 1.0 - smoothstep(-blur * 0.5, blur * 0.5, dist);
        let original_half = half_size - vec2<f32>(in.border_color.w);
        let original_dist = sdf_rounded_box(in.local_pos + in.border_color.yz, original_half, in.params.y);
        alpha *= smoothstep(-0.75, 0.75, original_dist);
        if in.uv_rect.z > 0.0 {
            let world_p = in.clip_pos.xy / globals.scale;
            let clip_d = sdf_rounded_box(world_p - in.uv_rect.xy, in.uv_rect.zw, in.border_color.x);
            alpha *= 1.0 - smoothstep(-0.75, 0.75, clip_d);
        }
        return vec4<f32>(in.bg_color.rgb, in.bg_color.a * alpha);
    }

    // Mode 0 / 3: Crisp SDF rounded rect + border or textured RGBA image
    let aa = fwidth(dist) * 0.75;
    let fill_alpha = 1.0 - smoothstep(-aa, aa, dist);
    if fill_alpha <= 0.001 {
        discard;
    }

    // Mode 4: Radial gradient clipped to rounded rect
    if mode > 3.5 && mode < 4.5 {
        var local_uv = (in.local_pos + half_size) / max(in.size, vec2<f32>(1.0));
        if in.params.z > 0.0 {
            let tile = vec2<f32>(in.params.z, in.params.z);
            local_uv = fract((in.local_pos + half_size) / tile);
        }
        let d = length((local_uv - in.uv_rect.xy) / max(in.uv_rect.zw, vec2<f32>(0.001)));
        let t = select(
            clamp(d / max(in.params.y, 0.001), 0.0, 1.0),
            smoothstep(-in.params.y - 0.03, -in.params.y + 0.03, d),
            in.params.y < 0.0
        );
        let col = mix(in.bg_color, in.border_color, t);
        return vec4<f32>(col.rgb, col.a * fill_alpha);
    }

    // Mode 5: Linear gradient clipped to rounded rect
    if mode > 4.5 {
        let local_uv = (in.local_pos + half_size) / max(in.size, vec2<f32>(1.0));
        let rad = in.params.y;
        let dir = vec2<f32>(sin(rad), -cos(rad));
        let raw_t = clamp(dot(local_uv - vec2<f32>(0.5, 0.5), dir) + 0.5, 0.0, 1.0);
        let s0 = in.uv_rect.x;
        let s1 = in.uv_rect.y;
        let t = select(clamp((raw_t - s0) / max(s1 - s0, 0.0001), 0.0, 1.0), step(s0, raw_t), abs(s1 - s0) < 0.001);
        let col = mix(in.bg_color, in.border_color, t);
        return vec4<f32>(col.rgb, col.a * fill_alpha);
    }

    // Mode 3: Textured RGBA image with SDF rounded-rect clipping
    if mode > 2.5 {
        let texel = textureSampleLevel(atlas_tex, atlas_sampler, in.uv, 0.0);
        return vec4<f32>(texel.rgb * in.bg_color.rgb, texel.a * in.bg_color.a * fill_alpha);
    }

    let border_w = in.params.y;
    var color = in.bg_color;
    if border_w > 0.0 {
        let inner_dist = dist + border_w;
        let border_t = smoothstep(-aa, aa, inner_dist);
        color = mix(in.bg_color, in.border_color, border_t);
    }

    return vec4<f32>(color.rgb, color.a * fill_alpha);
}
