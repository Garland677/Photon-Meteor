struct LayerOpUniforms {
    // x: width, y: height, z: scalar_param (absorption / reflection / blur_radius), w: perm or blur_sigma
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: LayerOpUniforms;
@group(0) @binding(1) var<storage, read> spectral_param: array<f32>; // 96 floats for chromogenic: [0..32]=R, [32..64]=S_vis, [64..96]=R_vis
@group(0) @binding(2) var<storage, read_write> beam_spec: array<u32>;
@group(0) @binding(3) var<storage, read_write> aux_spec: array<u32>;
@group(0) @binding(4) var<storage, read> purity_buf: array<u32>;

@compute @workgroup_size(8, 8, 1)
fn chromogenic_stray_energy(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let base = idx * 16u;

    var e_w = 0.0;
    var e_stray = 0.0;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let beam = unpack2x16float(beam_spec[base + p]);
        let r_vis = vec2<f32>(spectral_param[64u + b0], spectral_param[64u + b1]);
        let s_vis = vec2<f32>(spectral_param[32u + b0], spectral_param[32u + b1]);
        e_w = e_w + beam.x * r_vis.x + beam.y * r_vis.y;
        e_stray = e_stray + beam.x * s_vis.x + beam.y * s_vis.y;
    }
    aux_spec[idx * 2u] = bitcast<u32>(e_w);
    aux_spec[idx * 2u + 1u] = bitcast<u32>(e_stray);
}

@compute @workgroup_size(8, 8, 1)
fn chromogenic_stray_purity(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let perm = clamp(u.params.z, 0.0, 1.0);
    let c_idx = gid.y * w + gid.x;

    let ce_w = bitcast<f32>(beam_spec[c_idx * 2u]);
    let ce_stray = bitcast<f32>(beam_spec[c_idx * 2u + 1u]);
    let c_log = log2(max(ce_w + ce_stray, 1e-6));

    var acc_w = 0.0;
    var acc_s = 0.0;
    var w_sum = 0.0;
    let inv_2sig_sp = 1.0 / (2.0 * 2.0 * 2.0);
    let inv_2sig_rg = 1.0 / (2.0 * 0.90 * 0.90);
    let rad = select(2, 1, u.params.w < 0.0);

    for (var dy = -rad; dy <= rad; dy = dy + 1) {
        let sy = u32(clamp(i32(gid.y) + dy, 0, i32(h) - 1));
        for (var dx = -rad; dx <= rad; dx = dx + 1) {
            let sx = u32(clamp(i32(gid.x) + dx, 0, i32(w) - 1));
            let n_idx = sy * w + sx;
            let ne_w = bitcast<f32>(beam_spec[n_idx * 2u]);
            let ne_s = bitcast<f32>(beam_spec[n_idx * 2u + 1u]);
            let n_log = log2(max(ne_w + ne_s, 1e-6));
            let dlog = n_log - c_log;
            let w_sp = exp(-f32(dx * dx + dy * dy) * inv_2sig_sp);
            let w_rg = exp(-dlog * dlog * inv_2sig_rg);
            let wt = w_sp * w_rg;
            acc_w = acc_w + ne_w * wt;
            acc_s = acc_s + ne_s * wt;
            w_sum = w_sum + wt;
        }
    }

    let avg_w = acc_w / max(w_sum, 1e-6);
    let avg_s = acc_s / max(w_sum, 1e-6);
    let raw_ref = u.params.w;
    let ref_e = max(abs(raw_ref), 1e-6);
    var bypass = 0.0;
    if (perm > 1e-5 && avg_s > 1e-7) {
        let eps_floor = 0.002 * ref_e;
        let r = avg_s / (avg_s + avg_w + eps_floor);
        let u_k = clamp(1.35 * r, 0.0, 1.0);
        let g = (u_k * u_k) / (u_k * u_k + (1.0 - u_k) * (1.0 - u_k) * 1.15 + 1e-6);
        bypass = clamp(perm * g, 0.0, 1.0);
    }
    aux_spec[c_idx] = bitcast<u32>(1.0 - bypass);
}

