struct InputUniforms {
    // x: width, y: height, z: exposure_mul (exp2(exposure_ev)), w: highlights
    dims_exp_hi: vec4<f32>,
    // x: shadows, y: curve_samples, z: luma_x_min (-6.0), w: luma_x_max (+6.0)
    sh_curve: vec4<f32>,
    // x: blur_radius_px, y: guided_epsilon, z: unused, w: unused
    blur: vec4<f32>,
    // Linear Rec.2020 3x3 Bradford chromatic adaptation white balance rows
    wb_row0: vec4<f32>,
    wb_row1: vec4<f32>,
    wb_row2: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: InputUniforms;
@group(0) @binding(1) var<storage, read> src_rgb: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> work_rgb: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> guide_a: array<vec2<f32>>;
@group(0) @binding(4) var<storage, read_write> guide_b: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read> luma_curve_lut: array<f32>;

fn rec2020_luma(c: vec3<f32>) -> f32 {
    return max(0.26270021 * c.r + 0.67799807 * c.g + 0.05930172 * c.b, 1e-9);
}

fn eval_luma_curve_tangent(x: f32) -> f32 {
    let n = u32(u.sh_curve.y);
    let x_min = u.sh_curve.z;
    let x_max = u.sh_curve.w;
    let step = (x_max - x_min) / f32(n - 1u);

    if (x <= x_min) {
        let slope = (luma_curve_lut[1u] - luma_curve_lut[0u]) / step;
        return luma_curve_lut[0u] + slope * (x - x_min);
    }
    if (x >= x_max) {
        let slope = (luma_curve_lut[n - 1u] - luma_curve_lut[n - 2u]) / step;
        return luma_curve_lut[n - 1u] + slope * (x - x_max);
    }
    let pos = (x - x_min) / step;
    let i0 = min(u32(floor(pos)), n - 2u);
    let t = pos - f32(i0);
    return mix(luma_curve_lut[i0], luma_curve_lut[i0 + 1u], t);
}

@compute @workgroup_size(8, 8, 1)
fn exposure_and_log(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_exp_hi.x);
    let h = u32(u.dims_exp_hi.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let raw_c = src_rgb[idx].rgb;
    let wb_c = vec3<f32>(
        dot(u.wb_row0.xyz, raw_c),
        dot(u.wb_row1.xyz, raw_c),
        dot(u.wb_row2.xyz, raw_c),
    );
    let exp_mul = u.dims_exp_hi.z;
    let rgb = max(wb_c * exp_mul, vec3<f32>(0.0));
    work_rgb[idx] = vec4<f32>(rgb, 1.0);

    let y = rec2020_luma(rgb);
    let log_y = log2(y / 0.184);
    guide_a[idx] = vec2<f32>(log_y, log_y * log_y);
    guide_b[idx] = vec2<f32>(1.0, 0.0);
}

@compute @workgroup_size(8, 8, 1)
fn box_blur_vec2_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_exp_hi.x);
    let h = u32(u.dims_exp_hi.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let radius = i32(u.blur.x);
    if (radius <= 0) {
        guide_b[idx] = guide_a[idx];
        return;
    }

    var sum = vec2<f32>(0.0, 0.0);
    for (var dx = -radius; dx <= radius; dx = dx + 1) {
        let sx = u32(clamp(i32(gid.x) + dx, 0, i32(w) - 1));
        sum = sum + guide_a[gid.y * w + sx];
    }
    let count = f32(2 * radius + 1);
    guide_b[idx] = sum / count;
}

@compute @workgroup_size(8, 8, 1)
fn box_blur_vec2_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_exp_hi.x);
    let h = u32(u.dims_exp_hi.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let radius = i32(u.blur.x);
    if (radius <= 0) {
        guide_a[idx] = guide_b[idx];
        return;
    }

    var sum = vec2<f32>(0.0, 0.0);
    for (var dy = -radius; dy <= radius; dy = dy + 1) {
        let sy = u32(clamp(i32(gid.y) + dy, 0, i32(h) - 1));
        sum = sum + guide_b[sy * w + gid.x];
    }
    let count = f32(2 * radius + 1);
    guide_a[idx] = sum / count;
}

@compute @workgroup_size(8, 8, 1)
fn guide_compute_ab(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_exp_hi.x);
    let h = u32(u.dims_exp_hi.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let m = guide_a[idx];
    let mean_i = m.x;
    let mean_ii = m.y;
    let var_i = max(mean_ii - mean_i * mean_i, 0.0);
    let eps = max(u.blur.y, 1e-4);
    let a = var_i / (var_i + eps);
    let b = (1.0 - a) * mean_i;
    guide_a[idx] = vec2<f32>(a, b);
}

@compute @workgroup_size(8, 8, 1)
fn apply_input_tone(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_exp_hi.x);
    let h = u32(u.dims_exp_hi.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let rgb = work_rgb[idx].rgb;
    let y_in = rec2020_luma(rgb);
    let log_y = log2(y_in / 0.184);

    // Round 184 (v1.3.4): Pure pointwise 32-stop 3-layer Restore expansion + user luma curve
    // pre-baked into luma_curve_lut via Raw Engineer's 3-layer additive energy-curve math.
    let curved_log = eval_luma_curve_tangent(log_y);
    let target_y = 0.184 * exp2(clamp(curved_log, -24.0, 24.0));
    let scale = clamp(target_y / y_in, 0.0, 16777216.0);

    work_rgb[idx] = vec4<f32>(max(rgb * scale, vec3<f32>(0.0)), 1.0);
}

// Exact-coverage 4x box downsample for Fast Guided Filter: guide_a (w x h) -> guide_b (sub_w x sub_h).
// u.dims_exp_hi.xy = (w, h), u.blur.zw = (sub_w, sub_h).
@compute @workgroup_size(8, 8, 1)
fn guide_downsample_4x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = u32(u.dims_exp_hi.x);
    let sh = u32(u.dims_exp_hi.y);
    let dw = u32(u.blur.z);
    let dh = u32(u.blur.w);
    if (gid.x >= dw || gid.y >= dh) { return; }
    let x0 = gid.x * 4u;
    let y0 = gid.y * 4u;
    let x1 = min(x0 + 4u, sw);
    let y1 = min(y0 + 4u, sh);
    var acc = vec2<f32>(0.0, 0.0);
    var cnt = 0.0;
    for (var y = y0; y < y1; y = y + 1u) {
        let row = y * sw;
        for (var x = x0; x < x1; x = x + 1u) {
            acc = acc + guide_a[row + x];
            cnt = cnt + 1.0;
        }
    }
    guide_b[gid.y * dw + gid.x] = acc / max(cnt, 1.0);
}
