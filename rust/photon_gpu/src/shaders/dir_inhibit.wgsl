struct DirUniforms {
    // x: width, y: height, z: scalar_a (radius or gain), w: scalar_b (sigma or output_softness)
    dims_params: vec4<f32>,
    // x: curve_samples, y: x_min (-8.0), z: x_max (+8.0), w: weight_or_ref_energy
    curve_info: vec4<f32>,
    // x: is_self_flag (1.0 = self, 0.0 = inter), y: hue_lut_size (256.0), z: d65_sum, w: unused
    extra: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: DirUniforms;
@group(0) @binding(1) var<storage, read> latent_spec: array<u32>;
@group(0) @binding(2) var<storage, read_write> scalar_a: array<f32>;
@group(0) @binding(3) var<storage, read_write> scalar_b: array<f32>;
@group(0) @binding(4) var<storage, read_write> emitted_rec2020: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> curve_a_or_self_d: array<f32>;
@group(0) @binding(6) var<storage, read> curve_b_lut: array<f32>;
// Layout: [0..32]=cie_x_cal, [32..64]=cie_y_cal, [64..96]=cie_z_cal, [96..128]=d65_spd
@group(0) @binding(7) var<storage, read> cie_basis: array<f32>;
// Layout: [hue_idx * 32 + band] physical 32-band spectra covering all visible hues (incl. magenta)
@group(0) @binding(8) var<storage, read> hue_spec_lut: array<f32>;

fn eval_curve_a_tangent(x: f32) -> f32 {
    let n = u32(u.curve_info.x);
    let x_min = u.curve_info.y;
    let x_max = u.curve_info.z;
    let step = (x_max - x_min) / f32(n - 1u);
    if (x <= x_min) {
        let slope = (curve_a_or_self_d[1u] - curve_a_or_self_d[0u]) / step;
        return curve_a_or_self_d[0u] + slope * (x - x_min);
    }
    if (x >= x_max) {
        let slope = (curve_a_or_self_d[n - 1u] - curve_a_or_self_d[n - 2u]) / step;
        return curve_a_or_self_d[n - 1u] + slope * (x - x_max);
    }
    let pos = (x - x_min) / step;
    let i0 = min(u32(floor(pos)), n - 2u);
    return mix(curve_a_or_self_d[i0], curve_a_or_self_d[i0 + 1u], pos - f32(i0));
}

fn eval_curve_b_clamped(x: f32) -> f32 {
    let n = u32(u.curve_info.x);
    let x_min = u.curve_info.y;
    let x_max = u.curve_info.z;
    let step = (x_max - x_min) / f32(n - 1u);
    if (x <= x_min) {
        return curve_b_lut[0u];
    }
    if (x >= x_max) {
        return curve_b_lut[n - 1u];
    }
    let pos = (x - x_min) / step;
    let i0 = min(u32(floor(pos)), n - 2u);
    let h0 = curve_b_lut[i0];
    let h1 = curve_b_lut[i0 + 1u];
    var dh = h1 - h0;
    if (dh > 0.5) { dh = dh - 1.0; }
    if (dh < -0.5) { dh = dh + 1.0; }
    return fract(h0 + dh * (pos - f32(i0)) + 1.0);
}

// Computes gain-scaled, band-normalized physical Michaelis-Menten inhibitor release
// D_i = E_i / (E_i + 0.184) in [0, 1). Preserves natural optical highlight shoulder & crisp
// shadow response when adjusting input exposure while keeping Round 100 lossless shadow floor.
@compute @workgroup_size(8, 8, 1)
fn compute_inhibitor(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let spec_sum = bitcast<f32>(latent_spec[idx]);
    let ref_e = max(u.curve_info.w, 1e-9);
    let rel_gain = max(u.extra.w, 0.0);
    let e_norm = (spec_sum / ref_e) * rel_gain;
    scalar_a[idx] = e_norm / (e_norm + 0.184);
}

// Precomputed-weight separable 1D Gaussian blur (weights stored in curve_a_or_self_d[0..=radius],
// eliminating per-tap exp() across all resolutions).
@compute @workgroup_size(8, 8, 1)
fn scalar_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let radius = i32(u.dims_params.z);
    if (radius <= 0) {
        scalar_b[idx] = scalar_a[idx];
        return;
    }
    let row_off = gid.y * w;
    let w0 = curve_a_or_self_d[0u];
    var sum = scalar_a[idx] * w0;
    var wsum = w0;
    let max_x = i32(w) - 1;
    let gx = i32(gid.x);
    for (var d = 1; d <= radius; d = d + 1) {
        let wt = curve_a_or_self_d[u32(d)];
        let xl = u32(max(gx - d, 0));
        let xr = u32(min(gx + d, max_x));
        sum = sum + (scalar_a[row_off + xl] + scalar_a[row_off + xr]) * wt;
        wsum = wsum + 2.0 * wt;
    }
    scalar_b[idx] = sum / max(wsum, 1e-5);
}