@compute @workgroup_size(8, 8, 1)
fn chromogenic_absorb(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let base = idx * 16u;
    let absorption = clamp(u.params.z, 0.0, 1.0);
    let use_purity = u.params.w > 0.5;
    let pure_factor = select(1.0, clamp(bitcast<f32>(purity_buf[idx]), 0.0, 1.0), use_purity);
    let lat_prev = bitcast<f32>(aux_spec[idx]);

    var absorbed_sum = 0.0;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let beam = unpack2x16float(beam_spec[base + p]);
        let r_vec = vec2<f32>(spectral_param[b0], spectral_param[b1]) * (absorption * pure_factor);
        let absorbed = beam * r_vec;
        let passed = max(beam - absorbed, vec2<f32>(0.0));
        absorbed_sum = absorbed_sum + absorbed.x + absorbed.y;
        beam_spec[base + p] = pack2x16float(passed);
    }
    aux_spec[idx] = bitcast<u32>(clamp(lat_prev + absorbed_sum, 0.0, 2000000.0));
}

@compute @workgroup_size(8, 8, 1)
fn beam_to_rec2020(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let base = idx * 16u;

    var xyz = vec3<f32>(0.0);
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let beam = unpack2x16float(beam_spec[base + p]);
        xyz.x = xyz.x + beam.x * spectral_param[b0] + beam.y * spectral_param[b1];
        xyz.y = xyz.y + beam.x * spectral_param[32u + b0] + beam.y * spectral_param[32u + b1];
        xyz.z = xyz.z + beam.x * spectral_param[64u + b0] + beam.y * spectral_param[64u + b1];
    }

    let rec_r = max(1.71665119 * xyz.x - 0.35567078 * xyz.y - 0.25336628 * xyz.z, 0.0);
    let rec_g = max(-0.66668435 * xyz.x + 1.61648124 * xyz.y + 0.01576855 * xyz.z, 0.0);
    let rec_b = max(0.01763986 * xyz.x - 0.04277061 * xyz.y + 0.94210312 * xyz.z, 0.0);
    aux_spec[idx * 4u] = bitcast<u32>(rec_r);
    aux_spec[idx * 4u + 1u] = bitcast<u32>(rec_g);
    aux_spec[idx * 4u + 2u] = bitcast<u32>(rec_b);
    aux_spec[idx * 4u + 3u] = bitcast<u32>(1.0);
}

@compute @workgroup_size(8, 8, 1)
fn filter_absorb(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;

    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let beam = unpack2x16float(beam_spec[base + p]);
        let trans = vec2<f32>(spectral_param[b0], spectral_param[b1]);
        beam_spec[base + p] = pack2x16float(max(beam * trans, vec2<f32>(0.0)));
    }
}

@compute @workgroup_size(8, 8, 1)
fn filter_split_reflect(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;
    let refl = clamp(u.params.z, 0.0, 1.0);
    let trans = 1.0 - refl;

    for (var p = 0u; p < 16u; p = p + 1u) {
        let beam = unpack2x16float(beam_spec[base + p]);
        let bounce = unpack2x16float(aux_spec[base + p]);
        let next_bounce = clamp(bounce + beam * refl, vec2<f32>(0.0), vec2<f32>(65000.0));
        beam_spec[base + p] = pack2x16float(beam * trans);
        aux_spec[base + p] = pack2x16float(next_bounce);
    }
}

