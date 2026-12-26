// One pane of glass, drawn into a texture of its own: shrink what is behind it, blur that, then
// bend it through the rounded edge. Colours are sRGB-encoded, as the window's are.
// The optics of the edge (a superellipse bevel, index 1.5) come from rune-fx (MIT), distort.wgsl.
// `sd_rounded` comes from Rune's clip.wgsl, which is put in front of this file.

struct Look {
    rect: vec4<f32>,       // the pane, x y w h in window pixels
    lens: vec4<f32>,       // the same, longer where it meets the window's edge or another bar
    radii: vec4<f32>,      // corners of `rect`
    lens_radii: vec4<f32>, // corners the light sees
    region: vec4<f32>,     // what may be read of the backdrop, x0 y0 x1 y1
    grid: vec4<f32>,       // blurred copy: origin in the window, pixels per cell, 1 / that
    cells: vec4<f32>,      // blurred copy: columns, rows, sigma in cells, _
    texel: vec4<f32>,      // 1 / size of the backdrop, 1 / size of the blurred copy
    place: vec4<f32>,      // window pixel of this texture's first texel, pixels per point, presence
    optics: vec4<f32>,     // bevel, depth, dispersion, magnification
    tone: vec4<f32>,       // darkest, brightest, colour kept, limit of the luminance
    light: vec4<f32>,      // rim to the light, rim away from it, dark outline, glow inside
    mode: vec4<f32>,       // dark theme 1, frost, frost at the rim, opacity of the whole pane
    taps: array<vec4<f32>, 4>, // the blur: offset in cells and weight, twice
    blur: vec4<f32>,       // weight of the middle, number of taps to each side, 1 to draw all of the lens, _
}

@group(0) @binding(0) var<uniform> g: Look;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var sharp: texture_2d<f32>;
@group(0) @binding(3) var soft: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// The backdrop at window position `p`, never outside what was copied.
fn behind(p: vec2<f32>, inset: f32) -> vec4<f32> {
    let q = clamp(p, g.region.xy + inset, max(g.region.zw - inset, g.region.xy + inset));
    return textureSampleLevel(sharp, smp, q * g.texel.xy, 0.0);
}

// Average of one cell. Cells are fixed to the window, so a pane that moves does not shimmer.
@fragment
fn fs_shrink(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let from = g.grid.xy + floor(pos.xy) * g.grid.z;
    let n = max(i32(g.grid.z) / 2, 1);
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < n; y++) {
        for (var x = 0; x < n; x++) {
            sum += behind(from + vec2<f32>(f32(x), f32(y)) * 2.0 + 1.0, 1.0);
        }
    }
    return sum / f32(n * n);
}

// Each tap lies between two cells, so the sampler reads both at once.
fn blur(at: vec2<f32>, dir: vec2<f32>) -> vec4<f32> {
    let first = 0.5 * g.texel.zw;
    let last = (g.cells.xy - 0.5) * g.texel.zw;
    let uv = at * g.texel.zw;
    let step = dir * g.texel.zw;
    var sum = g.blur.x * textureSampleLevel(soft, smp, uv, 0.0);
    for (var i = 0; i < i32(g.blur.y); i++) {
        let two = g.taps[i / 2];
        let tap = select(two.zw, two.xy, i % 2 == 0);
        sum += tap.y * textureSampleLevel(soft, smp, clamp(uv + step * tap.x, first, last), 0.0);
        sum += tap.y * textureSampleLevel(soft, smp, clamp(uv - step * tap.x, first, last), 0.0);
    }
    return sum;
}

