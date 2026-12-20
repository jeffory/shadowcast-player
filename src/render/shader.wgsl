struct QuadUniforms {
    scale: vec2<f32>,
    offset: vec2<f32>,
    // Display filter (CRT / scanlines). `mode` 0 = off: plain sampling.
    lines: f32,              // scanlines across the picture
    scanline_strength: f32,  // 0..1
    mask_strength: f32,      // 0..1
    curvature: f32,          // barrel distortion amount, 0 = flat
    vignette: f32,           // edge darkening exponent, 0 = none
    glow: f32,               // halo from neighbouring texels, 0 = none
    mode: u32,
    mask_type: u32,          // 0 = aperture grille, 1 = shadow mask
    source_size: vec2<f32>,  // video texture size in texels
    line_px: f32,            // screen pixels per scanline
    _pad: f32,
    // Picture adjustments. `adjust` 0 = all neutral: skipped.
    brightness: f32,         // -1..1
    contrast: f32,           // -1..1
    saturation: f32,         // -1..1
    gamma: f32,              // 0.5..2, 1 = neutral
    temperature: f32,        // -1..1, cool..warm
    sharpen: f32,            // 0..1
    adjust: u32,
    _pad2: f32,
};

@group(1) @binding(0) var<uniform> uniforms: QuadUniforms;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_coords: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    // 6 vertices for a fullscreen quad (2 triangles)
    var positions = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
    );

    var tex_coords = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, 0.0),
    );

    var output: VertexOutput;
    output.position = vec4<f32>(positions[vertex_index] * uniforms.scale + uniforms.offset, 0.0, 1.0);
    output.tex_coords = tex_coords[vertex_index];
    return output;
}

@group(0) @binding(0) var video_texture: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;

// The video bytes are gamma-encoded and the texture/surface are *Unorm, so
// values pass through untouched. Filters darken and blend light, which only
// looks right in linear space: convert in, filter, convert back.
fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn to_gamma(c: vec3<f32>) -> vec3<f32> {
    return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
}

const LUMA = vec3<f32>(0.2126, 0.7152, 0.0722);

// Level-0 sampling has no uniform-control-flow requirement, so the filter
// and adjustment paths can branch freely. The texture has no mipmaps anyway.
fn fetch(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(video_texture, video_sampler, uv, 0.0).rgb;
}

// Colour adjustments, on gamma-encoded values like a TV's picture menu.
fn color_adjust(c: vec3<f32>) -> vec3<f32> {
    let u = uniforms;
    var col = c * vec3<f32>(1.0 + 0.1 * u.temperature, 1.0, 1.0 - 0.1 * u.temperature);
    col = col + vec3<f32>(u.brightness * 0.25);
    col = (col - 0.5) * (1.0 + u.contrast) + 0.5;
    col = mix(vec3<f32>(dot(col, LUMA)), col, 1.0 + u.saturation);
    col = pow(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / u.gamma));
    return col;
}

// Contrast-adaptive sharpening (the idea behind AMD FidelityFX CAS): the
// sharpening weight shrinks where the neighbourhood is already near black
// or white, which keeps edges crisp without bright/dark halos.
fn sample_sharp(uv: vec2<f32>) -> vec3<f32> {
    let c = fetch(uv);
    if (uniforms.sharpen <= 0.0) {
        return c;
    }
    let t = 1.0 / uniforms.source_size;
    let n = fetch(uv + vec2<f32>(0.0, -t.y));
    let s = fetch(uv + vec2<f32>(0.0, t.y));
    let e = fetch(uv + vec2<f32>(t.x, 0.0));
    let w = fetch(uv + vec2<f32>(-t.x, 0.0));
    let mn = min(c, min(min(n, s), min(e, w)));
    let mx = max(c, max(max(n, s), max(e, w)));
    let amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, vec3<f32>(1e-4)), vec3<f32>(0.0), vec3<f32>(1.0)));
    let wt = amp * (-0.2 * uniforms.sharpen);
    return clamp((c + (n + s + e + w) * wt) / (1.0 + 4.0 * wt), vec3<f32>(0.0), vec3<f32>(1.0));
}

