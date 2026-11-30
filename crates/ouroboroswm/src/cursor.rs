//! Loads the compositor cursor from an XCursor theme.
//!
//! The theme and nominal size follow the usual `XCURSOR_THEME` /
//! `XCURSOR_SIZE` environment variables. The image is chosen for the current
//! output scale so fractional scaling does not blur the pointer.

use std::fs;
use std::path::PathBuf;

use smithay::input::pointer::CursorIcon;
use xcursor::CursorTheme;
use xcursor::parser::parse_xcursor;

const DEFAULT_THEME: &str = "default";
/// Themes tried in order when the requested theme has no `left_ptr`.
///
/// A theme directory can contain only `index.theme` (for example the system
/// `default` alias), and `xcursor` does not follow `Inherits=` for cursor
/// files. Falling back to a real theme keeps the arrow shape instead of the
/// rectangular placeholder.
const FALLBACK_THEMES: [&str; 3] = ["Adwaita", "breeze_cursors", "breeze"];
const DEFAULT_SIZE: f32 = 24.0;
const MIN_SIZE: f32 = 8.0;
const MAX_SIZE: f32 = 256.0;

/// One decoded cursor image in RGBA order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CursorImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) hotspot_x: f32,
    pub(crate) hotspot_y: f32,
    pub(crate) scale: f64,
    pub(crate) pixels: Vec<u8>,
}

/// Loads an XCursor theme image for a protocol cursor icon.
///
/// `wl_pointer.set_cursor` and `wp_cursor_shape_v1` identify cursors by a
/// standard icon name. XCursor themes use legacy names such as `hand2` or
/// `xterm`, so both the standard name and [`CursorIcon::alt_names`] are tried.
/// If the requested icon is absent, the default arrow is used instead of
/// leaving the client without a cursor.
pub(crate) fn load_cursor_icon(scale: f64, icon: CursorIcon) -> Option<CursorImage> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let logical_size = std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|size| size.is_finite())
        .unwrap_or(DEFAULT_SIZE)
        .clamp(MIN_SIZE, MAX_SIZE);
    let wanted = (f64::from(logical_size) * scale).round().max(1.0);

    let requested = std::env::var("XCURSOR_THEME")
        .ok()
        .filter(|name| !name.is_empty());
    let mut themes = Vec::with_capacity(1 + FALLBACK_THEMES.len());
    if let Some(name) = requested {
        themes.push(name);
    }
    themes.push(DEFAULT_THEME.to_owned());
    themes.extend(FALLBACK_THEMES.iter().map(|name| (*name).to_owned()));

    let mut names = Vec::with_capacity(1 + icon.alt_names().len());
    names.push(icon.name());
    names.extend_from_slice(icon.alt_names());
    if icon != CursorIcon::Default {
        names.push(CursorIcon::Default.name());
        names.extend_from_slice(CursorIcon::Default.alt_names());
    }

    let mut seen = std::collections::HashSet::new();
    for theme_name in themes {
        if !seen.insert(theme_name.clone()) {
            continue;
        }
        if let Some(image) = load_theme(&theme_name, wanted, scale, &names) {
            return Some(image);
        }
    }
    None
}

fn load_theme(theme_name: &str, wanted: f64, scale: f64, names: &[&str]) -> Option<CursorImage> {
    let theme = CursorTheme::load(theme_name);
    for name in names {
        if let Some(path) = theme.load_icon(name)
            && let Some(image) = parse_image(&path, wanted, scale)
        {
            return Some(image);
        }
    }
    None
}

fn parse_image(path: &PathBuf, wanted: f64, scale: f64) -> Option<CursorImage> {
    let bytes = fs::read(path).ok()?;
    let images = parse_xcursor(&bytes)?;
    let image = images
        .into_iter()
        .min_by_key(|image| (f64::from(image.size) - wanted).abs() as u64)?;
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let expected = usize::try_from(image.width)
        .ok()?
        .checked_mul(usize::try_from(image.height).ok()?)?
        .checked_mul(4)?;
    if image.pixels_rgba.len() != expected {
        return None;
    }
    Some(CursorImage {
        width: image.width,
        height: image.height,
        hotspot_x: image.xhot as f32,
        hotspot_y: image.yhot as f32,
        scale,
        pixels: image.pixels_rgba,
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn loads_a_real_theme_when_one_is_installed() {
        let Some(image) =
            super::load_cursor_icon(1.0, smithay::input::pointer::CursorIcon::Default)
        else {
            eprintln!("skipping cursor theme test: no XCursor theme installed");
            return;
        };
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(
            image.pixels.len(),
            (image.width * image.height * 4) as usize
        );
        assert!(image.hotspot_x <= image.width as f32);
        assert!(image.hotspot_y <= image.height as f32);
    }

    #[test]
    fn loads_a_named_text_cursor_when_the_theme_provides_one() {
        let Some(image) = super::load_cursor_icon(1.0, smithay::input::pointer::CursorIcon::Text)
        else {
            eprintln!("skipping named cursor test: no XCursor text icon installed");
            return;
        };
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(
            image.pixels.len(),
            (image.width * image.height * 4) as usize
        );
    }
}
