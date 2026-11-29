//! Pure geometry and protocol-value mapping for `zwlr_layer_shell_v1`.
//!
//! The compositor only decides where a layer surface sits from its output
//! rectangle, anchors, margins and requested size. Exclusive zones are exposed
//! to Lua through object attributes; moving normal windows out of a strut is
//! layout policy and must stay in Lua.

use ouroboroswm_core::Rect;
use smithay::wayland::shell::wlr_layer::{
    Anchor, ExclusiveZone, KeyboardInteractivity, Layer, Margins,
};

/// Stacking band of the background layer: above the desktop backdrop, below
/// every client window.
pub(crate) const BACKGROUND_Z: i32 = -2_000;
/// Stacking band of the bottom layer: still below client windows.
pub(crate) const BOTTOM_Z: i32 = -1_000;
/// Stacking band of the top layer: above client windows and the panel.
pub(crate) const TOP_Z: i32 = 2_000;
/// Stacking band of the overlay layer: above the panel and layer surfaces,
/// below the built-in inspector (10 000) and the compositor cursor.
pub(crate) const OVERLAY_Z: i32 = 9_000;

/// Z used by the desktop backdrop in [`crate::workspace::Workspace::scene`].
///
/// It must be lower than [`BACKGROUND_Z`] so a wallpaper layer can cover the
/// configured desktop colour.
pub(crate) const DESKTOP_BACKGROUND_Z: i32 = -10_000;

/// The layer a `zwlr_layer_shell_v1` surface requested.
#[must_use]
pub(crate) const fn layer_z(layer: Layer) -> i32 {
    match layer {
        Layer::Background => BACKGROUND_Z,
        Layer::Bottom => BOTTOM_Z,
        Layer::Top => TOP_Z,
        Layer::Overlay => OVERLAY_Z,
    }
}

/// Places one layer surface inside an output viewport.
///
/// This mirrors the `wlr-layer-shell` arrange rules without maintaining a
/// per-output exclusive zone:
///
/// - margins only apply to the anchored edges,
/// - a requested dimension is clamped to the available space,
/// - a zero requested dimension becomes half of the available space,
/// - anchoring both parallel edges stretches the surface across that axis.
#[must_use]
pub(crate) fn layer_placement(
    output: Rect,
    requested: (i32, i32),
    anchor: Anchor,
    margin: Margins,
) -> Rect {
    let output_x = output.x.round() as i32;
    let output_y = output.y.round() as i32;
    let output_width = output.width.round().max(0.0) as i32;
    let output_height = output.height.round().max(0.0) as i32;

    let left = anchor.contains(Anchor::LEFT);
    let right = anchor.contains(Anchor::RIGHT);
    let top = anchor.contains(Anchor::TOP);
    let bottom = anchor.contains(Anchor::BOTTOM);

    let available_width = output_width
        .saturating_sub(if left { margin.left } else { 0 })
        .saturating_sub(if right { margin.right } else { 0 })
        .max(0);
    let available_height = output_height
        .saturating_sub(if top { margin.top } else { 0 })
        .saturating_sub(if bottom { margin.bottom } else { 0 })
        .max(0);

    let mut width = requested.0.max(0).min(available_width);
    if width == 0 {
        width = available_width / 2;
    }
    if left && right {
        width = available_width;
    }

    let mut height = requested.1.max(0).min(available_height);
    if height == 0 {
        height = available_height / 2;
    }
    if top && bottom {
        height = available_height;
    }

    let x = if left {
        output_x.saturating_add(margin.left)
    } else if right {
        output_x.saturating_add(available_width - width)
    } else {
        output_x.saturating_add((available_width - width) / 2)
    };
    let y = if top {
        output_y.saturating_add(margin.top)
    } else if bottom {
        output_y.saturating_add(available_height - height)
    } else {
        output_y.saturating_add((available_height - height) / 2)
    };

    Rect::new(x as f32, y as f32, width as f32, height as f32)
}

/// Effective exclusive strut `(edge, distance including that edge's margin)`.
///
/// A client's exclusive zone only counts when exactly one edge is implied by
/// the anchors or set explicitly. Two parallel edges, a corner, no anchors and
/// all four edges are neutral, matching Smithay's `effective_exclusive_zone`.
#[must_use]
pub(crate) fn layer_strut(
    anchor: Anchor,
    zone: ExclusiveZone,
    exclusive_edge: Option<Anchor>,
    margin: Margins,
) -> Option<(Anchor, i32)> {
    let ExclusiveZone::Exclusive(amount) = zone else {
        return None;
    };
    let edge = effective_exclusive_edge(anchor, exclusive_edge)?;
    let amount = i32::try_from(amount).unwrap_or(i32::MAX);
    Some((edge, amount.saturating_add(margin_for_edge(margin, edge))))
}

