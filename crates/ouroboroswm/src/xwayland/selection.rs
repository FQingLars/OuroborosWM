//! CLIPBOARD and PRIMARY selection bridging between Wayland clients and X11
//! clients managed by XWayland.
//!
//! Only text is bridged. A Wayland source that offers at least one text MIME
//! type is announced to XWM through `X11Wm::new_selection`; X11 then asks for
//! `TARGETS`, `UTF8_STRING`, `STRING` or `TEXT` and the matching request is
//! proxied to the Wayland source. In the other direction an X11 owner is
//! exposed as a compositor-provided Wayland selection and each `receive` is
//! answered by `X11Wm::send_selection`, which pumps the X11 property into the
//! Wayland fd through calloop without blocking this loop.
//!
//! Neither direction holds protocol state while waiting for the peer: the
//! X11 side owns its own nonblocking pipes and the Wayland side only forwards
//! file descriptors.

use smithay::wayland::selection::SelectionTarget;

/// MIME types used by Wayland clients for clipboard/primary text.
const MIME_UTF8: &str = "text/plain;charset=utf-8";
const MIME_PLAIN: &str = "text/plain";
const MIME_X11_STRING: &str = "STRING";

/// Text formats understood by both sides. X11 `UTF8_STRING` and Wayland
/// `text/plain;charset=utf-8` are the same format; X11 `STRING`/`TEXT` are not
/// byte-identical in theory, but in practice every toolkit in scope copies
/// UTF-8 payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextFormat {
    Utf8,
    Plain,
    X11String,
}

impl TextFormat {
    fn from_mime(mime: &str) -> Option<Self> {
        let mime = mime.trim();
        if mime.eq_ignore_ascii_case("text/plain;charset=utf-8")
            || mime.eq_ignore_ascii_case("utf8_string")
        {
            Some(Self::Utf8)
        } else if mime.eq_ignore_ascii_case("text/plain") || mime.eq_ignore_ascii_case("text") {
            Some(Self::Plain)
        } else if mime.eq_ignore_ascii_case("string") {
            Some(Self::X11String)
        } else {
            None
        }
    }

    fn wayland_mime(self) -> &'static str {
        match self {
            Self::Utf8 => MIME_UTF8,
            Self::Plain => MIME_PLAIN,
            Self::X11String => MIME_X11_STRING,
        }
    }
}

/// MIME types to advertise as the X11 selection targets for a Wayland source.
///
/// Any text source gets the full set of X11 text targets: XWM maps
/// `text/plain;charset=utf-8` to `UTF8_STRING`, `text/plain` to `TEXT` and
/// `STRING` to the ICCCM `STRING` atom. Byte serving goes through
/// [`pick_source_mime`], so an X11 client asking for one of the aliases still
/// reads from a MIME type the Wayland source actually advertised.
pub(crate) fn mime_types_for_x11(wayland_mimes: &[String]) -> Vec<String> {
    if !wayland_mimes
        .iter()
        .any(|mime| TextFormat::from_mime(mime).is_some())
    {
        return Vec::new();
    }
    vec![
        MIME_UTF8.to_owned(),
        MIME_PLAIN.to_owned(),
        MIME_X11_STRING.to_owned(),
    ]
}

/// MIME types to expose to Wayland clients for an X11 selection.
///
/// Any text owner gets the full set of Wayland text targets: the standard
/// `text/plain;charset=utf-8` and `text/plain`, plus the X11-style `STRING`
/// that some toolkits still request. Byte serving goes through
/// [`pick_source_mime`], so a client requesting one of the aliases still reads
/// a target atom the X11 owner actually offered.
pub(crate) fn mime_types_for_wayland(x11_mimes: &[String]) -> Vec<String> {
    if !x11_mimes
        .iter()
        .any(|mime| TextFormat::from_mime(mime).is_some())
    {
        return Vec::new();
    }
    [TextFormat::Utf8, TextFormat::Plain, TextFormat::X11String]
        .map(TextFormat::wayland_mime)
        .map(str::to_owned)
        .to_vec()
}

