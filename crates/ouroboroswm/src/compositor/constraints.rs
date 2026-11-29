use super::*;
use smithay::wayland::compositor::{RectangleKind, RegionAttributes};
use smithay::wayland::pointer_constraints::PointerConstraint;

/// Kind of pointer constraint a client requested for a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConstraintKind {
    Locked,
    Confined,
}

/// A client constraint resolved from Smithay's surface data into plain values,
/// so constraint math stays independent of the protocol objects.
#[derive(Debug)]
pub(super) struct ActiveConstraint {
    pub(super) kind: ConstraintKind,
    pub(super) region: Option<RegionAttributes>,
}

/// What a motion request should do after constraints were applied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PointerMotion {
    /// Send the pointer event at this scene-space location.
    Send(Point<f64, Logical>),
    /// A locked pointer must not emit motion or leave events.
    Frozen,
}

/// Client constraint bookkeeping keyed by the constrained surface.
#[derive(Debug)]
pub(super) struct PointerConstraintRecord {
    pub(super) pointer: PointerHandle<State>,
    /// Surface-local pointer position frozen when a lock activated.
    pub(super) locked_at: Option<Point<f64, Logical>>,
}

/// Looks up a constraint on `surface` and activates it when the pointer is
/// inside its region. Returns the constraint kind and current region.
pub(super) fn activate_constraint_if_inside(
    surface: &WlSurface,
    pointer: &PointerHandle<State>,
    local: Point<f64, Logical>,
    size: Size<f64, Logical>,
) -> Option<ActiveConstraint> {
    with_pointer_constraint(surface, pointer, |constraint| {
        let constraint = constraint?;
        let kind = constraint_kind(&constraint);
        let region = constraint.region().cloned();
        if !constraint.is_active() {
            if !constraint_region_contains(region.as_ref(), size, local) {
                return None;
            }
            constraint.activate();
        }
        Some(ActiveConstraint { kind, region })
    })
}

/// Returns the already-active constraint on `surface`, if any.
pub(super) fn active_constraint(
    surface: &WlSurface,
    pointer: &PointerHandle<State>,
) -> Option<ActiveConstraint> {
    with_pointer_constraint(surface, pointer, |constraint| {
        let constraint = constraint?;
        if !constraint.is_active() {
            return None;
        }
        Some(ActiveConstraint {
            kind: constraint_kind(&constraint),
            region: constraint.region().cloned(),
        })
    })
}

fn constraint_kind(constraint: &PointerConstraint) -> ConstraintKind {
    match constraint {
        PointerConstraint::Locked(_) => ConstraintKind::Locked,
        PointerConstraint::Confined(_) => ConstraintKind::Confined,
    }
}

/// What to do with a motion request under an optional constraint.
///
/// A popup grab takes precedence: the requested location is passed through and
/// a frozen lock position is left untouched.
pub(super) fn constraint_motion(
    popup_grab_active: bool,
    requested: Point<f64, Logical>,
    origin: Point<f64, Logical>,
    size: Size<f64, Logical>,
    constraint: Option<&ActiveConstraint>,
    frozen: Option<Point<f64, Logical>>,
) -> (PointerMotion, Option<Point<f64, Logical>>) {
    let Some(constraint) = constraint.filter(|_| !popup_grab_active) else {
        return (PointerMotion::Send(requested), frozen);
    };
    let local = requested - origin;
    match constraint.kind {
        ConstraintKind::Locked => {
            let frozen = locked_local(local, frozen);
            (PointerMotion::Frozen, Some(frozen))
        }
        ConstraintKind::Confined => (
            PointerMotion::Send(origin + confine_local(local, size, constraint.region.as_ref())),
            frozen,
        ),
    }
}

/// A locked pointer keeps its first surface-local position.
fn locked_local(
    requested: Point<f64, Logical>,
    frozen: Option<Point<f64, Logical>>,
) -> Point<f64, Logical> {
    frozen.unwrap_or(requested)
}

/// Whether a surface-local point is inside the constraint's region (or the
/// whole surface when the client passed a null region).
fn constraint_region_contains(
    region: Option<&RegionAttributes>,
    size: Size<f64, Logical>,
    point: Point<f64, Logical>,
) -> bool {
    clamp_to_rect(point, Rectangle::from_size(size)) == point
        && region.is_none_or(|region| region_contains(region, point))
}

/// Clamps a surface-local point into the constraint region, or the whole
/// surface when no region was supplied.
pub(super) fn confine_local(
    point: Point<f64, Logical>,
    size: Size<f64, Logical>,
    region: Option<&RegionAttributes>,
) -> Point<f64, Logical> {
    let point = clamp_to_rect(point, Rectangle::from_size(size));
    let Some(region) = region else {
        return point;
    };
    if region_contains(region, point) {
        return point;
    }
    region
        .rects
        .iter()
        .filter_map(|(kind, rect)| {
            if !matches!(kind, RectangleKind::Add) {
                return None;
            }
            let candidate = clamp_to_rect(point, region_rect(rect));
            region_contains(region, candidate).then_some(candidate)
        })
        .min_by(|a, b| distance_squared(*a, point).total_cmp(&distance_squared(*b, point)))
        .unwrap_or(point)
}

/// Clamps a point into a closed rectangle. Zero or negative extents collapse to
/// the rectangle origin instead of panicking.
fn clamp_to_rect(point: Point<f64, Logical>, rect: Rectangle<f64, Logical>) -> Point<f64, Logical> {
    let right = rect.loc.x + rect.size.w.max(0.0);
    let bottom = rect.loc.y + rect.size.h.max(0.0);
    Point::new(
        point.x.clamp(rect.loc.x, right),
        point.y.clamp(rect.loc.y, bottom),
    )
}

/// Region membership with closed edges. `RegionAttributes::contains` compares
/// integer coordinates with half-open edges; pointer positions are fractional,
/// so closed edges keep a clamped point inside the region it was clamped to.
fn region_contains(region: &RegionAttributes, point: Point<f64, Logical>) -> bool {
    let mut inside = false;
    for (kind, rect) in &region.rects {
        let in_rect = point.x >= f64::from(rect.loc.x)
            && point.x <= f64::from(rect.loc.x + rect.size.w)
            && point.y >= f64::from(rect.loc.y)
            && point.y <= f64::from(rect.loc.y + rect.size.h);
        if in_rect {
            match kind {
                RectangleKind::Add => inside = true,
                RectangleKind::Subtract => inside = false,
            }
        }
    }
    inside
}

fn region_rect(rect: &Rectangle<i32, Logical>) -> Rectangle<f64, Logical> {
    Rectangle::new(
        Point::new(f64::from(rect.loc.x), f64::from(rect.loc.y)),
        Size::new(f64::from(rect.size.w.max(0)), f64::from(rect.size.h.max(0))),
    )
}

fn distance_squared(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}
