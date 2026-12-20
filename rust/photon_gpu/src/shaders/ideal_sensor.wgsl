struct SensorUniforms {
    // x: src_w, y: src_h, z: out_w, w: out_h
    dims: vec4<f32>,
    // x: total_gain, y: dynamic_range_stops, z: resolution_scale, w: rotation_rad
    exposure_dr: vec4<f32>,
    // x: crop_left, y: crop_top, z: crop_width, w: crop_height
    crop_rect: vec4<f32>,
    // x: distortion_strength, y: color_space (0=sRGB, 1=P3, 2=Rec2020), z: quarter_turns (0..3), w: write_high_bit (>0.5 => write hdr & rgba16)
    geom_cs: vec4<f32>,
    // x: dist_cx, y: dist_cy, z: dist_kt0, w: dist_kt1
    dist_info: vec4<f32>,
    // x: sub_x0, y: sub_y0, z: sub_w, w: sub_h (source UV sub-rect, [0,0,1,1] for full frame)
    roi_xform: vec4<f32>,
    // x: full_sw (0 => use sw), y: full_sh (0 => use sh), z: dist_inscribe_zoom (<=0 => 1.0), w: target_mean_y (>0 => GPU Lock-Original auto-exposure)
    full_dims: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: SensorUniforms;
@group(0) @binding(1) var<storage, read> emitted_rec2020: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> dist_lut: array<f32>;
@group(0) @binding(3) var<storage, read_write> out_hdr_rec2020: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> out_rgba8: array<u32>;
@group(0) @binding(5) var<storage, read_write> out_rgba16: array<vec2<u32>>;

fn sample_emitted_bilinear(uv: vec2<f32>, sw: u32, sh: u32) -> vec3<f32> {
    let clamped = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let fx = clamped.x * f32(sw - 1u);
    let fy = clamped.y * f32(sh - 1u);
    let x0 = min(u32(floor(fx)), max(sw, 2u) - 2u);
    let y0 = min(u32(floor(fy)), max(sh, 2u) - 2u);
    let x1 = min(x0 + 1u, sw - 1u);
    let y1 = min(y0 + 1u, sh - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);

    let p00 = emitted_rec2020[y0 * sw + x0].rgb;
    let p10 = emitted_rec2020[y0 * sw + x1].rgb;
    let p01 = emitted_rec2020[y1 * sw + x0].rgb;
    let p11 = emitted_rec2020[y1 * sw + x1].rgb;
    return mix(mix(p00, p10, tx), mix(p01, p11, tx), ty);
}

fn catmull_rom_w(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>(
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    );
}

fn sample_emitted_catmull_rom(uv: vec2<f32>, sw: u32, sh: u32) -> vec3<f32> {
    let clamped = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let fx = clamped.x * f32(sw - 1u);
    let fy = clamped.y * f32(sh - 1u);
    let ix = i32(floor(fx));
    let iy = i32(floor(fy));
    let wx = catmull_rom_w(fx - f32(ix));
    let wy = catmull_rom_w(fy - f32(iy));
    let max_x = i32(sw) - 1;
    let max_y = i32(sh) - 1;

    var acc = vec3<f32>(0.0);
    for (var j = -1; j <= 2; j = j + 1) {
        let yy = u32(clamp(iy + j, 0, max_y));
        let wj = wy[j + 1];
        var row_acc = vec3<f32>(0.0);
        for (var i = -1; i <= 2; i = i + 1) {
            let xx = u32(clamp(ix + i, 0, max_x));
            row_acc = row_acc + emitted_rec2020[yy * sw + xx].rgb * wx[i + 1];
        }
        acc = acc + row_acc * wj;
    }
    return max(acc, vec3<f32>(0.0));
}

fn eval_distortion_uv(uv: vec2<f32>, sw: u32, sh: u32) -> vec2<f32> {
    let strength = u.geom_cs.x;
    if (abs(strength) <= 1e-6) {
        return uv;
    }
    let center = vec2<f32>(u.dist_info.x, u.dist_info.y);
    let aspect_w = f32(sw);
    let aspect_h = f32(sh);
    let max_dx = max(center.x, 1.0 - center.x) * aspect_w;
    let max_dy = max(center.y, 1.0 - center.y) * aspect_h;
    let max_r = max(sqrt(max_dx * max_dx + max_dy * max_dy), 1.0);

    let zoom_in = select(1.0, clamp(u.full_dims.z, 0.5, 1.0), u.full_dims.z > 1e-4);
    let eff_uv = center + (uv - center) * zoom_in;
    let delta_uv = eff_uv - center;
    let delta_px = vec2<f32>(delta_uv.x * aspect_w, delta_uv.y * aspect_h);
    let r_norm = clamp(length(delta_px) / max_r, 0.0, 1.0);

    let lut_len = arrayLength(&dist_lut);
    if (lut_len < 2u) {
        return uv;
    }
    let pos = r_norm * f32(lut_len - 1u);
    let i0 = min(u32(floor(pos)), lut_len - 2u);
    let raw_scale = mix(dist_lut[i0], dist_lut[i0 + 1u], pos - f32(i0));
    let scale = 1.0 + clamp(strength, 0.0, 1.5) * (raw_scale - 1.0);

    let kt0 = u.dist_info.z;
    let kt1 = u.dist_info.w;
    let r2 = r_norm * r_norm;
    let dt_x = 2.0 * kt0 * delta_uv.x * delta_uv.y + kt1 * (r2 + 2.0 * delta_uv.x * delta_uv.x);
    let dt_y = kt0 * (r2 + 2.0 * delta_uv.y * delta_uv.y) + 2.0 * kt1 * delta_uv.x * delta_uv.y;

    return center + delta_uv * scale + vec2<f32>(dt_x, dt_y) * strength;
}

// Neutral-anchored C1 display rendering transform:
// - 0.0 -> 0.0 (true deep black, zero grey lift)
// - 0.184 -> 0.184 display linear (exact 0.184 middle-grey anchor)
// - 1.0 -> clean bright white (~0.94 sRGB at default 11 EV), matching SOOC JPG look
// - >1.0 RAW HDR highlights roll off smoothly to 1.0 controlled by dynamic_range_stops
fn neutral_drt_channel(x_in: f32, dr_stops: f32) -> f32 {
    let x = max(x_in, 0.0);
    if (x <= 1e-9) {
        return 0.0;
    }
    let dr = clamp(dr_stops, 3.0, 32.0);
    let mid = 0.184;
    let head = 1.0 - mid; // 0.816
    // Smooth, monotonic latitude response across 3..32 EV anchored at default 11.0 EV
    var gamma: f32;
    if (dr <= 11.0) {
        gamma = 1.04 + (11.0 - dr) * 0.095; // 1.04 at 11 EV -> 1.80 at 3 EV
    } else {
        // Gentle midtone anchor (1.04 -> 0.90 across 11..32 EV) keeps midtones crisp & unwashed.
        gamma = clamp(1.04 - (dr - 11.0) * 0.0065, 0.90, 1.04);
    }
    if (x <= mid) {
        // Symmetric C1 log-latitude toe dual to the highlight shoulder:
        // - dr <= 11 EV: k_lo = 0 -> exact classic pow(x / mid, gamma)
        // - dr > 11 EV: smoothly opens deep-shadow latitude while keeping x=0 -> 0 (pure black)
        //   and exact C1 slope `gamma` at x = mid (unified feel across 3..32 EV, zero grey wash).
        let w = max(-log(x / mid), 0.0);
        let k_lo = max(dr - 11.0, 0.0) * 0.032;
        let w_eff = select(w, log(1.0 + k_lo * w) / k_lo, k_lo > 1e-4);
        return mid * exp(-gamma * w_eff);
    }
    // C1-continuous physical sensor highlight shoulder: slope at x = mid equals `gamma`,
    // expanding highlight latitude smoothly up to 32 EV without washing out midtones.
    let p = clamp(3.4 - (dr - 11.0) * 0.11, 1.35, 8.0);
    let u_raw = (gamma * (x - mid)) / head;
    let k_hi = max(dr - 11.0, 0.0) * 0.24;
    let u_val = select(u_raw, log(1.0 + k_hi * u_raw) / k_hi, k_hi > 1e-4);
    let shoulder = u_val / pow(1.0 + pow(u_val, p), 1.0 / p);
    return mid + head * shoulder;
}

// Smooth C1 ACES-style hyperbolic achromatic distance compression (AMPAS S-2021-001 family).
// Identity for in-gamut distances d <= 0.80 (preserving neutral grey, skin tones, and normal
// reflectances bit-for-bit); smoothly compresses wide-gamut Rec.2020 colors (including negative
// linear sRGB components) into (0, ach) with strictly positive derivative and zero hard-clip cliff.
fn compress_gamut_dist_c1(d: f32, t: f32) -> f32 {
    let span = 1.0 - t;
    let u = max(d - t, 0.0);
    return select(d, t + (span * u) / (span + u), d > t);
}

// Round 174: Run AgX Inset -> neutral_drt_channel -> AgX Outset directly in non-negative
// orthogonal Linear Rec.2020 space BEFORE target gamut mapping. This prevents unbounded HDR
// wide-gamut channels (e.g. a bright scattered red halo over a neutral background) from
// subtracting into negative sRGB/P3 cross-terms prior to tone mapping, eliminating color
// layering rings and preserving true wide-gamut P3/Rec.2020 saturation on export.
fn agx_drt_rec2020(rec2020_in: vec3<f32>, dr_stops: f32) -> vec3<f32> {
    let src = max(rec2020_in, vec3<f32>(0.0));

    // Exact row-normalized subtle Inset matrix (column-major in WGSL)
    // Rows: [0.92, 0.05, 0.03], [0.04, 0.92, 0.04], [0.02, 0.05, 0.93]
    let inset_m = mat3x3<f32>(
        vec3<f32>(0.92000000, 0.04000000, 0.02000000),
        vec3<f32>(0.05000000, 0.92000000, 0.05000000),
        vec3<f32>(0.03000000, 0.04000000, 0.93000000)
    );
    let inset = max(inset_m * src, vec3<f32>(0.0));

    let disp_lin = vec3<f32>(
        neutral_drt_channel(inset.r, dr_stops),
        neutral_drt_channel(inset.g, dr_stops),
        neutral_drt_channel(inset.b, dr_stops)
    );

    // Exact inverse Outset matrix of inset_m above (det = 0.783, column-major in WGSL)
    let outset_m = mat3x3<f32>(
        vec3<f32>(1.09016603, -0.04648787, -0.02094508),
        vec3<f32>(-0.05747126, 1.09195402, -0.05747126),
        vec3<f32>(-0.03269476, -0.04546616, 1.07841635)
    );
    return clamp(outset_m * disp_lin, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Single-step display-linear Rec.2020 -> target output gamut mapping with C1 hyperbolic
// achromatic distance compression:
//   cs == 0 (sRGB):       REC2020_TO_SRGB + C1 compression
//   cs == 1 (Display P3): REC2020_TO_P3   + C1 compression (preserves P3 wide gamut)
//   cs == 2 (Rec.2020):   direct passthrough (zero matrix overhead, full Rec.2020 gamut)
fn compress_display_gamut_c1(rgb: vec3<f32>, t_r: f32, t_g: f32, t_b: f32) -> vec3<f32> {
    let ach = max(rgb.r, max(rgb.g, rgb.b));
    if (ach <= 1e-7) {
        return vec3<f32>(0.0);
    }
    let inv_ach = 1.0 / ach;
    let dr = compress_gamut_dist_c1((ach - rgb.r) * inv_ach, t_r);
    let dg = compress_gamut_dist_c1((ach - rgb.g) * inv_ach, t_g);
    let db = compress_gamut_dist_c1((ach - rgb.b) * inv_ach, t_b);
    return clamp(vec3<f32>(ach * (1.0 - dr), ach * (1.0 - dg), ach * (1.0 - db)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn map_rec2020_to_target_cs(disp_rec2020: vec3<f32>, cs: u32) -> vec3<f32> {
    if (cs == 2u) {
        return clamp(disp_rec2020, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let y20 = clamp(0.26270021 * disp_rec2020.r + 0.67799807 * disp_rec2020.g + 0.05930172 * disp_rec2020.b, 0.0, 1.0);
    let y2 = y20 * y20;
    let hl = y2 / (y2 + 0.06);
    if (cs == 1u) {
        // Exact REC2020_TO_P3 (XYZ_TO_P3 * REC2020_TO_XYZ, row sums = 1.0)
        let p3 = vec3<f32>(
             1.3435783 * disp_rec2020.r - 0.2821797 * disp_rec2020.g - 0.0613986 * disp_rec2020.b,
            -0.0652975 * disp_rec2020.r + 1.0757879 * disp_rec2020.g - 0.0104904 * disp_rec2020.b,
             0.0028218 * disp_rec2020.r - 0.0195985 * disp_rec2020.g + 1.0167767 * disp_rec2020.b,
        );
        let t_r = 1.0 - (0.10 * hl);
        return compress_display_gamut_c1(p3, t_r, 0.985, 0.995);
    }
    // Exact REC2020_TO_SRGB (row sums = 1.0)
    let srgb = vec3<f32>(
         1.6604910 * disp_rec2020.r - 0.5876411 * disp_rec2020.g - 0.0728499 * disp_rec2020.b,
        -0.1245505 * disp_rec2020.r + 1.1328999 * disp_rec2020.g - 0.0083494 * disp_rec2020.b,
        -0.0181508 * disp_rec2020.r - 0.1005789 * disp_rec2020.g + 1.1187297 * disp_rec2020.b,
    );
    let t_r = 1.0 - (0.20 * hl);
    return compress_display_gamut_c1(srgb, t_r, 0.98, 0.99);
}

fn srgb_oetf(c: vec3<f32>) -> vec3<f32> {
    let lo = 12.92 * c;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

fn ign_tpdf(coord: vec2<f32>) -> f32 {
    let n0 = fract(52.9829189 * fract(dot(coord, vec2<f32>(0.06711056, 0.00583715))));
    let n1 = fract(52.9829189 * fract(dot(coord + vec2<f32>(1.7, 3.1), vec2<f32>(0.06711056, 0.00583715))));
    return (n0 - n1);
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.dims.x);
    let sh = u32(u.dims.y);
    let ow = u32(u.dims.z);
    let oh = u32(u.dims.w);
    if (gid.x >= ow || gid.y >= oh) { return; }

    let out_idx = gid.y * ow + gid.x;
    let out_uv = (vec2<f32>(gid.xy) + 0.5) / vec2<f32>(f32(ow), f32(oh));

    // Apply crop & fine straighten inside the 90-deg oriented frame, then inverse-rotate to source.
    let eff_sw = select(f32(sw), u.full_dims.x, u.full_dims.x > 0.5);
    let eff_sh = select(f32(sh), u.full_dims.y, u.full_dims.y > 0.5);
    let q = u32(round(u.geom_cs.z)) & 3u;
    let rot_dims = select(vec2<f32>(eff_sw, eff_sh), vec2<f32>(eff_sh, eff_sw), (q & 1u) == 1u);
    let crop_uv = u.crop_rect.xy + out_uv * u.crop_rect.zw;
    let rot_rad = u.exposure_dr.w;
    var orient_uv = crop_uv;
    if (abs(rot_rad) > 1e-6) {
        let aspect = rot_dims.x / max(rot_dims.y, 1.0);
        let p = vec2<f32>((crop_uv.x - 0.5) * aspect, crop_uv.y - 0.5);
        let cs_r = cos(rot_rad);
        let sn_r = sin(rot_rad);
        let rp = vec2<f32>(p.x * cs_r + p.y * sn_r, -p.x * sn_r + p.y * cs_r);
        orient_uv = vec2<f32>(rp.x / aspect + 0.5, rp.y + 0.5);
    }

    var base_uv = orient_uv;
    if (q == 1u) {
        // 90 deg CW: source (sx, sy) -> oriented (1 - sy, sx) => inverse: sx = oy, sy = 1 - ox
        base_uv = vec2<f32>(orient_uv.y, 1.0 - orient_uv.x);
    } else if (q == 2u) {
        base_uv = vec2<f32>(1.0 - orient_uv.x, 1.0 - orient_uv.y);
    } else if (q == 3u) {
        // 270 deg CW: source (sx, sy) -> oriented (sy, 1 - sx) => inverse: sx = 1 - oy, sy = ox
        base_uv = vec2<f32>(1.0 - orient_uv.y, orient_uv.x);
    }

    let full_sampled_uv = eval_distortion_uv(base_uv, u32(eff_sw), u32(eff_sh));
    let sub_org = u.roi_xform.xy;
    let sub_sz = max(u.roi_xform.zw, vec2<f32>(1e-5));
    let sampled_uv = (full_sampled_uv - sub_org) / sub_sz;

    // Physical pixel area integration when resolution_scale < 1.0
    let res_scale = clamp(u.exposure_dr.z, 0.1, 2.0);
    var rec2020 = vec3<f32>(0.0);
    if (res_scale < 0.98) {
        let step_uv = vec2<f32>(1.0 / max(f32(sw) * res_scale, 1.0), 1.0 / max(f32(sh) * res_scale, 1.0));
        var acc = vec3<f32>(0.0);
        for (var sy = -1; sy <= 1; sy = sy + 1) {
            for (var sx = -1; sx <= 1; sx = sx + 1) {
                let suv = sampled_uv + vec2<f32>(f32(sx), f32(sy)) * step_uv * 0.35;
                acc = acc + sample_emitted_bilinear(suv, sw, sh);
            }
        }
        rec2020 = acc / 9.0;
    } else if (abs(u.geom_cs.x) > 1e-6 || abs(rot_rad) > 1e-6 || u.roi_xform.z < 0.999 || u.roi_xform.w < 0.999) {
        rec2020 = sample_emitted_catmull_rom(sampled_uv, sw, sh);
    } else {
        rec2020 = sample_emitted_bilinear(sampled_uv, sw, sh);
    }

    var total_gain = max(u.exposure_dr.x, 1e-6);
    if (u.full_dims.w > 0.0) {
        var sum_p = 0.0;
        let total_px = max(out_hdr_rec2020[0].y, 1.0);
        for (var k = 0u; k < 64u; k = k + 1u) {
            sum_p = sum_p + out_hdr_rec2020[k].x;
        }
        let mean_p = sum_p / total_px;
        let mean_y = select(pow(mean_p, 1.0 / 0.6), 0.0, mean_p <= 0.0);
        let auto_g = select(1.0, clamp(u.full_dims.w / mean_y, 1e-6, 1e6), mean_y > 1e-9);
        total_gain = max(total_gain * auto_g, 1e-6);
    }
    let hdr_rec2020 = rec2020 * total_gain;
    let high_bit_flags = u32(max(u.geom_cs.w, 0.0) + 0.5);
    let write_rgba16 = (high_bit_flags & 1u) != 0u;
    let write_hdr = (high_bit_flags & 2u) != 0u;
    let write_gm_luma = (high_bit_flags & 4u) != 0u;
    if (write_hdr) {
        out_hdr_rec2020[out_idx] = vec4<f32>(hdr_rec2020, 1.0);
    }

    let dr_stops = u.exposure_dr.y;
    let disp_rec2020 = agx_drt_rec2020(hdr_rec2020, dr_stops);

    let cs = u32(u.geom_cs.y);
    let out_lin = map_rec2020_to_target_cs(disp_rec2020, cs);
    let out_encoded = srgb_oetf(out_lin);

    // Anti-banding TPDF dither for 8-bit quantization
    let dither = ign_tpdf(vec2<f32>(gid.xy)) * (1.0 / 255.0);
    let q8 = vec3<u32>(round(clamp(out_encoded + dither, vec3<f32>(0.0), vec3<f32>(1.0)) * 255.0));
    out_rgba8[out_idx] = q8.r | (q8.g << 8u) | (q8.b << 16u) | (0xFFu << 24u);

    if (write_gm_luma && !write_hdr) {
        let y_hdr = max(0.26270021 * hdr_rec2020.r + 0.67799807 * hdr_rec2020.g + 0.05930172 * hdr_rec2020.b, 0.0);
        var ly = vec3<f32>(0.2126, 0.7152, 0.0722);
        if (cs == 1u) {
            ly = vec3<f32>(0.22897, 0.69174, 0.07929);
        } else if (cs == 2u) {
            ly = vec3<f32>(0.26270, 0.67800, 0.05930);
        }
        let y_sdr = max(dot(out_lin, ly), 0.0);
        out_hdr_rec2020[out_idx] = vec4<f32>(y_hdr, y_sdr, 0.0, 0.0);
    }

    if (write_rgba16) {
        let q16 = vec3<u32>(round(clamp(out_encoded, vec3<f32>(0.0), vec3<f32>(1.0)) * 65535.0));
        out_rgba16[out_idx] = vec2<u32>(q16.r | (q16.g << 16u), q16.b | (0xFFFFu << 16u));
    }
}

// Reduces per-pixel (y_hdr, y_sdr) stored in `out_hdr_rec2020` for the current output tile
// into the tile's disjoint GainMapGrid cells stored in `out_rgba16` as bitcast<u32>(f32) pairs.
// Uniform packing for this pass:
//   u.dims      = [tile_w, tile_h, sub_gw, sub_gh]
//   u.crop_rect = [full_ow, full_oh, full_gw, full_gh]
//   u.roi_xform = [tile_ox0, tile_oy0, gx0, gy0]
@compute @workgroup_size(8, 8, 1)
fn gain_map_reduce(@builtin(global_invocation_id) gid: vec3<u32>) {
    let tile_w = u32(u.dims.x);
    let tile_h = u32(u.dims.y);
    let sub_gw = u32(u.dims.z);
    let sub_gh = u32(u.dims.w);
    if (gid.x >= sub_gw || gid.y >= sub_gh) { return; }

    let full_ow = max(u32(u.crop_rect.x), 1u);
    let full_oh = max(u32(u.crop_rect.y), 1u);
    let full_gw = max(u32(u.crop_rect.z), 1u);
    let full_gh = max(u32(u.crop_rect.w), 1u);
    let tile_ox0 = u32(u.roi_xform.x);
    let tile_oy0 = u32(u.roi_xform.y);
    let gx = u32(u.roi_xform.z) + gid.x;
    let gy = u32(u.roi_xform.w) + gid.y;

    let x0_g = (gx * full_ow) / full_gw;
    let x1_g = min(max(((gx + 1u) * full_ow) / full_gw, x0_g + 1u), full_ow);
    let y0_g = (gy * full_oh) / full_gh;
    let y1_g = min(max(((gy + 1u) * full_oh) / full_gh, y0_g + 1u), full_oh);

    let lx0 = select(0u, x0_g - tile_ox0, x0_g >= tile_ox0);
    let lx1 = min(select(0u, x1_g - tile_ox0, x1_g >= tile_ox0), tile_w);
    let ly0 = select(0u, y0_g - tile_oy0, y0_g >= tile_oy0);
    let ly1 = min(select(0u, y1_g - tile_oy0, y1_g >= tile_oy0), tile_h);

    var sum_h = 0.0;
    var sum_s = 0.0;
    var cnt = 0u;
    for (var y = ly0; y < ly1; y = y + 1u) {
        let row_off = y * tile_w;
        for (var x = lx0; x < lx1; x = x + 1u) {
            let v = out_hdr_rec2020[row_off + x];
            sum_h = sum_h + v.x;
            sum_s = sum_s + v.y;
            cnt = cnt + 1u;
        }
    }
    let inv = 1.0 / f32(max(cnt, 1u));
    out_rgba16[gid.y * sub_gw + gid.x] = vec2<u32>(bitcast<u32>(sum_h * inv), bitcast<u32>(sum_s * inv));
}

var<workgroup> wg_hist_atomic: array<atomic<u32>, 256>;
var<workgroup> wg_hist_sum: array<u32, 256>;
var<workgroup> wg_cap_y: f32;
var<workgroup> wg_luma_acc: array<f32, 256>;

// Pass A of scale-invariant P98-Winsorized power-mean (p=0.6) metering:
// Builds a 256-bin log2(Y) histogram over [-24, +24] EV per workgroup (zero global atomics)
// and writes the 64 x 256 partial counts into `out_rgba8` (bound to `luma_hist_buf`).
@compute @workgroup_size(256, 1, 1)
fn luma_hist_reduce(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    atomicStore(&wg_hist_atomic[lid.x], 0u);
    workgroupBarrier();

    let total_px = u32(max(u.dims.x * u.dims.y, 0.0));
    let stride = max(nwg.x * 256u, 256u);
    var i = gid.x;
    loop {
        if (i >= total_px) { break; }
        let p = emitted_rec2020[i].rgb;
        let y = max(0.26270021 * p.r + 0.67799807 * p.g + 0.05930172 * p.b, 0.0);
        let ev = select(clamp(log2(y), -24.0, 23.9999), -24.0, y <= 5.9604645e-8);
        let bin = min(u32(floor((ev + 24.0) * (256.0 / 48.0))), 255u);
        atomicAdd(&wg_hist_atomic[bin], 1u);
        i = i + stride;
    }
    workgroupBarrier();

    out_rgba8[wid.x * 256u + lid.x] = atomicLoad(&wg_hist_atomic[lid.x]);
}

// Pass B of scale-invariant P98-Winsorized power-mean (p=0.6) metering:
// Merges the 64 partial histograms from `out_rgba8`, computes linearly interpolated P98 cap `cap_y`,
// and reduces `pow(min(y, cap_y), 0.6)` into `out_hdr_rec2020[wid.x]`.
@compute @workgroup_size(256, 1, 1)
fn luma_reduce(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let total_px = u32(max(u.dims.x * u.dims.y, 0.0));
    var bin_cnt = 0u;
    for (var w = 0u; w < 64u; w = w + 1u) {
        bin_cnt = bin_cnt + out_rgba8[w * 256u + lid.x];
    }
    wg_hist_sum[lid.x] = bin_cnt;
    workgroupBarrier();

    if (lid.x == 0u) {
        var cap_y = 1.0;
        if (total_px > 0u) {
            let p98_target = max(f32(total_px) * 0.98, 1.0);
            var cum = 0.0;
            for (var b = 0u; b < 256u; b = b + 1u) {
                let c = f32(wg_hist_sum[b]);
                let next_cum = cum + c;
                if (next_cum >= p98_target || b == 255u) {
                    let frac = clamp((p98_target - cum) / max(c, 1.0), 0.0, 1.0);
                    let ev_p98 = -24.0 + (f32(b) + frac) * (48.0 / 256.0);
                    cap_y = exp2(ev_p98);
                    break;
                }
                cum = next_cum;
            }
        }
        wg_cap_y = max(cap_y, 1e-9);
    }
    workgroupBarrier();

    let cap_y = wg_cap_y;
    let stride = max(nwg.x * 256u, 256u);
    var sum_p = 0.0;
    var i = gid.x;
    loop {
        if (i >= total_px) { break; }
        let p = emitted_rec2020[i].rgb;
        let y = max(0.26270021 * p.r + 0.67799807 * p.g + 0.05930172 * p.b, 0.0);
        let y_c = min(y, cap_y);
        sum_p = sum_p + select(pow(y_c, 0.6), 0.0, y_c <= 0.0);
        i = i + stride;
    }
    wg_luma_acc[lid.x] = sum_p;
    workgroupBarrier();

    var s = 128u;
    loop {
        if (s == 0u) { break; }
        if (lid.x < s) {
            wg_luma_acc[lid.x] = wg_luma_acc[lid.x] + wg_luma_acc[lid.x + s];
        }
        workgroupBarrier();
        s = s >> 1u;
    }

    if (lid.x == 0u) {
        out_hdr_rec2020[wid.x] = vec4<f32>(wg_luma_acc[0], f32(total_px), 0.0, 0.0);
    }
}
