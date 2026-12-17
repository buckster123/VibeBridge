// VibeBridge Floating Overlay — 60fps Audio-Reactive Liquid-Mirror Plasma Orb (WGSL)
// Uniform contract (`docs/overlay-design.md` §3): 64 bytes (`4 × vec4<f32>`).

struct OrbUniforms {
    // (time_secs, mic_rms_smooth, coach_rms_smooth, vad_prob)
    time_env: vec4<f32>,
    // (sub_low, low_mid, high_mid, air_energy)
    bands: vec4<f32>,
    // (phase_id, staging_progress_0_to_1, emphasis_boost, flash_intensity)
    state_params: vec4<f32>,
    // (width_px, height_px, hover_0_to_1, muted_0_to_1)
    viewport: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: OrbUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// Fullscreen triangle — zero vertex buffers needed.
@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let clip = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    // Top-down normalized UV in [0, 1] matching wgpu viewport coordinates.
    out.uv = vec2<f32>(clip.x * 0.5 + 0.5, 0.5 - clip.y * 0.5);
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(123.34, 456.21));
    let d = dot(q, q + 45.32);
    return fract((q.x + q.y) * d);
}

fn noise2d(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u2 = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u2.x), mix(c, d, u2.x), u2.y);
}

fn fbm(p_in: vec2<f32>) -> f32 {
    var p = p_in;
    var val = 0.0;
    var amp = 0.52;
    let rot = mat2x2<f32>(0.80, -0.60, 0.60, 0.80);
    for (var i = 0; i < 4; i = i + 1) {
        val = val + amp * noise2d(p);
        p = rot * p * 2.02 + vec2<f32>(1.7, 9.2);
        amp = amp * 0.5;
    }
    return val;
}

