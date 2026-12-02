use serde_json::json;

use ouroboroswm_inspect::{AttributeDef, AttributeKind, ObjectType, TypeId};

/// Type name of a client window frame.
pub const WINDOW_TYPE: &str = "window";
/// Type name of a panel/dock.
pub const PANEL_TYPE: &str = "panel";
/// Type name of a panel button.
pub const BUTTON_TYPE: &str = "button";
/// Type name of a launcher/taskbar icon.
pub const ICON_TYPE: &str = "icon";
/// Type name of a text label.
pub const TEXT_TYPE: &str = "text";
/// Type name of a window frame decoration.
pub const FRAME_TYPE: &str = "frame";
/// Type name of the built-in inspector overlay.
pub const INSPECTOR_TYPE: &str = "inspector";
/// Type name of an xdg popup.
pub const POPUP_TYPE: &str = "popup";
/// Type name of a `zwlr_layer_shell_v1` surface.
pub const LAYER_TYPE: &str = "layer";

/// Registered ids of all built-in shell types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellTypes {
    pub window: TypeId,
    pub panel: TypeId,
    pub button: TypeId,
    pub icon: TypeId,
    pub text: TypeId,
    pub frame: TypeId,
    pub inspector: TypeId,
    pub popup: TypeId,
    pub layer: TypeId,
}

impl ShellTypes {
    pub(crate) fn definitions() -> [ObjectType; 9] {
        [
            ObjectType::new(WINDOW_TYPE, window_attributes()),
            ObjectType::new(PANEL_TYPE, panel_attributes()),
            ObjectType::new(BUTTON_TYPE, button_attributes()),
            ObjectType::new(ICON_TYPE, icon_attributes()),
            ObjectType::new(TEXT_TYPE, text_attributes()),
            ObjectType::new(FRAME_TYPE, frame_attributes()),
            ObjectType::new(INSPECTOR_TYPE, inspector_attributes()),
            ObjectType::new(POPUP_TYPE, popup_attributes()),
            ObjectType::new(LAYER_TYPE, layer_attributes()),
        ]
        .map(with_visual_attributes)
    }
}

/// Visual properties shared by every scene object. They are appended to
/// built-in and Lua-defined types so the cascade, inspector and renderer use
/// one schema instead of style-only keys.
pub fn with_visual_attributes(mut object_type: ObjectType) -> ObjectType {
    for attribute in visual_attributes() {
        if !object_type
            .attributes
            .iter()
            .any(|existing| existing.name == attribute.name)
        {
            object_type.attributes.push(attribute);
        }
    }
    object_type
}

fn visual_attributes() -> Vec<AttributeDef> {
    vec![
        color("background", "#00000000"),
        color("border_color", "#00000000"),
        number("border_width", 0.0),
        AttributeDef::new("background_gradient", AttributeKind::Structured, json!([])),
        color("shadow", "#00000000"),
        AttributeDef::new(
            "shadow_offset",
            AttributeKind::Structured,
            json!([0.0, 4.0]),
        ),
        text("background_image", ""),
        AttributeDef::new(
            "background_fit",
            AttributeKind::Enum(vec!["stretch".into(), "contain".into(), "tile".into()]),
            json!("stretch"),
        ),
        number("opacity", 1.0),
        text("material", ""),
        AttributeDef::new("shader", AttributeKind::Map, json!({})),
        number("shader_scale", 0.5),
    ]
}

fn color(name: &str, default: &str) -> AttributeDef {
    AttributeDef::new(name, AttributeKind::Color, json!(default))
}

fn number(name: &str, default: f64) -> AttributeDef {
    AttributeDef::new(name, AttributeKind::Float, json!(default))
}

fn text(name: &str, default: &str) -> AttributeDef {
    AttributeDef::new(name, AttributeKind::String, json!(default))
}

fn flag(name: &str, default: bool) -> AttributeDef {
    AttributeDef::new(name, AttributeKind::Bool, json!(default))
}

fn integer(name: &str, default: i64) -> AttributeDef {
    AttributeDef::new(name, AttributeKind::Int, json!(default))
}

fn window_attributes() -> Vec<AttributeDef> {
    vec![
        text("title", ""),
        text("app_id", ""),
        flag("active", false),
        color("background", "#00000000"),
        color("border_color", "#45475a"),
        number("border_width", 2.0),
        color("title_background", "#1e1e2e"),
        color("title_color", "#cdd6f4"),
        number("title_height", 24.0),
        color("focus_border", "#89b4fa"),
        number("focus_width", 2.0),
        number("resize_grip", 16.0),
        number("opacity", 1.0),
        AttributeDef::new("content_inset", AttributeKind::Structured, json!({})),
        integer("workspace", 1),
        flag("minimized", false),
        flag("maximized", false),
        flag("fullscreen", false),
        text("restore_rect", ""),
        text("fullscreen_restore", ""),
    ]
}

