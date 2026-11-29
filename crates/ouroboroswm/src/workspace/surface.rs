//! Pure geometry for client surfaces, subsurfaces and CSD shadow margins.
//!
//! Wayland clients may attach a buffer larger than the visible window and
//! describe the visible part with `xdg_surface.set_window_geometry`; GTK and
//! other CSD toolkits use the margin for a transparent shadow and put the real
//! content in a `wl_subsurface`. Everything here is plain math so the scene
//! builder never needs the protocol objects, and so the crop/offset rules can
//! be tested without a Wayland client or a GPU.
//!
//! Coordinates:
//! * buffer sizes are physical pixels,
//! * `scale` is physical pixels per logical surface unit,
//! * window geometry and subsurface offsets are logical surface units,
//! * `visible` is the logical on-screen rectangle of the window content,
//! * texture source rectangles are in buffer pixels (top-left origin).

use ouroboroswm_core::Rect;

/// Returns `scale` if it is finite and positive, otherwise `1.0`.
fn unit_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Visible window rectangle in logical surface coordinates.
///
/// A missing or degenerate `xdg_surface.set_window_geometry` falls back to the
/// whole buffer, which preserves the previous stretch behaviour for clients
/// that never set a geometry.
#[must_use]
pub fn visible_geometry(buffer: (u32, u32), geometry: Option<Rect>, scale: f32) -> Rect {
    let scale = unit_scale(scale);
    let full = Rect::new(0.0, 0.0, buffer.0 as f32 / scale, buffer.1 as f32 / scale);
    let Some(geometry) = geometry else {
        return full;
    };
    if !geometry.is_finite() || geometry.is_empty() {
        return full;
    }
    geometry
}

/// Visible window rectangle expressed in buffer pixels.
///
/// This is the `source` crop for the toplevel texture: drawing the whole buffer
/// and cropping to the geometry avoids stretching the shadow margin across the
/// window. The result is clamped to the buffer and falls back to the full
/// buffer when the geometry is degenerate or entirely outside it.
#[must_use]
pub fn content_source(buffer: (u32, u32), geometry: Option<Rect>, scale: f32) -> Rect {
    let scale = unit_scale(scale);
    let full = Rect::new(0.0, 0.0, buffer.0 as f32, buffer.1 as f32);
    if buffer.0 == 0 || buffer.1 == 0 {
        return full;
    }
    let Some(geometry) = geometry else {
        return full;
    };
    if !geometry.is_finite() || geometry.is_empty() {
        return full;
    }
    let left = (geometry.x * scale).clamp(0.0, full.width);
    let top = (geometry.y * scale).clamp(0.0, full.height);
    let right = ((geometry.x + geometry.width) * scale).clamp(0.0, full.width);
    let bottom = ((geometry.y + geometry.height) * scale).clamp(0.0, full.height);
    if right <= left || bottom <= top {
        return full;
    }
    Rect::new(left, top, right - left, bottom - top)
}

/// Scene rectangle of a child surface.
///
/// `visible` is the scene rectangle of the parent's visible content,
/// `geometry` the parent's window geometry in surface coordinates, `offset`
/// the child position relative to the parent surface origin and `size` the
/// child's logical size. The geometry-to-visible ratio makes a scaled scene
/// keep the child aligned with the cropped parent texture.
#[must_use]
pub fn child_rect(visible: Rect, geometry: Rect, offset: (f32, f32), size: (f32, f32)) -> Rect {
    let scale_x = if geometry.width.is_finite() && geometry.width > 0.0 {
        visible.width / geometry.width
    } else {
        1.0
    };
    let scale_y = if geometry.height.is_finite() && geometry.height > 0.0 {
        visible.height / geometry.height
    } else {
        1.0
    };
    Rect::new(
        visible.x + (offset.0 - geometry.x) * scale_x,
        visible.y + (offset.1 - geometry.y) * scale_y,
        size.0 * scale_x,
        size.1 * scale_y,
    )
}

/// Clips a textured destination rectangle to `clip`, adjusting the texture
/// source rectangle by the same fraction.
///
/// The renderer has a single full-viewport pipeline and no scissor state, so a
/// subsurface that sticks out of its parent's visible window is cropped by
/// narrowing the quad and sampling only the corresponding part of its buffer.
/// Returns `None` when the rectangles do not intersect.
#[must_use]
pub fn clip_texture(dest: Rect, source: Rect, clip: Rect) -> Option<(Rect, Rect)> {
    if !dest.is_finite() || !source.is_finite() || !clip.is_finite() {
        return None;
    }
    if dest.is_empty() || source.is_empty() || clip.is_empty() {
        return None;
    }
    let clipped = dest.intersection(clip)?;
    if clipped.is_empty() {
        return None;
    }
    let scale_x = source.width / dest.width;
    let scale_y = source.height / dest.height;
    let source_x = source.x + (clipped.x - dest.x) * scale_x;
    let source_y = source.y + (clipped.y - dest.y) * scale_y;
    Some((
        clipped,
        Rect::new(
            source_x,
            source_y,
            clipped.width * scale_x,
            clipped.height * scale_y,
        ),
    ))
}