/// Single edge used by an exclusive zone, explicit or implied by the anchors.
#[must_use]
pub(crate) fn effective_exclusive_edge(
    anchor: Anchor,
    exclusive_edge: Option<Anchor>,
) -> Option<Anchor> {
    exclusive_edge
        .filter(|edge| edge.bits().count_ones() == 1)
        .or_else(|| implied_exclusive_edge(anchor))
}

fn implied_exclusive_edge(anchor: Anchor) -> Option<Anchor> {
    match anchor.bits().count_ones() {
        0 | 2 | 4 => None,
        1 => Some(anchor),
        3 => match anchor.complement() {
            Anchor::TOP => Some(Anchor::BOTTOM),
            Anchor::BOTTOM => Some(Anchor::TOP),
            Anchor::LEFT => Some(Anchor::RIGHT),
            Anchor::RIGHT => Some(Anchor::LEFT),
            _ => None,
        },
        _ => None,
    }
}

fn margin_for_edge(margin: Margins, edge: Anchor) -> i32 {
    if edge.contains(Anchor::TOP) {
        margin.top
    } else if edge.contains(Anchor::BOTTOM) {
        margin.bottom
    } else if edge.contains(Anchor::LEFT) {
        margin.left
    } else {
        margin.right
    }
}

/// Output viewport index for a global scene point.
///
/// The containing output wins; otherwise the nearest viewport is used. An
/// empty output list has no index.
#[must_use]
pub(crate) fn output_index_for_point(rects: &[Rect], point: (f64, f64)) -> Option<usize> {
    if rects.is_empty() {
        return None;
    }
    if let Some(index) = rects.iter().position(|rect| {
        point.0 >= f64::from(rect.x)
            && point.0 < f64::from(rect.x + rect.width)
            && point.1 >= f64::from(rect.y)
            && point.1 < f64::from(rect.y + rect.height)
    }) {
        return Some(index);
    }
    rects
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            distance_to_rect(**a, point).total_cmp(&distance_to_rect(**b, point))
        })
        .map(|(index, _)| index)
}

fn distance_to_rect(rect: Rect, point: (f64, f64)) -> f64 {
    let right = f64::from(rect.x + rect.width);
    let bottom = f64::from(rect.y + rect.height);
    let x = point.0.clamp(f64::from(rect.x), right);
    let y = point.1.clamp(f64::from(rect.y), bottom);
    let dx = point.0 - x;
    let dy = point.1 - y;
    dx * dx + dy * dy
}

#[must_use]
pub(crate) const fn layer_name(layer: Layer) -> &'static str {
    match layer {
        Layer::Background => "background",
        Layer::Bottom => "bottom",
        Layer::Top => "top",
        Layer::Overlay => "overlay",
    }
}

/// Canonical, Lua-friendly anchor string (`top|left|right`).
#[must_use]
pub(crate) fn anchor_names(anchor: Anchor) -> String {
    let mut names = Vec::with_capacity(4);
    if anchor.contains(Anchor::TOP) {
        names.push("top");
    }
    if anchor.contains(Anchor::BOTTOM) {
        names.push("bottom");
    }
    if anchor.contains(Anchor::LEFT) {
        names.push("left");
    }
    if anchor.contains(Anchor::RIGHT) {
        names.push("right");
    }
    names.join("|")
}

#[must_use]
pub(crate) fn edge_name(edge: Anchor) -> &'static str {
    if edge.contains(Anchor::TOP) {
        "top"
    } else if edge.contains(Anchor::BOTTOM) {
        "bottom"
    } else if edge.contains(Anchor::LEFT) {
        "left"
    } else {
        "right"
    }
}

#[must_use]
pub(crate) const fn keyboard_interactivity_name(
    interactivity: KeyboardInteractivity,
) -> &'static str {
    match interactivity {
        KeyboardInteractivity::None => "none",
        KeyboardInteractivity::Exclusive => "exclusive",
        KeyboardInteractivity::OnDemand => "ondemand",
    }
}

