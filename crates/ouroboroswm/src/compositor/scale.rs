use super::*;

use smithay::wayland::fractional_scale::{
    FractionalScaleHandler, FractionalScaleStateUserData, with_fractional_scale,
};

impl State {
    /// Preferred scale advertised to `wp_fractional_scale_v1` clients.
    ///
    /// The global config scale is uniform for now; per-output scale can follow
    /// once the compositor tracks which output a surface is primarily shown on.
    pub(crate) fn preferred_scale(&self) -> f64 {
        self.outputs
            .first()
            .map(|output| output.info.scale)
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or(1.0)
    }

    /// Physical buffer pixels per logical surface unit for `surface`.
    ///
    /// Only clients that bound `wp_fractional_scale_v1` scale their buffers by
    /// the advertised fraction; a core `wl_surface` client at the same output
    /// still commits at 1x unless it uses the integer `wl_output.scale`.
    pub(crate) fn surface_buffer_scale(&self, surface: &WlSurface) -> f32 {
        let fractional = with_states(surface, |states| {
            states
                .data_map
                .get::<FractionalScaleStateUserData>()
                .is_some()
        });
        if fractional {
            self.preferred_scale() as f32
        } else {
            1.0
        }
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