@compute @workgroup_size(8, 8, 1)
fn spectral_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }

    let radius = i32(u.params.z);
    let dst_base = (gid.y * w + gid.x) * 16u;
    if (radius <= 0) {
        for (var p = 0u; p < 16u; p = p + 1u) {
            aux_spec[dst_base + p] = beam_spec[dst_base + p];
        }
        return;
    }

    // Round 121: Precomputed symmetric Gaussian weights in spectral_param[0..=radius]
    // (eliminating per-band per-tap exp()) + outer-tap/inner-band loop for contiguous 64B pixel bursts.
    let w0 = spectral_param[0u];
    var acc: array<vec2<f32>, 16>;
    for (var p = 0u; p < 16u; p = p + 1u) {
        acc[p] = unpack2x16float(beam_spec[dst_base + p]) * w0;
    }
    var wsum = w0;
    let gx = i32(gid.x);
    let max_x = i32(w) - 1;
    let row_off = gid.y * w;
    for (var d = 1; d <= radius; d = d + 1) {
        let wt = spectral_param[u32(d)];
        let xl = u32(max(gx - d, 0));
        let xr = u32(min(gx + d, max_x));
        let lb = (row_off + xl) * 16u;
        let rb = (row_off + xr) * 16u;
        for (var p = 0u; p < 16u; p = p + 1u) {
            acc[p] = acc[p] + (unpack2x16float(beam_spec[lb + p]) + unpack2x16float(beam_spec[rb + p])) * wt;
        }
        wsum = wsum + 2.0 * wt;
    }
    let inv_w = 1.0 / max(wsum, 1e-5);
    for (var p = 0u; p < 16u; p = p + 1u) {
        aux_spec[dst_base + p] = pack2x16float(clamp(acc[p] * inv_w, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

@compute @workgroup_size(8, 8, 1)
fn spectral_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }

    let radius = i32(u.params.z);
    let dst_base = (gid.y * w + gid.x) * 16u;
    if (radius <= 0) {
        for (var p = 0u; p < 16u; p = p + 1u) {
            beam_spec[dst_base + p] = aux_spec[dst_base + p];
        }
        return;
    }

    let w0 = spectral_param[0u];
    var acc: array<vec2<f32>, 16>;
    for (var p = 0u; p < 16u; p = p + 1u) {
        acc[p] = unpack2x16float(aux_spec[dst_base + p]) * w0;
    }
    var wsum = w0;
    let gy = i32(gid.y);
    let max_y = i32(h) - 1;
    for (var d = 1; d <= radius; d = d + 1) {
        let wt = spectral_param[u32(d)];
        let yu = u32(max(gy - d, 0));
        let yd = u32(min(gy + d, max_y));
        let ub = (yu * w + gid.x) * 16u;
        let db = (yd * w + gid.x) * 16u;
        for (var p = 0u; p < 16u; p = p + 1u) {
            acc[p] = acc[p] + (unpack2x16float(aux_spec[ub + p]) + unpack2x16float(aux_spec[db + p])) * wt;
        }
        wsum = wsum + 2.0 * wt;
    }
    let inv_w = 1.0 / max(wsum, 1e-5);
    for (var p = 0u; p < 16u; p = p + 1u) {
        beam_spec[dst_base + p] = pack2x16float(clamp(acc[p] * inv_w, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

@compute @workgroup_size(8, 8, 1)
fn buffer_add(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let a = unpack2x16float(beam_spec[base + p]);
        let b = unpack2x16float(aux_spec[base + p]);
        beam_spec[base + p] = pack2x16float(clamp(a + b, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Energy-conserving area-weighted downsample for scattering pyramid.
// Maps dst [0, dw] x [0, dh] strictly onto src [0, sw] x [0, sh] so odd dimensions
// never introduce cumulative centroid drift against spec_upsample_bilinear.
// params = [src_w, src_h, dst_w, dst_h], beam_spec = src, aux_spec = dst.
@compute @workgroup_size(8, 8, 1)
fn spec_downsample_2x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.params.x);
    let sh = u32(u.params.y);
    let dw = u32(u.params.z);
    let dh = u32(u.params.w);
    if (gid.x >= dw || gid.y >= dh) { return; }

    let scale_x = f32(sw) / f32(dw);
    let scale_y = f32(sh) / f32(dh);
    let x_start = f32(gid.x) * scale_x;
    let x_end = f32(gid.x + 1u) * scale_x;
    let y_start = f32(gid.y) * scale_y;
    let y_end = f32(gid.y + 1u) * scale_y;

    let ix0 = u32(floor(x_start));
    let iy0 = u32(floor(y_start));
    let inv_area = 1.0 / max(scale_x * scale_y, 1e-6);

    var wx: array<f32, 3>;
    var px: array<u32, 3>;
    for (var k = 0u; k < 3u; k = k + 1u) {
        let p = ix0 + k;
        px[k] = min(p, sw - 1u);
        let lo = max(x_start, f32(p));
        let hi = min(x_end, f32(p + 1u));
        wx[k] = max(0.0, hi - lo);
    }

    var wy: array<f32, 3>;
    var py: array<u32, 3>;
    for (var k = 0u; k < 3u; k = k + 1u) {
        let p = iy0 + k;
        py[k] = min(p, sh - 1u);
        let lo = max(y_start, f32(p));
        let hi = min(y_end, f32(p + 1u));
        wy[k] = max(0.0, hi - lo);
    }

    let dst = (gid.y * dw + gid.x) * 16u;
    for (var p = 0u; p < 16u; p = p + 1u) {
        var acc = vec2<f32>(0.0, 0.0);
        for (var ky = 0u; ky < 3u; ky = ky + 1u) {
            let wy_k = wy[ky];
            if (wy_k <= 0.0) { continue; }
            let row = py[ky] * sw;
            for (var kx = 0u; kx < 3u; kx = kx + 1u) {
                let w_xy = wx[kx] * wy_k;
                if (w_xy <= 0.0) { continue; }
                let src_idx = (row + px[kx]) * 16u + p;
                acc = acc + unpack2x16float(beam_spec[src_idx]) * w_xy;
            }
        }
        aux_spec[dst + p] = pack2x16float(clamp(acc * inv_area, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Bilinear upsample for scattering pyramid reconstruction.
// params = [src_w, src_h, dst_w, dst_h], beam_spec = src (coarse), aux_spec = dst (fine).
@compute @workgroup_size(8, 8, 1)
fn spec_upsample_bilinear(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.params.x);
    let sh = u32(u.params.y);
    let dw = u32(u.params.z);
    let dh = u32(u.params.w);
    if (gid.x >= dw || gid.y >= dh) { return; }

    let u_coord = (f32(gid.x) + 0.5) * f32(sw) / f32(dw) - 0.5;
    let v_coord = (f32(gid.y) + 0.5) * f32(sh) / f32(dh) - 0.5;
    let fx = clamp(u_coord, 0.0, f32(sw - 1u));
    let fy = clamp(v_coord, 0.0, f32(sh - 1u));
    let x0 = u32(floor(fx));
    let y0 = u32(floor(fy));
    let x1 = min(x0 + 1u, sw - 1u);
    let y1 = min(y0 + 1u, sh - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);

    let b00 = (y0 * sw + x0) * 16u;
    let b10 = (y0 * sw + x1) * 16u;
    let b01 = (y1 * sw + x0) * 16u;
    let b11 = (y1 * sw + x1) * 16u;
    let dst = (gid.y * dw + gid.x) * 16u;

    for (var p = 0u; p < 16u; p = p + 1u) {
        let p00 = unpack2x16float(beam_spec[b00 + p]);
        let p10 = unpack2x16float(beam_spec[b10 + p]);
        let p01 = unpack2x16float(beam_spec[b01 + p]);
        let p11 = unpack2x16float(beam_spec[b11 + p]);
        let top = mix(p00, p10, tx);
        let bot = mix(p01, p11, tx);
        aux_spec[dst + p] = pack2x16float(clamp(mix(top, bot, ty), vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Energy-conserving weighted spectral blend: beam_spec = w_beam * beam_spec + w_aux * aux_spec.
// params = [width, height, weight_beam, weight_aux]
@compute @workgroup_size(8, 8, 1)
fn spec_blend_weighted(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;
    let wb = u.params.z;
    let wa = u.params.w;

    for (var p = 0u; p < 16u; p = p + 1u) {
        let a = unpack2x16float(beam_spec[base + p]);
        let b = unpack2x16float(aux_spec[base + p]);
        beam_spec[base + p] = pack2x16float(clamp(a * wb + b * wa, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Sub-rect bilinear upsample + weighted accumulation from global low-res spectral buffer into tile/ROI.
// params = [src_w, src_h, dst_w, dst_h],
// spectral_param[0..6] = [u0, v0, u_span, v_span, weight_dst, weight_src],
// beam_spec = dst (read-modify-write), aux_spec = src (global low-res octave).
@compute @workgroup_size(8, 8, 1)
fn spec_upsample_roi_blend(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.params.x);
    let sh = u32(u.params.y);
    let dw = u32(u.params.z);
    let dh = u32(u.params.w);
    if (gid.x >= dw || gid.y >= dh) { return; }

    let u0 = spectral_param[0];
    let v0 = spectral_param[1];
    let u_span = spectral_param[2];
    let v_span = spectral_param[3];
    let w_dst = spectral_param[4];
    let w_src = spectral_param[5];

    let norm_u = u0 + ((f32(gid.x) + 0.5) / f32(dw)) * u_span;
    let norm_v = v0 + ((f32(gid.y) + 0.5) / f32(dh)) * v_span;
    let fx = clamp(norm_u * f32(sw) - 0.5, 0.0, f32(sw - 1u));
    let fy = clamp(norm_v * f32(sh) - 0.5, 0.0, f32(sh - 1u));
    let x0 = u32(floor(fx));
    let y0 = u32(floor(fy));
    let x1 = min(x0 + 1u, sw - 1u);
    let y1 = min(y0 + 1u, sh - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);

    let b00 = (y0 * sw + x0) * 16u;
    let b10 = (y0 * sw + x1) * 16u;
    let b01 = (y1 * sw + x0) * 16u;
    let b11 = (y1 * sw + x1) * 16u;
    let dst = (gid.y * dw + gid.x) * 16u;

    for (var p = 0u; p < 16u; p = p + 1u) {
        let p00 = unpack2x16float(aux_spec[b00 + p]);
        let p10 = unpack2x16float(aux_spec[b10 + p]);
        let p01 = unpack2x16float(aux_spec[b01 + p]);
        let p11 = unpack2x16float(aux_spec[b11 + p]);
        let top = mix(p00, p10, tx);
        let bot = mix(p01, p11, tx);
        let sampled = mix(top, bot, ty);
        var out_v = sampled * w_src;
        if (w_dst > 0.0) {
            out_v = unpack2x16float(beam_spec[dst + p]) * w_dst + out_v;
        }
        beam_spec[dst + p] = pack2x16float(clamp(out_v, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// C1 quadratic-linear soft-knee excess gate for relative-luminance scatter thresholding.
fn scatter_threshold_gate(y_pix: f32, y_thresh: f32, knee: f32) -> f32 {
    if (y_thresh <= 1e-9) {
        return 1.0;
    }
    let k = max(knee, 1e-6);
    let lo = y_thresh - k;
    let hi = y_thresh + k;
    var excess = 0.0;
    if (y_pix <= lo) {
        excess = 0.0;
    } else if (y_pix < hi) {
        let t = (y_pix - lo) / (2.0 * k);
        excess = t * t * k;
    } else {
        excess = y_pix - y_thresh;
    }
    return clamp(excess / max(y_pix, 1e-9), 0.0, 1.0);
}

// Extracts threshold-gated spectral scatter source into `aux_spec` while preserving chromaticity.
// params = [width, height, y_thresh, knee]; spectral_param[0..32] = cie_y_cal.
@compute @workgroup_size(8, 8, 1)
fn spec_extract_scatter_source(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;
    let y_thresh = u.params.z;
    let knee = u.params.w;

    var y_pix = 0.0;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let v = unpack2x16float(beam_spec[base + p]);
        y_pix = y_pix + v.x * spectral_param[b0] + v.y * spectral_param[b0 + 1u];
    }
    let gate = scatter_threshold_gate(max(y_pix, 0.0), y_thresh, knee);
    if (gate <= 1e-6) {
        for (var p = 0u; p < 16u; p = p + 1u) {
            aux_spec[base + p] = 0u;
        }
        return;
    }
    for (var p = 0u; p < 16u; p = p + 1u) {
        let v = unpack2x16float(beam_spec[base + p]);
        aux_spec[base + p] = pack2x16float(clamp(v * gate, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Energy-conserving threshold-gated scatter blend:
// beam_spec = beam_spec * (1 - w_scatter * gate(y_pix)) + aux_spec * w_scatter.
// params = [width, height, w_scatter, y_thresh]; spectral_param[0..32] = cie_y_cal, [32] = knee.
@compute @workgroup_size(8, 8, 1)
fn spec_scatter_threshold_blend(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let base = (gid.y * w + gid.x) * 16u;
    let w_scatter = u.params.z;
    let y_thresh = u.params.w;
    let knee = spectral_param[32u];

    var y_pix = 0.0;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let v = unpack2x16float(beam_spec[base + p]);
        y_pix = y_pix + v.x * spectral_param[b0] + v.y * spectral_param[b0 + 1u];
    }
    let gate = scatter_threshold_gate(max(y_pix, 0.0), y_thresh, knee);
    let wb = 1.0 - w_scatter * gate;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let a = unpack2x16float(beam_spec[base + p]);
        let b = unpack2x16float(aux_spec[base + p]);
        beam_spec[base + p] = pack2x16float(clamp(a * wb + b * w_scatter, vec2<f32>(0.0), vec2<f32>(65000.0)));
    }
}

// Single-wavelength illumination-invariant relative log-reflectance field for Texture Activation.
// u.params.z = log_p05_beam (= scene_dr.log_p05 + log2(spec_norm_scale)),
// u.params.w = log_span (= max(scene_dr.log_p995 - scene_dr.log_p05, 6.0)).
// spectral_param[96..128] holds exact linear-interpolated D65-normalized center-wavelength probe.
@compute @workgroup_size(8, 8, 1)
fn chromogenic_single_wl_b(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let base = idx * 16u;

    var e = 0.0;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let beam = unpack2x16float(beam_spec[base + p]);
        let pr = vec2<f32>(spectral_param[96u + b0], spectral_param[96u + b1]);
        e = e + beam.x * pr.x + beam.y * pr.y;
    }
    let e_pos = max(e, 0.0);
    let log_span = u.params.w;
    if (log_span > 1e-3) {
        let log_p05_beam = u.params.z;
        // Soft noise floor 1.5 EV below p05 prevents amplifying deep-shadow read noise into fake texture.
        let noise_floor = exp2(clamp(log_p05_beam - 1.5, -24.0, 8.0));
        let log_e = log2(e_pos + noise_floor);
        let b_act = clamp((log_e - log_p05_beam) / log_span, 0.0, 1.0);
        aux_spec[idx] = bitcast<u32>(b_act);
    } else {
        let b_act = clamp(e_pos / (e_pos + 0.184), 0.0, 1.0);
        aux_spec[idx] = bitcast<u32>(b_act);
    }
}

// Elementwise multiply of two f32-bitcast u32 scalar masks: aux_spec[idx] *= beam_spec[idx].
@compute @workgroup_size(8, 8, 1)
fn chromogenic_mul_factor(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.params.x);
    let h = u32(u.params.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;
    let a = bitcast<f32>(aux_spec[idx]);
    let b = bitcast<f32>(beam_spec[idx]);
    aux_spec[idx] = bitcast<u32>(clamp(a * b, 0.0, 1.0));
}

// Bilinearly upsamples a normalized sub-rectangle [rx0, ry0, rw, rh] from a GPU-resident
// global activation map in beam_spec (f32-bitcast u32, size src_w * src_h) onto aux_spec (w * h).
// spectral_param[0..6] = [src_w, src_h, rx0, ry0, rw, rh].
@compute @workgroup_size(8, 8, 1)
fn act_upsample_bilinear(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dw = u32(u.params.x);
    let dh = u32(u.params.y);
    if (gid.x >= dw || gid.y >= dh) { return; }
    let sw = max(u32(spectral_param[0]), 1u);
    let sh = max(u32(spectral_param[1]), 1u);
    let rx0 = spectral_param[2];
    let ry0 = spectral_param[3];
    let rw = spectral_param[4];
    let rh = spectral_param[5];
    let u_coord = rx0 + (f32(gid.x) + 0.5) / f32(dw) * rw;
    let v_coord = ry0 + (f32(gid.y) + 0.5) / f32(dh) * rh;
    let sx = clamp(u_coord * f32(sw) - 0.5, 0.0, f32(sw - 1u));
    let sy = clamp(v_coord * f32(sh) - 0.5, 0.0, f32(sh - 1u));
    let x0 = u32(floor(sx));
    let y0 = u32(floor(sy));
    let x1 = min(x0 + 1u, sw - 1u);
    let y1 = min(y0 + 1u, sh - 1u);
    let fx = sx - f32(x0);
    let fy = sy - f32(y0);
    let r0 = y0 * sw;
    let r1 = y1 * sw;
    let a00 = bitcast<f32>(beam_spec[r0 + x0]);
    let a10 = bitcast<f32>(beam_spec[r0 + x1]);
    let a01 = bitcast<f32>(beam_spec[r1 + x0]);
    let a11 = bitcast<f32>(beam_spec[r1 + x1]);
    let top = a00 + (a10 - a00) * fx;
    let bot = a01 + (a11 - a01) * fx;
    aux_spec[gid.y * dw + gid.x] = bitcast<u32>(clamp(top + (bot - top) * fy, 0.0, 1.0));
}