#[must_use]
pub(crate) const fn exclusive_zone_value(zone: ExclusiveZone) -> i64 {
    match zone {
        ExclusiveZone::Exclusive(amount) => amount as i64,
        ExclusiveZone::Neutral => 0,
        ExclusiveZone::DontCare => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DESKTOP_BACKGROUND_Z, anchor_names, effective_exclusive_edge, keyboard_interactivity_name,
        layer_name, layer_placement, layer_strut, layer_z, output_index_for_point,
    };
    use ouroboroswm_core::Rect;
    use smithay::wayland::shell::wlr_layer::{
        Anchor, ExclusiveZone, KeyboardInteractivity, Layer, Margins,
    };

    fn margins() -> Margins {
        Margins {
            top: 10,
            right: 20,
            bottom: 30,
            left: 40,
        }
    }

    fn anchor(bits: u32) -> Anchor {
        Anchor::from_bits(bits).expect("all four anchor bits are defined")
    }

    #[test]
    fn layer_z_keeps_the_protocol_ordering() {
        assert_eq!(DESKTOP_BACKGROUND_Z, -10_000);
        assert_eq!(layer_z(Layer::Background), -2_000);
        assert_eq!(layer_z(Layer::Bottom), -1_000);
        assert_eq!(layer_z(Layer::Top), 2_000);
        assert_eq!(layer_z(Layer::Overlay), 9_000);
    }

    #[test]
    fn every_anchor_combination_places_and_sizes_the_surface() {
        let output = Rect::new(100.0, 50.0, 1000.0, 600.0);
        let margin = margins();
        let requested = (300, 200);

        for bits in 0..16 {
            let anchor = anchor(bits);
            let rect = layer_placement(output, requested, anchor, margin);

            let left = anchor.contains(Anchor::LEFT);
            let right = anchor.contains(Anchor::RIGHT);
            let top = anchor.contains(Anchor::TOP);
            let bottom = anchor.contains(Anchor::BOTTOM);

            let available_width =
                1000 - i32::from(left) * margin.left - i32::from(right) * margin.right;
            let available_height =
                600 - i32::from(top) * margin.top - i32::from(bottom) * margin.bottom;

            let mut width = 300.min(available_width);
            if left && right {
                width = available_width;
            }
            let mut height = 200.min(available_height);
            if top && bottom {
                height = available_height;
            }

            let x = if left {
                100 + margin.left
            } else if right {
                100 + available_width - width
            } else {
                100 + (available_width - width) / 2
            };
            let y = if top {
                50 + margin.top
            } else if bottom {
                50 + available_height - height
            } else {
                50 + (available_height - height) / 2
            };

            assert_eq!(
                rect,
                Rect::new(x as f32, y as f32, width as f32, height as f32),
                "anchor bits {bits:04b} placed incorrectly"
            );
        }
    }

    #[test]
    fn explicit_size_is_clamped_to_the_available_space() {
        let output = Rect::new(0.0, 0.0, 800.0, 600.0);
        let margin = Margins {
            left: 16,
            right: 24,
            ..Margins::default()
        };
        let rect = layer_placement(output, (2000, 2000), Anchor::LEFT, margin);
        assert_eq!(rect, Rect::new(16.0, 0.0, 784.0, 600.0));

        let rect = layer_placement(output, (2000, 2000), Anchor::LEFT | Anchor::TOP, margin);
        assert_eq!(rect, Rect::new(16.0, 0.0, 784.0, 600.0));
    }

    #[test]
    fn zero_size_uses_half_of_the_available_space() {
        let output = Rect::new(0.0, 0.0, 800.0, 600.0);
        let rect = layer_placement(output, (0, 0), Anchor::empty(), Margins::default());
        assert_eq!(rect, Rect::new(200.0, 150.0, 400.0, 300.0));
    }

    #[test]
    fn anchored_edges_apply_their_own_margin() {
        let output = Rect::new(0.0, 0.0, 800.0, 600.0);
        let margin = Margins {
            top: 5,
            right: 7,
            bottom: 11,
            left: 13,
        };
        assert_eq!(
            layer_placement(output, (100, 40), Anchor::TOP | Anchor::LEFT, margin),
            Rect::new(13.0, 5.0, 100.0, 40.0)
        );
        assert_eq!(
            layer_placement(output, (100, 40), Anchor::BOTTOM | Anchor::RIGHT, margin),
            Rect::new(693.0, 549.0, 100.0, 40.0)
        );
        assert_eq!(
            layer_placement(
                output,
                (0, 30),
                Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
                margin
            ),
            Rect::new(13.0, 5.0, 780.0, 30.0)
        );
    }

    #[test]
    fn exclusive_zone_reports_its_effective_edge_and_margin() {
        let margin = Margins {
            top: 5,
            right: 7,
            bottom: 11,
            left: 13,
        };
        assert_eq!(
            layer_strut(
                Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
                ExclusiveZone::Exclusive(30),
                None,
                margin
            ),
            Some((Anchor::TOP, 35))
        );
        assert_eq!(
            layer_strut(Anchor::BOTTOM, ExclusiveZone::Exclusive(20), None, margin),
            Some((Anchor::BOTTOM, 31))
        );
        assert_eq!(
            layer_strut(Anchor::LEFT, ExclusiveZone::Exclusive(20), None, margin),
            Some((Anchor::LEFT, 33))
        );
        assert_eq!(
            layer_strut(Anchor::RIGHT, ExclusiveZone::Exclusive(20), None, margin),
            Some((Anchor::RIGHT, 27))
        );
    }

    #[test]
    fn exclusive_zone_is_ignored_without_a_single_edge() {
        assert_eq!(
            layer_strut(
                Anchor::empty(),
                ExclusiveZone::Exclusive(30),
                None,
                Margins::default()
            ),
            None
        );
        // A corner is neutral.
        assert_eq!(
            layer_strut(
                Anchor::TOP | Anchor::LEFT,
                ExclusiveZone::Exclusive(30),
                None,
                Margins::default()
            ),
            None
        );
        // Two parallel edges are neutral too.
        assert_eq!(
            layer_strut(
                Anchor::TOP | Anchor::BOTTOM,
                ExclusiveZone::Exclusive(30),
                None,
                Margins::default()
            ),
            None
        );
        assert_eq!(
            layer_strut(
                Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                ExclusiveZone::Exclusive(30),
                None,
                Margins::default()
            ),
            None
        );
        assert_eq!(
            layer_strut(
                Anchor::TOP,
                ExclusiveZone::Neutral,
                None,
                Margins::default()
            ),
            None
        );
        assert_eq!(
            layer_strut(
                Anchor::TOP,
                ExclusiveZone::DontCare,
                None,
                Margins::default()
            ),
            None
        );
    }

    #[test]
    fn explicit_exclusive_edge_wins_over_the_implied_one() {
        assert_eq!(
            effective_exclusive_edge(Anchor::TOP, Some(Anchor::BOTTOM)),
            Some(Anchor::BOTTOM)
        );
        assert_eq!(
            effective_exclusive_edge(Anchor::TOP | Anchor::LEFT, None),
            None
        );
        assert_eq!(
            effective_exclusive_edge(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, None),
            Some(Anchor::TOP)
        );
        assert_eq!(
            layer_strut(
                Anchor::TOP | Anchor::BOTTOM,
                ExclusiveZone::Exclusive(10),
                Some(Anchor::BOTTOM),
                Margins::default()
            ),
            Some((Anchor::BOTTOM, 10))
        );
    }

    #[test]
    fn names_and_values_are_stable_for_lua() {
        assert_eq!(layer_name(Layer::Background), "background");
        assert_eq!(layer_name(Layer::Bottom), "bottom");
        assert_eq!(layer_name(Layer::Top), "top");
        assert_eq!(layer_name(Layer::Overlay), "overlay");
        assert_eq!(
            anchor_names(Anchor::TOP | Anchor::LEFT),
            "top|left".to_owned()
        );
        assert_eq!(anchor_names(Anchor::empty()), String::new());
        assert_eq!(
            keyboard_interactivity_name(KeyboardInteractivity::None),
            "none"
        );
        assert_eq!(
            keyboard_interactivity_name(KeyboardInteractivity::Exclusive),
            "exclusive"
        );
        assert_eq!(
            keyboard_interactivity_name(KeyboardInteractivity::OnDemand),
            "ondemand"
        );
        assert_eq!(
            super::exclusive_zone_value(ExclusiveZone::Exclusive(30)),
            30
        );
        assert_eq!(super::exclusive_zone_value(ExclusiveZone::Neutral), 0);
        assert_eq!(super::exclusive_zone_value(ExclusiveZone::DontCare), -1);
        assert_eq!(super::edge_name(Anchor::RIGHT), "right");
    }

    #[test]
    fn output_selection_prefers_containment_then_distance() {
        let rects = [
            Rect::new(0.0, 0.0, 800.0, 600.0),
            Rect::new(800.0, 0.0, 1024.0, 768.0),
        ];
        assert_eq!(output_index_for_point(&rects, (10.0, 10.0)), Some(0));
        assert_eq!(output_index_for_point(&rects, (900.0, 10.0)), Some(1));
        assert_eq!(output_index_for_point(&rects, (-50.0, 100.0)), Some(0));
        assert_eq!(output_index_for_point(&rects, (5000.0, 100.0)), Some(1));
        assert_eq!(output_index_for_point(&[], (0.0, 0.0)), None);
    }
}