fn panel_attributes() -> Vec<AttributeDef> {
    vec![
        AttributeDef::new(
            "edge",
            AttributeKind::Enum(vec![
                "top".into(),
                "bottom".into(),
                "left".into(),
                "right".into(),
            ]),
            json!("top"),
        ),
        number("thickness", 32.0),
        color("background", "#1e1e2e"),
        color("foreground", "#cdd6f4"),
    ]
}

fn button_attributes() -> Vec<AttributeDef> {
    vec![
        text("label", ""),
        AttributeDef::new("icon", AttributeKind::Asset, json!("")),
        flag("active", false),
        color("background", "#313244"),
        color("foreground", "#cdd6f4"),
    ]
}

fn icon_attributes() -> Vec<AttributeDef> {
    vec![
        AttributeDef::new("source", AttributeKind::Asset, json!("")),
        text("label", ""),
        number("size", 16.0),
    ]
}

fn text_attributes() -> Vec<AttributeDef> {
    vec![
        text("content", ""),
        number("size", 14.0),
        color("color", "#cdd6f4"),
        AttributeDef::new(
            "weight",
            AttributeKind::Enum(vec!["normal".into(), "bold".into()]),
            json!("normal"),
        ),
    ]
}

fn frame_attributes() -> Vec<AttributeDef> {
    vec![
        color("border_color", "#89b4fa"),
        number("border_width", 2.0),
        number("radius", 0.0),
    ]
}

fn inspector_attributes() -> Vec<AttributeDef> {
    vec![
        flag("visible", true),
        AttributeDef::new("target_id", AttributeKind::Int, json!(0)),
        number("width", 320.0),
        flag("show_computed", false),
        color("background", "#1e1e2e"),
        color("foreground", "#cdd6f4"),
        color("border_color", "#89b4fa"),
        number("border_width", 1.0),
        text("content", ""),
        color("color", "#cdd6f4"),
        number("size", 12.0),
    ]
}

fn popup_attributes() -> Vec<AttributeDef> {
    vec![
        color("background", "#00000000"),
        color("border_color", "#89b4fa"),
        number("border_width", 0.0),
        number("z_offset", 1000.0),
    ]
}

/// Schema of a `zwlr_layer_shell_v1` surface.
///
/// Protocol-derived values are written by the compositor into source
/// attributes (the same way `window.title`/`app_id` are). Lua reads them from
/// the tree and owns every layout decision, including how exclusive zones move
/// normal windows.
fn layer_attributes() -> Vec<AttributeDef> {
    vec![
        text("namespace", ""),
        AttributeDef::new(
            "layer",
            AttributeKind::Enum(vec![
                "background".into(),
                "bottom".into(),
                "top".into(),
                "overlay".into(),
            ]),
            json!("background"),
        ),
        text("anchors", ""),
        integer("margin_top", 0),
        integer("margin_right", 0),
        integer("margin_bottom", 0),
        integer("margin_left", 0),
        integer("exclusive_zone", 0),
        integer("exclusive_inset", 0),
        text("exclusive_edge", ""),
        AttributeDef::new(
            "keyboard_interactivity",
            AttributeKind::Enum(vec!["none".into(), "exclusive".into(), "ondemand".into()]),
            json!("none"),
        ),
        text("output", ""),
        color("background", "#00000000"),
        color("border_color", "#00000000"),
        number("border_width", 0.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::{LAYER_TYPE, ShellTypes};

    #[test]
    fn every_shell_type_has_a_unique_non_empty_schema() {
        let definitions = ShellTypes::definitions();
        assert_eq!(definitions.len(), 9);
        for definition in &definitions {
            assert!(!definition.name().is_empty());
            assert!(!definition.attributes().is_empty());
            assert!(
                definition
                    .attributes()
                    .iter()
                    .all(|attr| !attr.name.is_empty())
            );
        }
    }

    #[test]
    fn layer_schema_exposes_protocol_state() {
        let definitions = ShellTypes::definitions();
        let layer = definitions
            .iter()
            .find(|definition| definition.name() == LAYER_TYPE)
            .expect("layer type is registered");
        for attribute in [
            "namespace",
            "layer",
            "anchors",
            "margin_top",
            "margin_right",
            "margin_bottom",
            "margin_left",
            "exclusive_zone",
            "exclusive_inset",
            "exclusive_edge",
            "keyboard_interactivity",
            "output",
        ] {
            assert!(
                layer
                    .attributes()
                    .iter()
                    .any(|definition| definition.name == attribute),
                "layer schema is missing `{attribute}`"
            );
        }
    }
}
