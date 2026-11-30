use super::*;

impl State {
    /// Topmost client window under a scene-space point, with surface-local
    /// coordinates for the pointer.
    pub(super) fn window_at(
        &self,
        x: f64,
        y: f64,
    ) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        // The inspector is a scene overlay above every client surface, so the
        // pointer must leave the client under it instead of interacting through
        // the overlay.
        if self.workspace.inspector_contains(x, y) {
            return None;
        }
        let wayland = self.windows.values().filter_map(|object| {
            self.workspace
                .tree
                .object(*object)
                .ok()
                .filter(|window| window.visible())
                .map(|window| {
                    (
                        object.get(),
                        self.workspace
                            .content_rect(*object)
                            .unwrap_or_else(|| window.rect()),
                        window.z(),
                    )
                })
        });
        let x11 = self
            .x11_hit_targets()
            .into_iter()
            .filter_map(|(object, _)| {
                self.workspace
                    .tree
                    .object(object)
                    .ok()
                    .filter(|window| window.visible())
                    .map(|window| {
                        (
                            object.get(),
                            self.workspace
                                .content_rect(object)
                                .unwrap_or_else(|| window.rect()),
                            window.z(),
                        )
                    })
            });
        // `set_input_region` is per-surface: a transparent or holey window must
        // not swallow clicks meant for the window below it. Walk candidates
        // topmost-first and take the first whose input region accepts the
        // point. A missing region means the whole surface is interactive.
        let mut candidates: Vec<(u64, Rect, i32)> = wayland.chain(x11).collect();
        candidates.sort_by_key(|(id, _, z)| (*z, *id));
        for (id, rect, _) in candidates.into_iter().rev() {
            if !rect.contains(ouroboroswm_core::Point::new(x as f32, y as f32)) {
                continue;
            }
            let object = ObjectId::from_raw(id);
            let Some(target) = self.focus_target_for_object(object) else {
                continue;
            };
            let mut local = Point::new(x - f64::from(rect.x), y - f64::from(rect.y));
            // CSD clients position their real content inside the surface
            // buffer with `set_window_geometry`; the scene rect starts at that
            // geometry, so pointer coordinates must add its origin before
            // reaching the client.
            if let Some(surface) = target.wl_surface()
                && let Some(geometry) = self.window_geometry(surface.as_ref())
            {
                local.x += f64::from(geometry.x);
                local.y += f64::from(geometry.y);
            }
            if self.input_region_accepts(&target, local) {
                return Some((object, target, local));
            }
        }
        None
    }

    /// Checks a surface's `wl_surface.set_input_region` at a surface-local
    /// point. X11 windows and surfaces without an explicit region accept every
    /// point.
    fn input_region_accepts(&self, target: &FocusTarget, local: Point<f64, Logical>) -> bool {
        let Some(surface) = target.wl_surface() else {
            return true;
        };
        let point = Point::<i32, Logical>::from((local.x.round() as i32, local.y.round() as i32));
        with_states(surface.as_ref(), |states| {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            input_region_contains(cached.current().input_region.as_ref(), point)
        })
    }

    pub(super) fn window_at_point(&self) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        self.window_at(self.cursor.0, self.cursor.1)
    }

    /// Topmost client surface under a scene-space touch point.
    ///
    /// Smithay's touch focus tuple carries the surface origin in compositor
    /// space (it subtracts it from every global touch point), unlike the
    /// pointer focus tuple which carries the surface-local point.
    pub(super) fn touch_target_at(
        &self,
        x: f64,
        y: f64,
    ) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        let point = Point::<f64, Logical>::from((x, y));
        self.window_at(x, y)
            .map(|(object, target, local)| (object, target, surface_origin(point, local)))
    }

    /// Topmost client surface under a scene-space tablet tool position.
    ///
    /// Tablet tool focus uses the same tuple shape as touch: Smithay subtracts
    /// the surface origin from every global tool position when forwarding to
    /// the focused target.
    pub(super) fn tablet_target_at(
        &self,
        x: f64,
        y: f64,
    ) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        self.touch_target_at(x, y)
    }

    /// Scene-space rectangle of a mapped client surface.
    pub(super) fn surface_geometry(&self, surface: &WlSurface) -> Option<Rectangle<f64, Logical>> {
        let object = *self.windows.get(surface)?;
        let rect = self.workspace.tree.object(object).ok()?.rect();
        Some(Rectangle::new(
            Point::new(f64::from(rect.x), f64::from(rect.y)),
            Size::new(
                f64::from(rect.width.max(0.0)),
                f64::from(rect.height.max(0.0)),
            ),
        ))
    }
}

/// Converts a hit point and its surface-local offset into the surface origin.
pub(super) fn surface_origin(
    point: Point<f64, Logical>,
    local: Point<f64, Logical>,
) -> Point<f64, Logical> {
    Point::new(point.x - local.x, point.y - local.y)
}

/// Whether a surface-local point is inside the client's input region.
///
/// A missing region means the whole surface accepts input, matching the
/// Wayland default. Region coordinates are surface-local, including the
/// `set_window_geometry` origin, which `window_at` already adds.
pub(super) fn input_region_contains(
    region: Option<&RegionAttributes>,
    point: Point<i32, Logical>,
) -> bool {
    region.is_none_or(|region| region.contains(point))
}

/// Picks the topmost window by `(z, id)` whose half-open rect contains the
/// point. Kept for the pure hit-test regression; `window_at` additionally
/// filters by surface input regions.
#[cfg(test)]
pub(super) fn topmost_object(
    objects: impl Iterator<Item = (u64, Rect, i32)>,
    x: f64,
    y: f64,
) -> Option<u64> {
    objects
        .filter(|(_, rect, _)| rect.contains(ouroboroswm_core::Point::new(x as f32, y as f32)))
        .max_by_key(|(id, _, z)| (*z, *id))
        .map(|(id, _, _)| id)
}

#[cfg(test)]
mod tests {
    use super::input_region_contains;
    use smithay::utils::{Logical, Point, Rectangle, Size};
    use smithay::wayland::compositor::{RectangleKind, RegionAttributes};

    #[test]
    fn input_region_defaults_to_the_whole_surface_and_honours_subtract() {
        let point = Point::<i32, Logical>::from((5, 5));
        assert!(input_region_contains(None, point));

        let mut region = RegionAttributes::default();
        region.rects.push((
            RectangleKind::Add,
            Rectangle::new(Point::from((0, 0)), Size::from((10, 10))),
        ));
        assert!(input_region_contains(Some(&region), point));
        assert!(!input_region_contains(Some(&region), Point::from((20, 20))));

        region.rects.push((
            RectangleKind::Subtract,
            Rectangle::new(Point::from((0, 0)), Size::from((6, 6))),
        ));
        assert!(!input_region_contains(Some(&region), point));
    }
}
