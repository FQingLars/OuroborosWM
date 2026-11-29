//! Connector and mode selection.
//!
//! The selection functions are deliberately pure: they operate on plain
//! candidates, so preference order and error cases are unit-tested without a
//! DRM device or a TTY.

use drm::control::{Mode, ModeTypeFlags};

use crate::error::Error;

/// One display mode advertised by a connector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeCandidate {
    pub width: u16,
    pub height: u16,
    /// Vertical refresh in Hz.
    pub refresh: u32,
    pub preferred: bool,
}

impl ModeCandidate {
    #[must_use]
    pub fn same_timing(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.refresh == other.refresh
    }

    #[must_use]
    pub(crate) fn from_drm(mode: &Mode) -> Self {
        let (width, height) = mode.size();
        Self {
            width,
            height,
            refresh: mode.vrefresh(),
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
        }
    }
}

/// A connected DRM connector and its modes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorCandidate {
    /// Raw DRM connector id (the same id `vkGetDrmDisplayEXT` expects).
    pub connector_id: u32,
    pub name: String,
    /// Internal panels are preferred over external outputs by default.
    pub internal: bool,
    pub modes: Vec<ModeCandidate>,
    pub current_mode: Option<ModeCandidate>,
    /// Physical size in millimetres, when the kernel reports one.
    pub size_mm: Option<(u32, u32)>,
}

/// Connector + mode chosen for one hardware output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedOutput {
    pub connector: ConnectorCandidate,
    pub mode: ModeCandidate,
}

fn connector_key(connector: &ConnectorCandidate) -> (bool, &str, u32) {
    (
        !connector.internal,
        connector.name.as_str(),
        connector.connector_id,
    )
}

fn connector_order(a: &ConnectorCandidate, b: &ConnectorCandidate) -> std::cmp::Ordering {
    connector_key(a).cmp(&connector_key(b))
}

/// Picks the connector to drive.
///
/// Preference order is deterministic: connected connectors with modes first,
/// internal panels before external outputs, then connector name and id. This
/// matches the usual "lid panel first" expectation without reading any policy
/// from Lua.
#[must_use]
pub fn choose_connector(connectors: &[ConnectorCandidate]) -> Option<&ConnectorCandidate> {
    connectors
        .iter()
        .filter(|connector| !connector.modes.is_empty())
        .min_by(|a, b| connector_order(a, b))
}

/// Picks the mode for a connector.
///
/// The current mode wins when it is still advertised (this keeps an existing
/// KMS setup intact), then the mode flagged `PREFERRED` by the kernel, then the
/// largest resolution and highest refresh.
#[must_use]
pub fn choose_mode(connector: &ConnectorCandidate) -> Option<ModeCandidate> {
    if let Some(current) = connector.current_mode
        && connector
            .modes
            .iter()
            .any(|mode| mode.same_timing(&current))
    {
        return Some(current);
    }
    if let Some(preferred) = connector.modes.iter().find(|mode| mode.preferred) {
        return Some(*preferred);
    }
    connector
        .modes
        .iter()
        .max_by_key(|mode| (u64::from(mode.width) * u64::from(mode.height), mode.refresh))
        .copied()
}

/// Selects every connected connector that has a usable mode.
///
/// The order is the same deterministic one [`choose_connector`] uses: internal
/// panels first, then connector name and id. Frontends use this order both for
/// acquiring Vulkan displays and for arranging viewports left-to-right, so the
/// desktop layout stays stable across runs.
pub fn select_outputs(connectors: &[ConnectorCandidate]) -> Result<Vec<SelectedOutput>, Error> {
    let mut ordered: Vec<&ConnectorCandidate> = connectors
        .iter()
        .filter(|connector| !connector.modes.is_empty())
        .collect();
    ordered.sort_by(|a, b| connector_order(a, b));

    let mut selected = Vec::with_capacity(ordered.len());
    for connector in ordered {
        if let Some(mode) = choose_mode(connector) {
            selected.push(SelectedOutput {
                connector: connector.clone(),
                mode,
            });
        }
    }
    if selected.is_empty() {
        return Err(Error::NoConnector);
    }
    Ok(selected)
}

/// Chooses the connector and mode for `--drm`.
///
/// Kept for single-output callers; [`select_outputs`] returns the same first
/// choice plus every other usable output.
pub fn select_output(connectors: &[ConnectorCandidate]) -> Result<SelectedOutput, Error> {
    let mut selected = select_outputs(connectors)?;
    Ok(selected.remove(0))
}

#[cfg(test)]
mod tests {
    use super::{
        ConnectorCandidate, ModeCandidate, choose_connector, choose_mode, select_output,
        select_outputs,
    };