@compute @workgroup_size(8, 8, 1)
fn scalar_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let radius = i32(u.dims_params.z);
    if (radius <= 0) {
        scalar_a[idx] = scalar_b[idx];
        return;
    }
    let w0 = curve_a_or_self_d[0u];
    var sum = scalar_b[idx] * w0;
    var wsum = w0;
    let max_y = i32(h) - 1;
    let gy = i32(gid.y);
    for (var d = 1; d <= radius; d = d + 1) {
        let wt = curve_a_or_self_d[u32(d)];
        let yu = u32(max(gy - d, 0));
        let yd = u32(min(gy + d, max_y));
        sum = sum + (scalar_b[yu * w + gid.x] + scalar_b[yd * w + gid.x]) * wt;
        wsum = wsum + 2.0 * wt;
    }
    scalar_a[idx] = sum / max(wsum, 1e-5);
}

// Exact-coverage 4x box downsample: scalar_a (sw x sh) -> scalar_b (dw x dh).
// dims_params = [sw, sh, dw, dh].
@compute @workgroup_size(8, 8, 1)
fn scalar_downsample_4x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.dims_params.x);
    let sh = u32(u.dims_params.y);
    let dw = u32(u.dims_params.z);
    let dh = u32(u.dims_params.w);
    if (gid.x >= dw || gid.y >= dh) { return; }
    let x0 = gid.x * 4u;
    let y0 = gid.y * 4u;
    let x1 = min(x0 + 4u, sw);
    let y1 = min(y0 + 4u, sh);
    var acc = 0.0;
    var cnt = 0.0;
    for (var y = y0; y < y1; y = y + 1u) {
        let row = y * sw;
        for (var x = x0; x < x1; x = x + 1u) {
            acc = acc + scalar_a[row + x];
            cnt = cnt + 1.0;
        }
    }
    scalar_b[gid.y * dw + gid.x] = acc / max(cnt, 1.0);
}

// Fixed-scale 4x center-aligned bilinear upsample: scalar_b (sw x sh) -> scalar_a (dw x dh).
// Uses exact 0.25 scale step so non-multiple-of-4 tile borders stay strictly aligned across seams.
// dims_params = [sw, sh, dw, dh].
@compute @workgroup_size(8, 8, 1)
fn scalar_upsample_4x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.dims_params.x);
    let sh = u32(u.dims_params.y);
    let dw = u32(u.dims_params.z);
    let dh = u32(u.dims_params.w);
    if (gid.x >= dw || gid.y >= dh) { return; }
    let fx = clamp((f32(gid.x) + 0.5) * 0.25 - 0.5, 0.0, f32(sw - 1u));
    let fy = clamp((f32(gid.y) + 0.5) * 0.25 - 0.5, 0.0, f32(sh - 1u));
    let x0 = u32(floor(fx));
    let y0 = u32(floor(fy));
    let x1 = min(x0 + 1u, sw - 1u);
    let y1 = min(y0 + 1u, sh - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let r0 = y0 * sw;
    let r1 = y1 * sw;
    let v00 = scalar_b[r0 + x0];
    let v10 = scalar_b[r0 + x1];
    let v01 = scalar_b[r1 + x0];
    let v11 = scalar_b[r1 + x1];
    let top = v00 + (v10 - v00) * tx;
    let bot = v01 + (v11 - v01) * tx;
    scalar_a[gid.y * dw + gid.x] = top + (bot - top) * ty;
}

