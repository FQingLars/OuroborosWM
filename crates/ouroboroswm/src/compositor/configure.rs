//! Window configure state for Lua-driven geometry and visibility.
//!
//! Lua owns the policy: it changes an object's `rect` or `visible` through
//! window actions. This module only mirrors the resulting tree state into the
//! client protocols. A Wayland toplevel gets an advisory
//! `xdg_toplevel.State::Suspended` configure while hidden, an X11 window gets
//! `_NET_WM_STATE_HIDDEN`, and `Activated` follows tree focus. Hiding is never
//! expressed by unmapping, zero-sizing, or destroying the role.

use smithay::utils::{Logical, Size};
use smithay::wayland::shell::xdg::ToplevelState;

use super::*;

/// Desired configure state for one client window.
///
/// Comparing the whole state per object also covers same-size transitions:
/// hiding a window does not change its `rect`, but it does change `visible`,
/// and therefore still produces a configure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowConfigure {
    pub size: (i32, i32),
    pub visible: bool,
    pub activated: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}

impl WindowConfigure {
    pub(crate) const fn new(size: (i32, i32), visible: bool, activated: bool) -> Self {
        Self {
            size,
            visible,
            activated,
            maximized: false,
            fullscreen: false,
        }
    }

    /// Marks the window as maximized in the xdg configure state.
    ///
    /// Lua still owns what "maximized" means geometrically; this only mirrors
    /// the `maximized` attribute so clients can drop shadows/rounding and show
    /// their own maximized decorations correctly.
    pub(crate) const fn with_maximized(mut self, maximized: bool) -> Self {
        self.maximized = maximized;
        self
    }

    /// Marks the window as fullscreen in the xdg configure state.
    ///
    /// As with `maximized`, only the protocol state is mirrored; the actual
    /// rectangle still comes from the Lua layout.
    pub(crate) const fn with_fullscreen(mut self, fullscreen: bool) -> Self {
        self.fullscreen = fullscreen;
        self
    }

    /// Whether the window is shown and focused, i.e. `Activated`.
    ///
    /// `Activated` is derived from tree focus only; this module adds no focus
    /// policy of its own.
    const fn activated(self) -> bool {
        self.visible && self.activated
    }

    /// Whether the window is hidden, i.e. `Suspended`.
    const fn suspended(self) -> bool {
        !self.visible
    }
}

/// Applies a desired configure to pending `xdg_toplevel` state.
///
/// `Suspended` is mutually exclusive with `Activated` per the protocol, so
/// both states are always explicitly set or unset instead of relying on
/// whatever the previous pending/current state happened to contain.
pub(crate) fn apply_toplevel_configure(state: &mut ToplevelState, desired: WindowConfigure) {
    state.size = Some(Size::<i32, Logical>::new(
        desired.size.0.max(1),
        desired.size.1.max(1),
    ));
    set_state(state, xdg_toplevel::State::Activated, desired.activated());
    set_state(state, xdg_toplevel::State::Suspended, desired.suspended());
    set_state(state, xdg_toplevel::State::Maximized, desired.maximized);
    set_state(state, xdg_toplevel::State::Fullscreen, desired.fullscreen);
}

fn set_state(state: &mut ToplevelState, kind: xdg_toplevel::State, enabled: bool) {
    if enabled {
        state.states.set(kind);
    } else {
        state.states.unset(kind);
    }
}

/// Whether a configure has to be sent to move from `previous` to `desired`.
///
/// An unchanged visible window never produces a configure; a same-size
/// visibility or focus change does, because those fields are part of the
/// compared state.
pub(crate) fn needs_configure(previous: Option<WindowConfigure>, desired: WindowConfigure) -> bool {
    previous != Some(desired)
}

impl Protocol {
    /// Sends the current size and visibility to a client window if it changed.
    ///
    /// Called for Lua-driven resizes and visibility transitions. The per-object
    /// state keeps pointer-move resizes from spamming configures while still
    /// letting a same-size hide/show through.
    pub(crate) fn configure_window(&mut self, object: ObjectId) {
        let Ok(node) = self.state.workspace.tree.object(object) else {
            return;
        };
        let content = self
            .state
            .workspace
            .content_rect(object)
            .unwrap_or(node.rect());
        let visible = node.visible();
        let activated = self.state.workspace.tree.focused() == Some(object);
        let desired = WindowConfigure::new(
            (
                content.width.round().max(1.0) as i32,
                content.height.round().max(1.0) as i32,
            ),
            visible,
            activated,
        )
        .with_maximized(self.state.workspace.window_maximized(object))
        .with_fullscreen(self.state.workspace.window_fullscreen(object));

        if let Some(surface) = self.state.xwayland.surface_for_object(object).cloned() {
            // X11 has no configure-state set: visibility maps to
            // `_NET_WM_STATE_HIDDEN`/`WM_STATE` and moves need a
            // ConfigurationNotify. Both APIs are idempotent against their own
            // reported state, so no extra bookkeeping is needed.
            if surface.is_hidden() != desired.suspended()
                && let Err(error) = surface.set_hidden(desired.suspended())
            {
                eprintln!("cannot sync X11 window visibility: {error}");
            }
            let target = Rectangle::<i32, Logical>::new(
                Point::from((content.x.round() as i32, content.y.round() as i32)),
                Size::from(desired.size),
            );
            if surface.last_configure() != target {
                configure_surface(&surface, content);
            }
            return;
        }

        if !needs_configure(self.state.configured_windows.get(&object).copied(), desired) {
            return;
        }
        let Some(surface) = self
            .state
            .windows
            .iter()
            .find_map(|(surface, candidate)| (*candidate == object).then(|| surface.clone()))
        else {
            return;
        };
        let Some(toplevel) = self.state.toplevels.get(&surface) else {
            return;
        };
        toplevel.with_pending_state(|state| apply_toplevel_configure(state, desired));
        toplevel.send_configure();
        self.state.configured_windows.insert(object, desired);
    }

