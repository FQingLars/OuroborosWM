/// Tracks which surface owns keyboard focus so text-input transitions can be
/// mirrored and cleaned up when a focused surface disappears.
///
/// Smithay couples text-input focus to keyboard focus itself: `set_focus`
/// forwards `enter`/`leave` to the text-input instances of the focused surface.
/// This mirror exists so the compositor can notice focus loss caused by surface
/// destruction and clear the protocol focus explicitly.
#[derive(Debug)]
pub(super) struct FocusState<T> {
    pub(super) focused: Option<T>,
}

impl<T> Default for FocusState<T> {
    fn default() -> Self {
        Self { focused: None }
    }
}

impl<T: Clone + PartialEq> FocusState<T> {
    /// Returns `(left, entered)` for a focus change. An unchanged focus
    /// produces `(None, None)` and must not emit protocol events.
    pub(super) fn transition(&mut self, next: Option<T>) -> (Option<T>, Option<T>) {
        if self.focused == next {
            return (None, None);
        }
        let left = self.focused.take();
        self.focused = next.clone();
        (left, next)
    }

    /// Re-synchronizes the mirror with the authoritative keyboard focus.
    pub(super) fn sync(&mut self, focused: Option<T>) {
        self.focused = focused;
    }

    /// Clears the mirror only when `surface` is the focused one.
    pub(super) fn blur(&mut self, surface: &T) -> bool {
        if self.focused.as_ref() == Some(surface) {
            self.focused = None;
            true
        } else {
            false
        }
    }
}