fn phase_palette(phase: f32, emphasis: f32, muted: f32) -> array<vec3<f32>, 2> {
    // Primary core + secondary rim/plasma tint per VibeBridge phase.
    var c0 = vec3<f32>(0.34, 0.36, 0.96); // 0: Idle indigo
    var c1 = vec3<f32>(0.68, 0.42, 0.98);

    if (phase > 0.5 && phase < 1.5) {
        // 1: Listening (electric cyan -> molten orange-gold on [emphasis: high] shouting!)
        let calm0 = vec3<f32>(0.10, 0.78, 0.98);
        let calm1 = vec3<f32>(0.66, 0.32, 0.98);
        let hot0  = vec3<f32>(1.00, 0.44, 0.14);
        let hot1  = vec3<f32>(1.00, 0.84, 0.22);
        c0 = mix(calm0, hot0, emphasis);
        c1 = mix(calm1, hot1, emphasis);
    } else if (phase >= 1.5 && phase < 2.5) {
        // 2: Staging (1.2s interruptible grace window — glowing amber gold)
        c0 = vec3<f32>(0.98, 0.62, 0.14);
        c1 = vec3<f32>(1.00, 0.88, 0.36);
    } else if (phase >= 2.5 && phase < 3.5) {
        // 3: Coach Speaking (luminous aqua-teal + violet)
        c0 = vec3<f32>(0.16, 0.92, 0.78);
        c1 = vec3<f32>(0.42, 0.52, 1.00);
    } else if (phase >= 3.5 && phase < 4.5) {
        // 4: Worker Cooking (vibrant emerald orbital shimmer)
        c0 = vec3<f32>(0.14, 0.86, 0.48);
        c1 = vec3<f32>(0.34, 0.96, 0.82);
    } else if (phase >= 4.5) {
        // 5: Barge-In / Interrupting (crisp crimson shockwave)
        c0 = vec3<f32>(1.00, 0.22, 0.36);
        c1 = vec3<f32>(1.00, 0.54, 0.24);
    }

    if (muted > 0.5) {
        let lum0 = dot(c0, vec3<f32>(0.299, 0.587, 0.114));
        let lum1 = dot(c1, vec3<f32>(0.299, 0.587, 0.114));
        c0 = mix(vec3<f32>(lum0), vec3<f32>(0.28, 0.31, 0.40), 0.72);
        c1 = mix(vec3<f32>(lum1), vec3<f32>(0.44, 0.48, 0.58), 0.72);
    }

    return array<vec3<f32>, 2>(c0, c1);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let t = u.time_env.x;
    let mic_rms = u.time_env.y;
    let coach_rms = u.time_env.z;
    let vad = u.time_env.w;
    let energy = clamp(max(mic_rms, coach_rms), 0.0, 1.0);

    let phase = u.state_params.x;
    let staging_prog = u.state_params.y;
    let emphasis = u.state_params.z;
    let flash = u.state_params.w;

    let hover = u.viewport.z;
    let muted = u.viewport.w;

    // Centered aspect-corrected coordinates in [-1, 1], with +Y pointing UP.
    let aspect = u.viewport.x / max(u.viewport.y, 1.0);
    var p = (in.uv - vec2<f32>(0.5, 0.5)) * 2.0;
    p.y = -p.y;
    p.x = p.x * aspect;

    let r = length(p);
    let ang = atan2(p.x, p.y); // 0 at 12 o'clock, increases clockwise to +PI, wraps at -PI

    // Audio-reactive harmonic ripple around the orb contour.
    let wave = sin(ang * 3.0 + t * 2.6) * u.bands.x * 0.045
             + sin(ang * 5.0 - t * 3.8) * u.bands.y * 0.038
             + cos(ang * 8.0 + t * 5.2) * u.bands.z * 0.024
             + sin(ang * 13.0 - t * 7.0) * u.bands.w * 0.014;

    let breath = sin(t * 2.0) * 0.015;
    let orb_radius = 0.62 + breath + energy * 0.095 + hover * 0.025 + wave * (0.35 + vad * 0.85);
    let dist = r - orb_radius;

    let pal = phase_palette(phase, emphasis, muted);
    let c0 = pal[0];
    let c1 = pal[1];

    // Inside the glass liquid-mirror sphere: domain-warped FBM plasma.
    let speed = 0.45 + energy * 1.35 + select(0.0, 0.75, phase >= 3.5 && phase < 4.5);
    let swirl_ang = t * speed * 0.4 + r * 1.4;
    let cs = cos(swirl_ang);
    let sn = sin(swirl_ang);
    let rp = vec2<f32>(p.x * cs - p.y * sn, p.x * sn + p.y * cs);

    let q = vec2<f32>(
        fbm(rp * 2.4 + vec2<f32>(t * 0.35, -t * 0.25)),
        fbm(rp * 2.4 + vec2<f32>(-t * 0.28, t * 0.41) + vec2<f32>(5.2, 1.3)),
    );
    let plasma = fbm(rp * 2.8 + q * (1.35 + energy * 1.1));

    // Spherical normal approximation for specular mirror sheen + fresnel edge glow.
    let z = sqrt(max(0.0, 1.0 - clamp((r / max(orb_radius, 0.01)), 0.0, 1.0) * clamp((r / max(orb_radius, 0.01)), 0.0, 1.0)));
    let fresnel = pow(1.0 - z, 2.4);
    let spec_pos = normalize(vec3<f32>(-0.38, 0.48, 0.78));
    let nrm = normalize(vec3<f32>(p / max(orb_radius, 0.01), max(z, 0.05)));
    let spec = pow(max(dot(nrm, spec_pos), 0.0), 18.0);

    // Core dark-glass depth + vivid liquid plasma veins.
    let dark_base = vec3<f32>(0.05, 0.06, 0.11);
    var interior = mix(dark_base, mix(c0, c1, smoothstep(0.22, 0.78, plasma)), 0.55 + 0.45 * energy);
    interior = interior + mix(c0, c1, 0.5) * fresnel * (0.75 + 0.55 * energy + hover * 0.25);
    interior = interior + vec3<f32>(0.92, 0.96, 1.0) * spec * 0.48;

    // Subtle crisp orb fill mask with anti-aliased silhouette.
    let orb_mask = 1.0 - smoothstep(-0.025, 0.015, dist);

    // Outer ambient aura halo reacting to voice energy.
    let halo = exp(-max(dist, 0.0) * (5.2 - energy * 1.6)) * (0.34 + 0.48 * energy + hover * 0.14);
    let halo_col = mix(c0, c1, 0.5 + 0.5 * sin(ang * 2.0 + t * 1.8));

    // Worker-cooking rotating emerald orbital arc.
    var orbit_glow = 0.0;
    if (phase >= 3.5 && phase < 4.5) {
        let ring_d = abs(r - (orb_radius + 0.12));
        let sweep = fract((ang / 6.2831853) + 1.0 - fract(t * 0.65));
        let arc_mask = smoothstep(0.35, 0.0, sweep);
        orbit_glow = (1.0 - smoothstep(0.012, 0.036, ring_d)) * arc_mask * 0.95;
    }

    // Staging 1.2s draining amber countdown ring (starts at 12 o'clock, drains clockwise!).
    var countdown_glow = 0.0;
    if (staging_prog > 0.005) {
        let ring_d = abs(r - (orb_radius + 0.14));
        let cw_frac = fract((ang / 6.2831853) + 1.0); // 0.0 at 12 o'clock -> 1.0 clockwise
        let in_arc = step(cw_frac, staging_prog);
        countdown_glow = (1.0 - smoothstep(0.018, 0.042, ring_d)) * in_arc;
    }

    // Barge-in / Undo shockwave ring.
    var shock = 0.0;
    if (flash > 0.01) {
        let shock_r = orb_radius + (1.0 - flash) * 0.34;
        let shock_d = abs(r - shock_r);
        shock = (1.0 - smoothstep(0.01, 0.06, shock_d)) * flash * 1.1;
    }

    // Compose RGB + premultiplied alpha cleanly so Wayland/X11 transparent compositors render zero dark fringes!
    var rgb = halo_col * halo * (1.0 - orb_mask * 0.65)
            + interior * orb_mask
            + vec3<f32>(0.36, 1.0, 0.72) * orbit_glow
            + vec3<f32>(1.0, 0.80, 0.26) * countdown_glow
            + vec3<f32>(1.0, 0.30, 0.42) * shock;

    // Gentle radial vignette fade to pure 0 alpha before quad edge so the square viewport boundary is invisible.
    let edge_fade = 1.0 - smoothstep(0.84, 0.99, r);
    let alpha = clamp((orb_mask * 0.96 + halo * 0.85 + orbit_glow + countdown_glow + shock) * edge_fade, 0.0, 1.0);
    rgb = rgb * edge_fade;

    // Output premultiplied alpha for egui-wgpu blending.
    return vec4<f32>(rgb * alpha, alpha);
}