    /// Re-sends every client window configure from the tree.
    ///
    /// Hot reload rebuilds the tree with fresh object ids and restores the
    /// persisted `visible` attributes directly, without running Lua window
    /// actions. Clearing the per-object cache and reconfiguring every window
    /// is what clears a stale `Suspended` after a reload.
    pub(crate) fn resync_window_configures(&mut self) {
        self.state.configured_windows.clear();
        let mut objects: Vec<ObjectId> = self.state.windows.values().copied().collect();
        objects.extend(
            self.state
                .x11_hit_targets()
                .into_iter()
                .map(|(object, _)| object),
        );
        let mut seen = HashSet::new();
        for object in objects {
            if seen.insert(object) && self.state.workspace.is_window_object(object) {
                self.configure_window(object);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(desired: WindowConfigure) -> ToplevelState {
        let mut state = ToplevelState::default();
        apply_toplevel_configure(&mut state, desired);
        state
    }

    #[test]
    fn hidden_window_is_suspended_and_not_activated() {
        let state = states(WindowConfigure::new((800, 600), false, true));
        assert!(state.states.contains(xdg_toplevel::State::Suspended));
        assert!(!state.states.contains(xdg_toplevel::State::Activated));
    }

    #[test]
    fn visible_focused_window_is_activated_without_suspended() {
        let state = states(WindowConfigure::new((800, 600), true, true));
        assert!(state.states.contains(xdg_toplevel::State::Activated));
        assert!(!state.states.contains(xdg_toplevel::State::Suspended));
    }

    #[test]
    fn maximized_is_mirrored_into_the_toplevel_state() {
        let state = states(WindowConfigure::new((1920, 1080), true, true).with_maximized(true));
        assert!(state.states.contains(xdg_toplevel::State::Maximized));
        let restored = states(WindowConfigure::new((800, 600), true, true));
        assert!(!restored.states.contains(xdg_toplevel::State::Maximized));
    }

    #[test]
    fn fullscreen_is_mirrored_into_the_toplevel_state() {
        let state = states(WindowConfigure::new((2560, 1600), true, true).with_fullscreen(true));
        assert!(state.states.contains(xdg_toplevel::State::Fullscreen));
        let restored = states(WindowConfigure::new((800, 600), true, true));
        assert!(!restored.states.contains(xdg_toplevel::State::Fullscreen));
    }

    #[test]
    fn visible_unfocused_window_clears_stale_states() {
        let mut state = ToplevelState::default();
        state.states.set(xdg_toplevel::State::Suspended);
        state.states.set(xdg_toplevel::State::Activated);
        apply_toplevel_configure(&mut state, WindowConfigure::new((800, 600), true, false));
        assert!(!state.states.contains(xdg_toplevel::State::Activated));
        assert!(!state.states.contains(xdg_toplevel::State::Suspended));
    }

    #[test]
    fn showing_a_window_clears_suspended_with_the_same_size() {
        let hidden = WindowConfigure::new((800, 600), false, true);
        let shown = WindowConfigure::new((800, 600), true, true);
        assert_eq!(hidden.size, shown.size);
        assert_ne!(hidden, shown);

        let mut state = states(hidden);
        apply_toplevel_configure(&mut state, shown);
        assert!(!state.states.contains(xdg_toplevel::State::Suspended));
        assert!(state.states.contains(xdg_toplevel::State::Activated));
    }

    #[test]
    fn configure_never_sets_activated_and_suspended_together() {
        for visible in [false, true] {
            for activated in [false, true] {
                let state = states(WindowConfigure::new((10, 10), visible, activated));
                let both = state.states.contains(xdg_toplevel::State::Activated)
                    && state.states.contains(xdg_toplevel::State::Suspended);
                assert!(!both, "visible={visible} activated={activated}");
            }
        }
    }

    #[test]
    fn unchanged_visible_windows_do_not_get_another_configure() {
        let current = WindowConfigure::new((800, 600), true, true);
        assert!(!needs_configure(Some(current), current));
        assert!(needs_configure(None, current));

        let hidden = WindowConfigure::new((800, 600), false, false);
        assert!(needs_configure(Some(current), hidden));
        assert!(needs_configure(Some(hidden), current));

        let unfocused = WindowConfigure::new((800, 600), true, false);
        assert!(needs_configure(Some(current), unfocused));
        let resized = WindowConfigure::new((1024, 768), true, true);
        assert!(needs_configure(Some(current), resized));
    }
}
