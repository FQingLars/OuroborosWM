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
    /// Physical pixels per logical workspace unit.
    pub scale: f64,
    /// Refresh in millihertz.
    pub refresh: i32,
}

impl OutputInfo {
    /// Viewport of this output in logical workspace coordinates.
    #[must_use]
    pub(crate) fn rect(&self) -> Rect {
        let scale = self.scale.max(f64::MIN_POSITIVE);
        Rect::new(
            self.position.0 as f32,
            self.position.1 as f32,
            (f64::from(self.width) / scale) as f32,
            (f64::from(self.height) / scale) as f32,
        )
    }

    /// Logical viewport size in workspace units.
    #[must_use]
    pub(crate) fn logical_size(&self) -> (f32, f32) {
        let rect = self.rect();
        (rect.width, rect.height)
    }
}

/// Creates the `wl_output` global for one hardware output.
pub(crate) fn create_output_entry(
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    info: OutputInfo,
) -> OutputEntry {
    let output = Output::new(
        info.name.clone(),
        PhysicalProperties {
            size: Size::<i32, Raw>::new(info.physical_size.0, info.physical_size.1),
            subpixel: Subpixel::Unknown,
            make: info.make.clone(),
            model: info.model.clone(),
            serial_number: "0".into(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: Size::<i32, Physical>::new(info.width, info.height),
            refresh: info.refresh.max(1),
        }),
        Some(Transform::Normal),
        Some(Scale::Fractional(info.scale)),
        Some(Point::from(info.position)),
    );
    let global = output.create_global::<State>(dh);
    let rect = info.rect();
    OutputEntry {
        info,
        rect,
        output,
        global: Some(global),
    }
}

/// Applies a changed mode/position to an existing `wl_output` global.
pub(crate) fn update_output_entry(entry: &mut OutputEntry, info: OutputInfo) {
    entry.info = info.clone();
    entry.rect = info.rect();
    entry.output.change_current_state(
        Some(Mode {
            size: Size::<i32, Physical>::new(info.width, info.height),
            refresh: info.refresh.max(1),
        }),
        Some(Transform::Normal),
        Some(Scale::Fractional(info.scale)),
        Some(Point::from(info.position)),
    );
}

/// One physical output as a viewport into the shared global desktop.
pub(crate) struct OutputEntry {
    pub info: OutputInfo,
    pub rect: Rect,
    pub output: Output,
    pub global: Option<smithay::reexports::wayland_server::backend::GlobalId>,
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
    let scale = desktop.scale;
    OutputInfo {
        name: "headless-1".to_owned(),
        make: "OuroborosWM".to_owned(),
        model: "Virtual".to_owned(),
        physical_size: (0, 0),
        position: (0, 0),
        width: (f64::from(desktop.width) * scale).round() as i32,
        height: (f64::from(desktop.height) * scale).round() as i32,
        scale,
        refresh: 60_000,
    }
}

impl Protocol {
    /// Replaces the advertised output set after a hotplug event.
    ///
    /// Existing `wl_output` globals are reused by name so clients keep their
    /// output bindings; removed outputs destroy their global, new outputs get a
    /// fresh global. Layer surfaces pinned to a removed output fall back to the
    /// first remaining output. The desktop bounds follow the new viewports and
    /// Lua layout runs again.
    pub(crate) fn replace_outputs(
        &mut self,
        outputs: Vec<OutputInfo>,
    ) -> Result<(), Box<dyn Error>> {
        if outputs.is_empty() {
            return Err("cannot replace outputs with an empty set".into());
        }
        // The layout is the last fallible step. Run it against the candidate
        // geometry before touching outputs, globals or layer records, so a Lua
        // failure leaves the current output set untouched.
        let prepared_rects: Vec<Rect> = outputs.iter().map(OutputInfo::rect).collect();
        let prepared_bounds = global_bounds(&prepared_rects);
        self.state
            .workspace
            .resize(prepared_bounds.width, prepared_bounds.height)?;
        let dh = self.display.handle();
        let old_names: Vec<String> = self
            .state
            .outputs
            .iter()
            .map(|entry| entry.info.name.clone())
            .collect();
        let mut old_entries = std::mem::take(&mut self.state.outputs);
        let mut entries = Vec::with_capacity(outputs.len());
        for info in outputs {
            if let Some(position) = old_entries
                .iter()
                .position(|entry| entry.info.name == info.name)
            {
                let mut entry = old_entries.remove(position);
                update_output_entry(&mut entry, info);
                entries.push(entry);
            } else {
                entries.push(create_output_entry(&dh, info));
            }
        }
        for entry in old_entries {
            if let Some(global) = entry.global {
                dh.remove_global::<State>(global);
            }
        }
        let new_names: Vec<String> = entries
            .iter()
            .map(|entry| entry.info.name.clone())
            .collect();
        for record in self.state.layers.values_mut() {
            let name = old_names.get(record.output);
            record.output = name
                .and_then(|name| new_names.iter().position(|candidate| candidate == name))
                .unwrap_or(0);
        }
        let rects: Vec<Rect> = entries.iter().map(|entry| entry.rect).collect();
        let bounds = global_bounds(&rects);
        self.state.outputs = entries;
        // Drop trackers of removed outputs and invalidate moved/resized ones;
        // new outputs start with a full-region capture.
        self.state.screencopy.sync_outputs(&self.state.outputs);
        self.state.sync_all_fractional_scales();
        self.desktop.width = bounds.width;
        self.desktop.height = bounds.height;
        self.state.sync_all_fractional_scales();
        self.mark_dirty();
        Ok(())
    }
}
