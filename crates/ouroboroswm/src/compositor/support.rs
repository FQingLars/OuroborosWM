use super::*;

#[derive(Clone)]
pub(super) enum SnapshotSurface {
    Wayland(WlSurface),
    X11(smithay::xwayland::xwm::X11Window),
}

pub(super) struct WindowSnapshot {
    pub(super) surface: SnapshotSurface,
    pub(super) type_name: String,
    pub(super) name: Option<String>,
    pub(super) rect: Rect,
    pub(super) z: i32,
    pub(super) visible: bool,
    pub(super) attributes: BTreeMap<String, serde_json::Value>,
}

/// Describes the real hardware output to the Wayland protocol frontend.
#[derive(Clone, Debug)]
pub(crate) struct OutputInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    /// Physical size in millimetres.
    pub physical_size: (i32, i32),
    /// Top-left corner in shared global desktop coordinates.
    pub position: (i32, i32),
    pub width: i32,
    pub height: i32,
    /// Refresh in millihertz.
    pub refresh: i32,
}

impl OutputInfo {
    /// Viewport of this output in the global desktop space.
    #[must_use]
    pub(crate) fn rect(&self) -> Rect {
        Rect::new(
            self.position.0 as f32,
            self.position.1 as f32,
            self.width as f32,
            self.height as f32,
        )
    }
}

/// One physical output as a viewport into the shared global desktop.
pub(crate) struct OutputEntry {
    pub info: OutputInfo,
    pub rect: Rect,
    pub output: Output,
}

/// Places output sizes left-to-right in selection order, starting at `x = 0`.
///
/// This is pure geometry, not window policy: Lua still decides where windows
/// live inside the resulting global desktop.
#[must_use]
pub(crate) fn left_to_right_positions(sizes: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut x = 0_i32;
    sizes
        .iter()
        .map(|&(width, _)| {
            let position = (x, 0);
            x = x.saturating_add(width.max(0));
            position
        })
        .collect()
}

/// Bounding box of output viewports in global desktop coordinates.
#[must_use]
pub(crate) fn global_bounds(rects: &[Rect]) -> Rect {
    let Some((first, rest)) = rects.split_first() else {
        return Rect::default();
    };
    rest.iter().fold(*first, |bounds, rect| bounds.union(*rect))
}

pub(crate) fn normalize_desktop(desktop: &DesktopConfig, outputs: &[OutputInfo]) -> DesktopConfig {
    let mut desktop = desktop.clone();
    if !outputs.is_empty() {
        let rects: Vec<Rect> = outputs.iter().map(OutputInfo::rect).collect();
        let bounds = global_bounds(&rects);
        desktop.width = bounds.width;
        desktop.height = bounds.height;
    }
    desktop
}

pub(crate) fn headless_output(desktop: &DesktopConfig) -> OutputInfo {
    OutputInfo {
        name: "headless-1".to_owned(),
        make: "OuroborosWM".to_owned(),
        model: "Virtual".to_owned(),
        physical_size: (0, 0),
        position: (0, 0),
        width: desktop.width as i32,
        height: desktop.height as i32,
        refresh: 60_000,
    }
}