@fragment
fn fs_across(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> { return blur(pos.xy, vec2<f32>(1.0, 0.0)); }

@fragment
fn fs_down(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> { return blur(pos.xy, vec2<f32>(0.0, 1.0)); }

// The blurred copy at window position `p`: a cubic B-spline from four samples, so cells never show.
fn frosted(p: vec2<f32>) -> vec4<f32> {
    let q = clamp((p - g.grid.xy) * g.grid.w, vec2<f32>(0.5), g.cells.xy - 0.5) - 0.5;
    let i = floor(q);
    let f = q - i;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = (1.0 - f) * (1.0 - f) * (1.0 - f) / 6.0;
    let w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
    let w3 = f3 / 6.0;
    let w2 = 1.0 - w0 - w1 - w3;
    let a = w0 + w1;
    let b = w2 + w3;
    let lo = max(i - 0.5 + w1 / a, vec2<f32>(0.5)) * g.texel.zw;
    let hi = min(i + 1.5 + w3 / b, g.cells.xy - 0.5) * g.texel.zw;
    let lo_uv = min(lo, (g.cells.xy - 0.5) * g.texel.zw);
    let hi_uv = max(hi, vec2<f32>(0.5) * g.texel.zw);
    return a.y * (a.x * textureSampleLevel(soft, smp, lo_uv, 0.0) + b.x * textureSampleLevel(soft, smp, vec2<f32>(hi_uv.x, lo_uv.y), 0.0))
         + b.y * (a.x * textureSampleLevel(soft, smp, vec2<f32>(lo_uv.x, hi_uv.y), 0.0) + b.x * textureSampleLevel(soft, smp, hi_uv, 0.0));
}

fn shape(p: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    let half = rect.zw * 0.5;
    return sd_rounded(p - rect.xy - half, half, radii);
}

// Sideways travel per unit of thickness through an edge that turns from upright to flat.
fn bend_at(t: f32) -> f32 {
    let u = clamp(1.0 - t, 0.0, 0.9999);
    let slope = u * u * pow(max(1.0 - u * u * u, 1e-6), -2.0 / 3.0);
    let tilt = atan(min(slope, 1e4));
    return tan(tilt - asin(sin(tilt) / 1.5));
}

fn luma(c: vec3<f32>) -> f32 { return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722)); }
fn to_light(c: vec3<f32>) -> vec3<f32> {
    let v = max(c, vec3<f32>(0.0));
    return select(pow((v + 0.055) / 1.055, vec3<f32>(2.4)), v / 12.92, v <= vec3<f32>(0.04045));
}

// The body: the brightness behind it squeezed into a narrow band, the hue kept. The luminance
// never passes `limit`, whatever is behind, so text on the pane stays readable.
fn body(c: vec3<f32>, limit: f32) -> vec3<f32> {
    let y = clamp(luma(c), 0.0, 1.0);
    let dark = g.mode.x > 0.5;
    var level = y;
    if (dark) { level = y * 1.6 / (y + 0.6); }
    let toned = clamp(mix(g.tone.x, g.tone.y, level) + (c - y) * g.tone.z, vec3<f32>(0.0), vec3<f32>(1.0));
    var l = to_light(toned);
    let have = luma(l);
    if (dark) { l = l * min(limit / max(have, 1e-4), 1.0); }
    else if (have < limit) { l = mix(l, vec3<f32>(1.0), clamp((limit - have) / max(1.0 - have, 1e-4), 0.0, 1.0)); }
    return srgb_encode(l);
}

fn gauss(x: f32, s: f32) -> f32 { return exp(-x * x / (2.0 * s * s)); }

// A fixed grain of half a step, against bands in the dark.
fn grain(p: vec2<f32>) -> f32 { return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715)))) - 0.5; }

