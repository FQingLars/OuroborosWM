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
        let id = topmost_object(wayland.chain(x11), x, y)?;
        let object = ObjectId::from_raw(id);
        let rect = self.workspace.content_rect(object).or_else(|| {
            self.workspace
                .tree
                .object(object)
                .ok()
                .map(|node| node.rect())
        })?;
        let target = self.focus_target_for_object(object)?;
        let mut local = Point::new(x - f64::from(rect.x), y - f64::from(rect.y));
        // CSD clients position their real content inside the surface buffer
        // with `set_window_geometry`; the scene rect starts at that geometry,
        // so pointer coordinates must add its origin before reaching the client.
        if let Some(surface) = target.wl_surface()
            && let Some(geometry) = self.window_geometry(surface.as_ref())
        {
            local.x += f64::from(geometry.x);
            local.y += f64::from(geometry.y);
        }
        Some((object, target, local))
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

/// Picks the topmost window by `(z, id)` whose half-open rect contains the
/// point.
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