/// Picks a MIME type from an owner that can satisfy `requested`.
///
/// The two sides name text formats independently: X11 asks for `UTF8_STRING`
/// or `STRING` while Wayland clients request `text/plain;charset=utf-8` or
/// `text/plain`. An exact match is preferred and otherwise the closest text
/// format of the owner is used. Returns `None` when the owner has no text
/// format to serve.
pub(crate) fn pick_source_mime(requested: &str, offered: &[String]) -> Option<String> {
    let requested_format = TextFormat::from_mime(requested)?;
    if let Some(exact) = offered
        .iter()
        .find(|mime| mime.eq_ignore_ascii_case(requested))
    {
        return Some(exact.clone());
    }
    let preference = match requested_format {
        TextFormat::Utf8 => [TextFormat::Utf8, TextFormat::Plain, TextFormat::X11String],
        TextFormat::Plain | TextFormat::X11String => {
            [TextFormat::Plain, TextFormat::Utf8, TextFormat::X11String]
        }
    };
    preference.into_iter().find_map(|format| {
        offered
            .iter()
            .find(|mime| TextFormat::from_mime(mime) == Some(format))
            .cloned()
    })
}

/// A Wayland selection exposed to X11 through the XWM proxy window.
///
/// Only the advertised MIME types are kept: the actual data transfer is
/// resolved by Smithay from the seat's current selection, so no Wayland
/// resource is retained across a source change.
#[derive(Debug)]
struct WaylandSelection {
    /// MIME types as advertised by the Wayland source.
    mime_types: Vec<String>,
    /// Text MIME types the X11 selection owner advertises for this source.
    x11_mime_types: Vec<String>,
}

/// An X11 selection exposed to Wayland through a compositor-provided source.
///
/// The owner's advertised targets are kept so a Wayland request can be mapped
/// back to a target the X11 client actually supports.
#[derive(Debug)]
struct X11Selection {
    /// MIME types as resolved from the owner's `TARGETS` reply.
    mime_types: Vec<String>,
}

const CLIPBOARD: usize = 0;
const PRIMARY: usize = 1;

const fn slot(target: SelectionTarget) -> usize {
    match target {
        SelectionTarget::Clipboard => CLIPBOARD,
        SelectionTarget::Primary => PRIMARY,
    }
}

/// Bookkeeping for both selection targets.
///
/// A target is either owned by a Wayland client (and proxied to X11) or by an
/// X11 client (and exposed as a compositor-provided Wayland selection). Keeping
/// this separate from the XWM types makes the ownership transitions testable
/// without an X server or Wayland display.
#[derive(Debug, Default)]
pub(crate) struct SelectionBridge {
    wayland: [Option<WaylandSelection>; 2],
    x11: [Option<X11Selection>; 2],
}

impl SelectionBridge {
    /// Records a Wayland selection and returns the X11 mime types to advertise.
    ///
    /// An empty result means there is no bridged text format and the X11
    /// selection owner must be cleared instead.
    pub(crate) fn set_wayland_source(
        &mut self,
        target: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) -> Vec<String> {
        let slot = slot(target);
        self.x11[slot] = None;
        let Some(mime_types) = mime_types else {
            self.wayland[slot] = None;
            return Vec::new();
        };
        let x11_mime_types = mime_types_for_x11(&mime_types);
        self.wayland[slot] = Some(WaylandSelection {
            mime_types,
            x11_mime_types: x11_mime_types.clone(),
        });
        x11_mime_types
    }

    /// X11 mime types to announce for the current Wayland selection, if any.
    pub(crate) fn wayland_x11_mime_types(&self, target: SelectionTarget) -> Option<Vec<String>> {
        let selection = self.wayland[slot(target)].as_ref()?;
        (!selection.x11_mime_types.is_empty()).then(|| selection.x11_mime_types.clone())
    }

    /// Whether the target is currently backed by a Wayland client.
    pub(crate) fn has_wayland_source(&self, target: SelectionTarget) -> bool {
        self.wayland[slot(target)]
            .as_ref()
            .is_some_and(|selection| !selection.x11_mime_types.is_empty())
    }

