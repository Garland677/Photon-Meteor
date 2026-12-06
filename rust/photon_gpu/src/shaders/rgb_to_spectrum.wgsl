struct SpectralUniforms {
    // x: width, y: height, z: reserved, w: reserved
    dims_lut: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: SpectralUniforms;
@group(0) @binding(1) var<storage, read> in_rgb: array<vec4<f32>>;
// 192 floats: [0..32]=sR, [32..64]=sG, [64..96]=sB, [96..128]=pR, [128..160]=pG, [160..192]=pB
@group(0) @binding(2) var<storage, read> basis_table: array<f32>;
@group(0) @binding(3) var<storage, read> d65_spd: array<f32>;
@group(0) @binding(4) var<storage, read_write> out_spec: array<u32>;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = u32(u.dims_lut.x);
    let h = u32(u.dims_lut.y);
    if (gid.x >= w || gid.y >= h) { return; }
    let idx = gid.y * w + gid.x;

    let rgb = max(in_rgb[idx].rgb, vec3<f32>(0.0));
    let l_max = max(rgb.r, max(rgb.g, rgb.b));
    let out_base = idx * 16u;

    if (l_max <= 1e-7) {
        for (var p = 0u; p < 16u; p = p + 1u) {
            out_spec[out_base + p] = 0u;
        }
        return;
    }

    // Linear Rec.2020 -> Linear sRGB for smooth Mallett-Yuksel partition-of-unity upsampling
    let c_srgb = vec3<f32>(
         1.6604910 * rgb.r - 0.5876411 * rgb.g - 0.0728499 * rgb.b,
        -0.1245505 * rgb.r + 1.1328999 * rgb.g - 0.0083494 * rgb.b,
        -0.0181508 * rgb.r - 0.1005789 * rgb.g + 1.1187297 * rgb.b,
    );

    var rho_my: array<f32, 32>;
    var min_rho = 0.0;
    for (var b = 0u; b < 32u; b = b + 1u) {
        let v = c_srgb.r * basis_table[b]
            + c_srgb.g * basis_table[32u + b]
            + c_srgb.b * basis_table[64u + b];
        rho_my[b] = v;
        if (v < min_rho) {
            min_rho = v;
        }
    }

    if (min_rho >= 0.0) {
        for (var p = 0u; p < 16u; p = p + 1u) {
            let b0 = p * 2u;
            let b1 = b0 + 1u;
            let s0 = clamp(rho_my[b0] * d65_spd[b0], 0.0, 65000.0);
            let s1 = clamp(rho_my[b1] * d65_spd[b1], 0.0, 65000.0);
            out_spec[out_base + p] = pack2x16float(vec2<f32>(s0, s1));
        }
        return;
    }

    // Color-preserving convex blend with non-negative Rec.2020 primaries for wide-gamut colors
    var rho_20: array<f32, 32>;
    var blend = 0.0;
    for (var b = 0u; b < 32u; b = b + 1u) {
        let v20 = rgb.r * basis_table[96u + b]
            + rgb.g * basis_table[128u + b]
            + rgb.b * basis_table[160u + b];
        rho_20[b] = v20;
        if (rho_my[b] < 0.0) {
            let denom = max(v20 - rho_my[b], 1e-8);
            blend = max(blend, clamp(-rho_my[b] / denom, 0.0, 1.0));
        }
    }
    let inv_blend = 1.0 - blend;
    for (var p = 0u; p < 16u; p = p + 1u) {
        let b0 = p * 2u;
        let b1 = b0 + 1u;
        let r0 = max(inv_blend * rho_my[b0] + blend * rho_20[b0], 0.0);
        let r1 = max(inv_blend * rho_my[b1] + blend * rho_20[b1], 0.0);
        let s0 = clamp(r0 * d65_spd[b0], 0.0, 65000.0);
        let s1 = clamp(r1 * d65_spd[b1], 0.0, 65000.0);
        out_spec[out_base + p] = pack2x16float(vec2<f32>(s0, s1));
    }
}
