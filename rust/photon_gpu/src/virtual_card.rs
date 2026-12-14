use photon_core::curve::{evaluate_circular_hue_curve, evaluate_curve, ExtrapolationMode};
use photon_core::schema::{EditDocument, LayerKind};
use photon_core::spectral::{
    band_wavelength, evaluate_sources_base_response, evaluate_sources_response, rec2020_to_spectrum, sample_visible_hue_spectrum,
    soften_emission_spectrum, spectral_basis, spectrum_to_rec2020, NUM_BANDS,
};

/// Evaluates the virtual 0.184 standard grey card through the baseline chromogenic stack
/// (absorption, filters, reflections, Curve A, Curve B, gain) without stray-light bypass or DIR
/// inhibition so enabling DIR inhibition or dragging stray-light tolerance never brightens or
/// jumps global frame brightness.
pub fn compute_virtual_grey_card_gain(doc: &EditDocument) -> f32 {
    let basis = spectral_basis();
    let incident = rec2020_to_spectrum([0.184, 0.184, 0.184]);
    let n_layers = doc.layers.len();

    let mut latent_spectra: Vec<[f32; NUM_BANDS]> = Vec::new();
    let mut layer_to_chromo: Vec<Option<usize>> = vec![None; n_layers];

    for (idx, layer) in doc.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        if let LayerKind::Chromogenic(_) = &layer.kind {
            layer_to_chromo[idx] = Some(latent_spectra.len());
            latent_spectra.push([0.0; NUM_BANDS]);
        }
    }

    if latent_spectra.is_empty() {
        return 1.0;
    }

    // Precompute spectral curves and per-layer band-normalized D65 reference energy
    let mut chromo_resp: Vec<Option<[f32; NUM_BANDS]>> = vec![None; n_layers];
    let mut chromo_ref_energy: Vec<f32> = Vec::with_capacity(latent_spectra.len());
    let mut filter_trans: Vec<Option<[f32; NUM_BANDS]>> = vec![None; n_layers];
    let mut has_any_reflection = false;

    for (idx, layer) in doc.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Chromogenic(ch) => {
                let base_resp = evaluate_sources_base_response(&ch.sources);
                let resp = evaluate_sources_response(&ch.sources);
                let ref_e: f32 =
                    (0..NUM_BANDS).map(|b| base_resp[b] * basis.d65[b]).sum::<f32>() * 0.5;
                chromo_ref_energy.push(ref_e.max(1e-6));
                chromo_resp[idx] = Some(resp);
            }
            LayerKind::Filter(fl) => {
                if fl.reflection > 1e-4 {
                    has_any_reflection = true;
                }
                let mut trans = [1.0_f32; NUM_BANDS];
                for (k, tr) in trans.iter_mut().enumerate() {
                    let abs_val = evaluate_curve(
                        &fl.filter_curve,
                        band_wavelength(k),
                        ExtrapolationMode::HorizontalClamp { min: 0.0, max: 1.0 },
                    );
                    *tr = (1.0 - abs_val).clamp(0.0, 1.0);
                }
                filter_trans[idx] = Some(trans);
            }
        }
    }

    // Exact per-interface wavefront traversal without stray-light bypass
    let max_bounces = if has_any_reflection { 3 } else { 0 };
    let mut pending_up = vec![[0.0_f32; NUM_BANDS]; n_layers];
    let mut pending_down = vec![[0.0_f32; NUM_BANDS]; n_layers];
    let mut going_down = true;

    for pass in 0..=max_bounces {
        if going_down {
            let mut beam = if pass == 0 {
                incident
            } else {
                [0.0_f32; NUM_BANDS]
            };
            let mut next_up = vec![[0.0_f32; NUM_BANDS]; n_layers];

            for idx in 0..n_layers {
                if idx > 0 {
                    for b in 0..NUM_BANDS {
                        beam[b] += pending_down[idx - 1][b];
                    }
                    pending_down[idx - 1] = [0.0; NUM_BANDS];
                }
                let layer = &doc.layers[idx];
                if !layer.visible {
                    continue;
                }
                match &layer.kind {
                    LayerKind::Chromogenic(ch) => {
                        let c_idx = layer_to_chromo[idx].unwrap();
                        let resp = chromo_resp[idx].as_ref().unwrap();
                        let alpha = ch.absorption.clamp(0.0, 1.0);
                        for k in 0..NUM_BANDS {
                            let abs_k = beam[k] * alpha * resp[k];
                            latent_spectra[c_idx][k] += abs_k;
                            beam[k] = (beam[k] - abs_k).max(0.0);
                        }
                    }
                    LayerKind::Filter(fl) => {
                        let trans = filter_trans[idx].as_ref().unwrap();
                        let refl = fl.reflection.clamp(0.0, 1.0);
                        for k in 0..NUM_BANDS {
                            let filtered = beam[k] * trans[k];
                            next_up[idx][k] += filtered * refl;
                            beam[k] = filtered * (1.0 - refl);
                        }
                    }
                }
            }
            pending_up = next_up;
        } else {
            let mut beam = [0.0_f32; NUM_BANDS];
            let mut next_down = vec![[0.0_f32; NUM_BANDS]; n_layers];

            for idx in (0..n_layers).rev() {
                if idx + 1 < n_layers {
                    for b in 0..NUM_BANDS {
                        beam[b] += pending_up[idx + 1][b];
                    }
                    pending_up[idx + 1] = [0.0; NUM_BANDS];
                }
                let layer = &doc.layers[idx];
                if !layer.visible {
                    continue;
                }
                match &layer.kind {
                    LayerKind::Chromogenic(ch) => {
                        let c_idx = layer_to_chromo[idx].unwrap();
                        let resp = chromo_resp[idx].as_ref().unwrap();
                        let alpha = ch.absorption.clamp(0.0, 1.0);
                        for k in 0..NUM_BANDS {
                            let abs_k = beam[k] * alpha * resp[k];
                            latent_spectra[c_idx][k] += abs_k;
                            beam[k] = (beam[k] - abs_k).max(0.0);
                        }
                    }
                    LayerKind::Filter(fl) => {
                        let trans = filter_trans[idx].as_ref().unwrap();
                        let refl = fl.reflection.clamp(0.0, 1.0);
                        for k in 0..NUM_BANDS {
                            let filtered = beam[k] * trans[k];
                            next_down[idx][k] += filtered * refl;
                            beam[k] = filtered * (1.0 - refl);
                        }
                    }
                }
            }
            pending_down = next_down;
        }

        let rem_energy: f32 = if going_down {
            pending_up.iter().flatten().sum()
        } else {
            pending_down.iter().flatten().sum()
        };
        if rem_energy < 0.002 * 0.184 {
            break;
        }
        going_down = !going_down;
    }

    let chromo_layers: Vec<&photon_core::schema::ChromogenicLayer> = doc
        .layers
        .iter()
        .filter(|l| l.visible)
        .filter_map(|l| match &l.kind {
            LayerKind::Chromogenic(c) => Some(c),
            LayerKind::Filter(_) => None,
        })
        .collect();

    let mut emitted_rec2020 = [0.0_f32; 3];
    for (j, ch) in chromo_layers.iter().enumerate() {
        let sum_s: f32 = latent_spectra[j].iter().sum();
        let e_norm = sum_s / chromo_ref_energy[j];
        if e_norm <= 1e-7 {
            continue;
        }
        let log_e_eff = (e_norm.max(1e-7) / 0.184).log2();
        let eff_ca = ch.effective_curve_a();
        let log_emit = evaluate_curve(&eff_ca, log_e_eff, ExtrapolationMode::Tangent);
        let eff_cb = ch.effective_curve_b();
        let hue_norm = evaluate_circular_hue_curve(&eff_cb, log_e_eff);

        let target_spec = sample_visible_hue_spectrum(hue_norm);
        let final_spec = soften_emission_spectrum(&target_spec, ch.output_softness);
        let rec_unit = spectrum_to_rec2020(&final_spec);
        let emit_scale = 0.184 * log_emit.clamp(-16.0, 16.0).exp2() * ch.gain.max(0.0);

        emitted_rec2020[0] += (rec_unit[0] * emit_scale).max(0.0);
        emitted_rec2020[1] += (rec_unit[1] * emit_scale).max(0.0);
        emitted_rec2020[2] += (rec_unit[2] * emit_scale).max(0.0);
    }

    let y_card = 0.26270021 * emitted_rec2020[0]
        + 0.67799807 * emitted_rec2020[1]
        + 0.05930172 * emitted_rec2020[2];

    if !y_card.is_finite() || y_card <= 1e-6 {
        1.0
    } else {
        (0.184 / y_card).clamp(1e-3, 1e3)
    }
}
