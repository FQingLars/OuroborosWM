use super::*;

use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};

impl State {
    /// Preferred scale advertised to `wp_fractional_scale_v1` clients.
    ///
    /// The global config scale is uniform for now; per-output scale can follow
    /// once the compositor tracks which output a surface is primarily shown on.
    pub(super) fn preferred_scale(&self) -> f64 {
        self.outputs
            .first()
            .map(|output| output.info.scale)
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or(1.0)
    }
}

pub(super) fn apply_fractional_scale(surface: &WlSurface, scale: f64) {
    with_states(surface, |states| {
        with_fractional_scale(states, |fractional| {
            fractional.set_preferred_scale(scale);
        });
    });
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.preferred_scale();
        apply_fractional_scale(&surface, scale);
    }
}
