// Puts a finished pane where its slot is. `clip_alpha_stops` and `sd_rounded` come
// from Rune's clip.wgsl, which is put in front of this file.

struct Place {
    bounds: vec4<f32>,  // x0 y0 x1 y1 in window pixels
    target: vec4<f32>,  // window pixel of the target's first texel, size of the target
    clip: vec4<f32>,
    fade: vec4<u32>,
    from: vec4<f32>,    // window pixel of the texture's first texel, scroll-fade stops
    plain: vec4<f32>,   // a plain colour in place of the texture; w 0: the texture
    rect: vec4<f32>,
    radii: vec4<f32>,
}

@group(0) @binding(0) var<uniform> g: Place;
@group(0) @binding(1) var pane: texture_2d<f32>;

struct Out { @builtin(position) pos: vec4<f32>, @location(0) p: vec2<f32> }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let p = mix(g.bounds.xy, g.bounds.zw, corner);
    let at = (p - g.target.xy) / g.target.zw * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), p);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let seen = clip_alpha_stops(in.p, g.clip, g.fade, g.from.zw);
    if (g.plain.w > 0.0) {
        let half = g.rect.zw * 0.5;
        let cover = clamp(0.5 - sd_rounded(in.p - g.rect.xy - half, half, g.radii), 0.0, 1.0);
        return vec4<f32>(g.plain.rgb, 1.0) * (g.plain.w * cover * seen);
    }
    return textureLoad(pane, vec2<i32>(floor(in.p - g.from.xy)), 0) * seen;
}