@fragment
fn fs_lens(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = floor(pos.xy) + 0.5 + g.place.xy;
    let k = g.place.z;
    let there = g.place.w;
    // Frost and calm come before the bend, so words on the pane are readable early.
    let early = 1.0 - (1.0 - there) * (1.0 - there);
    let cover = clamp(0.5 - shape(p, g.rect, g.radii), 0.0, 1.0);
    if (cover <= 0.0) { return vec4<f32>(0.0); }

    let dark = g.mode.x > 0.5;
    let centre = g.rect.xy + g.rect.zw * 0.5;
    let at = centre + (p - centre) / mix(1.0, g.optics.w, there);
    let d = shape(p, g.lens, g.lens_radii);
    let depth = max(-d, 0.0);
    let t = clamp(depth / g.optics.x, 0.0, 1.0);

    // Most of a pane is flat and all frost: nothing bends there, and no light reaches it.
    if (t >= 0.999 && depth > 8.0 * k && g.mode.y * early >= 0.999 && g.blur.z < 0.5) {
        let f = frosted(at);
        let flat = f.rgb + (1.0 - f.a) * select(vec3<f32>(1.0), vec3<f32>(0.04), dark);
        let calm = body(flat, g.tone.w) + grain(p) / 255.0;
        return vec4<f32>(clamp(calm, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0) * (cover * g.mode.w);
    }

    let e = 0.75;
    let slope = vec2<f32>(
        shape(p + vec2<f32>(e, 0.0), g.lens, g.lens_radii) - shape(p - vec2<f32>(e, 0.0), g.lens, g.lens_radii),
        shape(p + vec2<f32>(0.0, e), g.lens, g.lens_radii) - shape(p - vec2<f32>(0.0, e), g.lens, g.lens_radii));
    let out = slope / max(length(slope), 1e-4);

    // Where the light that leaves here came in.
    let bend = -out * bend_at(t) * g.optics.y * there;

    // Six wavelengths along the bend: red bends least, blue most.
    var clear = vec4<f32>(0.0);
    var weights = vec3<f32>(0.0);
    for (var i = 0; i < 6; i++) {
        let s = (f32(i) + 0.5) / 3.0 - 1.0;
        let w = max(1.0 - abs(vec3<f32>(s) - vec3<f32>(-0.62, 0.0, 0.62)) * 1.35, vec3<f32>(0.0));
        let c = behind(at + bend * (1.0 + s * g.optics.z), 0.5);
        clear += vec4<f32>(c.rgb * w, c.a / 6.0);
        weights += w;
    }
    var c = clear.rgb / weights;
    var a = clear.a;
    let ice = g.mode.y * early * mix(g.mode.z, 1.0, smoothstep(0.05, 0.9, t));
    if (ice > 0.0) {
        let f = frosted(at + bend);
        c = mix(c, f.rgb, ice);
        a = mix(a, f.a, ice);
    }
    // In a layer that has nothing behind the pane, the pane is its own plain colour.
    c += (1.0 - a) * select(vec3<f32>(1.0), vec3<f32>(0.04), dark);

    // The body is calm; the edge, where no text stands, shows more of what it bends.
    let calm = smoothstep(0.0, 1.0, depth / min(g.optics.x, 7.0 * k));
    let limit = select(mix(g.tone.w * 0.55, g.tone.w, calm), mix(0.34, g.tone.w, calm), dark);
    let edge = mix(c, body(c, limit), select(0.35, 0.55, dark));
    c = mix(c, mix(edge, body(c, limit), calm), early);

    // Light on the edge. It comes from the top left.
    let pt = depth / k;
    let to_light_dir = vec2<f32>(-0.5, -0.866);
    let facing = max(dot(out, to_light_dir), 0.0);
    let away = max(-dot(out, to_light_dir), 0.0);
    let line = gauss(pt - 0.75, 0.42);
    let sheen = line * (g.light.x * (0.22 + 0.78 * facing * facing) + g.light.y * away * away * away)
              + gauss(pt - 1.6, 1.9) * g.light.x * 0.16 * facing * facing;
    let glow = gauss(t - 0.22, 0.12) * away * away * g.light.w;
    c = c * (1.0 - gauss(pt, 0.55) * g.light.z * there);
    c = c + (1.0 - c) * clamp((sheen + glow) * there, 0.0, 1.0);

    c = clamp(c + grain(p) / 255.0, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(c, 1.0) * (cover * g.mode.w);
}
