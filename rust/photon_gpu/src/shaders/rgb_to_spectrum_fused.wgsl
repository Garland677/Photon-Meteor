struct FusedAbsorbUniforms {
    // x: width, y: height, z: n_layers (1..=8), w: px_count
    dims_layers: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: FusedAbsorbUniforms;
@group(0) @binding(1) var<storage, read> in_rgb: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> basis_table: array<f32>;
@group(0) @binding(3) var<storage, read> d65_spd: array<f32>;
// Packed per-layer effective absorption: layer_resps[c * 32 + b] = resp[b] * absorption
@group(0) @binding(4) var<storage, read> layer_resps: array<f32>;
// Single packed latent output buffer: out_latents[c * px_count + idx] = bitcast<u32>(absorbed_sum)
// Keeps total storage buffer bindings at 5 (strictly <= 8 WebGPU/Android Vulkan minimum limit).
@group(0) @binding(5) var<storage, read_write> out_latents: array<u32>;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_layers.x);
    let h = u32(u.dims_layers.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let n_layers = u32(u.dims_layers.z);
    let px_count = u32(u.dims_layers.w);
    let idx = gid.y * w + gid.x;

    let rgb = max(in_rgb[idx].rgb, vec3<f32>(0.0));
    let s_in = rgb.r + rgb.g + rgb.b;

    if (s_in <= 1e-8) {
        for (var c = 0u; c < n_layers; c = c + 1u) {
            out_latents[c * px_count + idx] = 0u;
        }
        return;
    }

    let rn = rgb.r / s_in;
    let gn = rgb.g / s_in;
    let one_m_r = clamp(1.0 - rn, 0.0, 1.0);
    let tx = one_m_r;
    let ty = clamp(gn / max(one_m_r, 1e-6), 0.0, 1.0);
    let fx = tx * 31.0;
    let fy = ty * 31.0;
    let ix0 = min(u32(floor(fx)), 30u);
    let iy0 = min(u32(floor(fy)), 30u);
    let dx = fx - f32(ix0);
    let dy = fy - f32(iy0);
    let w00 = (1.0 - dx) * (1.0 - dy);
    let w10 = dx * (1.0 - dy);
    let w01 = (1.0 - dx) * dy;
    let w11 = dx * dy;

    let i00 = (ix0 * 32u + iy0) * 32u;
    let i10 = ((ix0 + 1u) * 32u + iy0) * 32u;
    let i01 = (ix0 * 32u + (iy0 + 1u)) * 32u;
    let i11 = ((ix0 + 1u) * 32u + (iy0 + 1u)) * 32u;

    var beam: array<vec2<f32>, 16>;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let r0 = w00 * basis_table[i00 + b0]
            + w10 * basis_table[i10 + b0]
            + w01 * basis_table[i01 + b0]
            + w11 * basis_table[i11 + b0];
        let r1 = w00 * basis_table[i00 + b1]
            + w10 * basis_table[i10 + b1]
            + w01 * basis_table[i01 + b1]
            + w11 * basis_table[i11 + b1];
        let s0 = clamp(r0 * s_in * d65_spd[b0], 0.0, 65000.0);
        let s1 = clamp(r1 * s_in * d65_spd[b1], 0.0, 65000.0);
        beam[p] = vec2<f32>(s0, s1);
    }

    for (var c = 0u; c < n_layers; c = c + 1u) {
        let r_base = c * 32u;
        var absorbed_sum = 0.0;
        let is_last = (c + 1u == n_layers);
        for (var p = 0u; p < 16u; p = p + 1u) {
            let b0 = p * 2u;
            let b1 = b0 + 1u;
            let cur = beam[p];
            let r_vec = vec2<f32>(layer_resps[r_base + b0], layer_resps[r_base + b1]);
            let absorbed = cur * r_vec;
            absorbed_sum = absorbed_sum + absorbed.x + absorbed.y;
            if (!is_last) {
                beam[p] = max(cur - absorbed, vec2<f32>(0.0));
            }
        }
        out_latents[c * px_count + idx] = bitcast<u32>(clamp(absorbed_sum, 0.0, 2000000.0));
    }
}