    /// MIME types advertised by the current Wayland source.
    pub(crate) fn wayland_mime_types(&self, target: SelectionTarget) -> Option<&[String]> {
        let selection = self.wayland[slot(target)].as_ref()?;
        (!selection.x11_mime_types.is_empty()).then_some(selection.mime_types.as_slice())
    }

    /// Records an X11-owned selection and returns the Wayland MIME types to
    /// expose. An empty result clears the Wayland-side selection: X11 owns
    /// something that cannot be bridged as text.
    pub(crate) fn set_x11_source(
        &mut self,
        target: SelectionTarget,
        mime_types: &[String],
    ) -> Vec<String> {
        let slot = slot(target);
        // X11 became the owner; the previous Wayland source was already
        // cancelled by the wayland selection machinery.
        self.wayland[slot] = None;
        let wayland_mime_types = mime_types_for_wayland(mime_types);
        if wayland_mime_types.is_empty() {
            self.x11[slot] = None;
            return Vec::new();
        }
        self.x11[slot] = Some(X11Selection {
            mime_types: mime_types.to_vec(),
        });
        wayland_mime_types
    }

    /// Forgets an X11-owned selection that the owner cleared.
    pub(crate) fn clear_x11_source(&mut self, target: SelectionTarget) {
        let slot = slot(target);
        self.x11[slot] = None;
        self.wayland[slot] = None;
    }

    /// Target atoms advertised by the X11 owner, used to serve Wayland reads.
    pub(crate) fn x11_owner_mime_types(&self, target: SelectionTarget) -> Option<&[String]> {
        let selection = self.x11[slot(target)].as_ref()?;
        Some(selection.mime_types.as_slice())
    }

    /// Forgets the X11 side after the XWayland connection dies. Returns which
    /// targets must have their Wayland offer cleared.
    pub(crate) fn clear_x11_ownership(&mut self) -> [bool; 2] {
        let owned = [self.x11[CLIPBOARD].is_some(), self.x11[PRIMARY].is_some()];
        self.x11 = [None, None];
        owned
    }
}

#[cfg(test)]
mod tests {
    use super::{SelectionBridge, mime_types_for_wayland, mime_types_for_x11, pick_source_mime};
    use smithay::wayland::selection::SelectionTarget;