/// Accumulates a child position onto its parent's surface-space offset.
///
/// Used while walking a subsurface tree several levels deep: every nesting
/// level contributes its own `SubsurfaceCachedState::location`.
#[must_use]
pub fn accumulate_offset(parent: (f32, f32), location: (f32, f32)) -> (f32, f32) {
    (parent.0 + location.0, parent.1 + location.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_without_window_geometry_keeps_the_whole_buffer() {
        assert_eq!(
            visible_geometry((890, 690), None, 1.0),
            Rect::new(0.0, 0.0, 890.0, 690.0)
        );
        assert_eq!(
            content_source((890, 690), None, 1.0),
            Rect::new(0.0, 0.0, 890.0, 690.0)
        );
    }

    #[test]
    fn window_geometry_crops_the_csd_shadow_instead_of_stretching_it() {
        // Firefox/GTK: a 890x690 toplevel buffer whose visible 800x600 window
        // starts at (45,45).
        let geometry = Rect::new(45.0, 45.0, 800.0, 600.0);
        assert_eq!(visible_geometry((890, 690), Some(geometry), 1.0), geometry);
        assert_eq!(content_source((890, 690), Some(geometry), 1.0), geometry);
    }

    #[test]
    fn fractional_scale_maps_geometry_into_physical_buffer_pixels() {
        let geometry = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert_eq!(
            content_source((240, 160), Some(geometry), 2.0),
            Rect::new(20.0, 40.0, 200.0, 100.0)
        );
        assert_eq!(visible_geometry((240, 160), Some(geometry), 2.0), geometry);
    }

    #[test]
    fn degenerate_or_out_of_bounds_geometry_falls_back_to_the_buffer() {
        let buffer = (100, 80);
        assert_eq!(
            content_source(buffer, Some(Rect::new(10.0, 10.0, 0.0, 30.0)), 1.0),
            Rect::new(0.0, 0.0, 100.0, 80.0)
        );
        assert_eq!(
            content_source(buffer, Some(Rect::new(500.0, 500.0, 10.0, 10.0)), 1.0),
            Rect::new(0.0, 0.0, 100.0, 80.0)
        );
        assert_eq!(
            content_source(buffer, Some(Rect::new(-10.0, -10.0, 50.0, 50.0)), 1.0),
            Rect::new(0.0, 0.0, 40.0, 40.0)
        );
        assert_eq!(
            content_source(buffer, Some(Rect::new(0.0, 0.0, f32::NAN, 10.0)), 1.0),
            Rect::new(0.0, 0.0, 100.0, 80.0)
        );
        assert_eq!(
            content_source((0, 0), Some(Rect::new(0.0, 0.0, 1.0, 1.0)), 1.0),
            Rect::new(0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn a_child_at_the_window_geometry_origin_fills_the_visible_window() {
        // The Firefox case: the desync child at (45,45) is the real UI and must
        // land exactly on the scene window rect, not 45px down-right of it.
        let visible = Rect::new(128.0, 128.0, 800.0, 600.0);
        let geometry = Rect::new(45.0, 45.0, 800.0, 600.0);
        assert_eq!(
            child_rect(visible, geometry, (45.0, 45.0), (800.0, 600.0)),
            visible
        );
    }

    #[test]
    fn nested_offsets_accumulate_from_the_surface_origin() {
        let mut offset = (0.0, 0.0);
        offset = accumulate_offset(offset, (45.0, 45.0));
        offset = accumulate_offset(offset, (10.0, -5.0));
        assert_eq!(offset, (55.0, 40.0));
        let visible = Rect::new(100.0, 100.0, 800.0, 600.0);
        let geometry = Rect::new(40.0, 40.0, 800.0, 600.0);
        assert_eq!(
            child_rect(visible, geometry, offset, (20.0, 20.0)),
            Rect::new(115.0, 100.0, 20.0, 20.0)
        );
    }

    #[test]
    fn a_scaled_window_keeps_child_offsets_aligned_with_the_crop() {
        let visible = Rect::new(0.0, 0.0, 1600.0, 1200.0);
        let geometry = Rect::new(45.0, 45.0, 800.0, 600.0);
        assert_eq!(
            child_rect(visible, geometry, (45.0, 45.0), (800.0, 600.0)),
            visible
        );
    }

    #[test]
    fn clipping_a_child_shifts_the_texture_source_by_the_same_fraction() {
        // A 100px child whose quad starts 20px left of the visible window.
        let dest = Rect::new(-20.0, 10.0, 100.0, 100.0);
        let source = Rect::new(0.0, 0.0, 100.0, 100.0);
        let clip = Rect::new(0.0, 0.0, 800.0, 600.0);
        let (dest, source) = clip_texture(dest, source, clip).unwrap();
        assert_eq!(dest, Rect::new(0.0, 10.0, 80.0, 100.0));
        assert_eq!(source, Rect::new(20.0, 0.0, 80.0, 100.0));
    }

    #[test]
    fn clipping_a_child_below_the_window_crops_top_and_bottom() {
        let dest = Rect::new(10.0, 550.0, 100.0, 100.0);
        let source = Rect::new(0.0, 0.0, 100.0, 100.0);
        let clip = Rect::new(0.0, 0.0, 800.0, 600.0);
        let (dest, source) = clip_texture(dest, source, clip).unwrap();
        assert_eq!(dest, Rect::new(10.0, 550.0, 100.0, 50.0));
        assert_eq!(source, Rect::new(0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn clipping_rejects_misses_and_empty_inputs() {
        let clip = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert!(
            clip_texture(
                Rect::new(200.0, 0.0, 10.0, 10.0),
                Rect::new(0.0, 0.0, 10.0, 10.0),
                clip
            )
            .is_none()
        );
        assert!(
            clip_texture(
                Rect::new(0.0, 0.0, 0.0, 10.0),
                Rect::new(0.0, 0.0, 10.0, 10.0),
                clip
            )
            .is_none()
        );
        assert!(
            clip_texture(
                Rect::new(f32::NAN, 0.0, 10.0, 10.0),
                Rect::new(0.0, 0.0, 10.0, 10.0),
                clip
            )
            .is_none()
        );
    }
}