// The picture at `uv` with sharpening and colour adjustments applied.
fn sample_adjusted(uv: vec2<f32>) -> vec3<f32> {
    if (uniforms.adjust == 0u) {
        return fetch(uv);
    }
    return color_adjust(sample_sharp(uv));
}

// Colour-adjusted (not sharpened) linear sample, for the glow's neighbours.
fn sample_linear(uv: vec2<f32>) -> vec3<f32> {
    if (uniforms.adjust == 0u) {
        return to_linear(fetch(uv));
    }
    return to_linear(color_adjust(fetch(uv)));
}

fn crt(in: VertexOutput) -> vec3<f32> {
    let u = uniforms;

    // Screen curvature: push coordinates outward towards the corners.
    var uv = in.tex_coords;
    if (u.curvature > 0.0) {
        let cc = uv * 2.0 - 1.0;
        uv = (cc * (1.0 + u.curvature * (cc.yx * cc.yx))) * 0.5 + 0.5;
    }
    let inside = all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0));

    var col = to_linear(sample_adjusted(uv));

    // Glow: a soft halo from four diagonal neighbours.
    if (u.glow > 0.0) {
        let t = 1.5 / u.source_size;
        let halo = (sample_linear(uv + vec2<f32>(t.x, t.y))
                  + sample_linear(uv + vec2<f32>(-t.x, t.y))
                  + sample_linear(uv + vec2<f32>(t.x, -t.y))
                  + sample_linear(uv + vec2<f32>(-t.x, -t.y))) * 0.25;
        col = col + halo * u.glow;
    }

    // Scanlines: a gaussian beam profile per line. Brighter pixels get a
    // wider beam, as on a real CRT, so highlights bloom into the gaps.
    if (u.scanline_strength > 0.0) {
        let f = fract(uv.y * u.lines) - 0.5;
        let lum = clamp(dot(col, LUMA), 0.0, 1.0);
        let width = mix(0.20, 0.36, lum);
        let beam = exp(-(f * f) / (2.0 * width * width));
        // Lines under ~2 screen pixels tall alias into moiré: fade them out.
        let fade = clamp((u.line_px - 1.5) / 1.5, 0.0, 1.0);
        let k = u.scanline_strength * fade;
        // Divide by the beam's average over a line so overall brightness
        // stays roughly constant.
        let avg = min(2.5066 * width, 1.0);
        col = col * mix(1.0, beam, k) / mix(1.0, avg, k);
    }

    // Phosphor mask, aligned to physical screen pixels.
    if (u.mask_strength > 0.0) {
        let px = vec2<u32>(in.position.xy);
        var idx = px.x % 3u;
        if (u.mask_type == 1u) {
            idx = (px.x + (px.y % 2u) * 2u) % 3u;
        }
        // Not `m[idx] = 1.0`: DirectX 12's FXC compiler rejects writes to a
        // vector component picked at runtime.
        let m = select(vec3<f32>(0.0), vec3<f32>(1.0), vec3<u32>(0u, 1u, 2u) == vec3<u32>(idx));
        let mask = mix(vec3<f32>(1.0), m, u.mask_strength);
        // One of three channels is lit: compensate the average loss.
        col = col * mask / (1.0 - u.mask_strength * 2.0 / 3.0);
    }

    // Vignette: darken towards the edges of the tube.
    if (u.vignette > 0.0) {
        let e = uv * (1.0 - uv);
        col = col * pow(clamp(e.x * e.y * 16.0, 0.0, 1.0), u.vignette);
    }

    return select(vec3<f32>(0.0), col, inside);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    if (uniforms.mode == 0u) {
        if (uniforms.adjust == 0u) {
            return textureSampleLevel(video_texture, video_sampler, in.tex_coords, 0.0);
        }
        return vec4<f32>(sample_adjusted(in.tex_coords), 1.0);
    }
    return vec4<f32>(to_gamma(crt(in)), 1.0);
}