    fn mode(width: u16, height: u16, refresh: u32, preferred: bool) -> ModeCandidate {
        ModeCandidate {
            width,
            height,
            refresh,
            preferred,
        }
    }

    fn connector(
        id: u32,
        name: &str,
        internal: bool,
        modes: Vec<ModeCandidate>,
        current: Option<ModeCandidate>,
    ) -> ConnectorCandidate {
        ConnectorCandidate {
            connector_id: id,
            name: name.into(),
            internal,
            modes,
            current_mode: current,
            size_mm: None,
        }
    }

    #[test]
    fn prefers_internal_connected_connector_with_modes() {
        let external = connector(2, "DP-1", false, vec![mode(1920, 1080, 60, true)], None);
        let internal = connector(1, "eDP-1", true, vec![mode(2560, 1600, 60, true)], None);
        let connectors = [external, internal.clone()];
        assert_eq!(choose_connector(&connectors), Some(&internal));
    }

    #[test]
    fn skips_connectors_without_modes_and_breaks_ties_by_name() {
        let empty = connector(1, "eDP-1", true, Vec::new(), None);
        let second = connector(3, "DP-2", false, vec![mode(1280, 720, 60, false)], None);
        let first = connector(2, "DP-1", false, vec![mode(1024, 768, 60, false)], None);
        let connectors = [empty, second, first.clone()];
        assert_eq!(choose_connector(&connectors), Some(&first));

        let none = [connector(1, "eDP-1", true, Vec::new(), None)];
        assert_eq!(choose_connector(&none), None);
    }

    #[test]
    fn keeps_the_current_mode_when_still_advertised() {
        let current = mode(1920, 1200, 60, false);
        let connector = connector(
            1,
            "eDP-1",
            true,
            vec![mode(2560, 1600, 60, true), current],
            Some(current),
        );
        assert_eq!(choose_mode(&connector), Some(current));
    }

    #[test]
    fn falls_back_to_preferred_then_largest_mode() {
        let preferred = mode(1920, 1080, 60, true);
        let with_preferred = connector(
            1,
            "eDP-1",
            true,
            vec![mode(2560, 1600, 60, false), preferred],
            None,
        );
        assert_eq!(choose_mode(&with_preferred), Some(preferred));

        let no_preferred = connector(
            2,
            "DP-1",
            false,
            vec![mode(1280, 720, 60, false), mode(1920, 1080, 120, false)],
            None,
        );
        assert_eq!(
            choose_mode(&no_preferred),
            Some(mode(1920, 1080, 120, false))
        );
    }

    #[test]
    fn select_output_reports_the_missing_connector_or_mode() {
        assert!(select_output(&[]).is_err());

        let connector = connector(1, "eDP-1", true, Vec::new(), None);
        let error = select_output(&[connector]).unwrap_err();
        assert!(error.to_string().contains("no connected DRM connector"));
    }

    #[test]
    fn select_outputs_returns_every_useful_connector_in_deterministic_order() {
        let hdmi = connector(4, "HDMI-A-1", false, vec![mode(1920, 1080, 60, true)], None);
        let panel = connector(1, "eDP-1", true, vec![mode(2560, 1600, 60, true)], None);
        let display_port = connector(2, "DP-1", false, vec![mode(3840, 2160, 60, true)], None);
        let empty = connector(3, "DP-2", false, Vec::new(), None);

        let connectors = [hdmi.clone(), empty, display_port.clone(), panel.clone()];
        let selected = select_outputs(&connectors).unwrap();

        let names: Vec<&str> = selected
            .iter()
            .map(|output| output.connector.name.as_str())
            .collect();
        assert_eq!(names, ["eDP-1", "DP-1", "HDMI-A-1"]);
        assert_eq!(selected[0].connector, panel);
        assert_eq!(selected[1].connector, display_port);
        assert_eq!(selected[0].mode, mode(2560, 1600, 60, true));
        assert_eq!(selected.len(), 3, "connector without modes must be skipped");
    }

    #[test]
    fn select_outputs_breaks_same_name_ties_by_connector_id() {
        let second = connector(9, "DP-1", false, vec![mode(1280, 720, 60, false)], None);
        let first = connector(5, "DP-1", false, vec![mode(1024, 768, 60, false)], None);
        let selected = select_outputs(&[second, first.clone()]).unwrap();
        assert_eq!(selected[0].connector, first);
    }

    #[test]
    fn select_outputs_and_select_output_do_not_panic_when_empty() {
        assert!(select_outputs(&[]).is_err());
        assert!(select_outputs(&[connector(1, "eDP-1", true, Vec::new(), None)]).is_err());
    }
}
