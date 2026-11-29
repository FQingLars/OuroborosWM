use super::*;

pub(super) struct PopupGrab {
    pub(super) surface: PopupSurface,
    pub(super) parent: Option<WlSurface>,
    pub(super) _seat: wl_seat::WlSeat,
    pub(super) _serial: Serial,
}

/// Places a popup rect relative to its parent surface using the positioner
/// geometry resolved by Smithay.
pub(super) fn popup_rect(parent: Rect, geometry: &Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        parent.x + geometry.loc.x as f32,
        parent.y + geometry.loc.y as f32,
        geometry.size.w as f32,
        geometry.size.h as f32,
    )
}

impl State {
    /// Creates the scene object for a popup under an already mapped parent.
    ///
    /// Both xdg toplevels and layer surfaces use this path; only the source of
    /// the positioner geometry differs.
    pub(super) fn spawn_popup_under(
        &mut self,
        parent_surface: &WlSurface,
        surface: &PopupSurface,
        geometry: Rectangle<i32, Logical>,
    ) {
        let Some(parent_object) = self.windows.get(parent_surface).copied() else {
            return;
        };
        let Ok(parent_rect) = self
            .workspace
            .tree
            .object(parent_object)
            .map(|object| object.rect())
        else {
            return;
        };
        let rect = popup_rect(parent_rect, &geometry);
        match self
            .workspace
            .shell
            .spawn_popup(&mut self.workspace.tree, Some(parent_object), rect)
        {
            Ok(object) => {
                self.windows.insert(surface.wl_surface().clone(), object);
                let parent_z = self
                    .workspace
                    .tree
                    .object(parent_object)
                    .map_or(0, |object| object.z());
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh popup styles: {error}");
                }
                let offset = self
                    .workspace
                    .shell
                    .inspector()
                    .get_computed(object, "z_offset")
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(1000.0)
                    .clamp(0.0, f64::from(i32::MAX)) as i32;
                let _ = self
                    .workspace
                    .tree
                    .set_z(object, parent_z.saturating_add(offset));
            }
            Err(error) => eprintln!("failed to create popup object: {error}"),
        }
    }
}