// Accumulates threshold-gated, single-sided C1-softened DIR suppression from releaser i onto receiver j.
// u.extra.w = tolerance in [0, 1] sets trigger threshold tau = 1.0 - 0.95 * tolerance:
//   tolerance = 0 -> never triggers; higher tolerance -> triggers easily at lower releaser intensity.
// u.curve_info.w = strength in [0, 1] sets suppression depth within activated regions:
//   strength = 1 -> receiver emission scaled strictly by (1.0 - g_i) down to 0 in highlights.
@compute @workgroup_size(8, 8, 1)
fn accumulate_competitive(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let b_releaser = scalar_a[idx];
    let strength = clamp(u.curve_info.w, 0.0, 1.0);
    let tolerance = clamp(u.extra.w, 0.0, 1.0);
    if (strength <= 1e-5 || tolerance <= 1e-5) {
        return;
    }

    let tau = 1.0 - 0.95 * tolerance;
    let excess = max(b_releaser - tau, 0.0);
    if (excess <= 1e-6) {
        return;
    }
    // Single-sided C1 smooth knee from 0 at threshold to 1 at saturation
    let u_norm = clamp(excess / max(1.0 - tau, 0.05), 0.0, 1.0);
    let g = (u_norm * u_norm) / (u_norm * u_norm + (1.0 - u_norm) * 0.28 + 1e-6);
    let supp = clamp(strength * g, 0.0, 1.0);
    let old_s = clamp(scalar_b[idx], 0.0, 1.0);
    scalar_b[idx] = clamp(old_s + supp - old_s * supp, 0.0, 1.0);
}

// Accumulates Texture Activation inhibitor release directly (unblurred) onto receiver j's
// suppression buffer `scalar_b` via probabilistic union `old_s + supp - old_s * supp`.
// `scalar_a` holds per-pixel `tex_self` or `tex_inter` in [0, 1]; `u.curve_info.w` holds strength in [0, 1].
@compute @workgroup_size(8, 8, 1)
fn accumulate_texture_inhib(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let strength = clamp(u.curve_info.w, 0.0, 1.0);
    if (strength <= 1e-5) {
        return;
    }
    let m = clamp(scalar_a[idx], 0.0, 1.0);
    let supp = clamp(strength * m, 0.0, 1.0);
    if (supp <= 1e-6) {
        return;
    }
    let old_s = clamp(scalar_b[idx], 0.0, 1.0);
    scalar_b[idx] = clamp(old_s + supp - old_s * supp, 0.0, 1.0);
}

@compute @workgroup_size(8, 8, 1)
fn chromogenic_emit_accumulate(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_params.x);
    let h = u32(u.dims_params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let spec_sum = bitcast<f32>(latent_spec[idx]);

    let ref_e = max(u.curve_info.w, 1e-9);
    let e_norm = spec_sum / ref_e;
    if (e_norm <= 1e-10) {
        return;
    }
    let floor_t = clamp((e_norm - 1e-10) / (1e-8 - 1e-10), 0.0, 1.0);
    let floor_fade = floor_t * floor_t * (3.0 - 2.0 * floor_t);

    // Apply multiplicative DIR suppression factor `remain = 1 - suppression` on emission intensity.
    let remain = clamp(1.0 - scalar_b[idx], 0.0, 1.0);
    if (remain <= 1e-5) {
        return;
    }
    let log_e_eff = log2(max(e_norm, 1e-10) / 0.184);

    let gain = max(u.dims_params.z, 0.0);
    let log_emit = eval_curve_a_tangent(log_e_eff);
    let hue_norm = clamp(eval_curve_b_clamped(log_e_eff), 0.0, 1.0);

    // Sample pre-baked per-layer 256-entry softened Linear Rec.2020 LUT (`hue_spec_lut`).
    let hue_n = u32(max(u.extra.y, 2.0));
    let h_pos = hue_norm * f32(hue_n - 1u);
    let h0 = min(u32(floor(h_pos)), hue_n - 2u);
    let h1 = h0 + 1u;
    let ht = h_pos - f32(h0);
    let b0 = h0 * 4u;
    let b1 = h1 * 4u;

    let rec_unit = vec3<f32>(
        mix(hue_spec_lut[b0 + 0u], hue_spec_lut[b1 + 0u], ht),
        mix(hue_spec_lut[b0 + 1u], hue_spec_lut[b1 + 1u], ht),
        mix(hue_spec_lut[b0 + 2u], hue_spec_lut[b1 + 2u], ht),
    );
    let emit_scale = 0.184 * exp2(clamp(log_emit, -20.0, 20.0)) * gain * remain * floor_fade;
    let rec_emit = max(rec_unit * emit_scale, vec3<f32>(0.0));
    let prev = emitted_rec2020[idx].rgb;
    emitted_rec2020[idx] = vec4<f32>(prev + rec_emit, 1.0);
}
