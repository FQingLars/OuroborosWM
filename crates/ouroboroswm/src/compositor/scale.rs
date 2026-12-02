use super::*;

use smithay::wayland::fractional_scale::{
    FractionalScaleHandler, FractionalScaleStateUserData, with_fractional_scale,
};

impl State {
    /// Preferred scale advertised to `wp_fractional_scale_v1` clients when the
    /// surface is not mapped to any output yet.
    pub(crate) fn preferred_scale(&self) -> f64 {
        self.outputs
            .first()
            .map(|output| output.info.scale)
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or(1.0)
    }

    /// Output that primarily shows `surface`.
    ///
    /// Layer surfaces pin their protocol-selected output. Client surfaces use
    /// the tree rect with the largest overlap, then the output under the
    /// cursor, and finally the first output.
    pub(crate) fn output_index_for_surface(&self, surface: &WlSurface) -> Option<usize> {
        if let Some(record) = self.layers.get(surface)
            && record.output < self.outputs.len()
        {
            return Some(record.output);
        }
        let object = self
            .windows
            .get(surface)
            .copied()
            .or_else(|| self.root_object_for_surface(surface));
        if let Some(object) = object
            && let Ok(node) = self.workspace.tree.object(object)
        {
            let rects: Vec<Rect> = self.outputs.iter().map(|entry| entry.rect).collect();
            if let Some(index) = output_index_for_rect(&rects, node.rect(), self.cursor) {
                return Some(index);
            }
        }
        let rects: Vec<Rect> = self.outputs.iter().map(|entry| entry.rect).collect();
        output_index_for_point(&rects, self.cursor)
            .or_else(|| (!self.outputs.is_empty()).then_some(0))
    }

    /// Preferred fractional scale for `surface`, based on the output that
    /// primarily shows it.
    pub(crate) fn preferred_scale_for_surface(&self, surface: &WlSurface) -> f64 {
        self.output_index_for_surface(surface)
            .and_then(|index| self.outputs.get(index))
            .map(|output| output.info.scale)
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or_else(|| self.preferred_scale())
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
            self.fractional_scales
                .get(surface)
                .copied()
                .unwrap_or_else(|| self.preferred_scale_for_surface(surface)) as f32
        } else {
            1.0
        }
    }

    /// Re-advertises the preferred scale when the surface moved to another
    /// output or the output scale changed. No-op while the value is unchanged.
    pub(crate) fn sync_fractional_scale(&mut self, surface: &WlSurface) {
        let scale = self.preferred_scale_for_surface(surface);
        if self.fractional_scales.get(surface).copied() == Some(scale) {
            return;
        }
        self.fractional_scales.insert(surface.clone(), scale);
        apply_fractional_scale(surface, scale);
    }

    /// Syncs every mapped surface after an output set/scale change.
    pub(crate) fn sync_all_fractional_scales(&mut self) {
        let mut surfaces: Vec<WlSurface> = self.windows.keys().cloned().collect();
        surfaces.extend(self.layers.keys().cloned());
        surfaces.extend(self.fractional_scales.keys().cloned());
        for surface in surfaces {
            self.sync_fractional_scale(&surface);
        }
        self.fractional_scales.retain(|surface, _| {
            self.windows.contains_key(surface) || self.layers.contains_key(surface)
        });
    }
}

/// Picks the output with the largest overlap with `frame`, falling back to the
/// output containing the cursor and then the first output.
pub(crate) fn output_index_for_rect(
    rects: &[Rect],
    frame: Rect,
    cursor: (f64, f64),
) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (index, rect) in rects.iter().enumerate() {
        if let Some(overlap) = frame.intersection(*rect) {
            let area = overlap.width * overlap.height;
            if area > 0.0 && best.is_none_or(|(_, best_area)| area > best_area) {
                best = Some((index, area));
            }
        }
    }
    best.map(|(index, _)| index)
        .or_else(|| output_index_for_point(rects, cursor))
        .or_else(|| (!rects.is_empty()).then_some(0))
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
        // A surface may already have a cached fallback from `new_toplevel`;
        // drop it so the first binding always receives an explicit scale.
        self.fractional_scales.remove(&surface);
        self.sync_fractional_scale(&surface);
    }
}