    fn mimes(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn wayland_text_source_gets_every_x11_text_target() {
        assert_eq!(
            mime_types_for_x11(&mimes(&["text/plain;charset=utf-8"])),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert_eq!(
            mime_types_for_x11(&mimes(&["UTF8_STRING", "text/plain", "image/png"])),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
    }

    #[test]
    fn non_text_wayland_sources_are_not_bridged() {
        assert!(mime_types_for_x11(&mimes(&["image/png", "application/x-foo"])).is_empty());
        assert!(mime_types_for_x11(&[]).is_empty());
    }

    #[test]
    fn x11_text_owners_expose_standard_wayland_aliases() {
        assert_eq!(
            mime_types_for_wayland(&mimes(&["STRING", "TEXT", "UTF8_STRING"])),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert_eq!(
            mime_types_for_wayland(&mimes(&["text/plain;charset=utf-8"])),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert_eq!(
            mime_types_for_wayland(&mimes(&["STRING"])),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert!(mime_types_for_wayland(&mimes(&["image/png"])).is_empty());
        assert!(mime_types_for_wayland(&[]).is_empty());
    }

    #[test]
    fn aliases_map_back_to_the_target_the_owner_offered() {
        // A Wayland client asks for text/plain, but the X11 owner only offered
        // UTF8_STRING: XWM must be asked for UTF8_STRING, not TEXT.
        let utf8 = mimes(&["UTF8_STRING"]);
        assert_eq!(
            pick_source_mime("text/plain", &utf8).as_deref(),
            Some("UTF8_STRING")
        );
        assert_eq!(
            pick_source_mime("text/plain;charset=utf-8", &utf8).as_deref(),
            Some("UTF8_STRING")
        );

        // The reverse direction: X11 asks STRING, the Wayland source only
        // advertised text/plain;charset=utf-8.
        let source = mimes(&["image/png", "text/plain;charset=utf-8"]);
        assert_eq!(
            pick_source_mime("STRING", &source).as_deref(),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            pick_source_mime("text/plain", &source).as_deref(),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(pick_source_mime("image/png", &source), None);

        let plain = mimes(&["text/plain"]);
        assert_eq!(
            pick_source_mime("STRING", &plain).as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            pick_source_mime("UTF8_STRING", &plain).as_deref(),
            Some("text/plain")
        );
    }

    #[test]
    fn wayland_source_bookkeeping_and_x11_takeover() {
        let mut bridge = SelectionBridge::default();
        let source = mimes(&["image/png", "text/plain"]);
        let advertised =
            bridge.set_wayland_source(SelectionTarget::Clipboard, Some(source.clone()));
        assert_eq!(
            advertised,
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert!(bridge.has_wayland_source(SelectionTarget::Clipboard));
        assert_eq!(
            bridge.wayland_mime_types(SelectionTarget::Clipboard),
            Some(source.as_slice())
        );
        assert_eq!(
            bridge.wayland_x11_mime_types(SelectionTarget::Clipboard),
            Some(advertised)
        );

        // An X11 owner replaces the Wayland source on the same target.
        bridge.set_x11_source(SelectionTarget::Clipboard, &mimes(&["UTF8_STRING"]));
        assert!(!bridge.has_wayland_source(SelectionTarget::Clipboard));
        assert!(
            bridge
                .wayland_mime_types(SelectionTarget::Clipboard)
                .is_none()
        );
        assert!(
            bridge
                .wayland_x11_mime_types(SelectionTarget::Clipboard)
                .is_none()
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Clipboard)
                .is_some()
        );

        // A Wayland owner takes the target back from X11.
        assert_eq!(
            bridge.set_wayland_source(SelectionTarget::Clipboard, Some(mimes(&["UTF8_STRING"]))),
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Clipboard)
                .is_none()
        );

        // A source with no text format must not be announced to X11.
        assert!(
            bridge
                .set_wayland_source(SelectionTarget::Primary, Some(mimes(&["image/png"])))
                .is_empty()
        );
        assert!(!bridge.has_wayland_source(SelectionTarget::Primary));
        assert!(
            bridge
                .wayland_mime_types(SelectionTarget::Primary)
                .is_none()
        );
    }

    #[test]
    fn selection_bridge_tracks_ownership_per_target() {
        let mut bridge = SelectionBridge::default();
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Clipboard)
                .is_none()
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Primary)
                .is_none()
        );

        let exposed = bridge.set_x11_source(
            SelectionTarget::Clipboard,
            &mimes(&["UTF8_STRING", "image/png"]),
        );
        assert_eq!(
            exposed,
            mimes(&["text/plain;charset=utf-8", "text/plain", "STRING"])
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Clipboard)
                .is_some()
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Primary)
                .is_none()
        );
        assert!(!bridge.has_wayland_source(SelectionTarget::Clipboard));
        let offered = mimes(&["UTF8_STRING", "image/png"]);
        assert_eq!(
            bridge.x11_owner_mime_types(SelectionTarget::Clipboard),
            Some(offered.as_slice())
        );

        bridge.clear_x11_source(SelectionTarget::Clipboard);
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Clipboard)
                .is_none()
        );

        // An X11 owner that only offers images cannot be represented on the
        // Bridged Wayland side and must not claim ownership.
        assert!(
            bridge
                .set_x11_source(SelectionTarget::Primary, &mimes(&["image/png"]))
                .is_empty()
        );
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Primary)
                .is_none()
        );
    }

    #[test]
    fn disconnect_returns_only_targets_owned_by_x11() {
        let mut bridge = SelectionBridge::default();
        bridge.set_x11_source(SelectionTarget::Primary, &mimes(&["UTF8_STRING"]));
        assert_eq!(bridge.clear_x11_ownership(), [false, true]);
        assert!(
            bridge
                .x11_owner_mime_types(SelectionTarget::Primary)
                .is_none()
        );
        assert_eq!(bridge.clear_x11_ownership(), [false, false]);
    }
}
